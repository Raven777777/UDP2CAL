# UDP2CAL Bug 修复记录

> 只记录**现行代码**（协议 v3）的 bug 根因与修复方式，按时间倒序。
> v3 重写之前的记录已归档到 [archive/BUGFIX_V2_ERA.md](archive/BUGFIX_V2_ERA.md)：
> 那些条目涉及的模块（`Channel`/`ReorderBuffer`/`ShortArrayPool`/v2 音频头）
> 在当前代码里已不存在，留在本文只会误导。
>
> 相关文档：[版本历史](CHANGELOG.md) · [架构说明](ARCHITECTURE.md) · [文档索引](README.md)

---

## 2026-12-08 — AOA Bulk 分帧 O(n²) 拷贝与每帧分配

| | |
|---|---|
| **模块** | Windows `usb/frame.rs`；Android `usb/AoaLink.kt` / `usb/AoaTunnel.kt` |
| **现象** | 64 KiB Bulk 读约 650 帧，分帧 CPU 远高于内存带宽应有限；Android 端每帧额外 2~3 次 ByteArray 分配/复制 |
| **根因** | `FrameReader::next` 每帧 `to_vec()` 后再 `buf.drain(..n)`，把剩余缓冲整体前移，批内总拷贝 O(帧数 × 批大小)；Android 读线程 `pending.copyOfRange`、隧道 `frame.copyOfRange`、写线程 `ByteArrayOutputStream` + `toByteArray` 每帧各复制一次 |
| **修复** | Windows 改读游标 + 借用切片：每帧零分配、零搬移，`push` 仅在已消费前缀 ≥4 KiB 时摊还压缩；隧道 Bulk 读缓冲 8→64 KiB。Android 改借出 `(array, offset, length)` 窗口，`DatagramPacket` 直接引用；写线程复用 64 KiB batch 合并已入队帧，一次 `write`，反向地址缓存 |
| **验证** | 同机 650×100B 帧 × 20 000 次：16.88 s → 0.085 s（≈190×，`cargo run --release --example frame_bench`）；protocol 113、Windows 89+2、Android `compileDebugKotlin` 通过；未执行真机 USB 音频回归 |

---

## 2026-12-01 — armeabi-v7a 链接失败（`DNN_COMPUTE_LINEAR_IMPL` 未定义）

| | |
|---|---|
| **模块** | `opus-src/dnn`（Android 32 位 CMake 构建） |
| **现象** | `:app:buildCMakeMinSizeRel[armeabi-v7a]` 链接 `libopus_jni.so` 时 `ld.lld: error: undefined symbol: DNN_COMPUTE_LINEAR_IMPL`（由 `nnet.c.o` 的 `compute_generic_dense`/`compute_generic_gru`/`compute_glu` 引用），arm64-v8a 正常 |
| **根因** | Opus 1.6.1 两处条件不一致：`dnn/nnet.h` 在 `OPUS_HAVE_RTCD && (OPUS_ARM_MAY_HAVE_DOTPROD \|\| OPUS_ARM_MAY_HAVE_NEON)` 时把 `compute_linear` 重定向到查表；`dnn/arm/arm_dnn_map.c` 却只在 `OPUS_ARM_MAY_HAVE_DOTPROD` 下定义该表。armeabi-v7a 的编译宏只有 `OPUS_ARM_MAY_HAVE_NEON(_INTR)`，于是引用存在、定义被条件编译掉（同文件的 activation/conv2d 表已经是 `(DOTPROD \|\| NEON)` 条件） |
| **修复** | `arm_dnn_map.c` 数组定义条件改为 `((OPUS_ARM_MAY_HAVE_DOTPROD \|\| OPUS_ARM_MAY_HAVE_NEON) && !OPUS_ARM_PRESUME_DOTPROD)`；无 DOTPROD 时 `MAY_HAVE_DOTPROD(compute_linear)` 本就回落到 `compute_linear_neon`，表内容无需改动。属于 vendored 源码的本地补丁，已记入 [BUILD.md](BUILD.md)「Opus 源码共用」；2026-12-06 起源码树不再入库，补丁由 `scripts/udp2cal/opus.py` 在拉取后自动应用 |
| **验证** | `build.bat android --abi armeabi-v7a --release` 与 `--abi arm64-v8a --release` 均 BUILD SUCCESS（4526 KB / 4707 KB）。未执行 v7a 真机听感验证 |

