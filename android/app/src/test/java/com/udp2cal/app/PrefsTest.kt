package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Test

class PrefsTest {
    private val fake = FakeSharedPreferences()

    private fun bind(): FakeSharedPreferences {
        Prefs.bindForTest(fake)
        return fake
    }

    @Test
    fun getters_clampOrSnapCorruptedValues() {
        bind()
        fake.putRaw("opus_packet_loss", 150)
        assertEquals(100, Prefs.opusPacketLoss)
        fake.putRaw("opus_packet_loss", -7)
        assertEquals(0, Prefs.opusPacketLoss)

        fake.putRaw("opus_signal", 9999)
        assertEquals(3002, Prefs.opusSignal)
        fake.putRaw("opus_signal", 3003)
        assertEquals(3003, Prefs.opusSignal)

        fake.putRaw("opus_bandwidth", 42)
        assertEquals(1105, Prefs.opusBandwidth)
        fake.putRaw("opus_bandwidth", 1103)
        assertEquals(1103, Prefs.opusBandwidth)

        fake.putRaw("opus_fec", 9)
        assertEquals(2, Prefs.opusFec)
        fake.putRaw("opus_fec", -1)
        assertEquals(0, Prefs.opusFec)

        fake.putRaw("opus_complexity", 0)
        assertEquals(1, Prefs.opusComplexity)
        fake.putRaw("opus_complexity", 42)
        assertEquals(10, Prefs.opusComplexity)

        fake.putRaw("opus_dtx", 2)
        assertEquals(0, Prefs.opusDtx)
        fake.putRaw("opus_vbr", 7)
        assertEquals(0, Prefs.opusVbr)
        fake.putRaw("opus_vbr_constraint", -3)
        assertEquals(0, Prefs.opusVbrConstraint)

        fake.putRaw("opus_bitrate_kbps", 100)
        assertEquals(128, Prefs.opusBitrateKbps)
        fake.putRaw("opus_bitrate_kbps", 768)
        assertEquals(512, Prefs.opusBitrateKbps)
        fake.putRaw("opus_bitrate_kbps", 0)
        assertEquals(128, Prefs.opusBitrateKbps)
        fake.putRaw("opus_bitrate_kbps", 320)
        assertEquals(256, Prefs.opusBitrateKbps) // 等距取较小档
    }

    @Test
    fun targetNetworkHandle_defaultsToZeroAndRoundTrips() {
        bind()
        assertEquals(0L, Prefs.targetNetworkHandle)
        Prefs.targetNetworkHandle = 0x1_2345_6789L
        assertEquals(0x1_2345_6789L, Prefs.targetNetworkHandle)
        assertEquals(0x1_2345_6789L, fake.getLong("target_network_handle", -1L))
        // 手动编辑目标清空为 0 后读回 0
        Prefs.targetNetworkHandle = 0L
        assertEquals(0L, Prefs.targetNetworkHandle)
    }

    @Test
    fun waterTarget_getterAndSetterSnapToSliderSteps() {
        bind()
        val steps = Udp2CalProtocol.WATER_TARGET_STEPS_MS.toList()
        assertEquals(listOf(80, 120, 160, 200, 300), steps)

        for (raw in listOf(-100, 0, 70, 80, 100, 150, 170, 250, 600, Int.MAX_VALUE)) {
            fake.putRaw("water_target_ms", raw)
            val got = Prefs.waterTargetMs
            assertEquals(true, got in steps)
            // 期望吸附到最近档位，等距取较小档
            val expected = steps.minByOrNull { kotlin.math.abs(it - raw) }
            assertEquals(expected, got)
        }
        // 150 距 160 更近；100 等距 80/120 取较小 80；600 → 300
        fake.putRaw("water_target_ms", 150)
        assertEquals(160, Prefs.waterTargetMs)
        fake.putRaw("water_target_ms", 100)
        assertEquals(80, Prefs.waterTargetMs)
        fake.putRaw("water_target_ms", 600)
        assertEquals(300, Prefs.waterTargetMs)
    }

