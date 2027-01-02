# 构建与产物

> 相关文档：[架构说明](ARCHITECTURE.md) · [文档索引](README.md)

---

## 一、环境要求

### Windows 端

| 项目 | 要求 |
|------|------|
| Rust | 1.96+（要求/推荐；`windows/Cargo.toml` 未声明 `rust-version`，构建脚本也不强制校验版本，仅按已安装工具链检查构建能力） |
| 编译器 | Visual Studio Build Tools 2022（需勾选「使用 C++ 的桌面开发」） |
| CMake | 3.22+（`windows_build` 构建前预检版本；`doctor` 共用同一检查） |

### Android 端

| 项目 | 要求 |
|------|------|
| JDK | 17~27（推荐 21） |
| Android SDK | API 37.2（compileSdk 37.2，Build-Tools 37.0.0） |
| NDK | 27.0.12077973 |
| Rust 工具链 | `cargo` 在 `PATH`（`build.bat` 的预检只认 `PATH`；`CARGO` 仅对直接调用 gradlew 生效），且已装交叉 target：`rustup target add aarch64-linux-android`；非 rustup 安装时脚本只警告宿主构建，交叉 target 仍须可用 |

> 构建脚本会自动检查 JDK / SDK、校验 gradle wrapper 文件是否存在，并修正 `local.properties`；产物复制到项目根目录。

---

## 二、系统要求（运行）

| 平台 | 最低版本 | 架构 | 说明 |
|------|---------|------|------|
| **Android** | **Android 10 (API 29)+** | arm64-v8a (64-bit) / armeabi-v7a (32-bit) | minSdk=29, targetSdk=37, 需要 `RECORD_AUDIO` 权限。Jetpack Compose UI |
| **Windows** | **Windows 10+** | x86_64 (64-bit) / i686 (32-bit) | 依赖 WASAPI 音频引擎 + VB-Cable 虚拟声卡；系统托盘和防火墙规则仅 Windows 可用 |

---

## 三、统一构建入口

常规构建入口是项目根目录的 `build.bat`；下列手工命令用于单步排障。不带参数运行可进入交互式菜单：`[1]` Windows（单次 4 选 1：`x86_64/i686 × Release/Debug`，交互模式不再询问 UPX，压缩请用命令行 `--upx`）、`[2]` Android（单次 4 选 1）、`[3]` ADB 调试、`[4]` 环境体检、`[5]` 一键发布、`[0]` 退出。

> 其余通用选项（`--proxy` / `--mirror` / `--java-home` / `--sdk-dir` / `--no-install-deps` / `-v`）见 `build.bat --help`（或 `python scripts/build.py --help`）。

### Windows 接收端

```bat
build.bat win --release          :: x86_64 Release（默认）
build.bat win --x86 --release    :: i686 Release
build.bat win --debug            :: x86_64 Debug
build.bat win --x64 --release --upx
```

