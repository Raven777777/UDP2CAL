// UDP2CAL network probe: paced UDP sender / receiver / RTT / echo for LAN tuning.
use std::env;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const MAGIC: u8 = 0x55;
const T_ECHO: u8 = 1;
const T_STREAM: u8 = 2;
const HDR: usize = 24;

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

fn args() -> Cfg {
    let mut c = Cfg::default();
    let a: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < a.len() {
        let k = a[i].as_str();
        let getf = |j: usize| -> String { a.get(j).cloned().unwrap_or_default() };
        match k {
            "--dst" => { let v = getf(i + 1); c.dst = v.parse().ok(); i += 2; }
            "--port" => { c.port = getf(i + 1).parse().unwrap_or(0); i += 2; }
            "--count" => { c.count = getf(i + 1).parse().unwrap_or(0); i += 2; }
            "--dur" => { c.dur = getf(i + 1).parse().unwrap_or(10.0); i += 2; }
            "--pps" => { c.pps = getf(i + 1).parse().unwrap_or(50.0); i += 2; }
            "--size" => { c.size = getf(i + 1).parse().unwrap_or(200); i += 2; }
            "--tos" => { c.tos = getf(i + 1).parse().ok(); i += 2; }
            "--prio" => { c.prio = getf(i + 1).parse().ok(); i += 2; }
            "--rcvbuf" => { c.rcvbuf = getf(i + 1).parse().ok(); i += 2; }
            "--sndbuf" => { c.sndbuf = getf(i + 1).parse().ok(); i += 2; }
            "--rtt-timeout" => { c.rtt_timeout_ms = getf(i + 1).parse().unwrap_or(300); i += 2; }
            "--label" => { c.label = getf(i + 1); i += 2; }
            "--csv" => { c.csv = Some(getf(i + 1)); i += 2; }
            other => { c.mode = other.to_string(); i += 1; }
        }
    }
    c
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

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() { return f64::NAN; }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn echo(c: &Cfg) {
    let bind = format!("0.0.0.0:{}", c.port);
    let s = UdpSocket::bind(&bind).expect("bind echo");
    let notes = tune(&s, c);
    eprintln!("ECHO_READY port={} notes={:?}", c.port, notes);
    let mut buf = [0u8; 2048];
    loop {
        match s.recv_from(&mut buf) {
            Ok((n, from)) => { let _ = s.send_to(&buf[..n], from); }
            Err(_) => {}
        }
    }
}

fn rtt(c: &Cfg) {
    let dst = c.dst.expect("--dst required");
    let s = UdpSocket::bind("0.0.0.0:0").expect("bind");
    s.set_nonblocking(true).unwrap();
    let notes = tune(&s, c);
    let t0 = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / c.pps);
    let mut buf = vec![0u8; c.size.max(HDR)];
    let mut rtts: Vec<f64> = Vec::new();
    let mut sent = 0u64;
    let mut lost = 0u64;
    let count = if c.count > 0 { c.count } else { (c.dur * c.pps) as u64 };
    let mut pending: Vec<(u32, u64)> = Vec::new();
    let mut rbuf = [0u8; 2048];
    for i in 0..count {
        let deadline = t0 + interval.mul_f64(i as f64);
        pace(deadline);
        let ns = t0.elapsed().as_nanos() as u64;
        build(&mut buf, T_ECHO, i as u32, ns);
        let _ = s.send_to(&buf, dst);
        sent += 1;
        pending.push((i as u32, ns));
        // drain replies until next deadline
        let next = t0 + interval.mul_f64((i + 1) as f64);
        loop {
            if Instant::now() >= next { break; }
            match s.recv_from(&mut rbuf) {
                Ok((n, _)) => {
                    if let Some((_, seq, sns)) = parse(&rbuf[..n]) {
                        let now = t0.elapsed().as_nanos() as u64;
                        let _ = seq;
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
    lost = pending.len() as u64;
    let mut sorted = rtts.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("RESULT {{\"mode\":\"rtt\",\"label\":\"{}\",\"sent\":{},\"recv\":{},\"lost\":{},\"p50_us\":{:.1},\"p90_us\":{:.1},\"p99_us\":{:.1},\"min_us\":{:.1},\"max_us\":{:.1},\"notes\":{:?}}}",
        c.label, sent, rtts.len(), lost,
        pct(&sorted, 0.50), pct(&sorted, 0.90), pct(&sorted, 0.99),
        sorted.first().copied().unwrap_or(f64::NAN), sorted.last().copied().unwrap_or(f64::NAN), notes);
}

fn send(c: &Cfg) {
    let dst = c.dst.expect("--dst required");
    let s = UdpSocket::bind("0.0.0.0:0").expect("bind");
    let notes = tune(&s, c);

    let t0 = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / c.pps);
    let count = if c.count > 0 { c.count } else { (c.dur * c.pps) as u64 };
    let mut buf = vec![0u8; c.size.max(HDR)];
    let mut send_errs = 0u64;
    for i in 0..count {
        pace(t0 + interval.mul_f64(i as f64));
        let ns = t0.elapsed().as_nanos() as u64;
        build(&mut buf, T_STREAM, i as u32, ns);
        if s.send_to(&buf, dst).is_err() { send_errs += 1; }
    }
    println!("RESULT {{\"mode\":\"send\",\"label\":\"{}\",\"sent\":{},\"err\":{},\"notes\":{:?}}}", c.label, count, send_errs, notes);
}

fn recv(c: &Cfg) {
    let bind = format!("0.0.0.0:{}", c.port);
    let s = UdpSocket::bind(&bind).expect("bind recv");
    s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let notes = tune(&s, c);

    let t0 = Instant::now();
    let hard_end = t0 + Duration::from_secs_f64(c.dur);
    let mut buf = [0u8; 2048];
    let mut rows: Vec<(u32, u64, u64)> = Vec::new();
    let mut early = 0u64;
    while Instant::now() < hard_end {
        match s.recv_from(&mut buf) {
            Ok((n, _)) => {
                let now = t0.elapsed().as_nanos() as u64;
                if let Some((ty, seq, sns)) = parse(&buf[..n]) {
                    if ty == T_STREAM { rows.push((seq, sns, now)); }
                }
                let _ = early;
            }
            Err(_) => {}
        }
    }
    if let Some(path) = &c.csv {
        let mut out = String::from("seq,sns,rns\n");
        for (s, a, b) in &rows { out.push_str(&format!("{},{},{}\n", s, a, b)); }
        let _ = std::fs::write(path, out);
    }
    analyze(&rows, c, &notes);
}

fn analyze(rows: &[(u32, u64, u64)], c: &Cfg, notes: &[String]) {
    if rows.is_empty() {
        println!("RESULT {{\"mode\":\"recv\",\"label\":\"{}\",\"rx\":0,\"notes\":{:?}}}", c.label, notes);
        return;
    }
    let mut max_seq: i64 = -1;
    let mut reorder = 0u64;
    let mut min_d: i128 = i128::MAX;
    let mut delays: Vec<f64> = Vec::new();
    for (seq, sns, rns) in rows {
        let d = *rns as i128 - *sns as i128;
        if d < min_d { min_d = d; }
        if (*seq as i64) < max_seq { reorder += 1; } else { max_seq = *seq as i64; }
        delays.push(d as f64);
    }
    let mut one_way: Vec<f64> = delays.iter().map(|d| (d - min_d as f64) / 1e6).collect();
    let mut sorted = one_way.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());

    // jitter: mean |delta of one-way delay| (RFC3550 style, per packet)
    let mut jit_sum = 0.0;
    for w in one_way.windows(2) { jit_sum += (w[1] - w[0]).abs(); }
    let jitter = if one_way.len() > 1 { jit_sum / (one_way.len() - 1) as f64 } else { 0.0 };

    // stalls: wall-clock gap between arrivals exceeding expected interval + slack
    let interval_ms = 1000.0 / c.pps;
    let slack = interval_ms * 1.5 + 8.0;
    let mut stalls = 0u64; let mut stall_max = 0.0f64; let mut stall_total = 0.0f64;
    let mut prev_r: Option<u64> = None;
    for (_s, _sn, rn) in rows {
        if let Some(p) = prev_r {
            let gap = (*rn - p) as f64 / 1e6;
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
    let send_span_ms = (sns_max - sns_min) as f64 / 1e6;
    let recv_span_ms = (rns_max - rns_min) as f64 / 1e6;
    let first_off_ms = (rns_min as i128 - sns_min as i128) as f64 / 1e6;
    let exp = (max_seq + 1) as u64;
    let min_seq = seen.first().copied().unwrap_or(0);
    let rx = rows.len() as u64;
    let loss = exp.saturating_sub(uniq);
    one_way.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let _ = &mut one_way;
    println!("RESULT {{\"mode\":\"recv\",\"label\":\"{}\",\"exp\":{},\"rx\":{},\"uniq\":{},\"dup\":{},\"min_seq\":{},\"loss\":{},\"loss_pct\":{:.3},\"reorder\":{},\"ow_p50_ms\":{:.2},\"ow_p90_ms\":{:.2},\"ow_p99_ms\":{:.2},\"ow_max_ms\":{:.2},\"jit_ms\":{:.2},\"stalls\":{},\"stall_max_ms\":{:.1},\"stall_total_ms\":{:.1},\"loss_runs\":{},\"loss_run_max\":{},\"send_span_ms\":{:.1},\"recv_span_ms\":{:.1},\"first_off_ms\":{:.1},\"notes\":{:?}}}",
        c.label, exp, rx, uniq, dup, min_seq, loss, 100.0 * loss as f64 / exp.max(1) as f64, reorder,
        pct(&sorted, 0.50), pct(&sorted, 0.90), pct(&sorted, 0.99), sorted.last().copied().unwrap_or(0.0),
        jitter, stalls, stall_max, stall_total, runs, run_max, send_span_ms, recv_span_ms, first_off_ms, notes);
}

fn main() {
    timer::raise_resolution();
    let c = args();
    match c.mode.as_str() {
        "echo" => echo(&c),
        "rtt" => rtt(&c),
        "send" => send(&c),
        "recv" => recv(&c),
        m => println!("unknown mode: {} (echo|rtt|send|recv)", m),
    }
}
