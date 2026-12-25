package com.udp2cal.app.service

import com.udp2cal.app.Udp2CalProtocol
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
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

class ReverseLinkLogicTest {

    // ── 第 7 条：裁剪 + 尾部 hold PLC 不允许 FEC ──

    @Test
    fun trimThenTailHoldPlc_disallowsFec() {
        // 裁剪前 playTs=480；裁剪推进 nextTs→960；接着进入尾部 hold（pull 返回 PLC 但不推进）
        val playTsBeforeTrim = 480L
        val nextTsAfterTrim = 960L
        val postPullTs = 960L
        // 正确实现：pullTs 在裁剪之后重新读取 jitter.nextTs
        assertFalse(isFecAllowedForPull(Udp2CalProtocol.Pull.PLC, nextTsAfterTrim, postPullTs))
        // 旧 bug：复用裁剪前 playTs 会把尾部 hold 误判为时间线推进过
        assertTrue(plcAllowsFec(playTsBeforeTrim, postPullTs))
    }

    @Test
    fun fecAllowedForPull_table() {
        assertFalse(isFecAllowedForPull(Udp2CalProtocol.Pull.PACKET, 100L, 200L))
        assertFalse(isFecAllowedForPull(Udp2CalProtocol.Pull.WAIT, 100L, 200L))
        assertTrue(isFecAllowedForPull(Udp2CalProtocol.Pull.PLC, 100L, 200L)) // 中段洞推进
        assertFalse(isFecAllowedForPull(Udp2CalProtocol.Pull.PLC, 200L, 200L)) // 尾部 hold 不推进
    }

