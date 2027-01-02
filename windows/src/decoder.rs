// Opus 解码器封装 - audiopus 0.3.0-rc.0
//
// v3 只使用一种解码配置：**48 kHz / 单声道 / 固定 10 ms 帧**。
// 声道数由方向决定（正向 Windows 收单声道，反向 Android 收立体声），
// 不得从 RTP 头或控制包推断；帧长固定 480 采样，任何其它长度都视为异常。
use audiopus::coder::{Decoder, GenericCtl};
use audiopus::packet::{self, Packet};
use audiopus::{Channels, MutSignals, SampleRate};
use std::convert::TryFrom;

use crate::protocol::rtp::OPUS_FRAME_SAMPLES;

/// Deep PLC 运行时开关：解码复杂度 ≥5 且库以 OPUS_DEEP_PLC 构建时启用
const DEEP_PLC_COMPLEXITY: u8 = 5;

pub struct OpusDecoder {
    decoder: Decoder,
    pcm_buf: Vec<f32>,
    /// 上一成功解码包是否为 CELT-only（TOC config ≥ 16）；`None` = 尚未解码。
    ///
    /// libopus 的 `decode_fec` 在 `st->mode == MODE_CELT_ONLY` 时会直接退回
    /// PLC（仍返回 480），即使当前包声明了 LBRR。记录上一包模式后，统计
    /// 才能区分“真的 FEC 重建”与“退化的 PLC”。
    last_decoded_celt_only: Option<bool>,
}

impl OpusDecoder {
    pub fn new() -> Result<Self, audiopus::Error> {
        let decoder = Decoder::new(SampleRate::Hz48000, Channels::Mono)?;
        // Opus 1.5+：复杂度 ≥5 时启用 Deep PLC（库需 OPUS_DEEP_PLC 构建），
        // 未编译该特性时此调用无效，经典 PLC 照常工作。
        let _ = decoder.set_complexity(DEEP_PLC_COMPLEXITY);
        Ok(Self {
            decoder,
            pcm_buf: vec![0.0f32; OPUS_FRAME_SAMPLES as usize],
            last_decoded_celt_only: None,
        })
    }

    /// 重置解码器状态（重同步 / 新会话）。
    ///
    /// 使用 libopus 的 `OPUS_RESET_STATE`（`GenericCtl::reset_state`）原地清空
    /// 解码状态（含 Deep PLC 的 LPCNet/PLC 状态），不重新分配、不重置之前
    /// 设置的 `complexity`（libopus 保留 `complexity`，Deep PLC 配置因此保持）。
    pub fn reset(&mut self) {
        if let Err(e) = self.decoder.reset_state() {
            crate::defer_logf!("[Decoder] 重置解码器状态失败: {e}");
        }
        // 无论 reset 成功与否，上一包的模式记录都不可再信（失败时上一包
        // 模式同样不能沿用），保守置为未知。
        self.last_decoded_celt_only = None;
    }

    /// 该包是否恰好是一帧 10 ms（每帧 480、总样本 480）。
    ///
    /// 必须在调用 `decode_float` **之前**检查：libopus 会先把 2.5/5 ms 短包
    /// 成功解码并更新内部状态（`frame_size` / `last_packet_duration`），
    /// Rust 侧随后才因 `n != 480` 丢弃并调用 `conceal`，解码器时间线因此
    /// 错位。超长包（20/40/60 ms）同样被前置拒绝。
    fn is_one_10ms_frame(data: &[u8]) -> bool {
        let want = OPUS_FRAME_SAMPLES as usize;
        let Ok(probe) = Packet::try_from(data) else {
            return false;
        };
        if packet::samples_per_frame(probe, SampleRate::Hz48000).ok() != Some(want) {
            return false;
        }
        let Ok(probe) = Packet::try_from(data) else {
            return false;
        };
        packet::nb_samples(probe, SampleRate::Hz48000).ok() == Some(want)
    }

    /// 解码一个 10 ms Opus 包。返回 480（成功）或 `None`（包不合规或解码失败）。
    ///
    /// 前置校验包长：不合规的包直接返回 `None` 且**不触碰** libopus 状态，
    /// 调用方补的 PLC 仍按 10 ms 推进。任何失败路径都把上一包模式记录置为
    /// 未知：[`decode_float`](audiopus::coder::Decoder::decode_float) 在返回错误前
    /// 可能已改写 libopus 的 `st->mode`（先写 TOC 模式再解码帧），Rust 侧不能
    /// 继续沿用旧的 CELT-only 判定，否则后续 `FEC_FRAMES` 统计与 libopus 实际
    /// 状态不一致。
    pub fn decode(&mut self, data: &[u8]) -> Option<usize> {
        self.last_decoded_celt_only = None;
        if !Self::is_one_10ms_frame(data) {
            return None;
        }
        let pkt = Packet::try_from(data).ok()?;
        let want = OPUS_FRAME_SAMPLES as usize;
        let signals = MutSignals::try_from(&mut self.pcm_buf[..want]).ok()?;
        match self.decoder.decode_float(Some(pkt), signals, false) {
            Ok(n) if n == want => {
                self.last_decoded_celt_only = Some(toc_config_is_celt_only(data[0] >> 3));
                Some(n)
            }
            // 解码失败（或长度异常）：模式记录保持未知，直到下一次成功解码
            _ => None,
        }
    }

