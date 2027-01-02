package com.udp2cal.app.service

import android.media.MediaRecorder
import android.media.audiofx.AudioEffect
import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Udp2CalProtocol
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ForwardLinkTest {

    private fun cfg(signal: Int) = EncoderCfg(
        bitrateKbps = 256,
        complexity = 10,
        signal = signal,
        bandwidth = 1105,
        dtx = 0,
        vbr = 0,
        vbrConstraint = 0,
        fec = 0,
        packetLoss = 0,
    )

    @Test
    fun voiceMode_comesFromEncoderSnapshot() {
        assertTrue(cfg(3001).voiceMode())
        // 3002/3003/3004 是音乐/原始/识别：不得走 VOICE_COMMUNICATION 与 AEC
        assertFalse(cfg(3002).voiceMode())
        assertFalse(cfg(3003).voiceMode())
        assertFalse(cfg(3004).voiceMode())
    }

    @Test
    fun captureStall_onlyReportedForLiveSession() {
        // AudioRecord.read 的负返回：-3 ERROR_INVALID_OPERATION / -6 ERROR_DEAD_OBJECT
        assertTrue(shouldReportCaptureStall(-3, stillActive = true))
        assertTrue(shouldReportCaptureStall(-6, stillActive = true))
        // 停止采集时 stop() 唤醒阻塞读也会返回负值，但协程已取消 → 必须安静
        assertFalse(shouldReportCaptureStall(-3, stillActive = false))
        assertFalse(shouldReportCaptureStall(-6, stillActive = false))
        // 正常读（含不足一帧的短读/0）永远不是设备失效
        assertFalse(shouldReportCaptureStall(0, stillActive = true))
        assertFalse(shouldReportCaptureStall(480, stillActive = true))
    }

    @Test
    fun txFrameState_ackNotFreshDoesNotEncodeOrAdvanceSeqButAdvancesTimestamp() {
        val tx = TxFrameState(seedSeq = 100, seedTimestamp = 1000)
        repeat(3) { i ->
            val plan = tx.plan(nowMono = 1_000L + i * 10, ackFresh = false)
            assertFalse(plan.shouldEncode)
            assertTrue("首包前 marker 为 true", plan.marker)
            // 未编码/未发送：不推进 seq、不标记已发
            assertTrue(tx.first)
            assertEquals(100, tx.seq)
            tx.finishFrame()
        }
        assertEquals(1000 + 3 * 480, tx.timestamp)
        assertEquals(0L, tx.sentPackets)
        // 连接恢复：仍视为首包（marker=true），seq/timestamp 接续
        val plan = tx.plan(nowMono = 5_000L, ackFresh = true)
        assertTrue(plan.shouldEncode)
        assertTrue(plan.marker)
        assertEquals(100, plan.seq)
        assertEquals(1000 + 3 * 480, plan.timestamp)
    }

    @Test
    fun txFrameState_encodeFailureAndSendFailureDoNotAdvanceSeq() {
        val tx = TxFrameState(7, 0)
        val plan0 = tx.plan(0L, ackFresh = true)
        // 编码返回 0（DTX/失败）
        tx.complete(plan0, encodedLen = 0, sent = true)
        tx.finishFrame()
        assertEquals(7, tx.seq)
        assertTrue(tx.first)
        assertEquals(480, tx.timestamp)

        val plan1 = tx.plan(10L, ackFresh = true)
        // send 失败：编码出数据但未发出 → 不占号、不更新 lastSentMono/first
        tx.complete(plan1, encodedLen = 40, sent = false)
        tx.finishFrame()
        assertEquals(7, tx.seq)
        assertTrue(tx.first)
        assertEquals(0L, tx.lastSentMono)
        assertEquals(960, tx.timestamp)
        assertEquals(0L, tx.sentPackets)
    }

    @Test
    fun txFrameState_successAdvancesSeqResetsFirstAndUsesGapForMarker() {
        val tx = TxFrameState(0xFFFF, 100)
        val p0 = tx.plan(1_000L, ackFresh = true)
        assertTrue(p0.marker)
        tx.complete(p0, encodedLen = 10, sent = true)
        tx.finishFrame()
        // seq 回绕 0xFFFF → 0
        assertEquals(0, tx.seq)
        assertFalse(tx.first)
        assertEquals(1_000L, tx.lastSentMono)
        assertEquals(1L, tx.sentPackets)
        assertEquals(580, tx.timestamp)

        // 距上次成功发送 <= RESYNC_GAP_MS：marker=false
        val gapBoundary = 1_000L + Udp2CalProtocol.RESYNC_GAP_MS
        assertFalse(tx.plan(gapBoundary, ackFresh = true).marker)
        // 超过阈值：marker=true（断流恢复）
        assertTrue(tx.plan(gapBoundary + 1, ackFresh = true).marker)

        val p1 = tx.plan(1_050L, ackFresh = true)
        assertEquals(0, p1.seq)
        tx.complete(p1, encodedLen = 10, sent = true)
        tx.finishFrame()
        assertEquals(1, tx.seq)
        assertEquals(580 + 480, tx.timestamp)
    }

    @Test
    fun txFrameState_timestampWrapAround() {
        // Int 自然回绕，不因溢出变为负数计算错误
        val seed = Int.MAX_VALUE - 100
        val tx = TxFrameState(1, seed)
        val p0 = tx.plan(0L, ackFresh = true)
        tx.complete(p0, encodedLen = 10, sent = true)
        tx.finishFrame()
        val expected = seed + Udp2CalProtocol.OPUS_FRAME_SAMPLES // Int overflow wraps
        assertEquals(expected, tx.timestamp)
        assertTrue(tx.timestamp < seed)

        // 逐帧推进 480，始终等价于 Int 回绕加法
        var expectedTs = expected
        repeat(10) {
            val p = tx.plan(it.toLong(), ackFresh = true)
            tx.complete(p, encodedLen = 10, sent = true)
            tx.finishFrame()
            expectedTs += Udp2CalProtocol.OPUS_FRAME_SAMPLES
            assertEquals(expectedTs, tx.timestamp)
        }
    }

    @Test
    fun txFrameState_sequenceWrapsAcrossManyPackets() {
        val tx = TxFrameState(0xFFFE, 0)
        var expectedSeq = 0xFFFE
        repeat(5) { i ->
            val plan = tx.plan(i.toLong(), ackFresh = true)
            assertEquals(expectedSeq, plan.seq)
            tx.complete(plan, encodedLen = 10, sent = true)
            tx.finishFrame()
            expectedSeq = (expectedSeq + 1) and 0xFFFF
            assertEquals(expectedSeq, tx.seq)
        }
    }

    @Test
    fun txFrameState_shortGapAfterDtxOrSendFailureSetsMarkerThenClears() {
        // 正常连续发送：除首包外 marker=0
        val tx = TxFrameState(10, 0)
        val p0 = tx.plan(1_000L, ackFresh = true)
        assertTrue(p0.marker)
        tx.complete(p0, encodedLen = 20, sent = true)
        tx.finishFrame()
        assertFalse(tx.gapPending)

        // 短断点 1：DTX/编码失败（encodedLen<=0），间隔仅 10 ms（远小于 200 ms）
        val p1 = tx.plan(1_010L, ackFresh = true)
        assertFalse(p1.marker)
        tx.complete(p1, encodedLen = 0, sent = true)
        tx.finishFrame()
        assertTrue(tx.gapPending)
        assertEquals(11, tx.seq) // 不占号（p0 成功后为 11）
        assertEquals(960, tx.timestamp) // 时间戳仍按帧推进（2 帧）

        // 断点后的首个成功包：marker=1，占号并清除 gapPending
        val p2 = tx.plan(1_020L, ackFresh = true)
        assertTrue("DTX 间隙后首包必须置 M=1", p2.marker)
        assertEquals(11, p2.seq)
        assertEquals(960, p2.timestamp)
        tx.complete(p2, encodedLen = 20, sent = true)
        tx.finishFrame()
        assertFalse(tx.gapPending)
        assertEquals(12, tx.seq)

        // 无断点连续发送：marker=0
        val p3 = tx.plan(1_030L, ackFresh = true)
        assertFalse(p3.marker)
        tx.complete(p3, encodedLen = 20, sent = true)
        tx.finishFrame()
        assertEquals(13, tx.seq)

        // 短断点 2：发送失败（含写头失败路径，统一走 sent=false）
        val p4 = tx.plan(1_040L, ackFresh = true)
        assertFalse(p4.marker)
        tx.complete(p4, encodedLen = 20, sent = false)
        tx.finishFrame()
        assertTrue(tx.gapPending)
        assertEquals(13, tx.seq)
        val p5 = tx.plan(1_050L, ackFresh = true)
        assertTrue("发送失败间隙后首包必须置 M=1", p5.marker)
        tx.complete(p5, encodedLen = 20, sent = true)
        tx.finishFrame()
        assertFalse(tx.gapPending)
        val p6 = tx.plan(1_060L, ackFresh = true)
        assertFalse(p6.marker)
    }

    @Test
    fun micSourceAttempts_fallbackPriorityTable() {
        val voice = micSourceAttempts(3001)
        assertEquals(
            listOf(
                MediaRecorder.AudioSource.VOICE_COMMUNICATION to AudioSource.SYSTEM_NS,
                MediaRecorder.AudioSource.MIC to AudioSource.SYSTEM_NS_FALLBACK,
            ),
            voice,
        )
        val unprocessed = micSourceAttempts(3003)
        assertEquals(
            listOf(
                MediaRecorder.AudioSource.UNPROCESSED to AudioSource.RAW_UNPROCESSED,
                MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT_FALLBACK,
            ),
            unprocessed,
        )
        val recognition = micSourceAttempts(3004)
        assertEquals(
            listOf(
                MediaRecorder.AudioSource.VOICE_RECOGNITION to AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT_FALLBACK,
            ),
            recognition,
        )
        assertEquals(
            listOf(MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT),
            micSourceAttempts(3002),
        )
    }

    @Test
    fun firstSuccessfulAttempt_fallsBackOnExceptionOrNull_andReturnsNullWhenAllFail() {
        val order = mutableListOf<Int>()
        val result = firstSuccessfulAttempt(listOf(1, 2, 3)) { i ->
            order.add(i)
            when (i) {
                1 -> throw IllegalStateException("startRecording failed")
                2 -> null
                else -> "ok-$i"
            }
        }
        assertEquals("ok-3", result)
        assertEquals(listOf(1, 2, 3), order)

        // 全部失败（含异常）返回 null，由调用方映射为 error_mic_init
        var attempts = 0
        val none = firstSuccessfulAttempt(listOf(1, 2)) {
            attempts++
            if (it == 1) throw UnsupportedOperationException() else null
        }
        assertNull(none)
        assertEquals(2, attempts)
    }

    @Test
    fun aecEnableResult_onlySuccessIsAccepted() {
        assertTrue(isAecEnableSuccess(AudioEffect.SUCCESS))
        assertFalse(isAecEnableSuccess(AudioEffect.ERROR_INVALID_OPERATION))
        assertFalse(isAecEnableSuccess(AudioEffect.ERROR_BAD_VALUE))
        assertFalse(isAecEnableSuccess(AudioEffect.ERROR_DEAD_OBJECT))
    }

    @Test
    fun txBitrate_kbpsFromBytesAndWindowNs_usesKbpsUnitsAndToleratesZeroWindow() {
        // 8000 B / 1 s = 64000 bit/s = 64.0 kbps（旧的 ×1e9 公式会误得 64000.0）
        assertEquals(64.0f, kbpsFromBytesAndWindowNs(8_000L, 1_000_000_000L), 0.0001f)
        // 256 帧 × 80 B ≈ 8000 B/s 量级：20480 B / 1 s = 163.84 kbps
        assertEquals(163.84f, kbpsFromBytesAndWindowNs(20_480L, 1_000_000_000L), 0.0001f)
        // 32 kbps 典型码率：1 s 窗口 4000 B，10 ms 窗口 40 B
        assertEquals(32.0f, kbpsFromBytesAndWindowNs(4_000L, 1_000_000_000L), 0.0001f)
        assertEquals(32.0f, kbpsFromBytesAndWindowNs(40L, 10_000_000L), 0.0001f)
        // 无数据为 0
        assertEquals(0.0f, kbpsFromBytesAndWindowNs(0L, 1_000_000_000L), 0.0001f)

        // 与旧公式 byteCount * 8f / elapsedMs 等价（窗口以毫秒计，>= 1 s 的统计窗口）
        for (bytes in longArrayOf(0L, 1L, 123L, 8_000L, 20_480L, 64_000L)) {
            val oldKbps = bytes * 8f / 1_000f
            val newKbps = kbpsFromBytesAndWindowNs(bytes, 1_000_000_000L)
            assertEquals(oldKbps, newKbps, 1e-4f)
        }
        val twoSecondOld = 8_000L * 8f / 2_000f
        assertEquals(twoSecondOld, kbpsFromBytesAndWindowNs(8_000L, 2_000_000_000L), 1e-4f)

        // windowNs=0（或负值）不得除零崩溃：按 1 ns 下限换算为有限值
        val zeroWindow = kbpsFromBytesAndWindowNs(8_000L, 0L)
        assertTrue(zeroWindow.isFinite() && zeroWindow > 0f)
        assertTrue(kbpsFromBytesAndWindowNs(8_000L, -5L).isFinite())
        assertEquals(zeroWindow, kbpsFromBytesAndWindowNs(8_000L, 1L), 0.0001f)
    }

    @Test
    fun txDiagnostic_avgFrameTimeUsAndAssemblePeak() {
        // 30 s 窗口 3000 帧（10 ms/帧），总耗时 30 s → 每帧 10000 µs
        assertEquals(10_000L, avgFrameTimeUs(30_000_000_000L, 3_000L))
        // 30 s 窗口 read 总耗时 0.3 s / 3000 帧 = 100 µs（旧口径会误算成 10）
        assertEquals(100L, avgFrameTimeUs(300_000_000L, 3_000L))
        // 无帧时不得除零
        assertEquals(0L, avgFrameTimeUs(1_000L, 0L))

        // 未满一帧的装配余量峰值：479 采样 → 9 ms（整帧 480 不再计入，故不会恒为 10 ms）
        assertEquals(0, assembleRemainderMs(0, Udp2CalProtocol.OPUS_SAMPLE_RATE))
        assertEquals(5, assembleRemainderMs(240, Udp2CalProtocol.OPUS_SAMPLE_RATE))
        assertEquals(9, assembleRemainderMs(479, Udp2CalProtocol.OPUS_SAMPLE_RATE))
    }
}
