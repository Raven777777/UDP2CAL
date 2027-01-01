//! 落盘日志
//!
//! 发布版是 GUI 子系统（`#![windows_subsystem = "windows"]`），进程没有控制台，
//! 所有 `eprintln!` 输出都会被系统丢弃——用户报"没声音/连不上"时没有任何现场证据。
//!
//! 本模块提供最小可用的文件日志：
//! - 路径：`%LOCALAPPDATA%\UDP2CAL\udp2cal.log`；`LOCALAPPDATA` 缺失时回退到
//!   `%TEMP%\UDP2CAL\udp2cal.log`（`std::env::temp_dir()`）
//! - 单文件上限 2 MiB；超限后轮转为 `udp2cal.1.log`（只保留一轮）。轮转失败时
//!   退回原地截断；连原地截断也失败时计数保留并节流告警，此时 2 MiB 上限不再成立
//! - rename 成功后旧句柄立即丢弃（`file = None`）：重开新主文件失败时丢弃本行、
//!   绝不经失效句柄写备份，后续每次写入先尝试恢复，失败继续丢行，成功再正常写
//! - 同一目录下用 `udp2cal.lock` 做进程级独占（`share_mode(0)`）：其他进程/会话已
//!   持锁时不初始化文件日志（静默降级为仅 stderr），绝不 rename/截断共享日志
//! - 同时写 stderr：命令行启动（开发期）仍能直接看到
//! - 全局单例 + 互斥锁。**线程约定**：非实时线程用 `logf!`（同步写文件）；
//!   实时/发送/解码线程必须用 `defer_logf!` 只入延迟队列（不阻塞、不触碰文件），
//!   由 UI 线程在 `Message::StatusUpdate` 中调用 [`flush_deferred`] 落盘
//! - [`path`] 返回本进程已初始化日志文件的真实路径（用于启动日志展示与错误兜底），
//!   未初始化或 Release 下返回 `None`
//!
//! 用法：`crate::logf!("[Audio] 初始化失败: {e}");`
//! 实时线程：`crate::defer_logf!("[Reverse] 编码失败: {e:?}");`
//!
//! ## 只在 debug 构建落盘
//!
//! Release 构建**完全不写盘**（不建目录、不 `metadata`、不 open/rename），
//! 由 [`ENABLED`] 决定：`cfg!(debug_assertions)` 为假时 [`init`] / [`write_line`] /
//! [`defer_line`] / [`flush_deferred`] / [`install_panic_hook`] 一律首行早退，且
//! `logf!` / `defer_logf!` 宏本身编译期短路（`cfg!` 是字面 `false`，LLVM 直接删掉
//! 整个分支，格式化开销也一起消失）。
//! 目的：发布版不给用户机器制造任何日志写入/Disk I/O，也不用担心日志文件被
//! 杀软或同步盘扫描。需要现场排障证据时用 `cargo build`（debug）出的二进制。

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Duration;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// 落盘日志总开关：**仅 debug 构建**开启。
///
/// Release 下为 `false`，`init()` 不碰磁盘（连目录都不创建），`logf!` 宏在编译期
/// 就被优化成空语句——保证发布版的日志相关 Disk I/O 恒为 0。
pub const ENABLED: bool = cfg!(debug_assertions);

/// 单文件上限，超过后轮转一次
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 轮转目标（只保留一轮）
const ROTATED_NAME: &str = "udp2cal.1.log";
/// 同一日志目录的进程级独占锁文件（不受轮转影响）
const LOCK_NAME: &str = "udp2cal.lock";
/// 实时线程延迟日志队列容量（条目数）；满时丢最旧条目并计数
const DEFERRED_CAPACITY: usize = 64;
/// panic hook 抢日志锁的最大重试次数（每次间隔见 [`PANIC_RETRY_SLEEP`]）
const PANIC_RETRY_COUNT: u32 = 10;
/// panic hook 抢日志锁的重试间隔（10 次共约 50 ms）
const PANIC_RETRY_SLEEP: Duration = Duration::from_millis(5);

/// 带状态的轮转失败告警：只在状态变化（或成功轮转/恢复）时打印一次，
/// 避免后续每一行都重复刷同一条告警。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RotateFailureState {
    None,
    /// 轮转失败，但原地截断成功
    RenameFailedTruncated,
    /// 轮转失败且原地截断也失败（日志仍会增长，计数保留待重试）
    RenameFailedTruncateFailed,
    /// rename 成功但新主文件打开失败（暂停写入，绝不写备份句柄）
    ReopenFailed,
}

/// 一次轮转尝试的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RotateOutcome {
    /// rename 成功且已重新打开新主文件
    Renamed,
    /// rename 失败，主文件与旧句柄保持原样
    RenameFailed,
    /// rename 成功把旧日志移到备份，但新主文件 append 打开失败；
    /// 此时旧句柄已丢弃（`self.file` 为 `None`），绝不可写备份
    ReopenFailed,
}

struct LogFile {
    /// 主日志追加句柄。`None` 表示上次 rename 成功但新主文件打开失败，
    /// 句柄已失效：后续写入必须先经 [`LogFile::recover_after_rename`] 恢复，
    /// 恢复失败即丢弃本行，绝不经失效句柄（会写到备份文件）写入
    file: Option<File>,
    dir: PathBuf,
    path: PathBuf,
    /// 已写入字节数（含启动横幅），用于在**运行期**触发轮转
    bytes: u64,
    /// 轮转失败告警去抖状态
    rotate_failure: RotateFailureState,
}

