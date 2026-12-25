// 无锁 PCM 环 + cpal 输出回调
//
// v3 的时钟模型只有一条规则：**声卡是唯一音频时钟**。因此本模块只做四件事：
//   1. 提供一个无锁 SPSC 环，解码线程写、音频回调读；
//   2. 在回调里统计"真正交给声卡的帧数"（`played_frames`）与声卡自报的
//      "回调 → 实际发声"延迟（`device_latency_us`）——水位口径的一部分；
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
// 本模块**不做**任何离散丢样/插样：水位只由比率这一条连续量控制。
use crate::protocol::resampler::Resampler;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

/// 声卡时钟采样与本地 `Instant` 的公共基准。
///
/// cpal 的 WASAPI 后端在每次回调里调用 `IAudioClock::GetPosition`，并把
/// 返回的 QPC 位置放进 `OutputCallbackInfo::timestamp().playback`。这里把
/// 第一次回调的 playback 作为零点，之后用 `StreamInstant::duration_since`
/// 把设备播放位置换算到同一条 `Instant` 时间轴上。
static CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();

/// 回调把本批 `need_frames` 写进驱动后的设备在途时长（微秒）。
///
/// cpal 的 `playback - callback` 只含**写入前**设备队列里的帧 + 引擎延迟；
/// 本回调随后把这 `need_frames` 帧交给驱动并把 `played_frames` 前移同样多。
/// 若发布值不加本批，解码线程在回调后读到的
/// `ring（已扣本批）+ device_latency（未含本批）` 会系统性少算一整批（典型 10 ms），
/// 且 `played_frames - device_latency_frames` 会提前一个批次。
/// 补上本批后：`played_after - device_latency_post == 回调开始时的可听位置`，
/// 且 `ring + device_latency` 在“数据从环搬进驱动”这一步守恒。
fn in_flight_latency_us(pre_write_us: u64, need_frames: usize, device_rate: u32) -> u64 {
    let rate = device_rate.max(1) as u64;
    let batch_us = (need_frames as u64).saturating_mul(1_000_000) / rate;
    pre_write_us.saturating_add(batch_us)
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
    seq.fetch_add(1, Ordering::SeqCst);
    ns_field.store(ns, Ordering::Relaxed);
    frames_field.store(frames, Ordering::Relaxed);
    seq.fetch_add(1, Ordering::SeqCst);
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
        let s1 = seq.load(Ordering::SeqCst);
        if s1 & 1 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let ns = ns_field.load(Ordering::Relaxed);
        let frames = frames_field.load(Ordering::Relaxed);
        if seq.load(Ordering::SeqCst) != s1 {
            continue;
        }
        if ns == 0 {
            return None;
        }
        return Some((frames, ns));
    }
    None
}

// ═══════════════════════════════════════════════════════════════════
// 无锁 SPSC 环形缓冲
// 音频回调线程绝不能等待互斥锁（优先级反转 → 欠载爆音）。
// 单生产者（解码线程）写 head，单消费者（音频回调）写 tail，
// 元素用 AtomicU32 承载 f32 位模式，全部走安全 API，无需 unsafe。
//
// ⚠ 所有权铁律：`head` 只由生产者写，`tail` **只由消费者写**。
// 生产者要丢弃未播数据时必须走 `request_flush()`（写 `flush_to`），
// 由消费者在下次回调时落地。历史实现让生产者直接写 `tail`，破坏了
// 这条不变量：`len()` 的 head/tail 两次读取之间若插入一次生产者 flush，
// 相减会回绕成 `usize::MAX` → `filled_frames()` 恒大于预解码深度 →
// 解码线程永久停产（静默死锁，无日志）。
// ═══════════════════════════════════════════════════════════════════

