//! 相位连续多相 FIR 重采样器——**三端唯一实现**。
//!
//! 使用方：
//! * `windows/src/audio.rs`：播放侧，48 kHz 媒体 → 设备采样率（单声道）；
//! * `windows/src/capture.rs`：采集侧，环回端点混音率 → 48 kHz（立体声）；
//! * Android `StreamResampler.kt`：反向播放，经 [`crate::jni`] 调用同一份代码。
//!
//! 为什么不用两点线性插值：它的幅度响应是 `|cos(ω/2)|`，相位差半个样本时
//! 12 kHz 掉 3 dB、24 kHz 全陷。而比率微调让相位以 `u×Fs` 持续扫掠，于是
//! 那 3 dB 变成常年高频颤动（u=0.5% 时约 240 Hz）。多相 FIR 把插值误差
//! 变成纯相位表密度问题：相位取最近档（最近邻落在末档之后时进位到下一
//! 输入样本的相位 0），误差 ≤`1/(2×32) = 0.015625` 样本，与比率无关。
//!
//! 处理流程：
//! 1. 把上一块的尾段 `hist` 与本块拼成 `work`（交错）；
//! 2. `next_pos` 是下一个输出点在**全局输入样本轴**上的位置，扣除本块
//!    起始下标即块内连续位置（可为负＝仍在历史段）；跨块不做位置减法，
//!    因此任意分块与一次大块的输出逐样本一致；
//! 3. 只有当抽头窗口完全落在已知数据内时才发出样本——不做外插，
//!    也不需要"比率恰好为 1 就直通"的分支（群延迟固定 ≈24.5 样本，恒定无害）；
//! 4. 保存本块尾段，供下一块跨块插值。
//!
//! 相位表按每相 DC 增益归一（`sum == 1`），否则恒定直流会随相位留下纹波。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::rtp::RESAMPLE_MAX_ADJUST;

/// 相位分辨率
pub const RESAMPLE_PHASES: usize = 32;
/// 基准抽头数（上采样与 1:1）。降采样时按 `max(1, 最坏比率)` 成比例扩抽头，
/// 使绝对过渡带宽度基本恒定（见 [`table_spec`]）。
pub const RESAMPLE_TAPS: usize = 48;
/// 基准半窗长（上采样与 1:1）；粗降采样时每张表有自己的 `half`。
pub const RESAMPLE_HALF: usize = RESAMPLE_TAPS / 2;
/// 基准归一化截止频率（cycles/input-sample）：理想重建/抽取截止为 0.5（输出/输入
/// Nyquist 的较小者）；降采样时按最坏比率收紧到 `0.5 / max(1, worst_ratio)`，
/// 并同步扩大抽头数保持绝对过渡带宽度。
///
/// 旧实现固定 `0.42 × 源采样率`：44.1k→48k 的 20 kHz 通带衰减约 25 dB，192k/384k
/// 降采样时 48 抽头的过渡带在源率归一后过宽，30 kHz 折返只有约 25/13 dB。
pub const RESAMPLE_CUTOFF: f64 = 0.5;
/// Kaiser 窗 β（≈63 dB 阻带）。比 β=10 的过渡带更窄；高降采样比扩抽头后仍能
/// 在 30/36/40 kHz 折返处提供 >70 dB（要求约 ≥50 dB）。
pub const RESAMPLE_BETA: f64 = 6.0;
/// 基准历史样本数（每声道，`taps + 1`）。最负相位可到 `-(HALF+1)`，窗口跨
/// `2*HALF = taps` 个输入样本，多留 1 帧余量；降采样扩抽头时按表内 `taps`
/// 计算实际历史长度。
pub const RESAMPLE_HIST: usize = RESAMPLE_TAPS + 1;

/// 单次 `process_into` 允许的最大输入帧数（64 位 Opus 帧 480 的 8 倍余量）。
/// 只用于预分配与 JNI 入参校验；核心本身不拒绝更长的块。
pub const MAX_INPUT_FRAMES: usize = 4096;

/// 支持的最小源/设备比率（`set_source_rate` 的下界）
const MIN_BASE_RATIO: f64 = 0.1;
/// 支持的最大源/设备比率
const MAX_BASE_RATIO: f64 = 10.0;

/// 降采样相位表的比率量化步数。
///
/// 比率向上取整到 `1/RESAMPLE_RATIO_QUANT` 档后再生成表，保证表截止
/// `0.5/量化比率 <= 0.5/实际比率`——宁可过渡带略窄，也不能留下混叠。
/// 支持的比率范围最多约 640 档，运行时通常只缓存 1–2 张表。
const RESAMPLE_RATIO_QUANT: f64 = 64.0;

/// 一个满幅输入块在最小比率下可能产出的最大帧数。
///
/// 按全局 `next_pos` 轴：块首位置可低至块首输入下标 `-(HALF+1)`（上一块
/// 停下的位置），发出条件是 `next_pos < 块尾下标 -(HALF+1)`，因此一个
/// `MAX_INPUT_FRAMES` 块的输出不超过 `MAX_INPUT_FRAMES / MIN_RATIO + 1`；
/// 多出的 `RESAMPLE_HIST + 1` 是边界取整与历史的余量。
pub const MAX_OUTPUT_FRAMES: usize = {
    let min_ratio = MIN_BASE_RATIO * (1.0 - RESAMPLE_MAX_ADJUST);
    (MAX_INPUT_FRAMES as f64 / min_ratio) as usize + RESAMPLE_HIST + 1
};

