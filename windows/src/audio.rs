// 无锁 PCM 环 + cpal 输出回调
//
// v3 的时钟模型只有一条规则：**声卡是唯一音频时钟**。因此本模块只做四件事：
//   1. 提供一个无锁 SPSC 环，解码线程写、音频回调读；
//   2. 在回调里统计"真正交给声卡的帧数"（`played_frames`）与声卡自报的
//      "本批写入后 → 实际发声"延迟（`device_latency`，写入后口径）——水位口径的一部分；
//   3. 把 48 kHz 媒体流按设备采样率做相位连续重采样，比率可被解码线程
//      在 ±0.5% 内微调（漂移校正的**唯一手段**，见 `set_ratio_adjust`）；
//   4. 把"还剩多少毫秒没播"如实报出来（`filled_frames`），供调度与控制器用。
//
// 重采样是多相 FIR，算法与 Windows 采集端、Android 共用
// `protocol/resampler.rs`：两点线性插值的幅度响应是 |cos(ω/2)|，相位扫到
// 半个样本时 12 kHz 掉 3 dB、24 kHz 全陷；而比率微调一启动相位就一直在扫。
// 多相 FIR 的误差只取决于相位表密度，与比率无关，也不存在"比率恰好为 1
// 就直通"的特例。
//
// 常规水位只由比率这一条连续量控制：**不做**离散丢样/插样。环满时
// `Ring::push_latest` 丢弃未播旧数据与阶跃吸收裁剪属于防御/会话层机制
// （在 `DECODE_LIMIT_MS` 门控下正常播放不可达）。
use crate::protocol::resampler::Resampler;
use crate::{defer_logf, logf};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

/// 输出流初始化的总预算：包括设备枚举、配置查询、构建与请求开始播放。
const AUDIO_INIT_TIMEOUT: Duration = Duration::from_millis(2500);
const AUDIO_INIT_TIMEOUT_MSG: &str = "音频初始化超时（设备无响应）";
/// `Drop` 回收旧输出流线程时的轮询间隔。
const AUDIO_JOIN_POLL: Duration = Duration::from_millis(5);

/// cpal 的 WASAPI `Stream::now()` 和回调时间戳都以 QPC 为基准。开流后、
/// play 前把它与本地 `Instant` 配对，重建流时也不会把时刻重置到旧流的起点。
#[derive(Clone, Copy)]
struct ClockAnchor {
    stream_ns: u64,
    local: Instant,
}

impl ClockAnchor {
    fn to_local(self, stream_ns: u64) -> Option<Instant> {
        match stream_ns.checked_sub(self.stream_ns) {
            Some(delta) => self.local.checked_add(Duration::from_nanos(delta)),
            None => self
                .local
                .checked_sub(Duration::from_nanos(self.stream_ns - stream_ns)),
        }
    }
}

/// 回调写入本批后的设备在途帧数。cpal 的 `playback - callback` 只含写入前
/// 队列与引擎延迟；先把它换算为设备帧，再精确加上本批，避免帧→微秒→帧
/// 两次截断吃掉已经写入的一帧。异常时间戳仍按原先的一秒上限钳位。
fn in_flight_latency_frames(pre_write: Duration, need_frames: usize, device_rate: u32) -> u64 {
    let rate = device_rate.max(1) as u128;
    let pre_frames = pre_write.as_nanos() * rate / 1_000_000_000;
    (pre_frames + need_frames as u128).min(rate) as u64
}

/// 设备时钟采样按“本批写入后”口径换算：`playback_ns` 是写入前批次起点对应的
/// 设备时间，加上本批 `need_frames` 在设备速率下的纳秒时长，得到本批写入后
/// 累计帧 `total` 对应的设备时刻。用 u128 整数换算避免浮点累积误差，并饱和到 u64。
fn post_write_clock_ns(playback_ns: u64, need_frames: usize, device_rate: u32) -> u64 {
    let rate = device_rate.max(1) as u128;
    let batch_ns =
        ((need_frames as u128).saturating_mul(1_000_000_000) / rate).min(u64::MAX as u128) as u64;
    playback_ns.saturating_add(batch_ns)
}

/// 回调整批写入后，本回调应计入欠载的帧数。
/// 空闲/预缓冲/停止时解码线程不写环，回调整批补静音不是欠载。
#[inline]
fn underrun_frames(filled: usize, need_frames: usize, playback_active: bool) -> u64 {
    if playback_active && filled < need_frames {
        (need_frames - filled) as u64
    } else {
        0
    }
}

/// 成对发布设备时钟采样（seqlock：序号奇数期间写入，偶数稳定）。
#[inline]
fn publish_clock_sample(
    seq: &AtomicU64,
    frames_field: &AtomicU64,
    ns_field: &AtomicU64,
    frames: u64,
    ns: u64,
) {
    seq.fetch_add(1, Ordering::Relaxed);
    // 若读侧的 Relaxed 字段读看到了新数据，下面这道 fence 与读侧 Acquire
    // fence 同步，保证已置奇的序号对读侧最后一次校验可见。
    fence(Ordering::Release);
    ns_field.store(ns, Ordering::Relaxed);
    frames_field.store(frames, Ordering::Relaxed);
    // 读侧首次 Acquire 读到本代偶数时，也必须能看到本代完整字段。
    seq.fetch_add(1, Ordering::Release);
}

/// 读取一致的 `(设备帧, QPC 纳秒)` 快照。
///
/// 写者是单线程音频回调且写入区只有两次存储；读侧有界重试，遇到正在写的
/// 瞬间（被抢占的回调）宁可跳过本次前馈，也不把两代数据拼成假观测量。
fn read_clock_sample(
    seq: &AtomicU64,
    frames_field: &AtomicU64,
    ns_field: &AtomicU64,
) -> Option<(u64, u64)> {
    for _ in 0..8 {
        let s1 = seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let ns = ns_field.load(Ordering::Relaxed);
        let frames = frames_field.load(Ordering::Relaxed);
        // 与写侧置奇后的 Release fence 经字段读写配对；只要读到更新的一代
        // 字段，随后读取的序号就不会仍是 s1，避免在弱内存序下接受撕裂数据。
        fence(Ordering::Acquire);
        if seq.load(Ordering::Relaxed) != s1 {
            continue;
        }
        return (ns != 0 && ns != u64::MAX).then_some((frames, ns));
    }
    None
}

// ═══════════════════════════════════════════════════════════════════
// 无锁 SPSC 环形缓冲
// 音频回调线程绝不能等待互斥锁（优先级反转 → 欠载爆音）。
// 单生产者（解码线程）写 head，单消费者（音频回调）写 tail，
// 元素用 AtomicU32 承载 f32 位模式，全部走安全 API，无需 unsafe。
//
// 所有权不变量：`head` 只由生产者推进，`tail` 只由消费者推进。
// 生产者只能通过 `flush_to` 请求丢弃；消费者在回调开头落地。
// ═══════════════════════════════════════════════════════════════════

/// 位置只用低位，保留高位空间给挂起标记：有效位置永远不会撞上 `FLUSH_NONE`。
/// 即使 32 位进程运行到位置回绕，队列长度也仍按同一模数计算。
const POS_MASK: usize = usize::MAX >> 1;
const FLUSH_NONE: usize = usize::MAX;

#[inline]
fn advance_position(pos: usize, count: usize) -> usize {
    pos.wrapping_add(count) & POS_MASK
}

#[inline]
fn position_distance(from: usize, to: usize) -> usize {
    to.wrapping_sub(from) & POS_MASK
}

/// 只向前丢弃仍在环中的帧。`target` 可等于当前 `head`，也可能已被上个回调越过。
#[inline]
fn flushed_tail(cur_tail: usize, target: usize, head: usize) -> usize {
    if position_distance(cur_tail, target) <= position_distance(cur_tail, head) {
        target
    } else {
        cur_tail
    }
}

