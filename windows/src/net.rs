//! 网络层：发现/广播状态机与 UDP 接收流。

use crate::app::{Message, StatusInfo};
use crate::diag::{AUDIO_LEVEL_DB, RTP_RX_DROPPED, RTP_RX_PACKETS};
use crate::i18n;
use crate::logf;
use crate::protocol;
use crate::session::{self, AudioInitState, RTP_IDLE_RESET_MS, Session};
use iced::futures::SinkExt;
use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinSock::{
    AF_INET, CMSGHDR, IN_PKTINFO, IP_PKTINFO, IP_UNICAST_IF, IPPROTO_IP,
    LPWSAOVERLAPPED_COMPLETION_ROUTINE, SIO_GET_EXTENSION_FUNCTION_POINTER, SOCKADDR, SOCKADDR_IN,
    SOCKET, WSABUF, WSAGetLastError, WSAID_WSARECVMSG, WSAIoctl, WSAMSG, setsockopt,
};
use windows::Win32::System::IO::OVERLAPPED;

// ══════════════════════════════════════════════
// 广播状态机 (独立线程)
// ══════════════════════════════════════════════
// 历史实现：Ready 时每 1 秒从临时端口向 255.255.255.255:44043 广播 DISCOVER_REPLY。
// 现状核实（Android `DiscoveryManager`）：手机端只用临时 socket 广播
// DISCOVER_REQ，并等待同一 socket 上的**单播**回复；没有任何接收方监听 44043，
// 该周期广播既无人接收、源端口也不符合规范（应为 44043），属于空转/资源浪费。

/// UDP 最大数据报长度（含 IPv6 最大负载 65527 + 余量）。
///
/// 接收缓冲必须覆盖最大 UDP 数据报：固定 2048（发现监听 1500）会让任何局域
/// 网主机发一个 >缓冲 的数据报触发 `WSAEMSGSIZE`，进而把接收循环打瘫。
const MAX_UDP_DATAGRAM: usize = 65_535;

/// `WSARecvMsg` 扩展函数签名（MSWSock.h）：注意没有 `lpFlags` 参数，共 5 个。
type WsaRecvMsgFn = unsafe extern "system" fn(
    s: SOCKET,
    lpmsg: *mut WSAMSG,
    lpnumberofbytesrecvd: *mut u32,
    lpoverlapped: *mut OVERLAPPED,
    lpcompletionroutine: LPWSAOVERLAPPED_COMPLETION_ROUTINE,
) -> i32;

/// 控制缓冲区按 8 字节对齐，满足 x64 上 WSACMSGHDR/IN_PKTINFO 的对齐要求。
#[repr(C, align(8))]
struct AlignedControlMsg([u8; 128]);

/// 源地址缓冲（`SOCKADDR_STORAGE` 足够容纳 IPv4/IPv6，这里只解析 IPv4）。
#[repr(C, align(8))]
struct AlignedSockAddr([u8; 128]);

fn wsa_last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { WSAGetLastError().0 })
}

fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

/// `WSA_CMSGDATA_ALIGN(sizeof(WSACMSGHDR))`：Windows 用 `MAX_NATURAL_ALIGNMENT`
/// （x64 为 8，x86 为 4）对控制消息头做数据对齐。
fn cmsg_data_offset() -> usize {
    align_up(std::mem::size_of::<CMSGHDR>(), std::mem::size_of::<usize>())
}

/// 从 `WSARecvMsg` 返回的控制数据中取 `IP_PKTINFO.ipi_ifindex`。
///
/// 拆成纯函数便于单测：跳过不相关的 cmsg，遇到截断/非法长度立即停止，
/// 不得越界读。返回的索引为 0 表示内核未给出有效网卡。
fn parse_pktinfo_ifindex(control: &[u8]) -> Option<u32> {
    let data_off = cmsg_data_offset();
    let step_align = std::mem::align_of::<CMSGHDR>();
    let mut off = 0usize;
    while off + std::mem::size_of::<CMSGHDR>() <= control.len() {
        let hdr = unsafe { std::ptr::read_unaligned(control.as_ptr().add(off) as *const CMSGHDR) };
        if hdr.cmsg_len < data_off || off.saturating_add(hdr.cmsg_len) > control.len() {
            break;
        }
        if hdr.cmsg_level == IPPROTO_IP.0
            && hdr.cmsg_type == IP_PKTINFO
            && hdr.cmsg_len >= data_off + std::mem::size_of::<IN_PKTINFO>()
        {
            let pkt = unsafe {
                std::ptr::read_unaligned(control.as_ptr().add(off + data_off) as *const IN_PKTINFO)
            };
            if pkt.ipi_ifindex != 0 {
                return Some(pkt.ipi_ifindex);
            }
        }
        let next = off.saturating_add(align_up(hdr.cmsg_len, step_align));
        if next <= off {
            break;
        }
        off = next;
    }
    None
}