> 若使用 CMake ≥ 4.0，脚本已自动设置 `CMAKE_POLICY_VERSION_MINIMUM=3.5`。
>
> 依赖锁定：`windows/Cargo.lock` 存在时默认向 cargo 传 `--locked`；加 `--no-locked` 可关闭（锁文件缺失时不传）。
> 链接器：Windows 构建默认使用 Rust 工具链内置的 `rust-lld`（`<sysroot>/lib/rustlib/<host>/bin/rust-lld.exe`，LLD 的 PE/COFF 驱动），脚本通过 `CARGO_TARGET_<TRIPLE>_LINKER` 注入（不改写 `RUSTFLAGS`）；实测 Release 构建中应用 crate 重编+链接由约 52 s 降到约 41 s（最终链接约 0.1 s）。加 `--no-lld` 可回退到 MSVC `link.exe`；工具链未随附 `rust-lld.exe` 时自动回退。
> 脚本显式清除外部 `CARGO_TARGET_DIR`，始终按 `windows/target/<triple>/<profile>` 定位产物。
> Gradle 的两个 cargo 任务显式设置 `CARGO_TARGET_DIR=<repo>/protocol/target`，忽略用户全局 `CARGO_TARGET_DIR`，保证产物落在任务声明输出路径。
> `--proxy` 默认 `direct`（不继承系统/环境代理，避免环境污染）；`--proxy host:port` / `--proxy auto` 支持直连策略，传入的 host/port 会校验合法性（拒绝带认证信息的 URL）。`doctor` 也支持 `--proxy`（默认 direct）与 `--mirror`（默认 auto）。
> `--java-home` / `--sdk-dir` 支持相对路径（脚本解析为绝对路径后使用）；`local.properties` 中的相对 `sdk.dir` 会被改写为绝对路径，空/纯空白 `sdk.dir` 视为缺失并补写，重复的 `sdk.dir` 键会合并为一条（修改前备份，非 UTF-8 字节保留）。
> `find_apk` 只查看 `android/app/build/outputs/apk/<debug|release>/` 下的直接文件，并优先精确的 `app-<type>.apk`，不会误选 `androidTest` 子目录产物。
> `build.bat` 退出时恢复原控制台代码页，`build.bat --version` 显示 `1.5.6`（与 `scripts/udp2cal/__init__.py`、Cargo/Android 版本一致）。
> 并发构建对共享缓存/配置文件使用跨进程文件锁 + 唯一临时文件 `os.replace` 原子写。
> Gradle 缓存自愈：Android 构建前扫描 `~/.gradle/caches/*/transforms/`，跳过 `.` 隐藏目录（如 Gradle 9.x 自身的 `.internal` 锁目录）且只处理 32 位十六进制 hash 名或含 `metadata.bin`/`results.bin`/`transformed` 特征的条目，删除缺失或空 `metadata.bin` 的损坏条目并重启 Gradle daemon；若构建仍报 `Could not read workspace metadata from .../metadata.bin`，会按报错路径清理对应条目、停 daemon 后重试一次。
> `windows/build.rs` 声明监视 `build.rs`、`icon.png` 与 `lang` 目录；`windows/icon.png` 缺失、解码失败、ICO 保存失败或 `winres::compile` 失败均使构建失败。
>
> 若系统中安装了 `upx.exe`，可加 `--upx` 压缩 EXE；压缩后的产物后缀为 `.upx.exe`（如 `udp2cal_x64.upx.exe`）。

### Android 客户端

```bat
build.bat android --abi arm64-v8a --release
build.bat android --abi armeabi-v7a --release
```

构建目标固定为 `android/`（Android 10+）。

### 一键全平台发布

```bat
build.bat all
```

依次构建 4 个 Release 产物（EXE 不压缩）：`udp2cal_x64.exe`、`udp2cal_x86.exe`、
`udp2cal_arm64-v8a_Release.apk`、`udp2cal_armeabi-v7a_Release.apk`；任一目标失败即停止并返回其非零退出码，
全部成功时输出产物清单。支持通用选项（`--proxy` / `--mirror` / `--java-home` / `--sdk-dir` /
`--no-install-deps` / `-v`）。交互菜单 `[5]` 与 `build.bat all` 等价。

### Opus 源码共用（Windows / Android 同源）

两端均从仓库根目录的 `opus-src/`（Opus 1.6.1）构建 libopus，不再使用 `audiopus_sys` crate 内置的 Opus 1.3.1。
该源码树**不入库**（`.gitignore` 已排除），由构建脚本按需准备：

- 首次 `build.bat win` / `build.bat android` 从
  `https://downloads.xiph.org/releases/opus/opus-1.6.1.tar.gz` 下载，校验 SHA256
  `6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1` 后解包到仓库根，
  并自动应用下述本地补丁。
