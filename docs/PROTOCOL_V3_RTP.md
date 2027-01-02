# UDP2CAL 协议 v3：RTP/Opus 媒体 + 控制面

> **状态：已实现（v1.5.6）。**
> 本文档描述 v3 的线格式与接收端时钟模型；`protocol/`、`windows/`、`android/` 均已按本文实现，
> v2 代码路径已删除（`archive/PROTOCOL_V2.md` 仅作历史存档）。
>
> - 控制协议版本：**3**
> - 媒体承载：**标准 RTP/AVP，RTP version 2**
> - 适用范围：Android ↔ Windows，局域网 / 点对点，单向或双向实时音频
> - 协议真源：`protocol/protocol.rs`（控制面） + `protocol/rtp/`（媒体面：jitter/drift/step/header 等）
>   —— Android 不再有 Kotlin 副本，它通过 JNI 调用同一份 Rust 实现（见 [ARCHITECTURE.md](ARCHITECTURE.md)）
> - 相关文档：[v2 协议（历史）](archive/PROTOCOL_V2.md) · [架构说明](ARCHITECTURE.md)
>
> 本文使用 RFC 2119 风格的关键词：**必须（MUST）**、**不得（MUST NOT）**、**应该（SHOULD）**、**可以（MAY）**。

---

## 一、目标与非目标

### 1.1 目标

1. 媒体面改用标准 RTP 线格式，不再自定义音频包头。
2. 接收端以**声卡播放头**作为唯一音频时钟；音频路径上不设置定时器。
3. 发送端**无状态、零应用层音频队列**：采集 → 编码 → 立即发送，不等 ACK、不重传、不积压。
4. 保留 512 kbps 以上码率能力，因此固定使用 **10 ms Opus 帧**。
5. 控制面保留私有协议，版本升到 v3；控制包与正向 RTP 共用主 UDP socket。
6. 彻底切断 v2 兼容：Android 与 Windows 必须同时升级。

### 1.2 非目标

以下内容明确不在 v3 范围内：

- SIP、ICE、STUN、TURN、rtpengine、媒体服务器、中继、多人会议；
- RTCP、SRTP、NACK、重传、拥塞控制、带宽探测；
- 公网穿透、NAT 穿越、IPv6 双栈；
- 音频加密与身份认证；
- 动态 Opus 帧长协商（v3 固定 10 ms）；
- 与 v2 客户端互操作。

### 1.3 核心原则

| 原则 | 说明 |
|------|------|
| RTP 时间戳不是播放时钟 | 它只标记媒体时间线，不能用来决定“现在该播放哪一帧” |
| 播放头是唯一时钟 | 声卡实际消费到哪个 RTP 时间戳，就播到哪里 |
| 等待用水位表达 | 接收端不 `sleep`、不设置播放定时器；缓冲不足就等待，水位够了就继续 |
| 发送端不排队 | 采集线程直接编码并发送；发送失败就丢帧并计数，绝不补发 |
| 丢包由播放头触发 PLC | 只有播放头走到缺口时才生成 PLC，而不是由网络线程或定时器触发 |
| 干净断代 | 控制版本 3，媒体 RTP v2；不保留 v2 双栈 |

---

## 二、版本与兼容性

| 项目 | v3 取值 |
|------|---------|
| 控制协议版本 | `0x03` |
| RTP 版本 | `2` |
| Opus payload type | `111` |
| Opus 采样率 | `48000 Hz` |
| Opus 帧长 | `10 ms` |
| 每帧采样数 | `480` |
| 兼容 v2 | 否 |

- 控制包首字节必须为 `0x03`；否则丢弃。
- RTP 包必须满足 RTP version 2；否则丢弃。
- 不进行版本协商、不降级、不探测旧版本。
- v2 文档保留作历史参考，但 v2 客户端不能连接 v3 客户端。

---

## 三、传输层

### 3.1 端口与 socket

| 用途 | 方向 | 本地端口 | 远端端口 |
|------|------|---------|---------|
| 发现广播 | Android → 局域网 | 临时端口 | `44043` |
| 控制 + 正向 RTP | Android → Windows | Android 主 socket 临时端口 | Windows 监听端口（默认 `44044`） |
| 控制 ACK | Windows → Android | Windows 监听端口 | Android 主 socket 临时端口 |
| 反向 RTP | Windows → Android | Windows 临时端口 | CONNECT 中通告的 Android 反向端口 |

约定：

- Windows 主 socket 同时接收**控制包**和**正向 RTP**。
- Android 主 socket 同时发送**控制包**和**正向 RTP**，并接收 ACK。
- Android 另建一个反向接收 socket，端口在 CONNECT 的 `reverse_port` 中通告。
- Windows 反向发送使用独立临时 socket；其源端口可以是任意临时端口。
- 不建立 RTCP socket，不发送 RTCP。
- 所有端口均为 UDP。

### 3.2 同一 socket 上的解复用

接收端必须先看首字节，再决定解析路径：

```
首字节 b0:
  0x80..0xBF  -> RTP 包（b0 高两位为 10）
  0x03        -> 控制包 v3
  其他        -> 丢弃
```

RTP 的合法首字节在 v3 中实际上只有 `0x80`（V=2、P=0、X=0、CC=0）。先按 `0x80..0xBF` 识别，再严格校验 `b0 == 0x80`；不满足则丢弃。

控制包最小长度 15 字节；RTP 包最小长度 13 字节（12 字节头 + 至少 1 字节 Opus 负载）。**不得**用“长度是否达到 15 字节”来判断是否为控制包，因为 DTX 期间的 RTP 包可能很短。

### 3.3 源地址与身份校验

| 流量 | 校验规则 |
|------|---------|
| Android → Windows 控制 | `device_id` 必须等于当前绑定设备；源 IP/端口必须与 CONNECT 来源一致 |
| Android → Windows 正向 RTP | 源 IP/端口必须与 CONNECT 来源一致；SSRC 必须等于 CONNECT 中的 `forward_ssrc`；PT 必须为 111 |
| Windows → Android ACK | 若通过发现选择接收端，`device_id` 必须匹配该设备；源 IP/端口必须与已配置目标端点一致。手工输入地址时无法验证预先未知的 Windows `device_id` |
| Windows → Android 反向 RTP | 源 IP 必须是 Windows 控制对端；SSRC 必须等于 ACK 中的 `reverse_ssrc`；源端口允许临时端口 |

说明：

- 正向 RTP 与 CONNECT 共用 Android 主 socket，因此源端口稳定；Windows 可以按“源 IP + 源端口”绑定。
- 反向 RTP 的源端口由 Windows 临时 socket 决定，不能按端口绑定；Android 只校验源 IP + SSRC。
- **源地址必须是单播源**：CONNECT 与 DISCOVER_REQ 的源地址必须为单播、端口非零；未指定地址（`0.0.0.0`）、广播、组播及其 IPv4-mapped 形式一律拒绝（不解析、不回复、不扣限流令牌）。Windows 反向发送目标由该已验证的同一单播源 IP + CONNECT 的 `reverse_port` 派生，不接受 CONNECT 另带目标地址。
- `device_id` 只用于控制面，不出现在 RTP 中。它是公开标识，不是认证凭据。
- v3 绑定期间 Windows 固定 CONNECT 的完整源 IP/端口；来源端点改变时不得仅凭相同 `device_id` 迁移绑定。端点变化需旧绑定超时释放后重新连接。
- 这些校验只防误连和普通串流，不构成密码学安全；详见第 12 节。

### 3.4 MTU 与分片

- 单个 RTP 包最大 `1287` 字节（12 字节 RTP 头 + 1275 字节 Opus 负载）。
- 加 UDP 8 字节、IPv4 20 字节后最大 `1315` 字节，小于典型以太网 MTU 1500。
- 不得依赖 IP 分片；超过 1287 字节的 RTP 包必须丢弃。
- 若链路 MTU 小于 1500，v3 不做额外适配；这属于非目标场景。

---

## 四、RTP 媒体格式

### 4.1 RTP 头

v3 使用标准 RTP 固定头，12 字节，无 CSRC、无扩展、无填充。

