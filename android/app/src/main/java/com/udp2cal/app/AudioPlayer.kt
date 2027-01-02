package com.udp2cal.app

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.os.Build
import android.util.Log

/** 播放头累计状态：raw 是 AudioTrack 的 32 位回绕计数，frames 是展开后的累计帧数。 */
internal data class PlaybackHeadState(
    val headRaw: Int = 0,
    val headFrames: Long = 0L,
)

/**
 * 用最新一次 raw 播放头推进累计帧数（纯逻辑，便于 JVM 单测）。
 *
 * 差值按 32 位补码模运算：`0x7FFFFFFF → 0x80000000` 增量为 1，
 * `0xFFFFFFFF → 1` 增量为 2。raw 暂时回退/不变（delta <= 0）时不推进，
 * 但记录新的 raw，使随后回到原值时只补回真实增量。
 */
internal fun advancePlaybackHead(state: PlaybackHeadState, raw: Int): PlaybackHeadState {
    val delta = raw - state.headRaw
    return if (delta > 0) {
        PlaybackHeadState(headRaw = raw, headFrames = state.headFrames + delta.toLong())
    } else {
        PlaybackHeadState(headRaw = raw, headFrames = state.headFrames)
    }
}

/**
 * AudioTrack 时间戳里的 `framePosition` 是 track 局部计数（重建后从 0 起）；
 * 加上当前 track 的累计基准后，与 [AudioPlayer.playbackHeadFrames] 的累计播放头
 * 处于同一单调口径，设备速率估计器不会在 recover 前后反复判定跳变而重置。
 */
internal fun cumulativeTimestampFrames(framePosition: Long, trackBaseFrames: Long): Long =
    framePosition + trackBaseFrames

/** 单调钟限频日志闸门：首次放行，此后每个 [intervalMs] 最多放行一次。 */
internal class RateLimitedLog(private val intervalMs: Long) {
    private var lastAtMs: Long? = null

    @Synchronized
    fun allow(nowMs: Long): Boolean {
        val last = lastAtMs
        if (last != null && nowMs >= last && nowMs - last < intervalMs) return false
        lastAtMs = nowMs
        return true
    }
}

internal const val AUDIO_LOG_THROTTLE_MS = 5_000L

/** AudioManager 路由读写的可注入抽象（JVM 单测用假实现验证所有权状态机） */
internal interface AudioRoutePort {
    var mode: Int
    var speakerphoneOn: Boolean
}

private class AudioManagerRoutePort(private val am: AudioManager) : AudioRoutePort {
    override var mode: Int
        get() = am.mode
        set(value) {
            am.mode = value
        }

    @Suppress("DEPRECATION")
    override var speakerphoneOn: Boolean
        get() = am.isSpeakerphoneOn
        set(value) {
            am.isSpeakerphoneOn = value
        }
}

/**
 * 进程级音频路由所有权控制器。
 *
 * 同一时刻可能有多个 [AudioPlayer]：旧会话的播放协程卡在 AudioTrack.write >1 s，
 * teardown 把它的 player 交给 DeferredStopper 延后 stop()，新会话已经创建并启动
 * 新 player。若每个 player 各自保存 start() 前快照并恢复：
 * * 新 player 捕获到的是旧 player 留下的 `MODE_IN_COMMUNICATION` 而非进入应用前状态；
 * * 旧 player 迟到的 stop() 会恢复它自己的旧快照，破坏新 player 的语音路由/AEC；
 * * 新 player stop() 又把被污染的 `IN_COMMUNICATION` 当原状态恢复，应用退出后残留。
 *
 * 这里用引用计数（活跃 owner 集合）+ 首次激活基线快照：
 * * 仅第一个激活 owner 捕获原始路由（进入应用前状态）；
 * * 后续 owner 只复用该基线并重新应用目标路由，不覆盖基线；
 * * 每个 owner 记录期望模式（语音/媒体），激活时按当前活跃 owner 中**最新**
 *   的期望模式应用路由——旧语音 owner 滞留（延迟 stop）时，新会话切到音乐
 *   模式也能立刻把路由切回媒体默认（NORMAL/扬声器），不再被留在听筒；
 * * 只有最后一个 owner 释放时才恢复原始路由（且当前值仍等于本控制器最后一次
 *   设置的值才恢复，避免覆盖外部新设置）。
 */
