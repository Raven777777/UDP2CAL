package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.DatagramPacket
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
        val ok = resolveHostBlocking("example.invalid", 1000, resolver = { loopback })
        assertNotNull(ok)
        assertEquals("127.0.0.1", ok?.hostAddress)

        val failed = resolveHostBlocking("example.invalid", 1000, resolver = { throw java.net.UnknownHostException("x") })
        assertNull(failed)

        val start = System.nanoTime()
        val timedOut = resolveHostBlocking("slow.invalid", timeoutMs = 50, resolver = {
            Thread.sleep(5_000)
            loopback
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
