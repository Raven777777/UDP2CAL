package com.udp2cal.app.service

import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Udp2CalProtocol
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
}
