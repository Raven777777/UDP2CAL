package com.udp2cal.app

import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import com.udp2cal.app.native.ProtocolNative
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 协议层 JVM 单元测试（v3）。
 *
 * 覆盖三类易错点：
 *   1. 控制头/RTP 头的字节级正确性（与 Rust 端共用同一组向量）
 *   2. 抖动缓冲的时序（乱序、重复、迟到、缺口、重同步、回绕）
 *   3. 跨端常量一致性（Kotlin facade 常量逐项与 Rust native 常量校验）
 *
 * 运行：`./gradlew :app:testDebugUnitTest`
 */
class Udp2CalProtocolTest {

    private val deviceId = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)

    /** 测试中创建的 native 句柄统一在 @After 关闭，避免测试进程泄漏 Rust 堆对象。 */
    private val nativeHandles = mutableListOf<AutoCloseable>()

    private fun newJitter(): Udp2CalProtocol.JitterBuffer =
        Udp2CalProtocol.JitterBuffer().also { nativeHandles += it }

    private fun newStepAbsorber(): Udp2CalProtocol.StepAbsorber =
        Udp2CalProtocol.StepAbsorber().also { nativeHandles += it }

    private fun newDrift(
        deviceRate: Int = Udp2CalProtocol.OPUS_SAMPLE_RATE,
        targetMs: Int = Udp2CalProtocol.WATER_TARGET_MS,
    ): Udp2CalProtocol.DriftController =
        Udp2CalProtocol.DriftController(deviceRate, targetMs).also { nativeHandles += it }

    private fun newResampler(channels: Int = 2): StreamResampler =
        StreamResampler(channels).also { nativeHandles += it }

    private fun newDeviceRate(): Udp2CalProtocol.DeviceRateEstimator =
        Udp2CalProtocol.DeviceRateEstimator().also { nativeHandles += it }

    @After
    fun closeNativeHandles() {
        nativeHandles.asReversed().forEach { runCatching { it.close() } }
        nativeHandles.clear()
    }

    private fun bytes(vararg v: Int): ByteArray = ByteArray(v.size) { v[it].toByte() }

    @Test
    fun opusDefaults_matchAndroidDefaults() {
        assertEquals(3, Prefs.DEFAULT_OPUS_COMPLEXITY)
        assertEquals(128, Prefs.DEFAULT_BITRATE_KBPS)
    }

    @Test
    fun opusComplexity_isSanitizedOnReadAndWrite() {
        assertEquals(1, Prefs.sanitizeOpusComplexity(Int.MIN_VALUE))
        assertEquals(1, Prefs.sanitizeOpusComplexity(0))
        assertEquals(5, Prefs.sanitizeOpusComplexity(5))
        assertEquals(10, Prefs.sanitizeOpusComplexity(10))
        assertEquals(10, Prefs.sanitizeOpusComplexity(11))
        assertEquals(10, Prefs.sanitizeOpusComplexity(Int.MAX_VALUE))
    }

    // ═══════ 控制面 ═══════

    @Test
    fun ackPeerValidation_requiresIpPortAndDiscoveredIdentity() {
        val windowsId = bytes(8, 7, 6, 5, 4, 3, 2, 1)
        assertTrue(isExpectedAckPeer("192.0.2.2", 44044, "192.0.2.2", 44044, windowsId, windowsId))
        assertFalse(isExpectedAckPeer("192.0.2.3", 44044, "192.0.2.2", 44044, windowsId, windowsId))
        assertFalse(isExpectedAckPeer("192.0.2.2", 44045, "192.0.2.2", 44044, windowsId, windowsId))
        assertFalse(isExpectedAckPeer("192.0.2.2", 44044, "192.0.2.2", 44044, deviceId, windowsId))
        // 手动配置未知身份时，仍严格约束源 IP/端口，但无法声称身份已认证。
        assertTrue(isExpectedAckPeer("192.0.2.2", 44044, "192.0.2.2", 44044, deviceId, null))
    }

    @Test
    fun controlHeader_matchesSpecVectorB4() {
        val packet = Udp2CalProtocol.buildControl(
            Udp2CalProtocol.TYPE_CONNECT, deviceId, ByteArray(15)
        )!!
        val expected = bytes(
            0x03, 0x00, 0x01, 0x00, 0x0F, 0x00, 0x00,
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08
        )
        assertArrayEquals(expected, packet.copyOfRange(0, Udp2CalProtocol.CONTROL_HEADER_SIZE))
    }

    @Test
    fun connectPayload_matchesSpecVectorB5() {
        val p = Udp2CalProtocol.ConnectPayload(
            reversePort = 50000,
            forwardSsrc = 0x11223344,
            complexity = 3,
            signal = 1,
            bandwidth = 4,
            opusFlags = Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX,
            bitrateKbps = 0,
            packetLoss = 5,
        )
        val expected = bytes(
            0xC3, 0x50, 0x11, 0x22, 0x33, 0x44, 0x6F,
            0x0A, 0x03, 0x01, 0x04, 0x03, 0x00, 0x00, 0x05
        )
        val encoded = p.encode()!!
        assertArrayEquals(expected, encoded)
        assertTrue(p.isValid())

        val decoded = Udp2CalProtocol.ConnectPayload.decode(encoded, 0, 15)!!
        assertEquals(50000, decoded.reversePort)
        assertEquals(0x11223344, decoded.forwardSsrc)
        assertEquals(3, decoded.complexity)
        assertEquals(1, decoded.signal)
        assertEquals(4, decoded.bandwidth)
    }

    @Test
    fun connectAck_matchesSpecVectorB6() {
        val raw = bytes(0xAA, 0xBB, 0xCC, 0xDD, 0x6F, 0x0A, 0x11, 0x22, 0x33, 0x44)
        val ack = Udp2CalProtocol.ConnectAckPayload.decode(raw, 0, raw.size)!!
        assertEquals(0xAABBCCDD.toInt(), ack.reverseSsrc)
        assertEquals(111, ack.payloadType)
        assertEquals(10, ack.frameMs)
        assertEquals(0x11223344, ack.forwardSsrc)
        assertTrue(ack.isValid())
    }

    @Test
    fun connectPayload_rejectsBadParams() {
        assertNull(Udp2CalProtocol.ConnectPayload.decode(ByteArray(14), 0, 14))
        assertNull(Udp2CalProtocol.ConnectPayload.decode(ByteArray(16), 0, 16))
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, payloadType = 110).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, frameMs = 20).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 0).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, complexity = 11).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, signal = 3).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, bandwidth = 5).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, opusFlags = 0x10).isValid())
        assertFalse(Udp2CalProtocol.ConnectPayload(1, 1, packetLoss = 101).isValid())
        assertTrue(
            Udp2CalProtocol.ConnectPayload(
                1,
                1,
                complexity = Udp2CalProtocol.OPUS_COMPLEXITY_MAX,
                signal = 2,
                bandwidth = 4,
                packetLoss = 100,
            ).isValid()
        )
    }

    @Test
    fun ackPayload_rejectsBadParams() {
        assertNull(
            Udp2CalProtocol.ConnectAckPayload.decode(
                bytes(0, 0, 0, 1, 0x60, 0x0A, 0, 0, 0, 2), 0, 10
            )
        )
        assertNull(
            Udp2CalProtocol.ConnectAckPayload.decode(
                bytes(0, 0, 0, 1, 0x6F, 0x14, 0, 0, 0, 2), 0, 10
            )
        )
        assertNull(Udp2CalProtocol.ConnectAckPayload.decode(ByteArray(5), 0, 5))
        assertNull(Udp2CalProtocol.ConnectAckPayload.decode(ByteArray(9), 0, 9))
        assertNull(Udp2CalProtocol.ConnectAckPayload.decode(ByteArray(11), 0, 11))
    }

    @Test
    fun connectPayload_encodeRejectsSemanticallyInvalidParams() {
        // 非法参数必须返回 null，不能伪造全零负载发给对端（对端必拒）
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, payloadType = 110).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, frameMs = 20).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 0).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, complexity = 11).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, signal = 3).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, bandwidth = 5).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, opusFlags = 0x10).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, packetLoss = 150).encode())
        assertNull(Udp2CalProtocol.ConnectPayload(1, 1, packetLoss = 101).encode())

        // 边界合法值必须仍能编码出 15 字节
        val valid = Udp2CalProtocol.ConnectPayload(
            reversePort = 44044,
            forwardSsrc = 1,
            complexity = Udp2CalProtocol.OPUS_COMPLEXITY_MAX,
            signal = 2,
            bandwidth = 4,
            packetLoss = 100,
        )
        val encoded = valid.encode()!!
        assertEquals(Udp2CalProtocol.CONNECT_PAYLOAD_SIZE, encoded.size)
        val decoded = Udp2CalProtocol.ConnectPayload.decode(encoded, 0, encoded.size)!!
        assertEquals(valid.reversePort, decoded.reversePort)
        assertEquals(valid.forwardSsrc, decoded.forwardSsrc)
        assertEquals(valid.payloadType, decoded.payloadType)
        assertEquals(valid.frameMs, decoded.frameMs)
        assertEquals(valid.complexity, decoded.complexity)
        assertEquals(valid.signal, decoded.signal)
        assertEquals(valid.bandwidth, decoded.bandwidth)
        assertEquals(valid.opusFlags, decoded.opusFlags)
        assertEquals(valid.bitrateKbps, decoded.bitrateKbps)
        assertEquals(valid.packetLoss, decoded.packetLoss)
    }

    @Test
    fun connectPayload_validatesU16PortAndBitrateRange() {
        // JNI `u16_arg` 只接受 0..=65535：越界必须 isValid()==false 且 encode()==null，
        // 不能出现 isValid()==true 而 encode() 返回 null 的不一致。
        for (badPort in intArrayOf(-1, 0x10000, Int.MIN_VALUE, Int.MAX_VALUE)) {
            val p = Udp2CalProtocol.ConnectPayload(badPort, 1)
            assertFalse("reversePort=$badPort 应非法", p.isValid())
            assertNull("reversePort=$badPort 编码应为 null", p.encode())
        }
        for (badBitrate in intArrayOf(-1, 0x10000, Int.MIN_VALUE, Int.MAX_VALUE)) {
            val p = Udp2CalProtocol.ConnectPayload(1, 1, bitrateKbps = badBitrate)
            assertFalse("bitrateKbps=$badBitrate 应非法", p.isValid())
            assertNull("bitrateKbps=$badBitrate 编码应为 null", p.encode())
        }
        // 边界合法值
        for (good in intArrayOf(0, 1, 65535)) {
            val p = Udp2CalProtocol.ConnectPayload(good, 1, bitrateKbps = good)
            assertTrue("reversePort/bitrate=$good 应合法", p.isValid())
            val encoded = p.encode()
            assertNotNull(encoded)
            assertEquals(Udp2CalProtocol.CONNECT_PAYLOAD_SIZE, encoded!!.size)
        }
    }

    @Test
    fun connectPayload_validatesOpusFlagsByteRange() {
        // JNI `u8_arg` 只接受 0..=255：256（0x100）虽满足保留位掩码为 0，也必须判非法，
        // 不能出现 isValid()==true 而 encode() 抛错/返回 null 的不一致。
        for (bad in intArrayOf(-1, 0x100, 0x101, Int.MIN_VALUE, Int.MAX_VALUE)) {
            val p = Udp2CalProtocol.ConnectPayload(1, 1, opusFlags = bad)
            assertFalse("opusFlags=$bad 应非法", p.isValid())
            assertNull("opusFlags=$bad 编码应为 null", p.encode())
        }
        // 保留位非 0 仍非法（既有语义）
        for (bad in intArrayOf(0x10, 0xF0, 0x11)) {
            assertFalse("opusFlags=$bad 保留位非 0 应非法", Udp2CalProtocol.ConnectPayload(1, 1, opusFlags = bad).isValid())
        }
        // 0 与 0x0F（全部已知标志位）合法
        for (good in intArrayOf(0, 0x0F)) {
            val p = Udp2CalProtocol.ConnectPayload(1, 1, opusFlags = good)
            assertTrue("opusFlags=$good 应合法", p.isValid())
            val encoded = p.encode()
            assertNotNull(encoded)
            assertEquals(Udp2CalProtocol.CONNECT_PAYLOAD_SIZE, encoded!!.size)
        }
    }

    @Test
    fun connectAckPayload_encodeRoundtripsAndRejectsInvalidParams() {
        val ack = Udp2CalProtocol.ConnectAckPayload(
            reverseSsrc = 0x11223344,
            payloadType = Udp2CalProtocol.OPUS_PAYLOAD_TYPE,
            frameMs = Udp2CalProtocol.OPUS_FRAME_MS,
            forwardSsrc = 0x55667788,
        )
        assertTrue(ack.isValid())
        val encoded = ack.encode()!!
        assertArrayEquals(
            bytes(0x11, 0x22, 0x33, 0x44, 0x6F, 0x0A, 0x55, 0x66, 0x77, 0x88),
            encoded,
        )
        val decoded = Udp2CalProtocol.ConnectAckPayload.decode(encoded, 0, encoded.size)!!
        assertEquals(ack.reverseSsrc, decoded.reverseSsrc)
        assertEquals(ack.payloadType, decoded.payloadType)
        assertEquals(ack.frameMs, decoded.frameMs)
        assertEquals(ack.forwardSsrc, decoded.forwardSsrc)

        assertFalse(
            Udp2CalProtocol.ConnectAckPayload(0, 110, 10, 1).isValid()
        )
        assertNull(Udp2CalProtocol.ConnectAckPayload(0, 110, 10, 1).encode())
        assertNull(Udp2CalProtocol.ConnectAckPayload(0, 111, 20, 1).encode())
    }

    @Test
    fun buildControl_requiresExactDeviceIdLength() {
        val payload = ByteArray(0)
        // 8 字节合法 ID：正常产出 15 字节控制头
        val ok = Udp2CalProtocol.buildControl(
            Udp2CalProtocol.TYPE_DATA, deviceId, payload
        )
        assertNotNull(ok)
        assertTrue(ok!!.isNotEmpty())
        // 7 字节（短）与 9 字节（长）都必须被 JNI 拒绝并返回 null，不能静默截断
        assertNull(
            Udp2CalProtocol.buildControl(
                Udp2CalProtocol.TYPE_DATA, ByteArray(7) { 1 }, payload
            )
        )
        assertNull(
            Udp2CalProtocol.buildControl(
                Udp2CalProtocol.TYPE_DATA, ByteArray(9) { 1 }, payload
            )
        )
    }

    @Test
    fun buildControl_rejectsOutOfRangeTypeAndOversizedPayload() {
        // Byte 0xFF 符号扩展成 -1：超出 Rust 的 u8 合法范围，必须返回 null
        assertNull(Udp2CalProtocol.buildControl((-1).toByte(), deviceId, ByteArray(0)))
        // 负载超过 CONTROL_MAX_PAYLOAD(512) 同样返回 null（不能伪造截断包）
        assertNull(
            Udp2CalProtocol.buildControl(
                Udp2CalProtocol.TYPE_DATA, deviceId, ByteArray(Udp2CalProtocol.CONTROL_MAX_PAYLOAD + 1)
            )
        )
        // 边界：恰好 512 字节负载仍合法
        val max = Udp2CalProtocol.buildControl(
            Udp2CalProtocol.TYPE_DATA, deviceId, ByteArray(Udp2CalProtocol.CONTROL_MAX_PAYLOAD)
        )
        assertNotNull(max)
        assertEquals(
            Udp2CalProtocol.CONTROL_HEADER_SIZE + Udp2CalProtocol.CONTROL_MAX_PAYLOAD,
            max!!.size
        )
    }

    @Test
    fun discoverReply_parsesListenPortAndName() {
        val payload = bytes(0xAC, 0x0C) + "UDP2CAL".toByteArray()
        val reply = Udp2CalProtocol.DiscoverReply.decode(payload, 0, payload.size)!!
        assertEquals(44044, reply.listenPort)
        assertEquals("UDP2CAL", reply.deviceName)
        assertNull(Udp2CalProtocol.DiscoverReply.decode(bytes(0x01), 0, 1))
        // listen_port = 0 视为非法
        assertNull(Udp2CalProtocol.DiscoverReply.decode(bytes(0, 0), 0, 2))
    }

    @Test
    fun controlHeader_rejectsMismatchedLength() {
        val packet = Udp2CalProtocol.buildControl(
            Udp2CalProtocol.TYPE_CONNECT, deviceId, ByteArray(15)
        )!!
        assertNull(Udp2CalProtocol.parseControl(packet, packet.size - 1))
        assertNotNull(Udp2CalProtocol.parseControl(packet, packet.size))

        val bad = packet.copyOf()
        bad[0] = 0x02
        assertNull(Udp2CalProtocol.parseControl(bad, bad.size))

        val big = ByteArray(Udp2CalProtocol.CONTROL_HEADER_SIZE)
        big[0] = Udp2CalProtocol.CONTROL_VERSION
        big[3] = 0x02
        big[4] = 0x01 // 声明 513 > 512
        assertNull(Udp2CalProtocol.parseControl(big, big.size))
    }

    @Test
    fun controlTypeZero_isNotKnown() {
        val packet = Udp2CalProtocol.buildControl(Udp2CalProtocol.TYPE_DATA, deviceId, ByteArray(0))!!
        val hdr = Udp2CalProtocol.parseControl(packet, packet.size)!!
        assertEquals(0, hdr.msgType)
        assertFalse(hdr.isKnownType)

        val reserved = Udp2CalProtocol.buildControl(9.toByte(), deviceId, ByteArray(0))!!
        assertFalse(Udp2CalProtocol.parseControl(reserved, reserved.size)!!.isKnownType)
    }

    // ═══════ RTP ═══════

    @Test
    fun rtpHeader_matchesSpecVectorB1() {
        val buf = ByteArray(Udp2CalProtocol.RTP_MAX_PACKET)
        Udp2CalProtocol.writeRtpHeader(buf, 0, true, 0x1234, 0x000004B0, 0xDEADBEEF.toInt())
        buf[12] = 0xF8.toByte()
        buf[13] = 0xFF.toByte()
        buf[14] = 0xFE.toByte()

        val expected = bytes(
            0x80, 0xEF, 0x12, 0x34, 0x00, 0x00, 0x04, 0xB0,
            0xDE, 0xAD, 0xBE, 0xEF,
            0xF8, 0xFF, 0xFE
        )
        assertArrayEquals(expected, buf.copyOfRange(0, 15))

        val p = Udp2CalProtocol.parseRtp(buf, 15)!!
        assertTrue(p.marker)
        assertEquals(0x1234, p.seq)
        assertEquals(0x4B0L, p.timestamp)
        assertEquals(0xDEADBEEF.toInt(), p.ssrc)
        assertEquals(3, p.payloadLength)

        // M=0 时第二字节为 0x6F
        Udp2CalProtocol.writeRtpHeader(buf, 0, false, 1, 0, 1)
        assertEquals(0x6F, buf[1].toInt() and 0xFF)
    }

    @Test
    fun writeRtpHeader_reportsFailureWithoutTouchingDest() {
        val sentinel = 0x5A.toByte()
        // dest 过短（不足 12 字节）
        val shortDest = ByteArray(Udp2CalProtocol.RTP_HEADER_SIZE - 1) { sentinel }
        assertFalse(
            Udp2CalProtocol.writeRtpHeader(shortDest, 0, true, 1, 2, 3)
        )
        assertArrayEquals(ByteArray(shortDest.size) { sentinel }, shortDest)

        // offset 为负
        val negOffsetDest = ByteArray(20) { sentinel }
        assertFalse(
            Udp2CalProtocol.writeRtpHeader(negOffsetDest, -1, true, 1, 2, 3)
        )
        assertArrayEquals(ByteArray(20) { sentinel }, negOffsetDest)

        // offset 越界（offset + 12 > dest.size）
        val oobDest = ByteArray(20) { sentinel }
        assertFalse(
            Udp2CalProtocol.writeRtpHeader(oobDest, 20 - Udp2CalProtocol.RTP_HEADER_SIZE + 1, false, 1, 2, 3)
        )
        assertArrayEquals(ByteArray(20) { sentinel }, oobDest)

        // 正常成功路径：返回 true，只覆盖目标区间
        val okDest = ByteArray(20) { sentinel }
        assertTrue(
            Udp2CalProtocol.writeRtpHeader(okDest, 4, true, 0x1234, 0x4B0, 0xDEADBEEF.toInt())
        )
        for (i in 0 until 4) assertEquals(sentinel, okDest[i])
        for (i in 16 until 20) assertEquals(sentinel, okDest[i])
        val expected = bytes(
            0x80, 0xEF, 0x12, 0x34, 0x00, 0x00, 0x04, 0xB0,
            0xDE, 0xAD, 0xBE, 0xEF
        )
        assertArrayEquals(expected, okDest.copyOfRange(4, 16))
    }

    @Test
    fun writeRtpHeader_succeedsAtExactFittingOffset() {
        val dest = ByteArray(Udp2CalProtocol.RTP_HEADER_SIZE)
        assertTrue(Udp2CalProtocol.writeRtpHeader(dest, 0, false, 1, 0, 1))
        assertEquals(0x6F, dest[1].toInt() and 0xFF)
    }

    @Test
    fun rtp_rejectsInvalidPackets() {
        val buf = ByteArray(Udp2CalProtocol.RTP_MAX_PACKET)
        Udp2CalProtocol.writeRtpHeader(buf, 0, false, 1, 0, 12345)
        buf[12] = 0x01
        assertNotNull(Udp2CalProtocol.parseRtp(buf, 13))

        val bad = buf.copyOf()
        bad[0] = 0x90.toByte() // X=1
        assertNull(Udp2CalProtocol.parseRtp(bad, 13))

        val badPt = buf.copyOf()
        badPt[1] = 0x60 // PT=96
        assertNull(Udp2CalProtocol.parseRtp(badPt, 13))

        val noSsrc = buf.copyOf()
        for (i in 8..11) noSsrc[i] = 0
        assertNull(Udp2CalProtocol.parseRtp(noSsrc, 13))

        assertNull(Udp2CalProtocol.parseRtp(buf, 12))
        assertNull(Udp2CalProtocol.parseRtp(buf, Udp2CalProtocol.RTP_MAX_PACKET + 1))
    }

    @Test
    fun rtpParseInto_matchesParseRtp_andLeavesOutUntouchedOnFailure() {
        val buf = ByteArray(Udp2CalProtocol.RTP_MAX_PACKET)
        Udp2CalProtocol.writeRtpHeader(buf, 0, true, 0x1234, 0x4B0, 0xDEADBEEF.toInt())
        buf[12] = 0x01

        val out = LongArray(6)
        assertTrue(Udp2CalProtocol.parseRtpInto(buf, 13, out))
        assertEquals(1L, out[0])
        assertEquals(0x1234L, out[1])
        assertEquals(0x4B0L, out[2])
        assertEquals(0xDEADBEEFL, out[3])
        assertEquals(12L, out[4])
        assertEquals(1L, out[5])

        // 解析失败不写输出：热路径失败后直接 continue，不读取脏数据
        val before = out.copyOf()
        assertFalse(Udp2CalProtocol.parseRtpInto(buf, 12, out))
        assertArrayEquals(before, out)
    }

    @Test
    fun packetSizeLimits_matchSpec() {
        assertEquals(12, Udp2CalProtocol.RTP_HEADER_SIZE)
        assertEquals(1275, Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        assertEquals(1287, Udp2CalProtocol.RTP_MAX_PACKET)
        assertEquals(1315, Udp2CalProtocol.UDP_IP_MAX_PACKET)
        assertEquals(15, Udp2CalProtocol.CONTROL_HEADER_SIZE)
        assertEquals(512, Udp2CalProtocol.CONTROL_MAX_PAYLOAD)
    }

    // ═══════ 扩展序号 / 时间戳 ═══════

    @Test
    fun extendSeq_handlesWrap() {
        assertEquals(65536L, Udp2CalProtocol.extendSeq(65535, 0))
        assertEquals(65537L, Udp2CalProtocol.extendSeq(65535, 1))
        assertEquals(65534L, Udp2CalProtocol.extendSeq(65535, 65534))
        assertEquals(97L, Udp2CalProtocol.extendSeq(100, 97))
    }

    @Test
    fun extendTs_handlesWrap() {
        assertEquals(0x1000000E0L, Udp2CalProtocol.extendTs(0xFFFFFF00L, 0xE0L))
        assertEquals(0x1000001DFL, Udp2CalProtocol.extendTs(0xFFFFFFFFL, 0x1DFL))
        assertEquals(960L, Udp2CalProtocol.extendTs(480L, 960L))
    }

    // ═══════ 抖动缓冲 ═══════

    private fun insert(
        jb: Udp2CalProtocol.JitterBuffer,
        seq: Int,
        ts: Long,
        marker: Boolean,
        tag: Int
    ): Boolean {
        val buf = bytes(tag)
        return jb.insert(seq, ts, marker, buf, 0, 1)
    }

    /**
     * 连续拉取（pipeMs = 可听点之前压着的媒体量）。
     *
     * 传 PLC_LEAD_MS 表示"水位已见底"：缺口时生成 PLC/SILENCE；
     * 传更大的值表示"缓冲里还有货"，缺口时只会 WAIT。
     */
    private fun pullTags(
        jb: Udp2CalProtocol.JitterBuffer,
        pipeMs: Int,
        count: Int
    ): List<Int> {
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        val tags = mutableListOf<Int>()
        repeat(count) {
            when (jb.pull(0, pipeMs, out)) {
                Udp2CalProtocol.Pull.PACKET -> tags.add(out[0].toInt() and 0xFF)
                Udp2CalProtocol.Pull.PLC -> tags.add(0xFE)
                Udp2CalProtocol.Pull.SILENCE -> tags.add(0xFF)
                else -> return tags
            }
        }
        return tags
    }

    @Test
    fun jitter_prebuffersThreeFrames() {
        val jb = newJitter()
        insert(jb, 100, 4800L, true, 1)
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(0, 50, ByteArray(1275)))
        insert(jb, 101, 5280L, false, 2)
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(0, 50, ByteArray(1275)))
        insert(jb, 102, 5760L, false, 3)
        // JITTER_START_MS = 30 → 连续 3 帧即起播
        assertEquals(30, jb.waterMs())
        assertEquals(listOf(1, 2, 3), pullTags(jb, 20, 3))
        assertEquals(0, jb.waterMs())
    }

    @Test
    fun jitter_reassemblesOutOfOrder() {
        val jb = newJitter()
        insert(jb, 0, 0L, true, 10)
        insert(jb, 2, 960L, false, 12)
        insert(jb, 3, 1440L, false, 13)
        insert(jb, 1, 480L, false, 11)
        assertEquals(listOf(10, 11, 12, 13), pullTags(jb, 0, 4))
    }

    @Test
    fun jitter_dropsDuplicateAndLate() {
        val jb = newJitter()
        for (i in 0 until 4) insert(jb, i, 480L * i, i == 0, 20 + i)
        assertEquals(listOf(20, 21), pullTags(jb, 0, 2)) // nextTs = 960

        assertFalse(insert(jb, 2, 960L, false, 99)) // 重复
        assertFalse(insert(jb, 1, 480L, false, 98)) // 迟到
        assertEquals(listOf(22, 23), pullTags(jb, 0, 2))
    }

    @Test
    fun jitter_plcOnlyWhenPlayheadReachesGap() {
        val jb = newJitter()
        insert(jb, 0, 0L, true, 1)
        insert(jb, 1, 480L, false, 2)
        insert(jb, 2, 960L, false, 3)
        insert(jb, 3, 1440L, false, 4)
        // 1920 丢失，2400/2880 正常
        insert(jb, 5, 2400L, false, 6)
        insert(jb, 6, 2880L, false, 7)

        assertEquals(listOf(1, 2, 3, 4), pullTags(jb, 0, 4)) // nextTs = 1920
        // PCM 环还有 30 ms：缺口不该补 PLC（补了就是凭空多出音频）
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(30, 30, ByteArray(1275)))
        // 提交余量走到 20 ms（PLC 提前量）→ 缺口到期
        assertEquals(Udp2CalProtocol.Pull.PLC, jb.pull(Udp2CalProtocol.PLC_LEAD_MS, Udp2CalProtocol.PLC_LEAD_MS, ByteArray(1275)))
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(Udp2CalProtocol.PLC_LEAD_MS, Udp2CalProtocol.PLC_LEAD_MS, ByteArray(1275)))
    }

    @Test
    fun jitter_tailHoleHoldsThenSilences() {
        val jb = newJitter()
        for (i in 0 until 4) insert(jb, i, 480L * i, i == 0, i)
        pullTags(jb, 0, 4)

        // 尾部洞（终点未知）：hold 期间 PLC 只消费、不推进播放头；
        // 倒计时耗尽后转静音，plc_run 不参与（它不是普通连续 PLC）。
        val hold = Udp2CalProtocol.PLC_HOLD_MS / Udp2CalProtocol.OPUS_FRAME_MS
        val heldTs = jb.nextTs
        var plc = 0
        var silence = 0
        for (step in 0 until 30L) {
            when (jb.pull(0, Udp2CalProtocol.PLC_LEAD_MS, ByteArray(1275))) {
                Udp2CalProtocol.Pull.PLC -> {
                    plc++
                    assertEquals(heldTs, jb.nextTs)
                }
                Udp2CalProtocol.Pull.SILENCE -> silence++
                else -> {}
            }
        }
        assertEquals(hold, plc)
        assertEquals(hold.toLong(), jb.holdFrames)
        assertTrue(silence > 0)
        assertTrue(jb.playing)
        assertEquals(0, jb.plcRun)
        jb.close()
    }

    @Test
    fun jitter_markerWithBigJumpResyncs() {
        val jb = newJitter()
        for (i in 0 until 4) insert(jb, i, 480L * i, i == 0, i)
        val epoch = jb.epoch
        assertTrue(insert(jb, 50, 480L * 50, true, 99))
        assertTrue(jb.epoch > epoch)
        assertFalse(jb.playing)
        assertEquals(1L, jb.resyncs)
        assertEquals(480L * 50, jb.nextTs)
    }

    @Test
    fun jitter_markerWithSmallJumpKeepsBuffer() {
        val jb = newJitter()
        for (i in 0 until 6) insert(jb, i, 480L * i, i == 0, i)
        pullTags(jb, 0, 4)
        val epoch = jb.epoch
        // M=1 但时间戳只跳 20 ms → 不重置
        assertTrue(insert(jb, 6, 2880L, true, 99))
        assertEquals(epoch, jb.epoch)
        assertTrue(jb.playing)
    }

    @Test
    fun jitter_fullWindow_dropsNewestWithoutResync() {
        val jb = newJitter()
        for (i in 0 until 4) insert(jb, i, 480L * i, i == 0, i)
        pullTags(jb, 0, 2) // nextSeq = 2，窗口 2..=65
        for (i in 4..(Udp2CalProtocol.MAX_REORDER_PACKETS + 1)) {
            insert(jb, i, 480L * i, false, i)
        }
        assertEquals(0L, jb.overflow)
        val epoch = jb.epoch

        // 序号超出 next_seq + 64 的重排窗口：丢弃这一包，不得重同步
        val far = (jb.nextSeq + Udp2CalProtocol.MAX_REORDER_PACKETS).toInt()
        assertFalse(insert(jb, far, 480L * far, false, far))
        assertEquals(1L, jb.overflow)
        assertEquals("缓冲不得被整块清空", epoch, jb.epoch)
        assertEquals(0L, jb.resyncs)

        // 已缓冲的连续帧照常播放
        assertEquals(listOf(2, 3), pullTags(jb, 0, 2))
    }

    @Test
    fun jitter_handlesSeqAndTsWrap() {
        val jb = newJitter()
        val baseTs = 0xFFFFFF00L
        val baseSeq = 0xFFFE
        for (i in 0 until 8) {
            val ts = (baseTs + 480L * i) and 0xFFFFFFFFL
            val seq = (baseSeq + i) and 0xFFFF
            insert(jb, seq, ts, i == 0, i + 1)
        }
        assertEquals(baseTs, jb.nextTs)
        assertEquals((1..8).toList(), pullTags(jb, 0, 8))
        assertEquals(baseTs + 480L * 8, jb.nextTs)
    }

    @Test
    fun jitter_realignsWhenSeqLagsBehindTs() {
        // 回归：发送端在 ACK 中断 / DTX 期间"时间戳前进、序号冻结"，
        // 接收端同时用 PLC/静音把 nextSeq 推进了同样的量。恢复包时间戳连续、
        // 序号却落后——必须按时间戳重新对齐，否则整条后续流会被永久丢弃
        // （M=1 重同步分支在旧实现里永远不可达）。
        val jb = newJitter()
        for (i in 0 until 8) insert(jb, i, 480L * i, i == 0, i + 1)
        pullTags(jb, 0, 8)
        for (k in 0 until 50L) jb.pull(0, 0, ByteArray(1275))
        // PLC/静音只推进媒体时间，不得虚构发送端从未发出的序号；
        // 尾部洞先 hold H 帧（不推进），耗尽后才按静音逐帧推进。
        assertEquals(8L, jb.nextSeq)
        val hold = Udp2CalProtocol.PLC_HOLD_MS / Udp2CalProtocol.OPUS_FRAME_MS
        val resumeTs = jb.nextTs
        assertEquals(480L * (8 + 50 - hold), resumeTs)

        // 恢复包：序号落后（8 之前的包），时间戳正好接上播放头 → 按时间戳接纳
        assertTrue(insert(jb, 5, resumeTs, true, 9))
        assertEquals(1L, jb.seqRealign)
        assertEquals(8L, jb.nextSeq)
        assertEquals(resumeTs, jb.nextTs)

        // 后续包全部正常接纳并出音
        for (i in 1..10) assertTrue(insert(jb, 5 + i, resumeTs + 480L * i, false, 10 + i))
        val tags = pullTags(jb, 0, 11)
        assertEquals(11, tags.size)
        assertTrue(tags.none { it == 0xFE || it == 0xFF })
    }

    /**
     * VBR 下包长会在 40–100 字节之间跳。曾经的实现把"上一次收包长度"当成
     * 拉取缓冲的容量：紧跟一个短包之后，一帧更长的音频会被判成 WAIT
     * （时间轴不前进，播放线程空转 → 断音）。这里用 1/100 字节交替的载荷守住。
     */
    @Test
    fun jitter_pullSurvivesVariablePayloadLengths() {
        val jb = newJitter()
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        val short = ByteArray(1) { 0x11 }
        val long = ByteArray(100) { 0x22 }
        // 三帧连续 → 预缓冲满足，第一次 pull 就进 PLAYING
        assertTrue(jb.insert(100, 4800L, false, short, 0, short.size))
        assertTrue(jb.insert(101, 5280L, false, long, 0, long.size))
        assertTrue(jb.insert(102, 5760L, false, short, 0, short.size))

        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 40, out))
        assertEquals(1, jb.pulledLength)
        assertEquals(0x11, out[0].toInt() and 0xFF)

        // 队首换成 100 字节帧：容量必须自动补齐，否则这里返回 WAIT
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 40, out))
        assertEquals(100, jb.pulledLength)
        assertEquals(0x22, out[0].toInt() and 0xFF)
        jb.close()
    }

    // ═══════ 阶跃吸收（方案 C） ═══════

    @Test
    fun jitter_pullTrimAdvancesTheTimeline() {
        val jb = newJitter()
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        for (i in 0 until 12) insert(jb, 100 + i, 4800L + 480L * i, i == 0, i + 1)
        assertEquals(120, jb.waterMs())
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 1, out))
        // 裁 4 帧：时间线前移 40 ms，不产生 PLC，不计入 epoch
        val epoch = jb.epoch
        repeat(4) { assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pullTrim(out)) }
        assertEquals(120 - 10 - 40, jb.waterMs())
        assertEquals(4L, jb.stepTrims)
        assertEquals(0L, jb.plcFrames)
        assertEquals(epoch, jb.epoch)
        // 被裁掉的帧确实不会再被抬出来：下一帧是第 6 个包的 tag
        assertEquals(listOf(6), pullTags(jb, 0, 1))
    }

    @Test
    fun jitter_pullTrimNeverRunsPastArrivedMedia() {
        val jb = newJitter()
        for (i in 0 until 4) insert(jb, i, 480L * i, i == 0, i + 1)
        // 先进 PLAYING（ringMs >= DECODE_LIMIT_MS 让 pull 返回 WAIT、不推进播放头）
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(Udp2CalProtocol.DECODE_LIMIT_MS, 0, out))
        assertTrue(jb.playing)
        // 只到了 4 帧（40 ms），要求裁 12 帧：只能裁到最后一帧之前（最新那帧必须留着）
        assertEquals(480L * 3, jb.highestTsValue())
        var trimmed = 0
        while (jb.pullTrim(out) == Udp2CalProtocol.Pull.PACKET) trimmed++
        assertEquals(3, trimmed)
        assertEquals(jb.highestTsValue(), jb.nextTs)
        assertEquals(Udp2CalProtocol.OPUS_FRAME_MS, jb.waterMs())
        assertEquals(3L, jb.stepTrims)
        assertEquals(0L, jb.plcFrames)
    }

    @Test
    fun jitter_pullTrimNeedsAPlayingBuffer() {
        val jb = newJitter()
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        insert(jb, 0, 0L, true, 1)
        insert(jb, 1, 480L, false, 2)
        // 未进入 PLAYING（不足起播水位）：水位还在爬升，不能当阶跃
        assertTrue(!jb.playing)
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pullTrim(out))
        assertEquals(0L, jb.stepTrims)
    }

    @Test
    fun stepAbsorberIgnoresNormalWaterNoise() {
        val a = newStepAbsorber()
        // 稳态：水位在目标 ±2 帧内跳，总量远低于 target+EXCESS
        for (w in intArrayOf(150, 160, 140, 155, 145, 150)) {
            val d = a.decide(w, 44, true, 150)
            assertEquals(0, d.frames)
            assertTrue(!d.limited)
        }
        assertEquals(0L, a.hits)
    }

    @Test
    fun stepAbsorberRequiresSustainedExcess() {
        val a = newStepAbsorber()
        val t0 = System.nanoTime()
        fun at(ms: Long) = a.decideAt(270, 44, true, 150, t0 + ms * 1_000_000L)
        // 第一次只建立基准（内部 primed），不计时
        assertEquals(0, at(0).frames)
        // 只超了 100 ms：仍可能是网络一次补齐，不能裁
        assertEquals(0, at(100).frames)
        assertEquals(0L, a.hits)
        // 持续超过 STEP_TRIM_HOLD_MS 才证明是真实积压 → 裁上限 12 帧
        val d = at(Udp2CalProtocol.STEP_TRIM_HOLD_MS + 200L)
        assertTrue(!d.limited)
        assertEquals(Udp2CalProtocol.PLC_MAX_MS / Udp2CalProtocol.OPUS_FRAME_MS, d.frames)
        assertEquals(1L, a.hits)
    }

    @Test
    fun stepAbsorberTrimsWhenWaterExceedsTargetWindow() {
        val a = newStepAbsorber()
        val t0 = System.nanoTime()
        // 总量 270 > target + STEP_TRIM_EXCESS_MS，但必须持续 HOLD 才动手
        assertEquals(0, a.decideAt(210, 60, true, 150, t0).frames)
        assertEquals(0, a.decideAt(210, 60, true, 150, t0 + 100_000_000L).frames)
        assertEquals(
            12,
            a.decideAt(210, 60, true, 150, t0 + (Udp2CalProtocol.STEP_TRIM_HOLD_MS + 200L) * 1_000_000L).frames
        )
    }

    @Test
    fun stepAbsorberRespectsThePerMinuteLimit() {
        val a = newStepAbsorber()
        var now = System.nanoTime()
        var trimmed = 0
        var limited = 0
        repeat(Udp2CalProtocol.STEP_TRIM_MAX_PER_MIN + 2) {
            // 每轮先回到目标附近，再制造一次持续 120 ms 的积压
            a.decideAt(150, 44, true, 150, now)
            now += 10_000_000L
            a.decideAt(270, 44, true, 150, now)
            now += (Udp2CalProtocol.STEP_TRIM_HOLD_MS + 50L) * 1_000_000L
            val d = a.decideAt(270, 44, true, 150, now)
            if (d.frames == 0) return@repeat
            if (d.limited) limited++ else trimmed++
            now += 10_000_000L
        }
        assertEquals(Udp2CalProtocol.STEP_TRIM_MAX_PER_MIN, trimmed)
        assertTrue("超限必须只记录不裁剪", limited >= 1)
    }

    @Test
    fun stepAbsorberOnlyActsOncePlaying() {
        val a = newStepAbsorber()
        // 预缓冲期水位从 0 爬升：不得当成阶跃
        val t0 = System.nanoTime()
        assertEquals(0, a.decideAt(210, 44, false, 150, t0).frames)
        assertEquals(0L, a.hits)
        // PLAYING 后同一水位持续超限，才开始计时
        assertEquals(0, a.decideAt(210, 44, true, 150, t0 + 10_000_000L).frames)
        assertEquals(
            11,
            a.decideAt(210, 44, true, 150, t0 + (Udp2CalProtocol.STEP_TRIM_HOLD_MS + 60L) * 1_000_000L).frames
        )
    }
    // ═══════ 漂移校正：抗饱和 PI ═══════

    /** 按 10 ms 一帧推进（计时用**设备帧**，与播放端一致），返回最终比率微调 */
    private fun runPi(
        d: Udp2CalProtocol.DriftController,
        waterMs: Int,
        frames: Int,
        dev: LongArray,
    ): Double {
        repeat(frames) {
            dev[0] += 480
            d.update(waterMs, dev[0])
        }
        return d.adjust()
    }

    @Test
    fun drift_setTargetAppliesAndClamps() {
        val d = newDrift()
        d.setTargetMs(120)
        assertEquals(120, d.targetMs())
        d.setTargetMs(1)
        assertEquals(Udp2CalProtocol.WATER_TARGET_MIN_MS, d.targetMs())
        d.setTargetMs(Int.MAX_VALUE)
        assertEquals(Udp2CalProtocol.WATER_TARGET_MAX_MS, d.targetMs())
        d.close()
    }

    @Test
    fun drift_onTargetDoesNothing() {
        // 水位稳定在目标上：比率一动不动
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(Udp2CalProtocol.WATER_TARGET_MS, dev[0])
        val a = runPi(d, Udp2CalProtocol.WATER_TARGET_MS, 1000, dev)
        assertEquals(0.0, a, 1e-12)
        assertEquals(0.0, d.integral(), 1e-12)
    }

    @Test
    fun drift_ratioHasExpectedSignAndStaysBounded() {
        // 水位高出目标 40 ms：比率向上顶，但绝不越过 ±0.5%
        val high = Udp2CalProtocol.WATER_TARGET_MS + 40
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(high, dev[0])
        // KP 只有 20 ppm/ms：40 ms 偏差 → 800 ppm；积分项权限只有 1500 ppm
        // （Ti = 90 s，约 170 s 长满），所以比率实际封顶在 +0.23% 附近。
        repeat(30_000) {
            dev[0] += 480
            val u = d.update(high, dev[0])
            assertTrue("比率越界: $u", kotlin.math.abs(u) <= Udp2CalProtocol.RESAMPLE_MAX_ADJUST + 1e-12)
            assertTrue("水位偏高时 adjust 不得为负: $u", u >= -1e-12)
        }
        assertTrue(
            "高水位应把积分项推到权限上限: ${d.integral()}",
            d.integral() >= Udp2CalProtocol.PI_INTEGRAL_MAX - 1e-9
        )
        assertTrue(
            "高水位应把比率推到积分权限之上: ${d.adjust()}",
            d.adjust() >= Udp2CalProtocol.PI_INTEGRAL_MAX * 0.99
        )
        // 反方向对称
        val low = Udp2CalProtocol.WATER_TARGET_MS - 60
        val d2 = newDrift()
        val dev2 = longArrayOf(0)
        d2.update(low, dev2[0])
        val a = runPi(d2, low, 20_000, dev2)
        assertTrue(
            "缺水应把比率推到积分权限之下: $a",
            a <= -Udp2CalProtocol.PI_INTEGRAL_MAX * 0.99
        )
        assertTrue("不得越过钳位: $a", a > -Udp2CalProtocol.RESAMPLE_MAX_ADJUST)
    }

    @Test
    fun drift_ratioSlewIsGradual() {
        // 单次比率更新步进受限：不允许一帧之内跳到满幅（那是可闻的变调台阶）
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(300, dev[0])
        var prev = 0.0
        repeat(60) {
            dev[0] += 480
            val u = d.update(300, dev[0])
            assertTrue(
                "步进过大: $prev → $u",
                kotlin.math.abs(u - prev) <= Udp2CalProtocol.RATIO_SLEW_STEP + 1e-12
            )
            prev = u
        }
        assertTrue(prev > 0.0)
    }

    /** 闭环仿真一帧：水位是"流入 10 ms − 流出 10 ms×(1+adjust)"的积分 */
    private fun plantStep(water: Double, adjust: Double): Double =
        (water - 10.0 * adjust).coerceIn(0.0, 640.0)

    @Test
    fun drift_closedLoopSettlesOnTargetWithoutOffset() {
        // PI 与纯比例的根本区别：纯比例必然留静差（水位永远差一点），
        // 这里要求稳态偏差 → 0，且稳态比率 → 0（不再有任何变调）。
        val d = newDrift()
        val dev = longArrayOf(0)
        // 生产在预缓冲阶段门控 PI（见 prebuffer 测试），这里从目标下方 20 ms
        // 起步，避免把预缓冲亏空误当成稳态偏差。
        var water = Udp2CalProtocol.WATER_TARGET_MS - 20.0
        d.update(water.toInt(), dev[0])
        val tail = ArrayList<Double>()
        for (i in 0 until 40_000) {
            dev[0] += 480
            val a = d.update(water.toInt(), dev[0])
            water = plantStep(water, a)
            if (i >= 35_000) tail.add(water)
        }
        val mean = tail.sum() / tail.size
        assertTrue(
            "稳态水位必须收敛到目标: $mean",
            kotlin.math.abs(mean - Udp2CalProtocol.WATER_TARGET_MS) < 8.0
        )
        assertTrue("稳态比率必须收敛到零: ${d.adjust()}", kotlin.math.abs(d.adjust()) < 3e-4)
    }

    @Test
    fun drift_closedLoopTracksClockSkew() {
        // 闭环里出现 300 ppm 的持续速率差（前馈没跟上的部分）：PI 必须靠积分项
        // 把比率推到 +300 ppm 附近，让水位稳定在目标上（无静差）。
        val d = newDrift()
        val dev = longArrayOf(0)
        var water = Udp2CalProtocol.WATER_TARGET_MS.toDouble()
        d.update(water.toInt(), dev[0])
        val skew = 300e-6
        // Ti = 90 s、KP = 20 ppm/ms → ζ≈0.67、ω_n≈0.015 rad/s，
        // 整定时间 ≈4/(ζ·ω_n) ≈ 400 s，所以这里跑 900 s。
        repeat(90_000) {
            dev[0] += 480
            val a = d.update(water.toInt(), dev[0])
            // 发送端比本机快 skew → 每 10 ms 多进来 10×skew 的媒体
            water = plantStep(water + 10.0 * skew, a)
        }
        assertTrue(
            "有速率差时水位仍需钉在目标: $water",
            kotlin.math.abs(water - Udp2CalProtocol.WATER_TARGET_MS) < 2.0
        )
        val total = d.adjust()
        assertTrue(
            "比率必须收敛到 +skew（残余 ${(total - skew) * 1e6} ppm）",
            kotlin.math.abs(total - skew) < 60e-6
        )
    }

    @Test
    fun drift_integralIsAntiWindup() {
        // 长期饱和不得让积分项越界蓄能，否则退饱和时会长时间反向过冲
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(300, dev[0])
        runPi(d, 300, 30_000, dev) // 300 s 极端高水位
        assertTrue(
            "积分项溢出: ${d.integral()}",
            kotlin.math.abs(d.integral()) <= Udp2CalProtocol.RESAMPLE_MAX_ADJUST + 1e-12
        )
        assertTrue(d.adjust() <= Udp2CalProtocol.RESAMPLE_MAX_ADJUST + 1e-12)
    }

    @Test
    fun drift_jitterInBandBarelyModulatesRatio() {
        // 规范 §六 风险 2：比例项不得把网络抖动变成变调。
        // ±4 ms、周期 1 s 的水位抖动 → 比率调制必须远小于 500 ppm。
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(Udp2CalProtocol.WATER_TARGET_MS, dev[0])
        var worst = 0.0
        repeat(3000) { i ->
            dev[0] += 480
            val w = if ((i / 100) % 2 == 0) {
                Udp2CalProtocol.WATER_TARGET_MS + 4
            } else {
                Udp2CalProtocol.WATER_TARGET_MS - 4
            }
            worst = maxOf(worst, kotlin.math.abs(d.update(w, dev[0])))
        }
        assertTrue("抖动被放大成变调: $worst", worst < 0.0005)
    }

    @Test
    fun drift_ignoresRepeatedUpdatesWithoutTimePassing() {
        // 计时用声卡帧数：没有新的设备帧就不评估，避免忙等循环虚增积分
        val d = newDrift()
        val dev = longArrayOf(0)
        d.update(Udp2CalProtocol.WATER_TARGET_MS, dev[0])
        runPi(d, 120, 100, dev)
        val updates = d.ratioUpdates
        val adjust = d.adjust()
        repeat(50) { d.update(1000, dev[0]) }
        assertEquals(updates, d.ratioUpdates)
        assertEquals(adjust, d.adjust(), 1e-15)
    }

    @Test
    fun drift_worksAt44k1DeviceRate() {
        // 计时按设备率折算：44.1 kHz 上 441 帧 = 10 ms
        val high = Udp2CalProtocol.WATER_TARGET_MS + 60
        val d = newDrift(44100)
        val dev = longArrayOf(0)
        d.update(high, dev[0])
        repeat(2000) {
            dev[0] += 441
            d.update(high, dev[0])
        }
        assertTrue("44.1 kHz 上高水位也必须顶起比率: ${d.adjust()}", d.adjust() > 0.001)
        assertTrue(d.ratioUpdates > 1000)
    }

    // ═══════ 多相 FIR 重采样 ═══════

    @Test
    fun resampler_outputsExpectedFrameRate() {
        // 48k → 48k、比率 1：100 块 480 帧应收敛到 48000 附近
        // （首块少半个窗长，群延迟固定 ≈24.5 样本，不是丢样）
        val r = newResampler(2)
        r.setSourceRate(48000, 48000)
        val pcm = ShortArray(960) { 1000 }
        var total = 0L
        repeat(100) { total += r.process(pcm, 0, 480) / 2 }
        assertTrue("1 秒产出 $total，期望约 47975", kotlin.math.abs(total - 47975L) <= 3)
    }

    @Test
    fun resampler_ratioAdjustChangesProducedFrames() {
        // 比率 +0.5% → 产出更少；−0.5% → 产出更多，差值约 480 帧
        var fast = 0L
        var slow = 0L
        for ((adjust, target) in listOf(0.005 to 47737L, -0.005 to 48217L)) {
            val r = newResampler(2)
            r.setSourceRate(48000, 48000)
            r.setAdjust(adjust)
            val pcm = ShortArray(960) { 1000 }
            var total = 0L
            repeat(100) { total += r.process(pcm, 0, 480) / 2 }
            assertTrue(
                "adjust=$adjust 1 秒产出 $total，期望约 $target",
                kotlin.math.abs(total - target) <= 5
            )
            if (adjust > 0) fast = total else slow = total
        }
        assertTrue("两个方向必须对称: $fast vs $slow", kotlin.math.abs((slow - fast) - 480L) <= 12)
    }

    @Test
    fun resampler_keepsPhaseAcrossBlocks() {
        // 44.1 kHz 设备：10 块 480 帧 → 约 4386 帧（相位跨块连续，不丢不重）
        val r = newResampler(2)
        r.setSourceRate(48000, 44100)
        val pcm = ShortArray(960) { 1000 }
        var total = 0L
        repeat(10) { total += r.process(pcm, 0, 480) / 2 }
        assertTrue("产出 $total，期望约 4386", kotlin.math.abs(total - 4386L) <= 6)
    }

    @Test
    fun resampler_passesDcWithoutRipple() {
        // 每相按 DC 增益归一：恒定直流必须原样通过（±1 量化级）
        val r = newResampler(2)
        r.setSourceRate(48000, 48000)
        r.setAdjust(0.001)
        val pcm = ShortArray(960) { 500 }
        repeat(20) { block ->
            val n = r.process(pcm, 0, 480)
            if (block > 0) { // 首块在填充历史，跳过
                for (i in 0 until n) {
                    assertTrue("直流被破坏: ${r.buffer()[i]}", kotlin.math.abs(r.buffer()[i] - 500) <= 1)
                }
            }
        }
    }

    @Test
    fun resampler_hasNoClickAtBlockBoundaries() {
        // 1 kHz 正弦（48 样本一个周期）：块边界不得出现台阶
        val r = newResampler(2)
        r.setSourceRate(48000, 48000)
        r.setAdjust(0.0005)
        val pcm = ShortArray(960)
        for (i in 0 until 480) {
            val v = (kotlin.math.sin(2.0 * Math.PI * 1000.0 * i / 48000.0) * 16000).toInt()
            pcm[i * 2] = v.toShort()
            pcm[i * 2 + 1] = v.toShort()
        }
        var prev = 0
        var first = true
        repeat(20) {
            val n = r.process(pcm, 0, 480)
            for (i in 0 until n) {
                val v = r.buffer()[i].toInt()
                if (!first) {
                    assertTrue(
                        "样本处有台阶: Δ=${kotlin.math.abs(v - prev)}",
                        kotlin.math.abs(v - prev) <= 2600
                    )
                }
                prev = v
                first = false
            }
        }
    }

    @Test
    fun resampler_clampsAdjust() {
        val r = newResampler(2)
        r.setSourceRate(48000, 48000)
        r.setAdjust(9.0)
        assertEquals(1.0 + Udp2CalProtocol.RESAMPLE_MAX_ADJUST, r.ratio, 1e-12)
        r.setAdjust(Double.NaN)
        assertEquals(1.0, r.ratio, 1e-12)
    }

    // ═══════ 常量与工具 ═══════

    @Test
    fun constants_matchRustImplementation() {
        assertEquals(3.toByte(), Udp2CalProtocol.CONTROL_VERSION)
        assertEquals(15, Udp2CalProtocol.CONTROL_HEADER_SIZE)
        assertEquals(512, Udp2CalProtocol.CONTROL_MAX_PAYLOAD)
        assertEquals(12, Udp2CalProtocol.RTP_HEADER_SIZE)
        assertEquals(111, Udp2CalProtocol.OPUS_PAYLOAD_TYPE)
        assertEquals(480, Udp2CalProtocol.OPUS_FRAME_SAMPLES)
        assertEquals(1275, Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        assertEquals(1287, Udp2CalProtocol.RTP_MAX_PACKET)
        assertEquals(44043, Udp2CalProtocol.DISCOVER_PORT)
        assertEquals(44044, Udp2CalProtocol.DEFAULT_LISTEN_PORT)
        assertEquals(30, Udp2CalProtocol.JITTER_START_MS)
        // 目标水位含声卡缓冲（单一口径），2026-12-08 2.4 GHz 实测后定为 120
        assertEquals(120, Udp2CalProtocol.WATER_TARGET_MS)
        assertEquals(40, Udp2CalProtocol.DECODE_LIMIT_MS)
        assertTrue(Udp2CalProtocol.PLC_LEAD_MS < Udp2CalProtocol.DECODE_LIMIT_MS)
        assertTrue(Udp2CalProtocol.DECODE_LIMIT_MS < Udp2CalProtocol.WATER_TARGET_MS)
        assertEquals(20, Udp2CalProtocol.PLC_LEAD_MS)
        assertEquals(120, Udp2CalProtocol.PLC_MAX_MS)
        assertEquals(64, Udp2CalProtocol.MAX_REORDER_PACKETS)
        assertEquals(200, Udp2CalProtocol.RESYNC_GAP_MS)
        // 码率上限与档位必须与 Rust 端逐项一致：接收端会用它钳制对端下发的值
        assertEquals(512, Udp2CalProtocol.BITRATE_AUTO_KBPS)
        assertEquals(512, Udp2CalProtocol.BITRATE_MAX_KBPS)
        assertArrayEquals(
            intArrayOf(64, 128, 256, 384, 512),
            Udp2CalProtocol.BITRATE_STEPS_KBPS
        )
    }

    @Test
    fun bitrateClampedTo512() {
        assertEquals(512, Udp2CalProtocol.clampBitrateKbps(0))
        assertEquals(64, Udp2CalProtocol.clampBitrateKbps(64))
        assertEquals(512, Udp2CalProtocol.clampBitrateKbps(512))
        // 旧客户端的 768/960/1000/1024 一律压到上限
        assertEquals(512, Udp2CalProtocol.clampBitrateKbps(768))
        assertEquals(512, Udp2CalProtocol.clampBitrateKbps(1024))
        assertEquals(512, Udp2CalProtocol.clampBitrateKbps(99999))
    }

    @Test
    fun bitrateSnapsToManualSteps() {
        for (s in Udp2CalProtocol.BITRATE_STEPS_KBPS) {
            assertEquals(s, Udp2CalProtocol.snapBitrateKbps(s))
        }
        assertEquals("自动不被吸附", 0, Udp2CalProtocol.snapBitrateKbps(0))
        assertEquals(64, Udp2CalProtocol.snapBitrateKbps(1))
        assertEquals("等距时取较小档", 64, Udp2CalProtocol.snapBitrateKbps(96))
        assertEquals(128, Udp2CalProtocol.snapBitrateKbps(97))
        assertEquals(256, Udp2CalProtocol.snapBitrateKbps(200))
        assertEquals(256, Udp2CalProtocol.snapBitrateKbps(300))
        assertEquals(384, Udp2CalProtocol.snapBitrateKbps(330))
        assertEquals("旧档位必须落到上限", 512, Udp2CalProtocol.snapBitrateKbps(768))
        assertEquals(512, Udp2CalProtocol.snapBitrateKbps(1000))
    }

    @Test
    fun deviceId_isEightBytesAndNotAllZero() {
        val id = Udp2CalProtocol.generateDeviceId()
        assertEquals(Udp2CalProtocol.DEVICE_ID_SIZE, id.size)
        assertTrue(id.any { it != 0.toByte() })
        assertFalse(Udp2CalProtocol.generateDeviceId().contentEquals(id))
    }

    @Test
    fun deviceIdToString_isLowerCaseHex() {
        val id = bytes(0x0A, 0x1B, 0x2C, 0x3D, 0x4E, 0x5F, 0x60, 0x7F)
        assertEquals("0a1b2c3d4e5f607f", Udp2CalProtocol.deviceIdToString(id))
    }

    // ═══════ 单一真源：Kotlin 常量必须与 Rust 导出的常量逐项一致 ═══════

    /**
     * 行为已经全部由 Rust 提供，常量却仍要在 Kotlin 里留一份（编译期需要）。
     * 这个测试是防漂移的闸门：任何一边改了数值而另一边没改，这里立刻红。
     */
    @Test
    fun nativeConstantsMatchKotlinConstants() {
        // `UDP2CAL_WATER_TARGET_MS` 会覆盖 Rust 侧的默认目标水位（见 docs/PROTOCOL_V3_RTP.md §7.10.1），
        // 所以期望值按覆盖后的钳位结果算；没设环境变量时就是 Kotlin 常量本身。
        val expectedWaterTarget = System.getenv("UDP2CAL_WATER_TARGET_MS")
            ?.trim()?.toIntOrNull()
            ?.coerceIn(Udp2CalProtocol.WATER_TARGET_MIN_MS, Udp2CalProtocol.WATER_TARGET_MAX_MS)
            ?: Udp2CalProtocol.WATER_TARGET_MS
        val expected = longArrayOf(
            Udp2CalProtocol.CONTROL_VERSION.toLong(),
            Udp2CalProtocol.CONTROL_HEADER_SIZE.toLong(),
            Udp2CalProtocol.CONTROL_MAX_PAYLOAD.toLong(),
            Udp2CalProtocol.DEVICE_ID_SIZE.toLong(),
            Udp2CalProtocol.DISCOVER_PORT.toLong(),
            Udp2CalProtocol.DEFAULT_LISTEN_PORT.toLong(),
            Udp2CalProtocol.TYPE_DATA.toLong(),
            Udp2CalProtocol.TYPE_CONNECT.toLong(),
            Udp2CalProtocol.TYPE_DISCOVER_REQ.toLong(),
            Udp2CalProtocol.TYPE_DISCOVER_REPLY.toLong(),
            Udp2CalProtocol.TYPE_CONNECT_ACK.toLong(),
            Udp2CalProtocol.TYPE_MAX_KNOWN.toLong(),
            Udp2CalProtocol.CONNECT_PAYLOAD_SIZE.toLong(),
            Udp2CalProtocol.CONNECT_ACK_PAYLOAD_SIZE.toLong(),
            Udp2CalProtocol.DEVICE_NAME_MAX.toLong(),
            Udp2CalProtocol.RTP_HEADER_SIZE.toLong(),
            Udp2CalProtocol.OPUS_PAYLOAD_TYPE.toLong(),
            Udp2CalProtocol.OPUS_SAMPLE_RATE.toLong(),
            Udp2CalProtocol.OPUS_FRAME_MS.toLong(),
            Udp2CalProtocol.OPUS_FRAME_SAMPLES.toLong(),
            Udp2CalProtocol.OPUS_MAX_PAYLOAD.toLong(),
            Udp2CalProtocol.RTP_MAX_PACKET.toLong(),
            Udp2CalProtocol.UDP_IP_MAX_PACKET.toLong(),
            Udp2CalProtocol.BITRATE_AUTO_KBPS.toLong(),
            Udp2CalProtocol.BITRATE_MAX_KBPS.toLong(),
            Udp2CalProtocol.BITRATE_STEPS_KBPS[0].toLong(),
            Udp2CalProtocol.BITRATE_STEPS_KBPS[1].toLong(),
            Udp2CalProtocol.BITRATE_STEPS_KBPS[2].toLong(),
            Udp2CalProtocol.BITRATE_STEPS_KBPS[3].toLong(),
            Udp2CalProtocol.BITRATE_STEPS_KBPS[4].toLong(),
            Udp2CalProtocol.MAX_REORDER_PACKETS.toLong(),
            Udp2CalProtocol.ARRIVAL_TRACE.toLong(),
            Udp2CalProtocol.JITTER_START_MS.toLong(),
            expectedWaterTarget.toLong(),
            Udp2CalProtocol.WATER_TARGET_MIN_MS.toLong(),
            Udp2CalProtocol.WATER_TARGET_MAX_MS.toLong(),
            Udp2CalProtocol.WATER_TARGET_STEPS_MS[0].toLong(),
            Udp2CalProtocol.WATER_TARGET_STEPS_MS[1].toLong(),
            Udp2CalProtocol.WATER_TARGET_STEPS_MS[2].toLong(),
            Udp2CalProtocol.WATER_TARGET_STEPS_MS[3].toLong(),
            Udp2CalProtocol.WATER_TARGET_STEPS_MS[4].toLong(),
            Udp2CalProtocol.DECODE_LIMIT_MS.toLong(),
            Udp2CalProtocol.PLC_LEAD_MS.toLong(),
            Udp2CalProtocol.PLC_MAX_MS.toLong(),
            Udp2CalProtocol.PLC_HOLE_MAX_MS.toLong(),
            Udp2CalProtocol.PLC_HOLD_MS.toLong(),
            Udp2CalProtocol.RESYNC_GAP_MS.toLong(),
            Udp2CalProtocol.STEP_TRIM_GROWTH_MS.toLong(),
            Udp2CalProtocol.STEP_TRIM_EXCESS_MS.toLong(),
            Udp2CalProtocol.STEP_TRIM_HOLD_MS.toLong(),
            Udp2CalProtocol.STEP_TRIM_MAX_PER_MIN.toLong(),
            Udp2CalProtocol.OPUS_FLAG_VBR.toLong(),
            Udp2CalProtocol.OPUS_FLAG_DTX.toLong(),
            Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT.toLong(),
            Udp2CalProtocol.OPUS_FLAG_FEC.toLong(),
            Udp2CalProtocol.OPUS_FLAGS_RESERVED_MASK.toLong(),
            Udp2CalProtocol.OPUS_COMPLEXITY_MAX.toLong()
        )
        val actual = ProtocolNative.constants()
        assertEquals("常量个数", expected.size, actual.size)
        // 数组只逐项比对 [0..4]；若 Kotlin/ Rust 的档位列表本身变长或漂移，
        // 上面的常量个数断言不会红，必须显式钉住档位数。
        assertEquals("水位档位数", 5, Udp2CalProtocol.WATER_TARGET_STEPS_MS.size)
        for (i in expected.indices) {
            assertEquals("第 $i 项常量与 Rust 不一致", expected[i], actual[i])
        }
        // 水位目标走 Rust 的 `water_target_ms()`（环境变量可覆盖），默认值必须相同
        assertEquals(expectedWaterTarget, ProtocolNative.waterTargetMs())
    }

    @Test
    fun nativeRealConstantsMatchKotlinConstants() {
        val expected = doubleArrayOf(
            Udp2CalProtocol.RESAMPLE_MAX_ADJUST,
            Udp2CalProtocol.RATIO_SLEW_STEP,
            Udp2CalProtocol.PI_KP_PER_MS,
            Udp2CalProtocol.PI_TI_S,
            Udp2CalProtocol.PI_INTEGRAL_MAX,
            Udp2CalProtocol.PI_MIN_UPDATE_MS,
            Udp2CalProtocol.WATER_SMOOTH_TAU_MS
        )
        val actual = ProtocolNative.constantsReal()
        assertEquals("浮点常量个数", expected.size, actual.size)
        for (i in expected.indices) {
            assertEquals("第 $i 项浮点常量与 Rust 不一致", expected[i], actual[i], 0.0)
        }
    }

    // ═══════ JNI 句柄/输出容量健壮性 ═══════

    @Test
    fun jitter_pullWithSmallOutputDoesNotConsumeOrLoseFrame() {
        val jb = newJitter()
        val full = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        val tiny = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD - 1)
        for (i in 0 until 4) {
            assertTrue(jb.insert(100 + i, 4800L + 480L * i, i == 0, bytes(i + 1), 0, 1))
        }

        // 容量不足：返回 WAIT 且不改任何状态
        val seqBefore = jb.nextSeq
        val tsBefore = jb.nextTs
        val pulledBefore = jb.pulledLength
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(0, 40, tiny))
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pull(0, 40, ByteArray(0)))
        assertEquals(seqBefore, jb.nextSeq)
        assertEquals(tsBefore, jb.nextTs)
        assertEquals(pulledBefore, jb.pulledLength)

        // 换足够大缓冲：第一帧真实载荷仍在
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 40, full))
        assertEquals(1, jb.pulledLength)
        assertEquals(1, full[0].toInt())

        // pullTrim 同理：小缓冲不消费，大缓冲取到下一帧
        val seq2 = jb.nextSeq
        assertEquals(Udp2CalProtocol.Pull.WAIT, jb.pullTrim(tiny))
        assertEquals(seq2, jb.nextSeq)
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pullTrim(full))
        assertEquals(1, jb.pulledLength)
        assertEquals(2, full[0].toInt())

        // peek 同理：小缓冲返回 0（不消费），大缓冲返回负载长度
        val seq3 = jb.nextSeq
        assertEquals(0, jb.peek(tiny))
        assertEquals(0, jb.peek(ByteArray(0)))
        assertEquals(seq3, jb.nextSeq)
        assertEquals(1, jb.peek(full))
        assertEquals(3, full[0].toInt())
        // peek 后 pull 仍能取到同一帧
        assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 40, full))
        assertEquals(3, full[0].toInt())
    }

    @Test
    fun nativeHandles_closeIsIdempotentAndThreadSafe() {
        // 多线程并发 close：只剩一个线程实际 destroy，其余安全返回
        val jb = Udp2CalProtocol.JitterBuffer()
        val threads = List(4) { Thread { jb.close() } }
        threads.forEach { it.start() }
        threads.forEach { it.join() }
        jb.close() // 再次 close 仍幂等
        assertEquals(0L, jb.nextSeq)
        assertEquals(0, jb.waterMs())
        assertEquals(
            0,
            jb.pull(0, 0, ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)),
        )

        val sa = Udp2CalProtocol.StepAbsorber()
        sa.close()
        sa.close()
        assertEquals(0L, sa.hits)

        val dc = Udp2CalProtocol.DriftController()
        dc.close()
        dc.close()
        assertEquals(0, dc.targetMs())

        val de = newDeviceRate()
        de.close()
        de.close()
        assertNull(de.feedforward())
    }

    @Test
    fun rsProcess_acceptsPerCallOutputBoundNotGlobalWorstCase() {
        val h = ProtocolNative.rsCreate(2)
        assertTrue(h != 0L)
        try {
            ProtocolNative.rsSetSourceRate(h, 48000, 48000)
            val src = ShortArray(960)
            // 480 帧只需约 481×2 shorts（远小于 rsMaxOutputShorts 的全局最坏上界）
            val perCall = ShortArray(1000)
            val n = ProtocolNative.rsProcess(h, src, 0, 480, perCall)
            assertTrue("按次上界缓冲应被接受，返回 $n", n >= 0)
            assertTrue(n <= perCall.size)
            // 明显过小的输出缓冲仍被拒绝（-1），且不改变结果代码语义
            val tooSmall = ShortArray(10)
            assertEquals(-1, ProtocolNative.rsProcess(h, src, 0, 480, tooSmall))
        } finally {
            ProtocolNative.rsDestroy(h)
        }
    }
}