```
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|V=2|P|X|  CC   |M|     PT      |       sequence number         |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                           timestamp                           |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                             SSRC                              |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                            payload ...                        |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

| 字段 | 长度 | v3 取值 / 语义 |
|------|------|----------------|
| V | 2 bit | 必须为 `2` |
| P | 1 bit | 必须为 `0` |
| X | 1 bit | 必须为 `0` |
| CC | 4 bit | 必须为 `0` |
| M | 1 bit | 标记位；语义见 4.6 |
| PT | 7 bit | 必须为 `111`（Opus） |
| sequence number | 16 bit | 网络字节序；每发送一个 RTP 包递增 |
| timestamp | 32 bit | 网络字节序；48 kHz 媒体时间线 |
| SSRC | 32 bit | 网络字节序；每个方向每个会话独立，非零 |
| payload | 1..1275 字节 | Opus 包，不含任何 UDP2CAL 自定义头 |

校验规则：

- `b0 != 0x80` → 丢弃（P/X/CC 非零视为不支持）。
- PT != 111 → 丢弃。
- SSRC == 0 → 丢弃。
- 负载长度为 0 或大于 1275 → 丢弃。
- RTP 包总长度小于 13 或大于 1287 → 丢弃。

### 4.2 Opus 负载

- 编码格式遵循 RFC 6716；RTP 负载格式遵循 RFC 7587。
- 采样率固定 48 kHz；帧长固定 10 ms；每帧 480 个采样/声道。
- 当前实现：
  - **正向（Android 麦克风 → Windows）**：单声道；
  - **反向（Windows 环回 → Android）**：立体声。
- 声道数由 Opus 包 TOC 决定。接收端解码器必须按当前方向配置的声道数初始化；不得从 RTP 头或控制包推断声道数。
- 负载就是 Opus 包本身，不添加长度、序号、设备 ID、码率或采样率字段。
- DTX 静音包允许为 1–2 字节；不允许发送零长度 RTP 负载。
- FEC 只作为 Opus 带内冗余，不拆成独立 RTP 包；DRED 本版不启用。

### 4.3 时间戳

- 时钟频率固定 48 kHz。
- 每个 10 ms 音频帧，时间戳递增 `480`。
- 初始时间戳为随机 32 位值；不得从 0 开始作为固定约定。
- 时间戳是媒体时间线，不是墙钟，也不是播放时钟。
- 发送端必须为每一个 10 ms 采集帧推进时间戳，包括：
  - 正常发送的帧；
  - 编码失败/发送失败而丢弃的帧；
  - DTX 静音未发包的帧。
- 接收端必须用扩展计数器处理 32 位回绕；不得在回绕时清空抖动缓冲或重置播放头。
- 时间戳回绕周期约为 `2^32 / 48000 ≈ 24.85 小时`。

### 4.4 序列号

- 初始序列号为随机 16 位值。
- **序列号只属于真正发出的 RTP 包**（RFC 3550）：正常发送成功才递增 1。编码失败、发送失败、
  DTX **未发包**的帧（编码器返回 0 或策略决定不发送）、ACK 超时暂停期间都不占号。
  DTX 若实际发出 1–2 字节静音包，它仍是真实 RTP 包，必须占号。
- 时间戳仍按媒体时间每 10 ms 推进（包括未发包的帧），因此恢复发送后序号连续但时间戳会留下真实缺口；接收端用 `M=1` + 时间戳缺口识别断点。
- DTX 静音结束后恢复发送时，用 `marker=1` 表示静默结束。
- 序列号回绕周期约为 `2^16 × 10 ms ≈ 10.9 分钟`。
- 接收端必须用扩展计数器处理 16 位回绕；乱序窗口远小于 32768，因此可用有符号差值扩展。

> **为什么未发送的 DTX 帧不占号（2026-10 修订）**：序号是“已发送包”的计数，不是媒体帧计数。
> 若未发送的帧也占号，链路一旦丢包，接收端看到的序号缺口就无法区分“发送端没发”与“网络丢了”，
> 重排窗口/丢包统计全部失真。接收端在 PLC/静音期间**只推进 `next_ts`，不推进 `next_seq`**；
> 恢复包若序号落后但时间戳合法，按时间戳接纳并计入 `seq_realign`，不得整段丢弃。
> `seq_realign` 口径收窄为**真实断点**：仅当 `ext_seq < next_seq` 且槽内不存在更晚时间戳的待播包时计数；
> 普通乱序/重排（后面时间戳的包已在槽里等待）不计入，避免把乱序当成断流自愈。
> 旧表述“序列号与时间戳同频推进”与 RFC 3550 及当前实现都不自洽，已废止。

### 4.5 SSRC

- 每个方向、每个连接会话使用独立的随机非零 32 位 SSRC。
- 正向 SSRC 由 Android 生成，放在 CONNECT 的 `forward_ssrc` 中。
- 反向 SSRC 由 Windows 生成，放在 CONNECT_ACK 的 `reverse_ssrc` 中。
- 重连时必须生成新的 SSRC；旧 SSRC 的包必须被丢弃。Android 在 ACK 超时（3 s）后会主动更换正向 SSRC，下一次 CONNECT 让 Windows 走显式新会话路径。
- 同一设备、同一 SSRC 的周期 CONNECT 是保活，不得重置抖动缓冲，也不得重建音频链路。
- SSRC 不是认证凭据；只能配合源地址校验使用。

### 4.6 标记位 M

`M=1` 的语义：

1. 连接建立后的第一个 RTP 包；
2. DTX/静音结束后的第一个 RTP 包；
3. 发送端发生时间戳不连续后的第一个 RTP 包；
4. 反向发送重新开始后的第一个包。

其余正常连续帧 `M=0`。

接收端不得只凭 `M=1` 就清空缓冲；必须结合时间戳跳变判断：

- `M=1` 且时间戳跳变大于 `200 ms`：执行重同步；
- `M=1` 但时间戳连续或跳变很小：只更新标记状态，不重置。

### 4.7 包长与码率

10 ms 帧下，码率与负载大小关系：

| 码率 | 每帧字节数（CBR 参考） | RTP 包大小 | UDP/IP 总计 | 结论 |
|------|------------------------|-----------|-------------|------|
| 64 kbps | 80 | 92 | 120 | 安全 |
| 128 kbps | 160 | 172 | 200 | 安全 |
| 256 kbps | 320 | 332 | 360 | 安全 |
| 384 kbps | 480 | 492 | 520 | 安全 |
| 512 kbps | 640 | 652 | 680 | **上限**（产品设定） |
| 1024 kbps | 1280 | 1292 | 1320 | **禁止**（超过 Opus 1275 字节上限） |

规则：

- 固定 10 ms 帧；v3 不支持 20 ms 或 120 ms 帧。
- **码率上限为 512 kbps**（`BITRATE_MAX_KBPS`），两端必须同值：
  接收端用它钳制对端下发的值，跨端不一致会出现"界面显示 512、实际跑 1000"。
- 自动码率 `0` 的含义是"用上限"：映射为 **512 kbps**，由 VBR 在该上限内浮动，
  不做动态探测。因此 `BITRATE_AUTO_KBPS` 必须恒等于 `BITRATE_MAX_KBPS`。
  本版客户端**不再提供自动档**（UI 只发具体档位）；`0` 仅作跨版本兼容保留。
- 手动档位固定五档 `64 / 128 / 256 / 384 / 512 kbps`（`BITRATE_STEPS_KBPS`）。
  协议只强制上限，不强制档位；档位是 UI 约定，用于把滑块量化为整数位置。
  非档位值（例如历史配置 768/960/1000）由 `snap_bitrate_kbps()` 吸附到最近档位，
  等距时取较小档，超过上限的先钳制再吸附。
- 高于 512 kbps 的配置必须被拒绝或钳制到 512。
- Opus 负载最大 1275 字节；编码结果超过 1275 字节时：
  - 必须丢弃该帧，不得截断；
  - 计数并降低码率/关闭 FEC 冗余；
  - 不得让 RTP 包超过 1287 字节。
- FEC 会增加单帧体积；高码率 + 高冗余时更容易超限，必须做上述保护。

### 4.8 RTP 示例

V=2、M=1、PT=111、seq=`0x1234`、ts=`0x000004B0`、SSRC=`0xDEADBEEF`，负载为 3 字节示例：

```
80 EF 12 34 00 00 04 B0 DE AD BE EF F8 FF FE
```

- `0x80`：V=2，P/X/CC=0
- `0xEF`：M=1，PT=111
- 去掉标记位时为 `0x6F`。

---

## 五、控制协议 v3

### 5.1 固定头

控制包使用 15 字节固定头 + 负载：

```
Byte 0:       0x03                     控制协议版本
Byte 1:       0x00                     保留；发送端必须写 0，接收端忽略
Byte 2:       msg_type                 消息类型
Byte 3-4:     payload_len (u16 BE)     负载长度
Byte 5:       0x00                     保留；发送端必须写 0，接收端忽略
Byte 6:       0x00                     保留；发送端必须写 0，接收端忽略
Byte 7-14:    device_id[8]             发送端设备 ID
Byte 15+:     payload                  负载
```

说明：

- v2 的 `is_audio/codec/sample_rate` 位域、`bitrate`、`seq_num` 字段在 v3 控制面全部淘汰；对应字节保留为 0。
- 接收端不得再把 Byte 1 解释为音频标志或采样率。
- `payload_len` 必须等于实际负载长度；控制包总长度必须等于 `15 + payload_len`，否则丢弃。
- 控制负载最大 `512` 字节；超出丢弃。
- 控制包与 RTP 的区分见 3.2。

### 5.2 消息类型

| 类型 | 值 | 方向 | 说明 |
|------|----|------|------|
| `TYPE_DATA` | 0 | — | **v3 废弃**；控制包中不得出现，收到丢弃 |
| `TYPE_CONNECT` | 1 | Android → Windows | 连接请求 / 保活 / 参数同步 |
| `TYPE_DISCOVER_REQ` | 2 | Android → 广播 `44043` | 局域网发现请求 |
| `TYPE_DISCOVER_REPLY` | 3 | Windows → Android | 发现回复 |
| `TYPE_CONNECT_ACK` | 4 | Windows → Android | 连接确认 / 保活回复 / 反向 SSRC 下发 |
| 5–255 | — | — | 保留；收到后忽略，不报错 |

媒体数据不再使用控制消息类型 0；所有音频都走 RTP。

### 5.3 设备 ID

- 8 字节，持久化，所有控制包携带。
- Android：`SecureRandom` 生成并持久化到 `SharedPreferences`。
- Windows：生成后持久化到注册表 `HKCU\Software\UDP2CAL\device_id`。
- 全零视为无效 ID。
- 设备 ID 只用于控制面绑定和发现，不出现在 RTP 中。
- 设备 ID 明文传输，不具备密码学强度；不要把它当作会话密钥。

### 5.4 CONNECT（类型 1）

CONNECT 负载固定 15 字节：

| 偏移 | 长度 | 字段 | 说明 |
|------|------|------|------|
| 0 | 2 | `reverse_port` (u16 BE) | Android 反向接收端口；`0` 表示不接收反向音频 |
| 2 | 4 | `forward_ssrc` (u32 BE) | Android 正向 RTP 的 SSRC；必须非零 |
| 6 | 1 | `payload_type` | 必须为 `111` |
| 7 | 1 | `frame_ms` | 必须为 `10` |
| 8 | 1 | `complexity` | Opus 复杂度 `1..10`；`0` 表示使用默认值 |
| 9 | 1 | `signal` | `0`=auto，`1`=voice，`2`=music |
| 10 | 1 | `bandwidth` | `0`=NB，`1`=MB，`2`=WB，`3`=SWB，`4`=FB |
| 11 | 1 | `opus_flags` | bit0=VBR，bit1=DTX，bit2=VBR 约束，bit3=FEC；bit4–7 保留为 0 |
| 12 | 2 | `bitrate_kbps` (u16 BE) | 反向 Opus 目标码率；`0`=自动（512 kbps）；最大 512 kbps |
| 14 | 1 | `packet_loss` | 预期丢包率 `0..100`（百分比） |

规则：

- 负载长度必须恰好 15 字节；不足或超出都丢弃。
- `payload_type != 111` 或 `frame_ms != 10`：拒绝该 CONNECT。
- `forward_ssrc == 0`：拒绝该 CONNECT。
- `complexity` 仅接受 `0..=10`（`0` 表示默认）；`signal` 仅接受 `0..=2`；`bandwidth` 仅接受 `0..=4`；`packet_loss` 仅接受 `0..=100`。超出范围即拒绝 CONNECT，不得钳制后继续建立/刷新绑定。
- `opus_flags` 的 bit4–7 必须为 0；任一保留位非零即拒绝 CONNECT。
- `reverse_port == 0`：Windows 不启动反向发送；ACK 中 `reverse_ssrc=0`。
- `bitrate_kbps > 512`：钳制到 512 kbps（`BITRATE_MAX_KBPS`）；不得按超过 512 kbps 的值配置编码器。
- Android 每次发送完整 15 字节 CONNECT；不再有“首包只发 2 字节”的 v2 行为。
- 连接期间每 1 秒发送一次 CONNECT，作为保活和参数同步。
- 同一设备、同一 `forward_ssrc` 的周期 CONNECT 不重置 Windows 抖动缓冲；参数未变化的 1 Hz 保活**不消耗**变更限流令牌。
- **参数变更限流**：仅对真正改变绑定/反向配置（`reverse_port`、Opus 参数等）的 CONNECT 扣令牌（突发 4、稳定 2 次/秒）；超限时**整包丢弃**——不回复 ACK、不刷新 `last_connect` 保活、不修改状态/时间线/编码器配置。因配置变化需要重启反向发送器时走合并队列（最新请求覆盖（含换代后的新请求），过期任务按 `generation`/`restart_epoch` 丢弃，不触碰当前发送器；单次处理异常被隔离并恢复队列状态）；仅 `worker_active` 为真时 `pending` 才算在途重启，线程创建失败/worker 缺席留下的孤立 `pending` 由 1 Hz 保活识别（`reverse_restart_orphan_for`）并重新调度，不再永久压制死线程检测或配置更新。
- 源地址必须为单播且端口非零（见 §3.3）；非单播源（含未指定/广播/组播及 IPv4-mapped）一律丢弃，不进入绑定状态机。
- `forward_ssrc` 变化表示新会话：Windows 必须重置正向抖动缓冲/解码器，并更新绑定。
- Busy 状态下，同一 `device_id` 的 CONNECT 只有在源 IP 与源端口均与当前绑定完全一致时才可刷新/更新会话；v3 不提供认证端点迁移。来源端点变化时丢弃该 CONNECT，不更新绑定或保活；旧绑定超时释放后才可从新端点重新连接。
- CONNECT 同时携带反向 Opus 配置；Windows 只在配置变化时重新应用，避免每秒重置编码器状态。

### 5.5 CONNECT_ACK（类型 4）

ACK 负载固定 10 字节：

| 偏移 | 长度 | 字段 | 说明 |
|------|------|------|------|
| 0 | 4 | `reverse_ssrc` (u32 BE) | Windows 反向 RTP 的 SSRC；`0` 表示反向未启用 |
| 4 | 1 | `payload_type` | 必须为 `111` |
| 5 | 1 | `frame_ms` | 必须为 `10` |
| 6 | 4 | `forward_ssrc` (u32 BE) | 回显本次 CONNECT 的 `forward_ssrc`，用于会话绑定 |

规则：

- Windows 收到每个合法 CONNECT 后立即回复 ACK（见 §6.4）。
- ACK 必须回显 CONNECT 的 `forward_ssrc`；Android 只接受与当前会话一致的 ACK。
  旧会话/重复 ACK 不得刷新 `lastAckTime`，也不得覆盖 `reverse_ssrc`。
  这是一次不兼容的负载扩展：Android 与 Windows 必须同步升级到本版。
- ACK 的 `device_id` 是 Windows 的设备 ID。Android 必须验证源端口等于所配置的 Windows 监听端口；若接收端由发现列表选取，还必须验证 ACK device_id。手工填写地址时若没有可信的发现身份，只能验证地址/端口，不能据此声称对端已认证。
- ACK 的目标地址是 CONNECT 的源 IP/端口（Android 主 socket）。
- `reverse_ssrc=0` 时，Android 不得启动反向接收解码；已有反向播放应停止并清空缓冲。
- `reverse_ssrc` 非零且发生变化时，Android 必须重置反向抖动缓冲/解码器；旧 SSRC 的包丢弃。
- ACK 不携带音频，也不用于媒体流控。

### 5.6 DISCOVER_REQ / DISCOVER_REPLY

**DISCOVER_REQ（类型 2）**

- 负载为空。
- Android 从临时 socket 向 `255.255.255.255:44043` 与（若可用）当前 Wi-Fi 各 IPv4 网段的子网定向广播地址发送；多 Wi-Fi 候选逐个绑定尝试，无候选或全部绑定失败时回退默认路由。发现仅使用 IPv4。
- 头部 `device_id` 为 Android 设备 ID。

**DISCOVER_REPLY（类型 3）**

负载格式：

| 偏移 | 长度 | 字段 | 说明 |
|------|------|------|------|
| 0 | 2 | `listen_port` (u16 BE) | Windows 控制/正向 RTP 监听端口，默认 `44044` |
| 2 | N | `device_name` | UTF-8 设备名，不带 NUL；最长 254 字节 |

规则：

- Windows 收到 DISCOVER_REQ 后，向请求源地址单播回复；**不进行**周期广播/每秒广播（早期 `DISCOVER_REPLY` 广播线程已移除）。
- 发现由 Windows 常驻监听 socket（绑定 `0.0.0.0:44043`）按请求应答；回复源端口为 `44043`；负载中的 `listen_port` 才是后续 CONNECT 的目标端口。
- Windows 通过 `IP_PKTINFO`（`WSARecvMsg`）取出请求到达的网卡索引，回复时用 `IP_UNICAST_IF` 将出口钉回同一网卡，避免多网卡/虚拟网卡/全局 TUN 环境下回复走错路由；该能力不可用时回退系统路由回复；设置失败若此前已钉旧接口则先尝试解钉 `IP_UNICAST_IF=0` 回系统路由，解钉失败保留旧钉并限频记录，最终发送失败亦限频记录。线格式与旧版完全一致。
- 处理顺序：先校验源地址合法（单播、端口非零）→ 解析控制头 → 校验 `DISCOVER_REQ`（类型 2、空负载、`device_id` 非全零）→ 检查 running / Busy（Busy 或未运行不回复、不扣令牌）→ 扣按源令牌（每源 5 次/秒）→ 扣全进程回复上限（64 次/秒令牌桶）。任一校验失败先丢弃，不消耗限流令牌。
- 按源限流表上限 1024 项、条目 TTL 5 s；表满时先清理过期条目，仍满则淘汰最旧（最久未刷新）条目；不再依赖 30 s 周期清理。
- Android 解析 `listen_port` 和设备名；设备 ID 从控制头读取。Android 需校验回复源端口为 44043 且 `device_id` 非全零。
- 设备名超过 254 字节时截断，且不得截断 UTF-8 多字节字符中间。

### 5.7 控制包校验

接收端必须依次检查：

1. 数据报长度 ≥ 15；
2. 首字节 == `0x03`；
3. `payload_len <= 512`；
4. 数据报长度 == `15 + payload_len`；
5. `msg_type` 合法（1–4；5–255 忽略；0 丢弃）；
6. 消息负载长度符合该类型要求；
7. 需要绑定的消息，`device_id` 与当前绑定一致。

任何一步失败：丢弃控制包，不得把控制包误送进 RTP 解析器。**计数现状**：协议不强制、当前两端也均未实现独立的控制包丢弃计数器——Windows 仅在解复用阶段无法归类的数据报（含控制版本非 3、控制长度越界）计入复用层 `RTP_RX_DROPPED`，`parse_control` 失败与未知消息类型/未运行静默丢弃，会话层拒绝（源地址非法、负载长度/参数非法、端点迁移、令牌桶限流）按每秒最多一条的限频日志记录（`should_log_control_reject`）；Android 在 ACK 接收循环对解析/校验失败静默丢弃、不计数。

### 5.8 控制包示例

**CONNECT**（device_id=`01 23 45 67 89 AB CD EF`，reverse_port=`50000`，forward_ssrc=`0x11223344`，PT=111，10 ms，complexity=3，signal=voice，bandwidth=FB，VBR+DTX，bitrate=auto，packet_loss=5）：

```
03 00 01 00 0F 00 00 01 23 45 67 89 AB CD EF
C3 50 11 22 33 44 6F 0A 03 01 04 03 00 00 05
```

**CONNECT_ACK**（device_id=`FE DC BA 98 76 54 32 10`，reverse_ssrc=`0xAABBCCDD`，forward_ssrc=`0x11223344`）：

```
03 00 04 00 0A 00 00 FE DC BA 98 76 54 32 10
AA BB CC DD 6F 0A 11 22 33 44
```

**DISCOVER_REPLY**（listen_port=`44044`=`0xAC0C`，名称 `UDP2CAL`）：

```
03 00 03 00 09 00 00 FE DC BA 98 76 54 32 10
AC 0C 55 44 50 32 43 41 4C
```

---

## 六、连接生命周期

### 6.1 发现

```
Android                                   Windows
   |                                         |
   |  DISCOVER_REQ (broadcast :44043)        |
   |---------------------------------------->|
   |                                         |
   |  DISCOVER_REPLY (unicast, listen_port)  |
   |<----------------------------------------|
   |                                         |
   |  （Windows 只在收到 DISCOVER_REQ 时单播回复；无常驻周期广播） |
```

### 6.2 建连与 SSRC 交换

```
Android                                   Windows
   |                                         |
   |  CONNECT (device_id=A, reverse_port=R,  |
   |           forward_ssrc=S_A, PT=111)     |
   |---------------------------------------->|
   |                                         | 绑定 A
   |                                         | 启动反向发送，生成 S_W
   |  CONNECT_ACK (device_id=W,              |
   |               reverse_ssrc=S_W)         |
   |<----------------------------------------|
   | 记录 W、S_W                              |
   | 启动正向 RTP (SSRC=S_A)                  |
   |---------------------------------------->| 校验源地址 + S_A
   |                                         |
   | 反向 RTP (SSRC=S_W)                      |
   |<----------------------------------------| 目标端口 R
