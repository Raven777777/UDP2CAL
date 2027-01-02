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
}

/// 表满后先清过期项；仍满则淘汰最旧条目而不是永久拒绝新源。
#[test]
fn discovery_limiter_evicts_expired_or_oldest_instead_of_locking_out_new_sources() {
    let t0 = Instant::now();
    let mut full = std::collections::HashMap::new();
    for i in 0..DISCOVERY_MAX_TRACKED_SOURCES {
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::from(i as u32 + 1));
        // 让每个源的窗口起点错开，便于确定最旧条目
        let at = t0 + Duration::from_millis(i as u64);
        assert!(allow_discovery_request(&mut full, ip, at));
    }
    let newest_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::from(
        DISCOVERY_MAX_TRACKED_SOURCES as u32 + 1,
    ));
    let t_fill = t0 + Duration::from_millis(DISCOVERY_MAX_TRACKED_SOURCES as u64);
    assert!(allow_discovery_request(&mut full, newest_ip, t_fill));
    assert_eq!(full.len(), DISCOVERY_MAX_TRACKED_SOURCES);
    assert!(full.contains_key(&newest_ip));
    // 最旧条目（i=0 的 1 号地址）被淘汰
    assert!(!full.contains_key(&std::net::IpAddr::V4(std::net::Ipv4Addr::from(1))));

    // 全部条目都已超过 TTL：新源到来时直接清空过期项，不淘汰仍新鲜的条目
    let t_late = t_fill + DISCOVERY_ENTRY_TTL + Duration::from_secs(1);
    let fresh_source = std::net::IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 9));
    assert!(allow_discovery_request(&mut full, fresh_source, t_late));
    assert_eq!(full.len(), 1, "过期条目必须被清理");
    assert!(full.contains_key(&fresh_source));

    // 已在表中的源继续按每秒 5 次工作，不受新源上限影响
    let existing = std::net::IpAddr::V4(std::net::Ipv4Addr::from(2));
    let mut small = std::collections::HashMap::new();
    let t1 = Instant::now();
    assert!(allow_discovery_request(&mut small, existing, t1));
    for _ in 1..DISCOVERY_RATE_PER_SOURCE {
        assert!(allow_discovery_request(&mut small, existing, t1));
    }
    assert!(!allow_discovery_request(&mut small, existing, t1));
    assert_eq!(small.len(), 1);
}

#[test]
fn discover_request_validation_runs_before_rate_limit() {
    let id = [7u8; protocol::DEVICE_ID_SIZE];
    let req = protocol::ControlHeader::new(protocol::TYPE_DISCOVER_REQ, 0, id);
    assert!(is_valid_discover_request(&req, &[]));
    // 类型不符 / 非空负载 / 全零设备 ID / 未知类型都必须在扣令牌前被拒绝
    let wrong_type = protocol::ControlHeader::new(protocol::TYPE_CONNECT, 0, id);
    assert!(!is_valid_discover_request(&wrong_type, &[]));
    assert!(!is_valid_discover_request(&req, &[0u8]));
    let zero_id = protocol::ControlHeader::new(
        protocol::TYPE_DISCOVER_REQ,
        0,
        [0u8; protocol::DEVICE_ID_SIZE],
    );
    assert!(!is_valid_discover_request(&zero_id, &[]));
    let unknown = protocol::ControlHeader::new(9, 0, id);
    assert!(!is_valid_discover_request(&unknown, &[]));
}

#[test]
fn peer_source_requires_unicast_nonzero_port() {
    let ok = [
        "192.0.2.10:50000",
        "127.0.0.1:44044",
        "[fe80::1%7]:50000",
        "[2001:db8::1]:1234",
    ];
    for s in ok {
        let addr: SocketAddr = s.parse().unwrap();
        assert!(is_valid_peer_source(&addr), "{s} 应视为合法单播源");
    }
    let bad = [
        "0.0.0.0:50000",
        "255.255.255.255:50000",
        "224.0.0.1:50000",
        "[::]:50000",
        "[ff02::1]:50000",
        "[::ffff:255.255.255.255]:50000",
        "[::ffff:224.0.0.1]:50000",
        "192.0.2.10:0",
    ];
    for s in bad {
        let addr: SocketAddr = s.parse().unwrap();
        assert!(!is_valid_peer_source(&addr), "{s} 必须被拒绝");
    }
}

#[test]
fn token_bucket_burst_and_refill() {
    let t0 = Instant::now();
    let mut bucket = TokenBucket::new(3, 2, t0);
    for _ in 0..3 {
        assert!(bucket.try_take(t0), "容量内必须全部放行");
    }
    assert!(!bucket.try_take(t0), "突发耗尽后拒绝");
    // 0.5 s 恢复 1 个令牌（2/s）
    assert!(bucket.try_take(t0 + Duration::from_millis(500)));
    assert!(!bucket.try_take(t0 + Duration::from_millis(500)));
    // 再等 1 s 恢复 2 个令牌
    let t1 = t0 + Duration::from_millis(1500);
    assert!(bucket.try_take(t1));
    assert!(bucket.try_take(t1));
    assert!(!bucket.try_take(t1));
    // 长时间空闲不会超过容量
    let t2 = t1 + Duration::from_secs(100);
    for _ in 0..3 {
        assert!(bucket.try_take(t2));
    }
    assert!(!bucket.try_take(t2));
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
    let peer = P2pState {
        state: DEVICE_BUSY,
        device_id: id,
        addr: Some(original),
        ..P2pState::default()
    };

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
    let _guard = crate::diag::DIAG_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 回归：restart 持锁同步 join 旧线程时（驱动挂起可达数秒），UI 停止
    // 若阻塞等锁会整窗冻结。它必须只抬高停止阈值后立即返回。
    let session = Session::for_test();
    session.with_p2p(|st| st.generation = 4);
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
    let stop_generation = session.with_p2p(|st| st.generation);
    assert_eq!(stop_generation, 5);
    assert_eq!(
        session
            .reverse
            .stop_before_generation
            .load(Ordering::Acquire),
        stop_generation,
        "拿不到 restart 锁时必须登记停止阈值，供迟到收尾线程精确回收旧代号"
    );
    // 放锁后收尾线程会取走（此处为空的）发送器并退出；阈值保留以阻止旧代号
    // restart 安装的发送器被误留。
    drop(serial);
}

