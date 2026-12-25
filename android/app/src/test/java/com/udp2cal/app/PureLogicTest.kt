package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class PureLogicTest {

    @Test
    fun targetIp_normalizationTrimsWhitespace() {
        assertEquals("192.168.1.5", normalizeTargetIpInput("  192.168.1.5 "))
        assertEquals("", normalizeTargetIpInput("  "))
    }

    @Test
    fun targetPort_normalization_fallsBackToDefaultOnInvalidText() {
        assertEquals(44044, normalizeTargetPortInput("44044"))
        assertEquals(5004, normalizeTargetPortInput(" 5004 "))
        assertEquals(1, normalizeTargetPortInput("1"))
        assertEquals(65535, normalizeTargetPortInput("65535"))

        val defaultPort = Udp2CalProtocol.DEFAULT_LISTEN_PORT
        assertEquals(defaultPort, normalizeTargetPortInput(""))
        assertEquals(defaultPort, normalizeTargetPortInput("   "))
        assertEquals(defaultPort, normalizeTargetPortInput("abc"))
        assertEquals(defaultPort, normalizeTargetPortInput("0"))
        assertEquals(defaultPort, normalizeTargetPortInput("70000"))
        assertEquals(defaultPort, normalizeTargetPortInput("-1"))
    }

    @Test
    fun blurredTargetInputs_areAlwaysParseable() {
        val ip = normalizeTargetIpInput(" 10.0.0.2 ")
        val port = normalizeTargetPortInput("abc")
        val parsed = parseTarget(ip, port.toString())
        assertNotNull(parsed)
        assertEquals("10.0.0.2" to Udp2CalProtocol.DEFAULT_LISTEN_PORT, parsed)

        // 空 IP 仍视为非法（开始按钮保持禁用）
        assertNull(parseTarget(normalizeTargetIpInput("  "), port.toString()))
    }

    @Test
    fun languageCommit_skipsNoOpAndOutOfRangeSelection() {
        val tags = listOf("", "en", "zh", "ja")
        assertNull(languageTagToCommit(0, tags, ""))
        assertNull(languageTagToCommit(2, tags, "zh"))
        assertEquals("en", languageTagToCommit(1, tags, ""))
        assertEquals("ja", languageTagToCommit(3, tags, ""))
        assertNull(languageTagToCommit(-1, tags, ""))
        assertNull(languageTagToCommit(4, tags, ""))
    }
}
