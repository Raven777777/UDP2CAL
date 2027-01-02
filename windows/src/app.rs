//! 应用层：iced 状态、消息处理与启动编排。

use crate::audio;
use crate::config;
use crate::diag;
use crate::firewall;
use crate::i18n;
use crate::logf;
use crate::logger;
use crate::net;
use crate::power;
use crate::protocol;
use crate::session;
use crate::tray;
use crate::ui;
use iced::{Subscription, Task, Theme};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

#[derive(Debug, Clone)]
pub(crate) enum Message {
    IpChanged(String),
    PortChanged(String),
    ToggleRunning,
    ToggleReverse(bool),
    ToggleAutoStart(bool),
    /// 托盘切换接收目标水位（ms）
    SetWaterTarget(u32),
    /// 托盘切换界面语言（空串 = 跟随系统）
    SetLanguage(String),
    StatusUpdate(StatusInfo),
    Disconnected,
    /// 引擎级失败（监听失败 / 音频初始化失败）：必须回到停止态并把原因显示出来
    EngineError(String),
    /// 启动时防火墙放行任务完成（`generation` 用于丢弃被后续启动取代的旧结果）
    StartupFirewallResult {
        port: u32,
        generation: u64,
        /// None = 任务发现目标已变化而跳过
        result: Option<Result<(), String>>,
    },
    /// 点击启动后防火墙规则应用任务完成
    FirewallStartResult {
        generation: u64,
        port: u16,
        old_port: u32,
        ip: String,
        /// None = 代次已过期，任务未执行防火墙修改
        outcome: Option<FirewallOutcome>,
    },
    /// pending_start 超时检查（独立计时任务触发；过期则由代次丢弃结果）
    PendingStartTimeout {
        generation: u64,
    },
    HideWindow,
    ShowWindow,
    Quit,
}

/// 启动防火墙应用任务的最长等待时间：netsh/COM 卡住时不能让 Start 永久失效。
const PENDING_START_TIMEOUT: Duration = Duration::from_secs(12);
/// 后台防火墙任务等待 `FIREWALL_LOCK` 的上限（短于 pending 总超时）：
/// 旧任务卡住时新任务不会无限阻塞，而是明确失败并让用户在 pending
/// 超时前就能重试。
const FIREWALL_LOCK_WAIT: Duration = Duration::from_secs(10);
/// `try_lock` 轮询间隔。
const FIREWALL_LOCK_POLL: Duration = Duration::from_millis(25);
/// Main-thread shutdown wait for detached firewall reconciliation. COM itself has no timeout.
const SHUTDOWN_FIREWALL_WAIT: Duration = Duration::from_millis(2_500);

#[derive(Debug, Clone)]
pub(crate) enum FirewallOutcome {
    /// 规则已放行
    Applied,
    /// 同端口重试失败但不阻止启动（保留错误提示）
    AppliedWithError(String),
    /// 换端口失败并尝试恢复旧端口规则：不能启动
    PortChangeFailed {
        err: String,
        restore: Option<String>,
    },
    /// 等待防火墙互斥锁超时：未尝试修改规则，本次启动失败可重试
    Busy,
}

/// 串行化 netsh/COM 防火墙操作：启动任务与用户点击启动可能并发，不能同时
/// 先删后加（会互相删掉刚写的规则）。只锁后台线程，UI 线程绝不持锁。
static FIREWALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 后台防火墙任务与 UI 之间共享的“当前生效/待生效端口 + 已提交端口 + 代次”。
///
/// 启动防火墙任务捕获的是启动瞬间的端口/代次；若用户随后改用新端口启动，
/// 旧任务必须在前置检查与持锁后再次核对，否则管理员权限下旧任务晚到会把
/// 规则删回旧端口，阻断新端口。UI 结果应用同样按代次丢弃过期结果。
///
/// `port` 是任务当前目标（pending 期间为新端口），`committed_port` 只由
/// 配置提交点（`finish_start` / `PortChangeFailed` 回退）更新，初始化即
/// 启动有效端口；过期任务收敛以已提交端口为准，避免把规则停在已被放弃的
/// pending 端口上。
#[derive(Debug)]
struct FirewallGate {
    generation: AtomicU64,
    port: AtomicU32,
    committed_port: AtomicU32,
}

impl FirewallGate {
    fn new(port: u16) -> Self {
        let port = u32::from(port);
        Self {
            generation: AtomicU64::new(0),
            port: AtomicU32::new(port),
            committed_port: AtomicU32::new(port),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn snapshot(&self) -> (u64, u32) {
        (
            self.generation.load(Ordering::SeqCst),
            self.port.load(Ordering::SeqCst),
        )
    }

    fn is_current(&self, generation: u64, port: u32) -> bool {
        let (current_generation, current_port) = self.snapshot();
        target_matches(current_generation, current_port, generation, port)
    }

    fn begin_start(&self, generation: u64, port: u16) {
        self.port.store(u32::from(port), Ordering::SeqCst);
        self.generation.store(generation, Ordering::SeqCst);
    }

    fn set_port(&self, port: u32) {
        self.port.store(port, Ordering::SeqCst);
    }

    fn committed_port(&self) -> u32 {
        self.committed_port.load(Ordering::SeqCst)
    }

    /// 仅在配置提交点更新：过期任务收敛以它为目标，而非未提交的 pending 端口。
    fn commit_port(&self, port: u32) {
        self.committed_port.store(port, Ordering::SeqCst);
    }

    /// 超时/取消时推进代次，让尚未执行或在途的旧任务结果失效。
    fn invalidate(&self, next_generation: u64, effective_port: u32) {
        self.port.store(effective_port, Ordering::SeqCst);
        self.generation.store(next_generation, Ordering::SeqCst);
    }

    /// 退出时使所有后台结果失效；仅返回确实不同于已提交值的 pending 端口，
    /// 调用方只在该情况下执行外部规则恢复。
    fn invalidate_for_shutdown(&self) -> Option<u32> {
        let (_, pending_port) = self.snapshot();
        let committed_port = self.committed_port();
        self.invalidate(self.generation().wrapping_add(1), committed_port);
        (pending_port != committed_port).then_some(committed_port)
    }
}

/// 纯判定：目标代次与端口都一致才允许执行/应用防火墙任务结果。
fn target_matches(
    current_generation: u64,
    current_port: u32,
    expected_generation: u64,
    expected_port: u32,
) -> bool {
    current_generation == expected_generation && current_port == expected_port
}

/// 在截止时刻前轮询 `try_lock` 获取互斥锁；超时返回 `None`。
///
/// 后台防火墙任务不能无限 `lock()` 等待：一个卡住的旧任务会让每次重试
/// 都滞留一个阻塞线程，Start 实际永久失效。
fn lock_until<'a, T>(
    mutex: &'a std::sync::Mutex<T>,
    deadline: Instant,
    poll_interval: Duration,
) -> Option<std::sync::MutexGuard<'a, T>> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                std::thread::sleep(poll_interval.min(deadline.saturating_duration_since(now)));
            }
        }
    }
}

fn lock_firewall_until(deadline: Instant) -> Option<std::sync::MutexGuard<'static, ()>> {
    lock_until(&FIREWALL_LOCK, deadline, FIREWALL_LOCK_POLL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownWorkerWait {
    Completed,
    TimedOut,
    WorkerFailed,
    SpawnFailed,
}

/// 在线程中启动退出收敛任务，主线程只等待固定预算。
/// 调用方返回后，worker 仍可能阻塞在同步 COM 调用中。
fn run_shutdown_worker<F>(
    task: impl FnOnce() + Send + 'static,
    timeout: Duration,
    spawn: F,
) -> ShutdownWorkerWait
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
{
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    if spawn(Box::new(move || {
        task();
        let _ = done_tx.send(());
    }))
    .is_err()
    {
        return ShutdownWorkerWait::SpawnFailed;
    }
    match done_rx.recv_timeout(timeout) {
        Ok(()) => ShutdownWorkerWait::Completed,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => ShutdownWorkerWait::TimedOut,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => ShutdownWorkerWait::WorkerFailed,
    }
}

/// 使 pending 防火墙结果失效，再在线程生命周期独立于 Tokio 的标准线程中收敛。
/// COM 调用无法取消/超时，因此事件循环线程最多等待 2.5 s。
fn shutdown_firewall(gate: &Arc<FirewallGate>) {
    // Normal operation / startup-only rules need no shutdown mutation. Only reconcile
    // a distinct pending port, and preserve the committed-port generation invalidation.
    let Some(committed_port) = gate.invalidate_for_shutdown() else {
        return;
    };
    let shutdown_generation = gate.generation();

    let gate = Arc::clone(gate);
    let wait = run_shutdown_worker(
        move || {
            let Some(_guard) = lock_firewall_until(Instant::now() + FIREWALL_LOCK_WAIT) else {
                logf!("[Firewall] 退出后台任务等待防火墙锁超时；规则可能遗留至下次启动收敛");
                return;
            };
            if !gate.is_current(shutdown_generation, committed_port) {
                logf!("[Firewall] 退出后台任务目标已变化，跳过收敛");
                return;
            }
            match u16::try_from(committed_port) {
                Ok(port) if port != 0 => converge_rule_to_port(port),
                _ => logf!("[Firewall] 退出时已提交端口无效（{committed_port}），跳过规则收敛"),
            }
        },
        SHUTDOWN_FIREWALL_WAIT,
        |task| {
            std::thread::Builder::new()
                .name("udp2cal-firewall-shutdown".to_string())
                .spawn(task)
                .map(drop)
        },
    );
    match wait {
        ShutdownWorkerWait::Completed => {}
        ShutdownWorkerWait::TimedOut => logf!(
            "[Firewall] 退出防火墙收敛等待超过 2.5 s；COM 无法取消，继续退出，规则可能遗留至下次启动收敛"
        ),
        ShutdownWorkerWait::WorkerFailed => {
            logf!("[Firewall] 退出防火墙收敛线程异常结束；继续退出，规则可能遗留至下次启动收敛")
        }
        ShutdownWorkerWait::SpawnFailed => {
            logf!("[Firewall] 无法创建退出防火墙收敛线程；继续退出，规则可能遗留至下次启动收敛")
        }
    }
}

/// 持锁调用返回后的目标判定（纯函数）：仍为当前目标 / 需收敛到已提交端口 /
/// 已提交端口不可用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleCorrection {
    Current,
    ApplyPort(u16),
    Unavailable(u32),
}

fn stale_correction(
    gate_generation: u64,
    gate_port: u32,
    committed_port: u32,
    expected_generation: u64,
    expected_port: u32,
) -> StaleCorrection {
    if target_matches(
        gate_generation,
        gate_port,
        expected_generation,
        expected_port,
    ) {
        return StaleCorrection::Current;
    }
    // 任务已过期：gate_port 可能仍是未提交的 pending 端口（随后可能被
    // Busy/超时放弃），收敛必须以已提交端口为目标。
    match u16::try_from(committed_port) {
        Ok(port) if port != 0 => StaleCorrection::ApplyPort(port),
        _ => StaleCorrection::Unavailable(committed_port),
    }
}

