# UDP2CAL
***Bidirectional Audio Streaming over LAN***

**Ultra-lightweight low-latency bidirectional audio streaming between Android and Windows over UDP/Opus.**

**[中文](README.zh.md) | English**

Use an Android phone as your PC's microphone and speaker: the phone's mic audio is Opus-encoded and sent over the LAN to the PC's virtual sound card, while the PC's speaker audio is streamed back to the phone's earpiece.

```
Android phone ↔ bidirectional audio ↔ Windows PC
Forward:  phone mic → Opus encode → UDP → PC → WASAPI → VB-Cable → any application
Reverse:  PC speakers → WASAPI Loopback → Opus encode → UDP → phone earpiece/speaker
```

---

<div align="center">
  <a href="https://www.bilibili.com/video/BV1HASnzvEFu/">
    <img src="https://i1.hdslb.com/bfs/archive/24c27f63ac59f98af12f8e2982947eb9dd73f53d.jpg" width="560" alt="UDP2CAL tutorial video on Bilibili" />
  </a>
  <br>
  <sub>▶ <a href="https://www.bilibili.com/video/BV1HASnzvEFu/">Watch the tutorial video on Bilibili</a></sub>
</div>

---

## Quick start

```bat
build.bat win --release                              :: build the Windows receiver
build.bat android --abi arm64-v8a --release          :: build the Android client
build.bat doctor --fix                               :: environment check with auto-fix
```

Run `build.bat` without arguments for the interactive menu.

**Development**: Windows Rust 1.96+ (required/recommended; not enforced in `Cargo.toml`), VS Build Tools 2022, CMake 3.22+; Android JDK 17–22, Android SDK 35, NDK 27.0.12077973, plus the Rust `aarch64-linux-android` target (the protocol layer is cross-compiled into `libudp2cal_protocol.so`, see [docs/BUILD.md](docs/BUILD.md))

---

| android-modern-main                                          | android-modern-settings                                          | android-modern-legal                                          |
|:---------------------------------------------:|:---------------------------------------------:|:---------------------------------------------:|
|<img src="docs/assets/android-modern-main.png" width="300" /> | <img src="docs/assets/android-modern-settings.png" width="300" /> | <img src="docs/assets/android-modern-legal.png" width="300" /> |

| windows-usage                                          |
|:---------------------------------------------:|
|<img src="docs/assets/windows-usage.png" width="600" /> |

| windows-main                                          |
|:---------------------------------------------:|
|<img src="docs/assets/windows-main.png" width="300" /> |

---

## License

© 2026 UDP2CAL Contributors. This program is free software released under the **GNU General Public License v3.0**, see [`LICENSE`](LICENSE); third-party open-source licenses are listed in [docs/LEGAL.md](docs/LEGAL.md).