---

## 2026-11-26 — Windows 双开唤醒、防火墙误报与"X 关闭失效"修复

| # | 模块 | 现象 | 根因 | 修复 |
|---|---|---|---|---|
| 1 | Windows 防火墙（`firewall.rs`） | 管理员启动一次后，第二次普通启动报"防火墙规则添加失败"，尽管第一次管理员建好的规则完全有效 | 每次启动都无条件"先删后加"（`netsh delete` + `netsh add`），普通权限下两条命令都失败；delete 被静默忽略，add 失败被当作错误展示 | 增删前先经防火墙 COM API（`INetFwPolicy2`）检查：**枚举全部规则**并要求"恰好一条同名规则完全覆盖"（规则名与程序路径均不区分大小写、端口集合精确、UDP/17、入站、Allow、已启用、`Profiles=all`、`RemoteAddresses=LocalSubnet`、`LocalAddresses=*`）——范围项缺失会把历史版本（曾用 `profile=private`/无 `remoteip`）留下的不适用旧规则误判为匹配；同名重复（含大小写变体，防火墙按不敏感匹配）也不误判，枚举中断视为"未确认"（判定逻辑为纯函数 `rule_confirmed`，有表测试）。COM 检查失败回退原增删路径，行为不劣于以前 |
| 2 | Windows 单实例（`tray.rs`/`app.rs`） | 双开弹窗不置顶且多余；弹窗唤起后的窗口点"X"关闭失效，只能托盘双击恢复 | 第二实例用裸 `ShowWindow(SW_RESTORE)` 显第一实例窗口，但 winit 内部可见性标志仍是"隐藏"；之后 `set_mode(Hidden)` 在 winit `apply_diff` 里 diff 为空提前返回，**不执行隐藏**。托盘双击走 iced 自己的 `set_mode(Windowed)` 才把状态同步回来 | 删除弹窗与 `msg.already_running` 文案。第一实例启动时创建命名自动复位事件 `UDP2CAL_ShowWindow_Event`（默认 DACL 即可：能通过单实例互斥锁闸门的进程必然也被事件放行，两者由同一 token 创建）；第二实例 `FindWindowW` → `AllowSetForegroundWindow(目标pid)` 让渡前台权限 → `OpenEventW`+`SetEvent` 后退出；第一实例在自己的事件循环里经 `Message::ShowWindow` 弹窗（`iced::window::minimize(id,false)` 解除最小化 + `set_mode(Windowed)` + `gain_focus`，全部走 winit，状态始终同步）。两级转发通道用**背压式发送**（`blocking_send`/`Sink::send`），通道满只会阻塞专用等待线程、不丢信号、订阅不失效。信号不可用（如运行中的是旧版本）才回退裸激活 |
| 3 | Windows 退出（`tray.rs`，2 的修复引入的回归） | 托盘菜单"退出"后进程不退出、程序无响应 | 唤醒事件等待用了 `tokio::task::spawn_blocking` + `WaitForSingleObject(INFINITE)`；iced 退出时 drop 内部 tokio Runtime，而 Runtime 的 drop **无限期等待所有 blocking 池任务结束** | 等待循环改放普通 `std::thread`（不占 blocking 池、进程退出随之终结），经 tokio 通道转发信号；接收端断开后线程下次信号时自行退出 |

