// UDP2CAL network probe: paced UDP sender / receiver / RTT / echo for LAN tuning.
use std::env;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const MAGIC: u8 = 0x55;
const T_ECHO: u8 = 1;
const T_STREAM: u8 = 2;
const HDR: usize = 24;
const MAX_UDP_PAYLOAD: usize = 65507;
const MAX_DUR_SECS: f64 = 86_400.0;
const MAX_RUN_SECS: f64 = 86_400.0;
const MIN_PPS: f64 = 0.001;
const MAX_PPS: f64 = 1_000_000.0;
const MAX_RTT_TIMEOUT_MS: u64 = 60_000;
const MAX_COUNT: u64 = 100_000_000;
const MAX_LABEL_CHARS: usize = 128;

#[cfg(unix)]
mod sysopts {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, val: *const core::ffi::c_void, len: u32) -> i32;
    }
    pub fn set(s: &std::net::UdpSocket, level: i32, name: i32, v: i32) -> bool {
        unsafe { setsockopt(s.as_raw_fd(), level, name, &v as *const i32 as *const _, 4) == 0 }
    }
}
#[cfg(windows)]
mod sysopts {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(s: usize, level: i32, name: i32, val: *const i8, len: i32) -> i32;
    }
    pub fn set(s: &std::net::UdpSocket, level: i32, name: i32, v: i32) -> bool {
        unsafe { setsockopt(s.as_raw_socket() as usize, level, name, &v as *const i32 as *const i8, 4) == 0 }
    }
}
#[cfg(windows)]
mod timer {
    #[link(name = "winmm")]
    extern "system" { fn timeBeginPeriod(p: u32) -> u32; }
    pub fn raise_resolution() { unsafe { timeBeginPeriod(1); } }
}
#[cfg(not(windows))]
mod timer { pub fn raise_resolution() {} }

fn consts() -> (i32, i32, i32, i32, i32, i32) {
    // ip_tos_level, ip_tos_opt, sol_socket, so_priority, so_sndbuf, so_rcvbuf
    #[cfg(unix)]
    { (0, 1, 1, 12, 7, 8) }
    #[cfg(windows)]
    { (0, 3, 0xffff, -1, 0x1001, 0x1002) }
}

#[derive(Clone)]
struct Cfg {
    mode: String,
    dst: Option<SocketAddr>,
    port: u16,
    count: u64,
    dur: f64,
    pps: f64,
    size: usize,
    tos: Option<i32>,
    prio: Option<i32>,
    rcvbuf: Option<i32>,
    sndbuf: Option<i32>,
    rtt_timeout_ms: u64,
    label: String,
    csv: Option<String>,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg { mode: String::new(), dst: None, port: 0, count: 0, dur: 10.0, pps: 50.0,
              size: 200, tos: None, prio: None, rcvbuf: None, sndbuf: None,
              rtt_timeout_ms: 300, label: String::new(), csv: None }
    }
}

fn arg_value<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str, String> {
    args.get(i + 1).map(|s| s.as_str()).ok_or_else(|| format!("{} requires a value", flag))
}

fn parse_f64(flag: &str, v: &str) -> Result<f64, String> {
    let x: f64 = v.parse().map_err(|_| format!("invalid {} value: {}", flag, v))?;
    if !x.is_finite() { return Err(format!("{} must be finite: {}", flag, v)); }
    Ok(x)
}

