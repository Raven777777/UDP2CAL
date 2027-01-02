package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioPlayerHeadTest {

    @Test
    fun int32Wrap_acrossSignBoundary_advancesByOne() {
        val next = advancePlaybackHead(
            PlaybackHeadState(headRaw = 0x7FFFFFFF, headFrames = 1_000L),
            0x80000000.toInt(),
        )
        assertEquals(0x80000000.toInt(), next.headRaw)
        assertEquals(1_001L, next.headFrames)
    }

    @Test
    fun int32Wrap_fromMinusOneToOne_advancesByTwo() {
        val next = advancePlaybackHead(
            PlaybackHeadState(headRaw = 0xFFFFFFFF.toInt(), headFrames = 50L),
            1,
        )
        assertEquals(1, next.headRaw)
        assertEquals(52L, next.headFrames)
    }

    @Test
    fun backwardRaw_doesNotAdvance_butSubsequentProgressResumesFromNewRaw() {
        val back = advancePlaybackHead(
            PlaybackHeadState(headRaw = 100, headFrames = 10L),
            90,
        )
        assertEquals(90, back.headRaw)
        assertEquals(10L, back.headFrames)

        val resumed = advancePlaybackHead(back, 100)
        assertEquals(100, resumed.headRaw)
        assertEquals(20L, resumed.headFrames)
    }

    @Test
    fun unchangedRaw_doesNotAdvance() {
        val same = advancePlaybackHead(
            PlaybackHeadState(headRaw = 123, headFrames = 7L),
            123,
        )
        assertEquals(123, same.headRaw)
        assertEquals(7L, same.headFrames)
    }

    /**
     * 起播阈值必须 ≤ 请求的缓冲帧数，且严格低于解码侧生产门限：
     * 解码侧在 `pendingFrames` 达到 `DECODE_LIMIT_MS` 后停止生产（Android
     * 用 `pendingFrames` 充当 ring_ms），若起播阈值更高，AudioTrack 等不到
     * 起播阈值、解码侧又不再写入，双方死锁（Android 17 默认阈值 = 245 ms
     * 分配缓冲时复现的反向无声）。
     */
    @Test
    fun startThreshold_fitsRequestedBuffer_andBelowDecodeCeiling() {
        val threshold = AudioPlayer.startThresholdFramesFor(AudioPlayer.BUFFER_FRAMES)
        assertEquals(Udp2CalProtocol.OPUS_FRAME_SAMPLES, threshold)
        assertTrue(threshold in 1..AudioPlayer.BUFFER_FRAMES)
        val thresholdMs = threshold * 1000L / Udp2CalProtocol.OPUS_SAMPLE_RATE
        assertTrue(thresholdMs < Udp2CalProtocol.DECODE_LIMIT_MS)
    }

    @Test
    fun startThresholdFor_clampsToRequestedBuffer() {
        assertEquals(120, AudioPlayer.startThresholdFramesFor(120))
        assertEquals(AudioPlayer.START_THRESHOLD_FRAMES, AudioPlayer.startThresholdFramesFor(0))
    }

    @Test
    fun cumulativeTimestampFrames_keepsCumulativeHeadBaseAfterRecover() {
        assertEquals(0L, cumulativeTimestampFrames(0L, 0L))
        assertEquals(1_000L, cumulativeTimestampFrames(0L, 1_000L))
        assertEquals(1_480L, cumulativeTimestampFrames(480L, 1_000L))
    }

    @Test
    fun rateLimitedLog_firstAllowedThenAtMostOncePerInterval() {
        val gate = RateLimitedLog(5_000L)
        assertTrue(gate.allow(100L))
        assertFalse(gate.allow(101L))
        assertFalse(gate.allow(5_099L))
        assertTrue(gate.allow(5_100L))
        assertFalse(gate.allow(5_200L))
        // 单调钟异常回退不永久卡死日志
        assertTrue(gate.allow(10L))
    }

}