- 安装包缓存在 `scripts/.cache/opus/`，后续构建直接复用；缓存校验失败会重新下载。缓存目录创建失败（只读检出/父路径是文件/权限等 `OSError`）会记录错误并返回失败，不抛异常堆栈。
- 可单独执行 `build.bat opus` 预先准备；`build.bat doctor` 检查状态，`doctor --fix` 自动补齐。
- 离线环境可手动把 tarball 放到 `scripts/.cache/opus/`（文件名不变），或自行解包为 `opus-src/`；
  下次构建会校验并补丁。**代理策略**：`--proxy` 默认 `direct`（`opus` 默认不再继承系统/环境代理）；需要代理时显式 `--proxy auto` / `--proxy host:port`；`doctor --fix` 额外接受 `--proxy`（默认 direct，作用于 opus/sdkmanager/rustup）与 `--mirror`。
- 升级 Opus 时同步修改 `scripts/udp2cal/opus.py` 中的版本、URL、SHA256 与补丁锚点。

- **Android**：`android/app/src/main/cpp/CMakeLists.txt` 通过 `add_subdirectory(../../../../../opus-src)` 直接构建；只启用 Deep PLC，OSCE / DRED / QEXT 保持关闭。
- **Windows**：`windows/Cargo.toml` 以路径依赖直接引用 `vendor/audiopus`，其再以路径依赖引用 `vendor/audiopus_sys`（两副本由本仓库自行维护——上游 audiopus / audiopus_sys 长期停更，不再经 crates.io 解析；**`vendor/` 必须入库**）。`audiopus_sys` 的 build.rs 解析 Opus 源码的优先级：
  1. `OPUS_SOURCE_DIR` 环境变量（显式覆盖）
  2. `<repo>/opus-src`（默认，自动解析，日常构建无需任何设置）
- Windows 端 CMake 构建配置**强制 Release**：dev profile 下 CMake 默认 Debug（/MDd 调试 CRT），Opus 1.6.x 会引入 `__imp__CrtDbgReportW` 等调试 CRT 符号，与 rustc 链接的 /MD 发行版 CRT 不兼容，导致 `LNK2001/LNK1120` 链接失败。
- `audiopus_sys` 只保留静态 CMake 构建路径（`pkg-config` / 动态库 / 外部预编译库 / bindgen 生成绑定分支已剪除），构建依赖仅 `cmake`；并显式关闭 `OPUS_BUILD_TESTING` / `OPUS_BUILD_PROGRAMS` / `OPUS_BUILD_SHARED_LIBRARY`，仅构建静态 `opus.lib`。
- `audiopus_sys` 预生成绑定基于 Opus 1.3.1 头文件，已按 1.6.1 头文件补齐本项目用到的声明（DRED/DNN/OSCE/QEXT/IGNORE_EXTENSIONS 请求码、`opus_packet_has_lbrr`）；其余 1.6 新增 API（Opus HD、24-bit 编解码、DRED 解码函数等）未暴露，且本项目不使用。
- **本地补丁（升级或手工替换 `opus-src/` 时需确认仍在，构建脚本会自动应用）**：`opus-src/dnn/arm/arm_dnn_map.c` 中
  `DNN_COMPUTE_LINEAR_IMPL[]` 的定义条件改成 `(OPUS_ARM_MAY_HAVE_DOTPROD || OPUS_ARM_MAY_HAVE_NEON)`，
  与 `dnn/nnet.h` 的 RTCD 宏选用条件对齐。上游只在 `OPUS_ARM_MAY_HAVE_DOTPROD` 下定义该表，
  而 armeabi-v7a 只有 NEON、没有 DOTPROD，会让 32 位 Android 链接报
  `undefined symbol: DNN_COMPUTE_LINEAR_IMPL`。文件内有「本地补丁」注释标记；
  补丁文本在 `scripts/udp2cal/opus.py`，找不到锚点时会报错并提示更新。

### 协议层共用（Android 用同一份 Rust 实现）

Android 不再手写协议副本，而是把 `protocol/` 编成 `libudp2cal_protocol.so` 被 Kotlin 通过 JNI 调用
（设计见 [ARCHITECTURE.md](ARCHITECTURE.md)「协议单一实现」）。Gradle 已全部接好，无需额外命令：