fn parse_args(args: &[String]) -> Result<Cfg, String> {
    let mut c = Cfg::default();
    let mut i = 0usize;
    while i < args.len() {
        let k = args[i].as_str();
        match k {
            "--dst" => {
                let v = arg_value(args, i, k)?;
                c.dst = Some(v.parse().map_err(|_| format!("invalid --dst value: {}", v))?);
                i += 2;
            }
            "--port" => {
                let v = arg_value(args, i, k)?;
                c.port = v.parse().map_err(|_| format!("invalid --port value: {}", v))?;
                i += 2;
            }
            "--count" => {
                let v = arg_value(args, i, k)?;
                let x: u64 = v.parse().map_err(|_| format!("invalid --count value: {}", v))?;
                if x > MAX_COUNT {
                    return Err(format!("--count must be in 0..={}: {}", MAX_COUNT, v));
                }
                c.count = x;
                i += 2;
            }
            "--dur" => {
                let v = arg_value(args, i, k)?;
                let x = parse_f64(k, v)?;
                if !(0.0..=MAX_DUR_SECS).contains(&x) {
                    return Err(format!("--dur must be in 0..={}: {}", MAX_DUR_SECS, v));
                }
                c.dur = x;
                i += 2;
            }
            "--pps" => {
                let v = arg_value(args, i, k)?;
                let x = parse_f64(k, v)?;
                if x < MIN_PPS || x > MAX_PPS {
                    return Err(format!("--pps must be in {}..={}: {}", MIN_PPS, MAX_PPS, v));
                }
                c.pps = x;
                i += 2;
            }
            "--size" => {
                let v = arg_value(args, i, k)?;
                let x: usize = v.parse().map_err(|_| format!("invalid --size value: {}", v))?;
                if x < HDR || x > MAX_UDP_PAYLOAD {
                    return Err(format!("--size must be in {}..={}: {}", HDR, MAX_UDP_PAYLOAD, v));
                }
                c.size = x;
                i += 2;
            }
            "--tos" => {
                let v = arg_value(args, i, k)?;
                let x: i32 = v.parse().map_err(|_| format!("invalid --tos value: {}", v))?;
                if !(0..=255).contains(&x) {
                    return Err(format!("--tos must be in 0..=255: {}", v));
                }
                c.tos = Some(x);
                i += 2;
            }
            "--prio" => {
                let v = arg_value(args, i, k)?;
                let x: i32 = v.parse().map_err(|_| format!("invalid --prio value: {}", v))?;
                if !(0..=255).contains(&x) {
                    return Err(format!("--prio must be in 0..=255: {}", v));
                }
                c.prio = Some(x);
                i += 2;
            }
            "--rcvbuf" => {
                let v = arg_value(args, i, k)?;
                let x: i32 = v.parse().map_err(|_| format!("invalid --rcvbuf value: {}", v))?;
                if x < 0 { return Err(format!("--rcvbuf must be >= 0: {}", v)); }
                c.rcvbuf = Some(x);
                i += 2;
            }
            "--sndbuf" => {
                let v = arg_value(args, i, k)?;
                let x: i32 = v.parse().map_err(|_| format!("invalid --sndbuf value: {}", v))?;
                if x < 0 { return Err(format!("--sndbuf must be >= 0: {}", v)); }
                c.sndbuf = Some(x);
                i += 2;
            }
            "--rtt-timeout" => {
                let v = arg_value(args, i, k)?;
                let x: u64 = v.parse().map_err(|_| format!("invalid --rtt-timeout value: {}", v))?;
                if x > MAX_RTT_TIMEOUT_MS {
                    return Err(format!("--rtt-timeout must be in 0..={}: {}", MAX_RTT_TIMEOUT_MS, v));
                }
                c.rtt_timeout_ms = x;
                i += 2;
            }
            "--label" => {
                c.label = arg_value(args, i, k)?.to_string();
                i += 2;
            }
            "--csv" => {
                let v = arg_value(args, i, k)?;
                if v.is_empty() { return Err("--csv requires a non-empty path".to_string()); }
                c.csv = Some(v.to_string());
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option: {}", other));
            }
            other => {
                if !c.mode.is_empty() { return Err(format!("unexpected argument: {}", other)); }
                c.mode = other.to_string();
                i += 1;
            }
        }
    }
    if c.mode.is_empty() {
        return Err("missing mode (echo|rtt|send|recv)".to_string());
    }
    if !matches!(c.mode.as_str(), "echo" | "rtt" | "send" | "recv") {
        return Err(format!("unknown mode: {} (echo|rtt|send|recv)", c.mode));
    }
    if matches!(c.mode.as_str(), "rtt" | "send") {
        if c.dst.is_none() {
            return Err(format!("--dst is required for mode {}", c.mode));
        }
        let effective = if c.count > 0 { c.count } else { (c.dur * c.pps) as u64 };
        if effective > MAX_COUNT {
            return Err(format!("packet count {} exceeds {}", effective, MAX_COUNT));
        }
        let run_secs = effective as f64 / c.pps;
        if !run_secs.is_finite() || run_secs > MAX_RUN_SECS {
            return Err(format!("scheduled send duration {:.1}s exceeds {}s", run_secs, MAX_RUN_SECS));
        }
    }
    if c.label.chars().count() > MAX_LABEL_CHARS {
        return Err(format!("--label is too long (max {} chars)", MAX_LABEL_CHARS));
    }
    Ok(c)
}