/// 解析 `WSARecvMsg` 填回的 IPv4 源地址。非法族/长度不足返回 None。
fn parse_ipv4_source(storage: &[u8]) -> Option<SocketAddr> {
    if storage.len() < std::mem::size_of::<SOCKADDR_IN>() {
        return None;
    }
    let sa = unsafe { std::ptr::read_unaligned(storage.as_ptr() as *const SOCKADDR_IN) };
    if sa.sin_family != AF_INET {
        return None;
    }
    let port = u16::from_be(sa.sin_port);
    let addr = unsafe { sa.sin_addr.S_un.S_addr };
    // S_addr 按网络字节序存放：数值的本地字节序内存表示即点分十进制顺序。
    let ip = Ipv4Addr::from(addr.to_ne_bytes());
    Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
}

/// 发现监听 socket 的薄封装。
///
/// 历史实现直接 `send_to(src)` 由系统路由表选出口：多网卡、虚拟网卡、全局 TUN
/// 下回复可能被路由到错误的网卡或带错误源地址。这里在接收侧开启 `IP_PKTINFO`
/// 记录请求到达的网卡索引，回复时用 `IP_UNICAST_IF` 把出口钉回同一网卡，源地址
/// 由系统从该网卡选择。任何一步失败都回退到原始收发行为，不影响发现可用性。
struct DiscoverySocket {
    socket: UdpSocket,
    /// 通过 `WSAIoctl(SIO_GET_EXTENSION_FUNCTION_POINTER)` 取得的 `WSARecvMsg`。
    recv_msg: Option<WsaRecvMsgFn>,
    /// 当前已应用的 `IP_UNICAST_IF`（None 表示未指定/已复位）。
    applied_unicast_if: Option<u32>,
    pin_failed_logged: bool,
}

impl DiscoverySocket {
    fn new(socket: UdpSocket) -> Self {
        let mut this = Self {
            socket,
            recv_msg: None,
            applied_unicast_if: None,
            pin_failed_logged: false,
        };
        this.enable_pktinfo();
        this
    }

    fn raw_socket(&self) -> SOCKET {
        SOCKET(self.socket.as_raw_socket() as usize)
    }

    fn enable_pktinfo(&mut self) {
        let raw = self.raw_socket();
        let enable: i32 = 1;
        let optval = unsafe {
            std::slice::from_raw_parts(
                &enable as *const i32 as *const u8,
                std::mem::size_of::<i32>(),
            )
        };
        let rc = unsafe { setsockopt(raw, IPPROTO_IP.0, IP_PKTINFO, Some(optval)) };
        if rc != 0 {
            logf!(
                "[Discovery] 开启 IP_PKTINFO 失败（{}），回退系统路由回复",
                wsa_last_error()
            );
            return;
        }
        let mut func: Option<WsaRecvMsgFn> = None;
        let guid = WSAID_WSARECVMSG;
        let mut bytes_returned = 0u32;
        let rc = unsafe {
            WSAIoctl(
                raw,
                SIO_GET_EXTENSION_FUNCTION_POINTER,
                Some(&guid as *const _ as *const c_void),
                std::mem::size_of_val(&guid) as u32,
                Some(&mut func as *mut _ as *mut c_void),
                std::mem::size_of::<Option<WsaRecvMsgFn>>() as u32,
                &mut bytes_returned,
                None,
                None,
            )
        };
        if rc != 0 {
            logf!(
                "[Discovery] 获取 WSARecvMsg 失败（{}），回退系统路由回复",
                wsa_last_error()
            );
            return;
        }
        match func {
            Some(f) => {
                self.recv_msg = Some(f);
                logf!("[Discovery] 已启用 IP_PKTINFO，按请求到达网卡回复");
            }
            None => logf!("[Discovery] WSARecvMsg 地址为空，回退系统路由回复"),
        }
    }