| 任务 | 作用 |
|------|------|
| `cargoBuildAndroidProtocol` | 用 NDK 的 `clang.exe` 交叉编译 `protocol/ --features jni --target aarch64-linux-android`；已声明 `inputs`/`outputs`（含 NDK 版本、target ABI），增量可 UP-TO-DATE |
| `syncRustJniLibs` | 把 `.so` 同步到 `android/app/build/rustJniLibs/<abi>/`，`preBuild` 依赖它 |
| `cargoBuildHostProtocol` | 编宿主 `udp2cal_protocol.dll`（同样声明 `inputs`/`outputs`），供 `testDebugUnitTest` 直接跑同一套 JNI 符号 |

手工验证（可选）：

```bat
rustup target add aarch64-linux-android      :: -PtargetAbi=armeabi-v7a 时再加 armv7-linux-androideabi
cd protocol && cargo build --release --features jni
cargo test --offline
```

> cargo 默认联网（首次构建需下载 `jni-sys`）；缓存已暖的机器可加 `-PcargoOffline=true` 完全离线：
> `cd android && gradlew.bat :app:assembleRelease -PcargoOffline=true`。

> 交叉编译不用 NDK 的 `aarch64-linux-android29-clang` 包装脚本（在 Windows 上是 `.sh`/`.cmd`，Rust
> 启动不了），而是直接用 `clang.exe` + `--target` + `--sysroot`。注意 sysroot 在
> `ndk/<ver>/toolchains/llvm/prebuilt/windows-x86_64/sysroot`，**`ndk/<ver>/sysroot` 不存在**。

### Opus ML 特性（仅 Deep PLC）

两端均以 `OPUS_DEEP_PLC=ON`、`OPUS_DRED=OFF` 构建（OSCE / QEXT 保持关闭）。Deep PLC 产物体积约增 1 MB：

| 特性 | 生效位置 | 运行时条件 | 说明 |
|------|---------|-----------|------|
| 经典 PLC | 解码端 | PCM 环见底 | 缺口在 `ring_ms <= PLC_LEAD_MS`（下一次提交只剩 20 ms 余量）时补一帧 480 采样。缺口后已有真包（终点已知）时最多补 30 帧（300 ms）；尾部洞终点未知时先 hold，用 PLC 填 12 帧且不推进播放头，迟到包可无损接回，超时后转静音但仍留在 PLAYING。PLC→静音接缝做 10 ms 线性淡出。**没有**丢包计时器、没有兜底定时器 —— 触发点由声卡消费节奏决定（协议 7.5/7.8） |
| 抖动缓冲 | `protocol/rtp/jitter.rs` | 自动 | 固定 64 槽、按扩展时间戳索引；序号只用于重复检测。v3 **不再**动态扩缩重排窗口 |
| **Wi-Fi 省电锁（Android）** | CaptureService | 采集期间 | 采集期间持有 `WIFI_MODE_FULL_LOW_LATENCY` WifiLock，阻止网卡进入省电聚合（周期性 100~500ms 延迟簇的根源），停止采集释放 |
| Deep PLC | 解码端 | 解码复杂度 ≥ 5 | 两端在解码器创建时设置（Windows `OpusDecoder::new()`、Android `opus_jni_decoder.c`）；v3 固定单解码器 48 kHz 单声道 |
| DRED | 不启用 | — | 接收端没有 DRED 解析/恢复路径；发送端单方面开启只会白占码率。编码器显式 `OPUS_SET_DRED_DURATION(0)`，构建也关闭 `OPUS_DRED` |

DRED 数据即使存在也只会被旧解码端忽略；本项目不使用它，因此不宣称“深度冗余恢复”。

