package com.udp2cal.app.service

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.AudioEffect
import android.os.SystemClock
import android.util.Log
import androidx.annotation.StringRes
import androidx.core.content.ContextCompat
import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.Udp2CalProtocol
import com.udp2cal.app.UdpSender
import com.udp2cal.app.native.OpusEncoder
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import kotlinx.coroutines.yield
import java.net.DatagramPacket
import java.security.SecureRandom
import kotlin.coroutines.coroutineContext

/** 语音模式：由编码器快照（而非再次读 Prefs）决定音源与 AEC 路由。 */
internal fun EncoderCfg.voiceMode(): Boolean = signal == 3001

/** 状态卡展示用：当前码率控制模式的**唯一推导点**。 */
internal fun vbrModeOf(vbr: Int, vbrConstraint: Int): VbrMode = when {
    vbr == 0 -> VbrMode.CBR
    vbrConstraint == 1 -> VbrMode.VBR_CONSTRAINED
    else -> VbrMode.VBR
}

/** 状态卡展示用：当前码率控制模式 */
internal fun EncoderCfg.vbrMode(): VbrMode = vbrModeOf(vbr, vbrConstraint)

/**
 * 读返回负值时是否作为设备失效上报。
 *
 * AudioRecord.read 阻塞等待期间调用 stop() 会唤醒它并返回负值；若采集协程
 * 此时已经取消，那是正常停止路径，必须安静退出，不能把“读取失败”写进 UI。
 * 只有协程仍在运行时出现的负返回才是真实设备失效。
 */
internal fun shouldReportCaptureStall(readResult: Int, stillActive: Boolean): Boolean =
    readResult < 0 && stillActive

/**
 * 音源候选（按优先级）：首选音源初始化/启动失败时回退 MIC 直出。
 * 3003=UNPROCESSED / 3004=VOICE_RECOGNITION 都不做系统降噪处理，
 * 用于绕过系统级 AI 降噪对高频的削切。
 */
internal fun micSourceAttempts(signal: Int): List<Pair<Int, AudioSource>> = when (signal) {
    3001 -> listOf(
        MediaRecorder.AudioSource.VOICE_COMMUNICATION to AudioSource.SYSTEM_NS,
        MediaRecorder.AudioSource.MIC to AudioSource.SYSTEM_NS_FALLBACK,
    )
    3003 -> listOf(
        MediaRecorder.AudioSource.UNPROCESSED to AudioSource.RAW_UNPROCESSED,
        MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT_FALLBACK,
    )
    3004 -> listOf(
        MediaRecorder.AudioSource.VOICE_RECOGNITION to AudioSource.VOICE_RECOGNITION,
        MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT_FALLBACK,
    )
    else -> listOf(MediaRecorder.AudioSource.MIC to AudioSource.MIC_DIRECT)
}

/**
 * 依次尝试候选音源，返回首个非 null 结果；某个候选抛异常或返回 null 时继续下一个。
 * 全部失败返回 null（调用方映射为受控的 error_mic_init）。
 */
internal fun <T, R> firstSuccessfulAttempt(attempts: List<T>, attempt: (T) -> R?): R? {
    for (item in attempts) {
        val result = try {
            attempt(item)
        } catch (_: Exception) {
            null
        }
        if (result != null) return result
    }
    return null
}

/** AEC 使能返回值判定：只有 AudioEffect.SUCCESS 才可上报 ENABLED。 */
internal fun isAecEnableSuccess(result: Int): Boolean = result == AudioEffect.SUCCESS

/**
 * 30 s 发送诊断：按编码尝试帧数折算的平均耗时（µs）。
 * 分母 `frames` 是窗口内**编码尝试帧数**（`statFrames`）；read/encode/send
 * 三段总耗时均按同一分母换算，未执行的阶段（如未连接/DTX/写头失败时的
 * encode/send）计 0。注意 `read` 在每一帧（含不编码的帧）都会执行并累加，
 * 但同样除以编码尝试帧数，因此它表示"窗口内单帧 read 总耗时 / 编码尝试帧数"，
 * 连接暂停或 DTX 比例越高该值被摊得越大，不等于单次 read 的实际耗时。
 */
