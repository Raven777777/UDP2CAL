package com.udp2cal.app

import com.udp2cal.app.native.ProtocolNative
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicLong

/**
 * UDP2CAL 协议 v3 的 Kotlin 门面。
 *
 * **行为全部在 Rust 里**（`protocol/protocol.rs` + `protocol/rtp.rs`，经由
 * [ProtocolNative] 的 JNI 绑定）。本文件只剩三类东西：
 *
 * 1. 常量（`const val`：编译期需要，且被 Kotlin 代码直接引用）；
 * 2. DTO 数据类（`ControlHeader` / `ConnectPayload` / …）与原生 `LongArray`/
 *    `IntArray` 的互转；
 * 3. 纯 Kotlin 的小工具（`generateDeviceId` 用 `SecureRandom`、`deviceIdToString`
 *    做十六进制格式化）。
 *
 * 判断"这段逻辑该不该放 Kotlin"的唯一标准：**改了它会不会让 Windows 端行为不一致？**
 * 会 → 放 Rust。不会（格式化、随机数、UI 方便用的 DTO）→ 留这里。
 *
 * 常量与 Rust 的一致性由 `Udp2CalProtocolTest.nativeConstantsMatchKotlinConstants` /
 * `nativeRealConstantsMatchKotlinConstants` 逐项守住，单边改动会立刻失败。
 */
object Udp2CalProtocol {

    // ═══════════════════════ 控制面常量 ═══════════════════════

    const val CONTROL_VERSION: Byte = 3
    const val CONTROL_HEADER_SIZE = 15
    const val CONTROL_MAX_PAYLOAD = 512
    const val DEVICE_ID_SIZE = 8
    const val DISCOVER_PORT = 44043
    const val DEFAULT_LISTEN_PORT = 44044

    const val TYPE_DATA: Byte = 0
    const val TYPE_CONNECT: Byte = 1
    const val TYPE_DISCOVER_REQ: Byte = 2
    const val TYPE_DISCOVER_REPLY: Byte = 3
    const val TYPE_CONNECT_ACK: Byte = 4
    const val TYPE_MAX_KNOWN: Byte = 4

    const val CONNECT_PAYLOAD_SIZE = 15
    const val CONNECT_ACK_PAYLOAD_SIZE = 10
    const val DEVICE_NAME_MAX = 254

    const val OPUS_FLAG_VBR = 0x01
    const val OPUS_FLAG_DTX = 0x02
    const val OPUS_FLAG_VBR_CONSTRAINT = 0x04
    const val OPUS_FLAG_FEC = 0x08
    const val OPUS_FLAGS_RESERVED_MASK = 0xF0
    const val OPUS_COMPLEXITY_MAX = 10

    // ═══════════════════════ 码率 ═══════════════════════

    const val BITRATE_AUTO_KBPS = 512
    const val BITRATE_MAX_KBPS = 512
    val BITRATE_STEPS_KBPS = intArrayOf(64, 128, 256, 384, 512)

    // ═══════════════════════ RTP / 抖动缓冲常量 ═══════════════════════
    //
    // 全部与 `protocol/rtp.rs` 同值；改动必须两边同步（测试会守住）。

    const val RTP_HEADER_SIZE = 12
    const val OPUS_PAYLOAD_TYPE = 111
    const val OPUS_SAMPLE_RATE = 48000
    const val OPUS_FRAME_MS = 10
    const val OPUS_FRAME_SAMPLES = 480
    const val OPUS_MAX_PAYLOAD = 1275
    const val RTP_MAX_PACKET = RTP_HEADER_SIZE + OPUS_MAX_PAYLOAD
    const val UDP_IP_MAX_PACKET = RTP_MAX_PACKET + 8 + 20

    const val MAX_REORDER_PACKETS = 64
    const val ARRIVAL_TRACE = 128

    const val JITTER_START_MS = 30

    /**
     * 总延迟目标（毫秒）。组成：PCM 环 ~44 + 声卡 ~10 + 抖动缓冲余量。
     *
     * 这个值**由网络环境决定**，不是固定值：v1.3.0 用 260 ms 是因为手机全频段
     * 扫描（每次 1.85 s 静默）会让链路停摆 600–1100 ms；关掉扫描后 150 ms 就够。
     * v1.5.1 曾把 PC 正向降到 80；2026-11-13 pktmon 复测发现 Wi-Fi/AP 会按
     * ~100 ms 把 10 个 10 ms 包攒批交付，80 下必然 7–9 帧 PLC，故两端统一回到
     * 200 ms；2026-12-08 2.4 GHz 实测后改为 120 ms（见 docs/LATENCY_CALIBRATION.md §5.3）。桌面端可用
     * `UDP2CAL_WATER_TARGET_MS` 环境变量覆盖；
     * Android 没有环境变量，
     * 但 [DriftController] 保留了可注入的 `targetMs` 通道。
     */
    const val WATER_TARGET_MS = 120
    const val WATER_TARGET_MIN_MS = 80
    const val WATER_TARGET_MAX_MS = 600