`audiopus` 副本（`vendor/audiopus`，本仓库自行维护）保留了 `Decoder::set_complexity`（1.5 新增的解码器复杂度接口）、`Encoder::set_dred_duration` 扩展与 `packet::has_lbrr`（Opus 1.6 的 LBRR 判定安全封装，Windows 解码器用它替代手写 `extern "C"`）；DRED 当前固定传 0，仅作兼容保留。

### 环境体检 / ADB 调试

```bat
build.bat doctor --fix      :: 检查并自动修复可修复项
build.bat doctor --fix --proxy direct --mirror auto --java-home <jdk目录> --sdk-dir <SDK目录>
build.bat adb --build       :: 编译 Debug APK
build.bat adb --install     :: 安装到设备
build.bat adb --monitor     :: Logcat 监控
build.bat adb --all         :: 编译 + 安装 + 清缓冲 + 监控 + 打开 Windows 日志
build.bat adb --serial S    :: 指定目标设备序列号（默认取环境变量 ANDROID_SERIAL）
```

> ADB 细节：设备检测保留 `unauthorized`/`offline` 状态并提示；多设备时用 `--serial <serial>` 或环境变量 `ANDROID_SERIAL=<serial>` 指定目标设备，所有 `adb` 命令自动追加 `-s <serial>`。`adb` 定位与构建脚本一致，优先使用 `android/local.properties` 的 `sdk.dir`（无效时回退环境变量/搜索路径）。`--install` 会读取 APK 内 `lib/<abi>/` 校验是否与 `--abi` 一致（不匹配报错并提示先 `--build`，无原生库/非 zip 仅告警）。`--monitor` 过滤包含应用各 Kotlin/JNI Log tag 以及 `AndroidRuntime:E`/`ActivityManager:W`/`libc:F`/`*:E` 崩溃错误兜底。

> `doctor` 的 `--proxy` 默认 `direct`（作用于 opus/sdkmanager/rustup），`--mirror` 默认 `auto`（与构建参数一致；doctor 本身不执行 Gradle/Cargo 构建）；`--java-home` / `--sdk-dir` 支持相对路径并解析为绝对路径。Rust 版本声明为 1.96+ 但脚本仅检查工具链可用，不强制版本号。空/纯空白 `sdk.dir` 视为缺失（`read_sdk_dir` 归一为 `None`），`doctor` 检查项目时用 `is_valid_sdk` 判定有效性；`doctor --fix` 检查 `ensure_local_properties()` 返回值，修复失败计入未解决问题并返回非 0。

---

## 四、编译产物

| 文件 | 大小 | 说明 |
| --- | --- | --- |
| `udp2cal_{x64,x86}.exe` | ~8.7 MB | Windows 接收端（架构后缀，UPX 压缩后为 `.upx.exe`）|
| `udp2cal_{x64,x86}-debug.exe` | ~22 MB | Windows 调试版 |
| `udp2cal_arm64-v8a_Release.apk` | ~4.6 MB | Android 客户端 (64位，已签名；签名来源见下) |
| `udp2cal_armeabi-v7a_Release.apk` | ~4.6 MB | Android 客户端 (32位，已签名；签名来源见下) |

### 发布签名

当前工作树与 **git 历史均不含任何密钥库**（旧调试密钥库曾存在于历史，2027-01-03 已重写历史并强推 `origin`，见 [BUGFIX.md](BUGFIX.md) 模块 8 M8-1；旧的 fork、GitHub PR 只读引用与本地旧克隆仍可能保留旧对象），签名信息由 `android/local.properties` 或环境变量提供：

```properties
# android/local.properties（不入库）
# 相对 android/ 目录
RELEASE_STORE_FILE=udp2cal-release.jks
RELEASE_STORE_PASSWORD=******
RELEASE_KEY_ALIAS=udp2cal
RELEASE_KEY_PASSWORD=******
```

对应环境变量为 `UDP2CAL_STORE_FILE / UDP2CAL_STORE_PASSWORD / UDP2CAL_KEY_ALIAS / UDP2CAL_KEY_PASSWORD`。

