//! 诊断计数器与周期统计日志。
//!
//! 纯遥测原子量（电平、延迟、收包计数）集中在这里；会话级计数器
//! （音频 / 抖动缓冲 / 反向链路）随 `Session` 走，日志函数显式接收它。

use crate::logf;
use crate::protocol;
use crate::session::Session;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

/// 音频电平（dBFS），解码线程每 100 ms 更新一次
pub(crate) static AUDIO_LEVEL_DB: AtomicU32 = AtomicU32::new((-60.0f32).to_bits());

/// 总延迟估算（ms）：`now − audible_ts` 对应帧到达本机的时刻。
///
/// 口径说明：这是接收端**唯一**能在本地测到的延迟——发送端采集到发包、
/// 以及单程网络时延，在没有跨设备时钟的情况下无法测出，不计入。
/// `audible_ts` 已经扣掉了 PCM 环与声卡排队对应的媒体量，因此
/// `now − arrival(audible_ts)` 本身（即缓冲水位 + 声卡缓冲的合并值）
/// 就是听感延迟，**不再叠加**声卡延迟（旧公式会把声卡等待算两遍）。
pub(crate) static LATENCY_MS: AtomicU32 = AtomicU32::new(0);
/// 当前重采样比率微调量（f32 位模式，±0.005）
pub(crate) static DRIFT_ADJUST_BITS: AtomicU32 = AtomicU32::new(0);

/// 用 Opus 带内 FEC 重建成功的帧数（每个统计窗口清零，诊断用）
pub(crate) static FEC_FRAMES: AtomicU64 = AtomicU64::new(0);

// ── 解码线程水位/比率快照（seqlock）──
//
// 解码线程只写原子量，日志统一由 UI 线程在 `log_periodic_stats` 里输出：
// 实时线程每 10 s 同步写盘，在慢盘/日志轮转时会阻塞超过 PCM 环的 40 ms，
// 造成周期性的可闻欠载（capture.rs 同样禁止发送线程写日志）。
//
// 多个字段必须成组一致（例如水位分解与目标/设备延迟同属一次 tick），
// 用 seqlock 发布：写者先以 `DECODE_SEQ` 的 `compare_exchange_weak` 把偶数
// 序号占为奇数（成功 `AcqRel`、失败 `Relaxed` 并重读重试，遇奇序号自旋）
// 获得写者权，因此任意时刻至多一个写者——解码线程与 `reset_session_state`
// 可并发调用；写字段（Relaxed）后把序号置回偶数（`Release`）。读方先
// `Acquire` 读偶数序号，读字段后 `fence(Acquire)` 再 `Acquire` 复核序号
// 一致才采用。
static DECODE_SEQ: AtomicU32 = AtomicU32::new(0);
static DECODE_JB_WATER_MS: AtomicU32 = AtomicU32::new(0);
static DECODE_PIPE_MS: AtomicU32 = AtomicU32::new(0);
static DECODE_WATER_TARGET_MS: AtomicU32 = AtomicU32::new(0);
static DECODE_DEVICE_MS: AtomicU32 = AtomicU32::new(0);
/// 反馈 Δu / 前馈 r̂ / σ（ppm，f64 位模式）
static DECODE_DU_PPM_BITS: AtomicU64 = AtomicU64::new(0);
static DECODE_FF_PPM_BITS: AtomicU64 = AtomicU64::new(0);
static DECODE_SIGMA_PPM_BITS: AtomicU64 = AtomicU64::new(0);
static DECODE_BUCKETS: AtomicU32 = AtomicU32::new(0);

/// 解码线程一次 tick 的水位/比率快照（成组一致）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct DecodeSnapshot {
    pub jb_water_ms: u32,
    pub pipe_ms: u32,
    pub water_target_ms: u32,
    pub device_ms: u32,
    pub du_ppm: f64,
    pub ff_ppm: f64,
    pub sigma_ppm: f64,
    pub buckets: u32,
}

