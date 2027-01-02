package com.udp2cal.app.service

import android.content.Context
import com.udp2cal.app.FakeSharedPreferences
import com.udp2cal.app.HomeNoticeState
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.UdpSender
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.util.concurrent.ConcurrentLinkedQueue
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
        @Volatile var defaultRouteUnsafe: Boolean = false,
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
        override fun isDefaultRouteUnsafe(): Boolean = defaultRouteUnsafe
    }

    /** 可手动排空的单线程调度器：把 ATOMIC launch 的启动体卡在队列里，直到测试放行 */
    private class QueueDispatcher : CoroutineDispatcher() {
        private val queue = ConcurrentLinkedQueue<Runnable>()
        override fun dispatch(context: kotlin.coroutines.CoroutineContext, block: Runnable) {
            queue.add(block)
        }
        fun poll(): Runnable? = queue.poll()
    }

    private fun awaitDrain(
        lifecycle: CaptureLifecycle,
        dispatcher: QueueDispatcher,
        timeoutMs: Long = 3_000,
    ): Boolean {
        val deadline = System.nanoTime() + timeoutMs * 1_000_000
        while (System.nanoTime() < deadline) {
            val task = dispatcher.poll()
            if (task != null) {
                task.run()
                continue
            }
            if (lifecycle.sessionJobs().isEmpty()) return true
            Thread.sleep(2)
        }
        return lifecycle.sessionJobs().isEmpty()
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
    fun unboundDefaultRouteSession_ignoresWifiLostAndAvailable() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val connected = CountDownLatch(1)
        val cancelled = CountDownLatch(1)
        val started = AtomicInteger(0)
        // 真实 UdpSender 的 boundNetwork 为 null（未绑定默认路由），与生产回退路径一致
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        val runner = SessionRunner { lc, _ ->
            started.incrementAndGet()
            // null 代表未绑定默认路由（无 Wi-Fi，或 Wi-Fi 绑定失败回退默认路由）
            assertTrue(lc.acceptConnection(null, sender))
            connected.countDown()
            try {
                awaitCancellation()
            } finally {
                cancelled.countDown()
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 21L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))

            // 非承载 Wi-Fi 的 onLost/onAvailable 不应取消/重启未绑定默认路由会话
            lifecycle.handleWifiLost("A")
            lifecycle.handleWifiAvailable("B")
            assertFalse(
                "未绑定默认路由会话不得因无关 Wi-Fi 丢失被取消",
                cancelled.await(150, TimeUnit.MILLISECONDS),
            )
            assertTrue(lifecycle.sessionJobs().isNotEmpty())
            assertEquals(1, started.get())
            assertTrue(status.value.isRunning)
            assertTrue(bridge.finishedTokens.isEmpty())
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
            sender.close()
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

    @Test(timeout = 15_000)
    fun restartAndFailureEnd_clearConnectedFlagButKeepFailureError() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val firstConnected = CountDownLatch(1)
        val firstSawConnected = AtomicBoolean(false)
        val secondStarted = CountDownLatch(1)
        val secondSawConnectedAtStart = AtomicBoolean(true)
        val started = AtomicInteger(0)
        lateinit var lifecycle: CaptureLifecycle
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    status.update { it.copy(connected = true, reverseAudio = true, bitrateKbps = 32f) }
                    firstSawConnected.set(status.value.connected)
                    firstConnected.countDown()
                    awaitCancellation()
                }
                else -> {
                    // 新 captureJob 的起始 status.update 必须先把 connected 复位：
                    // connect() 期间（最长 3 s DNS）不得继续显示上一次会话的“已连接”。
                    secondSawConnectedAtStart.set(status.value.connected)
                    status.update { it.copy(connected = true, reverseAudio = true) }
                    secondStarted.countDown()
                    // 模拟采集读失败：errorRes 必须保留，连接态由回调/收尾复位
                    lc.onCaptureStalled()
                }
            }
        }
        lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 31L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            assertTrue(firstSawConnected.get())

            assertTrue("会话运行中参数变化应触发重启", lifecycle.requestLinkRestart())
            assertTrue(secondStarted.await(2, TimeUnit.SECONDS))
            assertFalse("重启后的新会话在 connect 前不得残留 connected=true", secondSawConnectedAtStart.get())

            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            val v = status.value
            assertFalse(v.isRunning)
            assertFalse("会话失败结束后 connected 必须复位", v.connected)
            assertFalse(v.reverseAudio)
            assertEquals(0f, v.bitrateKbps)
            assertEquals("读失败的受控错误必须保留", R.string.error_mic_read, v.errorRes)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun stopAfterDisconnect_clearsErrorAndDoesNotReplayBanner() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val connected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            assertTrue(lc.acceptConnection("A", null))
            // 模拟 ControlLoop 断连写入：isRunning 仍为 true，errorRes 为“已断开，等待重连”
            status.update {
                it.copy(
                    isRunning = true,
                    connected = true,
                    bitrateKbps = 64f,
                    errorRes = R.string.status_disconnected_waiting,
                    errorArgs = listOf("x"),
                )
            }
            connected.countDown()
            awaitCancellation()
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 41L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))

            // UI 先弹出断连提示，3 s 到期后抑制同 key 错误
            var notice = HomeNoticeState()
                .onServiceStatus(status.value.errorRes, status.value.errorArgs)
            assertTrue(notice.banner.hasContent)
            assertEquals(R.string.status_disconnected_waiting, notice.banner.errorRes)
            notice = notice.onBannerTimeout(notice.banner)

            assertNull(lifecycle.stopCapture())
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })

            val v = status.value
            assertFalse(v.isRunning)
            assertFalse(v.connected)
            assertFalse(v.reverseAudio)
            assertEquals("用户停止必须清除断连错误", 0, v.errorRes)
            assertTrue(v.errorArgs.isEmpty())
            assertEquals("用户停止必须重置码率", 0f, v.bitrateKbps)

            // 停止落终态后再次发射：旧“已断开，等待重连”不得重新弹成 banner
            val after = notice.onServiceStatus(v.errorRes, v.errorArgs)
            assertFalse(after.banner.hasContent)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun queuedRestart_refreshesTestToneSnapshot() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        Prefs.testToneMode = false
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val teardownEntered = CountDownLatch(1)
        val releaseTeardown = CountDownLatch(1)
        val secondStarted = CountDownLatch(1)
        val secondTestTone = AtomicBoolean(true)
        val runner = SessionRunner { lc, params ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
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
                else -> {
                    secondTestTone.set(params.testTone)
                    assertTrue(lc.acceptConnection("A", null))
                    secondStarted.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 51L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))

            // 第一次切换测试音 → 重启排队并取消旧任务（旧任务收尾被门闩挡住）
            Prefs.testToneMode = true
            assertTrue(lifecycle.requestLinkRestart())
            assertTrue(teardownEntered.await(2, TimeUnit.SECONDS))

            // 排队期间再次切换测试音：pendingRestart 快照必须刷新，而不是沿用 true
            Prefs.testToneMode = false
            assertFalse("已有重启在途时应静默返回 false", lifecycle.requestLinkRestart())
            releaseTeardown.countDown()
            assertTrue(secondStarted.await(2, TimeUnit.SECONDS))
            assertEquals(2, started.get())
            assertFalse("排队重启应使用最新测试音开关", secondTestTone.get())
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
    fun unboundDefaultRouteUnsafe_parksAndRestartsWhenSafe() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val firstCancelled = CountDownLatch(1)
        val secondConnected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection(null, null))
                    status.update {
                        it.copy(
                            connected = true,
                            reverseAudio = true,
                            bitrateKbps = 64f,
                            reverseBitrateKbps = 24f,
                            reverseJitter = "late",
                        )
                    }
                    firstConnected.countDown()
                    try {
                        awaitCancellation()
                    } finally {
                        firstCancelled.countDown()
                    }
                }
                else -> {
                    assertTrue(lc.acceptConnection(null, null))
                    secondConnected.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 71L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))

            // 未绑定默认路由会话：默认路由切到蜂窝/无法确认 → 立即停采挂起（不再发包）
            bridge.defaultRouteUnsafe = true
            lifecycle.handleDefaultRouteChanged()
            assertTrue(firstCancelled.await(2, TimeUnit.SECONDS))
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            val parked = status.value
            assertTrue("默认路由不安全时应保留会话意图并挂起", parked.isRunning)
            assertFalse(parked.connected)
            assertFalse(parked.reverseAudio)
            assertEquals("挂起等待期间码率必须清零", 0f, parked.bitrateKbps)
            assertEquals(0f, parked.reverseBitrateKbps)
            assertEquals("", parked.reverseJitter)
            assertEquals(R.string.status_cellular_blocked, parked.errorRes)
            assertTrue("挂起期间不得结束前台会话", bridge.finishedTokens.isEmpty())
            assertEquals(1, started.get())

            // 默认路由恢复安全 → 自动重建会话
            bridge.defaultRouteUnsafe = false
            lifecycle.handleDefaultRouteChanged()
            assertTrue(secondConnected.await(2, TimeUnit.SECONDS))
            assertEquals(2, started.get())
            assertTrue(status.value.isRunning)
            assertEquals(0, status.value.errorRes)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun defaultRouteUnsafe_ignoredForWifiBoundSession_andSafeRouteIsNoopForSafeUnbound() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { true })
        val connected = CountDownLatch(1)
        val cancelled = CountDownLatch(1)
        val started = AtomicInteger(0)
        val runner = SessionRunner { lc, _ ->
            started.incrementAndGet()
            // 绑定到 Wi-Fi 的会话：包被钉在 Wi-Fi socket 上，不受默认路由影响
            assertTrue(lc.acceptConnection("A", null))
            connected.countDown()
            try {
                awaitCancellation()
            } finally {
                cancelled.countDown()
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 72L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))
            bridge.defaultRouteUnsafe = true
            lifecycle.handleDefaultRouteChanged()
            assertFalse(
                "已绑定 Wi-Fi 的会话不得因默认路由变化被取消",
                cancelled.await(150, TimeUnit.MILLISECONDS),
            )
            assertEquals(1, started.get())
            assertTrue(lifecycle.sessionJobs().isNotEmpty())
            assertTrue(bridge.finishedTokens.isEmpty())
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun defaultRouteSafe_whileParkedTeardownInFlight_restartsAfterFinally() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val teardownEntered = CountDownLatch(1)
        val releaseTeardown = CountDownLatch(1)
        val secondStarted = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection(null, null))
                    firstConnected.countDown()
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
                else -> {
                    assertTrue(lc.acceptConnection(null, null))
                    secondStarted.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 73L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            bridge.defaultRouteUnsafe = true
            lifecycle.handleDefaultRouteChanged()
            assertTrue(teardownEntered.await(2, TimeUnit.SECONDS))

            // 旧 captureJob 尚在 NonCancellable 收尾：安全路由恢复应排队重启而非丢失
            bridge.defaultRouteUnsafe = false
            lifecycle.handleDefaultRouteChanged()
            releaseTeardown.countDown()
            assertTrue(secondStarted.await(2, TimeUnit.SECONDS))
            assertEquals(2, started.get())
            assertTrue(status.value.isRunning)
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
    fun abortSessionWithError_preservesErrorThroughFinally() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val connected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            assertTrue(lc.acceptConnection("A", null))
            status.update {
                it.copy(
                    connected = true,
                    reverseAudio = true,
                    bitrateKbps = 64f,
                    reverseBitrateKbps = 24f,
                    reverseJitter = "late",
                )
            }
            connected.countDown()
            awaitCancellation()
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 81L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))

            val discarded = lifecycle.abortSessionWithError(
                R.string.error_mic_init_denied,
                listOf("mic"),
            )
            assertNull(discarded)
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            val v = status.value
            assertFalse(v.isRunning)
            assertFalse(v.connected)
            assertFalse(v.reverseAudio)
            assertEquals(0f, v.bitrateKbps)
            assertEquals(0f, v.reverseBitrateKbps)
            assertEquals("", v.reverseJitter)
            assertEquals(
                "显式中止错误不得被 finally 的 userStopRequested 收尾清 0",
                R.string.error_mic_init_denied,
                v.errorRes,
            )
            assertEquals(listOf<Any>("mic"), v.errorArgs)
            assertEquals(listOf(81L), bridge.finishedTokens)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun abortSessionWithError_immediatelyAfterStart_keepsError() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val runner = SessionRunner { lc, _ ->
            lc.acceptConnection(null, null)
            awaitCancellation()
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 82L)
            // 启动体（ATOMIC 写 isRunning=true/errorRes=0）可能尚未执行：最终态必须仍是终止错误
            lifecycle.abortSessionWithError(R.string.error_mic_init_denied)
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            val v = status.value
            assertFalse("isRunning 不得被延迟启动体残留为 true", v.isRunning)
            assertEquals(R.string.error_mic_init_denied, v.errorRes)
            assertEquals(listOf(82L), bridge.finishedTokens)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun abortSessionWithError_parkedSession_writesErrorAndFinishesToken() {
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
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 83L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))
            lifecycle.handleWifiLost("A")
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            assertTrue(status.value.isRunning)

            // captureJob == null 的挂起会话：没有 finally 消费，直接落终态并结束前台 token
            lifecycle.abortSessionWithError(R.string.error_mic_init_denied)
            val v = status.value
            assertFalse(v.isRunning)
            assertEquals(R.string.error_mic_init_denied, v.errorRes)
            assertEquals(listOf(83L), bridge.finishedTokens)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun wifiLostParked_clearsRealtimeBitrateAndReverseStats() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val connected = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            assertTrue(lc.acceptConnection("A", null))
            status.update {
                it.copy(
                    connected = true,
                    reverseAudio = true,
                    bitrateKbps = 64f,
                    reverseBitrateKbps = 24f,
                    reverseJitter = "late 1",
                )
            }
            connected.countDown()
            awaitCancellation()
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 84L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))
            networks.set(emptySet())
            lifecycle.handleWifiLost("A")
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            val v = status.value
            assertTrue("挂起等待仍保留会话意图", v.isRunning)
            assertEquals(R.string.status_wifi_lost, v.errorRes)
            assertFalse(v.connected)
            assertFalse(v.reverseAudio)
            assertEquals(0f, v.bitrateKbps)
            assertEquals(0f, v.reverseBitrateKbps)
            assertEquals("", v.reverseJitter)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun wifiSwitchThenParkWait_showsWifiLostInsteadOfNetworkSwitched() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondParked = CountDownLatch(1)
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    awaitCancellation()
                }
                else -> {
                    // B 也消失：恢复连接失败且无可用网络 → ParkWait
                    networks.set(emptySet())
                    lc.handleRecoveryConnectFailure()
                    secondParked.countDown()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner, baseBackoffMs = 400L)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 85L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))
            // A 丢失且 B 在线 → RESTART（此刻确有新网络在重连）
            networks.set(setOf("B"))
            lifecycle.handleWifiLost("A")
            assertTrue(secondParked.await(2, TimeUnit.SECONDS))
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            // 进入等待态后不得再误报「网络已切换（重连中）」
            assertEquals(R.string.status_wifi_lost, status.value.errorRes)
            assertEquals(2, started.get())
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun stalledFailure_notRestartedByQueuedNonExplicitRestart() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val bridge = FakeBridge(availability = { false })
        val started = AtomicInteger(0)
        val connected = CountDownLatch(1)
        lateinit var lifecycle: CaptureLifecycle
        val runner = SessionRunner { lc, _ ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    connected.countDown()
                    try {
                        awaitCancellation()
                    } catch (e: CancellationException) {
                        // 与排队重启竞态：采集线程在取消传播前已读到失败（onCaptureStalled）
                        lc.onCaptureStalled()
                        throw e
                    }
                }
                else -> {
                    lc.acceptConnection(null, null)
                    awaitCancellation()
                }
            }
        }
        lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 86L)
            assertTrue(connected.await(2, TimeUnit.SECONDS))
            assertTrue(lifecycle.requestLinkRestart())
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            // 非显式排队重启必须被 fail/onCaptureStalled 清理且 finally 校验拦截
            Thread.sleep(80)
            assertEquals(1, started.get())
            val v = status.value
            assertFalse(v.isRunning)
            assertEquals("读失败错误不得被重启静默清掉", R.string.error_mic_read, v.errorRes)
        } finally {
            lifecycle.stopCapture()
            awaitUntil { lifecycle.sessionJobs().isEmpty() }
            lifecycle.closeThreads()
            lifecycle.closeNative()
            scope.cancel()
        }
    }

    @Test(timeout = 15_000)
    fun wifiParkedRecovery_usesLatestTestTone() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val networks = AtomicReference(setOf("A"))
        val bridge = FakeBridge(availability = { lost -> networks.get().any { it !in lost } })
        Prefs.testToneMode = false
        val started = AtomicInteger(0)
        val firstConnected = CountDownLatch(1)
        val secondStarted = CountDownLatch(1)
        val secondTestTone = AtomicBoolean(false)
        val runner = SessionRunner { lc, params ->
            when (started.incrementAndGet()) {
                1 -> {
                    assertTrue(lc.acceptConnection("A", null))
                    firstConnected.countDown()
                    awaitCancellation()
                }
                else -> {
                    secondTestTone.set(params.testTone)
                    assertTrue(lc.acceptConnection("B", null))
                    secondStarted.countDown()
                    awaitCancellation()
                }
            }
        }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 61L)
            assertTrue(firstConnected.await(2, TimeUnit.SECONDS))

            // Wi-Fi 丢失且无其他可用 → 挂起等待（captureJob == null，activeParams 仍是旧 testTone）
            networks.set(emptySet())
            lifecycle.handleWifiLost("A")
            assertTrue(awaitUntil { lifecycle.sessionJobs().isEmpty() })
            assertTrue(status.value.isRunning)

            // 挂起期间用户切换测试音开关
            Prefs.testToneMode = true
            networks.set(setOf("B"))
            lifecycle.handleWifiAvailable("B")
            assertTrue(secondStarted.await(2, TimeUnit.SECONDS))
            assertTrue("挂起恢复应读取最新测试音开关", secondTestTone.get())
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
    fun abortSessionWithError_queuedStartupBody_neverPublishesRunningZeroError() {
        val status = StatusBus()
        val queue = QueueDispatcher()
        val scope = CoroutineScope(SupervisorJob() + queue)
        val bridge = FakeBridge(availability = { false })
        val runner = SessionRunner { _, _ -> awaitCancellation() }
        val lifecycle = newLifecycle(scope, status, bridge, runner)
        val snapshots = CopyOnWriteArrayList<CaptureStatus>()
        val observerScope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        val observer = observerScope.launch {
            status.flow.collect { snapshots.add(it) }
        }
        try {
            lifecycle.startCapture("127.0.0.1", 44044, testTone = false, sessionToken = 91L)
            // ATOMIC 启动体仍在调度队列中未执行：显式中止先写入终态
            lifecycle.abortSessionWithError(R.string.error_mic_init_denied)
            assertFalse(status.value.isRunning)
            assertEquals(R.string.error_mic_init_denied, status.value.errorRes)

            assertTrue(
                "排空调度队列后 captureJob 应完成收尾",
                awaitDrain(lifecycle, queue),
            )
            val v = status.value
            assertFalse(v.isRunning)
            assertEquals(R.string.error_mic_init_denied, v.errorRes)
            assertFalse(
                "启动体不得在显式中止后短暂覆盖为 isRunning=true/errorRes=0",
                snapshots.any { it.isRunning && it.errorRes == 0 },
            )
            assertEquals(listOf(91L), bridge.finishedTokens)
        } finally {
            observer.cancel()
            lifecycle.stopCapture()
            awaitDrain(lifecycle, queue, 500)
            lifecycle.closeThreads()
            lifecycle.closeNative()
            observerScope.cancel()
            scope.cancel()
        }
    }
}
