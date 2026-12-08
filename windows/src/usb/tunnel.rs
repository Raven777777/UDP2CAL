//! 虚拟 UDP 隧道：把「UDP 数据报 ↔ AOA 帧」互转，使音频/RTP/控制面**零改动**地跑在 USB 上。
//!
//! 为什么用隧道而不是"数据面直连"：`session` 的配对状态机要求
//! `peer.addr == src`、SSRC 由 CONNECT 控制包协商、反向流还要用协商出的
//! `reverse_port`。把 USB 伪装成一条 loopback UDP 链路，这些全部原样复用。
//!
//! 端口约定（两端共享，见安卓 `AoaTunnel`）：
//! - [`PORT_APP`]：手机侧隧道监听口，安卓端把 targetIp/Port 指到 `127.0.0.1:PORT_APP`
//! - [`PORT_REV`]：手机反向套接字端口；Windows 侧隧道也绑它，用来接住反向 RTP
//!
//! 帧格式（与 `frame.rs` 的 u16 长度前缀叠加）：
//! `[1 字节 selector][原始 UDP 数据报]`
//! - selector 0 = 投递给手机的**正向发送套接字**（隧道记住其源地址）
//! - selector 1 = 投递给手机的**反向套接字**（`PORT_REV`）
//! - 手机 → Windows 方向 selector 恒为 0（这里忽略该字节）

use crate::usb::aoa::AoaLink;
use crate::usb::frame::FrameReader;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// 日志注入点：`app` 启动时把它接到落盘日志；自测 bin 不接，直接走 stderr。
/// 这样本模块不依赖 `crate::logf`，可以被 `src/bin/*` 直接 include。
static LOGGER: std::sync::OnceLock<Box<dyn Fn(&str) + Send + Sync>> = std::sync::OnceLock::new();

pub fn set_logger(f: Box<dyn Fn(&str) + Send + Sync>) {
    let _ = LOGGER.set(f);
}

fn log(msg: &str) {
    match LOGGER.get() {
        Some(f) => f(msg),
        None => eprintln!("{msg}"),
    }
}

/// 手机侧隧道监听端口（App 的正向目标）
pub const PORT_APP: u16 = 47555;
/// 手机反向套接字端口（也是 Windows 侧接住反向 RTP 的端口）
pub const PORT_REV: u16 = 47556;
/// 隧道身份端口：即 `session` 眼里的"手机地址"。
///
/// **必须是固定端口**：拔插会重建隧道，若每次都用临时端口，`session` 里记着的
/// `peer.addr` 就指向旧端口，新隧道的 RTP 会被 `peer.addr != src` 全部丢弃，
/// 表现为"配件模式恢复了但连不上"。
pub const PORT_PEER: u16 = 47557;

const SELECT_FORWARD: u8 = 0;
const SELECT_REVERSE: u8 = 1;
/// 控制指令（手机侧隧道拦截，不再转给 UDP）：
/// 负载 = [SELECT_CONTROL, cmd]，cmd 1 = 开始采集，0 = 停止采集
const SELECT_CONTROL: u8 = 2;

/// 两台机器上 selector 的取值规则必须一致：目的端口是反向口 → 1，否则 → 0。
pub fn selector_for_dst(dst_port: u16) -> u8 {
    if dst_port == PORT_REV {
        SELECT_REVERSE
    } else {
        SELECT_FORWARD
    }
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

/// 隧道统计（日志与状态卡用）
#[derive(Default)]
pub struct TunnelStats {
    pub to_usb_packets: AtomicU64,
    pub to_usb_bytes: AtomicU64,
    pub from_usb_packets: AtomicU64,
    pub from_usb_bytes: AtomicU64,
}

pub struct TunnelHandle {
    stop: Arc<AtomicBool>,
    pub stats: Arc<TunnelStats>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// 控制帧要走同一条 bulk 通道；libusb 句柄是线程安全的，
    /// 与上行线程并发写不会打乱分帧（每次 write_bulk 是一整个帧）。
    link: Arc<AoaLink>,
}

impl TunnelHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// 给手机端发一条控制指令：1 = 开始采集，0 = 停止采集。
    ///
    /// 用途：USB 链路就绪后，Windows 点「启动」可以直接把安卓端也叫起来，
    /// 用户不用再去手机上点一次「启动」。
    pub fn send_control(&self, cmd: u8) -> Result<(), String> {
        let mut wire = Vec::with_capacity(4);
        if !crate::usb::frame::encode_into(&[SELECT_CONTROL, cmd], &mut wire) {
            return Err("控制帧编码失败".into());
        }
        self.link.write(&wire, Duration::from_millis(300)).map(|_| ())
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.stop();
        // 线程里有 20ms 超时轮询，join 不会卡住
        while let Some(handle) = self.threads.pop() {
            let _ = handle.join();
        }
    }
}

