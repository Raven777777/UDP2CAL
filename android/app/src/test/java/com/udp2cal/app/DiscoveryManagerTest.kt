package com.udp2cal.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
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