/// 把规则收敛到指定端口（收敛失败只记录日志，不影响过期结果丢弃）。
fn converge_rule_to_port(port: u16) {
    match firewall::add_firewall_rule(port) {
        Ok(()) => logf!("[Firewall] 防火墙规则已收敛到端口 {port}"),
        Err(e) => logf!("[Firewall] 防火墙规则收敛到端口 {port} 失败: {e}"),
    }
}

/// 防火墙调用完成、释放锁前复核目标：若期间超时/新启动推进了代次或改了
/// 目标端口，本任务刚写入的防火墙规则必须收敛到已提交端口，否则旧规则
/// 会被留在错误端口而结果又被丢弃（防火墙副作用无人回滚）。最多纠正一次；
/// 已提交端口不可用时回退恢复 `fallback_port`（若提供）并记录明确错误。
fn reconcile_stale_firewall(
    gate: &FirewallGate,
    generation: u64,
    expected_port: u32,
    fallback_port: Option<u16>,
) {
    let (current_generation, current_port) = gate.snapshot();
    let committed_port = gate.committed_port();
    match stale_correction(
        current_generation,
        current_port,
        committed_port,
        generation,
        expected_port,
    ) {
        StaleCorrection::Current => {}
        StaleCorrection::ApplyPort(port) => {
            logf!(
                "[Firewall] 任务已过期（目标端口 {expected_port}），将规则收敛到已提交端口 {port}"
            );
            converge_rule_to_port(port);
        }
        StaleCorrection::Unavailable(port) => match fallback_port {
            Some(fallback) => {
                logf!(
                    "[Firewall] 任务已过期且已提交端口无效（{port}），回退恢复端口 {fallback} 规则"
                );
                converge_rule_to_port(fallback);
            }
            None => {
                logf!("[Firewall] 任务已过期且已提交端口无效（{port}），无法收敛防火墙规则");
            }
        },
    }
}

fn run_firewall_attempt(
    port: u16,
    old_port: u32,
    generation: u64,
    gate: Arc<FirewallGate>,
) -> Option<FirewallOutcome> {
    let expected_port = u32::from(port);
    if !gate.is_current(generation, expected_port) {
        logf!("[Firewall] 启动任务已过期（端口 {port}），跳过");
        return None;
    }
    let lock_deadline = Instant::now() + FIREWALL_LOCK_WAIT;
    let Some(_guard) = lock_firewall_until(lock_deadline) else {
        if !gate.is_current(generation, expected_port) {
            logf!("[Firewall] 等待防火墙锁超时且任务已过期（端口 {port}），丢弃");
            return None;
        }
        logf!("[Firewall] 等待防火墙锁超时（端口 {port}），未修改规则，允许重试");
        return Some(FirewallOutcome::Busy);
    };
    // 等锁期间用户可能已经启动新端口或超时取消了本次启动：持锁后再核对一次，
    // 避免旧任务把刚应用的新端口规则删掉。
    if !gate.is_current(generation, expected_port) {
        logf!("[Firewall] 启动任务持锁后已过期（端口 {port}），跳过");
        return None;
    }
    let outcome = match firewall::add_firewall_rule(port) {
        Ok(()) => FirewallOutcome::Applied,
        Err(err) => {
            if u32::from(port) == old_port {
                FirewallOutcome::AppliedWithError(err)
            } else {
                // add 会先删旧规则；失败时尽量把旧端口的规则补回去。
                let restore = u16::try_from(old_port)
                    .ok()
                    .filter(|p| *p != 0)
                    .map(firewall::add_firewall_rule)
                    .transpose()
                    .err();
                FirewallOutcome::PortChangeFailed { err, restore }
            }
        }
    };
    // 持锁期间任务可能已超时/被新启动取代：结果仍按过期丢弃，但刚产生的
    // 防火墙副作用必须在释放锁前收敛到已提交端口；已提交端口不可用时回退
    // 恢复原端口规则。
    let fallback_port = u16::try_from(old_port).ok().filter(|p| *p != 0);
    reconcile_stale_firewall(&gate, generation, expected_port, fallback_port);
    drop(_guard);
    Some(outcome)
}

fn run_startup_firewall(
    port: u16,
    generation: u64,
    gate: Arc<FirewallGate>,
) -> Option<Result<(), String>> {
    let expected_port = u32::from(port);
    if !gate.is_current(generation, expected_port) {
        logf!("[Firewall] 启动规则任务已过期（端口 {port}），跳过");
        return None;
    }
    let lock_deadline = Instant::now() + FIREWALL_LOCK_WAIT;
    let Some(_guard) = lock_firewall_until(lock_deadline) else {
        if !gate.is_current(generation, expected_port) {
            logf!("[Firewall] 启动规则任务等锁超时且已过期（端口 {port}），丢弃");
            return None;
        }
        logf!("[Firewall] 启动规则任务等待防火墙锁超时（端口 {port}）");
        let secs = FIREWALL_LOCK_WAIT.as_secs().to_string();
        return Some(Err(i18n::tf(
            "error.firewall_lock_timeout",
            &[("secs", &secs)],
        )));
    };
    if !gate.is_current(generation, expected_port) {
        logf!("[Firewall] 启动规则任务持锁后已过期（端口 {port}），跳过");
        return None;
    }
    let result = firewall::add_firewall_rule(port);
    // 启动任务执行期间用户可能已点击启动并切换端口：收敛规则到当前目标，
    // 本任务返回的旧结果由 UI 按代次丢弃。
    reconcile_stale_firewall(&gate, generation, expected_port, Some(port));
    drop(_guard);
    Some(result)
}

/// 在独立标准线程执行阻塞任务，经 oneshot 回传结果。
///
/// 不用 `tokio::task::spawn_blocking`：iced 退出时会 drop 内部 tokio Runtime，
/// 而 Runtime drop 会等待 blocking 池任务结束；netsh 卡住时退出会被拖住。
/// 标准线程不参与 Runtime 生命周期，进程退出时自然终止。
fn spawn_offline<F, T>(
    name: &'static str,
    f: F,
) -> impl std::future::Future<Output = Option<T>> + Send + 'static
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(f());
        });
    async move { rx.await.ok() }
}

/// 单实例互斥体判定 —— 纯函数便于表测试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MutexOutcome {
    /// 本进程创建了互斥体，是首实例
    Primary,
    /// CreateMutexW 成功但 GetLastError()==ERROR_ALREADY_EXISTS
    AlreadyRunning,
    /// CreateMutexW 返回 ERROR_ACCESS_DENIED：互斥体由更高完整性（管理员）
    /// 实例持有，必须同样按“已有实例”处理，否则普通权限实例会双开
    AccessDenied,
    /// 其它创建失败：无法判定，按首实例继续（不让单实例锁阻断启动）
    Failed,
}

/// `CreateMutexW` 失败时 windows crate 把 Win32 错误包装成 HRESULT
/// （`HRESULT_FROM_WIN32`：0x8007xxxx）。还原出 Win32 错误码供分类。
fn hresult_to_win32(code: i32) -> u32 {
    let raw = code as u32;
    if raw & 0xFFFF_0000 == 0x8007_0000 {
        raw & 0xFFFF
    } else {
        raw
    }
}

fn classify_mutex(result: Result<(), u32>, last_error: u32) -> MutexOutcome {
    match result {
        Ok(()) if last_error == ERROR_ALREADY_EXISTS.0 => MutexOutcome::AlreadyRunning,
        Ok(()) => MutexOutcome::Primary,
        Err(code) if code == ERROR_ACCESS_DENIED.0 => MutexOutcome::AccessDenied,
        Err(_) => MutexOutcome::Failed,
    }
}

/// 提示内容与级别。渲染时按当前语言取词，因此切换语言（含托盘切换、启动期间）
/// 不需要重算或重建已格式化的文本；外部（OS / firewall.rs）错误字符串作为
/// Raw 或占位符值保存（创建时已本地化，无法随语言切换重译）。
#[derive(Debug, Clone)]
pub(crate) struct Notice {
    content: NoticeContent,
    level: NoticeLevel,
}

#[derive(Debug, Clone)]
enum NoticeContent {
    Raw(String),
    Template {
        key: &'static str,
        args: Vec<(&'static str, String)>,
    },
    /// 多条未解决错误的合并展示：各自保留结构化内容，切换语言仍能重译。
    Combined(Vec<Notice>),
}

impl Notice {
    pub(crate) fn raw(text: impl Into<String>, level: NoticeLevel) -> Self {
        Self {
            content: NoticeContent::Raw(text.into()),
            level,
        }
    }

    pub(crate) fn template(
        key: &'static str,
        level: NoticeLevel,
        args: &[(&'static str, String)],
    ) -> Self {
        Self {
            content: NoticeContent::Template {
                key,
                args: args.to_vec(),
            },
            level,
        }
    }

    pub(crate) fn level(&self) -> NoticeLevel {
        self.level
    }

    pub(crate) fn render(&self) -> String {
        match &self.content {
            NoticeContent::Raw(text) => text.clone(),
            NoticeContent::Template { key, args } => {
                let rendered: Vec<(&str, &dyn std::fmt::Display)> = args
                    .iter()
                    .map(|(k, v)| (*k, v as &dyn std::fmt::Display))
                    .collect();
                i18n::tf(key, &rendered)
            }
            NoticeContent::Combined(parts) => parts
                .iter()
                .map(Notice::render)
                .collect::<Vec<_>>()
                .join("; "),
        }
    }

    /// 模板 key（仅模板级提示；合并提示需先 `flatten_into`）。
    fn template_key(&self) -> Option<&'static str> {
        match &self.content {
            NoticeContent::Template { key, .. } => Some(key),
            _ => None,
        }
    }

    /// 展开合并提示为单条模板/Raw 列表，便于去重与定向清理。
    fn flatten_into(&self, out: &mut Vec<Notice>) {
        match &self.content {
            NoticeContent::Combined(parts) => {
                for part in parts {
                    part.flatten_into(out);
                }
            }
            _ => out.push(self.clone()),
        }
    }

    fn combined(parts: Vec<Notice>) -> Self {
        let level = if parts.iter().any(|part| part.level() == NoticeLevel::Error) {
            NoticeLevel::Error
        } else {
            NoticeLevel::Info
        };
        Self {
            content: NoticeContent::Combined(parts),
            level,
        }
    }
}

/// 合并两条 Error 提示：展开后按模板 key（Raw 按文本）去重，同一项只保留
/// 最新版本，避免重复保存失败等条目无限累积。
fn merge_error_notices(old: Notice, new: Notice) -> Notice {
    let mut parts = Vec::new();
    old.flatten_into(&mut parts);
    new.flatten_into(&mut parts);
    let mut deduped: Vec<Notice> = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(idx) =
            deduped
                .iter()
                .position(|prev| match (prev.template_key(), part.template_key()) {
                    (Some(a), Some(b)) => a == b,
                    (None, None) => prev.render() == part.render(),
                    _ => false,
                })
        {
            deduped.remove(idx);
        }
        deduped.push(part);
    }
    match deduped.len() {
        0 => new,
        1 => deduped.pop().unwrap_or(new),
        _ => Notice::combined(deduped),
    }
}

/// 写入新的瞬时提示：不静默覆盖尚未解决的旧 Error。
///
/// - 旧提示为 Error 且新提示为 Error：合并保留两者；
/// - 旧提示为 Error 且新提示为 Info：保留旧 Error（瞬时状态不得冲掉告警）；
/// - 其余情况：用新提示替换。
fn set_notice(slot: &mut Option<Notice>, new: Notice) {
    match slot.take() {
        Some(old) if old.level() == NoticeLevel::Error => {
            if new.level() == NoticeLevel::Error {
                *slot = Some(merge_error_notices(old, new));
            } else {
                *slot = Some(old);
            }
        }
        _ => *slot = Some(new),
    }
}

/// 按模板 key 定向清除提示中的指定条目（只清该 key，保留其它无关 Error）。
fn clear_notice_template_key(slot: &mut Option<Notice>, key: &str) {
    let Some(current) = slot.take() else {
        return;
    };
    let mut parts = Vec::new();
    current.flatten_into(&mut parts);
    parts.retain(|part| part.template_key() != Some(key));
    *slot = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(Notice::combined(parts)),
    };
}