#[test]
fn session_reset_clears_binding_and_bumps_jitter_epoch() {
    let _guard = crate::diag::DIAG_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let now = Instant::now();
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: [7u8; protocol::DEVICE_ID_SIZE],
            addr: Some(src),
            forward_ssrc: 0x1234,
            reverse_ssrc: 0x5678,
            reverse_port: 50001,
            last_connect: Some(now),
            generation: 9,
            reverse_config: Some(capture::OpusReverseConfig::default()),
        };
    });
    session.set_reverse_retry_at(9, now);
    let epoch = session.jitter().epoch;
    assert!(session.p2p().is_busy());

    session.reset_to_ready();

    let peer = session.p2p();
    assert!(!peer.is_busy());
    assert_eq!(peer.addr, None);
    assert_eq!(peer.forward_ssrc, 0);
    assert_eq!(peer.generation, 10, "释放绑定必须递增代号使旧任务失效");
    assert_eq!(peer.reverse_config, None);
    assert_eq!(session.reverse_retry_at_for(10), None);
    assert_eq!(session.reverse_retry_at_for(9), None);
    assert_eq!(
        session.jitter().epoch,
        epoch + 1,
        "复位必须让解码线程重建状态"
    );
    assert_eq!(
        session
            .reverse
            .stop_before_generation
            .load(Ordering::Acquire),
        10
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

/// 音频超时收尾必须是原子 Pending→DeviceFailed：初始化线程已写 Ready 时
/// 不得被覆盖回失败，否则会报 EngineError 且下次 Start 再起一个解码线程。
#[test]
fn fail_audio_if_pending_is_atomic_and_never_overwrites_ready() {
    use std::sync::Barrier;

    let session = Session::for_test();
    assert_eq!(session.audio_state(), AudioInitState::Pending);
    assert!(session.fail_audio_if_pending());
    assert_eq!(session.audio_state(), AudioInitState::DeviceFailed);
    assert!(!session.fail_audio_if_pending(), "失败态不得再次转换");

    // 模拟读取 Pending 后初始化线程抢先写入 Ready：CAS 失败，Ready 必须保留
    session.set_audio_state(AudioInitState::Ready);
    assert!(!session.fail_audio_if_pending());
    assert_eq!(session.audio_state(), AudioInitState::Ready);

    // 并发模拟：两个超时收尾同时抢 Pending，恰好一个成功且只写一次失败态
    for _ in 0..16 {
        let s = Session::for_test();
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let s = Arc::clone(&s);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    s.fail_audio_if_pending()
                })
            })
            .collect();
        let wins = handles
            .into_iter()
            .map(|h| h.join().expect("CAS 线程不得 panic"))
            .filter(|&won| won)
            .count();
        assert_eq!(wins, 1, "恰好一个线程成功完成 Pending→DeviceFailed");
        assert_eq!(s.audio_state(), AudioInitState::DeviceFailed);
    }
}

/// 音频初始化代次隔离：旧代次 worker 的状态写入被拒，新代次正常生效。
#[test]
fn audio_generation_isolates_stale_worker_state_writes() {
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    assert_eq!(session.audio_state(), AudioInitState::Pending);
    assert_eq!(session.audio_init_generation(), g1);
    assert!(session.is_audio_gen_current(g1));

    let g2 = session.begin_audio_init();
    assert_ne!(g1, g2);
    assert_eq!(session.audio_state(), AudioInitState::Pending);
    assert!(!session.is_audio_gen_current(g1));
    assert!(session.is_audio_gen_current(g2));

    assert!(!session.set_audio_state_if_gen(g1, AudioInitState::DeviceFailed));
    assert!(!session.set_audio_state_if_gen(g1, AudioInitState::Ready));
    assert_eq!(
        session.audio_state(),
        AudioInitState::Pending,
        "旧代次写入不得改变新代次 Pending"
    );

    assert!(session.set_audio_state_if_gen(g2, AudioInitState::Ready));
    assert_eq!(session.audio_state(), AudioInitState::Ready);
    assert_eq!(session.audio_init_generation(), g2);
    // 旧代次在已 Ready 的新代次上仍无效
    assert!(!session.set_audio_state_if_gen(g1, AudioInitState::DeviceFailed));
    assert_eq!(session.audio_state(), AudioInitState::Ready);
    assert!(!session.fail_audio_if_pending());
}

/// 旧 worker 超时落失败态后，新一代重新 Pending；旧代次迟到的失败/就绪写入
/// 都不得覆盖新代次（否则旧 worker 会误报新代次失败或覆盖其就绪状态）。
#[test]
fn stale_audio_worker_cannot_overwrite_new_generation() {
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    assert!(session.fail_audio_if_pending());
    assert_eq!(session.audio_state(), AudioInitState::DeviceFailed);

    let g2 = session.begin_audio_init();
    assert_eq!(session.audio_state(), AudioInitState::Pending);
    assert_eq!(session.audio_init_generation(), g2);
    assert!(!session.set_audio_state_if_gen(g1, AudioInitState::DeviceFailed));
    assert!(!session.set_audio_state_if_gen(g1, AudioInitState::Ready));
    assert_eq!(session.audio_state(), AudioInitState::Pending);

    // 当前代次仍可正常被超时收尾
    assert!(session.fail_audio_if_pending());
    assert_eq!(session.audio_state(), AudioInitState::DeviceFailed);
    assert!(!session.fail_audio_if_pending());
}

/// 代次精确 CAS：只有“该代次且 Pending”才落入 DeviceFailed；同代次再次
/// 调用、旧代次（新代次仍 Pending）、或同代次已 Ready 都返回 false 且不改状态。
#[test]
fn fail_audio_if_pending_gen_requires_exact_generation_and_pending() {
    // a) 成功一次后再次调用返回 false，状态保持 DeviceFailed
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    assert_eq!(
        session.audio_state_with_gen(),
        (g1, AudioInitState::Pending)
    );
    assert!(session.fail_audio_if_pending_gen(g1));
    assert_eq!(
        session.audio_state_with_gen(),
        (g1, AudioInitState::DeviceFailed)
    );
    assert!(!session.fail_audio_if_pending_gen(g1));

    // b) 新代次开启后对旧代次调用不得误杀新代次的 Pending
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    let g2 = session.begin_audio_init();
    assert_ne!(g1, g2);
    assert!(!session.fail_audio_if_pending_gen(g1));
    assert_eq!(
        session.audio_state_with_gen(),
        (g2, AudioInitState::Pending),
        "旧代次不得把新代次 Pending 落为 DeviceFailed"
    );

    // c) 同代次已 Ready：返回 false 且保持 Ready
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    assert!(session.set_audio_state_if_gen(g1, AudioInitState::Ready));
    assert!(!session.fail_audio_if_pending_gen(g1));
    assert_eq!(session.audio_state_with_gen(), (g1, AudioInitState::Ready));
}