- **已配置** → Release 使用该密钥签名，可覆盖升级旧版本（需与旧 APK 同一密钥）。
- **配置错误不静默回落**：`RELEASE_STORE_FILE` / `UDP2CAL_STORE_FILE` 已非空但文件不存在（相对 `android/` 解析），或缺少口令/别名/Key 口令（空值视为未配置，不会遮蔽环境变量）时，Gradle 配置阶段直接失败并列出缺失字段/解析后的路径。
- **完全未配置**（所有签名键为空/缺失）→ Release **照常构建**，回落到本机调试密钥 `~/.android/debug.keystore`（每台机器不同、不入库），构建日志打印警告。产物仅供自测/内部试用：只有同一台机器签出的新版能覆盖升级，且换正式密钥后需卸载旧版。
- 想把这枚调试密钥当作发布密钥长期用（未上架时的常见做法）：不要直接指向 `~/.android/debug.keystore`（被 Studio 重建时签名会变），而是复制一份并改口令——私钥不变，签名不变，已装机可覆盖升级：

```bat
keytool -importkeystore -srckeystore "%USERPROFILE%\.android\debug.keystore" -srcstorepass android ^
  -srcalias androiddebugkey -destalias udp2cal ^
  -destkeystore C:\keys\udp2cal-release.jks -deststoretype PKCS12 -deststorepass 新口令
```

  然后把上面四项指向副本（`RELEASE_KEY_ALIAS=udp2cal`，两个口令都用新口令）。用 `apksigner verify --print-certs` 核对 SHA-256 不变。
- 若设备上已装过用其他密钥签名的旧版，安装会报 `INSTALL_FAILED_UPDATE_INCOMPATIBLE`。安装脚本不会自动卸载，以免清除 `device_id`、连接目标和用户设置；确需切换签名时，请先确认可丢失这些应用私有数据，再在设备设置中手动卸载旧版后安装。
- 若遇到 `INSTALL_FAILED_VERSION_DOWNGRADE`，安装脚本会先用 `adb install -r -d` 尝试保留数据降级；若设备拒绝，脚本停止，不会自动卸载。

---

## 五、发布产物清单

```
udp2cal_x64.exe               # Windows 接收端 64-bit
udp2cal_x64.upx.exe           # UPX 压缩版（用 --upx 构建时替代未压缩文件，二者不并存）
udp2cal_x86.exe               # Windows 接收端 32-bit
udp2cal_x86.upx.exe           # UPX 压缩版（用 --upx 构建时替代未压缩文件，二者不并存）
udp2cal_arm64-v8a_Release.apk      # Android 发送端 64-bit（已签名，ProGuard 缩减）
udp2cal_armeabi-v7a_Release.apk    # Android 发送端 32-bit（已签名，ProGuard 缩减）
icon.png                      # 图标源文件（根目录副本内嵌窗口/托盘，windows/icon.png 作 EXE 资源；分发时可选附带）
```

> `icon.png` 必须保留在项目根目录：`windows/build.rs` 读 **`windows/icon.png`** 生成 256×256 ICO 嵌入 PE 资源，`windows/src/tray.rs` 通过 `include_bytes!("../../icon.png")` 编译期嵌入窗口/托盘图标（两个副本需同时替换）。移动根目录副本会导致 Windows 端构建失败。

---

## 六、构建脚本结构

```
build.bat               # 统一构建入口（Windows / Android / 一键发布 / ADB / 体检）
scripts/
├─ build.py             # 主流程编排
└─ udp2cal/             # 环境探测、依赖补装、Gradle/Cargo 封装
```

> Python 3.8+ 运行 `scripts/build.py`；`build.bat` 仅负责定位 Python 解释器并转发参数。解释器不在 `PATH` 时可用环境变量 `UDP2CAL_PYTHON=<python.exe 绝对路径>` 指定。`build.bat` 不再设置 `UDP2CAL_ROOT`，脚本内部以自身路径定位仓库根。

---