fn tune(s: &UdpSocket, c: &Cfg) -> Vec<String> {
    let (tosl, toso, sol, soprio, sndb, rcvb) = consts();
    let mut notes = Vec::new();
    if let Some(t) = c.tos { notes.push(format!("tos={} ok={}", t, sysopts::set(s, tosl, toso, t))); }
    if let Some(p) = c.prio { if soprio >= 0 { notes.push(format!("prio={} ok={}", p, sysopts::set(s, sol, soprio, p))); } }
    if let Some(b) = c.sndbuf { notes.push(format!("sndbuf={} ok={}", b, sysopts::set(s, sol, sndb, b))); }
    if let Some(b) = c.rcvbuf { notes.push(format!("rcvbuf={} ok={}", b, sysopts::set(s, sol, rcvb, b))); }
    notes
}

fn build(buf: &mut [u8], ty: u8, seq: u32, ns: u64) {
    buf[0] = MAGIC;
    buf[1] = ty;
    let len = buf.len() as u16;
    buf[2..4].copy_from_slice(&len.to_le_bytes());
    buf[4..8].copy_from_slice(&seq.to_le_bytes());
    buf[8..16].copy_from_slice(&ns.to_le_bytes());
}
fn parse(buf: &[u8]) -> Option<(u8, u32, u64)> {
    if buf.len() < HDR || buf[0] != MAGIC { return None; }
    let ty = buf[1];
    let seq = u32::from_le_bytes(buf[4..8].try_into().ok()?);
    let ns = u64::from_le_bytes(buf[8..16].try_into().ok()?);
    Some((ty, seq, ns))
}

fn pace(deadline: Instant) {
    loop {
        let now = Instant::now();
        if now >= deadline { return; }
        let left = deadline - now;
        if left > Duration::from_micros(1500) {
            std::thread::sleep(left - Duration::from_micros(1200));
        } else {
            std::hint::spin_loop();
        }
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_str_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 { out.push(','); }
        out.push_str(&json_str(item));
    }
    out.push(']');
    out
}

fn json_f64(v: f64, decimals: usize) -> String {
    if v.is_finite() { format!("{:.*}", decimals, v) } else { "null".to_string() }
}

fn sorted_finite(values: &[f64]) -> Vec<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v
}

fn pct(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() || !p.is_finite() { return None; }
    let p = p.clamp(0.0, 1.0);
    let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
    let v = sorted[idx.min(sorted.len() - 1)];
    if v.is_finite() { Some(v) } else { None }
}

fn bind_udp(addr: &str, what: &str) -> UdpSocket {
    match UdpSocket::bind(addr) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to bind {} {}: {}", what, addr, e);
            std::process::exit(1);
        }
    }
}

fn require_dst(c: &Cfg) -> SocketAddr {
    match c.dst {
        Some(d) => d,
        None => {
            eprintln!("error: --dst is required for mode {}", c.mode);
            std::process::exit(2);
        }
    }
}

fn format_rtt(label: &str, sent: u64, recv: u64, lost: u64, err: u64, rtts: &[f64], notes: &[String]) -> String {
    let sorted = sorted_finite(rtts);
    format!(
        "RESULT {{\"mode\":\"rtt\",\"label\":{},\"sent\":{},\"recv\":{},\"lost\":{},\"err\":{},\"p50_us\":{},\"p90_us\":{},\"p99_us\":{},\"min_us\":{},\"max_us\":{},\"notes\":{}}}",
        json_str(label), sent, recv, lost, err,
        json_f64(pct(&sorted, 0.50).unwrap_or(f64::NAN), 1),
        json_f64(pct(&sorted, 0.90).unwrap_or(f64::NAN), 1),
        json_f64(pct(&sorted, 0.99).unwrap_or(f64::NAN), 1),
        json_f64(sorted.first().copied().unwrap_or(f64::NAN), 1),
        json_f64(sorted.last().copied().unwrap_or(f64::NAN), 1),
        json_str_array(notes),
    )
}

