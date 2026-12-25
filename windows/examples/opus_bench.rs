//! Opus 解码/PLC/FEC 单帧成本基准（hyperfine 用）。
//!
//! 自包含：直接用 audiopus，不复用应用里的 OpusDecoder 封装，
//! 但保持与生产一致的口径——48 kHz / Mono / 固定 10 ms / 480 采样。
//! 编码只作为生成真实码流的手段，**在计时区之外**完成。
//!
//! 用法：`opus_bench --scenario <enc|dec|plc|fec> [--frames N] [--bitrate BPS]`
//! 输出（stdout）一行总耗时与每帧均值；hyperfine 比较各 scenario 的 wall time。
//! `--packets <path>` 缓存编码结果；缓存头部记录 (scenario, frames, bitrate,
//! complexity)，参数不匹配时自动重建，统计分母使用实际处理的帧数。
use std::io::{self, ErrorKind};
use std::time::Instant;

use audiopus::coder::{Decoder, Encoder};
use audiopus::packet::Packet;
use audiopus::{Application, Bitrate, Channels, MutSignals, SampleRate};

const FRAME: usize = 480; // 10 ms @ 48 kHz
const CACHE_MAGIC: &[u8; 4] = b"UDB2";
/// 防止损坏的 count 字段导致超大预分配
const MAX_CACHED_PACKETS: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PacketMeta {
    scenario: String,
    /// 编码/缓存的包数量（PLC 为 1，FEC 为请求帧数 + 1）
    frames: usize,
    bitrate: i32,
    complexity: u8,
}