    /// 接收一个数据报：返回（长度, 源地址, 到达网卡索引）。
    fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, Option<u32>)> {
        let Some(recv_msg) = self.recv_msg else {
            return self.socket.recv_from(buf).map(|(n, src)| (n, src, None));
        };
        let mut data_buf = WSABUF {
            len: buf.len().min(u32::MAX as usize) as u32,
            buf: windows::core::PSTR(buf.as_mut_ptr()),
        };
        let mut src_storage = AlignedSockAddr([0u8; 128]);
        let mut control = AlignedControlMsg([0u8; 128]);
        let mut msg = WSAMSG {
            name: src_storage.0.as_mut_ptr() as *mut SOCKADDR,
            namelen: src_storage.0.len() as i32,
            lpBuffers: std::ptr::addr_of_mut!(data_buf),
            dwBufferCount: 1,
            Control: WSABUF {
                len: control.0.len() as u32,
                buf: windows::core::PSTR(control.0.as_mut_ptr()),
            },
            dwFlags: 0,
        };
        let mut received = 0u32;
        let rc = unsafe {
            recv_msg(
                self.raw_socket(),
                &mut msg,
                &mut received,
                std::ptr::null_mut(),
                None,
            )
        };
        if rc != 0 {
            return Err(wsa_last_error());
        }
        let src_len = (msg.namelen.max(0) as usize).min(src_storage.0.len());
        let src = parse_ipv4_source(&src_storage.0[..src_len])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "无效的源地址"))?;
        let control_len = (msg.Control.len as usize).min(control.0.len());
        let ifindex = parse_pktinfo_ifindex(&control.0[..control_len]);
        Ok((received as usize, src, ifindex))
    }

    /// 设置/复位出口网卡。`IP_UNICAST_IF` 取值按网络字节序。
    fn apply_unicast_if(&mut self, ifindex: Option<u32>) -> bool {
        if self.applied_unicast_if == ifindex {
            return true;
        }
        let value = ifindex.map(u32::to_be).unwrap_or(0);
        let rc = unsafe {
            setsockopt(
                self.raw_socket(),
                IPPROTO_IP.0,
                IP_UNICAST_IF,
                Some(&value.to_ne_bytes()),
            )
        };
        if rc != 0 {
            if !self.pin_failed_logged {
                self.pin_failed_logged = true;
                logf!(
                    "[Discovery] 设置 IP_UNICAST_IF 失败（{}），回退系统路由回复",
                    wsa_last_error()
                );
            }
            return false;
        }
        self.applied_unicast_if = ifindex;
        true
    }

    /// 发送回复：优先钉在请求到达的网卡上；设置失败或发送失败时回退默认路由。
    fn send_to_pinned(
        &mut self,
        buf: &[u8],
        dest: SocketAddr,
        ifindex: Option<u32>,
    ) -> io::Result<usize> {
        if let Some(idx) = ifindex {
            self.apply_unicast_if(Some(idx));
        } else if self.applied_unicast_if.is_some() {
            self.apply_unicast_if(None);
        }
        match self.socket.send_to(buf, dest) {
            Ok(n) => Ok(n),
            Err(e) if self.applied_unicast_if.is_some() => {
                let _ = self.apply_unicast_if(None);
                self.socket.send_to(buf, dest).or(Err(e))
            }
            Err(e) => Err(e),
        }
    }
}

/// 编码并发送 DISCOVER_REPLY（发现服务使用）。
fn send_discover_reply(
    socket: &mut DiscoverySocket,
    buf: &mut [u8],
    device_id: &[u8; protocol::DEVICE_ID_SIZE],
    reply: &protocol::DiscoverReply,
    dest: SocketAddr,
    ifindex: Option<u32>,
) {
    let payload = reply.encode();
    if let Some(total) =
        protocol::build_control_to(buf, 0, protocol::TYPE_DISCOVER_REPLY, device_id, &payload)
    {
        let _ = socket.send_to_pinned(&buf[..total], dest, ifindex);
    }
}

// ══════════════════════════════════════════════
// 发现服务 (独立线程)
// ══════════════════════════════════════════════
pub(crate) fn start_broadcast_listener(session: Arc<Session>) {
    std::thread::spawn(move || {
        // 发现端口可能被短暂占用（旧实例退出、系统服务重启）。绑定失败
        // 就返回会让 Android 永远发现不了本机，而 UI 只会显示“等待连接”。
        // 每 5 s 重试，直到成功。
        let socket = loop {
            match std::net::UdpSocket::bind(("0.0.0.0", protocol::DISCOVER_PORT)) {
                Ok(s) => break s,
                Err(e) => {
                    logf!("[Discovery] 绑定广播端口失败: {}（5 s 后重试）", e);
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        };
        let mut discovery = DiscoverySocket::new(socket);
        let mut buf = vec![0u8; MAX_UDP_DATAGRAM];
        let my_id = session.device_id();
        // 同上：设备名只分配一次，端口按请求实时读取。
        let mut reply = protocol::DiscoverReply {
            listen_port: 0,
            device_name: session.device_name().to_string(),
        };
        // 简单令牌桶：同一源 IP 每秒最多应答 MAX_PER_SEC 次。
        // 发现请求 15B、应答 ~15B+主机名，无限制时可被用于 UDP 反射放大。
        // 表满时的清理/淘汰在 `allow_discovery_request` 内部惰性完成。
        let mut bucket: std::collections::HashMap<std::net::IpAddr, (u32, Instant)> =
            std::collections::HashMap::new();
        // 与源无关的全进程回复上限：伪造大量源地址也无法把本机变成高倍放大器。
        let mut global_replies = session::TokenBucket::new(
            session::DISCOVERY_GLOBAL_REPLIES_PER_SEC,
            session::DISCOVERY_GLOBAL_REPLIES_PER_SEC,
            Instant::now(),
        );
        loop {
            let recv = discovery.recv_from(&mut buf);
            let (amt, src, arrived_ifindex) = match recv {
                Ok(v) => v,
                Err(e) => {
                    // 与主接收循环同口径：截断类/中断不睡，其余短暂退避并限频记录，
                    // 避免错误路径变成 CPU 忙等。
                    let kind = classify_udp_recv_error(&e);
                    if let Some(delay) = kind.backoff() {
                        std::thread::sleep(delay);
                    }
                    if session.should_log_control_reject() {
                        logf!("[Discovery] recv_from 失败（{kind:?}）：{e}");
                    }
                    continue;
                }
            };
            let now = Instant::now();
            // 非法源（广播/组播/未指定/端口 0）不解析、不回复、不扣令牌。
            if !session::is_valid_peer_source(&src) {
                continue;
            }
            let Some((hdr, payload)) = protocol::parse_control(&buf[..amt]) else {
                continue;
            };
            // 必须**先**完成类型/负载/设备 ID 校验再消耗限流令牌：
            // 否则任意垃圾包就能烧掉某源 IP 的配额，让合法手机发现不了本机。
            if !session::is_valid_discover_request(&hdr, payload) {
                continue;
            }
            // Busy / 未启动一律不回（也不占配额）
            if !session.running() || session.p2p().is_busy() {
                continue;
            }
            if !session::allow_discovery_request(&mut bucket, src.ip(), now) {
                continue;
            }
            if !global_replies.try_take(now) {
                continue;
            }
            reply.listen_port = session.listen_port() as u16;
            send_discover_reply(
                &mut discovery,
                &mut buf,
                &my_id,
                &reply,
                src,
                arrived_ifindex,
            );
        }
    });
}

/// UDP 接收错误分类。
///
/// Windows 上 socket 会把上一次 send_to 收到的 ICMP 端口不可达回灌成
/// `WSAECONNRESET`；这类错误需要短退避以免 100% CPU 忙等。但
/// `WSAEMSGSIZE`（数据报超过接收缓冲被截断）以及中断类错误不应睡眠——
/// 历史上所有错误统一睡 10 ms，局域网主机发一个大于缓冲的包就能每包拖慢
/// 接收循环 10 ms。接收缓冲已增大到最大 UDP 数据报，此处仍按错误码分类兜底。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UdpRecvErrorKind {
    /// 数据报被截断（WSAEMSGSIZE）：丢弃该包直接继续，不退避。
    Truncated,
    /// 系统调用被信号/中断打断：直接重试。
    Interrupted,
    /// 连接重置类临时错误（WSAECONNRESET / ICMP 端口不可达）：短退避。
    ConnectionReset,
    /// 其它错误：较长退避，避免错误路径忙等。
    Other,
}

impl UdpRecvErrorKind {
    fn backoff(self) -> Option<Duration> {
        match self {
            Self::Truncated | Self::Interrupted => None,
            Self::ConnectionReset => Some(Duration::from_millis(10)),
            Self::Other => Some(Duration::from_millis(50)),
        }
    }
}

const WSAEMSGSIZE: i32 = 10040;
const WSAECONNRESET: i32 = 10054;

fn classify_udp_recv_error(e: &std::io::Error) -> UdpRecvErrorKind {
    if e.raw_os_error() == Some(WSAEMSGSIZE) {
        return UdpRecvErrorKind::Truncated;
    }
    if e.raw_os_error() == Some(WSAECONNRESET)
        || matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        )
    {
        return UdpRecvErrorKind::ConnectionReset;
    }
    if e.kind() == std::io::ErrorKind::Interrupted {
        return UdpRecvErrorKind::Interrupted;
    }
    UdpRecvErrorKind::Other
}

