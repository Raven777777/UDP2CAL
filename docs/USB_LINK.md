# USB（AOA）链路架构

> 相关文档：[系统架构](ARCHITECTURE.md) · [协议规范](PROTOCOL_V3_RTP.md) · [构建说明](BUILD.md)

把整条音频链路从 Wi-Fi/UDP 搬到 USB 线上。核心设计取舍：**不碰音频与协议代码**——
用一条虚拟 UDP 隧道把 USB 伪装成 loopback 网络，`ForwardLink` / `ReverseLink` /
`ControlLoop` / `session` 全部零改动。

---

## 一、总体数据流

```
┌──────────────────────────── Android ────────────────────────────┐
│                                                                 │
│  ForwardLink ──RTP──▶ UdpSender ─┐                              │
│                        ▲         │ UDP 127.0.0.1:47555          │
│                        │ACK      ▼                              │
│                  ┌─────────────────────┐                        │
│                  │  AoaTunnel          │  selector 0 = 正向套接字│
│                  │  47555 ◀──▶ 47556   │  selector 1 = 反向套接字│
│                  └─────────┬───────────┘                        │
│                            │ u16 长度前缀分帧                    │
│                  ┌─────────▼───────────┐                        │
│                  │  AoaLink            │ 轮询/权限/读写线程       │
│                  │  u16 帧 ⇄ Bulk 端点  │ 会话归属化释放           │
│                  └─────────┬───────────┘                        │
└────────────────────────────┼────────────────────────────────────┘
                             │  USB 线（AOA：bulk IN 0x81 / OUT 0x01）
┌────────────────────────────┼────────────────────────────────────┐
│                  ┌─────────▼───────────┐                        │
│                  │  usb/tunnel.rs      │ 身份 47557 → 应用 44044 │
│                  │  up: UDP→USB        │ 反向 47556 接反向 RTP   │
│                  │  down: USB→UDP      │ 公平轮转，互不饿死       │
│                  └─────────┬───────────┘                        │
│                            │ UDP 127.0.0.1:44044                │
│                  ┌─────────▼───────────┐                        │
│                  │  session / net.rs   │ P2P 绑定、抖动缓冲      │
│                  └─────────┬───────────┘                        │
│                            ▼                                    │
│                     VB-Cable / 声卡                              │
└──────────────────────────── Windows ────────────────────────────┘
```

## 二、端口约定（两端必须一致）

| 端口 | 位置 | 用途 |
|---|---|---|
| `47555` | 手机 | 隧道监听口；`UdpSender` 在 USB 模式下把目标改成 `127.0.0.1:47555` |
| `47556` | 两端 | 手机反向套接字固定监听；Windows 隧道也绑它来接应用发出的反向 RTP |
| `47557` | Windows | 隧道**身份端口**：`session` 眼里的"手机地址"。固定值，拔插重建后依然有效 |

Windows 侧应用端口沿用配置里的 `listen_port`（默认 44044），隧道把手机来的包投递到
`127.0.0.1:{listen_port}`，源端口恒为 47557。

## 三、帧格式

```
USB Bulk 字节流
└─ u16 LE 长度  ┬─ 1 字节 selector ┬─ 原始 UDP 数据报 ─┘
                │                  │
                └ 2 字节前缀 ───────┘
```

- `selector 0`：投递给手机的**正向发送套接字**（源地址由隧道记住；ACK/控制回包走这里）
- `selector 1`：投递给手机的**反向套接字**（47556）
- `selector 2`：**控制帧**，由手机端隧道拦截、不转给 UDP；`[2, cmd]`，`cmd=1` 开始采集、`0` 停止
- 手机 → Windows 方向 selector 恒为 0（Windows 全投递到应用监听口）

RTP 头不带长度、Opus 负载变长，所以 Bulk 上必须自带长度前缀；
`windows/src/usb/frame.rs` 与安卓 `AoaLink` 两侧按同一规则切帧。两端都按**借用窗口**处理：
Windows `FrameReader::next()` 返回 `&[u8]`（读游标，不搬移剩余字节），安卓
`Listener.onFrame(payload, offset, length)` 直接给出复用缓冲里的区间；回调必须
同步消费完，不能保存引用。写侧会把队列里已就绪的帧合并进一个 ≤64 KiB 的 batch，
一次 Bulk 写提交（稳态仍是一帧一写，不额外等待）。

