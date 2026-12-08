# vendor/libwdi — 内嵌的 WinUSB 驱动安装库

`x86_64/libwdi.dll` 由上游 libwdi 1.5.1 源码本地编译，供 `windows/src/usb/driver.rs`
在运行时释放并调用（`wdi_create_list` / `wdi_prepare_driver` / `wdi_install_driver`），
用于把 WinUSB 绑定到安卓设备，使主机侧 libusb 能发 AOA 控制传输。

## 来源与许可

- 上游：https://github.com/pbatard/libwdi （v1.5.1，与 Zadig 2.9 同源）
- 许可：LGPL-3.0-or-later（见 `COPYING-LGPL`）。本项目以**动态链接**方式使用：
  运行时把 DLL 释放到 `%LOCALAPPDATA%\UDP2CAL\libwdi.dll` 后 `LoadLibraryW`，
  可自行替换该文件。上游源码公开，重建脚本见 `scripts/deps/build-libwdi.ps1`。
- 本 DLL 版本：1.5.1.792

## 本地构建裁剪（脚本自动施加）

`scripts/deps/build-libwdi.ps1` 会修改 `libwdi/embedder_files.h` 的 `embeddable_fixed[]`，
去掉三类**本机不存在/本项目不使用**的嵌入资源，其余保持上游不变：

| 去掉的内容 | 原因 |
|---|---|
| `WdfCoInstaller0*.dll` / `winusbcoinstaller2.dll`（Windows Kits 8.0 redist） | Win8+ 由系统提供，本机 SDK 也无此文件 |
| `libusb0/*`（libusb-win32 二进制） | 本机不存在，且本项目只用 WinUSB |
| `libusbK/*`（libusbK 二进制） | 同上 |

仍保留：`installer_x86/x64/arm64.exe`（自签名证书安装与驱动安装的实际执行者）、
`winusb.inf.in`、`*.cat.in` 等 INF/CAT 模板。

## 为什么需要它

Windows 上没有通用的"安卓设备 → WinUSB"自动绑定：

- AOA 只能由主机发起，所以要先能打开手机**普通模式**的接口发 51/52/53；
- 手机普通模式接口被 `wpdmtp`/`usbstor`/`usbccgp` 占用，libusb 打不开（`Access`/`NotSupported`）；
- 切入配件模式后设备变成 `18d1:2d00..2d05`，同样没有驱动。

所以程序需要能对"当前接入的安卓设备"和"18d1:2d0x"两类硬件 ID 安装 WinUSB——
这正是 Zadig 手动做的事，这里改成程序内一键完成（UAC 一次）。
