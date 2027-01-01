//! 会话控制面：P2P 独占绑定、反向发送器生命周期与 CONNECT 处理。
//!
//! ## 状态与锁顺序
//!
//! 进程内所有**会话级**可变状态都收敛在 [`Session`] 上，由 `app::run` 创建
//! 一次并以 `Arc<Session>` 注入广播线程、UDP 接收流、解码线程与 UI。这样：
//!
//! * 测试可以创建独立的 `Session` 实例，不必共享进程静态；
//! * 每个字段的锁/原子语义集中在一处，不再出现“绑定 ID 和 BUSY 状态分属
//!   两个全局变量”这类复合不变式；
//! * 跨模块依赖是显式参数，而不是隐式全局。
//!
//! 锁顺序（小号先拿，**禁止反向获取**）：
//!
//! 1. `reverse.restart` —— 串行化反向发送器重启；
//! 2. `reverse.sender` —— 槽位，只做 take/store；
//! 3. `reverse.detached` —— 异步 stop 的旧线程句柄表，只由 restart 串行路径访问；
//! 4. `p2p` —— 绑定关系；
//! 5. `jitter` —— 正向抖动缓冲；
//! 6. `reverse_shared.config` —— 反向 Opus 配置；
//! 7. 叶子锁（`decode_thread` / `retry_at` / `connect_rate` / `reject_log` /
//!    `event_log` / `reverse.queue`）不与任何其它锁嵌套；唯一例外是
//!    `p2p` 临界区内只读查询 `reverse.queue`（保持 4 → 7 的小号先拿顺序，
//!    反向路径只在释放 `reverse.queue` 后才获取 `p2p`/`restart`）。
//!
//! `p2p` 临界区内允许获取 `jitter`、`decode_thread`、`retry_at`、`connect_rate`、
//! `reverse.queue`（均为 #4 之后的叶子），这样“提交绑定 + 重置时间线”是一次
//! 原子操作，旧流的过期 CONNECT 无法在提交后把新会话的时间线清掉。
//!
//! 实践上绝大多数路径只取一把锁：需要多步时先拿快照、放锁、再操作。
//! 唯一有意的嵌套是 `reverse.restart → reverse.sender` /
//! `reverse.restart → reverse.detached` / `reverse.restart → p2p`
//! （`restart_reverse_sender` 持锁复核当前绑定；均按 1 → 4 的小号先拿顺序，
//! 无反向获取路径，不构成环），以及 take 之后在 `restart` 保护下、
//! **槽位锁已释放**时执行 `ReverseSender::stop()` 的 join。
//! 任何路径都不允许在持有 `reverse.sender` 时 join：发送线程启动可能要几百
//! 毫秒，而 keepalive 的 `reverse_sender_alive()` 与 UI 线程都要读这个槽位。

use crate::audio::AudioStats;
use crate::capture;
use crate::config;
use crate::logf;
use crate::protocol;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread::Thread;
use std::time::{Duration, Instant};

mod audio;
pub(crate) use audio::{AudioInitState, init_audio_worker};

#[cfg(test)]
mod tests;

// ══════════════════════════════════════════════
// 控制面状态（P2P 独占绑定）
// ══════════════════════════════════════════════

const DEVICE_BUSY: u8 = 1;

/// 绑定关系。
///
/// 历史实现把"状态"和"绑定 ID"放在两个独立全局里分别用 Relaxed 访问，
/// 二者构成的复合不变式没有任何顺序保证，可能读到 "BUSY + 旧 ID"。
/// 现在合并进一把锁，状态与全部绑定字段永远同时可见。
///
/// 正向 RTP 的准入条件是 (源地址, SSRC, PT)，三者在绑定建立时一次性确定；
/// 反向 RTP 由 Windows 发出，只需要 `reverse_ssrc` 与目标端口。
#[derive(Clone, Copy, Default)]
pub(crate) struct P2pState {
    state: u8,
    device_id: [u8; protocol::DEVICE_ID_SIZE],
    /// CONNECT 源地址（Android 主 socket）：正向 RTP 必须来自同一 IP + 端口
    pub(crate) addr: Option<SocketAddr>,
    pub(crate) forward_ssrc: u32,
    reverse_ssrc: u32,
    reverse_port: u16,
    last_connect: Option<Instant>,
    /// 绑定代号：每次绑定建立/释放与反向参数变更都单调递增。
    ///
    /// 反向重启任务与 ACK 提交都携带代号；拿锁/发送前复核当前绑定仍是该代号，
    /// 使 `spawn_blocking`/工作线程里排队的过期任务无法停掉或覆盖新会话。
    generation: u64,
    /// 最近一次被接受的 CONNECT 携带的反向编码配置（用于识别配置变更并限流）。
    reverse_config: Option<capture::OpusReverseConfig>,
}

impl P2pState {
    pub(crate) fn is_busy(&self) -> bool {
        self.state == DEVICE_BUSY
    }
}

/// 源地址是否可用于建立绑定/反向目标：必须是端口非零的单播地址。
///
/// 未指定地址、广播与组播都不能作为合法的对端（`reverse_target` 会用同一 IP
/// 写反向 RTP 目标；把环回音频发往广播/组播地址既无效也会被用作反射放大）。
pub(crate) fn is_valid_peer_source(addr: &SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        std::net::IpAddr::V4(ip) => {
            !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast()
        }
        std::net::IpAddr::V6(ip) => {
            // IPv4-mapped 地址按内嵌 IPv4 的类别判断，避免绕过广播/组播限制
            if let Some(v4) = ip.to_ipv4_mapped() {
                return !v4.is_unspecified() && !v4.is_broadcast() && !v4.is_multicast();
            }
            !ip.is_unspecified() && !ip.is_multicast()
        }
    }
}

/// A v3 device ID is public, so an established binding is the exact peer endpoint,
/// not merely the ID. Endpoint migration is reserved for an authenticated protocol.
fn is_bound_peer_source(
    peer: &P2pState,
    device_id: [u8; protocol::DEVICE_ID_SIZE],
    src: SocketAddr,
) -> bool {
    peer.is_busy() && peer.device_id == device_id && peer.addr == Some(src)
}

/// 控制包只有消息类型已知且设备 ID 非全零时才允许进入状态机。
///
/// 设备 ID 不是认证凭据，但协议规范明确把全零定义为无效值；若放行，
/// Busy 状态会建立一个以后永远无法被同一 ID 正常识别的绑定。
pub(crate) fn is_valid_control_header(header: &protocol::ControlHeader) -> bool {
    header.is_known_type() && protocol::is_valid_device_id(&header.device_id)
}

/// 发现请求的完整校验：合法控制头、类型为 DISCOVER_REQ、负载为空。
///
/// 必须在消耗限流令牌**之前**调用，否则任意垃圾包就能烧掉某源 IP 的配额。
pub(crate) fn is_valid_discover_request(header: &protocol::ControlHeader, payload: &[u8]) -> bool {
    is_valid_control_header(header)
        && header.msg_type == protocol::TYPE_DISCOVER_REQ
        && payload.is_empty()
}

const DISCOVERY_RATE_PER_SOURCE: u32 = 5;
const DISCOVERY_MAX_TRACKED_SOURCES: usize = 1024;
/// 源条目无新请求时的保留时长：超过后被视为过期，表满时优先清理。
const DISCOVERY_ENTRY_TTL: Duration = Duration::from_secs(5);
/// 全进程发现回复速率上限：每个源另有 5/s 配额，但伪造大量源地址时可绕过
/// 按源限制；全局上限把整体反射放大倍数压到常量级。
pub(crate) const DISCOVERY_GLOBAL_REPLIES_PER_SEC: u32 = 64;

/// RTP 连续空闲超过该值：下一个通过校验的包到达时先 reset 抖动缓冲。
///
/// 与 Android 端 `REVERSE_IDLE_RESET_MS`、`docs/PROTOCOL_V3_RTP.md` §7.12 一致。
/// 不做这一步时，本地 PLC/静音分支会按 10 ms/帧把 `next_ts` 一路推过新包的
/// 时间戳，发送端时间线一旦回退（编码器/采集重启），恢复包永远被判「迟到」，
/// 结果是整条反向音频永久静音、只留下单调增长的 `stats.late`。
pub(crate) const RTP_IDLE_RESET_MS: u64 = 1_000;