fn echo(c: &Cfg) {
    let bind = format!("0.0.0.0:{}", c.port);
    let s = bind_udp(&bind, "echo socket");
    let notes = tune(&s, c);
    let bound_port = s.local_addr().map(|a| a.port()).unwrap_or(c.port);
    eprintln!("ECHO_READY port={} notes={:?}", bound_port, notes);
    let mut buf = [0u8; 65535];
    loop {
        match s.recv_from(&mut buf) {
            Ok((n, from)) => { let _ = s.send_to(&buf[..n], from); }
            Err(_) => {}
        }
    }
}

fn rtt(c: &Cfg) {
    let dst = require_dst(c);
    let s = bind_udp("0.0.0.0:0", "rtt socket");
    if let Err(e) = s.set_nonblocking(true) {
        eprintln!("error: set_nonblocking failed: {}", e);
        std::process::exit(1);
    }
    let notes = tune(&s, c);
    let t0 = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / c.pps);
    let mut buf = vec![0u8; c.size];
    let mut rtts: Vec<f64> = Vec::new();
    let mut sent = 0u64;
    let mut send_errs = 0u64;
    let count = if c.count > 0 { c.count } else { (c.dur * c.pps) as u64 };
    let mut pending: Vec<(u32, u64)> = Vec::new();
    let mut rbuf = [0u8; 65535];
    for i in 0..count {
        let deadline = t0 + interval.mul_f64(i as f64);
        pace(deadline);
        let ns = t0.elapsed().as_nanos() as u64;
        build(&mut buf, T_ECHO, i as u32, ns);
        if s.send_to(&buf, dst).is_ok() {
            sent += 1;
            pending.push((i as u32, ns));
        } else {
            send_errs += 1;
        }
        // drain replies until next deadline
        let next = t0 + interval.mul_f64((i + 1) as f64);
        loop {
            if Instant::now() >= next { break; }
            match s.recv_from(&mut rbuf) {
                Ok((n, _)) => {
                    if let Some((_, seq, sns)) = parse(&rbuf[..n]) {
                        let now = t0.elapsed().as_nanos() as u64;
                        rtts.push((now - sns) as f64 / 1000.0);
                        pending.retain(|(q, _)| *q != seq);
                    }
                }
                Err(_) => { std::thread::sleep(Duration::from_micros(200)); }
            }
        }
    }
    // final sweep for stragglers
    let end = Instant::now() + Duration::from_millis(c.rtt_timeout_ms);
    while Instant::now() < end && !pending.is_empty() {
        match s.recv_from(&mut rbuf) {
            Ok((n, _)) => {
                if let Some((_, seq, sns)) = parse(&rbuf[..n]) {
                    let now = t0.elapsed().as_nanos() as u64;
                    rtts.push((now - sns) as f64 / 1000.0);
                    pending.retain(|(q, _)| *q != seq);
                }
            }
            Err(_) => std::thread::sleep(Duration::from_micros(500)),
        }
    }
    let lost = pending.len() as u64;
    println!("{}", format_rtt(&c.label, sent, rtts.len() as u64, lost, send_errs, &rtts, &notes));
}

fn send(c: &Cfg) {
    let dst = require_dst(c);
    let s = bind_udp("0.0.0.0:0", "send socket");
    let notes = tune(&s, c);

    let t0 = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / c.pps);
    let count = if c.count > 0 { c.count } else { (c.dur * c.pps) as u64 };
    let mut buf = vec![0u8; c.size];
    let mut sent = 0u64;
    let mut send_errs = 0u64;
    for i in 0..count {
        pace(t0 + interval.mul_f64(i as f64));
        let ns = t0.elapsed().as_nanos() as u64;
        build(&mut buf, T_STREAM, i as u32, ns);
        if s.send_to(&buf, dst).is_ok() { sent += 1; } else { send_errs += 1; }
    }
    println!("RESULT {{\"mode\":\"send\",\"label\":{},\"sent\":{},\"err\":{},\"notes\":{}}}",
        json_str(&c.label), sent, send_errs, json_str_array(&notes));
}