internal class AudioRouteController {
    private enum class ExpectedMode { VOICE, MEDIA }

    private val lock = Any()
    private val owners = LinkedHashMap<Any, ExpectedMode>()
    private var baselineValid = false
    private var baselineMode = AudioManager.MODE_NORMAL
    private var baselineSpeakerphone = false
    private var appliedValid = false
    private var appliedMode = AudioManager.MODE_NORMAL
    private var appliedSpeakerphone = false

    /** 语音模式激活：首次 owner 捕获基线，所有 owner 共用；按最新期望模式应用路由 */
    fun acquireVoice(owner: Any, port: AudioRoutePort?) {
        synchronized(lock) {
            if (!baselineValid) captureBaselineLocked(port)
            // 重新登记到末尾：该 owner 的期望是本轮最新
            owners.remove(owner)
            owners[owner] = ExpectedMode.VOICE
            applyLatestLocked(port)
        }
    }

    /** 媒体模式激活：记录 MEDIA 期望；旧语音 owner 滞留时也把路由切回媒体默认 */
    fun acquireMedia(owner: Any, port: AudioRoutePort?) {
        synchronized(lock) {
            if (!baselineValid) captureBaselineLocked(port)
            owners.remove(owner)
            owners[owner] = ExpectedMode.MEDIA
            applyLatestLocked(port)
        }
    }

    /** VOICE_COMMUNICATION 不可用回退 MEDIA：期望模式改 MEDIA，路由切到 NORMAL/扬声器 */
    fun fallbackToMedia(owner: Any, port: AudioRoutePort?) {
        synchronized(lock) {
            if (owner !in owners) return
            owners.remove(owner)
            owners[owner] = ExpectedMode.MEDIA
            applyLatestLocked(port)
        }
    }

    /** 释放 owner；仅最后一个 owner 释放时恢复首次激活前捕获的原始路由 */
    fun release(owner: Any, port: AudioRoutePort?) {
        synchronized(lock) {
            if (owners.remove(owner) == null) return
            if (owners.isNotEmpty()) return
            restoreBaselineLocked(port)
        }
    }

    internal fun activeOwnerCount(): Int = synchronized(lock) { owners.size }

    private fun applyLatestLocked(port: AudioRoutePort?) {
        when (owners.values.lastOrNull()) {
            ExpectedMode.VOICE -> applyLocked(
                port,
                AudioManager.MODE_IN_COMMUNICATION,
                earpiece = true,
            )
            ExpectedMode.MEDIA -> applyLocked(
                port,
                AudioManager.MODE_NORMAL,
                earpiece = false,
            )
            null -> {}
        }
    }

    private fun captureBaselineLocked(port: AudioRoutePort?) {
        baselineValid = false
        if (port == null) return
        try {
            baselineMode = port.mode
            baselineSpeakerphone = port.speakerphoneOn
            baselineValid = true
        } catch (_: Exception) {
            baselineValid = false
        }
    }

    private fun applyLocked(port: AudioRoutePort?, mode: Int, earpiece: Boolean) {
        if (port == null) {
            appliedValid = false
            return
        }
        try {
            port.mode = mode
            port.speakerphoneOn = !earpiece
            appliedMode = mode
            appliedSpeakerphone = !earpiece
            appliedValid = true
        } catch (_: Exception) {
            appliedValid = false
        }
    }

