# UDP2CAL Bug 修复记录

> 只记录**现行代码**（协议 v3）的 bug 根因与修复方式，按时间倒序。
> v3 重写之前的记录已归档到 [archive/BUGFIX_V2_ERA.md](archive/BUGFIX_V2_ERA.md)：
> 那些条目涉及的模块（`Channel`/`ReorderBuffer`/`ShortArrayPool`/v2 音频头）
> 在当前代码里已不存在，留在本文只会误导。
>
> 相关文档：[版本历史](CHANGELOG.md) · [架构说明](ARCHITECTURE.md) · [文档索引](README.md)

---

## 2027-01-02 — Windows 端逐文件审计

| # | 模块 | 现象 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Windows 电源守卫 | debug 日志在 `SetThreadExecutionState` 失败、仅 EcoQoS 关闭成功时仍打印“已保持系统唤醒并关闭 EcoQoS 降频”，误导排障；`ProcessPowerGuard` 未约束线程归属，若跨线程 Drop 会使绑定调用线程的 `ES_CONTINUOUS` 状态无法按预期恢复；模块文档把三类 API 写成各自成对且失败一律回退默认策略，与 MMCSS 实际回退 `THREAD_PRIORITY_HIGHEST` 不符 | `ProcessPowerGuard::acquire` 的成功日志只判断 `throttling_disabled`，未区分 `execution_state_set`；守卫类型可直接 `Send` 转移；模块头注释未跟随实现更新 | 成功日志改三分支：仅两者都成功才打印“已保持系统唤醒并关闭 EcoQoS 降频”，仅关闭 EcoQoS 成功时打印“已关闭 EcoQoS 降频，但未能保持系统唤醒”，关闭 EcoQoS 失败时保留原告警（`SetThreadExecutionState` 失败告警保留）；`ProcessPowerGuard` 增加 `PhantomData<*const ()>` 字段使其 `!Send`/`!Sync`，强制主线程创建并在同线程 Drop（唯一调用点 `windows/src/app.rs:749` 不变）；模块文档改为两个守卫覆盖三类 API，MMCSS 失败回退 `THREAD_PRIORITY_HIGHEST`（再失败告警并保持当前优先级）、电源类 API 失败保持系统默认策略，所有失败路径只告警不阻断启动；同步 `docs/ARCHITECTURE.md` 依赖版本与 Win32 特性清单（`windows` 0.101、`tray-icon` 0.29）。逻辑改动不改 Win32 调用顺序与守卫配对语义 |
| 2 | Windows 高精度等待 | `wait_until` 对 `deadline == now` 仍会多武装一次定时器（100 ns 级）；算完 `remaining` 到调用 `SetWaitableTimerEx` 之间若线程被抢占，负 due 相对武装时刻计时，会把抢占时长叠加到截止时间之后；`ReverseSender::stop/Drop` 对从不 `park` 的反向线程调用 `thread().unpark()` 为空操作；`wait_until_never_returns_early` 断言阈值 2 ms 宽松于 3 ms 契约 | `Instant::checked_duration_since` 对等值返回 `Some(ZERO)` 而非 `None`，未单独处理零剩余；`SetWaitableTimerEx` 负 due 以调用时刻为基准，武装前无重算也无武装后复核；反向线程只用 `HiResTimer::wait_until`（`WaitForSingleObject`）与 WASAPI 事件等待，从不 `park`；测试阈值未按“返回时刻 ≥ deadline”契约收紧 | `wait_until` 在 `checked_duration_since` 后增加 `remaining.is_zero()` 立即返回；`SetWaitableTimerEx` 成功后立即复查 `Instant::now() >= deadline` 则直接返回该时刻（失败回退分支不变）；修正 SAFETY 注释旧参数名 `ptimerstate` 为 `lpDueTime`/局部 `due`；删除 `ReverseSender::stop`/`Drop` 的无效 `unpark()` 并校正 `Drop` 注释（反向线程发送循环内等待上限约 10 ms，另加 ≤20 ms 发送超时；启动阶段 COM 调用阻塞除外，置取消标志恢复后会自行退出）；测试收紧 `wait_until_never_returns_early` 阈值为 3 ms、`wait_until_deadline_beyond_wait_cap_is_not_early` 阈值为 80 ms，新增 `wait_until_now_returns_immediately`。抢占窗口无确定性单测（仅静态复核），其余由测试覆盖。同步 `docs/CHANGELOG.md` 与 `docs/LEGAL.md`（`windows-rs` 0.62→0.101） |
| 3 | Windows 诊断统计 | `[Step]` 裁剪日志的“水位”用裁剪前媒体跨度 `snap.water_ms` 且 after 口径与判据不一致，无法对照“裁剪前→裁剪后”；`STEP_EVENT` 多原子量发布/`swap` 读取可能撕裂，后到事件覆盖未读事件，限额分支还会先吞掉 `take_limited_log()` 令牌，且 reset 与解码线程并发可破坏字段；解码快照多原子量分次读取可能撕裂，且 `reset_session_state` 与解码线程并发写会破坏 seqlock；`[Audio] 延迟` 与 `[Latency]` 分行重复加载原子量可能出现不同值，`解码` 标签把 ring+dev 合并值误述为仅解码、`[RTP] 丢包≈` 文案称含迟到/溢出/重复与实现相反；会话边界不复位诊断状态（仅 `reset_to_ready` 清理，控制面超时与新会话边界遗漏），上一会话的电平/延迟/阶跃事件/解码快照/未消费反向统计残留到新会话；`finish_start` 沿用旧 `last_stats_log`，启动后首条 30 s 日志提前在 0.5 s 打印 | `session/audio.rs` 的 `STEP_WATER_MS` 存的是裁剪前且跨 pull 时刻的 `snap.water_ms`，而判据/期望口径是 `occupancy_ms + pipe_ms`；事件由多原子量拼装、读方 `swap(NONE)` 与写方无所有权交接且写方只特判 `LIMITED`，且无互斥导致 reset 与解码线程可并发破坏字段；解码快照 8 个独立原子量逐字段读写，无写者互斥导致双写者可产生被读方接受的撕裂快照；`log_periodic_stats` 中对同一原子量多次 load 且沿用旧文案；`reset_to_ready` 之外的超时（`check_peer_timeout`）与新会话（`handle_control` 的 `outcome.new_session`）边界未清会话级诊断量；`finish_start` 未重置统计窗口起点 | `diag.rs` 新增 `StepEvent` 枚举与 `has_pending_step_event`/`publish_step_event`/`take_step_event` 握手（未读事件存在时不写字段并返回 false；读方读完字段后才清 NONE），限额分支仅在无未读事件时调用 `take_limited_log()`；事件发布/取走/复位统一由内部 `StepLock` 自旋互斥（`AtomicBool` CAS，无分配不进内核，临界区仅数次原子读写；`has_pending_step_event` 只读无锁 Acquire）；新增 `DecodeSnapshot` 与 seqlock 发布/读取（`DECODE_SEQ` 奇偶序号：写者用 `compare_exchange_weak` CAS 偶→奇取得写者权，成功 `AcqRel`/失败 `Relaxed` 重读、遇奇 `spin_loop`，字段 Relaxed 写，写后偶数 `Release`；读方 Acquire 复核），解码线程与 reset 可并发调用；声卡延迟并入解码快照 `device_ms` 并删除独立静态量；`log_periodic_stats` 对 `LATENCY_MS`/`DRIFT_ADJUST_BITS` 各只 load 一次，`[Audio] 延迟` 与 `[Latency]` 两行声卡字段统一取 `decode_snapshot()` 的 `snap.device_ms`，用快照填 `[Latency]` 并把标签改为 `解码+声卡`（`pipe_ms = ring+dev` 合并向上取整），`[RTP] 丢包≈` 文案改为“分子=期望包数−入槽包数（自上次重同步起，主要是未到达；迟到/重复/溢出不抬高它，旁边计数为累计值）”；新增 `reset_session_state` 清零电平/延迟/漂移/FEC/阶跃字段/解码快照并丢弃未消费反向窗口，保留进程累计 `RTP_RX_PACKETS`/`RTP_RX_DROPPED`，由 `session/mod.rs` 的 `reset_to_ready`（`finish_reset` 后）、`check_peer_timeout`（`finish_reset` 后、p2p 锁外）与 `handle_control` 的 `outcome.new_session` 边界（`is_generation_current` 复核后、p2p 锁外）调用，覆盖启动/停止/超时/引擎错误/新绑定与 `forward_ssrc` 变化；`session/audio.rs` 在裁剪循环结束、`jb.pull` 前按同一算法计算 `after_total = occupancy_ms + pipe_ms` 并随 `StepEvent` 发布，`publish_pipeline_stats` 改为构造 `DecodeSnapshot` 发布（声卡延迟随快照发布）；`app.rs` 的 `finish_start` 在 `reset_to_ready` 后重置 `last_stats_log`；`protocol/rtp/jitter.rs` 修正 `expected_packets`/`lost_estimate` 文档并新增 6 项单测（缺序号、重复、槽满溢出、超窗溢出、重同步保留累计计数、`pull_trim` 降低占槽/总水位）。`reset_media_timeline` 的调用点均在 `p2p` 临界区内，不在其中调用复位；新绑定/`forward_ssrc` 变化的诊断复位在临界区外由 `outcome.new_session` 边界完成。`windows/src/diag.rs` 新增 2 项并发回归测试（`decode_snapshot_concurrent_publish_never_tears`、`step_event_concurrent_publish_reset_never_tears`，双写者 + 读线程无撕裂）。同步 `docs/LATENCY_CALIBRATION.md`、`docs/PROTOCOL_V3_RTP.md`、`docs/ARCHITECTURE.md` 日志口径 |
| 4 | Windows 日志 | 反向发送线程 `run_loop` 调用链（环回采集初始化/重试/端点切换/读取失败/重建、编码与发送失败、线程首尾日志、高精度定时器选择、socket 创建与 TOS/缓冲配置、`LoopbackCapture::new_with_format` 各回退分支）仍经 `logf!` 同步写盘，杀软扫描或慢盘时可阻塞发送线程造成 RTP 断流；panic hook 只做一次 `try_lock`，锁被争用即丢文件记录、锁中毒时完全不写；轮转 rename 失败每个后续行都重复告警、原地截断失败文案仍称“原地截断日志”，rename 成功后重开主文件失败（`ReopenFailed`）时 `self.file` 已指向备份文件却仍会被写入新行，且在正常轮转 `bytes < MAX_BYTES` 时，后续长度 ≤ 余量的短行会绕过 `bytes + len > MAX_BYTES` 判断直接经旧句柄写进备份；无日志目录级跨进程/跨会话独占，绕过命名互斥体的高权限/其他会话实例可并发 rename/截断共享日志；`logger.rs` 模块注释漂移（`path()` 实际用途、`LOCALAPPDATA` 缺失回退 `temp_dir()`、截断失败时 2 MiB 上限不成立、“不在音频回调路径上”约束过宽） | `logf!` 为全局互斥锁内同步 `WriteFile` + stderr；`ReverseSender::run_loop` 全调用链未区分实时线程；panic hook 单次 `try_lock`；`rotate` 返回 `bool` 混淆 rename 失败与 reopen 失败，`append` 在 reopen 失败后仍经旧 `self.file` 写入；`LogFile.file` 为裸 `File`，无法区分句柄是否失效，测试又把 `bytes` 预置为 `MAX_BYTES` 掩盖了 `bytes < MAX_BYTES` 场景；`init()` 无幂等守卫与日志目录独占锁，仅依赖 `app.rs` 命名互斥体 | 新增延迟日志队列与 `defer_logf!`（与 `logf!` 同样的 `ENABLED` 门控，release 编译期零开销、实参不求值）：固定容量 64 的 `Mutex<VecDeque<String>>` + 丢弃计数 `AtomicU64`，`try_lock` 入队（拿不到锁计数后立即返回、队列满丢最旧并计数），时间戳在入队时生成；`flush_deferred()` 由 UI 线程在 `app.rs` 的 `Message::StatusUpdate`（`is_running` 早退后）调用，非阻塞取出队列后在锁外逐行落盘（与 `write_line` 共用 `emit_line`/LOG 逻辑），丢弃计数 >0 时追加 `[Logger] 延迟日志队列溢出，丢弃 N 条`；`capture.rs` 反向发送线程调用链 26 处 `logf!` 改为 `defer_logf!`（`update_config` 控制面、`ReverseSender::start` spawn 失败、`ReverseSender::stop` 超时 3 处非发送线程路径保留 `logf!`）；`power.rs` 实时线程启动路径 3 处改为 `defer_logf!`（`MmcssGuard::acquire` 2 处、`boost_current_thread` 1 处），`ProcessPowerGuard::acquire`/`Drop` 主线程 4 处保留 `logf!`；`session/audio.rs` 解码线程调用链 7 处改为 `defer_logf!`（`DecodeCtx::new` 3 处、`rebuild_output_if_failed` 4 处），`init_audio_worker` 解码线程创建失败 1 处（调用方线程）保留 `logf!`；panic hook 写日志抽成 `write_panic_line(&Mutex<LogFile>, &str)`：`try_lock` 成功直接写、`Poisoned` 取回 `into_inner()` 仍写、`WouldBlock` 每 5 ms 重试最多 10 次（约 50 ms）后放弃文件写入（stderr 仍输出），保持同线程重入不死锁；`LogFile.file` 改为 `Option<File>` 显式建模句柄有效性：`rotate_with` 区分 `Renamed`/`RenameFailed`/`ReopenFailed`，rename 失败时 `file` 不变（仍为 `Some`，主文件句柄有效），rename 成功后**立即 `self.file = None`**（丢弃旧句柄，不再持有备份句柄）再重开主文件，成功 → `Renamed`（`file=Some`、`bytes=0`），失败 → `ReopenFailed`（`file=None`、`bytes` 保留原值）；`append_with_reopen` 入口先判 `file.is_none()`，句柄失效时**每次写入都先无条件尝试恢复，失败即丢弃本行**（恢复成功 `bytes` 已归零），绝不写备份文件，末尾写入只经 `if let Some(f)`（修复 `bytes < MAX_BYTES` 时短行绕过超限判断经旧句柄写备份的缺陷）；`RenameFailed` 按原地截断实际结果输出“轮转失败，已原地截断日志”或“轮转失败且原地截断也失败，日志仍会增长”，并用 `RotateFailureState` 状态位只在状态变化时打印一次、成功轮转/恢复后复位；`truncate_in_place_with` 仅当 `file` 为 `Some` 且 rename 失败时调用：截断打开失败返回 false（原 `Some` 句柄仍有效、`bytes` 不变），截断成功先置 `bytes=0` 再尝试 `reopen_append_with`，**即使换句柄失败也保留原 `Some` 主文件句柄继续追加并返回 true**（截断成功，避免误报截断失败）；`reopen_append_with` 仅在 `file` 为 `Some` 时 flush，打开失败不改 `file`/`bytes`；`recover_after_rename` 成功置 `file=Some`、`bytes=0`、`rotate_failure=None`，失败保持 `file=None` 并节流告警 `ReopenFailed`；`init()` 增加 `LOG.get().is_some()` 幂等守卫，并在任何 metadata/rename/open 之前以 `OpenOptionsExt::share_mode(0)` 独占打开/创建 `<日志目录>\udp2cal.lock` 且长期持有（`OnceLock<File>`），失败则静默仅 stderr（不设置 `LOG`/`LOG_PATH`），锁文件不参与轮转；模块文档修正 `path()` 返回已初始化日志路径、`LOCALAPPDATA` 缺失回退 `temp_dir()`、截断失败时上限不成立、实时/发送/解码线程必须 `defer_logf!` 由 UI `flush_deferred()` 落盘。新增 14 项单测（全局队列测试以测试锁串行化），其中 3 项为 `bytes < MAX_BYTES` 真实轮转场景的关键回归：`reopen_failed_below_max_drops_lines_never_writes_backup_then_recovers`（连续两次失败均丢行且备份保持旧内容、第三次恢复成功只写主文件）、`truncate_success_with_reopen_failure_report_truncated_and_keeps_old_handle`（截断成功但 reopen 失败仍报告 `RenameFailedTruncated` 并经原句柄写入）、`rotate_failure_state_resets_after_successful_rotation`；`truncate_in_place_failure_keeps_counter_and_does_not_touch_backup`、`reopen_failed_recovery_failure_never_writes_stale_handle`、`reopen_failed_recovery_success_writes_new_main_and_resets_counter`、`defer_queue_preserves_order_and_timestamps_then_drains`、`defer_queue_overflow_drops_oldest_and_counts`、`defer_enqueue_never_blocks_when_queue_locked`、`flush_deferred_drains_queue_even_without_log_file`、`instance_lock_is_exclusive_and_released_on_drop`、`panic_log_append_writes_even_when_mutex_poisoned`、`panic_log_append_retries_until_lock_released`、`panic_log_append_gives_up_after_bounded_retries`；同步 `docs/ARCHITECTURE.md` 日志章节与 `docs/FEATURES.md` 单实例说明（`udp2cal.lock`、线程约定、轮转失败/恢复与 panic 重试语义） |
| 5 | Windows 多语言 | `fill` 逐个参数对整串 `replace`，前一个参数值里若含 `{b}` 会被后续参数二次替换且每个参数都要全串扫描；空译文被 `parse` 保留为空串，`t()` 命中空值后不再回退英文/key；`parse` 直接收集进 `HashMap`，语言文件里的重复 key 被静默覆盖，空值与重复无法静态发现；三语仍保留死 key `error.firewall_rule`（全仓无引用）与 `notice.applying_firewall`（生产不再渲染，仅 `ui.rs` 测试引用） | 占位符替换按参数循环全串替换；`parse` 只过滤空 key、未过滤空 value；语言文件缺少静态校验与反向引用检查；UI 文案删除后未同步清理三语条目 | `fill` 改为对模板单遍扫描：仅在模板上匹配 `{name}`，命中直接写入参数值且不再扫描值，未知占位符与未闭合 `{` 原样保留，保留 `debug_assert!(!missing_arg(...))`（新增值不二次替换、重复占位符/未闭合与空名保留单测）；`parse` 丢弃空 key 与空 value 条目，使运行时 `t()` 对空译文回退英文/key；新增 `lint_lang_text` 静态校验（重复 key、空值、缺 `=` 报行号与 key）并逐行校验三语内嵌文本，新增反向引用测试 `every_language_key_is_referenced_in_source`（复用源码扫描，白名单含动态 engine key 与 `language.name`，报出多余 key）；三语删除 `error.firewall_rule` 与 `notice.applying_firewall`，`ui.rs` 测试语言列表改由 `i18n::embedded_codes()` 推导并移除对已删 key 的断言（生产 UI 逻辑不变）；同步 `docs/ARCHITECTURE.md`（多语言日志口径、提示浮层描述）与 `docs/FEATURES.md`（托盘“语言”子菜单与 `HKCU\Software\UDP2CAL\language`） |
| 6 | Windows 配置 | `set_auto_start` 只写 `HKCU\...\Run` 与内存状态，`ToggleAutoStart` 随后 `persist_config` 失败时配置注册表回滚但 Run 键与内存仍为新值，界面/配置与实际自启不一致；监听地址加载侧接受合法 IP/忽略大小写 `localhost`/≤40 字符多段主机名，启动校验却只认 `IpAddr` 或精确小写 `localhost`，注册表主机名/大写 `LOCALHOST` 点启动被拒；`resolve_device_id` 注册表合法分支不回写 `%LOCALAPPDATA%\UDP2CAL\device_id`，无回退文件的升级用户一旦注册表读数异常会丢失原 ID；`load_language`/`Config::load` 原样接受注册表 `language`，未知码或带空格导致托盘勾选错误或丢失选择 | 自启的 Run 值、配置 `auto_start` 与内存更新非同一事务且失败无回滚；监听地址校验在加载与启动两处各自实现且口径不一致；设备 ID 只做注册表→文件单向回退；语言码未按内嵌语言表归一 | `config.rs` 抽出 `apply_auto_start_transaction`/`apply_auto_start_keys`（可注入配置写入函数）：Run 值与配置 `auto_start` 同事务写入（开启先写 Run 再写配置 1，关闭先删 Run 再写配置 0），任一失败按 `get_raw_value` 快照恢复 Run 与配置旧值（原先缺失则删除），内存仅在两者都成功后更新，保留 `error.auto_start_open`/`error.exe_path`/`error.auto_start_write`/`error.auto_start_delete` 映射；`app.rs` `ToggleAutoStart` 记录切换前状态，`persist_config` 失败时调用 `set_auto_start(previous)` 恢复 Run 与配置，回滚失败 `logf!` 记录并经 `set_notice` 合并 Error（保留 `config_save_failed`）；`config.rs` 导出 `normalize_listen_ip`（trim、IP 字面量优先不受 40 字符限制、忽略大小写 `localhost`、≤40 字符多段主机名）供 `sanitize_listen_ip` 与 `app.rs` 启动校验共用，三语 `notice.ip_invalid` 改为“IP 或主机名”；新增 `sync_device_id_file_if_needed` 在注册表合法时补齐回退文件（失败仅 `logf!` 告警）；`i18n.rs` 新增 `normalize_code`（未知/空白归一为空串跟随系统），`load_language` 与 `Config::load` 经 `load_language_from` 归一。测试：新增 `normalize_listen_ip_matches_start_validation_cases`、`sync_device_id_file_if_needed_backfills_and_detects_write_failure`、`auto_start_transaction_writes_and_clears_run_and_config`、`auto_start_transaction_rolls_back_on_config_write_failure`、`load_language_from_normalizes_registry_value` 与 `normalize_code_returns_canonical_code_or_empty_follow_system` |
| 7 | Windows Opus 解码器 | `OpusDecoder::reset` 注释称“Opus 没有清空接口”，每次重置都重新 `Decoder::new` 且重置失败时静默保留旧解码器与旧 `last_decoded_celt_only`；`decode_fec` 注释称返回 `None` 表示“连退化 PLC 都失败，调用方走静音”，与调用方实际先补 `conceal()` 不符 | 未使用 vendor 已暴露的 `GenericCtl::reset_state`（`opus_decoder_ctl(OPUS_RESET_STATE)`）；`decode_fec` 文档未跟随 `session/audio.rs` 的 `fec_n.or_else(|| self.dec.conceal())` 语义 | `decoder.rs` 引入 `GenericCtl`：`reset()` 改为 `self.decoder.reset_state()` 原地调用 `OPUS_RESET_STATE`（libopus 清空全部解码状态含 Deep PLC 的 LPCNet/PLC 状态，保留之前设置的 `complexity`，不重新分配、不再重复 `set_complexity`）；失败经 `crate::defer_logf!("[Decoder] 重置解码器状态失败: {e}")` 记录（解码线程路径保持非阻塞延迟日志，不引入同步 `logf!`）；无论成功与否无条件将 `last_decoded_celt_only` 置为 `None`；修正 `decode_fec` 文档：返回 `None` 表示该包未通过 10 ms 帧长校验（未触碰 libopus 状态）或 libopus 解码失败，调用方应自行补 `conceal()`，`conceal()` 也失败才走静音；更新 `reset` 注释。新增 4 项单测：`reset_clears_state_and_fec_eligibility_and_can_decode_again`（reset 清模式记录/上一包时长、PLC 仍 480、随后可正常解码并恢复 FEC 资格）、`compact_dtx_silence_packets_decode_as_one_10ms_frame`（`[0x00]`/`[0x40]`/`[0x40,0x00]` 精简包 `decode` 与 `decode_fec` 均返回 480 且推进 10 ms）、`multiframe_10ms_packet_is_rejected_without_touching_decoder`（`Repacketizer` 合并两帧为 code 1，验证 `samples_per_frame=480`/`nb_frames=2`/`nb_samples=960` 后 `decode`/`decode_fec` 均返回 `None` 且 `last_packet_duration` 保持 480）、`empty_packet_is_rejected_without_touching_decoder`（空包返回 `None`，libopus 时长与后续解码/PLC 不受影响，模式记录按既有失败路径契约清为未知）；同步 `docs/ARCHITECTURE.md` 解码器重置/FEC 行 |
| 8 | Windows 网络接收/发现 | 发现应答钉出口失败仍经旧网卡 A 发送而非回退系统路由，最终发送失败无日志（与文档“设置/发送失败均记录日志并回退原路由”不符）；音频初始化 3 s 超时置 `DeviceFailed` 后，旧解码 worker A 仍可在新一代 Start（worker B `Pending`）之后写入 `DeviceFailed`/`Ready` 覆盖新状态，甚至与 B 并发运行两个解码线程/两条输出流（各持输出流按同一播放时间线交替 pull）；对端超时释放绑定后，同轮 `StatusUpdate` 仍用未清零的 `byte_count` 计算非零码率，UI 收到 `Disconnected` 清码率后被写回非零（最长约 0.5 s） | `send_to_pinned` 忽略 `apply_unicast_if(Some(B))` 的失败返回值且 `applied_unicast_if` 保持旧值 `Some(A)`，`send_discover_reply` 用 `let _ =` 吞掉最终发送错误；`Session::audio_state` 为裸 `AtomicU8` 无代次，`init_audio_worker`/`DecodeCtx::new`/`rebuild_output_if_failed` 无条件写状态，`decode_thread` 句柄可被旧 worker 覆盖，`DecodeCtx::run` 无代次存活校验；`check_peer_timeout` 分支未清零 `byte_count` | 抽出纯函数 `reconcile_unicast_if`（注入 setter 闭包）：期望出口与当前一致不调用 `setsockopt`；钉定失败且 `applied` 为 `Some(old)` 时立即尝试解钉 `IP_UNICAST_IF=0`，解钉成功才置 `None`，解钉失败保留 `Some(old)` 且标记仍钉旧接口，`applied=None` 时保持 `None` 走系统路由；期望 `None` 且已钉时同样解钉、失败保留旧状态；`send_to_pinned` 保留“发送因钉死失败解钉重试一次”，最终重试错误交还调用方；新增 `pin_fail_log`/`send_fail_log` 经 `should_log_limited`（1 次/秒）限频记录设置/解钉失败（含仍钉旧接口说明）与最终发送失败（含 `dest` 与错误原因），`pin_fail_log` 仅在真实成功切换/解钉（`Applied`/`Cleared`）时清零（`pin_outcome_resets_log`），`Unchanged`（未调用 `setsockopt`）保留 gate 不清零，避免多网卡交替请求突破限频；`Session::audio_state` 改为打包 `AtomicU64`（高位代次 + 低 8 位状态），新增 `begin_audio_init`（在 `decode_thread` 锁内清空旧唤醒句柄槽位并 CAS 递增代次置 `Pending`，与 `set_decode_thread_if_gen` 的锁内校验写互斥，spawn 失败槽位保持空）、`audio_state_with_gen`（一次读取 `(代次, 状态)`）、`set_audio_state_if_gen`（CAS 仅当前代次写状态）、`fail_audio_if_pending_gen`（精确值 CAS，仅打包值恰为 `(generation, Pending)` 时改 `(generation, DeviceFailed)`，代次已变或同代次非 Pending 立即 false，不循环重试）、`fail_audio_if_pending`（仅测试便捷包装：读当前代次为 Pending 时转调 `fail_audio_if_pending_gen`）、`is_audio_gen_current`、`set_decode_thread_if_gen`（`decode_thread` 锁内校验代次），保留仅测试用 `set_audio_state`/`audio_init_generation`/`decode_thread_is_set`；`init_audio_worker` 捕获代次进闭包，spawn 失败用 guarded 写，解码线程写唤醒句柄被拒即退出，`DecodeCtx` 增加 `audio_gen`，`DecodeCtx::new`/`rebuild_output_if_failed` 状态写入全部改 `set_audio_state_if_gen(self.audio_gen, ...)`，`rebuild_output_if_failed` 在每轮重试前（sleep 前/后）与新流打开成功后在 `jitter().reset()` 前复核 `is_audio_gen_current`，过期立即丢弃新流返回 false 且不触碰共享抖动缓冲/估计器/状态，`DecodeCtx::new` 返回后在进入 `ctx.run()` 前复核代次（过期 drop `ctx` 释放输出流退出），`run` 循环顶部发现代次过期即退出；`settle_audio_state`/3 s 等待保持 60×50 ms 上界，超时收尾用读取的代次做精确 CAS（`fail_audio_if_pending_gen`）只把该代次 Pending 落为 DeviceFailed，失败后重读最新状态（`settle_after_failed_cas`）：Ready→继续运行、失败态→对应 key、更新代次 Pending→返回 None 交新代次自己的启动流程判定，不误伤新代次/不误报超时；对端超时分支清零 `byte_count` 并抽出 `bitrate_kbps`（零窗口返回 0）使同轮/后续 `StatusUpdate` 码率为 0。新增 10 项单测：`unicast_if_reconcile_fallback_table`（(applied=None/Some(A)) × (want=None/Some(A)/Some(B)) × setter 成功/失败，含首次失败→解钉成功→None、首次失败→解钉失败→保留 Some(A)、解钉失败路径）、`limited_log_gate_allows_once_per_second`、`pin_outcome_only_resets_log_gate_on_applied_or_cleared`（`Unchanged` 不清零、`Applied`/`Cleared` 清零及防限频突破）、`bitrate_kbps_is_zero_after_timeout_reset_and_for_zero_window`、`settle_after_failed_cas_never_times_out_new_generation_pending`（更新代次 Pending 返回 None，Ready/失败态按状态返回）、`audio_generation_isolates_stale_worker_state_writes`、`stale_audio_worker_cannot_overwrite_new_generation`、`fail_audio_if_pending_gen_requires_exact_generation_and_pending`（成功后再调 false、旧代次不误杀新代次 Pending、同代次 Ready 保持）、`begin_audio_init_clears_stale_decode_thread_handle`（新代次开启清空槽位、旧代次拒写、新代次可写）、`decode_thread_handle_only_written_by_current_audio_generation`；同步 `docs/ARCHITECTURE.md`、`docs/PROTOCOL_V3_RTP.md` |
| 9 | Windows 防火墙 | `netsh add rule` 的 `program=`/`service=` 参数内嵌双引号，含空格路径（`C:\Program Files\...`、含空格用户名）添加与回滚均失败（netsh 报 `A specified value is not valid.`）；netsh 报错文本常输出到 stdout，`netsh_failure_detail` 只读 stderr 时常只剩 `exit code N`，且中文系统 OEM 代码页（CP936）输出经 `from_utf8_lossy` 乱码；`inspect_rules` 注释假设主线程保持 COM 已初始化，实际生产调用都在 `spawn_offline` 新建后台线程，`CoInitializeEx` 后从未配对 `CoUninitialize`；文档/注释称 COM/netsh 挂起都不会永久占锁，实际 COM 检查/枚举为同步调用无超时；`rule_matches` 未校验接口类型与边缘遍历，限定 LAN 或启用 edge 的同名规则会被误判为完全匹配；`verify_added_rule` 复核失败文案硬编码中文；等锁超时复用“进程已终止”的 `error.firewall_timeout`，netsh 超时又被 `error.firewall_cmd` 二次包装；程序路径仅 `eq_ignore_ascii_case`，8.3 短路径与长路径/非 ASCII 大小写失配导致反复重建规则；`wait_bounded` 在 kill 失败后仍调用 `reap`（`wait()`）可能再次无界阻塞 | 内嵌引号被 `Command::args` 按 MSVC 规则转义为字面 `\"`；失败详情只读 stderr 且 UTF-8 lossy；COM 初始化未按调用线程模型成对释放；COM API 无法安全取消；匹配谓词与恢复参数缺接口类型/edge；复核文案未走 i18n；错误类型未区分超时与其它失败；路径直接按原字符串比较；未检查 `kill()` 结果 | 移除 `program=`/`service=` 内嵌双引号（`program=C:\My App\app.exe` 直接作为一个参数，由 `Command::args` 自动为含空格参数加引号），测试断言生成参数不含裸 `"`；`netsh_failure_detail_from(stderr, stdout, code)` 纯函数按 stderr 非空→stdout 非空→`exit code N` 取详情，`decode_netsh_bytes` 优先 UTF-8、否则 `GetOEMCP()` + `MultiByteToWideChar` 按 OEM 代码页解码（`decode_with_codepage` 可注入代码页，CP936 GBK `[0xD6,0xD0]`→“中”，非法字节 lossy 不 panic）；新增 `ComInitGuard`（`Drop` 调用 `CoUninitialize`），仅 `CoInitializeEx` 返回成功（S_OK/S_FALSE）时创建，`RPC_E_CHANGED_MODE` 或失败不创建，`try_inspect_rules` 的纯数据结果取出并 drop 守卫后再记录日志/返回，保证 COM 对象先于 `CoUninitialize` 释放，注释改为后台线程自行配对；注释与文档如实写明仅 `netsh` 子进程有超时上限（`NETSH_TIMEOUT=6 s`）、COM 检查/枚举为同步调用无超时、MpsSvc/FirewallAPI 挂起时后台线程可能滞留持锁；`RuleAttrs` 增加 `interface_types`/`edge_traversal`，`read_rule_attrs` 读取 `InterfaceTypes()`/`EdgeTraversal()`，`rule_matches` 要求 `InterfaceTypes` 忽略大小写等于 `all` 且未启用 `EdgeTraversal`，`desired_rule_attrs` 写入 `All`/`false`，`build_add_rule_args` 输出 `interfacetype=any|lan|wireless|ras`（空/All→any，单值 LAN/Wireless/RAS 忽略大小写映射，多值/未知回退 any 并日志说明）与 `edge=yes|no`；`verify_added_rule` 改用 `i18n::t("error.firewall_verify_detail")`（保留 `verify:` 前缀）；新增三语 `error.firewall_lock_timeout`（`{secs}`），`app.rs` 等锁超时改用该 key，新增三语 `error.firewall_verify_detail`；`netsh()` 返回 `NetshFailure::{Timeout,Other}`（实现 `Display`），`BoundedWaitError::Timeout`/`KillFailed` 映射 `Timeout`（本地化超时文案，KillFailed 附终止失败原因），其它 IO 错误映射 `Other`，`add_firewall_rule` 的 `Err` 分支 `Timeout` 直接作基础文案、`Other` 才包 `error.firewall_cmd`，`delete_failed`/`restore_rules` 经 `to_string()` 继续可用；新增 `normalize_program_path`（`GetLongPathNameW` 展开 8.3 短路径/大小写，失败回退原路径，再 Unicode 小写），`program_matches` 与 `desired_rule_attrs` 共用该口径，`windows/Cargo.toml` 增加 `Win32_Storage_FileSystem` 特性并同步文档特性清单；`BoundedWaitError` 增加 `KillFailed { timeout, error }`，`wait_bounded` 超时/IO 出错路径先 kill，kill 失败直接返回 `KillFailed` 且不再调用 `reap`（避免无界 `wait`），kill 成功才 reap 并返回原 Timeout/Io，`netsh()` 将 KillFailed 映射为带终止失败说明的 Timeout 文本。测试：新增 `netsh_failure_detail_prefers_stderr_then_stdout_then_exit_code`、`decode_with_codepage_decodes_oem_and_invalid_bytes`、`normalize_program_path_handles_long_paths_and_case`、`bounded_wait_kill_failure_skips_reap_and_returns_error`；更新 `rule_matches_rejects_each_attribute_flip`（新增非 All 接口类型、空接口类型、`edge_traversal=true` 翻转）、`netsh_add_args_preserve_rule_attributes`（去引号、`interfacetype`/`edge` 期望、接口类型映射、desired 参数与裸引号断言）、`add_success_requires_verification_when_delete_failed_or_old_rules_exist`（本地化复核文案断言）；同步 `docs/ARCHITECTURE.md`（防火墙、依赖特性清单、并发原语表）与 `docs/FEATURES.md` |
| 10 | Windows 音频输出 | 输出流初始化线程无超时回收且取消后仍可能 `play()`/回报 Ok；`Drop for AudioWriter` 无界 `join()` 可卡住解码线程；设备时钟采样把本批写入后累计帧 `total` 与批次起点 `ts.playback` 配对，`need_frames` 变化（480/960）时斜率被算成 2×/0.5×；`Ring::len()` / `apply_pending_flush()` 的 tail 与 `flush_to` 读写顺序存在中间态可报旧水位、且先清标志可能吞掉生产者新 flush 请求；seqlock 读侧字段 Relaxed 读后无 Acquire fence（ARM64 弱内存序可重排到校验之后）；VB-Cable 设备枚举（cpal 0.18 内部有 `expect`/`unwrap`）panic 会击穿 UI/解码线程；`device_latency_us`/`device_clock_*`/启动流/写入/模块头/`StreamShared` 注释与实现漂移（写入后口径、播放头按 `need_frames` 推进、返回值未用、常规无离散丢样、字段数）；`docs/ARCHITECTURE.md` 把回调归到 `udp2cal-audio` 线程；满环路径未注明属防御路径 | `build_stream` 向 `build_output_stream` 传 `None`，外层 `recv_timeout` 与线程内 `[Fixed, Default]` 两次尝试无共享预算；`Drop` 直接 `thread.join()` 无界；线程构建前后未检查 `cancel`；采样口径只补了延迟未补设备时钟；flush 落地与读取顺序不满足“先推进 tail 再清标志 / 读 `flush_to` 后复核 tail”的同步协议；缺 seqlock read fence；cpal 设备枚举未隔离 panic；注释与文档未跟随前几轮实现变更 | `audio.rs` 新增 `AUDIO_INIT_TIMEOUT = 2500 ms`：`build_stream(..., timeout)` 把 `build_output_stream(..., Some(remaining))` 交给 cpal 激活超时，线程内记录 `started`、两次尝试共用预算（剩余为 0 直接以初始化超时失败），外层 `recv_timeout` 复用同一常量；每次尝试前与 `stream.play()` 前检查 `cancel_thread.load(Acquire)`，已取消直接 return（不发送 Ok/Err、不 play，已构建流自然 drop）；`join_thread_bounded(handle, timeout, poll)`（5 ms 轮询 `is_finished`，2.5 s 上限，超时 drop detach）用于 `Drop`，超时经 `defer_logf!` 记录（`AUDIO_JOIN_POLL=5 ms`），重建路径旧 `AudioWriter` drop 置旧 cancel 后释放、新线程独立 cancel 语义不变；新增 `post_write_clock_ns(playback_ns, need_frames, device_rate)`（u128 整数换算 + 饱和），回调发布 `(total, post_write_clock_ns(clock_ns_value, need_frames, device_rate))`；`Ring::len()` 改为 `tail1 → head → pending → tail2`（两次 tail 一致才接受，读到 `FLUSH_NONE` 后由 Acquire 同步保证 `tail2` 见新值），`apply_pending_flush()` 改为 load target → 推进 tail（`flushed_tail` 保持单调不拉回）→ `clear_flush_flag` CAS 清 `FLUSH_NONE`（期间生产者新请求使 CAS 失败并保留，不覆盖）；`read_clock_sample` 字段 Relaxed 读后、第二次 `seq.load(SeqCst)` 前加 `fence(Ordering::Acquire)`；新增 `catch_device_panic`（`catch_unwind` + `AssertUnwindSafe`）、`find_vb_cable_device_inner`/`find_vb_cable_device_guarded`（解码线程 panic 经 `defer_logf!` 按未检测到处理回退默认设备）；`detect_vb_cable`（UI 线程）panic 用 `logf!` 记录并返回 false；`start_audio` 开头设备查找/配置选择整体包 `catch_device_panic`，默认设备或配置 panic 映射为 `Err("音频设备枚举异常")` 并 `defer_logf!`；修正注释（`device_latency_us` 写入后口径、`device_clock_*` 本批写入后累计帧+写入后时刻配对、`StreamShared` 10 字段、启动流前 `played_frames` 每回调含欠载静音一并前移、`write()` 返回值当前调用方未使用、模块头常规只靠比率无离散丢样/满环 `push_latest` 与阶跃吸收属防御/会话层机制）；`push_latest`/`dropped`/`flush_on_full` 注明防御路径、正常统计应为 0；同步 `docs/ARCHITECTURE.md`（回调线程 `cpal_wasapi_out`、`udp2cal-audio` 仅构建/持有流后 park 与有界回收、写入后时钟采样/初始化与 panic 隔离行、flush 顺序与满环防御说明）、`docs/PERF_PROFILE.md` 与 `docs/FEATURES.md`。新增 7 项单测：`join_thread_bounded_joins_parked_thread_after_unpark`、`join_thread_bounded_times_out_without_blocking`（阻塞线程 60 ms 超时返回且调用方不阻塞，随后释放线程）、`len_reads_post_flush_watermark_before_flag_cleared`、`apply_flush_does_not_swallow_newer_request`、`post_write_clock_ns_adds_batch_duration_and_saturates`、`clock_sample_post_write_slope_stays_constant_with_variable_batches`（恒速 48 kHz、need_frames 首块 1920 后 480/960 交替，新口径斜率精确 48 kHz、旧口径明显偏离）、`catch_device_panic_returns_some_and_isolates_panics` |