/// `flush_to` 的"无挂起请求"哨兵
const FLUSH_NONE: usize = usize::MAX;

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
        if head.wrapping_sub(tail) >= self.capacity() {
            return false;
        }
        self.data[head & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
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

    /// 消费：无数据返回 None
    #[inline]
    fn pop(&self) -> Option<f32> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let bits = self.data[tail & self.mask].load(Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Some(f32::from_bits(bits))
    }

    /// 待播样本数。
    ///
    /// `head` 与 `tail` 是两次独立读取，必须做"读 tail → 读 head → 再读 tail"
    /// 的快照校验：只有两次 tail 一致，`head - tail` 才是有效快照。再做一次
    /// `saturating_sub` 兜底，绝不允许回绕成极大值。
    #[inline]
    fn len(&self) -> usize {
        loop {
            let tail = self.tail.load(Ordering::Acquire);
            let head = self.head.load(Ordering::Acquire);
            if self.tail.load(Ordering::Acquire) != tail {
                continue; // tail 在读取期间变化（flush 落地），重读
            }
            // 挂起的 flush 尚未落地时按落地后的水位报告，避免解码线程误判"已满"
            let pending = self.flush_to.load(Ordering::Acquire);
            let effective = if pending == FLUSH_NONE {
                tail
            } else {
                tail.max(pending.min(head))
            };
            return head.saturating_sub(effective);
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
    /// 消费者写自己的 `tail`，维持 `tail <= head` 不变量。
    #[inline]
    fn apply_pending_flush(&self) {
        let target = self.flush_to.swap(FLUSH_NONE, Ordering::Acquire);
        if target != FLUSH_NONE {
            let head = self.head.load(Ordering::Acquire);
            // `tail` 归消费者所有且**单调递增**：只允许前移。
            //
            // 生产者发出请求（`target = head`）到消费者落地之间，消费者可能
            // 还停留在上一次回调里继续 pop（生产者在期间又入环了几帧），
            // 从而已经越过 `target`。此时无条件写 `target` 会把 `tail` 拉回
            // 更早的位置：声卡会重放已经播过的样本（可听得到的一次 10 ms
            // 重播），`len()` 也会虚高，解码线程据此误判水位。
            //
            // `cur <= head` 是既有不变量，`target.min(head) <= head`，
            // 因此 `max` 之后仍满足 `tail <= head`。
            let cur = self.tail.load(Ordering::Relaxed);
            self.tail
                .store(cur.max(target.min(head)), Ordering::Release);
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
    /// 声卡自报延迟（微秒）：`timestamp().playback - timestamp().callback`。
    /// 这是本进程里唯一能拿到的"playhead 不含的那部分"实测值。
    device_latency_us: Arc<AtomicU64>,
    /// 设备时钟采样：`(设备帧, QPC 时刻相对于 CLOCK_EPOCH 的纳秒)`。
    /// 由音频回调在读取 `IAudioClock` 时间戳的同一刻写入，供前馈估计器
    /// 建立"媒体样本 ↔ 本地 Instant ↔ 设备进度"三者之间的可验证映射。
    ///
    /// 两个值用 `clock_seq` seqlock 成对发布：读侧看到一个一致的
    /// `(frames, ns)` 快照，不会把前后两次回调的帧数与时刻拼在一起。
    device_clock_frames: Arc<AtomicU64>,
    device_clock_ns: Arc<AtomicU64>,
    /// seqlock 序号（奇 = 正在写；偶 = 稳定）
    clock_seq: Arc<AtomicU64>,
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
    /// 发生重采样的块数（源采样率 ≠ 设备采样率）
    pub resampled: AtomicU64,
    /// 因环形缓冲满被丢弃的样本数
    pub dropped: AtomicU64,
    /// 因环形缓冲满而“丢弃未播数据”的次数（“最新优先”，见 `Ring::push_latest`）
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

    /// 声卡真实输出位置（设备帧，单调递增）。
    /// 欠载补的静音也计入——播放头必须等于"声卡播到哪里"，否则会永久落后。
    #[inline]
    pub fn played_frames(&self) -> u64 {
        self.played.load(Ordering::Acquire)
    }

    /// 声卡自报的"填缓冲 → 真正发声"延迟（设备帧），口径为**本批写入后**的在途量：
    /// 回调把本批 `need_frames` 交给驱动后发布，含该批与引擎/DMA 排队。
    ///
    /// 由音频回调从 cpal 的时间戳里读出来（`playback - callback`）再加本批时长，
    /// 未测量到时为 0。用它把 `played_frames` 折算成**可听位置**：
    /// `audible = played_frames - device_latency_frames()`（两者同为本批写入后口径）。
    #[inline]
    pub fn device_latency_frames(&self) -> u64 {
        let us = self.device_latency_us.load(Ordering::Acquire);
        let rate = self.device_rate.max(1) as u64;
        // 上限 1 秒：时间戳异常时宁可当作"没测到"，也不能让播放头倒退
        (us.saturating_mul(rate) / 1_000_000).min(rate)
    }

    /// 取一次设备时钟采样：`(已消费设备帧, 对应的 QPC/Instant 时刻)`。
    /// 时间来自 cpal 的 `IAudioClock::GetPosition` 时间戳，而不是解码线程
    /// 被调度到的 `Instant::now()`——后者会把线程唤醒抖动误当成设备速率差。
    pub fn device_clock_sample(&self) -> Option<(u64, Instant)> {
        let (frames, ns) = read_clock_sample(
            &self.clock_seq,
            &self.device_clock_frames,
            &self.device_clock_ns,
        )?;
        let epoch = *CLOCK_EPOCH.get()?;
        Some((frames, epoch + Duration::from_nanos(ns)))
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
    /// 返回**实际写入环的设备帧数**（调用方用它折算比率校正的媒体时间偏移）。
    ///
    /// 比率 = `源/设备 × (1 + adjust)`，`adjust` 由漂移控制器每 10 ms 更新。
    /// 采集/声卡时钟差就是这样被吸收掉的——不需要丢样或插样。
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

/// `build_stream` 的共享观测点集合。
///
/// 八个句柄打包成一个结构，而不是在参数表里排成八行：(1) 回调闭包只捕获一份
/// 数据；(2) 调用点不再有"同为 `&Arc<AtomicU64>` 的两个参数传反"的空间。
#[derive(Clone)]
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
    shared: &StreamShared,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    // 拆包时把 Weak/Arc 按名字绑定到与原签名同名的局部量，
    // 回调体因此保持一字不改。
    let StreamShared {
        ring,
        stats,
        played,
        latency,
        clock_frames,
        clock_ns,
        clock_seq,
        playback_active,
        waker,
        failed,
    } = shared.clone();
    let device_rate = config.sample_rate;
    // 第一次回调的 playback 位置作为设备时钟零点；回调闭包私有，无锁。
    let mut playback_base: Option<cpal::StreamInstant> = None;
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                // 回调约束：无锁、无分配、不调用 Opus、不写日志、不做复杂计算
                let need_frames = data.len() / channels;
                let mut filled = 0usize;
                let mut idx = 0usize;

                // 声卡自报延迟：数据"填进缓冲"到"真正出声"的间隔。
                // WASAPI 侧由 IAudioClock 给出，已包含引擎缓冲与 DMA 排队。
                // 这是回答"playhead_ts 含不含 DMA 缓冲"的唯一实测口径。
                let ts = info.timestamp();
                let d = ts.playback.duration_since(ts.callback);
                let pre_write_us = d.as_micros().min(u64::MAX as u128) as u64;
                // 在途量以“本批写入后”的口径发布：加上 need_frames 的时长，
                // 与随后前移的 `played_frames`、已从环弹出的本批保持一致。
                let us = in_flight_latency_us(pre_write_us, need_frames, device_rate);
                // IAudioClock 的播放位置 → 同一条 Instant 时间轴。
                let _ = CLOCK_EPOCH.get_or_init(Instant::now);
                let base = match playback_base {
                    Some(base) => base,
                    None => {
                        playback_base = Some(ts.playback);
                        ts.playback
                    }
                };
                let d = ts.playback.duration_since(base);
                let clock_ns_value = d.as_nanos().min(u64::MAX as u128) as u64;

                // 生产者只能"请求"丢弃（flush），由消费者在这里落地
                if let Some(ring) = ring.upgrade() {
                    ring.apply_pending_flush();
                    for _ in 0..need_frames {
                        match ring.pop() {
                            Some(sample) => {
                                let value = T::from_sample(sample);
                                for _ in 0..channels {
                                    data[idx] = value;
                                    idx += 1;
                                }
                                filled += 1;
                            }
                            None => break,
                        }
                    }
                }

                // 播放头 = 声卡**真实输出位置**。欠载时声卡仍在按实时输出静音，
                // 这些帧同样占据媒体时间线，必须计入：只统计真实 PCM 会让播放头
                // 永久落后欠载量，抖动缓冲的有效水位被被动抬高，PLC 触发点随之
                // 推迟，形成"欠载 → 延迟增大 → 更易欠载"的正反馈。
                let total = match played.upgrade() {
                    Some(p) => {
                        p.fetch_add(need_frames as u64, Ordering::Release) + need_frames as u64
                    }
                    None => 0,
                };

                // 设备在途量与时钟采样成对发布：先落地“写入后”延迟（此时本批已
                // 从环移入驱动），再用 seqlock 发布 (frames, ns)，与 played 前移一致。
                latency.store(us, Ordering::Release);
                publish_clock_sample(&clock_seq, &clock_frames, &clock_ns, total, clock_ns_value);

                if filled < need_frames {
                    data[idx..].fill(T::EQUILIBRIUM);
                    let missing = underrun_frames(
                        filled,
                        need_frames,
                        playback_active.load(Ordering::Acquire),
                    );
                    if missing > 0
                        && let Some(st) = stats.upgrade()
                    {
                        st.underrun.fetch_add(missing, Ordering::Relaxed);
                    }
                }

                // 唤醒解码线程：播放头已经前移，该继续拉帧了。
                // `unpark()` 在解码线程未休眠时只是一次原子置位（无锁、无分配）；
                // 只有当它确实处于 park 时才触发一次内核唤醒。
                if let Some(thread) = waker.get() {
                    thread.unpark();
                }
            },
            move |_err| {
                // 回调约束：只置位，不加锁、不写日志；由解码线程负责重建。
                failed.store(true, Ordering::Release);
            },
            None,
        )
        .map_err(|e| format!("创建流失败: {e}"))
}

/// 打开输出设备并启动播放线程。
/// `stats` 由调用方持有（进程级单例），音频回调通过 `Weak` 上报欠载。
pub fn start_audio(stats: Arc<AudioStats>) -> Result<AudioWriter, String> {
    let device = find_vb_cable_device()
        .or_else(|| cpal::default_host().default_output_device())
        .ok_or("无可用音频输出设备")?;

    let supported_config = pick_output_config(&device)?;
    let sample_format = supported_config.sample_format();
    let supported_buffer = *supported_config.buffer_size();

    let mut stream_config: StreamConfig = if supported_config.min_sample_rate() <= 48_000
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
    // `playback - callback`（见 `device_latency_us`）。
    let want_frames = (actual_rate / 100).max(1); // 10 ms
    let min_frames = match supported_buffer {
        cpal::SupportedBufferSize::Range { min, .. } => min,
        cpal::SupportedBufferSize::Unknown => 1,
    };
    let buffer_frames = want_frames.max(min_frames);
    stream_config.buffer_size = BufferSize::Fixed(buffer_frames);

    // 容量 341 ms（48 kHz 下 16384 帧），远大于 200 ms 下限；
    // **不预填静音**：预缓冲由抖动缓冲负责，回调在无数据时输出静音且不推进播放头。
    let ring = Arc::new(Ring::with_frames((actual_rate as usize * 341) / 1000));
    let played = Arc::new(AtomicU64::new(0));
    let device_latency_us = Arc::new(AtomicU64::new(0));
    let device_clock_frames = Arc::new(AtomicU64::new(0));
    let device_clock_ns = Arc::new(AtomicU64::new(0));
    let clock_seq = Arc::new(AtomicU64::new(0));
    let playback_active = Arc::new(AtomicBool::new(false));
    let waker: Arc<OnceLock<Thread>> = Arc::new(OnceLock::new());
    let failed = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));

    let (err_tx, err_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

    let ring_weak = Arc::downgrade(&ring);
    let stats_weak = Arc::downgrade(&stats);
    let played_weak = Arc::downgrade(&played);
    let shared = StreamShared {
        ring: ring_weak,
        stats: stats_weak,
        played: played_weak,
        latency: device_latency_us.clone(),
        clock_frames: device_clock_frames.clone(),
        clock_ns: device_clock_ns.clone(),
        clock_seq: clock_seq.clone(),
        playback_active: playback_active.clone(),
        waker: waker.clone(),
        failed: failed.clone(),
    };

    let cancel_thread = cancel.clone();
    let audio_thread = std::thread::Builder::new()
        .name("udp2cal-audio".into())
        .spawn(move || {
            // 固定 10 ms 失败（驱动拒绝该周期）时退回驱动默认值，
            // 绝不让"低延迟优化"变成"打不开设备"
            let mut last_err = String::new();
            let mut chosen = None;
            for bs in [BufferSize::Fixed(buffer_frames), BufferSize::Default] {
                let mut cfg = stream_config;
                cfg.buffer_size = bs;
                let built = match sample_format {
                    SampleFormat::F32 => build_stream::<f32>(&device, &cfg, &shared),
                    SampleFormat::I16 => build_stream::<i16>(&device, &cfg, &shared),
                    SampleFormat::U16 => build_stream::<u16>(&device, &cfg, &shared),
                    SampleFormat::I32 => build_stream::<i32>(&device, &cfg, &shared),
                    other => Err(format!("不支持的输出采样格式: {other}")),
                };
                match built {
                    Ok(s) => {
                        chosen = Some(s);
                        break;
                    }
                    Err(e) => last_err = e,
                }
            }
            let Some(stream) = chosen else {
                let _ = err_tx.send(Err(last_err));
                return;
            };
            if let Err(e) = stream.play() {
                let _ = err_tx.send(Err(format!("播放失败: {e}")));
                return;
            }
            let _ = err_tx.send(Ok(()));
            // 取消后立即释放流：超时的初始化线程不能把流永久泄漏在 park 里。
            while !cancel_thread.load(Ordering::Acquire) {
                std::thread::park();
            }
            drop(stream);
        })
        .map_err(|e| format!("线程创建失败: {e}"))?;

    match err_rx.recv_timeout(Duration::from_millis(2500)) {
        Ok(Ok(())) => Ok(AudioWriter {
            ring,
            device_rate: actual_rate,
            stats,
            played,
            device_latency_us,
            device_clock_frames,
            device_clock_ns,
            clock_seq,
            playback_active,
            waker,
            failed,
            cancel,
            stream_thread: Some(audio_thread),
            source_rate: 0,
            resampler: Resampler::new(1),
            resample_buf: Vec::with_capacity(4096),
        }),
        Ok(Err(e)) => Err(e),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 设备打开可能永久阻塞（驱动/音频服务挂起）：有界等待后放弃这次初始化。
            // 置取消并唤醒线程；线程若稍后完成构建会自行 drop 流，不会泄漏。
            cancel.store(true, Ordering::Release);
            audio_thread.thread().unpark();
            Err("音频初始化超时（设备无响应）".into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("音频线程异常退出".into()),
    }
}

impl Drop for AudioWriter {
    fn drop(&mut self) {
        // 重建/退出时先停旧流，再 join。线程只在 park 或构建中，取消后很快退出；
        // 构建阶段即使卡住也不会阻塞正常的失败重建路径（该路径不持有 Writer）。
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.stream_thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// VB-Cable 的播放端点名为 "CABLE Input"：应用写入它，对端从 "CABLE Output" 录制。
const VB_CABLE_RENDER_NAME: &str = "CABLE Input";

pub fn detect_vb_cable() -> bool {
    find_vb_cable_device().is_some()
}

fn find_vb_cable_device() -> Option<cpal::Device> {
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

// ═══════════════════════════════════════════════════════════════════
// 单元测试：环形缓冲与固定比率重采样
// ═══════════════════════════════════════════════════════════════════

/// 仅测试：不打开真实声卡的 AudioWriter（供本文件与 session::audio 的测试构造）。
#[cfg(test)]
impl AudioWriter {
    pub(crate) fn for_test(device_rate: u32) -> Self {
        Self {
            ring: Arc::new(Ring::with_frames(device_rate as usize)),
            device_rate,
            stats: Arc::new(AudioStats::default()),
            played: Arc::new(AtomicU64::new(0)),
            device_latency_us: Arc::new(AtomicU64::new(0)),
            device_clock_frames: Arc::new(AtomicU64::new(0)),
            device_clock_ns: Arc::new(AtomicU64::new(0)),
            clock_seq: Arc::new(AtomicU64::new(0)),
            playback_active: Arc::new(AtomicBool::new(false)),
            waker: Arc::new(OnceLock::new()),
            failed: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            stream_thread: None,
            source_rate: 0,
            resampler: Resampler::new(1),
            resample_buf: Vec::new(),
        }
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
    fn forty_four_one_device_upsamples_48k_input() {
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
        aw.device_latency_us.store(10_000, Ordering::Release); // 10 ms
        assert_eq!(aw.device_latency_frames(), 480);
        assert_eq!(aw.device_latency_ms(), 10);
        aw.device_latency_us.store(u64::MAX, Ordering::Release);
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
    fn in_flight_latency_adds_the_batch_being_submitted() {
        // cpal 的 playback-callback 只含写入前排队；提交 480 帧后补 10 ms，
        // 与 played_frames 的前移量一致（48k / 44.1k 同口径）
        assert_eq!(in_flight_latency_us(10_000, 480, 48_000), 20_000);
        assert_eq!(in_flight_latency_us(0, 480, 48_000), 10_000);
        // 44.1 kHz 下 441 帧 = 10 ms（整数除法截断到 9999，可接受）
        let us = in_flight_latency_us(5_000, 441, 44_100);
        assert!((us..=5_000 + 10_000).contains(&us));
        // 设备速率非法不 panic
        let _ = in_flight_latency_us(1_000, 480, 0);
        // 饱和：异常大时间戳不得回绕
        assert_eq!(
            in_flight_latency_us(u64::MAX, 480, 48_000),
            u64::MAX,
            "必须饱和"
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
}