    /// 用**下一个包**里的 LBRR 冗余重建刚刚丢失的那一帧（Opus 带内 FEC）。
    ///
    /// libopus 语义（RFC 6716 §4.4）：`opus_decode(..., decode_fec = 1)` 不解析
    /// `pkt` 自己的音频，而是用它携带的 LBRR 冗余还原**上一帧**。因此调用方
    /// 必须保证同一个包随后还会用 `fec = false` 正常解码一次，解码器状态才连续。
    ///
    /// 包内没有 LBRR（发送端没开 in-band FEC）时 libopus 自动退化成 PLC，
    /// 所以这个调用不会比 [`conceal`](Self::conceal) 更差——但只有发送端开了
    /// FEC 才有真实收益。返回 `None` 表示该包未通过 10 ms 帧长校验（未触碰
    /// libopus 状态）或 libopus 解码失败；调用方应自行补 `conceal()`，
    /// `conceal()` 也失败才走静音（见 `session/audio.rs` 的
    /// `fec_n.or_else(|| self.dec.conceal())`）。
    pub fn decode_fec(&mut self, data: &[u8]) -> Option<usize> {
        // FEC 重建会把 libopus 的 `st->mode` 改为该包声明的模式，无 LBRR/失败时
        // 退化成 PLC 也会推进解码器状态；调用方无法区分实际走了哪条路径，模式
        // 记录统一置为未知，直到下一次成功 `decode` 再更新（保守不计 FEC）。
        self.last_decoded_celt_only = None;
        // 与 `decode` 同样先校验帧长：短/长包不得先污染解码器内部状态。
        if !Self::is_one_10ms_frame(data) {
            return None;
        }
        let pkt = Packet::try_from(data).ok()?;
        // 只交出**恰好一帧**的输出缓冲：`opus_decode(fec = 1)` 会把调用方给的
        // `frame_size` 填满（第一帧是 LBRR 重建，后面都是补的 PLC），
        // 实测传 5760 就返回 5760。我们的时间线固定 10 ms，多出来的帧会被
        // 当成"这一帧"写进播放环 → 延迟棘轮，所以这里必须自己掐住长度。
        let want = OPUS_FRAME_SAMPLES as usize;
        let signals = MutSignals::try_from(&mut self.pcm_buf[..want]).ok()?;
        match self.decoder.decode_float(Some(pkt), signals, true) {
            Ok(n) if n == want => Some(n),
            _ => None,
        }
    }

    /// 丢包隐藏：恒定产出一帧 10 ms（480 采样）。
    ///
    /// libopus 在 `data == NULL`（PLC）时会把调用方给的 `frame_size` 填满：
    /// `opus_decode_native` 以内部 `st->frame_size` 为步长循环调用
    /// `opus_decode_frame(PLC)` 直到输出达到 `frame_size`。若把整个 5760 采样
    /// 缓冲交出去，一次 `conceal()` 就会推进解码器状态 **120 ms（12 帧）**；
    /// 尾部 hold 每消费一帧调用一次，状态推进速度是真实时间的 12 倍，迟到包
    /// 再按时到达也早已失步。因此这里与 [`decode`](Self::decode) / [`decode_fec`](Self::decode_fec)
    /// 一样只交出恰好一帧（480 采样）的缓冲。
    pub fn conceal(&mut self) -> Option<usize> {
        // PLC 会推进/改写解码器内部状态：上一包模式不再可靠，置为未知。
        self.last_decoded_celt_only = None;
        let want = OPUS_FRAME_SAMPLES as usize;
        let signals = MutSignals::try_from(&mut self.pcm_buf[..want]).ok()?;
        match self.decoder.decode_float(None, signals, false) {
            Ok(n) if n > 0 => {
                let n = n.min(want);
                if n < want {
                    self.pcm_buf[n..want].fill(0.0);
                }
                Some(want)
            }
            _ => None,
        }
    }

    /// 最近一次解码/补偿得到的 PCM（长度由上一次调用的返回值决定）
    pub fn pcm_mut(&mut self, n: usize) -> &mut [f32] {
        &mut self.pcm_buf[..n]
    }

    /// 上一次 libopus 解码/隐藏帧的采样数（测试用于验证“一次 conceal 只推进
    /// 一帧 10 ms”，而不是 5760 采样）。
    #[cfg(test)]
    pub(crate) fn last_packet_duration(&self) -> Option<u32> {
        self.decoder.last_packet_duration().ok()
    }

