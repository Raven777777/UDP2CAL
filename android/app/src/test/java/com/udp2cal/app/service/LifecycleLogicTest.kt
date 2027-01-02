package com.udp2cal.app.service

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

class LifecycleLogicTest {

    // ══════════════════════════════════════════════════════════
    // 第 2 条：Wi-Fi 断连/恢复状态机
    // ══════════════════════════════════════════════════════════

    @Test
    fun wifiLost_alreadyA_lostAndBReady_restartsImmediatelyExcludingLostNetwork() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))

        val availableNow = setOf("A", "B")
        val seenLost = mutableListOf<Set<Any>>()
        val action = s.markLost("A") { lost ->
            seenLost.add(lost)
            availableNow.any { it !in lost }
        }
        // A 的丢失回调即使查询仍返回 A，也必须排除 A 后看到 B → 立即重建
        assertEquals(WifiAction.RESTART, action)
        assertEquals(1, seenLost.size)
        assertTrue(seenLost.single().contains("A"))
        assertTrue(s.recoveryActive)
        assertFalse(s.bound)
        assertNull(s.sessionNetwork)
        assertTrue(s.lastLossSwitched)

        // 恢复期重启：connect 时排除 lost={A}，成功绑定 B 后清空恢复态
        s.beginConnectAttempt()
        assertTrue(s.onConnected("B"))
        assertFalse(s.recoveryActive)
        assertTrue(s.bound)
        assertEquals("B", s.sessionNetwork)
        assertTrue(s.lostNetworks.isEmpty())
        assertFalse(s.waitingForWifi)
    }

    @Test
    fun wifiLost_binderStillReturnsLostNetwork_waitsAndRealAvailableRecovers() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))

        // 回调时序异常：binder 仍只报告刚丢失的 A → 不能重启到死网络
        var availableNow = setOf("A")
        val action = s.markLost("A") { lost -> availableNow.any { it !in lost } }
        assertEquals(WifiAction.PARK_WAIT, action)
        assertFalse(s.lastLossSwitched)
        s.markWaiting()
        assertTrue(s.waitingForWifi)

        // 等待期间真实 onAvailable(B) 到达：不再依赖一次性 pending 标志
        availableNow = setOf("A", "B")
        val avail = s.onAvailable("B", linkHealthy = false) { lost -> availableNow.any { it !in lost } }
        assertEquals(WifiAction.RESTART, avail)
        s.beginConnectAttempt()
        assertTrue(s.onConnected("B"))
        assertFalse(s.waitingForWifi)
        assertFalse(s.recoveryActive)
    }

    @Test
    fun wifiLost_A_lost_then_BLostDuringRestart_then_CReady() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))

        var availableNow = setOf("B", "C")
        val avail: (Set<Any>) -> Boolean = { lost -> availableNow.any { it !in lost } }

        assertEquals(WifiAction.RESTART, s.markLost("A", avail))
        // 重启排队/连接开始
        s.beginConnectAttempt()
        // 重启期间 B 又断，但 C 可用
        availableNow = setOf("C")
        assertEquals(WifiAction.RESTART, s.markLost("B", avail))
        assertTrue(s.lostNetworks.containsAll(listOf("A", "B")))
        assertTrue(s.lastLossSwitched)

        s.beginConnectAttempt()
        // 重启期间 B/C 都不可用（再次丢失 C）→ 停为等待
        availableNow = emptySet()
        assertEquals(WifiAction.PARK_WAIT, s.markLost("C", avail))
        s.markWaiting()
        assertTrue(s.waitingForWifi)
        assertFalse(s.lastLossSwitched)
        assertTrue(s.lostNetworks.containsAll(listOf("A", "B", "C")))

        // C 重新就绪 → 恢复正常重建
        availableNow = setOf("C")
        assertEquals(
            WifiAction.RESTART,
            s.onAvailable("C", linkHealthy = false, isAvailable = avail),
        )
        s.beginConnectAttempt()
        // 仍被标记丢失的网络不得被接受为恢复绑定
        assertFalse(s.onConnected("A"))
        assertFalse(s.onConnected(null))
        assertTrue(s.onConnected("C"))
        assertFalse(s.recoveryActive)
        assertTrue(s.lostNetworks.isEmpty())
    }

    @Test
    fun wifiEvents_ignoreIrrelevantNetworksAndDefaultRouteSession() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))
        // 其他网络丢失无关
        assertEquals(WifiAction.NONE, s.markLost("B") { true })
        assertFalse(s.recoveryActive)
        // 健康会话的重复 onAvailable 不触发重建
        assertEquals(WifiAction.NONE, s.onAvailable("A", linkHealthy = true) { true })
        assertEquals(WifiAction.NONE, s.onAvailable("B", linkHealthy = true) { true })

        // 绑定失效（sender closed 等）但仍有可用 Wi-Fi → 重建
        assertEquals(WifiAction.RESTART, s.onAvailable("B", linkHealthy = false) { true })

        // 无 Wi-Fi 的默认路由会话忽略 Wi-Fi 回调
        val d = WifiRecoveryState()
        d.beginSessionIntent()
        d.beginConnectAttempt()
        assertTrue(d.onConnected(null))
        assertEquals(WifiAction.NONE, d.markLost("A") { true })
        assertEquals(WifiAction.NONE, d.onAvailable("A", linkHealthy = true) { true })
        assertFalse(d.recoveryActive)
    }

    @Test
    fun wifiRecovery_connectFailureOnlyRecoveringAfterLoss() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertFalse(s.isRecoveringConnectFailure())
        assertTrue(s.onConnected("A"))
        assertFalse(s.isRecoveringConnectFailure())
        s.markLost("A") { false }
        assertTrue(s.isRecoveringConnectFailure())
    }

    @Test
    fun wifiAvailable_unboundDefaultSessionWithoutRecovery_ignored() {
        val s = WifiRecoveryState()
        s.beginSessionIntent() // 尚未绑定/连接中
        // 正常初始连接进行中：onAvailable 不会触发重复重启
        assertEquals(WifiAction.NONE, s.onAvailable("A", linkHealthy = false) { true })
    }

    @Test
    fun wifiRecovery_persistentConnectFailure_backsOffExponentiallyAndCaps() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))
        var available = emptySet<Any>()
        assertEquals(WifiAction.PARK_WAIT, s.markLost("A") { lost -> available.any { it !in lost } })
        s.markWaiting()

        available = setOf("B")
        assertEquals(
            WifiAction.RESTART,
            s.onAvailable("B", linkHealthy = false) { lost -> available.any { it !in lost } },
        )

        val delays = mutableListOf<Long>()
        // 模拟持续失败 connect()：每次都走 beginConnectAttempt → 注入失败 → 决策
        repeat(8) {
            s.beginConnectAttempt()
            when (val decision = s.onRecoveryConnectFailure(isAvailable = true)) {
                is RecoveryFailure.RetryAfter -> delays.add(decision.delayMs)
                else -> throw AssertionError("持续失败应退避而不是立即重建/挂起：$decision")
            }
        }
        assertEquals(listOf(500L, 1_000L, 2_000L, 4_000L, 5_000L, 5_000L, 5_000L, 5_000L), delays)
        assertEquals(8, s.recoveryFailureCount)

        // 无可用网络：回到 parked 等待并清零失败计数
        s.beginConnectAttempt()
        assertEquals(RecoveryFailure.ParkWait, s.onRecoveryConnectFailure(isAvailable = false))
        assertEquals(0, s.recoveryFailureCount)
    }

    @Test
    fun wifiRecovery_newOnAvailableDuringAttempt_retriesImmediatelyOnce() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))
        var available = setOf("B")
        s.markLost("A") { lost -> available.any { it !in lost } }
        s.markWaiting()
        assertEquals(
            WifiAction.RESTART,
            s.onAvailable("B", linkHealthy = false) { lost -> available.any { it !in lost } },
        )

        // 本次尝试期间又出现新的 onAvailable（网络集合变化）→ 允许立即重建一次
        s.beginConnectAttempt()
        available = setOf("B", "C")
        assertEquals(
            WifiAction.RESTART,
            s.onAvailable("C", linkHealthy = false) { lost -> available.any { it !in lost } },
        )
        assertEquals(RecoveryFailure.RetryImmediately, s.onRecoveryConnectFailure(isAvailable = true))

        // 新尝试没有再收到 onAvailable：恢复退避，不再立即重建
        s.beginConnectAttempt()
        val second = s.onRecoveryConnectFailure(isAvailable = true)
        assertEquals(RecoveryFailure.RetryAfter(500L), second)
    }

    @Test
    fun parkedStop_resetsStatusAndFinishesForegroundSession() {
        val gate = ForegroundGate()
        val token = gate.beginSession()
        gate.onStartCommand(true, 1, { true }, {}) as StartOutcome.Active
        assertTrue(gate.isForegroundActiveForTest())

        val status = StatusBus()
        status.update {
            CaptureStatus(
                isRunning = true,
                connected = false,
                reverseAudio = true,
                bitrateKbps = 64f,
                reverseBitrateKbps = 24f,
                reverseJitter = "late",
                errorRes = 0x7f001234,
                errorArgs = listOf("arg"),
            )
        }
        // 采集中 Wi-Fi 丢失且无其他可用 → PARK_WAIT（captureJob 收尾后 parked）
        val wifi = WifiRecoveryState()
        wifi.beginSessionIntent()
        wifi.beginConnectAttempt()
        assertTrue(wifi.onConnected("A"))
        assertEquals(WifiAction.PARK_WAIT, wifi.markLost("A") { false })
        wifi.markWaiting()
        assertTrue(wifi.waitingForWifi)

        // captureJob == null 的挂起会话停止：必须落完整终态并结束前台会话
        status.update { it.afterSessionStopped() }
        var stops = 0
        assertTrue(gate.endSession(token) { stops++ })

        val v = status.value
        assertFalse(v.isRunning)
        assertFalse(v.connected)
        assertFalse(v.reverseAudio)
        assertEquals(0f, v.bitrateKbps)
        assertEquals(0f, v.reverseBitrateKbps)
        assertEquals("", v.reverseJitter)
        assertEquals(0, v.errorRes)
        assertTrue(v.errorArgs.isEmpty())
        assertEquals(1, stops)
        assertFalse(gate.isForegroundActiveForTest())
    }

    // ══════════════════════════════════════════════════════════
    // 第 3/13 条：停止/唤醒动作顺序与异步派发
    // ══════════════════════════════════════════════════════════

    @Test
    fun scheduleStopActions_runsInFixedOrderOnExecutor() {
        val queued = mutableListOf<Runnable>()
        val executor = Executor { queued.add(it) }
        val order = mutableListOf<String>()
        scheduleStopActions(
            executor,
            stopRecord = { order.add("stopRecord") },
            closeSender = { order.add("closeSender") },
            stopReverse = { order.add("stopReverse") },
        )
        // 尚未执行：不能阻塞调用线程
        assertTrue(order.isEmpty())
        assertEquals(1, queued.size)
        queued.single().run()
        assertEquals(listOf("stopRecord", "closeSender", "stopReverse"), order)
    }

    @Test
    fun scheduleStopActions_continuesAfterFailureAndFallsBackWhenRejected() {
        val queued = mutableListOf<Runnable>()
        val executor = Executor { queued.add(it) }
        val order = mutableListOf<String>()
        scheduleStopActions(
            executor,
            stopRecord = { order.add("stopRecord"); throw RuntimeException("hal stuck") },
            closeSender = { order.add("closeSender") },
        )
        queued.single().run()
        assertEquals(listOf("stopRecord", "closeSender"), order)

        // 执行器已关闭（RejectedExecutionException）→ 停机收尾阶段直接忽略，不内联触达原生
        val inlineOrder = mutableListOf<String>()
        val rejecting = Executor { throw RejectedExecutionException("shutdown") }
        scheduleStopActions(
            rejecting,
            stopRecord = { inlineOrder.add("r") },
            closeSender = { inlineOrder.add("s") },
        )
        assertTrue(inlineOrder.isEmpty())
    }

    // ══════════════════════════════════════════════════════════
    // 第 10 条：ForegroundGate 并发/顺序
    // ══════════════════════════════════════════════════════════

    @Test
    fun foregroundGate_inFlightCollectorSerializedBeforeStop() {
        val gate = ForegroundGate()
        val token = gate.beginSession()
        val outcome = gate.onStartCommand(true, 1, { true }, {})
        val gen = (outcome as StartOutcome.Active).collectorGen

        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val stopCalled = CountDownLatch(1)
        val collectorStarted = AtomicInteger(0)

        val collector = Thread {
            gate.collectorUpdate(gen) {
                collectorStarted.incrementAndGet()
                entered.countDown()
                release.await(2, TimeUnit.SECONDS)
            }
        }
        collector.start()
        assertTrue(entered.await(2, TimeUnit.SECONDS))

        val finisher = Thread {
            assertTrue(gate.endSession(token) { stopCalled.countDown() })
        }
        finisher.start()
        // endSession 必须等收集器当前 startForeground 完成（锁内串行化）
        assertFalse(stopCalled.await(100, TimeUnit.MILLISECONDS))

        release.countDown()
        collector.join(2000)
        finisher.join(2000)
        assertTrue(stopCalled.await(1, TimeUnit.SECONDS))
        assertEquals(1, collectorStarted.get())

        // 停止后旧代际收集器即使还在调度也不得再 startForeground
        val late = AtomicInteger(0)
        assertFalse(gate.collectorUpdate(gen) { late.incrementAndGet() })
        assertEquals(0, late.get())
        assertFalse(gate.refresh { late.incrementAndGet() })
        assertEquals(0, late.get())
    }

    @Test
    fun foregroundGate_fastStopStart_staleFinishDoesNotRemoveNewForeground() {
        val gate = ForegroundGate()
        var stops = 0
        val t1 = gate.beginSession()
        val o1 = gate.onStartCommand(true, 1, { true }, { stops++ }) as StartOutcome.Active
        assertTrue(gate.collectorUpdate(o1.collectorGen) {})

        // 用户快速停止后重新开始：新 token 分配，旧会话迟到的 finishSession 必须失效
        val t2 = gate.beginSession()
        assertFalse(gate.endSession(t1) { stops++ })
        assertEquals(0, stops)

        val o2 = gate.onStartCommand(true, 2, { true }, { stops++ }) as StartOutcome.Active
        assertTrue(gate.collectorUpdate(o2.collectorGen) {})
        // 旧收集器代际已被新命令替换
        val oldGenRan = AtomicInteger(0)
        assertFalse(gate.collectorUpdate(o1.collectorGen) { oldGenRan.incrementAndGet() })
        assertEquals(0, oldGenRan.get())
        // 新会话仍可刷新
        assertTrue(gate.refresh {})
        // 新会话结束才停前台
        assertTrue(gate.endSession(t2) { stops++ })
        assertEquals(1, stops)
        assertFalse(gate.collectorUpdate(o2.collectorGen) {})
    }

    @Test
    fun foregroundGate_stopCollectorInvalidatesWithoutStoppingForeground() {
        val gate = ForegroundGate()
        gate.beginSession()
        val o = gate.onStartCommand(true, 1, { true }, {}) as StartOutcome.Active
        gate.stopCollector()
        val started = AtomicInteger(0)
        assertFalse(gate.collectorUpdate(o.collectorGen) { started.incrementAndGet() })
        assertFalse(gate.refresh { started.incrementAndGet() })
        assertEquals(0, started.get())
        // 前台仍标记活跃：由会话 finally 的 finishSession 负责 stopForeground
        assertTrue(gate.isForegroundActiveForTest())
    }

    @Test
    fun foregroundGate_startStartStop_cancelDiscardedTokenClearsForeground() {
        val gate = ForegroundGate()
        var stops = 0
        val t1 = gate.beginSession()
        val o1 = gate.onStartCommand(true, 1, { true }, { stops++ }) as StartOutcome.Active
        assertTrue(gate.collectorUpdate(o1.collectorGen) {})
        assertTrue(gate.isForegroundActiveForTest())

        // 旧 captureJob 仍在收尾时再次 start：分配新 token t2，仅登记为 explicit 重启排队
        val t2 = gate.beginSession()
        assertTrue(t2 != t1)
        // 旧任务 finally 用 t1 结束 → 被拒绝（当前会话已是 t2）
        assertFalse(gate.endSession(t1) { stops++ })
        assertEquals(0, stops)
        assertTrue(gate.isForegroundActiveForTest())

        // 用户随后点停止：t2 从未启动过 captureJob，stopCapture 返回并取消它
        assertTrue(gate.cancelSession(t2) { stops++ })
        assertEquals(1, stops)
        assertFalse(gate.isForegroundActiveForTest())

        // 迟到的旧 token / 已撤销 token 都不能再操作前台
        assertFalse(gate.endSession(t1) { stops++ })
        assertFalse(gate.endSession(t2) { stops++ })
        assertFalse(gate.collectorUpdate(o1.collectorGen) { stops++ })
        assertEquals(1, stops)

        // 下一次新会话正常启动、刷新与结束
        val t3 = gate.beginSession()
        val o3 = gate.onStartCommand(true, 2, { true }, { stops++ }) as StartOutcome.Active
        assertTrue(gate.isForegroundActiveForTest())
        assertTrue(gate.collectorUpdate(o3.collectorGen) {})
        assertTrue(gate.endSession(t3) { stops++ })
        assertEquals(2, stops)
        assertFalse(gate.isForegroundActiveForTest())
    }

    @Test
    fun foregroundGate_cancelSessionWrongTokenOrAfterDestroy_isNoOp() {
        val gate = ForegroundGate()
        val t1 = gate.beginSession()
        gate.onStartCommand(true, 1, { true }, {}) as StartOutcome.Active
        var stops = 0
        assertFalse(gate.cancelSession(t1 + 99) { stops++ })
        assertEquals(0, stops)
        assertTrue(gate.isForegroundActiveForTest())

        gate.onDestroy { stops++ }
        val destroyedStops = stops
        assertFalse(gate.cancelSession(t1) { stops++ })
        assertEquals(destroyedStops, stops)
    }

    // ══════════════════════════════════════════════════════════
    // 第 11 条：onStartCommand 失败回滚
    // ══════════════════════════════════════════════════════════

    @Test
    fun startCommand_intentNull_rollsBackCaptureAndStopsService() {
        val gate = ForegroundGate()
        gate.beginSession()
        var started = 0
        var stopped = 0
        var rollback = 0
        var collector = 0
        val self = mutableListOf<Int>()
        runServiceStartCommand(
            gate = gate,
            intentPresent = false,
            startId = 7,
            startForeground = { started++; true },
            stopForeground = { stopped++ },
            rollbackCapture = { rollback++ },
            onCollector = { collector++ },
            stopSelf = { self.add(it) },
        )
        assertEquals(0, started)
        assertEquals(1, rollback)
        assertEquals(0, collector)
        assertEquals(listOf(7), self)
    }

    @Test
    fun startCommand_startForegroundThrows_rollsBackCaptureAndStopsService() {
        val gate = ForegroundGate()
        gate.beginSession()
        var stoppedPrevious = 0
        // 模拟此前已有一个活跃前台（快速重启场景，startForeground 本次抛异常）
        val o = gate.onStartCommand(true, 1, { true }, { stoppedPrevious++ }) as StartOutcome.Active
        assertNotNull(o)

        var rollback = 0
        var collector = 0
        val self = mutableListOf<Int>()
        runServiceStartCommand(
            gate = gate,
            intentPresent = true,
            startId = 9,
            startForeground = { throw IllegalStateException("notification failed") },
            stopForeground = { stoppedPrevious++ },
            rollbackCapture = { rollback++ },
            onCollector = { collector++ },
            stopSelf = { self.add(it) },
        )
        assertEquals(1, rollback)
        assertEquals(0, collector)
        assertEquals(listOf(9), self)
        assertEquals("旧的活跃前台应被移除", 1, stoppedPrevious)
        assertFalse(gate.isForegroundActiveForTest())
    }

    @Test
    fun startCommand_sessionEndedBeforeCommand_skipsForegroundAndStopsService() {
        val gate = ForegroundGate()
        val token = gate.beginSession()
        // 会话在 onStartCommand 投递前已自然结束（例如初始化立刻失败）
        assertTrue(gate.endSession(token) {})

        var started = 0
        var stopped = 0
        var rollback = 0
        var collector = 0
        val self = mutableListOf<Int>()
        runServiceStartCommand(
            gate = gate,
            intentPresent = true,
            startId = 3,
            startForeground = { started++; true },
            stopForeground = { stopped++ },
            rollbackCapture = { rollback++ },
            onCollector = { collector++ },
            stopSelf = { self.add(it) },
        )
        // 会话已不活跃：不启动前台（否则通知栏短暂闪现），直接停止该 startId
        assertEquals(0, started)
        assertEquals(0, stopped)
        assertEquals(0, rollback)
        assertEquals(0, collector)
        assertEquals(listOf(3), self)
        assertFalse(gate.isForegroundActiveForTest())
    }

    @Test
    fun startCommand_startStartStop_lateStartCommandDoesNotFlashForeground() {
        val gate = ForegroundGate()
        var fgStops = 0
        val t1 = gate.beginSession()
        val o1 = gate.onStartCommand(true, 1, { true }, { fgStops++ }) as StartOutcome.Active
        assertTrue(gate.isForegroundActiveForTest())
        // 第二次 start 分配新 token，但其 onStartCommand(startId=2) 尚未投递
        val t2 = gate.beginSession()
        assertTrue(t2 != t1)

        // 用户在第二条命令投递前停止：CaptureLifecycle.stopCapture 返回 t2，
        // CaptureService 经 revokeDiscardedSession 撤销前台会话与 token。
        val self = mutableListOf<Int?>()
        assertTrue(
            revokeDiscardedSession(
                gate = gate,
                token = t2,
                stopForeground = { fgStops++ },
                stopSelf = { self.add(it) },
            )
        )
        assertEquals(1, fgStops)
        assertFalse(gate.isForegroundActiveForTest())
        assertEquals(listOf<Int?>(1), self) // 当前已投递的最后 startId 是 1

        // 迟到的 onStartCommand(startId=2)：不得再 startForeground，直接 stopSelf(2)
        var lateStarts = 0
        var lateStops = 0
        var rollback = 0
        var collector = 0
        val lateSelf = mutableListOf<Int>()
        runServiceStartCommand(
            gate = gate,
            intentPresent = true,
            startId = 2,
            startForeground = { lateStarts++; true },
            stopForeground = { lateStops++ },
            rollbackCapture = { rollback++ },
            onCollector = { collector++ },
            stopSelf = { lateSelf.add(it) },
        )
        assertEquals(0, lateStarts)
        assertEquals(0, lateStops)
        assertEquals(0, rollback)
        assertEquals(0, collector)
        assertEquals(listOf(2), lateSelf)
        assertFalse(gate.isForegroundActiveForTest())
        // 已撤销 token 与旧 token 的迟到 endSession 都被拒绝
        assertFalse(gate.endSession(t1) { fgStops++ })
        assertFalse(gate.endSession(t2) { fgStops++ })
        assertEquals(1, fgStops)
    }

    @Test
    fun revokeDiscardedSession_wrongTokenOrDestroyed_isNoOp() {
        val gate = ForegroundGate()
        val t1 = gate.beginSession()
        gate.onStartCommand(true, 5, { true }, {}) as StartOutcome.Active
        var stops = 0
        val self = mutableListOf<Int?>()
        assertFalse(revokeDiscardedSession(gate, t1 + 99, { stops++ }, { self.add(it) }))
        assertEquals(0, stops)
        assertTrue(self.isEmpty())
        assertTrue(gate.isForegroundActiveForTest())
        assertTrue(revokeDiscardedSession(gate, t1, { stops++ }, { self.add(it) }))
        assertEquals(1, stops)
        assertEquals(listOf<Int?>(5), self)
    }

    @Test
    fun startCommand_activeSession_startsCollectorAndKeepsForeground() {
        val gate = ForegroundGate()
        gate.beginSession()
        val self = mutableListOf<Int>()
        var rollback = 0
        val gens = mutableListOf<Long>()
        runServiceStartCommand(
            gate = gate,
            intentPresent = true,
            startId = 4,
            startForeground = { true },
            stopForeground = {},
            rollbackCapture = { rollback++ },
            onCollector = { gens.add(it) },
            stopSelf = { self.add(it) },
        )
        assertEquals(1, gens.size)
        assertTrue(gens.single() > 0)
        assertTrue(rollback == 0)
        assertTrue(self.isEmpty())
        assertTrue(gate.isForegroundActiveForTest())
        assertTrue(gate.collectorUpdate(gens.single()) {})
    }

    @Test
    fun foregroundGate_onDestroyRejectsLaterUpdatesAndEndSession() {
        val gate = ForegroundGate()
        val token = gate.beginSession()
        val o = gate.onStartCommand(true, 1, { true }, {}) as StartOutcome.Active
        var stops = 0
        gate.onDestroy { stops++ }
        assertEquals(1, stops)
        val started = AtomicInteger(0)
        assertFalse(gate.collectorUpdate(o.collectorGen) { started.incrementAndGet() })
        assertFalse(gate.refresh { started.incrementAndGet() })
        assertEquals(0, started.get())
        assertFalse(gate.endSession(token) { stops++ })
        assertEquals(1, stops)
        // destroy 后的 startCommand 不再 startForeground
        var sf = 0
        val outcome = gate.onStartCommand(true, 2, { sf++; true }, { stops++ })
        assertEquals(StartOutcome.Ended, outcome)
        assertEquals(0, sf)
    }

    // ══════════════════════════════════════════════════════════
    // 第 12 条：服务作用域 CoroutineExceptionHandler
    // ══════════════════════════════════════════════════════════

    @Test
    fun supervisedScope_uncaughtChildExceptionGoesToHandler_notCrash() {
        val uncaught = AtomicReference<Throwable?>(null)
        val scope = createSupervisedScope(Dispatchers.Unconfined) { uncaught.set(it) }
        try {
            scope.launch { throw RuntimeException("loop boom") }
            assertNotNull(uncaught.get())
            assertEquals("loop boom", uncaught.get()?.message)
            // SupervisorJob：兄弟失败不影响后续任务
            var ran = false
            scope.launch { ran = true }
            assertTrue(ran)
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun guardedLoop_convertsRuntimeExceptionToErrorButRethrowsCancellation() = runBlocking {
        var error: Throwable? = null
        val value = guardedLoop({ error = it }) { 42 }
        assertEquals(42, value)
        assertNull(error)

        val failed = guardedLoop({ error = it }) { throw IllegalStateException("StreamResampler boom") }
        assertNull(failed)
        assertEquals("StreamResampler boom", error?.message)

        error = null
        var cancellationEscaped = false
        try {
            guardedLoop({ error = it }) { throw kotlinx.coroutines.CancellationException("stop") }
        } catch (e: kotlinx.coroutines.CancellationException) {
            cancellationEscaped = true
        }
        assertTrue(cancellationEscaped)
        assertNull("取消不得走错误回调", error)
    }

    // ══════════════════════════════════════════════════════════
    // 第 13 条：异步停机收尾（不阻塞主线程；未静默不归还原生句柄）
    // ══════════════════════════════════════════════════════════

    @Test
    fun shutdownGate_stubbornJobBlocksCloseNativeButCloseThreadsStillRuns() = runBlocking {
        val started = kotlinx.coroutines.CompletableDeferred<Unit>()
        val stubborn = launch {
            withContext(NonCancellable) {
                started.complete(Unit)
                delay(300)
            }
        }
        started.await()
        var threadsClosed = 0
        var nativeClosed = 0
        val gate = ShutdownGate(
            snapshot = { listOf(stubborn) },
            closeThreads = { threadsClosed++; true },
            closeNative = { nativeClosed++ },
            timeoutMs = 30,
        )
        assertFalse(gate.run(listOf(stubborn)))
        assertEquals(1, threadsClosed)
        assertEquals(0, nativeClosed)
        stubborn.cancel()
        stubborn.join()
    }

    @Test
    fun shutdownGate_closesNativeOnlyAfterAllExitedAndThreadsClosed() = runBlocking {
        val worker = launch { awaitCancellation() }
        val order = mutableListOf<String>()
        val gate = ShutdownGate(
            snapshot = { if (worker.isCompleted) emptyList() else listOf(worker) },
            closeThreads = { order.add("threads"); true },
            closeNative = { order.add("native") },
            timeoutMs = 200,
        )
        assertTrue(gate.run(listOf(worker)))
        assertTrue(worker.isCompleted)
        assertEquals(listOf("threads", "native"), order)

        // 停止动作线程未排空（closeThreads=false）同样不得 closeNative
        val worker2 = launch { awaitCancellation() }
        var native2 = 0
        val gate2 = ShutdownGate(
            snapshot = { listOf(worker2) },
            closeThreads = { false },
            closeNative = { native2++ },
            timeoutMs = 200,
        )
        assertFalse(gate2.run(listOf(worker2)))
        assertEquals(0, native2)
    }

    @Test
    fun defaultRouteUnsafe_parksOnlyUnboundSessionsAndClearsOnNewIntentOrEnd() {
        // 尚未绑定/连接中：不是未绑定会话，markDefaultRouteUnsafe 不生效
        val s = WifiRecoveryState()
        assertFalse(s.isUnboundSession())
        assertFalse(s.markDefaultRouteUnsafe())
        s.beginSessionIntent()
        assertFalse(s.isUnboundSession())
        assertFalse(s.markDefaultRouteUnsafe())
        s.beginConnectAttempt()
        assertFalse(s.markDefaultRouteUnsafe())

        // 未绑定默认路由会话：park 后不得把事件塞进 lost
        assertTrue(s.onConnected(null))
        assertTrue(s.isUnboundSession())
        assertTrue(s.markDefaultRouteUnsafe())
        assertFalse(s.isUnboundSession())
        assertFalse(s.bound)
        assertNull(s.sessionNetwork)
        assertTrue(s.waitingForWifi)
        assertFalse(s.recoveryActive)
        assertFalse(s.lastLossSwitched)
        assertTrue(s.lostNetworks.isEmpty())
        assertTrue(s.isWaitingSafeDefaultRoute())
        // 幂等：已挂起时再次 mark 返回 false
        assertFalse(s.markDefaultRouteUnsafe())

        // 唤醒连接尝试期间仍标记为「不安全默认路由重试」，便于再次失败后重新挂起
        s.beginConnectAttempt()
        assertFalse(s.isWaitingSafeDefaultRoute())
        assertTrue(s.isUnsafeDefaultAttempt())
        assertTrue(s.onConnected(null))
        assertFalse(s.isUnsafeDefaultAttempt())
        assertFalse(s.isWaitingSafeDefaultRoute())
        assertTrue(s.isUnboundSession())

        // 重新 park 后：新会话意图 / endSession 必须清掉等待态
        assertTrue(s.markDefaultRouteUnsafe())
        assertTrue(s.isWaitingSafeDefaultRoute())
        s.beginSessionIntent()
        assertFalse(s.isWaitingSafeDefaultRoute())
        assertFalse(s.isUnsafeDefaultAttempt())

        s.beginConnectAttempt()
        assertTrue(s.onConnected(null))
        assertTrue(s.markDefaultRouteUnsafe())
        s.endSession()
        assertFalse(s.isWaitingSafeDefaultRoute())
        assertFalse(s.isUnsafeDefaultAttempt())
    }

    @Test
    fun defaultRouteUnsafe_neverParksWifiBoundSession() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("W"))
        assertFalse(s.isUnboundSession())
        assertFalse(s.markDefaultRouteUnsafe())
        assertTrue(s.bound)
        assertEquals("W", s.sessionNetwork)
        assertFalse(s.waitingForWifi)
        assertFalse(s.isWaitingSafeDefaultRoute())
    }

    @Test
    fun markWaiting_resetsLastLossSwitched() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected("A"))
        // A 丢失且 B 在线：确已切换到新网络在重连
        var available = setOf("B")
        assertEquals(
            WifiAction.RESTART,
            s.markLost("A") { lost -> available.any { it !in lost } },
        )
        assertTrue(s.lastLossSwitched)

        // B 也消失：ParkWait → markWaiting 必须重置，避免文案误报「网络已切换（重连中）」
        s.beginConnectAttempt()
        available = emptySet()
        assertEquals(
            RecoveryFailure.ParkWait,
            s.onRecoveryConnectFailure(isAvailable = false),
        )
        s.markWaiting()
        assertTrue(s.waitingForWifi)
        assertFalse(s.lastLossSwitched)
    }

    @Test
    fun defaultRouteUnsafe_waitingAfterRetryFailure_stillWakesOnSafeDefaultRoute() {
        val s = WifiRecoveryState()
        s.beginSessionIntent()
        s.beginConnectAttempt()
        assertTrue(s.onConnected(null))
        assertTrue(s.markDefaultRouteUnsafe())
        // 安全默认路由唤醒后的重试（beginConnectAttempt 保留 unsafeDefaultParked）
        s.beginConnectAttempt()
        assertTrue(s.isUnsafeDefaultAttempt())
        // 模拟重试失败进入等待：waitingForWifi=true、recoveryActive=true，且丢失集合可能混入
        val waitAction = s.markLost("W2") { false }
        assertEquals(WifiAction.PARK_WAIT, waitAction)
        s.markWaiting()
        assertTrue(s.waitingForWifi)
        assertTrue(s.recoveryActive)
        // 处于等待即应被安全默认路由唤醒（不再因 !recoveryActive 拒绝）
        assertTrue(s.isWaitingSafeDefaultRoute())

        // 唤醒后的连接尝试恢复未绑定默认路由语义：清掉误入的 Wi-Fi 恢复态与丢失集合
        s.beginConnectAttempt()
        assertFalse(s.isWaitingSafeDefaultRoute())
        assertTrue(s.isUnsafeDefaultAttempt())
        assertFalse(s.isRecoveringConnectFailure())
        assertTrue(s.lostNetworks.isEmpty())
        assertTrue(s.onConnected(null))
        assertFalse(s.isUnsafeDefaultAttempt())
        assertTrue(s.isUnboundSession())
    }

    @Test
    fun evaluateUnboundSessionUnsafe_table() {
        assertTrue(evaluateUnboundSessionUnsafe(unsafeRoute = true, hasNewCapture = true, isUnboundSession = true))
        assertFalse(evaluateUnboundSessionUnsafe(unsafeRoute = false, hasNewCapture = true, isUnboundSession = true))
        assertFalse(evaluateUnboundSessionUnsafe(unsafeRoute = true, hasNewCapture = false, isUnboundSession = true))
        assertFalse(evaluateUnboundSessionUnsafe(unsafeRoute = true, hasNewCapture = true, isUnboundSession = false))
    }

    @Test
    fun rollbackStartErrorRes_distinguishesPermissionFailure() {
        assertEquals(
            com.udp2cal.app.R.string.error_mic_init_denied,
            rollbackStartErrorRes(micPermissionGranted = false, permissionFailure = false),
        )
        assertEquals(
            com.udp2cal.app.R.string.error_mic_init_denied,
            rollbackStartErrorRes(micPermissionGranted = true, permissionFailure = true),
        )
        assertEquals(
            com.udp2cal.app.R.string.error_unknown,
            rollbackStartErrorRes(micPermissionGranted = true, permissionFailure = false),
        )
    }

    @Test
    fun awaitJobsQuiescent_joinsLateSpawnedJobsFromSecondSnapshot() = runBlocking {
        val first = launch { awaitCancellation() }
        val lateSpawned = launch { awaitCancellation() }
        val calls = AtomicInteger(0)
        val snapshot: () -> List<Job> = {
            when (calls.getAndIncrement()) {
                0 -> listOf(lateSpawned)
                else -> emptyList()
            }
        }
        assertTrue(awaitJobsQuiescent(listOf(first), snapshot, timeoutMs = 200))
        assertTrue(first.isCompleted)
        assertTrue(lateSpawned.isCompleted)
    }
}