```

### 6.3 媒体启动条件

- Android 收到合法 ACK 后，才可以开始正向 RTP。
- Windows 绑定成功后，才可以接受正向 RTP；未绑定状态下收到 RTP 一律丢弃。
- Android 收到 `reverse_ssrc != 0` 的 ACK 后，才可以启动反向接收。
- Windows 只有在 CONNECT 的 `reverse_port != 0` 且反向功能开启时，才启动反向发送。
- 接收端在收到第一个 RTP 包后进入预缓冲；至少 3 帧可解码（30 ms）只是硬下限（基准包之后若出现终点已知的中段洞，可由 PLC 补齐，不阻塞起播），实际还要等媒体跨度水位达到 `start_ms`（§7.7，默认为本方向 `WATER_TARGET_MS` = 120 ms，可在两端 UI 现场调整）才开始播放。

### 6.4 保活与超时

| 项目 | 值 |
|------|----|
| Android CONNECT 间隔 | 1 s |
| Windows ACK 延迟 | 立即回复 |
| Android ACK 超时 | 3 s |
| Windows CONNECT 超时 | 4.5 s（给 Android 3 s ACK 窗口留一次重传余量） |

规则：

- 保活只看控制面，**不得**用“是否收到 RTP”判断连接存活；DTX 静音期间可能长时间没有 RTP。
- Android 3 s 未收到新 ACK：标记断连，停止正向 RTP，保留 CONNECT 重试。
- Windows 4.5 s 未收到绑定设备的 CONNECT：释放绑定，停止反向发送，回到 Ready。
- Windows 在 Ready 时收到任何合法 CONNECT 即直接建立绑定并回复 ACK，没有本机确认环节；绑定后来源端点固定，同设备从其它端点发来的 CONNECT 被拒绝，异设备 CONNECT 在占用期间被静默忽略。
- ACK 丢失但 CONNECT 正常时，以最近一次 ACK 时间为准；下一次 CONNECT 会重新触发 ACK。
- 重连必须使用新 SSRC；旧 SSRC 包丢弃，抖动缓冲清空。

### 6.5 反向音频开关

- Android 在 CONNECT 中通过 `reverse_port` 表达“是否接收反向音频”：
  - `0`：不接收；Windows 不启动反向发送，ACK 中 `reverse_ssrc=0`。
  - 非零：接收；Windows 启动反向发送并返回非零 `reverse_ssrc`。
- 运行中切换反向开关时，Android 更新 CONNECT；Windows 重新生成/停止反向 SSRC，并在 ACK 中体现。
- Android 收到 `reverse_ssrc=0` 后必须停止反向播放并清空反向抖动缓冲。

### 6.6 状态机

**Windows 绑定状态**

```
Ready ──(合法 CONNECT)──> Busy
Busy  ──(4.5s 无 CONNECT)──> Ready
Busy  ──(异设备 CONNECT)──> Busy（静默忽略，不回 ACK）
```

| 状态 | 行为 |
|------|------|
| Ready | 监听 44043 并单播应答 DISCOVER_REQ（不再周期广播）；接受 CONNECT（合法即绑定并 ACK）；丢弃所有 RTP |
| Busy | 停止发现应答；只接受绑定设备的 CONNECT；只接受绑定源地址 + SSRC 的 RTP；异设备 CONNECT 静默丢弃 |

**Android 连接状态**

```
Idle ──(CONNECT)──> Connecting ──(ACK)──> Connected
Connected ──(3s 无 ACK)──> Reconnecting
Reconnecting ──(ACK)──> Connected
```

| 状态 | 行为 |
|------|------|
| Idle | 未连接；可发现/发起连接 |
| Connecting | 已发 CONNECT，等待 ACK；不发送正向 RTP |
| Connected | 发送正向 RTP；按 ACK 启动/停止反向接收；每秒 CONNECT |
| Reconnecting | 停止媒体；持续每秒 CONNECT；收到 ACK 后新 SSRC 重建 |

---

## 七、接收端抖动缓冲与播放

### 7.1 设计约束

1. **声卡播放头是唯一音频时钟**。但必须区分三个时间参考：RTP 媒体样本时间、接收端单调时钟（QPC/`Instant`）、声卡播放位置。三者通过平台层给出的设备进度建立可验证映射；不得用 `sleep` 或定时器决定播放/PLC/重同步。
2. 网络线程只负责收包、校验、插入抖动缓冲；不得在音频路径上阻塞等待播放。
3. Windows 使用独立解码线程 + 现有无锁 PCM 环；cpal 回调只搬运 PCM，不碰 Opus、不分配、不加锁。
4. Android 在 AudioTrack 写线程中直接拉取/解码/PLC；AudioTrack 的阻塞写入天然提供节拍。
5. 接收缓冲是“已收到但未播放”的音频水位；等待由水位表达。`jb.water_ms()` 是媒体跨度（含空洞），另以 `occupancy_ms()` / `contiguous_ms()` 分别记录真实占槽与连续可解码量。

### 7.2 参数

| 参数 | 值 | 说明 |
|------|----|------|
| `FRAME_MS` | 10 ms | 固定 |
| `FRAME_SAMPLES` | 480 | 48 kHz |
| `JITTER_START_MS` | 30 ms | 预缓冲硬下限（3 帧可解码；基准包后已知终点的中段洞由 PLC 补齐）；实际启动还要求水位达到本方向的启动目标 |
| `WATER_TARGET_MS` | 默认 120 ms（两方向各自） | 目标**总**水位（抖动缓冲 + PCM 环 + 声卡缓冲）。每个方向独立定值，**不要求两端同值**；运行时可在 Windows 托盘 / Android 高级设置“采集设置”调整，见 §7.10.1 |
| `WATER_TARGET_MIN_MS` / `WATER_TARGET_MAX_MS` | 80 / 600 ms | 运行时设置与环境变量覆盖值的允许区间，越界钳位 |
| `STEP_TRIM_GROWTH_MS` | 80 ms | 仅诊断：记录“单次 tick 增长超过该值”的次数，**不再作为裁剪判据** |
| `STEP_TRIM_EXCESS_MS` | 100 ms | 阶跃判据：总水位 > `target + 100` ms 且持续 `STEP_TRIM_HOLD_MS` |
| `STEP_TRIM_HOLD_MS` | 1500 ms | 必须持续超预算这么久才裁剪；90 ms 攒批/一次补齐不算积压 |
| `STEP_TRIM_MAX_PER_MIN` | 3 | 60 s 窗口内最多裁剪次数，超限只记录不裁剪 |
| `DECODE_LIMIT_MS` | 40 ms | 解码缓冲深度上限：到顶就暂停生产（生产节奏由声卡消费节奏约束） |
| `PLC_LEAD_MS` | 20 ms | 解码提交余量：PCM 环 `ring_ms <= 20` 才允许补 PLC；声卡缓冲不计入该判据 |
| `PLC_MAX_MS` | 120 ms | 阶跃裁剪（`pull_trim`）的连续 PLC 上限（12 帧） |
| `PLC_HOLE_MAX_MS` | 300 ms | 中段洞（`highest_ts > next_ts`，终点已知）的 PLC 上限（30 帧） |
| `PLC_HOLD_MS` | 120 ms | 尾部洞（终点未知）hold 上限（12 帧）；桌面端可用 `UDP2CAL_PLC_HOLD_MS` 覆盖，钳到 10–600 ms |
| `MAX_REORDER_PACKETS` | 64 | 编码包重排槽位 |
| `RESYNC_GAP_MS` | 200 ms | 触发重同步的时间戳跳变阈值（对应 `RESYNC_GAP_SAMPLES = 9600` 样本，按样本严格 `>` 比较；`9600` 不触发、`9601` 触发并走非整帧分支） |
| `RESAMPLE_MAX_ADJUST` | ±0.005 | 重采样比率微调上限（±0.5%） |
| `RATIO_SLEW_STEP` | 0.0001 | 单次比率步进（按真实 `dt_ms / FRAME_MS` 缩放，约 1%/s；5 ms 间隔为 0.5×步进，不取 `max(1.0)`） |
| `PI_KP_PER_MS` | 0.00002 | 反馈比例增益：每 1 ms 长期水位偏差给 20 ppm（1 音分=578 ppm） |
| `PI_TI_S` | 180 s | 积分时间常数；配合 KP 得到 ζ≈0.67 的慢环，只修长期残差 |
| `PI_INTEGRAL_MAX` | 0.001 | 积分项权限（±1000 ppm），限住长饱和后的余振 |
| `PI_MIN_UPDATE_MS` | 5 ms | 单次评估的最小时间跨度；更密的调用只累计时间 |
| `WATER_SMOOTH_TAU_MS` | 4000 ms | 水位一阶低通时间常数：90 ms 攒批衰减约 20 倍，只留长期均值 |
| `RATE_WINDOW_S` / `RATE_BUCKETS` | 30 s / 30 | 设备时钟估计窗与桶数（每桶 1 s；每桶只取该桶**首个**设备进度/QPC 观测点，再对最近 ≤30 个点整体做最小二乘） |
| `RATE_MIN_BUCKETS` | 6 | 起算所需最少桶数（没攒够宁可不出估计） |
| `RATE_OBS_GAP_RESET_S` | 3.0 s | 相邻有进展观测间隔超过 3 s（暂停/休眠/时间轴断裂）时整窗 reset，并以当前观测重建基准 |
| `RATE_JUMP_MAX_SAMPLES` | 96000（2 s） | 设备帧单次跳变上限：超过即判时间线被重建，整窗作废 |
| `RATE_FEEDFORWARD_MAX` | ±0.02 | 设备时钟前馈钳位（±2%：超出说明不是钟差） |
| `MAX_UDP_DATAGRAM` | 65535 字节 | 主/发现 UDP 接收缓冲上限（覆盖最大 UDP 数据报，避免 `WSAEMSGSIZE` 打瘫接收循环） |

> UDP2CAL v1.3.0 起删除了 `JITTER_TARGET_MS`（被 `WATER_TARGET_MS` 取代，口径并入声卡缓冲）、
> `JITTER_HIGH_MS`/`JITTER_LOW_MS`（从未被读）、全部 `SLIP_*` 与
> `RATIO_DEADBAND_MS`/`RATIO_FULL_MS`（离散丢/插已整个删除）。

### 7.3 数据结构

每个方向一个抖动缓冲实例：

```text
JitterBuffer {
    slots: [PacketSlot; 64]       // 按扩展序列号/时间戳存放
    next_seq: u64                 // 下一个应播放的扩展序列号
    next_ts: u64                  // 下一个应播放的扩展时间戳（48 kHz）
    highest_seq: u64              // 已见最大扩展序列号
    highest_ts: u64               // 已见最大扩展时间戳
    started: bool                 // 是否已建立基准
    playing: bool                 // 是否已进入 PLAYING
    plc_run: u32                  // 中段洞连续 PLC 帧数（hold 不计入）
    hold: Idle | Active { left, credit } | TimedOut { credit }  // 尾部洞 hold；Active 期间不推进 next_ts，credit 记录已输出的 hold 帧
    stats: ...                    // 含 seq_realign、plc_frames、hold_frames（PLC 总数中 hold 的部分）
}
```

`PacketSlot` 至少保存：扩展序列号、扩展时间戳、负载长度、负载字节（最大 1275）、有效标志、到达顺序（可选）。

`HoldState` 的 `Active { left, credit }` 与 `TimedOut { credit }` 共同保存“已输出但尚未由时间线推进结算”的 hold 帧数：超时后仍保留已输出计数；真实包恢复时按 `min(credit, gap_frames)` 抵扣时间线（并 `invalidate_slots_before` 失效被跳过的槽位、同步占用统计），避免对同一段缺口再补一次 PLC。

### 7.4 插入算法

网络线程收到 RTP 后：

```text
1. 校验并解析 RTP 版本、P/X/CC、PT、长度、SSRC、源地址。
2. 若尚未 started：
     用首包的 seq/timestamp 建立扩展时间线基准；存包并返回。
3. 扩展 seq/ts：用相对 highest_seq/highest_ts 的有符号差值处理 16/32 位回绕。
4. 若 ext_ts < next_ts：丢弃并计迟到；播放时间线不得回退。
5. 仅对未来包检查时间戳相位：
     ext_ts >= next_ts 且 ext_ts % 480 != next_ts % 480
       -> 按 §7.7 重同步到该包；
     迟到包必须在此之前丢弃，不能借相位差触发二次重同步。
6. slots 中已存在同一 ext_ts -> 丢弃并计重复。
7. 序号滞后（断流 / DTX 恢复）：
     若 ext_seq < next_seq：
         说明发送端发生过"时间戳前进、序号不占号"的断点（ACK 中断 / DTX），
         或断流跨过了 i16 差值边界（>32767 个包 ≈ 5.4 分钟）。
         此时**不重建缓冲**：时间戳合法且未重复就照常入槽，并保持 next_seq 不动；
         仅当槽内没有比该包更晚时间戳的待播包时计 seq_realign（普通乱序/重排不计）；
         恢复包按时间戳播放。
8. 若 M=1 且时间戳向前跳变超过 RESYNC_GAP_MS：按 §7.7 重同步。
9. 若 M=0 且时间戳跳过重排窗口：连续远跳按 §7.7 规则决定丢弃或重同步；普通窗口溢出只丢弃并计数。
10. 将包拷入 slot；更新 highest_seq/highest_ts。
11. 唤醒播放/解码线程。
```

注意：

- 扩展序号超出重排窗口（`ext_seq ≥ next_seq + 64`）且时间戳相位正常的包只丢弃并计 `overflow`，**不得重同步**（会连带丢掉已缓冲的约 640 ms 音频）。非整帧相位重同步只作用于未迟到的未来包，见步 4 与 §7.7。本步内，只有 `M=1` 且跳变超过 `RESYNC_GAP_MS` 的包，或连续 3 个 `M=0` 的 640 ms 远跳包，才重建。
- 非 `M=1`、帧对齐、`ext_ts - next_ts > 64 × 480`（640 ms）的包：单包丢弃并计 `overflow`（防止伪造包把水位钉在高位）；连续第 3 个视为 marker 丢失的合法断流或播放头冻结，按 §7.7 以该包重同步。该启发式允许伪造者连发 3 个远跳触发一次重同步（与 `M=1` 重同步同级）；单个 `M=0` 帧对齐包不会拉高 `highest_ts`/水位，也不会被当成音频播放。
- 时间戳是播放顺序与槽内重复检测的权威；序列号用于序号跨度、丢包估计与断点诊断。**真正迟到的包先按 `ext_ts < next_ts` 丢弃，不得回退播放头；帧相位检查只处理 `ext_ts >= next_ts` 的未来包**。序号落后于 `next_seq` 而时间戳合法且未重复时，结论是"发生了断点"，不是"包迟到"；此时正常入槽并计 `seq_realign`。
- 不得在插入路径上调用 Opus 解码。

### 7.5 播放算法

播放线程（Android 的 AudioTrack 写线程，或 Windows 的解码线程）循环：

```text
ring_ms = PCM 环中已解码但尚未被声卡取走的毫秒数
           // Android 无独立 PCM 环：用 written − playbackHead 作为同一口径
pipe_ms = ring_ms + 声卡已接手但尚未播完的毫秒数    // = 可听点之前压着的全部媒体量

if (!started) return 等待;

if (!playing):
    if 可解码帧数 >= JITTER_START_MS / 10 且 jb.water_ms >= start_ms:
        # 队首空洞可跳过；基准包后已知终点的中段洞由 PLC 补齐，不要求 3 帧连续
        playing = true
    else:
        return 等待;                   # 未 started 或刚 reset（highest_ts < next_ts）时 water_ms 为 0

if slot[next_ts] 存在:
    if ring_ms >= DECODE_LIMIT_MS:      # 解码缓冲已到上限，先把数据放掉
        return 等待;                    # 开门的是声卡的消费节奏，不是定时器
    decode(slot.payload) -> PCM
    remove slot
    next_seq = max(next_seq, slot.seq + 1)   # 只反映真实收到的包
    next_ts  += 480
    plc_run = 0
    hold = Idle
    return PCM

if ring_ms > PLC_LEAD_MS:               # 还有提交余量，继续等
    return 等待

ts = next_ts
if highest_ts > next_ts:                # 中段洞：缺帧后已有真包，终点已知
    # 若此前尾部 hold 已输出 held 帧（含超时后的 credit）：先按
    # min(credit, gap_frames) 抵扣时间线并失效被跳过槽位（invalidate_slots_before），
    # 使 hold 已播放时长不被重复补 PLC；抵扣后若 next_ts 正好落在真实包上，
    # 直接消费该包（不要求 highest_ts == next_ts）。
    hold = Idle
    next_ts += 480
    if plc_run < PLC_HOLE_MAX_MS / 10:  # 上限 30 帧（300 ms）
        pcm = opus_plc_10ms(); plc_run += 1
    else:
        pcm = silence_10ms()
    return pcm

# 尾部洞：后面没有真包，终点未知。hold 期间 PLC 只消费、不推进时间线
if hold == Idle:
    hold = Active { left: PLC_HOLD_MS / 10, credit: 0 }   # 默认 12 帧
if hold == Active { left: n > 0, credit }:
    hold = Active { left: n - 1, credit: credit + 1 }
    return opus_plc_10ms()              # 迟到包在倒计时内到达 → 下一轮直接播出
# Active{left: 0} 或已 TimedOut
hold = TimedOut { credit }              # 保留已输出 hold 帧计数，等恢复时抵扣
next_ts += 480
return silence_10ms()                   # 消费侧接 10 ms 淡出
```

关键点：

- `next_ts` 是“下一个要输出的 10 ms 帧”的 RTP 时间戳；它只有一个用途：索引槽位。
- **不存在播放头时间戳**。旧实现的 `playhead_ts`（设备帧→48 kHz 媒体帧的换算 + 偏移记账）
  已被整条删除：`playback − callback` 换算出的设备帧从不参与播放判定，只用于上报声卡延迟。
- 两个判据都是水位：`ring_ms` 决定“现在该不该生产下一帧”（生产节奏跟声卡走），
  `ring_ms <= PLC_LEAD_MS` 决定“这一帧还来不来得及”（要不要补 PLC）。设备缓冲是提交余量，
  不能计入 PLC 判据：声卡缓冲再深，也不能证明 PCM 环里还有可提交的数据。
- **缺口分支有两种推进语义，消费侧不得假设 `Pull::Plc` 一定推进时间线**：
  - 中段洞（`highest_ts > next_ts`）：洞的终点已知，PLC/静音都按帧推进，
    PLC 上限 `PLC_HOLE_MAX_MS`（30 帧）。
  - 尾部洞（`highest_ts <= next_ts`）：终点未知，hold 期内返回 PLC 但 `next_ts` 不动；
    倒计时耗尽才推进一帧并转 `Pull::Silence`。迟到包在倒计时内到达 `next_ts` 时
    下一轮 pull 直接取出，内容无损；损失上界因此是 `H`（默认 120 ms）。
- 尾部 hold 已输出的帧数只记入 `HoldState.credit`（`Active`/`TimedOut` 都保留）；
  后续 `pull`/`pull_trim` 每推进一帧时间线消耗一帧 credit（耗尽后 hold 复位 `Idle`），
  真实包恢复时按 `min(credit, gap_frames)` 抵扣时间线并同步失效过期槽位，避免重复 PLC。
- 有真实包到达但 `next_ts` 已经越过它：按迟到丢弃；不得回退 `next_ts`。
- `jb.water_ms()` 在未 started 或刚 reset（`highest_ts < next_ts`）时返回 0，不得给出“1 帧=10 ms”的虚假水位（§7.10）。
- `PLC_LEAD_MS` 是“下一次向设备提交 PCM 的最后时刻”，不是“可听点还剩多少”。
  Windows 的 `ring_ms` 只统计 PCM 环；Android 的 AudioTrack 阻塞写没有独立环，
  用 `written − playbackHead` 作为同一口径（它反映尚未被混音器消费的提交量）。
- `hold_frames` 是 `plc_frames` 中 hold 期的子集，仅用于诊断；`plc_run` 仍是
  “推进时间线的连续 PLC”计数，hold 不参与。

### 7.6 状态机

```
IDLE
  │ 收到第一个合法 RTP
  ▼
PREBUFFER ──(可解码 >= 3 帧且水位 >= start_ms；已知终点洞由 PLC 补齐)──> PLAYING
  ▲                              │
  │                              ├─ 下一帧缺失，但 ring_ms > PLC_LEAD_MS
  │                              │     └─> GAP（等待，不消耗媒体时间）
  │                              │
  │                              ├─ next_ts 缺失且 ring_ms <= PLC_LEAD_MS
  │                              │     ├─ highest_ts > next_ts（中段洞，终点已知）
  │                              │     │     └─> PLC（最多 30 帧）→ 之后静音
  │                              │     └─ 否则（尾部洞，终点未知）
  │                              │           └─> hold（PLC 不推进，最多 12 帧）→ 静音
  │                              │
  │                              ├─ M=1 且 gap_samples > 9600
  │                              │     └─> RESYNC
  │                              │
  │                              └─ 时间戳非整帧（§7.7）
  │                                    └─> RESYNC
  │
  └────────────────────────────── RESYNC（清空、重置、重新预缓冲）