**验证**：Windows `cargo fmt --check`（退出码 0）、`cargo check --offline --all-targets` 通过；`cargo test --offline` 通过（233 单测 + 2 集成，0 失败，连续 2 次一致；含新增 audio 7 项（`join_thread_bounded_joins_parked_thread_after_unpark`、`join_thread_bounded_times_out_without_blocking`、`len_reads_post_flush_watermark_before_flag_cleared`、`apply_flush_does_not_swallow_newer_request`、`post_write_clock_ns_adds_batch_duration_and_saturates`、`clock_sample_post_write_slope_stays_constant_with_variable_batches`、`catch_device_panic_returns_some_and_isolates_panics`）与 wait_until_now_returns_immediately、diag 5 项（其中 2 项为多写者并发无撕裂回归）、logger 16 项（新增 14 项，其中 3 项为 `bytes < MAX_BYTES` 下 `ReopenFailed` 丢行不得写备份、截断成功但 reopen 失败继续经原句柄写入、失败状态成功后复位的关键回归）与 i18n 新增 6 项（`parse_drops_empty_values`、`fill_does_not_rescan_substituted_values`、`fill_keeps_unclosed_and_empty_name_placeholders`、`lint_reports_duplicate_keys_and_empty_values`、`embedded_language_files_have_no_duplicate_keys_or_empty_values`、`every_language_key_is_referenced_in_source`）与 config 新增 5 项（`normalize_listen_ip_matches_start_validation_cases`、`sync_device_id_file_if_needed_backfills_and_detects_write_failure`、`auto_start_transaction_writes_and_clears_run_and_config`、`auto_start_transaction_rolls_back_on_config_write_failure`、`load_language_from_normalizes_registry_value`）及 i18n 新增 1 项（`normalize_code_returns_canonical_code_or_empty_follow_system`）与 decoder 新增 4 项（`reset_clears_state_and_fec_eligibility_and_can_decode_again`、`compact_dtx_silence_packets_decode_as_one_10ms_frame`、`multiframe_10ms_packet_is_rejected_without_touching_decoder`、`empty_packet_is_rejected_without_touching_decoder`）与 net/session 新增 10 项（`unicast_if_reconcile_fallback_table`、`limited_log_gate_allows_once_per_second`、`pin_outcome_only_resets_log_gate_on_applied_or_cleared`、`bitrate_kbps_is_zero_after_timeout_reset_and_for_zero_window`、`settle_after_failed_cas_never_times_out_new_generation_pending`、`audio_generation_isolates_stale_worker_state_writes`、`stale_audio_worker_cannot_overwrite_new_generation`、`fail_audio_if_pending_gen_requires_exact_generation_and_pending`、`begin_audio_init_clears_stale_decode_thread_handle`、`decode_thread_handle_only_written_by_current_audio_generation`）与防火墙新增 4 项（`netsh_failure_detail_prefers_stderr_then_stdout_then_exit_code`、`decode_with_codepage_decodes_oem_and_invalid_bytes`、`normalize_program_path_handles_long_paths_and_case`、`bounded_wait_kill_failure_skips_reap_and_returns_error`））；`cargo clippy --offline --all-targets` 0 警告；`protocol` `cargo fmt --check`（退出码 0）、`cargo test --offline` 通过（132 单测，0 失败，含新增 jitter/lost_estimate 与 pull_trim 6 项）、`cargo clippy --offline --all-targets` 0 警告。Windows 端未在真机/实跑 GUI 上验证；电源守卫日志分支与 hires 抢占窗口的武装后复查由静态代码审查确认，诊断快照/阶跃事件并发由单测覆盖；日志 `ReopenFailed` 通过可注入重开函数确定性覆盖（文件系统下无法无竞态制造 rename 成功后重开失败），其中 `bytes < MAX_BYTES` 场景由新增 3 项回归真实覆盖（含短行不得经失效句柄写备份、截断成功即使重开失败仍继续用原句柄、`rotate_failure` 成功后复位），原地截断失败用目录占位路径覆盖，`power.rs`/`session/audio.rs` 实时线程 `defer_logf!` 转换以调用图与 grep 核对（剩余 `logf!` 均在主线程/调用方/非实时线程），实例锁为同进程双句柄验证（未做跨会话实跑），延迟队列经入队/溢出/抢锁失败/drain 单测覆盖，其余由单测覆盖。三语 key 集合与占位符一致性继续由 `embedded_languages_share_the_same_keys` 与 `embedded_languages_share_placeholders` 覆盖；防火墙本轮：`netsh` 参数去引号/接口类型与 edge 映射/desired 参数由 `netsh_add_args_preserve_rule_attributes` 覆盖，属性翻转由 `rule_matches_rejects_each_attribute_flip` 覆盖，失败详情 stdout/OEM 解码与 GBK 确定性解码（CP936 不可用时跳过该断言）、路径规范化（真实临时文件长路径；8.3 短名在本机支持时断言，不支持时跳过）、kill 失败不 `reap` 均由新增单测覆盖；`ComInitGuard` 的 COM 配对、真实 `netsh` 含空格路径添加、界面等锁超时文案与 `NetshFailure::Timeout` 不二次包装分支未在单测中实跑（`com_check_hits_stored_rule` 仍依赖环境变量与真实规则），仅静态复核；监听地址/语言归一与自启事务回滚由 config/i18n 新单测覆盖（`set_auto_start` 真实路径打开与 `persist_config` 失败后的 app 层回滚链为静态复核，app 层无独立单测；注册表写入失败通过可注入配置写入函数覆盖）。本轮同步修复 `windows/src/decoder.rs`：`reset()` 改用 `OPUS_RESET_STATE`（无分配、保留 complexity、失败经 `defer_logf!` 记录、无条件清模式记录）、修正 `decode_fec` 返回 `None` 文档并新增 4 项边界/重置单测（DTX 精简包、`Repacketizer` 构造的两帧 code 1 多帧包、空包与 reset）；`reset_state()` 失败分支无注入点仅静态复核，空包/多帧包按现有失败路径契约将 Rust 侧模式记录清为未知（libopus 时长/状态未触碰）。net/session 覆盖：`IP_UNICAST_IF` 设置/解钉回退为纯逻辑表测试（真实 socket 行为未单测，仅静态复核）；代次隔离/旧 worker 拒写/唤醒句柄拒写由单测覆盖，`init_audio_worker` 真实线程与真实 WASAPI 初始化、两代解码线程并发的真实输出流场景未在单测中启动；对端超时清零码率路径由 `bitrate_kbps` 零字节断言覆盖（接收流完整循环未单测）；`pin_fail_log` gate 清零规则由 `pin_outcome_resets_log` 真值表与限频模拟覆盖；`settle_audio_state` 读取后新代次开启的竞态窗口通过 `settle_after_failed_cas` 纯函数覆盖（真实并发时序未在单测中制造）；`rebuild_output_if_failed` 的代次过期提前退出分支依赖真实 `AudioWriter` failed 状态，未构造真实设备失效场景，仅静态复核（不得为测试加生产分支）。本轮音频：`start_audio` 真实 WASAPI 初始化、`build_output_stream(Some(remaining))` 真实驱动挂起/取消窗口、`AudioWriter::drop` 真实流线程超时分离、VB-Cable 真实枚举 panic 与 ARM64 弱内存序 seqlock 均未在单测中实跑（x64 并发由既有 `clock_sample_is_published_as_one_consistent_pair` 覆盖；VB-Cable 枚举仍为同步调用无超时，驱动/音频服务挂起时仍可能阻塞 UI/解码线程），仅静态复核 + 有界 join/flush 中间态/写入后时钟斜率/panic 隔离单测覆盖。