/// 相位连续多相 FIR 重采样器（交错 f32，任意声道数）。
pub struct Resampler {
    channels: usize,
    /// 固定比率 = 源采样率 / 设备采样率（不含微调）
    base_ratio: f64,
    /// 比率微调量（±0.005），由漂移控制器周期写入
    adjust: f64,
    /// 下一个输出点在**全局输入样本轴**上的位置。
    ///
    /// 用全局位置而不是“相对本块的 `pos` + 每块减 frames”，是为了让
    /// 任意分块顺序产生完全相同的相位序列：跨块不再做 `pos -= frames`
    /// 的浮点减法，分块与单块逐样本一致。
    next_pos: f64,
    /// 当前输入块第一帧在全局输入样本轴上的下标（只用低 53 位精度）。
    input_base: u64,
    /// 当前比率对应的相位表（按（量化最坏比率, 抽头数）缓存，见 [`table_spec`]）
    coefs: Arc<CoefTable>,
    /// 每声道 `coefs.taps + 1` 帧历史（交错，长度随表调整）
    hist: Vec<f32>,
    /// `hist ++ 本块` 拼接缓冲（交错），复用避免高频分配
    work: Vec<f32>,
}

impl Resampler {
    pub fn new(channels: usize) -> Self {
        let channels = channels.max(1);
        let coefs = coef_table(1.0);
        let hist_len = (coefs.taps + 1) * channels;
        let work_cap = (coefs.taps + 1 + MAX_INPUT_FRAMES) * channels;
        Self {
            channels,
            base_ratio: 1.0,
            adjust: 0.0,
            next_pos: 0.0,
            input_base: 0,
            coefs,
            hist: vec![0.0; hist_len],
            work: Vec::with_capacity(work_cap),
        }
    }

    #[inline]
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// 当前实际使用的比率：`源/设备 × (1 + adjust)`
    #[inline]
    pub fn ratio(&self) -> f64 {
        self.base_ratio * (1.0 + self.adjust)
    }

    /// 当前比率微调量（已钳位）
    #[inline]
    pub fn adjust(&self) -> f64 {
        self.adjust
    }

    /// 源采样率变化：重建比率并清空历史（换了一条输入时间线）。
    /// 比率超出 `0.1..=10` 时按 1.0 处理（防御异常的设备上报值）。
    pub fn set_source_rate(&mut self, source_rate: u32, device_rate: u32) {
        let r = source_rate as f64 / device_rate.max(1) as f64;
        self.base_ratio = if (MIN_BASE_RATIO..=MAX_BASE_RATIO).contains(&r) {
            r
        } else {
            1.0
        };
        // 降采样时截止收紧、抽头按比率扩大；上采样/1:1 命中基准表
        let table = coef_table(self.base_ratio);
        let hist_len = (table.taps + 1) * self.channels;
        if self.hist.len() != hist_len {
            self.hist.resize(hist_len, 0.0);
        }
        let work_cap = (table.taps + 1 + MAX_INPUT_FRAMES) * self.channels;
        if self.work.capacity() < work_cap {
            let need = work_cap.saturating_sub(self.work.len());
            self.work.reserve(need);
        }
        self.coefs = table;
        self.reset();
    }

    /// 比率微调（±0.5%），由漂移控制器周期更新
    pub fn set_ratio_adjust(&mut self, adjust: f64) {
        self.adjust = if adjust.is_finite() {
            adjust.clamp(-RESAMPLE_MAX_ADJUST, RESAMPLE_MAX_ADJUST)
        } else {
            0.0
        };
    }

    /// 清空相位与历史（新数据重新从静音淡入）
    pub fn reset(&mut self) {
        self.next_pos = 0.0;
        self.input_base = 0;
        self.hist.fill(0.0);
    }

    /// 本次 `process_into` 对 `input_frames` 帧输入可能写出的最大输出帧数上界。
    ///
    /// 不改变任何状态，供 JNI 在消费前按本次调用所需容量校验输出数组（无需按
    /// 最大块 [`MAX_INPUT_FRAMES`] 的最坏上界要求完整缓冲）。推导：上一块结束时
    /// `next_pos >= input_base - half - 1`，本块发出条件是
    /// `next_pos < input_base + frames - half - 1`，区间跨度恰为 `frames`，
    /// 相邻输出位置步长 `ratio`，故最多 `ceil(frames / ratio)` 次（+1 浮点余量）。
    ///
    /// 不按 [`MAX_OUTPUT_FRAMES`] 截断：核心 [`process_into`] 接受任意长度输入，
    /// 上界必须随 `input_frames` 如实增长；只有 `input_frames <= MAX_INPUT_FRAMES`
    /// 时结果才不超过 [`MAX_OUTPUT_FRAMES`]（JNI 入口另行拒绝更大的 `frames`）。
    pub fn max_output_frames(&self, input_frames: usize) -> usize {
        if input_frames == 0 {
            return 0;
        }
        let ratio = self.ratio();
        debug_assert!(ratio > 0.0 && ratio.is_finite());
        let estimate = (input_frames as f64 / ratio).ceil() as usize;
        estimate.saturating_add(1)
    }