struct RecvStats {
    exp: u64,
    rx: u64,
    uniq: u64,
    dup: u64,
    min_seq: u32,
    loss: u64,
    loss_pct: f64,
    reorder: u64,
    ow_p50_ms: Option<f64>,
    ow_p90_ms: Option<f64>,
    ow_p99_ms: Option<f64>,
    ow_max_ms: Option<f64>,
    jit_ms: f64,
    stalls: u64,
    stall_max_ms: f64,
    stall_total_ms: f64,
    loss_runs: u64,
    loss_run_max: u64,
    send_span_ms: f64,
    recv_span_ms: f64,
}

fn summarize_recv(rows: &[(u32, u64, u64)], pps: f64) -> Option<RecvStats> {
    if rows.is_empty() { return None; }
    let mut max_seq: i64 = -1;
    let mut reorder = 0u64;
    let mut min_d: i128 = i128::MAX;
    let mut delays: Vec<f64> = Vec::with_capacity(rows.len());
    for (seq, sns, rns) in rows {
        let d = *rns as i128 - *sns as i128;
        if d < min_d { min_d = d; }
        if (*seq as i64) < max_seq { reorder += 1; } else { max_seq = *seq as i64; }
        delays.push(d as f64);
    }
    let one_way: Vec<f64> = delays.iter().map(|d| (d - min_d as f64) / 1e6).collect();
    let sorted = sorted_finite(&one_way);

    // jitter: mean |delta of one-way delay| (RFC3550 style, per packet)
    let mut jit_sum = 0.0;
    for w in one_way.windows(2) { jit_sum += (w[1] - w[0]).abs(); }
    let jitter = if one_way.len() > 1 { jit_sum / (one_way.len() - 1) as f64 } else { 0.0 };

    // stalls: wall-clock gap between arrivals exceeding expected interval + slack
    let interval_ms = 1000.0 / pps;
    let slack = interval_ms * 1.5 + 8.0;
    let mut stalls = 0u64; let mut stall_max = 0.0f64; let mut stall_total = 0.0f64;
    let mut prev_r: Option<u64> = None;
    for (_s, _sn, rn) in rows {
        if let Some(p) = prev_r {
            let gap = rn.saturating_sub(p) as f64 / 1e6;
            if gap > slack { stalls += 1; stall_total += gap - interval_ms; if gap > stall_max { stall_max = gap; } }
        }
        prev_r = Some(*rn);
    }

    // loss runs
    let mut seen: Vec<u32> = rows.iter().map(|r| r.0).collect();
    seen.sort_unstable();
    let mut runs = 0u64; let mut run_max = 0u64;
    let mut prev: Option<u32> = None;
    let mut dup = 0u64;
    let mut uniq = 0u64;
    for seq in &seen {
        if let Some(p) = prev {
            if *seq == p { dup += 1; }
            else if *seq > p + 1 { uniq += 1; runs += 1; run_max = run_max.max((*seq - p - 1) as u64); }
            else { uniq += 1; }
        } else { uniq += 1; }
        prev = Some(*seq);
    }
    let mut sns_min = u64::MAX; let mut sns_max = 0u64; let mut rns_min = u64::MAX; let mut rns_max = 0u64;
    for (_s, sn, rn) in rows { sns_min = sns_min.min(*sn); sns_max = sns_max.max(*sn); rns_min = rns_min.min(*rn); rns_max = rns_max.max(*rn); }
    let exp = (max_seq + 1) as u64;
    let min_seq = seen.first().copied().unwrap_or(0);
    let rx = rows.len() as u64;
    let loss = exp.saturating_sub(uniq);
    let loss_pct = 100.0 * loss as f64 / exp.max(1) as f64;
    Some(RecvStats {
        exp, rx, uniq, dup, min_seq, loss, loss_pct, reorder,
        ow_p50_ms: pct(&sorted, 0.50),
        ow_p90_ms: pct(&sorted, 0.90),
        ow_p99_ms: pct(&sorted, 0.99),
        ow_max_ms: sorted.last().copied(),
        jit_ms: jitter,
        stalls,
        stall_max_ms: stall_max,
        stall_total_ms: stall_total,
        loss_runs: runs,
        loss_run_max: run_max,
        send_span_ms: (sns_max - sns_min) as f64 / 1e6,
        recv_span_ms: (rns_max - rns_min) as f64 / 1e6,
    })
}