---

## 2027-01-01 — 多网卡/虚拟网卡/全局 TUN/IPv6 共存下局域网发现偶发失败

| # | 模块 | 现象 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Windows 发现应答 | 多网卡、虚拟网卡（Hyper-V/WSL/VMware 等）或全局 TUN 环境下，Android 偶发收不到 DISCOVER_REPLY，发现列表为空/闪没 | `start_broadcast_listener` 仅绑定单个 `0.0.0.0:44043` socket，收到请求后直接 `send_to(src)` 由系统路由表选出口与源 IP：请求从 Wi-Fi 到达，但回复可能被路由进 TUN/虚拟网卡或带错误源地址，手机侧收不到 | 新增 `DiscoverySocket`：接收侧开启 `IP_PKTINFO`，经 `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER)` 取 `WSARecvMsg`（5 参数签名）读取控制消息中的到达网卡索引；回复侧用 `IP_UNICAST_IF`（网络字节序接口索引）把出口钉回请求到达的同一网卡，源地址由系统从该网卡选择；开启/取指针/设置/发送失败均记录日志并回退原路由回复。（2027-01-02 审计补充：设置失败若此前已钉在旧接口，先尝试解钉 `IP_UNICAST_IF=0` 回系统路由，解钉失败保留旧钉并限频记录；最终发送失败亦限频记录，见 2027-01-02 第 8 行。）协议字节格式不变。纯 IPv4 发现策略不变（IPv6 仅规避干扰，不承诺纯 IPv6 发现） |
| 2 | Android 发现发送/绑定 | 多 Wi-Fi 候选、VPN/TUN、绑定失败或受限广播被丢弃时偶发发现不到 PC，且无日志线索 | 只创建一个 socket、只向 `255.255.255.255` 发受限广播；`currentNetwork()` 只选一张 Wi-Fi、绑定失败静默继续用未绑定 socket；未发送子网定向广播；每轮接收超时随每个到达包重置，易被拖长 | `WifiNetworkBinder.candidateNetworks()` 枚举全部 Wi-Fi 候选（去重、系统默认优先、含 IPv4 的排前）并新增 `linkProperties()`；`DiscoveryManager` 按候选逐个绑定扫描，同时发送受限广播与各 IPv4 网段的子网定向广播（`directedBroadcastV4()`，/31、/32 与异常地址跳过），发送/绑定失败逐项告警，4 个候选均失败或无 Wi-Fi 时才回退默认路由并告警；每轮固定 500 ms 截止时间、3 轮重试，协程取消在轮次间及时生效。协议字节格式不变 |