/// 音频初始化状态 →（错误文案 key，必要时落盘的状态）。
///
/// 3 s 等待后仍是 `Pending` 说明初始化线程卡在设备打开等路径；必须显式
/// 落为 `DeviceFailed`，否则应用层“重建音频”只在 DecoderFailed/DeviceFailed
/// 时触发，下次 Start 永远不会重新初始化，表现为永久超时。
fn audio_state_outcome(
    state: AudioInitState,
) -> Result<(), (&'static str, Option<AudioInitState>)> {
    match state {
        AudioInitState::Ready => Ok(()),
        AudioInitState::DecoderFailed => Err(("engine.decoder_failed", None)),
        AudioInitState::DeviceFailed => Err(("engine.device_failed", None)),
        AudioInitState::Pending => {
            Err(("engine.audio_timeout", Some(AudioInitState::DeviceFailed)))
        }
    }
}

/// 等待结束后按最新状态决定接收流去留。
///
/// 返回 `Some(key)` 表示应发送 `EngineError`（并结束接收流）；`None` 表示
/// 音频已就绪，继续接收循环。3 s 仍 `Pending` 时用原子 CAS 落为
/// `DeviceFailed`：读取与写入之间初始化线程可能已写入 `Ready`，无条件
/// 覆盖会把就绪状态改回失败——触发 EngineError 且下次 Start 再起一个解码
/// 线程，形成两个解码线程。CAS 失败说明状态已被改写，按最新状态重新判定
/// （`Ready` 必须继续运行，不得报错结束）。
fn settle_audio_state(session: &Session) -> Option<&'static str> {
    loop {
        match audio_state_outcome(session.audio_state()) {
            Ok(()) => return None,
            Err((key, Some(_))) => {
                if session.fail_audio_if_pending() {
                    logf!("[Net] 音频初始化超时，已置为 DeviceFailed 以便下次启动重建");
                    return Some(key);
                }
                // CAS 失败：初始化线程已写入新状态（Ready/失败/重新 Pending），
                // 回到循环顶部按最新状态处理，绝不覆盖。
            }
            Err((key, None)) => return Some(key),
        }
    }
}

/// 解码线程只在包被接纳或发生空闲重同步时唤醒；被丢弃的 RTP 不唤醒。
fn should_wake_decoder(accepted: bool, reset: bool) -> bool {
    accepted || reset
}