/// 发现请求的按源限流，并为流量状态表设置硬上限。
///
/// UDP 源地址可被伪造；只按 30 s 周期清理而不限制表大小，会让持续到达的
/// 不同源地址在清理前无界占用内存。表满时先清掉过期条目，仍满则淘汰最旧
/// （最久没有刷新窗口）的条目，避免 1024 个伪造源把合法手机永久拒之门外。
pub(crate) fn allow_discovery_request(
    bucket: &mut std::collections::HashMap<std::net::IpAddr, (u32, Instant)>,
    source: std::net::IpAddr,
    now: Instant,
) -> bool {
    if let Some((count, window_start)) = bucket.get_mut(&source) {
        if now.saturating_duration_since(*window_start) >= Duration::from_secs(1) {
            *count = 0;
            *window_start = now;
        }
        if *count >= DISCOVERY_RATE_PER_SOURCE {
            return false;
        }
        *count += 1;
        return true;
    }
    if bucket.len() >= DISCOVERY_MAX_TRACKED_SOURCES {
        bucket.retain(|_, (_, start)| now.saturating_duration_since(*start) < DISCOVERY_ENTRY_TTL);
    }
    if bucket.len() >= DISCOVERY_MAX_TRACKED_SOURCES
        && let Some(oldest) = bucket
            .iter()
            .min_by_key(|(_, (_, start))| *start)
            .map(|(ip, _)| *ip)
    {
        bucket.remove(&oldest);
    }
    bucket.insert(source, (1, now));
    true
}

/// 简单令牌桶（CONNECT 参数变更、发现回复等速率控制共用）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    pub(crate) fn new(capacity: u32, refill_per_sec: u32, now: Instant) -> Self {
        let capacity = capacity as f64;
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec: refill_per_sec as f64,
            last: now,
        }
    }

    pub(crate) fn try_take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// 同一设备 CONNECT 参数变更（含反向配置）的令牌桶。
///
/// 保活（参数不变）不受限；只有真正改写绑定/编码器状态的 CONNECT 消耗令牌。
/// 正常 Android 每秒一次保活、极少改参数；把变更限制在突发 4 次、稳定 2 次/秒，
/// 高频交替 `forward_ssrc` 的抖动客户端/攻击者只会被丢弃，无法反复重置抖动
/// 缓冲、解码器与反向 WASAPI 链路。
const CONNECT_CHANGE_BURST: u32 = 4;
const CONNECT_CHANGE_REFILL_PER_SEC: u32 = 2;

/// 会话级状态容器。见模块头部的「状态与锁顺序」。
pub(crate) struct Session {
    // ── 控制面 ──
    p2p: Mutex<P2pState>,
    /// 同一设备 CONNECT 参数变更限流（仅在 `p2p` 临界区内作为叶子锁获取）。
    connect_rate: Mutex<TokenBucket>,
    /// 非法控制包的日志闸门：控制面与 RTP 共用一个接收任务，攻击者/故障设备
    /// 刷非法 CONNECT 时不能让它用文件 I/O 拖慢实时音频接收。每秒最多一条。
    reject_log: Mutex<Option<Instant>>,
    /// 合法控制事件的日志闸门（同上，每秒最多一条）。
    event_log: Mutex<Option<Instant>>,

    // ── 接收侧 ──
    /// 正向媒体流的抖动缓冲。网络线程只插入，解码线程只按播放头拉取。
    jitter: Mutex<protocol::rtp::JitterBuffer>,
    /// 解码线程句柄：网络线程与复位路径据此唤醒它（unpark 为原子置位，无分配）。
    ///
    /// 必须**可替换**：音频初始化失败后重试会创建新的解码线程，而 `OnceLock`
    /// 只能写入一次——重试后 `wake_decoder()` 会一直唤醒已退出的旧线程，新线程
    /// 只能靠 4 ms 轮询兜底（表现为卡顿与延迟上升）。
    decode_thread: Mutex<Option<Thread>>,
    /// 音频初始化代次 + 状态（单原子 `AtomicU64` 打包：高位代次，低 8 位状态）。
    ///
    /// 历史实现只存裸状态：旧解码 worker 在 3 s 超时或新一代 Start 之后仍可
    /// 写入 `DeviceFailed`/`Ready`，覆盖新代次状态，甚至与新一代解码线程并发
    /// 持有输出流。打包代次后所有状态写入都可按代次校验（CAS，无锁）。
    audio_state: AtomicU64,
    audio_stats: Arc<AudioStats>,

    // ── 反向发送 ──
    reverse: ReverseState,
    /// 反向 Opus 配置 + 发送统计；发送线程持有同一份 `Arc`。
    reverse_shared: Arc<capture::ReverseShared>,

    // ── 运行开关 ──
    /// UI 是否已启动（停止时禁止广播、禁止接收 RTP）
    running: AtomicBool,
    /// 反向串流用户开关
    reverse_enabled: AtomicBool,
    /// 当前监听端口（广播线程与接收流读取）
    listen_port: AtomicU32,
    /// 正向接收目标水位（ms）：托盘可运行时修改，解码线程每轮读取
    water_target_ms: AtomicU32,

    // ── 身份 ──
    /// 本机设备 ID（启动时从配置解析一次，避免每包读注册表）
    device_id: [u8; protocol::DEVICE_ID_SIZE],
    /// 本机设备名（系统主机名，进程内只读一次）
    device_name: String,
    /// 单元测试不启动真实 WASAPI 反向发送线程（只验证控制面/队列/代数）。
    #[cfg(test)]
    disable_reverse_capture: AtomicBool,
    /// 单元测试注入：模拟反向重启工作线程创建失败（极端资源耗尽路径）。
    #[cfg(test)]
    force_reverse_spawn_fail: AtomicBool,
    /// 单元测试注入：模拟反向重启处理线程内 panic（验证队列状态恢复）。
    #[cfg(test)]
    force_restart_worker_panic: AtomicBool,
    /// 单元测试注入：模拟停止/后台 join 线程创建失败（验证非阻塞取消 fallback）。
    #[cfg(test)]
    force_sender_join_spawn_fail: AtomicBool,
}

/// 一次反向发送器重启请求：携带提交时的绑定代号与完整目标参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReverseRequest {
    generation: u64,
    src: SocketAddr,
    reverse_port: u16,
    ssrc: u32,
    /// 本次重启是否由“发送线程已死”触发（决定重试窗口的清除时机）。
    sender_dead: bool,
    /// 入队时分配的单调请求序号（由 [`Session::schedule_reverse_restart`] 填写）。
    seq: u64,
}

/// 请求是否精确对应当前绑定（代号、源端点、反向端口、SSRC 全一致）。
fn reverse_request_matches(
    r: &ReverseRequest,
    generation: u64,
    src: SocketAddr,
    reverse_port: u16,
    ssrc: u32,
) -> bool {
    r.generation == generation && r.src == src && r.reverse_port == reverse_port && r.ssrc == ssrc
}

/// 纯决策：请求是否仍属于当前绑定，以及应停止还是（重新）启动发送器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReversePlan {
    /// 请求已过期（绑定释放/换代/参数变化/已停止），不得触碰当前发送器。
    Ignore,
    /// 当前绑定明确不需要反向发送（`ssrc == 0` 或端口 0）：只停止旧发送器。
    Stop,
    /// 以给定目标地址启动发送器。
    Start(SocketAddr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartOutcome {
    /// 请求已过期，未触碰发送器槽位。
    Stale,
    /// 已停止旧发送器且当前无需启动。
    Stopped,
    /// 已启动并安装新发送器。
    Started,
}

/// 合并式重启队列：同一时刻只保留**最新**请求，避免高频 CONNECT 堆积任务。
#[derive(Default)]
struct RestartQueue {
    pending: Option<ReverseRequest>,
    /// 工作线程已取走、正在执行的请求（阻塞重启期间槽位可能为空；保活据此
    /// 不得把空槽位误判为 sender_dead 入队，worker 也据此确认自己是否最新）。
    active: Option<ReverseRequest>,
    /// 单调递增请求序号：pending 被新请求覆盖后，worker 完成旧请求时能判断
    /// 是否仍有更晚/同代号的请求在排队。
    next_seq: u64,
    worker_active: bool,
}

/// 槽位里的反向发送器及其所属绑定代号（用于迟到的停止收尾线程精确判定）。
struct InstalledSender {
    sender: capture::ReverseSender,
    generation: u64,
}

/// 一次 CONNECT 在 `p2p` 临界区内做出的完整决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlDecision {
    /// 未绑定设备占用期间无视，或会话未运行：静默丢弃，不回 ACK。
    SilentDrop,
    /// 同设备但源端点与绑定不符：拒绝未认证端点迁移。
    EndpointMismatch,
    /// 参数变更超过令牌桶配额：整包丢弃，不刷新保活、不 ACK。
    RateLimited,
    /// 已原子提交绑定并算出后续动作。
    Accepted(ControlOutcome),
}

/// `ControlDecision::Accepted` 的后续动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlOutcome {
    generation: u64,
    forward_ssrc: u32,
    reverse_ssrc: u32,
    new_binding: bool,
    new_session: bool,
    reverse_request: Option<ReverseRequest>,
    /// 本次重启由发送线程已死触发，需要立即设置重试窗口。
    set_retry: bool,
    /// 无需重启且发送线程仍存活，可清除重试窗口。
    clear_retry: bool,
}

