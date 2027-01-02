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
│     │  ├─ DiscoveryManager.kt      # 局域网发现（广播 DISCOVER_REQ / 单播 DISCOVER_REPLY）
│     │  ├─ UdpSender.kt             # 主 socket：CONNECT + 正向 RTP；独立 ACK 线程；反向 socket 只收 RTP
│     │  ├─ Udp2CalProtocol.kt       # 协议常量与 DTO 胶水（行为全部由 Rust 提供，见「协议单一实现」）
│     │  ├─ AudioPlayer.kt           # 反向播放（48kHz 立体声，最小缓冲 + low-latency；AudioRouteController 进程级路由所有权）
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
│  │  ├─ net.rs        # 发现监听（44043 单播应答）与 UDP 接收流
│  │  ├─ session/      # 控制面状态机 + 接收侧音频（状态收敛在 Arc<Session>）
│  │  │  ├─ mod.rs     # Session 状态容器、P2pState/generation、CONNECT 处理、RestartQueue
│  │  │  ├─ audio.rs   # 抖动缓冲、解码/播放线程（含两级漂移校正、FEC 前瞻、阶跃吸收）
│  │  │  └─ tests.rs   # 控制面纯逻辑与独立 Session 实例测试
│  │  ├─ tray.rs       # 系统托盘、图标加载、单实例唤醒事件、语言/水位切换菜单
│  │  ├─ i18n.rs       # 内嵌语言表解析、当前语言、t()/tf() 取词
│  │  ├─ diag.rs       # 诊断计数器与周期统计日志
│  │  ├─ audio.rs      # cpal 输出 + 无锁 PCM 环 + played_frames + 可微调比率重采样
│  │  ├─ capture.rs    # WASAPI Loopback（事件驱动/轮询回退）+ Opus 10 ms + RTP 发送
│  │  ├─ config.rs     # 注册表配置读写（事务回滚、设备 ID 文件回退）
│  │  ├─ decoder.rs    # Opus 解码器封装（48 kHz 单声道，480 采样/帧；仅预分配一帧 PCM 缓冲，含带内 FEC 重建）
│  │  ├─ firewall.rs   # 防火墙规则（COM 校验、增删失败回滚与复核）
│  │  ├─ power.rs      # 电源守卫（SetThreadExecutionState/EcoQoS）+ MMCSS 线程注册
│  │  ├─ hires.rs      # 高精度可等待定时器（反向发送节拍）
│  │  ├─ logger.rs     # 日志文件 + 延迟队列 + 轮转/实例独占锁 + panic hook
│  │  └─ protocol.rs   # 协议重新导出
│  ├─ Cargo.toml
│  ├─ lang/         # 内嵌语言文件（en-US / zh-CN / ja-JP .lang），build.rs 自动扫描
│  └─ build.rs      # 构建脚本：icon.png → ICO，嵌入 PE 资源；扫描 lang/ 生成内嵌语言表
├─ protocol/       # 协议真源（Rust crate）：protocol.rs 控制面 + rtp/ 媒体面 + resampler.rs 重采样 + jni/ JNI 表面
├─ vendor/         # audiopus / audiopus_sys 本地维护副本（路径依赖，不改上游）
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
| `protocol/resampler.rs` | **唯一实现**：多相 FIR 重采样（`RESAMPLE_CUTOFF=0.5`、`RESAMPLE_BETA=6.0`；截止/抽头按最坏比率动态扩展：44.1→48 为 48 抽头、48→44.1 为 54、96→48 为 96、192→48 为 194、384→48 为 386，历史长度随表动态；降采样截止按 `0.5/max(1,worst_ratio)` 量化；`max_output_frames(frames)` 按次给出紧上界）。Windows 播放（`audio.rs`）、Windows 采集（`capture.rs`）直接调用；Android 经 JNI 调用同一段机器码 |
| `protocol/jni/mod.rs` | `#[cfg(feature = "jni")]` 的 JNI 表面，全部 `Java_com_udp2cal_app_native_ProtocolNative_*` 符号 |
| `android/.../native/ProtocolNative.kt` | `external fun` 声明 + `System.loadLibrary("udp2cal_protocol")` |
| `android/.../Udp2CalProtocol.kt` | 只剩常量、DTO 打包/解包与 `get()` 转发（574 行） |
| `android/.../StreamResampler.kt` | 重采样的 JNI 胶水：句柄 + 输出缓冲，不含 DSP 逻辑 |

三个接线点：

1. **句柄**：`JitterBuffer` / `StepAbsorber` / `DriftController` / `DeviceRateEstimator` / `Resampler` 在 Kotlin 侧只是一个
   `Long`。Rust 使用**类型化全局注册表**分配单调正 `jlong` ID（非零、不复用），按类型校验；0/负/过期/错类型句柄安全返回默认值。
   `destroy` 原子摘除、幂等，在途调用持有 `Arc` 与 destroy 竞争也不会悬垂释放。Kotlin 侧
   `AtomicLong.getAndSet(0)` 保证并发 `close()` 幂等（minSdk 29 没有 `java.lang.ref.Cleaner`，`finalize()` 兜底），
   `CaptureService` 在停机时主动 `close()`。`JitterBuffer.pull/pullTrim/peek` 要求输出数组 ≥ `OPUS_MAX_PAYLOAD(1275)`，
   不足时 pull/pullTrim 返回 `Pull.WAIT`、peek 返回 0 且不消费状态；`read_device_id` 要求精确 8 字节，各读入口先按协议上限预校验长度。
2. **时钟桥**：Rust 的到达时刻用 `Instant`，Kotlin 用 `System.nanoTime()`。`clockSync(System.nanoTime())`
   在库加载时记下 `(Instant, java_nanos)` 基准，`arrivalNanosAt` 与原生到达时刻双向换算——
   两端都是单调时钟，不需要 `GetJavaVM`。
3. **常量**：Kotlin 仍需 `const val`（编译期），但值由测试看守：`nativeConstantsMatchKotlinConstants`
   与 `nativeRealConstantsMatchKotlinConstants` 把 Rust 导出的 57 个整数 + 7 个浮点常量逐项比对
   （`ConnectPayload/ConnectAckPayload.encode()` 返回 `ByteArray?`：非法/`!isValid()`/native 拒绝即为 null；
   `connectEncode`/`ackEncode` 复用 `ConnectPayload::validate()` 与 `ConnectAckPayload::validate()` 语义校验）。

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

好处不只是"少写代码"，而是**测试也统一了**：`Udp2CalProtocolTest`（当前 65 例）验证的是 Rust 实现，
桌面 JVM 与 Android 真机跑的是同一份机器码，协议回归不再需要"两端各跑一遍再人工比对"。
`android/app/build.gradle.kts` 的 `cargoBuildAndroidProtocol` / `cargoBuildHostProtocol` 已声明 `inputs`/`outputs`，增量构建可复用到 UP-TO-DATE。

**边界：共享的是线格式与协议算法，不是连接状态机或身份安全。** Android 的 ACK 生命周期在
`UdpSender.kt` / `ControlLoop.kt`，Windows 的会话绑定在 `windows/src/session/mod.rs`；设备选择、重连、超时、
端点更新和安全决策仍可能出现平台差异。v3 的 `device_id` 是公开标识而非凭证；更详细的差异和整改状态见
[控制面审查归档](archive/CONTROL_PLANE_REMEDIATION.md)。

---

## 二、技术栈

