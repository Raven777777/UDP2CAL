package com.udp2cal.app.service

import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Udp2CalProtocol
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControlLoopTest {

    private fun cfg(
        bitrateKbps: Int = 128,
        complexity: Int = 3,
        signal: Int = 3001,
        bandwidth: Int = 1105,
        dtx: Int = 0,
        vbr: Int = 0,
        vbrConstraint: Int = 0,
        fec: Int = 0,
        packetLoss: Int = 5,
    ) = EncoderCfg(
        bitrateKbps = bitrateKbps,
        complexity = complexity,
        signal = signal,
        bandwidth = bandwidth,
        dtx = dtx,
        vbr = vbr,
        vbrConstraint = vbrConstraint,
        fec = fec,
        packetLoss = packetLoss,
    )

    @Test
    fun mapSignal_voiceOnlyFor3001() {
        assertEquals(1, mapSignal(3001))
        assertEquals(2, mapSignal(3002))
        assertEquals(2, mapSignal(3003))
        assertEquals(2, mapSignal(3004))
        assertEquals(2, mapSignal(0))
        assertEquals(2, mapSignal(9999))
    }

    @Test
    fun mapBandwidth_mapsAllKnownCodesAndUnknown() {
        assertEquals(0, mapBandwidth(1101))
        assertEquals(1, mapBandwidth(1102))
        assertEquals(2, mapBandwidth(1103))
        assertEquals(3, mapBandwidth(1104))
        assertEquals(4, mapBandwidth(1105))
        assertEquals(4, mapBandwidth(0))
        assertEquals(4, mapBandwidth(9999))
    }

    @Test
    fun connectOpusFlags_table() {
        assertEquals(0, connectOpusFlags(cfg()))
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR,
            connectOpusFlags(cfg(vbr = 1)),
        )
        // DTX 强制 VBR，即使 cfg.vbr 未归一为 1
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX,
            connectOpusFlags(cfg(dtx = 1, vbr = 0)),
        )
        // 约束位只在 VBR 开启时置位
        assertEquals(0, connectOpusFlags(cfg(vbr = 0, dtx = 0, vbrConstraint = 1)))
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT,
            connectOpusFlags(cfg(vbr = 1, vbrConstraint = 1)),
        )
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX or Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT,
            connectOpusFlags(cfg(vbr = 0, dtx = 1, vbrConstraint = 1)),
        )
        // FEC 由 fec > 0 决定
        assertEquals(Udp2CalProtocol.OPUS_FLAG_FEC, connectOpusFlags(cfg(fec = 1)))
        assertEquals(Udp2CalProtocol.OPUS_FLAG_FEC, connectOpusFlags(cfg(fec = 2)))
        assertEquals(0, connectOpusFlags(cfg(fec = 0)))
        // 组合（规范 §5.8 向量：VBR+DTX，bitrate auto，complexity=3，voice，FB，loss=5）
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX,
            connectOpusFlags(cfg(vbr = 1, dtx = 1)),
        )
    }

    @Test
    fun buildConnectPayload_encodesAllFieldsAccordingToSpec() {
        val encoded = buildConnectPayloadFor(
            reversePort = 50000,
            forwardSsrc = 0x11223344,
            cfg = cfg(
                bitrateKbps = 128,
                complexity = 3,
                signal = 3001,
                bandwidth = 1105,
                dtx = 1,
                vbr = 0,
                vbrConstraint = 1,
                fec = 2,
                packetLoss = 5,
            ),
        )
        assertNotNull(encoded)
        assertEquals(Udp2CalProtocol.CONNECT_PAYLOAD_SIZE, encoded!!.size)
        val decoded = Udp2CalProtocol.ConnectPayload.decode(encoded, 0, encoded.size)
        assertNotNull(decoded)
        decoded!!
        assertEquals(50000, decoded.reversePort)
        assertEquals(0x11223344, decoded.forwardSsrc)
        assertEquals(Udp2CalProtocol.OPUS_PAYLOAD_TYPE, decoded.payloadType)
        assertEquals(Udp2CalProtocol.OPUS_FRAME_MS, decoded.frameMs)
        assertEquals(3, decoded.complexity)
        assertEquals(1, decoded.signal) // 3001 → voice
        assertEquals(4, decoded.bandwidth) // 1105 → fullband
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX or
                Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT or Udp2CalProtocol.OPUS_FLAG_FEC,
            decoded.opusFlags,
        )
        assertEquals(128, decoded.bitrateKbps)
        assertEquals(5, decoded.packetLoss)
    }

    @Test
    fun buildConnectPayload_bitrateNormalizedAndDefaults() {
        // bitrate 0（自动）→ 512；>512 → 512
        val auto = buildConnectPayloadFor(1234, 1, cfg(bitrateKbps = 0))!!
        assertEquals(512, Udp2CalProtocol.ConnectPayload.decode(auto, 0, auto.size)!!.bitrateKbps)
        val huge = buildConnectPayloadFor(1234, 1, cfg(bitrateKbps = 999))!!
        assertEquals(512, Udp2CalProtocol.ConnectPayload.decode(huge, 0, huge.size)!!.bitrateKbps)

        // 未知 signal/bandwidth 保守落音乐/全带宽；complexity 0 为规范允许的默认值
        val fallback = buildConnectPayloadFor(
            reversePort = 0, // reverse_port=0 合法（不接收反向）
            forwardSsrc = 7,
            cfg = cfg(complexity = 0, signal = 9999, bandwidth = 0, packetLoss = 0),
        )!!
        val d = Udp2CalProtocol.ConnectPayload.decode(fallback, 0, fallback.size)!!
        assertEquals(0, d.reversePort)
        assertEquals(0, d.complexity)
        assertEquals(2, d.signal)
        assertEquals(4, d.bandwidth)
        assertEquals(0, d.packetLoss)
        assertTrue(d.isValid())
    }

    @Test
    fun buildConnectPayload_invalidConfigReturnsNull() {
        // forward_ssrc == 0 不合法
        assertNull(buildConnectPayloadFor(50000, 0, cfg()))
        // 越界 packetLoss / complexity（isValid 必须先拦截，不得伪造全零负载）
        assertNull(buildConnectPayloadFor(50000, 1, cfg(packetLoss = 101)))
        assertNull(buildConnectPayloadFor(50000, 1, cfg(packetLoss = -1)))
        assertNull(buildConnectPayloadFor(50000, 1, cfg(complexity = 11)))
    }
}