/// 点击「启动」时的输入校验类提示 key：合法启动只清这些条目，
/// 其它未解决 Error（配置保存失败、自启失败、防火墙失败等）必须保留。
const VALIDATION_NOTICE_KEYS: [&str; 5] = [
    "notice.ip_empty",
    "notice.ip_invalid",
    "notice.port_invalid",
    "notice.port_zero",
    "notice.port_reserved",
];

/// 合法启动取代旧的输入校验类提示；其它未解决 Error 原样保留。
fn clear_validation_notices(slot: &mut Option<Notice>) {
    for key in VALIDATION_NOTICE_KEYS {
        clear_notice_template_key(slot, key);
    }
}

/// 持续告警按来源拆分：托盘降级永不被启动成功清除；启动时防火墙失败可由
/// 后续成功启动（本次无防火墙错误）覆盖清除。
#[derive(Debug, Clone, Default)]
struct PersistentNotices {
    tray: Option<Notice>,
    startup_firewall: Option<Notice>,
}

impl PersistentNotices {
    /// 瞬时提示优先；其次启动防火墙错误（与托盘合并后的文案）；最后托盘降级。
    fn active<'a>(&'a self, transient: Option<&'a Notice>) -> Option<&'a Notice> {
        transient
            .or(self.startup_firewall.as_ref())
            .or(self.tray.as_ref())
    }

    /// 启动流程完成时调用：仅本次无防火墙错误才清除旧的启动防火墙告警，
    /// 托盘降级告警始终保留。
    fn on_finish_start(&mut self, had_firewall_error: bool) {
        if !had_firewall_error {
            self.startup_firewall = None;
        }
    }
}

