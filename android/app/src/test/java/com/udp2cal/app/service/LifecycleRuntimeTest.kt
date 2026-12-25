package com.udp2cal.app.service

import android.content.Context
import com.udp2cal.app.FakeSharedPreferences
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * CaptureLifecycle 真实接线回归：parked stop、Wi-Fi 恢复竞态、恢复退避定时器、
 * 以及 start→start→stop 作废 explicit token 与 CaptureService 撤销接线。
 */
class LifecycleRuntimeTest {

    @Before
    fun setUp() {
        Prefs.bindForTest(FakeSharedPreferences())
    }

    private class FakeLock : LifecycleLock {
        @Volatile
        var released = false
        override val isHeld: Boolean get() = !released
        override fun release() {
            released = true
        }
    }

    private class FakeBridge(
        @Volatile var availability: (Set<Any>) -> Boolean = { false },
    ) : LifecycleBridge {
        override val appContext: Context? = null
        val wakeLocks = CopyOnWriteArrayList<FakeLock>()
        val wifiLocks = CopyOnWriteArrayList<FakeLock>()
        val finishedTokens = CopyOnWriteArrayList<Long>()
        var onFinish: (Long) -> Unit = {}

        override fun acquireWakeLock(): LifecycleLock = FakeLock().also { wakeLocks.add(it) }
        override fun acquireWifiLock(): LifecycleLock = FakeLock().also { wifiLocks.add(it) }
        override fun finishSession(token: Long) {
            finishedTokens.add(token)
            onFinish(token)
        }

        override fun isWifiAvailable(exclude: Set<Any>): Boolean = availability(exclude)
        override fun deviceId(): ByteArray = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)
    }

    private fun awaitUntil(timeoutMs: Long = 3_000, cond: () -> Boolean): Boolean {
        val deadline = System.nanoTime() + timeoutMs * 1_000_000
        while (System.nanoTime() < deadline) {
            if (cond()) return true
            Thread.sleep(5)
        }
        return cond()
    }

    private fun newLifecycle(
        scope: CoroutineScope,
        status: StatusBus,
        bridge: FakeBridge,
        runner: SessionRunner,
        baseBackoffMs: Long = 20L,
        logInfo: (String) -> Unit = {},
        onLogWarn: ((String) -> Unit)? = null,
    ): CaptureLifecycle = CaptureLifecycle(
        service = null,
        scope = scope,
        status = status,
        bridge = bridge,
        sessionRunner = runner,
        recoveryBaseBackoffMs = baseBackoffMs,
        logInfo = logInfo,
        logWarn = { msg, _ -> onLogWarn?.invoke(msg) },
        logError = { _, _ -> },
    )

    @Test(timeout = 15_000)
    fun wifiAvailable_whileOldCaptureFinishes_restartsAndCancelsRetry() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondStarted = CountDownLatch(1)
        val secondAccepted = AtomicBoolean(false)
        val oldTeardownEntered = CountDownLatch(1)
        val releaseOldTeardown = CountDownLatch(1)
        val logs = CopyOnWriteArrayList<String>()
        lateinit var lifecycle: CaptureLifecycle
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    try {
                        awaitCancellation()
                    } catch (e: CancellationException) {
                        // 旧 captureJob 在 finally 前的 NonCancellable 收尾里卡住
                        withContext(NonCancellable) {
                            oldTeardownEntered.countDown()
                            releaseOldTeardown.await(5, TimeUnit.SECONDS)
                        }
                        throw e
                    }
                }
                else -> {
                    secondAccepted.set(lc.acceptConnection("B", null))
                    secondStarted.countDown()
                    awaitCancellation()
                }
            }
        }
        lifecycle = newLifecycle(
            scope = scope,
            status = status,
            bridge = bridge,
            runner = runner,
            logInfo = { msg ->
                logs.add(msg)
                if (msg.contains("Wi-Fi 已恢复")) {
                    // 与旧两段式实现的竞态窗口对齐：锁已释放后才放行旧 finally，
                    // 并等待（固定实现应在锁内排好重启后由旧 finally 消费并启动新会话）
                    releaseOldTeardown.countDown()
                    secondStarted.await(800, TimeUnit.MILLISECONDS)
                }
            },
        )
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 1L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            networks.set(emptySet())
            lifecycle.handleWifiLost("A")
            assertTrue("旧 captureJob 应已在取消收尾中", oldTeardownEntered.await(2, TimeUnit.SECONDS))

            networks.set(setOf("B"))
            lifecycle.handleWifiAvailable("B")

            assertTrue("Wi-Fi 恢复后必须最终启动新会话（不能永久 parked）", secondStarted.await(2, TimeUnit.SECONDS))
            assertTrue("恢复期必须接受新网络 B 绑定", secondAccepted.get())
            assertEquals(2, started.get())
            assertTrue(logs.any { it.contains("Wi-Fi 已恢复") })
            // 恢复定时器已取消：等待超过退避窗口不得再触发额外启动
            Thread.sleep(120)
            assertEquals(2, started.get())
            assertTrue(status.value.isRunning)
        } finally {
            releaseOldTeardown.countDown()
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun parkedStop_viaRealStopCapture_finishesStatusAndForegroundToken() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val connected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            assertTrue(lc.acceptConnection("A", null))
            connected.countDown()
            awaitCancellation()
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 7L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))

            lifecycle.handleWifiLost("A")
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            // parked：仍保留会话意图与 Wi-Fi 专属错误，尚未结束
            assertTrue(status.value.isRunning)
            assertEquals(R.string.status_wifi_lost, status.value.errorRes)

            assertNull(lifecycle.stopCapture())
            assertEquals(listOf(7L), bridge.finishedTokens)
            val v = status.value
            assertFalse(v.isRunning)
            assertFalse(v.connected)
            assertFalse(v.reverseAudio)
            assertEquals(0f, v.reverseBitrateKbps)
            assertEquals("", v.reverseJitter)
            assertEquals(0, v.errorRes)
            assertTrue(v.errorArgs.isEmpty())
            assertTrue(bridge.wakeLocks.isNotEmpty() && bridge.wakeLocks.all { it.released })
            assertTrue(bridge.wifiLocks.isNotEmpty() && bridge.wifiLocks.all { it.released })
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun startStartStop_returnsDiscardedExplicitToken_andRevokeStopsForeground() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val gate = ForegroundGate()
        var fgStops = 0
        val t1 = gate.beginSession()
        gate.onStartCommand(true, 1, { true }, { fgStops++ }) as StartOutcome.Active
        assertTrue(gate.isForegroundActiveForTest())

        val bridge = FakeBridge(availability = { false })
        val finished = CopyOnWriteArrayList<Long>()
        bridge.onFinish = { token ->
            finished.add(token)
            gate.endSession(token) { fgStops++ }
        }
        val connected = CountDownLatch(1)
        val teardownEntered = CountDownLatch(1)
        val releaseTeardown = CountDownLatch(1)
        val starts = AtomicInteger(0)
        val runner = SessionRunner { lc, _ ->
            starts.incrementAndGet()
            assertTrue(lc.acceptConnection("A", null))
            connected.countDown()
            try {
                awaitCancellation()
            } catch (e: CancellationException) {
                withContext(NonCancellable) {
                    teardownEntered.countDown()
                    releaseTeardown.await(5, TimeUnit.SECONDS)
                }
                throw e
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = t1)
            assertTrue(connected.await(2, TimeUnit.SECONDS))

            // 旧 captureJob 仍在收尾时第二次 start：只登记为 explicit 重启排队
            val t2 = gate.beginSession()
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = t2)
            assertTrue(teardownEntered.await(2, TimeUnit.SECONDS))

            val discarded = lifecycle.stopCapture()
            assertEquals("stopCapture 必须返回尚未启动的 explicit token", t2, discarded)
            val self = mutableListOf<Int?>()
            assertTrue(
                revokeDiscardedSession(
                    gate = gate,
                    token = discarded!!,
                    stopForeground = { fgStops++ },
                    stopSelf = { self.add(it) },
                )
            )
            assertEquals(1, fgStops)
            assertEquals(listOf<Int?>(1), self)
            assertFalse(gate.isForegroundActiveForTest())

            releaseTeardown.countDown()
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            // 旧捕获任务 finally 用 t1 结束，被撤销后的代次拒绝；t2 从未启动
            assertEquals(1, starts.get())
            assertEquals(1, fgStops)
            assertTrue(finished.contains(t1))
            assertTrue(t2 !in finished)
            assertFalse(status.value.isRunning)
        } finally {
            releaseTeardown.countDown()
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun recoveryConnectFailure_retriesAfterBackoff_andAcceptsNewWifi() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondFailed = CountDownLatch(1)
        val thirdConnected = CountDownLatch(1)
        val thirdAccepted = AtomicBoolean(false)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    awaitCancellation()
                }
                2 -> {
                    lc.handleRecoveryConnectFailure()
                    secondFailed.countDown()
                }
                else -> {
                    thirdAccepted.set(lc.acceptConnection("B", null))
                    thirdConnected.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner, baseBackoffMs = 60L)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 11L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))

            networks.set(setOf("B"))
            lifecycle.handleWifiLost("A")
            assertTrue(secondFailed.await(2, TimeUnit.SECONDS))
            assertTrue("退避重试应最终重建并绑定新 Wi-Fi", thirdConnected.await(3, TimeUnit.SECONDS))
            assertTrue(thirdAccepted.get())
            assertEquals(3, started.get())
            assertTrue(status.value.isRunning)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun stopCapture_cancelsScheduledRecoveryRetry() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondFailed = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    awaitCancellation()
                }
                2 -> {
                    lc.handleRecoveryConnectFailure()
                    secondFailed.countDown()
                }
                else -> {
                    lc.acceptConnection("B", null)
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner, baseBackoffMs = 400L)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 11L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            networks.set(setOf("B"))
            lifecycle.handleWifiLost("A")
            assertTrue(secondFailed.await(2, TimeUnit.SECONDS))
            // 等失败任务 finally 收尾成 parked，再真正调用 stopCapture
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })

            assertNull(lifecycle.stopCapture())
            assertEquals(listOf(11L), bridge.finishedTokens)
            assertFalse(status.value.isRunning)
            // 等待超过退避窗口：已取消的定时器不得再启动新会话
            Thread.sleep(650)
            assertEquals(2, started.get())
            assertTrue(lifecycle.sessionJobs().isEmpty())
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun newStartCapture_cancelsOldRecoveryRetry_andStartsNewSession() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondFailed = CountDownLatch(1)
        val thirdConnected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    awaitCancellation()
                }
                2 -> {
                    lc.handleRecoveryConnectFailure()
                    secondFailed.countDown()
                }
                else -> {
                    lc.acceptConnection("B", null)
                    thirdConnected.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner, baseBackoffMs = 400L)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 11L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            networks.set(setOf("B"))
            lifecycle.handleWifiLost("A")
            assertTrue(secondFailed.await(2, TimeUnit.SECONDS))
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })

            // 新的用户会话取代旧的恢复等待：递增代次并取消旧恢复定时器
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 12L)
            assertTrue(thirdConnected.await(2, TimeUnit.SECONDS))
            assertEquals(3, started.get())
            // 等待超过旧退避窗口：旧定时器不得再额外启动
            Thread.sleep(650)
            assertEquals(3, started.get())
            assertTrue(status.value.isRunning)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }
}