    @Test
    fun realJitterBuffer_tailHoldPlcDoesNotAdvanceNextTs() {
        val jb = Udp2CalProtocol.JitterBuffer()
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        val payload = byteArrayOf(1)
        try {
            jb.setStartPrebufferMs(Udp2CalProtocol.JITTER_START_MS)
            for (i in 0 until 4) {
                assertTrue(jb.insert(i, i * 480L, i == 0, payload, 0, 1))
            }
            repeat(4) { assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 0, out)) }
            val before = jb.nextTs
            assertEquals(Udp2CalProtocol.Pull.PLC, jb.pull(0, 0, out))
            assertEquals("尾部 hold 不得推进 nextTs", before, jb.nextTs)
            assertFalse(isFecAllowedForPull(Udp2CalProtocol.Pull.PLC, before, jb.nextTs))
        } finally {
            jb.close()
        }
    }

    @Test
    fun realJitterBuffer_midHolePlcAdvancesAndAllowsFec() {
        val jb = Udp2CalProtocol.JitterBuffer()
        val out = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        val payload = byteArrayOf(1)
        try {
            jb.setStartPrebufferMs(Udp2CalProtocol.JITTER_START_MS)
            for (i in 0 until 4) {
                assertTrue(jb.insert(i, i * 480L, i == 0, payload, 0, 1))
            }
            repeat(4) { assertEquals(Udp2CalProtocol.Pull.PACKET, jb.pull(0, 0, out)) }
            // 当前 nextTs=1920 缺失，后面已有真实包 2400 → 中段洞
            assertTrue(jb.insert(4, 2400L, false, payload, 0, 1))
            val before = jb.nextTs
            assertEquals(Udp2CalProtocol.Pull.PLC, jb.pull(0, 0, out))
            assertEquals(before + 480L, jb.nextTs)
            assertTrue(isFecAllowedForPull(Udp2CalProtocol.Pull.PLC, before, jb.nextTs))
        } finally {
            jb.close()
        }
    }

    // ── 第 16 条：阶跃裁剪恢复期门控 ──

    @Test
    fun stepTrimRecoveryGate_matchesWindowsHoldWindow() {
        val hold = Udp2CalProtocol.STEP_TRIM_HOLD_MS.toLong()
        assertEquals(1500L, hold)
        assertFalse(isStepTrimRecovery(0L, 10_000L))
        assertTrue(isStepTrimRecovery(1_000L, 1_000L + hold - 1))
        assertFalse(isStepTrimRecovery(1_000L, 1_000L + hold))

        assertFalse(stepCanTrim(playing = true, underrunAtMono = 1_000L, nowMono = 1_000L + hold - 1))
        assertTrue(stepCanTrim(playing = true, underrunAtMono = 1_000L, nowMono = 1_000L + hold))
        assertTrue(stepCanTrim(playing = true, underrunAtMono = 0L, nowMono = 500L))
        assertFalse(stepCanTrim(playing = false, underrunAtMono = 0L, nowMono = 500L))
    }

    @Test
    fun underrunTick_detection_table() {
        // PLC / SILENCE 都算欠载
        assertTrue(isUnderrunTick(Udp2CalProtocol.Pull.PLC, playing = false, waterMs = 100))
        assertTrue(isUnderrunTick(Udp2CalProtocol.Pull.SILENCE, playing = false, waterMs = 100))
        // 播放中总水位触底（≤1 帧 = 10 ms）
        assertTrue(isUnderrunTick(Udp2CalProtocol.Pull.PACKET, playing = true, waterMs = 10))
        assertFalse(isUnderrunTick(Udp2CalProtocol.Pull.PACKET, playing = true, waterMs = 11))
        // 未起播时水位低不触发
        assertFalse(isUnderrunTick(Udp2CalProtocol.Pull.WAIT, playing = false, waterMs = 0))
        assertFalse(isUnderrunTick(Udp2CalProtocol.Pull.WAIT, playing = true, waterMs = 300))
    }

    // ── 第 6 条：解码器失败判定 ──

    @Test
    fun decoderFailureCounter_table() {
        assertEquals(0, nextDecoderFailureCount(57, frameProduced = true))
        assertEquals(1, nextDecoderFailureCount(0, frameProduced = false))
        assertEquals(100, nextDecoderFailureCount(99, frameProduced = false))
        assertFalse(decoderNeedsRebuild(0))
        assertFalse(decoderNeedsRebuild(99))
        assertTrue(decoderNeedsRebuild(100))
        assertTrue(decoderNeedsRebuild(101))
    }

    // ── 第 5 条：rx 遗留不影响 player 停止；旧 play job 遗留才延后 ──

    @Test
    fun shouldStopPlayer_onlyBlockedByPlayJobsNotRx() {
        val active = Job()
        try {
            val done = Job()
            done.complete()

            assertTrue(shouldStopPlayerSynchronously(null, playJoined = true, lingeringPlayJobs = emptyList()))
            assertTrue(shouldStopPlayerSynchronously(active, playJoined = true, lingeringPlayJobs = listOf(done)))
            assertFalse(shouldStopPlayerSynchronously(active, playJoined = false, lingeringPlayJobs = emptyList()))
            // 之前遗留、仍未退出的 play job 也会持有 trackLock → 不能同步 stop
            assertFalse(shouldStopPlayerSynchronously(null, playJoined = true, lingeringPlayJobs = listOf(active)))
        } finally {
            active.cancel()
        }
    }

    @Test
    fun deferredStopper_blockerCompletingBeforeDefer_stillAutoDrains() {
        val stopped = mutableListOf<String>()
        val stopper = DeferredStopper<String> { stopped.add(it) }

        // 模拟竞态：teardown 判定 shouldStopPlayerSynchronously=false 后，
        // 播放协程恰在 defer() 之前完成（isCompleted 已是 true）。
        val playerJob = Job()
        assertFalse(shouldStopPlayerSynchronously(playerJob, playJoined = false, lingeringPlayJobs = emptyList()))
        playerJob.complete()

        stopper.defer("player", listOf(playerJob))
        // 不需要外部再调用 drain：已完成 blocker 也必须立即触发释放
        assertEquals(listOf("player"), stopped)
        assertEquals(0, stopper.pendingCount())

        // 已有全部完成 blocker 的 defer 同样即时释放（旧实现会滞留）
        val another = Job().apply { complete() }
        stopper.defer("player2", listOf(another))
        assertEquals(listOf("player", "player2"), stopped)
        assertEquals(0, stopper.pendingCount())

        // 仍有未完成 blocker 时继续等待，完成时自动 drain 一次且不重复
        val pending = Job()
        stopper.defer("player3", listOf(pending))
        assertTrue(stopped.contains("player3").not())
        assertEquals(1, stopper.pendingCount())
        pending.complete()
        assertEquals(listOf("player", "player2", "player3"), stopped)
        assertEquals(0, stopper.pendingCount())
    }

    @Test
    fun afterPlaybackExit_decoderFailurePreservesGlobalError() {
        val base = CaptureStatus(
            reverseAudio = true,
            reverseBitrateKbps = 24f,
            reverseJitter = "late",
            reverseUnavailable = false,
            errorRes = 0x7f001234,
            errorArgs = listOf("mic"),
        )
        val failed = base.afterPlaybackExit(PlaybackExit.DECODER_FAILED)
        assertFalse(failed.reverseAudio)
        assertEquals(0f, failed.reverseBitrateKbps)
        assertEquals("", failed.reverseJitter)
        assertTrue(failed.reverseUnavailable)
        // 自愈型反向解码失败不写/不清全局错误，避免恢复后残留或误清无关错误
        assertEquals(0x7f001234, failed.errorRes)
        assertEquals(listOf("mic"), failed.errorArgs)

        val clean = base.copy(errorRes = 0, errorArgs = emptyList())
        assertEquals(0, clean.afterPlaybackExit(PlaybackExit.DECODER_FAILED).errorRes)
        assertEquals(0, clean.afterPlaybackExit(PlaybackExit.ERROR).errorRes)

        val writeFailed = base.copy(reverseUnavailable = true).afterPlaybackExit(PlaybackExit.WRITE_FAILED)
        assertTrue(writeFailed.reverseUnavailable)
        assertEquals(0x7f001234, writeFailed.errorRes)

        assertEquals(base, base.afterPlaybackExit(PlaybackExit.STOPPED))
    }

    @Test
    fun deferredStopper_waitsForBlockersThenStopsOnce() {
        val stopped = mutableListOf<String>()
        val stopper = DeferredStopper<String> { stopped.add(it) }
        val blocker = Job()
        val done = Job().apply { complete() }

        stopper.defer("player", listOf(blocker, done))
        stopper.drain()
        assertTrue(stopped.isEmpty())
        assertEquals(1, stopper.pendingCount())

        blocker.complete()
        stopper.drain()
        assertEquals(listOf("player"), stopped)
        assertEquals(0, stopper.pendingCount())

        // 再次 drain 不会重复 stop
        stopper.drain()
        assertEquals(listOf("player"), stopped)

        // 阻断协程完成时也会自动触发 drain，无需等下一次会话
        val autoBlocker = Job()
        stopper.defer("player2", listOf(autoBlocker))
        assertTrue(stopped.size == 1)
        autoBlocker.complete()
        assertEquals(listOf("player", "player2"), stopped)
        assertEquals(0, stopper.pendingCount())
    }

    // ── 第 8 条：join 后取消不得继续启动/清理 ──

    @Test
    fun awaitPreviousOrCancel_returnsTrueWhenAlreadyDone() = runBlocking {
        val done = Job().apply { complete() }
        assertTrue(awaitPreviousOrCancel(done, 100L))
    }

    @Test
    fun awaitPreviousOrCancel_cancelledCallerThrowsBeforeActionRuns() = runBlocking {
        // 旧 job 在 NonCancellable 里拖一段时间；调用方在等待期间被取消
        val stubborn = scopeLaunchStubborn(120L)
        var actionRan = false
        var cancelled = false
        val caller = launch {
            try {
                awaitPreviousOrCancel(stubborn, 1_000L)
                actionRan = true
            } catch (e: CancellationException) {
                cancelled = true
            }
        }
        delay(20)
        caller.cancel()
        caller.join()
        assertFalse("取消后不得执行 clearBuffered/flush/launch/状态更新", actionRan)
        assertTrue(cancelled)
        stubborn.cancel()
        stubborn.join()
    }

    @Test
    fun awaitPreviousOrCancel_timesOutAndReportsOnTimeout() = runBlocking {
        val started = kotlinx.coroutines.CompletableDeferred<Unit>()
        val stubborn = scopeLaunchStubborn(250L, started)
        started.await()
        var timedOutJob: Job? = null
        val joined = awaitPreviousOrCancel(stubborn, 30L) { timedOutJob = it }
        assertFalse(joined)
        assertEquals(stubborn, timedOutJob)
        assertNotNull(timedOutJob)
        stubborn.cancel()
        stubborn.join()
    }

    private fun kotlinx.coroutines.CoroutineScope.scopeLaunchStubborn(
        ms: Long,
        started: kotlinx.coroutines.CompletableDeferred<Unit> = kotlinx.coroutines.CompletableDeferred(),
    ): Job =
        launch {
            withContext(NonCancellable) {
                started.complete(Unit)
                delay(ms)
            }
        }

    // ── 第 20 条：抖动计数只在变化时格式化 ──

    @Test
    fun jitterCounters_onlyChangedTriggersReformatting() {
        val zero = JitterCounters(0, 0, 0, 0, 0, 0)
        assertFalse(zero.hasIssue)
        assertTrue(jitterCountersChanged(null, zero))
        assertFalse(jitterCountersChanged(zero, zero))
        val withLate = zero.copy(late = 1)
        assertTrue(withLate.hasIssue)
        assertTrue(jitterCountersChanged(zero, withLate))
        assertTrue(jitterCountersChanged(withLate, zero))
    }
}