```

- `GAP` 不是定时器状态：只要 PCM 环里还压着超过 `PLC_LEAD_MS` 的已解码数据，就继续等；
  设备缓冲不参与这个判据。
- `PLC` 由 **PCM 环见底**（`ring_ms <= PLC_LEAD_MS`）触发，不是由时钟触发。
  中段洞（`highest_ts > next_ts`）按帧推进，`plc_run` 达到 30（300 ms）后输出静音；
  尾部洞（`highest_ts <= next_ts`）先 hold：PLC 帧照常输出但播放头不动，最多 H 帧
  （默认 12 帧 / 120 ms），迟到的包仍可无损接回；倒计时耗尽才推进一帧并转静音。
  两种路径都保持 `PLAYING`，直到真实包恢复。
- 真实包恢复且满足 §7.7 的任一触发条件：进入 `RESYNC`；否则直接继续 `PLAYING`，`plc_run=0`、
  hold 状态复位。
- `stats.hold_frames` 记录尾部洞 hold 的填充帧（是 `stats.plc_frames` 的子集）；
  诊断日志据此区分“hold”与“普通 PLC”。

### 7.7 启动与重同步

**启动**

- 首包建立基准；不要求首包序列号是某个固定值。
- 启动必须同时满足：连续可解码 ≥ 3 帧（30 ms）**且**媒体跨度水位 ≥ `start_ms`。两端都在会话开始时把 `start_ms` 设为本方向的当前目标（默认 120 ms，可现场调整），所以不存在“30 ms 先播、再用 24 秒慢慢爬到目标值”的过程；`JITTER_START_MS` 只是硬下限。
- `start_ms` 每个方向独立，可取 [30, 当前目标]；当前实现取目标值，以一次可闻的启动等待换取稳态不欠载。运行中调整目标时，`start_ms` 同步更新，供下次起流/重同步使用。
- 若首包丢失，以第一个收到的包为基准；不得无限等待“第 0 帧”。
- Windows cpal 回调在预缓冲完成前输出静音；播放进度由回调侧的 `played_frames` 表达，并通过 `OutputCallbackInfo::timestamp().playback`（WASAPI `IAudioClock::GetPosition` + QPC）建立设备进度映射。
- Android 的 AudioTrack 只需 2 帧（20 ms）硬件缓冲并启用 low-latency 通路；这 2 帧是输出缓冲，不是应用层无限队列（实际分配容量由系统决定，Android 17 在部分路由下可放大到 245 ms，因此必须显式设置起播阈值，见 §7.12）。

**重同步**

触发条件（按样本精确比较，`RESYNC_GAP_SAMPLES = RESYNC_GAP_MS × 48000 / 1000 = 9600`，严格 `>`）：

- `M=1` 且 `gap_samples = ext_ts - next_ts > 9600`（即 200 ms；恰为 9600 不触发；9601–9647 触发后因非整帧走下面的相位分支；对齐的 10080 样本 = 210 ms 走 `M=1` 分支）；
- 或连续 3 个 `M=0`、帧对齐、`ext_ts - next_ts > 640 ms` 的远跳（§7.4 注意）；
- 或时间戳非整帧：`ext_ts % 480 ≠ next_ts % 480`（发送端按墙钟补缺口会出现 35 ms 这类跳变，播放头只按 ±480 前进，必然永久失配）；
- 或发送端 SSRC 变化（由控制面触发）。

判定顺序：先按 `ext_ts < next_ts` 丢弃迟到包，再检查非整帧相位与 `M=1` 阈值；迟到包不得借相位差触发二次重同步。

动作：

1. 清空 slots；
2. 重置 `next_seq/next_ts/highest_*`；
3. 重置 Opus 解码器和 PLC 状态；
4. 清空 PCM 环（`flush`）、重采样器相位与历史、解码器 PLC 状态；
5. 复位漂移控制器与速率估计器（`highest_ts` 重建基准，旧观测不再有意义）；
6. 回到 `PREBUFFER`，满足起播条件（至少 3 帧可解码且水位达到 `start_ms`；已知终点的中段洞由 PLC 补齐）后恢复 PLAYING。

### 7.8 PLC 规则

- 使用 Opus 解码器的 PLC 接口；每次请求 **10 ms / 480 采样**。
- 不得一次请求 120 ms（5760 采样）后当成一帧播放。
- **中段洞**（`highest_ts > next_ts`，洞后已有真包）：PLC 按帧推进时间线，
  上限 `PLC_HOLE_MAX_MS`（30 帧 / 300 ms）；到顶后输出静音但继续按帧推进。
- **尾部洞**（`highest_ts <= next_ts`，终点未知）：hold 倒计时，PLC **不推进**
  `next_ts`，上限 H = `PLC_HOLD_MS`（默认 12 帧 / 120 ms；桌面端可用
  `UDP2CAL_PLC_HOLD_MS` 覆盖，钳到 10–600 ms）。迟到的包在倒计时内到达
  `ts == next_ts` 时，下一轮 pull 直接播出，内容无损；倒计时耗尽则判阻塞：
  推进一帧、转静音，已越过部分视为损失（上界 H）。
- `plc_run` 只统计**推进时间线**的连续 PLC（中段洞）；hold 不改变它。
  `stats.hold_frames` 单独统计 hold 填充帧（包含在 `stats.plc_frames` 内）。
- PLC→静音的接缝由消费侧做一帧 10 ms 线性淡出（从上一块最后写出的样本到 0）；
  解码失败补零与本地空闲静音不走淡出。
- 真实包到达或重同步时，`plc_run=0`、hold 状态复位。
- Opus 解码失败按丢包处理：丢弃该包，水位见底后 PLC。
- PLC 不得由网络线程、定时器或“超过 N 毫秒没收到包”的计时器触发；
  尾部洞 hold 的倒计时单位是**填充帧 / 消费节拍**，不是墙钟。
- PLC 输出必须进入与真实 PCM 相同的输出路径，参与水位统计。

### 7.9 漂移校正：设备钟差走慢环，网络抖动不进入音高

必须区分三个时间参考，并为它们建立**可验证的映射**：

| 时间参考 | 来源 | 用途 |
|---------|------|------|
| RTP 媒体样本时间 | 包头 timestamp（48 kHz） | 槽位索引、可听点、媒体缺口 |
| 接收端单调时钟 | Windows QPC / `Instant`；Android `System.nanoTime()` | 日志、超时、估计器的时间轴 |
| 声卡设备进度 | Windows `IAudioClock::GetPosition`（cpal 已把位置与 QPC 放进 `OutputCallbackInfo::timestamp().playback`）；Android `AudioTrack.getPlaybackHeadPosition()`（不可用时用 `written − playbackHead`） | 反馈计时、设备钟差前馈 |

**反馈支路（只修长期残差）**

```text
water_slow = 低通(water_ms, τ = WATER_SMOOTH_TAU_MS = 4 s)
err        = water_slow − WATER_TARGET_MS
p          = clamp(err × PI_KP_PER_MS, ±RESAMPLE_MAX_ADJUST)
i_next     = clamp(i + (PI_KP_PER_MS / PI_TI_S) × err × dt_s, ±PI_INTEGRAL_MAX)
             抗饱和：p+i 已到钳位且 err 与 i 同号时不累加
Δu         = 限速后的 clamp(p + i, ±RESAMPLE_MAX_ADJUST)
             单次限速 RATIO_SLEW_STEP × (dt/10ms)      # 约 1%/s
```

- 4 s 低通是这里的关键：90 ms 的攒批在低通后只剩约 1/20，PI 看到的是长期均值，
  不会每次网络成批到达就调制音高。
- `PI_KP_PER_MS = 0.00002`、`PI_TI_S = 180 s`、`PI_INTEGRAL_MAX = 0.001`：
  增益刻意小、积分权限只 ±1000 ppm。主频差已由前馈拿走，反馈不需要也不允许
  去追每一次网络抖动。
- 反馈计时用**设备已消费帧数**而不是媒体样本数：断流时媒体时间不前进，用它计时会冻结积分。
- **反馈必须门控在"真的在出声"上**（`jitter.is_playing()`，且未断流）：预缓冲阶段
  水位必然低于目标，照常喂 PI 会把积分压到 `-PI_INTEGRAL_MAX` 的负饱和；开播后
  只能按 `ki·|err|`（err=-110 ms 时约 12 ppm/s）慢慢退，稳态水位因此被顶在目标
  之上 10–30 ms 长达数分钟。现场日志指纹：开播瞬间 `反馈 -1100ppm`，之后
  -457 → -294 → +21 → +65 缓慢爬升。门控后积分从 0 起算，开播即收敛。
  两端实现一致：Windows `windows/src/session/audio.rs` 解码线程、Android
  `ReverseLink.kt` 反向播放循环都用 `!rtpIdle && jitter.is_playing()`。
- `dt < PI_MIN_UPDATE_MS`（5 ms）的调用只累计时间，不评估。
- 反馈输出仍要经过最终钳位 `±RESAMPLE_MAX_ADJUST`（±0.5%），见下面的合成式。

**前馈支路（设备钟差估计器）**

- 观测对是 `(设备累计帧, 该帧对应的 QPC/单调时刻)`，**不是** RTP 到达时刻。
  Windows 由音频回调在读取 `IAudioClock` 时间戳的同一刻写入；Android 用播放头与
  `System.nanoTime()`。这样测到的是“声卡设备时钟相对本机单调钟”的频差。
- 每 1 s 取一个点，最近 30 个点做最小二乘，得到设备帧/秒斜率。
- 相邻**有进展**的观测间隔超过 `RATE_OBS_GAP_RESET_S = 3.0 s`（暂停/休眠/时间轴断裂）时整窗 reset，并以当前观测重建基准，避免把断档两端硬拟合出一段假斜率。
- `ratio_err = slope / device_rate − 1`（`device_rate` = 设备标称采样率（优先 48 kHz；不支持时取设备最大率，常见 44.1 kHz）；用 48000 会把 44.1 kHz 设备误判成 −8.125%（随后被 ±2% 前馈钳位吃掉）的钟差）；`ff = clamp(−ratio_err, ±RATE_FEEDFORWARD_MAX)`。
  设备时钟偏快 → `ff` 为负 → 重采样比率变小 → 每输入帧产出更多设备帧。
- 桶数不足 `RATE_MIN_BUCKETS`（6）时**不发布**估计（宁可用 0，也不用噪声）；
  设备帧跳变超过 `RATE_JUMP_MAX_SAMPLES`（2 s）时整窗作废。
- 该估计器只使用设备进度，不读取任何“包到达”信息，所以网络攒批/乱序不会进入前馈。

**合成**

```text
adjust = clamp(ff + Δu, ±RESAMPLE_MAX_ADJUST)
ratio  = 源采样率/设备采样率 × (1 + adjust)
```

- 前馈管频率（晶振差、温度漂移），反馈只修前馈剩余的低频相位偏差；两条支路
  各自钳位后仍要在合成处再钳一次，诊断里看到的 `adjust_ppm` 才是真正下发的值。
- 没有任何需要“记住偏移”的机制：没有 `timestamp_offset`、没有
  `note_ratio_correction`、没有 `note_pcm_correction`。
- 逐样本丢/插（`SLIP_*`）仍然不存在：比率是连续量，±0.5% 的吞吐等于每秒 5 ms
  水位差，足够覆盖真实晶振；真正的阶跃交给 §7.10.2。

### 7.10 水位口径与可听点换算

**控制用的总水位**：

```text
water_ms    = jb.water_ms() + pipe_ms          # Windows 接收侧（pipe_ms 见下）
jb.water_ms = 0                                        # 未 started 或刚 reset（highest_ts < next_ts）
            = ((jb.highest_ts() − jb.next_ts()) / 480 + 1) × 10   # 上限 64 帧
ring_ms     = ceil(环内已解码帧数 × 1000 / device_rate)
pipe_ms     = ceil((ring_frames + device_latency_frames) × 1000 / device_rate)
device_latency_ms = cpal 写入后在途量 = buffered_before + 本回调 need_frames + stream_latency
            （= playback − callback + 本批时长；`buffered_before` 为该回调开始前设备队列，
              因此 `played_after − device_latency_post` 等于回调开始时的可听位置）
