# 系统架构与实现细节

> 相关文档：[协议规范](PROTOCOL_V3_RTP.md) · [控制面审查归档](archive/CONTROL_PLANE_REMEDIATION.md) · [构建说明](BUILD.md) · [功能特性](FEATURES.md) · [延迟校准](LATENCY_CALIBRATION.md)

---

## 一、项目结构

```
udp2cal/
├─ android/        # Android 发送端（Kotlin + JNI Opus，Android 10+）
│  └─ app/src/main/
│     ├─ java/com/udp2cal/app/
│     │  ├─ MainActivity.kt          # Compose UI + 运行时权限申请
│     │  ├─ DiscoveryManager.kt      # 局域网广播发现
│     │  ├─ UdpSender.kt             # 主 socket：CONNECT + 正向 RTP；独立 ACK 线程；反向 socket 只收 RTP
│     │  ├─ Udp2CalProtocol.kt       # 协议常量与 DTO 胶水（行为全部由 Rust 提供，见「协议单一实现」）
│     │  ├─ AudioPlayer.kt           # 反向播放（48kHz 立体声，最小缓冲 + low-latency）
│     │  ├─ StreamResampler.kt       # 反向流重采样的 JNI 胶水（实现见 protocol/resampler.rs）
│     │  ├─ Prefs.kt                 # SharedPreferences 配置（含界面语言）
│     │  ├─ AppLocale.kt             # 应用内语言覆盖：attachBaseContext / Service 取词
│     │  ├─ WifiNetworkBinder.kt     # Wi-Fi Network 选择 / socket 绑定与回调
│     │  ├─ service/CaptureService.kt    # 前台服务外壳：Binder/通知/Wi-Fi 回调/停机 join
│     │  ├─ service/CaptureLifecycle.kt  # 会话编排：链路启停/重启排队/网络层与任务槽
│     │  ├─ service/ForwardLink.kt       # 正向：采集→Opus→RTP（热循环 + 参数热更新）
│     │  ├─ service/ReverseLink.kt       # 反向：阻塞接收 + 按播放头解码/PLC→AudioTrack
│     │  ├─ service/ControlLoop.kt       # 控制面：CONNECT 保活 + ACK 状态 + 反向开关
│     │  ├─ service/CaptureStatus.kt     # CaptureStatus + StatusBus（StateFlow）
│     │  └─ native/Opus*.kt          # Opus 编码器/解码器 JNI 封装
│     │     native/ProtocolNative.kt # 协议层的 external fun 声明（加载 libudp2cal_protocol.so）
│     └─ cpp/                        # opus_jni.c / opus_jni_decoder.c（JNI 封装）
├─ opus-src/       # libopus 1.6.1 源码树（不入库；构建脚本自动下载/校验，Android 与 Windows 共用的唯一副本）
├─ windows/        # Windows 接收端（Rust + iced + cpal）
│  ├─ src/
│  │  ├─ main.rs       # 入口：模块声明与 app::run()
│  │  ├─ app.rs        # iced 应用状态、消息处理与启动编排
│  │  ├─ ui.rs         # iced 界面渲染（view / 样式 / 窗口 Task）
│  │  ├─ net.rs        # 发现/广播状态机与 UDP 接收流
│  │  ├─ session/      # 控制面状态机 + 接收侧音频（状态收敛在 Arc<Session>）
│  │  │  ├─ mod.rs     # Session 状态容器、P2P 绑定、反向发送器、CONNECT 处理
│  │  │  ├─ audio.rs   # 抖动缓冲、解码/播放线程（含两级漂移校正）
│  │  │  └─ tests.rs   # 控制面纯逻辑与独立 Session 实例测试
│  │  ├─ tray.rs       # 系统托盘、图标加载、原生窗口激活、语言切换菜单
│  │  ├─ i18n.rs       # 内嵌语言表解析、当前语言、t()/tf() 取词
│  │  ├─ diag.rs       # 诊断计数器与周期统计日志
│  │  ├─ audio.rs      # cpal 输出 + 无锁 PCM 环 + played_frames + 可微调比率重采样
│  │  ├─ capture.rs    # WASAPI Loopback（事件驱动）+ Opus 10 ms + RTP 发送
│  │  ├─ config.rs     # 注册表配置读写
│  │  ├─ decoder.rs    # Opus 解码器封装（48 kHz 单声道，480 采样/帧；含带内 FEC 重建）
│  │  ├─ firewall.rs   # 防火墙规则
│  │  ├─ power.rs      # 电源守卫（SetThreadExecutionState/EcoQoS）+ MMCSS 线程注册
│  │  ├─ hires.rs      # 高精度可等待定时器（反向发送节拍）
│  │  ├─ logger.rs     # 日志文件 + 轮转 + panic hook
│  │  └─ protocol.rs   # 协议重新导出
│  ├─ Cargo.toml
│  ├─ lang/         # 内嵌语言文件（en-US / zh-CN / ja-JP .lang），build.rs 自动扫描
│  └─ build.rs      # 构建脚本：icon.png → ICO，嵌入 PE 资源；扫描 lang/ 生成内嵌语言表
├─ protocol/       # 协议真源（Rust crate）：protocol.rs 控制面 + rtp/ 媒体面 + resampler.rs 重采样 + jni/ JNI 表面
├─ vendor/         # audiopus / audiopus_sys 本地补丁副本（Cargo [patch.crates-io]）
├─ docs/           # 项目文档（本目录）
├─ build.bat       # 统一构建入口（Windows / Android / ADB / 体检）
├─ scripts/        # 构建脚本实现（Python 3.8+）
│  ├─ build.py
│  └─ udp2cal/     # 环境探测、依赖补装、Gradle/Cargo 封装
├─ icon.png        # 图标源文件（构建期嵌入 EXE，不可移动）
├─ LICENSE
└─ README.md
```