    private fun restoreBaselineLocked(port: AudioRoutePort?) {
        val canRestore = baselineValid && port != null && (
            !appliedValid ||
                (safeMode(port) == appliedMode && safeSpeakerphone(port) == appliedSpeakerphone)
            )
        if (canRestore) {
            try {
                port!!.mode = baselineMode
                port.speakerphoneOn = baselineSpeakerphone
            } catch (_: Exception) {
            }
        }
        baselineValid = false
        appliedValid = false
    }

    private fun safeMode(port: AudioRoutePort): Int? = try {
        port.mode
    } catch (_: Exception) {
        null
    }

    private fun safeSpeakerphone(port: AudioRoutePort): Boolean? = try {
        port.speakerphoneOn
    } catch (_: Exception) {
        null
    }
}

/**
 * 反向音频播放器（v3）
 *
 * 时钟模型：**AudioTrack 播放头是唯一音频时钟**。
 *   * 不再维护应用层 PCM 队列，也不做"高水位裁剪"——那只是把延迟藏起来；
 *   * `write` 使用**阻塞写**，写入节奏由 AudioTrack 缓冲决定，不额外 delay；
 *   * 上层（ReverseLink 的反向播放线程）依据 [playbackHeadFrames] 拉取/PLC。
 *
 * 固定 48 kHz 立体声：设备若需要其它采样率，由系统混音器重采样，
 * 媒体时间线仍然是 48 kHz，因此播放头换算保持 1:1。
 */
