//! 接收侧音频：抖动缓冲、解码/播放线程与音频初始化状态。
//!
//! 状态全部挂在 [`Session`] 上：本文件只实现解码线程的启动与运行循环。

use super::Session;
use crate::audio;
use crate::decoder;
use crate::diag::{
    AUDIO_LEVEL_DB, DRIFT_ADJUST_BITS, DecodeSnapshot, FEC_FRAMES, LATENCY_MS, StepEvent,
    has_pending_step_event, publish_decode_snapshot, publish_step_event,
};
use crate::power;
use crate::protocol;
use crate::{defer_logf, logf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

// ══════════════════════════════════════════════
// 接收侧：抖动缓冲 + 解码线程
// ══════════════════════════════════════════════

/// 音频初始化状态。
/// 历史实现用裸 u32 + 魔数 0/1/2/3 表达四态，读写点分散在三个函数里，
/// 新增状态时极易漏改。改为枚举后编译器可覆盖穷举检查。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum AudioInitState {
    /// 初始化中（含冷启动等待）
    Pending = 0,
    /// Opus 解码器创建失败
    DecoderFailed = 1,
    /// WASAPI 输出设备打开失败
    DeviceFailed = 2,
    /// 就绪
    Ready = 3,
}

impl AudioInitState {
    pub(crate) fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::DecoderFailed,
            2 => Self::DeviceFailed,
            3 => Self::Ready,
            _ => Self::Pending,
        }
    }
}

/// PLC 之后是否允许前瞻当前包的带内 FEC。
///
/// 中段洞的 PLC 会推进播放头（`next_ts == plc_ts + 一帧`），下一包正是重建
/// 本帧所需的 LBRR 载体；尾部 hold 的 PLC 不推进（`next_ts == plc_ts`），
/// 此时 `peek_current` 看的是同一帧，不能拿它来解码前一帧的冗余。
pub(super) fn fec_peek_allowed(plc_ts: u64, next_ts_after_pull: u64) -> bool {
    next_ts_after_pull != plc_ts
}

/// 阶跃吸收单次裁剪的帧数上限（与 `PLC_MAX_MS / FRAME_MS` 一致）。
const TRIM_MAX_FRAMES: usize = (protocol::rtp::PLC_MAX_MS / protocol::rtp::FRAME_MS) as usize;

/// `Pull::Wait` 的兜底 `park_timeout`。
///
/// 正常状态变化都有显式唤醒：网络线程每收一个 RTP 包 `wake_decoder()`、音频
/// 回调每轮 `unpark()`、jitter reset/epoch 变化与 `reset_to_ready` 也都唤醒。
/// 这个超时只兜底“没有回调/没有包”时仍须重查的本地条件（输出流失效重建、
/// 托盘改目标水位、会话运行标志变化），20 ms 足够及时且轮询频率降到 50/s。
const PULL_WAIT_FALLBACK_MS: u64 = 20;

/// 帧 → 毫秒的**向上取整**换算。
///
/// `JitterBuffer::pull` 的判据是 `ring_ms >= DECODE_LIMIT_MS`（到顶停产）与
/// `ring_ms > PLC_LEAD_MS`（只有提交余量见底才补 PLC）。向下取整会把 1919 帧
/// @48 kHz（39.98 ms）算成 39 ms 而绕过 40 ms 上限，再拉一帧把环推到 ~50 ms；
/// 同样 961 帧（20.02 ms）会被算成 20 ms 而越过 PLC 提前量。向上取整保证两个
/// 判据都是**实际时长的上界**：实际 ≤20 ms 才 PLC、实际未超前 40 ms 才生产。
fn frames_to_ms_ceil(frames: u64, device_rate: u32) -> u32 {
    let rate = device_rate.max(1) as u64;
    frames
        .saturating_mul(1000)
        .div_ceil(rate)
        .min(u32::MAX as u64) as u32
}

/// 同一时刻的总水位快照：`jb_water_before_pull` 必须取自 `jb.pull` **之前**，
/// 与 `ring_frames` / `dev_frames` 同一时刻取值。
///
/// `pull` 把即将消费的一帧从整体水位搬进 PCM 环（`write_pull` 随后写入），总量
/// 守恒：`jb_before + ring + dev == jb_after + ring_after + dev_after`。若拿
/// `pull` 之后的 `jb.water_ms()` 去配 `pull` 之前的 `ring/dev`，每轮都少算一帧
/// （10 ms），PI 稳态会把真实水位钉在 target + 10 ms。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WaterSnapshot {
    /// `pull` 之前的 `jb.water_ms()`（与 `ring_frames` / `dev_frames` 同一时刻）
    jb_water: u32,
    ring_ms: u32,
    pipe_ms: u32,
    water_ms: u32,
    queued_media: u64,
}

fn water_snapshot(
    jb_water_before_pull: u32,
    ring_frames: u64,
    dev_frames: u64,
    device_rate: u32,
    current_ratio: f64,
) -> WaterSnapshot {
    let pipe_frames = ring_frames.saturating_add(dev_frames);
    let pipe_ms = frames_to_ms_ceil(pipe_frames, device_rate);
    WaterSnapshot {
        jb_water: jb_water_before_pull,
        ring_ms: frames_to_ms_ceil(ring_frames, device_rate),
        pipe_ms,
        water_ms: jb_water_before_pull.saturating_add(pipe_ms),
        queued_media: (pipe_frames as f64 * current_ratio) as u64,
    }
}

/// FEC 帧是否计入 `FEC_FRAMES`：只有 `decode_fec` 成功且该包**真的**带 LBRR
/// 才算；无 LBRR 的 SILK 包会退化成 PLC 同样返回 480，不能凭返回值计数。
fn fec_frame_counted(decoded: bool, carries_lbrr: bool) -> bool {
    decoded && carries_lbrr
}

/// 解码线程的 PCM 输出：统一维护 RMS 统计、淡出接缝电平与写环。
///
/// 借用的是 [`DecodeCtx`] 的字段，必须在每次 `match pull` 前构造、结束后释放，
/// 否则与 `aw` 的其它访问（设备时钟、比率）冲突。
struct PcmOut<'a> {
    aw: &'a mut audio::AudioWriter,
    silence: &'a [f32],
    rms_sum: &'a mut f64,
    rms_count: &'a mut u64,
    last_pcm: &'a mut Option<f32>,
}

impl PcmOut<'_> {
    /// 写入一帧成功解码/PLC 的 PCM，并按原顺序更新统计与接缝电平。
    fn write_pcm(&mut self, pcm: &[f32]) {
        *self.rms_sum += pcm.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>();
        *self.rms_count += pcm.len() as u64;
        *self.last_pcm = pcm.last().copied();
        self.aw.write(pcm, protocol::rtp::OPUS_SAMPLE_RATE);
    }

    /// 补零：没有可接续的电平，清空淡出接缝。
    fn write_silence(&mut self) {
        *self.last_pcm = None;
        self.aw.write(self.silence, protocol::rtp::OPUS_SAMPLE_RATE);
    }

    /// 只写不统计（淡出帧），接缝电平由调用方处理。
    fn write_raw(&mut self, pcm: &[f32]) {
        self.aw.write(pcm, protocol::rtp::OPUS_SAMPLE_RATE);
    }
}

/// 一次 pull + 阶跃裁剪的结果（只保留后续步骤需要的数据）。
struct PullOutcome {
    pull: protocol::rtp::Pull,
    jb_water: u32,
    pipe_ms: u32,
    water: u32,
    arrival: Option<Instant>,
    playing: bool,
    /// `Pull::Plc` 时已在 jitter 锁内前瞻到的下一包负载长度（已拷入
    /// `DecodeCtx::payload`）；`None` 表示不允许前瞻或下一包未到。
    fec_peek_len: Option<usize>,
}