/// 仅当 `flush_to` 仍为本次读到的 `target` 时才清回 `FLUSH_NONE`；期间生产者若
/// 投递了新的 flush 请求（值已变），CAS 失败并保留新请求，不会被本次落地吞掉。
#[inline]
fn clear_flush_flag(flag: &AtomicUsize, target: usize) -> bool {
    flag.compare_exchange(target, FLUSH_NONE, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// `push_latest` 的结果
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PushResult {
    /// 样本是否真正写入环
    accepted: bool,
    /// 环满、且本次投递了“丢弃未播数据”请求
    flush_requested: bool,
}

struct Ring {
    data: Box<[AtomicU32]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    /// 生产者请求的"丢弃到该位置"；由消费者落地，避免生产者写 `tail`
    flush_to: AtomicUsize,
}

impl Ring {
    /// frames 会自动向上取整到 2 的幂
    fn with_frames(frames: usize) -> Self {
        let cap = frames.max(1024).next_power_of_two();
        debug_assert!(cap < POS_MASK / 2);
        let data = (0..cap)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            data,
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            flush_to: AtomicUsize::new(FLUSH_NONE),
        }
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// 生产：缓冲满时返回 false（由调用方计为丢弃）
    #[inline]
    fn push(&self, sample: f32) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if position_distance(tail, head) >= self.capacity() {
            return false;
        }
        self.data[head & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        self.head
            .store(advance_position(head, 1), Ordering::Release);
        true
    }

    /// 生产：“最新优先”——环满时请求**丢弃未播旧数据**，而不是只丢新样本。
    ///
    /// 环满说明解码线程的产出已经比声卡消费快了整整一个环的容量。此时若
    /// 一直丢弃新样本，环会永久保持满载：可听位置永远落在“现在”之后一个
    /// `capacity`，多出来的延迟再也没有机会消散。反过来丢**旧**数据（借鉴
    /// Sunshine 的 `drop_oldest` / `_queue.clear()` 语义）只需要一次瞬时缺口，
    /// 水位随即回到解码线程能重新追上的位置。
    ///
    /// 这是**防御路径**：当前解码线程受 `DECODE_LIMIT_MS` 门控，正常播放水位
    /// 不会逼近 341 ms 环容量，因此 `dropped`/`flush_on_full` 正常统计应为 0；
    /// 仅当上游水位失控或配置异常时才真正走到这里。
    ///
    /// 返回：是否真正写入；是否因此投递了 flush 请求（供上层计数）。
    #[inline]
    fn push_latest(&self, sample: f32) -> PushResult {
        if self.push(sample) {
            return PushResult {
                accepted: true,
                flush_requested: false,
            };
        }
        let head = self.head.load(Ordering::Relaxed);
        // 满载期间每个样本都会走到这里；已有挂起请求时不再重复写 `flush_to`
        if self.flush_to.load(Ordering::Acquire) == FLUSH_NONE {
            self.flush_to.store(head, Ordering::Release);
            return PushResult {
                accepted: false,
                flush_requested: true,
            };
        }
        PushResult {
            accepted: false,
            flush_requested: false,
        }
    }

    /// 测试辅助：逐帧消费，无数据返回 None
    #[cfg(test)]
    fn pop(&self) -> Option<f32> {
        let mut sample = 0.0f32;
        (self.pop_into(std::slice::from_mut(&mut sample), 1) == 1).then_some(sample)
    }

    /// 按当前可读范围批量消费；每批只 acquire `head`、release `tail` 一次。
    /// 同一批的 `tail` 发布前，生产者不能覆盖这些槽位。若还需帧则重读 `head`，
    /// 生产者在处理本批时补入的数据仍可供这次回调使用。
    fn pop_into<T>(&self, data: &mut [T], channels: usize) -> usize
    where
        T: SizedSample + FromSample<f32>,
    {
        let mut frames = data.chunks_exact_mut(channels);
        let mut tail = self.tail.load(Ordering::Relaxed);
        let mut filled = 0;
        while frames.len() != 0 {
            let head = self.head.load(Ordering::Acquire);
            let n = position_distance(tail, head).min(frames.len());
            if n == 0 {
                break;
            }
            for (i, frame) in frames.by_ref().take(n).enumerate() {
                let bits = self.data[(tail + i) & self.mask].load(Ordering::Relaxed);
                frame.fill(T::from_sample(f32::from_bits(bits)));
            }
            tail = advance_position(tail, n);
            self.tail.store(tail, Ordering::Release);
            filled += n;
        }
        filled
    }

    /// 待播样本数。
    ///
    /// 读取顺序：`tail1` → `head` → `pending`（`flush_to`）→ `tail2`。
    /// 消费者落地 flush 的顺序是**先推进 `tail` 再清 `flush_to`**（见
    /// `apply_pending_flush`）；把 `tail2` 复核放在读取 `flush_to` 之后，
    /// 才能在两处中间态都得到一致结果：若读到旧 `pending` 而 `tail` 已前移，
    /// `tail2 != tail1` 触发重读；若读到已清的 `FLUSH_NONE`，则 Acquire 同步
    /// 保证其后的 `tail2` 能看到已推进的 `tail`（弱内存序下 `tail1` 仍可能是旧值，
    /// 由复核捕获）。挂起 flush 的水位使用与消费者相同的模数和丢弃范围。
    #[inline]
    fn len(&self) -> usize {
        loop {
            let tail1 = self.tail.load(Ordering::Acquire);
            let head = self.head.load(Ordering::Acquire);
            let pending = self.flush_to.load(Ordering::Acquire);
            let tail2 = self.tail.load(Ordering::Acquire);
            if tail1 != tail2 {
                continue; // tail 在读取期间变化（flush 落地），重读
            }
            // 挂起的 flush 尚未落地时按落地后的水位报告，避免解码线程误判"已满"
            let effective = if pending == FLUSH_NONE {
                tail1
            } else {
                flushed_tail(tail1, pending, head)
            };
            return position_distance(effective, head);
        }
    }

    /// 仅由生产者调用：请求丢弃当前已入环、尚未播放的数据。
    /// 实际丢弃由消费者在下次回调时执行（≤1 个回调周期，约 10 ms）。
    #[inline]
    fn request_flush(&self) {
        let head = self.head.load(Ordering::Acquire);
        self.flush_to.store(head, Ordering::Release);
    }

    /// 仅由消费者（音频回调）调用：落地挂起的 flush。
    #[inline]
    fn apply_pending_flush(&self) {
        let target = self.flush_to.load(Ordering::Acquire);
        if target != FLUSH_NONE {
            let head = self.head.load(Ordering::Acquire);
            // 请求发出时消费者可能仍在上个回调里，且已消费到 target 之后；
            // 用模距离检查 target 是否仍在队列中，绝不重放被越过的数据。
            let cur = self.tail.load(Ordering::Relaxed);
            self.tail
                .store(flushed_tail(cur, target, head), Ordering::Release);
            // 先推进 tail 再 CAS 清标志：`len()` 以“读 flush_to 后复核 tail”
            // 识别中间态；若期间生产者（`request_flush`）投递了新的 flush 请求，
            // CAS 失败并保留新请求，不覆盖。
            let _ = clear_flush_flag(&self.flush_to, target);
        }
    }
}

pub struct AudioWriter {
    ring: Arc<Ring>,
    pub device_rate: u32,
    /// 诊断计数器：由 UI 线程读取并展示/落盘（见 diag.rs 的 AUDIO_STATS）
    pub stats: Arc<AudioStats>,
    /// 声卡已接手的帧数（含欠载时补的静音：它们同样占据媒体时间线）。
    ///
    /// ⚠ 这是"数据被交给驱动"的位置，**不是"已经听到"的位置**：
    /// 回调把 PCM 填进 WASAPI 缓冲区时计数就前移了，而这段数据要再经过
    /// 引擎缓冲 + DMA 才真正出声。二者之差由 `device_latency_frames()` 给出。
    played: Arc<AtomicU64>,
    /// 声卡自报延迟（设备帧），**本批写入后**口径，含本批与引擎/DMA 排队。
    device_latency: Arc<AtomicU64>,
    /// 设备时钟采样：`(本批写入后累计设备帧, 对应的写入后设备时刻)`。
    /// `frames` 与本批 `played_frames` 同步前移；`ns` 是 QPC 基准下的纳秒，
    /// 已加上本批 `need_frames` 的时长（`post_write_clock_ns`），
    /// 即这两个值是“本批写入后帧 ↔ 写入后时刻”的成对口径。
    /// 音频回调用 cpal 取自 `IAudioClock` 的时间戳计算它，供前馈估计器观测
    /// 设备帧进度与本地时间的关系。
    ///
    /// 两个值用 `clock_seq` seqlock 成对发布：读侧看到一个一致的
    /// `(frames, ns)` 快照，不会把前后两次回调的帧数与时刻拼在一起。
    device_clock_frames: Arc<AtomicU64>,
    device_clock_ns: Arc<AtomicU64>,
    /// seqlock 序号（奇 = 正在写；偶 = 稳定）
    clock_seq: Arc<AtomicU64>,
    /// 开流时记录的 QPC ↔ Instant 对应点，仅由解码线程读取。
    clock_anchor: Option<ClockAnchor>,
    /// 解码线程当前是否在“活跃播放”（预缓冲 / 空闲 / 停止为 false）。
    /// 为 false 时回调补静音的帧不计入欠载统计，避免空闲期把欠载计数淹没。
    playback_active: Arc<AtomicBool>,
    /// 解码线程句柄：回调每次运行后 unpark 它（原子置位，无分配）
    waker: Arc<OnceLock<Thread>>,
    /// cpal 流错误标志：设备失效/音频服务重启时由错误回调置位（回调内只做原子置位）
    failed: Arc<AtomicBool>,
    /// 停止信号：Drop 时置位并唤醒音频线程，让它释放 cpal 流
    cancel: Arc<AtomicBool>,
    /// 音频线程：Drop 时 join，确保旧流被销毁而不是泄漏
    stream_thread: Option<JoinHandle<()>>,

    // ── 相位连续多相 FIR 重采样器 ──
    /// 当前输入采样率（0 = 尚未收到数据）；仅用于检测"换了一条输入时间线"
    source_rate: u32,
    /// 重采样器：与 Android、Windows 采集端共用 `protocol/resampler.rs`
    resampler: Resampler,
    /// 复用输出缓冲区，消除高频堆分配
    resample_buf: Vec<f32>,
}

// ═══════════════════════════════════════════════════════════════════
// 诊断计数器
// ═══════════════════════════════════════════════════════════════════

#[derive(Default)]
pub struct AudioStats {
    /// 写入环的块数
    pub writes: AtomicU64,
    /// 非名义 1:1 比率的块数（采样率不同或有微调；FIR 始终运行）
    pub resampled: AtomicU64,
    /// 因环形缓冲满被丢弃的样本数（防御路径统计：`DECODE_LIMIT_MS` 门控下正常播放应为 0）
    pub dropped: AtomicU64,
    /// 因环形缓冲满而“丢弃未播数据”的次数（“最新优先”，见 `Ring::push_latest`；
    /// 防御路径统计：正常播放不可达，应为 0）
    pub flush_on_full: AtomicU64,
    /// 欠载填充的样本数（音频回调侧）
    pub underrun: AtomicU64,
}

impl AudioStats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            writes: self.writes.load(Ordering::Relaxed),
            resampled: self.resampled.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            flush_on_full: self.flush_on_full.load(Ordering::Relaxed),
            underrun: self.underrun.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub writes: u64,
    pub resampled: u64,
    pub dropped: u64,
    pub flush_on_full: u64,
    pub underrun: u64,
}

impl AudioWriter {
    fn new(
        device_rate: u32,
        ring_frames: usize,
        stats: Arc<AudioStats>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            ring: Arc::new(Ring::with_frames(ring_frames)),
            device_rate,
            stats,
            played: Arc::new(AtomicU64::new(0)),
            device_latency: Arc::new(AtomicU64::new(0)),
            device_clock_frames: Arc::new(AtomicU64::new(0)),
            device_clock_ns: Arc::new(AtomicU64::new(0)),
            clock_seq: Arc::new(AtomicU64::new(0)),
            clock_anchor: None,
            playback_active: Arc::new(AtomicBool::new(false)),
            waker: Arc::new(OnceLock::new()),
            failed: Arc::new(AtomicBool::new(false)),
            cancel,
            stream_thread: None,
            source_rate: 0,
            resampler: Resampler::new(1),
            resample_buf: Vec::with_capacity(4096),
        }
    }

    /// 登记解码线程，供音频回调在每次运行后唤醒它
    pub fn set_waker(&self, thread: Thread) {
        let _ = self.waker.set(thread);
    }

    /// 输出流是否已失效（设备失效/音频服务重启等）。
    /// 错误回调只置位；重建由解码线程负责。
    #[inline]
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// 交给设备的输出帧数（含补的静音），不是已经出声的位置。
    #[inline]
    pub fn played_frames(&self) -> u64 {
        self.played.load(Ordering::Acquire)
    }

    /// 声卡自报的"填缓冲 → 真正发声"延迟（设备帧），口径为**本批写入后**的在途量：
    /// 回调把本批 `need_frames` 交给驱动后发布，含该批与引擎/DMA 排队。
    ///
    /// 由音频回调从 cpal 的时间戳里读出来（`playback - callback`）再加本批时长，
    /// 未测量到时为 0。用它把 `played_frames` 折算成**可听位置**：
    /// 同一批采样内，可用 `played_frames - device_latency_frames()` 估算可听位置。
    #[inline]
    pub fn device_latency_frames(&self) -> u64 {
        self.device_latency.load(Ordering::Acquire)
    }

    /// 取一次设备时钟采样：`(本批写入后累计设备帧, 对应的写入后 QPC/Instant 时刻)`。
    /// 时刻为 `timestamp().playback` 加上本批 `need_frames` 时长（写入后口径，
    /// 与 `played_frames` 前移一致），而不是解码线程被调度到的 `Instant::now()`——
    /// 后者会把线程唤醒抖动误当成设备速率差。
    pub fn device_clock_sample(&self) -> Option<(u64, Instant)> {
        let (frames, ns) = read_clock_sample(
            &self.clock_seq,
            &self.device_clock_frames,
            &self.device_clock_ns,
        )?;
        let at = self.clock_anchor?.to_local(ns)?;
        Some((frames, at))
    }

    /// 解码线程发布“当前是否处于活跃播放”（预缓冲/空闲/停止为 false）。
    /// 音频回调据此决定补静音的帧是否计入欠载。
    pub fn set_playback_active(&self, active: bool) {
        self.playback_active.store(active, Ordering::Release);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn playback_active(&self) -> bool {
        self.playback_active.load(Ordering::Acquire)
    }

    /// 同上，毫秒（诊断展示用）
    #[inline]
    pub fn device_latency_ms(&self) -> u32 {
        ((self.device_latency_frames() * 1000) / self.device_rate.max(1) as u64) as u32
    }

    /// 环里已排队、尚未被声卡消费的帧数（设备帧）。
    /// 解码线程用它把"预解码深度"钉在几十毫秒内——这正是把 PLC
    /// 与水位绑定的前提：生产速度必须被消费速度约束。
    #[inline]
    pub fn filled_frames(&self) -> usize {
        self.ring.len()
    }

    /// 丢弃未播放数据（重连 / 重同步 / 停止）
    pub fn flush(&mut self) {
        // tail 归音频回调所有：这里只能投递请求，由回调落地
        self.ring.request_flush();
        // 清空重采样器状态：相位归零、历史段置零（新数据从静音淡入）
        self.resampler.reset();
    }

    /// 设置重采样比率微调量（±0.5%）。
    ///
    /// 这是漂移校正的**主力手段**：比率是连续量，改变它不会在 PCM 里留下
    /// 任何接缝，听感上只是极其缓慢的变调（0.5% ≈ 8.7 音分），
    /// 远低于"丢/插 1 ms"这种离散编辑的可闻度。
    ///
    /// 语义：`实际比率 = 源/设备 × (1 + adjust)`；adjust > 0 → 每秒产出的
    /// 设备帧变少 → 缓冲水位回落。
    pub fn set_ratio_adjust(&mut self, adjust: f64) {
        self.resampler.set_ratio_adjust(adjust);
    }

    /// 当前生效的重采样比率（含微调）
    #[inline]
    pub fn current_ratio(&self) -> f64 {
        self.resampler.ratio()
    }

    /// 写入 48 kHz 媒体 PCM（单声道），按设备采样率换算后入环。
    /// 返回**实际写入环的设备帧数**（当前调用方未使用该返回值）。
    ///
    /// 比率 = `源/设备 × (1 + adjust)`，`adjust` 由漂移控制器每 10 ms 更新。
    /// 采集/声卡时钟差就是这样被吸收掉的——不需要丢样或插样（环满时
    /// `push_latest` 的丢旧数据属防御路径）。
    pub fn write(&mut self, pcm: &[f32], source_rate: u32) -> usize {
        if pcm.is_empty() {
            return 0;
        }
        self.stats.writes.fetch_add(1, Ordering::Relaxed);

        if source_rate > 0 && source_rate != self.source_rate {
            self.source_rate = source_rate;
            // 换源采样率＝换了一条输入时间线：比率重建、历史段与相位清空
            self.resampler
                .set_source_rate(source_rate, self.device_rate);
        }

        if source_rate != self.device_rate || self.resampler.adjust().abs() > 1e-12 {
            self.stats.resampled.fetch_add(1, Ordering::Relaxed);
        }

        // ── 多相 FIR 插值（唯一实现：protocol/resampler.rs）──
        //
        // 输入先与上一块的尾段拼接；相位连续、只在抽头窗口完全落在已知数据
        // 内时发出样本，因此不存在外插，也不需要"比率恰好为 1 就直通"的分支。
        self.resampler.process_into(pcm, &mut self.resample_buf);

        let mut written = 0usize;
        for &s in &self.resample_buf {
            let r = self.ring.push_latest(s);
            if r.accepted {
                written += 1;
            } else {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                if r.flush_requested {
                    self.stats.flush_on_full.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        written
    }
}

// ═══════════════════════════════════════════════════════════════════
// 输出设备配置选择
// ═══════════════════════════════════════════════════════════════════

/// 排序键：优先覆盖 48000 Hz 的采样率范围，其次格式（f32 > i16/u16/i32），
/// 再次单声道（回调会复制到所有声道）。
///
/// 覆盖 48 k 必须排在最前：cpal 0.18 起 WASAPI 输出端**不再探测**格式
/// （`usable = is_output || …`），会枚举出 8000–384000 全部“可用”范围；
/// 若只按格式排序，首个 f32 范围是 8000 Hz，`start_audio` 退到
/// `with_max_sample_rate()` 后以 8 kHz 开流，48 kHz 源被 FIR 重采样到
/// 8 kHz（通带 ≈3.4 kHz），听感为高音全部消失。
fn output_config_sort_key(
    min_rate: u32,
    max_rate: u32,
    fmt_rank: u8,
    channels: u16,
) -> (u8, u8, u8, u16) {
    (
        if min_rate <= 48_000 && max_rate >= 48_000 {
            0
        } else {
            1
        },
        fmt_rank,
        if channels == 1 { 0 } else { 1 },
        channels,
    )
}

fn pick_output_config(device: &cpal::Device) -> Result<cpal::SupportedStreamConfigRange, String> {
    fn rank(f: SampleFormat) -> u8 {
        match f {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 1,
            SampleFormat::U16 => 2,
            SampleFormat::I32 => 3,
            _ => 9,
        }
    }
    device
        .supported_output_configs()
        .map_err(|e| format!("枚举配置失败: {e}"))?
        .filter(|c| rank(c.sample_format()) < 9)
        .min_by_key(|c| {
            output_config_sort_key(
                c.min_sample_rate(),
                c.max_sample_rate(),
                rank(c.sample_format()),
                c.channels(),
            )
        })
        .ok_or_else(|| "无可用输出格式（需要 f32/i16/u16/i32）".to_string())
}

/// `build_stream` 的共享观测点；回调不长期持有 PCM 环和写入端计数。
struct StreamShared {
    ring: Weak<Ring>,
    stats: Weak<AudioStats>,
    played: Weak<AtomicU64>,
    latency: Arc<AtomicU64>,
    clock_frames: Arc<AtomicU64>,
    clock_ns: Arc<AtomicU64>,
    clock_seq: Arc<AtomicU64>,
    playback_active: Arc<AtomicBool>,
    waker: Arc<OnceLock<Thread>>,
    failed: Arc<AtomicBool>,
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    writer: &AudioWriter,
    timeout: Duration,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let device_rate = config.sample_rate;
    let shared = StreamShared {
        ring: Arc::downgrade(&writer.ring),
        stats: Arc::downgrade(&writer.stats),
        played: Arc::downgrade(&writer.played),
        latency: writer.device_latency.clone(),
        clock_frames: writer.device_clock_frames.clone(),
        clock_ns: writer.device_clock_ns.clone(),
        clock_seq: writer.clock_seq.clone(),
        playback_active: writer.playback_active.clone(),
        waker: writer.waker.clone(),
        failed: writer.failed.clone(),
    };
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                // 回调约束：无锁、无分配、不调用 Opus、不写日志、不做复杂计算
                let need_frames = data.len() / channels;
                let ts = info.timestamp();
                let latency = in_flight_latency_frames(
                    ts.playback.duration_since(ts.callback),
                    need_frames,
                    device_rate,
                );
                let playback_ns = ts.playback.as_nanos().min(u64::MAX as u128) as u64;
                let clock_ns = post_write_clock_ns(playback_ns, need_frames, device_rate);

                let filled = if let Some(ring) = shared.ring.upgrade() {
                    ring.apply_pending_flush();
                    ring.pop_into(data, channels)
                } else {
                    0
                };
                // WASAPI 提供整帧；末尾未写部分统一填样本格式的静音值。
                data[filled * channels..].fill(T::EQUILIBRIUM);
                if filled < need_frames {
                    let missing = underrun_frames(
                        filled,
                        need_frames,
                        shared.playback_active.load(Ordering::Acquire),
                    );
                    if missing > 0
                        && let Some(st) = shared.stats.upgrade()
                    {
                        st.underrun.fetch_add(missing, Ordering::Relaxed);
                    }
                }

                // 补静音也推进设备帧计数。延迟与时钟采样均采用本批写入后的口径，
                // 但 cpal 在回调返回后才提交缓冲；这里发布的是本批将提交的值。
                let total = match shared.played.upgrade() {
                    Some(p) => {
                        p.fetch_add(need_frames as u64, Ordering::Release) + need_frames as u64
                    }
                    None => 0,
                };
                shared.latency.store(latency, Ordering::Release);
                publish_clock_sample(
                    &shared.clock_seq,
                    &shared.clock_frames,
                    &shared.clock_ns,
                    total,
                    clock_ns,
                );

                // 唤醒解码线程：播放头已经前移，该继续拉帧了。
                if let Some(thread) = shared.waker.get() {
                    thread.unpark();
                }
            },
            move |_err| {
                // 回调约束：只置位，不加锁、不写日志；由解码线程负责重建。
                shared.failed.store(true, Ordering::Release);
            },
            Some(timeout),
        )
        .map_err(|e| format!("创建流失败: {e}"))
}

/// 打开输出设备并启动播放线程。
/// `stats` 由调用方持有（进程级单例），音频回调通过 `Weak` 上报欠载。
pub fn start_audio(stats: Arc<AudioStats>) -> Result<AudioWriter, String> {
    let (mut writer, thread) = start_stream_thread(AUDIO_INIT_TIMEOUT, move |cancel, deadline| {
        initialize_output(stats, cancel, deadline)
    })?;
    writer.stream_thread = Some(thread);
    Ok(writer)
}

fn initialize_output(
    stats: Arc<AudioStats>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
) -> Result<(AudioWriter, cpal::Stream), String> {
    // cpal 0.18 的设备枚举/配置查询内部有 expect/unwrap：VB-Cable 查询已在
    // `find_vb_cable_device_guarded` 内隔离（panic 按未检测到回退默认设备）；
    // 默认设备与配置选择整体再包一层，panic 映射为 Err 而不崩溃调用方线程。
    let setup = catch_device_panic(
        || -> Result<(cpal::Device, cpal::SupportedStreamConfigRange), String> {
            let preferred = find_vb_cable_device_guarded();
            output_init_remaining(&cancel, deadline).ok_or(AUDIO_INIT_TIMEOUT_MSG)?;
            let device = preferred
                .or_else(|| cpal::default_host().default_output_device())
                .ok_or_else(|| "无可用音频输出设备".to_string())?;
            output_init_remaining(&cancel, deadline).ok_or(AUDIO_INIT_TIMEOUT_MSG)?;
            let supported_config = pick_output_config(&device)?;
            Ok((device, supported_config))
        },
    );
    let (device, supported_config) = match setup {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(e),
        None => {
            defer_logf!("[Audio] 枚举音频输出设备或选择输出配置异常");
            return Err("音频设备枚举异常".into());
        }
    };
    let sample_format = supported_config.sample_format();
    let supported_buffer = *supported_config.buffer_size();

    let stream_config: StreamConfig = if supported_config.min_sample_rate() <= 48_000
        && supported_config.max_sample_rate() >= 48_000
    {
        supported_config.with_sample_rate(48_000).into()
    } else {
        supported_config.with_max_sample_rate().into()
    };

    let actual_rate = stream_config.sample_rate;

    // ── 显式 10 ms 输出缓冲 ──
    //
    // 不显式指定时 WASAPI 会给默认引擎周期（Windows 上常见 10–20 ms，
    // 某些驱动 30 ms），播放头的量化粒度随之变粗。这里钉成 10 ms：
    // 缓冲延迟低一档，欠载风险由上游 341 ms 的 PCM 环吸收。
    //
    // ⚠ `BufferSize::Fixed` 只是请求值：cpal 的帧数→hns 换算有 ±1 帧以内的舍入误差，
    // 共享模式下 WASAPI 还会把过小的周期向上取整到引擎最小周期，因此实际值不等于
    // 这里的请求值——所以我们**不信任请求值**，而是从 `OutputCallbackInfo` 里实测
    // `playback - callback`（见 `device_latency`）。
    let want_frames = (actual_rate / 100).max(1); // 10 ms
    let min_frames = match supported_buffer {
        cpal::SupportedBufferSize::Range { min, .. } => min,
        cpal::SupportedBufferSize::Unknown => 1,
    };
    let buffer_frames = want_frames.max(min_frames);

    if output_init_remaining(&cancel, deadline).is_none() {
        return Err(AUDIO_INIT_TIMEOUT_MSG.into());
    }
    // 容量 341 ms（48 kHz 下 16384 帧）。不预填静音：预缓冲由抖动缓冲负责。
    let mut writer = AudioWriter::new(
        actual_rate,
        (actual_rate as usize * 341) / 1000,
        stats,
        cancel,
    );

    // 固定缓冲被拒绝时退回默认值；两次尝试都只取全流程剩余预算。
    let mut last_err = String::new();
    for bs in [BufferSize::Fixed(buffer_frames), BufferSize::Default] {
        let remaining =
            output_init_remaining(&writer.cancel, deadline).ok_or(AUDIO_INIT_TIMEOUT_MSG)?;
        let cfg = StreamConfig {
            buffer_size: bs,
            ..stream_config
        };
        let built = match sample_format {
            SampleFormat::F32 => build_stream::<f32>(&device, &cfg, &writer, remaining),
            SampleFormat::I16 => build_stream::<i16>(&device, &cfg, &writer, remaining),
            SampleFormat::U16 => build_stream::<u16>(&device, &cfg, &writer, remaining),
            SampleFormat::I32 => build_stream::<i32>(&device, &cfg, &writer, remaining),
            other => Err(format!("不支持的输出采样格式: {other}")),
        };
        match built {
            Ok(stream) => {
                output_init_remaining(&writer.cancel, deadline).ok_or(AUDIO_INIT_TIMEOUT_MSG)?;
                // 取样不在实时回调里做。WASAPI 的 now() 用 QPC，先后读两次 Instant
                // 的中点可缩小取样间隔造成的固定偏差。
                let before = Instant::now();
                let stream_ns = u64::try_from(stream.now().as_nanos()).ok();
                let local = before + before.elapsed() / 2;
                writer.clock_anchor = stream_ns.map(|stream_ns| ClockAnchor { stream_ns, local });

                // 构建可能在取消后才返回；此时不请求 play，直接在本线程释放流。
                output_init_remaining(&writer.cancel, deadline).ok_or(AUDIO_INIT_TIMEOUT_MSG)?;
                stream.play().map_err(|e| format!("播放失败: {e}"))?;
                return Ok((writer, stream));
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn output_init_remaining(cancel: &AtomicBool, deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!cancel.load(Ordering::Acquire) && !remaining.is_zero()).then_some(remaining)
}

/// 枚举与开流都在拥有输出流的线程上。调用方超时后不等待驱动返回；若驱动稍后
/// 恢复，线程不会把迟到的流留在 park 中，而是释放它并退出。
fn start_stream_thread<T, S>(
    timeout: Duration,
    init: impl FnOnce(Arc<AtomicBool>, Instant) -> Result<(T, S), String> + Send + 'static,
) -> Result<(T, JoinHandle<()>), String>
where
    T: Send + 'static,
{
    let deadline = Instant::now() + timeout;
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = cancel.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("udp2cal-audio".into())
        .spawn(move || {
            if output_init_remaining(&cancel_thread, deadline).is_none() {
                let _ = ready_tx.send(Err(AUDIO_INIT_TIMEOUT_MSG.into()));
                return;
            }
            let (writer, stream) = match init(cancel_thread.clone(), deadline) {
                Ok(value) => value,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            if output_init_remaining(&cancel_thread, deadline).is_none() {
                let _ = ready_tx.send(Err(AUDIO_INIT_TIMEOUT_MSG.into()));
                return;
            }
            if ready_tx.send(Ok(writer)).is_ok() {
                while !cancel_thread.load(Ordering::Acquire) {
                    std::thread::park();
                }
            }
            drop(stream);
        })
        .map_err(|e| format!("线程创建失败: {e}"))?;

    match ready_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(writer)) => Ok((writer, thread)),
        Ok(Err(e)) => Err(e),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            cancel.store(true, Ordering::Release);
            thread.thread().unpark();
            Err(AUDIO_INIT_TIMEOUT_MSG.into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("音频线程异常退出".into()),
    }
}

/// 有界等待并回收线程句柄：线程在 `timeout` 内结束则 join 并返回 true；
/// 超时则放弃 join（句柄随函数返回 drop 即 detach）并返回 false。
fn join_thread_bounded(handle: JoinHandle<()>, timeout: Duration, poll: Duration) -> bool {
    let started = Instant::now();
    while !handle.is_finished() {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(poll.min(remaining));
    }
    let _ = handle.join();
    true
}

impl Drop for AudioWriter {
    fn drop(&mut self) {
        // 重建/退出时唤醒流线程，等待它释放 cpal 流。若驱动卡在释放路径，
        // 不允许无界阻塞解码线程（Drop 可能运行在解码线程）。
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.stream_thread.take() {
            thread.thread().unpark();
            if !join_thread_bounded(thread, AUDIO_INIT_TIMEOUT, AUDIO_JOIN_POLL) {
                defer_logf!("[Audio] 旧输出流线程未在有界等待内退出，已分离");
            }
        }
    }
}

/// VB-Cable 的播放端点名为 "CABLE Input"：应用写入它，对端从 "CABLE Output" 录制。
const VB_CABLE_RENDER_NAME: &str = "CABLE Input";

/// 隔离 cpal 设备枚举/查询路径的 panic（cpal 0.18 内部有 `expect`/`unwrap`）。
/// 正常返回 `Some`，panic 返回 `None` 且不向调用方扩散。
fn catch_device_panic<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

pub fn detect_vb_cable() -> bool {
    match catch_device_panic(find_vb_cable_device_inner) {
        Some(found) => found.is_some(),
        None => {
            logf!("[Audio] 枚举输出设备异常，按未检测到 VB-Cable 处理");
            false
        }
    }
}

fn find_vb_cable_device_inner() -> Option<cpal::Device> {
    let host = cpal::default_host();
    for d in host.output_devices().ok()? {
        if let Ok(desc) = d.description()
            && desc.name().contains(VB_CABLE_RENDER_NAME)
        {
            return Some(d);
        }
    }
    None
}

/// 播放初始化线程使用：panic 时经延迟日志记录并按未检测到 VB-Cable 处理。
fn find_vb_cable_device_guarded() -> Option<cpal::Device> {
    match catch_device_panic(find_vb_cable_device_inner) {
        Some(found) => found,
        None => {
            defer_logf!("[Audio] 枚举输出设备异常，按未检测到 VB-Cable 处理");
            None
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// 单元测试：环形缓冲与固定比率重采样
// ═══════════════════════════════════════════════════════════════════

/// 仅测试：不打开真实声卡的 AudioWriter（供本文件与 session::audio 的测试构造）。
#[cfg(test)]
impl AudioWriter {
    pub(crate) fn for_test(device_rate: u32) -> Self {
        Self::new(
            device_rate,
            device_rate as usize,
            Arc::new(AudioStats::default()),
            Arc::new(AtomicBool::new(false)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::rtp;

    #[test]
    fn pick_prefers_range_covering_48k_over_low_rate_f32() {
        // 回归：cpal 0.18 枚举全部“可用”范围后，8 kHz f32 不得赢过 48 kHz i16
        let eight_k_f32 = output_config_sort_key(8000, 8000, 0, 2);
        let forty_eight_k_i16 = output_config_sort_key(48000, 48000, 1, 2);
        assert!(forty_eight_k_i16 < eight_k_f32);
        // 任意覆盖 48 k 的宽范围同样优先于 8 k，且 f32 在同覆盖度下仍优先
        let wide_f32 = output_config_sort_key(8000, 96000, 0, 2);
        assert!(wide_f32 < eight_k_f32);
    }

    #[test]
    fn ring_preserves_order_and_bounds() {
        let ring = Ring::with_frames(1024);
        for i in 0..1024 {
            assert!(ring.push(i as f32));
        }
        assert_eq!(ring.len(), 1024);
        // 满后再写入必须被拒绝，且不覆盖已有数据
        assert!(!ring.push(9999.0));
        for i in 0..1024 {
            assert_eq!(ring.pop(), Some(i as f32));
        }
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn ring_accepts_after_consume() {
        let ring = Ring::with_frames(1024);
        for _ in 0..1024 {
            assert!(ring.push(0.5));
        }
        assert!(!ring.push(0.5));
        assert_eq!(ring.pop(), Some(0.5));
        // 腾出一个位置后应能继续写入
        assert!(ring.push(0.25));
        assert_eq!(ring.len(), 1024);
    }

    #[test]
    fn ring_batch_pop_preserves_fifo_and_duplicates_channels_across_wrap() {
        let ring = Ring::with_frames(1024);
        ring.head.store(POS_MASK - 1, Ordering::Relaxed);
        ring.tail.store(POS_MASK - 1, Ordering::Relaxed);
        for i in 0..1024 {
            assert!(ring.push(i as f32));
        }
        assert!(!ring.push(1024.0));
        assert_eq!(ring.len(), 1024);

        let mut interleaved = [f32::NAN; 8];
        assert_eq!(ring.pop_into(&mut interleaved, 2), 4);
        assert_eq!(interleaved, [0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
        assert_eq!(ring.len(), 1020);
        assert!(ring.push(1024.0));
        // 读到环尾时应返回真实帧数，剩余位置由上层按格式补静音。
        let mut mono = [f32::NAN; 1022];
        assert_eq!(ring.pop_into(&mut mono, 1), 1021);
        for (i, &sample) in mono[..1021].iter().enumerate() {
            assert_eq!(sample, (i + 4) as f32);
        }
        assert!(mono[1021].is_nan());
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn ring_flush_before_and_after_position_wrap_keeps_new_data() {
        let ring = Ring::with_frames(1024);
        ring.head.store(POS_MASK - 1, Ordering::Relaxed);
        ring.tail.store(POS_MASK - 1, Ordering::Relaxed);
        assert!(ring.push(1.0));
        // 最大有效位置也不能和“无请求”混淆。
        ring.request_flush();
        assert_eq!(ring.flush_to.load(Ordering::Relaxed), POS_MASK);
        assert!(ring.push(2.0));
        assert_eq!(ring.head.load(Ordering::Relaxed), 0);
        assert_eq!(ring.len(), 1);
        ring.apply_pending_flush();
        assert_eq!(ring.pop(), Some(2.0));

        // target 已被消费越过时，flush 不能重播旧帧或丢掉新帧。
        ring.head.store(POS_MASK, Ordering::Relaxed);
        ring.tail.store(POS_MASK, Ordering::Relaxed);
        ring.request_flush();
        assert!(ring.push(3.0));
        assert_eq!(ring.pop(), Some(3.0));
        assert!(ring.push(4.0));
        assert_eq!(ring.len(), 1);
        ring.apply_pending_flush();
        assert_eq!(ring.pop(), Some(4.0));
        assert_eq!(ring.pop(), None);

        // target 本身跨过回绕点也要能移动到正确位置。
        ring.head.store(POS_MASK, Ordering::Relaxed);
        ring.tail.store(POS_MASK, Ordering::Relaxed);
        assert!(ring.push(5.0));
        ring.request_flush();
        assert!(ring.push(6.0));
        ring.apply_pending_flush();
        assert_eq!(ring.pop(), Some(6.0));
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn ring_flush_is_applied_by_consumer() {
        let ring = Ring::with_frames(1024);
        for _ in 0..100 {
            ring.push(0.5);
        }
        // 生产者只投递请求：tail 不动（tail 归消费者所有）
        ring.request_flush();
        assert_eq!(ring.len(), 0, "挂起 flush 后水位应立即按落地后计算");
        // 消费者在回调里落地
        ring.apply_pending_flush();
        assert_eq!(ring.pop(), None);
        assert!(ring.push(0.25));
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn flush_never_rewinds_consumer_position() {
        // 回归：消费者在 flush 落地前已经越过 target 时（同一个回调里继续 pop，
        // 而生产者在期间又入环了几帧），tail 不得被拉回更早的位置。
        let ring = Ring::with_frames(1024);
        for _ in 0..8 {
            ring.push(1.0);
        }
        assert_eq!(ring.pop(), Some(1.0));
        assert_eq!(ring.pop(), Some(1.0));

        ring.request_flush(); // target = head = 8

        // 消费者仍在同一个回调里：生产者又入环 4 帧，消费者把它们全消费掉
        for _ in 0..4 {
            ring.push(2.0);
        }
        while ring.pop().is_some() {}
        let before = ring.tail.load(Ordering::Acquire);
        assert_eq!(before, 12);

        // 下一次回调开头落地 flush：tail 不得回退
        ring.apply_pending_flush();
        let after = ring.tail.load(Ordering::Acquire);
        assert!(
            after >= before,
            "flush 使 tail 回退：{before} → {after}（会重播已播样本）"
        );
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn push_latest_drops_unplayed_data_to_reset_the_latency() {
        // 回归：环满时必须丢弃**未播**数据（最新优先），否则多出来的延迟
        // 永久固化——环始终保持满载，可听位置永远落后一个环容量。
        let ring = Ring::with_frames(1024);
        for i in 0..1024 {
            assert!(ring.push_latest(i as f32).accepted);
        }
        // 满载：第一次失败要投递 flush 请求，且只投递一次
        let first = ring.push_latest(9999.0);
        assert!(!first.accepted);
        assert!(first.flush_requested, "满载时首次失败必须请求丢弃旧数据");
        let second = ring.push_latest(9999.0);
        assert!(!second.accepted);
        assert!(!second.flush_requested, "已有挂起请求时不得重复写 flush_to");
        // 挂起后水位按落地后计算：消费者能重新追上
        assert_eq!(ring.len(), 0);
        ring.apply_pending_flush();
        assert_eq!(ring.pop(), None, "旧数据（未播）应被丢弃");
        // 腾空后又能正常写入
        let third = ring.push_latest(0.25);
        assert!(third.accepted && !third.flush_requested);
        assert_eq!(ring.pop(), Some(0.25));
    }

    #[test]
    fn ring_flush_keeps_data_pushed_after_request() {
        let ring = Ring::with_frames(1024);
        for _ in 0..100 {
            ring.push(0.5);
        }
        ring.request_flush();
        ring.push(0.25); // flush 之后入环的新数据不得被丢弃
        ring.apply_pending_flush();
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.pop(), Some(0.25));
    }

    #[test]
    fn ring_len_never_wraps_under_flush_race() {
        // 回归：生产者 request_flush 与消费者 pop 并发时，len() 不得回绕。
        // 历史实现由生产者直接写 tail，len() 会得到 usize::MAX，
        // 使 filled_frames() 恒大于预解码深度 → 解码线程永久停产。
        use std::sync::atomic::AtomicBool;
        let ring = std::sync::Arc::new(Ring::with_frames(4096));
        let stop = std::sync::Arc::new(AtomicBool::new(false));

        let r = ring.clone();
        let s = stop.clone();
        let producer = std::thread::spawn(move || {
            let mut v = 0u32;
            while !s.load(Ordering::Relaxed) {
                // 只由生产者写 head 与 flush_to，绝不碰 tail
                if !r.push(v as f32) || v.is_multiple_of(97) {
                    r.request_flush();
                }
                v = v.wrapping_add(1);
            }
        });
        let r = ring.clone();
        let s = stop.clone();
        let consumer = std::thread::spawn(move || {
            let mut max_len = 0usize;
            while !s.load(Ordering::Relaxed) {
                r.apply_pending_flush();
                let _ = r.pop();
                max_len = max_len.max(r.len());
            }
            max_len
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
        producer.join().unwrap();
        let max_len = consumer.join().unwrap();
        assert!(
            max_len <= ring.capacity(),
            "len() 不得超过容量（实际 {max_len}，容量 {}）",
            ring.capacity()
        );
    }

    // ── 多相 FIR 重采样 ──

    const RATE_12K: f32 = 12_000.0;
    const FS: f32 = 48_000.0;

    /// 12 kHz 正弦（每样本 0.25 周，采样点恰好落在 0/±1 上：
    /// 两点线性插值在相位 0.5 时对它正好 −3 dB，是最能暴露问题的信号）
    fn tone_12k(len: usize, start: usize) -> Vec<f32> {
        (0..len)
            .map(|i| (2.0 * std::f32::consts::PI * RATE_12K * (start + i) as f32 / FS).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        if x.is_empty() {
            return 0.0;
        }
        (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn same_rate_write_passes_dc_exactly() {
        // DC 增益必须精确为 1（每相单独归一），否则水位标定会带系统偏差
        let mut aw = AudioWriter::for_test(48000);
        let pcm = vec![0.1f32; 480];
        let mut produced = 0usize;
        for _ in 0..10 {
            produced += aw.write(&pcm, 48000);
        }
        assert!(produced > 0);
        let mut ring = Vec::new();
        while let Some(v) = aw.ring.pop() {
            ring.push(v);
        }
        // 前 25 个样本落在"历史静音 → 信号"的过渡里，其余必须是 0.1
        for (i, v) in ring.iter().enumerate().skip(200) {
            assert!((v - 0.1).abs() < 1e-6, "样本 {i} = {v}");
        }
    }

    #[test]
    fn resampler_outputs_expected_frame_rate() {
        // 48000 源 → 48000 设备：比率 1，输出只慢一个固定群延迟（HALF+1 样本）
        let mut aw = AudioWriter::for_test(48000);
        let pcm = vec![0.1f32; 480];
        let mut total = 0i64;
        for _ in 0..100 {
            total += aw.write(&pcm, 48000) as i64;
        }
        assert!((total - 47_975).abs() <= 3, "1 秒内产出 {total}");
    }

    #[test]
    fn forty_four_one_device_downsamples_48k_input() {
        // 48 kHz 源 → 44.1 kHz 设备：1 秒 48000 样本应产出约 44100 帧
        let mut aw = AudioWriter::for_test(44100);
        let pcm = vec![0.1f32; 480];
        let mut total = 0i64;
        for _ in 0..100 {
            total += aw.write(&pcm, 48000) as i64;
        }
        assert!((total - 44_077).abs() <= 4, "1 秒内产出 {total}");
        assert_eq!(aw.stats.resampled.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn resampler_keeps_phase_across_blocks() {
        // 块间相位必须连续：连续 10 块的总产出不得因取整而漏帧
        let mut aw = AudioWriter::for_test(44100);
        let pcm = vec![0.1f32; 480];
        let mut total = 0i64;
        for _ in 0..10 {
            total += aw.write(&pcm, 48000) as i64;
        }
        assert!((total - 4_386).abs() <= 4, "10 帧产出 {total}");
    }

    #[test]
    fn ratio_adjust_changes_produced_frames() {
        // adjust > 0 → 比率变大 → 每秒**少**产出约 240 帧（水位回落）
        fn one_second(adjust: f64) -> i64 {
            let mut aw = AudioWriter::for_test(48000);
            aw.set_ratio_adjust(adjust);
            let pcm = vec![0.1f32; 480];
            let mut total = 0i64;
            for _ in 0..100 {
                total += aw.write(&pcm, 48000) as i64;
            }
            total
        }
        let fast = one_second(0.005);
        let slow = one_second(-0.005);
        // 两个方向的差值必须等于 2×0.5%×48000 ≈ 480 帧（固定群延迟自动抵消）
        assert!((slow - fast - 480).abs() <= 3, "fast={fast} slow={slow}");
        assert!((fast - 47_737).abs() <= 4, "fast={fast}");
        assert!((slow - 48_217).abs() <= 4, "slow={slow}");
    }

    #[test]
    fn ratio_update_between_writes_preserves_phase_and_history() {
        let mut aw = AudioWriter::for_test(48_000);
        let pcm = [0.5; 480];
        assert_eq!(aw.write(&pcm, 48_000), 455);
        let mut out = [0.0f32; 480];
        assert_eq!(aw.ring.pop_into(&mut out, 1), 455);
        aw.set_ratio_adjust(0.005);
        assert_eq!(aw.write(&pcm, 48_000), 478);
        assert_eq!(aw.ring.pop_into(&mut out, 1), 478);
        assert!(out[..478].iter().all(|&x| (x - 0.5).abs() < 1e-6));
        assert_eq!(aw.stats.snapshot().resampled, 1);
    }

    #[test]
    fn resampler_12k_amplitude_is_flat() {
        // P2 验收门：12 kHz 处幅度波动 < 0.1 dB（≈1.15%）。
        // 两点线性插值在这里会掉 3 dB，且随比率扫掠变成常年颤动。
        for adjust in [0.0f64, 0.001, -0.001, 0.005, -0.005] {
            let mut aw = AudioWriter::for_test(48000);
            aw.set_ratio_adjust(adjust);
            let mut total = 0usize;
            for block in 0..50 {
                let pcm = tone_12k(480, block * 480);
                total += aw.write(&pcm, 48000);
            }
            let mut ring = Vec::new();
            while let Some(v) = aw.ring.pop() {
                ring.push(v);
            }
            assert_eq!(ring.len(), total);
            // 跳过前 480 个样本（历史静音淡入段），其余按 RMS 折算幅度
            let body = &ring[480..];
            let amp = rms(body) * std::f64::consts::SQRT_2;
            let err_db = 20.0 * (amp / 1.0).abs().log10().abs().max(1e-12);
            assert!(
                err_db < 0.1,
                "adjust={adjust}: 12 kHz 幅度 {amp:.6}（{err_db:.3} dB）"
            );
        }
    }

    #[test]
    fn resampler_has_no_click_at_block_boundaries() {
        // 相位连续 + 多相插值 ⇒ 块与块之间不得出现台阶
        let mut aw = AudioWriter::for_test(48000);
        aw.set_ratio_adjust(0.003);
        for block in 0..20 {
            let pcm = tone_12k(480, block * 480);
            aw.write(&pcm, 48000);
        }
        let mut ring = Vec::new();
        while let Some(v) = aw.ring.pop() {
            ring.push(v);
        }
        // 12 kHz 在 48 kHz 下的最大相邻差 ≈ 2π×12k/48k ≈ 1.57
        for i in 200..ring.len() - 1 {
            let d = (ring[i + 1] - ring[i]).abs();
            assert!(d <= 1.75, "样本 {i} 处有台阶: Δ={d}");
        }
    }

    #[test]
    fn ratio_adjust_is_clamped() {
        let mut aw = AudioWriter::for_test(48000);
        aw.set_ratio_adjust(9.0);
        assert!((aw.current_ratio() - (1.0 + rtp::RESAMPLE_MAX_ADJUST)).abs() < 1e-12);
        aw.set_ratio_adjust(f64::NAN);
        assert_eq!(aw.current_ratio(), 1.0);
    }

    #[test]
    fn device_latency_never_exceeds_one_second() {
        let aw = AudioWriter::for_test(48000);
        assert_eq!(aw.device_latency_frames(), 0);
        aw.device_latency.store(
            in_flight_latency_frames(Duration::ZERO, 480, aw.device_rate),
            Ordering::Release,
        );
        assert_eq!(aw.device_latency_frames(), 480);
        assert_eq!(aw.device_latency_ms(), 10);
        aw.device_latency.store(
            in_flight_latency_frames(Duration::MAX, usize::MAX, aw.device_rate),
            Ordering::Release,
        );
        assert_eq!(
            aw.device_latency_frames(),
            48000,
            "异常时间戳必须被钳到 1 s"
        );
    }

    #[test]
    fn flush_clears_ring_and_resampler() {
        let mut aw = AudioWriter::for_test(48000);
        aw.write(&vec![0.1f32; 480], 48000);
        aw.flush();
        assert_eq!(aw.ring.len(), 0);
        // 测试里没有音频回调：手动落地 flush 请求并清掉旧样本
        aw.ring.apply_pending_flush();
        while aw.ring.pop().is_some() {}
        // 相位与历史已清零：同一块输入必须与"全新实例"逐样本一致
        let mut fresh = AudioWriter::for_test(48000);
        let pcm = tone_12k(480, 480);
        aw.write(&pcm, 48000);
        fresh.write(&pcm, 48000);
        let mut a = Vec::new();
        let mut f = Vec::new();
        while let Some(v) = aw.ring.pop() {
            a.push(v);
        }
        while let Some(v) = fresh.ring.pop() {
            f.push(v);
        }
        assert_eq!(a, f);
    }

    // ── 在途延迟 / 欠载门控 / 设备时钟一致快照 ──

    #[test]
    fn in_flight_latency_adds_the_exact_batch_being_submitted() {
        let ms = Duration::from_millis;
        assert_eq!(in_flight_latency_frames(ms(10), 480, 48_000), 960);
        assert_eq!(in_flight_latency_frames(ms(5), 441, 44_100), 661);
        // 非整微秒批次：原来换算到微秒再换回来，会把已经写入的 1 帧吃掉。
        assert_eq!(in_flight_latency_frames(Duration::ZERO, 1, 48_000), 1);
        assert_eq!(in_flight_latency_frames(Duration::ZERO, 128, 44_100), 128);
        assert_eq!(in_flight_latency_frames(Duration::ZERO, 1, 0), 1);
    }

    #[test]
    fn clock_anchor_preserves_qpc_timeline_across_stream_rebuilds() {
        let now = Instant::now();
        let mut aw = AudioWriter::for_test(48_000);
        let mut rebuilt = AudioWriter::for_test(48_000);
        let first = ClockAnchor {
            stream_ns: 170_000_000_000,
            local: now,
        };
        let second = ClockAnchor {
            stream_ns: first.stream_ns + 20_000_000_000,
            local: now + Duration::from_secs(20),
        };
        aw.clock_anchor = Some(first);
        rebuilt.clock_anchor = Some(second);
        for (writer, anchor) in [(&aw, first), (&rebuilt, second)] {
            assert_eq!(writer.device_clock_sample(), None);
            publish_clock_sample(
                &writer.clock_seq,
                &writer.device_clock_frames,
                &writer.device_clock_ns,
                480,
                post_write_clock_ns(anchor.stream_ns, 480, 48_000),
            );
            assert_eq!(
                writer.device_clock_sample(),
                Some((480, anchor.local + Duration::from_millis(10)))
            );
        }
        // 设备时刻比取锚点略早时应向前换算，而不是压成零或放弃。
        assert_eq!(
            second.to_local(second.stream_ns - 1_000_000),
            Some(second.local - Duration::from_millis(1))
        );
    }

    #[test]
    fn underrun_counts_only_while_playback_is_active() {
        // 空闲 / 预缓冲 / 停止：补静音不是欠载
        assert_eq!(underrun_frames(0, 480, false), 0);
        assert_eq!(underrun_frames(200, 480, false), 0);
        // 活跃期：缺多少帧记多少
        assert_eq!(underrun_frames(0, 480, true), 480);
        assert_eq!(underrun_frames(479, 480, true), 1);
        // 活跃期但写满：不算欠载
        assert_eq!(underrun_frames(480, 480, true), 0);
        let aw = AudioWriter::for_test(48_000);
        assert!(!aw.playback_active());
        aw.set_playback_active(true);
        assert!(aw.playback_active());
        aw.set_playback_active(false);
        assert!(!aw.playback_active());
    }

    #[test]
    fn clock_sample_is_published_as_one_consistent_pair() {
        use std::sync::atomic::AtomicBool;
        let seq = Arc::new(AtomicU64::new(0));
        let frames = Arc::new(AtomicU64::new(0));
        let ns = Arc::new(AtomicU64::new(0));
        // 尚未发布：ns=0 → None
        assert_eq!(
            read_clock_sample(&seq, &frames, &ns),
            None,
            "未发布时不得返回 (0, 0)"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (seq, frames, ns, stop) = (seq.clone(), frames.clone(), ns.clone(), stop.clone());
            std::thread::spawn(move || {
                for i in 1..200_000u64 {
                    let ns_val = i * 1_000;
                    // 不变量：frames 与 ns 满足可校验关系
                    publish_clock_sample(&seq, &frames, &ns, ns_val * 2, ns_val);
                }
                stop.store(true, Ordering::Release);
            })
        };
        let mut reads = 0u32;
        while !stop.load(Ordering::Acquire) || reads == 0 {
            if let Some((f, t)) = read_clock_sample(&seq, &frames, &ns) {
                assert_eq!(f, t * 2, "读到撕裂的 (frames, ns) 对");
                reads += 1;
            } else {
                std::hint::spin_loop();
            }
        }
        writer.join().unwrap();
        // 停止后最后一次稳定快照必须可读
        let (f, t) = read_clock_sample(&seq, &frames, &ns).expect("最终快照必须稳定");
        assert_eq!(f, t * 2);
        assert!(reads > 0);
    }

    // ── 审计修复回归：有界回收 / flush 顺序 / 写入后时钟 / panic 隔离 ──

    struct DropSignal(std::sync::mpsc::Sender<()>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn stream_init_timeout_cancels_and_drops_late_result() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        let caller = std::thread::spawn(move || {
            start_stream_thread(Duration::from_millis(250), move |cancel, deadline| {
                entered_tx.send(()).unwrap();
                // 模拟一次卡在设备枚举/配置的调用，直到调用方先返回。
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(cancel.load(Ordering::Acquire));
                assert!(output_init_remaining(&cancel, deadline).is_none());
                Ok(((), DropSignal(dropped_tx)))
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let err = caller.join().unwrap().unwrap_err();
        assert_eq!(err, AUDIO_INIT_TIMEOUT_MSG);
        release_tx.send(()).unwrap();
        dropped_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn stream_worker_keeps_ready_stream_until_cancelled() {
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        let (cancel, thread) = start_stream_thread(Duration::from_secs(2), move |cancel, _| {
            Ok((cancel, DropSignal(dropped_tx)))
        })
        .unwrap();
        assert!(matches!(
            dropped_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        cancel.store(true, Ordering::Release);
        thread.thread().unpark();
        assert!(join_thread_bounded(
            thread,
            Duration::from_secs(2),
            AUDIO_JOIN_POLL
        ));
        dropped_rx.try_recv().unwrap();
    }

    #[test]
    fn join_thread_bounded_joins_parked_thread_after_unpark() {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::Acquire) {
                std::thread::park();
            }
        });
        stop.store(true, Ordering::Release);
        handle.thread().unpark();
        assert!(
            join_thread_bounded(
                handle,
                Duration::from_millis(1000),
                Duration::from_millis(5)
            ),
            "已取消并唤醒的 park 线程应在界内 join 成功"
        );
    }

    #[test]
    fn join_thread_bounded_times_out_without_blocking() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let _ = release_rx.recv();
            let _ = done_tx.send(());
        });
        let started = Instant::now();
        assert!(
            !join_thread_bounded(handle, Duration::from_millis(60), Duration::from_millis(5)),
            "阻塞线程不得被 join 成功"
        );
        assert!(
            started.elapsed() < Duration::from_millis(1000),
            "有界等待超时后必须返回，不得无界阻塞"
        );
        // 释放阻塞线程，确保测试进程可正常退出
        drop(release_tx);
        done_rx
            .recv_timeout(Duration::from_millis(1000))
            .expect("释放后阻塞线程应退出");
    }

    #[test]
    fn len_reads_post_flush_watermark_before_flag_cleared() {
        let ring = Ring::with_frames(1024);
        for _ in 0..100 {
            ring.push(0.5);
        }
        ring.request_flush(); // pending target = head = 100
        // 模拟消费者已按 flush 推进 tail、但尚未 CAS 清 flush_to 的中间态
        ring.tail.store(100, Ordering::Release);
        assert_eq!(ring.flush_to.load(Ordering::Acquire), 100);
        assert_eq!(
            ring.len(),
            0,
            "中间态必须报 flush 后水位 0，而非 flush 前旧水位 100"
        );
        // 之后继续入环的新数据照常可见
        for _ in 0..20 {
            ring.push(0.25);
        }
        assert_eq!(ring.len(), 20);
    }

    #[test]
    fn apply_flush_does_not_swallow_newer_request() {
        let flag = AtomicUsize::new(100);
        // 消费者读到旧 target=100 后、CAS 之前，生产者投递了新请求 120
        flag.store(120, Ordering::Release);
        assert!(!clear_flush_flag(&flag, 100), "旧 target 的 CAS 必须失败");
        assert_eq!(
            flag.load(Ordering::Acquire),
            120,
            "新 flush 请求不得被旧落地吞掉"
        );
        // 下一次消费者落地新请求：成功清标志
        assert!(clear_flush_flag(&flag, 120));
        assert_eq!(flag.load(Ordering::Acquire), FLUSH_NONE);
        // 落地位置只接受可读区间中的目标（含 head）。
        assert_eq!(flushed_tail(120, 100, 130), 120);
        assert_eq!(flushed_tail(20, 100, 130), 100);
        assert_eq!(flushed_tail(20, 130, 130), 130);
        assert_eq!(flushed_tail(20, 200, 130), 20);
    }

    #[test]
    fn post_write_clock_ns_adds_batch_duration_and_saturates() {
        assert_eq!(post_write_clock_ns(0, 480, 48_000), 10_000_000);
        assert_eq!(post_write_clock_ns(1_000, 441, 44_100), 1_000 + 10_000_000);
        // 非法设备速率按 max(1) 处理不 panic
        let _ = post_write_clock_ns(1_000, 480, 0);
        // 饱和不回绕
        assert_eq!(post_write_clock_ns(u64::MAX - 1, 480, 48_000), u64::MAX);
        // 64 位的最大批次应饱和，32 位的最大批次仍可精确表示。
        let largest_batch_ns = (usize::MAX as u128 * 1_000_000_000).min(u64::MAX as u128);
        assert_eq!(
            post_write_clock_ns(0, usize::MAX, 1),
            largest_batch_ns as u64
        );
    }

    #[test]
    fn clock_sample_post_write_slope_stays_constant_with_variable_batches() {
        // 回归：设备真实速率恒定（48 kHz），但回调 need_frames 交替 480/960
        // （首回调还有大块 1920）。旧口径把本批写入后的 total 与批次开始时刻
        // 配对，斜率会在 2×/0.5× 之间跳动；补上本批时长后斜率精确为 48 kHz。
        const RATE: u32 = 48_000;
        let needs = [1920usize, 480, 960, 480, 960, 480, 960];
        let ns_at =
            |frames: usize| -> u64 { (frames as u64).saturating_mul(1_000_000_000) / RATE as u64 };
        let mut frames_before = 0usize;
        let mut old_samples = Vec::new();
        let mut new_samples = Vec::new();
        for &need in &needs {
            let pre_ns = ns_at(frames_before);
            frames_before += need;
            let total = frames_before as u64;
            old_samples.push((total, pre_ns));
            new_samples.push((total, post_write_clock_ns(pre_ns, need, RATE)));
        }
        for pair in new_samples.windows(2) {
            let (f0, t0) = pair[0];
            let (f1, t1) = pair[1];
            let df = f1 - f0;
            let dt = t1 - t0;
            assert_eq!(
                df as u128 * 1_000_000_000,
                dt as u128 * RATE as u128,
                "写入后口径斜率必须精确等于设备速率 (df={df}, dt={dt})"
            );
        }
        // 旧口径（不加批次时长）在交替批次处斜率明显偏离（2×/0.5×）
        let mut max_dev = 0.0f64;
        for pair in old_samples.windows(2) {
            let (f0, t0) = pair[0];
            let (f1, t1) = pair[1];
            let df = (f1 - f0) as f64;
            let dt = (t1 - t0) as f64;
            if dt > 0.0 {
                max_dev = max_dev.max((df * 1e9 / dt - RATE as f64).abs());
            }
        }
        assert!(
            max_dev > RATE as f64 * 0.5,
            "旧公式应明显偏离设备速率（最大偏差 {max_dev}）"
        );
    }

    #[test]
    fn catch_device_panic_returns_some_and_isolates_panics() {
        assert_eq!(catch_device_panic(|| 7u32), Some(7));
        let panicked = catch_device_panic(|| -> u32 { panic!("模拟 cpal 内部 panic") });
        assert!(panicked.is_none(), "panic 必须被隔离为 None");
        // panic 后调用方继续执行
        assert_eq!(catch_device_panic(|| "ok"), Some("ok"));
    }
}
