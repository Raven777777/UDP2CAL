package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PureLogicTest {

    private fun device(
        ip: String = "192.168.1.20",
        port: Int = 44044,
        id: Byte = 1,
        name: String = "PC",
        handle: Long = 0L,
    ) = DiscoveryManager.DiscoverResult(
        ip, port, ByteArray(8) { if (it == 7) id else 1 }, name, handle,
    )

    @Test
    fun shouldAutoScan_requiresHomeActiveNotRunningAndResumed() {
        assertTrue(shouldAutoScan(homeActive = true, isRunning = false, isResumed = true))
        assertFalse(shouldAutoScan(homeActive = false, isRunning = false, isResumed = true))
        assertFalse(shouldAutoScan(homeActive = true, isRunning = true, isResumed = true))
        assertFalse(shouldAutoScan(homeActive = true, isRunning = false, isResumed = false))
    }

    @Test
    fun isDiscoveredDeviceSelected_requiresMatchingIdWhenRecorded() {
        val a = device(ip = "192.168.1.20", port = 44044, id = 1)
        val b = device(ip = "192.168.1.20", port = 44044, id = 2)
        val idA = Udp2CalProtocol.deviceIdToString(a.deviceId)
        val idB = Udp2CalProtocol.deviceIdToString(b.deviceId)

        // IP/端口/deviceId 全匹配 → 选中
        assertTrue(isDiscoveredDeviceSelected(a, "192.168.1.20", "44044", idA))
        // 同地址换代：旧 deviceId 与当前设备不一致 → 不得显示选中
        assertFalse(isDiscoveredDeviceSelected(b, "192.168.1.20", "44044", idA))
        assertTrue(isDiscoveredDeviceSelected(b, "192.168.1.20", "44044", idB))
        // 手动配置（未记录 deviceId）：保持按 IP/端口高亮
        assertTrue(isDiscoveredDeviceSelected(a, "192.168.1.20", "44044", ""))
        // IP 或端口不匹配
        assertFalse(isDiscoveredDeviceSelected(a, "192.168.1.21", "44044", idA))
        assertFalse(isDiscoveredDeviceSelected(a, "192.168.1.20", "44045", idA))
    }

    @Test
    fun reconcileDiscoveredTargetIdentity_updatesChangedDeviceOrNetworkOnly() {
        val oldId = Udp2CalProtocol.deviceIdToString(ByteArray(8) { if (it == 7) 1 else 1 })
        val newDevice = device(ip = "192.168.1.20", port = 44044, id = 2, handle = 0x22L)
        val newId = Udp2CalProtocol.deviceIdToString(newDevice.deviceId)

        // 同地址换设备：deviceId 与命中网络句柄一起更新
        assertEquals(
            TargetIdentityUpdate(newId, 0x22L),
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = oldId,
                currentNetworkHandle = 0x11L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(newDevice),
            ),
        )
        // 同设备只换命中网络：更新句柄
        assertEquals(
            TargetIdentityUpdate(newId, 0x33L),
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = newId,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(device(ip = "192.168.1.20", port = 44044, id = 2, handle = 0x33L)),
            ),
        )
        // 设备与网络都没变：不写
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = newId,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(newDevice),
            )
        )
        // 设备暂时离线（IP:port 不在结果中）：保持原值
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = newId,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = emptyList(),
            )
        )
        // 手动配置（无已记录 deviceId）：不自动认领设备
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = "",
                currentNetworkHandle = 0L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(newDevice),
            )
        )
    }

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
    fun reconcileDiscoveredTargetIdentity_prefersKnownIdentityAndSkipsAmbiguousMatches() {
        val idA = Udp2CalProtocol.deviceIdToString(ByteArray(8) { if (it == 7) 1 else 1 })
        val idB = Udp2CalProtocol.deviceIdToString(ByteArray(8) { if (it == 7) 2 else 1 })
        val idC = Udp2CalProtocol.deviceIdToString(ByteArray(8) { if (it == 7) 3 else 1 })
        val a = device(ip = "192.168.1.20", port = 44044, id = 1, handle = 0x11L)
        val b = device(ip = "192.168.1.20", port = 44044, id = 2, handle = 0x22L)

        // 同 ip:port 两条且当前 deviceId 匹配其中一条：选中该条（句柄变化 → 更新）
        assertEquals(
            TargetIdentityUpdate(idB, 0x22L),
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idB,
                currentNetworkHandle = 0x33L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(a, b),
            ),
        )
        // deviceId 匹配优先于命中网络句柄匹配其他条目
        assertEquals(
            TargetIdentityUpdate(idA, 0x11L),
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idA,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(a, b),
            ),
        )
        // 当前 deviceId 不匹配任何一条，但非零命中网络句柄唯一匹配：认回该设备
        assertEquals(
            TargetIdentityUpdate(idB, 0x22L),
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idC,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(a, b),
            ),
        )
        // 多条且无任何身份线索：歧义，不更新
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idC,
                currentNetworkHandle = 0L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(a, b),
            )
        )
        // 网络句柄为 0 时不得把 0 == 0 当作身份匹配
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idC,
                currentNetworkHandle = 0L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(
                    device(ip = "192.168.1.20", port = 44044, id = 1, handle = 0L),
                    device(ip = "192.168.1.20", port = 44044, id = 2, handle = 0L),
                ),
            )
        )
        // 网络句柄匹配多条：歧义，不更新
        assertNull(
            reconcileDiscoveredTargetIdentity(
                currentDeviceId = idC,
                currentNetworkHandle = 0x22L,
                targetIp = "192.168.1.20",
                targetPort = 44044,
                results = listOf(
                    device(ip = "192.168.1.20", port = 44044, id = 1, handle = 0x22L),
                    device(ip = "192.168.1.20", port = 44044, id = 2, handle = 0x22L),
                ),
            )
        )
    }

    @Test
    fun targetIdentity_clearsOnlyOnRealNormalizedChange() {
        assertFalse(shouldClearTargetIdentity("192.168.1.20", 44044, "192.168.1.20", 44044))
        assertTrue(shouldClearTargetIdentity("192.168.1.20", 44044, "192.168.1.21", 44044))
        assertTrue(shouldClearTargetIdentity("192.168.1.20", 44044, "192.168.1.20", 44045))
        // 历史/外部写入的持久化 IP 带空白时，不应把归一化视为目标变化而丢失设备身份
        assertFalse(shouldClearTargetIdentity(" 192.168.1.20 ", 44044, "192.168.1.20", 44044))
        assertTrue(shouldClearTargetIdentity(" 192.168.1.20 ", 44044, "192.168.1.21", 44044))
    }

    @Test
    fun targetIdentity_ignoresSurroundingWhitespaceInPersistedIp() {
        assertFalse(shouldClearTargetIdentity("\t 192.168.1.20 ", 44044, "192.168.1.20", 44044))
        assertTrue(shouldClearTargetIdentity(" 192.168.1.20", 44044, "192.168.1.20", 44045))
    }

    @Test
    fun notifFlow_startsOnlyWhenMicGrantedNotStartedAndReturningFromAuth() {
        // 「去设置」授权返回：permissionDenied 已清但 awaitingSettingsReturn 仍为 true → 补跑
        assertTrue(
            shouldStartNotifFlow(
                micGranted = true,
                notifFlowStarted = false,
                awaitingSettingsReturn = true,
                micPermissionDenied = false,
            )
        )
        // 旧路径：权限被拒后重新授权
        assertTrue(
            shouldStartNotifFlow(
                micGranted = true,
                notifFlowStarted = false,
                awaitingSettingsReturn = false,
                micPermissionDenied = true,
            )
        )
        // 未授权 / 流程已启动 / 普通 onResume 均不触发
        assertFalse(
            shouldStartNotifFlow(
                micGranted = false,
                notifFlowStarted = false,
                awaitingSettingsReturn = true,
                micPermissionDenied = true,
            )
        )
        assertFalse(
            shouldStartNotifFlow(
                micGranted = true,
                notifFlowStarted = true,
                awaitingSettingsReturn = true,
                micPermissionDenied = true,
            )
        )
        assertFalse(
            shouldStartNotifFlow(
                micGranted = true,
                notifFlowStarted = false,
                awaitingSettingsReturn = false,
                micPermissionDenied = false,
            )
        )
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