**验证**：Windows `cargo test --offline` 通过（176 单测 + 2 集成，含新增 `pktinfo_cmsg_extracts_arrival_ifindex`、`sockaddr_in_source_parses_port_and_address`）；本机多网卡 + `xray_tun` 环境真实广播回环验证收到 `ifindex=18` 且回复源地址为 WLAN `10.10.10.96`；Android `./gradlew :app:testDebugUnitTest --offline` 通过（含新增定向广播/目标合并单测）。未做双机实网真机验证。

---

## 2026-12-28 — Android 17 反向音频无声（AudioTrack 起播阈值死锁）

| # | 模块 | 现象 | 根因 | 修复 |
|---|------|------|------|------|
| 1 | Android | Android 17（BT A2DP）下反向流持续发送/解码/写入，但完全无声；`logcat` 循环出现 `BUFFER TIMEOUT`、`FrmRdy` 卡在 2375 帧（49 ms）、`playState=PLAYING` 而 `head=0` | 未调用 `setStartThresholdInFrames()` 时，AudioTrack 起播阈值默认为**服务端实际分配**的缓冲容量；Android 17 把请求的 2 帧（960 帧）扩大分配为 11760 帧（245 ms），而解码侧在 `pendingFrames` 达到 `DECODE_LIMIT_MS=40` 后停写（Android 以 `pendingFrames` 充当 `ring_ms`，实测最多约 49 ms/2375 帧）。起播阈值与生产上限互斥：播放头停在 0，等待 ~0.4 s 后 AudioFlinger 以 `BUFFER TIMEOUT` 将 track 移出活跃列表并置 `CBLK_DISABLED`，`flush()` 重置后循环 | `AudioPlayer.tryCreateTrack()` 建轨后、`play()` 前，在 API 31+ 调用 `setStartThresholdInFrames(startThresholdFramesFor(bufFrames))`（1 帧 = 10 ms 并钳到请求缓冲内，返回错误码或抛异常都只告警、不阻止建轨）；重采样首帧约 455 帧未达 480 阈值，第二帧累计 ~935 帧即起播（~20 ms，此时 `pipeMs=9ms ≤ PLC_LEAD_MS`，解码侧必继续产出第二帧），播放头前进 → `pendingFrames` 下降 → 解码侧恢复生产，死锁解除。稳态缓冲深度仍由 `DECODE_LIMIT_MS` 控制；API 29–30 保持系统默认。单测 `AudioPlayerHeadTest.startThreshold_fitsRequestedBuffer_andBelowDecodeCeiling` / `startThresholdFor_clampsToRequestedBuffer` 守住“阈值 ≤ 请求缓冲、严格低于解码生产门限且钳位正确”。验证：`:app:testDebugUnitTest --offline` 通过；待 Android 17 真机播放验证 |

