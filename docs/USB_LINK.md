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
- 驱动缺失（`NoDriver`）→ 托盘「安装 USB 驱动」（libwdi 内嵌，UAC 一次）；
  托盘另有「卸载 USB 驱动」（驱动库里没有本程序的包时置灰），见第五节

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
| 提权 | 未提权时 `ShellExecuteW(runas)` 启自身 `--usb-install-driver` / `--usb-uninstall-driver` 子进程；结果落盘 `%LOCALAPPDATA%\UDP2CAL\usb_driver.log` 并弹框逐条列出 |
| 结果回传 | 子进程写 `%LOCALAPPDATA%\UDP2CAL\driver_result.txt`（`op/ts/seen/ok/failed/detail`），主进程按「ts 不早于本次请求」轮询 —— `ShellExecuteW` 拿不到子进程输出，这是唯一的回传通道 |
| 识别指纹 | 驱动库里 `Original Name = udp2cal_*.inf`、`Provider Name = libwdi`。卸载与「已安装」判定都靠它，不维护清单 |

### 关键：AOA 固件 ID 的驱动是**预装**的

配件设备 `18D1:2D00..2D05` 只在握手之后才出现，而握手又需要驱动——先有鸡还是先有蛋；
更麻烦的是配件模式无驱动时 ROM 几秒就把手机踢回 MTP，等它出现再装根本来不及。

因此 `driver.rs` 的安装流程是两步：

1. **对当前接入的设备**（普通模式，任意已知安卓 VID）逐接口绑 WinUSB
2. **对 `18D1:2D00` / `2D01` 预装驱动包**：用 libwdi 生成 INF/CAT，
   再 `pnputil /add-driver <inf> /install` 放进驱动库 —— 设备出现时 PnP 自动匹配
   （只预装这两个：`2D02..2D05` 是 AOA **音频**变体，本程序不发音频能力字符串就不会出现）

结果：**从零安装只需要一次 UAC**，不需要"等设备切过去再装第二次"。

### 预装是幂等的

`prestage_aoa` 先跑一次 `probe()`，同名包（`udp2cal_aoa_2d0N.inf`）已在驱动库里就跳过。
历史实现每次点「安装」都重新预装：libwdi 把 `DriverVer` 打成当天日期，`pnputil` 因此
每次都当新包收下，实测同一 PID 堆了 3 份（一台机器 20 个 `udp2cal_*` 包）。
现在只在缺失时补，堆不起来了。

### 卸载：只删本程序装的东西

托盘 → USB → 「卸载 USB 驱动」（驱动库里没有本程序的包时**整项不出现**）。实际动作：

| 类别 | 实体 | 处理 |
|---|---|---|
| 驱动库包 | `oemNN.inf` + `DriverStore\FileRepository\udp2cal_*` | `pnputil /delete-driver <oemNN.inf> /uninstall`；失败才 `/force` |
| 本程序释放物 | `%TEMP%\UDP2CAL_libwdi\`、`%LOCALAPPDATA%\UDP2CAL\libwdi.dll` | 全部删除成功后才清理（失败留着便于重试） |
| 签名证书 | `CN=USB\VID_xxxx&PID_xxxx (libwdi autogenerated)` | **不动**：与 Zadig 等 libwdi 工具同款 subject，误删会影响别人的驱动包 |
| 系统 | inbox `winusb.inf`、`setupapi.dev.log`、设备节点 | **不动**（`/uninstall` 已负责解除绑定） |

两条硬约束：

- **不手删 `DriverStore\FileRepository`**：那里的 ACL 与驱动状态库由 Windows 维护，
  手删会让同名包以后再也装不上，必须走 `pnputil`。
- **卸载前先释放设备**：链路持有 libusb 句柄时 `pnputil` 会报 in use。
  实现里先 `SetUsbLink(false)`（Drop 隧道）并置 `driver_busy` 门闩，
  操作期间丢弃链路回报，避免看门狗把刚释放的设备又抢回来。

### 卸载后重新安装：**必须插着手机**

卸载带走的是"手机接口 → WinUSB"的绑定，而 AOA 握手只能从**普通模式**的设备上发起，
所以重新安装时如果手机没插，只能补齐 AOA 预装包、接口一个都绑不上，
启用链路就会看到「USB 缺驱动」。

现在的实现（`driver.rs`）：

- 安装会先等设备最多 `DEVICE_WAIT`（8 s），等不到也继续（预装包照样有用）；
- 安装/卸载都在独立提权子进程里跑，**带进度窗**（步骤文字 + 进度条），主进程同时把同一句进度刷到托盘状态行；
- 报告里**逐设备绑定**与 **AOA 预装**分开计数，`seen == 0` 时绝不说"已绑定"，
  文案直接要求"插好手机再点一次安装"；
- 链路报 `NoDriver` 时窗口提示会给出这一步，而不是只留托盘一行「缺少驱动」。

正确顺序：**插好手机（关闭 USB 调试）→ 托盘「安装 USB 驱动」**（装完自动起链路）。

菜单不靠"上次点了什么"判断状态：启动探测一次、操作完成后重探、另有 15 s 周期探测
（只读 `DriverStore\FileRepository` 目录，几毫秒，不调 `pnputil`），探测结果决定
「卸载」项是否可点。手动 `pnputil`、旧版本残留、别的工具增删都能如实反映。

### 菜单项的可见性

安装与卸载是**两个独立菜单项**，"用了才出现"而不是"置灰"：

| 项 | 何时出现 | 职责 |
|---|---|---|
| 安装 USB 驱动 | 永远 | 绑定当前插着的手机接口 + 预装 AOA 包（幂等）；成功后自动起链路 |
| 卸载 USB 驱动 | 驱动库里有任意 `udp2cal_*` 包 | 删包 + 清自己的释放物；同时停链路 |
| 状态行（禁用） | 永远 | 链路状态（已连接 2d00 / 未连接） |

菜单不放常驻说明行：**细节都在安装/卸载的结果弹窗里**（弹窗会写清"驱动接管了 MTP、
要传文件请先卸载驱动"）。主窗口右下角只有一个 USB 小徽标（仿 VB-Cable）：
装了驱动才出现，文案是「● USB」（点写在字符串里，和顶部 status.* 同一风格），链路通=绿、否则=红；旁边的「● 反向」用颜色表示反向串流是否启用。

**没有「USB 链路」开关**：装了驱动，手机的 MTP/大容量存储接口就被 WinUSB 接管，
此时关掉链路也不能传文件——那个开关只会让人以为"关掉就能两用"。所以语义简化成：
装驱动 = 用 USB 链路；要回到数据线/无线方式，卸载驱动。

链路状态由驱动状态驱动：`apply_driver_state` 里 bound → 起链路、!bound → 停链路，
启动、安装完成、卸载后都走同一条规则，没有"请先启停链路"这一步。

### 装了驱动就不能传文件（实测）

绑定会把手机的 MTP / 大容量存储接口换成 WinUSB，资源管理器里那台手机就消失了：

```
USB\VID_2D95&PID_2D00&MI_00 → oem115.inf (WinUSb Device)   ← 原本是 wpdmtp.inf
USB\VID_2D95&PID_2D00&MI_01 → oem116.inf (WinUSb Device)   ← 原本是 usbstor.inf
```

**这与启停链路无关**：绑定是设备级的，装完就一直生效。所以两条路互斥：

- 要 USB 链路 → 装驱动（一次 UAC）
- 要数据线传文件 / 想用 WiFi 串流 → 卸载驱动（一次 UAC）

托盘说明行会把这件事直接写出来（`usb.hint_bound`），不靠用户猜。


验证：

```powershell
pnputil /enum-drivers | Select-String udp2cal                       # 期望：卸载后为空
Get-ChildItem C:\Windows\System32\DriverStore\FileRepository |
  Where-Object Name -match udp2cal                                  # 期望：空
