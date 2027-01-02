package com.udp2cal.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class DiscoveryManagerTest {

    @Test
    fun hexStringToByteArray_parsesStoredDeviceId() {
        assertArrayEquals(
            byteArrayOf(0x00, 0x11, 0xaa.toByte(), 0xff.toByte()),
            DiscoveryManager.hexStringToByteArray("0011aaff")
        )
        assertArrayEquals(
            byteArrayOf(0xde.toByte(), 0xad.toByte(), 0xbe.toByte(), 0xef.toByte()),
            DiscoveryManager.hexStringToByteArray("DEADBEEF")
        )
    }

    @Test
    fun hexStringToByteArray_emptyAndOddLength() {
        assertArrayEquals(ByteArray(0), DiscoveryManager.hexStringToByteArray(""))
        // 奇数长度没有完整字节，读取 s[i+1] 越界，调用方会回退到新生成 id
        assertThrows(StringIndexOutOfBoundsException::class.java) {
            DiscoveryManager.hexStringToByteArray("abc")
        }
    }

    @Test
    fun parseStoredDeviceId_rejectsAllZeroAndWrongLength() {
        // 全零 ID 会被 Windows 静默丢弃：必须当成"未保存"重新生成
        assertNull(DiscoveryManager.parseStoredDeviceId("0000000000000000"))
        assertNull(DiscoveryManager.parseStoredDeviceId("00112233445566"))
        assertNull(DiscoveryManager.parseStoredDeviceId("001122334455667788"))
        // 非十六进制字符不能拼成垃圾字节后当成有效 ID，否则会永久拒绝真实 ACK
        assertNull(DiscoveryManager.parseStoredDeviceId("00112233445566gg"))
        assertNull(DiscoveryManager.parseStoredDeviceId("GGGGGGGGGGGGGGGG"))
        assertArrayEquals(
            byteArrayOf(0, 0, 0, 0, 0, 0, 0, 1),
            DiscoveryManager.parseStoredDeviceId("0000000000000001")
        )
    }

    @Test
    fun isValidDeviceId_usesSameRuleAsStoredParser() {
        assertTrue(DiscoveryManager.isValidDeviceId(byteArrayOf(0, 0, 0, 0, 0, 0, 0, 1)))
        assertTrue(DiscoveryManager.isValidDeviceId(ByteArray(8) { 1 }))
        assertFalse(DiscoveryManager.isValidDeviceId(ByteArray(8))) // 全零
        assertFalse(DiscoveryManager.isValidDeviceId(ByteArray(7) { 1 }))
        assertFalse(DiscoveryManager.isValidDeviceId(ByteArray(9) { 1 }))
    }

    @Test
    fun discoverReply_requiresSpecPortAndNonZeroDeviceId() {
        val valid = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)
        assertTrue(DiscoveryManager.isAcceptableDiscoverReply(44043, valid))
        // 规范 §5.6：回复源端口为 44043
        assertFalse(DiscoveryManager.isAcceptableDiscoverReply(44044, valid))
        assertFalse(DiscoveryManager.isAcceptableDiscoverReply(12345, valid))
        // 全零 device_id 会让 ACK device_id 校验退化成通配，必须拒绝
        assertFalse(DiscoveryManager.isAcceptableDiscoverReply(44043, ByteArray(8)))
        assertFalse(DiscoveryManager.isAcceptableDiscoverReply(44043, ByteArray(0)))
    }

    @Test
    fun directedBroadcastV4_computesSubnetBroadcast() {
        assertArrayEquals(
            byteArrayOf(192.toByte(), 168.toByte(), 1, 255.toByte()),
            DiscoveryManager.directedBroadcastV4(
                byteArrayOf(192.toByte(), 168.toByte(), 1, 10),
                24,
            )
        )
        assertArrayEquals(
            byteArrayOf(169.toByte(), 254.toByte(), 255.toByte(), 255.toByte()),
            DiscoveryManager.directedBroadcastV4(
                byteArrayOf(169.toByte(), 254.toByte(), 80, 169.toByte()),
                16,
            )
        )
        assertArrayEquals(
            byteArrayOf(10, 0, 0, 7),
            DiscoveryManager.directedBroadcastV4(byteArrayOf(10, 0, 0, 5), 30)
        )
    }

    @Test
    fun directedBroadcastV4_rejectsPointToPointAndInvalidInputs() {
        val addr = byteArrayOf(192.toByte(), 168.toByte(), 1, 10)
        assertNull(DiscoveryManager.directedBroadcastV4(addr, 0))
        assertNull(DiscoveryManager.directedBroadcastV4(addr, 31))
        assertNull(DiscoveryManager.directedBroadcastV4(addr, 32))
        assertNull(DiscoveryManager.directedBroadcastV4(addr, -1))
        assertNull(DiscoveryManager.directedBroadcastV4(byteArrayOf(1, 2, 3), 24))
        assertNull(DiscoveryManager.directedBroadcastV4(ByteArray(16), 24))
        // 主机位全 1 的异常地址：广播等于自身，跳过
        assertNull(
            DiscoveryManager.directedBroadcastV4(
                byteArrayOf(192.toByte(), 168.toByte(), 1, 255.toByte()),
                24,
            )
        )
    }

    @Test
    fun mergeDiscoveryTargets_keepsLimitedBroadcastFirstAndDeduplicates() {
        val limited = InetAddress.getByName("255.255.255.255")
        val directed1 = InetAddress.getByName("192.168.1.255")
        val directed2 = InetAddress.getByName("10.0.0.255")
        val merged = DiscoveryManager.mergeDiscoveryTargets(
            limited,
            listOf(limited, directed1, directed2, directed1),
        )
        assertEquals(listOf(limited, directed1, directed2), merged)
    }

    @Test
    fun getOrCreateDeviceId_firstConcurrentCallersGetSamePersistedId() {
        val fake = FakeSharedPreferences()
        Prefs.bindForTest(fake)
        val threads = 16
        val start = CountDownLatch(1)
        val pool = Executors.newFixedThreadPool(threads)
        val results = java.util.concurrent.ConcurrentLinkedQueue<ByteArray>()
        try {
            repeat(threads) {
                pool.execute {
                    start.await()
                    results.add(DiscoveryManager.getOrCreateDeviceId())
                }
            }
            start.countDown()
            pool.shutdown()
            assertTrue(pool.awaitTermination(10, TimeUnit.SECONDS))
        } finally {
            pool.shutdownNow()
        }
        val ids = results.toList()
        assertEquals(threads, ids.size)
        val first = ids.first()
        assertTrue(DiscoveryManager.isValidDeviceId(first))
        for (id in ids) assertArrayEquals(first, id)
        assertEquals(Udp2CalProtocol.deviceIdToString(first), Prefs.deviceId)
    }

    private fun result(
        ip: String = "192.168.1.20",
        port: Int = 44044,
        id: Byte = 1,
        name: String = "PC",
        handle: Long = 0L,
    ) = DiscoveryManager.DiscoverResult(
        ip, port, ByteArray(8) { if (it == 7) id else 1 }, name, handle,
    )

    @Test
    fun dedupeAndSortResults_dedupesByDeviceIdAndSortsStably() {
        val firstA = result(ip = "192.168.1.20", port = 44044, id = 1, name = "beta-pc", handle = 10L)
        // 同 deviceId 的另一网卡/候选网络回复：保留最先到达的那条
        val dupA = result(ip = "10.0.0.20", port = 44045, id = 1, name = "beta-pc", handle = 20L)
        val b = result(ip = "192.168.1.30", port = 44044, id = 2, name = "Alpha-pc")
        val c = result(ip = "192.168.1.10", port = 44044, id = 3, name = "alpha-pc")

        val sorted = DiscoveryManager.dedupeAndSortResults(listOf(firstA, dupA, b, c))
        assertEquals(3, sorted.size)
        // 名称忽略大小写同序（"Alpha-pc"/"alpha-pc"）再按 ip 排序，最后才是 "beta-pc"
        assertEquals(listOf("192.168.1.10", "192.168.1.30", "192.168.1.20"), sorted.map { it.ip })
        assertEquals(10L, sorted.last().networkHandle)
        // 结果不含重复 deviceId
        assertEquals(3, sorted.map { it.deviceId.toList() }.distinct().size)
    }

    @Test
    fun shouldAttemptUnboundDiscoveryFallback_requiresNoCandidateSentAndSafeDefaultRoute() {
        assertFalse(shouldAttemptUnboundDiscoveryFallback(anyCandidateSent = true, defaultRouteUnsafe = false))
        assertFalse(shouldAttemptUnboundDiscoveryFallback(anyCandidateSent = true, defaultRouteUnsafe = true))
        assertFalse(shouldAttemptUnboundDiscoveryFallback(anyCandidateSent = false, defaultRouteUnsafe = true))
        assertTrue(shouldAttemptUnboundDiscoveryFallback(anyCandidateSent = false, defaultRouteUnsafe = false))
    }

    @Test
    fun discoveryWarnRateLimit_suppressesWithinWindowAndReportsCount() {
        val gate = RateLimitGate(DISCOVERY_WARN_LOG_INTERVAL_MS)
        assertEquals("warn", rateLimitedLogMessage(gate, 1_000L, "warn"))
        assertNull(rateLimitedLogMessage(gate, 2_000L, "warn"))
        assertNull(rateLimitedLogMessage(gate, 60_999L, "warn"))
        assertEquals(
            "warn（窗口内另抑制 2 次）",
            rateLimitedLogMessage(gate, 61_000L, "warn"),
        )
        assertNull(rateLimitedLogMessage(gate, 61_001L, "warn"))
    }

    @Test
    fun getOrCreateDeviceId_regeneratesCorruptedAllZeroStoredId() {
        val fake = FakeSharedPreferences()
        Prefs.bindForTest(fake)
        fake.putRaw("device_id", "0000000000000000")
        val id = DiscoveryManager.getOrCreateDeviceId()
        assertNotNull(id)
        assertTrue(DiscoveryManager.isValidDeviceId(id))
        assertEquals(Udp2CalProtocol.deviceIdToString(id), Prefs.deviceId)
    }
}

