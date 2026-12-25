use super::*;
use std::time::{Duration, Instant};

#[test]
fn tail_hold_plc_must_not_peek_fec() {
    assert!(!audio::fec_peek_allowed(0, 0));
    assert!(audio::fec_peek_allowed(
        0,
        protocol::rtp::FRAME_SAMPLES as u64
    ));
}

#[test]
fn discovery_limiter_is_bounded_and_resets_per_second() {
    let mut bucket = std::collections::HashMap::new();
    let source = "192.0.2.1".parse().unwrap();
    let t0 = Instant::now();
    for _ in 0..DISCOVERY_RATE_PER_SOURCE {
        assert!(allow_discovery_request(&mut bucket, source, t0));
    }
    assert!(!allow_discovery_request(&mut bucket, source, t0));
    assert!(allow_discovery_request(
        &mut bucket,
        source,
        t0 + Duration::from_secs(1)
    ));

    let mut full = std::collections::HashMap::new();
    for i in 0..DISCOVERY_MAX_TRACKED_SOURCES {
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::from(i as u32 + 1));
        assert!(allow_discovery_request(&mut full, ip, t0));
    }
    let new_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 1));
    assert!(!allow_discovery_request(&mut full, new_ip, t0));
    assert_eq!(full.len(), DISCOVERY_MAX_TRACKED_SOURCES);
    // 已在表中的源不受新源上限影响，避免一次伪造洪泛把正常设备也锁死。
    assert!(allow_discovery_request(
        &mut full,
        std::net::IpAddr::V4(std::net::Ipv4Addr::from(1)),
        t0 + Duration::from_secs(1)
    ));
}

#[test]
fn control_header_rejects_all_zero_device_id() {
    let valid_id = [1u8; protocol::DEVICE_ID_SIZE];
    let valid = protocol::ControlHeader::new(protocol::TYPE_CONNECT, 15, valid_id);
    assert!(is_valid_control_header(&valid));

    let zero_id =
        protocol::ControlHeader::new(protocol::TYPE_CONNECT, 15, [0u8; protocol::DEVICE_ID_SIZE]);
    assert!(!is_valid_control_header(&zero_id));

    let unknown_type = protocol::ControlHeader::new(protocol::TYPE_DATA, 0, valid_id);
    assert!(!is_valid_control_header(&unknown_type));
}

#[test]
fn v3_binding_requires_exact_source_endpoint() {
    let id = [7u8; protocol::DEVICE_ID_SIZE];
    let original: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let mut peer = P2pState::default();
    peer.state = DEVICE_BUSY;
    peer.device_id = id;
    peer.addr = Some(original);

    assert!(is_bound_peer_source(&peer, id, original));
    assert!(!is_bound_peer_source(
        &peer,
        id,
        "192.0.2.11:50000".parse().unwrap()
    ));
    assert!(!is_bound_peer_source(
        &peer,
        id,
        "192.0.2.10:50001".parse().unwrap()
    ));
    assert!(!is_bound_peer_source(
        &peer,
        [8u8; protocol::DEVICE_ID_SIZE],
        original
    ));
}

#[test]
fn reverse_restart_is_immediate_when_stale_but_dead_retries_are_limited() {
    let t0 = Instant::now();
    let min = Duration::from_secs(2);

    // 地址/SSRC/端口真实变化：不受限流影响，立即重启。
    assert!(should_restart_reverse(
        true,
        true,
        Some(t0 + Duration::from_millis(100)),
        t0 + Duration::from_millis(200),
        min
    ));
    // 发送线程健康：无需重启。
    assert!(!should_restart_reverse(false, false, None, t0, min));
    // 死线程首次发现：立即重启。
    assert!(should_restart_reverse(false, true, None, t0, min));
    // 距上次重启不足 2 s：拒绝。
    assert!(!should_restart_reverse(
        false,
        true,
        Some(t0),
        t0 + Duration::from_millis(1999),
        min
    ));
    // 满 2 s：允许重试。
    assert!(should_restart_reverse(
        false,
        true,
        Some(t0),
        t0 + Duration::from_secs(2),
        min
    ));
}

#[test]
fn ui_stop_does_not_wait_for_the_restart_lock() {
    // 回归：restart 持锁同步 join 旧线程时（驱动挂起可达数秒），UI 停止
    // 若阻塞等锁会整窗冻结。它必须置停止请求后立即返回。
    let session = Session::for_test();
    let serial = session
        .reverse
        .restart
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let started = Instant::now();
    session.reset_to_ready();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "UI 停止被 restart 锁阻塞了 {:?}",
        started.elapsed()
    );
    assert!(
        session.reverse.stop_requested.load(Ordering::Acquire),
        "拿不到 restart 锁时必须置停止请求"
    );
    // 放锁后收尾线程会取走（此处为空的）发送器并退出；请求本身保留到
    // 下一次 restart 清除。
    drop(serial);
}