```

`ring_ms` / `pipe_ms` / `device_latency_ms` 的换算统一使用**向上取整**（`frames_to_ms_ceil`），使 `DECODE_LIMIT_MS=40` 与 `PLC_LEAD_MS=20` 成为实际时长上界，而不是被截断后多出不足 1 ms。
`WaterSnapshot` 在 `jb.pull` **之前**的同一时刻同时取 `jb.water_ms()`、`ring_frames`、`dev_frames`，避免 `pull` 后读水位少算一帧（10 ms）。

`jb.water_ms()` 是**媒体跨度**：它包含空洞与尚未到达的帧，不等于“真实可解码音频”。
因此另有两个只读诊断量：

```text
jb.occupancy_ms    = 实际占用槽位数 × 10          # 真实已收到的帧
jb.contiguous_ms   = 从 next_ts 起连续可解码的帧 × 10
```

- PI 的 `err` 用 `water_ms`：空洞最终会被 PLC/重同步消费掉，控制目标应覆盖整条媒体时间线。
- 阶跃判据用 `occupancy_ms`（见 §7.10.2）：只有真实占槽的积压才值得裁剪，媒体空洞不应触发裁剪。
- `contiguous_ms` 用于启动与诊断，回答“现在到底能连续解出多少音频”。

| 判据 | 用途 |
|------|------|
| `water_ms` vs `WATER_TARGET_MS` | PI 的 `err`（唯一控制目标） |
| `ring_ms <= PLC_LEAD_MS` | 解码提交余量见底 → 允许补 PLC（设备缓冲不计入） |
| `ring_ms >= DECODE_LIMIT_MS` | 解码缓冲到上限 → 暂停生产 |
| `occupancy_ms + pipe_ms` | 阶跃吸收的积压判据 |

`device_latency_ms` 由 Windows 音频回调按**写入后**口径发布：`buffered_before + 本回调 need_frames + stream_latency`（等价于 cpal `playback − callback` 再加本批时长；`stream_latency` 为回调事件延迟）。这样 `played_after − device_latency_post` 正好等于回调开始时的可听位置，且 `ring + device_latency` 在“数据从环搬进驱动”这一步守恒。Windows 总水位按 `jb.water_ms() + pipe_ms` 计算（`pipe_ms = ceil((ring_frames + device_latency_frames) × 1000 / device_rate)`，一次向上取整）；`LATENCY_MS` 仅在查到 `audible_ts` 的到达记录时更新（查不到时跳过本次估算、保持上次值，不伪造 0），声卡延迟（`DecodeSnapshot::device_ms`）每轮按 `aw.device_latency_ms()` 发布（无采样时可为 0）。Android 没有等价的独立 PCM 环，`ring_ms` 用 `written − playbackHead`，设备延迟按 0 处理，避免同一段缓冲被计算两次。

**欠载（`underrun`）与 FEC 统计口径**：
- `underrun` 只在解码线程处于**活跃播放**（`playback_active`，即已进入 PLAYING 且正在出声）时累计；空闲、预缓冲或停止期间音频回调补静音不计入。
- `FEC_FRAMES` 只统计真实携带 LBRR 且 `decode_fec` 成功、且上一包不是 CELT-only 的帧；无 LBRR 的包调用 `decode_fec` 会由 libopus 退化成 PLC 并同样返回 480，不得计入 FEC。`decode` 失败、`decode_fec` 失败或 PLC 之后，上一包模式记为未知并保守不计 FEC，直到下一次成功 `decode` 恢复模式记录。

**可听点对应的媒体时间戳**（只用于总延迟估算与日志）：

```text
queued_media = (ring_frames + device_latency_post_frames) × current_ratio()
audible_ts   = jb.next_ts() − queued_media
audible      = played_after − device_latency_post      # 回调侧可听位置
total_latency = now − arrival_of(audible_ts)          # = now − arrival(audible_ts)，不再额外加 device_latency
```

`audible_ts` 已经减掉了 PCM 环与声卡缓冲，`now − arrival(audible_ts)` 就是“这个样本从
到达到现在被听到”的完整接收端延迟。再加一次 `device_latency` 会把声卡缓冲重复计算。
发送端采集/编码/排队与网络传输不在这个数字里，必须另行打点。

**为什么不再需要双向换算**

旧实现要从设备帧反算播放头（`base_ts + floor(played×48000/device_rate) + offset`），
每次比率调整都要补偏移。现在播放判定只用水位，`played_frames`/设备位置只用于
计时与前馈估计，换算链与偏移记账整条消失。

绝对精度仍需**实测校准一次**（见 [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md)），
校准值只作为日志/展示的修正量，不参与水位控制。

### 7.10.1 为什么两端默认是 120 ms（历史 260/150/80/200，以及它为什么会被环境改变）

这个数**不是算出来的**，而是由网络环境决定的：它要盖住「一次断供有多深」，而断供深度
只取决于链路环境（Wi-Fi 省电、AP 缓冲、手机扫描），不是协议能拍的常数。换环境就要重新
定值——这一点 v1.3.0 与 v1.4.0 相同，变的是环境。

**v1.3.0 的 260 ms 从哪来**：P0 实机打点（当时版本用 `UDP2CAL_ASRC_DIAG=20`，每轮 300 s，
Android 发送端 + Wi-Fi + VB-Cable）发现网络**周期性断供**：

| 观测量 | 实测值 |
|--------|--------|
| 长期到达率 | 99.99 帧/s（发送端节拍无锅） |
| 单次到位 ≥6 帧的突发 | 中位 **9 帧 = 90 ms**，约每 1.2 s 一次 |
| 更大幅度的断供→补齐 | 每隔几十秒一次 ~200 ms（断供期只有 PLC 顶着，随后十几帧一起到） |
| 时钟差（前馈） | 中位 4 ppm，`σ` 中位 13 ppm（两端晶振几乎一样） |
| 发送端整形 | 已是 10 ms 网格（`CaptureService.sendFrames`），不是发送端攒批 |

关键约束是**排水速度**：比率微调上限 `RESAMPLE_MAX_ADJUST = ±0.005`，即 5 ms/s，
排掉 200 ms 富余要 40 s，这 40 s 里偏差一直贴着钳位（≈±8.6 音分），听感就是变调。
所以目标水位必须**全量吸收**断供幅度，而不是靠比率慢慢排——这才是 260 ms 的唯一理由：
它不是「想要的延迟」，而是「比率排不动的部分必须一次性预留在缓冲里」。
v1.3.0 三轮实测（尚未关扫描的环境）：

| 目标水位 | 实测 `water_ms` | PLC | `adjust` 中位 | 贴 ±0.5% 钳位 |
|---------|----------------|-----|--------------|--------------|
| 70 ms | 120–306（中位 179） | 3–8 次/分 | **+3684 ppm** | 7.1% |
| 210 ms | 中位 233，尖峰 500 | 1.7 次/分 | +1096 ppm | 15.1% |
| **260 ms** | **中位 275–277，max 328–490**（随网络波动） | **0.4–1.1 次/分** | **−46…+517 ppm** | **0%** |

目标设低了 PI 会永久顶满 +0.5%（一个 3–9 音分的常年在调），水位不收敛而是"慢锯"；
260 ms 时反馈量回到 0 附近、不再长期贴钳位，PLC 降到约 1 分钟一次（好时段可到 25 分钟一次）。
网络本身会波动：同一配置重跑一次，水位中位仍在 275–284 ms，但最大尖峰会在 328–490 ms
之间变（断供幅度变了）。

**v1.4.0 为什么可以降到 150 ms**：v1.4.0 把「环境前提」写进了发布流程——先关掉 vivo 全频段
扫描（`adb shell pm disable-user --user 0 com.vivo.multinlp`，见 `CHANGELOG.md` v1.4.0 的
A1 条目）。该扫描每 60–120 s 占用无线 1.85 s，会造成双向 600–1100 ms 停摆，正是 v1.3.0
必须预留水位的那档断供。关掉之后 4 次长跑里 **0 次 >200 ms**，稳态最大空档只有 **68–90 ms**
（就是 AP 成批交付那一档）。按安全系数 1.6 取 `68–90 × 1.6 ≈ 140 ms`，落到 10 ms 网格即
**150 ms**：

| 组成 | 值 | 说明 |
|------|-----|------|
| 解码 / PCM 环 | 44 ms | 被 `DECODE_LIMIT_MS = 40` 钉住：门开一帧 → 49，再排空 |
| 声卡缓冲 | ≈10 ms | VB-Cable 无 playback 时间戳时可能为 0 |
| 抖动缓冲余量 | ≈96 ms | 覆盖 68–90 ms 的稳态空档并留一点头寸 |
| **合计（目标总水位）** | **150 ms** | 比 v1.3.0 低 110 ms |

原来靠水位预留的那部分（每隔几十秒一次的 ~200 ms 台阶）改由 §7.10.2 的**阶跃吸收**当场
吃掉：台阶到达时直接前移时间线，而不是让 PI 顶 40 s 钳位。

**v1.5.1 为什么 PC 正向降到 80 ms**：同一条链路、双目标实测（docs/LATENCY_CALIBRATION.md
§5.2）显示目标 80 → 总延迟 83–99 ms 且 `PLC=0`（稳态空档 68–90 ms 的链路，`迟到=0` 说明
没有实质断供穿过缓冲）。随之 PC 正向默认降到 **80 ms**（恰为下限 `WATER_TARGET_MIN_MS`，
也是 `PLC_LEAD_MS + DECODE_LIMIT_MS = 60` 之上的安全点）。代价要写明：同一链路 >100 ms 级
到达停顿，目标 150 时是 1–3 帧 PLC，目标 80 时会变成 7–10 帧。**反向（Android 接收）未按
80 重测且空档更深，当时仍取 150**——两方向独立定值，这正是 PC 抬下去而 Android 不动的理由。

**2026-11-13 复测：为什么回到 200 ms（稳定性优先）**：Android→Windows 单向 pktmon 抓包
（`--comp all`，180 s，18,056 个 RTP 包，100.0 pps，无丢包）记录到 Wi-Fi/AP 把 10 个
10 ms 包扣住 **99 ms** 后一次性交付；同一链路另一次 180 s 复测在关闭 PC 网卡省电后仍有
109 ms 的 11 包攒批。802.11ax + 手机屏幕常亮后 >100 ms 事件消失，剩余最大空档 **82.9 ms**
（手机 `WifiScanner: onFullResults` 全扫描，应用 PLC +12 帧）。按目标 80 ms 含声卡约
39 ms 计算，真正能等网络的只有 ~41 ms，99 ms 空档必然打成 7–9 帧 PLC；150 ms 是下限，
160–165 ms 才稳。20 ms 帧只把 10 包变 5 包，扣包仍按时间发生；FEC 需要下一包先在缓冲，
NACK/WSOLA/双流同样受“数据必须在播放头前到”的约束，均不能消除这段等待。因此两端默认
目标统一改为 **200 ms**，把“不断音”放在“低延迟”之前；100 ms 总延迟只在没有 100 ms 级
扣包的干净链路上才可能。

**2026-12-08 2.4 GHz 复测：默认回到 120 ms**：在 vivo V2463A ↔ PC（MediaTek MT7925，2.4 GHz
信道 10，空口干净）上每档 4 min 实测：目标 200 ms → 总延迟 227 ms（PLC 0）；**120 ms →
128 ms（PLC 1.5 次/分）**；80 ms → 92 ms（PLC 5.0 次/分，缓冲已压在 `PLC_LEAD_MS` 上）。
故两端默认改为 **120 ms**。同轮定下音频默认参数：384 kbps CBR + `complexity=10` + 带内 FEC
（`packet_loss=5`）；2026-12-25 起 Android 默认码率/复杂度回调为 **128 kbps / `complexity=3`**，FEC 与水位不变。完整数据、方法与 `tools/probe` 复现说明见
[LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) §5.3。

**运行时调整（两端都有 UI，互不影响）**：默认取 `WATER_TARGET_MS = 120`（每个方向独立）。
两端都提供 80 / 120 / 160 / 200 / 300 ms 五档，允许区间仍为
`WATER_TARGET_MIN_MS = 80` ～ `WATER_TARGET_MAX_MS = 600`，越界钳位：

- **Windows（PC 正向）**：托盘右键“预期延迟”子菜单，写入注册表
  `HKCU\Software\UDP2CAL\water_target_ms` 并立即生效（`Session` 原子值 → 解码线程
  `DriftController::set_target()`）。注册表值为 0（未设置）时回退环境变量
  `UDP2CAL_WATER_TARGET_MS` / 默认 120；该环境变量仍保留作现场调试入口。
- **Android（反向接收）**：高级设置 → 采集设置“预期延迟”滑块，写入 SharedPreferences 并经
  `ProtocolNative.dcSetTargetMs` 立即生效；服务常驻时每次起流也会重新读取当前设置。
- 目标经 `DriftController::with_target()` / `set_target()` 注入，PI 的 `err` 仍只对比这一个量；
  起播预缓冲 `start_ms` 同步取当前目标。
- 运行中调高目标不会瞬间加缓冲：受控重采样只有 ±0.5%，80→300 ms 约需 44 s 收敛；
  调低时由阶跃吸收（§7.10.2）先裁掉持续超额。需要立即生效时应重新起流。

**两个方向的目标各自独立**：正向（Android 发 → Windows 收）与反向（Windows 发 → Android 收）
各有自己的网络路径、设备时钟与到达统计，`WATER_TARGET_MS` 不是跨端协议常量。Windows 的
托盘/环境变量只改正向接收；Android 的滑块只改反向接收。只有存在共享瓶颈/耦合时才需要联动定值，
当前实现没有这种耦合。相应地，`JITTER_START_MS` 只是每方向的启动下限，实际启动目标取本方向的
当前目标值。

这个参数仍是**唯一**跟环境相关的调参量：换路由器、换手机、对方装新 App 都可能重新引入扫描源
或改变空档幅度，此时应重跑 P0 打点按实测最大空档 ×1.5–1.6 重新定值；现场调参直接改对应端的
“预期延迟”即可（不必重编译），确定长期值后再回写默认常量（`drift.rs` / `Udp2CalProtocol.kt`）。

### 7.10.2 阶跃吸收（step trim）

**问题**：AP 可能把十几帧一次性补齐，短时间把水位顶高 100–200 ms。比率排水只有 5 ms/s，
排 100 ms 要 20 s，期间 `adjust_ppm` 贴着钳位，听感就是音调漂移。这类**持续积压**不能交给 PI。

**判据**（`StepAbsorber::decide_at` / `Udp2CalProtocol.StepAbsorber.decideAt`，两端同一套阈值）：

- 只看**持续性**：`occupancy_ms + pipe_ms > target + STEP_TRIM_EXCESS_MS`（`target + 100` ms）
  必须连续保持 `STEP_TRIM_HOLD_MS`（1500 ms）才裁剪。
- 单次 tick 增长 `> STEP_TRIM_GROWTH_MS`（80 ms）只记诊断计数，**不再单独触发裁剪**：
  一次 90 ms 断供后 9 帧一起到，只要缓冲原本盖住了它，水位很快就会回落，裁剪反而制造跳音。
- 裁剪后用 `occupancy_ms`（真实占槽）而不是媒体跨度判定；媒体空洞由 PLC 消费，不应算作积压。
- `can_trim` 必须同时满足“正在播放”和“不在欠载/PLC 恢复期”：Windows 为 `jb.is_playing() && !in_recovery`（`underrun_at` 距当前不足 `STEP_TRIM_HOLD_MS` 即视为恢复期）；Android 为 `jitter.playing && !isStepTrimRecovery(underrunAt, now)`（同一 1500 ms 窗口）。两端不得在刚补过 PLC/欠载后立刻裁剪恢复回填。`can_trim` 为 false 时不裁剪；首次调用只登记基准（`primed`）。

**裁多少**：

```text
n = ceil((occupancy_ms + pipe_ms − target) / FRAME_MS)   # 只跳到目标，向上取整到整帧
n = min(n, PLC_MAX_MS / FRAME_MS)                        # 阶跃裁剪仍为 12 帧（120 ms），不随中段洞放宽
```

**怎么裁（关键变化）**：

- 不再调用 `skip_frames()` 直接丢编码包。Opus 是有状态编解码器，跳过编码包会让解码器
  的增益/预测状态与媒体时间线脱节，后续接缝出现爆音或长时间异常。
- 改为 `pull_trim(out)` 循环：**逐帧从抖动缓冲取出，逐帧走正常解码路径**（真实包解码、
  缺失帧走 PLC），把 PCM 直接丢弃，直到累计 `n` 帧。解码器状态始终连续，接缝处
  是正常的 PLC 过渡，不是“解码器少看了一段码流”。
- `pull_trim()` 不越过已到达的最新媒体：`next_ts >= highest_ts` 立即返回 `Wait`，调用方停止循环。
- 计入独立计数器 `stats.step_trims`，**不**计入 `plc_frames`。

**为什么不用时域伸缩（NetEq 式 WSOLA）**：本系统单次积压上限 120 ms、且必须持续
1.5 s 才触发，属于“已经明显多了”的粗粒度恢复；此时逐帧解码后丢 PCM 的接缝由
PLC/解码器状态自然覆盖，听感成本低于在实时路径引入 WSOLA 的搜索、窗函数与
双倍缓冲。WSOLA 更适合 20–60 ms 的细粒度连续拉伸；把 90 ms 网络攒批交给它，
反而会把网络交付节奏重新调制进音高。若未来目标水位降到 <100 ms、或单次裁剪
需要 <30 ms，再按 NetEq 模型评估 WSOLA，并以“相似度搜索耗时 / 额外内存 /
接口复杂度”三项实测决定，而不是默认开启。

**限额与边界**：

- 每 60 s 最多裁剪 `STEP_TRIM_MAX_PER_MIN`（3）次；超限时 `StepDecision.frames` 仍有值但
  `limited = true`，调用方**只记录不裁剪**。
- 被限额压制时**不清零** `over_since`，判据会每个 tick 持续命中 `limited = true`；调用方用 `take_limited_log()` 按 60 s 窗口节流日志（每窗口只打一条）。只有真正裁剪后才清 `over_since` 并进下一窗口。
- `StepAbsorber` 是纯判定器：只看数字、不碰缓冲。决策与 `pull_trim` 在同一把锁内完成，
  日志在锁外打。

**接入点**（两端都在拉取之前判定，日志前缀 `[Step]`）：

- Windows：`windows/src/session/audio.rs` 解码循环，`jb.pull` 之前；事件经 `diag::StepEvent` 交给 UI 线程输出 `[Step]`（未读事件存在时不覆盖；限额分支仅在无未读事件时消费 `take_limited_log()` 节流令牌），水位口径为占槽总水位（`occupancy_ms + pipe_ms`），裁剪后值在裁剪循环结束、`jb.pull` 之前计算；`[Latency]` 行的 `阶跃裁剪 N 帧` 是累计消费帧数（每 30 s 一条）。
- Android：`android/.../service/ReverseLink.kt` 的 `reversePlayLoop`，`jitter.pull` 之前，
  在 `linkLock` 内。

**已知代价**：每次裁剪仍是一次 10–120 ms 的时间跳，但因为逐帧解码，接缝是 PLC 而不是
解码器状态断裂。若阶跃裁剪持续增长，说明目标水位相对该环境偏低，应先重定目标。

### 7.11 Windows 接收管线

```
UDP 主 socket
   │ 控制包 -> 控制状态机
   │ 正向 RTP -> 校验 -> JitterBuffer（网络线程只插入）
   ▼
JitterBuffer
   │ 由解码线程按播放头拉取
   ▼
Opus 解码线程（10 ms；PLC；漂移校正）
   │ 写入无锁 PCM 环
   ▼
cpal 输出回调（只 pop PCM、填静音、更新 played_frames）
   │
   ▼
声卡
```

约束：

- cpal 回调内**不得**加锁、分配、调用 Opus、写日志、做重采样比率的复杂计算。
- 解码线程等待用条件变量/事件；不得用 `recv_timeout`、`sleep(10ms)` 或“60 ms PLC 定时器”驱动播放。
- PCM 环容量至少 200 ms；建议 16384 帧（约 341 ms）或按设备缓冲调整。
- 解码线程只在环有空间时解码，且生产门控为 **`ring_ms < DECODE_LIMIT_MS`**（`frames_to_ms_ceil` 口径，`DECODE_LIMIT_MS=40` 是实际时长上界；到顶 `>= 40 ms` 就暂停生产）。水位 target 是 PI 设定值，**不是**每帧生产门控；不得无限预解码。
- 解码输出缓冲只给一帧（480 采样/声道）；调用 `decode_float` 前先校验包帧样本数恰为 480，2.5/5/20/40 ms 等非 10 ms 帧直接拒绝，避免污染 libopus 后续状态。
- Windows 接收侧 FEC 前瞻（`peek_current`）在 `pull_and_trim` 的同一抖动缓冲锁内与 `pull` 同一快照完成（只读拷贝负载），锁外只做 Opus `decode_fec`/PLC，避免锁外二次加锁期间 rebase/reset 把新时间线包当作旧时间线 LBRR；Android 按其实现（锁外只读 peek）。trim 解码在抖动缓冲锁外执行，失败补一帧 `conceal`，保持解码器时间线连续。
- 设备时钟采样以 seqlock（成对奇偶序号）发布，解码线程读到一致快照才喂前馈；`device_clock_sample()` 无采样时跳过本次前馈，不混入 `Instant::now()`。
- `WaterSnapshot` 在 `jb.pull` 前组合先读取的 `ring_frames`/`dev_frames` 与锁内的 `jb.water_ms()`（并非跨线程原子快照），并用向上取整换算 ms（§7.10）。`underrun` 仅在 `playback_active` 时累计；`FEC_FRAMES` 仅统计真实携带 LBRR、解码成功且上一包非 CELT-only 的帧；`decode`/`decode_fec` 失败或 PLC 后模式置未知，保守不计 FEC 直到下一次成功解码。
- Windows 主/发现接收缓冲为最大 UDP 数据报 65535 字节；接收错误按 `classify_udp_recv_error` 分类：`WSAEMSGSIZE`/中断不睡眠，`WSAECONNRESET` 短退避 10 ms，其它 50 ms。500 ms 周期 `StatusUpdate` 在所有路径（含超时/丢弃 RTP）末尾执行；无新包时推送 0 码率/当前电平。仅被接纳或超时 reset 的 RTP 唤醒解码线程。
- 反向采集 `LoopbackCapture` 在 `SetEventHandle` 失败时释放当前 client，用不含 `EVENTCALLBACK` 的 flags 重建 client 以轮询模式运行；采集侧 `endpoint_switch_detected`/连续读错不重置 `last_frame_at` 等时间线状态。
- `Pull::Wait` 兜底轮询间隔为 20 ms（原 4 ms），避免无事件唤醒时的高频轮询。
- **空闲恢复**：RTP 连续空闲超过 1 s（`RTP_IDLE_RESET_MS`）后，下个通过校验的包到达时先比较其扩展时间戳与抖动缓冲的下一个期望时间戳：只有落后于 `next_ts` 才 `JitterBuffer.reset()` 并按首包重新起播；时间戳接续（DTX 静音恢复）的包直接正常插入，不得无条件复位。
- `played_frames`、设备时钟采样与写入后在途量 `device_latency`（设备帧）用原子变量发布；解码线程据此算
  `ring_ms`/`pipe_ms` 与可听点，但不用它们反算“播放头媒体时间戳”去驱动播放判定。
- 网络线程、解码线程、音频回调之间的唯一共享是抖动缓冲（锁/无锁队列）和 PCM 环；不得共享可变 Opus 实例。
- 删除 v2 的 `recv_timeout(30ms)`、60 ms PLC 计时、`Instant` 重排衰减、3 秒漂移 EMA。

### 7.12 Android 接收管线

```
反向 UDP socket
   │ 反向 RTP -> 校验 -> JitterBuffer
   ▼