Test-Path "$env:TEMP\UDP2CAL_libwdi", "$env:LOCALAPPDATA\UDP2CAL\libwdi.dll"   # 期望：False
Get-PnpDevice -Class USBDevice | Where-Object InstanceId -match '18D1'         # 插拔后回到 MTP
```

### 安装/卸载的进度窗

- 深色自绘，与主窗口同一套配色（`#14141A` 背景 / `#212129` 槽 / `#333340` 边框 /
  `#00CC73` 进度）与同款字体（Microsoft YaHei），无标题栏、置顶、不可关闭。
- **干活在工作线程**：`wdi_install_driver` 一次 39 s（见坑 17），跑在 UI 线程上
  窗口会被 Windows 标成「未响应」。现在 UI 线程只泵消息 + 每 100 ms 刷新右下角的
  已用秒数，数字一直走，不会看着像卡死。
- 同一句进度同时写 `driver_progress.txt`，主进程 500 ms 轮询后刷到托盘状态行：
  弹窗被别的窗口挡住也能看到在干什么。

### 从零首次安装（实机验证过的步骤）

```text
① 托盘 → USB → 「卸载 USB 驱动」（等价于 pnputil /delete-driver <oem*.inf> /uninstall）
   验证：手机回到 wpdmtp / usbstor；aoa_selftest 退出码 4（NoDriver）
   插好手机并关闭 USB 调试（这一步漏了，② 只能预装、绑不上接口）
② 托盘 → USB → 「安装 USB 驱动」→ 确认 UAC
   验证：pnputil /enum-drivers 出现 udp2cal_aoa_2d00..2d05（Provider=libwdi）
③ 安装完成后链路自动启动（没有开关要勾）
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
| 13 | 装完驱动后提示/菜单文案不变 | 提权子进程的输出 ShellExecuteW 拿不到 | 子进程写 `driver_result.txt`，主进程按 ts 轮询（见第五节） |
| 14 | 每点一次安装就多 6 个驱动包 | libwdi 的 `DriverVer` 打当天日期，pnputil 当新包收下 | 预装前 `probe()`，同名包已存在就跳过 |
| 15 | 卸载报 "in use" / 删完设备又挂回 WinUSB | 隧道还持有 libusb 句柄；看门狗在操作期间重新握手 | 先 `SetUsbLink(false)` 释放设备 + `driver_busy` 门闩丢弃链路回报 |
| 16 | 卸载后重装，插上手机启用链路却「USB 缺驱动」 | 装的时候手机没插：只预装了 AOA 包，手机接口一个都没绑 | 逐设备绑定与预装分开计数；`seen == 0` 时文案要求"插好手机再装"；安装前等设备 8 s |
| 17 | 首次安装要一两分钟 | 真机耗时表：生成并签名 INF **343 ms**、`pnputil /add-driver` **312 ms**、而 `wdi_install_driver` **39048 ms/接口**——慢的不是签名，是 Windows 的 PnP 驱动替换。旧实现还要为 AOA 配件设备和同一台手机的**第二个接口**各付一次 39 s | 跳过 AOA PID（交给预装包）；一台手机只绑**一个**接口就够（libusb 只用第一个能打开的句柄，已绑过的手机后续整台跳过）；预装缩到 2 个 PID；`pending_install_timeout` 60 s → 15 s；耗时明细落 `usb_driver.log` 的「--- 耗时 ---」段 |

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