    @Test
    fun setters_storeSanitizedSymmetricValues() {
        bind()
        Prefs.opusPacketLoss = 250
        assertEquals(100, fake.rawInt("opus_packet_loss"))
        Prefs.opusPacketLoss = -5
        assertEquals(0, fake.rawInt("opus_packet_loss"))

        Prefs.opusSignal = 0
        assertEquals(3002, fake.rawInt("opus_signal"))
        Prefs.opusSignal = 3004
        assertEquals(3004, fake.rawInt("opus_signal"))

        Prefs.opusBandwidth = 12345
        assertEquals(1105, fake.rawInt("opus_bandwidth"))
        Prefs.opusBandwidth = 1102
        assertEquals(1102, fake.rawInt("opus_bandwidth"))

        Prefs.opusFec = 99
        assertEquals(2, fake.rawInt("opus_fec"))
        Prefs.opusFec = 1
        assertEquals(1, fake.rawInt("opus_fec"))

        Prefs.opusComplexity = 0
        assertEquals(1, fake.rawInt("opus_complexity"))
        Prefs.opusComplexity = 99
        assertEquals(10, fake.rawInt("opus_complexity"))

        Prefs.opusDtx = 2
        assertEquals(0, fake.rawInt("opus_dtx"))
        Prefs.opusDtx = 1
        assertEquals(1, fake.rawInt("opus_dtx"))
        Prefs.opusVbr = 5
        assertEquals(0, fake.rawInt("opus_vbr"))
        Prefs.opusVbrConstraint = 9
        assertEquals(0, fake.rawInt("opus_vbr_constraint"))

        Prefs.opusBitrateKbps = 100
        assertEquals(128, fake.rawInt("opus_bitrate_kbps"))
        Prefs.opusBitrateKbps = 768
        assertEquals(512, fake.rawInt("opus_bitrate_kbps"))

        Prefs.waterTargetMs = 150
        assertEquals(160, fake.rawInt("water_target_ms"))
        Prefs.waterTargetMs = 600
        assertEquals(300, fake.rawInt("water_target_ms"))
    }

    @Test
    fun deriveEncoderCfg_dtxForcesVbrAndConstraintOnlyWithVbr() {
        val base = deriveEncoderCfg(
            bitrateKbps = 128,
            complexity = 3,
            signal = 3002,
            bandwidth = 1105,
            dtx = 0,
            vbr = 0,
            vbrConstraint = 1,
            fec = 0,
            packetLoss = 5,
        )
        assertEquals(0, base.vbr)
        assertEquals(0, base.vbrConstraint) // VBR 关闭时约束清零
        assertEquals(5, base.packetLoss)

        val dtx = deriveEncoderCfg(
            bitrateKbps = 256,
            complexity = 10,
            signal = 3001,
            bandwidth = 1104,
            dtx = 1,
            vbr = 0,
            vbrConstraint = 1,
            fec = 2,
            packetLoss = 5,
        )
        assertEquals(1, dtx.dtx)
        assertEquals(1, dtx.vbr) // DTX 强制 VBR
        assertEquals(1, dtx.vbrConstraint)

        val vbr = base.copy(
            dtx = 0,
            vbr = 1,
            vbrConstraint = 1,
        )
        assertEquals(1, vbr.vbr)

        // 越界/脏值归一
        val dirty = deriveEncoderCfg(
            bitrateKbps = 0,
            complexity = 0,
            signal = 9999,
            bandwidth = 1,
            dtx = 2,
            vbr = 2,
            vbrConstraint = 1,
            fec = 9,
            packetLoss = 101,
        )
        assertEquals(128, dirty.bitrateKbps)
        assertEquals(1, dirty.complexity)
        assertEquals(3002, dirty.signal)
        assertEquals(1105, dirty.bandwidth)
        assertEquals(0, dirty.dtx)
        assertEquals(0, dirty.vbr)
        assertEquals(0, dirty.vbrConstraint)
        assertEquals(2, dirty.fec)
        assertEquals(100, dirty.packetLoss)
    }

    @Test
    fun fromPrefs_matchesPureDerivation() {
        bind()
        fake.putRaw("opus_bitrate_kbps", 100)
        fake.putRaw("opus_complexity", 42)
        fake.putRaw("opus_signal", 9999)
        fake.putRaw("opus_bandwidth", -1)
        fake.putRaw("opus_dtx", 1)
        fake.putRaw("opus_vbr", 0)
        fake.putRaw("opus_vbr_constraint", 1)
        fake.putRaw("opus_fec", 9)
        fake.putRaw("opus_packet_loss", 200)
        val cfg = EncoderCfg.fromPrefs()
        assertEquals(
            deriveEncoderCfg(
                Prefs.opusBitrateKbps,
                Prefs.opusComplexity,
                Prefs.opusSignal,
                Prefs.opusBandwidth,
                Prefs.opusDtx,
                Prefs.opusVbr,
                Prefs.opusVbrConstraint,
                Prefs.opusFec,
                Prefs.opusPacketLoss,
            ),
            cfg,
        )
        assertEquals(128, cfg.bitrateKbps)
        assertEquals(10, cfg.complexity)
        assertEquals(3002, cfg.signal)
        assertEquals(1105, cfg.bandwidth)
        assertEquals(1, cfg.dtx)
        assertEquals(1, cfg.vbr)
        assertEquals(1, cfg.vbrConstraint)
        assertEquals(2, cfg.fec)
        assertEquals(100, cfg.packetLoss)
    }
}