**验证**：Windows 80 单测 + 2 集成全过（含端口/路径纯函数表测试、`rule_confirmed` 判定表测试、唤醒事件可开可触发的自动测试、环境变量门控 `com_check_hits_stored_rule`）；COM 检查命中/不命中路径实测；双开仅剩单进程且无回退日志；"X 隐藏 → 双开唤起 → 再点 X"与"最小化 → 双开唤起（解除最小化）"全流程实测通过；实机确认托盘退出、唤起与菜单正常。审查轮：两个子代理按 ponytail-review 标准审查（防火墙 1 必修 + 单实例 4 应修），独立验证代理确认 7 项全部修复并新发现 2 个应修（同名判定大小写不敏感、判定逻辑纯函数化+表测试），已修复。

---

## 2026-11-18 — v1.5.3 全仓审查修复

| 模块 | 现象 | 根因 | 修复 |
|---|---|---|---|
| RTP 抖动缓冲 | 非整帧时间戳重同步后，旧时间线迟到包会再次触发重同步并清空新缓冲 | 相位检查先于 `ext_ts < next_ts` 迟到检查 | 迟到包优先丢弃；新增旧迟到包不改变 epoch/水位的回归测试 |
| Windows / Android 接收 | 同 SSRC 发送线程重启并回退时间戳后，持续收到包仍永久静音 | 被 jitter 丢弃的包也刷新空闲计时，1 s reset 永不触发 | 仅被接纳的 RTP 包刷新 idle 时间；超时后的首包先 reset 再入队 |
| Windows 配对 | 已配对设备断开超时后，同 device_id 的另一来源 IP 可自动接管会话并收到回传音频 | 持久配对只存公开 device_id，忙状态重置时源端点也被清空 | 批准时保存来源 IP；同 IP 自动重连，新 IP/旧配置缺 IP 时重新确认 |
| Windows / Android FEC | 尾部洞 hold 期间包刚到时，可能把当前包当作前一帧的 FEC 载体 | PLC 与 `peek_current` 分两次加锁；hold 不推进播放头 | 仅当本次 PLC 在 pull 时已推进播放头才执行 FEC 前瞻；尾部 hold 退回正常 PLC |
| 构建脚本 | 手工代理认证信息可能写入日志；安装失败可能自动卸载清除设置；doctor 可能使用错误 JDK/SDK | 日志回显原代理参数、失败后无提示卸载、JDK/SDK 选择与 Gradle 实际环境不一致 | 拒绝带凭证 URL、日志脱敏；降级使用保数据安装且不自动卸载；doctor 遵循显式 JDK 与各项目 local.properties |
| Android 采集生命周期 | 自终止后 Wi-Fi 低延迟锁未释放；正常停止可能显示麦克风读取错误 | 失败清理只释放 WakeLock；取消的阻塞 read 返回负值仍报告硬件故障 | 无待重启链路时释放 Wi-Fi 锁；仅活动协程的负读才上报 stall |

**验证**：protocol 98、Windows 57 单测 + 2 集成、Android 74 项 JVM/JNI、Python 51 项测试通过。未执行 Android/Windows 真机音频与 Wi-Fi 漫游测试。

---

## 2026-11-13 — 全仓审查修复：采集重启竞态、doctor 假成功与管道泄漏

| | |
|---|---|
| **模块** | Android 采集生命周期、构建诊断与 Python 子进程 runner |
| **现象** | 运行时改音频设置与停止采集并发时可能重新启动；旧会话硬件故障清理时可能丢掉用户明确发起的新会话；`doctor` 遇到缺失依赖仍返回成功，`doctor --fix` 也未补装缺失的 SDK 组件；重复运行子进程会留下未关闭的管道 |
| **根因** | 重启请求与停止清理未统一串行；显式启动与自动重试共用同一状态；doctor 未把 SDK 组件问题计入结果且修复后不复检；runner 未关闭子进程输入/输出管道 |
| **修复** | 生命周期状态统一在 `lifecycleLock` 下更新，并区分显式启动与自动重试；doctor 计入阻塞项、补装 SDK 组件并复检；runner 在清理路径关闭两端管道 |
| **验证** | Python 30 项测试（`ResourceWarning` 按错误处理）通过；`doctor --fix`、Android 单元测试和 `assembleDebug` 通过；protocol 71 项、Windows 49 单测 + 2 集成测试及 release 构建通过。Android 真机采集生命周期仍待验证 |