/// 发布一次解码快照（seqlock，写者权由序号 CAS 互斥，见上方说明）。
pub(crate) fn publish_decode_snapshot(s: &DecodeSnapshot) {
    let mut seq = DECODE_SEQ.load(Ordering::Relaxed);
    loop {
        if seq & 1 != 0 {
            // 另一写者正在发布：短暂自旋后重读
            std::hint::spin_loop();
            seq = DECODE_SEQ.load(Ordering::Relaxed);
            continue;
        }
        match DECODE_SEQ.compare_exchange_weak(
            seq,
            seq.wrapping_add(1),
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(cur) => seq = cur,
        }
    }
    DECODE_JB_WATER_MS.store(s.jb_water_ms, Ordering::Relaxed);
    DECODE_PIPE_MS.store(s.pipe_ms, Ordering::Relaxed);
    DECODE_WATER_TARGET_MS.store(s.water_target_ms, Ordering::Relaxed);
    DECODE_DEVICE_MS.store(s.device_ms, Ordering::Relaxed);
    DECODE_DU_PPM_BITS.store(s.du_ppm.to_bits(), Ordering::Relaxed);
    DECODE_FF_PPM_BITS.store(s.ff_ppm.to_bits(), Ordering::Relaxed);
    DECODE_SIGMA_PPM_BITS.store(s.sigma_ppm.to_bits(), Ordering::Relaxed);
    DECODE_BUCKETS.store(s.buckets, Ordering::Relaxed);
    DECODE_SEQ.store(seq.wrapping_add(2), Ordering::Release);
}

/// 读取一次一致的解码快照；写者正在发布（奇数序号）或期间被改写则重试。
pub(crate) fn decode_snapshot() -> DecodeSnapshot {
    loop {
        let v1 = DECODE_SEQ.load(Ordering::Acquire);
        if v1 & 1 != 0 {
            continue;
        }
        let snap = DecodeSnapshot {
            jb_water_ms: DECODE_JB_WATER_MS.load(Ordering::Relaxed),
            pipe_ms: DECODE_PIPE_MS.load(Ordering::Relaxed),
            water_target_ms: DECODE_WATER_TARGET_MS.load(Ordering::Relaxed),
            device_ms: DECODE_DEVICE_MS.load(Ordering::Relaxed),
            du_ppm: f64::from_bits(DECODE_DU_PPM_BITS.load(Ordering::Relaxed)),
            ff_ppm: f64::from_bits(DECODE_FF_PPM_BITS.load(Ordering::Relaxed)),
            sigma_ppm: f64::from_bits(DECODE_SIGMA_PPM_BITS.load(Ordering::Relaxed)),
            buckets: DECODE_BUCKETS.load(Ordering::Relaxed),
        };
        fence(Ordering::Acquire);
        let v2 = DECODE_SEQ.load(Ordering::Acquire);
        if v1 == v2 {
            return snap;
        }
    }
}

// ── 阶跃吸收事件（解码线程发布、UI 线程消费、复位路径清零）──
//
// 事件槽由多个原子字段成组构成，发布/取走/复位都必须在内部自旋锁内完成，
// 避免并发读写拼出半写字段（例如裁剪事件与 reset 交错）。
// 锁无分配、不进内核；临界区仅数次原子读写，实时解码线程最多短暂自旋。
const STEP_EVENT_NONE: u8 = 0;
const STEP_EVENT_TRIMMED: u8 = 1;
const STEP_EVENT_LIMITED: u8 = 2;
static STEP_LOCK: AtomicBool = AtomicBool::new(false);
static STEP_EVENT: AtomicU8 = AtomicU8::new(STEP_EVENT_NONE);

struct StepLock;

impl StepLock {
    fn acquire() -> Self {
        while STEP_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        StepLock
    }
}

impl Drop for StepLock {
    fn drop(&mut self) {
        STEP_LOCK.store(false, Ordering::Release);
    }
}