---

## 2026-12-25 — 全仓审计修复（协议/Windows/Android/构建与工具链）

本轮覆盖协议算法、Windows 接收/发送/控制面、Android 生命周期与 JNI、构建脚本、probe/wifitest 的安全与健壮性修复，并补入最后一轮矫正（Windows 有界防火墙等待与提示合并、`listen_ip`/REG_SZ 口径、FEC 未知模式保守统计、反向重启孤立 pending、Android 音频路由所有权/恢复重试/迟到启动/停止代次原子性、wifitest HTTP/WS 与拒绝线程池、doctor/opus 缓存健壮性）。验证：`protocol` `cargo test` 126（`--features jni` 139）、Windows 174 单测 + 2 集成、Android `:app:testDebugUnitTest` 193、Python `scripts/tests` 175、`scripts/wifitest/test_app.py` 28、`tools/probe` `cargo test` 13 全部通过。

### 协议与同步

| 模块 | 现象 / 复现 | 根因 | 修复 |
|---|---|---|---|
| 抖动缓冲 hold | 尾部洞 hold 输出若干 PLC 后超时，迟到包恢复时同一段缺口被再补一次 PLC，时长翻倍 | 超时/恢复只清 hold 状态，未记录已输出 hold 帧数 | `HoldState::Active{left,credit}`/`TimedOut{credit}` 保留信用；恢复按 `min(credit,gap_frames)` 抵扣 `next_ts` 并 `invalidate_slots_before` 失效被跳过槽位（同步占用统计）；跳过 hold 后 `next_ts` 落在真实包上直接消费（不要求 `highest_ts==next_ts`）；`pull_trim` 每推进一帧消耗一帧 credit，耗尽复位 Idle |
| 重同步阈值 | 200.02–200.98 ms（9601–9647 样本）的 `M=1` 跳变被漏判为不超 200 ms | 用 `samples_to_ms` 向下取整后再与 ms 比较 | 改为样本精确比较 `RESYNC_GAP_SAMPLES=9600` 严格 `>`；9600 不触发、9601 触发但非整帧走相位分支、对齐的 10080 走 `M=1` 分支 |
| `water_ms()` 未起播 | 未 started/刚 reset 时 `highest_ts` 与 `next_ts` 都为 0，返回虚假 1 帧=10 ms | 只判断 `highest_ts < next_ts` | 未 started 或 `highest_ts < next_ts` 时返回 0（§7.10 口径） |
| `seq_realign` 统计 | 普通乱序/重排也累计 `seq_realign`，被误读为断流自愈 | 只判断 `ext_seq < next_seq`，未区分是否已有更晚时间戳待播包 | 仅当 `ext_seq < next_seq` 且槽内不存在更晚时间戳包时计数；乱序不计 |
| `StepAbsorber` 限额日志 | 连续超限时每个 tick 都命中但日志刷屏，或只命中一次 | 限额分支清零 `over_since`；日志无窗口节流 | 限额分支不清 `over_since`，`limited` 持续命中；`take_limited_log()` 按 60 s 窗口只打一条 |
| 漂移斜率限速 | 5 ms 间隔调用 `DriftController` 时 slew 放大到 2 倍 | `steps = (dt/10).max(1.0)` 抹掉了小于一帧的 dt | 去掉 `max(1.0)`，按真实 `dt_ms/FRAME_MS` 缩放（5 ms 为 0.5×步进） |
| 设备钟估计器 | 暂停/休眠后恢复，3 s 以上的观测间隔被当成连续时间轴拟出假斜率 | 没有观测间隔上限 | 新增 `RATE_OBS_GAP_RESET_S=3.0`：相邻有进展观测间隔 >3 s 整窗 reset 并重建基准 |
| 阶跃裁剪恢复期 | 刚补 PLC/欠载后水位回升的恢复回填被立刻裁剪，接缝跳音 | `can_trim` 只看 `is_playing()` | 两端一致：`can_trim = playing && !恢复期`，`STEP_TRIM_HOLD_MS=1500 ms` 内不裁剪（Windows `in_recovery`，Android `isStepTrimRecovery`） |
| DTX 口径 | 文档/注释写“静音期间停止传输/不占号”，与 libopus 实际返回 1–2 字节精简静音负载矛盾 | 旧文案未跟随实现 | 统一为“发送 1–2 字节精简静音帧并占号；编码返回 0 或策略不发时才不占号”，同步三语 Android `settings_dtx` 文案与文档 |
| FEC 归一化 | Android 设置 `fec=2` 直接映射可能被当成“非 0/非 1”传错 | UI 哨兵值与 libopus 布尔值混用 | `normalize_fec_config(fec)=fec!=0?1:0` 在 create/update 归一化后传 `OPUS_SET_INBAND_FEC`（与 Windows 一致） |