/// `iced::Subscription::run_with` 要求数据可 `Hash`，但 `Session` 本身不实现
/// `Hash`（它含锁与线程句柄，也没有值语义）。这里用 `Arc` 的指针身份参与
/// 哈希：同一会话 + 同一监听地址构成一个订阅标识，重启 iced 时不会误复用。
pub(crate) struct ReceiverKey {
    pub(crate) session: Arc<Session>,
    pub(crate) listen_ip: String,
    pub(crate) listen_port: u32,
}

impl std::hash::Hash for ReceiverKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.listen_ip.hash(state);
        self.listen_port.hash(state);
        (Arc::as_ptr(&self.session) as usize).hash(state);
    }
}

/// 空闲计时只由**被接受**的 RTP 包刷新。
///
/// 被丢弃的包（如发送端重启后同 SSRC 的向后时间戳）若也刷新，`RTP_IDLE_RESET_MS`
/// 的 1 s 窗口永远不会到期，时间线就无法通过 reset 自愈。
fn rtp_activity_at(last: Option<Instant>, accepted: bool, now: Instant) -> Option<Instant> {
    if accepted { Some(now) } else { last }
}

///
/// `+ use<>` 让返回的 opaque 类型不捕获入参生命周期——否则它无法强制转换成
/// `for<'a> fn(&'a ReceiverKey) -> _`（流本身只持有 `Arc` 与 `String` 的所有权）。
pub(crate) fn receiver_stream(
    key: &ReceiverKey,
) -> impl iced::futures::Stream<Item = Message> + use<> {
    udp_receiver_stream(
        Arc::clone(&key.session),
        key.listen_ip.clone(),
        key.listen_port,
    )
}

/// 展示用监听地址：IP 用 `SocketAddr` 格式化（IPv6 自动带方括号，如 `[::1]:44044`），
/// 主机名（如 `localhost`）则保持 `host:port`。
///
/// 仅用于 `engine.listen_failed` 错误提示；实际 bind 仍使用 `(host, port)` 元组。
fn format_listen_addr(host: &str, port: u32) -> String {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => std::net::SocketAddr::new(ip, port as u16).to_string(),
        Err(_) => format!("{host}:{port}"),
    }
}