    /**
     * 可选水位档位（ms）。与 Rust `protocol/rtp/drift.rs` 的同名常量
     * `WATER_TARGET_STEPS_MS` 逐项对应，由
     * `Udp2CalProtocolTest.nativeConstantsMatchKotlinConstants` 守住；
     * 数组不能用 `const`，故为 `val`。
     */
    val WATER_TARGET_STEPS_MS: IntArray = intArrayOf(80, 120, 160, 200, 300)

    const val DECODE_LIMIT_MS = 40
    const val PLC_LEAD_MS = 20
    const val PLC_MAX_MS = 120
    /** 中段洞（缺帧后已有真包，终点已知）的 PLC 上限：30 帧。 */
    const val PLC_HOLE_MAX_MS = 300
    /**
     * 尾部洞（终点未知）hold 上限：默认 12 帧。
     *
     * Android 进程没有环境变量，实际生效值就是此默认值；桌面端可用
     * `UDP2CAL_PLC_HOLD_MS` 覆盖（钳到 10–600 ms）。
     */
    const val PLC_HOLD_MS = 120
    const val RESYNC_GAP_MS = 200

    /** 仅用于诊断：单 tick 涨幅不再直接触发裁剪。 */
    const val STEP_TRIM_GROWTH_MS = 80
    const val STEP_TRIM_EXCESS_MS = 100
    /** 总水位必须**持续**超限这么久，才证明是真实积压而非一次网络补齐。 */
    const val STEP_TRIM_HOLD_MS = 1500
    const val STEP_TRIM_MAX_PER_MIN = 3

    const val RESAMPLE_MAX_ADJUST = 0.005
    const val RATIO_SLEW_STEP = 0.0001
    const val PI_KP_PER_MS = 0.00002
    const val PI_TI_S = 180.0
    const val PI_INTEGRAL_MAX = 0.001
    const val PI_MIN_UPDATE_MS = 5.0
    /** 水位低通时间常数：只让“长期残余”进入反馈，不追每次网络突发。 */
    const val WATER_SMOOTH_TAU_MS = 4000.0

    // ═══════════════════════ 控制包头 ═══════════════════════

    class ControlHeader(val msgType: Int, val payloadLen: Int, val deviceId: ByteArray) {
        val isKnownType: Boolean get() = msgType in TYPE_CONNECT.toInt()..TYPE_MAX_KNOWN.toInt()
    }

    private fun headerFrom(arr: LongArray): ControlHeader {
        val id = ByteArray(DEVICE_ID_SIZE) { arr[2 + it].toByte() }
        return ControlHeader(arr[0].toInt(), arr[1].toInt(), id)
    }

    fun parseControl(buf: ByteArray, len: Int): ControlHeader? =
        ProtocolNative.parseControl(buf, len)?.let { headerFrom(it) }

    /**
     * 构造控制数据报；`msgType` 越界、`deviceId` 非 8 字节或 `payload` 超过
     * [CONTROL_MAX_PAYLOAD] 时返回 `null`，调用方必须跳过发送，不得把空数组当数据报发出。
     */
    fun buildControl(msgType: Byte, deviceId: ByteArray, payload: ByteArray): ByteArray? =
        ProtocolNative.buildControl(msgType.toInt(), deviceId, payload)

    // ═══════════════════════ CONNECT（类型 1） ═══════════════════════