/// `begin_audio_init` 在 decode_thread 锁内清空旧唤醒句柄并递增代次：
/// 新代次开启后槽位为空（空槽位 `wake_decoder` 安全无操作），旧代次 worker
/// 的晚到写入被拒，新代次写入成功。
#[test]
fn begin_audio_init_clears_stale_decode_thread_handle() {
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    let current = std::thread::current();
    assert!(session.set_decode_thread_if_gen(g1, current.clone()));
    assert!(session.decode_thread_is_set());

    let g2 = session.begin_audio_init();
    assert_ne!(g1, g2);
    assert!(
        !session.decode_thread_is_set(),
        "begin_audio_init 必须清空上一代唤醒句柄"
    );
    session.wake_decoder();
    assert!(
        !session.set_decode_thread_if_gen(g1, current.clone()),
        "旧代次 worker 不得在新代次开启后迟写旧句柄"
    );
    assert!(!session.decode_thread_is_set());

    assert!(session.set_decode_thread_if_gen(g2, current));
    assert!(session.decode_thread_is_set());
}

/// 唤醒线程句柄只允许当前代次写入：旧 worker 不得覆盖新 worker 的句柄。
#[test]
fn decode_thread_handle_only_written_by_current_audio_generation() {
    let session = Session::for_test();
    let g1 = session.begin_audio_init();
    let g2 = session.begin_audio_init();
    assert_ne!(g1, g2);

    let current = std::thread::current();
    assert!(
        !session.set_decode_thread_if_gen(g1, current.clone()),
        "旧代次 worker 不得写入唤醒句柄"
    );
    assert!(
        session
            .decode_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "旧代次被拒后槽位仍为空"
    );

    assert!(session.set_decode_thread_if_gen(g2, current.clone()));
    assert!(!session.set_decode_thread_if_gen(g1, current.clone()));

    // 即使提供一个不同线程的句柄，旧代次也无法覆盖当前代次已写入的句柄
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::spawn(move || {
        tx.send(std::thread::current()).unwrap();
    });
    let other = rx.recv().unwrap();
    spawned.join().unwrap();
    assert!(!session.set_decode_thread_if_gen(g1, other));
    let slot = session
        .decode_thread
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert_eq!(
        slot.as_ref().map(|t| t.id()),
        Some(current.id()),
        "旧代次不得覆盖新代次句柄"
    );
}

#[test]
fn reverse_retry_gate_is_stored_per_session_and_generation() {
    let a = Session::for_test();
    let b = Session::for_test();
    let now = Instant::now();
    a.set_reverse_retry_at(7, now);
    assert_eq!(a.reverse_retry_at_for(7), Some(now));
    assert_eq!(
        a.reverse_retry_at_for(8),
        None,
        "旧代号的限流不得压制新会话"
    );
    assert_eq!(b.reverse_retry_at_for(7), None);
    a.clear_reverse_retry_for(8);
    assert_eq!(a.reverse_retry_at_for(7), Some(now), "不匹配的代号不得清除");
    a.clear_reverse_retry_for(7);
    assert_eq!(a.reverse_retry_at_for(7), None);
}

#[test]
fn late_reset_cleanup_does_not_clear_newer_generation_retry_window() {
    let session = Session::for_test();
    let reset_generation = 6;
    let now = Instant::now();

    // 正常收尾只清理刚释放绑定（代号 5）的重试窗口。
    session.set_reverse_retry_at(5, now);
    session.finish_reset(reset_generation);
    assert_eq!(session.reverse_retry_at_for(5), None);

    // 模拟新会话在 reset 释放 p2p 锁后先运行并设置自己的重试窗口；
    // 迟到的旧 finish_reset 再次执行时不得无条件清除新代号状态。
    session.set_reverse_retry_at(7, now);
    session.finish_reset(reset_generation);
    assert_eq!(
        session.reverse_retry_at_for(7),
        Some(now),
        "旧 reset 收尾不得清除新会话的死线程重试窗口"
    );
}

#[test]
fn stale_stop_never_evicts_newer_generation_sender() {
    // restart 路径：无条件替换槽位
    assert!(should_stop_sender(7, None));
    // 迟到的 UI 停止（阈值 = reset 后的代号）：只回收更旧代号
    assert!(should_stop_sender(4, Some(5)));
    assert!(!should_stop_sender(5, Some(5)), "同代号不属于旧会话");
    assert!(
        !should_stop_sender(6, Some(5)),
        "新会话安装的更高代号不得被旧停止请求误杀"
    );
}

