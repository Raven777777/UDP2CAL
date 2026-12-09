//! AOA 主机端自测 CLI —— 纯 Rust 路径的等价验证（Python 探针在 `tools/aoatest`）。
//!
//! ```text
//! aoa_selftest                                  # 握手 + 打印链路状态
//! aoa_selftest --echo 5                         # 握手后做 5 帧双向回显校验
//! aoa_selftest --kbps 512 --frame-ms 10 --seconds 10   # 吞吐/时序测试
//! aoa_selftest --no-handshake --echo 5           # 手机已在配件模式，只测数据
//! ```

// usb/driver.rs 的弹窗文案走 i18n；这个 bin 只是复用 usb 子树，
// 一并把 i18n/config 带进来（否则 `crate::i18n` 不存在）。
#[path = "../i18n.rs"]
#[allow(dead_code)]
mod i18n;
#[path = "../config.rs"]
#[allow(dead_code)]
mod config;

#[path = "../usb/mod.rs"]
mod usb;

use std::time::{Duration, Instant};
use usb::aoa::{self, LinkState};
use usb::frame::{self, FrameReader};

const MAGIC: &[u8; 5] = b"UDP2C";

struct Args {
    driver_check: bool,
    /// 帧化回显轮数：与安卓端 AoaLink 的「u16 长度前缀」协议一致
    framed_echo: u32,
    echo: u32,
    kbps: f64,
    frame_ms: f64,
    seconds: f64,
    handshake: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        driver_check: false,
        framed_echo: 0,
        echo: 0,
        kbps: 0.0,
        frame_ms: 10.0,
        seconds: 10.0,
        handshake: true,
    };
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        let need = |i: usize| -> Result<f64, String> {
            raw.get(i + 1)
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("{} 缺少数值参数", raw[i]))
        };
        match raw[i].as_str() {
            "--echo" => {
                args.echo = need(i)? as u32;
                i += 2;
            }
            "--kbps" => {
                args.kbps = need(i)?;
                i += 2;
            }
            "--frame-ms" => {
                args.frame_ms = need(i)?;
                i += 2;
            }
            "--seconds" => {
                args.seconds = need(i)?;
                i += 2;
            }
            "--no-handshake" => {
                args.handshake = false;
                i += 1;
            }
            "--driver-check" => {
                args.driver_check = true;
                i += 1;
            }
            "--framed-echo" => {
                args.framed_echo = need(i)? as u32;
                i += 2;
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    Ok(args)
}

fn frame_of(seq: u32, payload_len: usize) -> Vec<u8> {
    let mut body = Vec::with_capacity(payload_len.max(13));
    body.extend_from_slice(MAGIC);
    body.extend_from_slice(&seq.to_le_bytes());
    body.extend_from_slice(&(payload_len as u32).to_le_bytes());
    while body.len() < payload_len {
        body.push((body.len() & 0xFF) as u8);
    }
    let mut wire = Vec::with_capacity(body.len() + frame::HEADER);
    frame::encode_into(&body, &mut wire);
    wire
}

fn seq_of(body: &[u8]) -> Option<u32> {
    if body.len() < 13 || &body[..5] != MAGIC {
        return None;
    }
    Some(u32::from_le_bytes([body[5], body[6], body[7], body[8]]))
}

/// 反复发送、读回显，直到手机端接管（授权弹窗点允许 / App 起来）
fn wait_echo(link: &aoa::AoaLink, wait: Duration) -> Result<(), String> {
    let deadline = Instant::now() + wait;
    let mut seq = 0u32;
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        seq += 1;
        if link.write(&frame_of(seq, 32), Duration::from_millis(1500)).is_err() {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        if let Ok(n) = link.read(&mut buf, Duration::from_millis(1000)) {
            reader.push(&buf[..n]);
            if reader.next().is_some() {
                println!("[+] 手机端已接管，回显通路正常");
                return Ok(());
            }
        }
    }
    Err("手机端始终没有回显（App 未打开配件 FD？）".into())
}

fn run_echo(link: &aoa::AoaLink, rounds: u32) -> Result<(), String> {
    let mut buf = [0u8; 8192];
    let mut reader = FrameReader::new();
    // 排空积压，避免预热帧干扰
    while let Ok(n) = link.read(&mut buf, Duration::from_millis(100)) {
        if n == 0 {
            break;
        }
        reader.push(&buf[..n]);
    }
    let mut ok = 0;
    for seq in 1001..1001 + rounds {
        let wire = frame_of(seq, 32);
        link.write(&wire, Duration::from_millis(2000))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = false;
        while Instant::now() < deadline && !got {
            match link.read(&mut buf, Duration::from_millis(300)) {
                Ok(n) => reader.push(&buf[..n]),
                Err(_) => continue,
            }
            while let Some(f) = reader.next() {
                let body = f?;
                if seq_of(&body) == Some(seq) {
                    got = true;
                    ok += 1;
                    break;
                }
            }
        }
        println!("    seq={seq} {}", if got { "回显一致" } else { "未收到匹配回显" });
    }
    println!("[=] 回显匹配 {ok}/{rounds}");
    if ok == rounds {
        Ok(())
    } else {
        Err("回显校验未全通过".into())
    }
}

fn frame_body(seq: u32, payload_len: usize) -> Vec<u8> {
    let mut body = Vec::with_capacity(payload_len.max(13));
    body.extend_from_slice(MAGIC);
    body.extend_from_slice(&seq.to_le_bytes());
    body.extend_from_slice(&(payload_len as u32).to_le_bytes());
    while body.len() < payload_len {
        body.push((body.len() & 0xFF) as u8);
    }
    body
}

/// 与安卓端 `AoaLink` 对齐的帧化回显：发送 `u16 LE 长度 + 负载`，校验原样回显。
fn run_framed_echo(link: &aoa::AoaLink, rounds: u32) -> Result<(), String> {
    wait_echo(link, Duration::from_secs(40))?;
    let mut buf = [0u8; 8192];
    let mut reader = FrameReader::new();
    while let Ok(n) = link.read(&mut buf, Duration::from_millis(100)) {
        if n == 0 {
            break;
        }
        reader.push(&buf[..n]);
    }
    while reader.next().is_some() {}

    let mut ok = 0u32;
    for seq in 2001..2001 + rounds {
        let mut wire = Vec::new();
        frame::encode_into(&frame_body(seq, 32), &mut wire);
        link.write(&wire, Duration::from_millis(2000))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = false;
        while Instant::now() < deadline && !got {
            match link.read(&mut buf, Duration::from_millis(300)) {
                Ok(0) => break,
                Ok(n) => reader.push(&buf[..n]),
                Err(_) => continue,
            }
            while let Some(frame) = reader.next() {
                let body = frame?;
                if seq_of(&body) == Some(seq) {
                    got = true;
                    ok += 1;
                    break;
                }
            }
        }
        println!("    framed seq={seq} {}", if got { "回显一致" } else { "未收到匹配回显" });
    }
    println!("[=] 帧化回显匹配 {ok}/{rounds}");
    if ok == rounds { Ok(()) } else { Err("帧化回显未全通过".into()) }
}

fn run_throughput(link: &aoa::AoaLink, args: &Args) -> Result<(), String> {
    let payload_len = ((args.kbps * 1000.0 / 8.0) * args.frame_ms / 1000.0).round() as usize;
    let total = (args.seconds * 1000.0 / args.frame_ms).round() as u32;
    if !frame::length_ok(payload_len) {
        return Err(format!("负载长度 {payload_len}B 超出分帧范围"));
    }
    println!(
        "[*] {:.0} kbps / {:.0}ms 帧间隔 -> 负载 {}B/帧，共 {} 帧",
        args.kbps, args.frame_ms, payload_len, total
    );

    wait_echo(link, Duration::from_secs(40))?;

    // 预热帧排空
    let mut buf = [0u8; 65536];
    let mut reader = FrameReader::new();
    while let Ok(n) = link.read(&mut buf, Duration::from_millis(100)) {
        if n == 0 {
            break;
        }
        reader.push(&buf[..n]);
    }
    reader = FrameReader::new();

    let period = Duration::from_secs_f64(args.frame_ms / 1000.0);
    let start = Instant::now();
    let mut sent = 0u32;
    let mut sent_bytes = 0usize;
    let mut recv_bytes = 0usize;
    let mut matched = 0u32;
    let mut missing = 0u32;
    let mut order_viol = 0u32;
    let mut last_seq = 0u32;
    let mut rtts: Vec<f64> = Vec::with_capacity(total as usize);
    let mut send_at = std::collections::HashMap::new();

    for seq in 1..=total {
        let target = start + period * seq;
        let wire = frame_of(seq, payload_len);
        send_at.insert(seq, Instant::now());
        if let Ok(n) = link.write(&wire, Duration::from_millis(150)) {
            sent += 1;
            sent_bytes += n;
        }
        loop {
            let now = Instant::now();
            if now >= target {
                break;
            }
            let remain = (target - now).min(Duration::from_millis(5));
            if let Ok(n) = link.read(&mut buf, remain.max(Duration::from_millis(1))) {
                recv_bytes += n;
                reader.push(&buf[..n]);
                while let Some(f) = reader.next() {
                    let body = f?;
                    let Some(got) = seq_of(&body) else { continue };
                    if last_seq != 0 && got != last_seq + 1 {
                        if got > last_seq + 1 {
                            missing += got - last_seq - 1;
                        } else {
                            order_viol += 1;
                        }
                    }
                    last_seq = last_seq.max(got);
                    if let Some(t0) = send_at.remove(&got) {
                        rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    matched += 1;
                }
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    // 收尾：给在途帧一点时间
    let tail = Instant::now() + Duration::from_millis(200);
    while Instant::now() < tail {
        if let Ok(n) = link.read(&mut buf, Duration::from_millis(50)) {
            recv_bytes += n;
            reader.push(&buf[..n]);
            while let Some(f) = reader.next() {
                let body = f?;
                if let Some(got) = seq_of(&body) {
                    matched += 1;
                    if let Some(t0) = send_at.remove(&got) {
                        rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                }
            }
        } else {
            break;
        }
    }

    rtts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = if rtts.is_empty() {
        0.0
    } else {
        rtts.iter().sum::<f64>() / rtts.len() as f64
    };
    let p95 = if rtts.is_empty() {
        0.0
    } else {
        rtts[(rtts.len() as f64 * 0.95) as usize - 1]
    };
    println!("\n================ 结果 ================");
    println!("时长            : {elapsed:.3} s");
    println!("发送帧/字节     : {sent}/{total} 帧, {sent_bytes} B");
    println!("上行码率        : {:.1} kbps", sent_bytes as f64 * 8.0 / elapsed / 1000.0);
    println!("回显字节        : {recv_bytes} B, 下行 {:.1} kbps", recv_bytes as f64 * 8.0 / elapsed / 1000.0);
    println!("匹配帧          : {matched}/{total}");
    println!("丢帧 / 乱序     : {missing} / {order_viol}");
    if !rtts.is_empty() {
        println!(
            "RTT min/avg/p95/max : {:.2} / {avg:.2} / {p95:.2} / {:.2} ms",
            rtts[0],
            rtts[rtts.len() - 1]
        );
    }
    let pass = matched == total && missing == 0 && order_viol == 0;
    println!("结论            : {}", if pass { "通过" } else { "未通过" });
    if pass { Ok(()) } else { Err("吞吐测试未通过".into()) }
}

/// 只读检查 libwdi 是否可用：验证 DLL 加载与结构体布局（不安装任何驱动）。
fn driver_check() -> Result<(), String> {
    let lib = usb::driver::Libwdi::load()?;
    println!("[+] libwdi.dll 已加载");
    let rows = lib.snapshot()?;
    println!("[*] 列表共 {} 个设备，其中安卓/AOA 相关：", rows.len());
    let mut hits = 0;
    for r in &rows {
        if !usb::aoa::is_android_vid(r.vid) {
            continue;
        }
        hits += 1;
        println!(
            "    {:04x}:{:04x} MI={:02} composite={} driver={:?} desc={:?}",
            r.vid, r.pid, r.mi, r.is_composite, r.driver, r.desc
        );
        println!("        hwid={}", r.hardware_id);
    }
    if hits == 0 {
        println!("    （无：手机没插？或 VID 不在已知安卓厂商列表里）");
    }
    Ok(())
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("参数错误: {e}");
            std::process::exit(2);
        }
    };

    if args.driver_check {
        match driver_check() {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("[-] 驱动检查失败: {e}");
                std::process::exit(8);
            }
        }
    }

    if args.handshake {
        match aoa::bring_up() {
            LinkState::Linked { pid, ep_in, ep_out } => {
                println!("[+] 配件链路就绪 18d1:{pid:04x} IN=0x{ep_in:02x} OUT=0x{ep_out:02x}");
            }
            LinkState::NoDevice => {
                eprintln!("[-] 未发现安卓设备（检查数据线 / 手机是否解锁）");
                std::process::exit(3);
            }
            LinkState::NoDriver => {
                eprintln!("[-] 设备存在但打不开：缺少 WinUSB 绑定（下一步由 libwdi 安装）");
                std::process::exit(4);
            }
            LinkState::Disabled => std::process::exit(5),
            LinkState::Probing => unreachable!(),
            LinkState::Failed(e) => {
                eprintln!("[-] {e}");
                std::process::exit(6);
            }
        }
    }

    let link = match aoa::open_linked() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[-] {e}");
            std::process::exit(7);
        }
    };
    println!("[*] {}", link.describe());

    let result = if args.framed_echo > 0 {
        run_framed_echo(&link, args.framed_echo)
    } else if args.kbps > 0.0 {
        run_throughput(&link, &args)
    } else if args.echo > 0 {
        wait_echo(&link, Duration::from_secs(40)).and_then(|_| run_echo(&link, args.echo))
    } else {
        Ok(())
    };

    match result {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("[-] {e}");
            std::process::exit(1);
        }
    }
}
