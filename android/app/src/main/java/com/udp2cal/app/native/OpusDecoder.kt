package com.udp2cal.app.native

import android.util.Log
import com.udp2cal.app.Udp2CalProtocol

/**
 * Opus 解码器（v3：48 kHz / 固定 10 ms / 声道数由方向决定）
 *
 * 反向流是立体声，因此 `channels = 2`；声道数**不得**从 RTP 头推断。
 * PLC 每次只请求 480 采样（10 ms）。
 *
 * 线程约束：`start`/`decode`/`plc`/`stop`/`reset` 全部加锁。
 * `stop()` 会释放 native handle，若此时解码线程仍在 `decode` 内，
 * 将出现 native 释放后使用（概率性 SIGSEGV）。
 */
class OpusDecoder(val sampleRateHz: Int = Udp2CalProtocol.OPUS_SAMPLE_RATE, val channels: Int = 2) {
    companion object {
        private const val TAG = "OpusDecoder"
    }

    @Volatile private var handle: Long = 0

    /** stop() 之后置位：会话已收尾，reset() 不得再创建新句柄（否则无人 destroy）。 */
    @Volatile private var stopped: Boolean = false

    @Synchronized
    fun start(): Boolean {
        if (handle != 0L) return true
        stopped = false
        handle = try {
            OpusDecodeNative.decoderCreate(sampleRateHz, channels)
        } catch (e: LinkageError) {
            // native 库加载失败属于 LinkageError，不捕获会穿透受控失败路径；
            // Log 也兜住：JVM 单测中 android.util.Log 是未实现桩，日志不能再次抛出
            try {
                Log.e(TAG, "解码器 native 库加载失败", e)
            } catch (_: Throwable) {
            }
            0L
        }
        if (handle == 0L) {
            try {
                Log.e(TAG, "解码器创建失败")
            } catch (_: Throwable) {
            }
            return false
        }
        try {
            Log.i(TAG, "解码器已创建: sr=$sampleRateHz ch=$channels frame=${Udp2CalProtocol.OPUS_FRAME_SAMPLES}")
        } catch (_: Throwable) {
        }
        return true
    }

    /**
     * 解码一个 10 ms Opus 包。
     * @return 解码出的交错采样数，或 -1（失败/帧长不匹配按丢包处理；
     *         帧长不匹配时解码器状态可能已推进，调用方随后用 PLC 补齐时间线）
     */
    @Synchronized
    fun decode(data: ByteArray, offset: Int, length: Int, pcmOut: ShortArray): Int {
        val h = handle
        if (h == 0L) return -1
        if (offset < 0 || length <= 0 || offset + length > data.size) return -1
        return OpusDecodeNative.decoderDecode(h, data, offset, length, pcmOut, 0)
    }

    /**
     * 丢包隐藏：请求**一帧 10 ms**。Deep PLC 需库以 OPUS_DEEP_PLC 构建且复杂度 ≥5。
     * @return 补偿出的交错采样数，或 -1
     */
    @Synchronized
    fun plc(pcmOut: ShortArray): Int {
        val h = handle
        if (h == 0L) return -1
        return OpusDecodeNative.decoderPlc(h, pcmOut, 0)
    }

    /**
     * 用**下一个包**的 LBRR 冗余重建刚刚丢失的那一帧（Opus 带内 FEC）。
     *
     * libopus 语义：`opus_decode(..., fec = 1)` 不解析 `data` 自己的音频，而是用
     * 它携带的冗余还原**上一帧**。所以之后必须再用 [decode] 正常解一次同一个包，
     * 解码器状态才与发送端连续。包里没有 LBRR（对端没开带内 FEC）时自动退化
     * 成 PLC，不会比 [plc] 更差。
     *
     * @return 重建出的交错采样数，或 -1（调用方退回 [plc]）
     */
    @Synchronized
    fun decodeFec(data: ByteArray, offset: Int, length: Int, pcmOut: ShortArray): Int {
        val h = handle
        if (h == 0L) return -1
        if (offset < 0 || length <= 0 || offset + length > data.size) return -1
        return OpusDecodeNative.decoderDecodeFec(h, data, offset, length, pcmOut, 0)
    }

    /**
     * 重建解码器状态（重同步 / 新会话）。
     *
     * 未启动（含 stop() 之后、或 start() 失败）直接返回 true，不凭空创建句柄。
     * destroy+create 在同一把锁内完成（方法本身 @Synchronized），不会被
     * stop() 插在中间。已启动时重建失败返回 false：记录日志、handle 保持 0，
     * 调用方后续 decode/plc 会失败并走既有解码器失败/重建路径。
     */
    @Synchronized
    fun reset(): Boolean {
        if (stopped) return true
        val h = handle
        if (h == 0L) return true
        OpusDecodeNative.decoderDestroy(h)
        handle = 0
        handle = try {
            OpusDecodeNative.decoderCreate(sampleRateHz, channels)
        } catch (e: LinkageError) {
            try {
                Log.e(TAG, "重建解码器时 native 库加载失败", e)
            } catch (_: Throwable) {
            }
            0L
        }
        if (handle == 0L) {
            try {
                Log.e(TAG, "解码器重建失败")
            } catch (_: Throwable) {
            }
            return false
        }
        return true
    }

    @Synchronized
    fun stop() {
        stopped = true
        val h = handle
        if (h != 0L) {
            OpusDecodeNative.decoderDestroy(h)
            handle = 0
        }
    }

    /** native 句柄是裸指针：调用方遗漏 [stop] 时兜底释放（stop 幂等且加锁）。 */
    @Suppress("deprecation")
    protected fun finalize() {
        stop()
    }
}