#[test]
fn reverse_restart_plan_rejects_stale_requests() {
    let current: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let peer = P2pState {
        state: DEVICE_BUSY,
        addr: Some(current),
        reverse_port: 50001,
        reverse_ssrc: 0x5678,
        generation: 5,
        ..P2pState::default()
    };
    let req = ReverseRequest {
        generation: 5,
        src: current,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 0,
    };
    assert_eq!(
        plan_reverse_restart(true, &peer, req),
        ReversePlan::Start("192.0.2.10:50001".parse().unwrap())
    );
    // 过期代号 / 已停止 / 未绑定 / 任一项参数变化都必须忽略（不得触碰发送器）
    let stale_cases = [
        (false, req),
        (
            true,
            ReverseRequest {
                generation: 4,
                ..req
            },
        ),
        (
            true,
            ReverseRequest {
                src: "192.0.2.10:50002".parse().unwrap(),
                ..req
            },
        ),
        (
            true,
            ReverseRequest {
                src: "192.0.2.11:50000".parse().unwrap(),
                ..req
            },
        ),
        (
            true,
            ReverseRequest {
                reverse_port: 50002,
                ..req
            },
        ),
        (
            true,
            ReverseRequest {
                ssrc: 0x9999,
                ..req
            },
        ),
    ];
    for (running, r) in stale_cases {
        assert_eq!(
            plan_reverse_restart(running, &peer, r),
            ReversePlan::Ignore,
            "过期请求 {r:?} 必须被忽略"
        );
    }
    let unbound = P2pState {
        addr: Some(current),
        reverse_port: 50001,
        reverse_ssrc: 0x5678,
        generation: 5,
        ..P2pState::default()
    };
    assert_eq!(
        plan_reverse_restart(true, &unbound, req),
        ReversePlan::Ignore
    );
    // 有效请求但反向关闭（ssrc=0 / 端口 0）：只停止旧发送器
    let off = P2pState {
        reverse_ssrc: 0,
        reverse_port: 0,
        ..peer
    };
    assert_eq!(
        plan_reverse_restart(
            true,
            &off,
            ReverseRequest {
                ssrc: 0,
                reverse_port: 0,
                ..req
            }
        ),
        ReversePlan::Stop
    );
    assert_eq!(
        plan_reverse_restart(
            true,
            &off,
            ReverseRequest {
                ssrc: 0x5678,
                reverse_port: 0,
                ..req
            }
        ),
        ReversePlan::Ignore,
        "参数与当前绑定不符的旧请求不得停止新状态"
    );
}

/// 真实走一遍 restart 入口：过期请求返回 Stale 且不触碰槽位；有效 Stop 返回 Stopped。
#[test]
fn restart_reverse_sender_ignores_stale_generation_without_touching_slot() {
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            addr: Some(src),
            forward_ssrc: 1,
            reverse_ssrc: 0x5678,
            reverse_port: 50001,
            last_connect: Some(Instant::now()),
            generation: 5,
            ..P2pState::default()
        };
    });
    session.set_running(true);
    // 旧代号任务：必须直接返回 Stale，不能停止当前槽位/清除当前绑定
    let stale = ReverseRequest {
        generation: 4,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 0,
    };
    assert_eq!(session.restart_reverse_sender(stale), RestartOutcome::Stale);
    let after = session.p2p();
    assert!(after.is_busy());
    assert_eq!(after.generation, 5);
    assert_eq!(after.reverse_ssrc, 0x5678);
    // 有效请求但关闭反向：只停旧发送器
    let stop = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 0,
        ssrc: 0,
        sender_dead: false,
        seq: 0,
    };
    session.with_p2p(|st| {
        st.reverse_port = 0;
        st.reverse_ssrc = 0;
    });
    assert_eq!(
        session.restart_reverse_sender(stop),
        RestartOutcome::Stopped
    );
    // 有效 Start 在测试模式下不会启动真实 WASAPI
    let start = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 0,
    };
    session.with_p2p(|st| {
        st.reverse_port = 50001;
        st.reverse_ssrc = 0x5678;
    });
    assert_eq!(
        session.restart_reverse_sender(start),
        RestartOutcome::Started
    );
    // 测试模式未安装真实发送器
    assert!(!session.reverse_sender_alive());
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
    busy_with_generation(id, addr, 1)
}

/// 构造一个已绑定会话，`reverse_config` 与默认 CONNECT 负载一致（保活不触发
/// 配置变更限流），并带上指定绑定代号。
fn busy_with_generation(
    id: [u8; protocol::DEVICE_ID_SIZE],
    addr: SocketAddr,
    generation: u64,
) -> Arc<Session> {
    let session = Session::for_test();
    session.set_running(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: id,
            addr: Some(addr),
            forward_ssrc: 0xAAAA_AAAA,
            reverse_ssrc: 0,
            reverse_port: 0,
            last_connect: Some(Instant::now()),
            generation,
            reverse_config: Some(capture::OpusReverseConfig::from(
                &protocol::ConnectPayload::default(),
            )),
        };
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
// 全局诊断状态隔离：整测试持有锁，与并发读写 diag 全局量的持锁测试互斥
#[allow(clippy::await_holding_lock)]
async fn handle_control_ready_binds_valid_connect_and_acks() {
    let _guard = crate::diag::DIAG_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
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

async fn recv_ack(client: &tokio::net::UdpSocket, ctx: &str) -> protocol::ConnectAckPayload {
    let mut buf = [0u8; 256];
    let (len, _) = tokio::time::timeout(Duration::from_millis(500), client.recv_from(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("{ctx}: 必须收到 ACK"))
        .unwrap();
    let (hdr, payload) = protocol::parse_control(&buf[..len]).unwrap();
    assert_eq!(hdr.msg_type, protocol::TYPE_CONNECT_ACK);
    protocol::ConnectAckPayload::decode(payload).unwrap()
}

#[tokio::test]
async fn handle_control_keepalive_refreshes_last_connect_without_restart() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let session = Session::for_test();
    session.set_running(true);
    let old_keepalive = Instant::now() - Duration::from_secs(2);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: peer_id,
            addr: Some(src),
            forward_ssrc: 0xAAAA_AAAA,
            reverse_ssrc: 0,
            reverse_port: 0,
            last_connect: Some(old_keepalive),
            generation: 5,
            reverse_config: Some(capture::OpusReverseConfig::from(
                &protocol::ConnectPayload::default(),
            )),
        };
    });
    let epoch = session.jitter().epoch;
    let cfg = protocol::ConnectPayload {
        forward_ssrc: 0xAAAA_AAAA,
        reverse_port: 0,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    let ack = recv_ack(&client, "保活 CONNECT").await;
    assert_eq!(ack.forward_ssrc, cfg.forward_ssrc);
    assert_eq!(ack.reverse_ssrc, 0);
    let peer = session.p2p();
    assert!(peer.is_busy());
    assert_eq!(peer.generation, 5, "保活不得递增绑定代号");
    assert!(
        peer.last_connect.unwrap() > old_keepalive,
        "保活必须刷新 last_connect"
    );
    assert_eq!(session.jitter().epoch, epoch, "保活不得重置时间线");
}