    class ConnectPayload(
        val reversePort: Int,
        val forwardSsrc: Int,
        val payloadType: Int = OPUS_PAYLOAD_TYPE,
        val frameMs: Int = OPUS_FRAME_MS,
        val complexity: Int = 0,
        val signal: Int = 0,
        val bandwidth: Int = 4,
        val opusFlags: Int = OPUS_FLAG_VBR,
        val bitrateKbps: Int = 0,
        val packetLoss: Int = 0,
    ) {
        /**
         * 编码为 15 字节 CONNECT 负载；参数非法（`!isValid()`）或 native 拒绝时
         * 返回 `null`（不再伪造全零数组——那会被对端按非法参数丢弃）。
         */
        fun encode(): ByteArray? {
            if (!isValid()) return null
            return ProtocolNative.connectEncode(
                reversePort,
                forwardSsrc,
                payloadType,
                frameMs,
                complexity,
                signal,
                bandwidth,
                opusFlags,
                bitrateKbps,
                packetLoss,
            )
        }

        fun isValid(): Boolean =
            payloadType == OPUS_PAYLOAD_TYPE &&
                frameMs == OPUS_FRAME_MS &&
                forwardSsrc != 0 &&
                // JNI `u16_arg` 只接受 0..=65535；不在此拦下会出现 isValid()==true 但 encode() 为 null
                reversePort in 0..0xFFFF &&
                bitrateKbps in 0..0xFFFF &&
                complexity in 0..OPUS_COMPLEXITY_MAX &&
                signal in 0..2 &&
                bandwidth in 0..4 &&
                // JNI `u8_arg` 只接受 0..=255；高位保留位必须为 0（仅低 4 位是已知标志）
                opusFlags in 0..0xFF &&
                opusFlags and OPUS_FLAGS_RESERVED_MASK == 0 &&
                packetLoss in 0..100

        companion object {
            fun decode(buf: ByteArray, offset: Int, len: Int): ConnectPayload? {
                val a = ProtocolNative.connectDecode(buf, offset, len) ?: return null
                if (a.size != 10) return null
                return ConnectPayload(
                    reversePort = a[0],
                    forwardSsrc = a[1],
                    payloadType = a[2],
                    frameMs = a[3],
                    complexity = a[4],
                    signal = a[5],
                    bandwidth = a[6],
                    opusFlags = a[7],
                    bitrateKbps = a[8],
                    packetLoss = a[9],
                )
            }
        }
    }

    // ═══════════════════════ CONNECT_ACK（类型 4） ═══════════════════════

    class ConnectAckPayload(
        val reverseSsrc: Int,
        val payloadType: Int,
        val frameMs: Int,
        val forwardSsrc: Int,
    ) {
        fun isValid(): Boolean = payloadType == OPUS_PAYLOAD_TYPE && frameMs == OPUS_FRAME_MS

        /** 编码为 10 字节 ACK 负载；参数非法（`!isValid()`）或 native 拒绝时返回 `null`。 */
        fun encode(): ByteArray? {
            if (!isValid()) return null
            return ProtocolNative.ackEncode(reverseSsrc, payloadType, frameMs, forwardSsrc)
        }

        companion object {
            fun decode(buf: ByteArray, offset: Int, len: Int): ConnectAckPayload? {
                val a = ProtocolNative.ackDecode(buf, offset, len) ?: return null
                if (a.size != 4) return null
                return ConnectAckPayload(a[0], a[1], a[2], a[3])
            }
        }
    }

    // ═══════════════════════ 码率归一 ═══════════════════════

    /** `<=0` → 自动（上限），`>512` → 上限。 */
    fun clampBitrateKbps(kbps: Int): Int = ProtocolNative.clampBitrate(kbps)

    /** 吸附到最近的手动档位；`0`（自动）原样返回，等距时取较小档。 */
    fun snapBitrateKbps(kbps: Int): Int = ProtocolNative.snapBitrate(kbps)

    // ═══════════════════════ DISCOVER（类型 2/3） ═══════════════════════

    class DiscoverReply(val listenPort: Int, val deviceName: String) {
        companion object {
            fun decode(buf: ByteArray, offset: Int, len: Int): DiscoverReply? {
                val port = ProtocolNative.discoverPort(buf, offset, len)
                if (port <= 0) return null
                val name = ProtocolNative.discoverName(buf, offset, len) ?: return null
                return DiscoverReply(port, name)
            }
        }
    }

    // ═══════════════════════ RTP ═══════════════════════

    class RtpPacket(
        val marker: Boolean,
        val seq: Int,
        val timestamp: Long,
        val ssrc: Int,
        val payloadOffset: Int,
        val payloadLength: Int,
    )

    /**
     * 写 12 字节 RTP 头到 `dest[offset .. offset+11]`。
     *
     * @return false 表示 `dest` 容量不足或 `offset` 非法（native 未写入任何字节）；
     *         调用方必须跳过本次发送，不得把旧头/半成品当有效包发出。
     */
    fun writeRtpHeader(
        dest: ByteArray,
        offset: Int,
        marker: Boolean,
        seq: Int,
        timestamp: Int,
        ssrc: Int,
    ): Boolean =
        ProtocolNative.writeRtpHeader(dest, offset, marker, seq, timestamp, ssrc)

