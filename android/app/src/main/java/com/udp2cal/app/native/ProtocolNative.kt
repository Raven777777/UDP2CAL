package com.udp2cal.app.native

/**
 * 协议实现的 JNI 入口——**唯一的协议真源是 `protocol` crate 的 Rust 源文件**。
 *
 * v1.4.0 之前，`com.udp2cal.app.Udp2CalProtocol` 是 Rust 版的 Kotlin 手工移植副本，
 * 每次改协议都要改两处并人工比对。现在行为全部由 Rust 提供（Android 端
 * `libudp2cal_protocol.so`、桌面 JVM 单测 `udp2cal_protocol.dll`，同一套符号），
 * `Udp2CalProtocol` 只剩常量与 DTO 转换。
 *
 * 约定：
 * * 句柄是 `Long`，`0` 表示已释放；`close()` 之后不得再用。
 * * 数组类返回值用「整型数组按字段顺序展开」「`LongArray` 打包多返回值」表达，
 *   避免为每个 DTO 写一遍 JNI 对象构造。
 * * 返回 NaN 的 `Double` 表示「无值」（Kotlin 侧转成 `null`）。
 */
internal object ProtocolNative {

    /** native 库加载失败原因；`null` 表示加载成功。失败后调用 native 方法仍会抛 LinkageError。 */
    @Volatile internal var loadError: LinkageError? = null
        private set

    init {
        try {
            System.loadLibrary("udp2cal_protocol")
            // 建立 Java System.nanoTime() ↔ Rust Instant 的基准；必须紧随 load 之后
            clockSync(System.nanoTime())
        } catch (e: LinkageError) {
            // 不把 Error 从 object 初始化里抛出：留下明确失败状态供上层检查
            loadError = e
            try {
                android.util.Log.e("ProtocolNative", "加载 libudp2cal_protocol 失败", e)
            } catch (_: Throwable) {
                // JVM 单测里 android.util.Log 是未实现桩：忽略日志调用本身，不影响失败状态
            }
        }
    }

    // ── 时钟桥 ────────────────────────────────────────────────────────────

    external fun clockSync(javaNanos: Long)

    // ── 常量（防两端漂移，见 Udp2CalProtocolTest） ────────────────────────

    external fun constants(): LongArray

    external fun constantsReal(): DoubleArray

    external fun waterTargetMs(): Int

    // ── 控制面 ────────────────────────────────────────────────────────────

    /** 控制头解析，要求数据报长度精确匹配 */
    external fun parseControl(buf: ByteArray, len: Int): LongArray?

    external fun buildControl(msgType: Int, deviceId: ByteArray, payload: ByteArray): ByteArray?

    /** `[reversePort, forwardSsrc, payloadType, frameMs, complexity, signal, bandwidth, opusFlags, bitrateKbps, packetLoss]` */
    external fun connectDecode(buf: ByteArray, offset: Int, len: Int): IntArray?

    external fun connectEncode(
        reversePort: Int,
        forwardSsrc: Int,
        payloadType: Int,
        frameMs: Int,
        complexity: Int,
        signal: Int,
        bandwidth: Int,
        opusFlags: Int,
        bitrateKbps: Int,
        packetLoss: Int,
    ): ByteArray?

    /** `[reverseSsrc, payloadType, frameMs, forwardSsrc]` */
    external fun ackDecode(buf: ByteArray, offset: Int, len: Int): IntArray?

    external fun ackEncode(
        reverseSsrc: Int,
        payloadType: Int,
        frameMs: Int,
        forwardSsrc: Int,
    ): ByteArray?

    /** DISCOVER_REPLY 的监听端口；非法为 0 */
    external fun discoverPort(buf: ByteArray, offset: Int, len: Int): Int

    /** DISCOVER_REPLY 的设备名；非法为 null（空名已由 Rust 回落成默认名） */
    external fun discoverName(buf: ByteArray, offset: Int, len: Int): String?

    external fun clampBitrate(kbps: Int): Int

    external fun snapBitrate(kbps: Int): Int

    // ── RTP ──────────────────────────────────────────────────────────────

    /** `[marker, seq, timestamp, ssrc, payloadOffset, payloadLength]` */
    external fun parseRtp(buf: ByteArray, len: Int): LongArray?

    /**
     * 同 [parseRtp]，但把字段写入调用方数组（长度 ≥6）并返回是否成功。
     * 热路径（反向接收，每包一次）用它复用数组，避免每包分配。
     */
    external fun parseRtpInto(buf: ByteArray, len: Int, out: LongArray): Boolean

    external fun writeRtpHeader(
        dest: ByteArray,
        offset: Int,
        marker: Boolean,
        seq: Int,
        timestamp: Int,
        ssrc: Int,
    ): Boolean

    external fun extendSeq(highest: Long, seq: Int): Long

    external fun extendTs(highest: Long, ts: Long): Long

    // ── JitterBuffer ─────────────────────────────────────────────────────

    external fun jbCreate(): Long

    external fun jbDestroy(h: Long)

    external fun jbReset(h: Long)