## 2026-11-12 — Windows 端 8 kHz 输出导致高音被切除（cpal 0.18 回归）

| | |
|---|---|
| **模块** | Windows 播放路径（`windows/src/audio.rs`） |
| **现象** | 手机升级安卓系统后（时间上巧合），链路声音“发闷”：高频全部消失；改任何手机端/应用设置均无效 |
| **根因** | 依赖升级 `c1524db`（11月4日）把 cpal 从 0.15.3 升到 0.18.2。0.18 的 WASAPI 后端对**输出**设备不再探测格式（`usable = is_output \|\| …`），于是枚举出 8000–384000 全部“可用”采样率范围；而 `pick_output_config` 的排序键（格式 → 单声道 → 声道数）**不含采样率**，选中列表第一个 f32 范围 = **8000 Hz**；`start_audio` 发现 48000 不在该范围内，退到 `with_max_sample_rate()` 兑底，以 **8 kHz** 开流。48 kHz 解码源被 FIR 重采样到 8 kHz（通带 ≈0.42×8k ≈ 3.4 kHz），高音被整体切除 |
| **误诊过程** | 日志曾显示“输出设备 8000 Hz”，但时间上与手机系统更新重合，先查了安卓端（HAL 48 kHz 四麦克风直采、无效果链，均正常），后用 1.5.1 旧版 win 源码 A/B（声音正常）才锁定 win 端；对拍 cpal 0.15.3（探测式枚举，同设备只有 48000 范围）与 0.18.2（不探测，枚举全部率）双向闭环 |
| **修复** | `pick_output_config` 排序键最前新增“覆盖 48000 Hz 的范围优先”（`output_config_sort_key`，含回归测试）；无法覆盖 48 k 的设备仍走原兑底逻辑不变 |
| **验证** | 真机（VB-Cable，0.18.2）枚举不变，修复后 pick 选中 min=max=48000 f32 范围；`cargo test` 49+2 全过。诊断方法：播放端日志 `就绪：输出设备 XXXX Hz` 直接显示实际开流采样率 |

## 2026-10-28 — 全流程审查加固（8 项）

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Windows 控制面 | 规范定义全零 `device_id` 无效，但空 ID 仍可进入绑定状态机 | 控制头只校验消息类型，没有复用 `is_valid_device_id()` | CONNECT/DISCOVER_REQ 统一通过 `is_valid_control_header()`；新增全零 ID 回归 |
| 2 | Windows 发现 | 按源 IP 的限流表只做 30 s 清理，没有容量上限 | UDP 源地址可伪造，持续的新源会在清理前累积 | 增加 1024 源硬上限；已有源仍按 5 次/秒处理，新增容量/复位测试 |
| 3 | Windows 依赖 | `anyhow`、`memmap2`、`tokio` 命中 RustSec unsound advisory | 锁文件版本低于修复版本 | 更新至 1.0.104 / 0.9.12 / 1.54.1，无 major 升级 |
| 4 | Windows 定时器 | `HiResTimer` 只在线程内使用，却声明 `unsafe impl Send/Sync` | 备用高精度等待实现遗留了过宽的线程安全承诺 | 删除两个 unsafe impl，未来跨线程误用由编译器拒绝 |
| 5 | 协议实现 | `StepAbsorber::last_water_ms` 只写不读 | 旧单 tick 增长判据遗留字段 | 删除私有死字段并同步注释 |
| 6 | Android 协议 | `ConnectPayload.isValid()` 只校验 PT、帧长和 SSRC | Kotlin 门面校验落后于 Rust 真源 | 补齐复杂度、signal、bandwidth、保留 flags、packet loss 校验 |
| 7 | Android 配置 | complexity 写入钳制为 1–10，读取原样返回 | 历史/损坏配置可形成持续非法的 CONNECT | 读写统一使用 `sanitizeOpusComplexity()` 并增加极值测试 |
| 8 | Android 采集 | `AudioRecord` 创建缺少显式权限检查；Lint 报 3 个 `MissingPermission` | 只依赖 Activity 启动前检查与外层通用异常 | 采集入口检查 `RECORD_AUDIO`，撤权时返回稳定错误 |