    /// 当前包能否真的借助上一包状态完成带内 FEC（LBRR）重建，用于 `FEC_FRAMES`。
    ///
    /// 除当前包自身声明 LBRR 外，还要求上一次成功解码的包不是 CELT-only：
    /// 此时 libopus 的 `st->mode == MODE_CELT_ONLY` 会让 `decode_fec` 直接
    /// 退化为 PLC，同样返回 480，不能计为 FEC。解码失败、`decode_fec` 或 PLC
    /// 之后模式记录为 `None`（未知），此处保守返回 `false`，直到下一次成功
    /// `decode` 更新。
    pub(crate) fn fec_lbrr_eligible(&self, data: &[u8]) -> bool {
        self.last_decoded_celt_only == Some(false) && packet_can_supply_lbrr(data)
    }
}

// UDP2CAL 本地扩展（opus-src/src/opus_decoder.c）：解析包内真正的 LBRR 标志。
// 不在 audiopus 绑定里，但 audiopus_sys 已链接静态 opus 库并导出该符号。
unsafe extern "C" {
    fn opus_packet_has_lbrr(packet: *const u8, len: i32) -> i32;
}

/// TOC 配置号是否对应 10 ms 的 SILK-only / Hybrid 帧。
///
/// 只有这类包才可能给上一帧（本接收端固定 10 ms）携带 LBRR；CELT-only 或
/// 20/40/60 ms 的帧在 `decode_fec` 里会退化成 PLC（`frame_size < packet_frame_size`
/// 或 `MODE_CELT_ONLY`）。
fn toc_config_is_10ms_silk_or_hybrid(config: u8) -> bool {
    matches!(config, 0 | 4 | 8 | 12 | 14)
}

/// TOC 配置号是否对应 CELT-only（config ≥ 16：2.5/5/10/20 ms 的 CELT 帧）。
fn toc_config_is_celt_only(config: u8) -> bool {
    config >= 16
}