/// 以追加方式打开（不存在则创建）主日志文件。
fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

impl LogFile {
    /// 追加一行；超限时先轮转。
    ///
    /// 轮转失败只影响日志本身，绝不 panic、绝不影响主流程：
    /// - rename 失败：退回原地截断（见 [`Self::truncate_in_place_with`]），保证
    ///   2 MiB 上限仍成立；截断也失败时保留 `bytes` 让后续写入继续重试；
    /// - rename 成功但重开主文件失败：旧句柄立即丢弃（`file = None`），后续每次
    ///   写入都先尝试恢复，恢复失败即丢弃本行，绝不写备份文件。
    fn append(&mut self, line: &str) {
        self.append_with_reopen(line, &mut |path| open_append(path));
    }

    /// [`Self::append`] 的可注入版本：`open_main` 用于（重新）打开主文件。
    /// 生产传 [`open_append`]；测试借此确定性模拟“rename 成功但重开主文件失败”。
    fn append_with_reopen(
        &mut self,
        line: &str,
        open_main: &mut dyn FnMut(&Path) -> std::io::Result<File>,
    ) {
        // 句柄失效（上次 rename 成功但重开失败）：先无条件尝试恢复，失败即丢弃
        // 本行，绝不经失效句柄写入；恢复成功 bytes 已归零。
        if self.file.is_none() && !self.recover_after_rename(open_main) {
            return;
        }
        let len = line.len() as u64;
        if self.bytes + len > MAX_BYTES {
            match self.rotate_with(open_main) {
                RotateOutcome::Renamed => {
                    self.rotate_failure = RotateFailureState::None;
                }
                RotateOutcome::RenameFailed => {
                    // 轮转失败（备份文件被杀软/其他进程占住）时不能假装成功：
                    // 把 `bytes` 清零会让计数与文件真实大小脱钩，之后的写入再也不
                    // 触发轮转，文件便无上限地长下去——与模块承诺的 2 MiB 上限相悖。
                    // 退一步：原地截断（内容本来也转不出去，保留一半旧日志没有意义）。
                    // 连截断都失败才保留计数，让下一次写入再试一次。
                    // 不能用 eprintln!：GUI 子系统/控制台句柄无效时写 stderr 会失败，
                    // std 的 print 宏对写入失败会 panic（panic hook 内会再次 panic abort）。
                    let truncated = self.truncate_in_place_with(open_main);
                    let state = if truncated {
                        RotateFailureState::RenameFailedTruncated
                    } else {
                        RotateFailureState::RenameFailedTruncateFailed
                    };
                    if self.rotate_failure != state {
                        self.rotate_failure = state;
                        let msg = if truncated {
                            format!("[{}] [Logger] 轮转失败，已原地截断日志\n", timestamp())
                        } else {
                            format!(
                                "[{}] [Logger] 轮转失败且原地截断也失败，日志仍会增长\n",
                                timestamp()
                            )
                        };
                        write_stderr(&msg);
                    }
                }
                RotateOutcome::ReopenFailed => {
                    // rename 已把旧日志移到备份，旧句柄已在 rotate_with 内丢弃
                    // （`self.file` 为 `None`）。先尝试重新打开新主文件；仍失败
                    // 则丢弃本行，下一次 append 会从恢复路径重新开始。
                    if !self.recover_after_rename(open_main) {
                        return;
                    }
                }
            }
        }
        if let Some(f) = self.file.as_mut()
            && f.write_all(line.as_bytes()).is_ok()
        {
            self.bytes += len;
        }
    }

