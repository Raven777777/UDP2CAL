package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class TargetAddressTest {

    @Test
    fun blankIp_isRejected() {
        assertNull(parseTarget("", "44044"))
        assertNull(parseTarget("   ", "44044"))
    }

    @Test
    fun validIpv4_trimsIpAndPort() {
        assertEquals("192.168.1.5" to 5004, parseTarget(" 192.168.1.5 ", " 5004 "))
    }

    @Test
    fun blankPort_usesDefault() {
        assertEquals(
            "10.0.0.2" to Udp2CalProtocol.DEFAULT_LISTEN_PORT,
            parseTarget("10.0.0.2", "  ")
        )
    }

    @Test
    fun invalidPort_isRejected() {
        assertNull(parseTarget("10.0.0.2", "0"))
        assertNull(parseTarget("10.0.0.2", "65536"))
        assertNull(parseTarget("10.0.0.2", "abc"))
    }
}