static STEP_BEFORE_MS: AtomicU32 = AtomicU32::new(0);
static STEP_WANT: AtomicU32 = AtomicU32::new(0);
static STEP_SKIPPED: AtomicU32 = AtomicU32::new(0);
static STEP_WATER_MS: AtomicU32 = AtomicU32::new(0);
static STEP_TRIMS: AtomicU64 = AtomicU64::new(0);
static STEP_WINDOW_TRIMS: AtomicU32 = AtomicU32::new(0);

/// 一次阶跃吸收事件。
///
/// `Trimmed` 的 `before_ms`/`water_ms` 均为**占槽总水位**
/// （`occupancy_ms + pipe_ms`）口径：`before_ms` 在裁剪前、`water_ms` 在
/// 裁剪循环结束且 `jb.pull` 之前取值，同一算法可比。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepEvent {
    Trimmed {
        skipped: u32,
        want: u32,
        before_ms: u32,
        water_ms: u32,
        trims: u64,
    },
    Limited {
        before_ms: u32,
        window_trims: u32,
    },
}

/// 是否有尚未被 UI 消费的阶跃事件（只读，无锁 Acquire 即可）。
pub(crate) fn has_pending_step_event() -> bool {
    STEP_EVENT.load(Ordering::Acquire) != STEP_EVENT_NONE
}

/// 发布一次阶跃事件（解码线程调用，与 UI 取走/复位互斥）。
///
/// 事件槽已被占用（UI 尚未消费）时不写任何字段并返回 `false`：未读事件
/// 不会被覆盖。字段只在事件槽为 NONE 时写入、读方读完字段才清事件，
/// 形成所有权交接；整个读写都在 `StepLock` 内，任何线程都不会看到半写字段。
pub(crate) fn publish_step_event(ev: StepEvent) -> bool {
    let _g = StepLock::acquire();
    if STEP_EVENT.load(Ordering::Acquire) != STEP_EVENT_NONE {
        return false;
    }
    match ev {
        StepEvent::Trimmed {
            skipped,
            want,
            before_ms,
            water_ms,
            trims,
        } => {
            STEP_BEFORE_MS.store(before_ms, Ordering::Relaxed);
            STEP_WANT.store(want, Ordering::Relaxed);
            STEP_SKIPPED.store(skipped, Ordering::Relaxed);
            STEP_WATER_MS.store(water_ms, Ordering::Relaxed);
            STEP_TRIMS.store(trims, Ordering::Relaxed);
            STEP_EVENT.store(STEP_EVENT_TRIMMED, Ordering::Release);
        }
        StepEvent::Limited {
            before_ms,
            window_trims,
        } => {
            STEP_BEFORE_MS.store(before_ms, Ordering::Relaxed);
            STEP_WINDOW_TRIMS.store(window_trims, Ordering::Relaxed);
            STEP_EVENT.store(STEP_EVENT_LIMITED, Ordering::Release);
        }
    }
    true
}

/// 取走尚未消费的阶跃事件；无事件返回 `None`。
pub(crate) fn take_step_event() -> Option<StepEvent> {
    let _g = StepLock::acquire();
    let kind = STEP_EVENT.load(Ordering::Acquire);
    if kind == STEP_EVENT_NONE {
        return None;
    }
    let ev = match kind {
        STEP_EVENT_TRIMMED => Some(StepEvent::Trimmed {
            skipped: STEP_SKIPPED.load(Ordering::Relaxed),
            want: STEP_WANT.load(Ordering::Relaxed),
            before_ms: STEP_BEFORE_MS.load(Ordering::Relaxed),
            water_ms: STEP_WATER_MS.load(Ordering::Relaxed),
            trims: STEP_TRIMS.load(Ordering::Relaxed),
        }),
        STEP_EVENT_LIMITED => Some(StepEvent::Limited {
            before_ms: STEP_BEFORE_MS.load(Ordering::Relaxed),
            window_trims: STEP_WINDOW_TRIMS.load(Ordering::Relaxed),
        }),
        _ => None,
    };
    STEP_EVENT.store(STEP_EVENT_NONE, Ordering::Release);
    ev
}