## 四、链路状态机

```
        ┌──────────┐  托盘/设置开关    ┌──────────┐
        │ Disabled │◀────────────────▶│ Probing  │
        └──────────┘                  └────┬─────┘
                                           │ bring_up()
                        ┌──────────────────┼──────────────────┐
                        ▼                  ▼                  ▼
                  ┌──────────┐      ┌───────────┐      ┌──────────┐
                  │ NoDevice │      │ NoDriver  │      │  Linked  │
                  └──────────┘      └───────────┘      └────┬─────┘
                        ▲                  ▲                │ 建隧道
                        │                  │                ▼
                        └──── 看门狗每 2s 检测 ◀──── 配件消失/读失败
```

- `bring_up()`：普通模式下 `GET_PROTOCOL(51) → SEND_STRING(52)×6 → START(53)`，
  等设备重枚举成 `18d1:2d00`，重新 open 并 claim interface
- 看门狗：`accessory_present()` 只枚举不打开，发现配件消失即重新握手（拔插自愈）
- 驱动缺失（`NoDriver`）→ 托盘「安装 USB 驱动」（libwdi 内嵌，UAC 一次）

### 联动启动（USB 专属）

USB 链路上 Windows 是"主控"：点「启动」时除了自己进入监听态，还会通过隧道下发
`[selector=2, cmd=1]`，安卓端 `AoaTunnel` 收到后直接 `startForegroundService(CaptureService)`
并让服务进入采集态（`EXTRA_AUTO_START`）；点「停止」下发 `cmd=0` 对称地停采集。
若链路是后于「启动」才就绪，隧道建立时也会补发一次。

UDP 模式没有这条控制通道（对端可能是任意设备），仍然由用户在手机上手动点「启动」。

## 五、Windows 驱动与首次安装

| 项 | 说明 |
|---|---|
| 需要的驱动 | WinUSB，绑到手机接口与 `18D1:2D00..2D05` |
| 为什么必须装 | AOA 只能由主机发起，而普通模式接口被 `wpdmtp`/`usbstor` 占用，libusb 打不开 |
| 安装方式 | `usb/driver.rs` 内嵌 `vendor/libwdi/x86_64/libwdi.dll`（LGPL，运行期释放后 `LoadLibraryW`） |
| 提权 | 未提权时 `ShellExecuteW(runas)` 启自身 `--usb-install-driver` 子进程；结果落盘 `%LOCALAPPDATA%\UDP2CAL\usb_driver.log` 并弹框逐条列出 |

### 关键：AOA 固件 ID 的驱动是**预装**的

配件设备 `18D1:2D00..2D05` 只在握手之后才出现，而握手又需要驱动——先有鸡还是先有蛋；
更麻烦的是配件模式无驱动时 ROM 几秒就把手机踢回 MTP，等它出现再装根本来不及。

因此 `driver.rs` 的安装流程是两步：

1. **对当前接入的设备**（普通模式，任意已知安卓 VID）逐接口绑 WinUSB
2. **对 `18D1:2D00..2D05` 预装驱动包**：用 libwdi 生成 INF/CAT，
   再 `pnputil /add-driver <inf> /install` 放进驱动库 —— 设备出现时 PnP 自动匹配

结果：**从零安装只需要一次 UAC**，不需要"等设备切过去再装第二次"。

### 从零首次安装（实机验证过的步骤）

```text
① pnputil /delete-driver <oem*.inf> /uninstall     # 清掉旧的 WinUSB 绑定（管理员）
   验证：手机回到 wpdmtp / usbstor；aoa_selftest 退出码 4（NoDriver）
② 托盘 → USB → 「安装 USB 驱动」→ 确认 UAC
   验证：pnputil /enum-drivers 出现 udp2cal_aoa_2d00..2d05（Provider=libwdi）
③ 托盘 → USB → 「USB 链路：已停用（点击启用）」
   验证：日志 "USB: 已连接 2d00" → "隧道已建立：身份 127.0.0.1:47557"
        设备栈里 18D1:2D00 自动匹配到预装包，problem=0
④ 手机 App 点「启动」
   验证：[RTP] 收= 与 [Reverse] 30s: 包= 持续增长，丢包 0
```