pub(crate) fn udp_receiver_stream(
    session: Arc<Session>,
    listen_ip: String,
    listen_port: u32,
) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        64,
        move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let bind_addr = format_listen_addr(&listen_ip, listen_port);
            // 用 `(host, port)` 元组解析，而不是把上面那个字符串拿去做 bind：
            // `ToSocketAddrs` 对 IPv4/IPv6/主机名三种形态都正确，`bind_addr`
            // 只用于报错展示（IPv6 经 SocketAddr 格式化带方括号）。
            // 端口已是 1..=65535（config::load 归一 + UI 校验），`as u16` 安全。
            let socket =
                match tokio::net::UdpSocket::bind((listen_ip.as_str(), listen_port as u16)).await {
                    Ok(s) => s,
                    Err(e) => {
                        // 先拼成 String 再 await：带 `&dyn Display` 的临时值跨 await
                        // 会让整个接收流不再是 Send。
                        let message = i18n::tf(
                            "engine.listen_failed",
                            &[("addr", &bind_addr), ("kind", &e.kind())],
                        );
                        let _ = output.send(Message::EngineError(message)).await;
                        return;
                    }
                };

            // 接收缓冲（借鉴 Sunshine 的 socket 调优）：把内核接收队列放大到
            // 1 MiB。Windows 默认只有 64 KiB 量级，Wi-Fi 一次漫游/重传退避就
            // 可能把突发直接丢掉；这里放大的是**内核队列**而不是应用层积压
            // ——循环每轮立即 recv，队列只用来吸收空口级突发，不引入延迟。
            const RECV_BUFFER_BYTES: usize = 1 << 20;
            if let Err(e) = socket2::SockRef::from(&socket).set_recv_buffer_size(RECV_BUFFER_BYTES)
            {
                logf!("[Net] 接收缓冲设置失败（{e}），继续使用系统默认值");
            }

            // 等待音频初始化完成（最多 3 秒；冷启动时音频服务可能较慢）
            let mut retries = 60;
            while session.audio_state() == AudioInitState::Pending && retries > 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                retries -= 1;
            }

            if let Some(key) = settle_audio_state(&session) {
                let _ = output.send(Message::EngineError(i18n::t(key))).await;
                return;
            }

            session.reset_to_ready();
            session.wake_decoder();

            // 覆盖最大 UDP 数据报，避免局域网大包触发 WSAEMSGSIZE。
            let mut buf = vec![0u8; MAX_UDP_DATAGRAM];
            let mut last_stats = Instant::now();
            let mut last_liveness = Instant::now();
            let mut byte_count: u64 = 0;
            // 最近一次被 JitterBuffer 接纳的 RTP 包到达时刻（空闲恢复判据，见 RTP_IDLE_RESET_MS）
            let mut last_rtp_at: Option<Instant> = None;

            loop {
                // 控制面保活检查必须**与流量无关**地周期性执行（规范 6.4：保活只看
                // 控制面，不得用"是否收到 RTP"判断连接存活）。历史实现把它放在
                // recv 超时分支里：只要 RTP 持续到达，检查就永不执行，绑定永不释放。
                if last_liveness.elapsed() >= Duration::from_millis(100) {
                    last_liveness = Instant::now();
                    if session.check_peer_timeout() {
                        // Disconnected 每次断连只发一次（check_peer_timeout 触发
                        // reset_to_ready 后续 tick 直接 false），不能无脑丢：先试
                        // 非阻塞投递，通道真满（UI 落后 ≥64 条）才阻塞等待。
                        if let Err(e) = output.try_send(Message::Disconnected) {
                            // 该消息一次性不能丢：满了才阻塞等待；UI 已退出时
                            // send 立刻报错被忽略
                            let _ = output.send(e.into_inner()).await;
                        }
                    }
                }

                // 超时上限同时受 100 ms 保活检查与 500 ms 周期统计约束：
                // 否则空闲时 200 ms 轮询会让统计实际拖到 600 ms（3 轮）才推送。
                let liveness_due_in =
                    Duration::from_millis(100).saturating_sub(last_liveness.elapsed());
                let stats_due_in = Duration::from_millis(500).saturating_sub(last_stats.elapsed());
                let recv_wait = Duration::from_millis(200)
                    .min(liveness_due_in.max(Duration::from_millis(1)))
                    .min(stats_due_in.max(Duration::from_millis(1)));
                let recv = tokio::time::timeout(recv_wait, socket.recv_from(&mut buf)).await;
                let mut backoff = None;
                match recv {
                    Ok(Ok((len, src))) => match protocol::demux(&buf[..len]) {
                        protocol::Datagram::Control(data) => {
                            if let Some((hdr, payload)) = protocol::parse_control(data) {
                                session.handle_control(&hdr, payload, &src, &socket).await;
                            }
                        }
                        protocol::Datagram::Rtp(data) => {
                            process_rtp_datagram(
                                &session,
                                data,
                                src,
                                &mut last_rtp_at,
                                &mut byte_count,
                            );
                        }
                        protocol::Datagram::Drop => {
                            RTP_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
                        }
                    },
                    Ok(Err(e)) => {
                        // 按错误码分类：WSAEMSGSIZE/中断直接继续不睡眠，只有连接
                        // 重置类临时错误才短退避，避免错误路径变成忙等或被单个
                        // 大包/ICMP 回灌拖垮接收循环。
                        let kind = classify_udp_recv_error(&e);
                        if session.should_log_control_reject() {
                            logf!("[UDP] recv_from 失败（{kind:?}）：{e}");
                        }
                        backoff = kind.backoff();
                    }
                    // 超时：下一轮继续做保活检查与周期统计
                    Err(_) => {}
                }
                if let Some(delay) = backoff {
                    tokio::time::sleep(delay).await;
                }

                // 周期统计/StatusUpdate 必须在**所有**路径末尾执行（超时、错误、
                // 控制包、丢弃 RTP、无绑定等）；否则无 RTP 或仅有丢弃包时 UI
                // 码率/电平会永久停在旧值。
                if last_stats.elapsed() > Duration::from_millis(500) {
                    let elapsed = last_stats.elapsed().as_secs_f32();
                    let kbps = (byte_count * 8) as f32 / elapsed / 1000.0;
                    let level_db = f32::from_bits(AUDIO_LEVEL_DB.load(Ordering::Relaxed));
                    // 半秒统计窗口结束：窗口字节数无条件归零（没有 RTP 时下个窗口
                    // 从 0 重新累计，DTX 静音也走这里；包计数不需要单独保存，
                    // 全局的 RTP_RX_PACKETS 已经在统计同一件事）。
                    byte_count = 0;
                    last_stats = Instant::now();
                    // 每 500 ms 重发：满了丢本条，下一条自然补上，不倒灌接收任务
                    let _ = output.try_send(Message::StatusUpdate(StatusInfo {
                        bitrate_kbps: kbps,
                        level_db,
                    }));
                }
            }
        },
    )
}