internal fun avgFrameTimeUs(totalNs: Long, frames: Long): Long =
    if (frames <= 0) 0L else totalNs / frames / 1_000L

/**
 * 正向发送码率（kbps）：窗口内成功发出的负载字节数 / 纳秒窗口。
 * 单位换算：`bytes*8` bit ÷ `(windowNs/1e9)` s ÷ 1000 = `bytes*8*1e6/windowNs`；
 * `windowNs` 下限取 1 防除零。
 */
internal fun kbpsFromBytesAndWindowNs(bytes: Long, windowNs: Long): Float {
    val safeNs = windowNs.coerceAtLeast(1L)
    return (bytes * 8.0 * 1_000_000.0 / safeNs).toFloat()
}

/** 未满一帧的装配余量峰值（采样数）换算为毫秒（向下取整）。 */
internal fun assembleRemainderMs(samples: Int, sampleRate: Int): Int =
    if (sampleRate <= 0) 0 else samples * 1000 / sampleRate

/**
 * 正向发送状态机（纯逻辑，便于表驱动单测）。
 *
 * 规则（规范 4.3/4.4/8.1）：
 *   * 时间戳每帧无条件 +480（DTX/断连也保留媒体时间）；
 *   * 序列号只属于真正发出的包：编码失败/发送失败/DTX/无新鲜 ACK 都不 +1；
 *   * ACK 不新鲜时不编码不发送，时间戳照常推进；
 *   * marker = 首包 / 上帧应发未发（gapPending：DTX、编码失败、写头或发送失败）
 *     后的首个成功包 / 距上一个成功发送的包超过 RESYNC_GAP_MS（断流恢复）。
 */
internal class TxFrameState(seedSeq: Int, seedTimestamp: Int) {
    data class SendPlan(
        val shouldEncode: Boolean,
        val marker: Boolean,
        val seq: Int,
        val timestamp: Int,
        val nowMono: Long,
    )

    var seq: Int = seedSeq and 0xFFFF
        private set
    var timestamp: Int = seedTimestamp
        private set
    var first: Boolean = true
        private set
    var lastSentMono: Long = 0L
        private set
    var sentPackets: Long = 0L
        private set

    /** 应编码的帧未产出可发送包（DTX/编码失败/写头或发送失败）：下一成功包必须置 M=1 */
    var gapPending: Boolean = false
        private set

    fun plan(nowMono: Long, ackFresh: Boolean): SendPlan = SendPlan(
        shouldEncode = ackFresh,
        marker = first || gapPending ||
            (nowMono - lastSentMono > Udp2CalProtocol.RESYNC_GAP_MS.toLong()),
        seq = seq,
        timestamp = timestamp,
        nowMono = nowMono,
    )

    /** 只有编码出数据且 send 成功才推出 seq/marker 状态（timestamp 由 [finishFrame] 推进）。 */
    fun complete(plan: SendPlan, encodedLen: Int, sent: Boolean) {
        if (!plan.shouldEncode) return
        if (encodedLen > 0 && sent) {
            lastSentMono = plan.nowMono
            first = false
            seq = (plan.seq + 1) and 0xFFFF
            sentPackets++
            gapPending = false
        } else {
            // 本应编码/发送却未发出（DTX、编码失败、写头或发送失败）：不占号，
            // 但记下短断点，下一成功包用 M=1 标记（可能短于 RESYNC_GAP_MS）。
            gapPending = true
        }
    }

    /** 每帧结束时无条件推进媒体时间戳（Int 自然回绕） */
    fun finishFrame() {
        timestamp += Udp2CalProtocol.OPUS_FRAME_SAMPLES
    }
}