/// RTP 接收计数（诊断用，进程累计；会话边界复位不清零）
pub(crate) static RTP_RX_PACKETS: AtomicU64 = AtomicU64::new(0);
pub(crate) static RTP_RX_DROPPED: AtomicU64 = AtomicU64::new(0);

/// 会话边界复位诊断状态（`reset_to_ready`、`check_peer_timeout` 与
/// `handle_control` 的 `outcome.new_session` 边界调用）。
///
/// 清零随会话变化的电平/延迟/阶跃事件/解码快照与反向统计窗口，丢弃上一
/// 会话未消费的数据；`RTP_RX_PACKETS`/`RTP_RX_DROPPED` 是日志里标注
/// “累计接收”的进程累计值，**保留**不清。`STEP_*` 在 `StepLock` 内清零，
/// 解码快照经 `publish_decode_snapshot` 的序号 CAS 发布，均可与解码线程
/// 并发调用。
pub(crate) fn reset_session_state(session: &Session) {
    AUDIO_LEVEL_DB.store((-60.0f32).to_bits(), Ordering::Relaxed);
    LATENCY_MS.store(0, Ordering::Relaxed);
    DRIFT_ADJUST_BITS.store(0, Ordering::Relaxed);
    FEC_FRAMES.store(0, Ordering::Relaxed);
    {
        let _g = StepLock::acquire();
        STEP_EVENT.store(STEP_EVENT_NONE, Ordering::Release);
        STEP_BEFORE_MS.store(0, Ordering::Relaxed);
        STEP_WANT.store(0, Ordering::Relaxed);
        STEP_SKIPPED.store(0, Ordering::Relaxed);
        STEP_WATER_MS.store(0, Ordering::Relaxed);
        STEP_TRIMS.store(0, Ordering::Relaxed);
        STEP_WINDOW_TRIMS.store(0, Ordering::Relaxed);
    }
    publish_decode_snapshot(&DecodeSnapshot::default());
    // 丢弃上一会话未消费的反向统计窗口
    let _ = session.take_reverse_stats();
}

