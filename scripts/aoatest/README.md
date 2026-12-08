# AOA（Android Open Accessory）连通性测试

免 ADB / 免 Root 的 USB 字节流链路验证，与 UDP2CAL 业务代码无关。

## 文件

| 文件 | 作用 |
|---|---|
| `aoa_probe.py` | 枚举 + `GET_PROTOCOL(51)`；`--start` 时执行完整握手 `51 -> 52x6 -> 53` |
| `aoa_link.py` | 打开配件设备、找 Bulk 端点、发帧并校验回显（`--echo-wait` 等手机接管） |
| `run_test.ps1` | 一键：kill adb -> 握手 -> 回显校验 |
| `android-aoa/` | 手机端最小回显 App（`com.udp2cal.aoatest`），含 `build.ps1` 无 Gradle 出包 |

## Windows 环境（一次性）

1. `pip install pyusb libusb-package`
2. Zadig 把手机接口绑成 WinUSB：
   - 普通模式：`VID_2D95&PID_6012`（或各机型自己的 VID/PID）的接口
   - 配件模式：`VID_18D1&PID_2D00`
   - ⚠️ 绑定后 MTP/文件传输会失效；回滚：设备管理器卸载设备并删除驱动 -> 扫描硬件改动
3. 装手机端 App：`pwsh -File android-aoa/build.ps1` 后用 adb `install -r build/aoa-echo.apk`

## 关键坑（实测）

- **USB 调试必须关**：调试打开时手机变复合设备，adb 占住 WinUSB 接口，主机侧 `GET_PROTOCOL` 报 `Access denied`。
- 配件模式下手机几秒内会自动退回 MTP —— 前提是没有 App 打开配件 FD。手机端 App 必须**先在前台轮询**或响应 `USB_ACCESSORY_ATTACHED`。
- `libusb_claim_interface` 在 WinUSB 复合设备上可能返回 `NOT_SUPPORTED`；伪造成已 claim 会导致
  `winusbx_submit_bulk_transfer: unable to match endpoint to an open interface`。必须真实 claim。
- 配件字符串（manufacturer/model）必须在主机 `aoa_probe.py` 的 `STRINGS` 与手机端
  `res/xml/accessory_filter.xml` 中完全一致。

## 吞吐/时序测试

```powershell
python scripts/aoatest/aoa_probe.py --start                       # 先握手
python scripts/aoatest/aoa_throughput.py --kbps 512 --frame-ms 10 --seconds 10
```

帧格式 `UDP2C`(5B) + seq(u32) + len(u32) + payload；负载 = kbps*1000/8 * frame_ms/1000。
统计项：实际上/下行码率、逐帧 seq 顺序（缺口=丢帧、倒退=乱序）、RTT min/avg/p95/max、抖动。

## 用法

```powershell
pwsh -NoProfile -File scripts/aoatest/run_test.ps1        # 期望输出 5/5 回显匹配
```