---

### 协议单一实现：Rust + JNI（v1.5.0）

v1.4.0 及之前的 `Udp2CalProtocol.kt` 是 `protocol/rtp.rs` + `protocol/protocol.rs` 的手工移植副本
（1059 行）。两份实现靠人眼对照，改一处忘一处就会以"一端能连、另一端静音"的形式暴露。v1.5.0 起
协议行为只有一份：

| 位置 | 角色 |
| --- | --- |
| `protocol/protocol.rs`、`protocol/rtp/`（`header` / `jitter` / `step` / `drift` / `device_rate`） | **唯一实现**（控制面 / RTP / 抖动缓冲 / 水位与比率控制） |
| `protocol/resampler.rs` | **唯一实现**：32 相 × 48 抽头多相 FIR 重采样。Windows 播放（`audio.rs`）、Windows 采集（`capture.rs`）直接调用；Android 经 JNI 调用同一段机器码 |
| `protocol/jni/mod.rs` | `#[cfg(feature = "jni")]` 的 JNI 表面，全部 `Java_com_udp2cal_app_native_ProtocolNative_*` 符号 |
| `android/.../native/ProtocolNative.kt` | `external fun` 声明 + `System.loadLibrary("udp2cal_protocol")` |
| `android/.../Udp2CalProtocol.kt` | 只剩常量、DTO 打包/解包与 `get()` 转发（565 行） |
| `android/.../StreamResampler.kt` | 重采样的 JNI 胶水：句柄 + 输出缓冲，不含 DSP 逻辑 |

三个接线点：

1. **句柄**：`JitterBuffer` / `StepAbsorber` / `DriftController` 在 Kotlin 侧只是一个
   `Long`；Rust 用 `Box::into_raw` 造对象、`*Destroy` 收回。`JitterBuffer` 会被接收线程
   （`insert`）与播放线程（`pull`）同时使用，故内部包一层 `Mutex`——纯 Kotlin 版本在这里是
   数据竞争。Kotlin 侧 `AutoCloseable.close()`（句柄清零）+ `finalize()` 兜底
   （minSdk 29 没有 `java.lang.ref.Cleaner`），`CaptureService` 在停机时主动 `close()`。
2. **时钟桥**：Rust 的到达时刻用 `Instant`，Kotlin 用 `System.nanoTime()`。`clockSync(System.nanoTime())`
   在库加载时记下 `(Instant, java_nanos)` 基准，`arrivalNanosAt` 与原生到达时刻双向换算——
   两端都是单调时钟，不需要 `GetJavaVM`。
3. **常量**：Kotlin 仍需 `const val`（编译期），但值由测试看守：`nativeConstantsMatchKotlinConstants`
   与 `nativeRealConstantsMatchKotlinConstants` 把 Rust 导出的整数 + 浮点常量逐项比对。

构建接线（`android/app/build.gradle.kts`）：

- `cargoBuildAndroidProtocol`（Exec）：用 NDK 的 `clang.exe` 交叉编译
  `protocol/ --features jni --target aarch64-linux-android`，链接器经
  `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER` 指定，`-Clink-arg=--target=aarch64-linux-android29
  -Clink-arg=--sysroot=…` 走 `CARGO_ENCODED_RUSTFLAGS`（0x1f 分隔）传入，避免路径空格被切分，
  同时保留用户已有的 `RUSTFLAGS`；
- `syncRustJniLibs`（Sync）：把 `libudp2cal_protocol.so` 放到 `build/rustJniLibs/<abi>/`，`preBuild` 依赖它；
- `cargoBuildHostProtocol`（Exec）：宿主 `cargo build --release --features jni` 产出
  `udp2cal_protocol.dll`，单元测试用 `java.library.path` 指向 `protocol/target/release`——
  **同一套符号直接跑在 JVM 上**。