### 验证

- protocol 80、Windows 44 单测 + 2 集成、Android 64 项 JVM/JNI 测试全部通过。
- Android `assembleDebug`（含 CMake/C/JNI）与 Lint 通过；Lint 为 0 errors / 16 warnings。
- Windows `cargo build --release --locked` 通过。
- RustSec：0 vulnerabilities / 6 warnings（基线为 9 warnings）。
- Miri 未执行：稳定版 Windows MSVC 工具链没有该组件。

> 完整审查与保留风险见
> [archive/CODE_REVIEW_2026-10-28.md](archive/CODE_REVIEW_2026-10-28.md)。

---

## 2026-10-28 — 传输层调优 / 反馈门控 / FEC 重建（10 项）

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Windows 反向 | `[Pacer]` 迟到稳定在 15.8 ms，10 ms 网格被打散，积压帧偶发连发 | ①`std::thread::sleep`/WASAPI 事件超时受系统定时器分辨率（15.6 ms）限制；②槽位偏移一旦形成就被逐帧复制，永远到不了"落后 4 帧"的旧重置阈值 | 新增 `hires.rs` 高精度可等待定时器；槽位迟到半个帧就重锚（`slot_is_late`/`advance_slot`），重锚值取 `now + gap` 而非 `now`（否则当轮连发） |
| 2 | Windows 反向 | `[Pacer]` 出现过 `max=7968153us` 的假迟到，把窗口均值从 0.3 ms 拉到 4.2 ms | 迟到统计把"停顿多久"当成"网格多准"：PC 空闲 8 s 后恢复放音，第一帧的槽位还是 8 s 前那个 | 重锚的帧只累加 `reanchors`，不计入 `late_*`；日志加 `重锚=` |
| 3 | 三端 | 预缓冲阶段反馈积分被压到 `-PI_INTEGRAL_MAX`（日志指纹 `反馈 -1100ppm`），起播后需 ~80 s 退饱和，水位长期偏高 | 反馈支路只判 `rtp_idle`，没判"是否真的在出声"；预缓冲时水位必然低于目标，PI 一路积分到负饱和 | 改为 `!rtp_idle && playing`（Windows `jb.is_playing()`、Android `jitter.playing`），不出声时冻结并 `reset()` |
| 4 | Windows 播放 | PCM 环长期满载，可听位置永久落后一个环容量 | `Ring::push` 满时丢**新**样本：环保持满载，多出的延迟再也散不掉 | `Ring::push_latest`：满时投递 `request_flush` 丢未播旧数据（`tail` 仍归消费者），计 `满丢旧数据` |
| 5 | 双端接收 | 一次 >100 ms 的到达停顿会连丢 3 帧 = 30 ms PLC，听感"音量塌一下" | 接收端只有 PLC 一条补洞路径，而 Opus 的 LBRR 冗余就在**下一个包**里，却没有"前瞻不消费"的入口 | `JitterBuffer::peek_current` / `jbPeek` + `decode_fec` / `decoderDecodeFec`：先 FEC 重建，下一个包也没到才 PLC |
| 6 | 双端接收 | FEC 重建会把 5760 采样写进 480 采样的时间线（延迟棘轮） | `opus_decode(fec = 1)` 会用调用方的输出容量决定返回长度（传多少填多少） | 只交一帧（480/声道）容量，并要求返回恰好一帧，否则按失败退回 PLC |
| 7 | Windows 捕获 | 环回初始化失败时事件句柄泄漏，每 500 ms 重试泄漏 2 个句柄 | `client.GetService().ok()?` / `client.Start().ok()?` 在 `Self` 构造前提前返回，`CreateEventW` 的句柄没人 `CloseHandle` | 两个失败分支显式 `CloseHandle` 并记 Win32 错误码 |
| 8 | Windows 捕获 | 混音格式 `nBlockAlign` 偏小时按 `frame_count * channels` 造切片会越界读 | `parse_mix_format` 校验了 tag/bits/channels/rate/subformat，唯独没校验 `nBlockAlign` | `nBlockAlign != channels * bytes_per_sample` 直接拒绝；另补 `frames == 0` 分支的 `ReleaseBuffer` |
| 9 | Windows 反向 | ≥144 kHz 环回端点下捕获线程 panic（反向永久静音） | 重采样循环退出条件是 `floor(phase) >= frames-1`，但最后一步 `phase += ratio` 可越过 `frames`，`consumed` 未夹 `frames - 1`（该实现已被重构删除） | 采集重采样改用 `protocol/resampler.rs` 多相 FIR（无 phase 循环），原两点插值已删除，回归测试随实现迁移至 `protocol/resampler.rs` |
| 10 | Windows / Android | 停止时偶发 SIGSEGV（原生 use-after-free） | `onDestroy` 只 join 采集/播放协程就 `jitter.close()`，而唯一调 `jbInsert` 的反向接收协程不在 join 集合 | 先 `join(rxJob)`（`ReverseLink.jobs()`，依赖 `udpSender.close()` 唤醒阻塞的 `receive()`），1 s 未退出则**保留**原生句柄并记日志 |

