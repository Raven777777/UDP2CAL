package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.DatagramPacket
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class NetworkPolicyTest {

    @Test
    fun cellularOrUnsafeTransport_conservativelyHandlesVpnAndUnknown() {
        assertTrue(isCellularOrUnsafeTransport(null))
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(known = false)))
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(cellular = true)))
        assertFalse(isCellularOrUnsafeTransport(TransportFacts(wifi = true)))
        assertFalse(isCellularOrUnsafeTransport(TransportFacts(ethernet = true)))

        // VPN 底层未知：无法确认非蜂窝 → 拒绝
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(vpn = true)))
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(vpn = true, underlying = listOf(TransportFacts(known = false)))))
        // VPN 底层 Wi-Fi：安全
        assertFalse(
            isCellularOrUnsafeTransport(
                TransportFacts(vpn = true, underlying = listOf(TransportFacts(wifi = true)))
            )
        )
        // VPN 底层蜂窝 / 同时存在蜂窝：拒绝
        assertTrue(
            isCellularOrUnsafeTransport(
                TransportFacts(vpn = true, underlying = listOf(TransportFacts(cellular = true)))
            )
        )
        assertTrue(
            isCellularOrUnsafeTransport(
                TransportFacts(
                    vpn = true,
                    underlying = listOf(TransportFacts(wifi = true), TransportFacts(cellular = true)),
                )
            )
        )
    }

    @Test
    fun cellularOrUnsafeTransport_whitelistRejectsUnmodeledTransports() {
        // 白名单语义：只有 Wi-Fi / 以太网（或底层全部安全的 VPN）才安全；
        // 未建模传输（蓝牙/USB 共享、卫星等）字段全为 false 但 known=true → 必须按不安全处理。
        assertTrue(isCellularOrUnsafeTransport(TransportFacts()))
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(known = true, cellular = false)))
        // 已知 Wi-Fi 但 capabilities 同时带蜂窝：仍不安全
        assertTrue(isCellularOrUnsafeTransport(TransportFacts(wifi = true, cellular = true)))
        // VPN 底层是 Wi-Fi / 以太网 → 安全；混入未建模传输 → 不安全
        assertFalse(
            isCellularOrUnsafeTransport(
                TransportFacts(vpn = true, underlying = listOf(TransportFacts(ethernet = true)))
            )
        )
        assertFalse(
            isCellularOrUnsafeTransport(
                TransportFacts(
                    vpn = true,
                    underlying = listOf(TransportFacts(wifi = true), TransportFacts(ethernet = true)),
                )
            )
        )
        assertTrue(
            isCellularOrUnsafeTransport(
                TransportFacts(vpn = true, underlying = listOf(TransportFacts(wifi = true), TransportFacts()))
            )
        )
    }

    @Test
    fun orderWifiCandidates_isDeterministicIpv4FirstActiveThenSourceOrder() {
        // 全部有 IPv4：active 最先，其次回调上报，最后其余在线；去重且过滤非 Wi-Fi/排除项。
        val ordered = orderWifiCandidates(
            active = "A",
            fromCallback = listOf("B"),
            all = listOf("A", "B", "C", "D"),
            exclude = setOf("D"),
            hasIpv4 = { true },
            isWifi = { it != "P2P" },
        )
        assertEquals(listOf("A", "B", "C"), ordered)

        // 含 IPv4 优先于仅有 IPv6 的 active（与 candidateNetworks 口径一致）
        val ipv4First = orderWifiCandidates(
            active = "A",
            fromCallback = listOf("B"),
            all = listOf("A", "B"),
            exclude = emptySet(),
            hasIpv4 = { it == "B" },
            isWifi = { true },
        )
        assertEquals(listOf("B", "A"), ipv4First)

        // 同组内 active 仍排第一；exclude 同时作用于 active/回调/全量
        val activeFirst = orderWifiCandidates(
            active = "A",
            fromCallback = listOf("B"),
            all = listOf("A", "B"),
            exclude = emptySet(),
            hasIpv4 = { true },
            isWifi = { true },
        )
        assertEquals(listOf("A", "B"), activeFirst)
        val excluded = orderWifiCandidates(
            active = "A",
            fromCallback = listOf("B"),
            all = listOf("A", "B", "C"),
            exclude = setOf("A", "B"),
            hasIpv4 = { true },
            isWifi = { true },
        )
        assertEquals(listOf("C"), excluded)
    }

    @Test
    fun selectPreferredCandidateByHandle_prefersMatchedHandleAndFallsBack() {
        val candidates = listOf("A" to 10L, "B" to 20L, "C" to 30L)
        // 句柄命中非首个候选：必须选命中项（多 Wi-Fi 候选时不能绑回首个）
        assertEquals(
            "B",
            selectPreferredCandidateByHandle(candidates, targetHandle = 20L) { it.second }?.first,
        )
        assertEquals(
            "C",
            selectPreferredCandidateByHandle(candidates, targetHandle = 30L) { it.second }?.first,
        )
        // 未指定（0）或网络重建后句柄未命中：回退排序首个
        assertEquals(
            "A",
            selectPreferredCandidateByHandle(candidates, targetHandle = 0L) { it.second }?.first,
        )
        assertEquals(
            "A",
            selectPreferredCandidateByHandle(candidates, targetHandle = 99L) { it.second }?.first,
        )
        // 无候选返回 null（与 currentNetwork 无网络一致）
        assertNull(selectPreferredCandidateByHandle(emptyList<Pair<String, Long>>(), 20L) { it.second })
    }

    private val ipv4 = InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 1, 10))
    private val ipv6a = InetAddress.getByAddress(
        byteArrayOf(0x20, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)
    )
    private val ipv6b = InetAddress.getByAddress(
        byteArrayOf(0x20, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2)
    )

    @Test
    fun resolveHostBlocking_prefersIpv4OverIpv6() {
        assertTrue(ipv4 is Inet4Address)
        assertTrue(ipv6a is Inet6Address)
        // 双栈主机：getAllByName 先返回 IPv6 时也必须选 IPv4
        val chosen = resolveHostBlocking(
            "dual.invalid", 1000, resolver = { listOf(ipv6a, ipv4) }
        )
        assertEquals(ipv4, chosen)
        // 纯函数直接校验
        assertEquals(ipv4, selectPreferredAddress(listOf(ipv6a, ipv6b, ipv4)))
    }

    @Test
    fun resolveHostBlocking_usesIpv6OnlyWhenNoIpv4() {
        val chosen = resolveHostBlocking(
            "v6only.invalid", 1000, resolver = { listOf(ipv6a, ipv6b) }
        )
        assertEquals(ipv6a, chosen)
    }

    @Test
    fun resolveHostBlocking_emptyResultGoesThroughFailurePath() {
        assertNull(resolveHostBlocking("empty.invalid", 1000, resolver = { emptyList() }))
        assertNull(selectPreferredAddress(emptyList()))
    }

    @Test
    fun boundNetworkToPublish_onlyPublishesActuallyBoundNetwork() {
        // 绑定成功才发布网络；回退默认路由（未绑定）或本就无 Wi-Fi → null
        assertEquals("W", boundNetworkToPublish("W", forwardBound = true))
        assertNull(boundNetworkToPublish("W", forwardBound = false))
        assertNull(boundNetworkToPublish<String>(null, forwardBound = true))
        assertNull(boundNetworkToPublish<String>(null, forwardBound = false))
    }

    @Test
    fun wifiBinderCallbackPlan_registersOnlyMissingCallbacks() {
        // 两个回调都未注册：两者都注册
        assertEquals(BinderCallbackPlan(wifi = true, default = true), binderCallbackPlan(false, false))
        // Wi-Fi 已注册、默认回调注册失败后重试：只补默认回调，不重复注册 Wi-Fi
        assertEquals(BinderCallbackPlan(wifi = false, default = true), binderCallbackPlan(true, false))
        // Wi-Fi 注册失败、默认回调已存在：只补 Wi-Fi，不泄漏第二个默认回调
        assertEquals(BinderCallbackPlan(wifi = true, default = false), binderCallbackPlan(false, true))
        // 已全部注册：幂等不重复注册
        assertEquals(BinderCallbackPlan(wifi = false, default = false), binderCallbackPlan(true, true))
    }

    @Test
    fun defaultRouteUnsafeNeedsNotify_onlyOnChangeIncludingFirstBaseline() {
        // 首次（null→已知）通知一次：补救会话先建立、回调迟到/延迟送达的窗口
        assertTrue(defaultRouteUnsafeNeedsNotify(null, false))
        assertTrue(defaultRouteUnsafeNeedsNotify(null, true))
        // 结果不变：onCapabilitiesChanged 高频回调不重复通知
        assertFalse(defaultRouteUnsafeNeedsNotify(false, false))
        assertFalse(defaultRouteUnsafeNeedsNotify(true, true))
        // 安全状态变化：必须通知
        assertTrue(defaultRouteUnsafeNeedsNotify(false, true))
        assertTrue(defaultRouteUnsafeNeedsNotify(true, false))
    }

    @Test
    fun rateLimitGate_allowsFirstThenSuppressesWithinWindow() {
        val gate = RateLimitGate(1_000L)
        assertEquals(0L, gate.acquire(100L))
        assertNull(gate.acquire(200L))
        assertNull(gate.acquire(1_099L))
        // 窗口到期：放行并报告窗口内被抑制 2 次
        assertEquals(2L, gate.acquire(1_100L))
        assertNull(gate.acquire(1_101L))
    }

    @Test
    fun classifyAckReject_reportsReasonInOrder() {
        val id = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)
        assertEquals(
            AckRejectReason.SOURCE_IP,
            classifyAckReject("10.0.0.2", 44044, "10.0.0.1", 44044, id, id)
        )
        assertEquals(
            AckRejectReason.SOURCE_PORT,
            classifyAckReject("10.0.0.1", 44045, "10.0.0.1", 44044, id, id)
        )
        assertEquals(
            AckRejectReason.DEVICE_ID,
            classifyAckReject("10.0.0.1", 44044, "10.0.0.1", 44044, ByteArray(8), id)
        )
        assertEquals(
            AckRejectReason.FORWARD_SSRC,
            classifyAckReject(
                "10.0.0.1", 44044, "10.0.0.1", 44044, id, id,
                ackForwardSsrc = 0x22, expectedForwardSsrc = 0x11,
            )
        )
        assertNull(
            classifyAckReject(
                "10.0.0.1", 44044, "10.0.0.1", 44044, id, id,
                ackForwardSsrc = 0x11, expectedForwardSsrc = 0x11,
            )
        )
        // expectedDeviceId == null 时通配（与 isExpectedAckPeer 语义一致）
        assertNull(classifyAckReject("10.0.0.1", 44044, "10.0.0.1", 44044, ByteArray(0), null))
    }

    @Test
    fun senderGuard_rejectsSecondConnectWhileRunningWithoutTouchingSession() {
        val guard = SenderSessionGuard { 0L }
        val gen1 = guard.beginConnect(0x11223344, byteArrayOf(1))
        assertTrue(gen1 >= 0)
        assertTrue(guard.isRunning(gen1))

        // 已 running：拒绝重复 connect，且原会话状态保持不变
        assertEquals(-1L, guard.beginConnect(0x55667788, byteArrayOf(2)))
        assertTrue(guard.isRunning(gen1))
        assertEquals(0x11223344, guard.forwardSsrc)
        val generation = guard.generation

        // 关闭后同样拒绝复用（closeLocked 本身会递增 generation，拒绝后不再变化）
        guard.closeLocked()
        val afterCloseGen = guard.generation
        assertEquals(-1L, guard.beginConnect(0x55667788, null))
        assertEquals(afterCloseGen, guard.generation)
    }

    @Test
    fun allowUnboundSession_table() {
        // 已选中 Wi-Fi：允许（无论默认路由/恢复期）
        assertTrue(allowUnboundSession(hasWifiSelected = true, recoveringLostWifi = true, defaultRouteUnsafe = true))
        // 无 Wi-Fi：只有非恢复期且默认路由确认安全才允许
        assertTrue(allowUnboundSession(false, recoveringLostWifi = false, defaultRouteUnsafe = false))
        assertFalse(allowUnboundSession(false, recoveringLostWifi = false, defaultRouteUnsafe = true))
        assertFalse(allowUnboundSession(false, recoveringLostWifi = true, defaultRouteUnsafe = false))
        assertFalse(allowUnboundSession(false, recoveringLostWifi = true, defaultRouteUnsafe = true))
    }

    @Test
    fun allowUnboundReverseFallback_table() {
        assertTrue(allowUnboundReverseFallback(forwardBound = false, recoveringLostWifi = false, defaultRouteUnsafe = false))
        // 正向已绑定 Wi-Fi：反向必须也绑定，不能回退默认路由
        assertFalse(allowUnboundReverseFallback(forwardBound = true, recoveringLostWifi = false, defaultRouteUnsafe = false))
        assertFalse(allowUnboundReverseFallback(forwardBound = true, recoveringLostWifi = false, defaultRouteUnsafe = true))
        // 恢复期或默认路由不安全：一律拒绝
        assertFalse(allowUnboundReverseFallback(forwardBound = false, recoveringLostWifi = true, defaultRouteUnsafe = false))
        assertFalse(allowUnboundReverseFallback(forwardBound = false, recoveringLostWifi = false, defaultRouteUnsafe = true))
    }

    @Test
    fun resolveHostBlocking_successTimeoutAndFailure() {
        val loopback = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))
        val ok = resolveHostBlocking("example.invalid", 1000, resolver = { listOf(loopback) })
        assertNotNull(ok)
        assertEquals("127.0.0.1", ok?.hostAddress)

        val failed = resolveHostBlocking(
            "example.invalid", 1000,
            resolver = { throw java.net.UnknownHostException("x") }
        )
        assertNull(failed)

        val start = System.nanoTime()
        val timedOut = resolveHostBlocking("slow.invalid", timeoutMs = 50, resolver = {
            Thread.sleep(5_000)
            listOf(loopback)
        })
        val elapsedMs = (System.nanoTime() - start) / 1_000_000
        assertNull(timedOut)
        assertTrue("timeout 应立即返回，实际 ${elapsedMs}ms", elapsedMs < 1500)
    }

    @Test
    fun senderGuard_lateAckCommitAfterClose_isRejectedAndFreshnessStaysFalse() {
        val now = AtomicLong(1_000L)
        val guard = SenderSessionGuard { now.get() }
        val gen = guard.beginConnect(0x11223344, byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8))
        assertTrue(guard.commitAck(gen, 0x11223344, 0x55))
        assertTrue(guard.isAckFresh(now.get(), 3000L))
        assertEquals(0x55, guard.reverseSsrc)

        assertTrue(guard.closeLocked())
        assertFalse("重复 close 必须幂等", guard.closeLocked())

        // 滞留 ACK 线程的迟到提交必须被拒绝，不能复活连接/反向 SSRC
        assertFalse(guard.commitAck(gen, 0x11223344, 0x77))
        assertFalse(guard.isAckFresh(now.get(), 3000L))
        assertEquals(0, guard.reverseSsrc)
        assertEquals(0, guard.forwardSsrc)
        assertEquals(0L, guard.lastAckTime)
        assertFalse(guard.isRunning(gen))
        // regenerate 在关闭后不会复活状态
        assertEquals(0, guard.regenerateForwardSsrcLocked(0x22))
        assertFalse(guard.isAckFresh(now.get(), 3000L))
    }

    @Test
    fun senderGuard_commitRacingWithClose_neverReportsFreshAfterClose() {
        val now = AtomicLong(500L)
        val guard = SenderSessionGuard { now.get() }
        val gen = guard.beginConnect(7, null)
        val running = java.util.concurrent.atomic.AtomicBoolean(true)
        val commits = AtomicInteger(0)
        val worker = Thread {
            while (running.get()) {
                if (guard.commitAck(gen, 7, 9)) commits.incrementAndGet()
            }
        }
        worker.start()
        try {
            Thread.sleep(20)
            assertTrue(guard.closeLocked())
            now.set(10_000L)
            Thread.sleep(20)
        } finally {
            running.set(false)
            worker.join(2000)
        }
        assertFalse(worker.isAlive)
        assertFalse(guard.isAckFresh(10_000L, 3000L))
        assertEquals(0, guard.reverseSsrc)
        // 关闭后的任何提交都不再成功
        val before = commits.get()
        assertFalse(guard.commitAck(gen, 7, 11))
        assertEquals(before, commits.get())
    }

    @Test
    fun udpSender_concurrentCloseIsIdempotent_andRefusesSendAfterClose() {
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val threads = 8
        val start = CountDownLatch(1)
        val pool = Executors.newFixedThreadPool(threads)
        try {
            repeat(threads) {
                pool.execute {
                    start.await()
                    @Suppress("UNUSED_VARIABLE")
                    val ignored = sender.send(DatagramPacket(ByteArray(4), 4))
                    sender.close()
                }
            }
            start.countDown()
            pool.shutdown()
            assertTrue(pool.awaitTermination(10, TimeUnit.SECONDS))
        } finally {
            pool.shutdownNow()
        }
        assertTrue(sender.isClosed)
        assertFalse(sender.isAckFresh(0L))
        assertEquals(0, sender.forwardSsrc)
        assertEquals(0, sender.reverseSsrc)
        assertFalse(sender.send(DatagramPacket(ByteArray(4), 4)))
        sender.close() // 再次 close 不抛异常
    }
}
