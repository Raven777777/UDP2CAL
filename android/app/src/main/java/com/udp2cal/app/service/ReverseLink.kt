package com.udp2cal.app.service

import android.content.Context
import android.media.AudioTimestamp
import android.os.SystemClock
import android.util.Log
import com.udp2cal.app.AppLocale
import com.udp2cal.app.AudioPlayer
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.StreamResampler
import com.udp2cal.app.Udp2CalProtocol
import com.udp2cal.app.UdpSender
import com.udp2cal.app.native.OpusDecoder as ReverseOpusDecoder
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.onTimeout
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.net.DatagramPacket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.coroutines.coroutineContext
import kotlin.coroutines.cancellation.CancellationException

/** RTP 连续空闲超过该值：下个包到达时重置抖动缓冲，避免本地静音把播放头推过后被判 late */
internal const val REVERSE_IDLE_RESET_MS = 1_000L

/** 空闲计时是否已过期（0 = 本会话尚无被接纳的媒体，不触发重置）。 */
internal fun reverseIdleExpired(lastAt: Long, nowMono: Long): Boolean =
    lastAt != 0L && nowMono - lastAt > REVERSE_IDLE_RESET_MS

/**
 * 仅**实际入队**的包刷新空闲计时；被 late/duplicate/overflow 丢弃的包保持旧值。
 *
 * 发送端线程重启沿用同一 reverse SSRC，但 seq/timestamp 重新随机。新时间线的包
 * 可能持续被判 late 而全部丢弃；若它们也刷新计时，空闲重置永不触发，播放头就
 * 永远停在旧时间线上，表现为重启后一直静音。
 */
internal fun nextReverseIdleAt(lastAt: Long, nowMono: Long, accepted: Boolean): Long =
    if (accepted) nowMono else lastAt

/** 反向码率/抖动统计发布周期（单调毫秒）。 */
internal const val REVERSE_STAT_INTERVAL_MS = 1_000L
/** 超过该时长没有 accepted 包时，统计发布 0 码率并清空抖动摘要。 */
internal const val REVERSE_STAT_IDLE_MS = 1_500L

/** 字节数/窗口（毫秒）→ kbit/s；非正窗口或零字节返回 0，绝不产生负值/NaN。 */
internal fun reverseBitrateKbps(bytes: Long, windowMs: Long): Float =
    if (bytes <= 0L || windowMs <= 0L) 0f else bytes * 8f / windowMs

/** 统计窗口是否处于“无 accepted 包”的空闲态（0 = 本会话尚无 accepted 包）。 */
internal fun reverseStatIdle(
    lastAcceptedAt: Long,
    nowMono: Long,
    idleMs: Long = REVERSE_STAT_IDLE_MS,
): Boolean = lastAcceptedAt == 0L || nowMono - lastAcceptedAt > idleMs

/** 统计窗口是否到期（-1 = 尚未建立窗口，同样视为到期以进入锁内惰性初始化）。 */
internal fun reverseStatsWindowDue(
    startMs: Long,
    nowMono: Long,
    intervalMs: Long = REVERSE_STAT_INTERVAL_MS,
): Boolean = startMs < 0L || nowMono - startMs >= intervalMs

internal data class ReverseStatValues(val bitrateKbps: Float, val jitter: String)

/** 发布值计算：空闲期归零并清空抖动摘要，避免设置页永久显示陈旧码率。 */
internal fun reverseStatValues(
    bytes: Long,
    windowMs: Long,
    lastAcceptedAt: Long,
    nowMono: Long,
    jitterSummary: String,
    idleMs: Long = REVERSE_STAT_IDLE_MS,
): ReverseStatValues = if (reverseStatIdle(lastAcceptedAt, nowMono, idleMs)) {
    ReverseStatValues(0f, "")
} else {
    ReverseStatValues(reverseBitrateKbps(bytes, windowMs), jitterSummary)
}

/** 帧 → 毫秒向上取整（水位/已占用时长口径；向下取整会绕过 DECODE_LIMIT_MS / PLC 提前量）。 */
internal fun framesToMsCeil(frames: Long, sampleRate: Int): Int {
    if (frames <= 0L) return 0
    val rate = sampleRate.coerceAtLeast(1)
    return ((frames * 1000L + rate - 1L) / rate).toInt()
}

/** Tail-hold PLC does not advance the playhead, so the current packet cannot provide FEC for itself. */
internal fun plcAllowsFec(prePullTs: Long, postPullTs: Long): Boolean = postPullTs != prePullTs

/**
 * FEC 是否允许：pull 前快照的时间戳必须取「裁剪之后、pull 之前」的 `jitter.nextTs`，
 * 不能复用裁剪前的 playTs；否则裁剪推进时间线后遇到尾部 hold PLC（不推进 nextTs）
 * 会被误判为时间线推进过，从而错误地允许 FEC 并重复解码同一包（10 ms 重复/杂音）。
 */
internal fun isFecAllowedForPull(pullCode: Int, pullTs: Long, postPullTs: Long): Boolean =
    pullCode == Udp2CalProtocol.Pull.PLC && plcAllowsFec(pullTs, postPullTs)

/** 持续解码/PLC 全部失败多少帧后判定解码器失效并重建（约 1 s @ 10 ms）。 */
internal const val DECODER_REBUILD_FAILURE_FRAMES = 100

internal fun nextDecoderFailureCount(previous: Int, frameProduced: Boolean): Int =
    if (frameProduced) 0 else previous + 1

internal fun decoderNeedsRebuild(consecutiveFailures: Int): Boolean =
    consecutiveFailures >= DECODER_REBUILD_FAILURE_FRAMES

/** 解码失败按丢包处理补 conceal；返回最终产出的样本数（<=0 表示连 PLC 也失败）。 */
internal fun concealDecode(decoded: Int, plc: () -> Int): Int =
    if (decoded > 0) decoded else plc()

/** DECODER_FAILED 收尾是否仍拥有当前会话/解码器：旧协程迟到退出不得改新会话状态。 */
internal fun decoderExitOwnsStatus(
    generation: Long,
    currentGeneration: Long,
    currentDecoder: ReverseAudioDecoder?,
    exitingDecoder: ReverseAudioDecoder,
): Boolean = generation == currentGeneration && currentDecoder === exitingDecoder

/** 写入失败后重建 AudioTrack 的最小间隔（避免每 20–100 ms 反复重建/刷日志）。 */
internal const val WRITE_RECOVER_MIN_INTERVAL_NS = 500_000_000L

internal fun shouldAttemptRecover(
    lastAttemptNs: Long?,
    nowNs: Long,
    minIntervalNs: Long = WRITE_RECOVER_MIN_INTERVAL_NS,
): Boolean = lastAttemptNs == null ||
    nowNs < lastAttemptNs ||
    nowNs - lastAttemptNs >= minIntervalNs

/**
 * 阶跃裁剪恢复期门控（与 windows/src/session/audio.rs 同构）：
 * 刚发生 PLC/欠载后的水位回升多半是恢复回填，不是真实积压；
 * 恢复期长度取步进判据自己的确认窗口 [Udp2CalProtocol.STEP_TRIM_HOLD_MS]。
 */
internal fun isStepTrimRecovery(
    underrunAtMono: Long,
    nowMono: Long,
    holdMs: Long = Udp2CalProtocol.STEP_TRIM_HOLD_MS.toLong(),
): Boolean = underrunAtMono != 0L && nowMono - underrunAtMono < holdMs

internal fun stepCanTrim(playing: Boolean, underrunAtMono: Long, nowMono: Long): Boolean =
    playing && !isStepTrimRecovery(underrunAtMono, nowMono)

/** 本次 pull 是否构成欠载（PLC/静音，或可播放总水位已触底到 ≤1 帧）。 */
internal fun isUnderrunTick(pullCode: Int, playing: Boolean, waterMs: Int): Boolean =
    pullCode == Udp2CalProtocol.Pull.PLC ||
        pullCode == Udp2CalProtocol.Pull.SILENCE ||
        (playing && waterMs <= Udp2CalProtocol.OPUS_FRAME_MS)

/** 抖动缓冲诊断计数快照：热路径只在变化时格式化文案。 */
internal data class JitterCounters(
    val late: Long,
    val overflow: Long,
    val plcFrames: Long,
    val holdFrames: Long,
    val maxPlcRun: Int,
    val resyncs: Long,
) {
    val hasIssue: Boolean
        get() = late > 0 || overflow > 0 || plcFrames > 0 || resyncs > 0
}

internal fun jitterCountersChanged(previous: JitterCounters?, next: JitterCounters): Boolean =
    previous != next