    fun parseRtp(buf: ByteArray, len: Int): RtpPacket? {
        val a = ProtocolNative.parseRtp(buf, len) ?: return null
        return RtpPacket(
            marker = a[0] != 0L,
            seq = a[1].toInt(),
            timestamp = a[2],
            ssrc = a[3].toInt(),
            payloadOffset = a[4].toInt(),
            payloadLength = a[5].toInt(),
        )
    }

    /**
     * [parseRtp] 的**无分配**版本：字段按
     * `[marker, seq, timestamp, ssrc, payloadOffset, payloadLength]`
     * 写入调用方数组（长度 ≥6）。反向接收热路径每 10 ms 调一次，
     * 用它复用数组可省掉每包的 `LongArray` + `RtpPacket` 分配。
     *
     * 返回 false 时 `out` 内容未定义，调用方不得读取。
     */
    fun parseRtpInto(buf: ByteArray, len: Int, out: LongArray): Boolean {
        require(out.size >= 6) { "out 至少需要 6 个槽位" }
        return ProtocolNative.parseRtpInto(buf, len, out)
    }

    fun extendSeq(highest: Long, seq: Int): Long = ProtocolNative.extendSeq(highest, seq)

    fun extendTs(highest: Long, ts: Long): Long = ProtocolNative.extendTs(highest, ts)

    // ═══════════════════════ 设备 ID（纯 Kotlin） ═══════════════════════

    fun generateDeviceId(): ByteArray {
        val id = ByteArray(DEVICE_ID_SIZE)
        SecureRandom().nextBytes(id)
        if (id.all { it == 0.toByte() }) id[0] = 1
        return id
    }

    fun deviceIdToString(id: ByteArray): String {
        if (id.size < DEVICE_ID_SIZE) return "invalid"
        val sb = StringBuilder(DEVICE_ID_SIZE * 2)
        for (i in 0 until DEVICE_ID_SIZE) sb.append(String.format("%02x", id[i]))
        return sb.toString()
    }

    // ═══════════════════════ 抖动缓冲（Rust 实现） ═══════════════════════

    /** [JitterBuffer.pull] 的返回值。 */
    object Pull {
        const val WAIT = 0
        const val PACKET = 1
        const val PLC = 2
        const val SILENCE = 3
    }

    /**
     * 重排序 / 去抖缓冲。
     *
     * 状态机、水位计算、PLC 与重同步逻辑全在 `protocol/rtp.rs`；这里只是
     * 句柄 + 属性读取。`insert` 在接收线程、`pull` 在播放线程，Rust 侧用互斥锁
     * 串行化（纯 Kotlin 版本是数据竞争，锁上之后语义更严格）。
     */
    class JitterBuffer : AutoCloseable {
        private val handle = AtomicLong(ProtocolNative.jbCreate())
        private val h: Long get() = handle.get()

        val nextSeq: Long get() = ProtocolNative.jbNextSeq(h)
        val nextTs: Long get() = ProtocolNative.jbNextTs(h)
        fun highestTsValue(): Long = ProtocolNative.jbHighestTs(h)
        val playing: Boolean get() = ProtocolNative.jbPlaying(h)
        val epoch: Long get() = ProtocolNative.jbEpoch(h)
        val lastRebaseReason: String get() = ProtocolNative.jbLastRebaseReason(h) ?: ""
        val pulledLength: Int get() = ProtocolNative.jbPulledLength(h)
        val late: Long get() = ProtocolNative.jbLate(h)
        val resyncs: Long get() = ProtocolNative.jbResyncs(h)
        val seqRealign: Long get() = ProtocolNative.jbSeqRealign(h)
        val overflow: Long get() = ProtocolNative.jbOverflow(h)
        val plcFrames: Long get() = ProtocolNative.jbPlcFrames(h)
        /** 中段洞连续 PLC 帧数（尾部洞 hold 不计入）。 */
        val plcRun: Int get() = ProtocolNative.jbPlcRun(h)
        val maxPlcRun: Int get() = ProtocolNative.jbMaxPlcRun(h)
        /** PLC 总数中尾部洞 hold 的部分（不推进播放头）。 */
        val holdFrames: Long get() = ProtocolNative.jbHoldFrames(h)
        val stepTrims: Long get() = ProtocolNative.jbStepTrims(h)

        fun reset() {
            ProtocolNative.jbReset(h)
        }