/// 解码线程的长期状态与运行循环。
///
/// 线程启动时构造一次，随后 [`DecodeCtx::run`] 长驻，直到输出流重建彻底失败。
struct DecodeCtx {
    session: Arc<Session>,
    /// 本解码线程所属的音频初始化代次：状态写入与循环存活均按它校验，
    /// 过期 worker 不得覆盖新代次状态或继续持有输出流。
    audio_gen: u64,
    stats: Arc<audio::AudioStats>,
    aw: audio::AudioWriter,
    dec: decoder::OpusDecoder,
    device_rate: u32,
    drift: protocol::rtp::DriftController,
    device_rate_est: protocol::rtp::DeviceRateEstimator,
    step: protocol::rtp::StepAbsorber,
    water_target: u32,
    payload: [u8; protocol::rtp::OPUS_MAX_PAYLOAD],
    trim_payload: [u8; protocol::rtp::OPUS_MAX_PAYLOAD],
    /// 阶跃裁剪的帧序列（锁内只拷负载，锁外才解码，避免网络入槽被 Opus 解码阻塞）。
    /// kind：0 = 真实包、1 = PLC、2 = Silence。
    trim_ops: [(u16, u8); TRIM_MAX_FRAMES],
    trim_frames: Vec<u8>,
    silence_frame: [f32; protocol::rtp::FRAME_SAMPLES as usize],
    last_epoch: u64,
    idle: bool,
    rms_sum: f64,
    rms_count: u64,
    last_stats: Instant,
    last_packet_at: Instant,
    last_newest_ts: u64,
    underrun_at: Option<Instant>,
    idle_feedback: bool,
    last_pcm: Option<f32>,
}

impl DecodeCtx {
    /// 创建设备与解码器并完成全部初始状态。返回 `None` 时初始化状态已被
    /// 置为对应的失败态（`DecoderFailed` / `DeviceFailed`）。
    ///
    /// 所有状态写入都带 `audio_gen` 校验：若等待/初始化期间已开启新一代
    /// Start，旧 worker 的结果不得覆盖新代次状态。
    fn new(session: Arc<Session>, audio_gen: u64) -> Option<Self> {
        let stats = session.audio_stats().clone();
        let dec = match decoder::OpusDecoder::new() {
            Ok(d) => d,
            Err(e) => {
                defer_logf!("[Audio] Opus 解码器初始化失败: {e:?}");
                session.set_audio_state_if_gen(audio_gen, AudioInitState::DecoderFailed);
                return None;
            }
        };
        let aw = match audio::start_audio(stats.clone()) {
            Ok(a) => a,
            Err(e) => {
                defer_logf!("[Audio] 初始化失败: {e}");
                session.set_audio_state_if_gen(audio_gen, AudioInitState::DeviceFailed);
                return None;
            }
        };
        aw.set_waker(std::thread::current());
        session.set_audio_state_if_gen(audio_gen, AudioInitState::Ready);
        defer_logf!(
            "[Audio] 就绪：输出设备 {} Hz（解码 48 kHz 单声道 / 10 ms），声卡缓冲 {} ms",
            aw.device_rate,
            aw.device_latency_ms()
        );

        // ── ASRC：唯一时钟是声卡，唯一观测量是缓冲水位，唯一手段是比率 ──
        //
        // 这一层不再有任何"设备帧 → 媒体时间戳"的换算：播放决策只看
        // 缓冲里还压着多少媒体，比率只改"一帧媒体换多少设备帧"。
        // 设备采样率作除数（ms 换算、ppm 归一、漂移控制器基准）。
        // `DeviceRateEstimator::with_rate` / `DriftController::new` 与
        // audio.rs 里的同类换算都要求非零；cpal 理论上不会给出 0，
        // 但这里是解码线程顶层，除零 = 线程 panic = 整条音频链死亡，
        // 必须栅位而不是赌。
        let device_rate = aw.device_rate.max(1);
        let drift =
            protocol::rtp::DriftController::with_target(device_rate, session.water_target_ms());
        // 前馈只看**声卡设备进度 vs QPC**：网络攒批/重排不进入比率。
        // 发送端媒体时间线 vs Instant 的旧 RateEstimator 已从比率路径移除。
        let device_rate_est = protocol::rtp::DeviceRateEstimator::with_rate(device_rate);
        // 阶跃吸收（方案 C）：判据与限额与 Android 端同构
        let step = protocol::rtp::StepAbsorber::new();
        // 实际生效的目标水位（托盘可运行时修改）
        let water_target = session.water_target_ms();
        // 启动预缓冲：先攒够本方向目标再开播，之后靠 ASRC 慢慢收敛；
        // 不再出现“3 帧就开播、再用 24 s 爬坡”的隐性瞬态。
        session.jitter().set_start_prebuffer_ms(water_target);

        Some(Self {
            session,
            audio_gen,
            stats,
            aw,
            dec,
            device_rate,
            drift,
            device_rate_est,
            step,
            water_target,
            payload: [0u8; protocol::rtp::OPUS_MAX_PAYLOAD],
            trim_payload: [0u8; protocol::rtp::OPUS_MAX_PAYLOAD],
            trim_ops: [(0, 0); TRIM_MAX_FRAMES],
            trim_frames: vec![0u8; TRIM_MAX_FRAMES * protocol::rtp::OPUS_MAX_PAYLOAD],
            silence_frame: [0.0f32; protocol::rtp::FRAME_SAMPLES as usize],
            last_epoch: 0,
            idle: false,
            rms_sum: 0.0,
            rms_count: 0,
            last_stats: Instant::now(),
            last_packet_at: Instant::now(),
            last_newest_ts: 0,
            underrun_at: None,
            idle_feedback: false,
            last_pcm: None,
        })
    }

    /// 托盘可能随时改目标：与会话原子值对比，变化时实时重定控制器。
    fn sync_water_target(&mut self) {
        let target = self.session.water_target_ms();
        if target != self.water_target {
            self.water_target = target;
            self.drift.set_target(target);
            self.session.jitter().set_start_prebuffer_ms(target);
        }
    }

    /// 复位估计器与 ASRC 接缝状态（单一路径，避免字段列表在多个复位点漂移）。
    ///
    /// `reinit=true`：输出流重建后设备时钟/播放头从 0 重新开始，
    /// 按当前 `self.device_rate` 重新构造估计器（含设备速率前馈）。
    /// `reinit=false`：空闲 / epoch 变化，只清与媒体时间线相关的反馈状态
    /// （`drift`/`step`）；`device_rate_est` 观测的是声卡进度 vs QPC，与 RTP
    /// 时间线无关，不清零（否则每次重同步前馈归零约 6–30 s）。
    /// 两条路径都清掉接缝电平与欠载时刻。
    fn reset_estimators(&mut self, reinit: bool) {
        if reinit {
            self.drift = protocol::rtp::DriftController::with_target(
                self.device_rate,
                self.session.water_target_ms(),
            );
            self.device_rate_est = protocol::rtp::DeviceRateEstimator::with_rate(self.device_rate);
            self.step = protocol::rtp::StepAbsorber::new();
        } else {
            self.drift.reset();
            self.step.reset();
        }
        self.last_pcm = None;
        self.underrun_at = None;
    }