### 验证

- 反向节拍：`[Pacer]` 迟到 `11204/15788/17927 µs` → `21/300/1000 µs`（现场日志，同一台机器）。
- FEC 重建质量：单测对比同一测试音源，平均绝对误差 0.0064（FEC）vs 0.297（PLC）。
- 门控：`rtp/drift.rs` 回归测试 `prebuffer_phase_winds_up_the_integral_to_the_negative_stop` 断言 120 s 低水位喂入后积分到负饱和。
- 门禁：protocol 80 tests / windows 42 单测 + 2 集成 / android `assembleDebug`（含 CMake）全绿，两 crate clippy 0 警告。

---

## 2026-10-27 — 控制面会话绑定与反向链路自愈

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | 三端 | 旧会话 ACK 可刷新连接、覆盖反向 SSRC | ACK 只带 reverse_ssrc/PT/frame，不绑定 forward_ssrc | ACK 扩为 10 字节并回显 forward_ssrc；Android 只接受当前会话 |
| 2 | Windows | 单次控制包丢失时 Windows 先超时拆链 | ACK 窗口与绑定超时同为 3 s，无重传余量 | `PEER_TIMEOUT_MS=4500`，比 ACK 窗口长 1.5 s |
| 3 | Windows | 停止播放后恢复，手机永久无声 | WASAPI 端点失效/服务重启后旧采集客户端只返回错误，线程把错误当空闲，永久发合成静音；发送线程死亡后槽位仍为 `Some` | `GetBuffer` 错误区分并连续 3 次重建客户端；`ReverseSender` 存活标志 + 保活自动重启；`stop` 同步 join |
| 4 | Android | 播放协程退出后无人重启 | 只有 `activeReverseSsrc` 变化才启动播放；协程异常/写入连续失败会永久退出 | 控制面监督 `playJob`，2 s 退避后重启；切换会话时 `cancelAndJoin` 旧循环 |
| 5 | Android | ACK 新鲜度受系统墙钟跳变影响；换 SSRC 与 ACK 提交有竞态 | `System.currentTimeMillis` + 无会话锁 | 改用 `elapsedRealtime`，ACK 提交与 `regenerateForwardSsrc` 同锁 |

> 已于 v1.5.3 缓解：本机批准时持久保存来源 IP；已配对 ID 只有从同一 IP 到达才自动放行，IP 变化或旧配置缺少来源 IP 时会重新请求本机确认。`device_id` 仍是明文公开标识，且源 IP 可伪造；需抗主动伪造仍须一次性 nonce 或预共享密钥 HMAC。

---