/// 每 30 s 落一次诊断日志：音频计数器 + RTP/抖动缓冲计数器 + 反向链路。
/// 调用方负责计时（UI 线程，避免在实时线程里做文件 I/O）。
pub(crate) fn log_periodic_stats(session: &Session) {
    let s = session.audio_stats().snapshot();
    let (j, water, lost, expected) = {
        let jb = session.jitter();
        (
            jb.stats,
            jb.water_ms(),
            jb.lost_estimate(),
            jb.expected_packets(),
        )
    };
    let peer = session.p2p();
    // 同一窗口只取一次：`[Audio] 延迟` 与 `[Latency]` 必须复用同值，
    // 避免两次加载之间被解码线程更新而导致两行口径不一致。
    let latency_ms = LATENCY_MS.load(Ordering::Relaxed);
    let drift_adjust = f32::from_bits(DRIFT_ADJUST_BITS.load(Ordering::Relaxed));
    // 解码线程快照（原每 10 s 的 [Latency] 行，搬到 UI 线程输出）；声卡延迟
    // 随快照一起取，`[Audio] 延迟` 与 `[Latency]` 两行复用同一值。
    let snap = decode_snapshot();
    logf!(
        "[Audio] 统计 块={} 重采样={} 丢样={} 满丢旧数据={} 欠载={}",
        s.writes,
        s.resampled,
        s.dropped,
        s.flush_on_full,
        s.underrun
    );
    logf!(
        "[Audio] 延迟≈{}ms（含声卡 {}ms）比率微调 {:+.3}%",
        latency_ms,
        snap.device_ms,
        drift_adjust * 100.0
    );
    let total_water = snap.jb_water_ms.saturating_add(snap.pipe_ms);
    logf!(
        "[Latency] 总延迟≈{}ms（水位 {}ms = 抖动 {} + 解码+声卡 {}，目标 {}）声卡 {}ms 比率 {:+.3}%（反馈 {:+.0}ppm / 前馈 {:+.1}ppm，σ {:.1}ppm，{} 桶，阶跃裁剪 {} 帧）",
        latency_ms,
        total_water,
        snap.jb_water_ms,
        snap.pipe_ms,
        snap.water_target_ms,
        snap.device_ms,
        drift_adjust * 100.0,
        snap.du_ppm,
        snap.ff_ppm,
        snap.sigma_ppm,
        snap.buckets,
        j.step_trims,
    );
    // 阶跃吸收事件（原解码线程内联日志，同样搬到 UI 线程）
    match take_step_event() {
        Some(StepEvent::Trimmed {
            skipped,
            want,
            before_ms,
            water_ms,
            trims,
        }) => {
            logf!(
                "[Step] 阶跃吸收：整帧跳 {} / {} 帧（{}ms），总水位（占槽+解码环+声卡）{}→{}ms，累计 {} 帧",
                skipped,
                want,
                skipped * protocol::rtp::FRAME_MS,
                before_ms,
                water_ms,
                trims
            );
        }
        Some(StepEvent::Limited {
            before_ms,
            window_trims,
        }) => {
            logf!(
                "[Step] 水位 {}ms（目标 {}）命中阶跃吸收，但每分钟 {} 次限额已满（本窗口已用 {} 次）：本次只记录不裁剪",
                before_ms,
                snap.water_target_ms,
                protocol::rtp::STEP_TRIM_MAX_PER_MIN,
                window_trims
            );
        }
        None => {}
    }
    logf!(
        "[RTP] 收={} 字节={} 迟到={} 重复={} 溢出={} 重同步={} PLC={}(hold {}) 峰值={} FEC={} 水位={}ms SSRC={:#010x}",
        j.received,
        j.bytes,
        j.late,
        j.duplicate,
        j.overflow,
        j.resyncs,
        j.plc_frames,
        j.hold_frames,
        j.max_plc_run,
        FEC_FRAMES.swap(0, Ordering::Relaxed),
        water,
        peer.forward_ssrc
    );
    // 丢包估计 = 期望包数（自上次重同步起的序号跨度）− 成功入槽包数：
    // 差额主要对应未到达的包；重复、迟到、溢出都不会抬高它（详见
    // `JitterBuffer::lost_estimate`），旁边那些是进程累计计数。
    let loss_pct = if expected > 0 {
        lost as f64 * 100.0 / expected as f64
    } else {
        0.0
    };
    logf!(
        "[RTP] 丢包≈{}/{}（{:.1}%）：分子=期望包数−入槽包数（自上次重同步起，主要是未到达；迟到/重复/溢出不抬高它，旁边计数为累计值）",
        lost,
        expected,
        loss_pct
    );
    logf!(
        "[RTP] 丢包/非法包={} 累计接收={}",
        RTP_RX_DROPPED.load(Ordering::Relaxed),
        RTP_RX_PACKETS.load(Ordering::Relaxed)
    );
    // 反向链路统计由 UI 线程汇总：发送线程内**不得**做文件 I/O，
    // 否则一次慢写盘就会打断 RTP（实测每 30 s 一次破音）
    let r = session.take_reverse_stats();
    // wait/read 每次发送循环都累加（含静音期），按循环数均分；encode/send
    // 只在真正组帧编码时发生，仍按帧数均分。
    logf!(
        "[Reverse] 30s: 包={} 字节={} 编码错误={} 超限={} 丢样={} 发送错误={} 发送中断={} 帧={} 均值us(wait/read按循环,encode/send按帧)={:.0}/{:.0}/{:.0}/{:.0} 积压峰值={}ms",
        r.packets,
        r.bytes,
        r.encode_errors,
        r.oversize,
        r.dropped_samples,
        r.send_errors,
        r.gaps,
        r.frames,
        r.avg_loop_us(r.wait_us),
        r.avg_loop_us(r.read_us),
        r.avg_us(r.encode_us),
        r.avg_us(r.send_us),
        r.max_backlog / 2 * 10 / 480
    );
    // 本地丢样与编码超限是“本机造成的丢帧”（CPU 被抢占导致
    // 装配缓冲写满、或码率超过 1275 字节/帧上限），不是网络丢包：
    // 只在实际发生时单独告警，否则埋在 30 s 汇总行末尾等于看不见。
    if r.dropped_samples > 0 || r.oversize > 0 {
        logf!(
            "[Reverse] 警告: 本地丢样={}ms 编码超限={}帧 —— 丢样看 CPU 抢占/装配缓冲，超限看码率是否超过 1275 字节/帧",
            r.dropped_samples / 2 * 10 / 480,
            r.oversize
        );
    }
    // 节拍迟到量（借鉴 Sunshine 的 "Sleep overshoot"）：
    // 只报 min/max/avg，不做 EWMA——偶发的百毫秒级卡顿才是最该看见的。
    if r.late_n > 0 || r.reanchors > 0 {
        logf!(
            "[Pacer] 30s: 节拍迟到 min/avg/max={}/{}/{}us 帧={} 重锚={}",
            r.late_min_us,
            r.late_avg_us(),
            r.late_max_us,
            r.late_n,
            r.reanchors
        );
    }
}