#[tokio::test]
// 全局诊断状态隔离：整测试持有锁，与并发读写 diag 全局量的持锁测试互斥
#[allow(clippy::await_holding_lock)]
async fn handle_control_forward_ssrc_change_resets_timeline_and_rotates_reverse_ssrc() {
    let _guard = crate::diag::DIAG_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let session = Session::for_test();
    session.set_running(true);
    session.set_reverse_enabled(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: peer_id,
            addr: Some(src),
            forward_ssrc: 0x1111_2222,
            reverse_ssrc: 0x1234_5678,
            reverse_port: 50000,
            last_connect: Some(Instant::now()),
            generation: 5,
            reverse_config: Some(capture::OpusReverseConfig::from(
                &protocol::ConnectPayload::default(),
            )),
        };
    });
    let epoch = session.jitter().epoch;
    let cfg = protocol::ConnectPayload {
        forward_ssrc: 0x3333_4444,
        reverse_port: 50000,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    let ack = recv_ack(&client, "forward_ssrc 变化 CONNECT").await;
    assert_eq!(ack.forward_ssrc, cfg.forward_ssrc);
    assert_ne!(ack.reverse_ssrc, 0, "启用反向且端口非零时必须生成新 SSRC");
    assert_ne!(ack.reverse_ssrc, 0x1234_5678, "新会话必须更换反向 SSRC");
    let peer = session.p2p();
    assert_eq!(peer.generation, 6);
    assert_eq!(peer.forward_ssrc, cfg.forward_ssrc);
    assert_eq!(peer.reverse_port, 50000);
    assert_eq!(peer.reverse_ssrc, ack.reverse_ssrc);
    assert_eq!(
        session.jitter().epoch,
        epoch + 1,
        "forward_ssrc 变化必须重置抖动缓冲/解码器时间线"
    );
}

#[tokio::test]
async fn handle_control_same_forward_ssrc_with_reverse_port_zero_stops_reverse() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let session = Session::for_test();
    session.set_running(true);
    session.set_reverse_enabled(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: peer_id,
            addr: Some(src),
            forward_ssrc: 0x1111_2222,
            reverse_ssrc: 0x1234_5678,
            reverse_port: 50000,
            last_connect: Some(Instant::now()),
            generation: 5,
            reverse_config: Some(capture::OpusReverseConfig::from(
                &protocol::ConnectPayload::default(),
            )),
        };
    });
    let epoch = session.jitter().epoch;
    let cfg = protocol::ConnectPayload {
        forward_ssrc: 0x1111_2222,
        reverse_port: 0,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;

    let ack = recv_ack(&client, "reverse_port=0 CONNECT").await;
    assert_eq!(ack.forward_ssrc, cfg.forward_ssrc);
    assert_eq!(ack.reverse_ssrc, 0);
    let peer = session.p2p();
    assert_eq!(peer.reverse_port, 0);
    assert_eq!(peer.reverse_ssrc, 0);
    assert_eq!(peer.generation, 6, "反向参数变化必须换代");
    assert_eq!(
        session.jitter().epoch,
        epoch,
        "同一 forward_ssrc 只改反向端口不得重置正向时间线"
    );
}

#[test]
fn peer_timeout_releases_binding_stops_reverse_and_clears_retry_state() {
    let _guard = crate::diag::DIAG_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let now = Instant::now();
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: [7u8; protocol::DEVICE_ID_SIZE],
            addr: Some(src),
            forward_ssrc: 0x1234,
            reverse_ssrc: 0x5678,
            reverse_port: 50001,
            last_connect: Some(now - Duration::from_millis(protocol::PEER_TIMEOUT_MS + 50)),
            generation: 5,
            reverse_config: Some(capture::OpusReverseConfig::default()),
        };
    });
    session.set_reverse_retry_at(5, now);
    let epoch = session.jitter().epoch;

    assert!(session.check_peer_timeout());
    let peer = session.p2p();
    assert!(!peer.is_busy());
    assert_eq!(peer.addr, None);
    assert_eq!(peer.forward_ssrc, 0);
    assert_eq!(peer.generation, 6);
    assert_eq!(session.jitter().epoch, epoch + 1);
    assert_eq!(session.reverse_retry_at_for(5), None);
    assert_eq!(session.reverse_retry_at_for(6), None);
    assert_eq!(
        session
            .reverse
            .stop_before_generation
            .load(Ordering::Acquire),
        6,
        "超时必须通知反向停止"
    );
    assert!(!session.check_peer_timeout(), "释放后再次检查应为 false");

    // 未超过 PEER_TIMEOUT_MS：不得释放、不得换代
    let fresh = Session::for_test();
    fresh.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: [7u8; protocol::DEVICE_ID_SIZE],
            addr: Some(src),
            forward_ssrc: 0x1234,
            last_connect: Some(Instant::now()),
            generation: 3,
            ..P2pState::default()
        };
    });
    assert!(!fresh.check_peer_timeout());
    assert!(fresh.p2p().is_busy());
    assert_eq!(fresh.p2p().generation, 3);
}

#[tokio::test]
async fn handle_control_drops_invalid_or_stopped_without_ack_or_state_change() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let valid_cfg = protocol::ConnectPayload {
        forward_ssrc: 0x1122_3344,
        reverse_port: 0,
        ..Default::default()
    };

    // 1) 未运行：运行开关关闭时整包丢弃
    let session = Session::for_test();
    let (hdr, payload) = connect_parts(peer_id, &valid_cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    assert_no_ack(&client, "未运行 CONNECT").await;
    assert!(!session.p2p().is_busy());
    assert_eq!(session.p2p().generation, 0);

    // 2) 运行中但设备 ID 全零
    session.set_running(true);
    let zero_id = [0u8; protocol::DEVICE_ID_SIZE];
    let packet = protocol::build_control(protocol::TYPE_CONNECT, &zero_id, &valid_cfg.encode());
    let (hdr, payload) = protocol::parse_control(&packet).unwrap();
    session.handle_control(&hdr, payload, &src, &server).await;
    assert_no_ack(&client, "全零 device_id CONNECT").await;
    assert!(!session.p2p().is_busy());
    assert_eq!(session.p2p().generation, 0);

    // 3) 运行中但负载参数非法（forward_ssrc == 0）
    let bad_cfg = protocol::ConnectPayload {
        forward_ssrc: 0,
        reverse_port: 0,
        ..Default::default()
    };
    let packet = protocol::build_control(protocol::TYPE_CONNECT, &peer_id, &bad_cfg.encode());
    let (hdr, payload) = protocol::parse_control(&packet).unwrap();
    session.handle_control(&hdr, payload, &src, &server).await;
    assert_no_ack(&client, "非法参数 CONNECT").await;
    assert!(!session.p2p().is_busy());
    assert_eq!(session.p2p().generation, 0);

    // 4) 源地址非法（广播/未指定/组播/端口 0）：不得绑定也不得回 ACK
    for bad_src in [
        "255.255.255.255:50000".parse().unwrap(),
        "0.0.0.0:50000".parse().unwrap(),
        "224.0.0.1:50000".parse().unwrap(),
        "192.0.2.10:0".parse().unwrap(),
    ] {
        let (hdr, payload) = connect_parts(peer_id, &valid_cfg);
        session
            .handle_control(&hdr, &payload, &bad_src, &server)
            .await;
    }
    assert_no_ack(&client, "非法源地址 CONNECT").await;
    assert!(!session.p2p().is_busy());
    assert_eq!(session.p2p().generation, 0);
}