fn format_recv(label: &str, s: &RecvStats, notes: &[String]) -> String {
    format!(
        "RESULT {{\"mode\":\"recv\",\"label\":{},\"exp\":{},\"rx\":{},\"uniq\":{},\"dup\":{},\"min_seq\":{},\"loss\":{},\"loss_pct\":{},\"reorder\":{},\"ow_p50_ms\":{},\"ow_p90_ms\":{},\"ow_p99_ms\":{},\"ow_max_ms\":{},\"jit_ms\":{},\"stalls\":{},\"stall_max_ms\":{},\"stall_total_ms\":{},\"loss_runs\":{},\"loss_run_max\":{},\"send_span_ms\":{},\"recv_span_ms\":{},\"notes\":{}}}",
        json_str(label), s.exp, s.rx, s.uniq, s.dup, s.min_seq, s.loss,
        json_f64(s.loss_pct, 3), s.reorder,
        json_f64(s.ow_p50_ms.unwrap_or(f64::NAN), 2),
        json_f64(s.ow_p90_ms.unwrap_or(f64::NAN), 2),
        json_f64(s.ow_p99_ms.unwrap_or(f64::NAN), 2),
        json_f64(s.ow_max_ms.unwrap_or(f64::NAN), 2),
        json_f64(s.jit_ms, 2),
        s.stalls,
        json_f64(s.stall_max_ms, 1),
        json_f64(s.stall_total_ms, 1),
        s.loss_runs, s.loss_run_max,
        json_f64(s.send_span_ms, 1),
        json_f64(s.recv_span_ms, 1),
        json_str_array(notes),
    )
}

fn recv(c: &Cfg) {
    let bind = format!("0.0.0.0:{}", c.port);
    let s = bind_udp(&bind, "recv socket");
    if let Err(e) = s.set_read_timeout(Some(Duration::from_millis(200))) {
        eprintln!("error: set_read_timeout failed: {}", e);
        std::process::exit(1);
    }
    let notes = tune(&s, c);

    let t0 = Instant::now();
    let hard_end = t0 + Duration::from_secs_f64(c.dur);
    let mut buf = [0u8; 65535];
    let mut rows: Vec<(u32, u64, u64)> = Vec::new();
    while Instant::now() < hard_end {
        match s.recv_from(&mut buf) {
            Ok((n, _)) => {
                let now = t0.elapsed().as_nanos() as u64;
                if let Some((ty, seq, sns)) = parse(&buf[..n]) {
                    if ty == T_STREAM { rows.push((seq, sns, now)); }
                }
            }
            Err(_) => {}
        }
    }
    if let Some(path) = &c.csv {
        let mut out = String::from("seq,sns,rns\n");
        for (s, a, b) in &rows { out.push_str(&format!("{},{},{}\n", s, a, b)); }
        if let Err(e) = std::fs::write(path, out) {
            eprintln!("warning: failed to write csv {}: {}", path, e);
        }
    }
    match summarize_recv(&rows, c.pps) {
        Some(stats) => println!("{}", format_recv(&c.label, &stats, &notes)),
        None => println!("RESULT {{\"mode\":\"recv\",\"label\":{},\"rx\":0,\"notes\":{}}}",
            json_str(&c.label), json_str_array(&notes)),
    }
}