## 七、常见构建问题

| 现象 | 原因 | 处理 |
|------|------|------|
| CMake 报 `Compatibility with CMake < 3.5 has been removed` | CMake ≥ 4.0 的兼容性策略变更 | 脚本已自动设置 `CMAKE_POLICY_VERSION_MINIMUM=3.5`；手动构建时需自行设置 |
| `icon.png` 缺失导致构建失败 | 图标被移动或重命名 | 恢复 `windows/icon.png`（EXE 资源图标）与项目根 `icon.png`（窗口/托盘，缺失即编译失败） |
| Android 构建找不到 SDK / NDK | `local.properties` 路径错误 | 执行 `build.bat doctor --fix` 自动修正（`--fix` 写入 `local.properties` 失败会计入未解决问题并返回非 0，按提示手动处理） |
| Gradle wrapper 版本不匹配 | 本地 gradle 缓存异常 | 脚本只校验 wrapper 文件是否存在；缺失时直接报错，需在 `android/` 下执行 `gradle wrapper --gradle-version 9.9.4`；版本异常时删除 `~/.gradle/caches` 后重试。`gradle-wrapper.properties` 已配置 `distributionSha256Sum`（官方 9.9.4-bin 校验值，镜像分发同样校验），下载被篡改/截断时 wrapper 会拒绝使用 |
| `Could not read workspace metadata from .../transforms/<hash>/metadata.bin` | Gradle transform 缓存条目损坏（缺 `metadata.bin`，daemon 残留旧索引） | 脚本会自动清理损坏条目、停止 daemon 并重试一次，无需手工清缓存；若手动复现，删除该 `transforms/<hash>` 目录后执行 `gradlew --stop` 再构建 |
| `lintVitalAnalyzeRelease` 报 `IncompatibleClassChangeError: KaCallableMemberCall` | 旧版 AGP 8.7 的 lint 与 Kotlin 2.0 分析 API 不兼容（Google issue 374783344），崩溃点为 `NullSafeMutableLiveData` 检查 | 已升级 AGP 9.5.3（内置 Kotlin 2.5.0）并移除禁用项，该检查已恢复；若回退 AGP 至 8.7 需重新禁用 |
| `--proxy` 构建报 `'127.0.0.1' 不是内部或外部命令` | `-Dhttp.nonProxyHosts` 中的 `\|` 被 cmd 当作管道符 | 已修复（`scripts/udp2cal/proxy.py` 为该参数加引号）；旧脚本可改用 `--proxy direct` 绕过 |
| `A problem occurred starting process 'command 'cargo''` | Gradle 继承了 Git Bash 的 POSIX `PATH`，Java 解析不了；或 `PATH` 里根本没有 cargo | 用 cmd 构建（`build.bat android`）并把 `cargo` 放进 `PATH`；`CARGO=<绝对路径>` 与 `~/.cargo/bin/cargo.exe` 回退只在直接调用 gradlew 时生效（Gradle 的 `cargoExe()`） |
| `ld.lld: error: cannot open crtbegin_so.o` / `unable to find library -lc` | `RUSTFLAGS` 里的 `--sysroot` 指到了 `ndk/<ver>/sysroot`（不存在） | 改为 `ndk/<ver>/toolchains/llvm/prebuilt/windows-x86_64/sysroot`；`build.gradle.kts` 已修正 |
| Android 单元测试报 `UnsatisfiedLinkError: no udp2cal_protocol in java.library.path` | 宿主 `.dll` 未编或路径未传入 | `./gradlew :app:cargoBuildHostProtocol` 后重跑；测试任务已自动 `dependsOn` 并设 `java.library.path` |
| Release 包运行时报 `UnsatisfiedLinkError: native method not found` | R8 把 `ProtocolNative` 类/方法改名了（JNI 符号名含类名与方法名） | `android/app/proguard-rules.pro` 里保留 `-keep class com.udp2cal.app.native.ProtocolNative { *; }`，勿删 |