    /// 未运行时进入空闲等待；返回 true 表示已离开本函数，应由 `run` 顶部
    /// 复核运行态/代次后继续。
    fn handle_idle(&mut self) -> bool {
        if self.session.running() {
            self.idle = false;
            return false;
        }
        // 未运行：回调整批补静音不计欠载；先关欠载计数门控再冲刷环。
        self.aw.set_playback_active(false);
        if !self.idle {
            self.idle = true;
            self.session.jitter().reset();
            self.reset_estimators(false);
            self.dec.reset();
            self.aw.flush();
            // 清空 RMS 统计窗口：空闲期不发布，恢复/新会话首窗不得沿用
            // 上一段播放的累积（与空闲电平 -60 dB 口径一致）。
            self.rms_sum = 0.0;
            self.rms_count = 0;
            self.last_stats = Instant::now();
            self.last_packet_at = Instant::now();
            self.idle_feedback = false;
            AUDIO_LEVEL_DB.store((-60.0f32).to_bits(), Ordering::Relaxed);
        }
        // 空闲等待：只响应运行态或音频代次变化。音频回调每轮都会 unpark
        // 解码线程，但空闲期没有生产需求——不能把 spurious unpark 当成
        // tick 以 ~100 Hz 空转；50 ms 只是兜底轮询。
        loop {
            std::thread::park_timeout(Duration::from_millis(50));
            if self.session.running() || !self.session.is_audio_gen_current(self.audio_gen) {
                break;
            }
        }
        true
    }

