**[English](README.md) | 中文**

# UDP2CAL

**超轻量低延迟双向音频串流：Android ↔ Windows，基于 UDP/Opus。**

把 Android 手机当作电脑的麦克风与扬声器：手机麦克风音频经 Opus 编码通过局域网送达 PC 的虚拟声卡，PC 扬声器音频反向回传到手机听筒。

```
Android 手机 ↔ 双向音频 ↔ Windows PC
正向: 手机麦克风 → Opus 编码 → UDP → PC → WASAPI → VB-Cable → 任意应用
反向: PC 扬声器 → WASAPI Loopback → Opus 编码 → UDP → 手机听筒/扬声器
```

---

<div align="center">
  <a href="https://www.bilibili.com/video/BV1HASnzvEFu/">
    <img src="https://i1.hdslb.com/bfs/archive/24c27f63ac59f98af12f8e2982947eb9dd73f53d.jpg" width="560" alt="UDP2CAL 使用教程视频" />
  </a>
  <br>
  <sub>▶ <a href="https://www.bilibili.com/video/BV1HASnzvEFu/">在 Bilibili 观看使用教程视频</a></sub>
</div>

---

## 快速开始

```bat
build.bat win --release                              :: 编译 Windows 接收端
build.bat android --abi arm64-v8a --release          :: 编译 Android 客户端
build.bat doctor --fix                               :: 环境体检与自动修复
```

不带参数运行 `build.bat` 可进入交互式菜单。


**开发**：Windows Rust 1.96+（要求/推荐，`Cargo.toml` 未强制声明版本）、VS Build Tools 2022、CMake 3.22+；Android JDK 17~22、Android SDK 35、NDK 27.0.12077973，外加 Rust `aarch64-linux-android` target（协议层交叉编译成 `libudp2cal_protocol.so`，见 [docs/BUILD.md](docs/BUILD.md)）

---

| Android 主界面                                          | Android 高级设置面板                                          | Android LEGAL                                          |
|:---------------------------------------------:|:---------------------------------------------:|:---------------------------------------------:|
|<img src="docs/assets/android-modern-main.png" width="300" /> | <img src="docs/assets/android-modern-settings.png" width="300" /> | <img src="docs/assets/android-modern-legal.png" width="300" /> |

| PC 资源占用                                          |
|:---------------------------------------------:|
|<img src="docs/assets/windows-usage.png" width="600" /> |


| PC 主界面                                          |
|:---------------------------------------------:|
|<img src="docs/assets/windows-main.png" width="300" /> |

---

## 许可证

© 2026 UDP2CAL Contributors. 本程序为自由软件，以 **GNU General Public License v3.0** 发布，详见 [`LICENSE`](LICENSE)；第三方开源组件许可见 [docs/LEGAL.md](docs/LEGAL.md)。