#[cfg(test)]
pub(crate) static DIAG_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_event_publish_take_handshake_preserves_unread_event() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_step_event();
        let first = StepEvent::Trimmed {
            skipped: 4,
            want: 5,
            before_ms: 240,
            water_ms: 200,
            trims: 7,
        };
        assert!(publish_step_event(first));
        assert!(has_pending_step_event());
        let second = StepEvent::Limited {
            before_ms: 300,
            window_trims: 3,
        };
        assert!(
            !publish_step_event(second),
            "未读事件存在时不得覆盖，也不得写入字段"
        );
        assert_eq!(
            take_step_event(),
            Some(first),
            "原事件字段不得被第二次发布覆盖"
        );
        assert!(!has_pending_step_event());
        assert_eq!(take_step_event(), None);

        // 限额事件各字段同样可往返
        assert!(publish_step_event(second));
        assert_eq!(take_step_event(), Some(second));
        assert_eq!(take_step_event(), None);
    }

    #[test]
    fn reset_session_state_resets_session_counters_but_keeps_rtp_rx_totals() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        AUDIO_LEVEL_DB.store((-12.0f32).to_bits(), Ordering::Relaxed);
        LATENCY_MS.store(123, Ordering::Relaxed);
        DRIFT_ADJUST_BITS.store(0.001f32.to_bits(), Ordering::Relaxed);
        FEC_FRAMES.store(7, Ordering::Relaxed);
        let _ = take_step_event();
        assert!(publish_step_event(StepEvent::Trimmed {
            skipped: 3,
            want: 4,
            before_ms: 200,
            water_ms: 170,
            trims: 9,
        }));
        let snap = DecodeSnapshot {
            jb_water_ms: 80,
            pipe_ms: 40,
            water_target_ms: 120,
            device_ms: 10,
            du_ppm: 12.0,
            ff_ppm: -3.5,
            sigma_ppm: 4.0,
            buckets: 5,
        };
        publish_decode_snapshot(&snap);
        let rx_before = RTP_RX_PACKETS.load(Ordering::Relaxed) + 2;
        RTP_RX_PACKETS.store(rx_before, Ordering::Relaxed);
        let dropped_before = RTP_RX_DROPPED.load(Ordering::Relaxed) + 1;
        RTP_RX_DROPPED.store(dropped_before, Ordering::Relaxed);

        reset_session_state(&session);

        assert_eq!(AUDIO_LEVEL_DB.load(Ordering::Relaxed), (-60.0f32).to_bits());
        assert_eq!(LATENCY_MS.load(Ordering::Relaxed), 0);
        assert_eq!(DRIFT_ADJUST_BITS.load(Ordering::Relaxed), 0);
        assert_eq!(FEC_FRAMES.load(Ordering::Relaxed), 0);
        assert!(!has_pending_step_event());
        assert_eq!(take_step_event(), None);
        assert_eq!(decode_snapshot(), DecodeSnapshot::default());
        assert!(RTP_RX_PACKETS.load(Ordering::Relaxed) >= rx_before);
        assert!(RTP_RX_DROPPED.load(Ordering::Relaxed) >= dropped_before);
    }

    #[test]
    fn decode_snapshot_roundtrips_published_values() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let snap = DecodeSnapshot {
            jb_water_ms: 120,
            pipe_ms: 45,
            water_target_ms: 120,
            device_ms: 15,
            du_ppm: -123.5,
            ff_ppm: 7.25,
            sigma_ppm: 33.0,
            buckets: 12,
        };
        publish_decode_snapshot(&snap);
        assert_eq!(decode_snapshot(), snap);
    }

    #[test]
    fn decode_snapshot_concurrent_publish_never_tears() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let v = 42u32;
        let full = DecodeSnapshot {
            jb_water_ms: v,
            pipe_ms: v,
            water_target_ms: v,
            device_ms: v,
            du_ppm: v as f64,
            ff_ppm: v as f64,
            sigma_ppm: v as f64,
            buckets: v,
        };
        let zero = DecodeSnapshot::default();
        publish_decode_snapshot(&zero);
        let start = std::time::Instant::now();
        std::thread::scope(|scope| {
            // 线程 A：反复发布全同值快照（模拟解码线程）
            scope.spawn(|| {
                for _ in 0..2000 {
                    publish_decode_snapshot(&full);
                }
            });
            // 线程 B：反复发布默认快照（模拟 reset_session_state）
            scope.spawn(|| {
                for _ in 0..2000 {
                    publish_decode_snapshot(&zero);
                }
            });
            // 读线程：任何混合字段都视为撕裂
            scope.spawn(|| {
                for _ in 0..2000 {
                    let snap = decode_snapshot();
                    assert!(snap == full || snap == zero, "撕裂快照: {snap:?}");
                }
            });
        });
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_secs() < 5,
            "并发快照发布耗时异常（毫秒级预期）: {elapsed:?}"
        );
    }

    #[test]
    fn step_event_concurrent_publish_reset_never_tears() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let expected = StepEvent::Trimmed {
            skipped: 4,
            want: 5,
            before_ms: 240,
            water_ms: 200,
            trims: 7,
        };
        let start = std::time::Instant::now();
        std::thread::scope(|scope| {
            // 线程 A：反复发布完整阶跃事件（被拒则忽略）
            scope.spawn(|| {
                for _ in 0..2000 {
                    let _ = publish_step_event(expected);
                }
            });
            // 线程 B：反复复位会话诊断态
            scope.spawn(|| {
                for _ in 0..2000 {
                    reset_session_state(&session);
                }
            });
            // 读线程：取到的事件若为 Trimmed，字段必须完整等于发布值
            scope.spawn(|| {
                for _ in 0..2000 {
                    if let Some(ev) = take_step_event() {
                        assert_eq!(ev, expected, "阶跃事件字段撕裂: {ev:?}");
                    }
                }
            });
        });
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_secs() < 5,
            "并发阶跃事件发布/复位耗时异常（毫秒级预期）: {elapsed:?}"
        );
    }
}