    /// 输出流失效时按 0/500/1500 ms 重试重建。
    /// 返回 false 表示重建彻底失败，调用方应退出解码线程。
    fn rebuild_output_if_failed(&mut self) -> bool {
        // 输出流失效（设备失效/音频服务重启/VB-Cable 重装）时重建，
        // 否则 played/设备时钟冻结、环永不排空，而 UI 仍显示正常。
        if !self.aw.failed() {
            return true;
        }
        defer_logf!("[Audio] 输出流失效（设备失效/音频服务重启），尝试重建…");
        let mut rebuilt = None;
        for (attempt, delay_ms) in [0u64, 500, 1500].into_iter().enumerate() {
            // 每轮尝试前（sleep 前）复核代次：新代次已开启则立即退出，
            // 不再为新代次重建旧输出流（过期时 `rebuilt` 尚未持有新流）。
            if !self.session.is_audio_gen_current(self.audio_gen) {
                return false;
            }
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
                // sleep 期间可能已有新代次 Start：唤醒后、打开新流前再复核。
                if !self.session.is_audio_gen_current(self.audio_gen) {
                    return false;
                }
            }
            match audio::start_audio(self.stats.clone()) {
                Ok(a) => {
                    a.set_waker(std::thread::current());
                    rebuilt = Some(a);
                    break;
                }
                Err(e) => {
                    defer_logf!("[Audio] 重建失败（第 {} 次）: {e}", attempt + 1);
                }
            }
        }
        match rebuilt {
            Some(a) => {
                // 打开新流期间可能已有新代次 Start：过期则丢弃新流并退出，
                // 不再触碰任何共享状态（新流在 `a` 中，return 时随局部变量
                // drop 释放）。
                if !self.session.is_audio_gen_current(self.audio_gen) {
                    drop(a);
                    return false;
                }
                // 旧流回收（Drop 最多阻塞 2.5 s）放在共享状态修改之前；
                // 阻塞期间可能已有新代次 Start，回收结束必须立即复核代次：
                // 过期直接返回（self.aw 持新流，随线程退出 DecodeCtx drop
                // 释放），不得 reset jitter/估计器、写状态或打“已重建”日志。
                let old = std::mem::replace(&mut self.aw, a);
                drop(old);
                if !self.session.is_audio_gen_current(self.audio_gen) {
                    return false;
                }
                self.aw.set_playback_active(false);
                // 重建期间解码线程停止 pull，但网络线程仍在持续入包：
                // 不清空会留下一个“旧播放头 … 最新包”之间永不闭合的空洞，
                // 恢复后只能靠 ASRC + PLC 慢慢排水。epoch 变化会让下一轮
                // 顺带重建解码器与全部估计器。
                self.session.jitter().reset();
                self.device_rate = self.aw.device_rate.max(1);
                // 新流的设备时钟/播放头从 0 重新开始，旧估计器历史必须作废。
                self.reset_estimators(true);
                self.session
                    .set_audio_state_if_gen(self.audio_gen, AudioInitState::Ready);
                defer_logf!("[Audio] 输出流已重建（{} Hz）", self.aw.device_rate);
                true
            }
            None => {
                // 失败日志与状态写入前复核代次：过期时新代次已开启，
                // 不得写入误导性的“重建失败”日志或覆盖新代次状态。
                if !self.session.is_audio_gen_current(self.audio_gen) {
                    return false;
                }
                defer_logf!("[Audio] 输出流重建失败；请检查音频设备/服务后重新开始");
                self.session
                    .set_audio_state_if_gen(self.audio_gen, AudioInitState::DeviceFailed);
                false
            }
        }
    }

    /// 新会话 / 重同步：epoch 变化 → 重建解码器与相关估计器。
    fn reset_on_epoch_change(&mut self) {
        // 重同步会重建 highest_ts 基准；设备速率前馈不依赖 RTP 时间线，保留。
        let epoch = self.session.jitter().epoch;
        if epoch != self.last_epoch {
            self.last_epoch = epoch;
            self.dec.reset();
            self.reset_estimators(false);
            // 与 `handle_idle` 一致：先关欠载计数门控，再冲刷环/清零统计。
            self.aw.set_playback_active(false);
            self.aw.flush();
            // 清空 RMS 统计窗口：新会话首窗不得发布上一段播放的电平
            //（`reset_estimators` 只复位漂移/接缝/欠载，不含音量统计）。
            self.rms_sum = 0.0;
            self.rms_count = 0;
            self.last_stats = Instant::now();
        }
    }

    /// 在抖动缓冲锁内完成阶跃裁剪与 pull，随后更新欠载/新包时刻并发布
    /// 阶跃吸收统计。返回后续写出与漂移控制所需的结果。
    ///
    /// `ring_frames` / `dev_frames` / `current_ratio` 由调用方进入前读取；
    /// 水位快照（含 `jb.water_ms()`）在锁内 `pull` **之前**生成，保证
    /// `water` / `jb_water` / `pipe_ms` / `queued_media` 是同一时刻口径。
    /// 裁剪帧只在锁内拷贝负载，Opus 解码移到锁外（减少网络线程入槽阻塞）。
    fn pull_and_trim(
        &mut self,
        ring_frames: u64,
        dev_frames: u64,
        current_ratio: f64,
    ) -> Option<PullOutcome> {
        let mut trim_count = 0usize;
        let (pull, snap, newest_ts, arrival, trims, step_hit, playing, fec_peek_len) = {
            let mut jb = self.session.jitter();
            // Rebase/reset can race the epoch read in `reset_on_epoch_change`.
            // Do not pull a packet from the new timeline with the old decoder;
            // release the jitter lock and let the next run iteration reset state.
            if jb.epoch != self.last_epoch {
                return None;
            }
            // 同一时刻快照：jb 水位取 pull 之前，与 ring/dev 配对；pull 消费的一帧
            // 随后写进环，总水位守恒（见 WaterSnapshot）。
            // `queued_media` 在裁剪前生成：被裁帧已推进媒体时间线但 PCM 被丢弃，
            // 不应计为在途可听量。
            let snap = water_snapshot(
                jb.water_ms(),
                ring_frames,
                dev_frames,
                self.device_rate,
                current_ratio,
            );

            // ── 阶跃吸收（方案 C）：持续超额才裁，且逐帧解码后再丢 PCM ──
            // 判据：总水位持续 STEP_TRIM_HOLD_MS 超过 target+STEP_TRIM_EXCESS_MS。
            // 单次 90 ms 攒批不再触发。裁剪必须按播放顺序把每一帧交给
            // Opus 解码器（PLC 缺口走 conceal），只丢弃解码后的 PCM；
            // 直接清槽位会让有状态解码器与发送端错位，接缝处爆音。
            let before_water = jb.occupancy_ms();
            let before_total = before_water.saturating_add(snap.pipe_ms);
            // `StepAbsorber` 契约：刚发生 PLC/欠载时的水位回升多半是
            // 恢复回填，不是真实积压。恢复期长度取步进判据自己的确认
            // 窗口（STEP_TRIM_HOLD_MS），过后才重新允许裁剪。
            let in_recovery = self.underrun_at.is_some_and(|t| {
                t.elapsed() < Duration::from_millis(protocol::rtp::STEP_TRIM_HOLD_MS as u64)
            });
            let can_trim = jb.is_playing() && !in_recovery;
            let decision =
                self.step
                    .decide(before_water, snap.pipe_ms, can_trim, self.water_target);
            let mut hit: Option<(u32, u32, u32, u32, bool)> = None;
            if decision.frames > 0 {
                let mut trimmed = 0u32;
                if !decision.limited {
                    for _ in 0..decision.frames {
                        if trim_count >= TRIM_MAX_FRAMES {
                            break;
                        }
                        // 锁内只取帧与拷负载；解码在锁外统一按顺序做
                        let op = match jb.pull_trim(&mut self.trim_payload) {
                            protocol::rtp::Pull::Packet { len, .. } => {
                                let base = trim_count * protocol::rtp::OPUS_MAX_PAYLOAD;
                                self.trim_frames[base..base + len]
                                    .copy_from_slice(&self.trim_payload[..len]);
                                (len as u16, 0u8)
                            }
                            protocol::rtp::Pull::Plc { .. } => (0, 1),
                            protocol::rtp::Pull::Silence { .. } => (0, 2),
                            protocol::rtp::Pull::Wait => break,
                        };
                        self.trim_ops[trim_count] = op;
                        trim_count += 1;
                        trimmed += 1;
                    }
                }
                // 与 `before_total` 同一算法：裁剪循环结束后的占槽总水位，
                // 在 `jb.pull` 之前取值（[Step] 日志 before→after 口径一致）。
                let after_total = jb.occupancy_ms().saturating_add(snap.pipe_ms);
                hit = Some((
                    before_total,
                    after_total,
                    decision.frames,
                    trimmed,
                    decision.limited,
                ));
            }

            // 播放头在裁剪循环之后、本次 `pull` 之前取值：被裁帧已推进时间线
            // 但 PCM 被丢弃，不能作为可听点；`pull` 自身还要推进一帧（消费
            // 本帧或 PLC 补洞），那才是下一个尚未入环的媒体帧。
            let play_ts = jb.next_ts();
            let r = jb.pull(snap.ring_ms, snap.pipe_ms, &mut self.payload);
            // FEC 前瞻必须与 `pull` 在同一把 jitter 锁内完成：锁外重新加锁
            // 期间网络线程可能 rebase/reset，会把新时间线的包当作旧时间线
            // LBRR 解码。`Plc` 路径 `pull` 不写 `out`（不覆盖 `self.payload`），
            // `peek_current` 只读拷贝负载；锁外只剩 Opus `decode_fec`。
            let fec_peek_len = match r {
                protocol::rtp::Pull::Plc { ts } if fec_peek_allowed(ts, jb.next_ts()) => {
                    jb.peek_current(&mut self.payload)
                }
                _ => None,
            };
            let highest = jb.highest_ts();
            let audible_ts = play_ts.saturating_sub(snap.queued_media);
            (
                r,
                snap,
                highest,
                jb.arrival_of(audible_ts),
                jb.stats.step_trims,
                hit,
                jb.is_playing(),
                fec_peek_len,
            )
        };
        // 锁已释放：按原播放顺序把被裁掉的帧喂给解码器推进状态
        self.decode_trimmed(trim_count);

        let water = snap.water_ms;
        // 本次 tick 是 PLC/静音（丢包、迟到、尾部洞），或可播放水位已经
        // 触底（≤1 帧）：都意味着刚欠载，随后到达的攒批是恢复回填。
        if matches!(
            pull,
            protocol::rtp::Pull::Plc { .. } | protocol::rtp::Pull::Silence { .. }
        ) || (playing && water <= protocol::rtp::FRAME_MS)
        {
            self.underrun_at = Some(Instant::now());
        }
        if newest_ts != self.last_newest_ts {
            self.last_newest_ts = newest_ts;
            self.last_packet_at = Instant::now();
        }

        // 阶跃吸收的统计只写原子量，由 UI 线程在 `diag::log_periodic_stats`
        // 里落盘：解码线程每 10 s 同步写日志，在慢盘/轮转时会阻塞超过
        // PCM 环的 40 ms，造成周期性的可闻欠载。水位一律用**总水位**
        // （占槽 + 解码环 + 声卡）口径，与判据一致；before/after 同一算法，
        // after 在裁剪循环结束、`jb.pull` 之前取值；否则“跳了 120 ms
        // 只掉 76 ms”会把人带坑里。限额分支每 60 s 窗口只放行一条。
        // 未读事件存在时不覆盖（由 `publish_step_event` 统一保证）。
        if let Some((before, after, want, skipped, limited)) = step_hit {
            if limited {
                // 未读事件存在时不消费节流令牌，留到下次窗口/下次 tick 再试；
                // 否则一个未读的裁剪事件会让限额日志永久丢失。
                if !has_pending_step_event() && self.step.take_limited_log() {
                    let _ = publish_step_event(StepEvent::Limited {
                        before_ms: before,
                        window_trims: self.step.trims_in_window(),
                    });
                }
            } else if skipped > 0 {
                // 返回 false 表示已有未读事件，静默丢弃本次（不覆盖未读事件）
                let _ = publish_step_event(StepEvent::Trimmed {
                    skipped,
                    want,
                    before_ms: before,
                    water_ms: after,
                    trims,
                });
            }
        }

        Some(PullOutcome {
            pull,
            jb_water: snap.jb_water,
            pipe_ms: snap.pipe_ms,
            water,
            arrival,
            playing,
            fec_peek_len,
        })
    }

    /// 锁外把阶跃裁剪的帧按原播放顺序交给解码器（只推进状态，PCM 丢弃）。
    ///
    /// `decode` 失败时与主路径一致补一帧 `conceal`：时间线已经前进了一帧，
    /// 不解码就会让后续真实包与解码器状态错位。
    fn decode_trimmed(&mut self, count: usize) {
        let Self {
            dec,
            trim_ops,
            trim_frames,
            ..
        } = self;
        for (i, &(len, kind)) in trim_ops.iter().take(count).enumerate() {
            match kind {
                0 => {
                    let base = i * protocol::rtp::OPUS_MAX_PAYLOAD;
                    let payload = &trim_frames[base..base + len as usize];
                    if dec.decode(payload).is_none() {
                        let _ = dec.conceal();
                    }
                }
                1 => {
                    let _ = dec.conceal();
                }
                _ => {}
            }
        }
    }

    /// 前馈（设备时钟 vs QPC）+ 反馈（长期残差）合成比率微调并下发。
    /// 返回 `(ff, du)` 供诊断快照使用。
    fn apply_drift(&mut self, water: u32, playing: bool) -> (f64, f64) {
        // ── 前馈：只管“声卡设备时钟 vs QPC” ──
        // 设备进度与时刻都取自音频回调里的 IAudioClock 采样：设备帧数
        // 与 `timestamp().playback` 对应的 QPC 时刻绑定，而不是解码线程
        // 被唤醒时的 `Instant::now()`。没有采样就不喂：设备重建后新流的
        // 首个采样时刻与后续样本同轴，混入 `Instant::now()` 会让 t0 落在
        // 真实时间轴而样本落在旧轴，`duration_since` 恒 0、桶数永不增长。
        if let Some((clock_frames, played_at)) = self.aw.device_clock_sample()
            && clock_frames > 0
        {
            self.device_rate_est.observe(clock_frames, played_at);
        }
        let ff = self.device_rate_est.feedforward().unwrap_or(0.0);

        // ── 反馈：只收长期残差 ──
        // 计时同样用声卡已消费帧数（断流时媒体样本不前进，用它计时会冻结积分）。
        // 长时间没有新 RTP 时冻结反馈并复位积分：否则 `pull` 推进播放头后
        // water≈0，PI 会一路积到 −0.5%，恢复出声时带明显音高偏移。
        let rtp_idle = self.last_packet_at.elapsed() > Duration::from_millis(500);
        // 反馈只在**真的在出声**时才评估：预缓冲阶段水位必然低于目标，
        // 照常喂 PI 会把积分一路压到负饱和（`PI_INTEGRAL_MAX`），开播后
        // 只能按 ≈3 ppm/s 慢慢退，稳态水位因此被顶在目标之上 10–30 ms
        // 长达数分钟。现场日志指纹就在这里：开播瞬间 `反馈 -1100ppm`，
        // 之后 -457 → -294 → +21 → +65 缓慢爬升。
        let feedback_on = !rtp_idle && playing;
        let idle = !feedback_on;
        if self.idle_feedback != idle {
            self.idle_feedback = idle;
            self.drift.reset();
        }
        let du = if feedback_on {
            self.drift.update(water, self.aw.played_frames())
        } else {
            0.0
        };
        // 两支路相合后仍须守比率钳位：前馈和反馈各自钳过了，乘积可能越界。
        // 在这里钳一次，诊断 CSV 里看到的才是真正下发给重采样器的数。
        let adjust = (ff + du).clamp(
            -protocol::rtp::RESAMPLE_MAX_ADJUST,
            protocol::rtp::RESAMPLE_MAX_ADJUST,
        );
        self.aw.set_ratio_adjust(adjust);
        DRIFT_ADJUST_BITS.store((adjust as f32).to_bits(), Ordering::Relaxed);
        (ff, du)
    }

    /// 周期日志快照一律落原子量，由 UI 线程输出（见 diag.rs）。
    fn publish_pipeline_stats(
        &mut self,
        jb_water: u32,
        pipe_ms: u32,
        du: f64,
        ff: f64,
        arrival: Option<Instant>,
    ) {
        let device_ms = self.aw.device_latency_ms();
        publish_decode_snapshot(&DecodeSnapshot {
            jb_water_ms: jb_water,
            pipe_ms,
            water_target_ms: self.water_target,
            device_ms,
            du_ppm: du * 1e6,
            ff_ppm: ff * 1e6,
            sigma_ppm: self.device_rate_est.sigma_ppm(),
            buckets: self.device_rate_est.buckets() as u32,
        });

        // ── 总延迟估算 ──
        // `audible_ts` 已经扣掉了“PCM 环 + 声卡排队”对应的媒体量，
        // 因此 now − arrival(audible_ts) **本身**就是听感延迟，不能再加
        // device_latency（旧公式把声卡等待算了两遍）。
        // 声卡延迟已随上方 `DecodeSnapshot` 每次发布；`LATENCY_MS` 只在查到
        // `audible_ts` 的到达记录时更新——查不到（重同步/记录已被覆盖）时
        // 保持上次值，按规范“跳过本次估算”，不能伪造 0 让 UI 闪一下。
        if let Some(at) = arrival {
            let age_ms = at.elapsed().as_millis().min(u32::MAX as u128) as u32;
            LATENCY_MS.store(age_ms, Ordering::Relaxed);
        }
    }

    /// 按 pull 结果解码/PLC/静音并写入 PCM 环；统计顺序与接缝电平由
    /// [`PcmOut`] 统一维护。`fec_peek_len` 为 `pull_and_trim` 锁内已拷入
    /// `self.payload` 的前瞻包长度。
    fn write_pull(&mut self, pull: protocol::rtp::Pull, fec_peek_len: Option<usize>) {
        let mut out = PcmOut {
            aw: &mut self.aw,
            silence: &self.silence_frame,
            rms_sum: &mut self.rms_sum,
            rms_count: &mut self.rms_count,
            last_pcm: &mut self.last_pcm,
        };
        match pull {
            protocol::rtp::Pull::Packet { len, .. } => {
                // 解码失败不能只“等水位到期”：`pull` 已推进 10 ms 时间线，
                // 必须像丢包一样补一帧 PLC，否则播放环出现 10 ms 空洞。
                let decoded = self
                    .dec
                    .decode(&self.payload[..len])
                    .or_else(|| self.dec.conceal());
                match decoded {
                    Some(n) => {
                        let pcm = self.dec.pcm_mut(n);
                        out.write_pcm(pcm);
                    }
                    None => {
                        // 解码与 PLC 都失败：补零不走淡出（没有可接续的电平）
                        out.write_silence();
                    }
                }
            }
            protocol::rtp::Pull::Plc { .. } => {
                // 先用 Opus 带内 FEC 重建这一帧：丢帧的 LBRR 冗余在**下一个
                // 包里**，所以前瞻一个包（不消费，下一轮 `pull` 仍会正常取它）
                // 来还原；只有下一个包也还没到时才退回 PLC。发送端没开
                // in-band FEC 时 libopus 会自动退化成 PLC，故不会更差。
                // 现实中这正好覆盖"包迟到/被 AP 攒批挤掉"的短洞：
                // 过去每洞必 PLC（30 ms 听起来就是一下音量塌陷）。
                // peek 已在 `pull_and_trim` 的 jitter 锁内与 `pull` 同一快照
                // 完成（负载已拷入 `self.payload`）；锁外只做 Opus
                // `decode_fec`/PLC，避免解码期间网络线程无法入槽。
                let (fec_n, carries_lbrr) = match fec_peek_len {
                    Some(len) => {
                        // 上一包为 CELT-only 时 libopus 会退化为 PLC（即使本包带
                        // LBRR），由解码器按上一包模式判定是否真的可计 FEC。
                        let lbrr = self.dec.fec_lbrr_eligible(&self.payload[..len]);
                        (self.dec.decode_fec(&self.payload[..len]), lbrr)
                    }
                    None => (None, false),
                };
                // 无 LBRR 的 SILK 包 decode_fec 会退化成 PLC 并同样返回 480，
                // 只有真的带 LBRR 的重建才计入 FEC 统计。
                if fec_frame_counted(fec_n.is_some(), carries_lbrr) {
                    FEC_FRAMES.fetch_add(1, Ordering::Relaxed);
                }
                match fec_n.or_else(|| self.dec.conceal()) {
                    Some(n) => {
                        let pcm = self.dec.pcm_mut(n);
                        out.write_pcm(pcm);
                    }
                    None => {
                        // 生成不出 PLC：补零，不参与淡出
                        out.write_silence();
                    }
                }
            }
            protocol::rtp::Pull::Silence { .. } => {
                // 中段洞 PLC 到上限 / 尾部洞 hold 超时：`pull` 已推进一帧
                // 媒体时间，否则恢复时真包会被判迟到。PLC→静音的接缝做
                // 一帧 10 ms 线性淡出（从上一块最后写出的样本到 0），
                // 避免硬切出“咔”声；之后保持纯静音。
                match out.last_pcm.take() {
                    Some(last) => {
                        let mut fade = [0.0f32; protocol::rtp::FRAME_SAMPLES as usize];
                        let n = fade.len();
                        for (i, s) in fade.iter_mut().enumerate() {
                            *s = last * (n - 1 - i) as f32 / (n - 1) as f32;
                        }
                        out.write_raw(&fade);
                    }
                    None => {
                        out.write_silence();
                    }
                }
            }
            protocol::rtp::Pull::Wait => {
                // 现在不该生产：生产节奏由声卡消费节奏约束。
                // 新包到达 / 音频回调消费都会 unpark；20 ms 只是兜底重查
                // 输出流失效、目标水位变化等无显式唤醒的本地状态。
                std::thread::park_timeout(Duration::from_millis(PULL_WAIT_FALLBACK_MS));
            }
        }
    }

    /// 每 100 ms 汇总一次 RMS 并发布音量电平。
    fn publish_periodic_stats(&mut self) {
        if self.last_stats.elapsed() > Duration::from_millis(100) {
            let level_db = if self.rms_count > 0 {
                let rms = (self.rms_sum / self.rms_count as f64).sqrt() as f32;
                // 窗口内全是 0.0 PCM（数字静音被编成零谱帧）时
                // log10(1e-10) = -200；与 idle 路径一致钳到 -60，
                // 否则界面会显示 -200 dB。
                (20.0 * (rms.max(1e-10)).log10()).max(-60.0)
            } else {
                -60.0
            };
            AUDIO_LEVEL_DB.store(level_db.to_bits(), Ordering::Relaxed);
            self.rms_sum = 0.0;
            self.rms_count = 0;
            self.last_stats = Instant::now();
        }
    }

    /// 长驻解码循环：等待/重建输出流，拉取并写出 PCM，维护 ASRC 与统计。
    fn run(mut self) {
        loop {
            // 代次过期（新一代 Start 已开启）立即退出并释放输出流：防止旧
            // 解码线程与新线程两条输出流按同一播放时间线交替 pull。
            if !self.session.is_audio_gen_current(self.audio_gen) {
                return;
            }
            self.sync_water_target();
            if self.handle_idle() {
                continue;
            }
            if !self.rebuild_output_if_failed() {
                return;
            }
            self.reset_on_epoch_change();

            // ── 水位（唯一观测量）──
            // ring = 已解码、已写进 PCM 环、还没被声卡接手的媒体量
            // 设备在途量由回调按“本批写入后”口径发布（含刚搬进驱动的那批）；
            // 与 ring 一起在 pull 前取值，`pull_and_trim` 在锁内补齐 pull 前的
            // jb.water_ms() 生成同一时刻快照（见 water_snapshot）。
            let ring_frames = self.aw.filled_frames() as u64;
            let dev_frames = self.aw.device_latency_frames();
            let current_ratio = self.aw.current_ratio();

            let Some(outcome) = self.pull_and_trim(ring_frames, dev_frames, current_ratio) else {
                // Epoch changed after `reset_on_epoch_change`; retry from the top so
                // the decoder and output state are reset before consuming new media.
                continue;
            };

            let (ff, du) = self.apply_drift(outcome.water, outcome.playing);

            self.publish_pipeline_stats(outcome.jb_water, outcome.pipe_ms, du, ff, outcome.arrival);

            let playing = outcome.playing;
            self.write_pull(outcome.pull, outcome.fec_peek_len);
            // 只有解码线程处于播放态时回调的欠载才计数（预缓冲/空闲为 false）
            self.aw.set_playback_active(playing);

            self.publish_periodic_stats();
        }
    }
}