## 2026-10-27 — 反向串流生命周期与版本号

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Android | 首次启动连接后反向串流没声音，重连一次才正常 | `reversePlayLoop` 等 `audioPlayer/reverseDecoder` 最多 3 s；冷启动时麦克风/AudioTrack 初始化可能更久，超时后协程永久退出，而 `activeReverseSsrc` 没变，控制面不会再次启动它 | 去掉固定超时，等待到播放器/解码器就绪或协程取消 |
| 2 | Windows/Android | Windows 停止播放音频后，手机反向串流断开，需要重连 | 端点空闲后发送端补合成静音掩盖了端点失效；接收端长时间欠载后 `AudioTrack.write` 失败会让播放协程退出 | 方案 A：发送端空闲不再发合成静音；Android 本地写静音维持 AudioTrack，RTP 空闲 >1 s 后首包重置抖动缓冲；恢复时发送端按墙钟缺口补偿时间戳并置 marker；`AudioTrack` 失效原地重建 |
| 3 | Android | 高级设置底部版本号一直显示 `v1.2.0` | 文本硬编码 | 改为读取 `PackageInfo.versionName`（`build.gradle.kts` 的 `versionName`） |

### 验证

- `protocol`：`cargo test` 74 passed。
- `windows`：`cargo check` 通过。
- `android`：`:app:testDebugUnitTest` 63 passed（JDK 17）。

---

## 2026-10-25 — 第三轮质量审查（22 项）

### 概述

对 `windows/`、`protocol/`、`android/`、`scripts/` 的全量审查定位 22 项问题
（P0×2、P1×2、P2×6、P3×12），本轮全部处理。审查报告见
[CODE_REVIEW_2026-10-25.md](archive/CODE_REVIEW_2026-10-25.md)。

其中 4 项用独立验证工程（真实 `udp2cal-protocol` 实现 + 逐行等价复刻的解码循环与无锁环）
复现后修复，其余为静态确认。

### P0（阻断级：单向永久静音）

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | 三端 | ACK 中断 0.2–3 s 后正向音频永久静音 | `ForwardLink.sendFrames` 在 `!isAckFresh` 时同时跳过 `seq`，但 `timestamp` 无条件推进；接收端断流期间用 PLC/静音推进 `next_seq`，恢复包 `ext_seq` 永久落后 → 被"迟到"判定丢弃，且该判定位于 M=1 重同步之前，重同步分支不可达 | 序列号与时间戳同频推进（每帧无条件 +1）；接收端把"序号落后但时间戳合法"改判为断点并重新对齐 |
| 2 | 三端 | DTX 结束 / 长断流后双向静音 | 规范 4.4 要求"DTX 不递增序列号"，与接收端的迟到判据不自洽：恢复包 `gap=0` 不满足重同步条件，随后被序号判定丢弃。Windows 反向链路严格按规范实现，开 DTX 即中招；Android 正向"错误地"递增序列号恰好掩盖了该缺陷 | 同 #1；同步修订规范 4.4（序列号每帧递增）与 7.4（判定顺序） |

### P1（严重）

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 3 | Windows | 解码线程可能永久停产（静音、无日志） | `Ring::clear()` 由生产者写消费者索引 `tail`，破坏 SPSC 不变量；`len()` 的 head/tail 两次读取之间若插入 flush，相减回绕成 `usize::MAX` → `filled_frames() >= max_depth` 恒真 | 生产者改为投递 `flush_to` 请求、由音频回调落地；`len()` 增加"读 tail→读 head→再读 tail"快照校验 + `saturating_sub` 兜底；新增并发回归测试 |
| 4 | Windows | 手机换 IP 后反向音频静音 | `reverse_stale` 未纳入源 IP，只有 `DeviceID/SSRC/reverse_port` 变化才重启反向发送器（该实现已被端点钉住校验取代，见 `windows/src/session/mod.rs:94-100`） | 改为校验完整源端点 `is_bound_peer_source()`：已绑定设备换 IP/端口直接拒绝，超时后由新 CONNECT 重建会话 |

### P2（中等）

