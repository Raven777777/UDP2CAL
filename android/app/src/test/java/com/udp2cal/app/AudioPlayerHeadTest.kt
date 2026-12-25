package com.udp2cal.app

import org.junit.Assert.assertEquals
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
}