/// 处理一条通过 demux 的 RTP 数据报：校验绑定/SSRC、按空闲判据重置缓冲、
/// 插入抖动缓冲并更新统计。丢弃路径不唤醒解码线程（避免高 pps 无效包持续
/// 唤醒实时线程）；仅被接纳的包或真正发生空闲重同步时唤醒。
fn process_rtp_datagram(
    session: &Session,
    data: &[u8],
    src: std::net::SocketAddr,
    last_rtp_at: &mut Option<Instant>,
    byte_count: &mut u64,
) {
    let peer = session.p2p();
    // 未绑定 / 源地址不符：一律丢弃（含绑定前后的迟到包）
    if !peer.is_busy() || peer.addr != Some(src) {
        RTP_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let Ok(pkt) = protocol::rtp::parse(data) else {
        RTP_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if pkt.ssrc != peer.forward_ssrc {
        RTP_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // 网络线程只插入，不解码、不阻塞等待播放
    // 空闲恢复：长时间无包后，本地播放头可能已越过发送端时间线，
    // 只有恢复包确实落后时才 reset（否则恢复包会被当 late 丢弃）。
    // DTX 静音期发送端仍推进媒体时间戳，准时恢复包必须正常插入。
    let idle_too_long = (*last_rtp_at)
        .map(|at| at.elapsed().as_millis() > RTP_IDLE_RESET_MS as u128)
        .unwrap_or(false);
    let mut reset = false;
    let accepted = {
        let mut jb = session.jitter();
        if idle_too_long {
            reset = jb.reset_if_behind(&pkt);
        }
        jb.insert(&pkt) != protocol::rtp::InsertResult::Dropped
    };
    if reset {
        logf!(
            "[RTP] 空闲超过 {}ms，已重置抖动缓冲并按首包重新起播",
            RTP_IDLE_RESET_MS
        );
    }
    *last_rtp_at = rtp_activity_at(*last_rtp_at, accepted, Instant::now());
    if accepted {
        *byte_count += data.len() as u64;
        RTP_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
    }
    if should_wake_decoder(accepted, reset) {
        session.wake_decoder();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_UDP_DATAGRAM, UdpRecvErrorKind, audio_state_outcome, classify_udp_recv_error,
        cmsg_data_offset, format_listen_addr, parse_ipv4_source, parse_pktinfo_ifindex,
        rtp_activity_at, settle_audio_state, should_wake_decoder,
    };
    use crate::session::{AudioInitState, DISCOVERY_GLOBAL_REPLIES_PER_SEC, Session, TokenBucket};
    use std::io;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::time::{Duration, Instant};
    use windows::Win32::Networking::WinSock::{
        AF_INET, CMSGHDR, IN_ADDR, IN_ADDR_0, IN_PKTINFO, IP_PKTINFO, IPPROTO_IP, SOCKADDR_IN,
    };

    #[test]
    fn only_accepted_rtp_updates_idle_timestamp() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_millis(500);

        assert_eq!(rtp_activity_at(None, false, t0), None);
        assert_eq!(rtp_activity_at(Some(t0), false, later), Some(t0));
        assert_eq!(rtp_activity_at(None, true, t0), Some(t0));
        assert_eq!(rtp_activity_at(Some(t0), true, later), Some(later));
    }

    #[test]
    fn udp_recv_errors_are_classified_by_cause() {
        // WSAEMSGSIZE（截断）：不退避，直接丢包继续
        let truncated = io::Error::from_raw_os_error(10040);
        assert_eq!(
            classify_udp_recv_error(&truncated),
            UdpRecvErrorKind::Truncated
        );
        assert_eq!(UdpRecvErrorKind::Truncated.backoff(), None);

        // WSAECONNRESET（ICMP 端口不可达回灌）：短退避，不能忙等
        let reset = io::Error::from_raw_os_error(10054);
        assert_eq!(
            classify_udp_recv_error(&reset),
            UdpRecvErrorKind::ConnectionReset
        );
        assert_eq!(
            UdpRecvErrorKind::ConnectionReset.backoff(),
            Some(Duration::from_millis(10))
        );
        let kind_reset = io::Error::new(io::ErrorKind::ConnectionReset, "reset");
        assert_eq!(
            classify_udp_recv_error(&kind_reset),
            UdpRecvErrorKind::ConnectionReset
        );

        // 中断：直接重试
        let interrupted = io::Error::new(io::ErrorKind::Interrupted, "eintr");
        assert_eq!(
            classify_udp_recv_error(&interrupted),
            UdpRecvErrorKind::Interrupted
        );
        assert_eq!(UdpRecvErrorKind::Interrupted.backoff(), None);

        // 其它错误：有界退避（防忙等）且不同于重置类
        let other = io::Error::other("unexpected");
        assert_eq!(classify_udp_recv_error(&other), UdpRecvErrorKind::Other);
        assert_eq!(
            UdpRecvErrorKind::Other.backoff(),
            Some(Duration::from_millis(50))
        );

        // 接收缓冲必须覆盖最大 UDP 数据报（65507/65527）
        const { assert!(MAX_UDP_DATAGRAM >= 65_507) };
    }

    #[test]
    fn audio_timeout_transitions_to_device_failed_for_retry() {
        assert_eq!(audio_state_outcome(AudioInitState::Ready), Ok(()));
        assert_eq!(
            audio_state_outcome(AudioInitState::Pending),
            Err(("engine.audio_timeout", Some(AudioInitState::DeviceFailed))),
            "3 s 超时后必须落为 DeviceFailed，应用层下次 Start 才会重建"
        );
        assert_eq!(
            audio_state_outcome(AudioInitState::DecoderFailed),
            Err(("engine.decoder_failed", None))
        );
        assert_eq!(
            audio_state_outcome(AudioInitState::DeviceFailed),
            Err(("engine.device_failed", None))
        );
    }

    /// 超时收尾必须原子 Pending→DeviceFailed：初始化线程已写 Ready 时
    /// 不得被覆盖回失败（否则报 EngineError 且下次 Start 多起一个解码线程）。
    #[test]
    fn audio_timeout_cas_keeps_ready_and_only_fails_pending() {
        let session = Session::for_test();
        assert_eq!(session.audio_state(), AudioInitState::Pending);
        assert_eq!(settle_audio_state(&session), Some("engine.audio_timeout"));
        assert_eq!(session.audio_state(), AudioInitState::DeviceFailed);
        // DeviceFailed 再次结算直接报错，不再改写状态
        assert_eq!(settle_audio_state(&session), Some("engine.device_failed"));
        assert_eq!(session.audio_state(), AudioInitState::DeviceFailed);

        // 模拟读取 Pending 后初始化线程抢先写入 Ready：CAS 失败，继续运行
        session.set_audio_state(AudioInitState::Ready);
        assert!(!session.fail_audio_if_pending());
        assert_eq!(settle_audio_state(&session), None);
        assert_eq!(
            session.audio_state(),
            AudioInitState::Ready,
            "Ready 不得被超时收尾覆盖回 DeviceFailed"
        );

        // 解码器初始化失败：保持失败态并报对应错误
        session.set_audio_state(AudioInitState::DecoderFailed);
        assert_eq!(settle_audio_state(&session), Some("engine.decoder_failed"));
        assert_eq!(session.audio_state(), AudioInitState::DecoderFailed);
    }

    #[test]
    fn decoder_is_woken_only_for_accepted_or_reset_rtp() {
        assert!(!should_wake_decoder(false, false));
        assert!(should_wake_decoder(true, false));
        assert!(should_wake_decoder(false, true));
        assert!(should_wake_decoder(true, true));
    }

    #[test]
    fn listen_addr_formats_ipv6_with_brackets() {
        assert_eq!(format_listen_addr("0.0.0.0", 44044), "0.0.0.0:44044");
        assert_eq!(format_listen_addr("127.0.0.1", 44044), "127.0.0.1:44044");
        assert_eq!(format_listen_addr("::1", 44044), "[::1]:44044");
        assert_eq!(
            format_listen_addr("2001:db8::1", 44043),
            "[2001:db8::1]:44043"
        );
        assert_eq!(
            format_listen_addr("localhost", 44044),
            "localhost:44044",
            "主机名保留 host:port 展示"
        );
    }

    #[test]
    fn global_discovery_reply_budget_is_bounded_and_refills() {
        let t0 = Instant::now();
        let mut budget = TokenBucket::new(
            DISCOVERY_GLOBAL_REPLIES_PER_SEC,
            DISCOVERY_GLOBAL_REPLIES_PER_SEC,
            t0,
        );
        for _ in 0..DISCOVERY_GLOBAL_REPLIES_PER_SEC {
            assert!(budget.try_take(t0));
        }
        assert!(!budget.try_take(t0), "全局回复上限必须挡住超出部分");
        assert!(budget.try_take(t0 + Duration::from_secs(1)));
    }

    fn write_pktinfo_cmsg(buf: &mut [u8], off: usize, ifindex: u32) -> usize {
        let data_off = cmsg_data_offset();
        let hdr = CMSGHDR {
            cmsg_len: data_off + std::mem::size_of::<IN_PKTINFO>(),
            cmsg_level: IPPROTO_IP.0,
            cmsg_type: IP_PKTINFO,
        };
        let pkt = IN_PKTINFO {
            ipi_addr: IN_ADDR::default(),
            ipi_ifindex: ifindex,
        };
        unsafe {
            std::ptr::write_unaligned(buf.as_mut_ptr().add(off) as *mut CMSGHDR, hdr);
            std::ptr::write_unaligned(buf.as_mut_ptr().add(off + data_off) as *mut IN_PKTINFO, pkt);
        }
        off + hdr.cmsg_len
    }

    /// IP_PKTINFO 控制消息解析：正常取到网卡索引；截断/非法长度不越界。
    #[test]
    fn pktinfo_cmsg_extracts_arrival_ifindex() {
        let mut control = [0u8; 64];
        let used = write_pktinfo_cmsg(&mut control, 0, 17);
        assert_eq!(parse_pktinfo_ifindex(&control[..used]), Some(17));

        // 空/截断/长度不足都不应返回索引，也不能 panic
        assert_eq!(parse_pktinfo_ifindex(&[]), None);
        assert_eq!(parse_pktinfo_ifindex(&control[..used - 1]), None);
        assert_eq!(parse_pktinfo_ifindex(&control[..8]), None);

        // ifindex=0 视为内核未提供
        let mut zero = [0u8; 64];
        let used = write_pktinfo_cmsg(&mut zero, 0, 0);
        assert_eq!(parse_pktinfo_ifindex(&zero[..used]), None);
    }

    /// 源地址解析：端口/地址字节序正确，非 IPv4 族拒绝。
    #[test]
    fn sockaddr_in_source_parses_port_and_address() {
        let sa = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 12345u16.to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes([192, 168, 1, 9]),
                },
            },
            sin_zero: [0; 8],
        };
        let mut bytes = [0u8; std::mem::size_of::<SOCKADDR_IN>()];
        unsafe {
            std::ptr::write_unaligned(bytes.as_mut_ptr() as *mut SOCKADDR_IN, sa);
        }
        assert_eq!(
            parse_ipv4_source(&bytes),
            Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::new(192, 168, 1, 9),
                12345
            )))
        );
        assert_eq!(parse_ipv4_source(&bytes[..4]), None);
        let mut wrong_family = bytes;
        wrong_family[0] = 23;
        wrong_family[1] = 0;
        assert_eq!(parse_ipv4_source(&wrong_family), None);
    }
}