好处不只是"少写代码"，而是**测试也统一了**：`Udp2CalProtocolTest` 的用例验证的是 Rust 实现，
桌面 JVM 与 Android 真机跑的是同一份机器码，协议回归不再需要"两端各跑一遍再人工比对"。

**边界：共享的是线格式与协议算法，不是连接状态机或身份安全。** Android 的 ACK 生命周期在
`UdpSender.kt` / `ControlLoop.kt`，Windows 的会话绑定在 `windows/src/session/mod.rs`；设备选择、重连、超时、
端点更新和安全决策仍可能出现平台差异。v3 的 `device_id` 是公开标识而非凭证；更详细的差异和整改状态见
[控制面审查归档](archive/CONTROL_PLANE_REMEDIATION.md)。

---

## 二、技术栈

| 层级 | 选型 | 关键实现要点 |
| --- | --- | --- |
| UI（Android） | Jetpack Compose + Material 3 | 全参数设置面板 + 状态卡片；卡片显示**已生效**值（编码器上报），不显示"期望值" |
| UI（Windows） | iced 0.14（tiny-skia 软件渲染，禁用 wgpu） | 固定窗口、深色卡片、实时电平；单行状态栏按连接状态切换 |
| 网络 | Kotlin Coroutines / Rust tokio | 控制包与正向 RTP **共用一个 socket**，靠首字节解复用；Windows 防火墙覆盖专用/公用网络，仅对本地子网放行 |
| 采集（Android） | `AudioRecord` 48 kHz 单声道 | `READ_BLOCKING` 累积到整帧再编码；语音模式决定音源与 AEC（创建时定型） |
| 采集（Windows） | WASAPI Loopback，事件驱动 | 10 ms 组帧 + 1 帧节拍整形；发送队列上限 2 帧，超额丢最旧，不做无界积压 |
| 编码 | libopus 1.6.1（JNI / audiopus，双端同一份 `opus-src`） | Deep PLC；DRED 不启用（接收端无解析/恢复路径）；负载上限 1275 字节，超限丢帧不截断 |
| 时钟 | 三个时间参考 | RTP 媒体时间、接收端 QPC/`Instant`、声卡设备进度（Windows `IAudioClock::GetPosition`，Android 播放头）；映射规则见协议 7.9/7.10 |
| 输出（Windows） | cpal 0.18 / WASAPI | 无锁 SPSC 环（341 ms）+ 显式 10 ms 设备缓冲 + 事件驱动回调 |

> 这里刻意不列"版本号矩阵"之外的运行时策略：那些属于会随实现漂移的细节，
> 写在这里必然过时。行为以代码与协议规范为准。

---

## 三、Windows 端依赖

### 构建依赖（`[build-dependencies]`）

| Crate | 用途 | feature 收窄 |
|-------|------|-------------|
| `winres` | 将 ICO 资源嵌入 EXE 文件 | — |
| `image` | 构建时将 `icon.png` 转为 256×256 ICO | `default-features = false`，仅 `png`（读入）+ `ico`（输出） |

`build.rs` 流程：`icon.png` → Lanczos3 缩放 256×256 → `icon.ico` → `winres::WindowsResource` 嵌入 EXE PE 资源。

### 运行时依赖（`[dependencies]`）

| Crate | 版本 | 用途 | feature 收窄 |
|-------|------|------|-------------|
| `udp2cal-protocol` | local | 局域网 UDP 协议（包头编解码、重排序缓冲区） | — |
| `iced` | 0.14 | GUI 框架（tiny-skia 软件渲染，tokio 运行时） | `default-features = false`，仅 `tokio` + `tiny-skia` |
| `tokio` | 1.54 | 异步 UDP 收发、超时控制、事件流 | 仅 `net` / `sync` / `rt` / `time`（`macros` 只在 dev-dependencies） |
| `cpal` | 0.18 | WASAPI 音频播放 | — |
| `socket2` | 0.6 | 收发缓冲 / DSCP(EF) / SO_SNDBUF 调优 | — |
| `audiopus` | 0.3.0-rc.0 | Opus 音频编解码 | — |
| `windows` | 0.62 | Win32 API（单实例互斥、窗口控制、COM/WASAPI） | 仅显式列出的 Win32 命名空间（见下） |
| `winreg` | 0.56 | 注册表配置持久化 | — |
| `tray-icon` | 0.26 | 系统托盘图标、右键菜单、双击恢复 | — |
| `image` | 0.25 | 运行时解码内嵌 `icon.png` 为 RGBA | `default-features = false`，仅 `png` |

### 关键依赖配置

