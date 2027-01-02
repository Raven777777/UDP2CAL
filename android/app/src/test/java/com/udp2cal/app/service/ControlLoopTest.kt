package com.udp2cal.app.service

import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.FakeSharedPreferences
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.SenderSessionGuard
import com.udp2cal.app.Udp2CalProtocol
import com.udp2cal.app.UdpSender
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class ControlLoopTest {

    private fun cfg(
        bitrateKbps: Int = 128,
        complexity: Int = 3,
        signal: Int = 3001,
        bandwidth: Int = 1105,
        dtx: Int = 0,
        vbr: Int = 0,
        vbrConstraint: Int = 0,
        fec: Int = 0,
        packetLoss: Int = 5,
    ) = EncoderCfg(
        bitrateKbps = bitrateKbps,
        complexity = complexity,
        signal = signal,
        bandwidth = bandwidth,
        dtx = dtx,
        vbr = vbr,
        vbrConstraint = vbrConstraint,
        fec = fec,
        packetLoss = packetLoss,
    )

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

    @Test
    fun connectOpusFlags_table() {
        assertEquals(0, connectOpusFlags(cfg()))
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR,
            connectOpusFlags(cfg(vbr = 1)),
        )
        // DTX 强制 VBR，即使 cfg.vbr 未归一为 1
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX,
            connectOpusFlags(cfg(dtx = 1, vbr = 0)),
        )
        // 约束位只在 VBR 开启时置位
        assertEquals(0, connectOpusFlags(cfg(vbr = 0, dtx = 0, vbrConstraint = 1)))
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT,
            connectOpusFlags(cfg(vbr = 1, vbrConstraint = 1)),
        )
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX or Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT,
            connectOpusFlags(cfg(vbr = 0, dtx = 1, vbrConstraint = 1)),
        )
        // FEC 由 fec > 0 决定
        assertEquals(Udp2CalProtocol.OPUS_FLAG_FEC, connectOpusFlags(cfg(fec = 1)))
        assertEquals(Udp2CalProtocol.OPUS_FLAG_FEC, connectOpusFlags(cfg(fec = 2)))
        assertEquals(0, connectOpusFlags(cfg(fec = 0)))
        // 组合（规范 §5.8 向量：VBR+DTX，bitrate auto，complexity=3，voice，FB，loss=5）
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX,
            connectOpusFlags(cfg(vbr = 1, dtx = 1)),
        )
    }

    @Test
    fun buildConnectPayload_encodesAllFieldsAccordingToSpec() {
        val encoded = buildConnectPayloadFor(
            reversePort = 50000,
            forwardSsrc = 0x11223344,
            cfg = cfg(
                bitrateKbps = 128,
                complexity = 3,
                signal = 3001,
                bandwidth = 1105,
                dtx = 1,
                vbr = 0,
                vbrConstraint = 1,
                fec = 2,
                packetLoss = 5,
            ),
        )
        assertNotNull(encoded)
        assertEquals(Udp2CalProtocol.CONNECT_PAYLOAD_SIZE, encoded!!.size)
        val decoded = Udp2CalProtocol.ConnectPayload.decode(encoded, 0, encoded.size)
        assertNotNull(decoded)
        decoded!!
        assertEquals(50000, decoded.reversePort)
        assertEquals(0x11223344, decoded.forwardSsrc)
        assertEquals(Udp2CalProtocol.OPUS_PAYLOAD_TYPE, decoded.payloadType)
        assertEquals(Udp2CalProtocol.OPUS_FRAME_MS, decoded.frameMs)
        assertEquals(3, decoded.complexity)
        assertEquals(1, decoded.signal) // 3001 → voice
        assertEquals(4, decoded.bandwidth) // 1105 → fullband
        assertEquals(
            Udp2CalProtocol.OPUS_FLAG_VBR or Udp2CalProtocol.OPUS_FLAG_DTX or
                Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT or Udp2CalProtocol.OPUS_FLAG_FEC,
            decoded.opusFlags,
        )
        assertEquals(128, decoded.bitrateKbps)
        assertEquals(5, decoded.packetLoss)
    }

    @Test
    fun buildConnectPayload_bitrateNormalizedAndDefaults() {
        // bitrate 0（自动）→ 512；>512 → 512
        val auto = buildConnectPayloadFor(1234, 1, cfg(bitrateKbps = 0))!!
        assertEquals(512, Udp2CalProtocol.ConnectPayload.decode(auto, 0, auto.size)!!.bitrateKbps)
        val huge = buildConnectPayloadFor(1234, 1, cfg(bitrateKbps = 999))!!
        assertEquals(512, Udp2CalProtocol.ConnectPayload.decode(huge, 0, huge.size)!!.bitrateKbps)

        // 未知 signal/bandwidth 保守落音乐/全带宽；complexity 0 为规范允许的默认值
        val fallback = buildConnectPayloadFor(
            reversePort = 0, // reverse_port=0 合法（不接收反向）
            forwardSsrc = 7,
            cfg = cfg(complexity = 0, signal = 9999, bandwidth = 0, packetLoss = 0),
        )!!
        val d = Udp2CalProtocol.ConnectPayload.decode(fallback, 0, fallback.size)!!
        assertEquals(0, d.reversePort)
        assertEquals(0, d.complexity)
        assertEquals(2, d.signal)
        assertEquals(4, d.bandwidth)
        assertEquals(0, d.packetLoss)
        assertTrue(d.isValid())
    }

    @Test
    fun buildConnectPayload_invalidConfigReturnsNull() {
        // forward_ssrc == 0 不合法
        assertNull(buildConnectPayloadFor(50000, 0, cfg()))
        // 越界 packetLoss / complexity（isValid 必须先拦截，不得伪造全零负载）
        assertNull(buildConnectPayloadFor(50000, 1, cfg(packetLoss = 101)))
        assertNull(buildConnectPayloadFor(50000, 1, cfg(packetLoss = -1)))
        assertNull(buildConnectPayloadFor(50000, 1, cfg(complexity = 11)))
    }

    @Test
    fun controlExitReset_onlyWritesForConnectedCurrentSession() {
        // 当前会话正常退出（停止/取消/异常）：已连接则复位
        assertTrue(shouldResetControlStatusOnExit(connected = true, isCurrentSession = true))
        // 旧会话滞留的控制环迟到收尾：会话已换代，不得覆盖新会话状态
        assertFalse(shouldResetControlStatusOnExit(connected = true, isCurrentSession = false))
        // 本就未连接：无需写入
        assertFalse(shouldResetControlStatusOnExit(connected = false, isCurrentSession = true))
        assertFalse(shouldResetControlStatusOnExit(connected = false, isCurrentSession = false))
    }

    @Test(timeout = 5_000)
    fun controlLoop_unboundSessionUnsafe_abortsBeforeConnectAndInvokesCallback() = runBlocking {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val reverse = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = Dispatchers.Unconfined,
            clock = { 0L },
            decoderFactory = { throw AssertionError("不应创建反向解码器") },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val checks = AtomicInteger(0)
        val callbacks = AtomicInteger(0)
        val loop = ControlLoop(
            sender = sender,
            status = status,
            reverse = reverse,
            isWifiAwaitingReconnect = { false },
            isCurrentSession = { true },
            isUnboundSessionUnsafe = { checks.incrementAndGet(); true },
            onUnboundSessionUnsafe = { callbacks.incrementAndGet() },
        )
        try {
            // 检测为 unsafe 时必须在发送 CONNECT 前 return：本测试 sender 未 connect
            // （forwardSsrc==0），若继续走发送路径会触碰未模拟的 Android Log 桩并抛错。
            withTimeout(2_000) { loop.run() }
            // 回调未 park 且谓词恒为 true：回调后复查谓词仍不安全才退出（2 次调用）
            assertEquals(2, checks.get())
            assertEquals(1, callbacks.get())
        } finally {
            scope.cancel()
            sender.close()
        }
    }

    private fun newReverse(status: StatusBus, scope: CoroutineScope): ReverseLink = ReverseLink(
        context = null,
        status = status,
        scope = scope,
        rxDispatcher = Dispatchers.Unconfined,
        playDispatcher = Dispatchers.Unconfined,
        clock = { 0L },
        decoderFactory = { throw AssertionError("不应创建反向解码器") },
        waterTargetMsProvider = { 120 },
        logError = { _, _ -> },
        logWarn = {},
        logInfo = {},
    )

    @Test(timeout = 5_000)
    fun controlLoop_unboundSessionUnsafe_routeRecoveredAfterCallback_keepsLoopRunning() = runBlocking {
        // 让后续 CONNECT 构造路径可走通（不触碰未模拟的 Prefs/SSRC 日志桩）
        Prefs.bindForTest(FakeSharedPreferences())
        val status = StatusBus()
        val reverseScope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val guardField = UdpSender::class.java.getDeclaredField("guard").apply { isAccessible = true }
        val guard = guardField.get(sender) as SenderSessionGuard
        guard.beginConnect(0x11223344, null)
        val reverse = newReverse(status, reverseScope)

        val checks = AtomicInteger(0)
        val callbacks = AtomicInteger(0)
        val routeSafe = AtomicBoolean(false)
        val secondCheck = CountDownLatch(1)
        val loop = ControlLoop(
            sender = sender,
            status = status,
            reverse = reverse,
            isWifiAwaitingReconnect = { false },
            isCurrentSession = { true },
            isUnboundSessionUnsafe = {
                checks.incrementAndGet()
                if (!routeSafe.get()) {
                    true
                } else {
                    secondCheck.countDown()
                    false
                }
            },
            onUnboundSessionUnsafe = {
                callbacks.incrementAndGet()
                // 模拟回调重新探测时默认路由已恢复安全（park 不生效）
                routeSafe.set(true)
            },
        )
        val loopScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val job = loopScope.launch { loop.run() }
        try {
            assertTrue(
                "回调后路由已恢复安全：控制环必须复查谓词继续运行，不得无条件 return",
                secondCheck.await(2, TimeUnit.SECONDS),
            )
            assertEquals(1, callbacks.get())
            Thread.sleep(50)
            assertTrue("控制环不得在路由恢复安全后退出（半死会话）", job.isActive)
            assertFalse(job.isCompleted)
        } finally {
            job.cancelAndJoin()
            loopScope.cancel()
            reverseScope.cancel()
            sender.close()
        }
    }

    @Test(timeout = 5_000)
    fun controlLoop_unboundSessionUnsafe_callbackCancelsLoop_exitsWithoutRecheck() = runBlocking {
        val status = StatusBus()
        val reverseScope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val reverse = newReverse(status, reverseScope)
        val checks = AtomicInteger(0)
        val callbacks = AtomicInteger(0)
        val parent = Job()
        val loopScope = CoroutineScope(parent + Dispatchers.Unconfined)
        val loop = ControlLoop(
            sender = sender,
            status = status,
            reverse = reverse,
            isWifiAwaitingReconnect = { false },
            isCurrentSession = { true },
            isUnboundSessionUnsafe = { checks.incrementAndGet(); true },
            onUnboundSessionUnsafe = {
                callbacks.incrementAndGet()
                // 模拟 park 成功：captureJob 被取消，控制环随之取消（isActive=false）
                parent.cancel()
            },
        )
        try {
            val job = loopScope.launch { loop.run() }
            withTimeout(2_000) { job.join() }
            assertTrue(job.isCancelled || job.isCompleted)
            assertFalse(job.isActive)
            assertEquals("isActive=false 时应短路，不再复查谓词", 1, checks.get())
            assertEquals(1, callbacks.get())
        } finally {
            reverseScope.cancel()
            sender.close()
        }
    }

    @Test(timeout = 5_000)
    fun controlLoop_disconnectWhileUnsafe_doesNotOverwriteCellularBlocked() = runBlocking {
        Prefs.bindForTest(FakeSharedPreferences())
        val status = StatusBus()
        val reverseScope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val now = AtomicLong(1_000L)
        val sender = UdpSender("127.0.0.1", 44044, clock = { now.get() })
        val guardField = UdpSender::class.java.getDeclaredField("guard").apply { isAccessible = true }
        val guard = guardField.get(sender) as SenderSessionGuard
        val gen = guard.beginConnect(0x11223344, null)
        assertTrue(guard.commitAck(gen, 0x11223344, 0))
        val reverse = newReverse(status, reverseScope)

        val checks = AtomicInteger(0)
        val callbacks = AtomicInteger(0)
        val disconnectedSeen = AtomicBoolean(false)
        val loop = ControlLoop(
            sender = sender,
            status = status,
            reverse = reverse,
            isWifiAwaitingReconnect = { false },
            isCurrentSession = { true },
            isUnboundSessionUnsafe = {
                // 第 1 次：首轮 CONNECT 前路由安全；之后断连复核时为不安全
                checks.incrementAndGet() > 1
            },
            onUnboundSessionUnsafe = {
                callbacks.incrementAndGet()
                status.update {
                    it.copy(
                        connected = false,
                        reverseAudio = false,
                        bitrateKbps = 0f,
                        errorRes = R.string.status_cellular_blocked,
                        errorArgs = emptyList(),
                    )
                }
            },
        )
        val loopScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val observerScope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val observer = observerScope.launch {
            status.flow.collect { v ->
                if (v.errorRes == R.string.status_disconnected_waiting ||
                    v.errorRes == R.string.status_wifi_lost
                ) {
                    disconnectedSeen.set(true)
                }
            }
        }
        val job = loopScope.launch { loop.run() }
        try {
            val deadline = System.nanoTime() + 2_000_000_000L
            while (!status.value.connected && System.nanoTime() < deadline) Thread.sleep(1)
            assertTrue("首轮 ACK 新鲜应写入 connected=true", status.value.connected)
            // ACK 过期：下一 tick 进入断连分支；此时谓词为不安全，不得覆盖 park 状态
            now.set(10_000L)
            job.join()
            assertEquals(1, callbacks.get())
            assertEquals("断连写状态前应复查谓词（分支内 1 次 + 复查 1 次）", 3, checks.get())
            assertEquals(R.string.status_cellular_blocked, status.value.errorRes)
            assertFalse("不得写入通用断连错误", disconnectedSeen.get())
        } finally {
            observer.cancel()
            job.cancelAndJoin()
            observerScope.cancel()
            loopScope.cancel()
            reverseScope.cancel()
            sender.close()
        }
    }
}
