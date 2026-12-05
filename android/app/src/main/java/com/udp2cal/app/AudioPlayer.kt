package com.udp2cal.app

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.util.Log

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
class AudioPlayer(private val context: Context) {
    companion object {
        private const val TAG = "AudioPlayer"
        private const val SAMPLE_RATE = Udp2CalProtocol.OPUS_SAMPLE_RATE
        private const val CHANNELS = 2
        private const val BYTES_PER_SAMPLE = 2

        /**
         * 输出缓冲：**最小可行值**。
         *
         * 结构上我们每 10 ms 阻塞写一帧，所以缓冲至少要能装下"一帧 + 调度余量"；
         * 2 帧（20 ms）是 low-latency 模式下不因调度抖动周期性断音的下限。
         * 更小的缓冲不会降低听感延迟（延迟主要由抖动缓冲水位决定，
         * 目标水位默认 200 ms），只会把欠载风险换成爆音。
         */
        private const val BUFFER_FRAMES = 2 * Udp2CalProtocol.OPUS_FRAME_SAMPLES
    }

    @Volatile private var audioTrack: AudioTrack? = null
    private var audioManager: AudioManager? = null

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

    /** start() 前的路由快照；stop() 只恢复本次确实改过的部分 */
    private var savedAudioMode: Int = AudioManager.MODE_NORMAL
    private var savedSpeakerphone: Boolean = false
    private var routeSnapshotValid: Boolean = false
    private var routeChanged: Boolean = false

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
        audioManager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        routeChanged = false
        routeSnapshotValid = false
        try {
            audioManager?.let {
                savedAudioMode = it.mode
                @Suppress("DEPRECATION")
                savedSpeakerphone = it.isSpeakerphoneOn
                routeSnapshotValid = true
            }
        } catch (e: Exception) {
            Log.w(TAG, "读取音频路由失败", e)
        }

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

        if (voiceMode) {
            // 语音模式：VOICE_COMMUNICATION + 听筒路由（启用 AEC 管线）
            Log.i(TAG, "AudioPlayer 语音模式")
            routeToEarpiece(true)
            if (!tryCreateTrack(
                    AudioAttributes.USAGE_VOICE_COMMUNICATION, AudioAttributes.CONTENT_TYPE_SPEECH,
                    audioSessionId, finalBufSize
                )
            ) {
                Log.w(TAG, "VOICE_COMMUNICATION 不可用，回退到 MEDIA")
                isVoiceCommActive = false
                routeToEarpiece(false)
                if (!tryCreateTrack(
                        AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_MUSIC,
                        0, finalBufSize
                    )
                ) {
                    Log.e(TAG, "AudioTrack 创建彻底失败")
                    restoreAudioRoute()
                    return false
                }
            }
        } else {
            // 音乐模式：MEDIA + 默认扬声器（不改变音频路由，避免干扰 AudioRecord）
            Log.i(TAG, "AudioPlayer 音乐模式")
            isVoiceCommActive = false
            if (!tryCreateTrack(
                    AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_MUSIC,
                    0, finalBufSize
                )
            ) {
                Log.e(TAG, "AudioTrack 创建彻底失败")
                restoreAudioRoute()
                return false
            }
        }

        try {
            audioTrack?.play()
        } catch (e: Exception) {
            Log.e(TAG, "AudioTrack.play() 失败", e)
            audioTrack?.release()
            audioTrack = null
            restoreAudioRoute()
            return false
        }

        Log.i(TAG, "AudioPlayer 已启动（${if (voiceMode) "语音模式" else "音乐模式"}·${if (isVoiceCommActive) "VOICE_COMMUNICATION" else "MEDIA"}·缓冲 ${finalBufSize / 4} 帧·low-latency)")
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
            audioTrack = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufSize)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .apply { if (sessionId > 0) setSessionId(sessionId) }
                .build()
            isVoiceCommActive = (usage == AudioAttributes.USAGE_VOICE_COMMUNICATION)
            true
        } catch (e: Exception) {
            Log.e(TAG, "AudioTrack 创建失败", e)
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
                    Log.e(TAG, "write 失败", e)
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
            // 读失败时回落到上次 raw，delta = 0，不推进播放头
            val raw = try {
                track.playbackHeadPosition
            } catch (_: Exception) {
                headRaw
            }
            val delta = raw - headRaw
            headRaw = raw
            if (delta > 0) headFrames += delta.toLong()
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
        Log.w(TAG, "AudioTrack 失效，尝试原地重建")
        // stop+start 必须在**同一个** trackLock 临界区内完成：否则会话收尾的
        // player.stop() 可能插在中间，把新 track 建在已失去引用的对象上（泄漏）。
        return synchronized(trackLock) {
            if (stopped) {
                // 会话已收尾（teardown 已 stop 并把 player 置空）：不能再重建。
                Log.w(TAG, "AudioPlayer 已停止，放弃重建")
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

    /** 释放当前 track 并复位计数/路由；调用方必须已持有 trackLock。 */
    private fun releaseTrackLocked() {
        try { audioTrack?.pause() } catch (_: Exception) {}
        try { audioTrack?.flush() } catch (_: Exception) {}
        try { audioTrack?.stop() } catch (_: Exception) {}
        try { audioTrack?.release() } catch (_: Exception) {}
        audioTrack = null
        headRaw = 0
        headFrames = 0
        writtenFrames = 0
        // 与 start() 同一把锁：否则 teardown 的 stop() 会在 recover() 的
        // start() 之后才恢复旧路由，把刚建立的语音路由覆盖掉。
        restoreAudioRoute()
    }

    /**
     * start() 前的路由快照。只恢复本次真的改过的值：音乐模式从不碰路由，
     * stop() 不能反过来强行把系统切到扬声器。
     */
    private fun restoreAudioRoute() {
        if (!routeChanged) return
        routeChanged = false
        if (!routeSnapshotValid) return
        try {
            audioManager?.mode = savedAudioMode
            @Suppress("DEPRECATION")
            audioManager?.isSpeakerphoneOn = savedSpeakerphone
        } catch (e: Exception) {
            Log.w(TAG, "恢复音频路由失败", e)
        }
    }

    private fun routeToEarpiece(toEarpiece: Boolean) {
        if (audioManager == null) return
        routeChanged = true
        try {
            audioManager?.mode =
                if (toEarpiece) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
            @Suppress("DEPRECATION")
            audioManager?.isSpeakerphoneOn = !toEarpiece
        } catch (e: Exception) {
            Log.w(TAG, "路由设置失败", e)
        }
    }
}