struct ReverseState {
    /// 反向发送器重启的**串行化锁**。
    ///
    /// 槽位锁只用于短平快地 take/store；`stop()` 里的 `join` 必须放在槽位锁
    /// 之外（否则 keepalive 路径的 `reverse_sender_alive()` 以及 UI 线程会被
    /// 一串到底）。但“同一时刻只有一个发送线程持有环回端点”这个不变量需要
    /// 跨线程串行化（控制面 async 任务 + UI 线程都会重启），所以单独用一把锁。
    ///
    /// `Arc` 是为了让 UI 停止在拿不到锁时能把状态带进后台收尾线程（见
    /// [`Session::spawn_stop_after_restart`]）。
    restart: Arc<Mutex<()>>,
    /// 反向音频发送器句柄
    sender: Arc<Mutex<Option<InstalledSender>>>,
    /// 异步 stop 后由后台线程 join 的旧发送器线程句柄。
    ///
    /// restart 的同步路径在安装新线程前先等它们退出：旧线程可能卡在 WASAPI
    /// 初始化，若不等就启动新采集线程，会出现两个环回端点短暂并存
    /// （旧的还持有设备，新的已开始发送）。
    detached: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    /// 停止阈值：所有代号小于该值的发送器都必须被停止。
    ///
    /// `reset_to_ready` 递增绑定代号后把新代号写入这里；restart 持锁 join 期间
    /// UI 拿不到 `restart` 锁时，后台收尾线程据此只停旧代号的发送器，不会误杀
    /// 随后新会话安装的发送器，也不依赖会被新 restart 清除的布尔请求标志。
    stop_before_generation: Arc<AtomicU64>,
    /// 合并重启队列（见 [`RestartQueue`]）。
    queue: Mutex<RestartQueue>,
    /// 重启开始/结束各递增一次；保活用它检测“读槽位快照到提交绑定判断”
    /// 之间是否发生过重启状态切换（否则刚完成的重启可能被误判为空槽位）。
    restart_epoch: AtomicU64,
    /// 死发送线程的最小重试间隔状态（按绑定代号隔离）。
    retry_at: Mutex<Option<(u64, Instant)>>,
}

/// 音频初始化状态打包：低位 8 位为 [`AudioInitState`] 值（u8），高位为代次。
const AUDIO_STATE_BITS: u32 = 8;
const AUDIO_STATE_MASK: u64 = (1 << AUDIO_STATE_BITS) - 1;

fn pack_audio_state(generation: u64, state: AudioInitState) -> u64 {
    (generation << AUDIO_STATE_BITS) | state as u64
}

fn unpack_audio_state(packed: u64) -> (u64, AudioInitState) {
    (
        packed >> AUDIO_STATE_BITS,
        AudioInitState::from_u8((packed & AUDIO_STATE_MASK) as u8),
    )
}