/// pending 启动等待防火墙结果的中间态；记录代次与起始时刻供超时/过期校验。
#[derive(Debug, Clone)]
pub(crate) struct PendingStart {
    generation: u64,
    started_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingTimeoutDecision {
    Ignore,
    Expire,
}

/// 纯判定：仅当前 pending 的代次匹配且已到超时时长才过期。
fn decide_pending_timeout(
    pending: Option<&PendingStart>,
    generation: u64,
    now: Instant,
    timeout: Duration,
) -> PendingTimeoutDecision {
    match pending {
        Some(pending)
            if pending.generation == generation
                && now.saturating_duration_since(pending.started_at) >= timeout =>
        {
            PendingTimeoutDecision::Expire
        }
        _ => PendingTimeoutDecision::Ignore,
    }
}

/// 纯判定：启动结果只对仍在等待的同一代次生效；超时/新启动后旧结果一律丢弃。
fn start_result_is_current(pending_generation: Option<u64>, result_generation: u64) -> bool {
    pending_generation == Some(result_generation)
}

/// pending 期间锁定 IP/端口输入：启动结果携带点击时的地址/端口，
/// 完成/失败时统一回写，避免中途编辑与结果互相覆盖。
pub(crate) fn address_input_locked(pending_start: bool) -> bool {
    pending_start
}

/// 端口输入校验口径：空串允许继续输入（不标红），非数字/越界标红。
fn port_input_is_valid(port_input: &str) -> bool {
    port_input.parse::<u16>().is_ok() || port_input.is_empty()
}

/// 完成/失败后的输入回写快照：`ip_input` / `port_input` / `port_valid` 必须
/// 一并重算，避免回写了新端口却保留旧 `port_valid`（合法端口显示红框）。
fn synced_address_inputs(ip: &str, port: u32) -> (String, String, bool) {
    let port_input = port.to_string();
    let port_valid = port_input_is_valid(&port_input);
    (ip.to_string(), port_input, port_valid)
}

/// 只清 Info 级瞬时提示，Error（如自启保存失败、配置保存失败）必须保留。
///
/// 当前生产仅写入 `Error`，因此对现有提示为空操作；`Info` 为保留级别，
/// 样式与合并路径保留，后续需要瞬时状态提示时启用。
fn clear_info_slot(notice: &mut Option<Notice>) {
    if notice
        .as_ref()
        .is_some_and(|notice| notice.level() != NoticeLevel::Error)
    {
        *notice = None;
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StatusInfo {
    pub(crate) bitrate_kbps: f32,
    pub(crate) level_db: f32,
}

/// 提示行的语义级别。
/// 历史实现靠中文子串（"失败/无效/不能/断开/不是合法"）猜测配色，
/// 任何文案调整都会让颜色错位；改为在写入处显式声明。
///
/// 当前生产仅写入 `Error`；`Info` 为保留级别（样式、合并与
/// `clear_info_notice` 清理路径保留），`clear_info_notice` 仅清 Info，
/// 对 Error 为空操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeLevel {
    /// 保留级别：当前生产不写入，仅测试/后续瞬时状态使用
    Info,
    Error,
}

pub(crate) struct AppState {
    /// 会话级共享状态：绑定、抖动缓冲、反向发送与音频统计。
    pub(crate) session: Arc<session::Session>,
    pub(crate) config: config::Config,
    pub(crate) ip_input: String,
    pub(crate) port_input: String,
    pub(crate) port_valid: bool,
    pub(crate) is_running: bool,
    pub(crate) connected: bool,
    /// 是否处于“已断开”而非“等待首次连接”（用于状态点文案）
    pub(crate) disconnected: bool,
    pub(crate) last_bitrate: f32,
    pub(crate) last_level_db: f32,
    /// 瞬时提示（输入校验 / 本次操作失败 / 局部设置错误）。
    /// 启动成功只清非 Error 级提示；pending 期间后台静默应用防火墙规则，
    /// view 仅从 `pending_start` 派生 Start 禁用/灰显与地址只读框，
    /// 有局部 Error 时才显示提示浮层。
    pub(crate) notice: Option<Notice>,
    /// 持续告警（托盘降级、启动时防火墙失败），按来源独立存取。
    persistent_notices: PersistentNotices,
    /// 托盘是否降级为不可用（用于启动防火墙失败时合并提示）
    pub(crate) tray_unavailable: bool,
    /// 正在后台应用防火墙规则的启动代次；完成后才提交配置/启动会话。
    /// 用代次避免过期结果覆盖用户后续操作。
    pub(crate) pending_start: Option<PendingStart>,
    pub(crate) next_start_generation: u64,
    /// 与后台防火墙线程共享的当前目标端口与代次（防旧任务晚到覆盖新端口）。
    firewall_gate: Arc<FirewallGate>,
    pub(crate) vb_cable_installed: bool,
    /// 底部广播地址文案：随当前语言生成一次，菜单切语言时更新。
    /// 重绘频率远高于语言切换，没必要每帧重新查表 + 格式化。
    pub(crate) footer_broadcast: String,
    pub(crate) last_toggle_instant: Instant,
    /// 上次写音频诊断日志的时间（30s 一次，避免刷盘）
    pub(crate) last_stats_log: Instant,
    pub(crate) reverse_enabled: bool,
}

impl AppState {
    /// 当前要显示的提示：瞬时提示优先，否则显示持续告警（启动防火墙错误优先于托盘降级）。
    pub(crate) fn active_notice(&self) -> Option<&Notice> {
        self.persistent_notices.active(self.notice.as_ref())
    }
}

pub(crate) fn run() -> Result<(), iced::Error> {
    // 单实例检查必须先于 logger::init()：第二个实例若初始化日志，会向第一
    // 实例正在写的 udp2cal.log 追加并可能触发轮转（重命名对方正写的文件），
    // 造成日志错乱/丢失。重复启动路径绝不触碰共享日志文件。
    let mutex_outcome = unsafe {
        // SAFETY: `name` 是本作用域内以 `\0` 结尾的 `Vec<u16>`；`CreateMutexW`
        // 返回的句柄故意泄漏到进程结束（单实例锁整个进程生命周期有效）。
        let name: Vec<u16> = "UDP2CAL_SingleInstance_Mutex\0".encode_utf16().collect();
        let result = CreateMutexW(None, true, PCWSTR::from_raw(name.as_ptr()));
        // 必须紧跟 CreateMutexW 读取 last error，之后不再调用任何 Win32 API
        let last_error = GetLastError().0;
        let created = match result {
            Ok(_) => Ok(()),
            Err(e) => Err(hresult_to_win32(e.code().0)),
        };
        classify_mutex(created, last_error)
    };
    match mutex_outcome {
        MutexOutcome::Primary => {}
        MutexOutcome::AlreadyRunning | MutexOutcome::AccessDenied => {
            // logger 尚未初始化，此处 logf! 仅旁路 stderr（不会写/轮转共享日志）
            if mutex_outcome == MutexOutcome::AccessDenied {
                logf!("[App] 单实例互斥体创建返回 ERROR_ACCESS_DENIED，判定已有高权限实例在运行");
            }
            // 已有实例在运行：不弹任何提示框，直接请求它自己弹出窗口。
            // 信号通道不可用（运行中的是旧版本、没有唤醒事件）时才回退
            // 到旧的裸激活——该路径会让 winit 可见性状态失同步，导致
            // 弹出后的窗口点"X"失效，仅作为兼容兜底。
            if !tray::signal_show_request() {
                logf!("[App] 唤醒事件不可用，回退为直接激活已有窗口");
                tray::focus_existing_window("UDP2CAL");
            }
            return Ok(());
        }
        MutexOutcome::Failed => {
            logf!("[App] 单实例互斥体创建失败，按首实例继续启动");
        }
    }

    // 确认本进程为首实例后再初始化落盘日志 / panic hook / 界面语言。
    logger::init();
    // 任何线程 panic 都要落盘：GUI 子系统下 stderr 会被丢弃
    logger::install_panic_hook();
    logf!("[App] 启动 v{}", env!("CARGO_PKG_VERSION"));
    if let Some(p) = logger::path() {
        logf!("[App] 日志文件: {}", p.display());
    }
    // 只读语言，不触发设备 ID 的生成/落盘。
    i18n::set_active(&config::load_language());

    // 单实例检查通过后再接管电源：运行期保持系统唤醒、关闭 EcoQoS 降频，
    // 守卫持有到 main 结束（iced 事件循环退出）才恢复。
    let _power_guard = power::ProcessPowerGuard::acquire();

    // 唤醒事件要在任何耗时初始化之前建好：第二个实例可能在配置加载/
    // 音频初始化期间就启动并期望能通知到本实例。
    tray::create_show_request_event();

    let startup_cfg = config::Config::load();
    let session = session::Session::from_config(&startup_cfg);
    let startup_port =
        u16::try_from(startup_cfg.listen_port).unwrap_or(protocol::DEFAULT_LISTEN_PORT);

    // P2P 系统初始化：发现监听（单播应答）与接收流共享同一个会话实例。
    // 旧的周期广播状态机已停用并移除，不再随启动创建。
    net::start_broadcast_listener(Arc::clone(&session));
    session::init_audio_worker(Arc::clone(&session));

    // 初始化图标
    let (icon_rgba, w, h) = tray::load_icon_rgba();

    // 系统托盘（失败不致命：降级为"关窗即退出"）
    let tray_ok = tray::install_tray(
        icon_rgba.clone(),
        w,
        h,
        startup_cfg.resolved_water_target_ms(),
        &startup_cfg.language,
    );
    let tray_unavailable = !tray_ok;
    if tray_unavailable {
        logf!("[Tray] 托盘不可用，降级为关闭窗口即退出");
    }

    // 持续告警：托盘降级独立保存，永不被后续启动成功清除；
    // 启动防火墙失败结果在收到后单独写入另一来源字段。
    let tray_notice = if tray_unavailable {
        Some(Notice::template(
            "notice.tray_unavailable",
            NoticeLevel::Error,
            &[],
        ))
    } else {
        None
    };
    // 跨线程共享目标端口/代次：初始为目标生效端口，启动任务与后续 Start 共用。
    let firewall_gate = Arc::new(FirewallGate::new(startup_port));

    // 主窗体
    let ui_session = Arc::clone(&session);
    let shutdown_gate = Arc::clone(&firewall_gate);
    let result = iced::application(
        move || {
            // 复用启动时已读出的配置：boot 是 `Fn`，克隆一份即可，
            // 避免再读一次注册表（两次读取之间配置理论上可能被外部改写）。
            let cfg = startup_cfg.clone();
            let now = Instant::now();
            let mut state = AppState {
                footer_broadcast: i18n::tf(
                    "footer.broadcast_addr",
                    &[("port", &protocol::DISCOVER_PORT)],
                ),
                session: Arc::clone(&ui_session),
                ip_input: cfg.listen_ip.clone(),
                port_input: cfg.listen_port.to_string(),
                port_valid: true,
                is_running: false,
                connected: false,
                disconnected: false,
                last_bitrate: 0.0,
                last_level_db: -60.0,
                notice: None,
                persistent_notices: PersistentNotices {
                    tray: tray_notice.clone(),
                    startup_firewall: None,
                },
                tray_unavailable,
                pending_start: None,
                next_start_generation: 0,
                firewall_gate: Arc::clone(&firewall_gate),
                vb_cable_installed: audio::detect_vb_cable(),
                reverse_enabled: cfg.reverse_enabled != 0,
                config: cfg,
                last_toggle_instant: now,
                last_stats_log: now,
            };
            // 无人值守启动：UDP2CAL_AUTOSTART=1 时直接进入运行态（自动化测试 /
            // 托盘常驻场景），等价于用户点一次"开始"。核心态与 UI 消息路径一致。
            if std::env::var_os("UDP2CAL_AUTOSTART").is_some_and(|v| v != "0") {
                ui_session.set_running(true);
                ui_session.reset_to_ready();
                state.is_running = true;
                logf!("[App] UDP2CAL_AUTOSTART 生效：已自动进入运行态");
            }
            // 防火墙放行放到后台线程：netsh/COM 在普通权限或规则不匹配时
            // 可能耗时数秒，不能阻塞 UI 线程启动/冻结窗口。任务执行前/持锁后
            // 均核对共享代次与端口，过期则跳过，避免旧端口任务覆盖新端口规则。
            let startup_generation = firewall_gate.generation();
            let startup_gate = Arc::clone(&firewall_gate);
            let firewall_task = Task::perform(
                spawn_offline("udp2cal-fw-startup", move || {
                    run_startup_firewall(startup_port, startup_generation, startup_gate)
                }),
                move |outcome| Message::StartupFirewallResult {
                    port: u32::from(startup_port),
                    generation: startup_generation,
                    result: outcome.flatten(),
                },
            );
            (state, firewall_task)
        },
        AppState::update,
        AppState::view,
    )
    .title("UDP2CAL")
    .subscription(AppState::subscription)
    .default_font(iced::Font::with_name("Microsoft YaHei"))
    .theme(Theme::Dark)
    .window(iced::window::Settings {
        // ⚠ 此尺寸是精心设计的视觉尺寸，请勿修改。
        // 320×290 客户区 + 1px 边框 + 标题栏，成品窗口恰好是 322×322 的完美正方形；
        // 任何改动都会破坏这个正方形比例。
        size: iced::Size::new(ui::WINDOW_WIDTH, ui::WINDOW_HEIGHT),
        position: iced::window::Position::Centered,
        resizable: false,
        // 托盘不可用时必须让 X 真正退出：否则窗口隐藏后再也唤不回来，
        // 进程会变成只能从任务管理器结束的幽灵进程。
        exit_on_close_request: !tray_ok,
        icon: iced::window::icon::from_rgba(icon_rgba, w, h).ok(),
        ..Default::default()
    })
    .run();

    // 事件循环已结束（无论正常退出还是出错）：先使后台防火墙任务失效，
    // 防止 pending 端口规则在 UI 不再消费结果时遗留；再落盘实时线程日志。
    shutdown_firewall(&shutdown_gate);
    logger::flush_deferred();

    // 事件循环已结束：在主线程显式释放唯一持有的托盘对象，触发平台 Drop
    // （NIM_DELETE/DestroyWindow）；无论正常退出还是出错都执行。
    tray::shutdown_tray();
    result
}

impl AppState {
    /// 保存配置，失败必须留证据。
    ///
    /// 注册表写入可能被杀毒软件/组策略拦截。用 `let _ =` 吞掉错误会让用户
    /// 以为设置已持久化：重启后配置静默回退，而日志里没有任何线索。为此把
    /// 错误写进日志并提示用户（回滚语义由各调用点自己决定，这里不改配置值）。
    ///
    /// 返回 `Err(raw_err)` 时已记录日志并写入 `config_save_failed` Error 提示：
    /// 调用方不得紧接着无条件清空 `notice`，否则用户什么也看不到。
    fn persist_config(&mut self) -> Result<(), String> {
        match self.config.save() {
            Ok(()) => {
                // 保存成功说明此前未解决的保存失败已恢复：只定向清除该模板，
                // 不误伤其它无关 Error（防火墙/引擎/自启失败等）。
                clear_notice_template_key(&mut self.notice, "notice.config_save_failed");
                Ok(())
            }
            Err(e) => {
                let error = e.to_string();
                logf!("[Config] 保存配置失败: {error}");
                set_notice(
                    &mut self.notice,
                    Notice::template(
                        "notice.config_save_failed",
                        NoticeLevel::Error,
                        &[("err", error.clone())],
                    ),
                );
                Err(error)
            }
        }
    }

    /// 配置保存成功后清理瞬时提示：只清掉 Info 级提示。
    ///
    /// 当前生产仅写入 `Error`，因此对现有提示为空操作；`Info` 为保留级别
    /// （样式与合并路径保留），`clear_info_notice` 仅清 Info、对 Error 为空操作。
    ///
    /// 防火墙规则添加失败、自启保存失败等 Error 提示不能因为一次成功的
    /// 配置保存或启动成功就消失：入站仍被拦截/设置仍可能未持久化，而
    /// release 构建没有控制台，用户将没有任何线索。
    /// 持续告警（`persistent_notices`）完全不受影响。
    fn clear_info_notice(&mut self) {
        clear_info_slot(&mut self.notice);
    }

    /// pending 失败/超时后回到可重试状态：清 pending、推进代次并把共享目标
    /// 端口回落到已提交配置端口；仍在途的旧任务结果据此丢弃并在释放锁后
    /// 把规则收敛回原有效端口。
    fn abandon_pending_start(&mut self) {
        self.pending_start = None;
        self.next_start_generation = self.next_start_generation.wrapping_add(1);
        let effective_port = self.config.listen_port;
        self.firewall_gate
            .invalidate(self.next_start_generation, effective_port);
    }

    /// 统一回写监听地址输入与端口校验态（完成/失败路径共用）。
    fn sync_address_inputs(&mut self, ip: &str, port: u32) {
        let (ip_input, port_input, port_valid) = synced_address_inputs(ip, port);
        self.ip_input = ip_input;
        self.port_input = port_input;
        self.port_valid = port_valid;
    }

    /// 防火墙任务成功（或同端口失败但允许继续）后真正提交配置并进入运行态。
    ///
    /// 提示合并规则：
    /// - 保存成功 + 无防火墙错误：仅清 Info 级提示（当前生产不写 Info，实际
    ///   为空操作；保留 pending 期间自启保存失败等 Error 提示；持续告警保留）；
    /// - 保存成功 + 同端口防火墙失败：展示带管理员重试指引的防火墙提示；
    /// - 保存失败 + 防火墙错误：合并展示两条独立模板 Error（防火墙 + 配置
    ///   保存失败），避免防火墙错误只进日志，且后续保存成功可定向清除
    ///   `notice.config_save_failed` 而保留防火墙错误；
    /// - 保存失败 + 无防火墙错误：保留 `persist_config` 写入的提示。
    ///
    /// 本次无防火墙错误说明防火墙规则已可用：清除旧的启动防火墙告警
    /// （托盘降级告警仍保留）。
    fn finish_start(
        &mut self,
        port: u16,
        old_port: u32,
        ip: String,
        firewall_error: Option<String>,
    ) {
        self.sync_address_inputs(&ip, port as u32);
        self.config.listen_ip = ip;
        self.config.listen_port = port as u32;
        let saved = self.persist_config();
        self.session.set_listen_port(port as u32);
        self.firewall_gate.set_port(port as u32);
        self.firewall_gate.commit_port(port as u32);

        // 上次音频初始化失败过则重试一次（例如用户刚装好 VB-Cable）
        if matches!(
            self.session.audio_state(),
            session::AudioInitState::DecoderFailed | session::AudioInitState::DeviceFailed
        ) {
            session::init_audio_worker(Arc::clone(&self.session));
        }

        self.session.set_running(true);
        self.session.reset_to_ready();
        // 让启动后的第一个 30 s 统计窗口覆盖完整时长：沿用旧会话的
        // `last_stats_log` 会让首条日志在 0.5 s 时以“30s”名义打印。
        self.last_stats_log = Instant::now();
        self.is_running = true;
        self.reset_connection_stats();

        self.persistent_notices
            .on_finish_start(firewall_error.is_some());
        match (saved, firewall_error) {
            (Ok(()), Some(err)) => {
                // 保存成功但防火墙失败：既有未解决 Error（如 pending 期间
                // 自启失败）与防火墙错误合并展示，不静默覆盖。
                set_notice(
                    &mut self.notice,
                    Notice::template(
                        "notice.firewall_failed",
                        NoticeLevel::Error,
                        &[
                            ("port", port.to_string()),
                            ("old_port", old_port.to_string()),
                            ("err", err),
                        ],
                    ),
                );
            }
            (Ok(()), None) => {
                // 只清 Info 级提示；pending 期间自启保存失败等 Error 必须保留。
                // 旧的 config_save_failed 已由 persist_config 成功时定向清除。
                // 托盘降级独立存于 persistent_notices.tray，不受影响。
                self.clear_info_notice();
            }
            (Err(save_err), Some(err)) => {
                // 先移除 persist_config 刚写入的单项 config_save_failed，再按
                // 合并语义依次写入两条独立模板 Error（防火墙失败 + 配置保存
                // 失败）：后续 persist_config 成功只定向清 config_save_failed，
                // 防火墙错误仍会保留，不会残留不可清除的组合文案。
                clear_notice_template_key(&mut self.notice, "notice.config_save_failed");
                set_notice(
                    &mut self.notice,
                    Notice::template(
                        "notice.firewall_failed",
                        NoticeLevel::Error,
                        &[
                            ("port", port.to_string()),
                            ("old_port", old_port.to_string()),
                            ("err", err),
                        ],
                    ),
                );
                set_notice(
                    &mut self.notice,
                    Notice::template(
                        "notice.config_save_failed",
                        NoticeLevel::Error,
                        &[("err", save_err)],
                    ),
                );
            }
            (Err(_), None) => {
                // persist_config 已写入 config_save_failed 提示（并合并了其它 Error）
            }
        }
        self.vb_cable_installed = audio::detect_vb_cable();
        // 应用反向串流设置到全局
        self.session.set_reverse_enabled(self.reverse_enabled);
    }

    /// 回到停止态：复位会话与所有随运行态变化的界面字段。
    ///
    /// `disable_reverse` 保留 ToggleRunning 的额外副作用；提示行由调用方
    /// 按各自语义处理（停止时只清 Info 提示、引擎错误时合并不覆盖写入错误文本）。
    fn reset_to_stopped(&mut self, disable_reverse: bool) {
        // 停止路径及时落盘实时线程经延迟队列入队的日志（如反向发送线程
        // 退出日志），不依赖后续是否还有 StatusUpdate。
        logger::flush_deferred();
        self.session.set_running(false);
        if disable_reverse {
            self.session.set_reverse_enabled(false);
        }
        self.session.reset_to_ready();
        self.is_running = false;
        self.reset_connection_stats();
    }

    /// 连接状态与瞬时统计归零（启动/停止/引擎错误三条路径共用）。
    fn reset_connection_stats(&mut self) {
        self.connected = false;
        self.disconnected = false;
        self.last_bitrate = 0.0;
        self.last_level_db = -60.0;
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::IpChanged(s) => {
                // pending 期间锁定地址输入：启动结果携带的是点击时的地址，
                // 避免完成回写与用户中途编辑互相覆盖。
                if address_input_locked(self.pending_start.is_some()) {
                    return Task::none();
                }
                self.ip_input = s;
                Task::none()
            }
            Message::PortChanged(s) => {
                if address_input_locked(self.pending_start.is_some()) {
                    return Task::none();
                }
                self.port_input = s;
                self.port_valid = port_input_is_valid(&self.port_input);
                Task::none()
            }
            Message::ToggleAutoStart(enabled) => {
                // 写入失败必须回滚开关并告知用户，避免"开关假亮"
                let previous = self.config.is_auto_start();
                match self.config.set_auto_start(enabled) {
                    Ok(()) => match self.persist_config() {
                        Ok(()) => self.clear_info_notice(),
                        Err(e) => {
                            // 保存失败：Config::save 已回滚配置字段，这里把 Run 值与
                            // 配置 auto_start 一并恢复为切换前状态，避免界面/配置与
                            // 实际自启不一致。persist_config 写入的 Error 保留。
                            if let Err(rollback_err) = self.config.set_auto_start(previous) {
                                logf!(
                                    "[Config] 自启保存失败后回滚失败（保存错误: {e}; 回滚错误: {rollback_err}）"
                                );
                                // 与已有 config_save_failed Error 合并展示，不覆盖。
                                set_notice(
                                    &mut self.notice,
                                    Notice::raw(rollback_err, NoticeLevel::Error),
                                );
                            }
                        }
                    },
                    Err(e) => {
                        set_notice(&mut self.notice, Notice::raw(e, NoticeLevel::Error));
                    }
                }
                Task::none()
            }
            Message::ToggleReverse(enabled) => {
                // 运行中不可更改
                if self.is_running {
                    return Task::none();
                }
                self.reverse_enabled = enabled;
                self.session.set_reverse_enabled(enabled);
                self.config.set_reverse_enabled(enabled);
                if self.persist_config().is_ok() {
                    self.clear_info_notice();
                }
                Task::none()
            }
            Message::SetWaterTarget(ms) => {
                self.config.water_target_ms = ms;
                if self.persist_config().is_ok() {
                    self.clear_info_notice();
                }
                // 解码线程每轮读取该原子值，运行中也能立即换目标
                self.session.set_water_target_ms(ms);
                // muda 点击时会自动翻转勾选，必须在状态生效后按真实状态重建菜单
                tray::refresh_menu(
                    self.config.resolved_water_target_ms(),
                    &self.config.language,
                );
                Task::none()
            }
            Message::SetLanguage(code) => {
                self.config.language = code;
                i18n::set_active(&self.config.language);
                // 语言变了，缓存的底部文案必须同步刷新（构造时已设置过语言）。
                // 结构化 Notice 在渲染时按当前语言取词，无需重算。
                self.footer_broadcast = i18n::tf(
                    "footer.broadcast_addr",
                    &[("port", &protocol::DISCOVER_PORT)],
                );
                if self.persist_config().is_ok() {
                    self.clear_info_notice();
                }
                tray::refresh_menu(
                    self.config.resolved_water_target_ms(),
                    &self.config.language,
                );
                Task::none()
            }
            Message::StartupFirewallResult {
                port,
                generation,
                result,
            } => {
                // 过期结果（用户已改用其它端口启动/重试）不得覆盖新状态，
                // 也不能把旧端口错误重新显示成持续告警。
                if !self.firewall_gate.is_current(generation, port) {
                    logf!("[Firewall] 启动规则结果已过期（端口 {port}），丢弃");
                    return Task::none();
                }
                match result {
                    Some(Err(err)) => {
                        logf!("[Firewall] 端口 {port} 规则添加失败: {err}");
                        self.persistent_notices.startup_firewall = Some(if self.tray_unavailable {
                            Notice::template(
                                "notice.firewall_and_tray_failed",
                                NoticeLevel::Error,
                                &[("port", port.to_string()), ("err", err)],
                            )
                        } else {
                            Notice::template(
                                "notice.firewall_failed",
                                NoticeLevel::Error,
                                &[
                                    ("port", port.to_string()),
                                    ("old_port", port.to_string()),
                                    ("err", err),
                                ],
                            )
                        });
                    }
                    Some(Ok(())) => {
                        logf!("[Firewall] 端口 {port} 规则已放行");
                    }
                    None => {
                        logf!("[Firewall] 启动规则任务因目标变化跳过（端口 {port}）");
                    }
                }
                Task::none()
            }
            Message::FirewallStartResult {
                generation,
                port,
                old_port,
                ip,
                outcome,
            } => {
                // 过期结果（用户已重新操作/超时代次已推进）不得覆盖新状态
                let pending_generation = self.pending_start.as_ref().map(|p| p.generation);
                if !start_result_is_current(pending_generation, generation) {
                    return Task::none();
                }
                self.pending_start = None;
                let Some(outcome) = outcome else {
                    // 任务因代次过期被跳过：回到可重试状态
                    self.abandon_pending_start();
                    set_notice(
                        &mut self.notice,
                        Notice::template("notice.start_interrupted", NoticeLevel::Error, &[]),
                    );
                    return Task::none();
                };
                // 仅清 Info 级提示；pending 期间自启保存失败等 Error 保留
                // （pending_start 已清除；view 仅从 pending_start 派生 Start
                // 禁用/灰显与地址只读框，有局部 Error 时才显示提示浮层）。
                self.clear_info_notice();
                match outcome {
                    FirewallOutcome::Busy => {
                        // 等锁超时：本次未修改防火墙规则，回到原配置端口并可立即重试
                        logf!("[Firewall] 端口 {port} 应用任务等锁超时，已回到可重试状态");
                        self.abandon_pending_start();
                        set_notice(
                            &mut self.notice,
                            Notice::template("notice.start_timeout", NoticeLevel::Error, &[]),
                        );
                        Task::none()
                    }
                    FirewallOutcome::PortChangeFailed { err, restore } => {
                        logf!("[Firewall] 端口 {port} 规则添加失败: {err}");
                        let notice = match restore {
                            Some(re) => {
                                logf!("[Firewall] 原端口 {old_port} 规则恢复失败: {re}");
                                Notice::template(
                                    "notice.firewall_restore_failed",
                                    NoticeLevel::Error,
                                    &[
                                        ("port", port.to_string()),
                                        ("old_port", old_port.to_string()),
                                        ("re", re),
                                    ],
                                )
                            }
                            None => Notice::template(
                                "notice.firewall_failed",
                                NoticeLevel::Error,
                                &[
                                    ("port", port.to_string()),
                                    ("old_port", old_port.to_string()),
                                    ("err", err),
                                ],
                            ),
                        };
                        // 失败后仍使用原端口：统一回写 ip_input/port_input/port_valid
                        self.sync_address_inputs(&ip, old_port);
                        self.firewall_gate.set_port(old_port);
                        // 回退到原已提交端口（显式保持 committed_port 与有效端口一致）
                        self.firewall_gate.commit_port(old_port);
                        // 合并保留 pending 期间未解决的本地 Error，不静默覆盖
                        set_notice(&mut self.notice, notice);
                        Task::none()
                    }
                    FirewallOutcome::Applied => {
                        self.finish_start(port, old_port, ip, None);
                        Task::none()
                    }
                    FirewallOutcome::AppliedWithError(err) => {
                        logf!("[Firewall] 端口 {port} 规则重试失败: {err}");
                        self.finish_start(port, old_port, ip, Some(err));
                        Task::none()
                    }
                }
            }
            Message::PendingStartTimeout { generation } => {
                let now = Instant::now();
                if decide_pending_timeout(
                    self.pending_start.as_ref(),
                    generation,
                    now,
                    PENDING_START_TIMEOUT,
                ) == PendingTimeoutDecision::Expire
                {
                    // 清 pending、推进代次并回落有效端口：仍卡在后台的旧任务
                    // 即使晚到返回也不得覆盖状态，且在释放锁后收敛规则。
                    self.abandon_pending_start();
                    set_notice(
                        &mut self.notice,
                        Notice::template("notice.start_timeout", NoticeLevel::Error, &[]),
                    );
                    logf!("[Firewall] 应用防火墙规则超时（代次 {generation}），已允许重试");
                }
                Task::none()
            }
            Message::ToggleRunning => {
                if self.last_toggle_instant.elapsed() < Duration::from_millis(200) {
                    return Task::none();
                }
                self.last_toggle_instant = Instant::now();

                if self.is_running {
                    self.reset_to_stopped(true);
                    self.clear_info_notice();
                    return Task::none();
                }
                // 防火墙任务在途时忽略重复点击，等待结果回传
                if self.pending_start.is_some() {
                    return Task::none();
                }
                let port: u16 = match self.port_input.parse() {
                    Ok(p) => p,
                    Err(_) => {
                        set_notice(
                            &mut self.notice,
                            Notice::template("notice.port_invalid", NoticeLevel::Error, &[]),
                        );
                        return Task::none();
                    }
                };
                if port == 0 {
                    set_notice(
                        &mut self.notice,
                        Notice::template("notice.port_zero", NoticeLevel::Error, &[]),
                    );
                    return Task::none();
                }
                // 44043 是常驻发现服务的绑定端口：监听它必定冲突，
                // 而且坏端口一旦落盘，之后每次启动都会失败。
                if port == protocol::DISCOVER_PORT {
                    set_notice(
                        &mut self.notice,
                        Notice::template(
                            "notice.port_reserved",
                            NoticeLevel::Error,
                            &[("port", port.to_string())],
                        ),
                    );
                    return Task::none();
                }
                // 监听地址必须是本机地址；空/非法值会让 bind 直接失败。
                // 与配置加载共用 normalize_listen_ip，接受合法 IP 字面量、
                // localhost（忽略大小写）与合法多段主机名。
                let raw_ip = self.ip_input.trim();
                if raw_ip.is_empty() {
                    set_notice(
                        &mut self.notice,
                        Notice::template("notice.ip_empty", NoticeLevel::Error, &[]),
                    );
                    return Task::none();
                }
                let Some(ip) = config::normalize_listen_ip(raw_ip) else {
                    set_notice(
                        &mut self.notice,
                        Notice::template(
                            "notice.ip_invalid",
                            NoticeLevel::Error,
                            &[("ip", raw_ip.to_string())],
                        ),
                    );
                    return Task::none();
                };

                // 端口变化必须先落实防火墙规则，再提交配置/启动监听。
                // netsh/COM 放到后台线程执行，避免普通权限/规则不匹配时
                // 冻结 UI 数秒；完成前进入 pending 中间态并用代次防过期覆盖。
                // pending 期间后台静默应用防火墙规则；view 仅从 pending_start
                // 派生 Start 禁用/灰显与地址只读框，不占用通用 notice 槽，
                // 有局部 Error 时才显示提示浮层。
                let old_port = self.config.listen_port;
                self.next_start_generation = self.next_start_generation.wrapping_add(1);
                let generation = self.next_start_generation;
                self.firewall_gate.begin_start(generation, port);
                self.pending_start = Some(PendingStart {
                    generation,
                    started_at: Instant::now(),
                });
                // 合法启动只定向清旧的输入校验提示；其它未解决 Error（配置
                // 保存失败、自启失败等）保留，pending 期间新产生的局部 Error
                // 继续合并保留到完成之后。
                clear_validation_notices(&mut self.notice);

                let ip_for_msg = ip;
                let gate = Arc::clone(&self.firewall_gate);
                let firewall_task = Task::perform(
                    spawn_offline("udp2cal-fw-start", move || {
                        run_firewall_attempt(port, old_port, generation, gate)
                    }),
                    move |outcome| Message::FirewallStartResult {
                        generation,
                        port,
                        old_port,
                        ip: ip_for_msg,
                        outcome: outcome.flatten(),
                    },
                );
                // 独立超时任务：防火墙 COM/netsh 卡住时清理 pending 并允许重试；
                // 迟到结果按代次丢弃。
                let timeout_task = Task::perform(
                    async move {
                        tokio::time::sleep(PENDING_START_TIMEOUT).await;
                    },
                    move |_| Message::PendingStartTimeout { generation },
                );
                Task::batch([firewall_task, timeout_task])
            }
            Message::StatusUpdate(info) => {
                // 实时线程（反向发送线程）的延迟日志只入队，由 UI 线程在此落盘；
                // 先于停止态早退执行，停止后在途的统计消息也能带走日志。
                logger::flush_deferred();
                // 停止后接收任务可能还有一条已在途的统计：不能把码率/电平
                // 写回“已停止”的界面。DeviceFailed 自检也只在运行态有意义。
                if !self.is_running {
                    return Task::none();
                }
                // 解码线程重建输出流失败会置 DeviceFailed；此时必须停表并提示，
                // 不能维持“运行中”假象（played/设备时钟已冻结，永远无声）。
                if self.session.audio_state() == session::AudioInitState::DeviceFailed {
                    return self
                        .update(Message::EngineError(i18n::t("engine.audio_stream_failed")));
                }
                // 「已连接」= 控制面绑定存在。规范 6.4 明确保活只看控制面，
                // 不得用"是否收到 RTP"判断存活；历史实现只在 bitrate>0 时置真、
                // 从不置假，导致 RTP 停止后码率归零而界面仍显示已连接。
                let bound = self.session.p2p().is_busy();
                if bound != self.connected {
                    self.connected = bound;
                    if bound {
                        // 音频真正流动起来后清掉历史错误与断开标记。
                        // 只清 Info：配置保存失败等 Error 提示必须保留，
                        // 否则用户重启后发现端口/开关静默回退且无线索。
                        self.clear_info_notice();
                        self.disconnected = false;
                    } else {
                        self.disconnected = true;
                    }
                }
                self.last_bitrate = info.bitrate_kbps;
                self.last_level_db = info.level_db;
                // 诊断：每 30s 落一次盘（音频计数器 + RTP/抖动缓冲计数器）
                if self.last_stats_log.elapsed() >= Duration::from_secs(30) {
                    self.last_stats_log = Instant::now();
                    diag::log_periodic_stats(&self.session);
                }
                Task::none()
            }
            Message::Disconnected => {
                if self.is_running && self.connected {
                    // 只更新顶部状态点（● 已断开），底部提示行不再重复同一信息
                    self.reset_connection_stats();
                    self.disconnected = true;
                }
                Task::none()
            }
            Message::EngineError(msg) => {
                // 先落盘实时线程的延迟日志（引擎失败后流可能立即退出，未必
                // 还有下一次 StatusUpdate）。
                logger::flush_deferred();
                // 引擎级失败：必须回到停止态，否则界面会一直"假运行"
                self.reset_to_stopped(false);
                // 与未解决 Error 合并展示，不静默覆盖（如配置保存失败）。
                set_notice(&mut self.notice, Notice::raw(msg, NoticeLevel::Error));
                Task::none()
            }
            Message::HideWindow => {
                ui::latest_window_task(|id| iced::window::set_mode(id, iced::window::Mode::Hidden))
            }
            Message::ShowWindow => ui::latest_window_task(|id| {
                // 解除最小化必须走 iced（winit）而不是裸 ShowWindow：后者绕过
                // winit 的可见性/最小化标志，可能再度造成状态失同步（"X 失效"）。
                // 顺序：先展开最小化，再确保可见，最后抢前台。
                Task::batch([
                    iced::window::minimize(id, false),
                    iced::window::set_mode(id, iced::window::Mode::Windowed),
                    iced::window::gain_focus(id),
                ])
            }),
            Message::Quit => {
                logger::flush_deferred();
                iced::exit()
            }
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let close_events = iced::event::listen_with(|event, _status, _id| match event {
            iced::Event::Window(iced::window::Event::CloseRequested) => Some(Message::HideWindow),
            _ => None,
        });

        let mut subs = vec![
            close_events,
            Subscription::run_with((), |_| tray::tray_event_stream()),
            // id 不能与托盘流相同：run_with 的去重身份只由 id 决定，
            // 两个 `()` 会被 iced 合并成一条流。
            Subscription::run_with("show-request", |_| tray::show_request_stream()),
        ];

        if self.is_running {
            let key = net::ReceiverKey {
                session: Arc::clone(&self.session),
                listen_ip: self.config.listen_ip.clone(),
                listen_port: self.config.listen_port,
            };
            subs.push(Subscription::run_with(key, net::receiver_stream));
        }

        Subscription::batch(subs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CreateMutexW 的错误被包装为 HRESULT_FROM_WIN32(5) = 0x80070005，
    /// 必须还原成 Win32 错误码 5 才能与 ERROR_ACCESS_DENIED 比较。
    #[test]
    fn hresult_converts_back_to_win32_code() {
        assert_eq!(hresult_to_win32(0x8007_0005u32 as i32), 5);
        assert_eq!(hresult_to_win32(0x8007_0002u32 as i32), 2);
        assert_eq!(hresult_to_win32(0x8000_4005u32 as i32), 0x8000_4005);
        assert_eq!(hresult_to_win32(5), 5);
    }

    /// 表测试：CreateMutexW 的成功/失败与 last error 组合判定。
    #[test]
    fn mutex_outcome_classification_table() {
        let cases: &[(Result<(), u32>, u32, MutexOutcome)] = &[
            (Ok(()), 0, MutexOutcome::Primary),
            (Ok(()), ERROR_ALREADY_EXISTS.0, MutexOutcome::AlreadyRunning),
            // 成功时只有 ERROR_ALREADY_EXISTS 才算已有实例
            (Ok(()), 5, MutexOutcome::Primary),
            // 管理员实例持有互斥体：普通权限进程拿到 ACCESS_DENIED
            (Err(ERROR_ACCESS_DENIED.0), 0, MutexOutcome::AccessDenied),
            (
                Err(ERROR_ACCESS_DENIED.0),
                ERROR_ALREADY_EXISTS.0,
                MutexOutcome::AccessDenied,
            ),
            // 其它失败不能误判为已有实例
            (Err(2), 0, MutexOutcome::Failed),
            (Err(2), ERROR_ALREADY_EXISTS.0, MutexOutcome::Failed),
        ];
        for (result, last_error, expected) in cases {
            assert_eq!(
                classify_mutex(*result, *last_error),
                *expected,
                "result={result:?} last_error={last_error}"
            );
        }
    }

    #[test]
    fn notice_template_renders_current_language_with_args() {
        let notice = Notice::template(
            "notice.port_reserved",
            NoticeLevel::Error,
            &[("port", "44044".to_string())],
        );
        let active = i18n::active_code();
        let template = i18n::text_for(&active, "notice.port_reserved")
            .expect("当前语言缺少 notice.port_reserved");
        assert_eq!(notice.render(), template.replace("{port}", "44044"));
        assert_eq!(notice.level(), NoticeLevel::Error);
    }

    #[test]
    fn raw_notice_keeps_text_and_level() {
        let notice = Notice::raw("boom", NoticeLevel::Info);
        assert_eq!(notice.render(), "boom");
        assert_eq!(notice.level(), NoticeLevel::Info);
    }

    /// 持续告警按来源拆分：启动成功只清“启动防火墙失败”，托盘降级必须保留；
    /// 本次仍有防火墙错误时启动防火墙告警也不清。
    #[test]
    fn persistent_notices_split_startup_firewall_from_tray() {
        let tray = Notice::raw("tray degraded", NoticeLevel::Error);
        let firewall = Notice::raw("startup firewall failed", NoticeLevel::Error);
        let mut persistent = PersistentNotices {
            tray: Some(tray.clone()),
            startup_firewall: Some(firewall.clone()),
        };
        assert_eq!(
            persistent.active(None).map(Notice::render),
            Some("startup firewall failed".to_string())
        );
        let transient = Notice::raw("local error", NoticeLevel::Error);
        assert_eq!(
            persistent.active(Some(&transient)).map(Notice::render),
            Some("local error".to_string())
        );

        // 本次启动仍有防火墙错误：旧启动告警不清，托盘告警也不清
        persistent.on_finish_start(true);
        assert_eq!(
            persistent.active(None).map(Notice::render),
            Some("startup firewall failed".to_string())
        );
        // 启动成功且无防火墙错误：清启动防火墙告警，保留托盘降级
        persistent.on_finish_start(false);
        assert_eq!(
            persistent.active(None).map(Notice::render),
            Some("tray degraded".to_string())
        );
        // 只剩托盘告警时再次成功启动也不得清除
        persistent.on_finish_start(false);
        assert_eq!(
            persistent.active(None).map(Notice::render),
            Some("tray degraded".to_string())
        );

        let mut only_firewall = PersistentNotices {
            tray: None,
            startup_firewall: Some(firewall),
        };
        only_firewall.on_finish_start(false);
        assert!(only_firewall.active(None).is_none());
    }

    /// 目标核对表：代次或端口任一不同即视为过期（旧任务跳过/结果丢弃）。
    #[test]
    fn firewall_target_matches_requires_generation_and_port() {
        let cases = [
            (0, 44044, 0, 44044, true),
            // 用户改用新端口启动 → 旧代次任务过期
            (1, 44044, 0, 44044, false),
            (1, 44045, 1, 44044, false),
            (0, 44044, 0, 44045, false),
            (1, 44045, 1, 44045, true),
            (2, 44046, 1, 44046, false),
        ];
        for (current_gen, current_port, expected_gen, expected_port, expected) in cases {
            assert_eq!(
                target_matches(current_gen, current_port, expected_gen, expected_port),
                expected,
                "current=({current_gen},{current_port}) expected=({expected_gen},{expected_port})"
            );
        }

        let gate = FirewallGate::new(44044);
        assert!(gate.is_current(0, 44044));
        gate.begin_start(1, 44045);
        assert!(!gate.is_current(0, 44044), "旧启动任务必须被判定过期");
        assert!(gate.is_current(1, 44045));
        gate.invalidate(2, 44044);
        assert!(!gate.is_current(1, 44045), "超时推进代次后旧任务必须过期");
        assert!(gate.is_current(2, 44044));
    }

    /// pending 超时判定边界：时间由参数注入，不受真实时钟影响。
    #[test]
    fn pending_timeout_decision_boundaries() {
        let timeout = Duration::from_secs(12);
        let t0 = Instant::now();
        let pending = PendingStart {
            generation: 3,
            started_at: t0,
        };
        assert_eq!(
            decide_pending_timeout(None, 3, t0 + timeout, timeout),
            PendingTimeoutDecision::Ignore
        );
        assert_eq!(
            decide_pending_timeout(Some(&pending), 2, t0 + timeout, timeout),
            PendingTimeoutDecision::Ignore,
            "代次不匹配的计时回调不得清理新 pending"
        );
        assert_eq!(
            decide_pending_timeout(
                Some(&pending),
                3,
                t0 + timeout - Duration::from_millis(1),
                timeout
            ),
            PendingTimeoutDecision::Ignore
        );
        assert_eq!(
            decide_pending_timeout(Some(&pending), 3, t0 + timeout, timeout),
            PendingTimeoutDecision::Expire,
            "恰好到超时时刻应清理"
        );
        assert_eq!(
            decide_pending_timeout(
                Some(&pending),
                3,
                t0 + timeout + Duration::from_secs(5),
                timeout
            ),
            PendingTimeoutDecision::Expire
        );
    }

    /// 超时清理 pending 后，携带旧代次的迟到结果不得通过校验。
    #[test]
    fn late_start_result_is_discarded_after_timeout() {
        let timeout = Duration::from_secs(12);
        let t0 = Instant::now();
        let pending = PendingStart {
            generation: 7,
            started_at: t0,
        };
        assert_eq!(
            decide_pending_timeout(Some(&pending), 7, t0 + timeout, timeout),
            PendingTimeoutDecision::Expire
        );
        // 超时处理会清 pending 并推进代次；旧结果 7 与新启动 8 均不可误判
        let pending_after_timeout: Option<PendingStart> = None;
        assert!(!start_result_is_current(
            pending_after_timeout.as_ref().map(|p| p.generation),
            7
        ));
        assert!(!start_result_is_current(Some(8), 7));
        assert!(start_result_is_current(Some(8), 8));
    }

    /// 启动成功只清 Info 级提示：pending 期间自启保存失败等 Error 必须保留。
    #[test]
    fn clear_info_slot_preserves_error_notice() {
        let mut info = Some(Notice::raw("applying", NoticeLevel::Info));
        clear_info_slot(&mut info);
        assert!(info.is_none());

        let mut error = Some(Notice::raw("autostart failed", NoticeLevel::Error));
        clear_info_slot(&mut error);
        assert_eq!(
            error.as_ref().map(Notice::render),
            Some("autostart failed".to_string())
        );

        let mut none: Option<Notice> = None;
        clear_info_slot(&mut none);
        assert!(none.is_none());
    }

    /// 启动完成/失败统一回写 ip_input/port_input/port_valid：
    /// 合法被应用端口必须显示为合法（不会保留中途非法输入的旧红框）。
    #[test]
    fn address_inputs_recomputed_on_completion() {
        // Applied：回写应用端口且重新判定合法
        let (ip, port, valid) = synced_address_inputs("192.168.1.20", 44044);
        assert_eq!(ip, "192.168.1.20");
        assert_eq!(port, "44044");
        assert!(valid);

        // PortChangeFailed：回写原端口 old_port 与尝试地址，校验态同步重算
        let (ip, port, valid) = synced_address_inputs("192.168.1.20", 44045);
        assert_eq!(ip, "192.168.1.20");
        assert_eq!(port, "44045");
        assert!(valid);

        // 越界/非法端口快照必须标红（防御性覆盖异常旧配置）
        let (_, port, valid) = synced_address_inputs("0.0.0.0", 70_000);
        assert_eq!(port, "70000");
        assert!(!valid);

        // 输入阶段的校验口径保持不变：空串允许继续编辑
        assert!(port_input_is_valid(""));
        assert!(port_input_is_valid("44044"));
        assert!(!port_input_is_valid("abc"));
        assert!(!port_input_is_valid("65536"));

        // pending 期间输入锁定、空闲时可编辑
        assert!(address_input_locked(true));
        assert!(!address_input_locked(false));
    }

    /// 等锁带截止时间：锁被占用时到点返回 None（不无限阻塞线程）；
    /// 锁空闲时立即获取，即使截止时间已过也不应无故失败。
    #[test]
    fn lock_until_times_out_when_held_and_succeeds_when_free() {
        let mutex = std::sync::Mutex::new(0u32);
        let held = mutex.lock().unwrap();
        let started = Instant::now();
        let timed_out = lock_until(
            &mutex,
            Instant::now() + Duration::from_millis(20),
            Duration::from_millis(5),
        );
        assert!(timed_out.is_none(), "锁被占用时应按截止时间返回 None");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held);

        let guard = lock_until(
            &mutex,
            Instant::now() + Duration::from_secs(1),
            Duration::from_millis(5),
        );
        assert!(guard.is_some(), "锁释放后应能获取");
        drop(guard);
        // 已过期的截止时间只限制“等待”，锁空闲时仍应直接成功
        let guard = lock_until(&mutex, Instant::now(), Duration::from_millis(5));
        assert!(guard.is_some());
    }

    /// 持锁后过期判定表：仅代次与目标端口都一致才算当前；否则收敛到
    /// 已提交端口（不再用 gate 的 pending 端口），已提交端口无效
    /// （0/越界）明确标记为不可用。
    #[test]
    fn stale_correction_table() {
        let cases = [
            // 任务当前（代次与端口都匹配）：即使 committed 不同也不收敛
            (1, 44045, 44044, 1, 44045, StaleCorrection::Current),
            // 超时推进代次并把 gate 端口回落到已提交端口
            (2, 44044, 44044, 1, 44045, StaleCorrection::ApplyPort(44044)),
            // 新启动已改用新端口：gate pending=B，已提交仍为 O → 收敛到 O
            (2, 44046, 44044, 1, 44045, StaleCorrection::ApplyPort(44044)),
            // 端口相同但代次过期也必须收敛（保证旧任务结果可丢弃后状态一致）
            (2, 44045, 44045, 1, 44045, StaleCorrection::ApplyPort(44045)),
            // gate 仍是 pending=B，已提交 O：过期任务收敛到 O 而非 B
            (1, 44045, 44044, 1, 44044, StaleCorrection::ApplyPort(44044)),
            // 已提交端口无效（0/越界）→ 明确不可用
            (2, 0, 0, 1, 44045, StaleCorrection::Unavailable(0)),
            (
                2,
                70_000,
                70_000,
                1,
                44045,
                StaleCorrection::Unavailable(70_000),
            ),
        ];
        for (cur_gen, cur_port, committed, exp_gen, exp_port, expected) in cases {
            assert_eq!(
                stale_correction(cur_gen, cur_port, committed, exp_gen, exp_port),
                expected,
                "gate=({cur_gen},{cur_port}) committed={committed} expected=({exp_gen},{exp_port})"
            );
        }
    }

    #[test]
    fn shutdown_worker_wait_reports_completion_timeout_and_spawn_failure() {
        let completed = run_shutdown_worker(
            || {},
            Duration::from_secs(1),
            |task| std::thread::Builder::new().spawn(task).map(drop),
        );
        assert_eq!(completed, ShutdownWorkerWait::Completed);

        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let started = Instant::now();
        let timed_out = run_shutdown_worker(
            move || {
                let _ = release_rx.recv();
            },
            SHUTDOWN_FIREWALL_WAIT,
            |task| std::thread::Builder::new().spawn(task).map(drop),
        );
        assert_eq!(timed_out, ShutdownWorkerWait::TimedOut);
        assert!(started.elapsed() >= SHUTDOWN_FIREWALL_WAIT);
        assert!(started.elapsed() < SHUTDOWN_FIREWALL_WAIT + Duration::from_secs(2));
        drop(release_tx); // release the detached test worker

        let spawn_failed = run_shutdown_worker(
            || {},
            SHUTDOWN_FIREWALL_WAIT,
            |_| Err(std::io::Error::other("injected spawn failure")),
        );
        assert_eq!(spawn_failed, ShutdownWorkerWait::SpawnFailed);
        assert_eq!(SHUTDOWN_FIREWALL_WAIT, Duration::from_millis(2_500));
    }

    #[test]
    fn shutdown_worker_panic_is_reported_without_waiting_forever() {
        let outcome = run_shutdown_worker(
            || panic!("injected worker panic"),
            Duration::from_secs(1),
            |task| std::thread::Builder::new().spawn(task).map(drop),
        );
        assert_eq!(outcome, ShutdownWorkerWait::WorkerFailed);
    }

    /// FirewallGate 提交语义：new 初始化 committed 为启动有效端口；begin_start
    /// 只改 pending 端口不改 committed；commit_port 更新已提交端口；
    /// invalidate 推进代次/回退有效端口但不改已提交端口。
    #[test]
    fn shutdown_invalidates_pending_port_and_keeps_committed_target() {
        let gate = FirewallGate::new(44044);
        gate.begin_start(1, 44045);

        assert_eq!(gate.invalidate_for_shutdown(), Some(44044));

        assert_eq!(gate.snapshot(), (2, 44044));
        assert_eq!(gate.committed_port(), 44044);
        assert!(!gate.is_current(1, 44045));
    }

    #[test]
    fn firewall_gate_committed_port_only_updated_at_commit_points() {
        let gate = FirewallGate::new(44044);
        assert_eq!(gate.committed_port(), 44044);
        assert_eq!(gate.snapshot(), (0, 44044));

        gate.begin_start(1, 44045);
        assert_eq!(
            gate.snapshot(),
            (1, 44045),
            "begin_start 改 pending 目标端口"
        );
        assert_eq!(gate.committed_port(), 44044, "begin_start 不更新已提交端口");

        gate.commit_port(44045);
        assert_eq!(gate.committed_port(), 44045);

        gate.invalidate(2, 44044);
        assert_eq!(
            gate.snapshot(),
            (2, 44044),
            "invalidate 回退有效端口并推进代次"
        );
        assert_eq!(
            gate.committed_port(),
            44045,
            "invalidate（放弃 pending）不改已提交端口"
        );
    }

    fn error_template(key: &'static str, err: &str) -> Notice {
        Notice::template(key, NoticeLevel::Error, &[("err", err.to_string())])
    }

    /// pending 期间未解决的 Error 不被后续防火墙错误覆盖；同类模板去重只留最新。
    #[test]
    fn set_notice_preserves_and_merges_unresolved_errors() {
        // 局部自启失败（Raw Error）+ 防火墙错误 → 合并保留两者
        let mut slot = Some(Notice::raw("autostart failed", NoticeLevel::Error));
        set_notice(&mut slot, error_template("error.firewall_cmd", "denied"));
        let rendered = slot.as_ref().expect("应保留合并后的提示").render();
        assert!(rendered.contains("autostart failed"), "{rendered}");
        assert!(rendered.contains("denied"), "{rendered}");
        assert_eq!(slot.as_ref().map(Notice::level), Some(NoticeLevel::Error));

        // 同一模板 key 再次失败：只保留最新，不重复累积
        set_notice(
            &mut slot,
            error_template("error.firewall_cmd", "denied again"),
        );
        let text = slot.as_ref().map(Notice::render).unwrap_or_default();
        assert_eq!(text.matches("denied").count(), 1, "{text}");
        assert!(text.contains("denied again"), "{text}");
        assert!(text.contains("autostart failed"), "{text}");

        // Info 可被 Error 替换（不保留瞬时 Info）
        let mut slot = Some(Notice::raw("applying", NoticeLevel::Info));
        set_notice(&mut slot, error_template("error.firewall_cmd", "denied"));
        let denied = "denied".to_string();
        assert_eq!(
            slot.as_ref().map(Notice::render),
            Some(i18n::tf("error.firewall_cmd", &[("err", &denied)]))
        );

        // Error 不得被后续 Info 冲掉
        set_notice(&mut slot, Notice::raw("applying", NoticeLevel::Info));
        assert_eq!(slot.as_ref().map(Notice::level), Some(NoticeLevel::Error));
        assert!(slot.as_ref().is_some_and(|n| n.render().contains("denied")));
    }

    /// persist 成功后只按模板 key 清除 config_save_failed，其它 Error 保留。
    #[test]
    fn clear_config_save_failed_keeps_other_errors() {
        let mut slot = Some(error_template("notice.config_save_failed", "reg denied"));
        clear_notice_template_key(&mut slot, "notice.config_save_failed");
        assert!(slot.is_none(), "只有保存失败时应清空");

        let mut slot = Some(Notice::combined(vec![
            Notice::raw("autostart failed", NoticeLevel::Error),
            error_template("notice.config_save_failed", "reg denied"),
        ]));
        clear_notice_template_key(&mut slot, "notice.config_save_failed");
        assert_eq!(
            slot.as_ref().map(Notice::render),
            Some("autostart failed".to_string()),
            "只清指定 key，其它 Error 必须保留"
        );

        // 清理不匹配的 key 不得误伤其它模板
        let mut slot = Some(error_template("error.firewall_cmd", "denied"));
        clear_notice_template_key(&mut slot, "notice.config_save_failed");
        assert!(slot.is_some());
    }

    /// 防火墙 + 配置保存失败改为两条独立模板 Error 合并：清除
    /// config_save_failed 后防火墙错误仍保留（不再用不可清除的组合模板）。
    #[test]
    fn firewall_and_config_save_errors_merge_and_keep_firewall_after_save_clears() {
        let firewall = Notice::template(
            "notice.firewall_failed",
            NoticeLevel::Error,
            &[
                ("port", "44045".to_string()),
                ("old_port", "44044".to_string()),
                ("err", "denied".to_string()),
            ],
        );
        let save = error_template("notice.config_save_failed", "reg denied");

        let mut slot = Some(firewall.clone());
        set_notice(&mut slot, save);
        let rendered = slot.as_ref().expect("合并后应有提示").render();
        let port_text = "44045".to_string();
        let old_port_text = "44044".to_string();
        let err_text = "denied".to_string();
        let expected_firewall = i18n::tf(
            "notice.firewall_failed",
            &[
                ("port", &port_text),
                ("old_port", &old_port_text),
                ("err", &err_text),
            ],
        );
        let save_err_text = "reg denied".to_string();
        let expected_save = i18n::tf("notice.config_save_failed", &[("err", &save_err_text)]);
        assert!(rendered.contains(&expected_firewall), "{rendered}");
        assert!(rendered.contains(&expected_save), "{rendered}");
        assert_eq!(slot.as_ref().map(Notice::level), Some(NoticeLevel::Error));

        // 后续 persist_config 成功定向清 config_save_failed：仅剩防火墙错误
        clear_notice_template_key(&mut slot, "notice.config_save_failed");
        let remaining = slot.as_ref().expect("防火墙错误必须保留").render();
        assert!(remaining.contains(&expected_firewall), "{remaining}");
        assert!(!remaining.contains(&expected_save), "{remaining}");
        assert_eq!(
            slot.as_ref().and_then(Notice::template_key),
            Some("notice.firewall_failed")
        );
    }

    /// 校验失败的 Error 走合并语义：已存在的 config_save_failed 不被覆盖，
    /// 两者合并保留；合法启动只定向清校验 key，非校验 Error 原样保留。
    #[test]
    fn validation_errors_merge_and_valid_start_clears_only_validation_keys() {
        // a) 已存在 config_save_failed 时校验失败：两条都保留
        let mut slot = Some(error_template("notice.config_save_failed", "reg denied"));
        set_notice(
            &mut slot,
            Notice::template("notice.port_invalid", NoticeLevel::Error, &[]),
        );
        let merged = slot.as_ref().expect("应合并保留校验错误").render();
        let save_err_text = "reg denied".to_string();
        let expected_save = i18n::tf("notice.config_save_failed", &[("err", &save_err_text)]);
        let expected_validation = i18n::t("notice.port_invalid");
        assert!(merged.contains(&expected_save), "{merged}");
        assert!(merged.contains(&expected_validation), "{merged}");

        // b) clear_validation_notices 清除全部校验类 key，保留非校验 Error
        let mut slot = Some(Notice::combined(vec![
            error_template("notice.config_save_failed", "reg denied"),
            Notice::raw("autostart failed", NoticeLevel::Error),
            Notice::template("notice.ip_empty", NoticeLevel::Error, &[]),
            Notice::template("notice.ip_invalid", NoticeLevel::Error, &[]),
            Notice::template("notice.port_invalid", NoticeLevel::Error, &[]),
            Notice::template("notice.port_zero", NoticeLevel::Error, &[]),
            Notice::template("notice.port_reserved", NoticeLevel::Error, &[]),
        ]));
        clear_validation_notices(&mut slot);
        let remaining = slot.as_ref().expect("非校验 Error 必须保留");
        let rendered = remaining.render();
        let mut parts = Vec::new();
        remaining.flatten_into(&mut parts);
        let keys: Vec<Option<&'static str>> = parts.iter().map(Notice::template_key).collect();
        assert_eq!(
            keys,
            vec![Some("notice.config_save_failed"), None],
            "只剩非校验条目（配置保存失败模板 + Raw 自启失败）"
        );
        assert!(
            !rendered.contains(&i18n::t("notice.port_invalid")),
            "{rendered}"
        );
        assert!(
            !rendered.contains(&i18n::t("notice.ip_empty")),
            "{rendered}"
        );
        assert_eq!(remaining.level(), NoticeLevel::Error);

        // 只有校验 Error 时清空
        let mut only_validation = Some(Notice::template(
            "notice.port_invalid",
            NoticeLevel::Error,
            &[],
        ));
        clear_validation_notices(&mut only_validation);
        assert!(only_validation.is_none());
    }
}