#[test]
fn session_reset_clears_binding_and_bumps_jitter_epoch() {
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    session.with_p2p(|st| {
        st.state = DEVICE_BUSY;
        st.device_id = [7u8; protocol::DEVICE_ID_SIZE];
        st.addr = Some(src);
        st.forward_ssrc = 0x1234;
        st.reverse_ssrc = 0x5678;
        st.reverse_port = 50001;
        st.last_connect = Some(Instant::now());
    });
    let epoch = session.jitter().epoch;
    assert!(session.p2p().is_busy());

    session.reset_to_ready();

    let peer = session.p2p();
    assert!(!peer.is_busy());
    assert_eq!(peer.addr, None);
    assert_eq!(peer.forward_ssrc, 0);
    assert_eq!(
        session.jitter().epoch,
        epoch + 1,
        "复位必须让解码线程重建状态"
    );
}

#[test]
fn session_flags_and_ports_are_instance_scoped() {
    let a = Session::for_test();
    let b = Session::for_test();
    a.set_running(true);
    a.set_reverse_enabled(true);
    a.set_listen_port(51000);
    a.set_audio_state(AudioInitState::Ready);

    assert!(a.running());
    assert!(a.reverse_enabled());
    assert_eq!(a.listen_port(), 51000);
    assert_eq!(a.audio_state(), AudioInitState::Ready);

    assert!(!b.running());
    assert!(!b.reverse_enabled());
    assert_eq!(b.listen_port(), protocol::DEFAULT_LISTEN_PORT as u32);
    assert_eq!(b.audio_state(), AudioInitState::Pending);
}

#[test]
fn reverse_retry_gate_is_stored_per_session() {
    let a = Session::for_test();
    let b = Session::for_test();
    let now = Instant::now();
    a.set_reverse_retry_at(Some(now));
    assert_eq!(a.reverse_retry_at(), Some(now));
    assert_eq!(b.reverse_retry_at(), None);
}

#[test]
fn reverse_restart_is_rejected_after_stop_or_parameter_change() {
    // 回归：restart 在 spawn_blocking 里排队，期间可能已停止/释放绑定/换参数。
    // 旧任务拿到 restart 锁后不得再安装 ReverseSender。
    let addr: SocketAddr = "192.0.2.10:50001".parse().unwrap();
    let mut peer = P2pState::default();
    peer.state = DEVICE_BUSY;
    peer.addr = Some("192.0.2.10:50000".parse().unwrap());
    peer.reverse_port = 50001;
    peer.reverse_ssrc = 0x5678;

    assert!(should_start_reverse(true, &peer, addr, 0x5678));
    // 已停止（reset_to_ready 后 running=false）：参数一致也不能启动
    assert!(!should_start_reverse(false, &peer, addr, 0x5678));
    // 旧任务：SSRC / 端口 / IP 任一不匹配都不得覆盖当前绑定
    assert!(!should_start_reverse(true, &peer, addr, 0x9999));
    assert!(!should_start_reverse(
        true,
        &peer,
        "192.0.2.10:50002".parse().unwrap(),
        0x5678
    ));
    assert!(!should_start_reverse(
        true,
        &peer,
        "192.0.2.11:50001".parse().unwrap(),
        0x5678
    ));
    // 反向关闭（ssrc=0）不启动
    assert!(!should_start_reverse(true, &peer, addr, 0));
    // 未绑定
    let idle: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let mut unbound = P2pState::default();
    unbound.addr = Some(idle);
    unbound.reverse_port = 50001;
    unbound.reverse_ssrc = 0x5678;
    assert!(!should_start_reverse(true, &unbound, addr, 0x5678));
}

#[test]
fn reverse_target_preserves_ipv6_scope_id() {
    let src = SocketAddr::V6(std::net::SocketAddrV6::new(
        "fe80::1".parse().unwrap(),
        50000,
        0,
        7,
    ));
    match reverse_target(&src, 50001) {
        SocketAddr::V6(v6) => {
            assert_eq!(v6.port(), 50001);
            assert_eq!(v6.scope_id(), 7, "link-local 目标必须保留 scope_id");
        }
        SocketAddr::V4(_) => panic!("IPv6 源必须生成 IPv6 目标"),
    }
    let v4: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    assert_eq!(
        reverse_target(&v4, 50001),
        "192.0.2.10:50001".parse().unwrap()
    );
}

/// 构造一条 CONNECT 数据报并返回解析后的头与负载，供 `handle_control` 直接调用。
fn connect_parts(
    device_id: [u8; protocol::DEVICE_ID_SIZE],
    cfg: &protocol::ConnectPayload,
) -> (protocol::ControlHeader, Vec<u8>) {
    assert!(cfg.validate().is_ok(), "测试 CONNECT 负载必须合法");
    let packet = protocol::build_control(protocol::TYPE_CONNECT, &device_id, &cfg.encode());
    let (hdr, payload) = protocol::parse_control(&packet).expect("合法 CONNECT 数据报");
    (hdr, payload.to_vec())
}

fn busy_with(id: [u8; protocol::DEVICE_ID_SIZE], addr: SocketAddr) -> Arc<Session> {
    let session = Session::for_test();
    session.set_running(true);
    session.with_p2p(|st| {
        st.state = DEVICE_BUSY;
        st.device_id = id;
        st.addr = Some(addr);
        st.forward_ssrc = 0xAAAA_AAAA;
        st.reverse_ssrc = 0;
        st.reverse_port = 0;
        st.last_connect = Some(Instant::now());
    });
    session
}