AudioTrack 写线程
   │ 按水位拉取 -> Opus 解码 / PLC -> 重采样 -> AudioTrack.write（阻塞）
   ▼
AudioTrack / 声卡
```

约束：

- 写线程是唯一的反向解码者；网络线程只插入编码包。
- `AudioTrack.write` 使用阻塞模式；写入节奏由 AudioTrack 缓冲决定，不额外 `delay(20)`。
- 不使用 `Channel<ShortArray>(3)`、`ShortArrayPool` 或应用层 PCM 队列。
- 不使用 `soTimeout=40ms` 驱动接收；反向 socket 用阻塞 `receive()`。
- 不使用 40/80 ms 反向 PLC 定时器；PLC 由播放头到期触发。
- 播放头用 `AudioTrack.getPlaybackHeadPosition()`/`getTimestamp()` 获取；处理 32 位回绕。
- 若设备不支持 48 kHz，使用受控重采样；Android 没有独立 PCM 环，
  `ring_ms` 取 `written − playbackHead`（即尚未被混音器消费的提交量），
  生产节拍由 `AudioTrack.write` 的阻塞本身提供（见 7.10）。
- 预缓冲：AudioTrack 创建后立即 `play()`（`BUFFER_FRAMES = 2 帧 = 20 ms` 只是请求的最小缓冲，不预写 2 帧）；起播等待由 `start_ms` 水位决定（§7.7）。之后按播放头拉取；播放头失效/读失败时原地重建 AudioTrack 而不是永久退出。
- **起播阈值**：API 31+ 建轨后、`play()` 前调用 `setStartThresholdInFrames(startThresholdFramesFor(bufFrames))`（1 帧 = 10 ms 并钳到请求缓冲内）。不设置时系统阈值默认等于服务端实际分配的缓冲容量，若系统扩大分配（如 Android 17 BT A2DP 的 245 ms）会高于解码侧上限 `DECODE_LIMIT_MS=40`（Android 以 `pendingFrames` 作 `ring_ms`，最多写入约 49 ms 即停写），AudioTrack 永远达不到起播阈值、播放头停在 0，形成死锁（`BUFFER TIMEOUT` → `CBLK_DISABLED` → `flush()` 循环）。阈值必须 ≤ 请求缓冲帧数且严格低于 `DECODE_LIMIT_MS`（`AudioPlayer.startThresholdFramesFor` 负责钳位）；重采样首帧约 455 帧不足 480 阈值，第二帧累计 ~935 帧即起播（此时 `pipeMs=9 ms ≤ PLC_LEAD_MS`，解码侧必继续写第二帧）。稳态缓冲深度仍由 `DECODE_LIMIT_MS` 控制，起播阈值不改变稳态水位；返回错误码或抛异常仅告警，不阻止建轨。
- 反向解码器/播放异常退出是**自愈型状态**：置 `reverseUnavailable=true`、`reverseAudio=false`（不写全局 `errorRes`），2 s 冷却后受控重建/重启；解码器帧长不匹配（`decode`/`decodeFec`）返回 -1，由调用方按丢包 PLC 处理。
- 阶跃裁剪门控与 Windows 同构：`can_trim = jitter.playing && !isStepTrimRecovery(underrunAt, now)`，刚发生 PLC/欠载后的 `STEP_TRIM_HOLD_MS`（1500 ms）恢复期内不裁剪（§7.10.2）。
- **空闲期供数**：发送端只在有真实媒体时发 RTP，不再为空闲合成静音（否则端点
  失效会被静音掩盖）。没有可播放包且播放缓冲低于 `PLC_LEAD_MS` 时，Android 写线程
  本地写静音，保持 AudioTrack 不断流。这种“起播/无包可拉”的本地静音不是媒体时间线
  的一部分，不推进 `next_ts`；缺口期的 PLC 与随后的 `Silence` 仍按 §7.5 推进媒体时间线
  （尾部洞 hold 期例外：PLC 不推进，超时后的 `Silence` 才推进）。
- **空闲恢复**：同 §7.11（Windows `RTP_IDLE_RESET_MS` / Android `REVERSE_IDLE_RESET_MS`，均 1 s），否则空闲期的 PLC/Silence 会把 `next_ts` 推过新包时间戳，恢复包被判成 late。
  发送端在恢复时按墙钟缺口补偿 RTP 时间戳并置 marker。

### 7.13 统计

建议暴露以下计数器（原子变量，音频路径只递增，不格式化日志）：

- 收到 RTP 包数、字节数；
- 丢包/迟到/重复/乱序数；
- 抖动缓冲当前水位（ms）；
- PLC 帧数（其中尾部洞 hold 填充帧数 `hold_frames`）、连续 PLC 最大值；
- 阶跃吸收：累计消费的整帧数（`step_trims`，逐帧解码后丢弃 PCM，**单独计数**，不进 `plc_frames`）、当前 60 s 窗口
  内已用次数（`StepAbsorber::trims_in_window` / `trimsInWindow()`，两端都在限额日志里打印）；
- 漂移校正：当前比率微调量（%）、反馈量（ppm）、前馈量 `r̂`（ppm）、其标准差 σ（ppm）、
  观测桶数；
- **总延迟估算**（见 7.14）；
- 解码错误数、超长包丢弃数；
- 输出欠载次数（仅解码线程处于活跃播放 `playback_active` 时累计；空闲/预缓冲/停止期补静音不计）；
- FEC 重建帧数（仅真实携带 LBRR、`decode_fec` 成功且上一包非 CELT-only 的帧；`decode` 失败、`decode_fec` 失败或 PLC 后模式未知并保守不计，直到下次成功解码恢复；不含 libopus 退化的 PLC）；
- 当前 SSRC、当前可听点/水位与设备延迟。

### 7.14 总延迟估算

接收端唯一能在本地测到的延迟口径：

```
total_latency_ms = now − arrival_time(audible_ts 那一帧)
```

- `arrival_time` 由抖动缓冲在**接纳**每个包时记录（128 条环形记录，≈1.28 s 历史）；
  查询时取 `entry_ts ≤ audible_ts` 且 `entry_ts` 最大的一条记录（乱序到达时不能按到达顺序倒查，否则会少报一个重排窗口的延迟；`audible_ts` 见 7.10）；
- `audible_ts` 已经减去了 PCM 环与声卡缓冲（见 7.10），因此这里**不再加** `device_latency_ms`；
  再加一次就是重复计算；
- 它**不包含**发送端采集→发包以及单程网络时延：这两个量在没有跨设备时钟的情况下
  测不出来，因此这个数字应理解为"这段音频到了本机之后又等了多久"。发送端必须在
  采集/读取/编码/发送各段分别打点，不能把这段隐藏延迟混进接收端数字。

要求：

- 实时显示（UI 每次状态刷新读一次原子变量），并每 30 s 落一行日志，
  同时打印水位与比率微调量——出现"延迟越来越大"时可直接判断是水位涨还是声卡缓冲涨；
- 不得在音频回调里计算（回调只做一次 `Instant` 差值，写在原子变量里）。

---

## 八、发送端规则

### 8.1 通用规则

每个发送方向都必须满足：

1. 采集 10 ms PCM（48 kHz，单/立体声按方向）。
2. Opus 编码为 10 ms 帧。
3. 在负载前写入 12 字节 RTP 头。
4. 直接调用 UDP `send`；不得进入应用层音频队列。
5. 发送失败/编码失败：丢帧、计数、继续下一帧；不得重试、不得补发、不得阻塞采集。
6. 不得在音频线程等待 ACK 或控制回复。
7. 每个 10 ms 采集帧推进时间戳 480；**序列号只在包真正发出后推进 1**。DTX、编码失败、
   发送失败与 ACK 暂停期间都不占号（见 4.4）。
8. 超过 1275 字节的 Opus 负载不得发送。
9. `M=1` 按 4.6 设置。
10. **1 帧节拍整形**：发送时刻钉在 10 ms 网格上，把采集设备成簇交出的帧摊平。
    发送队列只保留当前时隙 + 下一时隙的 2 帧流水线；超过 2 帧的迟到积压丢弃最旧帧
    （计丢样），迟到超过半个帧就重锚网格（见下方实现要点），绝不用连续突发把落后的时间补回来。

发送端节拍整形为什么必要：采集硬件的读接口按"周期"交货（WASAPI 环回常见
10/20 ms，`AudioRecord` 视缓冲而定），成簇输出的直接后果是接收端水位呈锯齿。
接收端当然能靠水位控制吸收锯齿，但那部分锯齿会实实在在变成抖动余量需求，
把目标水位抬高。在源头摊平，比在接收端加缓冲便宜得多。

实现要点（两端一致）：

```
next_send_at = advance_slot(next_send_at, now)
  now > next_send_at + 5 ms → now + 10 ms   // 发送开始迟到超过半帧：网格失真，相位重锚
  否则                       → next_send_at + 10 ms
next_send_at = next_slot_after_send(slot, gap, completed)
  completed > slot + gap → advance_slot(...)   // 发送完成已跨过整个周期才重锚
  否则                    → slot + gap         // 编码/发送耗时 < 一个周期仍留原 10 ms 网格
wait = next_sync_at − now
wait ≥ 1 ms   → sleep/delay(wait)
0 < wait < 1 ms → yield
```

`next_slot_after_send` 不能按“完成时刻是否超过半帧”重锚：正常编码+发送耗时 6 ms 仍在 10 ms 节拍内，按半帧重锚会把周期永久拉成 10 ms + 耗时。只有完成时刻跨过整周期（`completed > slot + gap`）才重锚到 `completed + gap`，否则保持原 10 ms 网格。开始发送本身已迟到超过半帧时，下一槽位不能退回原 `slot + gap`：Windows 反向发送以 `next_slot_after_send_with_start(slot, gap, started, completed)` 从本次实际发送（`completed.max(started)`）起重锚 `+gap`，开始准时才保持上面的“仅完成跨整周期重锚”语义。
采集侧的 `AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY` 不直接改已入队的帧：由 `PendingDiscontinuities` 记录待兑现帧数，在新段首包（或静音段）按帧边界兑现为 `M=1`，避免把 marker 打在旧段尾帧或漏掉静音段。

重锚阈值是**半帧**而不是"落后 4 帧"：发送循环本身是 10 ms 周期，一次卡顿
（线程启动、设备重开、调度停滞）造成的偏移量如果不立刻重锚，就会被忠实
保留到永远——每帧都迟到同样的量，永远到不了更宽松的阈值。实测跑数：迟到
稳定在 15.8 ms（≈ 一个 15.6 ms 系统 tick）却不触发 40 ms 重置，且槽位常年
过期时 `while now ≥ slot` 会把积压的帧连发出去，正是网格要消灭的突发。
重锚值必须是 `now + 10 ms` 而不是 `now`：返回 `now` 等于让槽位当场过期，
同一轮 `while` 里积压的第二帧立刻被发出（回退成连发），且迟到量恒等于
一个帧长（实测 min/avg = 8945/10007 µs），指标随之失去意义。

落到代码：Windows 反向发送在 `windows/src/capture.rs` 的 `advance_slot()`
里实现（含回归测试）；Android 正向发送由 `AudioRecord` 的 10 ms 阻塞读
天然对齐，不需要这层网格。

禁止用"补发"实现追赶：连发两包会让接收端瞬时水位抬高 10 ms，
这正是要消灭的东西。心跳/本地静音同理，不得超过实时速率。

### 8.2 Android 正向发送

- `AudioRecord`：48 kHz、单声道、16-bit、`READ_BLOCKING`。
- 每次读 480 采样（10 ms）；不得累积成 20 ms 帧。
- 编码器 JNI 已按 10 ms 创建；Kotlin 侧不再写 v2 头，RTP 头从偏移 0 开始，Opus 负载从偏移 12 开始。
- 编码输出直接写进预分配发送缓冲；不得每帧 `ByteArray` 分配。
- DTX 口径：Android 的 libopus 在 DTX 静音时返回 1–2 字节 TOC 精简静音负载（`n > 0`），按普通 RTP 包发送并正常占用序列号（§4.2/§4.4）；只有编码返回 0 或策略决定不发送时才不占号。不得把 1–2 字节 DTX 包当成错误丢弃。
- 发送线程使用音频优先级；`UdpSender.send` 直接调用，不切协程。
- 控制/ACK 由独立线程处理；音频线程只读 `connected` 和配置快照。
- 删除 `Channel<ShortArray>(3)`、生产者/消费者双协程、`ShortArrayPool`、`soTimeout=40ms`、`delay(20)`。
- 正向 Opus 参数（复杂度/信号/带宽/DTX/VBR/FEC/码率/丢包率）由本地配置决定；不需要通过控制面告诉 Windows。

### 8.3 Windows 反向发送

- WASAPI loopback，事件驱动；端点混音率不是 48 kHz 时先重采样到 48 kHz。
- `LoopbackCapture` 若 `SetEventHandle` 失败，释放当前 client 并以**不含 `EVENTCALLBACK`** 的 flags 重建 client 走轮询模式；带 EVENTCALLBACK 初始化过的 client 不能只清事件句柄继续用。
- 累积 480 个立体声帧（10 ms）后编码；不得用 20 ms 或更大帧。DTX 静音包（1–2 字节）同样按正常帧发送并占号。
- 发送队列上限 2 帧（当前时隙 + 下一时隙）；卡顿造成的超额积压丢弃最旧帧并计
  `dropped_samples`，不推进时间戳/序号，也不连发。
- 开始发送迟到超过半帧时下一槽位从本次实际发送时刻重锚（`completed.max(started) + gap`）；已到点的帧立即返回不等待，无 `sleep(5ms)` 兜底；无高精度定时器且无采集时按精确剩余时长睡眠。
- DTX/静音后恢复发送的首个真实包置 `M=1`：编码 `Ok(0)` 或显式 `SILENT` 缓冲跳过编码且队列为空时记待兑现，仅成功发出 `len > 0` 的包后清除（发送失败保留）；编码失败/超限不置位，1–2 字节 DTX 静音包按正常包发送并占号。
- RTP 头发送目标为 CONNECT 的 `reverse_port`；源 socket 为临时端口。
- SSRC 使用控制面生成并写入 ACK 的 `reverse_ssrc`。
- 反向 Opus 配置来自 CONNECT；只在配置变化时应用，避免每秒重置编码器。
- 删除 `pcm_buf` 3 秒上限、2 ms 轮询、`sleep(5ms)` 兜底和每 1 秒无条件重配。
- 若 `reverse_port=0` 或反向关闭：不创建反向发送线程。
- 发送失败：丢帧、计数，不回压采集。

### 8.4 编码器配置同步

- CONNECT 的 Opus 参数只描述**反向**（Windows → Android）编码器。
- Windows 收到相同配置时不得重复调用 `OPUS_SET_*`；比较结构体，只有变化才应用。
  “每个 `OPUS_SET_*` 都会重置编码器”是错误结论：只有 `OPUS_RESET_STATE` 与少数
  隐式模式切换会重置状态；不做无谓重配是为了避免瞬时毛刺，不是因为每个 CTL 都重置。
- 正向编码器配置由 Android 本地决定；Windows 不需要知道。
- Android 设置里 FEC 以 `2` 作为“开启”哨兵存储（`0` 关 / `2` 开）；`opus_jni.c` 的 `normalize_fec_config(fec) = fec != 0 ? 1 : 0` 在编码器 create/update 时归一化后传给 `OPUS_SET_INBAND_FEC`，与 Windows 侧布尔 `1` 等价；音乐源也会自动切到 SILK 生成 LBRR。
- 帧长固定 10 ms；任何一方收到 `frame_ms != 10` 都拒绝连接，不做动态切换。
- 码率 `0`（自动）= 上限 512 kbps；最大 512 kbps；手动五档 64/128/256/384/512。

### 8.5 发送端会话状态

新会话开始时：

- 生成新的随机 `seq` 初始值；
- 生成新的随机 `ts` 初始值；
- 生成新的随机非零 SSRC；
- 第一帧 `M=1`。

发送过程中：

- 编码/发送失败不改变 SSRC，不重置时间戳；
- DTX 未发包时时间戳仍按 10 ms 推进；恢复发送时 `M=1`，序号从最后一个真正发出的包继续。
  （Android 编码器若输出 1–2 字节 DTX 包并实际发送，则这些包正常占号；Windows 反向发送同样仅把 `Ok(0)` 或静音跳过视为未发包，1–2 字节 DTX 静音包按正常 RTP 包发送并占号。）
- 发送端必须记录 `wait/read/encode/send` 四段耗时、帧数与装配缓冲峰值（Windows
  反向发送已写入 30 s 摘要）；若装配缓冲持续增长，说明采集/发送节拍不匹配，必须
  在源头限界并让时间戳保留真实缺口，而不是把积压伪装成均匀到包；
- 重连/换 SSRC 时重置 `seq/ts` 和抖动缓冲。

### 8.6 DSCP EF 标记（QoS）

两端都给**发出方向的 RTP** 打 DSCP 46（EF），让 AP/交换机把它排进语音队列；
接收方向的 socket 不标记（TOS 只对出包有意义）。

| 端 | 位置 | 做法 |
|----|------|------|
| Android | `android/app/src/main/java/com/udp2cal/app/UdpSender.kt` | 正向 `DatagramSocket` 设 `trafficClass = 0xB8`（常量 `DSCP_EF_TOS = 0xB8`，即 46 << 2） |
| Windows | `windows/src/capture.rs` | 反向发送 socket 上 `socket2::SockRef::from(&send_sock).set_tos_v4(0xB8)`（常量 `DSCP_EF_TOS: u32 = 0xB8`）；失败只告警，不影响功能 |

TOS 字节 = DSCP << 2，所以 46 → `0xB8`；不要写 46 本身。
Windows 默认会把应用设置的 TOS 清零，需要放行（二选一，均需管理员）：

```powershell
# 方案 1：组策略式 DSCP 标记（推荐，不改系统全局状态）
New-NetQosPolicy -Name UDP2CAL -AppPathNameMatchCondition udp2cal.exe -DSCPAction 46