/// 该包是否真的携带可用于重建上一帧的带内 FEC（LBRR）。
///
/// 语义比“模式不是 CELT-only”严格：用 libopus 的 `opus_packet_has_lbrr`
/// 读取 SILK/Hybrid 首帧的 LBRR 标志。用于 `FEC_FRAMES` 统计——`decode_fec`
/// 在包内没有 LBRR 时会自动退化成 PLC 并同样返回 480，不能凭返回值计数。
pub(super) fn packet_can_supply_lbrr(data: &[u8]) -> bool {
    let Some(&toc) = data.first() else {
        return false;
    };
    if !toc_config_is_10ms_silk_or_hybrid(toc >> 3) {
        return false;
    }
    if data.len() > i32::MAX as usize {
        return false;
    }
    // SAFETY: `data` 的指针与长度来自同一个有效切片；libopus 只读取 `len` 字节，
    // 不保留指针。函数在已链接的 opus 库中导出。
    unsafe { opus_packet_has_lbrr(data.as_ptr(), data.len() as i32) > 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audiopus::coder::Encoder;
    use audiopus::{Application, Bitrate};

    fn encode_ms(dec: &mut OpusDecoder, ms: usize) -> usize {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio)
            .expect("create encoder");
        enc.set_complexity(10).expect("complexity");
        let pcm = vec![0.1f32; 48 * ms]; // 48 kHz 单声道
        let mut buf = vec![0u8; 1500];
        let len = enc.encode_float(&pcm, &mut buf).expect("encode");
        // 把包喂给解码器：20/40/60 ms 会被 decode 拒绝
        assert_eq!(dec.decode(&buf[..len]), None, "{ms} ms 包应被拒绝");
        len
    }

    /// 用指定输入样本数编码一帧 48 kHz 单声道（2.5 ms=120、5=240、10=480…）。
    fn encode_samples(samples: usize) -> Vec<u8> {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::LowDelay)
            .expect("create encoder");
        enc.set_complexity(10).expect("complexity");
        let pcm = vec![0.1f32; samples];
        let mut buf = vec![0u8; 1500];
        let n = enc.encode_float(&pcm, &mut buf).expect("encode");
        buf.truncate(n);
        buf
    }

    /// 回归：短帧（2.5/5 ms）曾被 libopus 先成功解码并更新内部状态后，Rust 侧
    /// 才发现长度不是 480 返回 `None`；随后 `conceal` 按被污染的帧长推进，
    /// 解码器与播放时间线错位。必须在触碰解码器前拒绝；20/40 ms 长包同理。
    #[test]
    fn short_and_long_packets_are_rejected_before_touching_decoder() {
        let mut dec = OpusDecoder::new().expect("decoder");
        let valid = encode_samples(FRAME);
        assert_eq!(dec.decode(&valid), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));

        for (samples, label) in [
            (120usize, "2.5 ms"),
            (240, "5 ms"),
            (960, "20 ms"),
            (1920, "40 ms"),
        ] {
            let pkt = encode_samples(samples);
            assert_eq!(dec.decode(&pkt), None, "{label} 包必须被前置拒绝");
            assert_eq!(
                dec.last_packet_duration(),
                Some(FRAME as u32),
                "{label} 被拒后不得改动 libopus 状态（frame_size/时长）"
            );
            // 若状态被短帧污染，PLC 会按错误帧长推进或输出；这里必须仍是 10 ms
            assert_eq!(
                dec.conceal(),
                Some(FRAME),
                "{label} 之后 PLC 必须仍是 10 ms"
            );
            assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
            // 后续真实 10 ms 包仍可正常解码
            assert_eq!(dec.decode(&valid), Some(FRAME));
            assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        }
    }

    /// 回归：被拒绝的长帧会污染 libopus 的 `frame_size`，PLC 曾因此返回
    /// 960/1920/2880 而被当作一帧 10 ms 写入播放环（延迟棘轮）。
    #[test]
    fn conceal_is_always_one_10ms_frame_after_rejected_long_packet() {
        let want = OPUS_FRAME_SAMPLES as usize;
        for ms in [20usize, 40, 60] {
            let mut dec = OpusDecoder::new().expect("create decoder");
            encode_ms(&mut dec, ms);
            assert_eq!(
                dec.conceal(),
                Some(want),
                "{ms} ms 包之后 PLC 必须仍然只产出一帧 10 ms"
            );
        }
    }

    // ── 边界包（DTX 精简包 / 多帧包 / 空包） ──

    /// DTX/静音精简包（SILK 10 ms code 0，TOC-only）：1 字节 `[0x00]`（config 0
    /// SILK NB）、`[0x40]`（config 8 SILK WB），以及带 1 字节全零载荷的
    /// `[0x40, 0x00]`。它们是合法 10 ms 包：`decode` 必须产出 480 采样并推进
    /// 10 ms；`decode_fec` 对无 LBRR 的包退化为 PLC，同样返回一帧 10 ms。
    #[test]
    fn compact_dtx_silence_packets_decode_as_one_10ms_frame() {
        let mut dec = OpusDecoder::new().expect("decoder");
        // 先解一个正常 10 ms 包，确认后续时长变化确实由精简包推进
        let valid = encode_samples(FRAME);
        assert_eq!(dec.decode(&valid), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));

        for (pkt, label) in [
            (&[0x00u8][..], "[0x00]"),
            (&[0x40u8][..], "[0x40]"),
            (&[0x40u8, 0x00][..], "[0x40, 0x00]"),
        ] {
            assert!(
                OpusDecoder::is_one_10ms_frame(pkt),
                "{label} 应通过 10 ms 帧长校验"
            );
            assert_eq!(
                dec.decode(pkt),
                Some(FRAME),
                "{label} 是合法 SILK 10 ms 精简包，应解码为 480 采样"
            );
            assert_eq!(
                dec.last_packet_duration(),
                Some(FRAME as u32),
                "{label} 解码后应推进 10 ms"
            );
            assert_eq!(
                dec.decode_fec(pkt),
                Some(FRAME),
                "{label} 无 LBRR，decode_fec 退化为 PLC 仍应返回一帧 10 ms"
            );
            assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        }
    }

    /// 用 audiopus 的 `Repacketizer` 把两帧合法 10 ms 包合并成一个多帧包
    /// （两帧等长为 code 1，总时长 20 ms = 960 采样）。
    fn repacketize_two_10ms_frames(a: &[u8], b: &[u8]) -> Vec<u8> {
        use audiopus::packet::MutPacket;
        use audiopus::repacketizer::Repacketizer;

        let rp = Repacketizer::new();
        rp.repacketizer_cat(Packet::try_from(a).expect("packet a"))
            .expect("cat a");
        rp.repacketizer_cat(Packet::try_from(b).expect("packet b"))
            .expect("cat b");
        assert_eq!(rp.nb_frames(), 2);

        let mut out = vec![0u8; 1500];
        let out_len = out.len() as i32;
        let out_pkt = MutPacket::try_from(out.as_mut_slice()).expect("mut packet");
        rp.repacketizer_out_range(0, 2, out_pkt, out_len)
            .expect("repacketizer out range");
        // vendor 绑定不返回写入长度：两帧等长时 libopus 输出 code 1
        // （TOC + frame0 + frame1，无长度字节），长度 = 1 + 2 * 帧长。
        let expect_len = if a.len() == b.len() {
            1 + 2 * a.len()
        } else {
            2 + a.len() + b.len() + usize::from(a.len() >= 252)
        };
        out.truncate(expect_len);
        assert_eq!(out[0] & 0x3, 1, "两帧等长应输出 code 1");
        out
    }

    /// 多帧 10 ms 包（两帧 10 ms = 20 ms，`nb_samples == 960`）：每帧 480 但
    /// 总样本不是 480，`decode` / `decode_fec` 必须在触碰 libopus 前拒绝，
    /// 不得推进/污染 `last_packet_duration`。
    #[test]
    fn multiframe_10ms_packet_is_rejected_without_touching_decoder() {
        let frame_a = encode_samples(FRAME);
        let frame_b = encode_samples(FRAME);
        let multi = repacketize_two_10ms_frames(&frame_a, &frame_b);

        // 确认真实命中“每帧 10 ms 但总长 20 ms”的路径，而非非法包
        let probe = Packet::try_from(&multi).expect("multi packet");
        assert_eq!(
            packet::samples_per_frame(probe, SampleRate::Hz48000),
            Ok(FRAME)
        );
        let probe = Packet::try_from(&multi).expect("multi packet");
        assert_eq!(packet::nb_frames(probe), Ok(2));
        let probe = Packet::try_from(&multi).expect("multi packet");
        assert_eq!(
            packet::nb_samples(probe, SampleRate::Hz48000),
            Ok(2 * FRAME)
        );
        assert!(
            !OpusDecoder::is_one_10ms_frame(&multi),
            "多帧包总长 20 ms，不得通过 10 ms 门禁"
        );

        let mut dec = OpusDecoder::new().expect("decoder");
        assert_eq!(dec.decode(&frame_a), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));

        assert_eq!(
            dec.decode(&multi),
            None,
            "多帧 10 ms 包总长 20 ms 必须被前置拒绝"
        );
        assert_eq!(
            dec.last_packet_duration(),
            Some(FRAME as u32),
            "拒绝多帧包不得推进/污染 libopus 时长"
        );
        assert_eq!(dec.decode_fec(&multi), None, "decode_fec 同样拒绝多帧包");
        assert_eq!(
            dec.last_packet_duration(),
            Some(FRAME as u32),
            "decode_fec 拒绝多帧包不得推进/污染 libopus 时长"
        );
        // 拒绝后解码器仍按 10 ms 时间线工作
        assert_eq!(dec.conceal(), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert_eq!(dec.decode(&frame_a), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
    }

    /// 空包：`decode` / `decode_fec` 返回 `None`，且不触碰 libopus 状态
    /// （`last_packet_duration` 与内部帧长/模式保持不变，后续 PLC 与真实包
    /// 仍按 10 ms 推进）。Rust 侧 `last_decoded_celt_only` 按既有“任何失败
    /// 路径都置为未知”的契约清为 `None`（保守 FEC 统计口径，非 libopus
    /// 状态，属现行 FEC/LBRR 判定语义）。
    #[test]
    fn empty_packet_is_rejected_without_touching_decoder() {
        let [f1, f2, f3] = encode_three_frames(true);
        let lbrr_pkt = [&f1, &f2, &f3]
            .into_iter()
            .find(|p| packet_can_supply_lbrr(p))
            .expect("in-band FEC 编码应至少有一包带 LBRR");

        let mut dec = OpusDecoder::new().expect("decoder");
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));

        assert_eq!(dec.decode(&[]), None);
        assert_eq!(
            dec.last_packet_duration(),
            Some(FRAME as u32),
            "空包不得推进/污染 libopus 时长"
        );
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "失败路径按既有契约把模式记录清为未知"
        );
        assert_eq!(dec.decode_fec(&[]), None);
        assert_eq!(
            dec.last_packet_duration(),
            Some(FRAME as u32),
            "decode_fec 空包不得推进/污染 libopus 时长"
        );

        // libopus 时间线未被空包推进/污染：PLC 与真实包仍按 10 ms
        assert_eq!(dec.conceal(), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));
    }

    /// `reset()` 使用 `OPUS_RESET_STATE`：清空 libopus 解码状态（含上一包时长
    /// 与模式）及 Rust 侧模式记录，保留 complexity；重置后 PLC 仍是一帧 10 ms，
    /// 随后解码合法 10 ms 包仍正常并恢复 FEC 资格。
    #[test]
    fn reset_clears_state_and_fec_eligibility_and_can_decode_again() {
        let [f1, f2, f3] = encode_three_frames(true);
        let lbrr_pkt = [&f1, &f2, &f3]
            .into_iter()
            .find(|p| packet_can_supply_lbrr(p))
            .expect("in-band FEC 编码应至少有一包带 LBRR");

        let mut dec = OpusDecoder::new().expect("decoder");
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));
        // PLC 后先恢复模式记录，确保 reset 测试不是靠 PLC 顺带清掉的
        assert_eq!(dec.conceal(), Some(FRAME));
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));

        dec.reset();
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "reset 后上一包模式记录必须清为未知，不得计 FEC"
        );
        assert_eq!(
            dec.last_packet_duration(),
            Some(0),
            "OPUS_RESET_STATE 应清空 libopus 的上一包时长"
        );
        // 重置后 PLC 仍恒为一帧 10 ms
        assert_eq!(dec.conceal(), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        // 随后真实 10 ms 包仍可正常解码并恢复模式记录
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(FRAME as u32));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));
    }

    // ── 带内 FEC（LBRR）重建 ──

    const FRAME: usize = OPUS_FRAME_SAMPLES as usize;

    /// 相位连续的 440 Hz 正弦，幅度 0.5（写进 Opus 时比噪声更容易看清
    /// "重建出来的是不是原来那一帧"）
    fn tone_frame(first: usize) -> Vec<f32> {
        (0..FRAME)
            .map(|i| {
                let t = (first + i) as f32 / 48_000.0;
                (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5
            })
            .collect()
    }

    /// 低码率 SILK + `packet_loss_perc > 0` + in-band FEC 才会真的塞 LBRR；
    /// 32 kbps 单声道 10 ms 是这条路径最容易命中的配置。
    fn encode_three_frames(inband_fec: bool) -> [Vec<u8>; 3] {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
            .expect("create encoder");
        enc.set_bitrate(Bitrate::BitsPerSecond(32_000))
            .expect("bitrate");
        enc.set_packet_loss_perc(20).expect("loss perc");
        enc.set_inband_fec(inband_fec).expect("inband fec");
        std::array::from_fn(|i| {
            let mut buf = vec![0u8; 1275];
            let n = enc
                .encode_float(&tone_frame(i * FRAME), &mut buf)
                .expect("encode");
            buf.truncate(n);
            buf
        })
    }

    fn mean_abs_err(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
    }

    /// LowDelay 应用强制 CELT-only；10 ms 输入产生 config ≥ 16 的包。
    fn encode_celt_only_frame() -> Vec<u8> {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::LowDelay)
            .expect("create encoder");
        enc.set_complexity(10).expect("complexity");
        let pcm = vec![0.1f32; FRAME];
        let mut buf = vec![0u8; 1500];
        let n = enc.encode_float(&pcm, &mut buf).expect("encode");
        buf.truncate(n);
        assert!(
            buf[0] >> 3 >= 16,
            "LowDelay 应输出 CELT-only TOC（config={}）",
            buf[0] >> 3
        );
        buf
    }

    /// 回归：上一包为 CELT-only 时 libopus 的 `decode_fec` 会直接退化为 PLC
    /// （仍返回 480）；当前 SILK/Hybrid 包即使声明 LBRR 也不得计入 FEC。
    /// 正常解过 SILK/Hybrid 后，带 LBRR 的包才恢复计入。
    #[test]
    fn fec_is_not_eligible_after_celt_only_until_silk_resumes() {
        let celt = encode_celt_only_frame();
        let [f1, f2, f3] = encode_three_frames(true);
        let lbrr_pkt = [&f1, &f2, &f3]
            .into_iter()
            .find(|p| packet_can_supply_lbrr(p))
            .expect("in-band FEC 编码应至少有一包带 LBRR");
        assert!(packet_can_supply_lbrr(lbrr_pkt));

        let mut dec = OpusDecoder::new().expect("decoder");
        // 尚无上一成功解码包：不计 FEC
        assert!(!dec.fec_lbrr_eligible(lbrr_pkt));
        // 解一个 CELT-only 10 ms 包：上一包为 CELT-only，下一 SILK/Hybrid 包
        // 即便带 LBRR 也只会退化成 PLC，不得计 FEC
        assert_eq!(dec.decode(&celt), Some(FRAME));
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "CELT-only 切换后的首包不得计 FEC"
        );
        // 正常解一帧 SILK/Hybrid 后：上一包非 CELT-only，带 LBRR 的包恢复计入
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(
            dec.fec_lbrr_eligible(lbrr_pkt),
            "SILK/Hybrid 连续包携带 LBRR 时应计 FEC"
        );
        // 当前包自身无 LBRR 仍不计
        let [n1, _n2, _n3] = encode_three_frames(false);
        assert!(!dec.fec_lbrr_eligible(&n1), "无 LBRR 不得计 FEC");
        // reset 后再回到“尚无上一包”状态
        dec.reset();
        assert!(!dec.fec_lbrr_eligible(lbrr_pkt));
    }

    /// 核心断言：丢帧后用下一个包的 LBRR 重建，比 PLC 外推更接近真实那一帧。
    #[test]
    fn fec_rebuilds_the_lost_frame_closer_than_plc() {
        let [f1, f2, f3] = encode_three_frames(true);

        let mut reference = OpusDecoder::new().expect("decoder");
        assert!(reference.decode(&f1).is_some());
        let n = reference.decode(&f2).expect("参考帧应能解码");
        let truth = reference.pcm_mut(n).to_vec();

        let mut fec = OpusDecoder::new().expect("decoder");
        assert!(fec.decode(&f1).is_some());
        let n = fec.decode_fec(&f3).expect("带内 FEC 应能重建上一帧");
        assert_eq!(n, FRAME, "FEC 重建也必须是固定 10 ms");
        let fec_pcm = fec.pcm_mut(n).to_vec();

        let mut plc = OpusDecoder::new().expect("decoder");
        assert!(plc.decode(&f1).is_some());
        let n = plc.conceal().expect("PLC 应产出一帧");
        let plc_pcm = plc.pcm_mut(n).to_vec();

        let fec_err = mean_abs_err(&fec_pcm, &truth);
        let plc_err = mean_abs_err(&plc_pcm, &truth);
        assert!(
            fec_err < plc_err,
            "FEC 应比 PLC 更接近原始帧：fec={fec_err:.4} plc={plc_err:.4}"
        );
    }

    /// FEC 只是"重建",不能吃掉那个包：之后它还要被正常解码一次，否则
    /// 解码器状态与发送端错位（后续每一帧都会失真）。
    #[test]
    fn decode_fec_keeps_the_decoder_in_step_with_the_next_packet() {
        let [f1, f2, f3] = encode_three_frames(true);
        let mut dec = OpusDecoder::new().expect("decoder");
        assert!(dec.decode(&f1).is_some());
        assert_eq!(dec.decode_fec(&f3), Some(FRAME));
        assert_eq!(dec.decode(&f3), Some(FRAME), "同一个包之后必须还能正常解码");
        // 再往后解一帧也正常（真包 / 无 LBRR 都不会让状态坏掉）
        assert_eq!(dec.decode_fec(&f2), Some(FRAME));
    }

    /// 发送端没开 in-band FEC 时包里没有 LBRR，libopus 自动退化成 PLC：
    /// 这条路径不会比 `conceal()` 更差，所以调用方不需要先知道对端有没有开。
    #[test]
    fn decode_fec_without_lbrr_falls_back_to_plc() {
        let [f1, f2, _f3] = encode_three_frames(false);
        let mut dec = OpusDecoder::new().expect("decoder");
        assert!(dec.decode(&f1).is_some());
        assert_eq!(dec.decode_fec(&f2), Some(FRAME));
        // 空包是"连兜底都没有"的情形：调用方据此走静音
        assert_eq!(dec.decode_fec(&[]), None);
    }

    /// 回归：通过 10 ms 帧长探测后 libopus 仍可能返回错误（错误路径可能已按
    /// TOC 改写 `st->mode`）。Rust 侧若在失败时保留旧的 CELT-only 判定，后续
    /// FEC 统计会与 libopus 实际状态不一致；失败后必须置为未知（保守不计 FEC），
    /// 成功解码后恢复。
    #[test]
    fn failed_decode_clears_fec_eligibility_until_next_success() {
        let [f1, f2, f3] = encode_three_frames(true);
        let lbrr_pkt = [&f1, &f2, &f3]
            .into_iter()
            .find(|p| packet_can_supply_lbrr(p))
            .expect("in-band FEC 编码应至少有一包带 LBRR");

        // code 3 包（config 8 → SILK WB 10 ms）帧数/时长探测均为 10 ms，但
        // 帧头声明的 padding 长度超出载荷，libopus 返回错误。原实现失败时
        // 保留旧的 CELT-only 判定，后续 FEC 统计会与解码器实际状态不一致。
        let bad = [0x43, 0x41, 0x62];

        let mut dec = OpusDecoder::new().expect("decoder");
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(
            dec.fec_lbrr_eligible(lbrr_pkt),
            "正常 SILK/Hybrid 解码后应可计 FEC"
        );
        assert_eq!(
            dec.decode(&bad),
            None,
            "通过 10 ms 帧长探测的损坏包应解码失败"
        );
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "解码失败后模式未知，保守不得计 FEC"
        );
        // 下一次成功解码恢复模式记录与 FEC 资格
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt), "恢复成功后应重新计 FEC");
    }

    /// PLC 与 decode_fec 会推进/改写解码器状态：模式记录置为未知，不计 FEC；
    /// 随后成功 decode 一帧才恢复。
    #[test]
    fn plc_and_decode_fec_failure_clear_fec_eligibility_until_success() {
        let [f1, f2, f3] = encode_three_frames(true);
        let lbrr_pkt = [&f1, &f2, &f3]
            .into_iter()
            .find(|p| packet_can_supply_lbrr(p))
            .expect("in-band FEC 编码应至少有一包带 LBRR");

        let mut dec = OpusDecoder::new().expect("decoder");
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));

        assert_eq!(dec.conceal(), Some(FRAME));
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "PLC 改变状态后模式未知，不得计 FEC"
        );

        // 通过 10 ms 帧长探测但 libopus 解码失败的损坏包
        let bad = [0x43, 0x41, 0x62];
        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt));
        assert_eq!(dec.decode_fec(&bad), None, "损坏包 decode_fec 失败");
        assert!(
            !dec.fec_lbrr_eligible(lbrr_pkt),
            "decode_fec 失败后模式未知，不得计 FEC"
        );

        assert_eq!(dec.decode(&f1), Some(FRAME));
        assert!(dec.fec_lbrr_eligible(lbrr_pkt), "恢复成功后应重新计 FEC");
    }

    #[test]
    fn conceal_on_fresh_decoder_is_one_frame() {
        let mut dec = OpusDecoder::new().expect("create decoder");
        assert_eq!(dec.conceal(), Some(OPUS_FRAME_SAMPLES as usize));
    }

    /// 回归：libopus 在 `data == NULL` 时按内部 `frame_size` 循环 PLC 直到填满
    /// 调用方给的缓冲。曾把整个 5760 采样交出去，导致一次 `conceal()` 实际推进
    /// 120 ms（12 帧）解码器状态，尾部 hold 每消费一帧就让状态超前进度 12 倍。
    #[test]
    fn conceal_advances_libopus_by_exactly_one_10ms_frame() {
        let want = OPUS_FRAME_SAMPLES;
        let mut dec = OpusDecoder::new().expect("create decoder");
        for _ in 0..12 {
            assert_eq!(dec.conceal(), Some(want as usize));
            assert_eq!(
                dec.last_packet_duration(),
                Some(want),
                "一次 conceal() 只能推进 10 ms 解码器状态"
            );
        }
        // 被拒绝的 20 ms 长帧不得把内部 frame_size 留在 960 后让 PLC 一次推进 20 ms
        encode_ms(&mut dec, 20);
        assert_eq!(dec.conceal(), Some(want as usize));
        assert_eq!(dec.last_packet_duration(), Some(want));
    }

    /// 正常 10 ms 包解码后 libopus 记录的时长必须仍是 10 ms，且 pcm_mut 可取到 480 样本。
    #[test]
    fn decode_10ms_packet_reports_one_frame() {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio)
            .expect("create encoder");
        enc.set_complexity(10).expect("complexity");
        let pcm = vec![0.1f32; OPUS_FRAME_SAMPLES as usize];
        let mut buf = vec![0u8; 1500];
        let len = enc.encode_float(&pcm, &mut buf).expect("encode");
        let mut dec = OpusDecoder::new().expect("create decoder");
        assert_eq!(
            dec.pcm_buf.len(),
            FRAME,
            "scratch buffer is one 10 ms frame"
        );
        assert_eq!(dec.decode(&buf[..len]), Some(FRAME));
        assert_eq!(dec.last_packet_duration(), Some(OPUS_FRAME_SAMPLES));
        assert_eq!(dec.pcm_mut(FRAME).len(), FRAME);
    }

    // ── 带内 FEC（LBRR）判定 ──

    #[test]
    fn lbrr_detection_separates_real_fec_from_fallback_plc() {
        let [f1, f2, f3] = encode_three_frames(true);
        // 开 in-band FEC + packet_loss_perc 后，后续包确实携带 LBRR
        assert!(
            [&f1, &f2, &f3].iter().any(|p| packet_can_supply_lbrr(p)),
            "开启 in-band FEC 的 SILK 10 ms 包应被识别为可提供 LBRR"
        );
        // 关闭 FEC 的同一配置：decode_fec 仍返回 480（退化成 PLC），但包内没有 LBRR
        let [n1, n2, n3] = encode_three_frames(false);
        for (i, p) in [&n1, &n2, &n3].iter().enumerate() {
            assert!(
                !packet_can_supply_lbrr(p),
                "未开 FEC 的第 {} 包不得计为 FEC",
                i + 1
            );
        }
        // CELT-only（TOC config ≥ 16）与空包/非 10 ms 包一律不计
        assert!(!packet_can_supply_lbrr(&[]));
        assert!(!packet_can_supply_lbrr(&[0x80, 0x00])); // CELT-only config 16 10ms
        assert!(!packet_can_supply_lbrr(&[0x48, 0x00])); // SILK WB 20ms? config 9
        assert!(!packet_can_supply_lbrr(&[0x68, 0x00])); // Hybrid SWB 20ms config 13
        assert!(!toc_config_is_10ms_silk_or_hybrid(16));
        assert!(toc_config_is_10ms_silk_or_hybrid(0));
        assert!(toc_config_is_10ms_silk_or_hybrid(4));
        assert!(toc_config_is_10ms_silk_or_hybrid(8));
        assert!(toc_config_is_10ms_silk_or_hybrid(12));
        assert!(toc_config_is_10ms_silk_or_hybrid(14));
        assert!(!toc_config_is_10ms_silk_or_hybrid(13));
        assert!(!toc_config_is_10ms_silk_or_hybrid(15));
    }
}
