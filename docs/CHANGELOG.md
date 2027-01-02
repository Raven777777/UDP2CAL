# 版本历史

> 按版本倒序排列。单个 Bug 的根因分析与修复细节见 [BUGFIX.md](BUGFIX.md)。
> 各版本条目记录发布当时的代码树；后续模块拆分可能移动了路径（如 `protocol/rtp.rs` 已拆分），当前映射见 [ARCHITECTURE.md](ARCHITECTURE.md)。

---

### 2027-01-03 · 从 git 历史移除旧调试签名密钥库

- 按维护者要求用 `git filter-branch --index-filter` 重写全部 refs 与 tag，从 `android/lanmic-debug.keystore` 与更早的 `android_old/lanmic-debug.keystore`（同一 blob）两条历史路径移除旧调试密钥库，并 `git reflog expire` + `git gc --prune=now` 清理对象；本地对象库已无该 blob。
- 重写后本地 `main` HEAD 为 `3b24966`；重写前哈希（`5fd7579`/`405e46a`/`2a2a991`、旧 tag 哈希）不再存在于本仓库。未提交的工作区改动完整保留。
- 验证：`git log --all -- android/lanmic-debug.keystore android_old/lanmic-debug.keystore` 为空、`git rev-list --all --objects` 无 keystore 路径、旧 blob `69dc810` 已不可读；重写后重跑 Android 单测 280 项通过、Python `scripts/tests` 208 项通过。
- 已强推 `origin`：`main`、`AOA`、tag v1.0.8–v1.5.6 全部强制更新为改写后提交（`git ls-remote origin` 与本地一致）；本地备份目录 `../UDP2CAL-git-backup-20270103/` 已删除。
- 远端残留：GitHub 上已关闭并合并的 PR #3 只读引用 `refs/pull/3/head` 仍可追溯到旧 keystore blob（GitHub API 仍可取到），仓库有 3 个 fork 也保留旧历史；彻底清除需联系 GitHub Support 清除缓存/GC，fork 需其所有者处理。旧包用户公告待维护者决定。

---

### 2027-01-02 · 构建脚本、签名配置与 Android 工具链审计（模块 8）

- 模块 8（Gradle 缓存自愈/签名校验/ADB 工具链，细节见 [BUGFIX.md](BUGFIX.md)）：
  - Gradle transform 缓存自愈跳过 `.` 隐藏目录（`.internal` 不再被误删导致每次构建停 daemon/破坏自身锁），仅处理 hash 名或含条目特征文件的目录。
  - 发布签名：`signingValue` 对属性/环境变量各自 trim 并忽略空串（空模板键不再遮蔽环境变量）；配置了密钥库路径但文件不存在或缺口令/别名/Key 口令时在 Gradle 配置阶段直接报错，不再静默回落 debug 签名；完全未配置时保持原有回落 + 告警。
  - ADB：保留 unauthorized/offline 设备并提示；支持 `--serial` 与 `ANDROID_SERIAL`（所有 adb 命令带 `-s`），多设备未指定时列出设备并提示；`adb` 定位优先读 `local.properties` 的 `sdk.dir`；`--install` 用 `zipfile` 校验 APK 内 ABI 与 `--abi` 一致，不匹配报错要求先 `--build`；`--monitor` 补全应用实际 TAG 与 `AndroidRuntime:E`/`libc:F`/`*:E` 等崩溃兜底。
  - Gradle：两个 cargo Exec 任务显式隔离 `CARGO_TARGET_DIR=protocol/target`；wrapper 增加官方 SHA-256 `distributionSha256Sum`（镜像 URL 保持不变）。
  - 模块 7 收尾：`shouldClearTargetIdentity` 对 `oldIp`/`newIp` `trim()`；文档修正“高级设置覆盖层打开期间暂停计时（切后台仍照常计时）”，补记本地预解析提示与 `notifFlowStarted` 残留。
- 未处理/需决策：M8-1 旧调试密钥库当时仍在 git 历史（已于 2027-01-03 重写本地历史移除，远端强推待确认，见上）；L8-7 启动图标密度/自适应图标留待后续；L8-8 `:app:lintRelease` 仍有 3 个 Compose lint error，`abortOnError` 保持 `false`。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（280 个单测全部通过，0 失败，本轮新增 1）；`.\gradlew.bat :app:compileDebugKotlin --console=plain` 通过；`.\gradlew.bat --version` 通过；Python `scripts/tests` 208 项全部通过（本轮新增 19）；`.\gradlew.bat :app:lintRelease --console=plain` 完成（3 errors / 27 warnings / 7 hints）。

---

### 2027-01-02 · Android 界面提示、权限与目标输入审计（android）

- 模块 7（提示条语言热切换/覆盖层错误可见性/反向不可用提示/权限流程/目标身份清理，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 服务状态错误改为结构化 `(errorRes, errorArgs)` 存于 `HomeNoticeState`/`HomeBanner`，Compose 渲染期按当前语言 `stringResource` 实时取词，语言热切换后已显示/新到错误自动重译。
  - 提示条 3 s 自动消失计时仅在首页可见（`homeActive=true`）时推进，高级设置覆盖层打开期间错误保留、关闭后重新计时；高级设置新增「最近错误」卡片，即使 `isRunning=false` 也展示 `status.errorRes`（三语 `settings_last_error`）。
  - 高级设置反向区在 `isRunning && (reverseAudio || reverseUnavailable)` 时显示：不可用显示「反向音频暂不可用，正在自动重建」（三语 `reverse_unavailable`），恢复后自动清除。
  - `MainActivity` 增加进程级 `notifFlowStarted`/`batteryPromptRequested` 与「去设置」返回标记 `awaitingSettingsReturn`；拒绝麦克风后经系统设置授权返回时按纯函数 `shouldStartNotifFlow` 补跑通知权限/电池白名单流程，避免重复触发。
  - 目标 IP/端口输入仅在失焦归一化或「启动服务」提交时按归一化值比较持久化目标，真正变化才清空 `targetDeviceId`/`targetNetworkHandle`（输入/删除空白不再丢失发现设备身份）。
  - `DiscoveryManager` 外层扫描失败日志接入 60 s 限频、告警/构造失败限频改单调钟、无候选日志不再预设回退默认路由；`reconcileDiscoveredTargetIdentity` 同地址多条记录时优先当前 `deviceId` 或非零且唯一的命中网络句柄，无法唯一匹配不更新。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（279 个单测全部通过，0 失败，本轮新增 5）；`.\gradlew.bat :app:compileDebugKotlin --console=plain` 通过；`python scripts/tests/test_i18n.py` 5 项通过。真机 Compose 语言热切换/覆盖层交互、权限与电池系统对话流程、输入法焦点事件未自动化；`AppLocale.forLanguage` 的 `remember(languageTag)` 缓存旋转后未随系统 `Configuration` 更新（当前无消费方）记录待确认。

---

### 2027-01-02 · Android 局域网发现与设备选择审计（android）

- 模块 6（局域网发现/设备选择/默认路由兜底，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 发现结果携带命中 Wi-Fi 候选网络的 `networkHandle`；`Prefs` 新增 `targetNetworkHandle`（选中设备写入、手动编辑 IP/端口清空），`UdpSender.connect` 优先绑定发现命中网络，未指定/句柄失效时回退候选首个。
  - 扫描完成后对账已选目标：同 IP:port 的 deviceId 或命中网络句柄变化时同步更新（设备离线保持原值），设备胶囊选中态校验 deviceId，避免同地址换代后旧选中态导致 ACK 永久被拒。
  - 发现候选仅在真正成功发送过 `DISCOVER_REQ` 时视为 Wi-Fi 路径可用，绑定/发送失败继续后续候选；所有候选均未成功发送时才兜底默认路由，且默认路由经 `isCellularDefault()` 判为蜂窝/无法确认时跳过。
  - 发现结果按 deviceId 去重（保留最先到达）并按 `(deviceName 忽略大小写, ip, port)` 稳定排序；发现告警日志 60 s 限频（无候选/绑定失败/发送失败/兜底跳过），日志经 `safeLogW` 兜住 JVM 桩。
  - `MainScreen` 扫描改用 `Mutex` 串行化（新扫描等待旧扫描取消清理后立即执行，不再因 `isScanning` 残留跳过并延迟 4 s），自动扫描条件抽为 `shouldAutoScan`。
  - `ControlLoopTest` 跨线程共享变量改原子类型；BUGFIX 模块 5 M5-1 措辞修正为“仍不安全而未 park 时退出不发包”。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（274 个单测全部通过，0 失败，本轮新增 8）；`.\gradlew.bat :app:compileDebugKotlin --console=plain` 通过。真机多 Wi-Fi 候选/`Network.networkHandle` 变化、Compose UI 取消竞态与 Android 17 `ACCESS_LOCAL_NETWORK` 类本地网络权限未验证。

---

### 2027-01-02 · Android 生命周期、前台通知与网络回退审计（android）

- 模块 5（生命周期/前台通知/网络回退，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 未绑定默认路由会话接入默认网络回调与 `ControlLoop` 发包前兜底检查：默认路由切到蜂窝/无法确认时立即停采/关 socket 并挂起等待安全网络（`status_cellular_blocked`），恢复安全或 Wi-Fi 可用后自动重建；`doStartCapture` 在 connect 成功后、起流前复核绑定（从安全路由唤醒后的重试再次遇到不安全默认路由时重新 park）；已绑定 Wi-Fi 会话不受默认路由变化影响；`WifiNetworkBinder` 默认路由回调仅在安全状态变化时通知。
  - 模块 5 独立验证返工：`ControlLoop` 兜底检查回调后复查取消状态与谓词（路由已恢复安全时继续循环，避免控制环退出而采集继续的半死会话），断连写状态前复核取消/不安全默认路由（不覆盖 `status_cellular_blocked`）；`WifiNetworkBinder.start()` 按 `binderCallbackPlan` 分别补注册缺失的 Wi-Fi/默认回调，失败重试不重复泄漏；`isWaitingSafeDefaultRoute()` 不再因 `recoveryActive` 拒绝安全默认路由唤醒，未绑定重试开始时清掉混入的 Wi-Fi 恢复态；`abortSessionWithError` 后 ATOMIC 启动体见到 `terminalErrorRes` 即跳过运行态写入交 `finally` 落终态；通知 `contentIntent` 增加 `FLAG_ACTIVITY_NEW_TASK`。
  - `CaptureLifecycle.abortSessionWithError` 显式中止保留终止错误供 finally 终态写入；`CaptureService` 前台启动回滚改用它并按权限失败映射 `error_mic_init_denied`；`MainActivity` 启动采集前校验 `RECORD_AUDIO` 未授权只引导授权。
  - Wi-Fi 丢失/恢复退避/安全默认路由等待与 parked 收尾统一清零实时码率与反向统计（保留 `isRunning` 与错误提示）。
  - 等待态重置 `lastLossSwitched`，无网络时不再误报「网络已切换（重连中）」。
  - 失败/读失败清除非显式排队重启，finally 消费前校验会话仍有效，避免已失败会话被自动拉起并清掉错误。
  - 前台通知增加返回应用的 `contentIntent` 与「停止」动作（三语 `notification_stop`），`onStartCommand` 处理 `ACTION_STOP`。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（266 个单测全部通过，0 失败，本轮新增 23 项，其中模块 5 返工新增 6 项）；`.\gradlew.bat :app:compileDebugKotlin --console=plain` 通过。ConnectivityManager 默认网络回调线程、API 34+ 拒绝麦克风权限时的 `startForeground` `SecurityException`、通知点击/停止动作（含 `FLAG_ACTIVITY_NEW_TASK`）与 `MainActivity` 权限拦截真机路径未自动化。

---

### 2027-01-02 · Android 反向链路与音频播放审计（android）

- 模块 4（反向播放/音频路由/计时，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 水位快照改为在 `linkLock` 内、裁剪与 `pull` 之前与 `pipeFrames` 同一时刻读取 `jb.waterMs()`；帧→毫秒改向上取整 `framesToMsCeil`，漂移控制与欠载门控不再偏一帧，`DECODE_LIMIT_MS`/PLC 提前量成为实际时长上界；`[Step]` 诊断日志 before→after 的 after 改为裁剪循环后、`pull` 前读取总水位（`occupancyMs() + pipeMs`，与 Windows 同口径，不影响漂移/欠载决策）。
  - 反向码率/抖动统计与延迟日志限频全部改用单调钟；无包期由播放循环 tick 按 1 s 发布统计，超过 1.5 s 无 accepted 包时码率归零并清空抖动摘要；非正窗口/0 字节不产生负值或 NaN；窗口起点字段初值改为哨兵 `-1L`，首个会话不再以 0 为起点发布巨大窗口。
  - `jitter.peek` 移入 `pull` 同一把 `linkLock`，消除 rebase/reset 期间用新时间线包做旧帧 FEC 的竞态。
  - `DECODER_FAILED` 收尾的清空/停止/状态迁移绑定发起协程的解码器与代次；`WRITE_FAILED/ERROR` 状态更新加代次判断。
  - 阶跃裁剪帧解码失败补 `plc` conceal 并计入 `decodeFailureRun`，与主路径口径一致。
  - AudioTrack 持续失败时 `writeOrRecover` 的 `recover()` 至少间隔 500 ms；`AudioPlayer` 的 recover/建轨/启动/回退 MEDIA/`play()` 失败/`setStartThresholdInFrames` 失败与异常/写失败/播放头读取失败日志按 5 s 限频。
  - `AudioRouteController` 记录每个 owner 的期望模式（voice/media）：新媒体 owner 激活时按活跃 owner 最新期望恢复 `MODE_NORMAL`/扬声器，旧语音 owner 滞留不再把媒体音留在听筒；最后 owner 释放仍按原基线恢复语义。
  - 设备时钟前馈统一为累计帧口径（`AudioTimestamp.framePosition + trackBaseFrames`，recover 后基准接续 `baseHead`），不再因两条观测路径切换反复重置 `DeviceRateEstimator`。
  - `playbackHeadFrames()` 读取异常保持旧值语义并补 5 s 限频 `Log.w`。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（243 个单测全部通过，0 失败，本轮新增 15 项）。API 29–30 无 `setStartThresholdInFrames` 的系统默认行为与真机 AudioTrack/HAL 路径未自动化验证。

---

### 2027-01-02 · Android 采集发送链路与生命周期审计（android）

- 模块 3（采集/发送/生命周期，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 会话状态一致性：`ControlLoop` 退出（含取消）复位 `connected/reverseAudio`，采集任务起始与失败/读失败/异常终态复位 `connected` 并清零码率；真实失败保留 `errorRes`，用户主动停止统一走 `afterSessionStopped()` 清除断连错误与码率，不再把旧“已断开，等待重连”重弹成 banner。
  - 30 s 发送诊断改为每帧平均 µs（`avgFrameTimeUs`，分母为编码尝试帧数），`assemble_peak` 只统计未满一帧的装配余量（不再恒为 10 ms）。
  - 采集热循环的参数对齐、码率统计、RTP 头失败限频全部改用单调时钟（`System.nanoTime()`），系统校时回拨不再冻结热更新或产生异常码率。
  - 音源回退覆盖 `AudioRecord.startRecording()` 异常与未进入录制状态：失败源释放后尝试下一候选，全部失败才映射 `error_mic_init`；`AEC setEnabled(true)` 返回码被检查，失败释放并标记 `UNAVAILABLE`（日志 30 s 限频）。
  - 正向 RTP `marker` 增加 `gapPending`：DTX/编码失败/写头或发送失败后的首个成功包置 `M=1`（即使断点 <200 ms），失败帧仍不占 seq、时间戳照常推进。
  - 测试音开关统一在 `ForwardLink.prepare()` 从当前 Prefs 取快照，重启排队/挂起恢复（Wi-Fi 重新可用、退避重试）也会刷新待重启参数。
  - 收尾：修正模块 2 文档措辞；`OpusEncoder.start()` 成功/失败日志均兜住 JVM 日志桩；`UdpSender` 类 KDoc 移回类正上方。
  - 返工修正（独立验证回归）：正向 1 s 码率换算改为 `kbpsFromBytesAndWindowNs`（修复 bit/s 误当 kbps 的 ×1000 单位错误，1 kbit/s = 1000 bit/s）；`ControlLoop` 退出复位增加“仍为当前会话”代次判定（`CaptureLifecycle.sessionGeneration`），旧会话滞留控制环的迟到收尾不再覆盖新会话状态；AEC 两处 `Log.w` 兜住 JVM 日志桩；同步 `docs/BUGFIX.md` 中 `gapPending` 与 Windows `dtx_gap_pending` 差别、null 会话 Wi-Fi 回调措辞及诊断注释口径。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（228 个单测全部通过，0 失败，本轮新增 11 项，其中返工新增 2 项）。未在真机验证 `AudioRecord`/AEC 行为与系统校时场景。

### 2027-01-02 · Android 协议封装、Opus 生命周期与网络层加固（android）

- 模块 1（协议封装与 Opus 生命周期，细节见 [BUGFIX.md](BUGFIX.md)）：
  - 正向 RTP 头写入失败不再照常发送旧头/半成品包，限频记录并跳过该帧（不推进 seq）。
  - `buildControl` 失败返回 `null`：控制环记录一次日志、发现流程限频告警并跳过，不再发出 0 字节数据报；`ConnectPayload` 增加端口/码率范围校验，非法参数 `encode()` 返回 `null`。
  - Opus 编码器/解码器在 native 库加载失败（`LinkageError`）时走受控失败路径而非崩进程；`OpusDecoder.reset()` 返回是否成功，未启动/已停止不再凭空创建句柄，反向链路据此重建；Deep PLC 复杂度设置失败会回滚创建；编码器/解码器增加 `finalize()` 兜底释放句柄。
- 模块 2（发送、Wi-Fi 绑定与地址解析）：
  - `send()` 不再持会话锁执行阻塞发送：`close()` 可立即关闭 socket 唤醒阻塞发送，修复极端网络下停机卡死；关闭竞态返回 false，其余发送失败限频记录。
  - `boundNetwork` 改为发布实际绑定的 Wi-Fi：绑定失败回退默认路由时发布 `null`，非承载 Wi-Fi 的丢失/可用回调不再误取消或误重启会话；恢复期仍要求绑定到可用 Wi-Fi。
  - 主机名解析改为 `getAllByName` 并优先 IPv4（仅无 IPv4 时用 IPv6 且限频提示），避免双栈主机名解析到 IPv6 后对只监听 IPv4 的 Windows 端永久"等待连接"。
  - 传输安全策略改为白名单：仅 Wi-Fi/以太网（或底层全部安全的 VPN）允许未绑定默认路由会话，蓝牙/USB 共享/卫星等未建模传输一律不安全；Wi-Fi 当前网络选择与发现候选共用确定性排序（含 IPv4 优先、系统默认优先）。保留既有"有 Wi-Fi 优先绑定 Wi-Fi"的产品策略。
  - ACK 被拒绝（源地址/源端口/device_id/forward_ssrc）与 ACK 线程异常有诊断日志（限频，异常不再无痕杀死线程）；同一 `UdpSender` 重复 `connect()` 被拒绝，不再泄漏旧 socket 或无 ACK 线程。
  - 遗留修复：`ConnectPayload.isValid()` 补齐 `opusFlags` u8 范围校验（256 等非法值不再通过）；Opus 失败分支日志调用兜住 JVM 单测日志桩异常。
- 验证：`.\gradlew.bat :app:testDebugUnitTest --console=plain` 通过（217 个单测全部通过，0 失败，本轮新增 13 项）。

### 2027-01-02 · vendor/audiopus 依赖更新与剪枝（build）

- 背景：`audiopus` / `audiopus_sys` 上游长期停更（crates.io 最新仍为 `0.3.0-rc.0` / `0.2.2`，绑定停留在 Opus 1.3.1），本仓库接管副本维护。
- 引用方式：`windows/Cargo.toml` 的 `audiopus` 改为路径依赖 `{ path = "../vendor/audiopus" }`，删除 `[patch.crates-io]`；`vendor/audiopus` 对 `audiopus_sys` 改为 `path = "../audiopus_sys"`。两副本不再经 crates.io 解析。
- `vendor/audiopus_sys`：
  - `Cargo.toml` 剪枝：删除无 `wrapper.h` 的 optional `bindgen` 与 `generate_binding` feature、仅 Unix/GNU 生效的 `pkg-config`、`static`/`dynamic` feature；`[build-dependencies]` 仅剩 `cmake`。
  - `build.rs` 精简：只保留静态 CMake 构建（`OPUS_SOURCE_DIR` → 默认 `<repo>/opus-src`，缺失时给出可操作 panic 提示）；删除 pkg-config、动态库、外部预编译库环境变量分支；显式关闭 `OPUS_BUILD_TESTING` / `OPUS_BUILD_PROGRAMS` / `OPUS_BUILD_SHARED_LIBRARY`、`OPUS_OSCE=OFF`（`OPUS_DEEP_PLC=ON`、`OPUS_DRED=OFF` 不变）；新增 `rerun-if-env-changed=OPUS_SOURCE_DIR` 与 `rerun-if-changed=<CMakeLists.txt>`。传给 CMake 的源码路径保持未规范化（`canonicalize` 的 `\\?\` 前缀会导致 MSBuild 打不开源文件）。
  - `src/lib.rs` 绑定按 Opus 1.6.1 头文件补齐：请求码 4050–4059（DRED/DNN_BLOB/OSCE_BWE/QEXT/IGNORE_EXTENSIONS）、`OPUS_APPLICATION_RESTRICTED_SILK`/`RESTRICTED_CELT`（2052/2053）、`opus_packet_has_lbrr`。
- `vendor/audiopus`：
  - 剪枝：删除无代码引用的 feature 表与已停止维护的 `matches` 开发依赖；测试改用内置 `assert_matches!` 宏（基于 std `matches!`）。
  - 新增 `packet::has_lbrr(Packet) -> Result<bool>` 安全封装；`Packet` 增加 `Clone + Copy`；`Encoder::set_dred_duration` 改用 `ffi::OPUS_SET_DRED_DURATION_REQUEST`（删除本地魔数）。
  - 修复上游 bug：`GenericCtl::phase_inversion_disabled`（Encoder）误用 `OPUS_SET_PHASE_INVERSION_DISABLED_REQUEST` 读取（恒返回 false 且把设置改写为禁用），改为 `OPUS_GET_...`（4047）；补回归测试 `get_set_phase_inversion_disabled`，并加强 `set_get_bitrate` 断言、新增 `packet_has_lbrr_reports_presence_and_invalid_packets`（`audiopus` 单测 21 → 23 项全过）。
- `windows/src/decoder.rs`：删除手写 `unsafe extern "C" { opus_packet_has_lbrr }`，改为调用 `audiopus::packet::has_lbrr`；`is_one_10ms_frame` 复用 `Copy` 的 `Packet`，去掉重复 `Packet::try_from`；删除多余的 `std::convert::TryFrom` 导入。
- 依赖锁定：`windows/Cargo.lock` 中 `audiopus_sys` 不再依赖 `pkg-config`；构建链 `cc` 1.16.0 → 1.17.0、`find-msvc-tools` 0.1.18 → 0.1.19。
- 文档同步：`vendor/audiopus/README.md`、`vendor/audiopus_sys/README.md`、`docs/BUILD.md`、`docs/ARCHITECTURE.md`。
- 验证：`windows/` `cargo check --all-targets --offline` 无警告通过；`cargo test --offline` 通过（280 单测 + 2 集成）；`cargo check --release --offline` 通过；`vendor/audiopus` `cargo test --offline` 23 项通过。

### 2027-01-02 · 构建脚本 Windows 菜单与一键全平台发布（build）

- `scripts/build.py`：Windows 交互菜单由「构建模式 → 目标架构 →（检测到 UPX 时）是否压缩」三次选择改为单次 4 选 1（`x86_64/i686 × Release/Debug`），与 Android 菜单一致；交互模式不再询问 UPX，需要压缩仍用命令行 `build.bat win --release --upx`。
- 新增 `build.bat all` 子命令与交互菜单 `[5] 一键发布`：按顺序构建 4 个 Release 产物（`udp2cal_x64.exe`、`udp2cal_x86.exe`、`udp2cal_arm64-v8a_Release.apk`、`udp2cal_armeabi-v7a_Release.apk`，EXE 不压缩），任一目标失败即停止并返回其非零退出码，全部成功时输出产物清单；支持通用选项 `--proxy` / `--mirror` / `--java-home` / `--sdk-dir` / `--no-install-deps` / `-v`。
- 同步 `build.bat` 用法注释与 `docs/BUILD.md`（交互菜单说明、一键全平台发布小节、脚本结构）。
- 测试：`scripts/tests/test_build.py` 新增 6 项（Windows 菜单 4 种组合只询问一次且默认 64 位 Release、一键发布顺序与 4 个产物清单、失败即停、`all` 子命令解析、交互顶层路由 `[5]`、`_menu_all` 执行后暂停）；`scripts/tests/support.py` 的 `FakeLogger` 补齐 `raw`。`python -m pytest scripts/tests -q` 通过（189 passed, 4 subtests）。
- 验证：实跑 `build.bat all --no-install-deps` 成功产出 4 个发布文件（`udp2cal_x64.exe` 7.1 MB、`udp2cal_x86.exe` 6.2 MB、`udp2cal_arm64-v8a_Release.apk` 4.8 MB、`udp2cal_armeabi-v7a_Release.apk` 4.6 MB），末尾输出产物清单；`build.bat` 交互菜单与 `build.bat all --help` 渲染确认。

---

### 2027-01-02 · Windows 提示文案 i18n 补齐（i18n）

- `windows/src/firewall.rs`：组合错误里的硬编码英文片段改走三语语言表——删除/恢复旧规则前缀改用 `error.firewall_delete_detail` / `error.firewall_restore_detail`，复核失败去掉 `verify:` 前缀（`error.firewall_verify_detail` 自身即完整句子）；`netsh_failure_detail_from` 的退出码兜底 `exit code N` / `exit code unknown` 改用 `error.netsh_exit_code` / `error.netsh_exit_unknown`。
- `windows/src/net.rs`：新增 `listen_error_kind` 把 `io::ErrorKind` 映射为当前语言的 `engine.listen_kind.*`（`addr_in_use` / `addr_not_available` / `permission_denied` / `invalid_input`），未单列种类回退为本地化的 `engine.listen_kind.os_error`（`{code}`）或 `engine.listen_kind.other`；`engine.listen_failed` 不再直接展示 `ErrorKind` 的英文 `Display`。
- `windows/lang/{zh-CN,en-US,ja-JP}.lang`：同步新增上述 4 个 `error.*` 与 6 个 `engine.listen_kind.*` key。系统/netsh 原文（`{err}`/`{detail}` 中的 `std::io::Error`、注册表、netsh 输出）仍作为占位符值原样展示；错误按发生时刻语言生成、切换语言不重译的既有语义不变。
- 测试：更新 `firewall::tests::add_success_requires_verification_when_delete_failed_or_old_rules_exist`（本地化删除/复核文案，断言无 `delete:`/`verify:` 英文前缀）与 `netsh_failure_detail_prefers_stderr_then_stdout_then_exit_code`（本地化退出码兜底）；新增 `net::tests::listen_error_kind_is_localized`（三种系统错误码、`InvalidInput`、OS 错误码回退、`Other`）。
- 验证：Windows x64 `cargo fmt --check`、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets -- -D warnings` 均通过；`cargo test --offline` 通过（280 单测 + 2 集成，0 失败，含 i18n 的源码 key 双向校验与三语占位符一致性测试）。未跑 i686 交叉检查，未实跑真实 netsh 失败提示或 GUI。

---

### 2027-01-02 · Windows 应用控制器生命周期审计（app）

- `windows/src/app.rs`：应用事件循环结束（正常退出或返回错误）时保留 `FirewallGate::invalidate_for_shutdown` 的代次/已提交端口语义；只有 pending 目标与已提交端口不同时才提交后台收敛。收敛在线程生命周期独立于 Tokio 的标准线程执行，gate 由 `Arc` 持有；主线程最多等待 2.5 s。COM 同步调用本身无超时/取消，等待超时、worker 异常或 spawn 失败时均记日志继续退出，规则可能暂时遗留并由下次启动收敛。
- 新增退出 worker 完成、预算超时、spawn 失败与 worker panic 的确定性测试；不模拟真实 COM 行为。
- 验证：Windows x64/i686 `cargo fmt --check` 均通过；`cargo test --offline` 各 279 单测 + 2 集成通过；`cargo check --offline --all-targets` 与 `cargo clippy --offline --all-targets -- -D warnings` 两架构均通过。未实跑真实 netsh/COM 故障或 GUI 退出交错。

---

## v1.5.6 — 2026-12-26 · Android 界面重构、依赖剪枝、Opus 按需拉取与全链路加固