    /// 轮转失败时的兜底：清空主文件并重新打开追加句柄。
    ///
    /// 仅当 `self.file` 为 `Some`（rename 失败、主文件句柄仍有效）时调用。
    /// 不能直接对旧句柄 `set_len(0)`：Windows 下以 `FILE_APPEND_DATA` 打开的
    /// 句柄不允许 `SetEndOfFile`（会 ERROR_ACCESS_DENIED），必须借一个新句柄
    /// 把文件截成 0。旧内容本来就轮转不出去，保留一半旧日志没有意义——目标
    /// 是让 2 MiB 上限继续成立。
    ///
    /// 返回是否已截断主文件（表示截断成功）。截断成功后主文件已为空：
    /// - 重新打开追加句柄成功：换上新句柄（`bytes = 0`）；
    /// - 重新打开失败：保留原 `Some` 句柄（它仍指向已被截断的主文件，可继续
    ///   追加），`bytes` 已置 0，仍返回 `true`——避免把“截断成功但换句柄失败”
    ///   误报为“截断失败”并让告警文案失真。
    fn truncate_in_place_with(
        &mut self,
        open_main: &mut dyn FnMut(&Path) -> std::io::Result<File>,
    ) -> bool {
        if self.file.is_none() {
            return false;
        }
        // 这个句柄只为截断；drop 之后才能把追加句柄换回去
        let truncated = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)
            .is_ok();
        if !truncated {
            // 打开失败：原 `Some` 句柄仍有效，`bytes` 保持不变
            return false;
        }
        // 主文件已截成 0：即使后续 reopen 失败，旧句柄仍指向该空主文件可继续追加
        self.bytes = 0;
        // 成功换新句柄则 bytes=0；失败则保留原 `Some` 句柄与已清零的 bytes
        let _ = self.reopen_append_with(open_main);
        true
    }

    /// 覆盖上一轮备份后重建文件（不重置 `rotate_failure`，由调用方处理）。
    ///
    /// rename 失败：`file` 不变（仍为 `Some`，主文件句柄有效）→ `RenameFailed`。
    /// rename 成功：**立即 `self.file = None`**（丢弃旧句柄，不再持有备份句柄），
    /// 再重开主文件：成功 → `Renamed`（`file = Some`、`bytes = 0`）；
    /// 失败 → `ReopenFailed`（`file = None`、`bytes` 保留原值）。
    fn rotate_with(
        &mut self,
        open_main: &mut dyn FnMut(&Path) -> std::io::Result<File>,
    ) -> RotateOutcome {
        // Rust 打开文件时带 FILE_SHARE_DELETE，运行中重命名是允许的
        if std::fs::rename(&self.path, self.dir.join(ROTATED_NAME)).is_err() {
            return RotateOutcome::RenameFailed;
        }
        // rename 成功：旧句柄已指向备份文件，立即丢弃，绝不保留可写备份的句柄
        self.file = None;
        if self.reopen_append_with(open_main) {
            RotateOutcome::Renamed
        } else {
            RotateOutcome::ReopenFailed
        }
    }

    /// rename 成功后恢复新主文件句柄：成功则换上句柄（`file = Some`）、计数归零
    /// 并复位告警状态；失败则保持 `file = None`、保留 `bytes`，只节流告警一次。
    /// 返回是否已恢复。
    fn recover_after_rename(
        &mut self,
        open_main: &mut dyn FnMut(&Path) -> std::io::Result<File>,
    ) -> bool {
        if self.reopen_append_with(open_main) {
            self.rotate_failure = RotateFailureState::None;
            true
        } else {
            // 失败时 reopen_append_with 不修改 file/bytes：保持 file=None
            if self.rotate_failure != RotateFailureState::ReopenFailed {
                self.rotate_failure = RotateFailureState::ReopenFailed;
                let msg = format!(
                    "[{}] [Logger] 轮转后重新打开主日志失败，暂缓写入\n",
                    timestamp()
                );
                write_stderr(&msg);
            }
            false
        }
    }

    /// flush 旧句柄（若存在）、重新打开 append 句柄并重置字节计数。
    /// 成功 → `file = Some(f)`、`bytes = 0`、返回 true；失败 → 不改 file/bytes、返回 false。
    fn reopen_append_with(
        &mut self,
        open_main: &mut dyn FnMut(&Path) -> std::io::Result<File>,
    ) -> bool {
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
        match open_main(&self.path) {
            Ok(f) => {
                self.file = Some(f);
                self.bytes = 0;
                true
            }
            Err(_) => false,
        }
    }
}

static LOG: OnceLock<Mutex<LogFile>> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// 进程存活期内一直持有的日志目录独占锁句柄（Drop 即释放，故意不主动释放）
static INSTANCE_LOCK: OnceLock<File> = OnceLock::new();

/// 实时线程的延迟日志队列（仅 [`ENABLED`] 时使用）。
///
/// 队列固定容量 [`DEFERRED_CAPACITY`]，入队用 `try_lock`：抢不到锁或队列满
/// 绝不阻塞调用线程（丢弃并计数）。入队时已拼好时间戳，flush 顺序即产生顺序。
static DEFERRED: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// 延迟队列累计丢弃条数（队列满丢最旧、抢锁失败丢新条目都计数）
static DEFERRED_DROPPED: AtomicU64 = AtomicU64::new(0);

/// 获取 `<dir>\udp2cal.lock` 的进程级独占句柄。
///
/// `share_mode(0)` 在 Windows 上拒绝其他任何句柄（包括同进程第二次打开），
/// 因此另一进程/会话已持锁时确定性返回 `None`。成功返回的句柄须长期保留。
fn acquire_instance_lock(dir: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join(LOCK_NAME))
        .ok()
}

/// 初始化日志文件。失败时静默降级为"仅 stderr"，不影响主流程。
///
/// Release 构建（[`ENABLED`] == false）直接返回：不创建目录、不读 `metadata`、
/// 不轮转、不打开文件，`LOG`/`LOG_PATH` 保持空，[`path`] 因此返回 `None`。
///
/// 幂等：已成功初始化过则直接返回，避免重复写启动横幅与漂移字节计数。
pub fn init() {
    if !ENABLED {
        return;
    }
    // 幂等守卫：重复调用不重复写 banner/不漂移计数
    if LOG.get().is_some() {
        return;
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("UDP2CAL");
    if std::fs::create_dir_all(&base).is_err() {
        return;
    }
    // 跨进程/跨会话独占：在任何 metadata/rename/open 之前拿锁。拿不到说明
    // 已有实例（例如高权限或不同会话的进程绕过了命名互斥体）正在使用共享
    // 日志目录，此时静默降级为仅 stderr，绝不 rename/截断/追加共享日志。
    match acquire_instance_lock(&base) {
        Some(lock) => {
            if INSTANCE_LOCK.set(lock).is_err() {
                return;
            }
        }
        None => return,
    }
    let path = base.join("udp2cal.log");

    // 启动时文件已超限：直接轮转，避免把上一轮日志和新会话混在一个文件里
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > MAX_BYTES
    {
        let _ = std::fs::rename(&path, base.join(ROTATED_NAME));
    }

    if let Ok(mut file) = open_append(&path) {
        let banner = format!(
            "===== UDP2CAL {} 启动 (pid {}) =====\n",
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        );
        let _ = file.write_all(banner.as_bytes());
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if LOG
            .set(Mutex::new(LogFile {
                file: Some(file),
                dir: base,
                path: path.clone(),
                bytes,
                rotate_failure: RotateFailureState::None,
            }))
            .is_ok()
        {
            let _ = LOG_PATH.set(path);
        }
    }
}

/// 日志文件路径（本进程已初始化的主日志路径；未初始化/Release 返回 None）
pub fn path() -> Option<&'static PathBuf> {
    LOG_PATH.get()
}