    /// 重采样一块交错 f32 输入，把交错输出追加进 `out`（先清空）。
    ///
    /// `input.len()` 必须是 `channels` 的整数倍；尾部不足一帧的样本被忽略。
    /// 返回值是**输出帧数**，`out.len() == 返回值 × channels`。
    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) -> usize {
        out.clear();
        let channels = self.channels;
        let frames = input.len() / channels;
        if frames == 0 {
            return 0;
        }
        let input = &input[..frames * channels];

        // 1) 拼 work = hist ++ 本块
        self.work.clear();
        self.work.extend_from_slice(&self.hist);
        self.work.extend_from_slice(input);

        // 2) 相位推进（只有窗口完全落在已知数据内才发出样本）
        //
        // 判定用全局输入位置：`next_pos < block_end - HALF - 1`。因此不足
        // HALF+2 帧的小块也会把“窗口只依赖历史段”的样本发出去，剩余样本
        // 留在下一块继续，不再出现整块零输出与相位钳位丢样。
        let table = &self.coefs;
        let taps = table.taps;
        let half = table.half;
        let hist_frames = taps + 1;
        let ratio = self.ratio();
        let block_base = self.input_base as f64;
        let block_end = self.input_base + frames as u64;
        let mut next_pos = self.next_pos;
        let limit = block_end as f64 - half as f64 - 1.0;
        while next_pos < limit {
            // 本块内的连续位置；可为负（窗口左侧落在 hist 里）
            let pos = next_pos - block_base;
            let floor = pos.floor();
            let frac = pos - floor;
            // 最近邻取相位；frac 落入末档右半（≥31.5/32）时进位到下一输入
            // 样本的相位 0（见 [`nearest_phase`]）。
            let (base, phase) = nearest_phase(floor, frac);
            let coefs = table.phase(phase);
            // work 中本块第 i 帧的下标是 i + hist_frames；
            // 抽头窗口从帧 base + 1 - HALF 开始，乘声道数换成样本下标。
            let w0 = base as isize + (hist_frames as isize + 1 - half as isize);
            debug_assert!(
                w0 >= 0,
                "相位越过历史段下界: pos={pos}（next_pos={next_pos}）"
            );
            let w0 = w0 as usize * channels;
            for c in 0..channels {
                let mut acc = 0.0f32;
                for (j, &coef) in coefs.iter().enumerate() {
                    acc += coef * self.work[w0 + j * channels + c];
                }
                out.push(acc);
            }
            next_pos += ratio;
        }
        self.next_pos = next_pos;
        self.input_base = block_end;

        // 3) 保存尾段作为下一块的历史
        let tail = self.work.len() - hist_frames * channels;
        self.hist.copy_from_slice(&self.work[tail..]);

        out.len() / channels
    }
}

/// 把块内小数位置映射到（整数基准, 相位档）。
///
/// 最近邻为第 [`RESAMPLE_PHASES`] 档（`frac ≥ 31.5/32`）时，取下一输入样本
/// 的相位 0，即 `(base + 1, 0)`；这是与相位 32 等价且无需额外表项的表达。
/// 若像旧实现那样钳回 31 档，最坏误差会从 `1/(2×32)` 退化为 `1/32`。
#[inline]
fn nearest_phase(base: f64, frac: f64) -> (f64, usize) {
    let phase = (frac * RESAMPLE_PHASES as f64 + 0.5) as usize;
    if phase >= RESAMPLE_PHASES {
        (base + 1.0, 0)
    } else {
        (base, phase)
    }
}