### 2027-01-02 · Windows 配置与注册表审计（config）

- `windows/src/config.rs`：配置保存回滚与开机自启事务不再把所有注册表快照读取错误都吞成“值不存在”。仅 NotFound 按缺失处理；权限等读取错误在开始写入前返回，避免失败回滚误删未知旧值。新增快照错误分类回归测试；既有注册表原始值恢复和自启事务语义不变。
- 验证：Windows x64/i686 `cargo fmt --check`、`cargo test --offline`（各 275 单测 + 2 集成，0 失败）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets -- -D warnings` 均通过。未对真实 ACL 拒绝读取场景做集成模拟；权限错误分类由单测覆盖。

### 2027-01-02 · Windows 高精度等待定时器审计（hires）

- `windows/src/hires.rs`：不再忽略 `WaitForSingleObject` 的 `WAIT_FAILED`；等待 API 失败时改用至多 50 ms 的粗睡回退，再重新核对截止时间，避免重武装/等待持续失败时空转。新增无效句柄回归测试。
- 验证：Windows x64/i686 `cargo fmt --check`、`cargo test --offline`（各 274 单测 + 2 集成，0 失败）、x64 `cargo check --offline --all-targets` 与 `cargo clippy --offline --all-targets -- -D warnings`、i686 `cargo check --offline --all-targets` 均通过；未单独模拟真实定时器句柄失效后的等待 API 故障时序。

### 2027-01-02 · Windows 环回采集与 RTP 发送审计（capture）

- `windows/src/capture.rs`：WASAPI 环回线程现在要求 `CoInitializeEx` 成功后才进入编码器/设备/socket 初始化；COM 初始化失败时记录 HRESULT 并退出线程，避免在未初始化的 apartment 上继续调用 COM/WASAPI 并落入反复采集重建等待。成功初始化（含 S_FALSE）仍由 `ComGuard` 配对一次 `CoUninitialize`。
- 审计确认事件句柄/COM 资源按 RAII 释放、`GetBuffer` 成功路径配对 `ReleaseBuffer`、静音/断续标记和时间戳/序号语义保持既有规则；没有改 RTP 格式或外层会话生命周期。
- 验证：Windows `cargo fmt --check`、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets -- -D warnings` 均通过；`cargo test --offline` 通过（270 单测 + 2 集成，0 失败）。没有为 COM 初始化错误新增可注入测试；未做真实 WASAPI 设备实跑。

### 2027-01-02 · Windows Opus 解码器审计（decoder）

- `windows/src/decoder.rs` 的实际解码、FEC、PLC 与 `pcm_mut` 路径都只处理固定的 480 个单声道采样；将 scratch PCM 缓冲从 5760 个 `f32` 缩为 480 个，减少每个解码器 5280 个 `f32` 的常驻分配，不改变协议或成功解码长度。新增真实编码包回归断言缓冲容量为一帧。
- 验证：Windows `cargo fmt --check`、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets` 均通过；`cargo test --offline` 通过（269 单测 + 2 集成，0 失败）。未做 GUI/WASAPI 实时设备实跑。

### 2027-01-02 · Windows 播放输出审计（audio）

- 输出流的设备枚举、配置查询、固定/默认缓冲构建与请求播放共享 2.5 s 等待预算；取消后的迟到流在工作线程释放。
- PCM 环按模距离计算水位并落地 flush，避免 32 位位置回绕破坏队列；回调批量读出并推进读指针，不增加锁或分配。
- 每次开流以 WASAPI QPC 配对本地 `Instant`，重建后采样仍使用本地时间轴；设备延迟直接以设备帧发布，保留本批写入后口径。

### 2027-01-02 · Windows 端逐文件审计（session/audio）

- `windows/src/session/audio.rs`：FEC 前瞻移入 `pull_and_trim` 的 jitter 锁内，与 `pull` 同一快照完成——`Pull::Plc` 且 `fec_peek_allowed` 为真时在锁内用 `self.payload` 执行 `peek_current`（`Plc` 路径 `pull` 不写 `out`，不覆盖 `payload`），前瞻长度随 `PullOutcome.fec_peek_len` 带出；`write_pull` 不再二次加锁 `session.jitter()`，锁外只做 `decode_fec`/PLC，避免锁外窗口内网络线程 rebase/reset 后把新时间线包当作旧时间线 LBRR 解码，同时省去每次 FEC 的第二次加锁。
- `windows/src/session/audio.rs`：`rebuild_output_if_failed` 在旧流回收（`Drop` 最多阻塞 2.5 s）之后、触碰共享状态之前再次复核音频代次：先 `mem::replace` 取出旧流并 `drop`，复核通过才 `set_playback_active(false)`/`jitter().reset()`/更新 `device_rate`/`reset_estimators(true)`/写 Ready/打“已重建”日志；过期直接返回 false（新流随 `DecodeCtx` drop 释放）。`None` 失败分支在失败日志与 `DeviceFailed` 状态写入前同样复核代次，过期不打误导性“重建失败”日志也不写状态。
- `windows/src/session/audio.rs`：空闲与 epoch 边界清理 RMS 统计窗口——`handle_idle` 首次进入空闲时清 `rms_sum`/`rms_count`/`last_stats`（与 `AUDIO_LEVEL_DB=-60 dB` 一致），`reset_on_epoch_change` 检测到 epoch 变化时同步清理（与 `reset_estimators` 分层：后者只清漂移/接缝/欠载），新会话/恢复首窗不再发布上一段播放的电平。
- `windows/src/session/audio.rs`：空闲等待改为函数内循环 `park_timeout(50 ms)`，仅当 `session.running()` 为真或音频代次过期才 break；音频回调每批 `unpark()` 不再把空闲解码线程驱动成 ~100 Hz 空转。一次性清理仅在首次进入（`!self.idle`）执行。
- `windows/src/session/audio.rs`：`reset_on_epoch_change` 清理顺序与 `handle_idle` 一致——先 `set_playback_active(false)` 关闭欠载计数门控，再 `flush()` 冲刷环并重置统计窗口。
- `windows/src/session/audio.rs`：裁剪 tick 的 `audible_ts` 改用裁剪循环结束之后、本次 `jb.pull` 之前的播放头（被裁帧已推进时间线但 PCM 被丢弃，不作为可听点），避免 `arrival_of` 指到更早帧造成 `LATENCY_MS` 瞬时高估；`water_snapshot` 仍在裁剪前同一时刻生成，水位守恒不变。
- `windows/src/session/audio.rs`：`pull_and_trim` 在持有 jitter 锁后复核 `jb.epoch == last_epoch`；若 epoch 在 `reset_on_epoch_change` 读取后、实际 pull 前变化，跳过本轮 pull 并回到循环顶部完成 decoder/PCM 状态复位，避免用旧解码器消费新时间线包。新增 `pull_rechecks_epoch_under_jitter_lock_before_consuming_new_timeline`，验证新 epoch 的槽位与播放头保持未消费。
- 测试：`session/audio.rs` 新增 7 项单测——`pull_and_trim_peeks_fec_payload_within_jitter_lock`（中段洞 PLC 在锁内前瞻到 ts=1440 下一包 `Some(5)` 且 `payload` 为下一包负载、peek 不消费）、`pull_rechecks_epoch_under_jitter_lock_before_consuming_new_timeline`、`entering_idle_clears_rms_window_and_playback_gate`、`handle_idle_ignores_unparks_and_timeout_until_running_changes`（跨越 50 ms 超时轮询仍不提前返回）、`handle_idle_wakes_promptly_when_running_changes`、`epoch_change_clears_rms_window_and_playback_gate`（含 `playback_active` 复位与新旧窗口电平）、`trim_uses_post_trim_playhead_for_audible_ts`（构造 12 帧裁剪并验证到达记录指向裁剪后播放头）。
- 验证：`cargo fmt --manifest-path windows/Cargo.toml -- --check` 通过；x64 与 `i686-pc-windows-msvc` 均通过 `cargo check --all-targets`、`cargo clippy --all-targets -- -D warnings`；两目标的 `cargo test` 均通过（270 单测 + 2 集成，0 失败）。未做真实 WASAPI/设备重建或并发 epoch 切换实跑；epoch 窗口由确定性单测覆盖，设备侧行为未覆盖。
- 文档同步：`docs/ARCHITECTURE.md` 更新解码线程 epoch 锁内复核说明；`docs/BUGFIX.md` 增加接收侧 epoch 边界修复记录。
- 文档同步：`docs/LATENCY_CALIBRATION.md` 修正 `water_ms = jb.water_ms() + pipe_ms`（`pipe_ms` 为 ring+dev 向上取整）与 `LATENCY_MS`/`device_ms` 实际口径（`LATENCY_MS` 仅在 `arrival_of(audible_ts)` 查不到时跳过，`device_ms` 每轮发布 `aw.device_latency_ms()`）；`docs/ARCHITECTURE.md` 同步水位公式、FEC 锁内前瞻、空闲等待、重建代次复核、RMS 清理与裁剪播放头语义；`docs/FEATURES.md` 同步 FEC 锁内快照说明；`docs/BUGFIX.md` 记录本轮确认的 epoch 边界问题。

### 2027-01-02 · Windows 端逐文件审计（session）

- `windows/src/session/mod.rs`：反向重启 worker 隔离单次处理 panic——`reverse_restart_worker` 对 `restart_reverse_sender(req)` 使用 `std::panic::catch_unwind(std::panic::AssertUnwindSafe(...))`，`Err(_)` 时记录 `[Reverse] 重启处理异常，恢复队列状态` 并按 `RestartOutcome::Stale` 走统一收尾（清 `active`、递增 `restart_epoch`、循环继续/退出），`worker_active` 与 `active` 正确归零、后续重启/保活可再调度；所有锁统一 `lock().unwrap_or_else(|e| e.into_inner())`（含 `reverse_sender_alive`，不再 `.lock().ok()` 丢弃导致误报 sender_dead）。新增仅测试注入 `force_restart_worker_panic`（`restart_reverse_sender` 持 `restart` 锁后、改动槽位前自清并 panic）。
- `windows/src/session/mod.rs`、`windows/src/capture.rs`：停止/重启路径线程创建失败不再阻塞或遗留发送器——`spawn_sender_join` 后台 `reverse-stop` 线程创建失败时记录日志并直接 `drop(old)`（`ReverseSender::Drop` 只置取消标志并 detach 句柄、不 join，发送线程在 ≤ 约 10 ms 发送循环内或卡住的初始化返回后自行退出），不再退回同步 `old.stop()`（最长 2.5 s）；`stop_reverse_sender_under` 的 `wait=false` 路径走 `spawn_sender_join_async`（仅测试注入标志 `force_sender_join_spawn_fail`）；`spawn_stop_after_restart` 两次建线程失败后调用 `try_stop_after_restart`：`restart.try_lock()`（含 Poisoned→`into_inner`）拿到锁时按 `stop_before_generation` 阈值 `take_installed_sender` 并 `drop(old)`，仍被 `restart` 持锁则记录“极端资源耗尽下延迟到下次 restart 同步停止”。`capture.rs` 新增仅测试构造器 `ReverseSender::from_test_parts`（生产路径不变）。
- `windows/src/session/mod.rs`：死线程重试窗口竞态修正——`handle_control` 改为先 `schedule_reverse_restart(req)` 入队、再 `set_reverse_retry_at`，消除 worker 在“设窗口后、入队前”收尾旧请求误清新窗口的窗口；决策闭包 `clear_retry = !need_restart && !sender_dead && sender_alive && !restart_pending`（有在途重启时保活不清除 retry）；`should_clear_reverse_retry` 简化为 `req.sender_dead` 直接 false，其余仅当 `q.pending.is_none()` 时清除（`seq` 单调递增，任何 `pending` 都是更新请求，含换代后的新请求）。
- `windows/src/session/mod.rs`：`is_generation_current` 把 `running()` 判断移入 `with_p2p` 闭包（`self.with_p2p(|st| self.running() && st.is_busy() && st.generation == generation)`），在同一 `p2p` 临界区内同时读取运行开关与绑定状态，消除停止交错时旧代次提交检查误通过的窗口。
- `windows/src/session/mod.rs`：reset 的迟到收尾只清理被释放绑定对应的 retry generation，不再无条件清空重试状态；否则新会话可能在旧 reset 释放 `p2p` 锁后先写入 2 s 重试窗口，再被旧 `finish_reset` 擦除。新增 `late_reset_cleanup_does_not_clear_newer_generation_retry_window` 覆盖新旧代次交错。
- `windows/src/session/mod.rs`：模块头锁序注释补充 `reverse.restart` 持锁期间还调用 `self.p2p()`（`restart_reverse_sender` 复核绑定），即存在 `restart → p2p` 嵌套（仍按 1 → 4 小号先拿，无反向获取路径/无环）。
- 验证补充：最终 Windows `cargo fmt --check`、x64/i686 `cargo check --all-targets` 与 `cargo clippy --all-targets -- -D warnings` 通过；x64/i686 `cargo test` 均通过（271 单测 + 2 集成，0 失败）。未做真实 WASAPI/GUI 实机验证。
- 测试：`windows/src/session/tests.rs` 新增 5 项——`reverse_restart_worker_panic_recovers_queue_state`、`is_generation_current_requires_running_and_matching_generation`、`stop_reverse_sender_spawn_failure_cancels_immediately_without_join`、`stop_after_restart_fallback_respects_restart_lock_and_threshold`、`keepalive_in_flight_restart_preserves_retry_window_until_cleared`；另新增 `late_reset_cleanup_does_not_clear_newer_generation_retry_window`，更新 `worker_only_clears_retry_when_still_latest_request` 注释与语义对齐。
- 文档同步：`docs/ARCHITECTURE.md`（restart worker panic 隔离/停止 fallback/锁序/retry 清理语义、`ReverseSender::Drop`“只置取消标志（不 join）”与后台 join 失败直接 drop）、`docs/PROTOCOL_V3_RTP.md`（合并队列“最新请求覆盖（含换代后的新请求）”与异常隔离；§5.7 控制包校验失败计数现状与错误处理表：两端均无独立控制包丢弃计数器，Windows 仅解复用层丢弃计入 `RTP_RX_DROPPED`、会话层拒绝限频记日志，Android ACK 循环静默丢弃；不改线格式，不新增跨端计数器）、`docs/FEATURES.md`（反向发送器重启与停止兜底）、`docs/BUGFIX.md`（追加审计表第 15 行并更新验证数字与未覆盖项）。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（257 单测 + 2 集成，0 失败，连续 2 次一致；含新增 5 项 session 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。真实 WASAPI 发送线程卡在初始化时后台 stop 超时分离与真实线程资源耗尽未在单测中制造（停止 fallback 由注入建线程失败 + 忽略取消标志的假线程覆盖，`try_stop_after_restart` 由直接调用覆盖）；`handle_control` 先入队后设 retry 的竞态窗口通过代码顺序与状态测试覆盖、未做并发时序注入；未做真机 GUI 实跑。

### 2027-01-02 · Windows 端逐文件审计（app）

- `windows/src/app.rs`：延迟日志落盘覆盖停止/失败/退出路径——`Message::StatusUpdate` 的 `logger::flush_deferred()` 移到 `is_running` 早退检查之前（停止后在途统计也先落盘）；`Message::EngineError` 分支、`reset_to_stopped`（停止路径）与 `Message::Quit` 在返回/退出前各调用一次；`run()` 在 `iced::application(...).run()` 返回后（无论 Ok/Err、`tray::shutdown_tray()` 前）再调用一次（`flush_deferred` 自身判 `ENABLED` 与空队列早退，可安全高频/重复调用）。
- `windows/src/app.rs`：`FirewallGate` 增加 `committed_port: AtomicU32`（`new(port)` 初始化为启动有效端口）、`committed_port()` 与 `commit_port(port)`；`finish_start` 设置目标端口时同时 `commit_port(port as u32)`，`PortChangeFailed` 回退 `old_port` 时显式 `commit_port(old_port)`，`abandon_pending_start`/超时只 `invalidate` 不改 committed；`stale_correction` 增加 `committed_port: u32` 参数——当前任务 gen/port 匹配仍返回 `Current`，过期任务收敛目标改为已提交端口（有效非 0 → `ApplyPort`，否则 `Unavailable`），不再使用未提交的 pending 端口；`reconcile_stale_firewall` 读取 `gate.committed_port()` 并把日志改为“收敛到已提交端口”。
- `windows/src/app.rs`：`finish_start` 的配置保存失败 + 防火墙失败分支不再写单条组合模板，改为清旧 `notice.config_save_failed` 后经 `set_notice` 依次写入 `notice.firewall_failed`（`{port}`/`{old_port}`/`{err}`，与 `(Ok(()), Some(err))` 分支同参）与 `notice.config_save_failed`（`{err}`），按既有合并规则生成 `Combined`；后续 `persist_config` 成功只定向清 `config_save_failed`，防火墙错误保留。三语删除不再使用的 `notice.firewall_and_config_save_failed`。
- `windows/src/app.rs`：所有校验失败（`notice.port_invalid`/`notice.port_zero`/`notice.port_reserved`/`notice.ip_empty`/`notice.ip_invalid`）与 `Message::EngineError` 改为经 `set_notice` 写入，不再静默覆盖未解决 Error；合法 Start 点击处不再 `self.notice = None`，改为 `clear_validation_notices` 仅定向清除 5 个校验类模板 key，保留配置保存失败/自启失败/防火墙失败等无关 Error；`ToggleReverse` 在 `persist_config().is_ok()` 后补 `clear_info_notice()`，与其它保存路径一致。
- `windows/src/app.rs`：修正 pending 注释为“pending 期间后台静默应用防火墙规则；view 仅从 `pending_start` 派生 Start 禁用/灰显与地址只读框，有局部 Error 时才显示提示浮层”（`AppState::notice`、`FirewallStartResult`、`ToggleRunning`）；`NoticeLevel::Info`/`clear_info_slot`/`clear_info_notice` 文档注明当前生产仅写入 `Error`，Info 为保留级别，`clear_info_notice` 仅清 Info、对 Error 为空操作。
- 测试：更新 `stale_correction_table`（新增当前任务即使 committed 不同仍 `Current`、过期任务 gate pending=B 且 committed=O 收敛到 O、已提交端口无效（0/越界）`Unavailable`）；新增 `firewall_gate_committed_port_only_updated_at_commit_points`（`new` 初始 committed、`begin_start` 只改 pending 不改 committed、`commit_port` 更新、`invalidate` 不改 committed）、`firewall_and_config_save_errors_merge_and_keep_firewall_after_save_clears`（两条独立模板合并展示，清 `config_save_failed` 后只剩防火墙模板）、`validation_errors_merge_and_valid_start_clears_only_validation_keys`（已有 `config_save_failed` 与校验 Error 合并保留；清 5 个校验 key 后非校验 Error 保留、校验 Error 消失，只有校验 Error 时清空；`Combined` 单 key 清理复用既有 `clear_config_save_failed_keeps_other_errors`）。
- 文档同步：`docs/ARCHITECTURE.md`（`FirewallGate::committed_port` 语义与过期收敛目标、延迟日志落盘调用点、提示合并/清理规则、删除 `notice.firewall_and_config_save_failed`、Info 保留级别说明）、`docs/FEATURES.md`（防火墙收敛与提示清理口径）、`docs/BUGFIX.md`（追加审计表第 14 行并更新验证数字与未覆盖项）。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（252 单测 + 2 集成，0 失败，连续 2 次一致；新增 3 项 app 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。延迟日志在停止/失败/退出的运行时落盘路径依赖 iced 事件循环与运行态 `AppState`，未在单测中启动，仅静态复核 + 既有 `flush_deferred_drains_queue_even_without_log_file` 覆盖；真实卡锁/Busy 并发下的防火墙时序与 `committed_port` 并发收敛仅由纯函数/状态语义单测覆盖，未做真实 `netsh`/管理员并发实跑；未做真机 GUI 实跑。

### 2027-01-02 · Windows 端逐文件审计（ui）

- `windows/src/ui.rs`：视图根控件稳定为 `Stack`——`view()` 始终返回 `stack![base].width(Fill).height(Fill)`，无提示时不 push 浮层，有提示时 `Stack::push(overlay)`；base 固定为子项 0，浮层由非交互容器透传事件。避免无提示（`Container`）与有提示（`Stack`）之间根控件类型切换导致 iced `Tree::diff` 重建整棵控件树、`text_input` 焦点/光标/IME 组合态/选区丢失；浮层几何/交互不变。
- `windows/src/ui.rs`：pending 锁定态不再渲染可聚焦 `text_input`——`address_input_locked(pending)` 为真时地址/端口改为 `readonly_field` 只读展示框（`container(text(...).size(16).wrapping(None))` + `[5, 8]` 内边距、宽 148/68、同 `FIELD_BACKGROUND`/`FIELD_BORDER` 与 5px 圆角边框、端口非法红框、`clip(true)`；内高 16×1.3+10=30.8 与输入框一致，行仍锁 `ADDRESS_FIELD_HEIGHT` 32px）；解锁后恢复 `text_input`（`on_input` 直接绑定），不可聚焦、不唤起 IME/残留组合态。
- `windows/src/ui.rs`：`fit_top_row` 宽度预算改为需求优先 + 瀑布分配——自然总宽 ≤ max 时原样返回；仅 tagline 超宽（状态自然宽合计 < max - gaps，tagline 仍有剩余预算）时状态全部完整、tagline 取剩余预算；状态自然宽本身超限时 tagline 上限为 `natural.min(max × 32%)`，剩余预算对状态做瀑布分配：自然宽 ≤ 均分份额的短状态保留自然宽并扣除，剩余预算再平均分给仍超宽的状态，直到稳定；各段 `ellipsize` 保持原顺序。
- `windows/src/ui.rs`：`fit_footer` 右侧不再被硬性限 50%——左侧保留 `lw.min(max × 50%)`（左短只为实际宽让位），右侧预算 `max - 左侧保留 - 4`，右侧截断到 `rw.min(right_budget)`，再以 `max - 右侧实际宽 - 4` 截断左侧；保持优先保留右侧、截断左侧语义，左短右长时右侧可超 50% 且左侧完整。
- `windows/src/net.rs`、`windows/src/ui.rs`：`format_listen_addr` 去重——`net.rs` 唯一实现改为 `pub(crate)`，端口统一 `u16::try_from(port).unwrap_or(0)`（config 加载归一 + UI 校验保证 1..=65535，越界回退 0 仅防御；IPv4/IPv6 经 `SocketAddr` 格式化，IPv6 带方括号，主机名 `host:port`），`ui.rs` 删除本地副本并复用（`fit_listen_addr` 后缀端口同样归一），`engine.listen_failed` 与运行态地址卡共用。补充 net 测试：IPv4/IPv6/主机名端口越界回退 `:0`。
- 死 key 清理：`is_running` 为真时 `session.running()` 同步为真（app.rs 启动/停止与 `UDP2CAL_AUTOSTART` 路径同步设置），运行且未连接且 P2P 空闲即显示 `● 可被发现`，原 `else if self.session.running()` 与 `footer.muted` 分支不可达；删除该分支并注明不变量，三语删除 `footer.muted`（`ui.rs` 测试同步移除引用）。
- 测试：`windows/src/ui.rs` 新增 3 项单测——`fit_top_row_slight_overflow_only_trims_tagline`（仅超 1px 时状态全保留、tagline 按 1px 预算截断且不被压到 32%）、`fit_top_row_waterfills_status_budget_after_keeping_short_status`（状态自然宽超限时 tagline ≤32%、短状态完整、长状态获得短状态剩余预算；两个长状态均按均分截断）、`fit_footer_right_budget_expands_when_left_is_short`（左短右长右侧超 50% 且左侧完整、左长右短右侧完整左侧截断、双长仍 ≤ max）；更新 `synthetic_wide_uppercase_text_is_truncated_within_budget`（新规则下状态保留仅截 tagline）、`footer_real_combinations_fit_all_languages_without_ellipsis`（移除 `footer.muted` 组合）、`listen_addr_formats_ipv6_with_brackets_and_fits`（复用共享 `format_listen_addr`）；`windows/src/net.rs` 扩展 `listen_addr_formats_ipv6_with_brackets` 覆盖端口越界回退 `:0`。
- 文档同步：`docs/ARCHITECTURE.md` 底栏状态/指示器（移除 `● 已静音`/`footer.muted`）、顶行/底栏宽度分配、稳定根 `Stack`、地址卡 pending 只读展示与共享 `format_listen_addr`；`docs/FEATURES.md` 移除“已静音”并同步 pending 只读展示；`docs/BUGFIX.md` 追加审计表第 13 行并更新验证数字与未覆盖项。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（249 单测 + 2 集成，0 失败，连续 2 次一致；含新增 3 项 ui 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。iced 控件树状态保留（根类型稳定的实际 diff 行为）、只读框真实 IME 交互与焦点切换未做 GUI 实跑，仅静态复核 + 纯函数/布局常量单测覆盖。

- `windows/src/tray.rs`：单实例唤醒等待错误处理——仅将 `WaitForSingleObject` 的 `WAIT_OBJECT_0` 视为事件触发；失败/意外状态记录日志并结束等待线程，防止无效句柄下反复发送 `ShowWindow`。新增 `failed_show_event_wait_is_not_treated_as_signal` 无效句柄回归测试。
- 文档同步：`docs/BUGFIX.md` 记录托盘唤醒等待失败的根因、处理与真实 GUI 覆盖边界。
- `windows/src/tray.rs`：唤醒事件显式安全描述符——新增 `low_integrity_user_sd()`：经 `OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY)`（RAII 守卫关闭 token）、`GetTokenInformation(TokenUser)`（先查长度再以 `usize` 对齐缓冲读取）、`ConvertSidToStringSidW`（`LocalFree` 释放）取当前用户 SID，构造 SDDL `D:(A;;0x00100002;;;<sid>)S:(ML;;NW;;;LW)`（当前用户 `EVENT_MODIFY_STATE|SYNCHRONIZE` + 低完整性标签 no-write-up），经 `ConvertStringSecurityDescriptorToSecurityDescriptorW` 转 SD；`create_named_show_event` 用 `SECURITY_ATTRIBUTES` 传给 `CreateEventW` 并在创建后立即 `LocalFree` 释放 SD（复制入内核对象后不再需要）。任一辅助步骤失败记录 `[IPC] 构造唤醒事件安全描述符失败，回退默认 DACL: ...` 并回退 `CreateEventW(None, ...)`；覆盖高完整性（管理员）首实例创建事件、中完整性（普通权限）第二实例 `ERROR_ACCESS_DENIED` 唤醒路径，不再被迫回退裸 `ShowWindow`。`windows/Cargo.toml` 增加 `Win32_Security_Authorization` 特性（`ConvertStringSecurityDescriptorToSecurityDescriptorW`/`ConvertSidToStringSidW`/`SDDL_REVISION_1` 所在模块）。
- `windows/src/tray.rs`：非档位水位高亮最近档位——新增纯函数 `nearest_step_index(target_ms, steps)`（距离并列取靠前较小档位，与 Android `minByOrNull { abs }` 遍历顺序一致）；`build_menu` 先求 `selected = WATER_TARGET_STEPS_MS.get(nearest_step_index(water_target_ms, &WATER_TARGET_STEPS_MS))`，`CheckMenuItem` 用 `Some(ms) == selected`；不改 `Config`/运行水位实际值语义（不吸附运行值）。
- `windows/src/tray.rs`、`windows/src/app.rs`：托盘对象唯一所有权与退出清理——`install_tray(...) -> bool`（成功 true/失败 false），唯一 `tray` 存入 `TRAY_ICON` 不再 `clone` 返回；新增 `shutdown_tray()` 在主线程取走并 drop 托盘对象（空槽位/重复调用安全），触发平台 `Drop`（`NIM_DELETE`/`DestroyWindow`）；`app.rs` 改用 `tray_ok = tray::install_tray(...)`，`iced::application(...).run()` 返回后（无论 Ok/Err）调用 `tray::shutdown_tray()`，删除旧 `tray_icon` 绑定与 `drop(tray_icon)`。
- `windows/src/tray.rs`：删除 `restore_native_window`/`WindowSearch`/`find_window_for_process` 死路径及不再使用的 `EnumWindows`/`GetWindowTextLengthW`/`IsWindowVisible`/`HWND`/`LPARAM` 导入；`TrayCommand::Restore` 只发送 `Message::ShowWindow`（由 iced 同步可见性并恢复，隐藏窗口一直靠它）；`focus_existing_window` 仅保留为信号通道不可用（旧版本/事件缺失）的第二实例兜底；`refresh_menu` 注释改为“语言/水位切换后按生效状态重建菜单”。修正唤醒事件注释（默认 DACL 在高权限首实例场景会被高完整性标签拒绝，必须显式 DACL + 低完整性标签）。
- 测试：`windows/src/tray.rs` 更新 `show_event_is_openable_and_signalable`；新增 `show_event_security_descriptor_builds_for_current_user`（`low_integrity_user_sd()` 返回非空 SD，用该 SD 创建独立命名事件后 `OpenEventW(EVENT_MODIFY_STATE|SYNCHRONIZE)` 成功并可 `SetEvent`，全程 `CloseHandle`/`LocalFree`）、`nearest_step_ties_and_out_of_range`（`[80,120,160,200,300]` 下 80→0、120→1、150→2、140→1、160→2、600→4、0→0）、`shutdown_tray_is_idempotent_and_safe_when_empty`（空槽位重复调用安全，不创建真实托盘）。
- 文档同步：`docs/ARCHITECTURE.md` 依赖特性清单加入 `Win32_Security_Authorization` 并说明用途、托盘恢复路径/退出清理/最近档位高亮/重复启动显式安全描述符与低完整性标签说明、`tray.rs` 模块摘要；`docs/FEATURES.md` 系统托盘与单实例互斥条目同步；`docs/BUGFIX.md` 追加审计表第 12 行并更新验证数字与未覆盖项。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（246 单测 + 2 集成，0 失败，连续 2 次一致；含新增 3 项 tray 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。真实跨完整性（管理员高完整性首实例 → 普通权限中完整性第二实例）双开实跑与真实托盘图标清理（`NIM_DELETE`/`DestroyWindow`）未在单测中实跑，仅以 SDDL/安全描述符与句柄往返、`shutdown_tray` 幂等/空槽位及静态复核覆盖；未做真机 GUI 点击恢复验证。

### 2027-01-02 · Windows 端逐文件审计（capture）

- `windows/src/capture.rs`：节拍重锚修正——新增 `next_slot_after_send_with_start(slot, gap, started, completed)`：开始发送已迟到超过半帧（`slot_is_late`）时从本次实际发送（`completed.max(started) + gap`）重锚，开始准时才保持 `next_slot_after_send` 语义（仅 `completed > slot + gap` 才按完成时刻重锚）；`send_frames` 保存 `start_late` 供迟到统计（`reanchors` vs `late_*`）与真实重锚共用同一判定。
- `windows/src/capture.rs`：`trim_backlog` 对齐协议 §8.3——删除旧 40 ms 裁剪段及其中自行推进 `timestamp` 的分支，先记录修剪前峰值到 `max_backlog`，再按 `PCM_MAX_QUEUED_FRAMES = 2` 丢弃最旧帧并计 `dropped_samples`，既有 `PendingTsAdvances`/`PendingDiscontinuities` 通过 `after_drain` 按边界兑现，不推进时间戳/序号；`resampled` 单次读入 40 ms 截断保留，`MAX_FRAME_BACKLOG` 注释改为该用途，模块头注释同步为“发送队列上限 2 帧 + 单次读入 40 ms 截断”。
- `windows/src/capture.rs`：DTX/静音恢复首包 `M=1`——`FrameSender` 新增 `dtx_gap_pending`，编码返回 `Ok(0)`（无负载空帧）置位；新增 `ReadOutcome::Silent` 区分显式 `AUDCLNT_BUFFERFLAGS_SILENT`/空指针缓冲与无新数据，静音缓冲跳过编码且 `pcm_buf` 为空时也置位；编码 `Err`、超限、1–2 字节 DTX 静音包均不置位；`should_set_marker(first_packet, discontinuity, gap_jump, after_dtx_gap)`；新增 `note_packet_sent` 仅在 `send_to` Ok 且 `len > 0` 后清除 `dtx_gap_pending`、推进 `seq`/清 `last_send_error_kind`，发送失败保留间隙标记。
- `windows/src/capture.rs`、`windows/src/diag.rs`：分段耗时口径修正——`ReverseStats`/`ReverseSnapshot` 新增 `loops` 及 `avg_loop_us`，发送循环每次迭代 `loops += 1`；`[Reverse] 30s` 的 wait/read 改用循环分母（静音期也计入），encode/send 保持 `frames` 分母；日志文案改为 `均值us(wait/read按循环,encode/send按帧)`，`avg_us` 注释改为 `frames == 0` 按 1 帧算。
- `windows/src/capture.rs`：`wait_for_data` 去掉 `sleep(5ms)` 兜底——`has_frame` 且已到期立即返回（无论有无 capture/timer）；有高精度定时器直接 `wait_until`；无定时器有采集 `c.wait(剩余毫秒至少 1)`；无定时器无采集按精确剩余时长（上限 `WAIT_TIMEOUT_MS`）睡眠；`!has_frame` 仍按采集事件/超时等待，保留 `wait_us` 统计。
- `windows/src/capture.rs`：热路径缓冲预分配——新增 `preallocated_loop_buffers()` 与容量常量：`loopback` 15360（192 kHz 立体声 40 ms 量级）、`resampled` 3840、`pcm_buf` 5760（单次追加 4 帧截断上限 + 已有 2 帧队列）；`clear`/`drain` 保留容量，发送线程热路径不扩容。
- `windows/src/capture.rs`：发送错误日志种类可见——`FrameSender.last_send_error_kind` + `should_log_send_error` 在首错或 `ErrorKind` 变化时经 `defer_logf!` 打印（文案改为“同类错误不重复打印”），发送成功后复位 `None`（恢复后再出错重新打印首条）。
- 测试：`windows/src/capture.rs` 新增 10 项单测——`next_slot_after_send_with_start_reanchors_from_late_start`、`trim_backlog_keeps_two_frames_and_does_not_advance_timestamp`、`trim_backlog_respects_pending_compensation_boundaries`、`dtx_gap_marks_next_real_packet_and_only_sent_packets_consume_seq`、`send_error_log_kind_change_and_success_reset`、`reverse_stats_loop_and_frame_averages_use_separate_denominators`、`wait_for_data_returns_immediately_when_frame_due`、`wait_for_data_sleeps_exact_remaining_without_five_ms_floor`、`wait_for_data_idle_without_capture_waits_timeout`、`preallocated_loop_buffers_cover_hot_path_without_realloc`；更新 `marker_is_set_for_discontinuity_and_long_gaps` 为四参数。
- 文档同步：`docs/ARCHITECTURE.md` 反向采集技术栈/线程职责/关键实现行（节拍重锚、队列 2 帧、DTX/静音 marker、分段统计口径、等待无 5 ms 兜底、发送错误日志）、`docs/FEATURES.md` 反向链路诊断与 DTX 说明、`docs/PROTOCOL_V3_RTP.md` §8.1/§8.3/§8.5 同步开始迟到重锚与 Windows DTX 口径澄清、`docs/BUGFIX.md` 追加审计表第 11 行并更新验证数字与未覆盖项；`docs/PERF_PROFILE.md` 无 `[Reverse]` 四段均值口径描述，无需改动。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（243 单测 + 2 集成，0 失败，连续 2 次一致；含新增 10 项 capture 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。未做真实 WASAPI `AUDCLNT_BUFFERFLAGS_SILENT` 实跑、真实 `send_to` 不同 `ErrorKind` 注入与真实设备 10 ms 节拍验证（相关逻辑由纯函数/状态机单测与静态复核覆盖；`ReadOutcome::Silent` 的新分支无 COM 设备单测）。

### 2027-01-02 · Windows 端逐文件审计（audio）

- `windows/src/audio.rs`：输出流初始化与回收有界化——`AUDIO_INIT_TIMEOUT = 2500 ms`：`build_stream` 接收 `timeout: Option<Duration>` 并把 `Some(remaining)` 传给 `build_output_stream`，`udp2cal-audio` 初始化线程对 `[BufferSize::Fixed, BufferSize::Default]` 两次尝试共用同一 2.5 s 预算（记录 `started`，每轮以 `AUDIO_INIT_TIMEOUT.saturating_sub(started.elapsed())` 为剩余；剩余为 0 直接以初始化超时失败），外层 `recv_timeout` 复用同一常量；每次尝试构建前与 `stream.play()` 前检查 `cancel`，已取消直接返回（不发送 Ok/Err、不 play，已构建流自然 drop）；`Drop for AudioWriter` 改用 `join_thread_bounded(handle, AUDIO_INIT_TIMEOUT, AUDIO_JOIN_POLL=5 ms)`（轮询 `is_finished`，超时 drop detach 并经 `defer_logf!` 记录 `[Audio] 旧输出流线程未在有界等待内退出，已分离`），不再无界 `join`；重建路径旧 `AudioWriter` 置旧 cancel 不影响新线程。
- `windows/src/audio.rs`：设备时钟采样改为“本批写入后累计帧 ↔ 写入后时刻”成对口径——新增 `post_write_clock_ns(playback_ns, need_frames, device_rate)`（`need_frames as u128 * 1_000_000_000 / device_rate.max(1) as u128` 整数换算并饱和到 u64），回调发布 `(total, post_write_clock_ns(clock_ns_value, need_frames, device_rate))`；更新 `device_clock_frames`/`device_clock_ns`/`device_clock_sample`/`device_latency_us` 注释。
- `windows/src/audio.rs`：`Ring::len()` 读取顺序改为 `tail1 → head → pending(flush_to) → tail2`（`tail1 != tail2` 重读），`apply_pending_flush()` 改为 load target → 经 `flushed_tail` 推进 tail（单调不拉回）→ `clear_flush_flag` CAS 清 `FLUSH_NONE`（期间生产者投递新请求时 CAS 失败保留新请求，不覆盖）；新增确定性单测覆盖中间态水位与新请求不被吞。
- `windows/src/audio.rs`：`read_clock_sample` 在字段 Relaxed 读取之后、第二次 `seq.load(SeqCst)` 之前加 `fence(Ordering::Acquire)`（标准 seqlock 读侧，防 ARM64 弱内存序把字段读重排到校验之后）。
- `windows/src/audio.rs`：VB-Cable 设备枚举 panic 隔离——新增 `catch_device_panic`（`catch_unwind` + `AssertUnwindSafe`）、`find_vb_cable_device_inner`/`find_vb_cable_device_guarded`（panic → None，解码线程经 `defer_logf!` 记录后回退默认设备）；`detect_vb_cable`（UI 线程）panic 经 `logf!` 记录并返回 false；`start_audio` 开头设备查找/配置选择整体包一层 `catch_device_panic`，默认设备或配置 panic 映射为 `Err("音频设备枚举异常")` 并 `defer_logf!` 记录，不再击穿调用方线程。
- `windows/src/audio.rs`：注释漂移修正——`device_latency_us` 标明本批写入后口径、`device_clock_*` 标明本批写入后帧+写入后时刻、`StreamShared` 字段数改为 10、启动流前注释改为 `played_frames` 每回调按 `need_frames` 前移（欠载静音同样计入播放头）、`write()` 注明返回值当前调用方未使用、模块头改为常规水位只靠比率且满环 `push_latest` 丢旧与阶跃吸收属防御/会话层机制；`push_latest`/`dropped`/`flush_on_full` 注明为防御路径（`DECODE_LIMIT_MS` 门控下正常播放不可达，正常统计应为 0）。
- 测试：`windows/src/audio.rs` 新增 7 项——`join_thread_bounded_joins_parked_thread_after_unpark`、`join_thread_bounded_times_out_without_blocking`、`len_reads_post_flush_watermark_before_flag_cleared`、`apply_flush_does_not_swallow_newer_request`、`post_write_clock_ns_adds_batch_duration_and_saturates`、`clock_sample_post_write_slope_stays_constant_with_variable_batches`（恒定 48 kHz、首块 1920 后 480/960 交替，新口径斜率精确 48 kHz、旧口径明显偏离）、`catch_device_panic_returns_some_and_isolates_panics`。
- 文档同步：`docs/ARCHITECTURE.md` 回调线程归属改为 `cpal_wasapi_out`（`udp2cal-audio` 仅构建/持有流后 park、有界回收），写入后时钟采样/初始化与 panic 隔离行、flush 顺序与满环防御说明、并发原语表；`docs/PERF_PROFILE.md` 补充线程归属说明；`docs/FEATURES.md` 同步 VB-Cable 检测回退、10 ms 缓冲回退与初始化有界等待；`docs/BUGFIX.md` 追加审计表第 10 行并更新验证数字与未覆盖项。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（233 单测 + 2 集成，0 失败，连续 2 次一致；含新增 7 项 audio 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。真实 WASAPI 初始化/驱动挂起取消窗口、`Drop` 真实流线程超时分离、VB-Cable 真实枚举 panic 与 ARM64 弱内存序未在单测中实跑（VB-Cable 枚举仍为同步无超时，驱动/音频服务挂起时仍可能阻塞），仅静态复核 + 有界 join/flush 顺序/写入后时钟斜率/panic 隔离单测覆盖。

### 2027-01-02 · Windows 端逐文件审计（firewall）

- `windows/src/firewall.rs`：COM 规则枚举遇到无法转换为 `INetFwRule` 的项或 `Name()` 读取失败时，改为将枚举视为不完整并拒绝确认唯一匹配；此前跳过未知项可能漏掉同名阻断规则而错误跳过修复。同步更新 `docs/ARCHITECTURE.md` 的规则匹配边界说明。

- `windows/src/firewall.rs`：移除 `program=`/`service=` 参数的内嵌双引号（改 `program=C:\My App\app.exe` 形式，由 `Command::args` 按 MSVC 规则自动加引号），修复含空格路径（`C:\Program Files\...`、含空格用户名）添加与回滚必被 netsh 判值无效的问题。
- `windows/src/firewall.rs`：`netsh_failure_detail` 改为纯函数 `netsh_failure_detail_from(stderr, stdout, code)`，按 stderr 非空 → stdout 非空（netsh 常把错误写 stdout）→ `exit code N` 取详情；新增 `decode_netsh_bytes`（UTF-8 优先，否则 `GetOEMCP()` + `MultiByteToWideChar` 按 OEM 代码页解码）与可注入代码页的 `decode_with_codepage`（非法字节 lossy 不 panic），中文系统 netsh 输出不再乱码。
- `windows/src/firewall.rs`：`inspect_rules` 增加配对 RAII `ComInitGuard`（`Drop` 调用 `CoUninitialize`），仅 `CoInitializeEx` 返回成功（S_OK/S_FALSE）时创建、`RPC_E_CHANGED_MODE` 或失败不创建；`try_inspect_rules` 结果取出并 drop 守卫后再记录日志/返回，保证 COM 对象先于 `CoUninitialize` 释放；注释改为生产调用位于 `spawn_offline` 新建后台线程、必须自行成对初始化。
- `windows/src/firewall.rs`：`RuleAttrs` 增加 `interface_types`/`edge_traversal`，`read_rule_attrs` 读取 `InterfaceTypes()`/`EdgeTraversal()`；`rule_matches` 要求 `InterfaceTypes` 忽略大小写为 `all` 且未启用边缘遍历；`desired_rule_attrs` 写入 `All`/`false`；`build_add_rule_args` 输出 `interfacetype=any|lan|wireless|ras`（空/All→any，单值 LAN/Wireless/RAS 忽略大小写映射，多值/未知回退 any 并日志说明）与 `edge=yes|no`；新增程序路径规范化 `normalize_program_path`（`GetLongPathNameW` 展开 8.3 短路径/大小写，失败回退原路径，再 Unicode 小写），`program_matches` 与 `desired_rule_attrs` 共用；`windows/Cargo.toml` 增加 `Win32_Storage_FileSystem` 特性。
- `windows/src/firewall.rs`：`verify_added_rule` 复核失败文案改用三语 `error.firewall_verify_detail`（保留 `verify:` 前缀）；`netsh()` 返回 `NetshFailure::{Timeout,Other}`（实现 `Display`），`BoundedWaitError::Timeout`/`KillFailed` 映射 `Timeout`（本地化超时文案，KillFailed 附终止失败原因）、其它 IO 映射 `Other`；`add_firewall_rule` 的 `Timeout` 直接作基础文案、`Other` 才包 `error.firewall_cmd`；`BoundedWaitError` 增加 `KillFailed { timeout, error }`，`wait_bounded` 在 kill 失败时不再调用 `reap`（避免无界 `wait`），kill 成功才回收并返回原 Timeout/Io。
- `windows/src/app.rs`：`run_startup_firewall` 等锁超时改用新增三语 `error.firewall_lock_timeout`（不再复用“进程已终止”的 `error.firewall_timeout`）。`windows/lang/{en-US,zh-CN,ja-JP}.lang` 同步新增 `error.firewall_lock_timeout`（`{secs}`）与 `error.firewall_verify_detail`。
- 测试：`windows/src/firewall.rs` 新增 `netsh_failure_detail_prefers_stderr_then_stdout_then_exit_code`、`decode_with_codepage_decodes_oem_and_invalid_bytes`（CP936 GBK 可测时断言 `[0xD6,0xD0]`→“中”，不可用跳过；UTF-8/非法字节路径始终覆盖）、`normalize_program_path_handles_long_paths_and_case`（不存在路径回退小写、非 ASCII 大小写等价、真实临时文件长路径；本机支持 8.3 时额外断言短名解析一致）、`bounded_wait_kill_failure_skips_reap_and_returns_error`（超时与 exited 出错两条路径 kill 失败均立即返回且 `reap` 未被调用）；更新 `rule_matches_rejects_each_attribute_flip`（新增非 All/空接口类型与 `edge_traversal=true` 翻转）、`netsh_add_args_preserve_rule_attributes`（去引号、`interfacetype`/`edge` 期望、映射表、desired 参数与参数不含裸 `"` 断言）、`add_success_requires_verification_when_delete_failed_or_old_rules_exist`（本地化复核文案断言）。
- 文档同步：`docs/ARCHITECTURE.md` 防火墙规则/超时与并发原语表（有界等待仅覆盖 netsh、COM 同步无超时、规则匹配含 InterfaceTypes/EdgeTraversal、程序路径规范化、新 i18n key、`Win32_Storage_FileSystem` 特性）、`docs/FEATURES.md` 防火墙说明、`docs/BUGFIX.md` 追加审计表第 9 行并为 2026-12-25 防火墙超时行追加 COM 无超时校正注记。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（226 单测 + 2 集成，0 失败，连续 2 次一致；含新增 4 项 firewall 单测）。`protocol` 未改，`cargo test --offline` 132 单测通过。未做真机/实跑 GUI 与真实 `netsh` 含空格路径添加验证；`ComInitGuard` 的 COM 配对、等锁超时文案与 `NetshFailure::Timeout` 不二次包装分支为静态复核 + 纯逻辑/错误类型单测覆盖；8.3 短路径与 CP936 断言按本机能力跳过/执行。

