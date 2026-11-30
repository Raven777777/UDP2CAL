package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Test

class StandbySvgMathTest {
    private val values = floatArrayOf(0f, 3f, 0f, -3f, 0f)

    @Test
    fun keyframes_areEvenlySpaced() {
        assertEquals(0f, svgKeyframe(values, 0f) { it }, 0.0001f)
        assertEquals(3f, svgKeyframe(values, 0.25f) { it }, 0.0001f)
        assertEquals(-3f, svgKeyframe(values, 0.75f) { it }, 0.0001f)
        assertEquals(-1.5f, svgKeyframe(values, 0.875f) { it }, 0.0001f)
    }

    @Test
    fun keySpline_isEaseInOut() {
        assertEquals(0f, svgEase(0f), 0.0001f)
        assertEquals(0.5f, svgEase(0.5f), 0.0001f)
        assert(svgEase(0.25f) < 0.25f)
        assert(svgEase(0.75f) > 0.75f)
    }
}