#[tokio::test]
async fn handle_control_rate_limits_parameter_churn_but_allows_keepalive() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let session = busy_with_generation(peer_id, src, 5);
    let before_peer = session.p2p();
    let epoch = session.jitter().epoch;
    // 抽干令牌桶：稳定速率 2/s，测试窗口内不会恢复 1 个
    {
        let mut rate = session.connect_rate.lock().unwrap();
        let now = Instant::now();
        for _ in 0..CONNECT_CHANGE_BURST {
            assert!(rate.try_take(now));
        }
        assert!(!rate.try_take(now));
    }
    // 参数变更（forward_ssrc 变化）超限：整包丢弃、无 ACK、不改状态/时间线
    let churn = protocol::ConnectPayload {
        forward_ssrc: 0xBBBB_BBBB,
        reverse_port: 0,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &churn);
    session.handle_control(&hdr, &payload, &src, &server).await;
    assert_no_ack(&client, "限流参数变更 CONNECT").await;
    let after = session.p2p();
    assert_eq!(after.forward_ssrc, before_peer.forward_ssrc);
    assert_eq!(after.generation, before_peer.generation);
    assert_eq!(session.jitter().epoch, epoch);

    // 参数不变的保活不消耗令牌，照常刷新并 ACK
    let keepalive = protocol::ConnectPayload {
        forward_ssrc: before_peer.forward_ssrc,
        reverse_port: 0,
        ..Default::default()
    };
    let (hdr, payload) = connect_parts(peer_id, &keepalive);
    session.handle_control(&hdr, &payload, &src, &server).await;
    let ack = recv_ack(&client, "限流后保活 CONNECT").await;
    assert_eq!(ack.forward_ssrc, before_peer.forward_ssrc);
    assert_eq!(session.p2p().generation, before_peer.generation);
}

/// 绑定一个开启反向、参数与给定 CONNECT 负载一致的会话（测试模式无真实发送器）。
fn reverse_keepalive_session(
    peer_id: [u8; protocol::DEVICE_ID_SIZE],
    src: SocketAddr,
    generation: u64,
) -> (Arc<Session>, protocol::ConnectPayload) {
    let cfg = protocol::ConnectPayload {
        forward_ssrc: 0xAAAA_AAAA,
        reverse_port: 50001,
        ..Default::default()
    };
    let session = Session::for_test();
    session.set_running(true);
    session.set_reverse_enabled(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: peer_id,
            addr: Some(src),
            forward_ssrc: cfg.forward_ssrc,
            reverse_ssrc: 0x5678,
            reverse_port: cfg.reverse_port,
            last_connect: Some(Instant::now()),
            generation,
            reverse_config: Some(capture::OpusReverseConfig::from(&cfg)),
        };
    });
    (session, cfg)
}

/// 重启阻塞期间槽位被取空：1 Hz 保活不得把空槽位误判为 sender_dead 并
/// 再入队一次重启或设置重试窗口（否则会二次 stop+start 断音并破坏 2 s 限流）。
#[tokio::test]
async fn keepalive_during_in_progress_restart_does_not_reenqueue_or_set_retry() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let (session, cfg) = reverse_keepalive_session(peer_id, src, 5);
    // 模拟 worker 已取走 R1、正在阻塞重启：槽位为空但 active=Some(同绑定请求)
    let active = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 1,
    };
    session.reverse.queue.lock().unwrap().active = Some(active);
    assert!(!session.reverse_sender_alive(), "槽位此时应为空");

    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    let ack = recv_ack(&client, "重启中的 1 Hz 保活").await;
    assert_eq!(ack.reverse_ssrc, 0x5678);

    assert!(
        session.reverse.queue.lock().unwrap().pending.is_none(),
        "重启进行中的保活不得再入队 R2"
    );
    assert_eq!(
        session.reverse_retry_at_for(5),
        None,
        "空槽位是重启中间态，不得误设重试窗口"
    );
    assert_eq!(session.p2p().generation, 5, "保活不得换代");
}

/// 只要队列里还有任何更新请求（同代号/换代）或自身是死线程重试，就保留
/// 重试窗口；只有无 pending 且非死线程重试时才清除。
#[test]
fn worker_only_clears_retry_when_still_latest_request() {
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let base = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 1,
    };

    // 无 pending 且非死线程重试：允许清除 retry
    assert!(session.should_clear_reverse_retry(base));

    // 同代号 pending（更晚序号）：不得清掉它的重试窗口
    session.reverse.queue.lock().unwrap().pending = Some(ReverseRequest {
        seq: 2,
        sender_dead: true,
        ..base
    });
    assert!(!session.should_clear_reverse_retry(base));

    // 更晚的不同代号 pending：自己已非最新请求，同样不得清除
    session.reverse.queue.lock().unwrap().pending = Some(ReverseRequest {
        generation: 6,
        seq: 2,
        ..base
    });
    assert!(!session.should_clear_reverse_retry(base));

    // 死线程重试自身永不立即清除（要等活过一个 CONNECT 周期）
    session.reverse.queue.lock().unwrap().pending = None;
    assert!(!session.should_clear_reverse_retry(ReverseRequest {
        sender_dead: true,
        ..base
    }));

    // 调度入队分配单调递增序号，后到请求覆盖 pending（worker_active=true 阻止真线程）
    session.reverse.queue.lock().unwrap().worker_active = true;
    session.schedule_reverse_restart(base);
    let first = session.reverse.queue.lock().unwrap().pending.unwrap();
    session.schedule_reverse_restart(ReverseRequest {
        generation: 6,
        ..base
    });
    let second = session.reverse.queue.lock().unwrap().pending.unwrap();
    assert_eq!(first.seq, 1);
    assert_eq!(second.seq, 2);
    assert_eq!(second.generation, 6);
    let mut q = session.reverse.queue.lock().unwrap();
    q.worker_active = false;
    q.pending = None;
}

