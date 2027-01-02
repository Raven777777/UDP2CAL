package com.udp2cal.app.service

import com.udp2cal.app.UdpSender
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * ReverseLink 解码器初始化失败/受控重试与延迟启动行为（注入假解码器，不依赖 opus_jni）。
 */
class ReverseLinkRuntimeTest {

    private class FakeDecoder(private val startOk: Boolean) : ReverseAudioDecoder {
        var startCalls = 0
        var stopped = false
        override fun start(): Boolean {
            startCalls++
            return startOk
        }

        override fun decode(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int = -1
        override fun plc(out: ShortArray): Int = -1
        override fun decodeFec(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int = -1
        override fun reset() {}
        override fun stop() {
            stopped = true
        }
    }

    /** 只排队不执行：避免测试里真正进入 AudioTrack/Android 框架的播放循环 */
    private class HoldingDispatcher : CoroutineDispatcher() {
        val queued = mutableListOf<Runnable>()
        override fun dispatch(context: kotlin.coroutines.CoroutineContext, block: Runnable) {
            queued.add(block)
        }
    }

    @Test(timeout = 10_000)
    fun decoderStartFailure_marksReverseUnavailable_andControlledRetryRebuilds() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val playDispatcher = HoldingDispatcher()
        var now = 0L
        val created = mutableListOf<FakeDecoder>()
        val okSequence = ArrayDeque(listOf(false, false, true))
        val link = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = playDispatcher,
            clock = { now },
            decoderFactory = {
                FakeDecoder(okSequence.removeFirstOrNull() ?: true).also { created.add(it) }
            },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val sender = UdpSender("127.0.0.1", 44044, clock = { now })
        try {
            link.startSession(sender)
            // 初始解码器启动失败：不进入正常播放态，标记不可用并保持静音状态干净
            assertEquals(1, created.size)
            assertEquals(1, created[0].startCalls)
            assertTrue(created[0].stopped)
            assertTrue(status.value.reverseUnavailable)
            assertFalse(status.value.reverseAudio)
            assertEquals(0f, status.value.reverseBitrateKbps)

            // 首次 ACK 反向 SSRC：≤2s 内首次启动即失败并记录冷却时间
            runBlocking { link.applyRemoteSsrc(1) }
            assertEquals(2, created.size)
            assertTrue(created[1].stopped)
            assertTrue(status.value.reverseUnavailable)
            assertFalse(status.value.reverseAudio)
            assertTrue("失败路径不得启动播放协程", link.jobs().none { it.isActive })

            // 冷却 2 s 后由控制循环持续调用 applyRemoteSsrc 触发受控重建
            runBlocking { link.applyRemoteSsrc(1) } // 冷却未到，不重试
            assertEquals(2, created.size)
            now = 2_001L
            runBlocking { link.applyRemoteSsrc(1) }
            assertEquals(3, created.size)
            assertFalse(created[2].stopped)
            assertFalse(status.value.reverseUnavailable)
            assertTrue(status.value.reverseAudio)
            assertEquals("播放协程已启动等待调度", 1, playDispatcher.queued.size)

            // 正常停止路径
            runBlocking { link.applyRemoteSsrc(0) }
            assertFalse(status.value.reverseAudio)
            runBlocking { link.teardownSession() }
            assertTrue(created[2].stopped)
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }

    @Test(timeout = 10_000)
    fun staleStopGeneration_doesNotCancelNewPlayJobOrClearBuffer() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val playDispatcher = HoldingDispatcher()
        var now = 0L
        val link = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = playDispatcher,
            clock = { now },
            decoderFactory = { FakeDecoder(startOk = true) },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val sender = UdpSender("127.0.0.1", 44044, clock = { now })
        try {
            // 会话 1：启动播放并记录代次
            link.startSession(sender)
            val oldGen = link.currentGeneration()
            runBlocking { link.applyRemoteSsrc(1) }
            assertTrue(status.value.reverseAudio)
            val oldJob = link.jobs().single { it.isActive }

            // 会话 1 收尾；用户随即开始会话 2 并已拉起播放（代次递增）
            runBlocking { link.teardownSession() }
            link.startSession(sender)
            val newGen = link.currentGeneration()
            assertTrue(newGen > oldGen)
            runBlocking { link.applyRemoteSsrc(1) }
            assertTrue(status.value.reverseAudio)
            val newJob = link.jobs().single { it.isActive }
            assertTrue("新会话应创建独立 playJob", newJob !== oldJob)
            val newEpoch = link.jitterEpoch()

            // 旧会话停止动作延迟执行（当前读取旧代次）：不得误停新会话播放/清空新缓冲
            link.stop(oldGen)
            assertTrue("旧代次 stop 不得清除新会话 reverseAudio", status.value.reverseAudio)
            assertTrue("旧代次 stop 不得取消新 playJob", newJob.isActive)
            assertTrue("新 playJob 仍在任务槽中", link.jobs().contains(newJob))
            assertEquals("旧代次 stop 不得清空新会话缓冲", newEpoch, link.jitterEpoch())

            // 匹配当前代次的 stop 才真正生效
            link.stop(newGen)
            assertFalse(status.value.reverseAudio)
            assertFalse("当前代次 stop 应取消 playJob", newJob.isActive)
            assertTrue("当前代次 stop 应清空缓冲（epoch 推进）", link.jitterEpoch() > newEpoch)
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }

    @Test(timeout = 15_000)
    fun concurrentOldStopAndNewSession_neverKillsNewPlayback() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val playDispatcher = HoldingDispatcher()
        var now = 0L
        val link = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = playDispatcher,
            clock = { now },
            decoderFactory = { FakeDecoder(startOk = true) },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val sender = UdpSender("127.0.0.1", 44044, clock = { now })
        try {
            link.startSession(sender)
            val oldGen = link.currentGeneration()
            runBlocking { link.applyRemoteSsrc(1) }
            assertTrue(status.value.reverseAudio)

            // 旧代次 stop 与新会话 startSession 并发竞争（旧实现检查与取消非原子）
            val go = java.util.concurrent.CountDownLatch(1)
            val newSessionReady = java.util.concurrent.CountDownLatch(1)
            val oldStop = Thread {
                go.await(2, java.util.concurrent.TimeUnit.SECONDS)
                link.stop(oldGen)
            }
            val newSession = Thread {
                go.await(2, java.util.concurrent.TimeUnit.SECONDS)
                link.startSession(sender)
                // startPlayback 会等待旧 playJob（HoldingDispatcher 上不会运行）超时后启动新会话
                runBlocking { link.applyRemoteSsrc(1) }
                newSessionReady.countDown()
            }
            oldStop.start()
            newSession.start()
            go.countDown()
            newSession.join(8_000)
            oldStop.join(5_000)
            assertTrue("新会话未完成", newSessionReady.await(1, java.util.concurrent.TimeUnit.SECONDS))
            assertTrue("新会话 reverseAudio 不得被旧 stop 破坏", status.value.reverseAudio)
            val active = link.jobs().filter { it.isActive }
            assertTrue("新会话必须有活跃 playJob", active.isNotEmpty())
            assertTrue("新会话缓冲 epoch 已推进", link.jitterEpoch() > 0L)
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }

    @Test(timeout = 10_000)
    fun decoderRebuildSuccess_preservesUnrelatedErrorAndClearsUnavailable() {
        val status = StatusBus()
        status.update { it.copy(errorRes = 0x7f001234, errorArgs = listOf("mic")) }
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val playDispatcher = HoldingDispatcher()
        var now = 0L
        val okSequence = ArrayDeque(listOf(false, true))
        val link = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = playDispatcher,
            clock = { now },
            decoderFactory = { FakeDecoder(okSequence.removeFirstOrNull() ?: true) },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val sender = UdpSender("127.0.0.1", 44044, clock = { now })
        try {
            // 初始解码器失败：只标记反向不可用，不写全局错误
            link.startSession(sender)
            assertTrue(status.value.reverseUnavailable)
            assertFalse(status.value.reverseAudio)
            assertEquals(0x7f001234, status.value.errorRes)
            assertEquals(listOf("mic"), status.value.errorArgs)

            // 受控重建成功：reverseUnavailable 清除，但无关的全局错误必须保留
            runBlocking { link.applyRemoteSsrc(1) }
            assertFalse(status.value.reverseUnavailable)
            assertTrue(status.value.reverseAudio)
            assertEquals(0x7f001234, status.value.errorRes)
            assertEquals(listOf("mic"), status.value.errorArgs)
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }

    @Test(timeout = 10_000)
    fun reverseStatsWindowStart_initialValueIsUnsetSentinel() {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val link = ReverseLink(
            context = null,
            status = StatusBus(),
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = HoldingDispatcher(),
            clock = { 0L },
            decoderFactory = { FakeDecoder(startOk = true) },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        try {
            // 初值必须与 clearBuffered 的 -1 哨兵一致：否则首个会话在建立窗口前
            // 会以 0 为起点算出巨大的统计窗口并发布一次 ≈0 码率。
            val field = ReverseLink::class.java.getDeclaredField("reverseStatsWindowStartMs")
            field.isAccessible = true
            assertEquals(-1L, field.getLong(link))
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }

    @Test(timeout = 10_000)
    fun decoderStartFailure_neverReportsReverseAudioTrue() {
        val status = StatusBus()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val playDispatcher = HoldingDispatcher()
        var factoryCalls = 0
        val link = ReverseLink(
            context = null,
            status = status,
            scope = scope,
            rxDispatcher = Dispatchers.Unconfined,
            playDispatcher = playDispatcher,
            clock = { 0L },
            decoderFactory = {
                factoryCalls++
                FakeDecoder(startOk = false)
            },
            waterTargetMsProvider = { 120 },
            logError = { _, _ -> },
            logWarn = {},
            logInfo = {},
        )
        val sender = UdpSender("127.0.0.1", 44044, clock = { 0L })
        try {
            link.startSession(sender)
            runBlocking { link.applyRemoteSsrc(5) }
            assertTrue(status.value.reverseUnavailable)
            assertFalse(status.value.reverseAudio)
            assertEquals(0, playDispatcher.queued.size)
            assertEquals(2, factoryCalls)
            assertNotNull(link.jobs())
        } finally {
            scope.cancel()
            link.closeNative()
        }
    }
}