/**
 * 在 NonCancellable 中取消并等待 [job] 退出，最多等 [timeoutMs]；超时调用 [onTimeout]。
 *
 * 注意：不能把 `withTimeoutOrNull` 直接套在 NonCancellable 里面——外层不可取消会让
 * 超时机制失效（旧实现实际会无限等待）。这里用 `select` 的 `onTimeout` 在不可取消
 * 上下文里做真正的限时等待；同时 `job.cancel()` 本身非挂起，调用方取消时仍会发出。
 */
@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
internal suspend fun awaitJobInNonCancellable(
    job: Job?,
    timeoutMs: Long,
    onTimeout: (Job) -> Unit,
): Boolean {
    if (job == null) return true
    return withContext(NonCancellable) {
        job.cancel()
        if (job.isCompleted) {
            true
        } else {
            val done = CompletableDeferred<Unit>()
            val handle = job.invokeOnCompletion { done.complete(Unit) }
            try {
                select<Boolean> {
                    done.onAwait { true }
                    onTimeout(timeoutMs) {
                        if (!job.isCompleted) onTimeout(job)
                        false
                    }
                }
            } finally {
                handle.dispose()
            }
        }
    }
}

/**
 * 等待旧播放协程退出后再启动新会话：若调用方在 NonCancellable 等待期间被取消，
 * 返回前用 ensureActive() 抛出 CancellationException，调用方不得执行清理/启动副作用。
 */
internal suspend fun awaitPreviousOrCancel(
    job: Job?,
    timeoutMs: Long = 1000L,
    onTimeout: (Job) -> Unit = {},
): Boolean {
    val joined = awaitJobInNonCancellable(job, timeoutMs, onTimeout)
    coroutineContext.ensureActive()
    return joined
}

/**
 * 延后释放的条码级对象（AudioTrack）：只有关联的旧播放协程全部退出后
 * 才能安全 stop()（否则可能阻塞在 trackLock 上拖死会话收尾）。
 */
internal class DeferredStopper<T>(private val stop: (T) -> Unit) {
    private class Entry<T>(val item: T, val blockers: List<Job>)

    private val lock = Any()
    private val entries = mutableListOf<Entry<T>>()

    fun defer(item: T, blockers: List<Job>) {
        synchronized(lock) { entries.add(Entry(item, blockers.toList())) }
        // 无条件注册：Kotlin 对已完成 Job 会立即调用 handler；若在
        // shouldStopPlayerSynchronously() 检查后、defer 前刚好完成，也必须触发 drain，
        // 否则条目无人唤醒会滞留到服务停机（AudioTrack 永不 stop、路由不恢复）。
        blockers.forEach { blocker ->
            blocker.invokeOnCompletion { drain() }
        }
        // 兜底处理注册前已全部完成（或本次调用期间完成）的条目。
        drain()
    }

    fun drain() {
        val ready = mutableListOf<T>()
        synchronized(lock) {
            val it = entries.iterator()
            while (it.hasNext()) {
                val e = it.next()
                if (e.blockers.all { it.isCompleted }) {
                    it.remove()
                    ready.add(e.item)
                }
            }
        }
        for (item in ready) {
            runCatching { stop(item) }
        }
    }

    internal fun pendingCount(): Int = synchronized(lock) { entries.size }
}

/** 本次播放协程是否已安全停止到可以同步 stop AudioTrack */

internal fun shouldStopPlayerSynchronously(
    play: Job?,
    playJoined: Boolean,
    lingeringPlayJobs: List<Job>,
): Boolean = (play == null || playJoined) && lingeringPlayJobs.all { it.isCompleted }