```toml
[profile.release]
opt-level = 2         # 实时音频路径优先速度，体积换性能不划算
lto = "fat"           # 链接时优化
codegen-units = 1     # 单代码生成单元
panic = "unwind"      # Panic 展开

[build-dependencies]
image = { version = "0.25", default-features = false, features = ["png", "ico"] }

[dependencies]
iced = { version = "0.14", default-features = false, features = ["tokio", "tiny-skia"] }
tokio = { version = "1.54", features = ["net", "sync", "rt", "time"] }
windows = { version = "0.62", features = [
    "Win32_Security", "Win32_System_Com", "Win32_System_Threading",
    "Win32_System_Power", "Win32_System_SystemInformation",
    "Win32_NetworkManagement_WindowsFirewall", "Win32_System_Ole", "Win32_System_Variant",
    "Win32_UI_WindowsAndMessaging", "Win32_Globalization",
    "Win32_Foundation", "Win32_Media_Audio",
] }
image = { version = "0.25", default-features = false, features = ["png"] }

[dev-dependencies]
tokio = { version = "1.54", features = ["macros"] }
```

> `iced` 必须禁用默认特性（避免 wgpu 后端引发 `windows` crate 版本冲突），显式启用 `tokio` + `tiny-skia` 渲染器；运行时不需要 `image` feature（窗口图标由自身 `image` 解码为 RGBA 后经 `iced::window::icon::from_rgba` 传入）。
>
> `tokio` 必须显式启用 `time` 和 `net` 特性，否则 `tokio::time::sleep` 和 `tokio::net::UdpSocket` 不可用；`macros` 仅 `windows/src/session/tests.rs` 的 `#[tokio::test]` 需要，放在 `[dev-dependencies]`，不进入生产构建。
>
> `image` 运行时只用 `png`；构建脚本用 `png` + `ico`（`ico` 依赖同时会拉入 `bmp` 编码/解码）。
>
> `windows` 的 `Win32_Security` 必须显式保留（`CreateEventW` / `CreateMutexW` / `CreateWaitableTimerExW` 生成代码需要）；`Win32_UI_Shell` 与 `Win32_Media_KernelStreaming` 由 `cpal` 传递启用，无需在直接依赖中重复声明；`Win32_System_LibraryLoader`、`Win32_System_Registry`、`Win32_UI_Input_KeyboardAndMouse`、`Win32_Graphics_Gdi` 已移除。

---

## 四、v3 的"固定 + 热同步"机制

v3 大幅削减了可协商项：**帧长、采样率、声道数、payload type 全部固定**，
控制面只同步"反向编码器参数"，其余由各自本地决定。

| 项目 | v3 取值 | 同步方式 |
| --- | --- | --- |
| 正向编码（手机麦克风） | 48 kHz / 单声道 / 10 ms | 手机本地决定，PC 不需要知道 |
| 反向编码（PC 环回） | 48 kHz / 立体声 / 10 ms | CONNECT 携带 Opus 参数，PC **仅在变化时**应用 |
| 采样率 | 48 kHz 固定 | 不协商；PC 输出设备非 48 kHz 由 `AudioWriter` 按固定比率重采样 |
| 帧长 | 10 ms 固定（480 采样） | `frame_ms != 10` 直接拒绝连接 |
| 码率 | 五档 64/128/256/384/512 kbps（Android 默认 128，上限 512）；`0` 仅作协议兼容 | `clamp_bitrate_kbps()` / `snap_bitrate_kbps()` 两端一致 |
| 传输 | 服务端口 UDP，控制包 + 正向 RTP 同 socket | 首字节解复用 |
| 接收端 | 单方向一个 `JitterBuffer` + 一个解码实例 | 不需要"5 个采样率解码器" |
| 发现 | Windows 监听 44043，DISCOVER_REPLY 带 `listen_port` | Android 用该端口连接，不再假定 44044；IPv4 广播仅覆盖本地广播域 |
| 保活 | Android 每 1 s CONNECT；PC 4.5 s 无 CONNECT 释放绑定（比 Android 3 s ACK 窗口多一次重传余量）；Android 3 s 无 ACK 断连 | **只看控制面**，不看 RTP |
| 模式切换 | 语音↔音乐重建 AudioRecord/AudioTrack，网络层与 SSRC 一并重建 | 允许短暂中断，不做"保网络层"的特殊分支 |

> 反向编码器"仅在变化时应用"是为了避免不必要的瞬时重配开销；并不是因为每个
> `OPUS_SET_*` 都会重置编码器——真正重置状态的是 `OPUS_RESET_STATE` 与少数隐式模式切换。

---

## 五、运行时行为

| 操作 | 行为 |
|------|------|
| 点击关闭按钮 (X) | 隐藏窗口到系统托盘，任务栏消失（**托盘不可用时改为直接退出**） |
| 点击最小化按钮 (—) | 最小化到任务栏 |
| 左键单击托盘图标 | 无操作（仅右键显示菜单） |
| 双击托盘图标 | 恢复并置顶主窗口 |
| 托盘右键 → 预期延迟 → 80/120/160/200/300 ms | 切换 PC 正向接收目标水位，写注册表并立即生效 |
| 托盘右键 → 退出 | 退出程序 |