#[derive(Debug, Clone)]
struct Args {
    scenario: String,
    frames: usize,
    bitrate: i32,
    complexity: u8,
    packets_path: Option<String>,
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn read_u32(raw: &[u8], at: &mut usize) -> io::Result<u32> {
    let end = at
        .checked_add(4)
        .ok_or_else(|| invalid_data("缓存偏移溢出"))?;
    let bytes = raw
        .get(*at..end)
        .ok_or_else(|| invalid_data("缓存文件被截断"))?;
    *at = end;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_len_prefixed(raw: &[u8], at: &mut usize) -> io::Result<Vec<u8>> {
    let len = read_u32(raw, at)? as usize;
    let end = at
        .checked_add(len)
        .ok_or_else(|| invalid_data("包长度溢出"))?;
    let payload = raw
        .get(*at..end)
        .ok_or_else(|| invalid_data("包数据被截断"))?;
    *at = end;
    Ok(payload.to_vec())
}

/// 读取缓存。格式/参数不匹配返回 `Ok(None)` 表示按未命中重建；
/// 文件损坏/截断返回 `InvalidData`，绝不越界 panic。
fn load_packets(path: &str, want: &PacketMeta) -> io::Result<Option<Vec<Vec<u8>>>> {
    let raw = std::fs::read(path)?;
    if raw.is_empty() {
        return Err(invalid_data("缓存文件为空"));
    }
    if raw.get(..4) != Some(CACHE_MAGIC.as_slice()) {
        // 旧格式或未知文件：当作未命中，调用方会重建覆盖
        return Ok(None);
    }
    let mut at = 4;
    let scenario_len = read_u32(&raw, &mut at)? as usize;
    let scenario_end = at
        .checked_add(scenario_len)
        .ok_or_else(|| invalid_data("场景名长度溢出"))?;
    let scenario_bytes = raw
        .get(at..scenario_end)
        .ok_or_else(|| invalid_data("场景名被截断"))?;
    let scenario = std::str::from_utf8(scenario_bytes)
        .map_err(|_| invalid_data("场景名不是有效 UTF-8"))?
        .to_string();
    at = scenario_end;
    let frames = read_u32(&raw, &mut at)? as usize;
    let bitrate = read_u32(&raw, &mut at)? as i32;
    let complexity = *raw.get(at).ok_or_else(|| invalid_data("缺少复杂度字段"))?;
    at += 1;
    let count = read_u32(&raw, &mut at)? as usize;
    let meta = PacketMeta {
        scenario,
        frames,
        bitrate,
        complexity,
    };
    if &meta != want {
        return Ok(None);
    }
    if count != frames {
        return Err(invalid_data("包数量与 frames 头不一致"));
    }
    if count > MAX_CACHED_PACKETS {
        return Err(invalid_data(format!(
            "缓存包数量过大: {count} > {MAX_CACHED_PACKETS}"
        )));
    }
    let mut pkts = Vec::with_capacity(count);
    for index in 0..count {
        pkts.push(
            read_len_prefixed(&raw, &mut at)
                .map_err(|e| invalid_data(format!("第 {index} 个包损坏: {e}")))?,
        );
    }
    if at != raw.len() {
        return Err(invalid_data("缓存尾部存在多余数据"));
    }
    Ok(Some(pkts))
}

/// 写入缓存：先写临时文件再原子替换，避免中断留下半个缓存文件。
fn save_packets(path: &str, meta: &PacketMeta, pkts: &[Vec<u8>]) -> io::Result<()> {
    let mut out = Vec::new();
    out.extend_from_slice(CACHE_MAGIC);
    let scenario = meta.scenario.as_bytes();
    let scenario_len = u32::try_from(scenario.len()).map_err(|_| invalid_data("场景名过长"))?;
    out.extend_from_slice(&scenario_len.to_le_bytes());
    out.extend_from_slice(scenario);
    let frames = u32::try_from(meta.frames).map_err(|_| invalid_data("帧数超出 u32"))?;
    out.extend_from_slice(&frames.to_le_bytes());
    out.extend_from_slice(&meta.bitrate.to_le_bytes());
    out.push(meta.complexity);
    let count = u32::try_from(pkts.len()).map_err(|_| invalid_data("包数量超出 u32"))?;
    out.extend_from_slice(&count.to_le_bytes());
    for p in pkts {
        let len = u32::try_from(p.len()).map_err(|_| invalid_data("包长度超出 u32"))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(p);
    }
    let tmp = format!("{path}.{}.tmp", std::process::id());
    if let Err(e) = std::fs::write(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn arg_value<'a>(argv: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    argv.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} 缺少参数值"))
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args {
        scenario: String::from("dec"),
        frames: 2000,
        bitrate: 32_000,
        complexity: 5, // ≥5 且库带 OPUS_DEEP_PLC 时启用 Deep PLC
        packets_path: None,
    };
    let mut i = 1;
    while let Some(flag) = argv.get(i) {
        match flag.as_str() {
            "--scenario" => {
                args.scenario = arg_value(argv, &mut i, "--scenario")?.to_string();
            }
            "--frames" => {
                let value = arg_value(argv, &mut i, "--frames")?;
                args.frames = value
                    .parse()
                    .map_err(|_| format!("--frames 需要正整数，得到 {value:?}"))?;
            }
            "--bitrate" => {
                let value = arg_value(argv, &mut i, "--bitrate")?;
                args.bitrate = value
                    .parse()
                    .map_err(|_| format!("--bitrate 需要正整数 (bps)，得到 {value:?}"))?;
            }
            "--complexity" => {
                let value = arg_value(argv, &mut i, "--complexity")?;
                args.complexity = value
                    .parse()
                    .map_err(|_| format!("--complexity 需要 0-10 的整数，得到 {value:?}"))?;
            }
            "--packets" => {
                args.packets_path = Some(arg_value(argv, &mut i, "--packets")?.to_string());
            }
            other => return Err(format!("未知参数 {other}")),
        }
        i += 1;
    }
    if !matches!(args.scenario.as_str(), "enc" | "dec" | "plc" | "fec") {
        return Err(format!(
            "未知场景 {}（可选 enc/dec/plc/fec）",
            args.scenario
        ));
    }
    if args.frames == 0 {
        return Err("--frames 必须 >= 1".to_string());
    }
    if args.bitrate <= 0 {
        return Err("--bitrate 必须 > 0".to_string());
    }
    if args.complexity > 10 {
        return Err("--complexity 必须在 0..=10".to_string());
    }
    Ok(args)
}

fn decode_one(
    dec: &mut Decoder,
    packet: Option<&[u8]>,
    pcm_out: &mut [f32],
    fec: bool,
) -> Result<usize, String> {
    let packet = match packet {
        Some(bytes) => Some(Packet::try_from(bytes).map_err(|e| format!("数据包无效: {e:?}"))?),
        None => None,
    };
    let signals = MutSignals::try_from(pcm_out).map_err(|e| format!("输出缓冲转换失败: {e:?}"))?;
    dec.decode_float(packet, signals, fec)
        .map_err(|e| format!("解码失败: {e:?}"))
}

fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().collect();
    let args = parse_args(&argv)?;

    let make_decoder = || {
        let d = Decoder::new(SampleRate::Hz48000, Channels::Mono)
            .map_err(|e| format!("创建解码器失败: {e:?}"))?;
        let _ = d.set_complexity(args.complexity); // ≥5 且 OPUS_DEEP_PLC → Deep PLC
        Ok::<Decoder, String>(d)
    };
    // 一口气的编码器状态按帧连续编码才有可比的码流：编码批在计时区之外。
    // 传 --packets 时首次生成后存盘，后续运行直接加载（编码 359 µs/帧，
    // 不缓存会把 hyperfine 的 wall time 淹没在准备成本里）。
    let encode_batch = |count: usize, scenario: &str| -> Result<Vec<Vec<u8>>, String> {
        let meta = PacketMeta {
            scenario: scenario.to_string(),
            frames: count,
            bitrate: args.bitrate,
            complexity: args.complexity,
        };
        if let Some(path) = &args.packets_path {
            match load_packets(path, &meta) {
                Ok(Some(pkts)) => return Ok(pkts),
                Ok(None) => {} // 参数不同/旧格式：重建并覆盖
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => eprintln!("opus_bench: 忽略不可用缓存 {path}: {e}"),
            }
        }
        let mut e = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
            .map_err(|e| format!("创建编码器失败: {e:?}"))?;
        e.set_bitrate(Bitrate::BitsPerSecond(args.bitrate))
            .map_err(|e| format!("设置码率失败: {e:?}"))?;
        e.set_packet_loss_perc(20)
            .map_err(|e| format!("设置丢包率失败: {e:?}"))?;
        e.set_inband_fec(true)
            .map_err(|e| format!("开启带内 FEC 失败: {e:?}"))?;
        let mut buf = vec![0u8; 1275];
        let mut pkts = Vec::with_capacity(count);
        for f in 0..count {
            let pcm: Vec<f32> = (0..FRAME)
                .map(|k| {
                    let t = (f * FRAME + k) as f32 / 48_000.0;
                    (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5
                })
                .collect();
            let n = e
                .encode_float(&pcm, &mut buf)
                .map_err(|e| format!("编码第 {f} 帧失败: {e:?}"))?;
            let payload = buf
                .get(..n)
                .ok_or_else(|| format!("第 {f} 帧编码长度 {n} 越界"))?;
            pkts.push(payload.to_vec());
        }
        if let Some(path) = &args.packets_path
            && let Err(e) = save_packets(path, &meta, &pkts)
        {
            eprintln!("opus_bench: 缓存保存失败 {path}: {e}");
        }
        Ok(pkts)
    };

    let (dt, sink, processed) = match args.scenario.as_str() {
        "enc" => {
            let t0 = Instant::now();
            let mut e = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
                .map_err(|e| format!("创建编码器失败: {e:?}"))?;
            e.set_bitrate(Bitrate::BitsPerSecond(args.bitrate))
                .map_err(|e| format!("设置码率失败: {e:?}"))?;
            e.set_packet_loss_perc(20)
                .map_err(|e| format!("设置丢包率失败: {e:?}"))?;
            e.set_inband_fec(true)
                .map_err(|e| format!("开启带内 FEC 失败: {e:?}"))?;
            let mut buf = vec![0u8; 1275];
            let mut sink = 0.0f32;
            for f in 0..args.frames {
                let pcm: Vec<f32> = (0..FRAME)
                    .map(|k| {
                        let t = (f * FRAME + k) as f32 / 48_000.0;
                        (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5
                    })
                    .collect();
                let n = e
                    .encode_float(&pcm, &mut buf)
                    .map_err(|e| format!("编码第 {f} 帧失败: {e:?}"))?;
                if let Some(&sample) = n.checked_sub(1).and_then(|i| buf.get(i)) {
                    sink += sample as f32;
                }
            }
            (t0.elapsed(), sink, args.frames)
        }
        "dec" => {
            let packets = encode_batch(args.frames, "dec")?;
            let mut dec = make_decoder()?;
            let mut pcm_out = vec![0.0f32; FRAME];
            let t0 = Instant::now();
            let mut sink = 0.0f32;
            for p in &packets {
                let n = decode_one(&mut dec, Some(p.as_slice()), &mut pcm_out, false)?;
                if let Some(&sample) = n.checked_sub(1).and_then(|i| pcm_out.get(i)) {
                    sink += sample;
                }
            }
            (t0.elapsed(), sink, packets.len())
        }
        "plc" => {
            // 1 帧真实解码打底（计时区外），之后连续 N 帧 conceal（模拟长洞 PLC）
            let packets = encode_batch(1, "plc")?;
            let first = packets
                .first()
                .ok_or_else(|| "PLC 基准缺少首个数据包".to_string())?;
            let mut dec = make_decoder()?;
            let mut pcm_out = vec![0.0f32; FRAME];
            let _ = decode_one(&mut dec, Some(first.as_slice()), &mut pcm_out, false)?;
            let t0 = Instant::now();
            let mut sink = 0.0f32;
            for _ in 0..args.frames {
                let n = decode_one(&mut dec, None, &mut pcm_out, false)?;
                if let Some(&sample) = n.checked_sub(1).and_then(|i| pcm_out.get(i)) {
                    sink += sample;
                }
            }
            (t0.elapsed(), sink, args.frames)
        }
        "fec" => {
            // 逐帧 decode_fec（包内 LBRR 重建上一帧），模拟常态丢包的重建成本
            let fec_count = args
                .frames
                .checked_add(1)
                .ok_or_else(|| "--frames 过大".to_string())?;
            let packets = encode_batch(fec_count, "fec")?;
            let first = packets
                .first()
                .ok_or_else(|| "FEC 基准缺少首个数据包".to_string())?;
            let mut dec = make_decoder()?;
            let mut pcm_out = vec![0.0f32; FRAME];
            let _ = decode_one(&mut dec, Some(first.as_slice()), &mut pcm_out, false)?;
            let t0 = Instant::now();
            let mut sink = 0.0f32;
            for p in &packets[1..] {
                let n = decode_one(&mut dec, Some(p.as_slice()), &mut pcm_out, true)?;
                if let Some(&sample) = n.checked_sub(1).and_then(|i| pcm_out.get(i)) {
                    sink += sample;
                }
            }
            (t0.elapsed(), sink, packets.len() - 1)
        }
        other => return Err(format!("未知场景 {other}")),
    };

    let us_per_frame = if processed > 0 {
        dt.as_micros() as f64 / processed as f64
    } else {
        0.0
    };
    println!(
        "scenario={} frames={} processed={} bitrate={} complexity={} total_us={} us_per_frame={:.2} (sink={})",
        args.scenario,
        args.frames,
        processed,
        args.bitrate,
        args.complexity,
        dt.as_micros(),
        us_per_frame,
        sink.is_finite()
    );
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("opus_bench: {e}");
        std::process::exit(2);
    }
}