- 验证：Windows `cargo fmt --check`、`cargo test --offline`（271 单测 + 2 集成，0 失败）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets -- -D warnings` 均通过；显式 `x86_64-pc-windows-msvc` 与 `i686-pc-windows-msvc` 的 `cargo check --offline --all-targets --target ...` 均通过。新检查沿用 `rule_confirmed_requires_unique_match_and_complete_enum` 对不完整枚举拒绝确认的覆盖；未对真实防火墙 COM 枚举异常、管理员权限下真实 netsh 添加/回滚进行注入或实机验证。

### 2027-01-02 · Windows 端逐文件审计（net）

- `windows/src/net.rs`：发现应答出口钉定失败回退修正——抽出纯函数 `reconcile_unicast_if(applied, want, set)`（注入 setter 闭包）：期望出口与当前一致不调用 `setsockopt`；钉定失败且当前已钉旧接口时立即尝试解钉 `IP_UNICAST_IF=0`，仅解钉成功才把状态置 `None` 回系统路由，解钉失败保留旧状态并记录仍钉旧接口；`applied=None` 时钉定失败保持 `None`；期望无钉且已钉同样解钉、失败保留。`send_to_pinned` 先按期望出口对账再发送，保留“发送因钉死失败解钉重试一次”，最终重试错误交还调用方；新增 `pin_fail_log`/`send_fail_log` 与 `should_log_limited`（1 次/秒）对设置/解钉失败（含仍钉旧接口说明）与最终发送失败（含目标地址与错误原因）限频记录日志；`pin_fail_log` 经 `pin_outcome_resets_log` 仅在真实成功切换/解钉（`Applied`/`Cleared`）后清零，`Unchanged`（未调用 `setsockopt`）保留原 gate 不清零，避免多网卡交替请求时失败日志突破限频。
- `windows/src/session/mod.rs`、`windows/src/session/audio.rs`：音频初始化解码线程代次隔离——`Session::audio_state` 改为打包 `AtomicU64`（高位代次 + 低 8 位状态，无锁 CAS）；新增 `begin_audio_init`（在 `decode_thread` 锁内清空旧唤醒句柄槽位再递增代次并置 `Pending` 返回新代次，与 `set_decode_thread_if_gen` 的锁内校验写互斥，spawn 失败槽位保持空）、`audio_state_with_gen`（一次读取 `(代次, 状态)`）、`set_audio_state_if_gen`（仅当前代次写状态）、`fail_audio_if_pending_gen`（精确值 CAS：仅打包值恰为 `(generation, Pending)` 时改 `(generation, DeviceFailed)`，代次已变或同代次非 Pending 立即 false、不循环重试）、`fail_audio_if_pending`（仅测试便捷包装：读当前代次为 Pending 时转调）、`is_audio_gen_current`、`set_decode_thread_if_gen`（`decode_thread` 锁内校验代次，旧 worker 不得覆盖新唤醒句柄）；保留仅测试用 `set_audio_state`/`audio_init_generation`/`decode_thread_is_set`。`init_audio_worker` 捕获代次进线程闭包，spawn 失败用 guarded 写，写唤醒句柄失败直接退出；`DecodeCtx` 增加 `audio_gen`，`DecodeCtx::new`/`rebuild_output_if_failed` 状态写入全部带代次校验，`rebuild_output_if_failed` 在每轮重试前（sleep 前/后）与新流打开成功后在 `jitter().reset()` 前复核代次，过期丢弃新流返回 false 且不触碰共享抖动缓冲/估计器/状态；`DecodeCtx::new` 返回后在进入 `ctx.run()` 前复核代次（过期 drop `ctx` 释放输出流退出），`run` 循环顶部代次过期即退出，防止旧 worker 覆盖新状态或双解码线程/双输出流并发；`settle_audio_state`/3 s 等待保持 60×50 ms 上界，超时收尾用读取代次的精确 CAS，失败后重读最新状态（`settle_after_failed_cas`）：Ready→继续运行、失败态→对应 key、更新代次 Pending→返回 None 交新代次自身启动流程判定，不误伤新代次。`rebuild_output_if_failed` 代次过期分支与真实并发时序仅静态/纯函数复核，未新增生产测试分支。
- `windows/src/net.rs`：对端超时释放绑定分支清零 `byte_count`，使同轮及后续 `StatusUpdate` 码率为 0，不再在 `Disconnected` 清码率后写回非零；抽出 `bitrate_kbps`（零字节得 0、零窗口返回 0 防 inf/NaN）。
- 测试：`windows/src/net.rs` 新增 `unicast_if_reconcile_fallback_table`（(applied=None/Some(A)) × (want=None/Some(A)/Some(B)) × setter 成功/失败表测试，含首次失败→解钉成功→`None`、首次失败→解钉失败→保留 `Some(A)`、解钉失败路径）、`limited_log_gate_allows_once_per_second`、`pin_outcome_only_resets_log_gate_on_applied_or_cleared`、`bitrate_kbps_is_zero_after_timeout_reset_and_for_zero_window`、`settle_after_failed_cas_never_times_out_new_generation_pending`；`windows/src/session/tests.rs` 新增 `audio_generation_isolates_stale_worker_state_writes`、`stale_audio_worker_cannot_overwrite_new_generation`、`fail_audio_if_pending_gen_requires_exact_generation_and_pending`、`begin_audio_init_clears_stale_decode_thread_handle`、`decode_thread_handle_only_written_by_current_audio_generation`。
- 文档同步：`docs/ARCHITECTURE.md` 发现回退/发送日志描述与音频初始化代次行、`docs/PROTOCOL_V3_RTP.md` 发现回退一句、`docs/BUGFIX.md` 追加审计表第 8 行并澄清 2027-01-01 发现回退细节、更新验证数字。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（222 单测 + 2 集成，0 失败，连续 2 次一致；含新增 10 项）。`protocol` 未改，`cargo test --offline` 132 单测通过。真实 socket 的 `IP_UNICAST_IF` 行为、`rebuild_output_if_failed` 代次过期退出分支（依赖真实 `AudioWriter` failed 状态）与真实解码线程/WASAPI 并发未在单测中启动，仅静态复核 + 纯逻辑/状态机单测覆盖；`settle_audio_state` 读取后新代次开启的真实竞态窗口由 `settle_after_failed_cas` 纯函数覆盖。

### 2027-01-02 · Windows 端逐文件审计（decoder）

- `windows/src/decoder.rs`：`use audiopus::coder::{Decoder, GenericCtl}`；`OpusDecoder::reset` 不再 `Decoder::new` + `set_complexity` 重建实例，改为 `self.decoder.reset_state()` 原地调用 libopus `OPUS_RESET_STATE`（清空全部解码状态含 Deep PLC 的 LPCNet/PLC 状态，保留之前设置的 `complexity`，无分配）；失败经 `crate::defer_logf!("[Decoder] 重置解码器状态失败: {e}")` 记录（解码线程路径无同步 `logf!`）；无论成功与否无条件将 `last_decoded_celt_only` 置 `None`；更新注释说明 `OPUS_RESET_STATE` 语义。
- `windows/src/decoder.rs`：修正 `decode_fec` 文档——返回 `None` 表示该包未通过 10 ms 帧长校验（未触碰 libopus 状态）或 libopus 解码失败，调用方应自行补 `conceal()`，`conceal()` 也失败才走静音（对应 `session/audio.rs` 的 `fec_n.or_else(|| self.dec.conceal())` 语义，原文误称“连退化 PLC 都失败”）；失败路径清模式记录的说明保持不变。
- 测试：`windows/src/decoder.rs` 新增 4 项单测——`reset_clears_state_and_fec_eligibility_and_can_decode_again`（reset 清模式记录与 libopus 上一包时长、`conceal()` 仍为 480、随后合法 10 ms 包可解码并恢复 FEC 资格）、`compact_dtx_silence_packets_decode_as_one_10ms_frame`（1 字节 `[0x00]`/`[0x40]` 与 2 字节 `[0x40,0x00]` 精简静音包通过 10 ms 门禁，`decode`/`decode_fec` 均返回 480 并推进 10 ms）、`multiframe_10ms_packet_is_rejected_without_touching_decoder`（用 `Repacketizer` 把两帧合法 10 ms 包合并为 code 1 多帧包，断言 `samples_per_frame=480`、`nb_frames=2`、`nb_samples=960`，`decode`/`decode_fec` 返回 `None` 且 `last_packet_duration` 保持 480）、`empty_packet_is_rejected_without_touching_decoder`（空包返回 `None`，libopus 时长与后续 PLC/解码不受影响；模式记录按既有失败路径契约清为未知）。
- 文档同步：`docs/ARCHITECTURE.md` 解码器/FEC 行补充 `reset()` 经 `OPUS_RESET_STATE` 原生重置（保留 Deep PLC complexity）、`decode_fec` 返回 `None` 时的调用方 `conceal` 兜底与空包/多帧包前置拒绝；`docs/BUGFIX.md` 追加审计表第 7 行并更新验证数字。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（212 单测 + 2 集成，0 失败，连续 2 次一致；含新增 4 项 decoder 单测）。未做真机/实跑 GUI 验证；`reset_state()` 失败分支（`defer_logf!` 日志 + 无条件下清模式记录）无注入点，仅静态复核。

### 2027-01-02 · Windows 端逐文件审计（config）

- `windows/src/config.rs`：`set_auto_start` 抽出 `apply_auto_start_transaction`/`apply_auto_start_keys`（可注入配置写入函数），Run 值与配置键 `auto_start` 作为同一事务写入：开启先写 Run 再写配置 1、关闭先删 Run 再写配置 0，任一失败按 `get_raw_value` 快照恢复 Run 与配置旧值（原先缺失则删除），回滚失败仅记日志；内存 `self.auto_start` 仅两项都成功后更新；保留 `error.auto_start_open`/`error.exe_path`/`error.auto_start_write`/`error.auto_start_delete` 本地化错误映射（exe 路径在任何写入前取得）；`create_subkey` 语义不变。
- `windows/src/config.rs`：新增并导出 `pub(crate) fn normalize_listen_ip`（trim；空/非法返回 `None`；合法 IPv4/IPv6 字面量优先且不受 40 字符限制；`localhost` 忽略大小写；≤40 字符多段 `[A-Za-z0-9-]` 主机名且每段不以 `-` 开头/结尾），`sanitize_listen_ip` 改为 `normalize_listen_ip(raw).unwrap_or_else(|| DEFAULT_LISTEN_IP.to_string())`，与启动校验共用同一口径。
- `windows/src/config.rs`：注册表合法设备 ID 分支新增 `sync_device_id_file_if_needed(path, id, file)`，回退文件缺失或与注册表 ID 不同时 best-effort 写入 16 位 hex 回退文件（失败仅 `logf!` 告警，不影响返回 ID），同值时不重写。
- `windows/src/i18n.rs`：新增 `pub fn normalize_code`——trim 后按内嵌语言表精确/主语言前缀匹配（忽略大小写、支持 `-`/`_`）返回规范代码，未知或空白返回空串（跟随系统）；`set_active` 行为不变（未知显式码仍回退系统再英文）。
- `windows/src/config.rs`：抽出 `load_language_from`，`load_language` 与 `Config::load` 读到的 `language` 均经 `i18n::normalize_code` 归一（保存时 `self.language` 已是规范值）。
- `windows/src/app.rs`：`ToggleAutoStart` 记录切换前状态 `previous`，`set_auto_start` 成功后 `persist_config` 若失败则调用 `set_auto_start(previous)` 尽力恢复 Run 值与配置 `auto_start`；回滚失败 `logf!` 记录真实错误并经 `set_notice` 追加/合并 Error（保留 `config_save_failed`）；成功路径保持 `clear_info_notice()`。启动校验改用 `config::normalize_listen_ip`，保留 `notice.ip_empty`，非法值用 `notice.ip_invalid` 提示并展示 trim 后原文。
- `windows/lang/{en-US,zh-CN,ja-JP}.lang`：`notice.ip_invalid` 文案改为涵盖主机名（key 与 `{ip}` 占位符不变）。
- 测试：config 新增 5 项单测（`normalize_listen_ip_matches_start_validation_cases`、`sync_device_id_file_if_needed_backfills_and_detects_write_failure`、`auto_start_transaction_writes_and_clears_run_and_config`、`auto_start_transaction_rolls_back_on_config_write_failure`、`load_language_from_normalizes_registry_value`），i18n 新增 1 项 `normalize_code_returns_canonical_code_or_empty_follow_system`；自启测试使用临时注册表子键并在 Drop 中清理，不触碰真实 `Run`/`Software\UDP2CAL`；三语占位符一致性继续由既有测试覆盖。
- 文档同步：`docs/ARCHITECTURE.md` 配置持久化/关键状态表与多语言章节补充共享监听地址校验、自启同事务回滚、设备 ID 回填与注册表语言归一；`docs/FEATURES.md` 同步界面语言与注册表持久化说明；`docs/BUGFIX.md` 追加审计表第 6 行并更新验证数字。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（208 单测 + 2 集成，0 失败，连续 2 次一致；含新增 6 项 config/i18n 单测）。未做真机/实跑 GUI 验证；`set_auto_start` 真实注册表路径与 app 层回滚链为静态复核，事务回滚通过临时注册表键与可注入配置写入函数覆盖。

### 2027-01-02 · Windows 端逐文件审计（i18n）

- `windows/src/i18n.rs`：`fill` 改为对模板单遍扫描——仅在模板上匹配 `{name}`，命中直接写入参数值且不再扫描值（值里的 `{name}` 不会被后续参数二次替换，同时去掉每参数一次全串 `replace`），未知占位符与未闭合 `{` 原样保留，保留 `debug_assert!(!missing_arg(...))`；`parse` 丢弃空 key 与空 value 条目，使运行时 `t()` 对空译文回退英文/key；新增 `#[cfg(test)] pub(crate) fn embedded_codes()` 返回内嵌语言代码供测试推导语言列表（运行时公开 API 不变）。
- 测试：新增 `lint_lang_text` 静态校验辅助（对重复 key、空值、缺 `=` 报告行号与 key）；新增 6 项单测——`parse_drops_empty_values`、`fill_does_not_rescan_substituted_values`、`fill_keeps_unclosed_and_empty_name_placeholders`、`lint_reports_duplicate_keys_and_empty_values`、`embedded_language_files_have_no_duplicate_keys_or_empty_values`、`every_language_key_is_referenced_in_source`（复用源码扫描，白名单含动态 engine key 与 `language.name`，报出多余死 key）。
- 死 key 清理：三语删除 `error.firewall_rule`（全仓无引用）与 `notice.applying_firewall`（生产不再渲染，仅 `ui.rs` 测试引用）；`windows/src/ui.rs` 测试的 `LANGS` 常量改为 `i18n::embedded_codes()` 推导并移除对已删 key 的断言（生产 UI 逻辑不变）。
- 文档同步：`docs/ARCHITECTURE.md` 多语言章节日志口径改为“日志前缀与诊断细节保持中文；用户可见错误提示按当前语言生成（写入日志时随 UI 语言）”，提示浮层描述删除已删 key 引用；`docs/FEATURES.md` 补充托盘“语言”子菜单与 `HKCU\Software\UDP2CAL\language`；`docs/BUGFIX.md` 追加审计表第 5 行。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过、`cargo clippy --offline --all-targets` 0 警告；`cargo test --offline` 通过（202 单测 + 2 集成，0 失败，连续 2 次一致；含新增 6 项 i18n 测试）；三语 key 集合与占位符一致性由既有单测覆盖。未做真机/实跑 GUI 验证。

### 2027-01-02 · Windows 端逐文件审计（logger）

- `windows/src/logger.rs`：新增实时线程非阻塞延迟日志队列（仅 `ENABLED` debug 构建生效）：固定容量 64 条 `Mutex<VecDeque<String>>` + 丢弃计数 `AtomicU64`，`defer_line` 入队时生成时间戳并用 `try_lock`——拿不到锁或队列满绝不阻塞（满丢最旧、抢锁失败丢新条目并计数）；新增 `defer_logf!` 宏（与 `logf!` 相同的 `ENABLED` 门控，release 编译期零开销、实参不求值且不产生 unused 告警）；`flush_deferred()` 由 UI 线程调用，非阻塞取队列后在锁外逐行写文件并旁路 stderr（与 `write_line` 共用 `emit_line`），丢弃计数 >0 时追加 `[Logger] 延迟日志队列溢出，丢弃 N 条`。
- `windows/src/capture.rs`：反向发送线程 `run_loop` 全调用链（`CaptureState::ensure_capture`/`read_and_resample`、`FrameSender::send_frames`、`open_reverse_socket`、`LoopbackCapture::new_with_format` 各回退分支、线程首尾日志、高精度定时器选择等）26 处 `logf!` 改为 `defer_logf!`，debug 下发送线程不再有同步文件 I/O；`ReverseShared::update_config`（控制面）、`ReverseSender::start` spawn 失败与 `ReverseSender::stop` 超时 3 处非发送线程路径保留 `logf!`，发送逻辑不变。
- `windows/src/app.rs`：`Message::StatusUpdate` 分支在 `is_running` 早退检查之后调用 `crate::logger::flush_deferred()`，由 UI 线程及时落盘实时线程日志（每 30 s 的 `log_periodic_stats` 保留）。
- panic hook 加固：写日志逻辑抽成 `write_panic_line(&Mutex<LogFile>, &str)`——`try_lock` 成功直接写、`Poisoned` 通过 `into_inner()` 仍落盘、`WouldBlock` 每 5 ms 重试最多 10 次（约 50 ms）后放弃文件写入（stderr 仍输出）；保持同线程重入不死锁。
- 轮转失败状态与文案（`Option<File>` 状态机）：`LogFile.file` 改为 `Option<File>` 显式建模句柄有效性；`rotate_with` 区分 `Renamed`/`RenameFailed`/`ReopenFailed`——rename 失败时句柄仍有效，按原地截断实际结果输出“轮转失败，已原地截断日志”或“轮转失败且原地截断也失败，日志仍会增长”并用状态位去抖（成功轮转/恢复后复位，不再每行重复告警）；rename 成功后立即丢弃旧句柄（`file = None`，不再持有备份句柄）再重开主文件，失败则为 `ReopenFailed`（`file = None`、`bytes` 保留原值）；`append_with_reopen` 在 `file.is_none()` 时每次写入先尝试恢复、失败即丢弃本行，绝不写备份文件（修复正常轮转 `bytes < MAX_BYTES` 时后续短行绕过超限判断经旧句柄写入备份的缺陷）；`truncate_in_place_with` 仅当 `file` 为 `Some` 且 rename 失败时调用，截断成功先置 `bytes = 0` 再尝试重开，即使换句柄失败也保留原主文件句柄继续追加并视为截断成功。
- `windows/src/power.rs` 与 `windows/src/session/audio.rs`：消除实时线程调用链剩余同步 `logf!`——`MmcssGuard::acquire` 2 处与 `boost_current_thread` 1 处（发送/解码线程启动时）、`DecodeCtx::new` 3 处与 `rebuild_output_if_failed` 4 处（解码线程）改为 `defer_logf!`；`ProcessPowerGuard::acquire`/`Drop` 主线程 4 处与 `init_audio_worker` 解码线程创建失败 1 处（调用方线程）保留 `logf!`。
- 跨会话/多实例保护：`init()` 增加 `LOG.get().is_some()` 幂等守卫，并在任何 metadata/rename/open 之前以 `OpenOptionsExt::share_mode(0)` 独占打开/创建 `<日志目录>\udp2cal.lock` 并长期持有；打开失败（其他进程/会话已占用）则静默降级为仅 stderr、不设置 `LOG`/`LOG_PATH`，绝不 rename/截断共享日志；锁文件不参与轮转。模块文档修正 `path()` 用途、`LOCALAPPDATA` 缺失回退 `temp_dir()`、截断失败时 2 MiB 上限不成立、实时/发送/解码线程必须使用 `defer_logf!` 的约束。
- 测试：`windows/src/logger.rs` 新增 14 项单测——`reopen_failed_below_max_drops_lines_never_writes_backup_then_recovers`、`truncate_success_with_reopen_failure_report_truncated_and_keeps_old_handle`、`rotate_failure_state_resets_after_successful_rotation`、`truncate_in_place_failure_keeps_counter_and_does_not_touch_backup`、`reopen_failed_recovery_failure_never_writes_stale_handle`、`reopen_failed_recovery_success_writes_new_main_and_resets_counter`、`defer_queue_preserves_order_and_timestamps_then_drains`、`defer_queue_overflow_drops_oldest_and_counts`、`defer_enqueue_never_blocks_when_queue_locked`、`flush_deferred_drains_queue_even_without_log_file`、`instance_lock_is_exclusive_and_released_on_drop`、`panic_log_append_writes_even_when_mutex_poisoned`、`panic_log_append_retries_until_lock_released`、`panic_log_append_gives_up_after_bounded_retries`；全局队列相关测试以测试锁串行化。
- 文档同步：`docs/ARCHITECTURE.md` 日志章节补充 `udp2cal.lock`、`LOCALAPPDATA` 回退、`logf!`/`defer_logf!` 线程约定（发送线程与解码线程调用链）、`Option<File>` 句柄失效状态机与 panic hook 有界重试；`docs/FEATURES.md` 单实例说明补充日志目录独占锁兜底；`docs/BUGFIX.md` 追加审计表第 4 行。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets`（0 警告）；`cargo test --offline` 通过（196 单测 + 2 集成，0 失败，连续 2 次一致；含新增 3 项 `bytes < MAX_BYTES` 下 `ReopenFailed`/截断换句柄失败/状态复位回归）。未在真机/实跑 GUI 验证；`ReopenFailed` 经可注入重开函数单测覆盖，实例锁为同进程双句柄验证（未做跨会话实跑）。

### 2027-01-02 · Windows 端逐文件审计（diag）

- `windows/src/diag.rs`：新增 `StepEvent`（`Trimmed`/`Limited`）与 `has_pending_step_event`/`publish_step_event`/`take_step_event` 握手——未读事件存在时不写字段并返回 `false`，读方读完全部字段后才把事件清为 NONE，避免后到事件覆盖未读事件；事件发布/取走/复位统一由内部 `StepLock` 自旋互斥（`AtomicBool` CAS，无分配不进内核，临界区仅数次原子读写；`has_pending_step_event` 只读无锁 Acquire），避免解码线程与复位并发破坏多原子字段；解码快照改为 `DecodeSnapshot` + seqlock（`DECODE_SEQ` 奇偶序号：写者用 `compare_exchange_weak` CAS 偶→奇获得写者权，成功 `AcqRel`/失败 `Relaxed` 重读、遇奇 `spin_loop`，字段 Relaxed 写，写后偶数 `Release`；读方 Acquire 复核），解码线程与 `reset_session_state` 可并发调用；声卡延迟并入解码快照 `device_ms` 并删除独立静态量；`log_periodic_stats` 对 `LATENCY_MS`/`DRIFT_ADJUST_BITS` 各只加载一次，`[Audio] 延迟` 与 `[Latency]` 两行声卡字段统一取 `decode_snapshot()` 的 `snap.device_ms`，`[Latency]` 改用一致快照、“解码”标签改为“解码+声卡”（`pipe_ms` 为 ring+dev 合并向上取整），`[Step]`/`[RTP] 丢包≈` 文案与实现口径对齐（丢包分子主要是未到达，迟到/重复/溢出不抬高它，旁边计数为累计值）；新增 `reset_session_state` 清零电平/延迟/漂移/FEC/阶跃字段/解码快照并丢弃未消费反向统计窗口，保留进程累计 `RTP_RX_PACKETS`/`RTP_RX_DROPPED`。
- `windows/src/session/audio.rs`：`StepEvent::Trimmed` 的 after 值改为裁剪循环结束、`jb.pull` 之前按同一算法计算的 `occupancy_ms + pipe_ms`（与判据同口径）；限额分支仅在无未读事件时才消费 `take_limited_log()` 节流令牌，删除旧 `STEP_EVENT` 特判；`publish_pipeline_stats` 保持签名不变，内部构造 `DecodeSnapshot`（`du_ppm`/`ff_ppm`/`sigma_ppm` 以 f64 值）调用 `publish_decode_snapshot`，声卡延迟随快照发布，不再单独写原子量。
- `windows/src/session/mod.rs`：`reset_session_state` 由 `reset_to_ready`（`finish_reset` 后）、`check_peer_timeout`（`finish_reset` 后、p2p 锁外）与 `handle_control` 的 `outcome.new_session` 分支（`is_generation_current` 复核后、p2p 锁外）调用，覆盖启动/停止/超时/引擎错误/新绑定与 `forward_ssrc` 变化；`reset_media_timeline` 的调用点均在 p2p 临界区内，不在其中复位。
- `windows/src/app.rs`：`finish_start` 在 `reset_to_ready` 后重置 `last_stats_log`，保证启动后首个 30 s 统计窗口覆盖完整时长；`finish_start` 含注册表写与 VB-Cable 探测，未新增单测（该赋值由静态复核覆盖）。
- `protocol/rtp/jitter.rs`：修正 `expected_packets`/`lost_estimate` 文档（差额主要对应未到达包；重复/迟到/槽满溢出/超窗溢出不抬高差额；重同步重置基准而 `stats.*` 为进程累计）；新增 6 项单测覆盖缺序号、重复包、槽满溢出、超窗溢出、重同步保留累计计数与 `pull_trim` 后占槽/总水位下降。
- 测试：`windows/src/diag.rs` 新增 5 项（事件握手不覆盖、`reset_session_state` 复位且保留 RTP 累计接收、解码快照往返，以及 `decode_snapshot_concurrent_publish_never_tears`、`step_event_concurrent_publish_reset_never_tears` 两项多写者并发无撕裂回归）；`windows/src/session/audio.rs` 的 `[Step]` 裁剪后水位由 `jitter.rs::jb_pull_trim_lowers_occupancy_and_total_water` 在协议层验证（完整 `DecodeCtx` 阶跃路径需 1.5 s 确认窗口且 `StepAbsorber` 状态私有，未单独驱动）。
- 文档同步：`docs/LATENCY_CALIBRATION.md` 示例行改为 `解码+声卡` 并说明 `[Step]` 口径；`docs/PROTOCOL_V3_RTP.md` §7.10.2 同步 Windows 接入点的事件握手/总水位口径；`docs/ARCHITECTURE.md` 同步日志水位分解标签；`docs/BUGFIX.md` 追加审计表第 3 行。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets`（0 警告）；`cargo test --offline` 通过（182 单测 + 2 集成，0 失败）；`protocol` `cargo fmt --check`（退出码 0）、`cargo clippy --offline --all-targets`（0 警告）、`cargo test --offline` 通过（132 单测，0 失败）。未做真机/实跑 GUI 验证。

### 2027-01-02 · Windows 端逐文件审计（hires）

- `windows/src/hires.rs`：`wait_until` 在 `checked_duration_since` 后增加 `remaining.is_zero()` 分支，`deadline == now` 时立即返回，不再多武装一次定时器；`SetWaitableTimerEx` 成功返回后立即复查 `Instant::now() >= deadline`，命中则直接返回该时刻，避免算完剩余时长到武装之间被抢占时负 due 相对武装时刻把抢占延迟叠加到截止时间之后（武装失败回退分支不变）；SAFETY 注释旧参数名 `ptimerstate` 更正为 `lpDueTime`（局部 `due`）。
- `windows/src/capture.rs`：删除 `ReverseSender::stop`/`Drop` 中对反向线程的 `thread().unpark()`（反向线程只经 `HiResTimer::wait_until` 的 `WaitForSingleObject` 与 WASAPI/capture 事件等待，从不 `park`，该调用永不被消费）；`Drop` 注释改为置取消标志后由线程自行退出（发送循环内等待上限约 10 ms，另加 ≤20 ms 发送超时；启动阶段 COM 调用阻塞除外）。
- 测试：`wait_until_never_returns_early` 阈值 2 ms→3 ms、`wait_until_deadline_beyond_wait_cap_is_not_early` 阈值 79 ms→80 ms（对齐“返回时刻 ≥ deadline”契约），新增 `wait_until_now_returns_immediately`。抢占窗口（改动 2）无确定性单测，仅静态复核。
- 文档同步：`docs/BUGFIX.md` 新增审计表第 2 行；`docs/LEGAL.md` `windows-rs` 版本 0.62→0.101（与 `windows/Cargo.toml` 一致）。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets`（0 警告）均通过；`cargo test --offline` 通过（177 单测 + 2 集成，0 失败，含新增 `wait_until_now_returns_immediately`）。

### 2027-01-02 · Windows 端逐文件审计（power）

- `windows/src/power.rs`：`ProcessPowerGuard::acquire` 成功日志改为三分支——`SetThreadExecutionState` 失败但 EcoQoS 关闭成功时不再误报“已保持系统唤醒并关闭 EcoQoS 降频”，改为提示“已关闭 EcoQoS 降频，但未能保持系统唤醒”。
- `ProcessPowerGuard` 增加 `PhantomData<*const ()>` 标记 `!Send`/`!Sync`，并在 EcoQoS 修改前通过 `GetProcessInformation` 保存完整 `PROCESS_POWER_THROTTLING_STATE`；仅清除 `EXECUTION_SPEED` 节流位，Drop 恢复原快照，避免无条件开启节流覆盖既有进程状态。查询或设置失败则保持原策略并告警，不阻断启动。新增 `disabling_execution_speed_preserves_other_process_throttling_bits` 与 `disabling_execution_speed_clears_a_previously_enabled_throttle_bit` 两项纯状态回归测试。
- MMCSS 注册失败仍回退 `THREAD_PRIORITY_HIGHEST`（再失败告警并保持当前优先级）；模块头注释明确 `ProcessPowerGuard` 管电源类 API、`MmcssGuard` 管 MMCSS。调用点与守卫生命周期未变。
- 验证：Windows `cargo fmt --all -- --check`、x64 `cargo check --offline --all-targets`/`cargo clippy --offline --all-targets -- -D warnings` 通过，x64 测试 273 单测 + 2 集成通过；i686 同样通过 273 单测 + 2 集成、check 与 clippy。未在不同 Windows 版本、电源计划或音频硬件上做实机行为验证。
- 文档同步：`docs/ARCHITECTURE.md` 运行时依赖表与关键依赖配置块按 `windows/Cargo.toml` 更新（`windows` 0.62→0.101 及完整 Win32 特性清单，新增 `Win32_Networking_WinSock`/`Win32_System_Com_StructuredStorage`/`Win32_System_IO`；`tray-icon` 0.26→0.29）。
- 验证：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets`、`cargo clippy --offline --all-targets`（0 警告）均通过；`cargo test --offline` 通过（176 单测 + 2 集成，0 失败）。

### 2027-01-01 · 全量依赖升级与剪枝（Rust / Android / 构建脚本）

- Rust（`windows/`、`protocol/`）：`cargo update` 升级 lockfile 全部 semver 兼容版本（tokio 1.55.1、serde 1.0.230、socket2 0.6.7 等，自动移除 proc-macro-error/paste/pin-utils 等过期传递依赖）；`windows` 0.62→0.101、`tray-icon` 0.26→0.29，适配 `IMMDevice::Activate` 所需的 `Win32_System_Com_StructuredStorage` 特性、`BSTR::display()` 替代 `to_string()`、muda `MenuEventHandler` 改用 `Arc`。`cargo machete` 无未使用依赖；`deny.toml` 清空已不再命中的 4 条 advisory ignore，`cargo deny check` 通过。
- Android：AGP 8.7.0→9.5.3（迁移到内置 Kotlin，移除 `org.jetbrains.kotlin.android` 与 `kotlinOptions`，jvmTarget 默认跟随 `compileOptions` 17）、Kotlin/Compose 编译器插件 2.0.20→2.5.0、Gradle wrapper 8.9→9.9.4；Compose BOM 2026.05.00→2026.12.00、activity-compose 1.9.0→1.13.1、lifecycle-runtime-compose 2.8.0→2.11.1、core-ktx 1.16.0→1.20.0；compileSdk/targetSdk 35→37（`compileSdkMinor = 2`）、Build-Tools 35.0.0→37.0.0、`jniLibs.srcDir` 迁移为 `directories`。依赖要求 compileSdk 37.1+，本机新装 `platforms;android-37.2` 与 `build-tools;37.0.0`。移除 lint 中 `NullSafeMutableLiveData` 的临时禁用（AGP 9 已修复该崩溃）。
- 构建脚本与文档：`config.py` 的 compile_sdk/build-tools 常量与 `JDK_MAX_MAJOR` 22→27（Gradle 9.9.4 支持 JDK 17~27），同步 `env.py`/`android.py`/`deps.py` 提示文案与 `docs/BUILD.md` 环境要求；`test_env.py` 更新 JDK 上限用例。
- Python 脚本依赖（`scripts/wifitest/requirements.txt`、`scripts/vbctest/requirements.txt`）：声明为 `>=`/不限定版本，本机已安装 aiortc 1.18.1、qrcode 8.3.1、numpy 2.6.0、sounddevice 0.5.6，均为当前最新，无需改动。
- 验证：Windows `cargo test`（176 单测 + 2 集成）、`protocol` `cargo test`（126 单测）通过；`cargo deny check` 通过；Android `clean assembleDebug testDebugUnitTest`（200 单测）与 `assembleRelease`（含 lintVitalRelease）通过；`python -m pytest scripts/tests -q` 183 项通过。

### 2027-01-01 · 修复多网卡/虚拟网卡/全局 TUN/IPv6 共存下局域网发现偶发失败

- Windows 发现服务：通过 `IP_PKTINFO` + `WSARecvMsg` 获取请求到达的网卡索引，回复时用 `IP_UNICAST_IF` 钉住同一出口，避免多网卡/虚拟网卡/全局 TUN 下回复走错网卡或源地址错误；能力不可用或设置失败时记录日志并回退系统路由。新增 `Win32_Networking_WinSock`/`Win32_System_IO` 依赖特性。
- Android 发现：`WifiNetworkBinder.candidateNetworks()`/`linkProperties()` 提供全部 Wi-Fi 候选与链路属性；按候选逐个绑定 socket，同时发送受限广播与各 IPv4 网段子网定向广播（`directedBroadcastV4`），绑定/发送失败记录告警，候选均失败才回退默认路由；每轮固定 500ms 接收窗口并支持及时取消。
- 发现协议 `DISCOVER_REQ`/`DISCOVER_REPLY` 线格式不变，新旧端互通；IPv6 仅规避干扰，不新增纯 IPv6 发现。
- 验证：Windows `cargo test --offline`（176 单测 + 2 集成）通过，本机多网卡 + `xray_tun` 环境真实广播回环验证通过（`ifindex=18`，回复源地址 `10.10.10.96`）；Android `:app:testDebugUnitTest --offline` 通过（未做真机实网验证）。

### 2027-01-01 · Android 首页启停拨动开关、胶囊字体边距统一与刷新胶囊常驻

- 首页「启动服务」通栏按钮改为与高级设置「1kHz 测试音」同款 `SettingSwitchRow`：标题固定「启动服务」，开关状态绑定服务运行状态，运行中标题用 `primary` 色，目标非法且未运行时整行禁用；开启仍走 `onUserRetry()` + `onStart()`，关闭调用 `onStop()`。
- 首页三处胶囊（设备胶囊、刷新胶囊、提示条）字体统一 `labelLarge`（设备 IP 同字号、72% 透明度），水平内边距统一 24dp（与 `SettingsCard` 内容左对齐），图标/文字间距 6dp，内容垂直居中；刷新胶囊的图标/进度圈移至文字右侧，使三处胶囊文字与卡片内「启动服务」左边缘对齐（设备胶囊额外补 8dp 抵消 `FilterChip` 内置 16dp 水平内边距）。
- 修复设备胶囊出现后刷新按钮消失：刷新胶囊保持在设备胶囊下方（设备胶囊在上，刷新胶囊另起一行）；无设备时只显示刷新胶囊；扫描中显示进度圈并禁用，服务运行中禁用点击。
- 验证：Android `:app:compileDebugKotlin --offline` 与 `:app:testDebugUnitTest --offline` 通过（未做真机视觉验证）。

### 2027-01-01 · Android 首页胶囊样式统一与提示条位置调整

- 首页接收端设备胶囊与「刷新」按钮统一为 40dp 高、`RoundedCornerShape(50)` 胶囊形、20dp 水平内边距。
- 首页提示条改为与刷新胶囊一致的胶囊形（40dp 最小高度、胶囊圆角、`labelLarge` 文案、`secondaryContainer` / 错误态 `errorContainer`）。
- 提示条移至「目标设备」卡片与接收端胶囊（无结果时为刷新按钮）之间，不再显示在刷新按钮下方。
- 验证：Android `:app:compileDebugKotlin --offline` 与 `:app:testDebugUnitTest --offline` 通过（未做真机视觉验证）。

### 2026-12-29 · Android 首页自动发现胶囊列表，移除自动发现按钮与息屏挂机

- 目标设备卡片底部仅保留通栏「启动/停止服务」按钮；移除「自动发现」按钮与「息屏挂机」功能（黑屏覆盖层、`FLAG_KEEP_SCREEN_ON` 常亮与系统栏隐藏逻辑、退出提示文案）。
- 首页打开/回到前台后自动扫描局域网接收端，停留在首页期间每约 4 秒重扫一次（服务运行中、应用退后台或打开高级设置覆盖层时暂停）；扫描结果直接列在目标设备卡片下方，每个接收端一个胶囊（设备名 + IP:端口，`FilterChip`，按当前目标 IP/端口高亮选中，点击填入目标并写入 `Prefs`）；服务运行中禁用胶囊点击；无结果时显示胶囊形「刷新」按钮，点击立即重扫。
- 移除发现弹窗及不再使用的三语文案（`action_auto_discover`、`action_standby`、`standby_exit_hint`、`action_searching`、`action_select`、`discover_searching`、`discover_not_found`、`discover_found`、`device_title`、`action_cancel`、`battery_title`、`battery_desc`），新增 `action_refresh`；`DiscoveryManager.discoverServers()` 不再吞掉协程取消。
- 首页「息屏保持连接」电池优化白名单引导卡片移除，改为启动时在录音/通知权限之后自动申请系统「忽略电池优化」确认（`ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`，ROM 拦截时退回电池优化设置列表页），每次进程仅请求一次。
- 验证：Android `:app:testDebugUnitTest --offline` 通过（未做真机视觉验证）。

### 2026-12-29 · Android 采集设置卡片移入高级设置

- 首页“采集设置”卡片（麦克风音源、预期延迟两个滑块）移至高级设置，位于运行时状态区（“Opus 编码状态”及其下方的“反向串流”状态）之后、“编码参数”之前，未运行时也始终可见；首页仅保留目标设备卡片、提示条与息屏断流引导。写入的 Prefs 键与业务逻辑不变。
- 移除首页目标设备卡片顶部的“目标设备”分区标题（IP/端口输入框直接位于卡片顶部），删除不再使用的 `target_title` 三语文案。
- 主题配色：页面背景与 `surface` 改为纯黑 `#000000`，卡片/浮层底色（`surfaceContainer*` 层级）改为中性深灰 `#141414`–`#333333`，文字与强调色不变。
- 主页面去掉顶栏：服务运行状态移到左下角，高级设置入口改为右下角齿轮图标按钮（不再显示文字，无障碍描述仍用 `action_advanced`）。

### 2026-12-28 · 修复 Android 17 反向音频无声（AudioTrack 起播阈值死锁，#4）

- `AudioPlayer.tryCreateTrack()` 在 `build()` 后、`play()` 前，对 API 31+ 调用 `setStartThresholdInFrames(startThresholdFramesFor(bufSize / 4))`（1 个 Opus 帧 = 480 帧 = 10 ms，并钳到本次请求缓冲帧数内；返回错误码或抛异常都仅警告，不阻止建轨）。
- 根因：Android 17 在 BT A2DP 等路由下把请求的 2 帧缓冲（960 帧）扩大分配为 245 ms（11760 帧），默认起播阈值随之等于 11760 帧；解码侧按 `DECODE_LIMIT_MS=40` 节流、最多写入约 49 ms（2375 帧）即永久 `Wait`，AudioTrack 等不到起播阈值，播放头停在 0，约 0.4 s 后 `BUFFER TIMEOUT` / `CBLK_DISABLED` 与 `flush()` 循环，反向完全无声。显式阈值降到 1 帧后，首帧（重采样后约 455 帧）不足阈值、第二帧累计约 935 帧即起播（~20 ms，首帧后 `pipeMs=9ms ≤ PLC_LEAD_MS` 保证会写第二帧），播放头前进、解码侧恢复生产，死锁解除；稳态缓冲深度仍由 `DECODE_LIMIT_MS` 约束。
- 单测：`AudioPlayerHeadTest.startThreshold_fitsRequestedBuffer_andBelowDecodeCeiling`、`startThresholdFor_clampsToRequestedBuffer`（守护阈值/钳位约束，不含 AudioTrack 运行时调用）；`docs/BUGFIX.md`、`PROTOCOL_V3_RTP.md`、`ARCHITECTURE.md` 同步声卡起播阈值说明。
- 验证：Android `:app:testDebugUnitTest --offline` 通过（未做 Android 17 真机验证）。

### 2026-12-26 · Android 英文文案微调

- 英文界面 `opus_status_title` 由 “Opus encoding status” 精简为 “Opus status”。

### 2026-12-26 · Android 全部滑块改为松手提交

- `ValueSlider` / `StepSlider` 调用约定统一为：拖动过程 `onValueChange` 只更新本地预览状态（滑块位置与数值文字），松手 `onValueChangeFinished` 才写 `Prefs` / 下发服务；提交前对比当前 Prefs 值，未变化不重复写入。
- 覆盖主页麦克风音源、预期延迟，以及高级设置编码复杂度、带宽、码率、预期丢包率（语言滑块原本已如此）；拖动过程不再反复写配置或触发 `setReverseWaterTargetMs`。
- 文档：`UiCommon.kt` 注释与 `docs/ARCHITECTURE.md` 同步约定。

---

### 2026-12-26 · Android 主页目标卡片精简、高级设置覆盖层与语言热切换

- 顶栏统一：主页服务状态、右上“高级设置”与高级设置页“← 返回”统一为 `titleMedium` 字号；高级设置顶栏不再显示“高级设置”标题，仅保留返回按钮。
- 高级设置改为覆盖层：`MainActivity` 始终保留主页组合，`AnimatedVisibility` 自右侧滑入覆盖主页、返回时向右滑出；点击事件由覆盖层消费，不再穿透主页。返回后主页按钮状态、提示条与滚动位置不再重建刷新。
- 语言热切换：`AppLocale.forLanguage()` 基于应用系统配置生成 `ContextThemeWrapper`，`CompositionLocalProvider` 同步提供 `LocalContext` / `LocalConfiguration` / `LocalResources`；切换语言不再调用 `recreate()`，开始采集时调整语言也不会闪动，覆盖层与主页原位保留（Service 通知仍经 `refreshNotification()` 更新）。高级设置「语言」标题移回卡片内滑块标签，与其他设置卡片一致。
- 目标设备卡片：移除顶部地址显示与“手动输入/收起”切换；目标 IP 与端口输入框改为常驻卡片顶部，左右等宽的“自动发现/息屏挂机”与“启动/停止服务”按钮放在输入框下方；删除不再使用的 `target_none` / `action_manual_input` / `action_collapse` 三语文案。
- 验证：Android `:app:testDebugUnitTest --offline` 通过；`build.bat android --abi arm64-v8a --debug` 构建成功（未做真机视觉验证）。

---

### 2026-12-26 · Android 主页控制区改版与主题统一

- 主页移除顶部主操作卡片（原巨型圆形按钮/呼吸环及后续横向控制面板均不再保留），首屏直接进入目标设备分区。
- 顶栏 `UDP2CAL` 文字替换为三态服务指示灯（`ServiceStatusIndicator`）：未运行为中性灰圆点 + “服务未运行”，连接中为青蓝进度环 + “正在连接…”，已连接为薄荷绿圆点 + “服务运行中”；颜色 220ms 过渡。
- 目标设备卡片底部按钮左右等宽拆分（48dp 高、16dp 圆角）：左侧 Tonal 按钮未连接时为“自动发现”（搜索中显示“搜索中…”并禁用，运行中禁用），已连接时变为“息屏挂机”；右侧主按钮未运行时为“启动服务”（`play_arrow` 主色），运行中变为“停止服务”（`stop`，暗红 `errorContainer` + 浅红 `onErrorContainer`），目标无效或搜索中禁用。
- 三语更新 `action_start/stop` 为“启动服务/停止服务”（日文 サービス開始/サービス停止）、`status_*` 为服务状态文案。
- `Theme.kt` 统一深色色板（背景 `#0E1412`、卡片 `#1C2521`/`#252F2A`、主色 `#75E6B5`、`onPrimary #123A2C`、青蓝容器 `#08718A`、`errorContainer #542E32`）与形状标度（卡片 `large=24dp` / 主控卡 `extraLarge=28dp` / 内部控件 `medium=16dp`）。
- 首页与高级设置统一设计：`SettingsCard` 内边距 24/20dp、元素间距 16dp、`SectionTitle` 上间距加大形成 24–32dp 分区间距；高级设置标题色改为 primary、各卡片移除不一致的 spacing 覆盖、关于卡片内边距 24dp；首页输入框与次要按钮统一 16dp 圆角，提示条/设备行使用 16dp 圆角。
- 验证：Android `:app:testDebugUnitTest --offline` 通过；`build.bat android --abi arm64-v8a --debug` 构建成功（未做真机视觉截图验证）。

---

### 2026-12-26 · 构建脚本优化：Gradle 缓存自愈

- `scripts/udp2cal/deps.py` 新增 Gradle transform 缓存自愈：`gradle_transform_roots` / `corrupt_transform_entries` / `remove_gradle_transform_entries` / `heal_gradle_transforms` / `metadata_failure_entries`。构建前清理缺失或空 `metadata.bin` 的损坏条目（跳过 60 s 内刚写入的条目以免并发误删）；命中报错 `Could not read workspace metadata from ...metadata.bin` 时仅清理报错路径下位于本机 transform 缓存根目录内的条目，并停止 daemon 后重试一次。
- `scripts/udp2cal/android.py`：构建前自愈损坏缓存并按需 `gradlew --stop` 重启 daemon；Gradle 调用抽成 `_run_gradle_build`（首次失败时解析缓存损坏路径并自动重试一次）；`_gradle_env` 只构造一次（依赖安装与正式构建共用，避免重复解析 JDK/SDK/代理）。
- 验证：`python -m pytest scripts/tests -q` 全部通过（新增 Gradle 缓存检测/清理/失败重试用例）；`build.bat android --abi arm64-v8a --debug` 构建成功。

---

### 2026-12-26 · Android 文案去重与语言卡片分区标题

- Android 高级设置与首页三语（zh/en/ja）移除中英重复表述：编码复杂度不再附 `(Complexity)`、麦克风音源不再附 `(Mic Source)`、音频带宽不再附 `(Bandwidth)`、码率不再附 `(Bitrate)`；日文 `settings_complexity/mic_source/bandwidth/bitrate` 同步去掉括号英文。
- DTX/VBR/FEC 及其约束与运行时码率模式改为纯本地化表述：中文为“静音时不发送 / 动态码率 / 动态码率约束 / 前向纠错”（状态卡“码率模式：固定码率 / 动态·约束 / 动态码率”），英文为 “Do not send when silent / Dynamic bitrate / Dynamic bitrate constraint / Forward error correction” 与 “Bitrate mode / Constant bitrate / Dynamic (constrained) / Dynamic bitrate”，日文为“無音時は送信しない / 可変ビットレート / 可変ビットレート制約 / 前方誤り訂正”与“ビットレートモード / 固定ビットレート / 可変・制約付き / 可変ビットレート”。
- 音源状态文案同步去掉重复英文常量：`source_raw_unprocessed`（原始直出 / Raw / 未加工）与 `source_voice_recognition`（语音识别 / Voice recognition / 音声認識）；日文 `mic_raw` 由 `Raw` 改为“未加工”。
- 语言设置分区补上卡片上方的 `SectionTitle`（与编码参数、关于等分区一致），卡片内滑块不再重复显示“语言”标签。
- 验证：`android/` `:app:testDebugUnitTest --offline` 通过。

---

### 2026-12-25 · 全仓审计修复与安全/健壮性加固

本轮为全仓审计后的统一修复（未改变协议版本，仍为 v3；不兼容旧行为之处已在协议规范同步）。

### 协议与同步

- 抖动缓冲尾部洞 hold 引入 `HoldState::Active{left,credit}`/`TimedOut{credit}`：保留已输出 hold 帧计数，恢复时按 `min(credit,gap_frames)` 抵扣时间线并失效被跳过槽位，跳过 hold 后落在真实包上直接消费，`pull_trim` 每推进一帧消耗一帧 credit；重同步阈值改为样本精确比较（`RESYNC_GAP_SAMPLES=9600`，严格 `>`）；`water_ms()` 在未 started/刚 reset 时返回 0；`seq_realign` 仅统计真实断点；`StepAbsorber` 限额分支不清 `over_since`，`take_limited_log()` 按 60 s 节流；阶跃裁剪两端增加欠载/PLC 后 1500 ms 恢复期门控。
- 漂移限速按真实 `dt_ms/FRAME_MS` 缩放（去掉 `max(1.0)`）；设备钟估计器新增 `RATE_OBS_GAP_RESET_S=3.0`，观测间隔超 3 s 整窗 reset 并重建基准。
- 重采样器 `RESAMPLE_CUTOFF=0.5`、`RESAMPLE_BETA=6.0`，抽头按最坏比率动态扩展（44.1→48 48 抽头、48→44.1 54、96→48 96、192→48 194、384→48 386 等），降采样截止按最坏比率量化；`max_output_frames(frames)` 按次紧上界，JNI `rsProcess` 校验 `frames<=4096` 并按本次帧数计算容量。
- JNI 句柄改为类型化全局注册表（单调正 `jlong` ID、非零不复用、按类型校验；destroy 原子摘除幂等，在途持 `Arc`）；Kotlin `close()` 用 `AtomicLong.getAndSet(0)`；读入口按协议上限先拒绝后分配；`read_device_id` 要求精确 8 字节；`ConnectPayload/ConnectAckPayload.encode()` 返回 `ByteArray?` 并复用 `validate()`；`jbPull/pullTrim/peek` 要求输出 ≥1275，不足返回 WAIT/0 不消费。
- DTX 口径统一为“libopus 静音返回 1–2 字节精简静音帧，按正常 RTP 发送并占号；编码返回 0 或策略不发才不占号”；Android 设置 `fec=2` 哨兵在 `opus_jni.c` 的 `normalize_fec_config` 归一化后传 `OPUS_SET_INBAND_FEC`。

### Windows 接收端 / 控制面 / 发现 / 防火墙

- 解码：`decode/conceal/decode_fec` 输出只给 480 样本；调用前校验帧样本数恰 480（拒绝 2.5/5/20/40 ms）；`ring_ms`/`pipe_ms` 改用 `frames_to_ms_ceil` 向上取整；`WaterSnapshot` 在 `jb.pull` 前同一时刻取快照；设备延迟改“写入后”口径（`buffered_before + need_frames + stream_latency`），`audible = played_after - device_latency_post`，`LATENCY_MS = now - arrival(audible_ts)` 不再叠加声卡延迟，无采样时跳过 `LATENCY_MS` 更新保持旧值；设备时钟采样 seqlock 成对发布；FEC 前瞻/trim 解码移出 jitter 锁，trim 解码失败补 `conceal`；`Pull::Wait` 兜底轮询 4→20 ms；`underrun` 仅活跃播放时累计；`FEC_FRAMES` 仅统计真实 LBRR 且解码成功、上一包非 CELT-only 的帧；`decode` 失败、`decode_fec` 失败或 PLC 之后上一包模式记为未知，保守不计 FEC，直到下一次成功解码恢复。
- 发送：`next_slot_after_send` 仅当发送完成跨过整周期（`completed > slot + gap`）才重锚，否则保持 10 ms 网格；`PendingDiscontinuities` 按帧边界兑现 `DATA_DISCONTINUITY`（静音段同样记录）；`LoopbackCapture` 在 `SetEventHandle` 失败时用无 `EVENTCALLBACK` flags 重建 client；采集侧 `endpoint_switch_detected`/连续读错不重置 `last_frame_at`；`ReverseSender::stop` 2.5 s 有界等待后分离、`Drop` 仅置取消标志不 join；`RestartQueue` 合并最新重启请求并以 `generation/restart_epoch` 丢弃过期任务，仅 `worker_active` 为真时 `pending` 才算在途，线程创建失败/worker 缺席留下的孤立 `pending` 由 1 Hz 保活经 `reverse_restart_orphan_for` 识别并重新调度；`stop_before_generation` 区分新会话；CONNECT 参数变更限流（突发 4、稳定 2/s，超限整包丢弃），不变保活不限流；非单播/端口 0 源拒绝，反向目标由同一单播源派生。
- 发现：移除 Windows 周期 `DISCOVER_REPLY` 广播线程，仅保留 44043 常驻监听单播应答；处理顺序改为源校验→控制头→请求校验→running/Busy→按源令牌（1024 项/TTL 5 s/表满淘汰最旧，去 30 s 周期清理）→全进程 64 次/秒上限；Android 校验回复源端口 44043 与设备 ID 非零；底栏 `footer.broadcasting` 改名 `footer.discoverable`（可被发现）。
- 接收循环：主/发现 UDP 接收缓冲 65535；`classify_udp_recv_error`（EMSGSIZE/中断不睡、CONNRESET 10 ms、其它 50 ms）；500 ms `StatusUpdate` 覆盖所有路径，仅 accepted/reset RTP 唤醒解码线程，无包推 0 码率/当前电平。
- 控制面/启动：音频初始化 3 s 超时 `Pending→DeviceFailed` 原子 CAS（不覆盖 Ready）；单实例 `ERROR_ACCESS_DENIED` 按已有实例唤醒且判定在 logger/i18n 之前；防火墙检查/添加/恢复移到 UI 外（`spawn_offline`+`FirewallGate`+`FIREWALL_LOCK`，pending 锁输入、12 s 超时、保留托盘降级告警、拆分 `PersistentNotices`）；`firewall::rule_matches` 补 `remote_ports` 不限与 `service` 为空，增删前快照回滚并 `verify_added_rule` 复核；`Config::save` 事务回滚；`set_auto_start` 用 `create_subkey` 后更新内存；`listen_ip` 经 `sanitize_listen_ip`（先判 IP 字面量：合法 IPv6 最长 45 字符含内嵌 IPv4 不受主机名限制；仅非 IP 才套 ≤40 字符多段 `[A-Za-z0-9-]` 主机名限制，非法回退 `0.0.0.0`）；设备 ID 兼容 REG_QWORD/DWORD/BIG_ENDIAN/BINARY(8)/SZ/EXPAND_SZ 并回退文件 `%LOCALAPPDATA%\UDP2CAL\device_id`（通用字符串仅 `0x` 前缀或含 `a-f/A-F` 按 hex，16 位纯数字仍按十进制；回退文件严格 16 位 hex）。
- 防火墙超时/提示合并：`firewall.rs` 所有 `netsh` 调用有界执行（`NETSH_TIMEOUT=6 s`，每 25 ms `try_wait`，超时 kill+wait 返回 `error.firewall_timeout`）；后台等 `FIREWALL_LOCK` 改 `try_lock` 轮询最长 `FIREWALL_LOCK_WAIT=10 s`（短于 12 s pending），超时返回 `FirewallOutcome::Busy`（Start 清 pending、推进代次、回退 gate 端口、显示 `notice.start_timeout` 可重试；启动路径返回 `error.firewall_timeout` 写入持续告警）；持锁 `add_firewall_rule` 返回后释放前按 `FirewallGate` 复核（`stale_correction`/`reconcile_stale_firewall`），过期最多一次收敛到当前有效端口/回退旧端口。新增 `NoticeContent::Combined`（按当前语言渲染，同类模板 key 或相同 Raw 文本去重，旧 Error 遇新 Error 合并保留，Info 不覆盖未解决 Error），`persist_config` 成功定向清 `notice.config_save_failed`，`finish_start`/`PortChangeFailed`/`start_interrupted`/`start_timeout` 均走合并写入。三语移除未使用的旧托盘合并提示键（保留 `notice.firewall_and_tray_failed`）、新增 `error.firewall_timeout`；`tray.rs` 注释改为“Android 首页 → 采集设置”。
- UI：pending 期间后台静默应用防火墙规则，不再闪现 `notice.applying_firewall` 浮层，统计卡区域只在有 Error 时显示浮层（成功无提示，失败后显示失败弹窗）；恢复原版字号/间距/卡片内边距（tagline 20px、状态 11px、顶行间距 8px/固定 26px、卡片 padding 10、按钮高 34/字号 16、底栏 10px）与 6px 提示间隔，移除常驻预留提示行（基础列总高约 259.4px，余量 2.6px）；提示改为覆盖统计卡区域的非交互浮层（宽 292、固定高 75.2 与统计卡同高，有提示时基础列以 75.2px 等高空位替换统计卡避免透出旧数字/进度条；≤4 行垂直居中、超过 4 行保持同高并在卡片内滚动且不裁切，不遮挡顶行/地址输入卡/按钮/底栏）；P2P 状态迁移到底栏右侧（占用/可被发现/已静音，已连接显示反向状态），顶行只保留 tagline + 连接状态 + VB-Cable；字符宽度估算器按 Microsoft YaHei 实测 advance 向上取整 0.01em 校准（去掉旧版全局保守系数，正常三语不触发省略）；显式补全破折号/弯引号/版权/数学符号表（`—` 1.10、`“”‘’` 1.02 等），未列出非宽字符回退提高到 1.15em，折行估算再留 2% 宽度余量并对非滚动内容区/卡片 `clip(true)` 兜底；删除未渲染的死 key `status.p2p_idle`；修复实机反馈的空行/拥挤/字号过小问题；新增 `notice.applying_firewall/start_timeout/start_interrupted/firewall_and_tray_failed/firewall_and_config_save_failed` 与 `error.firewall_timeout`；连接态改由 `p2p.is_busy()` 驱动；`UDP2CAL_AUTOSTART=1` 直接运行；`LATENCY_MS` 口径与 `diag.rs` 注释同步。

### Android

- 反向链路：`reverseUnavailable` 自愈状态（不写全局 `errorRes`），2 s 冷却重建/重启；解码帧长不符返回 -1 按 PLC；`ReverseLink` 停机 join 纳入 `jobs()`，`DeferredStopper` 排空；阶跃裁剪增加 1500 ms 欠载恢复门控；新增进程级共享 `AudioRouteController`（活跃 owner 引用计数、仅首个语音 owner 捕获应用外原始 `AudioManager.mode`/speakerphone 基线、后续复用基线、仅最后 owner 释放且当前路由仍等于控制器最后设置值才恢复），`AudioPlayer` 不再各自保存/恢复全局路由快照，旧 play 协程延后 `stop()` 只释放自身 owner，不破坏新会话 `VOICE_COMMUNICATION`/听筒/AEC 路由且不残留 `IN_COMMUNICATION`。
- 生命周期/并发：`ForegroundGate`/`ShutdownGate`/`createSupervisedScope`/`guardedLoop`/`stopExecutor`/`WifiRecoveryState`（parked、500 ms→5 s 退避、仅新 onAvailable 立即重试）/`SenderSessionGuard`/`resolveHostBlocking` 3 s 可中断/`TxFrameState`/`connectOpusFlags`/`buildConnectPayloadFor`/`AudioPlayer` 创建即 `play()` 与播放头回绕纯函数/`HomeNoticeState` 3 s 通知与显式重试/`normalizeTargetPortInput` 失焦回写/`Prefs` 统一钳制/`AppLocale` 缓存/`SettingSwitchRow` 整行/语言滑块松手单次提交/`onStartCommand` 失败回滚；`requestLinkRestartLocked` 把重启决策、`pendingRestart`/`restartPending` 写入、取消 `captureJob`、取消恢复退避定时器放入同一 `lifecycleLock` 临界区，锁内若 `captureJob == null && hasNewCapture && activeParams != null` 直接 `doStartCapture`，`cancelRecoveryRetryLocked` 仅在确实排队或直接启动后调用，`onWifiLost` 保留 `PARK_WAIT`；`MainActivity` 用 `startService`，`ForegroundGate.onStartCommand` 在会话已结束/被撤销时直接 `Ended`、不调用 `startForeground`，由 `runServiceStartCommand` 执行 `stopSelf(startId)`（未来若改用 `startForegroundService` 须先满足 5 s 契约再停）；`ReverseLink` 新增 `sessionLock`（锁序 `sessionLock → linkLock`），`startSession` 代次递增与 `stop(expectedGeneration)` 的“代次校验+取消 playJob+清缓冲+状态”同临界区，`applyRemoteSsrc`/`resetSession` 捕获进入时代次，代次变化则丢弃后续动作。
- JNI：`opus_jni.c` ctl 返回值逐个检查（DRED OFF 容忍 `OPUS_UNIMPLEMENTED`）、null 参数检查、`normalize_fec_config`、解码器帧长不符 -1；三语 `settings_dtx` 文案改为“静音时发送精简静音帧”。
- 默认参数：编码复杂度 3、码率 128 kbps（见同日本轮“Android 设置界面精简与默认编码参数调整”记录）。

### 构建 / 工具链

- `build.bat win` 默认在 `windows/Cargo.lock` 存在时传 `--locked`（`--no-locked` 关闭）；显式清除外部 `CARGO_TARGET_DIR`；`--java-home/--sdk-dir` 支持相对路径，`local.properties` `sdk.dir` 绝对化并合并重复键，空/纯空白 `sdk.dir` 视为缺失（`read_sdk_dir` 归一为 `None`），`_check_projects` 用 `is_valid_sdk` 判定；`--proxy` 默认 direct 并校验 host/port；`doctor` 新增 `--proxy/--mirror`，`doctor --fix` 检查 `ensure_local_properties()` 返回值，失败计入未解决并返回非 0；`find_apk` 仅查直接文件并优先 `app-<type>.apk`；`build.bat` 恢复控制台代码页、`--version` 显示 1.5.4；图标/编译失败强制失败；`build.rs` 监视 `build.rs`/`icon.png`/`lang`；跨进程文件锁与原子写；`opus.py` 缓存目录创建失败（`OSError`/`FileExistsError`）记录错误并返回失败，不再抛异常堆栈。
- Gradle `cargoBuild*` 已声明 `inputs`/`outputs`（增量 UP-TO-DATE）。
- `tools/probe` 严格参数校验与非法输入退出码/JSON 合法输出；`measure.ps1`/`analyze.ps1` 参数化、CSV 校验与清理；`measure.ps1` 新增 `Invoke-Native`（PS 5.1 下临时 `ErrorActionPreference=Continue` 捕获 stdout/stderr 并显式检查 `$LASTEXITCODE`），`-Adb`/`-Probe`/`-LocalDir` 相对路径统一 `Resolve-Path` 绝对化，`CSV=` 始终输出绝对路径。
- `scripts/wifitest` 安全加固：`--host/--ip/--stun-host`、TUN/回环/198.18/100.64 排除、有效会话 token、JS 字面量注入、Windows 独占绑定、默认 0.0.0.0 无鉴权提示、`start.bat` Python ≥3.8 与退出码透传；WS 空闲超时或收到客户端 Close 后立即发送 FIN 并释放槽位（约 1× `WS_IDLE_TIMEOUT_S`，此前约 2×）；任意 `Transfer-Encoding`（含 chunked）返回 400 + `Connection: close`，重复/冲突 `Content-Length` 返回 400 且必须匹配 `^[0-9]+$`（拒绝 `+N`/`2_1`/负数）；排空预算 `DRAIN_MAX_BYTES = MAX_BODY_BYTES = 1 MiB`（单次 recv 64 KiB、时间上限 75 ms）；连接超限拒绝改为固定拒绝工作池 `REJECT_WORKERS = 4` + 有界队列 `REJECT_QUEUE_SIZE = 64`，队列满/关闭中由 accept 线程短超时直接发 503 并关闭，不再每连接新建线程；WS/会话/连接/请求体上限与 30 s 超时。

### 验证

- `protocol/`：`cargo test --offline` 126 项；`--features jni` 139 项。
- `windows/`：`cargo test --offline` 174 单测 + 2 集成。
- `android/`：`:app:testDebugUnitTest --offline` 193 项。
- Python：`python -m pytest scripts/tests -q` 175 项；`scripts/wifitest/test_app.py` 28 项；`tools/probe` `cargo test` 13 项。
- 未执行：Android/Windows 真机听感与 Wi-Fi 漫游/公共网络 profile 实测；残留安全风险见协议 §12。

---

### 2026-12-25 · Android 设置界面精简与默认编码参数调整

- Android 首页采集设置下移除“麦克风音源”“预期延迟”的说明文字；高级设置移除各选项下方的说明文字
  （测试音、带宽、码率、VBR/DTX、VBR 约束、FEC、预期丢包率），并清理三语言对应字符串资源与
  `supportingText` / `subtitle` 等未再使用的组件参数。
- Android 首页目标设备卡片内与分区标题重复的“目标设备”标签移除，仅保留分区标题。
- Android 首页目标设备卡片与采集设置之间提示条的文案（设备发现/已选择/服务状态与错误）出现后
  **3 秒自动消失**；持续存在的服务状态错误在自动消失后不因后续状态刷新重复弹出，错误清除或变化后恢复。
- Android 默认编码参数调整为编码复杂度 **3**、码率 **128 kbps**（`Prefs.DEFAULT_OPUS_COMPLEXITY` /
  `Prefs.DEFAULT_BITRATE_KBPS`）；带宽、FEC、预期丢包率与目标水位默认值不变。
- 验证：`android/` `./gradlew.bat :app:testDebugUnitTest --offline` 通过，81 项单元测试全通过
  （新增 `opusDefaults_matchAndroidDefaults` 锁定默认值）。

### 2026-12-25 · 构建依赖剪枝

- Windows `windows/Cargo.toml`：
  - `[build-dependencies]` 的 `image` 收窄为 `default-features = false, features = ["png", "ico"]`；
    `[dependencies]` 的 `image` 收窄为 `default-features = false, features = ["png"]`。
  - `iced` 移除 `image` feature（仅保留 `tokio` + `tiny-skia`）；`tokio` 生产依赖移除 `macros`
    （`macros` 移入 `[dev-dependencies]`，仅 `windows/src/session/tests.rs` 的 `#[tokio::test]` 使用）。
  - `windows` crate 移除 `Win32_System_LibraryLoader`、`Win32_System_Registry`、
    `Win32_UI_Input_KeyboardAndMouse`、`Win32_Graphics_Gdi`，以及冗余的 `Win32_UI_Shell`、
    `Win32_Media_KernelStreaming`（后两者仍由 `cpal` 传递启用）；保留 `Win32_Security`
    （`CreateEventW` / `CreateMutexW` / `CreateWaitableTimerExW` 生成代码需要）。
- `vendor/audiopus_sys/Cargo.toml`：删除未使用的 `[build-dependencies.log]`；`pkg-config` 改为
  `[target.'cfg(any(unix, target_env = "gnu"))'.build-dependencies]`，与 `build.rs` 条件编译对齐，
  Windows MSVC 构建不再引入 `pkg-config`（`cmake` 与 optional `bindgen` 不变）。
- Android `android/app/build.gradle.kts` 删除无引用的 `androidx.compose.ui:ui-tooling-preview`。
- `build.bat` 删除未使用的 `UDP2CAL_ROOT`，同步更新 `docs/BUILD.md` 说明。
- 依赖图收缩：`windows/` `cargo tree --offline -e normal,build --prefix none | sort -u` 去重后
  245 → 170 项；`windows/Cargo.lock` 包条目 422 → 325（净减少 97 个包）；
  `cargo tree -p audiopus_sys@0.2.2 --depth 1` 的 build-dependencies 仅剩 `cmake`。
- 验证（本机 Windows 11 + MSVC，离线）：
  - `windows/`：`cargo check --all-targets --offline` 通过无警告；`cargo test --offline` 81 单测 +
    2 集成通过（`build.rs` 以 `png` + `ico` 重新生成 12695 字节 `icon.ico`，调试 EXE 图标资源可提取）；
    `cargo check --release --offline` 通过（仅 release 配置检查，未做完整 release 链接）。
  - `protocol/`：`cargo test --offline` 112 通过。
  - Android：`build.bat android --abi arm64-v8a --release` 构建成功
    （`udp2cal_arm64-v8a_Release.apk` 4692 KB）；`:app:testDebugUnitTest --offline` BUILD SUCCESSFUL
    共 80 项单元测试通过；`:app:dependencies --configuration releaseRuntimeClasspath` 不再包含
    `ui-tooling-preview`。

### 2026-12-25 · 移除首次连接确认与配对拒绝

- Windows 端移除 P2P 首次连接确认弹窗、配对持久化（`paired_device` / `paired_device_ip` 读写）与拒绝名单/提示；
  合法 CONNECT 在 Ready 状态直接绑定并回复 ACK。旧注册表中的 `paired_device` / `paired_device_ip` 值不再读写，也不主动删除。
- 保留单设备占用模型：占用中异设备 CONNECT 静默忽略；同设备仅接受已绑定源端点，拒绝未认证的端点迁移；
  4.5 s 无 CONNECT 释放绑定；占用中停止广播与发现应答；CONNECT 载荷/device_id 校验与媒体侧校验不变。
- 清理三语言配对文案、配对模态 UI 与对应测试；协议/架构/特性文档同步更新安全边界：`device_id` 为明文非凭据，
  Ready 时任何能发送合法 CONNECT 的局域网主机都可直接建立绑定。
- 验证：`windows/` `cargo check --all-targets --offline` 无警告；`cargo test --offline` 81 单测（含新增
  `handle_control` 正常绑定/异设备忽略/同设备端点迁移拒绝回归测试）+ 2 集成通过；
  `protocol/` `cargo test --offline` 112 通过。

### 2026-12-08 · 2.4 GHz 实测默认参数调整与探针工具

- 基于 2.4 GHz 链路（vivo V2463A ↔ MediaTek MT7925，每档 4 min，收敛后窗口）实测调整双端默认：
  - 接收目标水位 `WATER_TARGET_MS` 200 → **120 ms**：总延迟 227 → 128 ms，PLC 0 → 1.5 次/分
    （80 ms 极限档为 92 ms / 5.0 次/分）；两方向各自独立定值，Windows/Android 均可运行时调整。
  - Android 默认码率 128 → **384 kbps**（CBR），编码复杂度默认 3 → **10**，
    默认开启带内 FEC（`opus_fec=2`）与预期丢包率 5%；实测编码 37–40 µs/帧、手机开销可忽略。
- 新增 `tools/probe`：Rust 静态探针（aarch64 经 adb 推送，不经 Gradle），支持
  `echo`/`rtt`/`send`/`recv` 四种模式，逐包单调时钟纳秒戳 + CSV 落盘，用于量化空口 RTT 与攒批。
- Windows 支持 `UDP2CAL_AUTOSTART=1` 无人值守进入运行态（托盘常驻/自动化）。
- 全部实测数据、方法与复现说明见 [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) §5.3。

### 2026-12-06 · Opus 源码移出版本库并自动拉取校验

- `opus-src/` 不再入库（`.gitignore` 排除），仓库体积减少约 30 MB；
  首次构建由脚本从 xiph.org 下载 Opus 1.6.1，按固定 SHA256 校验后解包、自动应用 v7a 本地补丁。
- 缓存位于 `scripts/.cache/opus/`；新增 `build.bat opus`，`doctor` 显示状态、`doctor --fix` 自动补齐。
- Python 测试 76 项全过；真实下载/解包结果与旧 `opus-src/` 逐文件一致（忽略 CRLF），缓存复用不重复下载。
  细节见 [BUILD.md](BUILD.md)「Opus 源码共用」。

### 2026-12-01 · armeabi-v7a 链接修复

- 修复 32 位 Android（armeabi-v7a）构建在链接 `libopus_jni.so` 时因
  `undefined symbol: DNN_COMPUTE_LINEAR_IMPL` 失败：Opus 1.6.1 的
  `dnn/arm/arm_dnn_map.c` 中该查表定义条件与 `dnn/nnet.h` 的 RTCD 选用条件不一致，
  v7a（有 NEON、无 DOTPROD）正好命中。已在 `opus-src` 内打本地补丁，
  详见 [BUILD.md](BUILD.md)「Opus 源码共用」；arm64-v8a 不受影响。

---

## v1.5.4 — 2026-11-27 · Material 3、多语言与全链路可靠性

### Android Material 3 界面

- 主界面与高级设置按 Material 3 规范重新设计，统一主题、卡片、按钮、滑块、对话框与状态反馈；
  提取共享主题和 UI 组件，更新三语文案及文档截图。

### 全链路可靠性与结构收敛

- 重采样器按比率调整抗混叠截止并修正全局相位轴；Windows 媒体推进保持 480 采样网格，
  5.1/7.1 环回采集按声道掩码下混立体声。
- Android 收紧采集/播放/控制协程的停止与原生句柄释放顺序，修复取消路径资源回收与潜在 UAF；
  Windows 停止反向发送不再阻塞 UI，并补齐停止状态与欠载恢复期保护。
- 跨端端口、Opus 帧、水位档位与控制头布局收敛到协议 crate；拆分 JNI、Android UI/采集与
  Windows 解码/采集模块，统一构建脚本公共逻辑。
- Android `versionCode` 增至 14；Windows、协议 crate 与应用版本统一为 1.5.4。

### Windows 单实例与防火墙修复

- **双开唤起重做**：重复启动不再弹提示框，而是静默唤起已运行实例——第二实例通过命名事件
  `UDP2CAL_ShowWindow_Event`（默认 DACL 即可，与单实例锁同一 token 授权）通知第一实例，
  并用 `AllowSetForegroundWindow` 让渡前台权限；第一实例在自己的事件循环里经
  `Message::ShowWindow` 弹窗（`minimize(id,false)` 解除最小化 + `set_mode(Windowed)` +
  `gain_focus`，全部走 winit）。两级转发通道用背压式发送，UI 忙时连续多次双开也不丢信号、
  不失效。同时删除了 `msg.already_running` 提示文案（三语言）。
- **"X 关闭失效"修复**：旧实现由第二实例裸调 `ShowWindow` 显窗，winit 可见性标志不同步，
  之后点"X"不会执行隐藏；现在唤起与解除最小化全部走 iced 事件循环，状态始终一致。
- **防火墙检查前置**：启动/改端口时先用防火墙 COM API（`INetFwPolicy2`）枚举全部规则，
  要求"恰好一条 `UDP2CAL-In-UDP` 规则完全匹配"（规则名/程序路径不区分大小写 +
  端口集合 + UDP + 入站 + Allow + 启用 + Profiles=all + LocalSubnet + 本地地址不限），
  匹配则不再"先删后加"——修复了普通权限第二次启动误报"规则添加失败"的问题
  （管理员建好的规则实际有效）；同名重复规则与范围不符的旧版规则都会回退增删路径自愈。
  检查失败同样回退。
  （曾尝试 PowerShell `Get-NetFirewallRule` 实现，实机实测单次 ~4.8 s，已改为 COM。）
- 新增测试：`ports_match`/`program_matches`/`rule_confirmed` 表测试；唤醒事件可开可触发的
  自动测试；`com_check_hits_stored_rule`（环境变量 `UDP2CAL_TEST_RULE_EXE` 门控，
  依赖本机已有规则）。

### 多语言支持

#### Windows（单 exe 内嵌语言文件）

- 新增 `windows/lang/en-US.lang` / `zh-CN.lang` / `ja-JP.lang`：`key = value` 格式，支持 `{name}` 占位符。
- `build.rs` 自动扫描 `lang/*.lang` 生成内嵌语言表，`i18n.rs` 负责解析与取词；语言文件随 exe 编译，不产生外置文件。
- 语言选择：跟随系统 UI 语言（`GetUserDefaultLocaleName`，精确 → 主语言前缀 → 英文），托盘新增「语言」子菜单可即时切换并写注册表 `HKCU\Software\UDP2CAL\language`。
- 界面、托盘、单实例提示、端口/地址校验、防火墙/自启错误全部改为 key 取词；删除用中文子串判断连接状态的逻辑（改为 `disconnected` 布尔）。
- 新增 `i18n` 单元测试：解析、占位符、内嵌语言 key 集合一致性。

#### Android（资源文件 + 应用内切换）

- `res/values/strings.xml` 改为英文默认，新增 `res/values-zh/strings.xml`；主界面、高级设置、通知、运行时状态与错误全部改用资源字符串。
- 新增 `AppLocale`：`attachBaseContext` 覆盖 locale，Service 侧 `AppLocale.s()` 取词；高级设置新增「语言」卡片（跟随系统 / English / 简体中文 / 日本語），写入 `SharedPreferences.language` 并刷新前台通知。
- 运行时状态改为稳定枚举（`CaptureMode` / `AudioSource` / `AecState` / `VbrMode`），不再用中文子串判断模式或音源；硬件硬故障改用 `fatal` 标志。
- 新增 `scripts/tests/test_i18n.py`：校验中英文 key、占位符与语言索引一致。
- 新增语言：增加 `values-<tag>/strings.xml` 并在 `values/arrays.xml` 的 `language_tags` 加一项，无需改 Kotlin 代码。

---

## v1.5.3 — 2026-11-18 · 音频链路、版本审查与性能基线

### 预期延迟运行时可调

- 接收目标水位（`WATER_TARGET_MS`）不再只能靠编译常量/环境变量：
  - Windows 托盘右键新增“预期延迟”子菜单（80/120/160/200/300 ms），选择后写注册表
    `HKCU\Software\UDP2CAL\water_target_ms` 并实时作用于正向接收；值为 0（未设置）时仍回退
    `UDP2CAL_WATER_TARGET_MS` / 默认 200。
  - Android 高级设置新增“预期延迟”五档滑块，控制反向（PC→手机）接收；值存 SharedPreferences，
    运行中立即生效，每次起流也按当前值预缓冲。
- 协议层：`DriftController::set_target()` + JNI `dcSetTargetMs`；Windows 解码线程每轮检测目标变化，
  Android 播放循环每轮读取控制器目标；设备重建与重同步不再回落到默认 200。
- 测试：新增 `set_target_applies_and_clamps`（含“改目标后 PI 按新目标算误差”）与 Android
  `drift_setTargetAppliesAndClamps`；Windows 新增注册表脏值归一测试。
- 文档：README、PROTOCOL_V3_RTP.md（§6.3 / §7.2 / §7.7 / §7.10.1 / §12）、LATENCY_CALIBRATION.md、
  FEATURES.md 同步更新。

### 重采样器三端单源与结构收敛

- 新增 `protocol/resampler.rs`：32 相 × 48 抽头 Kaiser sinc FIR（`CUTOFF=0.42`、`β=10`、每相 DC 归一），任意声道数、交错 f32、跨块相位连续。
- `windows/src/audio.rs`（播放）删除内嵌 FIR 与系数表，改为调用共享核心；比率、历史段与调制语义不变。
- `windows/src/capture.rs`（采集）删除两点线性插值 `StereoResampler`，改用同一 FIR：非 48 kHz 环回端点不再有 12 kHz −3 dB 的插值损失与随比率扫掠的颤动，代价是固定 ≈0.5 ms（24.5 样本）群延迟。
- `StreamResampler.kt` 删除 Kotlin 算法副本，改为 `rs*` JNI 胶水；现有 Kotlin 单测原样在桌面 JVM 上跑同一份 Rust 机器码，三端行为由同一组 Rust 单测看守。
- Windows 端会话级状态收敛为 `Arc<Session>`：`JITTER` / `P2P_STATE` / `REVERSE_SENDER` / 配对与音频初始化等进程静态改为 `Session` 字段，由 `app::run` 注入广播线程、接收流、解码线程与 UI；锁顺序记录在 `session/mod.rs` 头部，单测可创建独立实例。
- `protocol/jni.rs` 的标量 getter 统一由 `handle_scalar!` 宏生成（`JitterBuffer` / `StepAbsorber` / `DriftController` / `DeviceRateEstimator` / `Resampler`），删除逐点手写的 JNI 入口。
- 其他修复：缺口 PLC 区分中段洞与尾部洞（c3f1034）；时间戳非整帧跳变立即重同步（9e94639）；Android 发送节拍改为发送前对齐（4138ba8）；结构上 Windows main.rs / Android CaptureService / protocol rtp.rs 拆分为模块（e61e05e / 1f2af77 / 6728100）。

### 1.5.2 发布后的功能与可靠性修复
- Android Wi-Fi 网络绑定与断网/恢复感知，Windows 音频调度优化（`ebd64d4`）。
- 修正 VB-Cable 默认播放端点识别为 `CABLE Input`（`9cbbc39`）。
- 修复起播静音、时间戳与反向生命周期边界问题，补充 Rust/Android/Python 回归测试（`d100e06`）。
- 统一三端重采样器为共享 Rust 实现，并将 Windows 会话状态收敛到会话实例；拆分 Android、Windows 与协议模块（`5dfffc5`、`86bf8f8` 及相关拆分提交）。
- 支持运行时调整两端预期延迟目标（80/120/160/200/300 ms），变更立即作用于当前接收端（`51b6c53`）。
- 增加性能剖析与基准工具链；性能测量边界见 [PERF_PROFILE.md](PERF_PROFILE.md)（`ba7b082`）。
- Android `versionCode` 增至 13；Windows、协议 crate 与应用版本统一为 1.5.3。
- 全面审查与修复：RTP 迟到包不再触发第二次相位重同步；Android/Windows 仅在接受媒体包时刷新空闲计时，修复同 SSRC 发送端重启后的静音恢复；尾部 hold PLC 不再误用当前包做 FEC 前瞻。
- Windows 配对记住批准设备的源 IP；同一 device_id 从新 IP 重连时重新要求用户确认，避免过期会话被局域网其他端点接管。
- 修复代理认证信息进入构建日志；ADB 安装失败不再自动卸载丢失用户数据，版本降级优先以 `adb install -r -d` 保留数据重试；doctor 遵循显式 JDK 与各项目 `local.properties` SDK。
- Android 采集结束时释放 Wi-Fi 低延迟锁；正常停止时取消中的麦克风读错误不再显示为硬件故障。

### 发布说明校正
- v1.5.2 的历史说明曾称 Opus FEC 默认开启、预期丢包率为 10%；但 2026-11-04 的默认设置变更已在 v1.5.2 发布前将其恢复为关闭 / 0%，同时将默认信号类型设为音乐。v1.5.2 实际发布值为 FEC 关闭、预期丢包率 0%。2026-12-01 起新安装默认改为 FEC 开启、预期丢包率 5%（`c718f80`）。

---

## v1.5.2 — 2026-11-13 · 稳定性优先与可靠性修复

### 发布前审查修复
- Android 采集停止与运行时重启统一受生命周期锁保护；旧会话发生硬件故障时，保留用户明确发起的新会话，但不自动重试故障会话。
- `doctor` 对缺失构建工具和 SDK 组件返回失败；`doctor --fix` 补装 SDK 组件后复检。子进程 runner 关闭输入、输出管道，避免重复构建时泄漏句柄。
- 修正协议文档与测试注释中的 Rust/JNI 单一实现说明。

### 2026-11-13 · 稳定性优先：水位 200 ms + 安卓息屏省电

> 依据同日 pktmon 抓包复测（[LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) §5.3）：
> Wi-Fi/AP 会按 ~100 ms 把 10 个 10 ms 包攒批交付，目标 80 ms 下必然打成 7–10 帧 PLC。
> 本轮把“不断音”放在“低延迟”之前。

**两端水位目标 200 ms**
- `protocol/rtp.rs` `WATER_TARGET_MS = 200`；`Udp2CalProtocol.kt` 同名 Kotlin 常量 = 200。
  两个方向独立定值但本轮同取 200；接收端总延迟约 200 ms，换取覆盖 99–109 ms 实测空档的余量。
  100 ms 总延迟不再作为默认目标；干净链路可现场用 `UDP2CAL_WATER_TARGET_MS` 下探。
- 更新 `water_target_default_is_200_and_override_is_clamped` 与 Android 常量测试。

**Android 首页「息屏省电」**
- 主界面新增按钮：进入纯黑全屏（OLED 黑色像素不发光），隐藏状态栏/导航栏，保持屏幕常亮与串流；
  点击屏幕或返回键退出。实现用 `FLAG_KEEP_SCREEN_ON` + `WindowInsetsControllerCompat`，
  不新增依赖。

### 2026-11-13 · 第一梯队低风险优化（正向水位 80 / 专用线程 / 解码锁外化）

> 不改协议语义：只动 PC 正向默认水位、线程归属与锁粒度。依据 v1.5.1 同链路
> 实测（[LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) §5.2：目标 80 →
> 总延迟 83–99 ms 且 PLC=0）。

**PC 正向水位目标 150 → 80 ms**
- `protocol/rtp.rs` `WATER_TARGET_MS = 80`：正向接收端总延迟 ~160 → ~90 ms。反向链路
  （Android 接收）空档更深且未按 80 重测，`Udp2CalProtocol.kt` 的 Kotlin 常量保持 150
  ——两方向独立定值。代价：>100 ms 级到达停顿从 1–3 帧 PLC 变成 7–10 帧；链路劣化时用
  `UDP2CAL_WATER_TARGET_MS` 现场抬回（见 PROTOCOL_V3_RTP.md §7.10.1、§5.2）。

**Android 三个热循环钉到专用单线程**
- 采集/发送（`udp2cal-mic`）、反向接收（`udp2cal-rx`）、反向播放（`udp2cal-play`）各用
  一个 `Executors.newSingleThreadExecutor().asCoroutineDispatcher()`，不再跑在
  `Dispatchers.IO` 池上：池线程会在 delay/yield 后迁移，`setThreadPriority` 无法钉住，
  还会把 URGENT_AUDIO 留给复用该线程的其他任务。优先级在线程体里设置一次即全程有效；
  反向接收的"保存/退出还原"舞蹈随之删除。onDestroy 统一 `close()` 三个 dispatcher。

**息屏使用引导（Android UI）**
- `MainActivity` 主界面新增引导按钮：未加入电池优化白名单时显示，直跳
  `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`（个别 ROM 拦截时退回电池优化设置列表页），
  附国产 ROM「自启动/后台联网」文字指引。不加高频心跳：每秒一次的 CONNECT 本来就是
  系统认账的保活，高频心跳只会放大 AP 攒批。

**Windows 解码线程提优先级**
- 解码线程首行 `SetThreadPriority(THREAD_PRIORITY_HIGHEST)`（不进 MMCSS、不新增
  crate feature，失败只告警）：负载高的机器上消除周期性 underrun，无延迟代价。

**Windows 接收任务不再被同步 join / 锁内解码拖住**
- 新会话与 keepalive 分支的 `restart_reverse_sender`（内部含最长几百 ms 的同步 join）
  移到 `spawn_blocking`：RTP/CONNECT 入栈不再被顶住；限流清除随 restart 一并移入。
- 三处 `send().await` 改 `try_send`：托盘事件（满了丢点击）、状态卡每 500 ms 刷新
  （满了丢本条，下一条补上）、断连通知（满了才阻塞等待——该消息一次性，不能丢）。
- Android 反向解码：阶跃裁剪帧（≤12 帧/次）锁内只收集负载与帧型，解码移到 linkLock
  外补做——攒批交付时正是 insert 与 pull 同时要锁的时刻，锁内解码会拖住接收端。

回归测试：`protocol::rtp::water_target_default_is_80_and_override_is_clamped`
（原 150 断言改名改值）。

### 2026-11-12 · 修复 cpal 0.18 导致的 8 kHz 输出回归（高音消失）

- **现象**：新版 Windows 端声音发闷，高频全部消失；与手机系统更新时间巧合，一度误诊为安卓端问题。
- **根因**：`c1524db` 升级 cpal 0.15.3 → 0.18.2 后，WASAPI 输出端不再探测格式，
  枚举出 8000–384000 全部“可用”采样率；`pick_output_config` 不看采样率，
  选中首个 f32 范围 = 8000 Hz，最终以 8 kHz 开流，48 kHz 源被重采样
  （通带 ≈3.4 kHz）。详见 [BUGFIX.md](BUGFIX.md) 2026-11-12 条目。
- **修复**：`pick_output_config` 排序键最前增加“覆盖 48000 Hz 优先”；
  无 48 k 范围的设备行为不变。回归测试：`audio::tests::pick_prefers_range_covering_48k_over_low_rate_f32`。

### 2026-10-28 · 可观测性、线程优先级与 FEC 默认值（对齐检查第一批）

> 依据 [archive/PLAN_SUNSHINE_ALIGNMENT_2026-10-28.md](archive/PLAN_SUNSHINE_ALIGNMENT_2026-10-28.md)
> 的 S1–S11，**不改协议语义**：只动默认值、日志、状态卡与调度优先级。

**Opus 带内 FEC 默认打开（发布前已恢复默认关闭）**
- 下文记录的是 2026-10-28 当时的实现与默认值。2026-11-04 的默认设置变更在 v1.5.2 发布前将 FEC 改回关闭（0）、预期丢包率改回 0%；当前设置见 [FEATURES.md](FEATURES.md) 与本文件「发布说明校正」。
- `Prefs.kt`：当时将 `opus_fec` 默认 0 → **2**、`opus_packet_loss` 默认 0 → **10**。两者必须同时改：`packet_loss=0` 时 libopus 认为无需冗余，等于把 FEC 白开。
  10 ms 帧的带内 FEC 不增加包数与延迟（上一帧的 LBRR 搭在本包里），接收端重建路径早已就绪。
  该默认值在 V2 时代被刻意改成 0（见 archive/BUGFIX_V2_ERA.md），此历史变更随后在发布前回退。

**丢包可观测**
- `protocol/rtp.rs` 新增 `expected_packets()` / `lost_estimate()`：序号跨度 − 成功入槽数，
  每次重同步重置基准（新增回归测试 `jb_lost_estimate_counts_sequence_holes`）。
- Windows `[RTP]` 行新增 `丢包≈lost/expected（x%）`；分子含“没到达”与“到达但未入槽”（迟到/溢出/重复，各自计数在旁边），
  这样才谈得上按丢包率调水位/开 FEC。（2027-01-02 校正：该描述与实现不符——按现行实现，迟到/重复/溢出不抬高该差额，差额主要对应未到达包，详见 [BUGFIX.md](BUGFIX.md) 2027-01-02 第 3 行）
- `[Reverse]` 行旁新增一条条件告警：本地丢样/编码超限非 0 才打印（此前埋在 30 s 汇总行末尾等于看不见）。
- Android 反向卡片新增「抖动缓冲」一行：`迟到 · 溢出 · PLC(峰值) · 重同步`，每秒刷新，反向停止时清空。

**线程优先级**
- Windows `reverse-capture` 线程 `SetThreadPriority(THREAD_PRIORITY_HIGHEST)`：10 ms 网格被抢占一次就是一个 PLC 帧；
  失败只告警（不进 MMCSS，不新增 crate feature）。
- Android 反向接收协程临时提到 `URGENT_AUDIO` 并在退出时还原（`Dispatchers.IO` 线程复用，不能把优先级留在池线程上）；
  ACK 线程提到 `THREAD_PRIORITY_AUDIO`（专用线程、随会话存活；控制面不压过采集/播放）。
  1 Hz 控制协程**刻意不提**：它在共享 IO 池上且每秒睡眠，提了只会把优先级留在无关任务上。

**其他一行改动**
- Android 正向 socket 补 `receiveBufferSize`（CONNECT_ACK 由同一个 socket 接收）；
  ACK 线程 `receive` 异常后 `Thread.sleep(10)` 退避，不再忙等。
- Windows 发送端启动时打印一次 `Opus lookahead=`（这部分延迟不受水位控制，是延迟预算里的已知量）。

**Windows 落盘日志改为仅 debug 构建**
- `logger::ENABLED = cfg!(debug_assertions)`：release 下 `init()` / `write_line()` /
  `install_panic_hook()` 首行早退，不建目录、不 `metadata`、不轮转、不 open；
  `logf!` 宏用 `cfg!` 编译期短路，62 处调用点在 release 里连格式化都不存在
  （校验：release 二进制内已无 `udp2cal.log` 字符串）。发布版日志类 Disk I/O = 0。
- `diag.rs` 的 `asrc_diag.csv` 用同一开关：release 下即使设置 `UDP2CAL_ASRC_DIAG` 也不落盘。
- 实机验证：release 跑 45 s 未创建 `%LOCALAPPDATA%\UDP2CAL\`；debug 跑 12 s 正常写入。
  历史日志不删不移（release 不碰旧文件），需手动清理。

---

### 2026-10-28 · 传输层调优（借鉴 Sunshine）+ 反馈门控 + 双端 FEC 重建

> 三件事互不重叠：**发送节拍真正落在 10 ms 网格上**、**反馈只在水温有意义的时刻评估**、
> **丢帧先尝试用下一个包重建而不是直接 PLC**。规则与实测见
> [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md) §8.7 与 [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) §5.2。

**发送节奏**
- 反向发送改用 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` 高精度定时器（新增 `windows/src/hires.rs`），
  创建失败自动退回 WASAPI 事件等待并记日志；**不调** `timeBeginPeriod`（进程级全局状态）。
- 节拍槽位迟到半个帧就重锚，重锚值取 `now + 10 ms`（`capture.rs::slot_is_late`/`advance_slot`）。
  线程启动偏移与一次卡顿不再被逐帧复制成永久 15.8 ms 偏移：实测 `[Pacer]` 迟到
  11204/15788/17927 µs → 21/300/1000 µs。重锚的帧不再计入迟到统计，另计 `重锚=`。
- 收发套接字缓冲放大到 1 MiB（Windows 正向 recv / 反向 send，Android 双向；失败只告警）。

**播放端**
- PCM 环满时改为丢弃**未播的旧数据**（`audio.rs::Ring::push_latest`，复用既有 flush 通道），
  不再只丢新样本把满载延迟永久保留；`[Audio] 统计` 新增 `满丢旧数据=`。
- 反馈支路只在真的出声时评估（`!rtp_idle && playing`，Windows 与 Android 同源）：预缓冲阶段的
  低水位不再把 PI 积分压到 `-PI_INTEGRAL_MAX` 负饱和（日志指纹 `反馈 -1100ppm`），起播后不必再花
  约 80 s 退饱和。`rtp.rs` 增加回归测试 `prebuffer_phase_winds_up_the_integral_to_the_negative_stop`。

**Opus 带内 FEC 落到实处（两个方向）**
- 丢帧时先用**下一个包**的 LBRR 冗余重建该帧，下一个包也没到才退回 PLC。前瞻入口：
  `JitterBuffer::peek_current`（Rust）/ `jbPeek`（JNI）；解码入口 `OpusDecoder::decode_fec` /
  `decoderDecodeFec`（C）。
- 实测同一音源：FEC 重建与原始帧的平均绝对误差 **0.0064**，PLC 外推 **0.297**（约 1/46）。
- `opus_decode(fec = 1)` 会填满调用方给的输出容量，两端都只交一帧（480/声道）并要求"必须恰好一帧"。
- 可观测：Windows `[RTP]` 行与 Android `反向延迟` 行各带 `FEC=`，与 `PLC` 此消彼长。

**配置与诊断**
- 注册表 `listen_port` 载入时钳到 1–65535（越界回落 44044），与下游 `as u16` 一致；防火墙规则与
  DISCOVER_REPLY 不再出现回绕端口。
- 配置保存失败不再静默（提示 + 日志）；音频线程创建失败会置 `DeviceFailed` 并记日志。
- 新增 panic hook（`logger.rs::install_panic_hook`）：线程名 + `file:line:col` + backtrace 落日志，
  GUI 子系统下 stderr 不可见的问题不再导致"线程静默死亡"。
- 日志轮转失败时原地截断（Windows 的追加句柄不允许 `SetEndOfFile`，改用新句柄 truncate），
  日志体积重新有上限。
- 监听地址支持 IPv6 字面量（`UdpSocket::bind((ip, port))`；旧写法把 `::1` 拼成非法的 `::1:44044`）。

**同批审查修复**
- WASAPI 环回初始化失败时不再泄漏事件句柄；混音格式 `nBlockAlign` 与声道/位深不一致直接拒绝
  （偏小会越界读）；`frames == 0` 分支补 `ReleaseBuffer`；反向配置变更不再持锁写日志。
- 反向重采样器在 ≥144 kHz 环回端点上的越界 panic 修复（`consumed` 未夹 `frames - 1`）。
- 反向发送器 `join` 移出槽位锁（旧写法在 UI 线程与网络任务里持锁等线程退出，等于冻结窗口）。
- `device_rate` 作除数前 `.max(1)`；码率统计删掉只为等价分支存在的死计数器。
- Android `onDestroy` 先等 `reverseRxJob` 退出再释放原生句柄（旧顺序可在停止时触发原生 UAF/SIGSEGV）。

---

### 2026-10-28 · 全流程审查加固（8 项）

> 完整证据、未修风险与工具限制见
> [CODE_REVIEW_2026-10-28.md](archive/CODE_REVIEW_2026-10-28.md)，根因摘要见
> [BUGFIX.md](BUGFIX.md#2026-10-28--全流程审查加固8-项)。

**控制面与发现**
- Windows 在进入绑定状态机前拒绝全零 `device_id`；CONNECT 与 DISCOVER_REQ 使用同一有效性判定。
- 发现服务按源 IP 的限流状态增加 1024 项硬上限。伪造大量源地址时不再能让状态表在
  30 秒清理周期内无界增长；已在表中的源继续按 5 次/秒规则处理。

**Android**
- `ConnectPayload.isValid()` 与 Rust `ConnectPayload::validate()` 对齐：复杂度、signal、
  bandwidth、保留 flags 和 packet loss 不再被误报为合法。
- `Prefs.opusComplexity` 读写统一钳制到 1–10，历史或损坏配置不会再让 CONNECT 永久被拒。
- `AudioRecord` 创建前显式检查 `RECORD_AUDIO`；运行期撤权进入稳定错误路径，Android Lint
  的 3 个 `MissingPermission` 错误清零。

**依赖与 unsafe**
- `anyhow` 1.0.104、`memmap2` 0.9.12、`tokio` 1.54.1，修复对应 RustSec unsound advisory；
  无 major 升级。审计警告 9→6，漏洞数保持 0。
- 删除 `HiResTimer` 不必要的 `unsafe impl Send/Sync`，并用 `undocumented_unsafe_blocks`
  固化安全注释门禁。
- 删除 `StepAbsorber` 只写不读的私有字段。

**验证**
- protocol：80 项测试通过；Windows：44 单测 + 2 集成通过；Android：64 项通过。
- Windows release 构建、Android Debug APK（含 CMake/C/JNI）构建通过。
- Android Lint：0 errors / 16 warnings。Miri 因稳定版 Windows MSVC 无组件而未执行。

**保留风险**
- 设备身份仍不提供认证；JNI 句柄生命周期、Android AudioTrack 收尾竞态和 C 解码固定
  10 ms 帧长检查仍需后续处理。详见审查报告的 P1/P2 清单。

---

### 2026-10-27 · 接收时钟/播放控制重构（按 Plan.md 评审整改）

> 目标不是“再调一次 PI”，而是把**设备钟差**、**网络抖动**、**播放缺口**三件事拆开：
> 音高只跟设备钟差走，水位只修长期残差，阶跃积压才做整帧消费。

**时钟与 ASRC**
- 前馈观测改为 `(设备累计帧, QPC/单调时刻)`（Windows `IAudioClock::GetPosition` 经 cpal
  `OutputCallbackInfo::timestamp().playback`；Android `getTimestamp`，回退播放头），不再用 RTP 到达时刻估计钟差。
- 新增 `DeviceRateEstimator`（30 s 窗、1 s 桶、最小二乘）；Windows/Android 共用。
- 水位反馈改为 4 s 低通 + 慢 PI：`PI_KP_PER_MS=2e-5`、`PI_TI_S=180`、`PI_INTEGRAL_MAX=0.001`；
  `adjust = clamp(ff + Δu, ±RESAMPLE_MAX_ADJUST)` 在合成处再钳一次。
- 90 ms 级网络攒批不再调制音高。

**抖动缓冲/PLC/阶跃吸收**
- 启动：连续 ≥3 帧且水位 ≥ 本方向 `start_ms`（默认直接用 150 ms 目标），不再“30 ms 先播再慢慢爬”。
- PLC 判据改为 PCM 提交余量 `ring_ms <= PLC_LEAD_MS`；设备缓冲不计入，避免深缓冲把 PLC 拖到欠载之后。
- 阶跃吸收：`occupancy + pipe > target + 100 ms` 持续 1500 ms 才触发；单次 80 ms 增长只记诊断。
- 删除 `skip_frames`，改为 `pull_trim` 逐帧走正常解码/PLC 后丢弃 PCM；解码器状态连续，接缝不再断。
- `water_ms`（媒体跨度）与 `occupancy_ms`/`contiguous_ms`（真实占槽/连续可解码）分开统计。

**协议与发送端**
- DTX/发送失败不再消耗 RTP 序列号；接收端 PLC 不推进 `next_seq`；滞后序号按时间戳接纳并计 `seq_realign`。
- Windows 反向发送增加 `wait/read/encode/send` 分段耗时、帧数与装配缓冲峰值；丢弃积压时时间戳保留真实缺口。
- Android ACK 超时后重新生成正向 SSRC，让 Windows 走显式新会话；同 SSRC 保活不重建音频链路。
- Android ACK 校验 `ConnectAckPayload.isValid()`。

**控制面加固（2026-10-27）**
- ACK 负载 6→10 字节，新增 `forward_ssrc` 回显；Android 只接受当前会话的 ACK，
  旧会话/重复 ACK 不能刷新 `lastAckTime` 或覆盖 `reverse_ssrc`。两端必须同步升级。
- Windows 绑定超时 3 s→4.5 s，比 Android 的 3 s ACK 窗口多一次重传余量，避免单包丢失先拆链。
- 反向发送线程增加存活标志：线程因环回/编码器失败退出后，保活会自动重启它（沿用原 SSRC）。
- WASAPI 环回 `GetBuffer` 连续失败 3 次即丢弃并重建采集客户端；设备失效/音频服务重启后
  不再永久发送合成静音。初始化失败按 500 ms 退避重试。
- `ReverseSender::stop` 改为同步 join，重启时旧采集线程不会与新线程重叠。
- Android 播放协程增加监督：协程异常退出但 SSRC 未变时自动重启；SSRC 切换/ACK 超时
  先 `cancelAndJoin` 旧循环再启动新循环，避免两个消费者共用一个 native 解码器。
- Android ACK 新鲜度改用 `elapsedRealtime()`；ACK 提交与 SSRC 换代同锁，消除换号竞态。
- 控制面合法/非法事件日志均限 1 条/秒，避免共享接收任务上的同步文件 I/O 拖慢 RTP。

**空闲链路（方案 A，2026-10-27）**
- Windows 反向发送端不再在端点空闲时合成静音；RTP 只在有真实媒体时发送，
  端点失效不再被静音掩盖。
- Android 播放线程在没有可播放包且播放缓冲低于 `PLC_LEAD_MS` 时本机写静音，
  保持 AudioTrack 不断流；本地静音不推进媒体时间线。
- RTP 空闲超过 1 s 后，下个通过校验的包先重置抖动缓冲；发送端恢复时按墙钟
  缺口补偿 RTP 时间戳并置 marker，避免恢复包被判 late。
- 16-bit PCM 无法表达 -120 dBFS（1 LSB ≈ -90.3 dBFS），因此不使用 -120 dB 底噪；
  空闲期输出数字静音。

**DRED**
- 接收端从未实现 DRED 解析/恢复；本版显式关闭发送端 DRED（`OPUS_SET_DRED_DURATION(0)`，构建
  `OPUS_DRED=OFF`），文档不再宣称深度冗余恢复。Deep PLC 保留。

**测量**
- 总延迟改为 `now − arrival(audible_ts)`，不再重复加 `device_latency_ms`。
- 文档/验收补充设备钟差、攒批、丢包/断流、设备缓冲深度四类矩阵，测试信号改用 PRBS/扫频/脉冲。

**小修（反向链路生命周期）**
- 首次启动反向无声：播放协程不再等待 `audioPlayer/reverseDecoder` 3 s 后永久退出，改为等待到就绪。
- Windows 停止播放后反向断开：端点空闲时不再发 2 s 静音就停流，而是持续按 10 ms 节拍补静音，
  避免接收端欠载/重同步；Android 侧 `AudioTrack.write` 失败时原地重建并重试，不再让播放协程退出。
- Android 高级设置版本号改为读取 `versionName`，不再硬编码 `v1.2.0`。

**验证**
- `cd protocol && cargo test`：74 passed；`cargo check --features jni` 通过。
- Windows `cargo check` 通过。
- Android `:app:testDebugUnitTest`：63 passed（JDK 17）。

---

## v1.5.1 — 2026-10-26 · 漂移环重新整定：消掉“几十秒一次循环的变调”

> v1.5.0 上线后现场反馈：跳变中断没了，但“30 s 周期循环的变调”出来了。
> 根因不是前馈（实测 ff 估计标准差 8 ppm、相邻窗口最大跳变 11 ppm），而是**水位反馈环
> 欠阻尼**：水位是速率差的纯积分，在它上面再套 PI 就是双积分器，
> `ζ = √(K_plant·KP·Ti)/2`。旧参数 `KP=5e-5 / Ti=10 s` → ζ≈0.35，网络每次抖动
> 都会把这个环敲响，振铃周期几十秒、幅度顶到 ±0.5%（**8.6 音分**）。

**变更（`protocol/rtp.rs`，Android 侧经 JNI 自动同构）**
- `PI_KP_PER_MS`：`0.00005` → `0.00002`。20 ms 水位偏差从 1000 ppm 降到 400 ppm（0.7 音分）。
  它同时决定水位回归速度（`d水位/dt = −1000·adjust`）：20 ms 偏差 = 0.4 ms/s，
  慢无损——大偏差由阶跃吸收（整帧裁剪）与 PLC 兜底，不需要靠变调去追。
- `PI_TI_S`：`10.0` → `90.0`，ζ 从 0.35 提到 0.67（240 s 量级的振铃边界）。
- 新增 `PI_INTEGRAL_MAX = 0.0015`：积分项权限从 ±`RESAMPLE_MAX_ADJUST`（±5000 ppm）
  收窄到 ±1500 ppm。积分只吃前馈残余的**长期**速率差；给它满幅的话，一次长饱和之后
  要把 8.6 音分的变调慢慢吐回来，又是一轮变调。
- JNI `constantsReal()` 由 8 项变 9 项（新增 `PI_INTEGRAL_MAX`），Kotlin 常量与
  防漂移测试同步。

**测试**
- 新增 `rtp::tests::drift_jitter_steps_do_not_become_a_pitch_cycle`：对闭环喂固定伪随机
  抖动台阶（每 5 s 一次、0–25 ms），要求任意 30 s 窗口内 `adjust` 峰峰值 < 2000 ppm。
  旧参数下同一序列是 **7808 ppm（13.5 音分）**，新参数下 **1729 ppm（3.0 音分）**。
- `drift_closed_loop_tracks_a_clock_skew` 跑满 900 s（整定时间随 Ti 变长），
  `drift_ratio_has_expected_sign_and_stays_bounded` 改为断言“积分权限长满”
  而不是“顶到 ±0.5% 钳位”。
- 验证：`cargo test` 68 passed；Android `testDebugUnitTest` 62 passed。

---

> v1.4.0 及之前，协议行为在 `protocol/rtp.rs` + `protocol/protocol.rs` 与
> `android/.../Udp2CalProtocol.kt` 里各写了一遍。两份实现靠人眼对照，每次调参（如 v1.4.0 的
> 阶跃吸收）都要改两处并人工比较，稍不留神就变成"一端能连、另一端静音"。本版把 Android
> 变成**同一份 Rust 实现的调用方**，桌面 JVM 单测与真机跑的是同一份机器码。
> **线格式未改**：与 v1.4.0 完全互通，旧客户端不受影响。

**新增**
- `protocol/jni.rs`：`#[cfg(feature = "jni")]` 的 JNI 表面，71 个
  `Java_com_udp2cal_app_native_ProtocolNative_*` 符号；crate 新增 `cdylib`，一份代码同时产出
  Android 的 `libudp2cal_protocol.so` 与桌面的 `udp2cal_protocol.dll`。
  - 纯函数：控制头 / CONNECT / CONNECT_ACK / DISCOVER_REPLY / RTP 头 / 码率钳位与吸附；
  - 对象：`JitterBuffer`、`StepAbsorber`、`RateEstimator`、`DriftController` 均为 `jlong` 句柄
    （`Box::into_raw` + `Mutex`，`close()`/`finalize()` 释放）；
  - 时钟桥：`clockSync(System.nanoTime())` 记下 `(Instant, java_nanos)` 基准，`arrivalNanosAt` 与
    `RateEstimator::observe` 双向换算，不需要 `GetJavaVM`；
  - 常量：`constants()` 导出 43 个整数、`constantsReal()` 导出 8 个浮点。
- `android/.../native/ProtocolNative.kt`（218 行）：`external fun` 声明 + `System.loadLibrary`。
- 两个防漂移测试：`nativeConstantsMatchKotlinConstants`、`nativeRealConstantsMatchKotlinConstants`
  把 Rust 导出的常量与 Kotlin `const val` 逐项比对。

**变更**
- `android/.../Udp2CalProtocol.kt`：1059 行 → 492 行，只剩常量、DTO 打包/解包与句柄转发；
  `generateDeviceId` / `deviceIdToString` 保留在 Kotlin（`SecureRandom` 与格式化不属于协议行为）。
- `protocol/rtp.rs`：补上 `last_rebase_reason`（Kotlin 早就有、Rust 缺，统一后必须对齐），
  `ARRIVAL_TRACE` 改为 `pub`（常量导出需要）。
- `protocol/protocol.rs`：`DiscoverReply::decode` 改为与 Kotlin 既有行为完全一致（`port != 0`、
  名字 ≤254 字节、UTF-8 宽松解码、空名回落 `"UDP2CAL PC"`）——统一实现不能顺手改可见行为。
- `android/app/build.gradle.kts`：新增 `cargoBuildAndroidProtocol`（NDK `clang.exe` 交叉编译）、
  `syncRustJniLibs`（`.so` 进 `build/rustJniLibs/<abi>/`，`preBuild` 依赖）、`cargoBuildHostProtocol`
  （桌面 dll，`java.library.path` 指向 `protocol/target/release`）。
- `android/app/proguard-rules.pro`：新增 `-keep com.udp2cal.app.native.ProtocolNative`——
  JNI 符号名由**类名+方法名**拼成（`Java_com_udp2cal_app_native_ProtocolNative_*`），
  R8 一改名就是运行期 `UnsatisfiedLinkError: native method not found`（`minifyEnabled = true` 时必现）。
- `CaptureService.kt`：`onDestroy()` 与反向播放循环结束时 `close()` 原生句柄（jitter/drift/rate/step），
  句柄状态在 Rust 堆上，不归还就是泄漏。

**构建前提**
- Android 构建现在需要 Rust 工具链 + `rustup target add aarch64-linux-android`（见 [BUILD.md](BUILD.md)）。
- 交叉编译用 `clang.exe` + `-C link-arg=--target=aarch64-linux-android29` +
  `-C link-arg=--sysroot=<ndk>/toolchains/llvm/prebuilt/windows-x86_64/sysroot`；NDK r23+ 没有
  `ndk/<ver>/sysroot` 这个目录。

**审查修复（同一版本的收尾回合）**
- 拉取缓冲容量被"上一次收包长度"绑架：`read_bytes` 精确缩容后，VBR 下紧跟一个短包就会
  把后续更长的帧判成 `WAIT`（时间轴不前进、播放线程空转 → 断音）。改为 `ensure_payload_capacity()`
  在 insert/pull 两侧都补齐到 `OPUS_MAX_PAYLOAD`，并加回归用例
  `jitter_pullSurvivesVariablePayloadLengths`（1/100 字节交替；去掉修复后此用例必红，已实测）。
- `DriftController.close()` 未清零句柄且 `finalize()` 会二次 `close()` → 双释放（发生在 finalizer
  线程，堆损坏无栈可查）。四个句柄类统一成 `if (handle != 0L) { destroy; handle = 0L }`。
- `new_string` 改走 `NewString`（UTF-16）而不是 `NewStringUTF`（Modified UTF-8）：对端设备名
  含 emoji 等补充平面字符时，后者在 CheckJNI 下会 abort。
- `buildControl` 补 `payload` 为 null 的检查（ART 对 null 数组取长度会解引用空指针）。
- 时钟桥从 `OnceLock` 改为可覆盖的 `Mutex<Option<_>>`：`clockSync` 若晚于任何一次导出调用，
  旧写法会把基准永久钉成 `java_nanos = 0`，让 `arrivalNanosAt` 返回"库加载后经过的纳秒"，
  进而毒化前馈速率估计（音质劣化但看起来一切正常）。未同步时现在返回 `-1`。
- `instant_from_nanos` 正方向改用 `checked_add`（原 `Instant + Duration` 在越界时 panic，
  跨 `extern "system"` 就是 abort）。
- `dcUpdate` 的 `device_frames` 加 `max(0)` 守卫；`jbArrivalNanosAt` 的 `ts` 同理。
- `writeRtpHeader` 改为返回 `Boolean`，目标数组过小时不再静默写旧头。
- `CaptureService.onDestroy()` 与反向播放循环退出时 `close()` 原生句柄（jitter/drift/rate/step），
  并让 `[Step]`/`[Latency]` 日志打印 `drift.targetMs()`（Rust 侧可被环境变量覆盖）。
- `protocol/jni.rs` 的 `*_ref` 返回 `Option<&'static _>`（句柄由 `Box::into_raw` 保证存活到 destroy）。
- Gradle：`ndkVersion = ndkVersionStr`（避免两处写死后不一致）；NDK 工具链按主机选择
  `windows-x86_64`/`linux-x86_64`/`darwin-x86_64` 并在缺失时明确报错；`cargoExe()` 增加 PATH 扫描与
  找不到时的明确提示；交叉编译改用 `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`（不覆盖用户 `RUSTFLAGS`）。
- `proguard-rules.pro` 保留 `ProtocolNative`（见上）。

**验证**
- `cd protocol && cargo test --offline` → 67 passed（含新增的 `last_rebase_reason` 与 DISCOVER 解码用例）。
- `./gradlew :app:testDebugUnitTest` → **62 passed / 0 failed**，全部跑在 Rust 实现上
  （含 9 个 `skip_frames`/`StepAbsorber` 与两个常量一致性测试）。
- `./gradlew :app:assembleDebug` → APK 内含 `lib/arm64-v8a/libudp2cal_protocol.so`
  （ELF aarch64、Android 29、NDK r27）。
- `cd windows && cargo build --offline` → 无变化（Windows 端本就依赖 `protocol` crate）。

---

## v1.4.0 — 2026-10-26 · 环境为前提的延迟回收：DSCP EF + 目标水位 150 + 阶跃吸收

> v1.3.0 把 `WATER_TARGET_MS` 定在 260 ms，是因为手机每 60–120 s 做一次全频段扫描
> （`com.vivo.multinlp`，每次约占无线 1.85 s），造成双向 600–1100 ms 停摆。关掉扫描后稳态
> 空档只剩 68–90 ms，260 ms 里约 110 ms 是纯多出来的延迟。本版把环境前提写进发布流程，
> 并给降下来的水位配一个**阶跃吸收**兑底。两端仍需成对升级。

**环境前提（A1，纯操作项，代码无改动）**
- 关闭 vivo 全频段扫描：`adb shell pm disable-user --user 0 com.vivo.multinlp`
  （恢复用 `adb shell pm enable com.vivo.multinlp`）。实测 4 次长跑 0 次 >200 ms，
  最大空档 68–90 ms。**不关扫描，本版的 150 ms 目标不可达。**

**新增**
- DSCP EF 标记（双端 TOS `0xB8` = DSCP 46）：Android `UdpSender.kt` 给正向 RTP 的
  `DatagramSocket` 设 `trafficClass = 0xB8`（`DSCP_EF_TOS`）；Windows `capture.rs` 给反向发送
  socket 加 `socket2::SockRef::from(&send_sock).set_tos_v4(0xB8)`（`DSCP_EF_TOS: u32`），
  失败只告警。接收侧不标记；Windows 侧还需 `New-NetQosPolicy -DSCPAction 46` 或注册表
  `DisableUserTOSSetting=0` 才会真正放行。实测空口超额延迟 ~25%（p99 38 ms）→ ~7%
  （p99 17 ms）
- 阶跃吸收（方案 C）：`JitterBuffer::skip_frames` / Kotlin `skipFrames` 做整帧硬重同步，
  只推进播放头 + 清槽，**不产生任何 PLC 样本**，且不得越过已到达的最新媒体
  （`next_ts >= highest_ts` 即停）；新判定器 `StepAbsorber` / `StepDecision`（只看数字不碰
  缓冲，首次 `decide` 只登记基准，`can_trim = jb.is_playing()`）；新常量
  `STEP_TRIM_GROWTH_MS = 80`、`STEP_TRIM_EXCESS_MS = 100`、`STEP_TRIM_MAX_PER_MIN = 3`
  （超限只记录不裁剪）；新统计 `JitterStats.step_trims` / `stepTrims`（不计入 `plcFrames`）
- 诊断：`UDP2CAL_ASRC_DIAG` 的 CSV 新增末列 `trims`（累计跳过的整帧数），共 16 列
- `UDP2CAL_WATER_TARGET_MS`（仅 Windows）：现场覆盖目标水位，允许 80–600 ms，越界钳位，
  进程内首次读取后缓存（`protocol::rtp::water_target_ms()`），经
  `DriftController::with_target()` 注入

**变更**
- `WATER_TARGET_MS` 260 → **150**（两端同值）：关扫描后断供幅度从 ~200 ms 降到 68–90 ms，
  ×1.6 安全系数 ≈ 140 ms → 取 150 = 解码环 44 + 声卡 ~10 + 抖动余量 ~96；剩下的单次台阶
  交给阶跃吸收，不再靠水位全量预留（原来 ±0.5% 的排水速度排 200 ms 要 40 s，那 40 s 就是变调）
- 验收口径改为：`water_ms` 中位 150±20 ms、标准差 <25 ms、`adjust_ppm` 顶满占比 <5%、
  PLC <2 次/分、端到端总延迟 ≤190 ms

**文档**
- `PROTOCOL_V3_RTP.md`：§7.2 参数表（含阶跃三常量与水位覆盖区间）、§7.10.1 重写为
  “由网络环境决定”、新增 §7.10.2 阶跃吸收、§8.6 DSCP 标记、§7.13 统计、常量汇总与 §11 验收同步
- `LATENCY_CALIBRATION.md`：§2 日志示例与判读、§3.2 目标水位 A/B 做法（改用环境变量）、
  §3.4 判定表、§5 诊断列（`trims`）、§5.1 基线与结论（260 → 150，含 v1.4.0 口径）
- `archive/PROPOSAL_LATENCY_V1.4.md`：状态改为“已落地”，新增 §11 落地记录（A1/A2/B/C/测试逐条对应）；v1.5.0 起归档

**测试**
- Rust（`protocol`）新增 9 项：`skip_frames` × 3、`StepAbsorber` × 5、水位常量 × 1；
  既有调度阈值序测试补上 `DECODE_LIMIT_MS < WATER_TARGET_MS` 断言
- Kotlin（`Udp2CalProtocolTest`）新增 8 个对应用例，常量断言改为 150

---

## v1.3.0 — 2026-10-26 · ASRC 重构：单一时钟、单一口径、单一手段

> 按 [archive/PLAN_ASRC_REFACTOR.md](archive/PLAN_ASRC_REFACTOR.md) 的 P0–P5 落地。协议**行为**有三处变化：
> 目标水位口径改为总水位（`JITTER_TARGET_MS` 60 → `WATER_TARGET_MS`，含声卡缓冲）、
> 目标值按实机测量定为 **260 ms**（总延迟约 275 ms，见下「实机微调」）、
> 解码节流改由 `rtp::JitterBuffer::pull` 内部按解码缓冲判定。
> 两端必须成对升级：`JitterBuffer::pull` 签名从「播放头时间戳」改为「两级水位」。

**架构：一个时钟、一个观测量、一个执行手段（P4）**
- 删除 `PlayheadClock` 全套（base / 余数累加 / `offset` / `offset_frac` / `note_pcm_correction` /
  `note_ratio_correction`）：不再存在「设备帧 → 媒体时间戳」的换算链，也不再需要记住偏移
- 删除第二级有界回落：`Slip`、`slip_drop` / `slip_insert`、升余弦淡化几何、8 个 `SLIP_*` 常量、
  Kotlin `PcmSlip` 全部移除。重采样比率成为唯一执行手段
- 调度判据全部改为水位：`ring_ms >= DECODE_LIMIT_MS` → 暂停生产；
  `pipe_ms <= PLC_LEAD_MS` → 补 PLC。`played_frames` 不再参与任何播放判定
- 水位口径统一为 `water_ms = jb.water_ms() + ring_ms + device_latency_ms`（P1 的遗留不一致：
  控制目标不含声卡、PLC 截止点却扣了声卡，等效把 60 ms 目标悄悄抬到 70–80 ms）
- 诊断口径重建：`audible_ts = jb.next_ts() − (ring+device frames) × current_ratio()`

**漂移校正：前馈管速率 + 反馈管相位（P3）**
- 新增 `RateEstimator`：`(highest_ts, 到达时刻)` 观测对 → 每 1 s 一个桶只留**最小单向时延**
  （NTP min-filter 同源，排队不影响）→ 30 s 窗最小二乘拟合出钟差 `r̂`（钳 ±2%）与 σ（ppm）。
  桶数不足 6 个不发布估计；`resync`/epoch 变化与 `highest_ts` 同处 `reset()`
- `DriftController` 从「死区 + 线性满幅 + 逐次步进」改为**抗饱和 PI**：
  `PI_KP_PER_MS=0.00005`、`PI_TI_S=10`（≥5 s 才不把抖动积成变调）、`PI_MIN_UPDATE_MS=5`；
  计时改用**声卡已消费帧数**（断流时媒体时间不前进，用它会冻结积分）；低通与限速都按真实 `dt` 缩放
- 合成 `ratio = base_ratio × (1+ff) × (1+Δu)`：频率误差被前馈吃掉，反馈只修相位，
  工作点永远在 0 附近，稳态无静差

**重采样器：两点线性插值 → 多相 FIR（P2）**
- `audio.rs` / `StreamResampler.kt` 改为 **32 相 × 48 抽头 Kaiser 窗 sinc**（`CUTOFF=0.42`、`β=10`，
  每相按 DC 归一），每声道保留 49 样本历史，跨块相位连续
- 删除 `|ratio−1| < 1e-9` 的直通分支：直通与插值两条路径的群延迟不同（≈0.49 ms），
  切换本身就是一次跳变；恒定群延迟无害，且 12 kHz 幅度响应从 −3 dB 抖动降到 <0.1 dB
- 新增验收测试：`resampler_12k_amplitude_is_flat`（±0.005 比率下 12 kHz 幅度波动 <0.1 dB）

**实机微调（P0 采样，2026-10-26）**
- `JitterBuffer::water_ms()` 改用 `highest_ts − next_ts`：旧的「从 `next_ts` 起连续可解帧数」
  在队首乱序时瞬间塌到 0（3.4 万样本中 39 次），每次都会让 PI 误判「缓冲空了」而反向拉满比率
- `RateEstimator` 新增 `RATE_JUMP_MAX_SAMPLES`（2 s）：`highest_ts` 突跳（手机重连/断流补齐）
  而 `epoch` 未必变，旧窗口继续回归会出 ±2000 ppm 假前馈；超限直接整窗作废重算
- `WATER_TARGET_MS` 70 → **260**：网络长期到达率刚好 100 帧/s（发送端无锅），但会成批交付
  （中位 9 帧 = 90 ms）且每隔几十秒**断供 ~200 ms**（断供期只能靠 PLC 顶），而比率排水
  只有 5 ms/s。三轮对比：目标 70 时 PI 永久顶满 +0.5%（+3684 ppm ≈ 常年 6 音分变调）、
  水位 120–306 ms 慢锯、PLC 3–8 次/分；目标 210 时 PLC 1.7 次/分但尖峰仍能到 500 ms；
  目标 260 时水位中位 277 ms、max 328 ms、PLC 0.4 次/分、反馈量中位 −46 ppm、从未贴近钳位
- 环境结论：总延迟里约 230 ms 是本环境（Wi-Fi 省电 + AP 缓冲）必须的抖动缓冲；减小它只能
  在网络侧动（关手机 Wi-Fi 省电 / 5 GHz / USB 网络共享），不要靠压低目标去「赢」延迟

**诊断（P0）**
- 新增 `windows/src/diag.rs`：`UDP2CAL_ASRC_DIAG=<周期 ms>` 时把 `ring_ms/pipe_ms/jb_ms/water_ms/
  adjust_ppm/ff_ppm/sigma_ppm/buckets/played_s/highest_ts/next_ts/plc/underrun` 写入
  `%LOCALAPPDATA%\UDP2CAL\asrc_diag.csv`（最多 300 s），供实机调参用

**日志**
- 10 s 延迟行改为：`[Latency] 总延迟≈Nms（水位 W = 抖动 A + 解码 B，目标 260）声卡 C ms
  比率 ±x.xxx%（反馈 ±a ppm / 前馈 ±b ppm，σ c ppm，d 桶）`
- 30 s 统计行去掉「有界回落」，改为反馈/前馈量与估计器精度

**测试**
- Rust（protocol）56 项、Windows 20 项、Kotlin 50 项全绿；
  新增 PI 闭环仿真（`plant_step`）、估计器合成观测（`feed_estimator`）、调度阈值序断言

---

## 未发布 — 2026-10-25 · 漂移校正换代：受控重采样 + 有界回落

> **已被上一条的 v1.3.0 ASRC 重构取代**：本节引入的「有界回落」（`SLIP_*`、PcmSlip）
> 已整条删除，两点线性插值也已换为多相 FIR。保留本节仅为追溯当时的产品变更
> （码率、预缓冲门槛、发送端节拍整形），这三项仍然有效。
>
> 协议**行为**有三处变化：预缓冲门槛 40 → 30 ms、发送端新增 1 帧节拍整形、
> **码率上限 1000 → 512 kbps**。两端仍需成对升级。
> 规范同步修订：`PROTOCOL_V3_RTP.md` 4.7 / 7.2 / 7.7 / 7.9 / 7.10 / 7.14 / 8.1 / 九。

**码率与带宽（产品变更）**
- **取消「自动分配码率」档**。它的语义只是"用上限"，却额外强制开 VBR、关 VBR 约束，
  对用户来说是不可见的副作用；移除后 VBR 只由 DTX 联动强制
- 码率默认 **256 kbps**；上限 `BITRATE_MAX_KBPS` 1000 → **512**，两端同值
  （接收端用它钳制对端下发的值，跨端不一致会出现"界面显示 512、实际跑 1000"）
- 手动码率从 4 个 Chip（512/768/960/1000）改为**五档滑块**
  `64 / 128 / 256 / 384 / 512 kbps`（`BITRATE_STEPS_KBPS`）
- 新增 `snap_bitrate_kbps()` / `snapBitrateKbps()`：把任意值吸附到最近档位
  （等距取较小档，先钳制后吸附）。`Prefs` 读出时即吸附，历史配置里的
  768/960/1000 自愈为 512，旧的"自动(0)"自愈为默认 256
- 音频带宽从 5 个单选按钮改为**五档滑块**（NB/MB/WB/SWB/FB），版式与码率滑块一致
- 回归测试：`bitrate_clamped_to_512`、`bitrate_snaps_to_manual_steps`（Rust 与 Kotlin 各一套）

**设置即时生效（Android）**
- 根因：`OpusEncoder.update()` 写好了却**从未被调用**，所有编码参数只在编码器创建时读一次，
  改设置必须重开采集才生效（文档里"毫秒级热更新"的说法与实际不符）
- 发送循环每 100 ms 对齐一次 Prefs，参数变化时调 `enc.update()`：
  码率 / 复杂度 / 带宽 / DTX / VBR / VBR 约束 / FEC / 丢包率 / 信号提示，下一帧生效、不断流
- 语音↔音乐、测试音开关无法热改（`AudioRecord` 音源、AEC、`AudioTrack` 语音模式都在
  创建时定型），改为**自动重建采集链路**（复用既有 restart 通道，约 1 s 重连），
  不再需要用户手动停止再开始
- `encoderUpdate` 补 `OPUS_SET_DRED_DURATION(fec ? 50 : 0)`：创建路径有、更新路径漏了，
  导致运行期关 FEC 后 DRED 冗余仍在发（单帧体积不降）
- 编码器构造改为取**当前 Prefs 快照**并与 `appliedCfg` 共用同一份对象：重建链路时
  用户可能刚改过设置，用旧入参会把新设置丢掉
- 状态卡片的「带宽」一行以前恒为 `—`：`CaptureStatus.opusBandwidth` 声明了却
  **从未赋值**。现在运行时显示已生效值、未运行时显示已配置值；并把原来的
  「采样率」标签改成「输入采样率」，与编码带宽明确区分（前者是固定 48 kHz 输入）

**根因**

旧实现把时钟漂移当成"离散事件"处理：水位越过阈值就丢/插 5 ms，间隔 500 ms。
三个后果无法回避——每次编辑都是一次音频删除/重复，5 ms 的接缝只在尾部淡出 1 ms、
其余 4 ms 是硬切；它只在水位**已经偏离之后**才动作，水位长期在 120–180 ms 徘徊；
低水位一侧又因为"PCM 已提前写进声卡"而误判，形成永久 1% 的削/补。
听感就是持续细微的"咔嗒"。

**P1：受控重采样（主力）**
- 新增 `DriftController`：水位偏差经 150 ms 低通后映射到重采样比率的 ±0.5%，
  每 10 ms 更新、单次步进 ≤0.0001（1%/s 斜坡），死区 ±5 ms、满幅点 ±20 ms
- `AudioWriter` 的重采样比率改为 `源/设备 × (1 + adjust)`，相位跨块连续
- 新增 `PlayheadClock::note_ratio_correction`：比率造成的媒体时间偏移是连续量
  （u=0.5% 时每帧只有 2.4 个样本），用 f64 累积、只把整数部分入账；
  逐帧取整会吃掉近 17% 的校正量，表现为水位与播放头缓慢背道而驰
- Android 侧镜像实现 `StreamResampler`（交错立体声、相位连续）

**P0：有界回落（安全网）**
- 高带：水位 > 目标 +30 ms 且连续 5 次评估都在带内 → 丢 1 ms
- 低带：水位 < 目标 −10 ms → 插 1 ms
- 两次之间至少间隔 1 s 音频样本时间（每秒最多 1 ms），绝不连续触发；
  启动宽限 2 s；只在真实 PCM 帧上做
- 新增 `slip_drop` / `slip_insert`：48 样本升余弦交叉淡化，接缝两侧一阶连续。
  旧的"尾部淡出"被删除——淡出到零再接下一帧本身就是一个台阶
- 回落方向反了会被测出来：`drift_slip_low_band_inserts` /
  `drift_slip_rate_is_one_ms_per_second` / `slip_drop_is_crossfaded_not_cut`

**播放头与延迟**
- 播放头改用**可听位置**：`audible = played_frames − device_latency_frames()`。
  回调把 PCM 填进 WASAPI 缓冲时 `played` 就前移了，这段数据还要过引擎缓冲 + DMA
- `device_latency_us` 从 `OutputCallbackInfo::timestamp()` 的 `playback − callback` 实时读取
- 抖动缓冲新增 128 条到达记录，「总延迟估算」= `now − arrival(playhead_ts) + 声卡延迟`
- 状态栏显示 `延迟 N ms`；日志每 10 s 打印构成分解；新增
  [LATENCY_CALIBRATION.md](LATENCY_CALIBRATION.md) 说明如何实测校准一次

**P2：发送端与门槛**
- 发送端 1 帧节拍整形（Android `sendFrames` / Windows `reverse-capture`）：
  发送时刻钉在 10 ms 网格，落后 >4 帧重置而非补发；测试音循环原先自带一套节拍，
  与新整形叠加会导致半速，已删除
- `JITTER_START_MS` 40 → 30 ms（3 帧）：前提是水位由比率闭环维持，不再需要旧模型的安全垫
- Windows 输出显式请求 10 ms 缓冲（`BufferSize::Fixed`），驱动拒绝时回落默认值；
  cpal 0.15.3 的 `buffer_size_to_duration` 只是请求值：帧数→hns 换算会截断，
  共享模式下 WASAPI 还会把过小的周期向上取整到引擎最小周期，因此延迟一律以时间戳实测为准
- Android AudioTrack 缓冲 80 ms → 2 帧（20 ms），`PERFORMANCE_MODE_LOW_LATENCY` 常态化
  （minSdk 29），反向路径接入重采样

---

## 未发布 — 2026-10-25 · 第三轮质量审查修复（22 项）

> 审查报告：[CODE_REVIEW_2026-10-25.md](archive/CODE_REVIEW_2026-10-25.md)。
> 本轮全部为缺陷修复，**无新特性**；协议行为有一处收紧（序列号语义），因此
> Android 与 Windows 仍需成对升级。

**媒体面时序（阻断级）**
- 序列号改为与时间戳**同频**推进：发送端每 10 ms 帧无条件 `seq+1`，不论该帧是否真的发出
  （ACK 超时暂停、DTX 空帧、编码失败均不再例外）。旧行为会让断流恢复包被判定为"迟到"并永久丢弃
- 接收端插入算法调整顺序：`ext_ts < next_ts`（真迟到）与重复判定提前，
  "序号落后但时间戳合法"改判为**断点**并按时间戳重新对齐（新增 `stats.seq_realign` 计数）
- 修复：ACK 中断 0.2–3 s 后正向音频永久静音、DTX 结束/长断流后双向静音
- 回归测试：`jb_realigns_when_seq_lags_behind_ts`、`jb_long_gap_across_seq_wrap_still_recovers`（Rust 与 Kotlin 镜像各一套）

**Windows 侧音频路径**
- 输出环 `clear()` 不再由生产者写 `tail`：改为投递 `flush_to` 请求、由音频回调落地，
  `len()` 增加快照校验。修复 flush 与 pop 竞争时 `len()` 回绕成 `usize::MAX`
  导致解码线程永久停产
- 播放头改为统计**声卡真实输出位置**（欠载补的静音也计入），不再永久落后欠载量
- 新增并发回归测试 `ring_len_never_wraps_under_flush_race`

**控制面与连接管理**
- 反向发送目标的触发条件纳入源 IP 变化（手机 Wi-Fi 重连换 IP 后反向不再静音）
- `update_reverse_config` 移到绑定校验之后：未绑定设备无法改写当前会话的反向编码参数
- 控制面保活检查改为周期执行，不再依赖 `recv_from` 超时（RTP 持续到达时也会判定超时）
- 「已连接」改为由控制面绑定状态驱动，码率归零不再与连接状态混淆

**Android**
- `AudioPlayer` 的 `write/flush/stop/播放头读取` 统一加锁，消除 AudioTrack 并发
  `IllegalStateException` 静默吞没
- 测试音生成在落后节拍时用 `yield()` 而非 `delay(0)` 忙等
- 麦克风权限被拒后弹窗指引（含"去设置"跳转与返回后复检）
- `UdpSender.connect()` 失败路径回收已创建的 socket

**工具与文档**
- 日志轮转改为运行期按字节计数触发（不再只在启动时检查一次）
- `doctor --fix` 后自动复检，摘要不再恒定显示"待处理"
- `PROTOCOL_V3_RTP.md` 4.4 / 7.4 / 7.9 / 8.1 同步修订，删除抖动缓冲侧冗余的 `timestamp_offset`

---

## v1.2.0 — 2026-10-24 · 协议 v3：RTP/Opus 媒体面 + 播放头时钟

> 一次干净断代的重写：v2 客户端无法连接 v3 客户端，两端必须同时升级。
> 规范见 [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md)。

**媒体面换成标准 RTP**
- 12 字节 RTP 固定头（V=2/P=0/X=0/CC=0，PT=111，48 kHz），负载就是 Opus 包本身
- 固定 10 ms 帧（480 采样）；负载上限 1275 字节，RTP 包上限 1287 字节，UDP/IP 上限 1315 字节
- 序列号 16 位 + 时间戳 32 位，均用有符号差值扩展到 64 位；回绕不清空缓冲
- `M=1` 语义：会话首包 / DTX 结束 / 时间戳不连续后的首包；只有「M=1 且跳变 >200 ms」才重同步

**控制面 v3**
- 15 字节控制头首字节 `0x03`；删除 `is_audio / codec / sample_rate / bitrate / seq_num` 位域
- `CONNECT` 固定 15 字节（反向端口、正向 SSRC、PT、帧长、Opus 参数、反向码率、丢包率）
- `CONNECT_ACK` 固定 6 字节（反向 SSRC、PT、帧长）
- `DISCOVER_REPLY` 携带 `listen_port`（不再假定 44044）与 ≤254 字节设备名
- 控制包与正向 RTP 共用一个 socket，按首字节解复用；`TYPE_DATA` 废弃，收到即丢

**接收端时钟模型**
- 声卡播放头是唯一音频时钟：`playhead_ts = base + played_device_frames + timestamp_offset`
- 抖动缓冲只在播放头到期时生成 PLC，连续 12 帧后输出静音但保持 PLAYING
- 漂移校正改为水位驱动（>120 ms 丢 5 ms / <20 ms 插 5 ms，间隔 500 ms 音频时间），
  删除 3 秒 EMA、`recv_timeout(30ms)`、60 ms PLC 计时、`Instant` 重排衰减
- Windows 解码线程预解码深度钉在 ~40 ms，由 cpal 回调 `unpark` 唤醒

**发送端**
- Android 采集协程直接 `read → encode → RTP → send`，删除 `Channel<ShortArray>(3)`、`ShortArrayPool`、双协程
- Windows 反向发送改为 WASAPI 事件驱动 + 10 ms 组帧，删除 2 ms 轮询与 3 秒 `pcm_buf` 上限
- 编码失败/发送失败：序号仍 +1（让对端看到缺口），时间戳照常 +480；DTX 空帧不占序号

**包长保护**
- 编码缓冲直接取 1275 字节，超限整帧丢弃、计数，绝不截断
- 手动码率档位改为 512 / 768 / 960 / 1000 kbps，1024 kbps 被禁止（1280 字节会越界）
- 新增回归测试：`windows/tests/reverse_max_bitrate.rs`（禁止档位也不得产出 >1275 字节）

**文档**
- 新增 `docs/PROTOCOL_V3_RTP.md`（现行规范）；`docs/PROTOCOL.md` 降级为 v2 历史存档
- `docs/ARCHITECTURE.md` 重写管线、线程、时钟模型与漂移校正章节

**联机实测修复（2026-10-24 19:00，真机"卡塔"）**
- 反向发送：静音补齐改为"端点空闲 >200 ms + 10 ms 墙钟节拍"双重约束。原实现在事件等待
  超时时无条件补帧，与事件带回的 20 ms 数据叠加，实测 3092 包/30 s（103 pps，超实时 3%），
  接收端缓冲十几秒即被灌满
- 抖动缓冲：超出重排窗口（`next_seq+64`）的包改为**只丢弃该包**，不再整块重同步。
  原逻辑会把已缓冲的 64 帧（640 ms）一起丢掉，听感即"卡塔"；现在只会在播放头走到时
  产生一次 10 ms PLC
- 诊断 I/O 移出实时线程：`logf!` 是同步写盘，实测每 30 s 打断一次反向 RTP（详见"30 s 破音"）
- 反向发送线程的配置检查由每帧改为 500 ms 一次，实时路径不再有锁流量
- 两端新增重同步原因日志（`反向重同步：<原因> | nextTs=… 水位=…`）与 `发送中断` 计数
- **采集侧整帧累积**：`AudioRecord.read` 允许返回不足 480 采样，原实现把余量补零后当整帧发送
  → 等于丢音频 + 帧率翻倍（实测 190 包/秒，PC 端 5730 包里 2374 包被判超窗丢弃）。改为累积到
  整 480 采样再编码
- 首包只建立基准，不再推进 `epoch`（避免上层白重建一次解码器、也不再产生"首个包"伪重同步日志）
- 漂移校正：高水位按绝对值**限速排空**（>300 ms 每 500 ms 削 5 ms；200–300 ms 每 2 s 削 5 ms；
  <200 ms 不动），低水位仍只按趋势补偿


## 未发布 — 2026-10-24 · 抖动与省电修复（波形中断问题）

> 真机现象：双向音频周期性出现 10~50ms 中断，切 app 加重。日志定位为
> Wi-Fi 省电聚合（停顿→突发交替，`丢样` 最高 26K/s，但也有 60s 完全干净的窗口）。

**Wi-Fi 省电锁（源头）**
- Android `CaptureService` 采集期间持有 `WIFI_MODE_FULL_LOW_LATENCY` WifiLock，停止时释放（此前全 App 无任何 WifiLock）

**双重补偿去重（放大器）**
- 停滞兜底计时器补过的帧记入 `pendingConcealed`，事件驱动 `lost` 先扣除再补差额——同一段丢失不再补两遍（修复超产 → 环形缓冲溢出 → 丢样暴增）
- Windows 计时器阈值 100→60ms（去重后可安全下调，补偿恢复更快）

**自适应重排窗口（放大器）**
- `ReorderBuffer` 窗口 2 → 2~16 动态调整（NetEQ 思路）：按乱序/迟到深度 EMA 扩窗，把"迟到"变"等待"；干净网络收敛回 2（低延迟优先）；无事件 5s 估计减半
- Rust 与 Kotlin 双端同步实现；新增自适应行为单测

**docs**
- BUILD.md PLC 表新增自适应窗口与 WifiLock 条目

---

## 未发布 — 2026-10-24 · Opus 同源 ML 特性与反向链路修复

> 本轮围绕「Windows 端接入共享 opus-src 1.6.1」展开：启用 ML 特性（Deep PLC / DRED）、
> 重写丢包隐藏为事件驱动、修复反向串流自动码率无声。

**Opus 共享源码树（构建）**
- Windows 端经 `[patch.crates-io]` 接入仓库根 `opus-src/`（1.6.1），替代 audiopus_sys 内置的 1.3.1，与 Android 完全同源
- `vendor/audiopus_sys` 副本：build.rs 解析 `OPUS_SOURCE_DIR` → 默认回落 `../../opus-src`；CMake 强制 Release（dev profile 的 /MDd 调试 CRT 与 rustc /MD 不兼容，LNK2001）
- 开启 `OPUS_DEEP_PLC` + `OPUS_DRED`（OSCE / QEXT 保持关闭），两端产物各增约 2 MB
- `vendor/audiopus` 副本新增 `Decoder::set_complexity`（Opus 1.5 解码器接口）与 `Encoder::set_dred_duration`（请求码 4050，1.3.1 头文件所无）
- vendor 目录瘦身：仅保留 `Cargo.toml` + `LICENSE` + `src/**`，自写 README 记录本地修改

**丢包隐藏（PLC）——事件驱动**
- `ReorderBuffer::insert_and_drain` 回调新增 `lost` 参数：大跳变重同步时携带确切丢包数，解码端先精确补偿再解码真包（Windows 与 Android Kotlin 端同步改造）
- 计时器降级为整流停滞兜底（DTX/断流）：Windows 100ms / Android 80ms，远大于乱序窗口；修复计时器式 PLC 与乱序等待叠加导致的 `dropped` 持续增长（实测 ~145K/分钟）
- Windows 接收端补 PLC：此前丢包直接静音；Android 反向接收端新增 `decoderPlc` JNI + 40ms 轮询
- Deep PLC 运行时激活：Windows 全部 5 个解码器复杂度=5；Android 解码器创建时设 5
- DRED：编码端跟随 FEC 开关（开启时 500ms 冗余，码流 +12~32 kb/s）；两端同为 1.6.1，互操作无兼容问题

**反向串流自动码率无声（真机排查定版）**
- 自动码率（bitrate_kbps=0）在 PC 反向编码器上的映射由 `Bitrate::Max` 改为**固定 1024 kbps VBR**（1280 B/10ms 帧，1472 上限内留余量）
- 真机 A/B 实测：600/700/1024 正常，2048 与 Max 无声；Max 在离线环境无法复现（恒定 638B），疑似真机链路额外约束，工程上弃用
- 自动码率下手机端强制 VBR 并关闭 VBR 约束（编码器/动态同步/keepalive flags 三处 + UI 灰显）
- 新增 `UDP2CAL_REVERSE_AUTO_BR` 环境变量诊断覆盖口；反向链路 30s 诊断汇总（发包数/编码错误/超限丢弃/零长帧）
- 回归测试 `windows/tests/reverse_max_bitrate.rs`：Max/2048k/1024k/960k 编码与手机端等效解码

**docs**
- FEATURES：自动码率/VBR/FEC 条目更新；LEGAL：audiopus/audiopus_sys 许可证修正为 ISC 并补 vendor 说明

---

## 未发布 — 第二轮质量审查修复（24 项）

> 详细根因与修复方式见 [BUGFIX_V2_ERA.md](archive/BUGFIX_V2_ERA.md)，完整报告见 [CODE_REVIEW_ROUND2_2026-10-23.md](archive/CODE_REVIEW_ROUND2_2026-10-23.md)。

**windows（`udp2cal`）**
- 反向捕获：解析端点混音采样率，非 48 kHz（如 44.1 kHz）在编码前重采样，修复音高偏差 8.8%
- 反向编码：仅在下发配置真正变化时才调用 `opus_encoder_ctl`，消除每秒一次的状态重置
- 托盘：创建失败不再 `panic`，降级为"关窗即退出"并提示
- 停止反向线程改为异步 `join`，不再阻塞 UI/执行器线程
- 新增落盘日志（`%LOCALAPPDATA%\UDP2CAL\udp2cal.log`，2 MiB 轮转），全部 `eprintln!` 迁移
- 新增音频诊断计数器并在界面/日志中展示（重采样 / 丢样 / 欠载）
- 发现服务加按源 IP 的令牌桶；设备 ID 生成混入 OS 熵
- 接收路径改用有界载荷缓冲池；`AudioInitState` 枚举化；提示级别枚举化
- 底部状态区改为**单行**并按状态切换：未启动=广播地址；已启动=广播地址+广播中；已连接=音频诊断+反向串流状态。去掉与顶部重复的"已连接手机端/已重新连接/已断开"提示，窗口保持 320×290（成品 322×322 正方形）
- 顶部 P2P 标识去掉设备识别码，仅显示 `● 已占用`
- 地址卡片两态统一锁定 32px 行高，消除启动/停止切换时 1.2px 的高度跳变（text_input 固有高度 30.8px）

**android（versionCode 6 / v1.1.2）**
- 修复停止采集时可能由 `ClosedSendChannelException` 导致的进程崩溃
- 修复断连后 `p2pConnected` 以 100 Hz 翻转：改为 ACK 时效判定
- 修复麦克风失效时 `AudioRecord.read` 的 100% CPU 紧循环
- 修复模式切换后正常停止时 `UdpSender`/ACK 线程泄漏
- 反向流新增重排与去重（`Udp2CalProtocol.ReorderBuffer`）
- 修复 `AudioPlayer` 队列溢出时立体声相位错位
- `UdpSender.send()` 去掉每帧协程调度；设备 ID 改用 `SecureRandom`
- 显式声明 `androidx.core:core-ktx`
- 新增协议层 JVM 单元测试 17 项（`Udp2CalProtocolTest`）

**protocol（`udp2cal-protocol`）**
- `generate_device_id()` 混入 OS 熵与进程号，不再可由时间戳推算
- 文档标注码率字段为保留字段、码率换算函数为规范参考实现

**仓库**
- 修正 `.gitignore` 中失效的"构建产物"规则

**构建 / 依赖**
- libopus 源码树从 `android/app/src/main/cpp/opus-src` 迁至仓库根 `opus-src/`，作为 Android 与 Windows 共用的唯一副本
- libopus 1.5.2 → 1.6.1：仅取 1.4–1.6 的缺陷修复与纯增量 API（新增 9 个 `*24` 接口），`OPUS_OSCE` / `OPUS_DRED` / QEXT 保持默认关闭
- Android 原生库体积 +3.7%（arm64-v8a / MinSizeRel：1 514 304 → 1 569 744 B）

---

## v1.1.2 — 2026-10-23 · 移除旧版 Android 客户端兼容链

不再保留旧版本适配：`windows/` 与 `protocol/` 中所有为旧版 Android 客户端（v1.1.1 及更早）服务的分支被彻底删除，v1.1.2 起的 PC 端只与 `android/` 互通。

**protocol（`udp2cal-protocol` 1.1.2）**
- 删除版本探测函数 `is_v2_packet()`，包头首字节严格等于 `PROTO_VERSION`，不符合即丢弃
- 移除"旧 v1（首字节 `0x80+`）拒绝"说明与 `test_reject_v1` 测试

**windows（`udp2cal` 1.1.2）**
- `main.rs`：删除 CONNECT 载荷 `bit0=low_perf` 解析；反向发送器不再接收低性能标志
- `main.rs`：P2P 状态移除 v1 音频流兼容分支，音频仅在 `DEVICE_BUSY` 且 device_id 匹配时被接受
- `capture.rs`：删除低性能反向分支（16kHz 单声道 / 64kbps / complexity=1 / 3:1 降采样），反向串流固定 48kHz 立体声全频带
- `capture.rs`：删除仅低性能路径使用的 `FRAME_SIZE_16K`、`CODEC_MONO`、`CODEC_STEREO` 与单声道下混缓冲

**android（`1.1.2`，versionCode 6）**
- CONNECT 标志位由 `0x03` 改为 `0x02`，彻底移除 `bit0=low_perf` 语义（bit0 保留固定 0）
- 关于页版本号同步为 v1.1.2

> ⚠️ 破坏性变更：v1.1.1 及更早的 Android APK 无法连接本版 Windows 端。

## v1.1.0 — 2026-06-10 · 正式版发布

三端代码审查 + 许可证合规 + GPL-3.0 开源。

- GPL-3.0 许可证规范化（`LICENSE` 文件 + README 声明 + Android 关于页 GPL 合规文字）
- `build.rs` 硬编码 Windows Kits SDK 路径改为动态检测（`find_rc_path()`）
- 所有 Kotlin data class 标注 `@Suppress("ArrayInDataClass")`
- 全链路最终代码审查确认

## v1.1.0-hotfix3 — 2026-06-10 · 三端代码审查修复

- `android/`：WakeLock 无限期持有 + AEC 释放 + 模式切换时序修正
- `windows/capture.rs`：编码循环 Vec 复用消除高频分配
- Kotlin `Protocol.sampleRateToHz` 对齐 Rust 48000

## v1.1.0-hotfix2 — 2026-06-10 · 全链路低延迟

- 端到端延迟 500ms → 50~80ms
- Opus 正反向编码实时同步
- UI 重构（状态卡片 / 测试音 / 关于移入高级设置）
- 默认复杂度 10 + 自动码率；高刷新率屏幕适配

## v1.0.9.2 — 2026-06-08 · P2P 独占增强

- Win 端异设备 CONNECT 静默拒绝（不推送 StatusUpdate，消除码率/电平跳动）
- Android 端保活恢复持续发送

## v1.0.6 — UI 与稳定性重构

- UI 卡片布局 + 动态 VU 色彩表 + 按钮交互反馈
- 全局单例音频守护线程根除反复启停泄漏
- `udp_receiver_stream` 参数化消除跨线程注册表竞态
- EMA NaN/Infinity 防线
- 200ms 防抖 + 实时端口校验

## v1.0.5 — Windows 接收端初始架构

- Windows 接收端初始架构
- 局域网广播发现服务

---

## 相关变更记录

| 日期 | 主题 | 文档 |
|------|------|------|
| 2026-10-23 | 移除旧版 Android 客户端兼容链（破坏性变更，v1.1.2） | 本文 v1.1.2 |
| 2026-06-10 | GPL 许可证合规 + 最终代码审查（4 项） | [BUGFIX.md](BUGFIX.md) |
| 2026-06-09 | 全链路低延迟优化（500ms → <100ms） | [BUGFIX.md](BUGFIX.md) |
| 2026-06-09 | 全面改名 UDP2Mic → UDP2CAL + 广播控制 | [BUGFIX.md](BUGFIX.md) |
| 2026-06-09 | 双向音频串流 + AEC 移植与修复 | [BUGFIX.md](BUGFIX.md) |
| 2026-06-07 | Android 端 UDP 乐观连接修复 | [BUGFIX.md](BUGFIX.md) |