/// 发布版/双击启动时进程没有控制台，stderr 句柄可能无效或写入失败。
/// `eprint!`/`eprintln!` 在写入失败时会 panic（panic hook 内还会再次 panic
/// 导致 abort），因此所有旁路输出都必须走这里，忽略写入错误。
fn write_stderr(line: &str) {
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// 把一行完整日志（已带时间戳与换行）写入文件并旁路 stderr。
fn emit_line(line: &str) {
    if let Some(lock) = LOG.get() {
        // 锁中毒也要继续写：日志丢了比锁丢了更糟
        let mut log = match lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        log.append(line);
    }
    // 先落文件再旁路 stderr：开发期从命令行启动仍能直接看到，GUI 下写失败被忽略
    write_stderr(line);
}

/// 写入一行日志。**非实时线程**使用；实时/发送/解码线程请用 [`defer_line`]。
///
/// Release 构建下为空操作（连时间戳与字符串格式化都跳过）；正常情况下
/// `logf!` 宏已在编译期把调用点整段删掉，这里的早退只是兜底。
pub fn write_line(args: std::fmt::Arguments<'_>) {
    if !ENABLED {
        return;
    }
    let line = format!("[{}] {}\n", timestamp(), args);
    emit_line(&line);
}

/// 实时线程延迟日志入口：带好时间戳后尝试入队，**绝不阻塞、绝不触碰文件**。
///
/// 抢不到队列锁（`try_lock` 失败）或队列已满时丢弃并计数，调用线程不会等待。
pub fn defer_line(args: std::fmt::Arguments<'_>) {
    if !ENABLED {
        return;
    }
    let line = format!("[{}] {}\n", timestamp(), args);
    let mut queue = match DEFERRED.try_lock() {
        Ok(queue) => queue,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            DEFERRED_DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    if queue.len() >= DEFERRED_CAPACITY {
        // 保留最新日志：丢最旧条目并计数
        queue.pop_front();
        DEFERRED_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    queue.push_back(line);
}

/// 取出延迟队列中的全部条目与累计丢弃计数（不阻塞：抢不到锁则本轮跳过，
/// 由下一次调用取走）。
fn drain_deferred() -> (Vec<String>, u64) {
    let mut queue = match DEFERRED.try_lock() {
        Ok(queue) => queue,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return (Vec::new(), 0),
    };
    let dropped = DEFERRED_DROPPED.swap(0, Ordering::Relaxed);
    let lines: Vec<String> = queue.drain(..).collect();
    (lines, dropped)
}

/// 由 UI 线程调用：把延迟队列内容在锁外逐行落盘（与 [`write_line`] 共用
/// 文件/stderr 路径），丢弃计数 > 0 时追加一条溢出汇总。队列为空时立即返回。
pub fn flush_deferred() {
    if !ENABLED {
        return;
    }
    let (lines, dropped) = drain_deferred();
    if lines.is_empty() && dropped == 0 {
        return;
    }
    for line in &lines {
        emit_line(line);
    }
    if dropped > 0 {
        let summary = format!(
            "[{}] [Logger] 延迟日志队列溢出，丢弃 {} 条\n",
            timestamp(),
            dropped
        );
        emit_line(&summary);
    }
}

/// 安装 panic hook：把 panic 的线程名/位置/信息（及可用时的 backtrace）落盘。
///
/// 未安装时的后果：发布版是 GUI 子系统，`eprintln!` 被系统丢弃；解码线程或
/// UDP 接收任务 panic 后进程仍活着、`Session::running` 仍为 true、DISCOVER_REQ 照旧
/// 回 ACK，手机看到“幽灵设备”，而日志里一个字都没有。
///
/// 用 `try_lock` 而不是 `lock`：panic 可能就发生在持日志锁的路径上，
/// `std::sync::Mutex` 不可重入，重入会死锁（或 panic-in-panic 直接 abort）。
/// 抢不到锁时在有界重试（约 50 ms）后放弃文件写入，stderr 仍输出。
pub fn install_panic_hook() {
    // Release 下没有日志文件、stderr 也被 GUI 子系统丢弃，装 hook 无收益
    if !ENABLED {
        return;
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload_as_str()
            .unwrap_or("<non-string panic payload>");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>").to_string();
        // `capture()` 只在 RUST_BACKTRACE 开启时真正抓栈，其余情况 Display 为空。
        let bt = std::backtrace::Backtrace::capture();
        let line = format!(
            "[{}] [Panic] thread '{}' at {}: {}\n{}",
            timestamp(),
            name,
            loc,
            msg,
            bt
        );
        if let Some(lock) = LOG.get() {
            write_panic_line(lock, &line);
        }
        // 文件未初始化或抢锁超时后仍尽量旁路输出；写入失败绝不能 panic
        write_stderr(&line);
    }));
}

/// panic hook 写日志辅助（可单测）：同线程重入不死锁（`try_lock`），锁中毒
/// 仍取回内部数据写入，短暂争用时有界重试（最多 [`PANIC_RETRY_COUNT`] 次，
/// 每次 [`PANIC_RETRY_SLEEP`]），超时放弃文件写入。
fn write_panic_line(lock: &Mutex<LogFile>, line: &str) {
    let mut retries = 0u32;
    loop {
        match lock.try_lock() {
            Ok(mut guard) => {
                guard.append(line);
                return;
            }
            Err(TryLockError::Poisoned(poisoned)) => {
                poisoned.into_inner().append(line);
                return;
            }
            Err(TryLockError::WouldBlock) => {
                if retries >= PANIC_RETRY_COUNT {
                    return;
                }
                retries += 1;
                std::thread::sleep(PANIC_RETRY_SLEEP);
            }
        }
    }
}

/// 本地时间戳，格式 `2026-10-23 20:55:24.123`
fn timestamp() -> String {
    // SAFETY: `GetLocalTime` 无参数、返回值语义（无指针输出），调用总是成功。
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// 写一行日志（见模块文档）
#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => {
        // `cfg!` 是编译期常量：release 下整个分支被删除，连 `format_args!` 的
        // 格式化成本都不存在。实参在语法上仍被"使用"，因此各调用点不会因为
        // 日志被编译掉而报 unused variable / unused_mut。
        if $crate::logger::ENABLED {
            $crate::logger::write_line(format_args!($($arg)*))
        }
    };
}