fn main() {
    timer::raise_resolution();
    let argv: Vec<String> = env::args().skip(1).collect();
    let c = match parse_args(&argv) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(2);
        }
    };
    match c.mode.as_str() {
        "echo" => echo(&c),
        "rtt" => rtt(&c),
        "send" => send(&c),
        "recv" => recv(&c),
        _ => unreachable!("mode validated in parse_args"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_default_send() {
        let c = parse_args(&argv(&["send", "--dst", "10.0.0.1:6300"])).unwrap();
        assert_eq!(c.mode, "send");
        assert_eq!(c.dst, Some("10.0.0.1:6300".parse().unwrap()));
        assert_eq!(c.pps, 50.0);
        assert_eq!(c.dur, 10.0);
        assert_eq!(c.size, 200);
        assert_eq!(c.rtt_timeout_ms, 300);
        assert_eq!(c.count, 0);
    }

    #[test]
    fn parses_order_independent_flags() {
        let c = parse_args(&argv(&[
            "--dst", "127.0.0.1:9000", "--pps", "100", "--dur", "2.5", "--size", "60",
            "--tos", "184", "--rcvbuf", "4096", "--sndbuf", "4096", "--rtt-timeout", "50",
            "--count", "3", "--csv", "out.csv", "--label", "x", "rtt",
        ])).unwrap();
        assert_eq!(c.mode, "rtt");
        assert_eq!(c.pps, 100.0);
        assert_eq!(c.dur, 2.5);
        assert_eq!(c.size, 60);
        assert_eq!(c.tos, Some(184));
        assert_eq!(c.rcvbuf, Some(4096));
        assert_eq!(c.sndbuf, Some(4096));
        assert_eq!(c.rtt_timeout_ms, 50);
        assert_eq!(c.count, 3);
        assert_eq!(c.csv.as_deref(), Some("out.csv"));
        assert_eq!(c.label, "x");
    }

    #[test]
    fn rejects_invalid_arguments() {
        let cases: &[&[&str]] = &[
            &["send", "--dst", "10.0.0.1:1", "--pps", "0"],
            &["send", "--dst", "10.0.0.1:1", "--pps", "-5"],
            &["send", "--dst", "10.0.0.1:1", "--pps", "nan"],
            &["send", "--dst", "10.0.0.1:1", "--pps", "inf"],
            &["recv", "--dur", "-1"],
            &["recv", "--dur", "nan"],
            &["recv", "--dur", "100000000"],
            &["send", "--dst", "10.0.0.1:1", "--size", "23"],
            &["send", "--dst", "10.0.0.1:1", "--size", "70000"],
            &["send", "--dst", "10.0.0.1:1", "--size", "abc"],
            &["rtt"],
            &["send"],
            &["recv", "--port", "70000"],
            &["recv", "--port", "-1"],
            &["recv", "--rtt-timeout", "999999"],
            &["recv", "--tos", "256"],
            &["recv", "--rcvbuf", "-1"],
            &["recv", "--bogus"],
            &["recv", "--dur"],
            &["bogus"],
            &[],
            &["send", "--dst", "not-an-addr"],
            &["recv", "extra"],
            &["send", "--dst", "10.0.0.1:1", "--csv"],
            &["rtt", "--dst", "10.0.0.1:1", "--count", "100000001"],
            &["send", "--dst", "10.0.0.1:1", "--dur", "86400", "--pps", "1000000"],
            &["send", "--dst", "10.0.0.1:1", "--pps", "0.0000001"],
            &["send", "--dst", "10.0.0.1:1", "--pps", "0.001", "--count", "100000000"],
        ];
        for case in cases {
            assert!(parse_args(&argv(case)).is_err(), "expected error for {:?}", case);
        }
    }

    #[test]
    fn accepts_edge_limits() {
        let c = parse_args(&argv(&[
            "send", "--dst", "127.0.0.1:1", "--size", "65507", "--dur", "0", "--pps", "1",
        ])).unwrap();
        assert_eq!(c.size, 65507);
        assert_eq!(c.dur, 0.0);
        let c = parse_args(&argv(&["recv", "--size", "24", "--dur", "0"])).unwrap();
        assert_eq!(c.size, 24);
    }

    #[test]
    fn percentile_none_when_empty_or_non_finite() {
        assert_eq!(pct(&[], 0.5), None);
        assert_eq!(pct(&[f64::NAN], 0.5), None);
        assert_eq!(pct(&[1.0, 2.0, 3.0], 0.5), Some(2.0));
        assert_eq!(pct(&[1.0, 2.0, 3.0], 0.0), Some(1.0));
        assert_eq!(pct(&[1.0, 2.0, 3.0], 1.0), Some(3.0));
        assert_eq!(pct(&[1.0, 2.0, 3.0], 0.99), Some(3.0));
    }

    #[test]
    fn json_numbers_never_nan() {
        assert_eq!(json_f64(f64::NAN, 1), "null");
        assert_eq!(json_f64(f64::INFINITY, 2), "null");
        assert_eq!(json_f64(f64::NEG_INFINITY, 2), "null");
        assert_eq!(json_f64(1.234, 2), "1.23");
        assert_eq!(json_f64(0.0, 0), "0");
    }

    #[test]
    fn json_string_escapes() {
        assert_eq!(json_str("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(json_str("ted"), "\"ted\"");
        assert_eq!(json_str("\u{1}"), "\"\\u0001\"");
    }

    #[test]
    fn rtt_result_with_no_samples_is_null_not_nan() {
        let out = format_rtt("x", 0, 0, 0, 3, &[], &[]);
        assert!(out.starts_with("RESULT {"));
        assert!(out.contains("\"p50_us\":null"));
        assert!(out.contains("\"p90_us\":null"));
        assert!(out.contains("\"p99_us\":null"));
        assert!(out.contains("\"min_us\":null"));
        assert!(out.contains("\"max_us\":null"));
        assert!(out.contains("\"err\":3"));
        assert!(!out.contains("NaN"));
        assert!(out.ends_with("\"notes\":[]}"));
    }

    #[test]
    fn rtt_result_ignores_non_finite_samples() {
        let out = format_rtt("x", 2, 2, 0, 0, &[f64::NAN, 10.0, f64::INFINITY, 30.0], &["a".into()]);
        assert!(out.contains("\"p50_us\":30.0"));
        assert!(out.contains("\"p90_us\":30.0"));
        assert!(out.contains("\"p99_us\":30.0"));
        assert!(out.contains("\"min_us\":10.0"));
        assert!(out.contains("\"notes\":[\"a\"]"));
        assert!(!out.contains("NaN"));
        assert!(!out.contains("inf"));
    }

    #[test]
    fn recv_summary_single_packet() {
        let stats = summarize_recv(&[(0, 1_000_000, 2_500_000)], 50.0).unwrap();
        assert_eq!(stats.rx, 1);
        assert_eq!(stats.exp, 1);
        assert_eq!(stats.loss, 0);
        assert_eq!(stats.ow_max_ms, Some(0.0));
        assert_eq!(stats.ow_p50_ms, Some(0.0));
        let out = format_recv("one", &stats, &[]);
        assert!(out.contains("\"ow_p50_ms\":0.00"));
        assert!(!out.contains("NaN"));
        assert!(!out.contains("first_off_ms"));
    }

    #[test]
    fn recv_summary_loss_runs_and_reorder() {
        // seq 0,1, then loss of 2,3, then 4; duplicate 4; reorder 3 then 2
        let rows = vec![
            (0, 1_000_000, 1_500_000),
            (1, 21_000_000, 21_500_000),
            (4, 61_000_000, 62_000_000),
            (3, 41_000_000, 42_000_000),
            (4, 61_000_000, 63_000_000),
        ];
        let stats = summarize_recv(&rows, 50.0).unwrap();
        assert_eq!(stats.rx, 5);
        assert_eq!(stats.exp, 5);
        assert_eq!(stats.uniq, 4);
        assert_eq!(stats.dup, 1);
        assert_eq!(stats.loss, 1);
        assert_eq!(stats.loss_runs, 1);
        assert_eq!(stats.loss_run_max, 1);
        assert_eq!(stats.reorder, 1);
        assert!(stats.ow_p50_ms.is_some());
        let out = format_recv("mix", &stats, &[]);
        assert!(out.starts_with("RESULT {"));
        assert!(!out.contains("NaN"));
        assert!(!out.contains("first_off_ms"));
    }

    #[test]
    fn recv_empty_returns_none() {
        assert!(summarize_recv(&[], 50.0).is_none());
    }

    #[test]
    fn label_is_escaped_in_results() {
        let out = format_rtt("a\"b\n", 0, 0, 0, 0, &[], &[]);
        assert!(out.contains("\"label\":\"a\\\"b\\n\""), "{}", out);
        assert_eq!(out.lines().count(), 1);
    }
}