# 方案 2：允许应用自行设置 TOS（注册表，重启后生效）
reg add "HKLM\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters" /v DisableUserTOSSetting /t REG_DWORD /d 0 /f
```

刻意不用 DSCP 34（AF41）：实测 PC 下行方向反而劣化（超额 13.8%，p99 41.9 ms）。
验证只能间接：标记生效后空口超额延迟从 ~25%（p99 38 ms）降到 ~7%（p99 17 ms），表现为
`[Latency]` 日志里比率顶满占比下降、水位标准差变小。AP 是否真的尊重 DSCP 无法从
本机确认；标记无效只是回到尽力而为，不会引入错误。

### 8.7 传输层调优（借鉴 Sunshine 的实践）

这一节记录**发送/接收路径上刻意做的调优**，以及刻意**不做**的部分。
每一条都必须能从日志验证；没有验证手段的一律不加。

| 机制 | 位置 | 做法 | 为什么 |
|------|------|------|--------|
| 高精度发送节拍 | `windows/src/hires.rs` + `windows/src/capture.rs` | 用 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` 的定时器等 `next_send_at` | Windows 的 `Sleep`/`WaitForSingleObject` 超时受系统定时器分辨率限制（默认 15.6 ms），“睡 10 ms”常变成 15.6 ms，10 ms 网格被打成“两包挨着 + 一段空”。只用高精度**单个句柄**，不调 `timeBeginPeriod`（那是进程级全局状态且影响整机功耗）。创建失败自动退回毫秒级等待 |
| 套接字缓冲 1 MiB | `windows/src/capture.rs`（反向发送）、`windows/src/net.rs`（主接收）、`android/.../UdpSender.kt`（两端） | `SO_SNDBUF`/`SO_RCVBUF` 请求 1 MiB，失败只告警 | Windows 默认发送缓冲仅 8 KiB 量级；一次 Wi-Fi 漫游/重传退避就会丢掉突发，丢一包就是一个可闻的 PLC。放大的是**内核队列**，两端每 10 ms 立刻 send/recv，不构成应用层积压。Android/Linux 会按 `net.core.rmem_max`（通常 ~208 KiB）截断，属预期 |
| PCM 环满“最新优先” | `windows/src/audio.rs` `Ring::push_latest` | 环满时丢弃**未播旧数据**（生产者只投递 `request_flush`，`tail` 仍归消费者） | 历史实现只丢新样本 → 环永久满载 → 可听位置永远落后一个环容量，多出的延迟再也散不掉。丢旧数据只需一次 ≤10 ms 缺口，水位立即回正。计数见 `[Audio] 统计` 的 `满丢旧数据` |
| 节拍迟到统计 | `windows/src/capture.rs` 的 `ReverseStats.late_*` 与 `reanchors`，30 s 汇总 | 实际发送时刻 − 计划时刻的 min/avg/max，**不做 EWMA**；迟到超过半个帧（该重锚）的帧不计入，只累加 `重锚=` 计数 | 只报 min/max/avg 才能看见偶发的百毫秒级卡顿；EWMA 会把卡顿抹平。反过来，一次 8 s 的无声间隔也不该被当成"迟到"——它描述的是停顿多久，不是网格多准，混进来会把均值从 0.3 ms 拉到 4.2 ms（实测）。日志行 `[Pacer] 30s` |
| 抖动缓冲满即覆盖最旧槽 | `protocol/rtp/jitter.rs` `JitterBuffer::store` | 槽位满时覆盖序号最小的槽 | 等价于 Sunshine 的 `drop_oldest`：宁可少一段历史，也不让播放头被旧包拖住 |
| Opus 带内 FEC 重建（两个方向） | Windows 接收：`windows/src/session/audio.rs`（`Pull::Plc` 分支）、`protocol/rtp/jitter.rs` `JitterBuffer::peek_current`、`windows/src/decoder.rs` `OpusDecoder::decode_fec`；Android 接收：`ReverseLink.kt` 的 `Pull.PLC` 分支、`ProtocolNative.jbPeek`、`cpp/opus_jni_decoder.c` `decoderDecodeFec` | 丢帧时先用**下一个包**里的 LBRR 冗余重建该帧（`opus_decode(..., fec = 1)`），下一个包也还没到才退回 PLC；`peek_current` 只读不消费，同一个包随后照常解码 | 实测一次 >100 ms 的到达停顿会连丢 3 帧 = 30 ms PLC，听感就是“音量塌一下”。同一测试音源实测：FEC 重建与原始帧的平均绝对误差 0.0064，PLC 外推是 0.297（约 1/46）。前提是发送端开了 in-band FEC；没开时 libopus 自动退化成 PLC，所以接收端不需要先知道对端配置。`opus_decode(fec = 1)` 会把调用方给的输出缓冲填满（传 5760 就返回 5760），因此必须只交 480 采样，否则多出的帧会被当成“这一帧”写进播放环。`decode` 失败、`decode_fec` 失败或 PLC 后上一包模式置未知，保守不计 FEC，直到下一次成功 `decode` 恢复；仍要求上一包非 CELT-only 且当前包真带 LBRR。计数见 Windows 的 `[RTP]` 行 `FEC=` 与 Android 的 `反向延迟` 行 `FEC=n` |

**实测（v1.5.1，同一条 Wi-Fi 链路、同一台机器）**：加高精度定时器之前 `[Pacer]` 迟到
`min/avg/max=11204/15788/17927 µs`（稳定 15.8 ms ≈ 一个系统 tick，且槽位偏移一旦形成就逐帧复制）；
加定时器后为 `21/300/1000 µs`，`重锚` 只在空闲期无声或线程被抢占时 +1。目标水位 150 → 总延迟
156–168 ms；目标 80 → 83–99 ms。v1.5.1 PC 正向默认 80、Android 反向 150；2026-11-13 抓包复测后两端默认改为
**200 ms**（稳定性优先，见 §7.10.1 与 LATENCY_CALIBRATION.md §5.3）：同一链路上出现过
>100 ms 的到达停顿，目标 80 会把那次停顿放大成 7–10 帧 PLC。2026-12-08 2.4 GHz 复测后
两端默认改为 **120 ms**（见 §7.10.1）。

**刻意不做**（视频专属，或与“100 包/秒、每 10 ms 一包”的节拍无关）：

| Sunshine 的做法 | 本项目为什么不做 |
|------|------|
| 1 帧 VBV、B 帧恒 0、无限 GOP、参考帧失效/请求式 IDR | 只对视频编码器有意义；Opus 帧长固定 10 ms，没有重排序与参考帧概念 |
| 按 1 ms 粒度摊平一帧的多个包 + GSO/USO 批发送 | 反向音频 100 包/秒、每 10 ms 一包，一帧就是一个包；Opus 负载 ≤1275 字节远低于 MTU，不需要摊平 |
| 帧率只降不升、`minimum_fps_target` 空闲补帧 | 采集节拍由声卡决定（48 kHz 恒定），不需要自适应帧率 |
| RS-FEC 20% | 本项目用 Opus in-band FEC（随 CONNECT 配置下发，见 8.4；接收端已实现 LBRR 重建，见上表）；100 包/秒的音频里包级 FEC 的额外带宽比例远高于视频，LBRR 本身已按丢包率调节 |

---

## 九、常量汇总

| 常量 | 值 | 说明 |
|------|----|------|
| `CONTROL_VERSION` | `0x03` | 控制协议版本 |
| `CONTROL_HEADER_SIZE` | `15` | 控制头 |
| `CONTROL_MAX_PAYLOAD` | `512` | 控制负载上限 |
| `RTP_VERSION` | `2` | RTP 版本 |
| `RTP_HEADER_SIZE` | `12` | RTP 固定头 |
| `OPUS_PAYLOAD_TYPE` | `111` | Opus PT |
| `OPUS_SAMPLE_RATE` | `48000` | 48 kHz |
| `OPUS_FRAME_MS` | `10` | 固定 10 ms |
| `OPUS_FRAME_SAMPLES` | `480` | 每帧采样/声道 |
| `OPUS_MAX_PAYLOAD` | `1275` | Opus 负载上限 |
| `RTP_MAX_PACKET` | `1287` | RTP 包上限 |
| `UDP_IP_MAX_PACKET` | `1315` | UDP/IP 上限 |
| `DISCOVER_PORT` | `44043` | 发现广播端口 |
| `DEFAULT_LISTEN_PORT` | `44044` | Windows 默认监听端口 |
| `JITTER_START_MS` | `30` | 预缓冲（3 帧） |
| `WATER_TARGET_MS` | `120` | 每方向默认可听总水位（抖动缓冲 + PCM 环 + 声卡）；运行时可在 Windows 托盘 / Android 高级设置“采集设置”调整 |
| `WATER_TARGET_ENV` | `"UDP2CAL_WATER_TARGET_MS"` | Windows 注册表未设置目标水位时的回退覆盖（现场调试） |
| `WATER_TARGET_MIN_MS` / `WATER_TARGET_MAX_MS` | `80` / `600` | 运行时设置与环境变量覆盖值的允许区间，越界钳位 |
| `STEP_TRIM_GROWTH_MS` | `80` | 仅诊断：不再单独触发裁剪 |
| `STEP_TRIM_EXCESS_MS` | `100` | 总水位 > `target + 100` 且持续 `STEP_TRIM_HOLD_MS` 才裁剪 |
| `STEP_TRIM_HOLD_MS` | `1500` | 持续超预算的确认时间 |
| `STEP_TRIM_MAX_PER_MIN` | `3` | 阶跃裁剪的每分钟限额（超限只记录） |
| `DECODE_LIMIT_MS` | `40` | 解码缓冲深度上限（生产节流） |
| `PLC_LEAD_MS` | `20` | PCM 环提交余量判据（设备缓冲不计入） |
| `PLC_MAX_MS` | `120` | 阶跃裁剪（`pull_trim`）的 PLC 上限 |
| `PLC_HOLE_MAX_MS` | `300` | 中段洞（终点已知）PLC 上限（30 帧） |
| `PLC_HOLD_MS` | `120` | 尾部洞（终点未知）hold 上限（12 帧）；桌面可用 `UDP2CAL_PLC_HOLD_MS` 覆盖 |
| `MAX_REORDER_PACKETS` | `64` | 重排槽位 |
| `RESYNC_GAP_MS` | `200` | 重同步阈值 |
| `RESYNC_GAP_SAMPLES` | `9600` | 重同步阈值（样本，`200 ms × 48`；严格 `>` 比较） |
| `RESAMPLE_MAX_ADJUST` | `0.005` | 比率微调上限（±0.5%） |
| `RATIO_SLEW_STEP` | `0.0001` | 比率单次步进（按 `dt_ms / FRAME_MS` 缩放，1%/s） |
| `PI_KP_PER_MS` | `0.00002` | 反馈比例增益 |
| `PI_TI_S` | `180.0` | 积分时间常数 |
| `PI_INTEGRAL_MAX` | `0.001` | 积分项权限（1000 ppm） |
| `PI_MIN_UPDATE_MS` | `5.0` | 评估最小时间跨度 |
| `WATER_SMOOTH_TAU_MS` | `4000.0` | 水位低通时间常数（4 s） |
| `RATE_WINDOW_S` / `RATE_BUCKETS` | `30.0` / `30` | 前馈观测窗 / 桶数 |
| `RATE_MIN_BUCKETS` | `6` | 前馈最少桶数 |
| `RATE_OBS_GAP_RESET_S` | `3.0` | 相邻有进展观测间隔超过 3 s 时整窗 reset 并重建基准 |
| `RATE_JUMP_MAX_SAMPLES` | `96000` | 设备帧单次跳变上限（2 s），超过即重建窗口 |
| `RATE_FEEDFORWARD_MAX` | `0.02` | 前馈钳位（±2%） |
| `MAX_UDP_DATAGRAM` | `65535` | 主/发现 UDP 接收缓冲（最大数据报） |
| `BITRATE_AUTO_KBPS` | `512` | `0` 的兼容映射（= 上限） |
| `BITRATE_MAX_KBPS` | `512` | 码率上限 |
| `BITRATE_STEPS_KBPS` | `[64,128,256,384,512]` | 手动档位（UI 滑块） |
| `KEEPALIVE_INTERVAL_MS` | `1000` | CONNECT 间隔 |
| `ACK_TIMEOUT_MS` | `3000` | Android 断连 |
| `PEER_TIMEOUT_MS` | `4500` | Windows 释放绑定（比 ACK 窗口多 1.5 s，留一次重传余量） |

---

## 十、错误处理

| 情况 | 处理 |
|------|------|
| RTP 版本不是 2 | 丢弃，计数 |
| RTP P/X/CC 非零 | 丢弃，计数 |
| PT 不是 111 | 丢弃，计数 |
| SSRC 为 0 或不匹配 | 丢弃，计数 |
| RTP 源地址不匹配 | 丢弃，计数 |
| RTP 长度 <13 或 >1287 | 丢弃，计数 |
| Opus 负载 >1275 | 丢弃，计数；降低码率/冗余 |
| Opus 解码失败 | 丢弃该包；播放头到期后 PLC |
| 控制版本不是 3 | 丢弃；Windows 归入解复用层 `RTP_RX_DROPPED`（无独立控制计数），Android 静默丢弃 |
| 控制包长度/`payload_len` 不一致 | 丢弃；Windows 解复用长度越界计入 `RTP_RX_DROPPED`、`parse_control` 失败静默丢弃，Android 静默丢弃（均无独立控制计数） |
| 控制类型 0 | 丢弃；RTP 不走控制类型 |
| 未知控制类型 5–255 | 忽略，不报错 |
| CONNECT 负载不是 15 字节 | 丢弃，不绑定 |
| CONNECT PT/帧长不合法 | 丢弃，不绑定 |
| 无 ACK 超过 3 s | Android 断连，停止媒体，继续 CONNECT |
| 无 CONNECT 超过 4.5 s | Windows 释放绑定，停止反向，回到 Ready |
| 抖动缓冲满 | 丢弃扩展序号最小的非 `next` 包，计数 |
| 迟到/重复包 | 丢弃，计数 |
| 时间戳合法但序号落后（断流/DTX 恢复） | 按时间戳重新对齐并计数，**不得丢弃** |
| PLC 达到上限（中段洞 `PLC_HOLE_MAX_MS` = 300 ms / 尾部洞 hold `PLC_HOLD_MS` = 120 ms） | 输出静音，等待真实包/重同步 |
| 声卡/解码器致命错误 | 停止播放，报告错误；不得忙等 |

所有错误处理都不得引入无界队列、无界重试或音频路径定时器。

---

## 十一、测试与验收

### 11.1 单元测试

**RTP/控制编解码**

- RTP 头字段逐位断言；
- `M=0/1`、PT、SSRC、seq/ts 网络字节序；
- seq `0xFFFF -> 0x0000`；
- ts `0xFFFFFF00 + 480 -> 0x000000E0`；
- 扩展时间戳 `0xFFFFFFFF + 480 -> 0x1000001DF`；
- 控制头 15 字节、`payload_len` 边界 0/512/513；
- CONNECT 15 字节、ACK 10 字节；
- 控制包与 RTP 解复用；
- 超长/截断/全零 SSRC/错误 PT 全部拒绝。

**抖动缓冲**

- 顺序插入/拉取；
- 乱序 1–10 帧；
- 重复包；
- 迟到包；
- 丢包 + PLC 10 ms × N；
- 中段洞（缺帧后已有真包）：整段洞用 PLC 填满，上限 30 帧；
- 尾部洞 hold：填充期间 `next_ts` 不动、`plc_run` 保持 0、`hold_frames` 与 `HoldState.credit` 递增；
  迟到包在倒计时内到达后按原时间戳无损播出；超时后保留 `credit` 并以 `TimedOut` 继续静音；
  真实包恢复时按 `min(credit, gap_frames)` 抵扣时间线、失效被跳过槽位并同步占用统计，
  跳过后若 `next_ts` 正好落在真实包上直接消费（不要求 `highest_ts == next_ts`），不重复补 PLC；