    /** 仅当该时间戳落后于播放头时重置；返回是否重置。 */
    external fun jbResetIfBehind(h: Long, ts: Long): Boolean

    external fun jbInsert(
        h: Long,
        seq: Int,
        ts: Long,
        marker: Boolean,
        buf: ByteArray,
        offset: Int,
        length: Int,
    ): Boolean

    /** 返回值即 [com.udp2cal.app.Udp2CalProtocol.Pull] 的判别值 */
    external fun jbPull(h: Long, ringMs: Int, pipeMs: Int, out: ByteArray): Int

    /** 取一帧用于阶跃裁剪；调用方必须解码后丢弃 PCM。 */
    external fun jbPullTrim(h: Long, out: ByteArray): Int

    /**
     * 前瞻播放位上的包但**不消费**它（Opus 带内 FEC 重建用）。
     * 返回负载长度；0 表示播放位的包还没到（调用方退回 PLC）。
     */
    external fun jbPeek(h: Long, out: ByteArray): Int

    /** 起播所需的连续媒体水位（毫秒）。 */
    external fun jbSetStartPrebufferMs(h: Long, ms: Int)

    external fun jbNextSeq(h: Long): Long

    external fun jbNextTs(h: Long): Long

    external fun jbHighestTs(h: Long): Long

    external fun jbPlaying(h: Long): Boolean

    external fun jbPlcRun(h: Long): Int

    external fun jbEpoch(h: Long): Long

    external fun jbLastRebaseReason(h: Long): String?

    external fun jbPulledLength(h: Long): Int

    external fun jbWaterMs(h: Long): Int

    external fun jbOccupancyMs(h: Long): Int

    external fun jbArrivalNanosAt(h: Long, ts: Long): Long

    external fun jbLate(h: Long): Long

    external fun jbDuplicate(h: Long): Long

    external fun jbResyncs(h: Long): Long

    external fun jbSeqRealign(h: Long): Long

    external fun jbOverflow(h: Long): Long

    external fun jbPlcFrames(h: Long): Long

    external fun jbMaxPlcRun(h: Long): Int

    external fun jbHoldFrames(h: Long): Long

    external fun jbStepTrims(h: Long): Long

    // ── StepAbsorber ─────────────────────────────────────────────────────

    external fun saCreate(): Long

    external fun saDestroy(h: Long)

    external fun saReset(h: Long)

    /** 打包返回 `frames shl 32 or (limited ? 1 : 0)` */
    external fun saDecide(h: Long, jbWaterMs: Int, pipeMs: Int, canTrim: Boolean, targetMs: Int): Long

    /** 同 [saDecide]，显式传入 `System.nanoTime()`（单测推进虚拟时间用）。 */
    external fun saDecideAt(
        h: Long,
        jbWaterMs: Int,
        pipeMs: Int,
        canTrim: Boolean,
        targetMs: Int,
        nowNanos: Long,
    ): Long

    external fun saHits(h: Long): Long

    external fun saTrimsInWindow(h: Long): Int

    external fun saTakeLimitedLog(h: Long): Boolean

    // ── DeviceRateEstimator（声卡时钟前馈） ─────────────────────────────

    external fun deCreate(): Long

    external fun deDestroy(h: Long)

    external fun deReset(h: Long)

    external fun deObserve(h: Long, deviceFrames: Long, playedNanos: Long)

    /** 无估计时返回 NaN */
    external fun deFeedforward(h: Long): Double

    external fun deSigmaPpm(h: Long): Double

    external fun deBuckets(h: Long): Int

    // ── DriftController ──────────────────────────────────────────────────

    external fun dcCreate(deviceRate: Int, targetMs: Int): Long

    external fun dcDestroy(h: Long)

    external fun dcReset(h: Long)

    external fun dcUpdate(h: Long, waterMs: Int, deviceFrames: Long): Double

    external fun dcAdjust(h: Long): Double

    external fun dcIntegral(h: Long): Double

    external fun dcTargetMs(h: Long): Int

    external fun dcSetTargetMs(h: Long, targetMs: Int)

    external fun dcRatioUpdates(h: Long): Long

    // ── 重采样器（protocol/resampler.rs：三端唯一实现） ──────────────────

    /** `channels` 必须在 1..=32；失败返回 0 */
    external fun rsCreate(channels: Int): Long

    external fun rsDestroy(h: Long)

    external fun rsReset(h: Long)

    external fun rsSetSourceRate(h: Long, sourceRate: Int, deviceRate: Int)

    external fun rsSetAdjust(h: Long, adjust: Double)

    external fun rsRatio(h: Long): Double

    /** 单次 `rsProcess` 允许的最大输入帧数 */
    external fun rsMaxInputFrames(): Int

    /** `process` 的输出数组一次必须能装下的 short 数 */
    external fun rsMaxOutputShorts(h: Long): Int

    /** 返回写入 `out` 的 short 数；参数越界/`out` 不够大返回 -1（状态不变） */
    external fun rsProcess(
        h: Long,
        src: ShortArray,
        offset: Int,
        frames: Int,
        out: ShortArray,
    ): Int
}