### 重采样与 JNI

| 模块 | 现象 / 复现 | 根因 | 修复 |
|---|---|---|---|
| 重采样器质量/容量 | 高倍率降采样混叠；长输入按次上界被全局 41215 截断少报 | 固定 32 相×48 抽头；`max_output_frames` 封顶全局常量；截止固定 0.5 | `RESAMPLE_CUTOFF=0.5`、`RESAMPLE_BETA=6.0`；抽头按 `max(1, worst_ratio)` 动态扩展（44.1→48 48 抽头、48→44.1 54、96→48 96、192→48 194、384→48 386），历史随表动态；降采样截止按 `0.5/max(1,worst_ratio)` 量化；`max_output_frames(frames)` 返回按次紧上界（仅 `frames<=4096` 时 ≤ `MAX_OUTPUT_FRAMES`）；JNI `rsProcess` 按本次 `frames` 计算 needed 并仍校验 `frames<=4096` |
| JNI 句柄安全 | 裸指针句柄重复 destroy/过期/错类型/并发调用可能 UAF 或误用 | 指针语义无类型/生命周期防御；Kotlin 侧 close 非原子 | 类型化全局注册表分配单调正 `jlong` ID（非零不复用），按类型校验；destroy 原子摘除幂等，在途持 `Arc`；0/负/过期/错类型安全返回默认值；Kotlin `AtomicLong.getAndSet(0)` |
| JNI 参数校验 | 非法/截断输入可能越界读或按调用方长度分配巨量内存；`read_device_id` 静默截断 9+ 字节；`encode` 非法参数仍产全零数组 | 读入口缺少协议上限预检；长度只判下界；DTO 未复用 Rust `validate()` | 入口按协议上限先拒绝后分配（parseRtp 13..=1287、parseControl ≤527、connectDecode 15、ackDecode 10、jbInsert ≤1275、discoverName 等）；`read_device_id` 要求精确 8 字节；`ConnectPayload/ConnectAckPayload.encode()` 返回 `ByteArray?` 复用 `validate()`（含新增 ACK validate：PT=111/frame_ms=10）；`jbPull/pullTrim/peek` 要求输出 ≥1275，不足返回 WAIT/0 不消费（`jb_pull_checked`） |

### Windows 接收 / 音频 / 控制面