/** 反向 Opus 解码器抽象：便于 JVM 单测注入失败/恢复序列，生产实现委托原生库。 */
internal interface ReverseAudioDecoder {
    fun start(): Boolean
    fun decode(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int
    fun plc(out: ShortArray): Int
    fun decodeFec(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int
    fun reset()
    fun stop()
}

private class NativeReverseAudioDecoder(
    private val onResetFailed: () -> Unit = {
        Log.e(SERVICE_TAG, "反向 Opus 解码器重建失败")
    },
    sampleRateHz: Int = Udp2CalProtocol.OPUS_SAMPLE_RATE,
    channels: Int = 2,
) : ReverseAudioDecoder {
    private val impl = ReverseOpusDecoder(sampleRateHz, channels)

    override fun start(): Boolean = impl.start()
    override fun decode(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int =
        impl.decode(data, offset, length, out)
    override fun plc(out: ShortArray): Int = impl.plc(out)
    override fun decodeFec(data: ByteArray, offset: Int, length: Int, out: ShortArray): Int =
        impl.decodeFec(data, offset, length, out)

    override fun reset() {
        // 失败时 OpusDecoder 已记录日志且 handle 归零；后续 decode/plc 返回 -1，
        // 由播放循环的连续失败计数走既有 PlaybackExit.DECODER_FAILED 重建路径。
        if (!impl.reset()) onResetFailed()
    }
    override fun stop() = impl.stop()
}

internal enum class PlaybackExit { STOPPED, WRITE_FAILED, DECODER_FAILED, ERROR }

/**
 * 反向播放协程退出后的状态迁移（纯函数，保留 `errorRes/errorArgs`）：
 * 解码器/播放器异常是自愈型受控重建条件，只通过 `reverseUnavailable` 提示，
 * 不写全局 `errorRes`——否则连接保持健康时重建成功也无从区分、无法清除，
 * 会在恢复后残留与健康状态矛盾的错误提示。
 */
internal fun CaptureStatus.afterPlaybackExit(exit: PlaybackExit): CaptureStatus = when (exit) {
    PlaybackExit.DECODER_FAILED -> copy(
        reverseAudio = false,
        reverseBitrateKbps = 0f,
        reverseJitter = "",
        reverseUnavailable = true,
    )
    PlaybackExit.WRITE_FAILED -> copy(
        reverseAudio = false,
        reverseBitrateKbps = 0f,
        reverseJitter = "",
    )
    PlaybackExit.ERROR -> copy(
        reverseAudio = false,
        reverseBitrateKbps = 0f,
        reverseJitter = "",
        reverseUnavailable = true,
    )
    PlaybackExit.STOPPED -> this
}

/**
 * 反向链路：接收（只插入）+ 播放（按播放头拉取）。
 *
 * 实例与 Service 同生命周期：抖动缓冲 / 漂移控制器 / 设备速率估计器的状态都在
 * Rust 堆上，原生句柄只在这里持有，服务停机时才归还（见 [closeNative]）。
 * 每个采集会话只重建解码器、播放器与两条协程（[startSession] / [teardownSession]）。
 *
 * 接收与播放协程各钉在一条专用单线程上（rxDispatcher / playDispatcher）：
 * 协程在 delay/yield 后可能被 Dispatchers.IO 换池线程，优先级无法钉住。
 */
internal class ReverseLink(
    private val context: Context?,
    private val status: StatusBus,
    private val scope: CoroutineScope,
    private val rxDispatcher: CoroutineDispatcher,
    private val playDispatcher: CoroutineDispatcher,
    private val clock: () -> Long = { SystemClock.elapsedRealtime() },
    private val decoderFactory: () -> ReverseAudioDecoder = { NativeReverseAudioDecoder() },
    private val waterTargetMsProvider: () -> Int = { Prefs.waterTargetMs },
    // 日志可注入：JVM 单测中 Android Log 是未实现的桩，生产默认直连 Log。
    private val logError: (String, Throwable?) -> Unit = { msg, t ->
        if (t != null) Log.e(SERVICE_TAG, msg, t) else Log.e(SERVICE_TAG, msg)
    },
    private val logWarn: (String) -> Unit = { Log.w(SERVICE_TAG, it) },
    private val logInfo: (String) -> Unit = { Log.i(SERVICE_TAG, it) },
) {
    companion object {
        private const val TAG = SERVICE_TAG
        private const val JOIN_TIMEOUT_MS = 1000L
    }

    private fun logE(msg: String, e: Throwable? = null) = logError(msg, e)
    private fun logW(msg: String) = logWarn(msg)
    private fun logI(msg: String) = logInfo(msg)

    // ─── 接收协程插入，播放协程拉取 ───
    private val linkLock = ReentrantLock()
    private val linkSignal = linkLock.newCondition()

    /**
     * 会话代次/播放槽位/缓冲清理的原子锁：锁序恒为 sessionLock → linkLock
     * （linkLock 内的接收/播放循环绝不获取 sessionLock）。
     *
     * 旧 `stop(expectedGeneration)` 必须在同一临界区内完成“代次校验 + cancel
     * playJob + clearBuffered”，否则校验通过后被挂起，新会话 startSession 递增
     * 代次并拉起新 playJob 后，旧 stop 恢复执行会误停新播放/清空新缓冲。
     */
    private val sessionLock = Any()
    private val jitter = Udp2CalProtocol.JitterBuffer()
    private val drift = Udp2CalProtocol.DriftController()
    private val deviceRate = Udp2CalProtocol.DeviceRateEstimator()

    /** 当前会话的反向 SSRC（0 = 反向未启用）；接收协程过滤，控制协程经 [applyRemoteSsrc] 写入 */
    @Volatile private var activeSsrc = 0
    /** 反向会话代次：每次 startSession 递增；排队中的旧 stop() 需携带匹配代次 */
    @Volatile private var sessionGeneration = 0L
    // 创建于采集线程、读取于播放线程，必须 volatile
    @Volatile private var decoder: ReverseAudioDecoder? = null
    @Volatile private var player: AudioPlayer? = null
    @Volatile private var rxJob: Job? = null
    @Volatile private var playJob: Job? = null

    /**
     * 收尾 join 超时、引用已从任务槽清掉的协程。按类型分开：
     * * rx 遗留（阻塞 receive）不影响 AudioTrack 释放；
     * * play 遗留仍可能持有 trackLock，必须延后释放对应 player；
     * 全部仍需 join，否则 closeNative 会与它们竞争同一块 Rust 内存。
     */
    private val lingeringRxJobs = CopyOnWriteArrayList<Job>()
    private val lingeringPlayJobs = CopyOnWriteArrayList<Job>()
    private val deferredPlayerStops = DeferredStopper<AudioPlayer> { it.stop() }
    @Volatile private var lastReverseStartAt = 0L
    /** 最近一次通过校验的反向 RTP 到达时刻（monotonic ms）；接收/播放协程共享 */
    @Volatile private var lastReversePacketAt = 0L

    /** 反向码率/抖动统计窗口（单调毫秒；窗口起点供播放循环无锁快速判断是否到期，-1 = 尚未建立窗口） */
    private val reverseStatsLock = Any()
    @Volatile private var reverseStatsWindowStartMs = -1L
    private var reverseStatsBytes = 0L
    private var reverseStatsLastJitter: JitterCounters? = null
    private var reverseStatsJitterSummary = ""

    private fun drainDeferredStops() {
        deferredPlayerStops.drain()
    }

    /**
     * 创建并启动解码器（幂等）。失败时不进入正常播放状态：状态置反向不可用并
     * 上报，由控制循环在 2 s 冷却窗口后重试重建（而不是带着 handle=0 永久静音）。
     */
    private fun ensureDecoder(): ReverseAudioDecoder? {
        decoder?.let { return it }
        val created = try {
            decoderFactory()
        } catch (e: Exception) {
            logE("反向解码器创建失败", e)
            null
        }
        val started = try {
            created?.start() == true
        } catch (e: Exception) {
            logE("反向解码器启动异常", e)
            false
        }
        if (created != null && started) {
            decoder = created
            status.update { it.copy(reverseUnavailable = false) }
            return created
        }
        logE("反向解码器初始化失败，反向音频不可用（将受控重试）")
        created?.let { runCatching { it.stop() } }
        decoder = null
        status.update {
            it.copy(
                reverseAudio = false,
                reverseBitrateKbps = 0f,
                reverseJitter = "",
                reverseUnavailable = true,
            )
        }
        return null
    }

    /** 当前反向会话代次（供生命周期把延迟停止动作绑定到发起它的会话） */
    fun currentGeneration(): Long = sessionGeneration

    /** 抖动缓冲 epoch（仅测试观测 clearBuffered 是否被误触发） */
    internal fun jitterEpoch(): Long = jitter.epoch

    /** 新采集会话：建解码器并起接收协程 */
    fun startSession(sender: UdpSender) {
        synchronized(sessionLock) {
            // 代次递增与后续新会话播放槽位/缓冲状态在同一临界区，旧代次 stop 只能
            // 看到旧代次（误停被拒）或先完成停止再让新会话开始。
            sessionGeneration++
            drainDeferredStops()
            // 服务常驻、句柄跨会话复用：每次起流都按用户当前设置为准
            setWaterTarget(waterTargetMsProvider())
            activeSsrc = 0
            decoder?.let { runCatching { it.stop() } }
            decoder = null
            ensureDecoder()
            launchReverseReceiver(sender)
        }
    }

    /** 运行时切换目标水位：漂移控制器立即生效，起播预缓冲供下次起流使用。 */
    fun setWaterTarget(ms: Int) {
        drift.setTargetMs(ms)
        jitter.setStartPrebufferMs(ms)
    }

    /**
     * 反向接收协程在**整个会话**内只启动一次：
     * `receive()` 是阻塞调用，协程取消唤不醒它；若随反向开关反复创建，
     * 每次都会留下一个卡在 recvfrom 上的线程。会话结束时关闭 socket 即可退出。
     */
    private fun launchReverseReceiver(sender: UdpSender) {
        if (rxJob?.isActive == true) return
        rxJob = scope.launch(rxDispatcher) {
            guardedLoop(
                onError = { e ->
                    // 接收循环未捕获异常不能崩进程（服务作用域有 handler，但这里
                    // 转为受控错误状态更贴近业务语义）。
                    logE("反向接收协程异常退出", e)
                    status.update {
                        it.copy(
                            reverseAudio = false,
                            reverseBitrateKbps = 0f,
                            reverseJitter = "",
                            reverseUnavailable = true,
                            errorRes = R.string.error_unknown,
                            errorArgs = emptyList(),
                        )
                    }
                },
            ) {
                reverseRxLoop(sender)
            }
        }
    }

    /** 反向播放器按需创建（AEC 需要麦克风的 sessionId） */
    fun ensurePlayer(voiceMode: Boolean, sessionId: Int) {
        if (player != null) return
        val ctx = context ?: return
        player = AudioPlayer(ctx).also { p ->
            if (!p.start(sessionId, voiceMode)) {
                logW("反向播放器初始化失败，继续运行")
            }
        }
    }

    /**
     * 控制面下发的反向 SSRC。
     *
     * 变化到非零 → 起播放协程；变化到 0 → 停播放并清缓冲；不变但播放协程
     * 已退出（AudioTrack/解码器异常）→ 冷却 2 s 后自动重启/重建。
     *
     * 捕获进入时的会话代次：等待旧播放协程退出期间若新会话已 startSession，
     * 后续 clearBuffered/启动/状态更新都会被代次检查丢弃，不触碰新会话。
     */
    suspend fun applyRemoteSsrc(ssrc: Int) {
        val gen = synchronized(sessionLock) { sessionGeneration }
        var action = 0 // 0 none, 1 stop, 2 start
        var restartLog = false
        synchronized(sessionLock) {
            if (gen != sessionGeneration) return
            val playing = playJob
            if (ssrc != activeSsrc) {
                activeSsrc = ssrc
                if (ssrc == 0) {
                    // ACK 明确表示反向未启用：必须停止播放并清空缓冲
                    action = 1
                } else {
                    action = 2
                }
            } else if (
                ssrc != 0 &&
                // 只有 null 或彻底完成才算“已退出”：已取消仍在执行的 Job
                // isCompleted == false（isActive 也为 false），不能在此重启，
                // 否则会与旧循环并发消费同一个解码器/AudioPlayer。
                (playing == null || playing.isCompleted) &&
                clock() - lastReverseStartAt > 2000
            ) {
                // 播放协程可能因 AudioTrack/解码器异常退出，而 SSRC 没变；
                // 不能只靠 activeSsrc 变化触发重启，否则会永久静音。
                action = 2
                restartLog = true
            }
        }
        if (restartLog) logW("反向播放协程已退出，自动重启")
        when (action) {
            1 -> stopAndJoinForGeneration(gen)
            2 -> startPlaybackForGeneration(gen)
        }
    }

    /** ACK 超时：旧会话已不可用，停播放并清空 SSRC */
    suspend fun resetSession() {
        val gen = synchronized(sessionLock) { sessionGeneration }
        stopAndJoinForGeneration(gen)
        synchronized(sessionLock) {
            if (gen == sessionGeneration) activeSsrc = 0
        }
    }

    /** 清空抖动缓冲并把空闲计时归零；接收/播放协程据此重新对齐时间线。 */
    private fun clearBuffered() {
        linkLock.lock()
        try {
            jitter.reset()
            lastReversePacketAt = 0L
            synchronized(reverseStatsLock) {
                // -1 = 尚未建立窗口起点，由下一次 publish 用当前单调时刻初始化；
                // 这里不能调用 clock()（JVM 单测中默认 SystemClock 是未实现桩，
                // 且 clearBuffered 会在从未启动反向会话的收尾路径被调用）。
                reverseStatsWindowStartMs = -1L
                reverseStatsBytes = 0L
                reverseStatsLastJitter = null
                reverseStatsJitterSummary = ""
            }
            linkSignal.signalAll()
        } finally {
            linkLock.unlock()
        }
    }

    /**
     * 取消并等待协程退出，最多 1 s；返回是否在时限内退出。
     * 整段包进 NonCancellable：调用方（控制/收尾协程）可能已被取消，清理仍须执行。
     * [registerLingering] 只在该协程已从任务槽移除时置 true——槽位仍指向它时
     * jobs() 已经能拿到，重复登记只会让停机路径 join 两次。
     */
    private suspend fun joinJob(
        job: Job?,
        timeoutLog: String,
        registerLingering: Boolean,
        play: Boolean,
    ): Boolean {
        val joined = awaitJobInNonCancellable(job, JOIN_TIMEOUT_MS) { timedOut ->
            if (registerLingering) {
                if (play) lingeringPlayJobs.add(timedOut) else lingeringRxJobs.add(timedOut)
            }
            logW(timeoutLog)
        }
        return joined
    }

    /**
     * 退役 playJob：仅在确认退出后才清空槽位（超时仍留在槽位里，jobs() 还能拿到）。
     * [job] 传入调用方捕获的引用，避免在等待接收协程期间换入的新播放协程被误当成
     * 旧协程退役。
     */
    private suspend fun retirePlayJob(job: Job?): Boolean {
        val joined = joinJob(job, "反向播放协程 1 s 内未退出，继续收尾", false, play = true)
        if (joined) {
            synchronized(sessionLock) {
                if (playJob === job) playJob = null
            }
        }
        return joined
    }

    private suspend fun startPlaybackForGeneration(gen: Long) {
        val dec = synchronized(sessionLock) {
            if (gen != sessionGeneration) return
            ensureDecoder()
        }
        if (dec == null) {
            // 初始化失败：不启动播放循环，状态保持反向不可用；控制循环会在
            // 2 s 冷却后再次调用这里做受控重试。
            synchronized(sessionLock) {
                if (gen == sessionGeneration) lastReverseStartAt = clock()
            }
            return
        }
        // 先等旧循环真正退出：旧循环仍可能持有同一个解码器和 AudioPlayer，
        // 直接并发启动会出现两个消费者抢写/解码。
        // 但控制循环不能被 AudioTrack/HAL 卡死，超时后记录并继续。
        var old: Job? = null
        synchronized(sessionLock) {
            if (gen != sessionGeneration) return
            old = playJob
            playJob = null
        }
        // 先清槽位再 join；若调用方等待期间被取消，awaitPreviousOrCancel 会抛
        // CancellationException，下面 clearBuffered/flush/启动/状态更新均不执行。
        val joined = awaitPreviousOrCancel(old, JOIN_TIMEOUT_MS) { timedOut ->
            lingeringPlayJobs.add(timedOut)
            logW("旧反向播放协程 1 s 内未退出，继续启动新会话")
        }
        coroutineContext.ensureActive()
        synchronized(sessionLock) {
            if (gen != sessionGeneration) return
            clearBuffered()
            // 接收协程与会话同生命周期（见 launchReverseReceiver）。
            // 旧循环没退出时它可能正卡在 AudioTrack.write 并持有 trackLock：
            // 此时 flush 会跟着永久卡住控制协程，必须与 stopAndJoin 一样只在
            // 确认退出后才 flush。
            if (joined) player?.flush()
        }
        coroutineContext.ensureActive()
        synchronized(sessionLock) {
            if (gen != sessionGeneration) return
            lastReverseStartAt = clock()
            playJob = launchPlayLoop(dec, gen)
            status.update {
                it.copy(reverseAudio = true, reverseUnavailable = false)
            }
        }
    }

    private fun launchPlayLoop(dec: ReverseAudioDecoder, generation: Long): Job =
        scope.launch(playDispatcher) {
            val exit = try {
                reversePlayLoop(dec)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                logE("反向播放循环异常", e)
                PlaybackExit.ERROR
            }
            // 已取消/正在取消时由 stop/teardown 负责状态与清理，避免覆盖
            // 新会话或与 teardown 的 decoder.stop() 竞争。
            if (!coroutineContext.isActive) return@launch
            when (exit) {
                PlaybackExit.DECODER_FAILED -> {
                    logE("反向解码持续失败，丢弃旧解码器并等待受控重建")
                    // 清空、状态迁移必须绑定本协程入参 dec 与代次：竞态下若新会话已
                    // 换上新解码器，不得停掉新解码器或覆盖新会话 reverseAudio=true。
                    var stopBroken = false
                    synchronized(sessionLock) {
                        if (decoderExitOwnsStatus(generation, sessionGeneration, decoder, dec)) {
                            decoder = null
                            status.update { it.afterPlaybackExit(exit) }
                            stopBroken = true
                        }
                    }
                    if (stopBroken) runCatching { dec.stop() }
                }
                PlaybackExit.WRITE_FAILED -> {
                    logW("反向播放写入持续失败，等待受控重建")
                    synchronized(sessionLock) {
                        if (generation == sessionGeneration) {
                            status.update { it.afterPlaybackExit(exit) }
                        }
                    }
                }
                PlaybackExit.ERROR -> {
                    synchronized(sessionLock) {
                        if (generation == sessionGeneration) {
                            status.update { it.afterPlaybackExit(exit) }
                        }
                    }
                }
                PlaybackExit.STOPPED -> {}
            }
        }

    fun stop(expectedGeneration: Long? = null) {
        var ignoredGen: Long? = null
        var ignoredCurrent = 0L
        synchronized(sessionLock) {
            // 延迟停止动作绑定发起会话的代次：旧 stop 排队期间新会话已 startSession
            // 时直接忽略，避免误停新会话播放/清掉新会话状态。代次检查与取消播放、
            // 清缓冲在同一临界区，杜绝检查通过后被新会话插入的窗口。
            if (expectedGeneration != null && expectedGeneration != sessionGeneration) {
                ignoredGen = expectedGeneration
                ignoredCurrent = sessionGeneration
                return@synchronized
            }
            // 只停播放协程；接收协程继续保持阻塞 receive，等会话结束关闭 socket。
            // 非 suspend 版本用于服务停止路径，协程退出由服务作用域取消兜底。
            // 不置 null：留给 stopAndJoin 拿到同一个 Job 去 join（置空会 join 不到）。
            playJob?.cancel()
            clearBuffered()
            // 不在这里 flush：本方法可能被主线程调用，AudioTrack/HAL 卡住时会 ANR。
            // 播放协程取消后由 teardownSession 的 player.stop()（IO 线程）释放。
            status.update {
                it.copy(reverseAudio = false, reverseBitrateKbps = 0f, reverseJitter = "")
            }
        }
        if (ignoredGen != null) {
            logI("忽略过期反向停止请求 gen=$ignoredGen 当前=$ignoredCurrent")
        }
    }

    /** 需要保证旧循环已退出时使用（会话切换/ACK 超时/播放循环退出）。 */
    suspend fun stopAndJoin() {
        val gen = synchronized(sessionLock) { sessionGeneration }
        stopAndJoinForGeneration(gen)
    }

    /**
     * 代次绑定版 stopAndJoin：等待旧播放协程退出期间若新会话已 startSession，
     * 后续 clearBuffered/flush/状态更新按代次丢弃，不触碰新会话。
     */
    private suspend fun stopAndJoinForGeneration(expectedGeneration: Long?) = withContext(NonCancellable) {
        val play = synchronized(sessionLock) {
            if (expectedGeneration != null && expectedGeneration != sessionGeneration) {
                return@withContext
            }
            playJob
        }
        // 与控制循环的 1 s 上限一致：HAL 卡在 write 时不能无限拖住会话收尾。
        val joined = retirePlayJob(play)
        drainDeferredStops()
        val cleared = synchronized(sessionLock) {
            if (expectedGeneration != null && expectedGeneration != sessionGeneration) {
                false
            } else {
                clearBuffered()
                true
            }
        }
        if (!cleared) return@withContext
        // 播放协程没退出时不要再抢 trackLock：它可能正卡在 AudioTrack.write，
        // flush 会跟着一起卡住；teardownSession 会在确认播放协程退出后才 stop()
        // （未退出时宁可跳过释放，也不阻塞会话收尾）。
        if (joined) {
            synchronized(sessionLock) {
                if (expectedGeneration == null || expectedGeneration == sessionGeneration) {
                    player?.flush()
                }
            }
        }
        synchronized(sessionLock) {
            if (expectedGeneration == null || expectedGeneration == sessionGeneration) {
                status.update {
                    it.copy(reverseAudio = false, reverseBitrateKbps = 0f, reverseJitter = "")
                }
            }
        }
    }

    /**
     * 会话收尾：停接收/播放协程与本次会话的音频对象（原生句柄保留到服务停机）。
     *
     * 接收协程阻塞在 `receive()` 上，取消唤不醒它；调用方必须先关闭 socket，
     * 这里再等它真正退出。播放协程若卡在 AudioTrack.write，join 会超时——
     * 记录并**延后释放**对应 AudioTrack（不阻塞收尾，等旧播放协程真正退出后
     * 由后续 drain 释放；rx 遗留不影响 player 停止）。
     */
    suspend fun teardownSession() {
        drainDeferredStops()
        // 收尾一开始就禁止 recover() 重建：即使播放协程还活着，也不能在
        // player 字段被置空之后建出一条无人释放的新 track。
        player?.markStopped()
        val rx: Job?
        val play: Job?
        synchronized(sessionLock) {
            rx = rxJob
            rxJob = null
            play = playJob
        }
        // 槽位已清空：joinJob 超时时会自己保留引用，否则服务停机时 join 不到它。
        joinJob(rx, "反向接收协程 1 s 内未退出，继续收尾", registerLingering = true, play = false)
        val playJoined = retirePlayJob(play)
        drainDeferredStops()
        val dec: ReverseAudioDecoder?
        val p: AudioPlayer?
        synchronized(sessionLock) {
            dec = decoder
            decoder = null
            p = player
            player = null
        }
        dec?.let { runCatching { it.stop() } }
        val blockers = buildList {
            if (play != null && !playJoined) add(play)
            addAll(lingeringPlayJobs.filter { !it.isCompleted })
        }
        if (p != null) {
            if (shouldStopPlayerSynchronously(play, playJoined, lingeringPlayJobs)) {
                runCatching { p.stop() }
            } else {
                // 旧 player 的 stop 延后到旧播放协程真正退出：路由恢复由 AudioPlayer
                // 的共享所有权控制器管理，旧 player 迟到 stop 不会覆盖新会话路由。
                logW("播放协程未退出，延后 AudioTrack 释放以避免持锁阻塞")
                deferredPlayerStops.defer(p, blockers)
            }
        }
        synchronized(sessionLock) { activeSsrc = 0 }
    }

    /** 待 join 的协程快照；顺序与 onDestroy 的等待顺序一致 */
    fun jobs(): List<Job> = buildList {
        val rx: Job?
        val play: Job?
        synchronized(sessionLock) {
            rx = rxJob
            play = playJob
        }
        rx?.let(::add)
        play?.let(::add)
        // 只清彻底完成的：已取消但仍在执行的 Job isActive == false 而
        // isCompleted == false，移除它会让 closeNative 与它的 JNI 调用竞争。
        lingeringRxJobs.removeAll(lingeringRxJobs.filter { it.isCompleted })
        lingeringPlayJobs.removeAll(lingeringPlayJobs.filter { it.isCompleted })
        addAll(lingeringRxJobs)
        addAll(lingeringPlayJobs)
    }

    /** 服务停机：归还 JitterBuffer/DriftController/DeviceRateEstimator 的 Rust 堆 */
    fun closeNative() {
        // 停机前最后释放一次延后的 AudioTrack：旧播放协程此时已完成 join，
        // 不能留下永不 stop 的 track 与未恢复的音频路由。
        drainDeferredStops()
        runCatching { jitter.close() }
        runCatching { drift.close() }
        runCatching { deviceRate.close() }
    }

    private fun buildJitterSummary(ctx: Context, c: JitterCounters): String = buildList {
        if (c.late > 0) add(AppLocale.s(ctx, R.string.jitter_late, c.late))
        if (c.overflow > 0) add(AppLocale.s(ctx, R.string.jitter_overflow, c.overflow))
        if (c.plcFrames > 0) {
            add(AppLocale.s(ctx, R.string.jitter_plc, c.plcFrames, c.holdFrames, c.maxPlcRun))
        }
        if (c.resyncs > 0) add(AppLocale.s(ctx, R.string.jitter_resync, c.resyncs))
    }.joinToString(" · ")

    private fun readJitterCounters(): JitterCounters = JitterCounters(
        late = jitter.late,
        overflow = jitter.overflow,
        plcFrames = jitter.plcFrames,
        holdFrames = jitter.holdFrames,
        maxPlcRun = jitter.maxPlcRun,
        resyncs = jitter.resyncs,
    )

    /**
     * 以单调钟发布反向码率/抖动统计：接收循环有包驱动，播放循环 tick 兜底空闲期；
     * 无 accepted 包超过 [REVERSE_STAT_IDLE_MS] 时写 0 码率并清空抖动摘要。
     */
    private fun publishReverseStats(nowMono: Long, counters: JitterCounters?) {
        if (activeSsrc == 0) return
        val start = reverseStatsWindowStartMs
        if (!reverseStatsWindowDue(start, nowMono)) return
        val values: ReverseStatValues
        synchronized(reverseStatsLock) {
            if (reverseStatsWindowStartMs < 0L) {
                reverseStatsWindowStartMs = nowMono
                return
            }
            val windowMs = nowMono - reverseStatsWindowStartMs
            if (windowMs < REVERSE_STAT_INTERVAL_MS) return
            val bytes = reverseStatsBytes
            reverseStatsBytes = 0L
            reverseStatsWindowStartMs = nowMono
            val lastAcceptedAt = lastReversePacketAt
            if (counters != null &&
                !reverseStatIdle(lastAcceptedAt, nowMono) &&
                jitterCountersChanged(reverseStatsLastJitter, counters)
            ) {
                reverseStatsLastJitter = counters
                val ctx = context
                reverseStatsJitterSummary =
                    if (ctx != null && counters.hasIssue) {
                        buildJitterSummary(ctx, counters)
                    } else {
                        ""
                    }
            }
            values = reverseStatValues(
                bytes,
                windowMs,
                lastAcceptedAt,
                nowMono,
                reverseStatsJitterSummary,
            )
        }
        status.update {
            it.copy(
                reverseBitrateKbps = values.bitrateKbps,
                reverseJitter = values.jitter,
            )
        }
    }

    /**
     * 反向接收：**阻塞** receive，不使用 `soTimeout` 驱动。
     * 只做校验与入队，绝不在此解码。
     */
    private suspend fun reverseRxLoop(sender: UdpSender) {
        val sock = sender.reverseSock ?: return
        val expectedAddr = sender.getRemoteAddress()
        val buf = ByteArray(2048)
        val pkt = DatagramPacket(buf, buf.size)
        // 复用解析结果数组：本循环每 10 ms 一包，避免每包分配 LongArray/RtpPacket
        val rtp = LongArray(6)

        // 接收线程是音频数据通路上游：被后台线程抢占一次就等于丢包。
        // 专用线程（rxDispatcher）不迁移，设置一次即全程有效；
        // 线程只服务本循环，随会话结束停用，无需退出还原。
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO)
        while (coroutineContext.isActive) {
            pkt.length = buf.size
            try {
                sock.receive(pkt)
            } catch (e: Exception) {
                if (!coroutineContext.isActive || sock.isClosed) break
                // 不忙等：socket 持续报错时也要让出线程，避免占满 IO 调度器
                delay(10)
                continue
            }
            val len = pkt.length
            // receive 返回后先确认取消：从这里到 insert 之间没有别的挂起点，
            // 已取消的协程若不检查会继续触碰 jitter 的原生句柄，与 closeNative 竞争。
            coroutineContext.ensureActive()
            if (expectedAddr != null && pkt.address != expectedAddr) continue
            // 槽位顺序见 Udp2CalProtocol.parseRtpInto
            if (!Udp2CalProtocol.parseRtpInto(buf, len, rtp)) continue
            val ssrc = activeSsrc
            if (ssrc == 0 || rtp[3].toInt() != ssrc) continue
            val marker = rtp[0] != 0L
            val seq = rtp[1].toInt()
            val timestamp = rtp[2]
            val payloadOffset = rtp[4].toInt()
            val payloadLength = rtp[5].toInt()

            val nowMono = clock()
            var accepted = false
            linkLock.lock()
            try {
                // 长时间没有可用媒体（Windows 暂停播放/端点重建/发送线程重启）后，
                // 本地静音已经把 nextTs 推到接近墙钟。恢复的第一个包必须先重置时间线，
                // 否则会被当作 late 丢掉，听起来就是“恢复后一直没声音”。
                // 计时只在包被实际接纳时刷新：发送端重启后旧时间线的新包可能持续被丢弃。
                if (reverseIdleExpired(lastReversePacketAt, nowMono)) {
                    // 与 Windows 端一致：只有恢复包的时间戳真的落后于播放头
                    // 才重置。DTX 停顿后时间线连续时不应清缓冲，否则会白丢
                    // 目标水位的起播预缓冲并 flush 掉已排队 PCM。
                    if (jitter.resetIfBehind(timestamp)) {
                        logI("反向 RTP 空闲 ${nowMono - lastReversePacketAt}ms，重置抖动缓冲")
                    }
                }
                accepted = jitter.insert(
                    seq, timestamp, marker,
                    buf, payloadOffset, payloadLength
                )
                lastReversePacketAt = nextReverseIdleAt(lastReversePacketAt, nowMono, accepted)
                linkSignal.signalAll()
            } finally {
                linkLock.unlock()
            }
            // 只有真正入队的包才计入反向码率：被抖动缓冲丢弃（late/重复/溢出）
            // 的包不代表实际承载的音频。
            if (accepted) {
                synchronized(reverseStatsLock) { reverseStatsBytes += len }
            }

            // 统计窗口与限频一律单调钟：系统校时回拨不会产生负码率/冻结刷新。
            // 无包期由播放循环 tick 继续发布（空闲超时归零），这里只在到期时读
            // 一次抖动计数，避免每秒在音频线程上做本地化文案分配。
            if (activeSsrc != 0 && reverseStatsWindowDue(reverseStatsWindowStartMs, nowMono)) {
                publishReverseStats(nowMono, readJitterCounters())
            }
        }
    }

    /**
     * 写 PCM；AudioTrack 失效时原地重建并重试，而不是让播放协程永久退出。
     * 长时间静音欠载后部分设备会回收 track，重建后链路无需整条重连。
     */
    private suspend fun writeOrRecover(
        player: AudioPlayer,
        pcm: ShortArray,
        length: Int,
    ): Boolean {
        var failures = 0
        var lastRecoverNs: Long? = null
        while (coroutineContext.isActive) {
            if (player.writeBlocking(pcm, 0, length)) return true
            failures++
            if (failures == 1 || failures % 50 == 0) {
                logW("反向 AudioTrack 写入失败（连续 $failures 次），重建后重试")
            }
            if (failures >= 100) {
                logE("反向 AudioTrack 连续重建失败，交由播放协程监督者重启")
                return false
            }
            // 取消后不能再重建：否则 teardown 的 player.stop() 与新 track
            // 的创建/路由切换交错，新建的 track 无人释放、MODE_IN_COMMUNICATION 不恢复。
            coroutineContext.ensureActive()
            val nowNs = System.nanoTime()
            if (shouldAttemptRecover(lastRecoverNs, nowNs)) {
                lastRecoverNs = nowNs
                if (!player.recover()) delay(100) else delay(20)
            } else {
                // 两次重建之间给系统恢复时间，避免持续失败时每 20 ms 重建一次。
                delay(20)
            }
        }
        return false
    }

    /**
     * 把一帧 PCM 交给重采样器并写出。返回 false 表示写入通道已放弃
     * （连续重建失败），播放协程应退出并交给监督者重启。
     */
    private suspend fun emit(
        player: AudioPlayer,
        resampler: StreamResampler,
        pcm: ShortArray,
        frames: Int,
    ): Boolean {
        val produced = resampler.process(pcm, 0, frames)
        if (produced > 0 && !writeOrRecover(player, resampler.buffer(), produced)) return false
        return true
    }

    /**
     * 反向播放：播放头是唯一时钟。
     *
     * 预缓冲 4 帧后开始写；每帧的播放/PLC 决策完全由 `playhead_ts` 决定，
     * `linkLock.wait(5)` 只是"等包"的存活等待，不承担节拍。
     */
    private suspend fun reversePlayLoop(dec: ReverseAudioDecoder): PlaybackExit {
        // 专用线程（playDispatcher）不迁移，线程体首行提优先级：
        // 设一次即全程有效。
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO)
        // 播放器在 AudioRecord 之后创建（为了复用 sessionId 接 AEC）。
        // ACK 可能先于麦克风初始化到达，这里必须等依赖就绪而不是直接退出，
        // 否则反向串流会永久沉默。
        var localPlayer = player
        // 首次启动时麦克风/AudioTrack 可能比 ACK 晚很久才就绪（冷启动、
        // 权限/音频服务初始化）。这里不能用固定超时：一旦超时退出，
        // 之后 activeSsrc 不再变化，就再也不会重启播放协程，
        // 表现为"首次连接反向没声音，重连一次才好"。
        while (localPlayer == null && coroutineContext.isActive) {
            publishReverseStats(clock(), null)
            delay(10)
            localPlayer = player
        }
        val player = localPlayer ?: return PlaybackExit.STOPPED
        val payload = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        // FEC 前瞻用的独立缓冲：pull 的 payload 与它互不干扰
        val fecPayload = ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD)
        var fecFrames = 0 // 本统计窗口内用 LBRR 重建成功的帧数
        val frameSamples = Udp2CalProtocol.OPUS_FRAME_SAMPLES * 2 // 立体声交错
        val pcm = ShortArray(frameSamples)
        val silence = ShortArray(frameSamples)
        // 阶跃裁剪的锁外解码缓冲：上限 = PLC_MAX_MS / OPUS_FRAME_MS 帧；
        // trimLens[i] ≥ 0 是正常帧的负载长度，< 0 是缺口帧（锁外走 PLC）
        val trimMax = Udp2CalProtocol.PLC_MAX_MS / Udp2CalProtocol.OPUS_FRAME_MS
        val trimPayloads = Array(trimMax) { ByteArray(Udp2CalProtocol.OPUS_MAX_PAYLOAD) }
        val trimLens = IntArray(trimMax)
        // 受控重采样：媒体 48 kHz、设备 48 kHz，基础比率 1.0，只做 ±0.5% 微调。
        // 它现在是**唯一**的执行手段（不再有样本级丢/插），重采样器本身是
        // 多相 FIR，所以比率怎么扫都不会在 12 kHz 处起伏。
        val resampler = StreamResampler(2)
        resampler.setSourceRate(Udp2CalProtocol.OPUS_SAMPLE_RATE, Udp2CalProtocol.OPUS_SAMPLE_RATE)
        // 设备时钟采样复用同一个对象：每 ~10 ms 调一次，不能每次分配
        val clockTs = AudioTimestamp()
        var lastEpoch = -1L
        var lastLatencyLog = -1L
        var latencyMs = 0
        // 阶跃吸收（方案 C）：与 Windows 端同一套判据与限额
        val step = Udp2CalProtocol.StepAbsorber()
        // 起播直接预缓冲到目标水位，避免"30ms 起播后用几分钟追到目标水位"。
        jitter.setStartPrebufferMs(drift.targetMs())
        var adjust = 0.0
        // 冻结水位反馈（断流 / 预缓冲未出声）：这两种状态下 water 长期低于目标，
        // 若继续积分，积分会压到 -PI_INTEGRAL_MAX 的负饱和；恢复出声后只能按
        // ≈1–3 ppm/s 慢慢退，稳态水位被顶在目标之上 10–30 ms 长达几分钟，
        // 期间还带着几分音分的音高偏移。与 windows/src/session/audio.rs 解码线程同源。
        var idleFeedback = false
        // PLC→Silence 接缝的 10 ms 淡出：记录上一块**成功写出**的末样本（L/R）。
        // 解码/PLC 失败补零、重同步时清空，避免从过时电平起坡。
        var lastL = 0
        var lastR = 0
        var hasLast = false
        // 阶跃裁剪恢复期门控：刚欠载后的水位回升不是真实积压
        var underrunAtMono = 0L
        // 持续解码/PLC 全失败计数（用于检测 handle 失效并重建）
        var decodeFailureRun = 0

        try {
        while (coroutineContext.isActive) {
            var code = Udp2CalProtocol.Pull.WAIT
            var pipeMs = 0
            var waterMs = 0
            var jbWaterMs = 0
            var jbPlaying = false
            var pulledLen = 0
            var needReset = false
            var reason = ""
            var jbNextTs = 0L
            var jbResyncs = 0L
            var jbOverflow = 0L
            var arrivalNanos = -1L
            var head = 0L
            var fecLen = 0
            var statCounters: JitterCounters? = null
            var driftTargetMs = 0
            // 阶跃吸收的本 tick 结论（锁内决定，锁外记日志）
            var stepBefore = 0
            var stepAfter = 0
            var stepWant = 0
            var stepSkipped = 0
            var stepTotal = 0L
            var stepLimited = false
            var trimFrames = 0
            var trimN = 0
            val nowMono = clock()

            linkLock.lock()
            try {
                if (jitter.epoch != lastEpoch) {
                    lastEpoch = jitter.epoch
                    needReset = true
                    reason = jitter.lastRebaseReason
                    jbNextTs = jitter.nextTs
                    jbResyncs = jitter.resyncs
                    jbOverflow = jitter.overflow
                    // 与 Windows reset_estimators 一致：新时间线重新开始计算恢复期
                    underrunAtMono = 0L
                    decodeFailureRun = 0
                }
                head = player.playbackHeadFrames()
                // Android 没有独立 PCM 环：解码输出直接阻塞写进 AudioTrack，
                // 所以"已解码未播完"的只有播放缓冲这一段；这里把 AudioTrack
                // 未播帧量同时作为 jitter 的 ring 与 pipe 语义传入（两者同值）。
                // 生产节流因此天然由 writeBlocking 承担，水位只做缺口判定。
                val pipeFrames = player.pendingFrames(head)
                pipeMs = framesToMsCeil(pipeFrames, Udp2CalProtocol.OPUS_SAMPLE_RATE)
                // 水位快照必须与 pipeFrames 同一时刻、在裁剪与 pull **之前**取值：
                // pull 会把待消费的一帧移出 jb，之后读 jb.waterMs() 会恒少一帧
                // （10 ms），漂移控制稳态把真实水位钉在 target + 10 ms 之上。
                jbWaterMs = jitter.waterMs()
                waterMs = jbWaterMs + pipeMs

                // 可听点必须用**裁剪前**的播放头快照：trim 会推进 nextTs，
                // 用裁剪后的值会把可听时间戳高估 trim 帧数，延迟显示偏小。
                val playTs = jitter.nextTs
                driftTargetMs = drift.targetMs()

                // ── 阶跃吸收（方案 C）：持续超额才裁，先按水位拉取 ──
                // 判据：occupancy + pipe 连续 STEP_TRIM_HOLD_MS 超过
                // target + STEP_TRIM_EXCESS_MS；刚发生欠载后的恢复期内不裁剪。
                // 命中后逐帧解码再丢 PCM（见下），不是清槽位硬跳。
                val beforeWater = jitter.occupancyMs()
                val beforeTotal = beforeWater + pipeMs
                val decision = step.decide(
                    beforeWater,
                    pipeMs,
                    stepCanTrim(jitter.playing, underrunAtMono, nowMono),
                    // 与漂移控制器同源：目标水位以控制器里的为准
                    driftTargetMs,
                )
                if (decision.frames > 0) {
                    stepBefore = beforeTotal
                    stepWant = decision.frames
                    stepLimited = decision.limited
                    trimFrames = if (decision.limited) 0 else decision.frames
                }

                // 阶跃裁剪必须沿播放顺序**解码后丢弃 PCM**：只推进缓冲游标会让
                // 有状态 Opus 解码器与发送端脱节（接缝/音染）。这里最多 12 帧，
                // 且每分钟最多 3 次。锁内只收集负载与帧型，解码移到锁外（见
                // unlock 之后）：linkLock 同时保护网络的 insert，攒批交付时正是
                // 两边同时要锁的时刻，锁内解码（0.1–1 ms/帧 × ≤12）会拖住接收端。
                var guard = trimFrames
                while (guard-- > 0) {
                    val c = jitter.pullTrim(payload)
                    when (c) {
                        Udp2CalProtocol.Pull.PACKET -> {
                            val len = jitter.pulledLength
                            payload.copyInto(trimPayloads[trimN], 0, 0, len)
                            trimLens[trimN] = len
                            trimN++
                            stepSkipped++
                        }
                        Udp2CalProtocol.Pull.PLC -> {
                            trimLens[trimN] = -1
                            trimN++
                            stepSkipped++
                        }
                        Udp2CalProtocol.Pull.SILENCE -> stepSkipped++
                        else -> break
                    }
                }
                stepTotal = jitter.stepTrims
                // [Step] 日志的 after 总水位：裁剪循环结束后、`pull` 之前读取，
                // 与 before 同为「占槽 + pipe」口径（对齐 Windows `after_total`）；
                // 仅作诊断，漂移/欠载仍用裁剪前的 waterMs。
                if (stepWant > 0) {
                    stepAfter = jitter.occupancyMs() + pipeMs
                }

                // Android 没有独立 PCM 环：pendingFrames 就是"已提交、未播出"的
                // 全部余量，用它做 PLC 截止判据（设备缓冲不是固定延迟）。
                // 尾部洞 hold 期间返回 PLC 但不推进 nextTs；播放节拍仍由 AudioTrack
                // 的阻塞写决定，不靠时间戳推进。
                // FEC 判据的时间线快照必须在裁剪**之后**重新读取：裁剪会推进
                // nextTs，若仍用裁剪前的 playTs，尾部 hold PLC（不推进）会被误判
                // 为时间线推进过而允许 FEC，重复解码同一包。
                val pullTs = jitter.nextTs
                code = jitter.pull(pipeMs, pipeMs, payload)
                // FEC 前瞻必须与 pull 在同一把 linkLock 内完成：锁外再次加锁
                // 期间网络线程可能 rebase/reset，会把新时间线的包当作旧帧 LBRR。
                if (code == Udp2CalProtocol.Pull.PLC &&
                    isFecAllowedForPull(code, pullTs, jitter.nextTs)
                ) {
                    fecLen = jitter.peek(fecPayload)
                }
                // 可听点之前还压着的媒体量（设备帧 → 媒体样本要用当前比率换算）
                val queuedMedia = (pipeFrames.toDouble() * resampler.ratio).toLong()
                val audibleTs = (playTs - queuedMedia).coerceAtLeast(0L)
                // 延迟估算：可听点那一帧是多久以前到达的
                arrivalNanos = jitter.arrivalNanosAt(audibleTs)
                jbPlaying = jitter.playing
                pulledLen = jitter.pulledLength
                if (activeSsrc != 0 &&
                    reverseStatsWindowDue(reverseStatsWindowStartMs, nowMono)
                ) {
                    statCounters = readJitterCounters()
                }
            } finally {
                linkLock.unlock()
            }

            // 无包期接收协程阻塞在 receive 上，由播放循环 tick 按单调钟继续
            // 发布统计（空闲超时归零）；有包期与接收循环互斥推进同一窗口。
            if (activeSsrc != 0 && coroutineContext.isActive) {
                publishReverseStats(nowMono, statCounters)
            }

            // 欠载判定：本次 tick 是 PLC/静音，或可播放总水位已触底（≤1 帧）。
            // 之后的恢复期（STEP_TRIM_HOLD_MS）内不触发阶跃裁剪。
            if (isUnderrunTick(code, jbPlaying, waterMs)) {
                underrunAtMono = nowMono
            }

            // 阶跃裁剪帧的解码在锁外补做：只推进解码器状态，PCM 不进
            // AudioTrack。needReset 会重建解码器，此时不能补解码。
            if (!needReset) {
                for (i in 0 until trimN) {
                    val len = trimLens[i]
                    val produced = if (len >= 0) {
                        concealDecode(dec.decode(trimPayloads[i], 0, len, pcm)) {
                            dec.plc(pcm)
                        }
                    } else {
                        dec.plc(pcm)
                    }
                    decodeFailureRun =
                        nextDecoderFailureCount(decodeFailureRun, produced > 0)
                    if (decoderNeedsRebuild(decodeFailureRun)) {
                        logE("反向解码/PLC 连续 $decodeFailureRun 帧失败，重建解码器")
                        return PlaybackExit.DECODER_FAILED
                    }
                }
            }

            if (needReset) {
                // 只有真正的重同步才值得告警（会 flush 掉已排队 PCM = 一次破音）；
                // 会话开始的 epoch 变化属于正常复位，不写日志
                if (reason.isNotEmpty()) {
                    logW(
                        "反向重同步：$reason | nextTs=$jbNextTs 水位=${waterMs}ms " +
                            "重同步数=$jbResyncs 溢出=$jbOverflow"
                    )
                }
                dec.reset()
                drift.reset()
                deviceRate.reset()
                step.reset()
                resampler.reset()
                player.flush()
                hasLast = false
            }

            // 阶跃吸收的日志（锁外：Log 会走 binder）。水位一律用**总水位**
            // （占槽 + pipe）口径，与判据一致；before 在裁剪前、after 在裁剪
            // 循环后 `pull` 前读取（与 Windows 同口径）；限额分支每 60 s 窗口只放行一条：
            // 被压制时水位不会自己降下来，不节流就是 ≈200 条/秒。
            if (stepWant > 0) {
                if (stepLimited) {
                    if (step.takeLimitedLog()) {
                        logW(
                            "[Step] 水位 ${stepBefore}ms（目标 ${driftTargetMs}）" +
                                "命中阶跃吸收，但每分钟 ${Udp2CalProtocol.STEP_TRIM_MAX_PER_MIN} 次限额已满" +
                                "（本窗口已用 ${step.trimsInWindow()} 次）：本次只记录不裁剪"
                        )
                    }
                } else if (stepSkipped > 0) {
                    logI(
                        "[Step] 阶跃吸收：整帧跳 $stepSkipped / $stepWant 帧" +
                            "（${stepSkipped * Udp2CalProtocol.OPUS_FRAME_MS}ms），" +
                            "水位 ${stepBefore}→${stepAfter}ms，累计 $stepTotal 帧"
                    )
                }
            }

            // ── 比率 = 设备时钟前馈(管速率) + 水位反馈(管长期残余) ──
            // 网络到达抖动只进 jitter，绝不进重采样比率。
            // 设备钟差观测：优先 AudioTrack 时间戳（位置+单调时刻），
            // 避免把协程调度抖动误当成设备速率差；不可用时退回播放头。
            val clockSample = player.deviceClockSample(clockTs)
            if (clockSample) {
                deviceRate.observe(clockTs.framePosition, clockTs.nanoTime)
            } else {
                deviceRate.observe(head, System.nanoTime())
            }
            val ff = deviceRate.feedforward() ?: 0.0
            val rtpIdle = lastReversePacketAt == 0L ||
                nowMono - lastReversePacketAt > 500L
            // 反馈只在**真的在出声**时才评估。只看 rtpIdle 不够：预缓冲阶段
            // （jitter 还没攒够 startPrebuffer、playing=false）水位必然低于目标，
            // 照常喂 PI 会把积分压到负饱和；开播后只能按 ki·|err| 慢慢退，
            // 稳态水位因此停在目标之上 10–30 ms。现场日志指纹：开播瞬间
            // `反馈 -1100ppm`，之后 -457 → -294 → +21 → +65 缓慢爬升。
            val feedbackOn = !rtpIdle && jbPlaying
            val du = if (!feedbackOn) {
                if (!idleFeedback) {
                    idleFeedback = true
                    drift.reset()
                }
                0.0
            } else {
                if (idleFeedback) {
                    idleFeedback = false
                    drift.reset()
                }
                drift.update(waterMs, head)
            }
            adjust = ff + du
            // 两支路相合后仍须守比率钳位：前馈和反馈各自钳过了，乘积可能越界。
            adjust = adjust.coerceIn(
                -Udp2CalProtocol.RESAMPLE_MAX_ADJUST,
                Udp2CalProtocol.RESAMPLE_MAX_ADJUST,
            )
            resampler.setAdjust(adjust)

            // ── 总延迟估算 ──
            // 口径：正在播放的那一帧是多久以前到达本机的。AudioTrack 的播放头
            // 已是"混音器消费到的位置"，所以这个年龄天然包含播放缓冲，
            // 只少一个混音周期（5–20 ms，公开 SDK 无法读出）。
            if (arrivalNanos > 0L) {
                val ageMs = ((System.nanoTime() - arrivalNanos) / 1_000_000L).toInt()
                latencyMs = ageMs.coerceAtLeast(0)
                if (lastLatencyLog < 0L || nowMono - lastLatencyLog >= 10_000L) {
                    lastLatencyLog = nowMono
                    // 音频线程只快照数值；字符串格式化与 Log（binder）移到后台。
                    val sLatency = latencyMs
                    val sWater = waterMs
                    val sJbWater = jbWaterMs
                    val sPipe = pipeMs
                    val sTarget = driftTargetMs
                    val sAdjust = adjust
                    val sDu = du
                    val sFf = ff
                    val sFec = fecFrames
                    val sPlc = jitter.plcFrames
                    val sHold = jitter.holdFrames
                    val sMaxRun = jitter.maxPlcRun
                    val sSigma = deviceRate.sigmaPpm()
                    val sBuckets = deviceRate.buckets()
                    scope.launch(Dispatchers.Default) {
                        try {
                            val ffPpm = sFf * 1e6
                            logI(
                                "反向延迟≈${sLatency}ms 水位=${sWater}ms（抖动 ${sJbWater} + 播放 ${sPipe}，目标 ${sTarget}）" +
                                    " 比率=${"%.3f".format(sAdjust * 100)}%（反馈 ${"%.0f".format(sDu * 1e6)}ppm / 设备前馈 ${"%.1f".format(ffPpm)}ppm，σ ${"%.1f".format(sSigma)}ppm ${sBuckets}桶）" +
                                    " FEC=${sFec} PLC=${sPlc}(hold ${sHold}，峰 ${sMaxRun})"
                            )
                        } catch (_: Exception) {
                        }
                    }
                    fecFrames = 0
                }
            }

            when (code) {
                Udp2CalProtocol.Pull.PACKET -> {
                    // 解码失败按丢包处理：本帧必须补上 PCM，否则 pull 已推进的
                    // 10 ms 与 AudioTrack 时间线会持续错位（Windows 同路径用 PLC）。
                    var n = concealDecode(dec.decode(payload, 0, pulledLen, pcm)) {
                        dec.plc(pcm)
                    }
                    decodeFailureRun = nextDecoderFailureCount(decodeFailureRun, n > 0)
                    if (decoderNeedsRebuild(decodeFailureRun)) {
                        logE("反向解码连续 $decodeFailureRun 帧失败，重建解码器")
                        return PlaybackExit.DECODER_FAILED
                    }
                    if (n > 0) {
                        // PLC 帧和真实帧走同一条时间线，所以都过同一个重采样器
                        if (n >= 2) {
                            lastL = pcm[n - 2].toInt()
                            lastR = pcm[n - 1].toInt()
                            hasLast = true
                        }
                        if (!emit(player, resampler, pcm, n / 2)) return PlaybackExit.WRITE_FAILED
                    } else {
                        // 连 PLC 都失败：补静音，保持时间线连续
                        hasLast = false
                        if (!emit(player, resampler, silence, silence.size / 2)) {
                            return PlaybackExit.WRITE_FAILED
                        }
                    }
                }

                Udp2CalProtocol.Pull.PLC -> {
                    // 先用 Opus 带内 FEC 重建这一帧：丢帧的 LBRR 冗余在**下一个
                    // 包里**，所以前瞻一个包（不消费，下一轮 pull 仍会正常取它）
                    // 来还原；下一个包也还没到时才退回 PLC。发送端没开
                    // in-band FEC 时 libopus 自动退化成 PLC，故不会更差。
                    // 现场最常见的就是"包没丢、只是来晚了"（AP 攒批/省电）：
                    // 一次 >100 ms 的停顿会连丢 3 帧，以前全 PLC，听起来就是
                    // 一下音量塌陷。判据与 windows/src/session/audio.rs 同源。
                    var n = if (fecLen > 0) dec.decodeFec(fecPayload, 0, fecLen, pcm) else -1
                    if (n > 0) {
                        fecFrames++
                    } else {
                        n = dec.plc(pcm)
                    }
                    decodeFailureRun = nextDecoderFailureCount(decodeFailureRun, n > 0)
                    if (decoderNeedsRebuild(decodeFailureRun)) {
                        logE("反向解码/PLC 连续 $decodeFailureRun 帧失败，重建解码器")
                        return PlaybackExit.DECODER_FAILED
                    }
                    if (n >= 2) {
                        lastL = pcm[n - 2].toInt()
                        lastR = pcm[n - 1].toInt()
                        hasLast = true
                    }
                    if (n > 0) {
                        if (!emit(player, resampler, pcm, n / 2)) return PlaybackExit.WRITE_FAILED
                    } else {
                        // 生成不出 PLC：补静音，同样过重采样器以保持相位连续；
                        // 补零不参与淡出（没有可接续的电平）
                        hasLast = false
                        if (!emit(player, resampler, silence, silence.size / 2)) {
                            return PlaybackExit.WRITE_FAILED
                        }
                    }
                }

                Udp2CalProtocol.Pull.SILENCE -> {
                    // 中段洞 PLC 到上限 / 尾部洞 hold 超时：时间线已按帧推进。
                    // PLC→静音的接缝做一帧 10 ms 线性淡出（L/R 各自从上一块
                    // 末样本到 0），复用 pcm 并走同一重采样器以保持相位连续。
                    val frames = pcm.size / 2
                    if (hasLast) {
                        for (i in 0 until frames) {
                            val k = (frames - 1 - i).toFloat() / (frames - 1).toFloat()
                            pcm[i * 2] = (lastL * k).toInt().toShort()
                            pcm[i * 2 + 1] = (lastR * k).toInt().toShort()
                        }
                        hasLast = false
                        if (!emit(player, resampler, pcm, frames)) return PlaybackExit.WRITE_FAILED
                    } else {
                        if (!emit(player, resampler, silence, silence.size / 2)) {
                            return PlaybackExit.WRITE_FAILED
                        }
                    }
                }

                else -> {
                    // 没有可播放的包（空闲/起播预缓冲）：本机补静音保持
                    // AudioTrack 不断流。发送端不再为“保活”合成静音，
                    // 因此这里的本地输出是唯一的空闲期供数来源。
                    if (pipeMs <= Udp2CalProtocol.PLC_LEAD_MS) {
                        if (!emit(player, resampler, silence, silence.size / 2)) {
                            return PlaybackExit.WRITE_FAILED
                        }
                    } else {
                        // 播放缓冲还够：等接收协程的 signal（超时只防漏唤醒）
                        linkLock.lock()
                        try {
                            linkSignal.await(5, TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                        } finally {
                            linkLock.unlock()
                        }
                    }
                }
            }
        }
        } finally {
            // 播放循环退出，把原生句柄还回去（本循环每连接新建一个）
            step.close()
            resampler.close()
        }
        return PlaybackExit.STOPPED
    }
}