/// 写一行延迟日志（实时/发送/解码线程使用，见模块文档）
#[macro_export]
macro_rules! defer_logf {
    ($($arg:tt)*) => {
        // 与 logf! 同样由 `cfg!` 编译期门控：release 下零开销、实参不求值，
        // 但语法上仍"使用"实参，调用点不会产生 unused 告警。
        if $crate::logger::ENABLED {
            $crate::logger::defer_line(format_args!($($arg)*))
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, mpsc};
    use std::time::Instant;

    /// 串行化会触碰全局 `DEFERRED`/`DEFERRED_DROPPED` 的测试，避免并行 flaky
    static LOGGER_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// 每个用例独占一个临时目录（并发跑不会互相踩）
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "udp2cal-logtest-{}-{}-{:?}",
            std::process::id(),
            tag,
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    /// 构造独立 `LogFile`（不触碰全局 `LOG`）
    fn log_file(dir: &Path) -> (LogFile, PathBuf) {
        let path = dir.join("udp2cal.log");
        let file = open_append(&path).expect("打开日志");
        (
            LogFile {
                file: Some(file),
                dir: dir.to_path_buf(),
                path: path.clone(),
                bytes: 0,
                rotate_failure: RotateFailureState::None,
            },
            path,
        )
    }

    /// 以指定 `bytes` 计数构造 `LogFile`（覆盖 `bytes < MAX_BYTES` 的正常轮转场景）
    fn log_with_bytes(dir: &Path, content: &[u8], bytes: u64) -> LogFile {
        let path = dir.join("udp2cal.log");
        std::fs::write(&path, content).expect("写入初始日志");
        let file = open_append(&path).expect("打开日志");
        LogFile {
            file: Some(file),
            dir: dir.to_path_buf(),
            path,
            bytes,
            rotate_failure: RotateFailureState::None,
        }
    }

    /// `bytes` 预置成超限，使下一次 `append` 立即触发轮转分支
    fn over_limit_log(dir: &Path, content: &[u8]) -> LogFile {
        log_with_bytes(dir, content, MAX_BYTES)
    }

    #[test]
    fn rotate_success_moves_old_file_and_resets_counter() {
        let dir = temp_dir("ok");
        let mut log = over_limit_log(&dir, b"old-content\n");
        log.append("new\n");

        // 旧内容整体搬到备份文件，主文件只剩本次写入
        let rotated = std::fs::read(dir.join(ROTATED_NAME)).expect("备份文件应存在");
        assert_eq!(rotated, b"old-content\n");
        assert_eq!(log.bytes, 4, "计数应只包含新写入的字节数");
        assert_eq!(log.rotate_failure, RotateFailureState::None);
        assert_eq!(
            std::fs::metadata(&log.path).map(|m| m.len()).unwrap_or(0),
            4,
            "主文件应只包含新写入的内容"
        );
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 轮转失败（备份目标被目录占住 → rename 必然失败）时必须原地截断，
    /// 否则计数与文件大小脱钩，日志文件会突破 2 MiB 上限无限增长。
    #[test]
    fn rotate_failure_truncates_in_place_instead_of_losing_the_cap() {
        let dir = temp_dir("fail");
        // 用目录占住备份名，使 rename 确定性失败
        std::fs::create_dir(dir.join(ROTATED_NAME)).expect("创建占位目录");

        let mut log = over_limit_log(&dir, b"0123456789");
        log.append("new\n");

        let size = std::fs::metadata(&log.path)
            .map(|m| m.len())
            .unwrap_or(u64::MAX);
        assert_eq!(
            size, 4,
            "轮转失败后应原地截断再写入，而不是继续在超限文件尾部追加"
        );
        assert_eq!(log.bytes, 4, "计数必须与文件真实大小一致");
        assert_eq!(
            log.rotate_failure,
            RotateFailureState::RenameFailedTruncated
        );
        // 同一失败状态继续写入不应重复改变状态（告警去抖）
        log.bytes = MAX_BYTES;
        log.append("more\n");
        assert_eq!(
            log.rotate_failure,
            RotateFailureState::RenameFailedTruncated
        );
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 原地截断也失败：append 不 panic、bytes 不清零（保留重试），且不触碰
    /// 备份路径（备份位置仍是被占用的目录，未被写入任何文件）。
    #[test]
    fn truncate_in_place_failure_keeps_counter_and_does_not_touch_backup() {
        let dir = temp_dir("trunc-fail");
        // 备份名被非空目录占住（目录→非空目录 rename 失败）；主路径也被同名目录
        // 占住（截断 open 失败）
        let backup = dir.join(ROTATED_NAME);
        std::fs::create_dir(&backup).expect("创建备份占位目录");
        std::fs::write(backup.join("keep"), b"x").expect("让备份占位目录非空");
        let mut log = over_limit_log(&dir, b"0123456789");
        std::fs::remove_file(&log.path).expect("删除主日志文件（句柄仍持有）");
        std::fs::create_dir(&log.path).expect("创建主路径占位目录");

        log.append("new\n");

        assert_eq!(
            log.rotate_failure,
            RotateFailureState::RenameFailedTruncateFailed
        );
        assert!(
            log.bytes >= MAX_BYTES,
            "截断失败时 bytes 不得清零（保留重试）"
        );
        assert!(
            log.path.is_dir(),
            "主路径仍应是指定的占位目录，未被写成文件"
        );
        assert!(dir.join(ROTATED_NAME).is_dir(), "备份路径不应被写成文件");
        // 下一次 append 仍保持超限计数、继续尝试恢复而不 panic
        let before = log.bytes;
        log.append("again\n");
        assert!(log.bytes > before, "同一主句柄上仍继续累加字节计数");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ReopenFailed 且恢复失败：不得经 `self.file` 把新行写进备份文件，
    /// 本行丢弃，超限 bytes 保留以触发下次继续恢复。
    #[test]
    fn reopen_failed_recovery_failure_never_writes_stale_handle() {
        let dir = temp_dir("reopen-fail");
        let mut log = over_limit_log(&dir, b"old-content\n");
        let backup = dir.join(ROTATED_NAME);

        // 第一次 open（rotate 内）失败 → ReopenFailed；第二次 open（恢复）也失败
        log.append_with_reopen("new\n", &mut |_path| Err(std::io::Error::other("blocked")));

        assert_eq!(log.rotate_failure, RotateFailureState::ReopenFailed);
        assert!(
            log.file.is_none(),
            "rename 成功后旧句柄必须丢弃（file=None）"
        );
        assert_eq!(
            std::fs::read(&backup).expect("备份文件应存在"),
            b"old-content\n",
            "恢复失败时绝不能把新行写进已改名的备份句柄"
        );
        assert_eq!(log.bytes, MAX_BYTES, "丢弃本行时 bytes 应保留超限值");
        assert!(!log.path.exists(), "主文件应等待下次重试恢复");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 关键回归（`bytes < MAX_BYTES`，即正常轮转触发时的真实状态）：
    /// 1. rename 成功但重开失败 → `ReopenFailed`、`file=None`、备份保持旧内容、
    ///    本行丢弃、`bytes` 保持原值（非 MAX）；
    /// 2. 紧接着长度 ≤ 余量的短行在恢复失败时同样丢弃——修复前会绕过超限判断
    ///    经旧句柄写进备份文件；
    /// 3. 恢复成功后主文件只含该短行、`bytes` 等于行长度、状态复位、备份不变。
    #[test]
    fn reopen_failed_below_max_drops_lines_never_writes_backup_then_recovers() {
        let dir = temp_dir("reopen-below-max");
        let start_bytes = MAX_BYTES - 32;
        let mut log = log_with_bytes(&dir, b"old-content\n", start_bytes);
        let backup = dir.join(ROTATED_NAME);

        // 第 1 次：40 字节行使 start_bytes + len > MAX_BYTES 触发轮转
        let long_line = format!("{}\n", "x".repeat(39));
        assert_eq!(long_line.len(), 40);
        log.append_with_reopen(&long_line, &mut |_path| {
            Err(std::io::Error::other("blocked"))
        });

        assert_eq!(log.rotate_failure, RotateFailureState::ReopenFailed);
        assert!(log.file.is_none(), "rename 成功后旧句柄必须立即丢弃");
        assert_eq!(log.bytes, start_bytes, "丢弃本行时 bytes 保持原值");
        assert_eq!(
            std::fs::read(&backup).expect("备份文件应存在"),
            b"old-content\n",
            "备份文件内容应保持旧内容"
        );
        assert!(!log.path.exists(), "主文件尚未重建");

        // 第 2 次：短行长度 ≤ 余量（32）。修复前会绕过 `bytes + len > MAX_BYTES`
        // 经旧句柄写入备份；修复后先恢复，恢复失败即丢弃。
        let short_line = "short\n";
        assert!(short_line.len() <= 32);
        log.append_with_reopen(short_line, &mut |_path| {
            Err(std::io::Error::other("blocked"))
        });

        assert_eq!(log.rotate_failure, RotateFailureState::ReopenFailed);
        assert!(log.file.is_none());
        assert_eq!(log.bytes, start_bytes);
        assert_eq!(
            std::fs::read(&backup).expect("备份文件应存在"),
            b"old-content\n",
            "短行绝不得经失效句柄写入备份文件"
        );
        assert!(!log.path.exists(), "恢复失败期间不创建主文件");

        // 第 3 次：open 成功 → 先恢复主文件，再写入本行
        log.append_with_reopen(short_line, &mut |path| open_append(path));

        assert_eq!(log.rotate_failure, RotateFailureState::None);
        assert!(log.file.is_some());
        assert_eq!(log.bytes, short_line.len() as u64);
        assert_eq!(
            std::fs::read(&log.path).expect("恢复后主文件应存在"),
            short_line.as_bytes(),
            "主文件应只包含恢复后的短行"
        );
        assert_eq!(
            std::fs::read(&backup).expect("备份文件应存在"),
            b"old-content\n",
            "备份文件内容不得被污染"
        );
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 截断成功但 reopen 失败：仍报告 `RenameFailedTruncated`（截断成功），
    /// 保留原主文件句柄继续写入，`bytes` 只含本行，不 panic。
    #[test]
    fn truncate_success_with_reopen_failure_report_truncated_and_keeps_old_handle() {
        let dir = temp_dir("trunc-reopen-fail");
        std::fs::create_dir(dir.join(ROTATED_NAME)).expect("用目录占住备份名");
        let mut log = log_with_bytes(&dir, b"old-content\n", MAX_BYTES - 8);

        let line = "truncated-line\n";
        assert!(line.len() as u64 > 8, "行长度须超过余量以触发轮转");
        log.append_with_reopen(line, &mut |_path| Err(std::io::Error::other("blocked")));

        assert_eq!(
            log.rotate_failure,
            RotateFailureState::RenameFailedTruncated
        );
        assert!(
            log.file.is_some(),
            "截断成功后必须保留仍指向空主文件的旧句柄"
        );
        assert_eq!(
            std::fs::read(&log.path).expect("读取主文件"),
            line.as_bytes(),
            "主文件应先被截断再经原句柄只写入本行"
        );
        assert_eq!(log.bytes, line.len() as u64);
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 失败状态在成功后复位：预置 `RenameFailedTruncated`，移除占位目录后再次
    /// 超限轮转成功 → `rotate_failure == None`。
    #[test]
    fn rotate_failure_state_resets_after_successful_rotation() {
        let dir = temp_dir("state-reset");
        let backup = dir.join(ROTATED_NAME);
        std::fs::create_dir(&backup).expect("用目录占住备份名");
        let mut log = log_with_bytes(&dir, b"old-content\n", MAX_BYTES - 1);
        log.rotate_failure = RotateFailureState::RenameFailedTruncated;

        std::fs::remove_dir(&backup).expect("移除占位目录");
        log.append("x\n");

        assert_eq!(log.rotate_failure, RotateFailureState::None);
        assert_eq!(log.bytes, 2);
        assert_eq!(std::fs::read(&log.path).expect("主文件"), b"x\n");
        assert_eq!(std::fs::read(&backup).expect("备份文件"), b"old-content\n");
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ReopenFailed 且恢复成功：新主文件收到本行、计数为 4、备份保持旧内容、
    /// 告警状态复位。
    #[test]
    fn reopen_failed_recovery_success_writes_new_main_and_resets_counter() {
        let dir = temp_dir("reopen-ok");
        let mut log = over_limit_log(&dir, b"old-content\n");
        let backup = dir.join(ROTATED_NAME);
        let mut opens = 0u32;

        // 第一次 open（rotate 内）失败 → ReopenFailed；第二次（恢复）走真实打开成功
        log.append_with_reopen("new\n", &mut |path| {
            opens += 1;
            if opens == 1 {
                Err(std::io::Error::other("blocked"))
            } else {
                open_append(path)
            }
        });

        assert_eq!(opens, 2);
        assert_eq!(log.rotate_failure, RotateFailureState::None);
        assert_eq!(log.bytes, 4, "恢复成功后计数应只含本行字节数");
        assert_eq!(
            std::fs::read(&backup).expect("备份文件应存在"),
            b"old-content\n",
            "备份文件内容不应被新行污染"
        );
        assert_eq!(
            std::fs::read(&log.path).expect("新主文件应存在"),
            b"new\n",
            "本行应写入恢复后的新主文件"
        );
        drop(log);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defer_queue_preserves_order_and_timestamps_then_drains() {
        let _serial = LOGGER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_deferred(); // 清掉其他用例可能残留的内容

        defer_line(format_args!("first {}", 1));
        defer_line(format_args!("second"));
        let (lines, dropped) = drain_deferred();

        assert_eq!(dropped, 0);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" first 1\n"), "line[0]={:?}", lines[0]);
        assert!(lines[1].ends_with(" second\n"), "line[1]={:?}", lines[1]);
        for line in &lines {
            assert!(line.starts_with('['), "应带时间戳: {line:?}");
            // 形如 `[YYYY-MM-DD HH:MM:SS.mmm] ...`
            assert_eq!(line.as_bytes().get(24), Some(&b']'), "line={line:?}");
            assert!(line.ends_with('\n'));
        }
        // drain 后再取应为空
        let (empty, dropped) = drain_deferred();
        assert!(empty.is_empty());
        assert_eq!(dropped, 0);
    }

    #[test]
    fn defer_queue_overflow_drops_oldest_and_counts() {
        let _serial = LOGGER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_deferred();

        let extra = 6usize;
        for i in 0..(DEFERRED_CAPACITY + extra) {
            defer_line(format_args!("msg-{i}"));
        }
        let (lines, dropped) = drain_deferred();
        assert_eq!(lines.len(), DEFERRED_CAPACITY);
        assert_eq!(dropped as usize, extra, "溢出丢弃条数应准确计数");
        assert!(
            lines[0].ends_with(" msg-6\n"),
            "应丢最旧条目: {:?}",
            lines[0]
        );
        assert!(
            lines[DEFERRED_CAPACITY - 1].ends_with(" msg-69\n"),
            "应保留最新条目: {:?}",
            lines[DEFERRED_CAPACITY - 1]
        );
        let (empty, dropped) = drain_deferred();
        assert!(empty.is_empty());
        assert_eq!(dropped, 0, "丢弃计数取出后应清零");
    }

    #[test]
    fn defer_enqueue_never_blocks_when_queue_locked() {
        let _serial = LOGGER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_deferred();

        let started = Instant::now();
        {
            let _queue = DEFERRED.lock().unwrap_or_else(|e| e.into_inner());
            defer_line(format_args!("dropped-by-lock"));
        }
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "抢不到队列锁必须立即计数返回而不阻塞"
        );
        let (lines, dropped) = drain_deferred();
        assert!(lines.is_empty());
        assert_eq!(dropped, 1, "抢锁失败应计入丢弃计数");
    }

    #[test]
    fn flush_deferred_drains_queue_even_without_log_file() {
        let _serial = LOGGER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_deferred();

        defer_line(format_args!("buffered"));
        flush_deferred();
        let (lines, dropped) = drain_deferred();
        assert!(lines.is_empty(), "flush 后队列应已清空");
        assert_eq!(dropped, 0, "丢弃计数应已随 flush 消费");
    }

    #[test]
    fn instance_lock_is_exclusive_and_released_on_drop() {
        let dir = temp_dir("instlock");
        let first = acquire_instance_lock(&dir).expect("首次应拿到独占锁");
        assert!(
            acquire_instance_lock(&dir).is_none(),
            "share_mode(0) 下第二次获取必须失败"
        );
        drop(first);
        let again = acquire_instance_lock(&dir).expect("释放第一个句柄后应可再次获取");
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_log_append_writes_even_when_mutex_poisoned() {
        let dir = temp_dir("panic-poison");
        let (log, path) = log_file(&dir);
        let shared = Arc::new(Mutex::new(log));
        let spawned = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                let _guard = shared.lock().expect("初始锁未中毒");
                panic!("poison the log mutex");
            })
        };
        assert!(spawned.join().is_err(), "子线程应因 panic 退出");
        assert!(shared.is_poisoned());

        write_panic_line(&shared, "panic line\n");

        assert_eq!(
            std::fs::read_to_string(&path).expect("读取日志"),
            "panic line\n",
            "锁中毒后仍应把 panic 行写入日志文件"
        );
        drop(shared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_log_append_retries_until_lock_released() {
        let dir = temp_dir("panic-retry");
        let (log, path) = log_file(&dir);
        let shared = Arc::new(Mutex::new(log));
        let guard = shared.lock().expect("获取锁");
        let (tx, rx) = mpsc::channel();
        let spawned = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                write_panic_line(&shared, "recovered line\n");
                let _ = tx.send(());
            })
        };

        // 持锁期间子线程应处于有界重试等待中，尚未完成
        std::thread::sleep(Duration::from_millis(15));
        assert!(
            rx.recv_timeout(Duration::from_millis(1)).is_err(),
            "主线程持锁期间辅助函数不应提前返回"
        );
        drop(guard);
        rx.recv_timeout(Duration::from_millis(500))
            .expect("主线程释放锁后应在有界重试内完成写入");
        spawned.join().expect("子线程正常结束");
        assert_eq!(
            std::fs::read_to_string(&path).expect("读取日志"),
            "recovered line\n"
        );
        drop(shared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_log_append_gives_up_after_bounded_retries() {
        let dir = temp_dir("panic-giveup");
        let (log, path) = log_file(&dir);
        let shared = Arc::new(Mutex::new(log));
        let guard = shared.lock().expect("获取锁");
        let (tx, rx) = mpsc::channel();
        let spawned = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                let started = Instant::now();
                write_panic_line(&shared, "dropped\n");
                let _ = tx.send(started.elapsed());
            })
        };

        let elapsed = rx
            .recv_timeout(Duration::from_millis(2000))
            .expect("抢锁失败应在有界重试后返回，不得永久阻塞");
        assert!(
            elapsed >= Duration::from_millis(40),
            "应完成约 10 次重试后再放弃: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1000),
            "有界重试耗时应保持在同一量级: {elapsed:?}"
        );
        spawned.join().expect("子线程正常结束");
        assert_eq!(
            std::fs::read_to_string(&path).expect("读取日志"),
            "",
            "放弃后不得写入日志文件"
        );
        drop(guard);
        drop(shared);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