        /** 空闲恢复：仅当该时间戳落后于播放头时重置，避免 DTX 恢复误清时间线。 */
        fun resetIfBehind(ts: Long): Boolean = ProtocolNative.jbResetIfBehind(h, ts)

        /** 起播所需的连续媒体水位；默认 30 ms，可提到目标水位避免起播后追。 */
        fun setStartPrebufferMs(ms: Int) {
            ProtocolNative.jbSetStartPrebufferMs(h, ms)
        }

        /** 该时间戳样本的到达时刻（`System.nanoTime()` 口径）；查不到返回 -1。 */
        fun arrivalNanosAt(ts: Long): Long = ProtocolNative.jbArrivalNanosAt(h, ts)

        /** 抖动缓冲里还有多少毫秒可播。 */
        fun waterMs(): Int = ProtocolNative.jbWaterMs(h)

        /** 实际占用的毫秒数（不含空洞）——比 waterMs 更接近“能播多久”。 */
        fun occupancyMs(): Int = ProtocolNative.jbOccupancyMs(h)

        /** 插入一包（负载长度须在 1..=OPUS_MAX_PAYLOAD）。 */
        fun insert(seq: Int, ts: Long, marker: Boolean, buf: ByteArray, offset: Int, length: Int): Boolean =
            ProtocolNative.jbInsert(h, seq, ts, marker, buf, offset, length)

        /**
         * 取一帧到 [out]（返回 [Pull.PACKET] 时有效），或给出 PLC/静音/等待。
         * [ringMs] 是 PCM 环占用、[pipeMs] 是"环 + 声卡"的播放管线延迟；Android 没有
         * 独立 PCM 环，调用方把 AudioTrack 未播帧量同时作为 ring 与 pipe 语义传入
         * （AudioTrack 阻塞写决定了真正的节流）。
         *
         * [out] 必须至少 [OPUS_MAX_PAYLOAD] 字节；容量不足时返回 [Pull.WAIT]
         * 且**不消费任何帧**（播放头、`pulledLength` 都不变，换足够大的缓冲后
         * 仍能取到同一帧）。[out] 为 null 同样按容量不足处理。
         */
        fun pull(ringMs: Int, pipeMs: Int, out: ByteArray): Int =
            ProtocolNative.jbPull(h, ringMs, pipeMs, out)

        /**
         * 阶跃裁剪：按播放顺序取一帧。调用方必须把它交给解码器并丢弃 PCM，
         * 以保持有状态 Opus 解码器与发送端同步（不能只推进缓冲游标）。
         *
         * [out] 至少 [OPUS_MAX_PAYLOAD] 字节；容量不足返回 [Pull.WAIT] 且不消费。
         */
        fun pullTrim(out: ByteArray): Int = ProtocolNative.jbPullTrim(h, out)

        /**
         * 前瞻播放位上的包而**不消费**它：Opus 的带内 FEC（LBRR）把丢帧的冗余
         * 放在下一个包里，所以补洞前必须先看到下一个包。返回负载长度，
         * 0 表示播放位的包还没到。之后 [pull] 仍会正常取出同一个包。
         *
         * [out] 至少 [OPUS_MAX_PAYLOAD] 字节；容量不足返回 0（不消费）。
         */
        fun peek(out: ByteArray): Int = ProtocolNative.jbPeek(h, out)

        override fun close() {
            val old = handle.getAndSet(0L)
            if (old != 0L) ProtocolNative.jbDestroy(old)
        }

        @Suppress("deprecation")
        protected fun finalize() {
            close()
        }
    }

    // ═══════════════════════ 阶跃吸收（方案 C，Rust 实现） ═══════════════════════

    class StepDecision(val frames: Int, val limited: Boolean) {
        companion object {
            val NONE = StepDecision(0, false)
        }
    }

    /**
     * 一次性积压（Wi-Fi 重传、调度抖动）的整帧吸收器。
     *
     * 判据：总水位超过目标 + [STEP_TRIM_EXCESS_MS] 且**持续** [STEP_TRIM_HOLD_MS]，
     * 单次涨幅 [STEP_TRIM_GROWTH_MS] 只做诊断；每分钟最多 [STEP_TRIM_MAX_PER_MIN] 次。
     */
    class StepAbsorber : AutoCloseable {
        private val handle = AtomicLong(ProtocolNative.saCreate())
        private val h: Long get() = handle.get()

        val hits: Long get() = ProtocolNative.saHits(h)

        fun reset() {
            ProtocolNative.saReset(h)
        }