///
/// 播放节拍完全由声卡播放头决定：
///   * 解码线程只在 `AudioWriter` 有空位时拉取帧，绝不无限预解码；
///   * 是否需要 PLC 由 `JitterBuffer::pull` 依据 `playhead_ts` 判定，
///     不存在"超过 N 毫秒没收到包就补"的计时器；
///   * 等待用 `park`/`unpark`（网络线程与音频回调共同唤醒），
///     超时值只是兜底唤醒，不参与播放决策。
pub(crate) fn init_audio_worker(session: Arc<Session>) {
    // 每次初始化开启新代次并置 Pending：旧 worker 随后的状态写入/句柄写入/
    // 循环 tick 会因代次不匹配被拒绝或直接退出。
    let audio_gen = session.begin_audio_init();
    let spawn_session = Arc::clone(&session);

    let spawn_result = std::thread::Builder::new()
        .name("udp2cal-decode".into())
        .spawn(move || {
            // 解码线程的节拍由声卡播放头驱动：被后台线程抢占一次就是一个
            // 10 ms 块的迟写，负载高的机器上表现为周期性 underrun（规范 8.2）。
            // 优先注册 MMCSS "Pro Audio" 获取音频调度配额；失败（音频服务被
            // 裁剪/组策略限制）才回退到 THREAD_PRIORITY_HIGHEST。
            let _mmcss = power::boost_current_thread("Audio", "解码线程");
            // 代次过期（已有更新一代 worker）：不得覆盖唤醒句柄，直接退出。
            if !spawn_session.set_decode_thread_if_gen(audio_gen, std::thread::current()) {
                return;
            }

            if let Some(ctx) = DecodeCtx::new(Arc::clone(&spawn_session), audio_gen) {
                // 初始化期间可能已有新一代 Start 开启：过期则释放输出流直接
                // 退出，不得进入 run()（防止两个解码线程/两条输出流并发）。
                if !spawn_session.is_audio_gen_current(audio_gen) {
                    drop(ctx);
                    return;
                }
                ctx.run();
            }
        });

    // 线程创建失败（极端堆耗尽 / 线程数上限）必须报错：
    // 原先用 `let _ =` 吞掉，`AudioInitState` 永远停在 Pending，等待超时后
    // 引擎照常启动 → UI 显示“运行中”但永远没有声音，日志一片空白。
    if let Err(e) = spawn_result {
        logf!("[Audio] 解码线程创建失败: {e}");
        // 仅当仍是该代次时落失败态，不覆盖之后新开的代次。
        session.set_audio_state_if_gen(audio_gen, AudioInitState::DeviceFailed);
    }
}