async fn assert_no_ack(client: &tokio::net::UdpSocket, ctx: &str) {
    let mut buf = [0u8; 256];
    if let Ok(got) =
        tokio::time::timeout(Duration::from_millis(100), client.recv_from(&mut buf)).await
    {
        panic!("{ctx}: 不应收到任何应答，实际 {got:?}");
    }
}

#[tokio::test]
async fn handle_control_ready_binds_valid_connect_and_acks() {
    let session = Session::for_test();
    session.set_running(true);
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let cfg = protocol::ConnectPayload {
        // 关闭反向，避免触发真实音频设备初始化
        reverse_port: 0,
        forward_ssrc: 0x1122_3344,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    let mut buf = [0u8; 256];
    let (len, _) = tokio::time::timeout(Duration::from_millis(500), client.recv_from(&mut buf))
        .await
        .expect("Ready 下的合法 CONNECT 必须立即 ACK")
        .unwrap();
    let (ack_hdr, ack_payload) = protocol::parse_control(&buf[..len]).unwrap();
    assert_eq!(ack_hdr.msg_type, protocol::TYPE_CONNECT_ACK);
    assert_eq!(ack_hdr.device_id, session.device_id());
    let ack = protocol::ConnectAckPayload::decode(ack_payload).unwrap();
    assert_eq!(ack.forward_ssrc, cfg.forward_ssrc);
    assert_eq!(ack.reverse_ssrc, 0);
    assert_eq!(ack.payload_type, protocol::OPUS_PAYLOAD_TYPE);
    assert_eq!(ack.frame_ms, protocol::OPUS_FRAME_MS);

    let peer = session.p2p();
    assert!(peer.is_busy());
    assert_eq!(peer.device_id, peer_id);
    assert_eq!(peer.addr, Some(src));
    assert_eq!(peer.forward_ssrc, cfg.forward_ssrc);
    assert_eq!(peer.reverse_port, 0);
}

#[tokio::test]
async fn handle_control_busy_ignores_other_device_without_touching_state() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let other_id = [8u8; protocol::DEVICE_ID_SIZE];
    let original_addr: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let session = busy_with(peer_id, original_addr);
    let before_peer = session.p2p();
    let before_cfg = session.reverse_shared.config_for_test();
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    // 参数与当前配置明显不同：若未被占用门禁拦截，会改写 reverse_shared
    let cfg = protocol::ConnectPayload {
        reverse_port: 0,
        forward_ssrc: 0x5566_7788,
        complexity: 3,
        signal: 2,
        bitrate_kbps: 128,
        opus_flags: protocol::OPUS_FLAG_VBR | protocol::OPUS_FLAG_DTX,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(other_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    assert_no_ack(&client, "Busy 异设备 CONNECT").await;
    let after_peer = session.p2p();
    assert!(after_peer.is_busy());
    assert_eq!(after_peer.device_id, before_peer.device_id);
    assert_eq!(after_peer.addr, before_peer.addr);
    assert_eq!(after_peer.forward_ssrc, before_peer.forward_ssrc);
    assert_eq!(after_peer.reverse_ssrc, before_peer.reverse_ssrc);
    assert_eq!(after_peer.reverse_port, before_peer.reverse_port);
    assert_eq!(after_peer.last_connect, before_peer.last_connect);
    assert_eq!(session.reverse_shared.config_for_test(), before_cfg);
}

#[tokio::test]
async fn handle_control_busy_rejects_same_device_from_new_endpoint() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let original = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let original_addr = original.local_addr().unwrap();
    let session = busy_with(peer_id, original_addr);
    let before_peer = session.p2p();
    let before_cfg = session.reverse_shared.config_for_test();
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    // 同 device_id，但源端口不同（未认证的端点迁移）
    let migrated = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = migrated.local_addr().unwrap();
    assert_ne!(src, original_addr);
    let cfg = protocol::ConnectPayload {
        reverse_port: 0,
        forward_ssrc: 0x5566_7788,
        complexity: 3,
        signal: 2,
        bitrate_kbps: 128,
        opus_flags: protocol::OPUS_FLAG_VBR | protocol::OPUS_FLAG_DTX,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    assert_no_ack(&migrated, "Busy 同设备新端点 CONNECT").await;
    assert_no_ack(&original, "原端点不应收到 ACK").await;
    let after_peer = session.p2p();
    assert!(after_peer.is_busy());
    assert_eq!(after_peer.device_id, before_peer.device_id);
    assert_eq!(after_peer.addr, before_peer.addr);
    assert_eq!(after_peer.forward_ssrc, before_peer.forward_ssrc);
    assert_eq!(after_peer.reverse_ssrc, before_peer.reverse_ssrc);
    assert_eq!(after_peer.reverse_port, before_peer.reverse_port);
    assert_eq!(after_peer.last_connect, before_peer.last_connect);
    assert_eq!(session.reverse_shared.config_for_test(), before_cfg);
}