impl Session {
    /// 从启动配置构造会话。设备身份在这里解析一次并固化。
    pub(crate) fn from_config(cfg: &config::Config) -> Arc<Self> {
        let device_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "UDP2CAL".into());
        Arc::new(Self::with_parts(
            cfg.get_device_id_bytes(),
            device_name,
            cfg.listen_port,
            cfg.reverse_enabled != 0,
            cfg.resolved_water_target_ms(),
        ))
    }

    fn with_parts(
        device_id: [u8; protocol::DEVICE_ID_SIZE],
        device_name: String,
        listen_port: u32,
        reverse_enabled: bool,
        water_target_ms: u32,
    ) -> Self {
        Self {
            p2p: Mutex::new(P2pState::default()),
            connect_rate: Mutex::new(TokenBucket::new(
                CONNECT_CHANGE_BURST,
                CONNECT_CHANGE_REFILL_PER_SEC,
                Instant::now(),
            )),
            reject_log: Mutex::new(None),
            event_log: Mutex::new(None),
            jitter: Mutex::new(protocol::rtp::JitterBuffer::new()),
            decode_thread: Mutex::new(None),
            audio_state: AtomicU64::new(pack_audio_state(0, AudioInitState::Pending)),
            audio_stats: Arc::new(AudioStats::default()),
            reverse: ReverseState {
                restart: Arc::new(Mutex::new(())),
                sender: Arc::new(Mutex::new(None)),
                detached: Arc::new(Mutex::new(Vec::new())),
                stop_before_generation: Arc::new(AtomicU64::new(0)),
                queue: Mutex::new(RestartQueue::default()),
                restart_epoch: AtomicU64::new(0),
                retry_at: Mutex::new(None),
            },
            reverse_shared: Arc::new(capture::ReverseShared::new()),
            running: AtomicBool::new(false),
            reverse_enabled: AtomicBool::new(reverse_enabled),
            listen_port: AtomicU32::new(listen_port),
            water_target_ms: AtomicU32::new(water_target_ms),
            device_id,
            device_name,
            #[cfg(test)]
            disable_reverse_capture: AtomicBool::new(false),
            #[cfg(test)]
            force_reverse_spawn_fail: AtomicBool::new(false),
            #[cfg(test)]
            force_restart_worker_panic: AtomicBool::new(false),
            #[cfg(test)]
            force_sender_join_spawn_fail: AtomicBool::new(false),
        }
    }

    /// 独立实例，供单元测试使用：不读注册表、不生成设备 ID。
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        let session = Self::with_parts(
            [1u8; protocol::DEVICE_ID_SIZE],
            "test".into(),
            protocol::DEFAULT_LISTEN_PORT as u32,
            false,
            protocol::rtp::WATER_TARGET_MS,
        );
        // 测试只验证控制面/队列/代数，绝不启动真实 WASAPI 反向采集线程。
        session
            .disable_reverse_capture
            .store(true, Ordering::Relaxed);
        Arc::new(session)
    }

    // ── 身份与运行开关 ──

    pub(crate) fn device_id(&self) -> [u8; protocol::DEVICE_ID_SIZE] {
        self.device_id
    }

    pub(crate) fn device_name(&self) -> &str {
        &self.device_name
    }

    pub(crate) fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub(crate) fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::Release);
    }

    pub(crate) fn reverse_enabled(&self) -> bool {
        self.reverse_enabled.load(Ordering::Acquire)
    }

    pub(crate) fn set_reverse_enabled(&self, enabled: bool) {
        self.reverse_enabled.store(enabled, Ordering::Release);
    }

    pub(crate) fn listen_port(&self) -> u32 {
        self.listen_port.load(Ordering::Acquire)
    }

    pub(crate) fn set_listen_port(&self, port: u32) {
        self.listen_port.store(port, Ordering::Release);
    }

    pub(crate) fn water_target_ms(&self) -> u32 {
        self.water_target_ms.load(Ordering::Acquire)
    }

    pub(crate) fn set_water_target_ms(&self, ms: u32) {
        self.water_target_ms.store(ms, Ordering::Release);
    }

    // ── 音频初始化状态（代次 + 状态打包） ──

    /// 当前音频初始化状态（供 UI/测试；不关心代次）。
    pub(crate) fn audio_state(&self) -> AudioInitState {
        unpack_audio_state(self.audio_state.load(Ordering::Acquire)).1
    }

    /// 一次性读取当前 `(代次, 状态)` 快照（同一原子量，不会撕裂）。
    pub(crate) fn audio_state_with_gen(&self) -> (u64, AudioInitState) {
        unpack_audio_state(self.audio_state.load(Ordering::Acquire))
    }

    /// 当前音频初始化代次（测试构造 `DecodeCtx` 时对齐当前代次）。
    #[cfg(test)]
    pub(crate) fn audio_init_generation(&self) -> u64 {
        unpack_audio_state(self.audio_state.load(Ordering::Acquire)).0
    }

    /// 该代次是否仍是当前音频初始化代次。
    pub(crate) fn is_audio_gen_current(&self, generation: u64) -> bool {
        unpack_audio_state(self.audio_state.load(Ordering::Acquire)).0 == generation
    }

    /// 开启一次音频初始化：在 `decode_thread` 锁内清空旧唤醒句柄槽位并
    /// 递增代次置 `Pending`，返回新代次。
    ///
    /// 清槽位与递增代次同在 `decode_thread` 锁内：与
    /// [`Self::set_decode_thread_if_gen`] 的“锁内校验代次 + 写句柄”互斥，
    /// 消除旧 worker 在代次检查通过后、新代次开启后才迟写旧句柄压过新
    /// worker 的窗口；新 worker spawn 失败时槽位保持为空。锁序只有
    /// `decode_thread` → 原子操作，不嵌套其他锁（`wake_decoder` 同样只取
    /// 该锁，无锁序倒置）。原子 CAS 循环保证与并发的
    /// `set_audio_state_if_gen`/`fail_audio_if_pending_gen` 互不撕裂；旧代次
    /// worker 之后的写入会因代次不匹配被拒绝。
    pub(crate) fn begin_audio_init(&self) -> u64 {
        let mut slot = self.decode_thread.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None;
        let mut current = self.audio_state.load(Ordering::Acquire);
        loop {
            let (current_gen, _) = unpack_audio_state(current);
            let next_gen = current_gen.wrapping_add(1);
            let next = pack_audio_state(next_gen, AudioInitState::Pending);
            match self.audio_state.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return next_gen,
                Err(actual) => current = actual,
            }
        }
    }

    /// 仅当当前代次等于 `generation` 时写入状态；代次过期返回 false 且不触碰状态。
    pub(crate) fn set_audio_state_if_gen(&self, generation: u64, state: AudioInitState) -> bool {
        let mut current = self.audio_state.load(Ordering::Acquire);
        loop {
            let (current_gen, _) = unpack_audio_state(current);
            if current_gen != generation {
                return false;
            }
            let next = pack_audio_state(generation, state);
            match self.audio_state.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// 精确代次 CAS：仅当打包值恰为 `(generation, Pending)` 时以单次
    /// `compare_exchange` 改为 `(generation, DeviceFailed)` 并返回 true。
    ///
    /// 任何不匹配（同代次已 `Ready`/失败，或代次已变——包括更新代次仍
    /// `Pending`）立即返回 false，不循环重试当前代次：调用方读到 Pending
    /// 后到 CAS 前若有新一代 `begin_audio_init` 开启，按当前代次重试会把
    /// 新代次误落为 `DeviceFailed` 并误报超时。
    pub(crate) fn fail_audio_if_pending_gen(&self, generation: u64) -> bool {
        self.audio_state
            .compare_exchange(
                pack_audio_state(generation, AudioInitState::Pending),
                pack_audio_state(generation, AudioInitState::DeviceFailed),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// 便捷包装（仅测试）：读取当前 `(代次, 状态)`，仅当状态为 `Pending` 时
    /// 对该代次调用 [`Self::fail_audio_if_pending_gen`]。生产路径（超时收尾
    /// `settle_audio_state`）必须使用带回读代次的精确 CAS，避免读取后新代次
    /// 开启时误杀。
    #[cfg(test)]
    pub(crate) fn fail_audio_if_pending(&self) -> bool {
        let (generation, state) = self.audio_state_with_gen();
        state == AudioInitState::Pending && self.fail_audio_if_pending_gen(generation)
    }

    /// 仅测试：保留当前代次，直接改写状态位（构造任意状态用于状态机测试）。
    #[cfg(test)]
    pub(crate) fn set_audio_state(&self, state: AudioInitState) {
        let mut current = self.audio_state.load(Ordering::Acquire);
        loop {
            let (current_gen, _) = unpack_audio_state(current);
            let next = pack_audio_state(current_gen, state);
            match self.audio_state.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) fn audio_stats(&self) -> &Arc<AudioStats> {
        &self.audio_stats
    }

    // ── 抖动缓冲 / 解码线程 ──

    pub(crate) fn jitter(&self) -> MutexGuard<'_, protocol::rtp::JitterBuffer> {
        self.jitter.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn wake_decoder(&self) {
        if let Some(t) = self
            .decode_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            t.unpark();
        }
    }

    /// 仅当前音频初始化代次的 worker 可写入唤醒句柄；过期 worker 不得覆盖
    /// 新 worker 的句柄。检查与写入同在 `decode_thread` 锁内，两个 worker
    /// 的写入串行化：后写入者若代次已过期会被拒绝。
    pub(crate) fn set_decode_thread_if_gen(&self, generation: u64, t: Thread) -> bool {
        let mut slot = self.decode_thread.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_audio_gen_current(generation) {
            return false;
        }
        *slot = Some(t);
        true
    }

    /// 仅测试：当前是否已登记解码线程唤醒句柄。
    #[cfg(test)]
    pub(crate) fn decode_thread_is_set(&self) -> bool {
        self.decode_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    // ── P2P 绑定 ──

    pub(crate) fn p2p(&self) -> P2pState {
        *self.p2p.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_p2p<R>(&self, f: impl FnOnce(&mut P2pState) -> R) -> R {
        let mut st = self.p2p.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut st)
    }

    /// 重建媒体时间线：清空抖动缓冲并唤醒解码线程。
    ///
    /// 调用方若持有 `p2p` 锁，遵循 `p2p → jitter/decode_thread` 锁序。
    fn reset_media_timeline(&self) {
        self.jitter().reset();
        self.wake_decoder();
    }

    /// 在 `p2p` 临界区内完成“清空绑定 + 代号递增 + 重置时间线”，返回新代号。
    fn clear_binding_locked(&self, st: &mut P2pState) -> u64 {
        let generation = st.generation.wrapping_add(1);
        *st = P2pState {
            generation,
            ..P2pState::default()
        };
        self.reset_media_timeline();
        generation
    }

    /// 释放锁后收尾：清理重试状态并按新代号停止旧反向发送器。
    fn finish_reset(&self, generation: u64) {
        self.clear_reverse_retry();
        self.stop_reverse_sender(generation);
    }

    /// 释放绑定：回到 READY，停反向发送，清空抖动缓冲。
    /// 控制面唯一的状态回退路径（超时 / 停止 / 引擎错误都走这里）。
    pub(crate) fn reset_to_ready(&self) {
        let generation = self.with_p2p(|st| self.clear_binding_locked(st));
        self.finish_reset(generation);
        // 会话边界：丢弃上一会话的电平/延迟/阶跃/解码快照与未消费的反向窗口
        crate::diag::reset_session_state(self);
    }

    /// 当前绑定仍是指定代号且会话仍在运行。
    ///
    /// `running` 与 `p2p` 在同一 `p2p` 临界区内读取：若先读原子再拿锁，
    /// 停止/复位可在两次读取之间发生，使旧代次的提交检查误通过。
    fn is_generation_current(&self, generation: u64) -> bool {
        self.with_p2p(|st| self.running() && st.is_busy() && st.generation == generation)
    }

    /// 同一设备 CONNECT 参数变更令牌桶（必须在 `p2p` 临界区内调用）。
    fn take_connect_change_token(&self, now: Instant) -> bool {
        self.connect_rate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_take(now)
    }

    /// 控制面超时：绑定设备 4.5 s 没有 CONNECT → 释放绑定、停止反向、回到 Ready。
    /// 只依据控制面保活判断（DTX 静音期间可能长时间没有 RTP）。
    pub(crate) fn check_peer_timeout(&self) -> bool {
        // 超时判定与清空在同一 `p2p` 临界区内完成：否则 CONNECT 刚好在两者
        // 之间刷新/重建的绑定会被随后的 reset 误清。
        let expired = self.with_p2p(|st| {
            if !st.is_busy() {
                return None;
            }
            let timed_out = st
                .last_connect
                .map(|t| t.elapsed() > Duration::from_millis(protocol::PEER_TIMEOUT_MS))
                .unwrap_or(true);
            timed_out.then(|| self.clear_binding_locked(st))
        });
        if let Some(generation) = expired {
            self.finish_reset(generation);
            // 会话边界：超时回到 Ready 同样复位上一会话的诊断态（此时已在 p2p 锁外）。
            crate::diag::reset_session_state(self);
            true
        } else {
            false
        }
    }

    // ── 反向配置 / 统计 ──

    pub(crate) fn take_reverse_stats(&self) -> capture::ReverseSnapshot {
        self.reverse_shared.take_stats()
    }

    // ── 日志闸门 ──

    pub(crate) fn should_log_control_reject(&self) -> bool {
        should_log(&self.reject_log)
    }

    fn should_log_control_event(&self) -> bool {
        should_log(&self.event_log)
    }

    // ── 反向发送器生命周期 ──

    /// 反向发送线程是否仍存活。槽位为 `Some` 不代表线程还在跑：
    /// 环回初始化失败、编码器创建失败、线程 panic 都会让线程退出而槽位不动。
    ///
    /// 锁中毒恢复：槽位里只有 `Option<InstalledSender>`，取回内部值继续判断，
    /// 与其它锁一致（若因中毒直接返回 false 会把仍有存活发送线程误判为死亡）。
    fn reverse_sender_alive(&self) -> bool {
        let slot = self
            .reverse
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|s| s.sender.is_alive()).unwrap_or(false)
    }

    /// 本次绑定应使用的反向 SSRC。
    /// 反向关闭（用户开关关闭或 `reverse_port == 0`）时返回 0，表示不启动反向发送。
    fn desired_reverse_ssrc(&self, reverse_port: u16) -> u32 {
        if reverse_port == 0 || !self.reverse_enabled() {
            return 0;
        }
        loop {
            let ssrc = capture::random_u32();
            if ssrc != 0 {
                return ssrc;
            }
        }
    }

    /// 把重启请求放进合并队列：只保留最新一条，串行执行，避免每次 CONNECT
    /// 都向阻塞线程池投递一个任务。入队时分配单调序号，供 worker 判断自己
    /// 是否仍是最新请求。
    fn schedule_reverse_restart(self: &Arc<Self>, mut req: ReverseRequest) {
        {
            let mut q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.next_seq = q.next_seq.wrapping_add(1);
            req.seq = q.next_seq;
            q.pending = Some(req);
            if q.worker_active {
                return;
            }
            q.worker_active = true;
        }
        let mut last_err = None;
        for _ in 0..2 {
            match self.spawn_reverse_restart_worker() {
                Ok(_) => return,
                Err(e) => last_err = Some(e),
            }
        }
        // 线程创建失败（极端资源耗尽）：清除活动标志但保留 latest pending 供
        // 保活发现“pending 存在但无 worker”后重新调度。pending 此时不再算
        // 在途重启（见 reverse_restart_pending_for），不会孤立地压制死线程检测
        // 或端点/参数变更后的重启。
        self.reverse
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .worker_active = false;
        if let Some(e) = last_err {
            logf!("[Reverse] 重启工作线程连续创建失败（{e}），留待后续 CONNECT 重新调度");
        }
    }

    /// 启动一个反向重启工作线程；测试注入失败以覆盖线程创建失败路径。
    fn spawn_reverse_restart_worker(
        self: &Arc<Self>,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        #[cfg(test)]
        if self.force_reverse_spawn_fail.load(Ordering::Relaxed) {
            return Err(std::io::Error::other(
                "induced reverse-restart spawn failure",
            ));
        }
        let this = Arc::clone(self);
        std::thread::Builder::new()
            .name("reverse-restart".into())
            .spawn(move || this.reverse_restart_worker())
    }

    /// 是否有针对该绑定（代号 + 目标参数完全一致）的重启请求正在排队或执行。
    /// 重启阻塞期间槽位被取空，保活不得据此把发送线程误判为已死并再入队。
    ///
    /// 只有工作线程确实活跃（`worker_active`）时 `pending` 才代表在途重启；
    /// 线程创建失败留下的 `pending` 是等待重新调度的孤立请求，必须视为
    /// “无在途重启”，否则保活会永久压制死线程检测与配置/端点变更重启。
    fn reverse_restart_pending_for(
        &self,
        generation: u64,
        src: SocketAddr,
        reverse_port: u16,
        ssrc: u32,
    ) -> bool {
        let q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
        let pending_in_flight = q.worker_active
            && q.pending
                .as_ref()
                .is_some_and(|r| reverse_request_matches(r, generation, src, reverse_port, ssrc));
        let active_in_flight = q
            .active
            .as_ref()
            .is_some_and(|r| reverse_request_matches(r, generation, src, reverse_port, ssrc));
        pending_in_flight || active_in_flight
    }

    /// 最新重启请求仍在队列里但已无工作线程处理（线程创建失败或 worker 提前
    /// 退出）：保活需要据此重新调度，避免请求被永久搁置。
    fn reverse_restart_orphan_for(
        &self,
        generation: u64,
        src: SocketAddr,
        reverse_port: u16,
        ssrc: u32,
    ) -> bool {
        let q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
        !q.worker_active
            && q.pending
                .as_ref()
                .is_some_and(|r| reverse_request_matches(r, generation, src, reverse_port, ssrc))
    }

    /// worker 完成重启后能否清除重试窗口：仅当本次不是死线程重试且队列里
    /// 没有更新请求（`pending` 为空）时才清除。调度序号在队列锁内单调递增，
    /// worker 取走本次请求后新入队的任何 `pending` 都比当前 `req` 更新（无论
    /// 同代号还是换代），必须保留它对应的重试窗口，否则会清掉重启期间保活
    /// 新设的 2 s 限制，随后立刻消费新请求做二次 stop+start（二次断音），新
    /// 线程秒退时还破坏最小重试间隔形成 1 Hz 抖动。
    fn should_clear_reverse_retry(&self, req: ReverseRequest) -> bool {
        if req.sender_dead {
            return false;
        }
        let q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.pending.is_none()
    }

    /// 合并队列的工作循环：当前任务完成后立刻取走期间到来的最新请求。
    fn reverse_restart_worker(&self) {
        loop {
            let req = {
                let mut q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
                match q.pending.take() {
                    Some(req) => {
                        q.active = Some(req);
                        self.reverse.restart_epoch.fetch_add(1, Ordering::Release);
                        req
                    }
                    None => {
                        q.worker_active = false;
                        return;
                    }
                }
            };
            // 单次重启处理 panic（例如发送器启动/停止内部展开）不能卡死队列：
            // 捕获后按 Stale 走统一的 active/epoch 收尾，保证 worker_active 与
            // active 归零、后续重启/保活仍可调度；锁中毒由各 lock 的
            // unwrap_or_else(into_inner) 恢复。
            let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.restart_reverse_sender(req)
            })) {
                Ok(outcome) => outcome,
                Err(_) => {
                    logf!("[Reverse] 重启处理异常，恢复队列状态");
                    RestartOutcome::Stale
                }
            };
            // 安装/停止完成后才清除 active：保活若在重启期间读到空槽位，
            // 只要 active 仍在就会抑制 sender_dead 误判。epoch 在锁内递增，
            // 让跨过收尾瞬间的槽位快照也被识别为“重启刚切换过”而保守抑制。
            {
                let mut q = self.reverse.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.active = None;
                self.reverse.restart_epoch.fetch_add(1, Ordering::Release);
            }
            match outcome {
                RestartOutcome::Started => {
                    // 只有非死线程重试且自己仍是最新请求时才立即清限流；死线程
                    // 重启要等它活过一个 CONNECT 周期后由保活路径清除（见
                    // handle_control）。有同代号/更晚 pending 时保留重试窗口。
                    if self.should_clear_reverse_retry(req) {
                        self.clear_reverse_retry_for(req.generation);
                    }
                    if self.should_log_control_event() {
                        if req.sender_dead {
                            logf!(
                                "[P2P] 反向发送线程已退出，已重启：ssrc={:#010x} port={}",
                                req.ssrc,
                                req.reverse_port
                            );
                        } else {
                            logf!(
                                "[P2P] 反向发送更新：ssrc={:#010x} port={}",
                                req.ssrc,
                                req.reverse_port
                            );
                        }
                    }
                }
                RestartOutcome::Stopped => {
                    if self.should_log_control_event() {
                        logf!(
                            "[P2P] 反向发送更新：ssrc={:#010x} port={}",
                            req.ssrc,
                            req.reverse_port
                        );
                    }
                }
                RestartOutcome::Stale => {}
            }
        }
    }

    /// 按请求安装/停止反向发送器。调用方必须持有 `reverse.restart`。
    ///
    /// 拿锁后先用完整的 `(generation, 源端点, reverse_port, reverse_ssrc)`
    /// 复核请求仍属于当前绑定；过期请求直接返回，**不得触碰**当前发送器槽位。
    /// 只有有效请求才会停旧并安装新；启动前后各复核一次，覆盖启动期间被停止/
    /// 换代/改写参数的窗口。
    fn restart_reverse_sender(&self, req: ReverseRequest) -> RestartOutcome {
        // 中毒恢复：槽里只有 Option<InstalledSender>，取回内部值继续操作；
        // 若因中毒直接跳过，旧发送线程会继续跑而日志一无所知。
        let serial = self
            .reverse
            .restart
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 测试注入：持 restart 锁后、改动槽位前 panic，验证 worker 捕获后
        // 队列 active/worker_active 归零且可继续处理后续请求。
        #[cfg(test)]
        if self
            .force_restart_worker_panic
            .swap(false, Ordering::Relaxed)
        {
            panic!("induced reverse restart worker panic");
        }
        let plan = plan_reverse_restart(self.running(), &self.p2p(), req);
        if plan == ReversePlan::Ignore {
            return RestartOutcome::Stale;
        }
        self.stop_reverse_sender_under(&serial, true, None);
        let ReversePlan::Start(target) = plan else {
            return RestartOutcome::Stopped;
        };
        // 先等此前异步 stop 的旧线程退出，再安装新线程：旧线程可能卡在
        // WASAPI 初始化，不等就会与新采集线程短暂并存。
        self.wait_detached_reverse_senders();
        // 等待期间绑定可能已被释放/换代/改参数：安装前再复核一次。
        if plan_reverse_restart(self.running(), &self.p2p(), req) != plan {
            return RestartOutcome::Stale;
        }
        // 测试只验证控制面与队列，不启动真实 WASAPI 反向采集线程。
        #[cfg(test)]
        if self.disable_reverse_capture.load(Ordering::Relaxed) {
            return RestartOutcome::Started;
        }
        let sender =
            capture::ReverseSender::start(target, req.ssrc, Arc::clone(&self.reverse_shared));
        // start() 返回后仍需复核（启动期间可能发生停止/新会话）。过期时丢弃刚
        // 启动的线程，由随后排队的有效请求重新安装。
        if plan_reverse_restart(self.running(), &self.p2p(), req) != plan {
            self.spawn_sender_join_async(sender, &self.reverse.detached);
            return RestartOutcome::Stale;
        }
        *self
            .reverse
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(InstalledSender {
            sender,
            generation: req.generation,
        });
        RestartOutcome::Started
    }

    /// 停止反向发送器（`stop()` 的 `join` 在槽位锁之外完成）。
    ///
    /// UI 停止（`reset_to_ready`）与控制面超时路径**不能等待 join**：发送线程
    /// 的启动段是裸 WASAPI COM + 环回端点初始化，驱动/音频服务挂起时没有上限
    /// （输出侧 `start_audio` 已用 2.5 s 上限处理同类问题）。这里把 `stop()`
    /// 整体移到后台线程：它会先置取消标志，正常线程在 10+20 ms 内退出；挂起时
    /// 调用方立即返回，UI 不再假死。所有共享状态都是 Arc/Atomic，先行返回安全。
    /// （restart 路径仍同步 join，见 [`Self::stop_reverse_sender_under`]。）
    ///
    /// 若 restart 正持锁同步 join 旧线程，**不能阻塞等锁**（那正是 UI 在
    /// “驱动挂起、restart 等 join”时冻结的场景）：提高停止阈值并交给后台
    /// 收尾线程，等 restart 释放锁后只停掉代号低于阈值的旧发送器。
    fn stop_reverse_sender(&self, stop_generation: u64) {
        self.reverse
            .stop_before_generation
            .fetch_max(stop_generation, Ordering::AcqRel);
        match self.reverse.restart.try_lock() {
            Ok(serial) => self.stop_reverse_sender_under(&serial, false, Some(stop_generation)),
            Err(TryLockError::Poisoned(e)) => {
                let serial = e.into_inner();
                self.stop_reverse_sender_under(&serial, false, Some(stop_generation));
            }
            Err(TryLockError::WouldBlock) => self.spawn_stop_after_restart(),
        }
    }

    /// restart 持锁期间收到的 UI 停止请求：在锁释放后补一次异步 stop。
    ///
    /// 收尾线程只取走代号**小于停止阈值**的发送器：新会话随后安装的发送器
    /// 代号更高，不会被误杀；旧 restart 即使越过检查点把旧代号的发送器装进
    /// 槽位，也会在这里被精确回收。join 在锁外完成，不阻塞后续 restart。
    fn spawn_stop_after_restart(&self) {
        // 线程创建失败（极端资源耗尽）重试一次；仍失败则走进程内兜底：
        // restart 锁空闲时立即取出阈值以下的旧发送器并 drop（非阻塞取消）；
        // 仍被 restart 持锁时只能留日志，等下一次 restart 同步停止。
        let mut last_err = None;
        for _ in 0..2 {
            let restart = Arc::clone(&self.reverse.restart);
            let sender = Arc::clone(&self.reverse.sender);
            let detached = Arc::clone(&self.reverse.detached);
            let threshold = Arc::clone(&self.reverse.stop_before_generation);
            let spawned = std::thread::Builder::new()
                .name("reverse-stop-late".into())
                .spawn(move || {
                    let _serial = restart.lock().unwrap_or_else(|e| e.into_inner());
                    let stop_generation = threshold.load(Ordering::Acquire);
                    let old = take_installed_sender(
                        &mut sender.lock().unwrap_or_else(|e| e.into_inner()),
                        Some(stop_generation),
                    );
                    if let Some(old) = old {
                        // 登记必须在 restart 锁内完成：否则排队中的新 restart
                        // 可能在“取走 sender”与“入表”之间拿到锁，看到空表
                        // 就直接安装新线程，旧/新发送线程就会并存。
                        // join 本身在 spawn 出的后台线程里，不阻塞这把锁。
                        spawn_sender_join(old, &detached);
                    }
                });
            match spawned {
                Ok(_) => return,
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            if self.try_stop_after_restart() {
                logf!(
                    "[Reverse] 延迟停止线程连续创建失败（{e}），已直接取出旧发送器取消（不 join）"
                );
            } else {
                logf!(
                    "[Reverse] 延迟停止线程连续创建失败（{e}），restart 仍持锁：极端资源耗尽下旧发送器将延迟到下次 restart 同步停止"
                );
            }
        }
    }

    /// 延迟停止线程创建失败的兜底：restart 锁此刻空闲则在同一锁保护下
    /// 取出阈值以下的旧发送器并 drop（Drop 只置取消标志并 detach 句柄，
    /// 不 join、不阻塞调用线程）；锁仍被占用返回 false，留待下次 restart。
    fn try_stop_after_restart(&self) -> bool {
        let serial = match self.reverse.restart.try_lock() {
            Ok(serial) => serial,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        let stop_generation = self.reverse.stop_before_generation.load(Ordering::Acquire);
        let old = take_installed_sender(
            &mut self
                .reverse
                .sender
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            Some(stop_generation),
        );
        drop(serial);
        drop(old);
        true
    }

    /// 等待此前异步 stop 的旧发送线程退出（最多 2.5 s，对齐 `start_audio`）。
    ///
    /// 调用方必须持有 `reverse.restart`，因此不会与新的异步 stop 并发入表。
    /// 超时说明旧线程仍卡在驱动/音频服务初始化：它的取消标志已置，一旦进入
    /// 发送循环就会自行退出。此时记日志放行新线程，句柄 detach。
    fn wait_detached_reverse_senders(&self) {
        let pending: Vec<_> = std::mem::take(
            &mut *self
                .reverse
                .detached
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if pending.is_empty() {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(2500);
        let mut timed_out = false;
        for handle in pending {
            while !handle.is_finished() {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
        if timed_out {
            logf!("[Reverse] 旧发送线程 2.5 s 内未退出，先启动新线程（取消标志已置）");
        }
    }

    /// 取出槽位并 `stop()`。调用方必须已持有 `reverse.restart`
    /// （维持“同一时刻只有一个发送线程”的不变量），但**不得**同时持有槽位锁：
    /// `stop()` 会 `join` 发送线程，而该线程的启动阶段（`CoInitializeEx` +
    /// 新建环回端点 + 新建 Opus 编码器）可长达数百毫秒。持有槽位锁做 join 会：
    /// - 阻塞持有唯一 UDP socket 的 async 接收任务（期间不读数据报）；
    /// - 阻塞 UI 线程（`reset_to_ready` 路径），整个窗口冻结；
    /// - 把每次 keepalive 都要抢同一把锁的 `reverse_sender_alive()` 一起串住。
    ///
    /// `wait` 为 true 时同步 join（restart 路径，已在工作线程里，且必须等旧
    /// 线程释放环回端点后才能安装新线程）；false 时交给后台线程 join。
    /// `below` 为 `Some(g)` 时只停止代号小于 `g` 的旧发送器（UI 停止路径），
    /// `None` 表示无条件替换槽位（restart 路径）。
    fn stop_reverse_sender_under(
        &self,
        _serial: &MutexGuard<'_, ()>,
        wait: bool,
        below: Option<u64>,
    ) {
        // 临时守卫在语句结束即释放，`stop()` 在锁外执行。
        let old = take_installed_sender(
            &mut self
                .reverse
                .sender
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            below,
        );
        let Some(old) = old else {
            return;
        };
        if wait {
            old.stop();
            return;
        }
        // 后台 join，并登记句柄供 restart 同步等待（见 `wait_detached_reverse_senders`）。
        // 后台线程创建失败时绝不退回同步 join：直接 drop 置取消标志
        // （ReverseSender::Drop 不 join），调用线程（UI/接收路径）立即返回。
        self.spawn_sender_join_async(old, &self.reverse.detached);
    }

    /// 测试注入包装：后台 join 线程创建失败时直接取消旧发送器（drop），
    /// 绝不在调用线程同步 `stop()`。
    fn spawn_sender_join_async(
        &self,
        old: capture::ReverseSender,
        detached: &Mutex<Vec<std::thread::JoinHandle<()>>>,
    ) {
        #[cfg(test)]
        if self.force_sender_join_spawn_fail.load(Ordering::Relaxed) {
            logf!(
                "[Reverse] 停止线程创建失败（induced reverse-stop spawn failure），直接取消旧发送器（不 join）"
            );
            drop(old);
            return;
        }
        spawn_sender_join(old, detached);
    }

    fn reverse_retry_at_for(&self, generation: u64) -> Option<Instant> {
        self.reverse
            .retry_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .and_then(|(g, at)| (g == generation).then_some(at))
    }

    fn set_reverse_retry_at(&self, generation: u64, at: Instant) {
        *self
            .reverse
            .retry_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((generation, at));
    }

    fn clear_reverse_retry_for(&self, generation: u64) {
        let mut retry = self
            .reverse
            .retry_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if retry.is_some_and(|(g, _)| g == generation) {
            *retry = None;
        }
    }

    fn clear_reverse_retry(&self) {
        *self
            .reverse
            .retry_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    // ── 控制包处理 ──

    /// 发送 CONNECT_ACK（10 字节负载：reverse_ssrc + PT + frame_ms + forward_ssrc）。
    /// 复用监听 socket 发送：ACK 源端口恒为服务端口，便于对端归属判断。
    async fn send_connect_ack(
        &self,
        socket: &tokio::net::UdpSocket,
        src_addr: &SocketAddr,
        reverse_ssrc: u32,
        forward_ssrc: u32,
    ) {
        let payload = protocol::ConnectAckPayload {
            reverse_ssrc,
            forward_ssrc,
            ..protocol::ConnectAckPayload::default()
        }
        .encode();
        let packet = protocol::build_control(protocol::TYPE_CONNECT_ACK, &self.device_id, &payload);
        let _ = socket.send_to(&packet, src_addr).await;
    }

    /// 处理一条控制消息。
    ///
    /// 校验顺序（规范 5.7 第 5–7 步）：类型 → 负载布局 → 绑定关系。
    /// 任何一步失败都静默丢弃：控制面不回显错误，也不修改绑定状态。
    ///
    /// 绑定校验、参数变更限流、状态写入与时间线重置在同一个 `p2p` 临界区内
    /// 原子完成；发送 ACK 前再次确认提交的代号仍有效且仍在运行，避免 UI 停止/
    /// 快速重启与接收任务交错时旧流 CONNECT 覆盖新会话或对已失效绑定回 ACK。
    pub(crate) async fn handle_control(
        self: &Arc<Self>,
        header: &protocol::ControlHeader,
        payload: &[u8],
        src_addr: &SocketAddr,
        socket: &tokio::net::UdpSocket,
    ) {
        // 0（已废弃）与 5..=255（保留）都不是本端要处理的消息
        if !self.running()
            || !is_valid_control_header(header)
            || header.msg_type != protocol::TYPE_CONNECT
        {
            return;
        }
        // 非单播/未指定/广播源既不是合法对端，也会让反向目标指向非单播地址。
        if !is_valid_peer_source(src_addr) {
            if self.should_log_control_reject() {
                logf!("[P2P] CONNECT 源地址非法（{src_addr}），丢弃");
            }
            return;
        }

        let Some(cfg) = protocol::ConnectPayload::decode(payload) else {
            if self.should_log_control_reject() {
                logf!("[P2P] CONNECT 负载长度非法（{} 字节），丢弃", payload.len());
            }
            return;
        };
        if let Err(reason) = cfg.validate() {
            if self.should_log_control_reject() {
                logf!("[P2P] CONNECT 参数非法（{reason}），丢弃");
            }
            return;
        }
        let now = Instant::now();
        let new_config = capture::OpusReverseConfig::from(&cfg);
        // 槽位存活状态在其他锁下读取；在 p2p 临界区外先取快照，避免反向锁序。
        // 先读重启纪元再读槽位：若两者之间/提交判断前重启开始或收尾，纪元会变化，
        // 保活按“重启中”保守处理，避免把刚切换的槽位误判为死亡。
        let sender_epoch = self.reverse.restart_epoch.load(Ordering::Acquire);
        let sender_alive = self.reverse_sender_alive();

        let decision = self.with_p2p(|st| {
            if !self.running() {
                return ControlDecision::SilentDrop;
            }
            let same_device = st.is_busy() && st.device_id == header.device_id;

            // v3 device_id 是公开标识，不是认证凭据。绑定期间固定完整源端点；
            // 未认证的地址/端口变化不能迁移绑定或刷新保活。合法网络切换需等待超时后重连。
            if same_device && !is_bound_peer_source(st, header.device_id, *src_addr) {
                return ControlDecision::EndpointMismatch;
            }

            // ── 已被其它设备占用：静默忽略，不回 ACK ──
            // 注意：反向编码器配置的更新必须放在这道门之后。否则同网段任意主机
            // 发一个参数合法的 CONNECT 就能改写当前会话的反向编码参数（码率/DTX/FEC），
            // 属于最小权限缺陷（规范 5.7 第 7 步要求先校验绑定关系）。
            if st.is_busy() && !same_device {
                return ControlDecision::SilentDrop;
            }

            if !st.is_busy() {
                // ── 建立绑定 ──
                // 新绑定视为一次参数变更，消耗令牌桶配额（避免 Stop→Start 抖动刷绑定）。
                if !self.take_connect_change_token(now) {
                    return ControlDecision::RateLimited;
                }
                let reverse_ssrc = self.desired_reverse_ssrc(cfg.reverse_port);
                let generation = st.generation.wrapping_add(1);
                *st = P2pState {
                    state: DEVICE_BUSY,
                    device_id: header.device_id,
                    addr: Some(*src_addr),
                    forward_ssrc: cfg.forward_ssrc,
                    reverse_ssrc,
                    reverse_port: cfg.reverse_port,
                    last_connect: Some(now),
                    generation,
                    reverse_config: Some(new_config),
                };
                // 新会话：抖动缓冲与解码器状态在绑定提交的同一临界区内重建。
                self.reset_media_timeline();
                return ControlDecision::Accepted(ControlOutcome {
                    generation,
                    forward_ssrc: cfg.forward_ssrc,
                    reverse_ssrc,
                    new_binding: true,
                    new_session: true,
                    // 反向关闭时新绑定不需要启动线程；旧发送器已由 reset 路径
                    // 按代号阈值停止，迟到的收尾线程也只会回收旧代号。
                    reverse_request: (reverse_ssrc != 0).then_some(ReverseRequest {
                        generation,
                        src: *src_addr,
                        reverse_port: cfg.reverse_port,
                        ssrc: reverse_ssrc,
                        sender_dead: false,
                        seq: 0,
                    }),
                    set_retry: false,
                    clear_retry: false,
                });
            }

            // ── 同一设备的周期 CONNECT（保活 / 参数同步）──
            // forward_ssrc 变化表示新会话：必须重置抖动缓冲/解码器并换反向 SSRC
            let new_session = st.forward_ssrc != cfg.forward_ssrc;
            let want_reverse = cfg.reverse_port != 0 && self.reverse_enabled();
            let reverse_stale = new_session
                || st.reverse_port != cfg.reverse_port
                || (st.reverse_ssrc != 0) != want_reverse;
            let config_changed = st.reverse_config != Some(new_config);
            // 只有真正改写绑定/编码器状态才消耗令牌；每秒保活不占配额。
            if (reverse_stale || config_changed) && !self.take_connect_change_token(now) {
                return ControlDecision::RateLimited;
            }
            // 槽位里还有 ReverseSender 但线程已经结束：必须重启，否则保活一直显示健康。
            // 这种情况不换 SSRC（换号会让 Android 无谓地重建解码器/播放缓冲）。
            // 但合并在途重启会临时取空槽位：若有针对当前绑定的请求正在排队/执行，
            // 空槽位是预期中间态而不是线程死亡，不得再入队一次重启/设重试窗口。
            let restart_pending = self.reverse_restart_pending_for(
                st.generation,
                *src_addr,
                st.reverse_port,
                st.reverse_ssrc,
            );
            // 有 pending 但没有 worker（线程创建失败/worker 提前退出）不是
            // 在途重启，而是必须由本次保活重新调度的孤立请求。
            let restart_orphan = self.reverse_restart_orphan_for(
                st.generation,
                *src_addr,
                st.reverse_port,
                st.reverse_ssrc,
            );
            let restart_raced = self.reverse.restart_epoch.load(Ordering::Acquire) != sender_epoch;
            let sender_dead = want_reverse
                && st.reverse_ssrc != 0
                && !sender_alive
                && !restart_pending
                && !restart_raced;
            let need_restart = restart_orphan
                || should_restart_reverse(
                    reverse_stale,
                    sender_dead,
                    self.reverse_retry_at_for(st.generation),
                    now,
                    REVERSE_RETRY_MIN,
                );

            let generation = if reverse_stale {
                st.generation = st.generation.wrapping_add(1);
                st.generation
            } else {
                st.generation
            };
            let reverse_ssrc = if reverse_stale {
                self.desired_reverse_ssrc(cfg.reverse_port)
            } else {
                st.reverse_ssrc
            };

            st.addr = Some(*src_addr);
            st.forward_ssrc = cfg.forward_ssrc;
            st.reverse_ssrc = reverse_ssrc;
            st.reverse_port = cfg.reverse_port;
            st.last_connect = Some(now);
            st.reverse_config = Some(new_config);
            if new_session {
                self.reset_media_timeline();
            }

            ControlDecision::Accepted(ControlOutcome {
                generation,
                forward_ssrc: cfg.forward_ssrc,
                reverse_ssrc,
                new_binding: false,
                new_session,
                reverse_request: need_restart.then_some(ReverseRequest {
                    generation,
                    src: *src_addr,
                    reverse_port: cfg.reverse_port,
                    ssrc: reverse_ssrc,
                    sender_dead,
                    seq: 0,
                }),
                set_retry: need_restart && sender_dead,
                // 只在线程活过一个完整 CONNECT 周期后清除限流，避免“刚重启就退出”
                // 的线程把 1 Hz 重试重新放开；有在途重启时也不得清除（保留它
                // 可能设置的重试窗口）。
                clear_retry: !need_restart && !sender_dead && sender_alive && !restart_pending,
            })
        });

        let outcome = match decision {
            ControlDecision::SilentDrop => return,
            ControlDecision::EndpointMismatch => {
                if self.should_log_control_reject() {
                    logf!("[P2P] 已绑定设备从新端点发起 CONNECT，拒绝未认证的端点迁移");
                }
                return;
            }
            ControlDecision::RateLimited => {
                if self.should_log_control_reject() {
                    logf!("[P2P] CONNECT 参数变更过于频繁，丢弃（令牌桶限流）");
                }
                return;
            }
            ControlDecision::Accepted(outcome) => outcome,
        };

        // 提交后先复核：UI 可能在临界区外刚刚停止/复位并递增了代号。
        if !self.is_generation_current(outcome.generation) {
            return;
        }
        // 新绑定 / forward_ssrc 变化是新会话边界（含超时后重连）：复位上一会话的诊断态。
        // 已在 p2p 临界区外；`reset_session_state` 内的快照发布/阶跃复位均线程安全。
        if outcome.new_session {
            crate::diag::reset_session_state(self);
        }
        // 反向编码器配置只描述 Windows → Android；内容相同则不下发（避免每秒重置编码器）
        self.reverse_shared.update_config(new_config);

        if outcome.new_binding {
            if self.should_log_control_event() {
                logf!(
                    "[P2P] 手机端 {} 已绑定（forward_ssrc={:#010x} reverse_ssrc={:#010x} reverse_port={}）",
                    src_addr.ip(),
                    outcome.forward_ssrc,
                    outcome.reverse_ssrc,
                    cfg.reverse_port
                );
            }
        } else if outcome.new_session && self.should_log_control_event() {
            logf!("[P2P] forward_ssrc 变化 → 新会话，已重置抖动缓冲");
        }

        // 先入队再设重试窗口：避免 worker 在“设窗口后、入队前”处理旧请求收尾
        // 时把刚设置的新窗口误清（新请求尚未进入队列可见）。
        if let Some(req) = outcome.reverse_request {
            // 合并队列 + 串行锁；不再每次 CONNECT 一个 spawn_blocking。
            self.schedule_reverse_restart(req);
        }
        if outcome.set_retry {
            self.set_reverse_retry_at(outcome.generation, now);
        } else if outcome.clear_retry {
            self.clear_reverse_retry_for(outcome.generation);
        }

        // 发送 ACK 前确认提交的 generation 仍有效且仍运行；否则绑定已失效，不回 ACK。
        if !self.is_generation_current(outcome.generation) {
            return;
        }
        self.send_connect_ack(socket, src_addr, outcome.reverse_ssrc, outcome.forward_ssrc)
            .await;
    }
}

fn should_log(gate: &Mutex<Option<Instant>>) -> bool {
    // 中毒恢复与 p2p 锁一致：闸门里只有 Instant，没有需要保持的不变量；
    // 因中毒而静默不记日志反而会丢掉现场证据。
    let mut last = gate.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if last
        .map(|t| now.duration_since(t) >= Duration::from_secs(1))
        .unwrap_or(true)
    {
        *last = Some(now);
        return true;
    }
    false
}

/// 反向目标地址：IPv6 link-local 必须保留 scope_id，否则 `send_to` 直接失败
/// （表现为正向有声、反向无声）。`SocketAddr::new` 会丢掉 scope_id。
fn reverse_target(src: &SocketAddr, port: u16) -> SocketAddr {
    match src {
        SocketAddr::V4(_) => SocketAddr::new(src.ip(), port),
        SocketAddr::V6(v6) => SocketAddr::V6(std::net::SocketAddrV6::new(
            *v6.ip(),
            port,
            v6.flowinfo(),
            v6.scope_id(),
        )),
    }
}

/// 在后台线程 join 一个已出槽的发送器，并把句柄登记到 `detached`。
///
/// `restart` 的同步路径在安装新线程前等待这些句柄，保证旧采集线程（可能
/// 仍卡在 WASAPI 初始化）不会与新线程并存。登记与 `stop()` 调用都在
/// `reverse.restart` 之外，不会形成新的锁序。
///
/// 线程创建失败时**不得**退回同步 join（`stop()` 最长阻塞 2.5 s）：直接
/// drop `ReverseSender`，其 `Drop` 只置取消标志并 detach 线程句柄（不 join），
/// 发送线程会在 ≤ 约 10 ms 发送循环内或卡住的初始化返回后自行退出。
fn spawn_sender_join(
    old: capture::ReverseSender,
    detached: &Mutex<Vec<std::thread::JoinHandle<()>>>,
) {
    let slot = Arc::new(Mutex::new(Some(old)));
    let background = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("reverse-stop".into())
        .spawn(move || {
            let sender = background.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(sender) = sender {
                sender.stop();
            }
        });
    match spawned {
        Ok(handle) => detached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle),
        Err(e) => {
            logf!(
                "[Reverse] 停止线程创建失败（{e}），直接取消旧发送器（Drop 置取消标志并分离句柄，不 join）"
            );
            // 显式取出并 drop 触发 ReverseSender::Drop；后台线程未创建，锁无竞争。
            let sender = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(sender);
        }
    }
}

/// 重启请求在拿锁后是否仍属于当前绑定，以及应停止还是启动发送器。
///
/// 排队/等待期间，会话可能被停止、超时释放，或者绑定已被更晚的 CONNECT
/// 改成另一组地址/端口/SSRC/代号。只有请求的完整参数与当前绑定逐项一致且
/// 仍在运行才算有效；过期请求返回 `Ignore`，调用方**不得**再触碰发送器槽位。
fn plan_reverse_restart(running: bool, peer: &P2pState, req: ReverseRequest) -> ReversePlan {
    let still_current = running
        && peer.is_busy()
        && peer.generation == req.generation
        && peer.addr == Some(req.src)
        && peer.reverse_port == req.reverse_port
        && peer.reverse_ssrc == req.ssrc;
    if !still_current {
        return ReversePlan::Ignore;
    }
    if req.ssrc != 0 && req.reverse_port != 0 {
        ReversePlan::Start(reverse_target(&req.src, req.reverse_port))
    } else {
        // 反向被关闭/端口归零：有效请求只负责停掉旧发送器。
        ReversePlan::Stop
    }
}

/// 迟到的停止收尾是否应回收该代号的发送器：`below` 为 `Some(g)` 时只回收
/// 代号 `< g` 的旧发送器，新会话安装的更高代号不能被误杀。
fn should_stop_sender(installed_generation: u64, below: Option<u64>) -> bool {
    below.is_none_or(|threshold| installed_generation < threshold)
}

/// 从槽位取出发送器：`below` 为 `Some(g)` 时只取代号 `< g` 的旧发送器。
fn take_installed_sender(
    slot: &mut Option<InstalledSender>,
    below: Option<u64>,
) -> Option<capture::ReverseSender> {
    let should_take = slot
        .as_ref()
        .is_some_and(|installed| should_stop_sender(installed.generation, below));
    if should_take {
        slot.take().map(|installed| installed.sender)
    } else {
        None
    }
}

/// 死发送线程的最小重试间隔。
const REVERSE_RETRY_MIN: Duration = Duration::from_secs(2);

fn should_restart_reverse(
    reverse_stale: bool,
    sender_dead: bool,
    last_retry: Option<Instant>,
    now: Instant,
    min_interval: Duration,
) -> bool {
    if reverse_stale {
        true
    } else if !sender_dead {
        false
    } else {
        last_retry.is_none_or(|t| now.saturating_duration_since(t) >= min_interval)
    }
}