#[cfg(test)]
impl DecodeCtx {
    /// 仅测试：用不打开真实声卡的 AudioWriter 构造解码上下文。
    fn for_test(session: Arc<Session>) -> Self {
        let stats = session.audio_stats().clone();
        let water_target = session.water_target_ms();
        let audio_gen = session.audio_init_generation();
        let now = Instant::now();
        Self {
            session,
            audio_gen,
            stats,
            aw: audio::AudioWriter::for_test(48_000),
            dec: decoder::OpusDecoder::new().expect("test decoder"),
            device_rate: 48_000,
            drift: protocol::rtp::DriftController::with_target(48_000, water_target),
            device_rate_est: protocol::rtp::DeviceRateEstimator::with_rate(48_000),
            step: protocol::rtp::StepAbsorber::new(),
            water_target,
            payload: [0u8; protocol::rtp::OPUS_MAX_PAYLOAD],
            trim_payload: [0u8; protocol::rtp::OPUS_MAX_PAYLOAD],
            trim_ops: [(0, 0); TRIM_MAX_FRAMES],
            trim_frames: vec![0u8; TRIM_MAX_FRAMES * protocol::rtp::OPUS_MAX_PAYLOAD],
            silence_frame: [0.0f32; protocol::rtp::FRAME_SAMPLES as usize],
            last_epoch: 0,
            idle: false,
            rms_sum: 0.0,
            rms_count: 0,
            last_stats: now,
            last_packet_at: now,
            last_newest_ts: 0,
            underrun_at: None,
            idle_feedback: false,
            last_pcm: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::LATENCY_MS;
    use std::sync::atomic::Ordering;

    fn insert_test_packet(session: &Session, seq: u16, ts: u32, payload: &[u8]) {
        let pkt = protocol::rtp::RtpPacket {
            marker: false,
            seq,
            timestamp: ts,
            ssrc: 0x1234_5678,
            payload,
        };
        let _ = session.jitter().insert(&pkt);
    }

    #[test]
    fn frames_to_ms_rounds_up_so_gates_use_actual_duration() {
        // 48 kHz：1919 帧 = 39.98 ms 必须算 40（不得截成 39 绕过 DECODE_LIMIT）
        assert_eq!(frames_to_ms_ceil(1919, 48_000), 40);
        assert_eq!(frames_to_ms_ceil(1920, 48_000), 40);
        // PLC 提前量边界：960 帧 = 20 ms 恰在允许内；961 帧 = 20.02 ms 必须 >20
        assert_eq!(frames_to_ms_ceil(960, 48_000), 20);
        assert_eq!(frames_to_ms_ceil(961, 48_000), 21);
        // 44.1 kHz：40 ms = 1764 帧
        assert_eq!(frames_to_ms_ceil(1764, 44_100), 40);
        assert_eq!(frames_to_ms_ceil(1763, 44_100), 40);
        assert_eq!(frames_to_ms_ceil(882, 44_100), 20);
        assert_eq!(frames_to_ms_ceil(883, 44_100), 21);
        assert_eq!(frames_to_ms_ceil(0, 48_000), 0);
        // 速率 0 防除零；极大值防溢出
        assert_eq!(frames_to_ms_ceil(480, 0), 480_000);
        assert_eq!(frames_to_ms_ceil(u64::MAX, 48_000), u32::MAX);
    }

    #[test]
    fn water_snapshot_conserves_total_across_pull_and_write() {
        // pull 前：jb=120 ms，环 480 帧（10 ms），设备在途 480（10 ms）
        let before = water_snapshot(120, 480, 480, 48_000, 1.0);
        assert_eq!(before.jb_water, 120);
        assert_eq!(before.ring_ms, 10);
        assert_eq!(before.pipe_ms, 20);
        assert_eq!(before.water_ms, 140);
        assert_eq!(before.queued_media, 960);
        // pull 消费一帧（-10 ms）并写进环（+10 ms）：同一时刻总量仍是 140
        let after = water_snapshot(110, 960, 480, 48_000, 1.0);
        assert_eq!(after.pipe_ms, 30);
        assert_eq!(after.water_ms, 140);
        assert_eq!(after.water_ms, before.water_ms);
        // Pull::Wait 不消费不写：不变
        assert_eq!(water_snapshot(120, 480, 480, 48_000, 1.0), before);
        // 旧口径（pull 后 jb + pull 前 pipe）跨时刻拼接恰少一帧（10 ms）
        let torn = water_snapshot(110, 480, 480, 48_000, 1.0);
        assert_eq!(torn.water_ms, 130);
        // ring 1919 帧 @48k 在快照里也按 40 ms 计（不绕过 DECODE_LIMIT_MS）
        let full = water_snapshot(120, 1919, 0, 48_000, 1.0);
        assert_eq!(full.ring_ms, protocol::rtp::DECODE_LIMIT_MS);
        assert_eq!(full.pipe_ms, protocol::rtp::DECODE_LIMIT_MS);
    }

    #[test]
    fn pull_rechecks_epoch_under_jitter_lock_before_consuming_new_timeline() {
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        session.jitter().reset();
        let payload = [0x11u8; 3];
        insert_test_packet(&session, 0, 0, &payload);

        // Simulate reset/rebase after the run-loop epoch check but before pull.
        // The new timeline must remain untouched until the next loop resets decoder.
        let before_ts = session.jitter().next_ts();
        let before_occupancy = session.jitter().occupancy_frames();
        assert!(before_occupancy > 0);
        assert!(ctx.pull_and_trim(0, 0, 1.0).is_none());
        let jb = session.jitter();
        assert_eq!(jb.next_ts(), before_ts);
        assert_eq!(jb.occupancy_frames(), before_occupancy);
    }

    #[test]
    fn epoch_reset_keeps_device_rate_estimator() {
        let mut ctx = DecodeCtx::for_test(Session::for_test());
        let t0 = Instant::now();
        // 攒满 6 个 1 s 桶（48 kHz 标称速率）
        for i in 0..=6u64 {
            ctx.device_rate_est
                .observe(i * 48_000, t0 + Duration::from_secs(i));
        }
        assert_eq!(ctx.device_rate_est.buckets(), 6);
        assert!(ctx.device_rate_est.feedforward().is_some());
        // 让反馈控制器的 adjust 非零，便于确认 reset 生效
        ctx.drift.update(200, 1_000);
        let du = ctx.drift.update(200, 2_000);
        assert!(du != 0.0);

        // 重同步 / 空闲：只清反馈状态，保留设备前馈
        ctx.reset_estimators(false);
        assert_eq!(
            ctx.device_rate_est.buckets(),
            6,
            "epoch 变化/空闲不得清设备速率前馈"
        );
        assert!(ctx.device_rate_est.feedforward().is_some());
        assert_eq!(ctx.drift.adjust(), 0.0, "反馈状态必须复位");

        // 输出流重建：设备时钟原点变了，前馈必须重建
        ctx.reset_estimators(true);
        assert_eq!(ctx.device_rate_est.buckets(), 0);
        assert!(ctx.device_rate_est.feedforward().is_none());
    }

    #[test]
    fn fec_stat_counts_only_real_lbrr_rebuilds() {
        assert!(fec_frame_counted(true, true));
        assert!(
            !fec_frame_counted(true, false),
            "无 LBRR 时 decode_fec 退化成 PLC，不得计入 FEC"
        );
        assert!(!fec_frame_counted(false, true));
    }

    #[test]
    fn trimmed_decode_falls_back_to_conceal_on_invalid_packet() {
        let mut ctx = DecodeCtx::for_test(Session::for_test());
        // 一个非法负载：decode 失败后必须补一帧 conceal 推进解码器状态
        ctx.trim_ops[0] = (3, 0);
        ctx.trim_frames[..3].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
        ctx.decode_trimmed(1);
        assert_eq!(
            ctx.dec.last_packet_duration(),
            Some(protocol::rtp::FRAME_SAMPLES),
            "decode 失败后必须补 conceal（10 ms），否则解码器时间线少一帧"
        );
    }

    #[test]
    fn latency_keeps_last_value_when_arrival_is_missing() {
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ctx = DecodeCtx::for_test(Session::for_test());
        LATENCY_MS.store(77, Ordering::Relaxed);
        ctx.publish_pipeline_stats(10, 10, 0.0, 0.0, None);
        assert_eq!(
            LATENCY_MS.load(Ordering::Relaxed),
            77,
            "查不到到达记录时不得写入 0（保持上次估算）"
        );
        // 第二次调用前清零：若“有到达记录却不更新”的分支回归，值会停在 0，
        // 下面的下界断言才能捕获（原值 77 >= 50 会让未更新也恒真通过）。
        LATENCY_MS.store(0, Ordering::Relaxed);
        let at = Instant::now() - Duration::from_millis(55);
        ctx.publish_pipeline_stats(10, 10, 0.0, 0.0, Some(at));
        let v = LATENCY_MS.load(Ordering::Relaxed);
        // 只断言下界：elapsed 依真实时钟，并行调度/抢占超过 10 ms 会让上界假失败
        assert!(v >= 50, "查到后应正常更新（应不早于 50 ms）：{v}");
    }

    #[test]
    fn pull_and_trim_peeks_fec_payload_within_jitter_lock() {
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        {
            let p0 = [0x11u8; 3];
            let p1 = [0x22u8; 4];
            let p2 = [0x33u8; 5];
            insert_test_packet(&session, 0, 0, &p0);
            insert_test_packet(&session, 1, 480, &p1);
            // 缺少 ts=960 这一帧，ts=1440 是它的 LBRR 载体
            insert_test_packet(&session, 2, 1440, &p2);
        }
        // 前两轮消费真实包并进入 playing，把播放头推进到 ts=960 的洞前
        let o1 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(
            o1.pull,
            protocol::rtp::Pull::Packet { len: 3, .. }
        ));
        assert_eq!(o1.fec_peek_len, None);
        let o2 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(
            o2.pull,
            protocol::rtp::Pull::Packet { len: 4, .. }
        ));
        assert_eq!(o2.fec_peek_len, None);

        // 中段洞 PLC：pull 推进到 ts=1440，同一锁内前瞻到下一包负载
        let o3 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(o3.pull, protocol::rtp::Pull::Plc { ts: 960 }));
        assert_eq!(o3.fec_peek_len, Some(5), "锁内应前瞻到下一包长度");
        assert_eq!(
            &ctx.payload[..5],
            &[0x33u8; 5],
            "payload 应为下一包（ts=1440）负载"
        );
        // 前瞻不消费，下一轮 pull 仍能取到该真实包
        let o4 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(
            o4.pull,
            protocol::rtp::Pull::Packet { len: 5, ts: 1440 }
        ));
        assert_eq!(o4.fec_peek_len, None);
    }

    #[test]
    fn entering_idle_clears_rms_window_and_playback_gate() {
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        ctx.rms_sum = 999.0;
        ctx.rms_count = 480;
        ctx.last_stats = Instant::now() - Duration::from_millis(500);
        ctx.aw.set_playback_active(true);
        AUDIO_LEVEL_DB.store(0.0f32.to_bits(), Ordering::Relaxed);

        // 10 ms 后切回运行态并唤醒：避免等满 50 ms 兜底轮询
        let main = std::thread::current();
        let s = Arc::clone(&session);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            s.set_running(true);
            main.unpark();
        });
        let t0 = Instant::now();
        assert!(ctx.handle_idle());
        let elapsed = t0.elapsed();
        waker.join().unwrap();

        assert!(
            elapsed >= Duration::from_millis(5),
            "不得在清理后立即返回: {elapsed:?}"
        );
        assert!(ctx.idle);
        assert!(!ctx.aw.playback_active(), "进入空闲必须先关欠载计数门控");
        assert_eq!(ctx.rms_sum, 0.0);
        assert_eq!(ctx.rms_count, 0);
        let level = f32::from_bits(AUDIO_LEVEL_DB.load(Ordering::Relaxed));
        assert_eq!(level, -60.0, "空闲电平应为 -60 dB");
    }

    #[test]
    fn handle_idle_ignores_unparks_and_timeout_until_running_changes() {
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        let main = std::thread::current();
        let s = Arc::clone(&session);
        let ticker = std::thread::spawn(move || {
            // 模拟音频回调的 spurious unpark，期间跨越 50 ms 超时轮询
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(5));
                main.unpark();
            }
            std::thread::sleep(Duration::from_millis(60));
            s.set_running(true);
            main.unpark();
        });
        let t0 = Instant::now();
        assert!(ctx.handle_idle());
        let elapsed = t0.elapsed();
        ticker.join().unwrap();
        assert!(
            elapsed >= Duration::from_millis(60),
            "spurious unpark 或 50 ms 超时不得让空闲提前返回: {elapsed:?}"
        );
        assert!(session.running());
        assert!(ctx.idle);
    }

    #[test]
    fn handle_idle_wakes_promptly_when_running_changes() {
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        let main = std::thread::current();
        let s = Arc::clone(&session);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1));
            s.set_running(true);
            main.unpark();
        });
        let t0 = Instant::now();
        assert!(ctx.handle_idle());
        let elapsed = t0.elapsed();
        waker.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(45),
            "运行态变化应即时唤醒而非等满 50 ms: {elapsed:?}"
        );
        // 回到 run 顶部：运行态下 handle_idle 复位标志并返回 false
        assert!(!ctx.handle_idle());
        assert!(!ctx.idle);
    }

    #[test]
    fn epoch_change_clears_rms_window_and_playback_gate() {
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        ctx.rms_sum = 0.5 * 0.5 * 480.0;
        ctx.rms_count = 480;
        ctx.last_stats = Instant::now() - Duration::from_millis(500);
        ctx.aw.set_playback_active(true);
        AUDIO_LEVEL_DB.store(123.0f32.to_bits(), Ordering::Relaxed);

        // jitter reset 递增 epoch，触发新会话/重同步清理
        session.jitter().reset();
        ctx.reset_on_epoch_change();
        assert_eq!(ctx.rms_sum, 0.0);
        assert_eq!(ctx.rms_count, 0);
        assert!(!ctx.aw.playback_active(), "epoch 切换先关欠载门控再 flush");

        // 旧累积已清且窗口起点重置：不会发布旧电平
        ctx.publish_periodic_stats();
        assert_eq!(
            f32::from_bits(AUDIO_LEVEL_DB.load(Ordering::Relaxed)),
            123.0,
            "窗口重置后不得发布旧累积电平"
        );

        // 新窗口正常累计并发布（0.5 RMS ≈ -6.02 dB）
        ctx.rms_sum = 0.5 * 0.5 * 480.0;
        ctx.rms_count = 480;
        ctx.last_stats = Instant::now() - Duration::from_millis(150);
        ctx.publish_periodic_stats();
        let level = f32::from_bits(AUDIO_LEVEL_DB.load(Ordering::Relaxed));
        assert!(
            (level - (-6.02)).abs() < 0.05,
            "新窗口电平应正常发布: {level}"
        );
        assert_eq!(ctx.rms_sum, 0.0);
        assert_eq!(ctx.rms_count, 0);
    }

    #[test]
    fn trim_uses_post_trim_playhead_for_audible_ts() {
        // 裁剪会发布 [Step] 事件（全局诊断状态），与其他 diag 测试串行
        let _guard = crate::diag::DIAG_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = Session::for_test();
        let mut ctx = DecodeCtx::for_test(session.clone());
        let payload = [0x11u8; 1];
        // 30 帧 = 300 ms 总水位（目标 120 + 余量 100 以上）
        for i in 0..=12u32 {
            insert_test_packet(&session, i as u16, i * 480, &payload);
        }
        // 让后段包的到达时刻明显晚于前段（old play_ts=480 属于前段）
        std::thread::sleep(Duration::from_millis(120));
        for i in 13..=29u32 {
            insert_test_packet(&session, i as u16, i * 480, &payload);
        }

        // 首轮：消费 ts=0 并进入 playing，StepAbsorber 完成基准登记
        let o0 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(o0.pull, protocol::rtp::Pull::Packet { ts: 0, .. }));
        // 注入“持续超额已满 1.5 s”的确认起点（decide_at 自身用过去时刻，
        // 本次调用 elapsed 为 0 只登记 over_since 不算一次裁剪）
        let past = Instant::now() - Duration::from_millis(3000);
        let d = ctx.step.decide_at(300, 0, true, ctx.water_target, past);
        assert_eq!(d, protocol::rtp::StepDecision::NONE);
        assert_eq!(d.frames, 0);

        // 第二轮：裁剪 12 帧（ts 480..5760），播放头推进到 ts=6240 再 pull
        let o1 = ctx.pull_and_trim(0, 0, 1.0).expect("current epoch");
        assert!(matches!(
            o1.pull,
            protocol::rtp::Pull::Packet { ts: 6240, len: 1 }
        ));
        let arrival = o1.arrival.expect("裁剪后应能查到可听帧到达记录");
        assert!(
            arrival.elapsed() < Duration::from_millis(80),
            "audible_ts 应指向裁剪后的播放头（ts=6240，最近到达），而非旧 play_ts=480: {:?}",
            arrival.elapsed()
        );
    }
}
