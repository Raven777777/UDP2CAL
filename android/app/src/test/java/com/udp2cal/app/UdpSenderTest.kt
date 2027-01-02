package com.udp2cal.app

import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

class UdpSenderTest {

    private val deviceId = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)

    /** close() 唤醒阻塞 send 的回归：send 内部阻塞直到 close() 关闭 socket 才抛出。 */
    private class BlockingDatagramSocket : DatagramSocket() {
        val entered = CountDownLatch(1)
        private val released = CountDownLatch(1)

        override fun send(p: DatagramPacket) {
            entered.countDown()
            released.await(5, TimeUnit.SECONDS)
            throw SocketException("socket closed")
        }

        override fun close() {
            super.close()
            released.countDown()
        }
    }

    private fun setField(target: Any, name: String, value: Any?) {
        val f = target.javaClass.getDeclaredField(name)
        f.isAccessible = true
        f.set(target, value)
    }

    @Test
    fun close_unblocksBlockedSendAndSendReturnsFalse() {
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val fake = BlockingDatagramSocket()
        setField(sender, "socket", fake)
        setField(
            sender, "remoteAddr",
            InetSocketAddress(InetAddress.getLoopbackAddress(), 44044)
        )
        val result = AtomicReference<Boolean?>(null)
        val sendThread = Thread { result.set(sender.send(DatagramPacket(ByteArray(4), 4))) }
        sendThread.start()
        try {
            assertTrue("send 应已进入阻塞的 send()", fake.entered.await(2, TimeUnit.SECONDS))
            val closeReturned = CountDownLatch(1)
            val closeThread = Thread {
                sender.close()
                closeReturned.countDown()
            }
            closeThread.start()
            // 旧实现持 guard.lock 阻塞在 sock.send()：close() 等锁，永远走不到 socket.close()
            assertTrue("close() 不得被阻塞的 send() 卡住", closeReturned.await(2, TimeUnit.SECONDS))
            sendThread.join(2_000)
            assertFalse(sendThread.isAlive)
            assertEquals(false, result.get())
            assertTrue(sender.isClosed)
            assertFalse(sender.send(DatagramPacket(ByteArray(4), 4)))
            closeThread.join(2_000)
        } finally {
            fake.close()
            sendThread.join(2_000)
        }
    }

    @Test
    fun connect_rejectsSecondConnectWhileSessionRunning() = runBlocking {
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val guardField = UdpSender::class.java.getDeclaredField("guard").apply { isAccessible = true }
        val guard = guardField.get(sender) as SenderSessionGuard
        val gen = guard.beginConnect(0x11223344, null)
        assertTrue(gen >= 0)
        assertTrue(guard.isRunning(gen))
        try {
            // 已有活动会话：重复 connect() 必须拒绝，且原会话（gen/SSRC）不受影响
            assertFalse(sender.connect())
            assertTrue(guard.isRunning(gen))
            assertEquals(0x11223344, sender.forwardSsrc)
            assertEquals(gen, guard.generation)
        } finally {
            sender.close()
        }
        assertTrue(sender.isClosed)
    }

    @Test
    fun isExpectedAckPeer_acceptsReplyFromExpectedDevice() {
        assertTrue(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                deviceId, deviceId
            )
        )
    }

    @Test
    fun isExpectedAckPeer_rejectsAnotherDeviceAtSameEndpoint() {
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                byteArrayOf(9, 9, 9, 9, 9, 9, 9, 9), deviceId
            )
        )
    }

    @Test
    fun isExpectedAckPeer_rejectsWrongEndpointAndEmptyDeviceId() {
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.21", 44044,
                "192.168.1.20", 44044,
                deviceId, deviceId
            )
        )
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.20", 44045,
                "192.168.1.20", 44044,
                deviceId, deviceId
            )
        )
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                ByteArray(0), deviceId
            )
        )
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                byteArrayOf(1, 2, 3), deviceId
            )
        )
    }

    @Test
    fun isExpectedAckPeer_onlyNullExpectedIdIsWildcard() {
        assertTrue(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                ByteArray(0), null
            )
        )
        // 只有 null 是通配；空 ByteArray 仍要求对端 device_id 也是空
        assertFalse(
            isExpectedAckPeer(
                "192.168.1.20", 44044,
                "192.168.1.20", 44044,
                deviceId, ByteArray(0)
            )
        )
        assertFalse(
            isExpectedAckPeer(
                null, 44044,
                "192.168.1.20", 44044,
                deviceId, null
            )
        )
    }
}