- `pull_trim` 每推进一帧时间线消耗一帧 hold credit，耗尽后复位 `Idle`，避免后续 pull 按旧 credit 重复跳过；
- 重同步阈值按样本精确比较：`RESYNC_GAP_SAMPLES = 9600` 严格 `>`（9600 不触发；9601 触发但走非整帧相位分支；对齐的 10080 走 `M=1` 分支）；
- 连续 PLC 上限（`pull_trim` 仍为 12 帧）；
- `pull_trim(out)`：调用方循环最多 `n` 次，逐帧取包并走正常解码/PLC 路径，PCM 由调用方丢弃；
  不得越过 `highest_ts`（`next_ts >= highest_ts` 时返回 `Wait`）；未进入 PLAYING 时不动作；
  每消费一帧计入 `stats.step_trims`，真实包成功后 `plc_run` 归零；
- `StepAbsorber`：稳态噪声不触发；单次 90 ms 增长**不再**触发；`occupancy + pipe >
  target + STEP_TRIM_EXCESS_MS` 持续 `STEP_TRIM_HOLD_MS` 才触发；首次 `decide` 只登记基准；
  `can_trim = false` 时不下结论；每 60 s 最多 `STEP_TRIM_MAX_PER_MIN` 次，超限时
  `limited = true` 且不裁剪；
- `M=1` 且样本跳变 `> 9600`（恰为 9600 不触发；9601 走相位分支；10080 走 `M=1` 分支）重同步；
- 16/32 位回绕；
- 序号冻结后恢复（ACK 中断 / DTX）必须自愈；`seq_realign` 只在真实断点（无更晚时间戳待播包）时计数，普通乱序不计；
- 序号跨度超过 32767 的断流必须自愈；
- 设备钟差观测间隔超过 `RATE_OBS_GAP_RESET_S`（3 s）整窗 reset 并重建基准；
- 设备钟差前馈：未攒够 `RATE_MIN_BUCKETS` 不发布；200 ppm / −300 ppm 钟差在 30 s 窗内
  误差 ≤15 ppm；网络到达抖动不进入观测；钳位 ±`RATE_FEEDFORWARD_MAX`；
  `reset()` 后重新起算；设备帧跳变超过 `RATE_JUMP_MAX_SAMPLES` 时旧窗口作废；
- 漂移限速：5 ms 间隔下步进不超过 0.5×`RATIO_SLEW_STEP`（按 `dt_ms/FRAME_MS` 缩放，不再 `max(1.0)`）；
- 反馈 PI：目标水位上不动；偏大给正比率、偏小给负比率且 |Δu| ≤ `RESAMPLE_MAX_ADJUST`；
  单次变化 ≤ `RATIO_SLEW_STEP`×(dt/10 ms)；闭环仿真收敛到目标且**无静差**；
  抗饱和生效；±4 ms 抖动带内比率几乎不动；`dt` 不足 `PI_MIN_UPDATE_MS` 时不出量；
  44.1 kHz 设备率下同样收敛；
- 调度节流：`ring_ms >= DECODE_LIMIT_MS` 时不生产；`ring_ms <= PLC_LEAD_MS` 才补 PLC；
  阈值序 `PLC_LEAD_MS < DECODE_LIMIT_MS < WATER_TARGET_MS`；
- 重采样器：48k→48k 与 48k→44.1k 的输出帧数正确、跨块相位连续、DC 精确通过、
  块边界无台阶、12 kHz 幅度波动 <0.1 dB、比率钳位；截止/抽头按最坏比率动态扩展
  （44.1→48 为 48 抽头、48→44.1 为 54、96→48 为 96、192→48 为 194、384→48 为 386，历史长度随表动态），
  降采样截止按 `0.5 / max(1, worst_ratio)` 量化；`max_output_frames(frames)` 给出按次紧上界
  （仅 `frames <= MAX_INPUT_FRAMES(4096)` 时不超过 `MAX_OUTPUT_FRAMES`）；
- JNI 句柄：类型化全局注册表分配单调正 `jlong` ID（非零、不复用），按类型校验；0/负/过期/错类型句柄安全返回默认值；
  destroy 原子摘除且幂等，在途调用持 `Arc`；`ConnectPayload/ConnectAckPayload.encode` 非法返回 null；
  `read_device_id` 要求精确 8 字节；JNI 入口按协议上限先拒绝超长输入；
- 水位边界：`ring_ms` 在 `PLC_LEAD_MS` 上下切 PLC/正常、在 `DECODE_LIMIT_MS` 上下切生产/暂停；
  设备缓冲为 10/20/30/50 ms 时 PLC 仍由 PCM 环触发。

**Opus**

- 10 ms 解码返回 480 采样；解码输出缓冲只给 480 样本，非 480 帧（2.5/5/20/40 ms）在调用前拒绝；
- PLC 每次返回 480 采样；`decode_fec` 只交一帧容量，无 LBRR/上一包 CELT-only 时不计 FEC；`decode`/`decode_fec` 失败或 PLC 后上一包模式记未知，保守不计 FEC，直到下一次成功解码恢复；
- 超过 1275 字节的包被拒绝；
- DTX 1–2 字节包可解码并正常占号。

### 11.2 跨端一致性

v1.5.0 起协议只有一份实现（Rust，见 [ARCHITECTURE.md](ARCHITECTURE.md)「协议单一实现」）：Kotlin 通过 JNI
调用同一份代码，不再存在"两份实现跑偏"。一致性由三道闸门看守：

- `Udp2CalProtocolTest`（当前 65 例）在桌面 JVM 上加载 `udp2cal_protocol.dll`，与 Android 真机跑的是
  **同一份机器码**：字节向量、回绕、边界、JNI 句柄安全与参数校验全部覆盖；
- `nativeConstantsMatchKotlinConstants` / `nativeRealConstantsMatchKotlinConstants`：Rust 导出的
  57 个整数常量与 7 个浮点常量必须与 Kotlin 的 `const val` 逐项相等（Kotlin 常量仅为编译期需要）；
- 附录 B 的十六进制向量仍是跨版本（v3 各实现）的互通基准：换实现、换语言时以它为准。

测试数量（当前代码树，离线运行）：`protocol/` `cargo test` 默认 126 项、`--features jni` 139 项；
Windows `cargo test` 174 单测 + 2 集成；Android `:app:testDebugUnitTest` 193 项；Python `scripts/tests` 175 项；
`scripts/wifitest/test_app.py` 28 项；`tools/probe` `cargo test` 13 项。

### 11.3 集成测试

在局域网/本机用网络损伤工具模拟：

- 0%、1%、3%、5%、10% 随机丢包；
- 0–50 ms 乱序；
- 1–100 ms 抖动；
- 重复包；
- 突发丢失 100–500 ms；
- 200 ms 时间戳跳变/发送端重启；
- DTX 静音 1–10 s 后恢复；
- 64 / 128 / 256 / 384 / 512 kbps（五档，滑块）；
- FEC 开启与关闭（DRED 本版不启用，见第八章/BUILD）；
- Windows 44.1 kHz 输出设备；
- Android 44.1/48 kHz 输出；
- 反向开关切换；
- 断网 1 s / 5 s / 30 s 后重连；
- 连续运行 1 小时以上。

### 11.4 验收标准

1. 音频路径无 `sleep`、无 PLC 定时器、无重排衰减定时器、无 3 秒漂移 EMA。
2. 发送端无应用层音频队列；发送线程单帧处理时间稳定。
3. 接收端稳态总水位维持在 `WATER_TARGET_MS` 附近。v1.4.0 验收口径（关闭扫描后的环境）：
   `water_ms` 中位 150±20 ms、标准差 <25 ms；`adjust_ppm` 贴 ±5000（顶满）的时间占比 <5%；
   PLC <2 次/分；接收端可听点延迟（`now − arrival(audible_ts)`）无持续增长；30 min 内无单向
   漂移；稳态比率残差 <20 ppm。端到端延迟还包含采集/编码/发送/网络，不能用单一 ≤190 ms
   一刀切，必须另做发送端打点与录音对齐。强抖动网络下水位数标准差做不到 <10 ms（实测
   31–64 ms）——那是网络交付节奏的函数，不是控制器的函数，所以验收取 25 ms；超出上述目标
   时应先按 §7.10.1 重定目标，而不是放宽验收。
4. 设备钟差与网络抖动分离：
   - 仅设备时钟误差（±200/±300 ppm、无网络抖动）时，前馈收敛、`adjust_ppm` 稳定、
     音高稳定、阶跃裁剪不增长；
   - 仅网络攒批（90 ms 一次补齐）时，单次增长不触发裁剪，`adjust_ppm` 不被单次到达
     推走，无周期性变调；
   - 阶跃积压持续 >1.5 s 时，阶跃裁剪增长而 `plc` 不增长，接缝无爆音；
   - 单包丢失/200 ms–2 s 断流：PLC 上限、静音、恢复与 resync 行为符合 §7.5/§7.6。
5. 丢包时只在 PCM 环见底（`ring_ms <= PLC_LEAD_MS`）后 PLC；设备缓冲为 10/20/30/50 ms
   时都必须在欠载前补 PLC；真实包恢复后 PLC 停止。
6. DTX 静音不导致断连；恢复时能正确重同步。
7. 任意 RTP 包不超过 1287 字节；任意 UDP/IP 包不超过 1315 字节。
8. 序列号/时间戳回绕不产生爆音或长时间静音。
9. 重连使用新 SSRC；旧包不进入新会话。
10. Windows cpal 回调无锁、无分配、无 Opus 调用。
11. Android AudioTrack 写线程无应用层 PCM 队列、无 `soTimeout` 驱动。
12. 1 小时连续运行无内存增长、无无界队列、无明显漂移。
13. 两端控制包字节级一致。

### 11.5 已知限制

**已通过实现解决**（不再列为风险，留作记录）：WASAPI 环回事件驱动、44.1 kHz 设备的播放头换算、
FEC 的超限保护（码率上限 512 kbps，最坏情况 640 + 冗余仍远低于 1275 字节）。
实测与校准流程见 [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md)。

仍然存在、且**不打算在本版解决**的限制：

1. **Android 蓝牙输出**：蓝牙链路延迟远大于 60 ms，且不同编解码器差异巨大。
   本版不为此提高目标水位（那会让有线用户白白多等），需要时由上层应用自行补偿。
2. **AudioTrack 播放头精度**：不同厂商 `getPlaybackHeadPosition()` 的粒度不同（典型 5–20 ms，
   低延迟模式下更细）。协议侧只要求播放头单调，不假设其精度。
3. **Wi-Fi 抖动**：正向 / 反向默认 120 ms 的目标水位（2.4 GHz 实测折中，见
   LATENCY_CALIBRATION.md §5.3）在关闭扫描后的常见家用/办公环境（稳态空档 68–90 ms）可覆盖
   常规抖动，偶发台阶由阶跃吸收（§7.10.2）兜住。若环境重新出现数百毫秒级断供，
   表现会转向 PLC 与阶跃裁剪，而不是自动抬水位——抬水位会把延迟永久留在链路上；
   此时在对应端的“预期延迟”里重定目标（§7.10.1）；Windows 也可用
   `UDP2CAL_WATER_TARGET_MS`（仅注册表未设置时生效）。
4. **干净断代**：v2/v3 不能互通，发布时必须同时升级两端（见第二章）。
5. **已知安全残留风险（v3 不修复）**：CONNECT 无认证且源地址可伪造。同网段攻击者可伪造单播源 IP（及端口）发送合法 CONNECT，使 Windows 在 Ready 状态下建立绑定并把环回音频 RTP 发往任意单播 `IP:port`（反射/信息泄露）。当前缓解为 CONNECT 参数变更限流（突发 4、稳定 2/s）、重启请求合并队列与绑定代号、单播源校验、发现限流/输入校验、4.5 s 无 CONNECT 超时释放；彻底修复需要协议 v4 的带 cookie/认证握手（不在本次协议线格式范围内）。

---

## 十二、安全边界

v3 的安全模型与 v2 相同，仅适用于可信局域网：

- 控制包和 RTP 均为明文；
- `device_id` 和 SSRC 不是密码学凭据，且随 `DISCOVER_REPLY` 明文发送；
- 源地址/SSRC 校验只能降低误连和普通串流风险；非单播源、未指定/广播/组播及 IPv4-mapped 源会被直接拒绝；
- Windows 端没有本机确认或配对机制：Ready 时任何能发送合法 CONNECT 的局域网主机都可直接建立绑定，成为绑定设备并可收到反向音频；
- 占用期间对异设备 CONNECT 的静默忽略只防抢占现有会话，不验证对方身份；同设备 CONNECT 必须同时匹配 `device_id` 与源 IP+端口，源 IP+端口不匹配的同设备 CONNECT 直接丢弃（不再因 `device_id` 碰撞回复 `CONNECT_ACK`）。但源地址可被伪造，因此这不是认证；
- **残留风险（已知、本版不修复）**：伪造绑定源 IP+端口的无认证 CONNECT 在 Ready 状态可触发绑定，使 Windows 把环回音频 RTP 发往攻击者指定的单播 IP:port（UDP 反射/音频内容泄露）；占用期也可被同源伪造保活。缓解措施见 §5.4/§5.6/§11.5，不能根治；
- 不防御同网段主动注入、窃听、重放、DoS；
- 不实现 SRTP、DTLS、认证或密钥交换；彻底修复需协议 v4 的带 cookie/认证握手与密钥派生。

部署建议：

- 仅在可信 Wi-Fi/有线局域网使用；
- Windows 防火墙只放行必要的 UDP 端口；
- 不要在公共 Wi-Fi、咖啡馆、宿舍共享网络等不可信环境使用；
- 后续若需公网/不可信网络，必须引入 SRTP/DTLS、认证会话或受控中继，不属于 v3。

---

## 附录 A：RTP 头字段速查

| 字段 | 位宽 | 值 |
|------|------|----|
| V | 2 | 2 |
| P | 1 | 0 |
| X | 1 | 0 |
| CC | 4 | 0 |
| M | 1 | 0/1 |
| PT | 7 | 111 |
| seq | 16 | 随机初值，逐包 +1 |
| timestamp | 32 | 随机初值，每 10 ms +480 |
| SSRC | 32 | 每方向随机非零 |
| payload | 1..1275 | Opus |

## 附录 B：测试向量

### B.1 RTP

```
输入：
  V=2, P=0, X=0, CC=0
  M=1, PT=111
  seq=0x1234
  ts=0x000004B0
  ssrc=0xDEADBEEF
  payload=F8 FF FE

输出：
  80 EF 12 34 00 00 04 B0 DE AD BE EF F8 FF FE
```

### B.2 序列号回绕

```
0xFFFF + 1 = 0x0000
扩展序列号：65535 -> 65536
```

### B.3 时间戳回绕

```
0xFFFFFF00 + 480 = 0x000000E0
扩展时间戳：0xFFFFFF00 -> 0x1000000E0
```

### B.4 控制头

```
版本=0x03，type=1，payload_len=15
device_id=01 23 45 67 89 AB CD EF

头：
  03 00 01 00 0F 00 00 01 23 45 67 89 AB CD EF
```

### B.5 CONNECT 负载

```
C3 50 11 22 33 44 6F 0A 03 01 04 03 00 00 05

reverse_port=0xC350 (50000)
forward_ssrc=0x11223344
payload_type=0x6F (111)
frame_ms=0x0A (10)
complexity=3
signal=1 (voice)
bandwidth=4 (FB)
opus_flags=0x03 (VBR + DTX)
bitrate_kbps=0 (auto)
packet_loss=5
```

### B.6 CONNECT_ACK 负载

```
AA BB CC DD 6F 0A 11 22 33 44

reverse_ssrc=0xAABBCCDD
payload_type=0x6F (111)
frame_ms=0x0A (10)
forward_ssrc=0x11223344
```

### B.7 包长边界

```
Opus 负载 1275 字节
RTP 包 1287 字节
UDP/IP 1315 字节
```

---

## 附录 C：v2 → v3 关键差异

| 项目 | v2 | v3 |
|------|----|----|
| 媒体包 | 15 字节私有头 + Opus | 12 字节 RTP 头 + Opus |
| 媒体身份 | 每包 device_id | 控制面绑定 + SSRC |
| 媒体序号 | u8 | RTP u16 + 扩展 |
| 媒体时间戳 | 无 | RTP 48 kHz |
| 帧长 | 20 ms 为主 | 固定 10 ms |
| 音频时钟 | 定时器/队列水位混合 | 声卡播放头唯一时钟 |
| 发送端 | 有队列/协程 | 无队列，直接发送 |
| 接收缓冲 | 自定义 ReorderBuffer | 扩展 seq/ts 抖动缓冲 |
| PLC | 定时器触发 | 播放头到期触发 |
| 控制版本 | 0x02 | 0x03 |
| 兼容 | 仅 v2 | 仅 v3，干净断代 |
| 最大码率 | 1024 kbps（有超限风险） | 512 kbps，严格 ≤1275 字节负载 |