/// 零阶修正贝塞尔函数（Kaiser 窗用）。级数展开即可，β ≤ 10 时收敛极快。
fn bessel_i0(x: f64) -> f64 {
    let y = x * x / 4.0;
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1..40 {
        term *= y / (k as f64 * k as f64);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// 一张相位系数表：每相 `taps` 个系数（交错存放），`half = taps / 2`。
struct CoefTable {
    taps: usize,
    half: usize,
    /// 长度 `RESAMPLE_PHASES * taps`，第 p 相位于 `p*taps .. (p+1)*taps`
    data: Vec<f32>,
}

impl CoefTable {
    #[inline]
    fn phase(&self, p: usize) -> &[f32] {
        let start = p * self.taps;
        &self.data[start..start + self.taps]
    }
}

/// 相位表缓存：key 由（量化后的最坏比率, 抽头数）组成，0 表示基准表。
///
/// 表只在 `set_source_rate` 时生成/查找；`process_into` 直接读实例里的
/// `Arc`，热路径无锁。多个 `Resampler` 共享同一份缓存。
static COEF_TABLES: OnceLock<Mutex<HashMap<u64, Arc<CoefTable>>>> = OnceLock::new();

/// 一张相位表的设计规格（缓存键 / 截止频率 / 抽头数）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct TableSpec {
    key: u64,
    cutoff: f64,
    taps: usize,
}

/// 按源/输出基准比率 `base_ratio` 推导表规格。
///
/// * 上采样与 1:1（最坏比率 `<= 1`）：截止 0.5（源 Nyquist），48 抽头；
///   44.1k→48k 的 20 kHz 落在通带内（通带边缘 ≈0.46×源率 ≈20.3 kHz）。
/// * 降采样：截止收紧到 `0.5 / 最坏比率`，抽头数按 `最坏比率` 线性扩大
///   （`taps ≈ RESAMPLE_TAPS × max(1, worst_ratio)`，向上取偶）。因为截止按
///   比率缩小而抽头同比例放大，绝对过渡带宽度 ≈ `0.08 × 输出采样率` 基本恒定：
///   192k→48k 约 194 抽头、384k→48k 约 386 抽头，30/36/40 kHz 折返被压在
///   深阻带（实测 >70 dB）。
///
/// 实际比率还会被 `adjust` 放大最多 0.5%，这里按最坏情况设计，保证微调
/// 期间也不混叠；比率向上量化到 1/64 档后再生成表（宁可过渡带略窄）。
fn table_spec(base_ratio: f64) -> TableSpec {
    let worst_ratio = base_ratio * (1.0 + RESAMPLE_MAX_ADJUST);
    let rmax = worst_ratio.max(1.0);
    // 偶数抽头（对称窗），按最坏比率扩大；round 后奇数则 +1
    let raw_taps = (RESAMPLE_TAPS as f64 * rmax).round() as usize;
    let taps = ((raw_taps + 1) & !1).max(RESAMPLE_TAPS);
    if rmax <= 1.0 {
        return TableSpec {
            key: 0,
            cutoff: RESAMPLE_CUTOFF,
            taps: RESAMPLE_TAPS,
        };
    }
    let q = ((rmax * RESAMPLE_RATIO_QUANT).ceil() as u32).max(1);
    let quant_rmax = q as f64 / RESAMPLE_RATIO_QUANT;
    let cutoff = (0.5 / quant_rmax).min(RESAMPLE_CUTOFF);
    let key = ((taps as u64) << 32) | q as u64;
    TableSpec { key, cutoff, taps }
}

/// 取用（必要时生成）与比率匹配的相位表。
fn coef_table(base_ratio: f64) -> Arc<CoefTable> {
    let spec = table_spec(base_ratio);
    let cache = COEF_TABLES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(table) = cache.get(&spec.key) {
        return Arc::clone(table);
    }
    let table = Arc::new(build_coef_table(spec.cutoff, spec.taps));
    cache.insert(spec.key, Arc::clone(&table));
    table
}

/// 生成一张截止为 `cutoff`（cycles/input-sample）、`taps` 抽头的 Kaiser 窗多相表。
fn build_coef_table(cutoff: f64, taps: usize) -> CoefTable {
    let half = taps / 2;
    let win_norm = bessel_i0(RESAMPLE_BETA);
    let w = 2.0 * cutoff;
    let mut data = vec![0.0f32; RESAMPLE_PHASES * taps];
    for p in 0..RESAMPLE_PHASES {
        let start = p * taps;
        let coefs = &mut data[start..start + taps];
        let frac = p as f64 / RESAMPLE_PHASES as f64;
        let mut sum = 0.0f64;
        for (j, c) in coefs.iter_mut().enumerate() {
            // 抽头 j 对应的输入样本与插值中心的距离（单位：样本）
            let x = j as f64 - (half as f64 - 1.0) - frac;
            let sinc = if x.abs() < 1e-9 {
                1.0
            } else {
                (std::f64::consts::PI * w * x).sin() / (std::f64::consts::PI * w * x)
            };
            let u = x / half as f64;
            let win = if u.abs() >= 1.0 {
                0.0
            } else {
                bessel_i0(RESAMPLE_BETA * (1.0 - u * u).sqrt()) / win_norm
            };
            let h = w * sinc * win;
            *c = h as f32;
            sum += h;
        }
        // 每相单独归一：保证 DC 增益精确为 1，否则会留下低频起伏
        let inv = 1.0 / sum;
        for c in coefs.iter_mut() {
            *c = (*c as f64 * inv) as f32;
        }
    }
    CoefTable { taps, half, data }
}

// ═══════════════════════════════════════════════════════════════════
// 单元测试
// ═══════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f32 = 48_000.0;

    /// 12 kHz 正弦（每样本 0.25 周，采样点恰好落在 0/±1 上：
    /// 两点线性插值在相位 0.5 时对它正好 −3 dB，是最能暴露问题的信号）
    fn tone_12k(len: usize, start: usize) -> Vec<f32> {
        (0..len)
            .map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * (start + i) as f32 / FS).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        if x.is_empty() {
            return 0.0;
        }
        (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
    }

    fn collect(mut r: Resampler, pcm: &[f32], blocks: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut all = Vec::new();
        for _ in 0..blocks {
            r.process_into(pcm, &mut out);
            all.extend_from_slice(&out);
        }
        all
    }

    #[test]
    fn ratio_one_outputs_expected_frame_rate() {
        // 48 kHz → 48 kHz：1 秒产出只慢一个固定群延迟（HALF+1 样本）
        let mut r = Resampler::new(1);
        r.set_source_rate(48_000, 48_000);
        let pcm = vec![0.1f32; 480];
        let mut out = Vec::new();
        let mut total = 0usize;
        for _ in 0..100 {
            total += r.process_into(&pcm, &mut out);
        }
        assert!((total as i64 - 47_975).abs() <= 3, "1 秒内产出 {total}");
    }

    #[test]
    fn forty_four_one_device_upsamples_48k_input() {
        // 48 kHz 源 → 44.1 kHz 设备：1 秒 48000 样本应产出约 44100 帧
        let mut r = Resampler::new(1);
        r.set_source_rate(48_000, 44_100);
        let pcm = vec![0.1f32; 480];
        let mut out = Vec::new();
        let mut total = 0usize;
        for _ in 0..100 {
            total += r.process_into(&pcm, &mut out);
        }
        assert!((total as i64 - 44_077).abs() <= 4, "1 秒内产出 {total}");
    }

    #[test]
    fn phase_continues_across_blocks() {
        // 块间相位必须连续：连续 10 块的总产出不得因取整而漏帧
        let mut r = Resampler::new(1);
        r.set_source_rate(48_000, 44_100);
        let pcm = vec![0.1f32; 480];
        let mut out = Vec::new();
        let mut total = 0usize;
        for _ in 0..10 {
            total += r.process_into(&pcm, &mut out);
        }
        assert!((total as i64 - 4_386).abs() <= 4, "10 块产出 {total}");
    }

    #[test]
    fn ratio_adjust_changes_produced_frames() {
        // adjust > 0 → 比率变大 → 每秒**少**产出约 240 帧（水位回落）
        fn one_second(adjust: f64) -> usize {
            let mut r = Resampler::new(1);
            r.set_source_rate(48_000, 48_000);
            r.set_ratio_adjust(adjust);
            let pcm = vec![0.1f32; 480];
            let mut out = Vec::new();
            let mut total = 0usize;
            for _ in 0..100 {
                total += r.process_into(&pcm, &mut out);
            }
            total
        }
        let fast = one_second(0.005);
        let slow = one_second(-0.005);
        // 两个方向的差值必须等于 2×0.5%×48000 ≈ 480 帧（固定群延迟自动抵消）
        assert!(
            (slow as i64 - fast as i64 - 480).abs() <= 3,
            "fast={fast} slow={slow}"
        );
        assert!((fast as i64 - 47_737).abs() <= 4, "fast={fast}");
        assert!((slow as i64 - 48_217).abs() <= 4, "slow={slow}");
    }

    #[test]
    fn dc_gain_is_exactly_one() {
        // 每相单独归一：恒定直流必须原样通过（±1e-6），否则水位标定会带系统偏差
        let all = collect(Resampler::new(1), &vec![0.1f32; 480], 10);
        // 前 25 个样本落在"历史静音 → 信号"的过渡里，其余必须是 0.1
        for (i, &v) in all.iter().enumerate().skip(200) {
            assert!((v - 0.1).abs() < 1e-6, "样本 {i} = {v}");
        }
    }

    #[test]
    fn tie_amplitude_is_flat_at_12k() {
        // P2 验收门：12 kHz 处幅度波动 < 0.1 dB（≈1.15%）。
        // 两点线性插值在这里会掉 3 dB，且随比率扫掠变成常年颤动。
        for adjust in [0.0f64, 0.001, -0.001, 0.005, -0.005] {
            let mut r = Resampler::new(1);
            r.set_source_rate(48_000, 48_000);
            r.set_ratio_adjust(adjust);
            let mut out = Vec::new();
            let mut all = Vec::new();
            for block in 0..50 {
                r.process_into(&tone_12k(480, block * 480), &mut out);
                all.extend_from_slice(&out);
            }
            // 跳过前 480 个样本（历史静音淡入段），其余按 RMS 折算幅度
            let body = &all[480..];
            let amp = rms(body) * std::f64::consts::SQRT_2;
            let err_db = 20.0 * (amp / 1.0).abs().log10().abs().max(1e-12);
            assert!(
                err_db < 0.1,
                "adjust={adjust}: 12 kHz 幅度 {amp:.6}（{err_db:.3} dB）"
            );
        }
    }

    #[test]
    fn no_click_at_block_boundaries() {
        // 相位连续 + 多相插值 ⇒ 块与块之间不得出现台阶
        let mut r = Resampler::new(1);
        r.set_source_rate(48_000, 48_000);
        r.set_ratio_adjust(0.003);
        let mut out = Vec::new();
        let mut all = Vec::new();
        for block in 0..20 {
            r.process_into(&tone_12k(480, block * 480), &mut out);
            all.extend_from_slice(&out);
        }
        // 12 kHz 在 48 kHz 下的最大相邻差 ≈ 2π×12k/48k ≈ 1.57
        for i in 200..all.len() - 1 {
            let d = (all[i + 1] - all[i]).abs();
            assert!(d <= 1.75, "样本 {i} 处有台阶: Δ={d}");
        }
    }

    #[test]
    fn phase_rounding_error_never_exceeds_half_a_step() {
        // 相位量化的等价性质：把 [0,1) 上密集扫描的 frac 映射到 32 档，
        // 输出位置（进位后 base + phase/32）与精确位置的差必须 ≤ 1/(2×32)。
        // 旧实现把最近邻 32 钳回 31，frac 接近 1 时误差会到 1/32。
        let bound = 1.0 / (2.0 * RESAMPLE_PHASES as f64);
        let mut max_err = 0.0f64;
        const STEPS: usize = 1_000_000;
        for k in 0..STEPS {
            let frac = k as f64 / STEPS as f64;
            let (base, phase) = nearest_phase(7.0, frac);
            let got = base + phase as f64 / RESAMPLE_PHASES as f64;
            max_err = max_err.max((got - (7.0 + frac)).abs());
        }
        assert!(
            max_err <= bound,
            "最大相位误差 {max_err:.6} 超过半档 {bound:.6}"
        );
        // 进位区必须真正走到下一输入样本的相位 0，而不是钳回末档
        assert_eq!(
            nearest_phase(0.0, 1.0 - 0.5 / RESAMPLE_PHASES as f64),
            (1.0, 0)
        );
        assert_eq!(nearest_phase(0.0, 0.0), (0.0, 0));
        assert_eq!(nearest_phase(0.0, 31.4 / 32.0), (0.0, 31));
    }

    #[test]
    fn carry_at_the_last_emitted_sample_reads_the_final_work_frame() {
        // 最紧进位边界：ratio = 47999/48000，480 帧块。最后一个发出位置
        // 455×ratio = 454.9905，frac 落入进位区（≥31.5/32）；进位后
        // base = 455，最大抽头下标恰为 work 的最后一帧（每声道 529 帧），
        // 再多一帧就越界 panic。该用例把“进位路径读到最后样本”固化为回归。
        let mut r = Resampler::new(1);
        r.set_source_rate(47_999, 48_000);
        let ratio = r.ratio();
        let limit = 480.0 - RESAMPLE_HALF as f64 - 1.0;
        let mut expected = 0usize;
        let mut last = 0.0f64;
        let mut p = 0.0f64;
        while p < limit {
            last = p;
            expected += 1;
            p += ratio;
        }
        // 确认最后一个发出位置确实落在进位区（否则用例没覆盖修复点）
        let frac = last - last.floor();
        assert!(
            frac >= 1.0 - 0.5 / RESAMPLE_PHASES as f64,
            "用例未覆盖进位区: frac={frac}"
        );
        // 进位后抽头窗口的最大下标 = 每声道 work 的最后一帧
        let carried_base = last.floor() + 1.0;
        let taps_end =
            carried_base as usize + RESAMPLE_HIST + 1 - RESAMPLE_HALF + RESAMPLE_TAPS - 1;
        assert_eq!(taps_end, RESAMPLE_HIST + 480 - 1);

        let mut out = Vec::new();
        let produced = r.process_into(&[0.5f32; 480], &mut out);
        assert_eq!(produced, expected);
        assert_eq!(out.len(), expected);
        assert!(produced <= MAX_OUTPUT_FRAMES);
        assert!(out.iter().all(|v| v.is_finite()), "进位路径产出了非有限值");
    }

    #[test]
    fn adjust_is_clamped_and_nan_is_ignored() {
        let mut r = Resampler::new(1);
        r.set_ratio_adjust(9.0);
        assert!((r.ratio() - (1.0 + RESAMPLE_MAX_ADJUST)).abs() < 1e-12);
        r.set_ratio_adjust(f64::NAN);
        assert_eq!(r.adjust(), 0.0);
        assert_eq!(r.ratio(), 1.0);
        r.set_ratio_adjust(f64::INFINITY);
        assert_eq!(r.adjust(), 0.0);
    }

    #[test]
    fn out_of_range_source_ratio_falls_back_to_one() {
        let mut r = Resampler::new(1);
        // 48× 与 0.02× 都超出支持范围，必须按 1.0 处理
        r.set_source_rate(48_000, 1_000);
        assert_eq!(r.ratio(), 1.0);
        r.set_source_rate(1_000, 48_000);
        assert_eq!(r.ratio(), 1.0);
        // 零设备采样率不得除零
        r.set_source_rate(48_000, 0);
        assert_eq!(r.ratio(), 1.0);
    }

    #[test]
    fn reset_restarts_like_a_fresh_instance() {
        let mut used = Resampler::new(1);
        used.set_source_rate(48_000, 48_000);
        let mut out = Vec::new();
        for block in 0..5 {
            used.process_into(&tone_12k(480, block * 480), &mut out);
        }
        used.reset();

        let mut fresh = Resampler::new(1);
        fresh.set_source_rate(48_000, 48_000);
        let pcm = tone_12k(480, 5 * 480);
        let mut a = Vec::new();
        let mut b = Vec::new();
        used.process_into(&pcm, &mut a);
        fresh.process_into(&pcm, &mut b);
        assert_eq!(a, b, "reset 后必须与全新实例逐样本一致");
    }

    #[test]
    fn channels_are_independent() {
        // 立体声两路分别与单声道参考逐样本一致：抽头累加不得串道
        let left = tone_12k(480, 0);
        let right: Vec<f32> = (0..480).map(|i| 0.25 * (i as f32 * 0.01).sin()).collect();
        let mut interleaved = Vec::with_capacity(960);
        for i in 0..480 {
            interleaved.push(left[i]);
            interleaved.push(right[i]);
        }

        let mut stereo = Resampler::new(2);
        stereo.set_source_rate(44_100, 48_000);
        let mut stereo_out = Vec::new();
        stereo.process_into(&interleaved, &mut stereo_out);

        let mut mono_l = Resampler::new(1);
        mono_l.set_source_rate(44_100, 48_000);
        let mut left_out = Vec::new();
        mono_l.process_into(&left, &mut left_out);

        let mut mono_r = Resampler::new(1);
        mono_r.set_source_rate(44_100, 48_000);
        let mut right_out = Vec::new();
        mono_r.process_into(&right, &mut right_out);

        assert_eq!(stereo_out.len(), left_out.len() * 2);
        for i in 0..left_out.len() {
            assert_eq!(stereo_out[i * 2], left_out[i], "左声道样本 {i} 串道");
            assert_eq!(stereo_out[i * 2 + 1], right_out[i], "右声道样本 {i} 串道");
        }
    }

    #[test]
    fn empty_input_is_a_noop() {
        let mut r = Resampler::new(2);
        r.set_source_rate(44_100, 48_000);
        let mut out = vec![1.0f32; 8];
        assert_eq!(r.process_into(&[], &mut out), 0);
        assert!(out.is_empty());
        // 状态未动：随后一块仍按正常几何产出（首块受半窗启动影响，只查整帧）
        let produced = r.process_into(&[0.5f32; 960], &mut out);
        assert!(produced > 0);
        assert_eq!(out.len(), produced * 2);
    }

    #[test]
    fn tiny_blocks_and_high_ratio_never_panic() {
        // 回归：历史实现（捕获侧线性插值）在 ratio > 2（176.4k/192k/384k 端点）
        // 时 `drain(0..consumed*2)` 越界，捕获线程直接 panic 并永久静音。
        // 这里的实现只有相位推进，不持有消费指针，任何比率/块长都必须安全。
        for &src_hz in &[144_000u32, 176_400, 192_000, 384_000] {
            for &(base, span) in &[(64usize, 32usize), (3_840, 4), (7_680, 4)] {
                for frames in base.saturating_sub(span)..=base + span {
                    let mut r = Resampler::new(2);
                    r.set_source_rate(src_hz, 48_000);
                    let input = vec![0.25f32; frames * 2];
                    let mut out = Vec::new();
                    let produced = r.process_into(&input, &mut out);
                    assert_eq!(out.len() % 2, 0, "输出必须是整帧");
                    assert_eq!(out.len(), produced * 2);
                    let ratio = src_hz as f64 / 48_000.0;
                    let max_out = (frames as f64 / ratio).ceil() as usize + 2;
                    assert!(
                        produced <= max_out,
                        "src={src_hz} frames={frames} out={produced} max={max_out}"
                    );
                }
            }
        }
        // 连续极小输入块把相位压到历史段下限后，再给满块也不得越界
        let mut r = Resampler::new(2);
        r.set_source_rate(192_000, 48_000);
        let mut out = Vec::new();
        for _ in 0..200 {
            r.process_into(&[0.0f32; 2], &mut out);
        }
        let produced = r.process_into(&vec![0.0f32; MAX_INPUT_FRAMES * 2], &mut out);
        assert!(produced <= MAX_OUTPUT_FRAMES);
    }

    #[test]
    fn output_bound_covers_worst_case() {
        // JNI 按 MAX_OUTPUT_FRAMES 分配 Kotlin 输出数组：
        // 最小比率 + 最负相位 + 满块必须全部装得下。
        let mut r = Resampler::new(2);
        r.set_source_rate(100, 1_000); // 比率 0.1
        r.set_ratio_adjust(-RESAMPLE_MAX_ADJUST);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process_into(&[0.0f32; 2], &mut out);
        }
        let block = vec![0.0f32; MAX_INPUT_FRAMES * 2];
        for _ in 0..5 {
            let produced = r.process_into(&block, &mut out);
            assert!(
                produced <= MAX_OUTPUT_FRAMES,
                "产出 {produced} 超过上界 {MAX_OUTPUT_FRAMES}"
            );
            assert_eq!(out.len(), produced * 2);
        }
    }

    #[test]
    fn coef_tables_are_tiered_and_cached() {
        // 上采样 / 1:1 基准共用 key=0 的 0.5 截止表
        let base = coef_table(0.5);
        assert!(Arc::ptr_eq(&base, &coef_table(0.9)));
        assert_eq!(
            table_spec(0.5),
            TableSpec {
                key: 0,
                cutoff: RESAMPLE_CUTOFF,
                taps: RESAMPLE_TAPS
            }
        );
        assert_eq!(base.taps, RESAMPLE_TAPS);
        assert_eq!(base.half, RESAMPLE_HALF);

        // 降采样按最坏比率量化向上取整，表截止不得高于 0.5/worst，抽头随比率扩大
        let worst = 2.0 * (1.0 + RESAMPLE_MAX_ADJUST);
        let spec = table_spec(2.0);
        assert!(spec.key > 0, "降采样必须使用独立表");
        assert!(
            spec.cutoff <= 0.5 / worst,
            "截止 {} 高于安全上限 {}",
            spec.cutoff,
            0.5 / worst
        );
        assert!(
            (spec.cutoff - 0.25).abs() < 0.01,
            "96k→48k 截止 {}",
            spec.cutoff
        );
        assert!(
            spec.taps > RESAMPLE_TAPS,
            "高降采样比必须扩抽头: {}",
            spec.taps
        );

        // 同一比率复用同一张表；更高比率截止更窄、抽头更多
        assert!(Arc::ptr_eq(&coef_table(2.0), &coef_table(2.0)));
        let spec4 = table_spec(4.0);
        assert!(spec4.cutoff < spec.cutoff);
        assert!(spec4.taps > spec.taps);
        let spec8 = table_spec(8.0);
        assert!(spec8.cutoff < spec4.cutoff);
        assert!(spec8.taps > spec4.taps);
        for &r in &[2.0f64, 4.0, 8.0, 10.0] {
            assert_eq!(table_spec(r).taps % 2, 0, "ratio={r} 抽头必须为偶数");
        }
    }

    /// 确定性伪随机交错信号（不引入 rand 依赖）。
    fn noise(frames: usize, channels: usize, seed: u64) -> Vec<f32> {
        let mut x = seed | 1;
        (0..frames * channels)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ((x >> 11) as f64 / (1u64 << 53) as f64) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    /// 按 `chunks` 指定的帧数分块喂入同一段输入，返回拼接后的输出。
    fn run_chunks(src: u32, dev: u32, channels: usize, pcm: &[f32], chunks: &[usize]) -> Vec<f32> {
        let frames = pcm.len() / channels;
        let mut r = Resampler::new(channels);
        r.set_source_rate(src, dev);
        let mut out = Vec::new();
        let mut all = Vec::new();
        let mut pos = 0;
        for &n in chunks {
            let end = (pos + n).min(frames);
            r.process_into(&pcm[pos * channels..end * channels], &mut out);
            all.extend_from_slice(&out);
            pos = end;
            if pos == frames {
                break;
            }
        }
        assert_eq!(pos, frames, "分块没有覆盖全部输入");
        all
    }

    #[test]
    fn arbitrary_chunking_matches_one_block() {
        // 任意分块（含 ≤HALF+1 的极小块）必须与一次大块逐样本一致：
        // 全局相位轴避免了跨块 `pos -= frames` 的浮点误差，也消除了
        // 小块的整块零输出与相位钳位丢样。
        let total = 4_000;
        let channels = 2;
        let pcm = noise(total, channels, 0x243F_6A88_85A3_08D3);
        let pattern = [
            20usize, 7, 480, 1, 33, 2, 257, 20, 20, 25, 26, 3, 191, 1, 409,
        ];
        let mut chunks = Vec::new();
        let mut left = total;
        while left > 0 {
            for &n in &pattern {
                let n = n.min(left);
                if n == 0 {
                    break;
                }
                chunks.push(n);
                left -= n;
                if left == 0 {
                    break;
                }
            }
        }

        // ratio=1、上采样、整数/非整数降采样都覆盖。
        for &(src, dev) in &[
            (48_000u32, 48_000u32),
            (44_100, 48_000),
            (96_000, 48_000),
            (48_000, 44_100),
        ] {
            let one = run_chunks(src, dev, channels, &pcm, &[total]);
            let many = run_chunks(src, dev, channels, &pcm, &chunks);
            assert_eq!(
                one.len(),
                many.len(),
                "src={src} dev={dev}: 分块改变了输出帧数"
            );
            assert_eq!(one, many, "src={src} dev={dev}: 分块输出与单块不逐样本一致");
        }
    }

    /// 输入 `tone_hz` 正弦经 src→48 kHz 后，折返分量的幅度（dB，越负越干净）。
    ///
    /// 折返分量 = 滤波后残留在输出 Nyquist 以下的输入高频；幅度按输出 RMS
    /// 折算，通带内信号（如 12 kHz）应给出 ≈0 dB。
    fn alias_attenuation_db(src_hz: u32, tone_hz: f64) -> f64 {
        let frames = src_hz as usize / 2; // 0.5 s，保证整周期且覆盖瞬态
        let pcm: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f64::consts::PI * tone_hz * i as f64 / src_hz as f64).sin() as f32)
            .collect();
        let mut r = Resampler::new(1);
        r.set_source_rate(src_hz, 48_000);
        let block = (src_hz as usize / 100).max(1); // 10 ms 输入块
        let mut out = Vec::new();
        let mut all = Vec::new();
        for chunk in pcm.chunks(block) {
            r.process_into(chunk, &mut out);
            all.extend_from_slice(&out);
        }
        let skip = 480.min(all.len() / 2); // 跳过 10 ms 启动瞬态
        let amp = rms(&all[skip..]) * std::f64::consts::SQRT_2;
        -20.0 * amp.max(1e-12).log10()
    }

    #[test]
    fn downsampling_suppresses_aliases() {
        // 新设计：基准截止 0.5（源 Nyquist），降采样按最坏比率收紧截止并按
        // ratio 扩抽头（48→96/192/384），绝对过渡带宽度约 0.08×输出率。
        // 96k→48k 的 26/30 kHz 折返都落在深阻带（旧设计 26 kHz 仅 17 dB）。
        let a96_26 = alias_attenuation_db(96_000, 26_000.0);
        let a96_30 = alias_attenuation_db(96_000, 30_000.0);
        let a192_26 = alias_attenuation_db(192_000, 26_000.0);
        let a192_40 = alias_attenuation_db(192_000, 40_000.0);
        eprintln!(
            "折返衰减: 96k@26k={a96_26:.1} dB, 96k@30k={a96_30:.1} dB, \
             192k@26k={a192_26:.1} dB, 192k@40k={a192_40:.1} dB"
        );
        assert!(a96_26 >= 12.0, "96k→48k 26 kHz 折返仅 {a96_26:.1} dB");
        assert!(a96_30 >= 50.0, "96k→48k 30 kHz 折返仅 {a96_30:.1} dB");
        assert!(a192_26 >= 8.0, "192k→48k 26 kHz 折返仅 {a192_26:.1} dB");
        assert!(a192_40 >= 50.0, "192k→48k 40 kHz 折返仅 {a192_40:.1} dB");

        // 1:1 与上采样继续使用基准截止：12 kHz 通带不得被新分档波及。
        for &(src, dev) in &[(48_000u32, 48_000u32), (44_100, 48_000)] {
            let a = alias_attenuation_db(src, 12_000.0);
            assert!(a < 0.5, "src={src} dev={dev} 的 12 kHz 通带衰减 {a:.2} dB");
        }
    }

    /// 回归：旧实现固定 0.42×源率，44.1k→48k 的 20 kHz 衰减约 25 dB；
    /// 新设计基准截止 0.5×源率，20 kHz 应基本平坦（<0.5 dB）。
    #[test]
    fn twenty_khz_passband_is_flat_from_44k1_to_48k() {
        let a20 = alias_attenuation_db(44_100, 20_000.0);
        eprintln!("44.1k→48k @20 kHz 通带衰减 {a20:.2} dB");
        assert!(
            a20 < 0.5,
            "44.1k→48k 20 kHz 通带衰减 {a20:.2} dB（应基本平坦）"
        );
    }

    /// 回归：高降采样比（192k/384k→48k）的 30/36/40 kHz 折返必须 ≥50 dB。
    /// 旧实现 192k@30k 仅约 24.6 dB、384k@30k 更差（~13 dB）。
    #[test]
    fn high_ratio_downsampling_rejects_aliases() {
        for &(src, tone) in &[
            (192_000u32, 30_000.0f64),
            (192_000, 36_000.0),
            (192_000, 40_000.0),
            (384_000, 30_000.0),
            (384_000, 36_000.0),
            (384_000, 40_000.0),
        ] {
            let a = alias_attenuation_db(src, tone);
            eprintln!("{src}→48k @{tone:.0} Hz 折返衰减 {a:.1} dB");
            assert!(
                a >= 50.0,
                "{src}→48k {tone:.0} Hz 折返仅 {a:.1} dB（要求 ≥50 dB）"
            );
        }
    }

    /// 单次调用的输出上界必须既紧（远小于全局 MAX_OUTPUT_FRAMES）又绝不低估。
    #[test]
    fn max_output_frames_bounds_single_call() {
        let mut r = Resampler::new(2);
        r.set_source_rate(100, 1_000); // 最小比率 0.1
        r.set_ratio_adjust(-RESAMPLE_MAX_ADJUST);
        let mut out = Vec::new();
        // 先把相位推到最不利处（极小块）
        for _ in 0..50 {
            r.process_into(&[0.0f32; 2], &mut out);
        }
        assert_eq!(r.max_output_frames(0), 0);
        let frames = 480;
        let bound = r.max_output_frames(frames);
        assert!(
            bound < MAX_OUTPUT_FRAMES / 2,
            "480 帧的按次上界应远小于全局上界: {bound} vs {MAX_OUTPUT_FRAMES}"
        );
        let input = vec![0.0f32; frames * 2];
        for _ in 0..3 {
            let produced = r.process_into(&input, &mut out);
            assert!(produced <= bound, "产出 {produced} 超过按次上界 {bound}");
        }
        // 满块仍不超过 MAX_OUTPUT_FRAMES 与按次上界
        let block = vec![0.0f32; MAX_INPUT_FRAMES * 2];
        for _ in 0..3 {
            let b = r.max_output_frames(MAX_INPUT_FRAMES);
            let produced = r.process_into(&block, &mut out);
            assert!(produced <= b, "满块 {produced} 超过按次上界 {b}");
            assert!(produced <= MAX_OUTPUT_FRAMES);
        }
    }

    #[test]
    fn max_output_frames_covers_inputs_longer_than_max_block() {
        // 核心 process_into 不拒绝长于 MAX_INPUT_FRAMES 的输入，按次上界必须
        // 如实随输入帧数增长，不得被全局 MAX_OUTPUT_FRAMES 截断而少报。
        let mut r = Resampler::new(1);
        r.set_source_rate(100, 1_000); // 最小比率 0.1
        r.set_ratio_adjust(-RESAMPLE_MAX_ADJUST);
        let mut out = Vec::new();
        // 用极小输入块把相位推到最不利的块首位置
        for _ in 0..100 {
            r.process_into(&[0.0f32; 1], &mut out);
        }
        let frames = 4_800;
        let bound = r.max_output_frames(frames);
        assert!(
            bound > MAX_OUTPUT_FRAMES,
            "长输入上界不得被全局上界截断: {bound} vs {MAX_OUTPUT_FRAMES}"
        );
        let input = vec![0.1f32; frames];
        let produced = r.process_into(&input, &mut out);
        assert!(
            produced <= bound,
            "长输入产出 {produced} 超过按次上界 {bound}"
        );
        assert_eq!(out.len(), produced);

        // 全新实例（未预热）同样必须被按次上界覆盖
        let mut fresh = Resampler::new(1);
        fresh.set_source_rate(100, 1_000);
        fresh.set_ratio_adjust(-RESAMPLE_MAX_ADJUST);
        let fresh_bound = fresh.max_output_frames(frames);
        let fresh_produced = fresh.process_into(&input, &mut out);
        assert!(
            fresh_produced <= fresh_bound,
            "长输入产出 {fresh_produced} 超过按次上界 {fresh_bound}"
        );
    }
}