### 日志

发布版是 GUI 子系统，没有控制台，`eprintln!` 输出不可见。**仅 debug 构建**写入：

```
%LOCALAPPDATA%\UDP2CAL\udp2cal.log
```

- **Release 构建不写任何日志文件**：`logger::ENABLED = cfg!(debug_assertions)`，
  release 下 `init()` 连目录都不创建（不 `metadata` / 不轮转 / 不 open），`logf!`
  宏在编译期短路，日志相关 Disk I/O 恒为 0。需要现场证据时用
  `cargo build` 出的 debug 二进制，或在 `windows/` 下 `cargo run`。
- 历史日志不会被 release 清理（不删不移）：升级后 `%LOCALAPPDATA%\UDP2CAL\`
  下的旧文件保留原样，需要时手动删除
- 单文件上限 2 MiB，超限后轮转为 `udp2cal.1.log`（只保留一轮）
- 记录：启动版本、防火墙结果、托盘降级、音频初始化、P2P 绑定/SSRC/反向端口变化、
  反向编码配置变更、发送错误计数、每 30 s 一次的音频统计（块数/重采样/丢样/欠载、
  总延迟与比率微调、水位分解（抖动缓冲 + 解码环 + 声卡）、比率与反馈/前馈量）
  与 RTP 统计（收包/迟到/重复/溢出/重同步/PLC/水位/SSRC）
- UI 底部为**单行**状态行，按连接状态切换内容（三种状态互斥，永远只占一行）：
  - 未启动：`广播地址: 255.255.255.255:44043`
  - 已启动未连上：`广播地址…` + `● 广播中`（被占用静默时显示 `● 已静音`）
  - 已连接：`延迟 N ms · 丢样 N · 欠载 N` + `● 反向串流已启用`（反向关闭时 `○ 反向串流未启用`）
  - 「延迟」= 正在播放那一帧的"到达本机 → 出声"时长，口径见协议 7.14
- 连接状态（已连接/已断开）**只在顶部状态点显示**，底部提示行仅承载错误与警告，避免同屏重复
- 排查用户问题时优先索取该文件（**仅 debug 构建有该文件**）

### UI 状态指示

| 指示器 | 含义 |
|--------|------|
| `● 等待连接 / ● 已断开` | 红色 — 正在监听但无数据流 |
| `● 已连接` | 绿色 — 收到音频数据 |
| `● 已占用` | 橙色 — 已绑定设备 TYPE_CONNECT 独占绑定；占用中异设备 CONNECT 将被静默拒绝（不显示设备识别码） |
| `● 空闲` | 绿色 — 已启动但无绑定连接 |
| `● VB-Cable` / `● VB-Cable 未安装` | 绿色/橙色 — 虚拟声卡检测状态 |
| `● 广播中` / `● 已静音` | 绿色/灰色 — 广播状态机 Ready/Silent |
| `[停止] [开机自启] [反向串流]` | 反向串流按钮 — 停止时可用点击切换，运行时锁定。开启后显示 `● 反向串流已启用` |

### 配置持久化

- 配置存储在注册表 `HKCU\Software\UDP2CAL`
- 监听 IP、端口在点击「启动」时保存；设备 ID 首次运行时自动生成（8 字节 u64）
- 开机自启开关保存到 `HKCU\...\Run` 键 + 配置键
- 反向串流开关在停止时切换并保存到注册表，Win 重启后自动恢复
- 接收目标水位（“预期延迟”）保存为 `water_target_ms`；0 表示未设置，回退
  `UDP2CAL_WATER_TARGET_MS` / 默认 120
- 每次启动均从停止状态开始（`is_running` 为运行时状态，不持久化）

### 局域网自动发现

- Windows 端常驻监听 UDP 端口 44043（独立线程 `start_broadcast_listener`）
- **v3 控制包**：手机端 `TYPE_DISCOVER_REQ`（空负载）→ PC 回复 `TYPE_DISCOVER_REPLY`（`listen_port` + 设备名 ≤254 字节，UTF-8 不截断字符）
- **广播状态机**（`start_broadcast_state_machine`）：READY 时每秒向 `255.255.255.255:44043` 广播 `TYPE_DISCOVER_REPLY`；BUSY 时自动静音
- `listen_port` 取自当前监听端口（`Session::listen_port`，用户修改后立即生效）
- 发现请求按来源 IP 限速 5 次/秒；限流状态最多跟踪 1024 个源，防止伪造源地址在周期清理前无界占用内存

### 防火墙规则与路径绑定（设计取舍）

- 启动与改端口时 `windows/src/firewall.rs` 先经 COM API（`INetFwPolicy2`）枚举规则，
  要求恰好一条同名 `UDP2CAL-In-UDP` 完全匹配：当前 EXE 完整路径、端口集合
  `44043 + listen_port`、UDP、入站、Allow、已启用、`Profiles=all`、
  `RemoteAddresses=LocalSubnet`、`LocalAddresses=*`；命中则不动防火墙，否则 `netsh`
  先删后加（需要管理员权限）。
- **取舍**：规则限定程序 + 精确端口 + 本地子网，遵循最小权限；不采用“仅按端口”的宽
  规则，也不在失配时自动弹 UAC 提权。代价是 Windows 按 EXE 完整路径匹配应用规则，
  移动 EXE 或换到新路径/文件名更新后旧规则失配（同路径原地覆盖不受影响）。普通双击
  启动时 `netsh` 失败并显示启动提示；Windows 随后在监听时弹出防火墙放行提示，用户
  允许后生成的 `Query User …` 规则绑定新路径且端口为 Any，连接可用，但它并非本程序
  的 `UDP2CAL-In-UDP` 规则，也不会被上述命名检查视为命中。
- **恢复方式**：固定路径原地覆盖升级；或在移动/换路径后以管理员身份运行一次，由程序
  重建 `UDP2CAL-In-UDP`（旧的 `Query User …` / 旧路径规则可在防火墙中手动清理）。

### 图标

- `icon.png` 通过 `include_bytes!` 编译期嵌入 EXE
- 同时用作窗口图标和托盘图标
- `build.rs` 另将 `icon.png` 转为 ICO 嵌入 EXE 文件资源（资源管理器图标）
- 若 `icon.png` 缺失或无法解码，回退到程序绘制的 32×32 绿色圆点

### P2P 防抢占拒绝行为

当 Windows 端处于 `DEVICE_BUSY`（已绑定一台 Android）时，第三方设备手动输入 IP:端口发送 `TYPE_CONNECT`：

| 角色 | 行为 |
|------|------|
| **Windows 端** | `device_id` 不匹配 → 不回复 `CONNECT_ACK`，静默丢弃；`Session::p2p` 记录的绑定关系（设备 ID / 源地址 / 双向 SSRC）**完全不变** |
| **第三方 Android 端** | 收不到新 `CONNECT_ACK` → `isAckFresh()` 恒为 false → **不编码不发送任何正向 RTP**；持续发 CONNECT 等待（由 Win 端静默丢弃，不影响已有连接） |
| **已有 Android 端** | 正常收到 `CONNECT_ACK`（device_id + forward_ssrc 匹配保活分支），RTP 正常解码播放，**完全不受影响** |

全零 `device_id` 在进入状态机前即被丢弃，不能建立绑定，也不能触发发现回复。

> 唯一例外：极低概率的 8 字节 device_id 碰撞会导致 Windows 误判为同设备保活，回复 `CONNECT_ACK` 到第三方。但由于第三方无合法音频采集流，仍无法发送音频数据。
>
> **威胁模型**：Windows 端已无首次连接确认与配对持久化，Ready 时任何能发送合法 CONNECT 的局域网主机都可直接建立绑定并收到反向音频。`device_id` 随 `DISCOVER_REPLY` 明文广播，**不是凭据**；占用期对异设备 CONNECT 的静默忽略只防抢占现有会话，同设备端点迁移校验也只是比对明文 `(device_id, 源端点)`，不构成身份认证。需要抗同网段主动冒充时应引入一次性 nonce 或预共享密钥 HMAC。

### 释放独占的途径

1. **Windows 端点击「停止」** → `reset_to_ready()`：清空绑定、停止反向发送、复位抖动缓冲
2. **绑定设备 4.5 s 没有 CONNECT**（`PEER_TIMEOUT_MS`，比 Android 的 3 s ACK 窗口多一次重传余量）→ 接收流的超时分支自动释放，回到 Ready
3. **`forward_ssrc` 变化** → 视为新会话：重置抖动缓冲/解码器/播放头，保留绑定但换反向 SSRC
4. **重启 Windows 程序** → 新建 `Session`，初始化回到 Ready

> 判活只看控制面：DTX 静音期间可能长时间没有 RTP，用"是否收到音频"判活会误杀连接。

## 六、Windows 端架构精要（v3）

### 数据流

```
[Android] ──RTP/Opus(PT=111, 10 ms)──→ [Windows 主 socket]
                                            │ 首字节解复用
                    ┌───────────────────────┴──────────────────────┐
                    │ 0x80..0xBF → RTP                             │ 0x03 → 控制
                    ▼                                              ▼
          校验 源地址 + SSRC + PT                          CONNECT / DISCOVER
                    │                                              │
                    ▼                                              ▼
          JitterBuffer（网络线程只插入）                    绑定状态机 + ACK
                    │ unpark                                       │
                    ▼                                              │
   解码线程（按播放头拉取 → Opus 解码 / 10 ms PLC / 水位校正）        │
                    │ 写无锁 PCM 环（预解码深度 ≤40 ms）             │
                    ▼                                              │
   cpal 回调（pop PCM、补静音、played_frames += n、unpark）           │
                    │                                              │
                    ▼                                              │
            VB-Cable → 微信 / Zoom / OBS / 游戏                     │
                                                                   │
   [反向] WASAPI Loopback → 10 ms 组帧 → Opus → RTP(SSRC 来自 ACK) ──┘
