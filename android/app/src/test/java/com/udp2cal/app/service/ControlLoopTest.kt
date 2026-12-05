package com.udp2cal.app.service

import org.junit.Assert.assertEquals
import org.junit.Test

class ControlLoopTest {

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
}