        /** 当前 60 s 窗口内已执行的裁剪次数。 */
        fun trimsInWindow(): Int = ProtocolNative.saTrimsInWindow(h)

        /** 限额日志节流：每个 60 s 窗口只放行一次。 */
        fun takeLimitedLog(): Boolean = ProtocolNative.saTakeLimitedLog(h)

        fun decide(jbWaterMs: Int, pipeMs: Int, canTrim: Boolean, targetMs: Int): StepDecision {
            val packed = ProtocolNative.saDecide(h, jbWaterMs, pipeMs, canTrim, targetMs)
            val frames = (packed ushr 32).toInt()
            val limited = (packed and 1L) != 0L
            return if (frames == 0 && !limited) StepDecision.NONE else StepDecision(frames, limited)
        }

        /** 单测用：显式传入 `System.nanoTime()` 时刻。 */
        internal fun decideAt(
            jbWaterMs: Int,
            pipeMs: Int,
            canTrim: Boolean,
            targetMs: Int,
            nowNanos: Long,
        ): StepDecision {
            val packed = ProtocolNative.saDecideAt(
                h, jbWaterMs, pipeMs, canTrim, targetMs, nowNanos
            )
            val frames = (packed ushr 32).toInt()
            val limited = (packed and 1L) != 0L
            return if (frames == 0 && !limited) StepDecision.NONE else StepDecision(frames, limited)
        }

        override fun close() {
            val old = handle.getAndSet(0L)
            if (old != 0L) ProtocolNative.saDestroy(old)
        }

        @Suppress("deprecation")
        protected fun finalize() {
            close()
        }
    }

    // ═══════════════════════ 设备时钟前馈（Rust 实现） ═══════════════════════

    /**
     * 用（声卡播放帧数, `System.nanoTime()`）估计设备时钟相对单调时钟的速率。
     * 这是唯一允许进入重采样比率的前馈：网络到达抖动不参与。
     */
    class DeviceRateEstimator : AutoCloseable {
        private val handle = AtomicLong(ProtocolNative.deCreate())
        private val h: Long get() = handle.get()

        fun reset() {
            ProtocolNative.deReset(h)
        }

        fun observe(deviceFrames: Long, playedNanos: Long) {
            ProtocolNative.deObserve(h, deviceFrames, playedNanos)
        }

        fun feedforward(): Double? =
            ProtocolNative.deFeedforward(h).let { if (it.isNaN()) null else it }

        fun sigmaPpm(): Double = ProtocolNative.deSigmaPpm(h)

        fun buckets(): Int = ProtocolNative.deBuckets(h)

        override fun close() {
            val old = handle.getAndSet(0L)
            if (old != 0L) ProtocolNative.deDestroy(old)
        }

        @Suppress("deprecation")
        protected fun finalize() {
            close()
        }
    }

    // ═══════════════════════ 漂移控制（Rust 实现） ═══════════════════════

    /**
     * 抗饱和 PI：把总水位钉在 [targetMs] 上，输出重采样比率修正。
     *
     * 只处理长期残余（4 s 低通），不再追每次网络突发；`adjust` 直接喂给
     * [StreamResampler]，`±RESAMPLE_MAX_ADJUST` 是硬上限。
     */
    class DriftController(
        private val deviceRate: Int = OPUS_SAMPLE_RATE,
        targetMs: Int = WATER_TARGET_MS,
    ) : AutoCloseable {
        private val handle = AtomicLong(ProtocolNative.dcCreate(deviceRate, targetMs))
        private val h: Long get() = handle.get()

        val ratioUpdates: Long get() = ProtocolNative.dcRatioUpdates(h)

        fun reset() {
            ProtocolNative.dcReset(h)
        }

        fun adjust(): Double = ProtocolNative.dcAdjust(h)

        fun targetMs(): Int = ProtocolNative.dcTargetMs(h)

        /** 运行时重定目标（高级设置 → 采集设置滑块），不影响已积累的积分/水位。 */
        fun setTargetMs(ms: Int) {
            ProtocolNative.dcSetTargetMs(h, ms)
        }

        fun integral(): Double = ProtocolNative.dcIntegral(h)

        fun update(waterMs: Int, deviceFrames: Long): Double =
            ProtocolNative.dcUpdate(h, waterMs, deviceFrames)

        override fun close() {
            val old = handle.getAndSet(0L)
            if (old != 0L) ProtocolNative.dcDestroy(old)
        }

        @Suppress("deprecation")
        protected fun finalize() {
            close()
        }
    }
}