#[test]
fn reverse_restart_pending_matches_exact_binding() {
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    let req = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 1,
    };
    assert!(!session.reverse_restart_pending_for(5, src, 50001, 0x5678));
    session.reverse.queue.lock().unwrap().pending = Some(req);
    // 无 worker 的 pending 是孤立请求而不是在途重启，保活必须能重新调度
    assert!(
        !session.reverse_restart_pending_for(5, src, 50001, 0x5678),
        "pending 存在但无 worker 时不得当作在途重启压制保活"
    );
    assert!(session.reverse_restart_orphan_for(5, src, 50001, 0x5678));
    assert!(!session.reverse_restart_orphan_for(4, src, 50001, 0x5678));
    session.reverse.queue.lock().unwrap().worker_active = true;
    assert!(session.reverse_restart_pending_for(5, src, 50001, 0x5678));
    assert!(!session.reverse_restart_orphan_for(5, src, 50001, 0x5678));
    // 任一代号/地址/端口/SSRC 不一致都不算同一绑定在途重启
    assert!(!session.reverse_restart_pending_for(4, src, 50001, 0x5678));
    assert!(!session.reverse_restart_pending_for(5, src, 50002, 0x5678));
    assert!(!session.reverse_restart_pending_for(5, src, 50001, 0x9999));
    assert!(!session.reverse_restart_pending_for(
        5,
        "192.0.2.11:50000".parse().unwrap(),
        50001,
        0x5678
    ));
    let mut q = session.reverse.queue.lock().unwrap();
    q.pending = None;
    q.worker_active = false;
    q.active = Some(req);
    drop(q);
    assert!(
        session.reverse_restart_pending_for(5, src, 50001, 0x5678),
        "worker 执行中的 active 请求同样是在途重启"
    );
    session.reverse.queue.lock().unwrap().active = None;
}

/// 回归：线程创建连续失败时 pending 保留但无 worker；保活必须识别为孤立
/// 请求重新调度，而不是把 pending 当在途重启永久压制死线程/端点变更恢复。
#[tokio::test]
async fn reverse_spawn_failure_leaves_orphan_pending_for_keepalive_reschedule() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let (session, cfg) = reverse_keepalive_session(peer_id, src, 5);
    session
        .force_reverse_spawn_fail
        .store(true, Ordering::Relaxed);
    session.schedule_reverse_restart(ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 0,
    });
    {
        let q = session.reverse.queue.lock().unwrap();
        assert!(!q.worker_active, "线程创建失败后不得残留 worker_active");
        assert_eq!(q.pending.expect("最新请求应保留").seq, 1);
    }
    assert!(
        !session.reverse_restart_pending_for(5, src, 50001, 0x5678),
        "spawn 失败留下的 pending 不得被当作在途重启"
    );
    assert!(session.reverse_restart_orphan_for(5, src, 50001, 0x5678));

    // 第一次保活：无 worker 的 pending 不再压制 dead 检测，必须重新入队
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    assert_eq!(
        recv_ack(&client, "spawn 失败后首次保活").await.reverse_ssrc,
        0x5678
    );
    assert_eq!(
        session
            .reverse
            .queue
            .lock()
            .unwrap()
            .pending
            .expect("重新调度后的 pending")
            .seq,
        2,
        "保活应重新调度孤立 pending"
    );
    assert!(
        session.reverse_retry_at_for(5).is_some(),
        "死线程重试应设置限流窗口"
    );

    // 重试窗口内仍能通过 orphan 再次调度（每次保活 1 Hz 重试）
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    assert_eq!(
        recv_ack(&client, "spawn 失败后再次保活").await.reverse_ssrc,
        0x5678
    );
    assert_eq!(
        session
            .reverse
            .queue
            .lock()
            .unwrap()
            .pending
            .expect("再次调度后的 pending")
            .seq,
        3
    );

    // 解除注入：下一次保活真正启动 worker 并消费掉 pending
    session
        .force_reverse_spawn_fail
        .store(false, Ordering::Relaxed);
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    assert_eq!(
        recv_ack(&client, "worker 恢复后的保活").await.reverse_ssrc,
        0x5678
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        {
            let q = session.reverse.queue.lock().unwrap();
            if !q.worker_active && q.pending.is_none() && q.active.is_none() {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "恢复 spawn 后 worker 应消费完孤立请求并退出"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 仅测试：构造不启动真实 WASAPI 的 ReverseSender。`sleep` 为 Some 时后台
/// 线程故意忽略取消标志一段时间，用于证明 fallback 路径不会同步 stop/join。
fn fake_reverse_sender(
    sleep: Option<Duration>,
) -> (capture::ReverseSender, Arc<AtomicBool>, Arc<AtomicBool>) {
    let running = Arc::new(AtomicBool::new(true));
    let alive = Arc::new(AtomicBool::new(true));
    let handle = sleep.map(|delay| {
        let running = Arc::clone(&running);
        let alive = Arc::clone(&alive);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            running.store(false, Ordering::Release);
            alive.store(false, Ordering::Release);
        })
    });
    (
        capture::ReverseSender::from_test_parts(Arc::clone(&running), Arc::clone(&alive), handle),
        running,
        alive,
    )
}

/// worker 单次重启处理 panic 后，active/worker_active 必须归零且队列可继续处理请求。
#[test]
fn reverse_restart_worker_panic_recovers_queue_state() {
    let session = Session::for_test();
    let src: SocketAddr = "192.0.2.10:50000".parse().unwrap();
    session.set_running(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            device_id: [7u8; protocol::DEVICE_ID_SIZE],
            addr: Some(src),
            forward_ssrc: 0x1111_2222,
            reverse_ssrc: 0x5678,
            reverse_port: 50001,
            last_connect: Some(Instant::now()),
            generation: 5,
            reverse_config: Some(capture::OpusReverseConfig::default()),
        };
    });
    let req = ReverseRequest {
        generation: 5,
        src,
        reverse_port: 50001,
        ssrc: 0x5678,
        sender_dead: false,
        seq: 0,
    };
    let wait_idle = |ctx: &str| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let idle = {
                let q = session
                    .reverse
                    .queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                !q.worker_active && q.active.is_none() && q.pending.is_none()
            };
            if idle {
                break;
            }
            assert!(Instant::now() < deadline, "{ctx}: 队列未在 2 s 内恢复空闲");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    session
        .force_restart_worker_panic
        .store(true, Ordering::Relaxed);
    session.schedule_reverse_restart(req);
    wait_idle("注入 panic 后");
    assert!(
        !session.force_restart_worker_panic.load(Ordering::Relaxed),
        "注入标志必须按次消费"
    );
    let epoch_after_panic = session.reverse.restart_epoch.load(Ordering::Acquire);
    assert!(
        epoch_after_panic >= 2,
        "panic 后仍须完成 active/epoch 收尾（实际 epoch={epoch_after_panic}）"
    );

    // 再入队一次正常请求：必须被队列接受并处理完成，证明队列未卡死。
    session.schedule_reverse_restart(req);
    wait_idle("恢复后正常请求");
    assert!(
        session.reverse.restart_epoch.load(Ordering::Acquire) > epoch_after_panic,
        "恢复后的请求必须被 worker 取走处理"
    );
    assert_eq!(session.p2p().generation, 5);
}