| 模块 | 现象 / 复现 | 根因 | 修复 |
|---|---|---|---|
| Opus 解码缓冲/帧长 | `decode_fec`/`conceal` 一次填满调用方容量（5760 采样）导致时间线棘轮；2.5/5/20/40 ms 非法包污染 libopus 状态 | 输出缓冲按大容量给出；调用前未校验帧样本数 | `decode/conceal/decode_fec` 输出只给 480 样本（10 ms）；调用 `decode_float` 前校验恰为 480，非 10 ms 帧直接拒绝 |
| 毫秒换算与水位快照 | `ring_ms`/`pipe_ms` 向下取整使 40/20 ms 上界实际超出；`pull` 后读水位每轮少算一帧（10 ms） | 除法截断；水位与环深跨 pull 取样 | `frames_to_ms_ceil` 统一向上取整；`WaterSnapshot` 在 `jb.pull` 之前同一时刻取 `jb.water_ms()`/`ring_frames`/`dev_frames` |
| 设备延迟/总延迟口径 | `device_latency` 用写入前 `playback-callback` 少算本批；文档/公式仍写 `total = now - arrival + device_latency` | 回调把本批搬进驱动后未计入；旧公式重复加声卡等待 | 回调按写入后口径 `buffered_before + need_frames + stream_latency` 发布，`audible = played_after - device_latency_post`；`LATENCY_MS = now - arrival(audible_ts)` 不再叠加声卡延迟；无采样时跳过 `LATENCY_MS` 更新保持旧值，声卡延迟（`device_ms`）每轮仍写；`diag.rs` 注释与文档同步 |
| 设备时钟采样/锁 | seqlock 采样成对值偶发撕裂；FEC 前瞻/trim 解码持 jitter 锁执行导致接收线程阻塞 | 发布/读取未成对；解码在锁内 | seqlock 奇偶序号成对发布 `device_clock_sample`；FEC 前瞻与 trim 解码移到锁外（先只读拷贝负载），trim 解码失败补 `conceal`；`Pull::Wait` 兜底轮询 4 ms→20 ms |
| 欠载与 FEC 统计 | 空闲/预缓冲期回调补静音被计为欠载；`FEC_FRAMES` 把 libopus 退化的 PLC 计成 FEC；解码失败后仍沿用旧模式判定 | 欠载无条件累计；只看 `decode_fec` 返回 480；失败/PLC 未清模式记录 | `underrun` 仅在 `playback_active` 时累计；`FEC_FRAMES` 仅统计真实带 LBRR、解码成功且上一包非 CELT-only 的帧；`decode` 失败、`decode_fec` 失败或 PLC 之后上一包模式记为未知并保守不计 FEC，直到下一次成功解码恢复 |
| 反向发送节拍 | 正常编码+发送耗时 6 ms 时按完成时刻半帧重锚，周期被永久拉长；采集不连续 marker 丢/错位 | `next_slot_after_send` 用半帧判据；`DATA_DISCONTINUITY` 直接置标志 | 仅 `completed > slot + gap` 才重锚，否则保持 10 ms 网格；`PendingDiscontinuities` 按帧边界在新段首包（含静音段）兑现 `M=1` |
| Loopback 采集 | `SetEventHandle` 失败后带 EVENTCALLBACK 的 client 不能继续用；端点切换/连续读错重置时间线 | 初始化/回退处理不完整 | 失败时释放 client，以无 `EVENTCALLBACK` flags 重建走轮询；采集侧 `endpoint_switch_detected`/连续读错不重置 `last_frame_at` |
| 反向发送器停止/重启 | UI 停止可能在持锁/UI 线程无限 join 发送线程；重启请求竞态覆盖新会话；保活重启期误判发送器死亡；线程创建失败留下的 pending 永久压制死线程检测/配置更新 | 停止/重启队列无代号与合并；join 无界；`pending` 不区分是否有活跃 worker | `ReverseSender::stop` 2.5 s 有界等待后分离、`Drop` 只置取消标志不 join；`RestartQueue` 单 worker 最新请求覆盖（`ReverseRequest{generation,seq,restart_epoch}`），过期任务不触碰当前 sender；UI 停止用 `stop_before_generation` 阈值；仅 `worker_active` 为真时 `pending` 才算在途，线程创建失败/worker 缺席留下的孤立 `pending` 由 1 Hz 保活经 `reverse_restart_orphan_for` 识别并重新调度 |
| CONNECT 限流/原子提交 | 参数高频变化可放大反向重启；超限仍 ACK/刷新保活；失败 ACK 竞争刷新旧会话 | 无变更令牌桶；提交非同锁 | 仅参数变更 CONNECT 扣令牌（突发 4、稳定 2/s），超限整包丢弃（不 ACK、不刷保活、不改状态/时间线/编码器）；不变 1 Hz 保活不限流；重启走合并队列；绑定状态/代号与提交同锁 |
| 接收循环/错误分类 | 大于接收缓冲的数据报触发 `WSAEMSGSIZE` 后每包睡 10 ms 拖慢接收；超时/丢包路径跳过周期统计；无包时仍推旧码率 | 缓冲 2048；错误统一退避；`StatusUpdate` 只在成功路径末尾 | 主/发现接收缓冲 65535；`classify_udp_recv_error`（WSAEMSGSIZE/中断不睡、CONNRESET 10 ms、其它 50 ms）；500 ms `StatusUpdate` 在所有路径末尾执行，仅 accepted/reset RTP 唤醒解码线程，无包推 0 码率/当前电平 |
| 音频初始化/发现/单实例/防火墙 | 初始化卡死永久 Pending；发现回复前未校验即扣限流；单实例 `ERROR_ACCESS_DENIED` 未按已有实例唤醒；日志初始化早于单实例；防火墙 add/delete 无回滚；`rule_matches` 漏 `remote_ports`/`service`；UI 线程执行防火墙；`listen_ip` 把长 IPv6 按 40 字符主机名误拒；16 位纯数字 REG_SZ 被当 hex 导致 ID 漂移 | 状态转换/校验顺序/事务缺失；IP 字面量判定晚于长度限制；通用字符串解析未区分十进制历史值 | `Pending→DeviceFailed` 原子 CAS（3 s 超时）不覆盖 Ready；发现先校验源/控制头/请求类型/running/Busy 再扣按源令牌（1024 项/TTL 5 s/淘汰最旧），新增全进程 64/s；单实例判定提前到 logger/i18n 之前，ACCESS_DENIED 按已有实例处理；`FirewallGate`+`spawn_offline`+`FIREWALL_LOCK`、pending 锁输入/12 s 超时/`notice.*`；`rule_matches` 要求 remote_ports 不限与 service 为空，增删前 COM 快照，失败恢复旧规则并 `verify_added_rule` 复核；`Config::save` 事务回滚；`set_auto_start` 用 `create_subkey` 后更新内存；`sanitize_listen_ip` 先解析 IP 字面量（IPv6 最长 45 字符含内嵌 IPv4 形式），仅非 IP 才套“≤40 字符、多段 `[A-Za-z0-9-]` 主机名”限制，非法回退 `0.0.0.0`；设备 ID 兼容 REG_QWORD/DWORD/BIG_ENDIAN/BINARY(8)/SZ/EXPAND_SZ 与文件 `%LOCALAPPDATA%\UDP2CAL\device_id`，通用字符串仅 `0x` 前缀或含 `a-f`/`A-F` 按 hex、16 位纯数字仍按十进制，回退文件严格 16 位 hex |
| 防火墙超时/过期收敛/提示合并 | `netsh`/COM 挂起时永久占住 `FIREWALL_LOCK`，后续启动任务无限阻塞；旧任务晚到会把规则写在过期端口；新错误静默覆盖未解决 Error；保存成功把无关错误一并清掉；三语存在未使用的旧托盘合并提示键 | 子进程/锁等待无界；持锁调用后不复核代次/端口；单槽提示直接覆盖 | `netsh` 有界执行 `NETSH_TIMEOUT=6 s`（25 ms `try_wait`，超时 kill+wait，返回 `error.firewall_timeout`）；后台等锁改 `try_lock` 轮询最长 `FIREWALL_LOCK_WAIT=10 s`（短于 12 s pending），超时返回 `FirewallOutcome::Busy`（Start 清 pending、推进代次、回退 gate 端口、显示 `notice.start_timeout` 可重试；启动路径返回 `error.firewall_timeout` 写入持续告警）；持锁 `add_firewall_rule` 返回后释放前按 `FirewallGate` 复核（`stale_correction`/`reconcile_stale_firewall`），过期最多一次收敛到当前有效端口/回退旧端口；新增 `NoticeContent::Combined`（按当前语言渲染，同类模板 key 或相同 Raw 文本去重；旧 Error 遇新 Error 合并保留，Info 可被 Error 替换但不覆盖未解决 Error），`persist_config` 成功定向清 `notice.config_save_failed`，`finish_start`/`PortChangeFailed`/`start_interrupted`/`start_timeout` 均走合并写入；三语移除未使用的旧托盘合并提示键、新增 `error.firewall_timeout`，保留 `notice.firewall_and_tray_failed` 等（2027-01-02 校正：仅有 `netsh` 子进程有超时上限；COM 检查为同步调用无超时，MpsSvc/FirewallAPI 挂起时后台线程可能滞留持锁） |
| stderr/托盘/UI 布局 | release GUI `eprintln` 不可见；托盘降级告警被启动成功误清；长提示挤出版面或被滚动条遮字；三语顶行/底栏超宽截断；常驻提示区造成空行/拥挤/字号过小 | 输出/告警合并/宽度估算未分别处理；提示区常驻预留 2 行高度挤占固定窗口；字符宽度估算过保守导致正常文案误截断 | 日志/错误写入安全路径与拆分 `PersistentNotices`（托盘 vs 启动防火墙）；恢复原版字号/间距/卡片内边距与 6px 提示间隔，移除常驻预留提示行，窗口 320×290/内容区 292×262、基础列总高约 259.4px（余量 2.6px）；提示改为覆盖统计卡区域的非交互浮层（宽 292、固定高 75.2 与统计卡同高，有提示时基础列以 75.2px 等高空位替换统计卡；≤4 行垂直居中、超过 4 行保持同高并在卡片内滚动，非滚动文字宽 276 / 滚动文字宽 268，不遮挡顶行/地址输入卡/按钮/底栏）；P2P 状态迁到底栏右侧（占用/可被发现/已静音，已连接显示反向状态）；字符宽度估算器改按 Microsoft YaHei 实测 advance 向上取整 0.01em 查表（去掉旧版全局保守系数），显式补全破折号/弯引号/版权/数学符号表（`—` 1.10、`“”‘’` 1.02 等），未列出非宽字符回退提高到 1.15em，折行估算再留 2% 宽度余量并对非滚动内容区/卡片 `clip(true)` 兜底；删除未渲染的死 key `status.p2p_idle`；`footer.broadcasting`→`footer.discoverable`，新增 `notice.applying_firewall/start_timeout/start_interrupted/firewall_and_tray_failed/firewall_and_config_save_failed` 与 `error.firewall_timeout`；移除未使用的旧托盘合并提示键；多条未解决 Error 由 `NoticeContent::Combined` 合并；各字号/宽度表测试（`ui::tests` 14 项） |

### Android / 构建 / 工具链