| 层级 | 选型 | 关键实现要点 |
| --- | --- | --- |
| UI（Android） | Jetpack Compose + Material 3 | 全参数设置面板 + 状态卡片；卡片显示**已生效**值（编码器上报），不显示"期望值" |
| UI（Windows） | iced 0.14（tiny-skia 软件渲染，禁用 wgpu） | 固定窗口、深色卡片、实时电平；单行状态栏按连接状态切换；提示以固定与统计卡同高的非交互浮层覆盖统计卡区域，不占基础布局 |
| 网络 | Kotlin Coroutines / Rust tokio | 控制包与正向 RTP **共用一个 socket**，靠首字节解复用；Windows 防火墙覆盖专用/公用网络，仅对本地子网放行 |
| 采集（Android） | `AudioRecord` 48 kHz 单声道 | `READ_BLOCKING` 累积到整帧再编码；语音模式决定音源与 AEC（创建时定型） |
| 采集（Windows） | WASAPI Loopback，事件驱动 | 10 ms 组帧 + 1 帧节拍整形；发送队列上限 2 帧，超额丢最旧（不推进时间戳/序号，不做无界积压）；单次读入重采样缓冲 40 ms 截断 |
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
| `audiopus` | 0.3.0-rc.0（vendor 副本） | Opus 音频编解码 | 路径依赖 `vendor/audiopus`（含 `set_complexity` / `set_dred_duration` / `packet::has_lbrr` 扩展） |
| `windows` | 0.101 | Win32 API（单实例互斥、窗口控制、COM/WASAPI） | 仅显式列出的 Win32 命名空间（见下） |
| `winreg` | 0.56 | 注册表配置持久化 | — |
| `tray-icon` | 0.29 | 系统托盘图标、右键菜单、双击恢复 | — |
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
windows = { version = "0.101", features = [
    "Win32_Security",
    "Win32_Security_Authorization",
    "Win32_Networking_WinSock",
    "Win32_System_Com",
    "Win32_System_Com_StructuredStorage",
    "Win32_System_IO",
    "Win32_System_Threading",
    "Win32_System_Power",
    "Win32_System_SystemInformation",
    "Win32_NetworkManagement_WindowsFirewall",
    "Win32_System_Ole",
    "Win32_System_Variant",
    "Win32_UI_WindowsAndMessaging",
    "Win32_Globalization",
    "Win32_Storage_FileSystem",
    "Win32_Foundation",
    "Win32_Media_Audio",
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
> `windows` 的 `Win32_Security` 必须显式保留（`CreateEventW` / `CreateMutexW` / `CreateWaitableTimerExW` 生成代码、`OpenProcessToken` / `GetTokenInformation` 需要）；`Win32_Security_Authorization` 用于单实例唤醒事件安全描述符构造（`ConvertSidToStringSidW`、`ConvertStringSecurityDescriptorToSecurityDescriptorW`、`SDDL_REVISION_1` 所在模块）；`Win32_UI_Shell` 与 `Win32_Media_KernelStreaming` 由 `cpal` 传递启用，无需在直接依赖中重复声明；`Win32_System_LibraryLoader`、`Win32_System_Registry`、`Win32_UI_Input_KeyboardAndMouse`、`Win32_Graphics_Gdi` 已移除。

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
>
> DTX 口径（两端一致）：libopus 在 DTX 静音时返回 1–2 字节精简静音帧，两端按 `n > 0` 正常发送并占序列号（§4.2/§4.4）；Android 设置里 FEC 以 `2` 为开启哨兵，`opus_jni.c` 的 `normalize_fec_config` 在编码器 create/update 时归一为 `1` 再传给 `OPUS_SET_INBAND_FEC`，与 Windows 布尔 `1` 等价。

---

## 五、运行时行为

| 操作 | 行为 |
|------|------|
| 点击关闭按钮 (X) | 隐藏窗口到系统托盘，任务栏消失（**托盘不可用时改为直接退出**） |
| 点击最小化按钮 (—) | 最小化到任务栏 |
| 左键单击托盘图标 | 无操作（仅右键显示菜单） |
| 双击托盘图标 | 只经 iced 的 `Message::ShowWindow`（解除最小化 + 可见性同步 + 聚焦）恢复并置顶主窗口，不再走裸 `ShowWindow` 原生窗口路径 |
| 托盘右键 → 预期延迟 → 80/120/160/200/300 ms | 切换 PC 正向接收目标水位，写注册表并立即生效；菜单勾选按当前生效值高亮最近档位（非档位值如 150/600 不再全部未勾选，并列取较小/靠前档位；不改配置/运行值） |
| 托盘右键 → 退出 | 事件循环返回后使防火墙 gate 失效；如有未提交端口，在脱离 Tokio 生命周期的标准线程中收敛，主线程最多等待 2.5 s。COM 同步调用本身无超时；超过预算或线程创建失败时记录日志并继续退出，规则可能暂时遗留、由下次启动收敛。随后主线程调用 `tray::shutdown_tray()` 取走并释放唯一托盘对象，触发平台 `Drop`（`NIM_DELETE`/`DestroyWindow`） |
| 重复启动（第二实例） | 通过命名事件唤醒并聚焦第一实例后退出；`CreateMutexW` 返回 `ERROR_ACCESS_DENIED`（已有高权限实例）同样按已有实例处理；事件使用显式安全描述符 `D:(A;;0x00100002;;;<当前用户SID>)S:(ML;;NW;;;LW)`（当前用户可 `EVENT_MODIFY_STATE\|SYNCHRONIZE` + 低完整性标签 no-write-up），中完整性第二实例也可 `OpenEventW`/`SetEvent` 唤醒高完整性首实例，仅在信号通道不可用（旧版本/事件缺失）时回退 `focus_existing_window` 裸激活；单实例判定在 `logger::init()`/i18n/启动横幅日志之前，重复实例不写/不轮转共享日志；即使绕过互斥体，同一日志目录的 `udp2cal.lock` 独占锁失败时 `logger::init()` 也静默降级为仅 stderr |
| 启动（点击开始） | 防火墙检查/添加移出 UI 线程（`spawn_offline` + `Task::perform` + `FIREWALL_LOCK` 串行 + `FirewallGate` 代次/端口/已提交端口校验）；pending 期间 Start 禁用、IP/端口切换为只读展示框（不渲染可获焦 `text_input`）；仅 `netsh` 子进程有界执行（`NETSH_TIMEOUT=6 s`，超时 kill+wait 并返回 `error.firewall_timeout`；COM 检查/枚举为同步调用无超时），后台等锁用 `try_lock` 轮询最长 `FIREWALL_LOCK_WAIT=10 s`（短于 12 s pending 超时），等锁超时返回 `FirewallOutcome::Busy`（清 pending、推进代次、回退 gate 端口、显示 `notice.start_timeout` 并可立即重试）；pending 总超时 12 s 提示 `notice.start_timeout`；持锁任务返回后释放前按 `FirewallGate` 复核（`stale_correction`/`reconcile_stale_firewall`），过期任务最多一次把规则收敛到已提交端口 `committed_port`（仅在 `finish_start` 提交或 `PortChangeFailed` 回退时更新，`abandon_pending_start`/超时只 `invalidate`，不再用未提交的 pending 端口）/回退旧端口；输入校验失败与 `EngineError` 均经 `set_notice` 合并；合法 Start 只定向清 5 个校验类模板 key（`notice.ip_empty`/`notice.ip_invalid`/`notice.port_invalid`/`notice.port_zero`/`notice.port_reserved`），保留配置/自启/防火墙等未解决 Error；当前生产提示仅写入 `Error`，`Info` 为保留级别（`clear_info_notice` 仅清 Info、对 Error 为空操作），成功清 Info 保留托盘降级告警；失败保留局部错误；瞬时 Error 通过 `NoticeContent::Combined` 合并展示（同类模板 key 或相同 Raw 文本去重，旧 Error 遇新 Error 保留合并，Info 不覆盖未解决 Error） |
| `UDP2CAL_AUTOSTART=1` | 无人值守启动直接进入运行态（自动化/测试；值为 `0` 则不启用） |
| 音频初始化失败/超时 | 状态与代次打包在 `AtomicU64`（高位代次 + 低位状态）：`begin_audio_init` 在 `decode_thread` 锁内清空旧唤醒句柄并递增代次置 `Pending`，`set_audio_state_if_gen` 仅当前代次可写状态；3 s 超时经精确代次 CAS（`fail_audio_if_pending_gen`）只把读到的那个代次 `Pending→DeviceFailed`，不覆盖已 `Ready`；CAS 失败后重读最新状态，更新代次的 `Pending` 交由其自身启动流程判定、不得替它超时；旧解码 worker 不得写状态/唤醒句柄或继续运行；下次 Start 重建 |

### 日志

发布版是 GUI 子系统，没有控制台，`eprintln!` 输出不可见。**仅 debug 构建**写入：

```
%LOCALAPPDATA%\UDP2CAL\udp2cal.log
```

（`LOCALAPPDATA` 缺失时回退到 `%TEMP%\UDP2CAL\udp2cal.log`；同目录下的
`udp2cal.lock` 是进程级独占锁文件，只用于防止多实例/跨会话并发写共享日志，
不参与轮转，也不会被删除）

- **Release 构建不写任何日志文件**：`logger::ENABLED = cfg!(debug_assertions)`，
  release 下 `init()` 连目录都不创建（不 `metadata` / 不轮转 / 不 open），`logf!`/
  `defer_logf!` 宏在编译期短路（实参不求值），日志相关 Disk I/O 恒为 0。需要现场
  证据时用 `cargo build` 出的 debug 二进制，或在 `windows/` 下 `cargo run`。
- 历史日志不会被 release 清理（不删不移）：升级后 `%LOCALAPPDATA%\UDP2CAL\`
  下的旧文件保留原样，需要时手动删除
- **目录独占**：`logger::init()` 幂等（已初始化直接返回），并在任何 metadata/rename/
  open 之前以 `share_mode(0)` 独占打开/创建 `<日志目录>\udp2cal.lock` 且长期持有；
  打不开（其他进程/会话已占用）则不初始化文件日志，静默降级为仅 stderr，绝不
  rename/截断/追加共享日志
- **线程约定**：非实时线程用 `logf!`（全局锁内同步写文件）；实时线程**发送线程与解码
  线程调用链**必须用 `defer_logf!`（`capture.rs` 26 处 + `power.rs` MMCSS 3 处 +
  `session/audio.rs` 解码线程 7 处）——仅把带时间戳的行放入固定容量 64 的延迟队列
  （`try_lock`，抢锁失败或队列满时丢弃并计数，绝不阻塞、不碰文件），由 UI 线程调用
  `logger::flush_deferred()` 在锁外逐行落盘：`Message::StatusUpdate`（在 `is_running`
  早退检查之前）、`Message::EngineError`、`reset_to_stopped`（停止路径）、`Message::Quit`
  以及 `iced::application(...).run()` 返回后（无论 Ok/Err，`tray::shutdown_tray()` 前）
  均会落盘（`flush_deferred` 自身判 `ENABLED`/空队列早退，可安全高频调用）；丢弃计数 > 0
  时追加 `[Logger] 延迟日志队列溢出，丢弃 N 条`
- 单文件上限 2 MiB，超限后轮转为 `udp2cal.1.log`（只保留一轮）：`LogFile.file` 为
  `Option<File>` 显式建模句柄有效性。rename 失败时主文件句柄仍有效，退回原地截断并
  告警（按截断实际结果输出“轮转失败，已原地截断日志”或“轮转失败且原地截断也失败，
  日志仍会增长”，状态变化才打印一次；截断成功即使换追加句柄失败也保留原主文件句柄
  继续追加并视为截断成功，截断打开也失败时保留 `bytes`、2 MiB 上限不再成立）；rename
  成功后**旧句柄立即丢弃（`file = None`）**，不再持有备份句柄，随后重开新主文件：
  成功则 `file = Some`、`bytes = 0`；失败则 `ReopenFailed`（`file = None`、`bytes`
  保留原值），此后**每次写入都先尝试恢复，失败即丢弃本行**，绝不写备份文件，告警同样
  节流
- panic hook 落盘用 `try_lock`（同线程重入不死锁）；锁中毒仍取回数据写入，短暂争用
  有界重试约 50 ms，超时放弃文件写入但仍输出 stderr
- 记录：启动版本、防火墙结果、托盘降级、音频初始化、P2P 绑定/SSRC/反向端口变化、
  反向编码配置变更、发送错误计数、每 30 s 一次的音频统计（块数/重采样/丢样/欠载、
  总延迟与比率微调、水位分解（抖动 + 解码+声卡）、比率与反馈/前馈量）
  与 RTP 统计（收包/迟到/重复/溢出/重同步/PLC/水位/SSRC）
- UI 底部为**单行**状态行，左右两段按连接状态切换（互斥，永远只占一行）：
  - 未启动：左 `广播地址: 255.255.255.255:44043`，右空
  - 已启动未连上：左 `广播地址…`；右按优先级：P2P 占用 → `● 已占用`（橙色，`status.p2p_busy`）；否则 → `● 可被发现`（绿色，`footer.discoverable`；`is_running` 与 `session.running()` 同步，运行且未连接且 P2P 空闲即由常驻监听线程单播应答发现）
  - 已连接：左 `延迟 N ms · 丢样 N · 欠载 N`；右 `● 反向串流已启用` / `○ 反向串流未启用`（`footer.reverse_on` / `footer.reverse_off`）
  - 「延迟」= 正在播放那一帧的"到达本机 → 出声"时长，口径见协议 7.14；`延迟/丢样/欠载` 位于 `footer.latency`
  - 右侧状态优先保留；左侧最多保留 `50%`（较短时只为实际宽度让位，右短左长时右侧完整、左侧截断），右侧预算 = `max - 左侧保留 - 4`，右长左短时右侧可超过 `50%`；随后以剩余宽度截断左侧诊断文本
- 顶行只保留 tagline（`ENJOY ME`）+ 连接状态（已停止/已连接/已断开/等待连接）+ VB-Cable 状态（`● VB-Cable` / `● VB-Cable 未安装`）；P2P 状态已迁到底栏右侧，避免三语长文案挤爆顶行
- 顶行超宽时按需求优先分配：先完整保留所有状态、剩余预算给 tagline（仅略超宽只截 tagline）；状态自然宽合计已超可用宽度时 tagline 至多占 `32%`，短状态保留自然宽、剩余预算瀑布式集中给仍超宽的长状态
- 连接状态（已连接/已断开/等待连接）由**控制面绑定状态** `p2p().is_busy()` 驱动：已连接/占用时显示连接态，释放后显示断开/等待；**不是**用“是否收到音频数据”判定（DTX/静音期无 RTP 不能误判断连）
- 提示不占基础布局：视图根控件始终为 `Stack`（base 固定为子项 0），无提示时不 push 浮层、不渲染任何提示控件（按钮到基础底栏固定 6px 间距）；有提示时 `Stack::push` 非交互浮层覆盖“码率/电平”统计卡区域（基础列同时用 75.2px 等高空位替换统计卡，旧统计数字/进度条不会从浮层下透出，不拦截底层按钮/输入交互），Error 红边框/文字、Info 蓝灰边框/文字；浮层卡片固定与统计卡同高 75.2px，≤4 行在卡片内垂直居中，>4 行在卡片内竖向滚动（内嵌滚动条），不裁切信息、不遮挡顶行/地址输入卡/按钮/底栏。根控件类型稳定，浮层出现/消失只增删子项，不重建 base 子树，保留 `text_input` 焦点/光标/IME 组合态/选区
- 地址输入卡：运行态以 `net.rs::format_listen_addr` 展示监听地址（IPv6 带方括号，端口越界防御回退 0，与 `engine.listen_failed` 共用唯一实现）；停止且 `pending` 期间改为只读展示框（同背景/边框/尺寸，不渲染 `text_input`，不可聚焦、不唤起 IME），解锁后恢复可编辑输入框
- 排查用户问题时优先索取该文件（**仅 debug 构建有该文件**）

### UI 状态指示

| 指示器 | 含义 |
|--------|------|
| `● 已停止` | 灰色 — 未启动（顶行） |
| `● 等待连接 / ● 已断开` | 红色 — 已启动无绑定（`disconnected` 为 false/true；英文 `● Waiting` / `● Offline`，日文 `● 接続待ち` / `● 切断`；顶行） |
| `● 已连接` | 绿色 — 控制面绑定存在（`p2p.is_busy()`，不是“收到音频数据”；顶行） |
| `● VB-Cable` / `● VB-Cable 未安装` | 绿色/橙色 — 虚拟声卡检测状态（顶行；中文 `● VB-Cable 未安装`，英文 `● No VB-Cable`，日文 `● VB-Cable なし`） |
| `● 已占用` | 橙色 — 已启动未连接且 P2P 被占用，显示在底栏右侧（`status.p2p_busy`；英文 `● In use`，日文 `● 使用中`）；占用中异设备 CONNECT 静默拒绝 |
| `● 可被发现` | 绿色 — 已启动未连接且 P2P 空闲，显示在底栏右侧（`footer.discoverable`；不再有“广播中”） |
| `[启动/停止] [开机自启] [反向串流]` | 反向串流按钮 — 停止时可用点击切换，运行时锁定（运行时显示 `反向串流` / `未启用`）。已连接时底栏右侧显示 `● 反向串流已启用` / `○ 反向串流未启用`（英文 `● Reverse on` / `○ Reverse off`，日文 `● 逆方向オン` / `○ 逆方向オフ`） |
| 提示浮层 | **不占基础布局**：根控件始终为 `Stack`（base 固定子项 0），无提示时不 push 浮层、不渲染（无空行/无常驻预留）；有提示时 `Stack::push` 非交互浮层覆盖“码率/电平”统计卡区域，基础列对应位置用 75.2px 等高空位替换统计卡（旧统计数字/进度条/边框不会透出，布局无位移）；浮层卡片固定高 75.2px = 统计卡高（内容坐标顶部 116.2px / 窗口坐标 130.2px，宽 292、内边距 6×8、内容区 63.2，背景 `0.16,0.16,0.20`；Error 红边框/文字、Info 蓝灰边框/文字；字号 11、行高 1.3、`Wrapping::WordOrGlyph`）。≤4 行在卡片内垂直居中；>4 行保持同高并在卡片内自上竖向滚动（内嵌滚动条宽 4 + 间距 4，非滚动文字宽 276 / 滚动文字宽 268），非滚动内容区与卡片均 `clip(true)` 兜底，不裁切信息、不遮挡顶行/地址输入卡/按钮/底栏。pending 期间后台静默应用防火墙规则，不显示浮层，仅已有 Error 时显示（局部 Error 优先；应用失败后由结果写入 Error 展示），成功不出现任何浮层；多条未解决 Error 由 `NoticeContent::Combined` 合并渲染（按当前语言重译、同类模板 key/相同 Raw 文本去重）；含 `notice.start_timeout`、`notice.start_interrupted`、`notice.firewall_and_tray_failed`、`error.firewall_timeout` 与 `error.firewall_lock_timeout` 三语文案；当前生产提示仅写入 Error，Info 为保留级别（样式与合并路径保留，`clear_info_notice` 仅清 Info） |

> 窗口固定 320×290（成品 322×322 正方形；内容区 292×262）。布局常量恢复原版视觉刻度（源 `windows/src/ui.rs`）：顶行 tagline 20px / 状态 11px / 状态间距 8px、行高固定 26px；卡片 padding 10px；地址标签 14px、标签-输入间距 4px、输入高 32px；统计卡 label 12px / value 22px / value 间距 2px / 进度条间距 6px / 条高 3px；按钮高 34px / 字号 16px / 间距 8px / 水平 padding 6px；底栏字号 10px、行高 13px；区块间距 8 / 8 / 15px（顶行→地址卡 / 地址卡→统计卡 / 统计卡→按钮），按钮到基础底栏固定 6px。基础列总高约 259.4px（余量 2.6px），**不含任何常驻提示高度**。
>
> 字符宽度估算（`ui.rs::estimate_char_width`）按 Microsoft YaHei（`msyh.ttc`）实测 advance 向上取整到 0.01em 查表（宽字符 1.01em；`●` 0.66、`○` 0.61、`·` 0.25、`…` 0.82、空格 0.30；破折号 U+2013/U+2014、弯引号 U+2018–U+201D、©/®/™/°/±/×/÷/≤/≥/≠/∞/Ω/★/• 等显式列出并留约 1–2% 余量；未列出且非宽字符保守回退 1.15em；ASCII 逐字符表；无旧版全局放大系数）；提示折行估算再留 2% 可用宽度余量，仅用于极端超长文本的省略/提示折行估算；正常三语顶行/底栏/按钮文案均不触发省略（有表测试）。

### 配置持久化

- 配置存储在注册表 `HKCU\Software\UDP2CAL`；`Config::save` 为多键事务，失败时按旧值回滚。
- 监听 IP、端口在点击「启动」时保存；`config.rs::normalize_listen_ip` 为加载与启动共用的校验：先按 IP 字面量判定（合法 IPv4/IPv6 直接接受，IPv6 文本最长 45 字符含内嵌 IPv4 形式，不受主机名长度限制）；只有**非 IP** 才套用“`localhost`（忽略大小写）或 ≤40 字符、多段 `[A-Za-z0-9-]`（每段不以 `-` 开头/结尾）主机名”限制。加载 `sanitize_listen_ip` 非法回退 `0.0.0.0`，启动校验空值提示 `notice.ip_empty`、非法提示 `notice.ip_invalid`（IP 或主机名）。
- 设备 ID 首次运行时自动生成（8 字节 u64，固定按 16 位 hex 读写）。读取兼容注册表 `REG_QWORD`/`REG_DWORD`/`REG_DWORD_BIG_ENDIAN`/`REG_BINARY(8)`/`REG_SZ`/`REG_EXPAND_SZ`；通用字符串（`REG_SZ`/`REG_EXPAND_SZ`）仅 `0x` 前缀或含 `a-f`/`A-F` 的串按十六进制解析，16 位纯数字仍按十进制（兼容历史十进制 REG_SZ，避免升级后设备 ID 漂移）；类型异常/读取失败回退文件 `%LOCALAPPDATA%\UDP2CAL\device_id`（严格按 16 位无前缀 hex 解析，可带 `0x`）。
- 开机自启开关保存到 `HKCU\...\Run` 键 + 配置键 `auto_start`；`set_auto_start` 用 `create_subkey`（Run 键可能不存在），把 Run 值与配置值作为同一事务写入（任一失败按旧值快照回滚，内存仅在两者都成功后更新）；`ToggleAutoStart` 在随后 `persist_config` 失败时回滚 Run/配置到切换前状态并保留/合并 Error 提示。
- 反向串流开关在停止时切换并保存到注册表，Win 重启后自动恢复
- 接收目标水位（“预期延迟”）保存为 `water_target_ms`；0 表示未设置，回退
  `UDP2CAL_WATER_TARGET_MS` / 默认 120
- 每次启动均从停止状态开始（`is_running` 为运行时状态，不持久化；`UDP2CAL_AUTOSTART=1` 时直接进入运行态）

### 局域网自动发现

- Windows 端常驻监听 UDP 端口 44043（独立线程 `start_broadcast_listener`，绑定 `0.0.0.0:44043`），**仅对收到的 DISCOVER_REQ 单播回复**；历史上每秒向 `255.255.255.255:44043` 广播 `DISCOVER_REPLY` 的线程已移除（该广播无接收方）。
- 多网卡/虚拟网卡/全局 TUN 适配：Windows 经 `WSARecvMsg` + `IP_PKTINFO` 读取请求到达的网卡索引，回复用 `IP_UNICAST_IF` 钉回同一出口与源地址；能力不可用回退系统路由并记日志。钉定失败时若此前已钉在旧接口，先尝试解钉 `IP_UNICAST_IF=0` 回到系统路由（解钉成功才清状态）；解钉失败保留旧钉并限频记录（1 次/秒，说明仍经旧接口发送）；失败日志限频 gate 仅在真实成功切换/解钉（`Applied`/`Cleared`）后清零，期望出口与当前一致（`Unchanged`，未调用 `setsockopt`）不清零；发送因钉死失败时解钉重试一次，最终发送失败同样限频记录（含目标地址与错误原因）。Android 按 `WifiNetworkBinder.candidateNetworks()` 逐个绑定 Wi-Fi 候选，同时向受限广播与各 IPv4 网段的子网定向广播发送 `DISCOVER_REQ`（`directedBroadcastV4`），绑定/发送失败 60 s 限频告警；只有真正成功发出过 `DISCOVER_REQ` 的候选才视为 Wi-Fi 路径可用（发送失败继续尝试后续候选），所有候选均未成功发送时才回退未绑定默认路由，且默认路由经 `isCellularDefault()` 确认非蜂窝/非未知时才兜底（否则跳过并限频告警）。发现结果记录命中候选的 `networkHandle`（`DiscoverResult.networkHandle`），同一 `deviceId` 去重保留最先到达一条，返回前按 `(deviceName 忽略大小写, ip, port)` 稳定排序；连接时 `UdpSender.connect` 经 `resolvePreferredNetwork(targetNetworkHandle)` 优先绑定命中网络，未指定或句柄失效回退候选首个。发现仍仅支持 IPv4，协议线格式不变。
- **v3 控制包**：手机端 `TYPE_DISCOVER_REQ`（空负载）→ PC 回复 `TYPE_DISCOVER_REPLY`（`listen_port` + 设备名 ≤254 字节，UTF-8 不截断字符），回复源端口 44043。
- **校验与限流顺序**：源地址必须为单播且端口非零 → 解析控制头 → `is_valid_discover_request`（类型 2、空负载、`device_id` 非全零）→ running/Busy 检查（Busy 不回复不扣令牌）→ 按源令牌（每源 5 次/秒，表上限 1024 项、条目 TTL 5 s、表满先清过期再淘汰最旧，无 30 s 周期清理）→ 全进程回复上限 64 次/秒。先校验后扣令牌，垃圾包不能烧掉合法源的配额。
- `listen_port` 取自当前监听端口（`Session::listen_port`，用户修改后立即生效）
- Android 侧发现回复校验源端口必须为 44043 且 `device_id` 非全零。

### 防火墙规则与路径绑定（设计取舍）

- 启动与改端口时 `windows/src/firewall.rs` 先经 COM API（`INetFwPolicy2`）枚举规则，
  要求恰好一条同名 `UDP2CAL-In-UDP` 完全匹配：当前 EXE 完整路径、端口集合
  `44043 + listen_port`、UDP、入站、Allow、已启用、`Profiles=all`（`profile=any`）、
  `RemoteAddresses=LocalSubnet`、`LocalAddresses=*`、`InterfaceTypes=All`、
  `EdgeTraversal=false`；同时要求 `remote_ports` 为不限（空/`*`/`any`）且 `service`
  为空（绑定服务的同名规则不适用于本程序）。枚举项类型转换或 `Name()` 读取失败时，
  检查按不完整处理，不允许部分枚举被确认成唯一匹配。程序路径匹配与新建规则共用
  `normalize_program_path`（`GetLongPathNameW` 展开 8.3 短路径/大小写，不存在时回退原路径，
  再 Unicode 小写），避免短名/非 ASCII 大小写导致重复重建。命中则不动防火墙，否则
  `netsh` 先删后加（需要管理员权限）；`program=`/`service=` 参数不再内嵌双引号，含空格路径
  由 `Command::args` 自动加引号，恢复/新建均输出 `interfacetype=any|lan|wireless|ras`
  （空/All→any、单值映射、多值/未知回退 any 并日志）与 `edge=yes|no`。
- **失败回滚与复核**：增删前保存旧规则快照；add 失败按 COM 快照恢复旧规则，delete 失败或
  存在旧快照时，add 后再经 `verify_added_rule` 复核唯一完全匹配（复核失败细节走三语
  `error.firewall_verify_detail`）；删除/恢复旧规则的错误片段分别用三语
  `error.firewall_delete_detail`/`error.firewall_restore_detail` 包装（无硬编码英文前缀）。`netsh` 失败详情经
  `netsh_failure_detail_from` 按 stderr→stdout（netsh 常把错误写 stdout）→本地化退出码兜底
  `error.netsh_exit_code`/`error.netsh_exit_unknown` 取，字节按
  UTF-8 优先、否则本机 OEM 代码页（`GetOEMCP()` + `MultiByteToWideChar`）解码。
- **COM 线程配对**：`inspect_rules` 在实际调用的后台线程（`spawn_offline` 新建）自行
  `CoInitializeEx`，成功（S_OK/S_FALSE）时由 `ComInitGuard`（`Drop` 调 `CoUninitialize`）配对，
  `RPC_E_CHANGED_MODE` 或失败不创建；COM 对象全部释放后才 drop 守卫。
- **超时与过期收敛**：仅 `netsh` 子进程有界执行（`NETSH_TIMEOUT = 6 s`，每 25 ms `try_wait`，
  超时 kill + wait 回收并返回 `error.firewall_timeout`；kill 失败返回 `BoundedWaitError::KillFailed`
  且不再 `reap` 避免无界 `wait`，`netsh()` 以 `NetshFailure::{Timeout,Other}` 区分：超时文案直接
  作为基础错误不再套 `error.firewall_cmd`，其它 IO 失败才包装）。COM 检查/枚举为同步调用
  无超时（无法安全取消），MpsSvc/FirewallAPI 挂起时后台线程可能滞留并继续持有 `FIREWALL_LOCK`。
  后台任务等待 `FIREWALL_LOCK` 改为 `try_lock` 轮询最长 `FIREWALL_LOCK_WAIT = 10 s`（短于 12 s
  pending 超时），等锁超时返回 `FirewallOutcome::Busy`：Start 路径清 pending、推进代次、回退
  `FirewallGate` 端口并显示 `notice.start_timeout` 可重试，启动路径返回
  `error.firewall_lock_timeout` 写入持续告警。事件循环退出后的 pending 规则收敛在脱离 Tokio
  生命周期的标准线程执行；主线程通过完成信号最多等待 2.5 s。COM 同步操作自身无超时/取消，
  因此线程可能继续运行并持有 gate/防火墙锁；等待超时或线程创建失败均记录日志并让主线程继续退出，
  规则允许暂时遗留到下次启动收敛。持锁调用 `add_firewall_rule` 返回后、释放锁前按
  `FirewallGate` 复核（`stale_correction`/`reconcile_stale_firewall`）：若期间已超时/改端口/换代次，
  最多一次重新收敛到**已提交端口** `committed_port`（`AtomicU32`，`FirewallGate::new` 初始化为
  启动有效端口；仅 `finish_start` 提交新端口与 `PortChangeFailed` 回退 `old_port` 时
  `commit_port` 更新，`begin_start`/`abandon_pending_start`/超时 `invalidate` 不改它；任务当前
  gen/port 匹配仍直接 `Current`，过期时才以 `commit_port` 为目标，已提交端口无效时回退旧端口/
  本次端口），旧任务副作用不再停在未提交的 pending 端口。
- **提示合并**：校验失败（`notice.ip_empty`/`ip_invalid`/`port_invalid`/`port_zero`/`port_reserved`）与
  `EngineError` 均经 `set_notice` 写入；瞬时 Error 经 `NoticeContent::Combined` 合并（渲染按当前
  语言、同类模板 key 或相同 Raw 文本去重，旧 Error 遇新 Error 保留合并，Info 可被 Error 替换但
  不覆盖未解决 Error）。合法 Start 只定向清除 5 个校验类模板 key（`clear_validation_notices`），
  保留配置保存失败/自启失败/防火墙失败等无关 Error；`persist_config` 成功时定向清除
  `notice.config_save_failed`（不影响其它 Error）；`finish_start` 在保存失败且防火墙失败时清除
  旧单项 `config_save_failed` 后依次合并写入 `notice.firewall_failed` 与 `notice.config_save_failed`
  两条独立模板 Error（不再使用不可定向清除的组合模板 `notice.firewall_and_config_save_failed`，
  该三语 key 已删除），后续保存成功清除 `config_save_failed` 后仅剩防火墙错误；
  `PortChangeFailed`/`start_interrupted`/`start_timeout` 均走合并写入。当前生产提示仅写入 Error，
  `Info` 为保留级别，`clear_info_notice` 仅清 Info、对 Error 为空操作。
- **UI 线程隔离**：防火墙检查/添加/恢复在 `spawn_offline` + `Task::perform` 中执行，
  由 `FIREWALL_LOCK` 串行，并经 `FirewallGate` 校验代次与端口，过期任务跳过；pending 期间
  Start 禁用、地址输入切换为只读展示框（不可聚焦）；12 s 无结果提示超时并允许重试。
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
| **Windows 端** | Ready 时收到合法 CONNECT 直接绑定并回 ACK（无本机确认/配对）；Busy 时仅同一 `device_id` 且源 IP+端口完全一致的 CONNECT 可刷新，异设备或端点迁移静默丢弃；`Session::p2p` 绑定关系不变 |
| **第三方 Android 端** | 收不到 `CONNECT_ACK` → `isAckFresh()` 恒为 false → **不编码不发送任何正向 RTP**；持续发 CONNECT 等待（由 Win 端静默丢弃，不影响已有连接） |
| **已有 Android 端** | 正常收到 `CONNECT_ACK`（device_id + forward_ssrc 匹配保活分支），RTP 正常解码播放，**完全不受影响** |

全零 `device_id` 在进入状态机前即被丢弃，不能建立绑定，也不能触发发现回复。源地址必须为单播、端口非零（拒绝未指定/广播/组播及 IPv4-mapped）；反向发送目标由同一已验证单播源 IP + `reverse_port` 派生。

> 旧描述“8 字节 device_id 碰撞会让 Windows 误判同设备并回复 CONNECT_ACK 给第三方”已不成立：
> `handle_control` 对同设备但源 IP+端口不匹配的 CONNECT 直接丢弃（静默），不会回 ACK；只有同时伪造到绑定源 IP+端口才可能。
>
> **威胁模型与已知残留风险**：Windows 端已无首次连接确认与配对持久化，Ready 时任何能发送合法 CONNECT 的局域网主机都可直接建立绑定并收到反向音频。`device_id` 随 `DISCOVER_REPLY` 明文发送，**不是凭据**；占用期对异设备 CONNECT 的静默忽略只防抢占现有会话，同设备端点校验也只是比对明文 `(device_id, 源端点)`，不构成身份认证。
> **已知残留风险（v3 不修复）**：无认证 CONNECT + 伪造单播源 IP 仍可让 Windows 在 Ready 绑定，并把环回音频 RTP 发往任意单播 `IP:port`（UDP 反射/音频泄露）。当前缓解为 CONNECT 参数变更限流（突发 4、稳定 2/s）、重启合并队列与绑定代号、单播源校验、发现限流/输入校验、4.5 s 超时；彻底修复需协议 v4 带 cookie/认证的握手。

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
| tokio 接收流（iced subscription） | `recv_from`（65535 字节缓冲、错误分类退避）、解复用、校验、插抖动缓冲、回 ACK；每 500 ms 在所有路径（含超时/丢弃）发 `StatusUpdate` | 解码、阻塞等待播放 |
| `udp2cal-decode` | 在 jitter 锁内复核 epoch 与 `last_epoch` 后完成拉取与 FEC 前瞻（同一快照）；发现 epoch 在循环顶部复核后变化则跳过 pull，回到顶部先复位 decoder/PCM 状态；阶跃裁剪；解码/PLC 与 trim 解码在锁外、两级漂移校正、重采样、写环；仅在 `ring_ms < DECODE_LIMIT_MS` 时生产；`underrun` 仅在 `playback_active` 计数；输出缓冲只给 480 样本；空闲等待只响应运行态/音频代次变化（不把回调 unpark 当 tick） | 网络 IO、用定时器当节拍 |
| `cpal_wasapi_out`（cpal 回调线程） | 分批从环读取 PCM 并复制到输出声道、补静音、以设备帧发布**写入后**的 `played_frames` / `device_latency`、用 seqlock 发布**写入后**时钟采样、unpark | 加锁、分配、调用 Opus、写日志 |
| `udp2cal-audio` | 枚举设备、查询配置、构建输出流、配对 QPC/`Instant` 并请求播放，就绪后 park（取消后释放流）；调用方等待就绪的 2.5 s 预算覆盖整个流程，流构建只拿剩余预算；`AudioWriter::drop` 等待回收超时后分离 | 处理回调（回调在 `cpal_wasapi_out`）、无界 join |
| `reverse-capture` | 线程先成功初始化 MTA COM；初始化失败记录 HRESULT 并退出，不在未初始化的线程上调用 WASAPI；WASAPI 环回（事件驱动，`SetEventHandle` 失败用无 EVENTCALLBACK 重建回退轮询）→ 10 ms 组帧 → 1 帧节拍整形（`advance_slot` + `next_slot_after_send_with_start`：开始迟到即从实际发送重锚；队列上限 2 帧，超额丢最旧、不推进时间戳/序号）→ `PendingDiscontinuities` / `dtx_gap_pending` 兑现 `M=1` → Opus → RTP；等待已到期立即返回，无高精度定时器/采集时按精确剩余时长睡眠（无 5 ms 兜底） | 无界应用层积压、等待 ACK |
| 发现监听线程（`start_broadcast_listener`，绑定 `0.0.0.0:44043`） | 仅应答 `DISCOVER_REQ`（先校验再按源/全局限流，单播回复） | 触碰音频路径、周期广播 |
| `reverse-stop` / restart worker | `ReverseSender::stop()` 2.5 s 有界等待后分离；`RestartQueue` 合并最新重启请求并按代号校验；仅 `worker_active` 为真时 `pending` 才算在途，孤立 `pending` 由 1 Hz 保活经 `reverse_restart_orphan_for` 重新调度；单次重启处理 panic 由 `catch_unwind` 捕获并按 `Stale` 统一收尾（清 `active`、清 `worker_active`、递增 `restart_epoch`，锁中毒经 `into_inner` 恢复）；后台 stop/join 线程创建失败一律直接 drop 旧发送器（`Drop` 只置取消标志、不 join）；`spawn_stop_after_restart` 两次建线程失败后若 `restart` 锁空闲则按阈值取出并 drop，仍被占则留待下次 restart 同步停止 | 阻塞 UI 线程、触碰过期代号发送器、死线程检测/配置更新被永久压制、panic 后队列卡死或极端资源耗尽下继续发送 |

### 关键实现点（规则本身见协议第七章）

> 参数值（目标水位、PI 增益、前馈窗、比率上限）、状态机、算法步骤一律以
> [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md) 第七章为准，本节**不复制**——
> 两处各写一份的结果就是慢慢跑偏。

| 机制 | 位置 | 为什么必须这样 |
| --- | --- | --- |
| 水位只用**一个口径** | `session/audio.rs` 解码线程：`water = jb.water_ms() + pipe_ms`，`pipe_ms = frames_to_ms_ceil(ring_frames + dev_frames, device_rate)`；`WaterSnapshot` 在 `jb.pull` 前把先读取的 `ring_frames`/`dev_frames` 与锁内的 `jb.water_ms()` 合并 | 抖动缓冲、解码环、声卡缓冲三段都是"可听点之前压着的媒体量"，加在一起才等于真实排队时长；分开算就会互相打架，需要偏移记账去补。`pull` 后读水位每轮少算一帧（10 ms）。Android 侧 `ReverseLink.kt` 同口径：在 `linkLock` 内、裁剪与 `pull` 之前读取 `jitter.waterMs() + pipeMs`（`pipeMs` 经 `framesToMsCeil` 换算） |
| 毫秒换算向上取整 | `session/audio.rs::frames_to_ms_ceil`、Android `service/ReverseLink.kt::framesToMsCeil` | `ring_ms`/`pipe_ms` 向下取整会让 `DECODE_LIMIT_MS=40`/`PLC_LEAD_MS=20` 实际超出不足 1 ms；向上取整后成为真实时长上界；Android 同口径 |
| 设备延迟与时钟采样（写入后口径） | `audio.rs` 回调：将 `playback − callback`（旧队列 + 引擎延迟）换算为设备帧后加本批 `need_frames`，限于一秒；时钟采样发布 `(本批写入后累计帧, playback 的 QPC 纳秒 + 本批时长)`；每条流在 `play` 前以 `Stream::now()` 与本地 `Instant` 配对 | 以帧直接记账，不在帧→微秒→帧的往返中丢掉本批已交付的帧；回调批次大小变化时，帧数与时刻仍配对。重建不会把新回调的时间映回旧流的起点。`BufferSize::Fixed` 只是请求值，延迟以 WASAPI 时间戳估算；环水位、延迟是分别读取的，不是同一个原子快照 |
| 预解码深度 ≤40 ms | `rtp::JitterBuffer::pull`：`ring_ms >= DECODE_LIMIT_MS` 就返回 `Wait`（解码线程每轮也检查） | 不设上限时，断流期解码线程会以 CPU 速度灌 PLC，`next_ts` 跑到可听点前面几百毫秒，恢复后真包全被判迟到 |
| Android 起播阈值 ≤ 解码生产门限 | `AudioPlayer.tryCreateTrack()`（API 31+）：`setStartThresholdInFrames(startThresholdFramesFor(bufFrames))` = 1 帧/10 ms（钳到请求缓冲内） | 默认阈值等于服务端实际分配容量；Android 17 部分路由会扩大分配（如 245 ms），高于解码侧停写的 ~49 ms，双方死锁导致反向无声（`BUFFER TIMEOUT` 循环）。阈值低于 `DECODE_LIMIT_MS` 才能在提交 1–2 帧（首帧重采样后约 455 帧，第二帧累计 ~935 帧，~20 ms）内起播；稳态水位仍由 `DECODE_LIMIT_MS` 控制 |
| 回调唤醒解码线程 | `audio.rs`：`thread.unpark()` | 播放头前移本身就是"该拉下一帧"的信号，不需要定时器 |
| 前馈管设备钟差 + 反馈管长期残差 | `rtp::DeviceRateEstimator` / `rtp::DriftController` | 前馈观测 `(设备帧, QPC)`，测的是媒体时钟相对**声卡设备时钟**的频差；反馈对 4 s 低通后的水位做慢 PI，只修长期残差。前馈斜率的限速按真实 `dt_ms / FRAME_MS` 缩放（5 ms 间隔为 0.5×步进，不取 `max(1.0)` 放大 2 倍）；观测间隔超过 `RATE_OBS_GAP_RESET_S=3 s` 整窗重置 |
| 没有播放头，也没有偏移记账 | 旧 `PlayheadClock`（base/余数/offset/`note_*`）已删除 | 一旦存在"设备帧↔媒体时间戳"换算，就必须记住偏移；改为纯水位口径后，`played_frames` 不参与任何播放判定，换算链与三处补丁一起消失 |
| 尾部洞 hold 与信用 | `jitter.rs` `HoldState::Active{left,credit}`/`TimedOut{credit}` | 超时后保留已输出 hold 帧数；恢复时按 `min(credit, gap_frames)` 抵扣并失效被跳过槽位，避免重复 PLC；`pull_trim` 每推进一帧消耗一帧 credit |
| 重同步阈值按样本精确比较 | `RESYNC_GAP_SAMPLES = 9600`，`gap_samples > 9600` | 200.02 ms（9601）不被向下取整漏判；非整帧走相位分支，对齐的 10080 样本走 `M=1` 分支 |
| flush 只投递请求 | `audio.rs::Ring::request_flush` / `apply_pending_flush` / `pop_into` | `tail` 归消费者；落地时按模距离判断请求是否仍在可读范围，先推进 `tail` 再 CAS 清 `flush_to`，新请求不会被覆盖。`len()` 在读取请求之后复核 `tail`；环位置回绕时水位仍正确，且有效位置永远不撞无请求标记。正常回调对每批可读帧只获取一次 `head`、发布一次 `tail` |
| 设备枚举 panic 隔离与有界初始化/回收 | `audio.rs::catch_device_panic` / `start_stream_thread` / `join_thread_bounded` | cpal 0.18 设备枚举/配置查询内部有 `expect`/`unwrap`：UI 侧 `detect_vb_cable` 仍独立隔离 panic；播放初始化在工作线程沿用 VB-Cable 优先/默认设备回退及错误处理。超时后调用方不等驱动；工作线程一旦从阻塞调用返回就检查取消/剩余预算并清理迟到的流。驱动调用自身无法被强制中断。`AudioWriter::drop` 同样按 2.5 s 等待预算回收旧流 |
| 1 帧节拍整形 | `capture.rs`：开始发送按半帧重锚（`advance_slot`）；发送完成后由 `next_slot_after_send_with_start` 决定：开始已迟到（> 半帧）时从本次实际发送（`completed.max(started)`）起重锚 `+gap`，开始准时则仅当 `completed > slot + gap` 才重锚（`next_slot_after_send`）；队列上限 2 帧，超额丢最旧且不推进时间戳/序号 | 环回事件成簇交货，直接发会让接收端水位呈锯齿；按完成时刻半帧重锚会把正常耗时 6 ms 的发送周期永久拉长，所以开始准时只用完成时刻防跨周期；开始迟到 > 半帧若仍退回原 `slot + gap` 会让下一帧很快连发（突发） |
| 采集不连续与 DTX/静音兑现 | `capture.rs::PendingDiscontinuities` / `FrameSender.dtx_gap_pending` | `DATA_DISCONTINUITY` 提前于帧边界到达时不能直接置 marker；按帧计数在新段首包（含静音段后）兑现为 `M=1`。编码 `Ok(0)` 或显式 `SILENT` 缓冲跳过编码且队列为空时置 `dtx_gap_pending`，下一真实包置 `M=1`；编码错误/超限/1–2 字节 DTX 包不置位；仅成功发出 `len > 0` 包后清除，发送失败保留 |
| 反向分段耗时与统计口径 | `capture.rs::ReverseStats.loops` / `ReverseSnapshot::avg_loop_us` / `avg_us` | `wait_us`/`read_us` 每个发送循环累加（含静音期），按 `loops` 均分；`encode_us`/`send_us` 仅在组帧编码/发送时累加，按 `frames` 均分；`[Reverse] 30s` 日志分列两套口径 |
| 发送错误日志种类可见 | `capture.rs::should_log_send_error` + `last_send_error_kind` | 首错或 `ErrorKind` 变化经 `defer_logf!` 打印（不阻塞发送线程）；成功发送复位 `None`，恢复后再错重新打印首条 |
| 发送循环等待无 5 ms 兜底 | `capture.rs::CaptureState::wait_for_data` | 待发帧到点立即返回（无论有无 capture/timer）；有高精度定时器用 `wait_until`；无定时器/采集时按精确剩余时长睡眠（上限 `WAIT_TIMEOUT_MS`）；空闲无采集睡 `WAIT_TIMEOUT_MS`；热路径缓冲按 48k/192k 40 ms 与 2+4 帧上界预分配 |
| 节拍等待用高精度定时器 | `hires.rs::HiResTimer`（`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`） | Windows 默认定时器分辨率 15.6 ms，会把 10 ms 网格量化成 15.6 ms 的稳定偏移（实测 avg 迟到 15.8 ms）。不调 `timeBeginPeriod`：那是进程级全局状态 |
| 重锚帧不计入迟到统计 | `capture.rs::ReverseStats.reanchors` | 迟到量描述"网格多准"，不是"停顿多久"：一次 8 s 无声间隔曾把窗口均值从 0.3 ms 拉到 4.2 ms |
| PCM 环满丢最旧（防御路径） | `audio.rs::Ring::push_latest` + 既有 flush 通道 | 只丢新样本等于把满载延迟永久保留；丢掉未播的旧数据才能把水位压回目标（`满丢旧数据=` 计数）。当前解码线程受 `DECODE_LIMIT_MS` 门控，正常播放水位不会逼近 341 ms 环容量，该路径与 `dropped`/`满丢旧数据` 计数属防御/会话层机制，正常统计应为 0 |
| 欠载只在活跃播放计数 | `audio.rs::underrun_frames(filled, need, playback_active)`；解码线程在拉取后发布 `playback_active` | 空闲/预缓冲/停止时回调补静音不是欠载 |
| 反馈只在出声时评估 | `session/audio.rs` 解码线程 `feedback_on = !rtp_idle && playing` | 预缓冲阶段水位必然低于目标，PI 会把积分压到负饱和（实测 -1100 ppm），起播后要花 ~80 s 退饱和 |
| Opus 带内 FEC 重建 | `rtp::JitterBuffer::peek_current` → `decoder.rs::OpusDecoder::decode_fec`（Android 侧 `ProtocolNative.jbPeek` → `decoderDecodeFec`） | 丢帧的 LBRR 冗余在**下一个包**里，所以补洞前必须能前瞻而不消费；FEC 模式下 `opus_decode` 会填满调用方容量，只能给一帧（480 样本）。解码输出缓冲统一只给 480 样本，非 480 帧（2.5/5/20/40 ms）、多帧包（如两帧 10 ms 总长 960 采样）与空包在调用前拒绝且不触碰 libopus 状态（1–2 字节 DTX 精简静音包按合法 10 ms 解码）；`FEC_FRAMES` 仅统计真实带 LBRR 且解码成功、上一包非 CELT-only 的帧；`decode`/`decode_fec` 失败或 PLC 之后上一包模式记为未知，保守不计 FEC，直到下一次成功解码恢复；`decode_fec` 返回 `None`（未过帧长校验或 libopus 失败）时调用方补 `conceal()`，`conceal()` 也失败才走静音；解码器重同步/新会话的 `reset()` 经 libopus `OPUS_RESET_STATE` 原地清空解码状态（保留 Deep PLC complexity，失败经 `defer_logf!` 记录并同样清模式记录）；FEC 前瞻在 `pull_and_trim` 的同一 jitter 锁内与 `pull` 同一快照完成（`peek_current` 只读拷贝负载，`Plc` 路径 `pull` 不写 `out`，避免锁外二次加锁期间 rebase/reset 把新时间线包当作旧时间线 LBRR），锁外只做 Opus `decode_fec`/PLC；trim 解码在锁外，失败补 `conceal` |
| 解码线程生命周期与统计边界 | `session/audio.rs` `rebuild_output_if_failed` / `handle_idle` / `reset_on_epoch_change` / `pull_and_trim` | 输出流重建先替换旧流并在阻塞回收（旧流 Drop 最多 2.5 s）后复核音频代次，过期直接退出不得 reset jitter/估计器/写状态/打“已重建”日志，失败分支写日志/状态前同样复核；空闲等待循环只响应 `running()` 或代次变化（50 ms 兜底轮询，回调 unpark 不驱动空转）；进入空闲与 epoch 切换先 `set_playback_active(false)` 再 `flush()`；重建路径以新流（空环）替换旧流并在阻塞回收后复核代次，再 `set_playback_active(false)` 并重置 jitter/估计器（重建不调用 `flush()`）；空闲/epoch 边界清空 RMS 统计窗口（`rms_sum/rms_count/last_stats`），新会话首窗不沿用上一段电平；裁剪 tick 的 `audible_ts` 用裁剪循环之后、本次 `pull` 之前的播放头（被裁帧不计可听点） |
| 阶跃裁剪与欠载恢复门控 | `rtp/step.rs` + 两端解码循环：`can_trim = playing && !恢复期`（`STEP_TRIM_HOLD_MS=1500 ms`） | 刚补过 PLC/欠载后水位回升多是恢复回填，不应立刻裁剪；限额命中时不清 `over_since`，由 `take_limited_log()` 每 60 s 节流日志 |
| 收发缓冲放大到 1 MiB / 接收 65535 | `capture.rs` 反向 send、`net.rs` 正向 recv、`UdpSender.kt` 双向；主/发现 UDP 接收缓冲取最大数据报 65535 | 突发补齐时让内核吸收峰峰差，用户态少一次丢包；65535 缓冲避免大于旧缓冲的数据报触发 `WSAEMSGSIZE` |
| 接收错误分类与周期统计 | `net.rs::classify_udp_recv_error` + 500 ms `StatusUpdate` 在所有路径末尾执行 | `WSAEMSGSIZE`/中断不睡眠，`WSAECONNRESET` 10 ms，其它 50 ms；避免错误路径忙等或跳过统计。仅被接纳/超时 reset 的 RTP 唤醒解码线程 |

### 快速双击防抖

`ToggleRunning` 入口检查 200ms 防抖，避免旧 socket 未完全释放时新 socket 绑定失败。同时输入框 `PortChanged` 实时校验 `parse::<u16>()`，非法输入时边框变红。

```rust
if self.last_toggle_instant.elapsed() < Duration::from_millis(200) {
    return Task::none();
}
```

### 关键状态与并发原语（Windows）

| 名称 | 位置 | 职责 |
| --- | --- | --- |
| `P2pState` / `generation` | `session/mod.rs` | 绑定状态（设备 ID/源地址/SSRC/反向端口）与单调绑定代号；超时/停止/换绑递增代号，过期任务按代号丢弃 |
| `RestartQueue` / `ReverseRequest` | `session/mod.rs` | 参数变更重启请求的合并队列（单 worker，最新请求覆盖（含换代后的新请求）；请求带 `seq`、`generation`、`restart_epoch`；过期请求不触碰当前发送器）；仅 `worker_active` 为真时 `pending` 才算在途重启，线程创建失败/worker 缺席留下的孤立 `pending` 由 1 Hz 保活经 `reverse_restart_orphan_for` 识别并重新调度，不再永久压制死线程检测或配置更新；worker 单次处理 `catch_unwind` 隔离 panic 后走统一收尾恢复队列；`handle_control` 先入队再设死线程重试窗口，有在途重启时保活不清除 retry，worker 仅在本请求非死线程重试且队列无更新 `pending` 时清除 retry；reset 收尾只清理刚释放绑定代号的 retry，迟到旧收尾不清除新会话重试窗口；锁序 `reverse.restart` 持锁期间可再取 `reverse.sender`/`reverse.detached`/`p2p`（小号先拿，无环） |
| `ReverseSender::stop` / `Drop` | `capture.rs` | `stop()` 最多等待 2.5 s 后分离；`Drop` 只置取消标志（不 join；发送线程在 ≤ 约 10 ms 发送循环内或卡住的初始化返回后自行退出，句柄随 `ReverseSender` drop 而 detach），绝不阻塞调用线程。UI 停止用 `stop_before_generation` 阈值区分新会话安装的更高代号发送器；后台 join 线程创建失败时直接 drop 旧发送器取消，不退回同步 stop/join |
| `FirewallGate` / `FirewallOutcome` / `NoticeContent::Combined` / `PersistentNotices` / `PendingStart` | `app.rs` | 防火墙异步任务代次/端口/已提交端口校验、`FIREWALL_LOCK_WAIT=10 s` `try_lock` 等锁超时返回 `Busy` 并允许重试（启动路径等锁超时返回 `error.firewall_lock_timeout`）、释放锁前经 `stale_correction`/`reconcile_stale_firewall` 将过期任务规则收敛到已提交端口 `committed_port`（`new` 初始化为启动有效端口；仅 `finish_start` 与 `PortChangeFailed` 回退调用 `commit_port`，`begin_start`/`invalidate` 不改它）；`FIREWALL_LOCK` 保护 `netsh` 串行，`firewall.rs` 单次 `NETSH_TIMEOUT=6 s` 有界执行（仅子进程有超时，COM 检查/枚举同步无超时）；持续告警拆分 `tray` 与 `startup_firewall` 两类（启动成功只清启动防火墙告警，保留托盘降级）；`Combined` 按模板 key/Raw 文本去重合并瞬时 Error，校验失败与 `EngineError` 走合并写入，合法 Start 只清 5 个校验类模板 key；`finish_start` 保存+防火墙双失败合并 `notice.firewall_failed`/`notice.config_save_failed` 两条独立模板；`persist_config` 成功定向清 `notice.config_save_failed`；当前生产仅写 Error，`Info` 为保留级别；`PENDING_START_TIMEOUT = 12 s` 超时按代次判断；事件循环退出（正常/错误）后 `shutdown_firewall` 推进代次；仅有不同于已提交端口的 pending 目标时才收敛，等待锁最多 10 s，在途持锁任务仍按 stale 路径收敛 |
| `WaterSnapshot` / `playback_active` / `device_clock_sample` | `session/audio.rs`、`audio.rs` | 同一时刻水位快照；活跃播放标志（欠载计数门控）；设备时钟采样 seqlock 成对发布（写入后累计帧 + 写入后时刻，写侧置奇后 Release fence 与读侧 Acquire fence 经字段读写配对，防弱内存序下撕裂） |
| 音频初始化代次 `begin_audio_init` / `set_audio_state_if_gen` / `fail_audio_if_pending_gen` / `set_decode_thread_if_gen` | `session/mod.rs`、`session/audio.rs` | `Session::audio_state` 为打包 `AtomicU64`（高位代次 + 低位状态，无锁 CAS）：`begin_audio_init` 在 `decode_thread` 锁内清空旧句柄槽位再递增代次并置 `Pending`（与 `set_decode_thread_if_gen` 的锁内校验写互斥，消除旧 worker 迟写窗口；spawn 失败槽位保持空）；`audio_state_with_gen` 一次读取 `(代次, 状态)`；`set_audio_state_if_gen` 仅当前代次可写状态；`fail_audio_if_pending_gen(generation)` 为精确值 CAS，仅打包值恰为 `(generation, Pending)` 时改为 `(generation, DeviceFailed)`，其余立即 false（测试便捷包装 `fail_audio_if_pending` 先读当前代次再调用）。`settle_audio_state` 用读取的代次做 CAS，失败后重读最新状态：Ready→继续运行、失败态→对应 key、更新代次 Pending→返回 None 交新启动流程（不误杀新代次）。`set_decode_thread_if_gen` 在 `decode_thread` 锁内校验代次，旧 worker 不得覆盖新唤醒句柄。`DecodeCtx` 携带 `audio_gen`：`DecodeCtx::new`/`rebuild_output_if_failed` 状态写入带代次校验；`rebuild_output_if_failed` 每轮重试前（sleep 前/后）与新流打开成功后在 `jitter().reset()` 前复核代次，过期丢弃新流返回 false 且不触碰共享状态；`DecodeCtx::new` 后复核代次过期即 drop `ctx` 释放输出流退出，`run` 循环顶部代次过期即退出——解码线程仅当前代次可运行/写状态/写唤醒句柄，防止旧 worker 覆盖新状态或双解码线程/双输出流并发 |
| `PendingDiscontinuities` | `capture.rs` | 采集 `DATA_DISCONTINUITY` 在帧边界兑现为 `M=1`（含静音段） |
| `LoopbackCapture` 回退 | `capture.rs` | `SetEventHandle` 失败时释放 client，以无 `EVENTCALLBACK` flags 重建走轮询 |
| `Config` 事务/设备 ID | `config.rs` | `save` 回滚；`set_auto_start` 将 Run 值与配置 `auto_start` 同事务写入失败回滚、成功后才更新内存；`DeviceIdValue` + 文件回退 `%LOCALAPPDATA%\UDP2CAL\device_id`（注册表合法时 `sync_device_id_file_if_needed` 补齐回退文件）；`normalize_listen_ip` 供 `sanitize_listen_ip` 与 `app.rs` 启动校验共用（先判 IP 字面量再套主机名限制）；`load_language`/`Config::load` 经 `i18n::normalize_code` 归一注册表 `language`；`REG_SZ` 仅 `0x`/含 `a-f` 按 hex，16 位纯数字仍十进制，回退文件严格 16 位 hex |
| `firewall::rule_matches` / `verify_added_rule` / `wait_bounded` / `ComInitGuard` / `normalize_program_path` / `netsh_failure_detail_from` / `decode_with_codepage` | `firewall.rs` | 纯谓词校验全部规则属性（含 `remote_ports` 不限、`service` 为空、`InterfaceTypes=All`、`EdgeTraversal=false`）；程序路径经 `normalize_program_path`（`GetLongPathNameW` + Unicode 小写）归一后匹配/写入；添加后复核唯一完全匹配，失败按 COM 快照恢复旧规则，复核失败细节为三语 `error.firewall_verify_detail`，删除/恢复旧规则片段为三语 `error.firewall_delete_detail`/`error.firewall_restore_detail`；`build_add_rule_args` 不加内嵌引号并输出 `interfacetype`/`edge`；`netsh` 失败详情按 stderr→stdout→本地化退出码（`error.netsh_exit_code`/`error.netsh_exit_unknown`）并优先 UTF-8/否则 OEM 代码页解码；`inspect_rules` 在后台线程以 `ComInitGuard` 配对 `CoInitializeEx`/`CoUninitialize`（仅成功时创建）；`netsh` 子进程 `NETSH_TIMEOUT=6 s` 有界轮询（25 ms），超时 kill+wait 返回 `error.firewall_timeout`，kill 失败返回 `KillFailed` 不 `reap`，`netsh()` 以 `NetshFailure::Timeout` 直接给出超时文案、`Other` 才包 `error.firewall_cmd` |

### 关键并发与生命周期命名（Android）

| 名称 | 位置 | 职责 |
| --- | --- | --- |
| `ForegroundGate` / `ShutdownGate` / `createSupervisedScope` / `guardedLoop` | `service/CaptureService.kt`、`service/CaptureStatus.kt` | 会话 token 与后台采集/前台通知串行（`cancelSession` 撤销未启动 token）；`MainActivity` 用 `startService` 启动，迟到的 `onStartCommand` 若会话已结束/被撤销直接返回 `Ended`、不调用 `startForeground`（不闪前台通知），由 `runServiceStartCommand` 执行 `stopSelf(startId)`（若未来改用 `startForegroundService`，须先满足 5 s 内 `startForeground` 的契约再停）；`onDestroy` 在后台 daemon 线程 join 协程与停止线程后才 `closeNative`；协程异常由 `CoroutineExceptionHandler` 兜底并监督循环重启；前台通知带返回 `MainActivity` 的 `contentIntent` 与「停止」动作（`PendingIntent.getService` + `ACTION_STOP`，`FLAG_IMMUTABLE`），`onStartCommand` 识别 `ACTION_STOP` 后停止采集并撤下前台；前台启动失败回滚改用 `CaptureLifecycle.abortSessionWithError` 保留终止错误（权限失败映射 `error_mic_init_denied`），`MainActivity.doStart` 在 `RECORD_AUDIO` 未授权时只引导授权不启动服务 |
| `WifiRecoveryState` / `recoveryRetryJob` / `requestLinkRestartLocked` / `stopExecutor` | `service/CaptureLifecycle.kt` | Wi-Fi 丢失时 parked 释放采集/锁；恢复期失败指数退避 500 ms→5 s，仅新 `onAvailable` 立即重试；`requestLinkRestartLocked` 把重启决策、`pendingRestart`/`restartPending` 写入、取消 `captureJob`、取消恢复退避定时器放在同一 `lifecycleLock` 临界区，锁内若 `captureJob == null && hasNewCapture && activeParams != null` 直接 `doStartCapture`（不留无人消费的 pending/parked 死锁），仅在重启确实排队或直接启动后调用 `cancelRecoveryRetryLocked`；`onWifiLost` 保留 `PARK_WAIT` 语义；停止动作专用单线程线程池，`reverse.stop` 绑定反向会话代次；未绑定默认路由会话（`sessionNetwork == null`）由 `WifiNetworkBinder` 默认网络回调（`onDefaultRouteChanged`，仅安全状态变化通知）与 `ControlLoop` 每秒 CONNECT 前兜底检查驱动：默认路由为蜂窝/无法确认时 `markDefaultRouteUnsafe` 挂起（不改 `lost` 集合）并停采关 socket，恢复安全或 Wi-Fi 可用时重建，`doStartCapture` 在 connect 成功后、起流前复核未绑定且不安全并 park；等待/parked 收尾清零实时码率与反向统计，`markWaiting` 重置 `lastLossSwitched`；`fail`/`onCaptureStalled` 清除非显式排队重启，finally 消费重启前校验 `hasNewCapture || explicit` |
| `SenderSessionGuard` / `resolveHostBlocking` | `UdpSender.kt` | 会话 `closed/generation/ACK/SSRC` 同锁提交；`close()` 与 ACK 提交互斥；DNS 解析 3 s 超时可中断（`DNS_RESOLVE_TIMEOUT_MS`） |
| `DeferredStopper` / `AudioRouteController` / `TxFrameState` | `AudioPlayer.kt`、`service/ReverseLink.kt`、`service/ForwardLink.kt` | `AudioRouteController` 进程级共享、活跃 owner 引用计数：以 `LinkedHashMap<owner, 期望模式(VOICE/MEDIA)>` 记录每个 owner 的期望模式，首个活跃 owner（语音或媒体）捕获应用外原始 `AudioManager.mode`/speakerphone 基线，后续 owner 复用基线；每次激活（`acquireVoice`/`acquireMedia`/`fallbackToMedia`）按当前活跃 owner 中最新的期望模式应用路由（语音→`IN_COMMUNICATION`/听筒，媒体→`NORMAL`/扬声器），仅最后一个 owner 释放时且当前路由仍等于控制器最后设置值才恢复；`AudioPlayer` 不再各自保存/恢复全局路由快照，旧 play 协程延后 `stop()`（`DeferredStopper`）只释放自身 owner，不破坏新会话的 `VOICE_COMMUNICATION`/听筒/AEC 路由，也不会让系统残留 `IN_COMMUNICATION`；发送帧状态（序号只在真实发出后 +1，时间戳无条件推进） |
| `ReverseLink` `sessionLock` / `applyRemoteSsrc` / `resetSession` | `service/ReverseLink.kt` | `sessionLock`（锁序 `sessionLock → linkLock`）把 `startSession` 代次递增与 `stop(expectedGeneration)` 的“代次校验 + 取消 playJob + 清缓冲 + 状态更新”放进同一临界区；`stopAndJoinForGeneration` 在等待旧播放退出后按代次丢弃后续 `clearBuffered`/`flush`/状态；`applyRemoteSsrc`/`resetSession` 捕获进入时代次，代次变化则丢弃后续动作；`DeferredStopper` 延后停止 AudioTrack 并在停机排空，仅当旧播放协程卡在 `AudioTrack.write` 时启用 |
| `connectOpusFlags` / `buildConnectPayloadFor` | `service/ControlLoop.kt` | 从 `EncoderCfg` 生成 CONNECT 保留位/Opus 标志与负载，校验与 Rust 一致 |
| `HomeNoticeState` / `HomeBanner` / `shouldRunBannerTimeout` / `shouldClearTargetIdentity` | `MainScreen.kt` | 服务错误保存结构化 `errorRes/errorArgs`，Compose 组合期 `stringResource` 实时取词（语言热切换自动重译）；提示条 3 s 定时快照、显式重试清抑制、本地消息复位错误，计时仅在首页可见（`homeActive=true`；高级设置覆盖层打开期间暂停 3 s 计时、错误保留，关闭后重新计时，切后台仍照常计时；本地消息仍为预解析字符串）；端口失焦回写归一值；目标身份仅在失焦归一化/启动提交后归一化 `ip:port` 真正变化时清空（比较前对 `oldIp`/`newIp` `trim()`）；提示条位于目标卡片与接收端胶囊之间，与刷新按钮/设备胶囊共用 `CapsuleHeight`(40dp) / `CapsuleShape`(50%) / `CapsuleHorizontalPadding`(24dp，设备胶囊另补 8dp 抵消 FilterChip 内置 16dp)；高级设置错误容器卡片独立展示 `status.errorRes`（即使 `isRunning=false`） |
| 首页自动扫描 / 接收端胶囊 | `MainScreen.kt`、`DiscoveryManager.kt` | 打开/回前台自动 `discoverServers()`，停留首页约 4 s 重扫；`homeActive=false`（高级设置覆盖）、服务运行中或 Activity 非 RESUMED 时停止（`shouldAutoScan`）；扫描经 `Mutex` 串行化（新扫描等待旧扫描含取消清理释放锁后立即执行，不因 `isScanning` 残留跳过）；结果按 deviceId 去重并稳定排序列在目标卡片下方，设备胶囊在上、刷新胶囊固定在其下方（无设备时仅刷新胶囊），胶囊点击写入目标 IP/端口/deviceId/命中网络句柄（`Prefs.targetNetworkHandle`），手动编辑 IP/端口仅在失焦归一化或启动提交且归一化目标真正变化时清空 deviceId 与网络句柄（输入/删除空白不清空）；每次扫描完成后对账同 IP:port 设备的 deviceId/网络句柄变化并更新（设备离线保持原值；同地址多条记录优先匹配当前 deviceId，其次非零且唯一的命中网络句柄，无法唯一匹配不更新）；胶囊选中态校验 deviceId；发现告警 60 s 限频（单调钟）；启停为 `SettingSwitchRow` 拨动开关（标题「启动服务」）；协程取消向上透传 |
| `AppLocale` 缓存 / `SettingSwitchRow` / `Prefs` | `AppLocale.kt`、`UiCommon.kt`、`Prefs.kt` | 本地化 Context 按 (基准 Context, tag, 基准 locale) 缓存；开关整行切换；配置读写统一钳制与档位吸附；全部滑块拖动只更新预览，`onValueChangeFinished` 松手时才提交一次（语言滑块额外经 `languageTagToCommit` 去重） |
| `CaptureStatus.afterSessionStopped` / `afterPlaybackExit` / `reverseUnavailable` | `service/CaptureStatus.kt` | 会话结束清运行时字段；反向异常退出置 `reverseUnavailable`/`reverseAudio=false`，不写全局 `errorRes`；2 s 冷却后受控重建；高级设置反向区在 `isRunning && reverseUnavailable` 时显示 `reverse_unavailable` 错误色状态行 |
| `opus_jni.c` 校验 | `cpp/opus_jni.c`、`cpp/opus_jni_decoder.c` | ctl 返回值逐个检查（DRED OFF 时容忍 `OPUS_UNIMPLEMENTED`）；`normalize_fec_config`；null 参数检查；解码器帧长不符返回 -1（原 0），调用方按 PLC 处理 |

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

两端都只跟随系统语言，并提供应用内切换；日志前缀与诊断细节保持中文；用户可见错误提示按当前语言生成（写入日志时随 UI 语言）。

- **Windows**：`windows/lang/*.lang`（UTF-8、`key = value`、`{name}` 占位符）由
  `build.rs` 扫描后在编译期 `include_str!` 进 exe，保持单文件分发。运行时按
  `HKCU\Software\UDP2CAL\language`（空串 = 跟随系统；加载经 `i18n::normalize_code` 归一为规范语言码，未知/空白归一为空串跟随系统）选择；托盘「语言」子菜单可即时切换。
  新增语言 = 放入一个 `.lang` 文件并重新编译，无需改 Rust 代码。提示浮层模板与组合错误片段
  （`error.firewall_*`、`error.netsh_exit_*`、`engine.listen_kind.*`）均走语言表；`io::ErrorKind`
  等库的英文 `Display` 不直接展示（`net.rs::listen_error_kind` 映射）。系统/netsh 原文仍作为占位符值
  原样展示；错误按发生时刻语言生成，切换语言时模板可重译、已格式化的 Raw/占位符值不重译。
- **Android**：`res/values/`（英文默认）+ `res/values-<tag>/strings.xml`。
  `AppLocale` 通过 `attachBaseContext` 覆盖 locale（本地化 Context 按基准 Context/语言/locale 缓存），Service 侧用 `AppLocale.s()` 取词；
  高级设置「语言」卡片（滑块松手 `onValueChangeFinished` 只提交一次）写入 `SharedPreferences.language`，随后通过
  `AppLocale.forLanguage()` + `CompositionLocalProvider(LocalContext/LocalConfiguration/LocalResources)` 在 Compose 树内即时切换，
  不再 `recreate()` Activity（主页状态与高级设置覆盖层都保持原位）；服务状态错误以 `(errorRes, errorArgs)` 结构化保存并在组合期
  `stringResource` 实时取词，切换语言后已显示与后续提示均按新语言显示。新增语言 = 增加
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