/// `is_generation_current` 在同一 p2p 临界区内同时读取 running 与绑定状态：
/// 停止置 running=false 后，即使绑定尚未清理也必须返回 false。
#[test]
fn is_generation_current_requires_running_and_matching_generation() {
    let session = Session::for_test();
    session.set_running(true);
    session.with_p2p(|st| {
        *st = P2pState {
            state: DEVICE_BUSY,
            generation: 42,
            ..P2pState::default()
        };
    });
    assert!(session.is_generation_current(42));
    assert!(!session.is_generation_current(41), "代号不匹配必须为 false");

    session.set_running(false);
    assert!(session.p2p().is_busy(), "绑定尚未清空");
    assert!(
        !session.is_generation_current(42),
        "已停止（running=false）时即使绑定仍匹配也必须为 false"
    );
}

/// 后台 join 线程创建失败时，wait=false 的停止路径不得在调用线程同步
/// `stop()`（最长 2.5 s）；必须立即置取消标志、清空槽位并返回。
#[test]
fn stop_reverse_sender_spawn_failure_cancels_immediately_without_join() {
    let session = Session::for_test();
    let (sender, running, _alive) = fake_reverse_sender(Some(Duration::from_millis(400)));
    *session
        .reverse
        .sender
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(InstalledSender {
        sender,
        generation: 4,
    });
    session
        .force_sender_join_spawn_fail
        .store(true, Ordering::Relaxed);

    let started = Instant::now();
    session.stop_reverse_sender(5);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "join 线程创建失败时不得同步 stop/join（耗时 {:?}）",
        started.elapsed()
    );
    assert!(
        !running.load(Ordering::Acquire),
        "fallback drop 必须置取消标志"
    );
    assert!(
        session
            .reverse
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "槽位必须已取空，不再被视作活跃发送器"
    );
}

/// `spawn_stop_after_restart` 的进程内兜底：restart 锁空闲时按阈值取出旧
/// 发送器并 drop（非阻塞取消）；锁仍被持有时不动槽位，留待下次 restart。
#[test]
fn stop_after_restart_fallback_respects_restart_lock_and_threshold() {
    let session = Session::for_test();
    let (sender, running, _alive) = fake_reverse_sender(Some(Duration::from_millis(400)));
    *session
        .reverse
        .sender
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(InstalledSender {
        sender,
        generation: 4,
    });
    session
        .reverse
        .stop_before_generation
        .store(5, Ordering::Release);

    assert!(session.try_stop_after_restart());
    assert!(!running.load(Ordering::Acquire));
    assert!(
        session
            .reverse
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    );

    let (sender, running, _alive) = fake_reverse_sender(None);
    *session
        .reverse
        .sender
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(InstalledSender {
        sender,
        generation: 4,
    });
    let serial = session
        .reverse
        .restart
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert!(
        !session.try_stop_after_restart(),
        "restart 持锁时不得取走槽位，留待下次 restart"
    );
    assert!(running.load(Ordering::Acquire), "不得取消槽位里的旧发送器");
    assert!(
        session
            .reverse
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    );
    drop(serial);
}

/// 有在途重启（active 匹配当前绑定）且发送线程仍存活时，保活不得清除
/// 重试窗口；重启收尾后才允许清除。
#[tokio::test]
async fn keepalive_in_flight_restart_preserves_retry_window_until_cleared() {
    let peer_id = [7u8; protocol::DEVICE_ID_SIZE];
    let server = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let client = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
    let src = client.local_addr().unwrap();
    let (session, cfg) = reverse_keepalive_session(peer_id, src, 5);
    let (sender, _running, _alive) = fake_reverse_sender(None);
    *session
        .reverse
        .sender
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(InstalledSender {
        sender,
        generation: 5,
    });
    let now = Instant::now();
    session.set_reverse_retry_at(5, now);
    {
        let mut q = session
            .reverse
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.worker_active = true;
        q.active = Some(ReverseRequest {
            generation: 5,
            src,
            reverse_port: 50001,
            ssrc: 0x5678,
            sender_dead: false,
            seq: 1,
        });
    }

    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    let ack = recv_ack(&client, "在途重启中的保活").await;
    assert_eq!(ack.reverse_ssrc, 0x5678);
    assert_eq!(
        session.reverse_retry_at_for(5),
        Some(now),
        "有在途重启时保活不得清除重试窗口"
    );

    {
        let mut q = session
            .reverse
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.worker_active = false;
        q.active = None;
    }
    let (hdr, payload) = connect_parts(peer_id, &cfg);
    session.handle_control(&hdr, &payload, &src, &server).await;
    let _ = recv_ack(&client, "重启收尾后的保活").await;
    assert_eq!(
        session.reverse_retry_at_for(5),
        None,
        "无在途重启且发送线程存活时应清除重试窗口"
    );
}