```

### 线程与职责

| 线程 | 职责 | 明令禁止 |
| --- | --- | --- |
| tokio 接收流（iced subscription） | `recv_from`、解复用、校验、插抖动缓冲、回 ACK | 解码、阻塞等待播放 |
| `udp2cal-decode` | 按播放头拉取、解码/PLC、两级漂移校正、重采样、写环 | 网络 IO、用定时器当节拍 |
| `udp2cal-audio`（cpal 回调） | pop PCM、补静音、发布 `played_frames` 与声卡延迟、unpark | 加锁、分配、调用 Opus、写日志 |
| `reverse-capture` | WASAPI 环回 → 10 ms 组帧 → 1 帧节拍整形（队列上限 2 帧，超额丢最旧） → Opus → RTP | 无界应用层积压、等待 ACK |
| 广播 / 发现线程 | 每秒 `DISCOVER_REPLY`、应答 `DISCOVER_REQ` | 触碰音频路径 |

### 关键实现点（规则本身见协议第七章）

> 参数值（目标水位、PI 增益、前馈窗、比率上限）、状态机、算法步骤一律以
> [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md) 第七章为准，本节**不复制**——
> 两处各写一份的结果就是慢慢跑偏。

| 机制 | 位置 | 为什么必须这样 |
| --- | --- | --- |
| 水位只用**一个口径** | `session/audio.rs` 解码线程：`water = jb.water_ms() + ring_ms + device_latency_ms` | 抖动缓冲、解码环、声卡缓冲三段都是"可听点之前压着的媒体量"，加在一起才等于真实排队时长；分开算就会互相打架，需要偏移记账去补 |
| 设备延迟实测 | `audio.rs` 回调：`timestamp().playback − .callback` | 声卡自报，是唯一可信来源。请求的缓冲值不可信：`BufferSize::Fixed` 只是请求值：帧数→hns 换算有 ±1 帧以内的舍入误差，共享模式下 WASAPI 还会把过小的周期向上取整到引擎最小周期 |
| 预解码深度 ≤40 ms | `rtp::JitterBuffer::pull`：`ring_ms >= DECODE_LIMIT_MS` 就返回 `Wait` | 不设上限时，断流期解码线程会以 CPU 速度灌 PLC，`next_ts` 跑到可听点前面几百毫秒，恢复后真包全被判迟到 |
| 回调唤醒解码线程 | `audio.rs`：`thread.unpark()` | 播放头前移本身就是"该拉下一帧"的信号，不需要定时器 |
| 前馈管设备钟差 + 反馈管长期残差 | `rtp::DeviceRateEstimator` / `rtp::DriftController` | 前馈观测 `(设备帧, QPC)`，测的是媒体时钟相对**声卡设备时钟**的频差；反馈对 4 s 低通后的水位做慢 PI，只修长期残差。网络攒批不进入前馈，因此不会变成变调 |
| 没有播放头，也没有偏移记账 | 旧 `PlayheadClock`（base/余数/offset/`note_*`）已删除 | 一旦存在"设备帧↔媒体时间戳"换算，就必须记住偏移；改为纯水位口径后，`played_frames` 不参与任何播放判定，换算链与三处补丁一起消失 |
| flush 只投递请求 | `audio.rs::Ring::request_flush` | `tail` 归消费者所有；生产者直接写会让 `len()` 回绕成 `usize::MAX`，解码线程永久停产（静默死锁） |
| 1 帧节拍整形 | `capture.rs`：发送时刻钉在 10 ms 网格；队列上限 2 帧，超额丢最旧 | 环回事件成簇交货，直接发会让接收端水位呈锯齿；落后不补发（补发就是突发），卡顿积压丢最旧而不是永久抬高延迟 |
| 节拍等待用高精度定时器 | `hires.rs::HiResTimer`（`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`） | Windows 默认定时器分辨率 15.6 ms，会把 10 ms 网格量化成 15.6 ms 的稳定偏移（实测 avg 迟到 15.8 ms）。不调 `timeBeginPeriod`：那是进程级全局状态 |
| 迟到半个帧就重锚 | `capture.rs::slot_is_late` + `advance_slot`（重锚值 `now + gap`） | 偏移一旦形成会被每帧复制、永远到不了"落后 4 帧"的旧阈值；重锚返回 `now` 又会让积压帧当轮连发 |
| 重锚帧不计入迟到统计 | `capture.rs::ReverseStats.reanchors` | 迟到量描述"网格多准"，不是"停顿多久"：一次 8 s 无声间隔曾把窗口均值从 0.3 ms 拉到 4.2 ms |
| PCM 环满丢最旧 | `audio.rs::Ring::push_latest` + 既有 flush 通道 | 只丢新样本等于把满载延迟永久保留；丢掉未播的旧数据才能把水位压回目标（`满丢旧数据=` 计数） |
| 反馈只在出声时评估 | `session/audio.rs` 解码线程 `feedback_on = !rtp_idle && playing` | 预缓冲阶段水位必然低于目标，PI 会把积分压到负饱和（实测 -1100 ppm），起播后要花 ~80 s 退饱和 |
| Opus 带内 FEC 重建 | `rtp::JitterBuffer::peek_current` → `decoder.rs::OpusDecoder::decode_fec`（Android 侧 `ProtocolNative.jbPeek` → `decoderDecodeFec`） | 丢帧的 LBRR 冗余在**下一个包**里，所以补洞前必须能前瞻而不消费；FEC 模式下 `opus_decode` 会填满调用方容量，只能给一帧 |
| 收发缓冲放大到 1 MiB | `capture.rs` 反向 send、`net.rs` 正向 recv、`UdpSender.kt` 双向 | 突发补齐时让内核吸收峰峰差，用户态少一次丢包 |

### 快速双击防抖

`ToggleRunning` 入口检查 200ms 防抖，避免旧 socket 未完全释放时新 socket 绑定失败。同时输入框 `PortChanged` 实时校验 `parse::<u16>()`，非法输入时边框变红。

```rust
if self.last_toggle_instant.elapsed() < Duration::from_millis(200) {
    return Task::none();
}
```

---

## 七、命名约定

| 项目 | 值 |
| --- | --- |
| 项目/EXE/APK | `UDP2CAL` / `udp2cal.exe` / `udp2cal_<abi>_<build_type>.apk`（如 `udp2cal_arm64-v8a_Release.apk`） |
| Rust crate | `udp2cal` / `udp2cal-protocol` |
| 协议 lib 名 | `udp2cal_protocol` |
| 注册表 | `HKCU\Software\UDP2CAL` |
| 开机自启 Run 键 | `UDP2CAL` |
| 防火墙规则 | `UDP2CAL-In-UDP` |
| 单实例互斥锁 | `UDP2CAL_SingleInstance_Mutex` |
| 单实例唤醒事件 | `UDP2CAL_ShowWindow_Event` |
| 发现服务端口 | `44043` |
| Android 包名 | `com.udp2cal.app` |

---

## 八、多语言

两端都只跟随系统语言，并提供应用内切换；日志保持中文。

- **Windows**：`windows/lang/*.lang`（UTF-8、`key = value`、`{name}` 占位符）由
  `build.rs` 扫描后在编译期 `include_str!` 进 exe，保持单文件分发。运行时按
  `HKCU\Software\UDP2CAL\language`（空串 = 跟随系统）选择；托盘「语言」子菜单可即时切换。
  新增语言 = 放入一个 `.lang` 文件并重新编译，无需改 Rust 代码。
- **Android**：`res/values/`（英文默认）+ `res/values-<tag>/strings.xml`。
  `AppLocale` 通过 `attachBaseContext` 覆盖 locale，Service 侧用 `AppLocale.s()` 取词；
  高级设置「语言」卡片写入 `SharedPreferences.language`。新增语言 = 增加
  `values-<tag>/strings.xml` 并在 `values/arrays.xml` 的 `language_tags` 加一项。
- 运行时状态（模式 / 音源 / AEC / VBR）使用枚举而非中文子串，翻译后不会破坏状态判断。
- `scripts/tests/test_i18n.py` 校验中英文资源 key 与占位符一致。

---

## 九、相关文档

| 文档 | 内容 |
| --- | --- |
| [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md) | **v3 协议规范（现行）**：RTP 媒体面 + 控制面 + 时钟模型 |
| [BUILD.md](BUILD.md) | 构建流程与产物 |
| [FEATURES.md](FEATURES.md) | 功能特性与 Opus 参数 |
| [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) | 延迟口径与实测校准流程 |
| [CHANGELOG.md](CHANGELOG.md) | 版本历史 |
| [BUGFIX.md](BUGFIX.md) | 现行代码的 Bug 根因档案 |
| [archive/](archive/) | 历史存档：v2 协议、已完成迁移计划、历次审查报告、v3 之前的修复记录 |