| 模块 | 现象 / 复现 | 根因 | 修复 |
|---|---|---|---|
| Android 反向自愈/音频路由所有权 | 解码器/播放线程异常退出后永久静音；异常写入全局 `errorRes` 后恢复也清不掉；帧长不匹配返回 0 被当成功；旧播放协程延后 `stop()` 会恢复各自旧路由快照，破坏新会话 `VOICE_COMMUNICATION`/听筒/AEC，或让系统残留 `IN_COMMUNICATION` | 只靠 `activeSsrc` 变化重启；解码返回语义错误；每个 `AudioPlayer` 各自保存/恢复全局路由 | `CaptureStatus.reverseUnavailable` + 2 s 冷却自动重建/重启，不写 `errorRes`；`OpusDecodeNative/OpusDecoder` 帧长不符返回 -1，调用方按 PLC；`DeferredStopper` 停机排空，旧 player 延后 `stop()` 只释放自身 owner；新增进程级共享 `AudioRouteController`（活跃 owner 引用计数、仅首个语音 owner 捕获应用外原始 `AudioManager.mode`/speakerphone 基线、后续复用基线、仅最后 owner 释放且当前路由仍等于控制器最后设置值才恢复）；`AudioPlayer` 不再各自保存/恢复全局路由快照；`ReverseLink.jobs()` 纳入停机 join |
| Android 采集/会话生命周期 | 停止/重启竞态丢会话、前台通知与采集并发、Wi-Fi 恢复热循环、DNS 解析卡死、关闭与 ACK 竞态；恢复重试与 `onWifiAvailable` 竞态留下无人消费的 pending/parked 死锁；迟到 `onStartCommand` 闪前台通知；旧 `stop(expectedGeneration)` 恢复执行误停新会话播放 | 锁/代次/线程归属缺失；重启决策与任务取消不在同临界区；停止动作与 `startSession` 非同锁 | `ForegroundGate`（token/`cancelSession`）、`ShutdownGate`（daemon 线程 join 后才 `closeNative`）、`createSupervisedScope`/`guardedLoop`、`stopExecutor`（反向停止绑定会话代次）、`WifiRecoveryState`（parked 释放、500 ms→5 s 指数退避、仅新 onAvailable 立即重试）、`SenderSessionGuard`（closed/generation/同锁提交）、`resolveHostBlocking` 3 s 超时可中断、`onStartCommand` 失败回滚；`requestLinkRestartLocked` 把重启决策、`pendingRestart`/`restartPending` 写入、取消 `captureJob`、取消恢复退避定时器放入同一 `lifecycleLock` 临界区，锁内若 `captureJob == null && hasNewCapture && activeParams != null` 直接 `doStartCapture`，`cancelRecoveryRetryLocked` 仅在确实排队或直接启动后调用，`onWifiLost` 保留 `PARK_WAIT` 语义；`MainActivity` 用 `startService` 启动，`ForegroundGate.onStartCommand` 在会话已结束/被撤销时直接 `Ended` 且不调用 `startForeground`，由 `runServiceStartCommand` 执行 `stopSelf(startId)`（若未来改用 `startForegroundService` 需先满足 5 s 契约再停）；`ReverseLink` 新增 `sessionLock`（锁序 `sessionLock → linkLock`），`startSession` 代次递增与 `stop(expectedGeneration)` 的“代次校验+取消 playJob+清缓冲+状态”同临界区，`applyRemoteSsrc`/`resetSession` 捕获进入时代次并在代次变化后丢弃后续动作；`TxFrameState`/`connectOpusFlags`/`buildConnectPayloadFor`；`Prefs` 读写统一钳制/档位吸附；`AppLocale` 缓存；`SettingSwitchRow` 整行切换；语言滑块 `onValueChangeFinished` 单次提交；`AudioPlayer` 创建后立即 `play()`（不预写 2 帧），播放头回绕纯函数；`HomeNoticeState` 3 s 定时快照/显式重试清抑制/发现成功复位错误；`normalizeTargetPortInput` 失焦回写；`opus_jni.c` 逐 ctl 检查（DRED OFF 容忍 `OPUS_UNIMPLEMENTED`）、null 参数检查 |
| Gradle/构建脚本 | 每次构建重跑 cargo；`build.bat` 子进程控制台代码页未恢复；相对 `--java-home/--sdk-dir` 失败；`local.properties` 相对 `sdk.dir`/重复键；`find_apk` 可能选错 androidTest；`--locked` 不按锁文件；外部 `CARGO_TARGET_DIR` 污染；`--proxy` 默认继承环境代理；图标失败未强制失败；空/纯空白 `sdk.dir` 未视为缺失；`doctor --fix` 未检查 `ensure_local_properties` 返回值 | 增量输入未声明；路径未归一；产物查找范围过宽；环境/代理继承；doctor 修复结果未计入 | `cargoBuild*` 声明 `inputs`/`outputs`；`build.bat` 恢复 `OLD_CP`、`--version` 1.5.4；`--java-home/--sdk-dir` 解析绝对路径，`local.properties` 改写绝对路径并合并重复键（备份/保留非 UTF-8）；`read_sdk_dir` 将空/纯空白 `sdk.dir` 归一为 `None`，`_check_projects` 用 `is_valid_sdk` 判定，`doctor --fix` 检查 `ensure_local_properties()` 返回值、失败计入未解决问题并返回非 0；`find_apk` 仅直接文件优先 `app-<type>.apk`；默认按 `Cargo.lock` 存在传 `--locked`（`--no-locked` 关闭）；清除外部 `CARGO_TARGET_DIR`；`--proxy` 默认 direct、校验 host/port，`doctor --fix` 支持 `--proxy/--mirror`；`windows/build.rs` 监视输入、图标/编译失败即失败；跨进程文件锁 + 唯一临时文件原子写 |
| probe / wifitest | 非法参数/坏数据静默继续；`rtt` 失败计入 sent、非有限分位打印非法 JSON；`measure/analyze` 旧 CSV 未清、缺参数化；PowerShell 5.1 下 adb 写 stderr 但 exit 0 会中止脚本；wifitest 无鉴权/会话上限、错误响应 RST、Token 注入、端口/绑定/清理不严；WS 空闲/Close 释放慢（约 2×）、chunked/非法 Content-Length 未拒、超限每连接新建线程 | 参数校验与生命周期缺失；原生命令 stderr 被当终止错误；排空/拒绝无界；HTTP 头校验不严 | probe 严格校验（非法参数 exit 2、bind 失败 exit 1、各范围与计划时长上限；`rtt` 失败不计 sent、`err` 字段、非有限分位 `null`；`recv` 移除 `first_off_ms`；`ECHO_READY` 打印实际端口；缓冲 65535）；`measure.ps1` 校验退出码/清旧 CSV/参数化，新增 `Invoke-Native` 在 PS 5.1 下临时 `ErrorActionPreference=Continue` 捕获 stdout/stderr 并显式检查 `$LASTEXITCODE`（adb 写 stderr 提示但 exit 0 不再中止，非 0 仍失败），`-Adb`/`-Probe`/`-LocalDir` 相对路径统一 `Resolve-Path` 绝对化，`CSV=` 始终输出绝对路径；`analyze.ps1` 校验 CSV/单行 `N/A`/坏数据 exit 1；wifitest 新增 `--host/--ip/--stun-host`（TUN/回环/198.18/100.64 排除、无法确定报错）、token 必须来自 `/` 创建的有效会话（`[A-Za-z0-9_-]{6,128}`，未知 403、缺失 400）、模板 JS 字面量注入、WS 空闲超时或收到客户端 Close 后立即发送 FIN 并释放槽位（约 1× `WS_IDLE_TIMEOUT_S`，此前约 2×）、任意 `Transfer-Encoding`（含 chunked）返回 400 + `Connection: close`、重复/冲突 `Content-Length` 返回 400 且必须匹配 `^[0-9]+$`（拒绝 `+N`/`2_1`/负数）、排空预算 `DRAIN_MAX_BYTES = MAX_BODY_BYTES = 1 MiB`（单次 recv 64 KiB、时间上限 75 ms）、连接超限拒绝改为固定拒绝工作池 `REJECT_WORKERS = 4` + 有界队列 `REJECT_QUEUE_SIZE = 64`（队列满/关闭中由 accept 线程短超时直接发 503 并关闭，不再每连接新建线程）、单会话 WS 上限 32/会话 LRU 64/连接上限 64/请求体 ≤1 MiB/socket 30 s、Windows 独占绑定、默认 `0.0.0.0` 启动 stderr 提示无鉴权、`start.bat` 要求 Python≥3.8 并透传退出码 |
| opus_bench / Android UdpSender 关闭竞态 / opus 缓存 | 基准/关闭并发路径丢数据或崩溃；缓存目录不可创建（只读检出/父路径是文件/权限）时 `opus.py` 抛 OSError 堆栈 | 关闭与 ACK 提交竞态、无界等待；下载前 mkdir 未纳入错误处理 | `opus_bench` 调整；`UdpSender` 关闭/ACK 提交同锁 + generation/`closed`；Wi-Fi 绑定下反向 socket 绑定时失败策略收敛；`opus.py` 缓存目录创建失败（`OSError`/`FileExistsError`）记录错误并返回失败，不再抛异常堆栈，失败时不残留 `.part` |

> 同轮文档同步了 `PROTOCOL_V3_RTP.md`、`ARCHITECTURE.md`、`FEATURES.md`、`BUILD.md`、`LATENCY_CALIBRATION.md`、`CHANGELOG.md` 与本文件；验证命令与数量见各文档与 `CHANGELOG.md`。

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
| Windows 配对 | 已配对设备断开超时后，同 device_id 的另一来源 IP 可自动接管会话并收到回传音频 | 持久配对只存公开 device_id，忙状态重置时源端点也被清空 | 批准时保存来源 IP；同 IP 自动重连，新 IP/旧配置缺 IP 时重新确认（**该配对确认与配对持久化机制已于 2026-12-25 移除**；现行仅保留单设备占用模型，见 CHANGELOG.md） |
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
>
> 注（2026-12-25，现行代码）：上述配对确认与来源 IP 持久化已整体移除。现行 Windows 端无本机确认，Ready 时任何能发送合法 CONNECT 的局域网主机均可直接建立绑定；只保留占用期异设备静默忽略、同设备端点迁移拒绝、4.5 s 超时释放等占用模型。`device_id` 仍为明文非凭据，剩余风险见 [PROTOCOL_V3_RTP.md](PROTOCOL_V3_RTP.md) §12 与 [CHANGELOG.md](CHANGELOG.md)。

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

> **后续修订注记（2026-12）**：上表 P0 #1/#2 中“序列号与时间戳同频推进（每帧无条件 +1）”已被协议 §4.4 的 2026-10 修订推翻，**不得视为现行要求**。现行规则：时间戳每 10 ms 帧无条件推进 `+480`；**序列号只在实际发出 RTP 包后 +1**——编码失败、发送失败、DTX 未发包（编码器返回 0 或策略决定不发送）、ACK 超时暂停期间都不占号；若 DTX 实际发出 1–2 字节精简静音帧则正常占号。接收端按时间戳接纳序号落后的恢复包，仅真实断点计 `seq_realign`（详见 `PROTOCOL_V3_RTP.md` §4.4、§7.4 与 2026-12-25 条目）。

### P1（严重）

| # | 模块 | 问题 | 根因 | 修复 |
|---|------|------|------|------|
| 3 | Windows | 解码线程可能永久停产（静音、无日志） | `Ring::clear()` 由生产者写消费者索引 `tail`，破坏 SPSC 不变量；`len()` 的 head/tail 两次读取之间若插入 flush，相减回绕成 `usize::MAX` → `filled_frames() >= max_depth` 恒真 | 生产者改为投递 `flush_to` 请求、由音频回调落地；`len()` 增加"读 tail→读 head→再读 tail"快照校验 + `saturating_sub` 兜底；新增并发回归测试 |
| 4 | Windows | 手机换 IP 后反向音频静音 | `reverse_stale` 未纳入源 IP，只有 `DeviceID/SSRC/reverse_port` 变化才重启反向发送器（该实现已被端点钉住校验取代，见 `windows/src/session/mod.rs` 的 `is_bound_peer_source()`） | 改为校验完整源端点 `is_bound_peer_source()`：已绑定设备换 IP/端口直接拒绝，超时后由新 CONNECT 重建会话 |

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