/** 音源描述见 [AudioSource]；界面按枚举映射资源字符串。 */

/**
 * 正向链路：采集 → 编码 → RTP → 主 socket。
 *
 * 每个采集会话创建一个实例，只持有正向独占状态（编码器、AudioRecord、AEC、
 * 已生效参数快照）。跨链路的生命周期动作通过 [Host] 回给 CaptureLifecycle，
 * 不直接操作任务槽或 Service。
 */
internal class ForwardLink(
    private val context: Context,
    private val status: StatusBus,
    private val dispatcher: CoroutineDispatcher,
    private val host: Host,
) {
    companion object {
        private const val TAG = SERVICE_TAG

        /** 正向 Opus 帧采样数（10 ms @ 48 kHz，单声道） */
        private const val FRAME = Udp2CalProtocol.OPUS_FRAME_SAMPLES

        /** AEC 启用失败日志限频窗口（跨会话共享，避免每次重启刷屏） */
        private const val AEC_FAIL_LOG_INTERVAL_MS = 30_000L
        private val aecFailLogLock = Any()
        @Volatile private var lastAecFailLogAtMs = 0L
    }

    /** 正向链路向会话生命周期请求的动作 */
    interface Host {
        /** 硬件初始化失败：写错误并停止服务。错误用资源 id，便于切换语言后重取文案。 */
        fun fail(@StringRes id: Int, vararg args: Any)

        /** 采集设备失效：本次链路结束，不再自动重连 */
        fun onCaptureStalled()

        /** 采集链路参数变化，请求重建；返回 false 表示已有重启在途（静默） */
        fun requestLinkRestart(): Boolean

        /** 反向播放器按需创建（AEC 需要麦克风的 sessionId） */
        fun ensurePlayer(voiceMode: Boolean, sessionId: Int)

        /**
         * 低频诊断日志（30 s 一次）：在后台线程做字符串格式化与 Log，
         * 避免在采集热循环线程上分配/走 binder。默认同步执行便于测试替代实现。
         */
        fun runDiagnostic(block: () -> Unit) {
            block()
        }
    }

    private var encoder: OpusEncoder? = null
    // stopCapture 在主线程调用，采集协程在专用线程写，必须 volatile
    @Volatile private var audioRecord: AudioRecord? = null
    private var aecInstance: AcousticEchoCanceler? = null

    /** 已生效的编码器参数快照；null 表示尚未与编码器对齐 */
    @Volatile private var appliedCfg: EncoderCfg? = null
    @Volatile private var appliedSignal: Int = Int.MIN_VALUE
    @Volatile private var appliedTestTone: Boolean = false

    /**
     * 创建并启动正向编码器。
     *
     * 参数一律取**当前 Prefs 的快照**，不取入参：重建链路可能就发生在
     * 用户刚改完设置之后（例如语音↔音乐），用旧入参会把新设置丢掉。
     * 快照同时作为 appliedCfg 的初值，构造与"已生效"状态原子一致。
     */
    fun prepare(): EncoderCfg? {
        val cfg0 = EncoderCfg.fromPrefs()
        // 测试音开关同样取当前 Prefs 快照（与 cfg0 同一时刻），不取调用方可能
        // 已过期的 CaptureParams：挂起/重启排队期间用户切换开关也能立即生效。
        val testTone = Prefs.testToneMode
        val enc = OpusEncoder(
            sampleRateHz = Udp2CalProtocol.OPUS_SAMPLE_RATE,
            cfg = cfg0,
        )
        encoder = enc
        appliedCfg = cfg0
        appliedSignal = cfg0.signal
        appliedTestTone = testTone
        if (!enc.start()) {
            status.update { it.copy(fatal = true) }
            host.fail(R.string.error_encoder_init)
            return null
        }
        if (enc.frameSize != FRAME) {
            status.update { it.copy(fatal = true) }
            host.fail(R.string.error_encoder_frame_size, enc.frameSize)
            return null
        }
        return cfg0
    }

    /** 采集热循环；运行在 [dispatcher] 这条专用单线程上（见 CaptureLifecycle 注释） */
    suspend fun run(sender: UdpSender, cfg: EncoderCfg) {
        val enc = encoder ?: return
        val voiceMode = cfg.voiceMode()
        // 使用 prepare() 的快照，保证 actual 运行模式与 appliedTestTone 一致
        val testTone = appliedTestTone
        // 会话开始统一清空上一次的音源/AEC 状态；失败分支不必逐处重置。
        status.update { it.copy(audioSource = AudioSource.MIC_DIRECT, aec = AecState.NONE) }
        withContext(dispatcher) {
            if (testTone) runTestToneLoop(enc, sender, voiceMode)
            else runMicCaptureLoop(enc, sender, cfg)
        }
    }

    /** 阻塞在 AudioRecord.read 里的采集线程只有 stop() 能唤醒 */
    fun stopRecord() {
        try { audioRecord?.stop() } catch (_: Exception) {}
    }

    /** 会话收尾：释放本次链路的全部音频对象 */
    fun teardown() {
        try { audioRecord?.stop() } catch (_: Exception) {}
        try { audioRecord?.release() } catch (_: Exception) {}
        audioRecord = null
        encoder?.stop()
        encoder = null
        try { aecInstance?.release() } catch (_: Exception) {}
        aecInstance = null
    }

    private suspend fun runMicCaptureLoop(enc: OpusEncoder, sender: UdpSender, cfg: EncoderCfg) {
        val voiceMode = cfg.voiceMode()
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            status.update { it.copy(fatal = true) }
            host.fail(R.string.error_mic_init_denied)
            return
        }
        // 采集/编码/发送跑在同一条线程上：提到音频优先级，避免被后台任务抢占
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO)
        val minBufSize = AudioRecord.getMinBufferSize(
            Udp2CalProtocol.OPUS_SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT
        )
        if (minBufSize == AudioRecord.ERROR || minBufSize == AudioRecord.ERROR_BAD_VALUE) {
            status.update { it.copy(fatal = true) }
            host.fail(R.string.error_mic_unsupported)
            return
        }
        val bufferSize = minBufSize.coerceAtLeast(FRAME * 2 * 2)

        // 音源候选（按优先级）：首选音源初始化**或启动**失败时回退 MIC 直出。
        // 构造 / startRecording 抛异常或未进入录制状态都视为该源失败，释放后试下一个。
        val attempts = micSourceAttempts(cfg.signal)
        var source: AudioSource = AudioSource.MIC_DIRECT
        val record = firstSuccessfulAttempt(attempts) { (audioSource, label) ->
            var candidate: AudioRecord? = null
            try {
                candidate = AudioRecord(
                    audioSource,
                    Udp2CalProtocol.OPUS_SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT, bufferSize
                )
                if (candidate.state != AudioRecord.STATE_INITIALIZED) {
                    try { candidate.release() } catch (_: Exception) {}
                    null
                } else {
                    candidate.startRecording()
                    if (candidate.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
                        try { candidate.stop() } catch (_: Exception) {}
                        try { candidate.release() } catch (_: Exception) {}
                        null
                    } else {
                        source = label
                        candidate
                    }
                }
            } catch (_: Exception) {
                // startRecording 可能抛 IllegalStateException / UnsupportedOperationException 等：
                // 释放该源后继续回退，不能穿透成 error_unknown。
                try { candidate?.stop() } catch (_: Exception) {}
                try { candidate?.release() } catch (_: Exception) {}
                null
            }
        }

        if (record == null) {
            status.update { it.copy(audioSource = AudioSource.MIC_DIRECT, aec = AecState.NONE, fatal = true) }
            host.fail(R.string.error_mic_init)
            return
        }
        audioRecord = record

        var aecState = AecState.NONE
        if (voiceMode && AcousticEchoCanceler.isAvailable()) {
            var aec: AcousticEchoCanceler? = null
            try {
                aec = AcousticEchoCanceler.create(record.audioSessionId)
                if (aec == null) {
                    aecState = AecState.UNAVAILABLE
                } else {
                    // 属性赋值会丢弃 setEnabled 的返回码：必须显式检查，失败则释放并如实标记
                    val result = aec.setEnabled(true)
                    if (isAecEnableSuccess(result)) {
                        aecInstance = aec
                        aecState = AecState.ENABLED
                    } else {
                        try { aec.release() } catch (_: Exception) {}
                        aecState = AecState.UNAVAILABLE
                        logAecEnableFailure(result)
                    }
                }
            } catch (e: Exception) {
                try { aec?.release() } catch (_: Exception) {}
                aecState = AecState.UNAVAILABLE
                try {
                    Log.w(TAG, "AEC create 失败", e)
                } catch (_: Throwable) {
                    // JVM 单测中 Log 是未实现桩：日志失败不影响采集路径
                }
            }
        }

        // 反向播放器必须在 AudioRecord 之后创建：复用其 sessionId 才能让
        // AudioTrack 与麦克风同属一条 AEC 管线
        host.ensurePlayer(voiceMode, record.audioSessionId)

        status.update { it.copy(audioSource = source, aec = aecState, isRunning = true) }

        try {
            sendFrames(enc, sender) { buf, off, len ->
                record.read(buf, off, len, AudioRecord.READ_BLOCKING)
            }
        } finally {
            try { record.stop() } catch (_: Exception) {}
        }
    }

    /** AEC 启用失败日志限频记录（跨会话共享时间戳，避免重启刷屏） */
    private fun logAecEnableFailure(result: Int) {
        val nowMs = SystemClock.elapsedRealtime()
        synchronized(aecFailLogLock) {
            val last = lastAecFailLogAtMs
            if (last != 0L && nowMs - last < AEC_FAIL_LOG_INTERVAL_MS) return
            lastAecFailLogAtMs = nowMs
        }
        try {
            Log.w(TAG, "AEC setEnabled(true) 失败（返回 $result），状态记为不可用")
        } catch (_: Throwable) {
            // JVM 单测中 Log 是未实现桩：日志失败不影响采集路径
        }
    }

    private suspend fun runTestToneLoop(enc: OpusEncoder, sender: UdpSender, voiceMode: Boolean) {
        host.ensurePlayer(voiceMode, 0)
        status.update {
            it.copy(audioSource = AudioSource.TEST_TONE, aec = AecState.NONE, isRunning = true)
        }
        val omega = 2.0 * Math.PI * 1000.0 / Udp2CalProtocol.OPUS_SAMPLE_RATE
        var phase = 0.0
        // 节拍由 sendFrames 的 1 帧整形统一负责，这里只负责把样本填满
        sendFrames(enc, sender) { buf, off, len ->
            for (i in 0 until len) {
                buf[off + i] = (Math.sin(phase) * 16384.0).toInt().toShort()
                phase += omega
                if (phase > 2.0 * Math.PI) phase -= 2.0 * Math.PI
            }
            len
        }
    }

    /**
     * 运行期参数对齐（发送循环每 100 ms 调一次）。
     *
     * 分两类，因为"能不能热改"取决于参数落在哪一层：
     *
     * 1. **编码器参数** —— 码率 / 复杂度 / 带宽 / DTX / VBR / VBR 约束 / FEC / 丢包率 /
     *    信号提示：直接 `OPUS_SET_*`，下一帧生效，不断流、不重连。
     * 2. **采集链路参数** —— 语音↔音乐（决定 AudioRecord 音源是 VOICE_COMMUNICATION
     *    还是 MIC、是否挂 AEC、AudioTrack 是否走语音通路）、测试音开关：
     *    这些都在对象创建时定型，Opus 的 signal 提示改了也没用（音源不变）。
     *    只能重建链路——走既有的 restart 通道，代价是约 1 s 的重连。
     *
     * 第二类先判：重建期间不去打 ctl（新编码器还没建好）。
     */
    private fun applyRuntimeConfig(enc: OpusEncoder) {
        val signal = Prefs.opusSignal
        val testTone = Prefs.testToneMode
        if (signal != appliedSignal || testTone != appliedTestTone) {
            if (host.requestLinkRestart()) {
                Log.i(
                    TAG,
                    "采集链路参数变化（音源 $appliedSignal→$signal，测试音 $appliedTestTone→$testTone），重建采集链路"
                )
            }
            return
        }

        val want = EncoderCfg.fromPrefs()
        if (want == appliedCfg) return
        val ok = enc.update(
            complexity = want.complexity,
            signalType = want.signal,
            bandwidth = want.bandwidth,
            dtx = want.dtx,
            vbr = want.vbr,
            bitrateKbps = want.bitrateKbps,
            fec = want.fec,
            packetLoss = want.packetLoss,
            vbrConstraint = want.vbrConstraint,
        )
        if (!ok) return // 编码器已销毁（退出中），下一轮自然不再调用
        val old = appliedCfg
        appliedCfg = want
        Log.i(
            TAG,
            "编码参数热更新: ${old?.bitrateKbps}→${want.bitrateKbps}k " +
                "cplx=${want.complexity} bw=${want.bandwidth} dtx=${want.dtx} " +
                "vbr=${want.vbr} vbrc=${want.vbrConstraint} fec=${want.fec} pl=${want.packetLoss}"
        )
        status.update {
            it.copy(
                bitrateTargetKbps = want.bitrateKbps,
                vbrMode = want.vbrMode(),
                opusBandwidth = want.bandwidth,
            )
        }
    }

    /**
     * 统一的 10 ms 帧发送循环。
     *
     * 规则（规范 4.3/4.4/8.1）：
     *   * 每帧时间戳 +480，**无条件推进**（DTX/断连也保留媒体时间）；
     *   * 序列号只属于真正发出的包：编码失败/发送失败/DTX/无新鲜 ACK 都不 +1；
     *   * 未连接（无新鲜 ACK）时不编码不发送，时间戳照常推进。
     *
     * **1 帧节拍整形（发送前对齐）**：AudioRecord 的阻塞读天然成簇返回
     * （常见 20 ms 一次）。旧实现在 send 之后才等待，下一次阻塞读会把等待
     * 直接吃掉，同簇的两个 10 ms 帧仍会背靠背发出。这里在 encode/send
     * **之前**对齐 10 ms 网格：先等到本帧槽位再发；落后超过半帧就重锚，
     * 绝不用连续突发追赶。这样一簇两帧会被拆到相邻两个 10 ms 槽位。
     */
    private suspend fun sendFrames(
        enc: OpusEncoder,
        sender: UdpSender,
        readInto: suspend (ShortArray, Int, Int) -> Int,
    ) {
        val pcm = ShortArray(FRAME)
        val packet = ByteArray(Udp2CalProtocol.RTP_MAX_PACKET)
        // 复用同一 DatagramPacket（本函数只在采集线程执行，无跨线程共享）
        val rtpPacket = DatagramPacket(packet, 0)
        val rnd = SecureRandom()
        val tx = TxFrameState(rnd.nextInt() and 0xFFFF, rnd.nextInt())
        var byteCount = 0L
        /** 上次 1 s 码率统计时刻（nanoTime，单调时钟；校时回拨不影响间隔） */
        var lastReportNs = System.nanoTime()
        /** 已累积但还不足一帧的样本数 */
        var filled = 0
        /** 节拍网格上的下一个发送时刻（nanoTime） */
        val frameNs = FRAME * 1_000_000_000L / Udp2CalProtocol.OPUS_SAMPLE_RATE
        var nextSendAt = System.nanoTime()
        /** 上次运行期参数对齐时刻（nanoTime，单调时钟） */
        var lastCfgCheckNs = 0L
        // Plan §6：发送端隐藏积压打点。read/encode/send 分段计时 + 装配缓冲峰值，
        // 30 s 打一行，用来判断“接收端看着均匀，发送端却越排越多”。
        var statsAt = System.nanoTime()
        var readNs = 0L
        var encodeNs = 0L
        var sendNs = 0L
        /** 30 s 窗口内编码尝试帧数（shouldEncode 的帧）；三段平均耗时的共同分母 */
        var statFrames = 0L
        var maxFilled = 0
        /** 30 s 窗口内最大的节拍迟到量（nanoTime 差；仅诊断） */
        var paceLateMaxNs = 0L
        /** 30 s 窗口内因落后半帧以上而重锚的次数（仅诊断） */
        var paceRebases = 0L
        /** RTP 头写入失败限频日志：上次记录时刻（nanoTime）与自上次记录以来的失败帧数 */
        var headerFailLogAtNs = 0L
        /**
         * 自上次记录日志以来累计的写头失败帧数（非固定 1 s 窗口：长时间无失败后
         * 下一次失败会立即记录，此后按 1 s 间隔记录并重置计数）。
         */
        var headerFailCount = 0L

        while (coroutineContext.isActive) {
            // AudioRecord.read 允许返回不足请求量的样本（缓冲区尚未填满）。
            // 必须累积到整 480 采样再编码：补零发送等于丢音频，且会让帧率翻倍
            // （实测 190 包/秒 → 接收端缓冲被灌满，41% 的包被判超窗丢弃）。
            val readStart = System.nanoTime()
            val n = readInto(pcm, filled, FRAME - filled)
            readNs += System.nanoTime() - readStart
            if (n < 0) {
                // 设备失效：不空转，交给外层收尾。正常停止时 stopRecord() 会
                // 唤醒阻塞读并返回负值；此时协程已取消，不能误报“读取失败”。
                if (shouldReportCaptureStall(n, coroutineContext.isActive)) {
                    host.onCaptureStalled()
                }
                return
            }
            if (n == 0) {
                // READ_BLOCKING 下返回 0 很罕见（设备暂时没产出数据）。立即重试
                // 会变成忙等，让出 2 ms 给系统补数据，也给取消一个观察点。
                delay(2)
                continue
            }
            filled += n
            if (filled < FRAME) {
                // 只记录“未满一帧”的装配余量：整帧会被立即消费，若也计入 maxFilled
                // 会恒顶到 480，导致 assemble_peak 恒为 10 ms（无诊断意义）。
                if (filled > maxFilled) maxFilled = filled
                continue
            }
            filled = 0

            // 间隔/限频一律用单调时钟（nanoTime）：系统校时回拨不会冻结热更新或码率统计
            val monoNowNs = System.nanoTime()
            // 每 100 ms 对齐一次 Prefs：设置页的改动在下一帧就生效
            if (monoNowNs - lastCfgCheckNs >= 100_000_000L) {
                lastCfgCheckNs = monoNowNs
                applyRuntimeConfig(enc)
            }
            // ── 1 帧节拍整形（在 encode/send 之前）──
            // AudioRecord 的阻塞读通常按 20 ms 成簇返回；旧实现在 send 之后
            // 才等待，下一次 read 会把等待时间直接吃掉，同簇的两帧仍会
            // 背靠背发出。这里先对齐到本帧的 10 ms 槽位再发送。
            val paceNow = System.nanoTime()
            val lateNs = paceNow - nextSendAt
            if (!tx.first && lateNs > paceLateMaxNs) paceLateMaxNs = lateNs
            if (lateNs > frameNs / 2) {
                // 采集/调度已落后超过半帧：重锚到当前时刻，不用突发补发
                nextSendAt = paceNow
                if (!tx.first) paceRebases++
            } else if (lateNs < 0L) {
                val waitNs = -lateNs
                if (waitNs >= 1_000_000L) delay(waitNs / 1_000_000L)
                else yield() // 不足 1 ms：让出执行权，不忙等
            }
            nextSendAt += frameNs

            val nowMono = SystemClock.elapsedRealtime()
            val plan = tx.plan(nowMono, sender.isAckFresh(nowMono))
            if (plan.shouldEncode) {
                val encStart = System.nanoTime()
                val n = enc.encodeTo(pcm, packet, Udp2CalProtocol.RTP_HEADER_SIZE)
                encodeNs += System.nanoTime() - encStart
                statFrames++
                if (n <= 0) {
                    // DTX 空帧/编码失败：不占号也不发送，但记断点（下一成功包 M=1）
                    tx.complete(plan, n, sent = false)
                } else {
                    val headerOk = Udp2CalProtocol.writeRtpHeader(
                        packet, 0, plan.marker, plan.seq, plan.timestamp, sender.forwardSsrc
                    )
                    if (!headerOk) {
                        // native 未写入任何字节（dest 容量不足/offset 非法）：本次不发送，
                        // 也不推进 seq（timestamp 照常走 finishFrame）。日志限频 1 s 一次。
                        headerFailCount++
                        if (monoNowNs - headerFailLogAtNs >= 1_000_000_000L) {
                            headerFailLogAtNs = monoNowNs
                            val skipped = headerFailCount
                            headerFailCount = 0L
                            host.runDiagnostic {
                                Log.e(TAG, "RTP 头写入失败，跳过发送（窗口内 $skipped 帧）")
                            }
                        }
                        // 写头失败同样算“应发未发”：不占号，下一成功包置 marker
                        tx.complete(plan, n, sent = false)
                    } else {
                        val sendStart = System.nanoTime()
                        rtpPacket.length = Udp2CalProtocol.RTP_HEADER_SIZE + n
                        val sent = sender.send(rtpPacket)
                        sendNs += System.nanoTime() - sendStart
                        if (sent) byteCount += n
                        tx.complete(plan, n, sent)
                    }
                }
            }
            // 时间戳无条件按媒体时间推进（DTX/断连期间也走），恢复后时间轴自然留缺口
            tx.finishFrame()

            if (monoNowNs - lastReportNs >= 1_000_000_000L) {
                val kbps = kbpsFromBytesAndWindowNs(byteCount, monoNowNs - lastReportNs)
                status.update { it.copy(bitrateKbps = kbps) }
                byteCount = 0
                lastReportNs = monoNowNs
            }
            val statsElapsed = System.nanoTime() - statsAt
            if (statsElapsed >= 30_000_000_000L) {
                // 诊断字符串格式化/Log 移出采集热循环线程
                val sFrames = statFrames
                val sRead = readNs
                val sEncode = encodeNs
                val sSend = sendNs
                val sPeak = maxFilled
                val sLate = paceLateMaxNs
                val sRebases = paceRebases
                host.runDiagnostic {
                    Log.i(
                        TAG,
                        "tx30s frames=$sFrames" +
                            " read=${avgFrameTimeUs(sRead, sFrames)}us" +
                            " encode=${avgFrameTimeUs(sEncode, sFrames)}us" +
                            " send=${avgFrameTimeUs(sSend, sFrames)}us" +
                            " assemble_peak=${assembleRemainderMs(sPeak, Udp2CalProtocol.OPUS_SAMPLE_RATE)}ms" +
                            " pace_late=${sLate / 1_000_000}ms rebase=$sRebases"
                    )
                }
                statsAt = System.nanoTime()
                readNs = 0
                encodeNs = 0
                sendNs = 0
                statFrames = 0
                maxFilled = 0
                paceLateMaxNs = 0
                paceRebases = 0
            }
        }
    }
}
