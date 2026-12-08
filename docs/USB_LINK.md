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
- 手机 → Windows 方向 selector 恒为 0（Windows 全投递到应用监听口）

RTP 头不带长度、Opus 负载变长，所以 Bulk 上必须自带长度前缀；
`windows/src/usb/frame.rs` 与安卓 `AoaLink` 两侧按同一规则切帧。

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

## 五、Windows 驱动

| 项 | 说明 |
|---|---|
| 需要的驱动 | WinUSB，绑到手机接口与 `18D1:2D00..2D05` |
| 为什么必须装 | AOA 只能由主机发起，而普通模式接口被 `wpdmtp`/`usbstor` 占用，libusb 打不开 |
| 安装方式 | `usb/driver.rs` 内嵌 `vendor/libwdi/x86_64/libwdi.dll`（LGPL，运行期释放后 `LoadLibraryW`） |
| 覆盖范围 | AOA 固件 ID 与手机品牌无关，一台机器装一次；普通模式接口需按机型 VID/PID 装一次 |
| 提权 | 未提权时 `ShellExecuteW(runas)` 启自身 `--usb-install-driver` 子进程，结果落盘 + 弹框 |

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

## 七、带宽与延迟实测

| 场景 | 结果 |
|---|---|
| 512 kbps / 10ms 顺序帧（30s） | 3000/3000 帧，0 丢帧 0 乱序，RTT avg 0.99ms p95 3.08ms |
| 2048 kbps / 10ms（5s） | 500/500 帧，0 丢帧，RTT avg 1.00ms |
| 实机 Opus 384 kbps + 反向 384 kbps | 正向 6188 包 / 反向 3025 包（30s），0 丢包 0 迟到，水位 20ms |

USB 2.0 Bulk 的余量远大于音频需求；实测瓶颈在手机端 CPU（`Reverse` 编码）而非链路。

## 八、测试工具

`scripts/aoatest/`（不参与业务构建）：

| 工具 | 用途 |
|---|---|
| `aoa_probe.py` | 枚举 + `GET_PROTOCOL` + 完整握手 |
| `aoa_link.py` | 配件端点 + 逐帧回显校验 |
| `aoa_throughput.py` | 定帧间隔顺序包吞吐/时序测试 |
| `android-aoa/` | 最小回显 APK（无 Gradle 出包） |
| Windows `aoa_selftest`（`--driver-check` / `--framed-echo` / `--kbps`） | 纯 Rust 等价验证 + libwdi ABI 自检 |