/// 建立隧道：把「应用监听端口」和 USB 链路对接起来。
///
/// `app_listen_port` 是 UDP2CAL 自己的 UDP 监听端口（`config.listen_port`）：
/// 来自手机的包会被投递到 `127.0.0.1:{app_listen_port}`，并保持同一个源端口，
/// 这样 `session` 看到的 peer 始终是稳定地址。
pub fn spawn(link: Arc<AoaLink>, app_listen_port: u16) -> Result<TunnelHandle, String> {
    // 身份套接字：既是"手机"的源地址（应用据此记录 peer），也是应用发往对端时的落点。
    // 固定端口，拔插重建后 session 里的 peer.addr 依然有效。
    let peer_sock = Arc::new(
        UdpSocket::bind(loopback(PORT_PEER))
            .map_err(|e| format!("绑定身份端口 {PORT_PEER} 失败（被占用？）: {e}"))?,
    );
    let peer_addr = peer_sock
        .local_addr()
        .map_err(|e| format!("读取身份端口失败: {e}"))?;
    // 反向套接字：应用把反向 RTP 发到 127.0.0.1:PORT_REV（用的是协商出的 reverse_port）
    let rev_sock = Arc::new(
        UdpSocket::bind(loopback(PORT_REV))
            .map_err(|e| format!("绑定反向端口 {PORT_REV} 失败（被占用？）: {e}"))?,
    );
    // 非阻塞 + 公平轮转：反向串流时 rev_sock 每 10ms 就有数据，若按"排空一个再接
    // 下一个"的写法，peer_sock（ACK/控制回包）会被饿死 → 手机 3s 收不到 ACK 就重连，
    // 表现为"反复中断"。这里每轮每个套接字最多取 FAIR_BATCH 个，保证互相不饿死。
    const FAIR_BATCH: usize = 16;
    for s in [&peer_sock, &rev_sock] {
        s.set_nonblocking(true)
            .map_err(|e| format!("设置非阻塞失败: {e}"))?;
    }
    log(&format!(
        "[USB] 隧道已建立：身份 {peer_addr} → 应用 127.0.0.1:{app_listen_port}，反向口 {PORT_REV}"
    ));

    let stop = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(TunnelStats::default());
    let mut threads = Vec::new();

    // ── 上行（应用 → USB）──
    {
        let link = Arc::clone(&link);
        let stop = Arc::clone(&stop);
        let stats = Arc::clone(&stats);
        let peer_sock = Arc::clone(&peer_sock);
        let rev_sock = Arc::clone(&rev_sock);
        threads.push(
            std::thread::Builder::new()
                .name("usb-tun-up".into())
                .spawn(move || {
                    let mut buf = [0u8; 2048];
                    let mut wire = Vec::with_capacity(2048);
                    while !stop.load(Ordering::Relaxed) {
                        let mut moved = 0usize;
                        for (sock, label) in
                            [(&peer_sock, SELECT_FORWARD), (&rev_sock, SELECT_REVERSE)]
                        {
                            for _ in 0..FAIR_BATCH {
                                let (len, _src) = match sock.recv_from(&mut buf) {
                                    Ok(v) => v,
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                    Err(_) => break,
                                };
                                wire.clear();
                                wire.push(label);
                                wire.extend_from_slice(&buf[..len]);
                                let mut framed = Vec::with_capacity(wire.len() + 2);
                                if !crate::usb::frame::encode_into(&wire, &mut framed) {
                                    continue;
                                }
                                if link.write(&framed, Duration::from_millis(100)).is_ok() {
                                    stats.to_usb_packets.fetch_add(1, Ordering::Relaxed);
                                    stats.to_usb_bytes.fetch_add(len as u64, Ordering::Relaxed);
                                    moved += 1;
                                } else {
                                    // 手机端尚未打开配件 FD：丢弃并让出 CPU
                                    std::thread::sleep(Duration::from_millis(5));
                                    break;
                                }
                            }
                        }
                        if moved == 0 {
                            // 空闲：1ms 让出，保证 ACK 的额外延迟不超过一个 RTP 帧
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    log("[USB] 隧道上行线程退出");
                })
                .map_err(|e| format!("启动上行线程失败: {e}"))?,
        );
    }

    // ── 下行（USB → 应用）──
    {
        let link = Arc::clone(&link);
        let stop = Arc::clone(&stop);
        let stats = Arc::clone(&stats);
        let peer_sock = Arc::clone(&peer_sock);
        let dest = loopback(app_listen_port);
        threads.push(
            std::thread::Builder::new()
                .name("usb-tun-down".into())
                .spawn(move || {
                    let mut reader = FrameReader::new();
                    // 一次 Bulk 读尽量多取：AOA 端点按 512B 包排队，64 KiB 读
                    // 能把「每 8 KiB 一次 syscall」的固定开销摊薄 8 倍；分帧器
                    // 是游标零拷贝的，批越大越省（见 frame.rs 注释）。
                    let mut buf = vec![0u8; 65536];
                    let mut last_report = std::time::Instant::now();
                    while !stop.load(Ordering::Relaxed) {
                        match link.read(&mut buf, Duration::from_millis(100)) {
                            Ok(0) => continue,
                            Ok(n) => reader.push(&buf[..n]),
                            Err(_) => {
                                if last_report.elapsed() > Duration::from_secs(5) {
                                    last_report = std::time::Instant::now();
                                    log("[USB] 隧道下行无数据（手机端 App 是否在采集？）");
                                }
                                continue;
                            }
                        }
                        while let Some(frame) = reader.next() {
                            let body = match frame {
                                Ok(b) => b,
                                Err(e) => {
                                    log(&format!("[USB] 隧道分帧错误: {e}"));
                                    continue;
                                }
                            };
                            // [selector][datagram]；body 是 reader 内部的借用切片，
                            // 下面同步 send_to 完即失效，不再额外拷一份 Datagram。
                            if body.len() < 2 {
                                continue;
                            }
                            let payload = &body[1..];
                            match peer_sock.send_to(payload, dest) {
                                Ok(n) => {
                                    stats.from_usb_packets.fetch_add(1, Ordering::Relaxed);
                                    stats.from_usb_bytes.fetch_add(n as u64, Ordering::Relaxed);
                                }
                                Err(e) => log(&format!("[USB] 投递到应用失败: {e}")),
                            }
                        }
                    }
                    log("[USB] 隧道下行线程退出");
                })
                .map_err(|e| format!("启动下行线程失败: {e}"))?,
        );
    }

    Ok(TunnelHandle {
        stop,
        stats,
        threads,
        link,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_matches_reverse_port_only() {
        assert_eq!(selector_for_dst(PORT_REV), SELECT_REVERSE);
        assert_eq!(selector_for_dst(PORT_APP), SELECT_FORWARD);
        // 应用的发往"对端端口"的控制/ACK 包必须落到手机的正向套接字
        assert_eq!(selector_for_dst(0), SELECT_FORWARD);
        assert_eq!(selector_for_dst(44044), SELECT_FORWARD);
    }

    #[test]
    fn loopback_is_v4_localhost() {
        assert_eq!(loopback(PORT_APP), format!("127.0.0.1:{PORT_APP}").parse().unwrap());
    }
}