一轮实测数据（清空驱动后重装）：

```
[RTP] 收=5794 字节=3708160 迟到=0 重复=0 溢出=0 重同步=0 PLC=0 FEC=0 水位=20ms
[Reverse] 30s: 包=3029 字节=1974908 编码错误=0 丢样=0 发送错误=0 发送中断=0
[Latency] 总延迟≈98ms（水位 105ms = 抖动 20 + 解码 85）比率 +0.018%
```

## 六、踩过的坑（改动前必读）

| # | 现象 | 根因 | 修法 |
|---|---|---|---|
| 1 | 主机 `GET_PROTOCOL` 报 access denied | USB 调试开着，adb 占住 WinUSB 接口 | 使用 USB 链路时必须关闭调试 |
| 2 | 手机几秒后退回 MTP | 没有 App 打开配件 FD | 常驻轮询 + 前台服务，别依赖一次性 attach 回调 |
| 3 | `unable to match endpoint to an open interface` | 伪造"已 claim" | 必须真实 `claim_interface` |
| 4 | 手机一帧不发 | ACK 源端口硬校验（隧道身份端口不是配置端口） | `expectedAckPort = -1` 端口通配 |
| 5 | 反向串流时反复断连 | 隧道上行"排空一个套接字再轮下一个"，反向流把 ACK 饿死 | 非阻塞 + 每轮每套接字限 16 个 + 空闲 sleep 1ms |
| 6 | 设备被拖死 | `read()` 返回 -1 时 `continue` → 100% CPU 自旋 | EOF 退出循环，0 字节 sleep(1) |
| 7 | `OPEN → write EBADF` 每秒循环 | fd 号复用 + 释放逻辑没有会话归属 | 线程绑定自己的 PFD；`pfd !== mine` 时拒绝释放；open 前 join 旧线程 |
| 8 | 托盘开关关不掉 | `CheckMenuItem` 勾选位兼职显示与状态，muda 还会自动翻转 | 状态写进菜单项文字，只有应用侧可写 |
| 9 | 拔插后"配件恢复但连不上" | 隧道重建换身份端口，`session.peer.addr` 失效 | 身份端口固定 47557 |
| 10 | 报 "Entity not found" 而不是"缺驱动" | 无 WinUSB 时 `dev.open()` 仍成功，只有控制传输返回 `NOT_FOUND` | `NotFound/NotSupported/Access/Pipe` 统一归为 `NoDriver` |
| 11 | 配件无驱动时被判定成"没插手机" | 无驱动设备 libusb 连描述符都读不到 | 存在性改用 PnP 层 `CM_Get_Device_ID_ListW`（并自行校验 `VID_18D1&PID_2D0` 前缀，该 API 的 filter 语义不可靠） |
| 12 | 装驱动赶不上 ROM 踢回 MTP | 配件模式无驱动存活时间很短 | 驱动包**预装**进驱动库，PnP 自动匹配（见第五节） |

## 七、带宽与延迟实测

| 场景 | 结果 |
|---|---|
| 512 kbps / 10ms 顺序帧（30s） | 3000/3000 帧，0 丢帧 0 乱序，RTT avg 0.99ms p95 3.08ms |
| 2048 kbps / 10ms（5s） | 500/500 帧，0 丢帧，RTT avg 1.00ms |
| 实机 Opus 384 kbps + 反向 384 kbps | 正向 6188 包 / 反向 3025 包（30s），0 丢包 0 迟到，水位 20ms |

USB 2.0 Bulk 的余量远大于音频需求；实测瓶颈在手机端 CPU（`Reverse` 编码）而非链路。

## 八、测试工具

`tools/aoatest/`（不参与业务构建）：

| 工具 | 用途 |
|---|---|
| `aoa_probe.py` | 枚举 + `GET_PROTOCOL` + 完整握手 |
| `aoa_link.py` | 配件端点 + 逐帧回显校验 |
| `aoa_throughput.py` | 定帧间隔顺序包吞吐/时序测试 |
| `android-aoa/` | 最小回显 APK（无 Gradle 出包） |
| Windows `aoa_selftest`（`--driver-check` / `--framed-echo` / `--kbps`） | 纯 Rust 等价验证 + libwdi ABI 自检 |