| # | 模块 | 问题 | 修复 |
|---|------|------|------|
| 5 | Windows | 未绑定设备可改写当前会话的反向编码参数 | `update_reverse_config` 移到绑定关系校验之后 |
| 6 | Windows | RTP 持续到达时控制面保活检查永不执行 | 改为每 100 ms 周期执行，与流量解耦 |
| 7 | Windows | 输出欠载不计入播放头，延迟单次累积、PLC 触发点推迟 | `played` 改为统计声卡真实输出位置（含欠载静音） |
| 8 | 三端 | 断流跨度 >32767 包（>5.4 min）后无法恢复 | 同 #1 的重新对齐逻辑（时间戳由 32 位扩展，跨度上限约 12 h） |
| 9 | 三端 | 抖动缓冲 `timestamp_offset` 只写不读，规范 7.9 形同空转 | 删除冗余字段与 `note_pcm_correction`；偏移只由 `PlayheadClock` 承担，同步修订规范 |
| 10 | Android | `flush()` 与 `writeBlocking()` 并发访问 AudioTrack，异常被静默吞掉 | `AudioPlayer` 增加 `trackLock`，`write/flush/stop/播放头` 全部串行化（锁序 linkLock → trackLock） |

### P3（轻微 / 维护性）

| # | 模块 | 问题 | 修复 |
|---|------|------|------|
| 11 | 协议 | `build_control` 对 >512 字节负载静默截断，与 `build_control_to` 语义不一致 | 增加 `debug_assert` + 文档说明（保留 release 下的兜底截断，避免 panic） |
| 12 | Android | 测试音落后节拍时 `delay(0)` 忙等 | 改为 `yield()` |
| 13 | Android | `sendFrames` 注释与实现（DTX 时递增、失败时不递增）三方矛盾 | 统一为"每帧递增"，重写注释 |
| 14 | Android | `JitterBuffer.reset()` 未清 `lastRebaseReason`，新会话日志打印旧原因 | `reset()` 中清空 |
| 15 | Android | 麦克风权限被拒无任何提示 | 新增说明弹窗 + "去设置"跳转 + `onResume` 复检 |
| 16 | Windows | 音频初始化重试后 `wake_decoder()` 唤醒已退出线程 | `decode_thread`（原 `DECODE_THREAD` 静态）改为 Session 内可替换的 `Mutex<Option<Thread>>` |
| 17 | Android | `UdpSender.connect()` 失败路径不回收 socket | 失败分支关闭已创建的 socket 并清空字段 |
| 18 | Windows | 日志 2 MiB 上限只在启动时检查 | 运行期按已写字节计数触发轮转，失败时延后重试 |
| 19 | 构建 | `doctor --fix` 后不重算问题数，摘要恒为"待处理" | 抽出 `_check_projects()`，修复后复检 |
| 20 | Windows | `StatusUpdate` 只置真不置假，码率 0 仍显示"已连接" | 由控制面绑定状态驱动 |
| 21 | Windows | 报告曾判定"重采样相位为负导致外插" | **随重采样器重写失效**：现实现 `pos` 可为负（历史段），但抽头窗口不完全落在已知数据内就不出样本，仍不外插 |
| 22 | 协议 | `DRIFT_MIN_SAMPLES` 为未使用常量 | 删除 |

### 验证

- `protocol/`：`cargo test` 43 项通过（新增 2 项断流自愈回归，删除 1 项失效的 `timestamp_offset` 断言）
- `windows/`：`cargo test` 14 项单测 + 2 项集成测试通过（新增 3 项无锁环/flush 回归）
- 独立验证工程复跑：ACK 中断 1 s 后恢复从"30 包全丢"变为"0 丢包、28/30 帧出音"；
  DTX 500 ms 恢复从"恢复包被丢弃"变为 `Resync`
- Android：本机仅有 JDK 25/27（AGP 要求 17–22），`gradlew` 无法执行；
  Kotlin 侧改动经静态复核，测试用例已补齐，需在 JDK 17–22 环境执行
  `./gradlew :app:testDebugUnitTest` 确认

---