class AudioPlayer internal constructor(
    private val context: Context?,
    private val routeController: AudioRouteController,
) {
    constructor(context: Context) : this(context, sharedRouteController)

    companion object {
        private const val TAG = "AudioPlayer"
        private const val SAMPLE_RATE = Udp2CalProtocol.OPUS_SAMPLE_RATE
        private const val CHANNELS = 2
        private const val BYTES_PER_SAMPLE = 2

        /** 进程级共享路由控制器：跨旧/新 AudioPlayer 实例维持单一基线 */
        private val sharedRouteController = AudioRouteController()

        /**
         * 输出缓冲：**最小可行值**。
         *
         * 结构上我们每 10 ms 阻塞写一帧，所以缓冲至少要能装下"一帧 + 调度余量"；
         * 2 帧（20 ms）是 low-latency 模式下不因调度抖动周期性断音的下限。
         * 更小的缓冲不会降低听感延迟（延迟主要由抖动缓冲水位决定，
         * 目标水位默认 120 ms），只会把欠载风险换成爆音。
         */
        internal const val BUFFER_FRAMES = 2 * Udp2CalProtocol.OPUS_FRAME_SAMPLES

        /**
         * AudioTrack 起播阈值：1 个 Opus 帧（480 帧 = 10 ms）。
         *
         * 不设置时系统默认阈值等于**服务端实际分配**的缓冲容量（API 31+
         * 由 `setStartThresholdInFrames` 显式覆盖）。Android 17 在部分路由
         * （如 BT A2DP）下会把请求的 2 帧扩大分配成 245 ms（11760 帧），
         * 而解码侧按 `DECODE_LIMIT_MS=40` 节流，提交量最多到约 49 ms
         * （2375 帧）就永久 `Wait`：AudioTrack 永远等不到 11760 帧起播，
         * 播放头停在 0，约 0.4 s 后 `BUFFER TIMEOUT` 触发 `CBLK_DISABLED`，
         * `flush()` 重置后无限循环，反向音频完全无声。
         *
         * 阈值压到 1 帧后，解码侧提交约 1–2 帧（重采样首帧略短于 480 帧，
         * 第二帧累计即超过阈值，~20 ms）混音器就开始消费，播放头前进 →
         * `pendingFrames` 下降 → 解码侧恢复生产，死锁被打破；稳态缓冲
         * 深度仍由 `DECODE_LIMIT_MS` 控制，不受影响。
         */
        internal const val START_THRESHOLD_FRAMES = Udp2CalProtocol.OPUS_FRAME_SAMPLES

        /** 实际传给 `setStartThresholdInFrames` 的阈值：钳到本次请求的缓冲帧数内。 */
        internal fun startThresholdFramesFor(bufferFrames: Int): Int =
            if (bufferFrames in 1 until START_THRESHOLD_FRAMES) bufferFrames else START_THRESHOLD_FRAMES
    }

    @Volatile private var audioTrack: AudioTrack? = null
    @Volatile private var routePort: AudioRoutePort? = null

    /**
     * AudioTrack 的访问互斥。
     *
     * `writeBlocking` 由播放协程调用，`flush`/`stop` 由控制协程或收尾路径调用；
     * `AudioTrack.pause()/flush()/write()` 并发会抛 `IllegalStateException`，
     * 被 catch 后静默吞掉，表现为反向音频偶发中断且无日志。
     * 锁序恒为 linkLock → trackLock（trackLock 内绝不反向获取 linkLock）。
     */
    private val trackLock = Any()

    /** 是否成功启用 VOICE_COMMUNICATION 模式（含 AEC 能力） */
    @Volatile private var isVoiceCommActive: Boolean = false

    /** 播放头换算：raw 为 32 位回绕计数，frames 为累计帧数 */
    private var headRaw: Int = 0
    private var headFrames: Long = 0
    /** 已写入 AudioTrack 的累计帧数（含尚未播出的部分） */
    private var writtenFrames: Long = 0

    /** 最近一次成功启动的参数，供 AudioTrack 失效后原地重建 */
    @Volatile private var startedVoiceMode: Boolean = true
    @Volatile private var startedSessionId: Int = 0

    /** stop() 之后置位：会话已收尾，recover() 不得再重建 track（否则无人释放）。 */
    @Volatile private var stopped: Boolean = false

    /** 本 player 在共享路由控制器里的所有权 token */
    private val routeOwner = Any()

    /** 持续失败时的日志限频闸门（单调钟） */
    private val recoverLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val recoverAbandonLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val startModeLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val startDoneLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val createFailLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val createFinalFailLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val fallbackMediaLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val playFailLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val startThresholdLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val writeFailLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)
    private val headReadFailLogGate = RateLimitedLog(AUDIO_LOG_THROTTLE_MS)

    /** 当前 track 的 framePosition 累计基准（recover 后接续旧播放头，见 deviceClockSample） */
    private var trackBaseFrames: Long = 0L

    private fun logNowMs(): Long = System.nanoTime() / 1_000_000L

    fun start(audioSessionId: Int = 0, voiceMode: Boolean = true): Boolean {
        // 与 writeBlocking/flush/stop 互斥：recover() 的重建不能被并发的
        // stop() 交错，否则新 track 会失去引用且路由不复位。
        // 锁序恒为 linkLock → trackLock（本方法内不获取 linkLock）。
        synchronized(trackLock) {
        // 刻意不复位 stopped：markStopped() 是无锁立即置位的收尾标记，
        // 若在这里写回 false，会把 recover() 的 stop 与 start 之间（或
        // start 执行期间）置位的标记吞掉。新建实例初值即 false，无需复位。
        startedVoiceMode = voiceMode
        startedSessionId = audioSessionId
        val am = context?.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        val port = am?.let { AudioManagerRoutePort(it) }
        routePort = port

        val minBufSize = AudioTrack.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_OUT_STEREO,
            AudioFormat.ENCODING_PCM_16BIT
        )
        val wanted = BUFFER_FRAMES * BYTES_PER_SAMPLE * CHANNELS
        val finalBufSize = wanted.coerceAtLeast(
            if (minBufSize > 0) minBufSize else wanted
        )

        headRaw = 0
        headFrames = 0
        trackBaseFrames = 0L

        // 语音模式：VOICE_COMMUNICATION + 听筒路由（共享控制器仅首次激活捕获原始状态）
        // 音乐模式：MEDIA + 默认扬声器（记录 media 期望；即使旧语音 owner 滞留也恢复媒体路由）
        if (startModeLogGate.allow(logNowMs())) {
            Log.i(TAG, if (voiceMode) "AudioPlayer 语音模式" else "AudioPlayer 音乐模式")
        }
        if (voiceMode) {
            routeController.acquireVoice(routeOwner, port)
        } else {
            isVoiceCommActive = false
            routeController.acquireMedia(routeOwner, port)
        }
        var ok = tryCreateTrack(
            if (voiceMode) AudioAttributes.USAGE_VOICE_COMMUNICATION else AudioAttributes.USAGE_MEDIA,
            if (voiceMode) AudioAttributes.CONTENT_TYPE_SPEECH else AudioAttributes.CONTENT_TYPE_MUSIC,
            if (voiceMode) audioSessionId else 0,
            finalBufSize,
        )
        if (!ok && voiceMode) {
            if (fallbackMediaLogGate.allow(logNowMs())) {
                Log.w(TAG, "VOICE_COMMUNICATION 不可用，回退到 MEDIA")
            }
            isVoiceCommActive = false
            routeController.fallbackToMedia(routeOwner, port)
            ok = tryCreateTrack(
                AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_MUSIC, 0, finalBufSize
            )
        }
        if (!ok) {
            if (createFinalFailLogGate.allow(logNowMs())) {
                Log.e(TAG, "AudioTrack 创建彻底失败")
            }
            routeController.release(routeOwner, port)
            return false
        }

        try {
            audioTrack?.play()
        } catch (e: Exception) {
            if (playFailLogGate.allow(logNowMs())) {
                Log.e(TAG, "AudioTrack.play() 失败", e)
            }
            audioTrack?.release()
            audioTrack = null
            routeController.release(routeOwner, port)
            return false
        }

        if (startDoneLogGate.allow(logNowMs())) {
            Log.i(TAG, "AudioPlayer 已启动（${if (voiceMode) "语音模式" else "音乐模式"}·${if (isVoiceCommActive) "VOICE_COMMUNICATION" else "MEDIA"}·缓冲 ${finalBufSize / 4} 帧·low-latency）")
        }
        return true
        }
    }

    /**
     * 固定 48 kHz 立体声 + 低延迟路径。
     *
     * `PERFORMANCE_MODE_LOW_LATENCY`（API 26+，本项目 minSdk=29）让系统优先
     * 走 fast mixer 通路：AudioTrack 不再被塞进 192 帧的常规混音块，
     * `getPlaybackHeadPosition()` 的粒度也随之变细，反向播放的播放头换算
     * 因此更贴近真实出声位置。
     */
    private fun tryCreateTrack(
        usage: Int, contentType: Int,
        sessionId: Int, bufSize: Int
    ): Boolean {
        return try {
            val attrs = AudioAttributes.Builder()
                .setUsage(usage)
                .setContentType(contentType)
                .build()
            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(SAMPLE_RATE)
                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                .build()
            val track = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufSize)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .apply { if (sessionId > 0) setSessionId(sessionId) }
                .build()
            // API 31+ 才能显式设置起播阈值；更早版本保持系统默认。
            // 必须在 play() 之前调用；返回错误码或个别 ROM 抛异常都只告警，
            // 不得阻止建轨（否则已 build 的 track 会泄漏）。
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val threshold = startThresholdFramesFor(bufSize / (BYTES_PER_SAMPLE * CHANNELS))
                try {
                    val rc = track.setStartThresholdInFrames(threshold)
                    if (rc != AudioTrack.SUCCESS && startThresholdLogGate.allow(logNowMs())) {
                        Log.w(TAG, "setStartThresholdInFrames($threshold) 失败: $rc")
                    }
                } catch (e: Exception) {
                    if (startThresholdLogGate.allow(logNowMs())) {
                        Log.w(TAG, "setStartThresholdInFrames($threshold) 异常", e)
                    }
                }
            }
            audioTrack = track
            isVoiceCommActive = (usage == AudioAttributes.USAGE_VOICE_COMMUNICATION)
            true
        } catch (e: Exception) {
            if (createFailLogGate.allow(logNowMs())) {
                Log.e(TAG, "AudioTrack 创建失败", e)
            }
            audioTrack = null
            false
        }
    }

    /**
     * 阻塞写入解码后的 PCM（立体声交错）。
     * 返回 false 表示 track 不可用或写入失败（上层据此停止本次播放）。
     */
    fun writeBlocking(pcm: ShortArray, offset: Int, length: Int): Boolean {
        if (length <= 0) return true
        return synchronized(trackLock) {
            val track = audioTrack ?: return@synchronized false
            var off = offset
            var remaining = length
            while (remaining > 0) {
                val n = try {
                    track.write(pcm, off, remaining)
                } catch (e: Exception) {
                    if (writeFailLogGate.allow(logNowMs())) {
                        Log.e(TAG, "write 失败", e)
                    }
                    return@synchronized false
                }
                if (n <= 0) return@synchronized false
                off += n
                remaining -= n
                writtenFrames += n / CHANNELS
            }
            true
        }
    }

    /** 已写入但尚未播放的帧数（AudioTrack 缓冲深度） */
    fun pendingFrames(playedFrames: Long): Long = synchronized(trackLock) {
        (writtenFrames - playedFrames).coerceAtLeast(0)
    }

    /**
     * 设备时钟采样：优先用 [AudioTrack.getTimestamp] 给出的
     * “播放位置 + CLOCK_MONOTONIC 时刻”，它不包含协程被调度回来的抖动；
     * 成功返回 true 并填充 [out]，失败返回 false，由调用方退回
     * `(playbackHeadFrames, System.nanoTime())`。
     * 传入复用的 [AudioTimestamp]：本方法每 ~10 ms 调一次，不能每次分配。
     */
    fun deviceClockSample(out: AudioTimestamp): Boolean = synchronized(trackLock) {
        val track = audioTrack ?: return@synchronized false
        try {
            if (track.getTimestamp(out) && out.nanoTime > 0L) {
                // 统一成与 playbackHeadFrames 相同的累计帧口径：recover 后新 track
                // 的 framePosition 从 0 起，而回退路径观察的是 baseHead + 新 raw；
                // 不共用基准会让估计器每次切换观测源都判跳变并重置。
                out.framePosition = cumulativeTimestampFrames(out.framePosition, trackBaseFrames)
                return@synchronized true
            }
        } catch (_: Exception) {
        }
        false
    }

    /**
     * 已播放的设备帧数（处理 32 位回绕）。
     *
     * `getPlaybackHeadPosition()` 只在 track flush/reset 时归零，
     * 因此这里用 Int 模运算求增量，天然跨回绕。
     */
    fun playbackHeadFrames(): Long = synchronized(trackLock) {
        val track = audioTrack
        if (track == null) {
            headFrames
        } else {
            // 读失败时回落到上次 raw，delta = 0，不推进播放头；限频告警但不伪造 0
            val raw = try {
                track.playbackHeadPosition
            } catch (e: Exception) {
                if (headReadFailLogGate.allow(logNowMs())) {
                    try {
                        Log.w(TAG, "读取 playbackHeadPosition 失败，保持旧播放头", e)
                    } catch (_: Throwable) {
                        // JVM 单测中 Log 是未实现桩：日志失败不影响播放头逻辑
                    }
                }
                headRaw
            }
            val next = advancePlaybackHead(PlaybackHeadState(headRaw, headFrames), raw)
            headRaw = next.headRaw
            headFrames = next.headFrames
            headFrames
        }
    }

    /** 丢弃未播放数据并重置播放头（重同步 / 新会话） */
    fun flush() {
        synchronized(trackLock) {
            val track = audioTrack ?: return@synchronized
            try {
                track.pause()
                track.flush()
                track.play()
            } catch (_: Exception) {
            }
            headRaw = 0
            headFrames = 0
            writtenFrames = 0
            trackBaseFrames = 0L
        }
    }

    /**
     * AudioTrack 被系统回收/失效后原地重建。
     *
     * 长时间静音欠载后，部分设备会让 `write()` 返回错误；上层不能因此永久
     * 退出反向播放协程，否则只能整条链路重连。这里复用最近一次启动参数
     * （语音模式 / AEC sessionId）重建 track，调用方随后重试写入。
     */
    fun recover(): Boolean {
        if (recoverLogGate.allow(logNowMs())) {
            Log.w(TAG, "AudioTrack 失效，尝试原地重建")
        }
        // stop+start 必须在**同一个** trackLock 临界区内完成：否则会话收尾的
        // player.stop() 可能插在中间，把新 track 建在已失去引用的对象上（泄漏）。
        return synchronized(trackLock) {
            if (stopped) {
                // 会话已收尾（teardown 已 stop 并把 player 置空）：不能再重建。
                if (recoverAbandonLogGate.allow(logNowMs())) {
                    Log.w(TAG, "AudioPlayer 已停止，放弃重建")
                }
                return@synchronized false
            }
            // 保留累计播放头：DriftController 用 device_frames 做差分。
            // 新 track 从 0 开始计数，这里把旧累计值作为基准，后续 raw 增量继续累加，
            // 让 device_frames 在重建前后保持单调。计数回退本身已由
            // protocol/rtp/drift.rs 的 update() 处理（回退时 reset() 并以新计数
            // 重新起算，不会再冻结），所以这只是沿用旧行为、避免无谓的重基准，
            // 不是正确性必需。
            val baseHead = headFrames
            // 不调用 stop()：stop() 会置位收尾标记，而本次重建尚未被禁止。
            releaseTrackLocked()
            val ok = start(startedSessionId, startedVoiceMode)
            // start() 不会复位 stopped，这里能可靠捕获在释放旧 track 与重建
            // 之间置位的收尾标记：刚建出的 track 必须立即释放，不能留成孤儿。
            if (ok && stopped) {
                releaseTrackLocked()
                return@synchronized false
            }
            if (ok) {
                headRaw = 0
                headFrames = baseHead
                // 新 track 的 AudioTimestamp.framePosition 也从 0 起：用 baseHead
                // 作为基准接续累计播放头，保证设备时钟前馈观测口径在 recover 前后连续。
                trackBaseFrames = baseHead
                // 旧 track 未播出的数据已丢弃，新 track 初始欠载为 0
                writtenFrames = baseHead
            }
            ok
        }
    }

    /**
     * 会话收尾但无法安全调用 [stop] 时，立即禁止后续 [recover] 再建 track。
     *
     * 必须**无锁**：播放协程可能正卡在 AudioTrack.write 并持有 trackLock，
     * 在这里抢锁会把整条会话收尾拖死。正确性由 [recover] 在 start 之后的
     * 复查兜底——那一步已持锁，能看到本标记。
     */
    fun markStopped() {
        stopped = true
    }

    fun stop() {
        synchronized(trackLock) {
            stopped = true
            releaseTrackLocked()
        }
    }

    /** 释放当前 track 并复位计数；路由归还共享控制器（仅最后 owner 会恢复基线） */
    private fun releaseTrackLocked() {
        try { audioTrack?.pause() } catch (_: Exception) {}
        try { audioTrack?.flush() } catch (_: Exception) {}
        try { audioTrack?.stop() } catch (_: Exception) {}
        try { audioTrack?.release() } catch (_: Exception) {}
        audioTrack = null
        headRaw = 0
        headFrames = 0
        writtenFrames = 0
        trackBaseFrames = 0L
        routeController.release(routeOwner, routePort)
    }
}
