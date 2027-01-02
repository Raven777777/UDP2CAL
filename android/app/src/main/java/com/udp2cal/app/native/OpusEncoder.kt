package com.udp2cal.app.native

import android.util.Log
import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Udp2CalProtocol

/**
 * Opus 编码器（v3：固定 48 kHz / 10 ms / 单声道）
 *
 * 与 v2 的差别：**不再写任何私有包头**。`encodeTo` 只把 Opus 负载写进
 * `dest[payloadOffset...]`，RTP 头由调用方（ForwardLink）用
 * [Udp2CalProtocol.writeRtpHeader] 写在偏移 0..11。
 *
 * 负载上限 1275 字节（[Udp2CalProtocol.OPUS_MAX_PAYLOAD]）：
 * 超限的一帧由 JNI 直接丢弃，绝不截断。
 */
class OpusEncoder internal constructor(
    val sampleRateHz: Int = Udp2CalProtocol.OPUS_SAMPLE_RATE,
    cfg: EncoderCfg,
) {
    /**
     * 参数快照：DTX 强制 VBR、VBR 关闭则约束清零等推导由
     * [EncoderCfg.fromPrefs] 统一完成，这里只消费结果。
     */
    private val cfg: EncoderCfg = cfg

    companion object {
        private const val TAG = "OpusEncoder"
    }

    @Volatile private var handle: Long = 0

    /** 最近一次被 native 拒绝的 update 参数（仅用于避免重复日志） */
    private var lastRejectedUpdate: String? = null

    // 与 start/encodeTo/update/stop 共用同一把实例锁：避免读 handle 后
    // 与 stop() 释放 native 状态竞争（use-after-free）。
    val frameSize: Int
        @Synchronized get() = if (handle != 0L) OpusNative.encoderGetFrameSize(handle) else 0

    @Synchronized
    fun start(): Boolean {
        if (handle != 0L) return true
        return try {
            handle = OpusNative.encoderCreate(
                sampleRateHz,
                Udp2CalProtocol.clampBitrateKbps(cfg.bitrateKbps),
                cfg.complexity, cfg.signal, cfg.bandwidth,
                cfg.dtx, cfg.vbr, cfg.fec, cfg.packetLoss, cfg.vbrConstraint
            )
            if (handle != 0L) {
                try {
                    Log.i(TAG, "Encoder: sr=$sampleRateHz br=${Udp2CalProtocol.clampBitrateKbps(cfg.bitrateKbps)}k cplx=${cfg.complexity} sig=${cfg.signal} bw=${cfg.bandwidth} dtx=${cfg.dtx} vbr=${cfg.vbr} fec=${cfg.fec} pl=${cfg.packetLoss} vbrc=${cfg.vbrConstraint}")
                } catch (_: Throwable) {
                }
                true
            } else {
                try {
                    Log.e(TAG, "Encoder create returned 0")
                } catch (_: Throwable) {
                }
                false
            }
        } catch (e: LinkageError) {
            // native 库加载失败（UnsatisfiedLinkError / ExceptionInInitializerError）
            // 属于 Error 而非 Exception，不单独捕获会直接穿透并崩进程；
            // Log 也兜住：JVM 单测中 android.util.Log 是未实现桩，日志不能再次抛出
            try {
                Log.e(TAG, "Encoder native library load failed", e)
            } catch (_: Throwable) {
            }
            handle = 0
            false
        } catch (e: Exception) {
            try {
                Log.e(TAG, "Encoder create failed", e)
            } catch (_: Throwable) {
            }
            handle = 0
            false
        }
    }

    /**
     * 编码一帧到 `dest[payloadOffset .. payloadOffset+n]`（零分配）。
     *
     * 协议允许 1–2 字节的 DTX 静音包（§4.2/§4.4）：libopus DTX 静音时返回
     * 1 字节 TOC 等短负载，调用方按 `n > 0` 照常发包并占号；只有确实返回 0
     * 才不发包。
     *
     * @return 写入的负载字节数（> 0）；0 表示未产出负载；-1 表示失败
     */
    @Synchronized
    fun encodeTo(pcm: ShortArray, dest: ByteArray, payloadOffset: Int): Int {
        val h = handle
        if (h == 0L) return -1
        return try {
            OpusNative.encoderEncodeTo(h, pcm, dest, payloadOffset)
        } catch (e: Exception) {
            Log.e(TAG, "EncodeTo failed", e)
            -1
        }
    }

    @Synchronized
    fun update(
        complexity: Int, signalType: Int, bandwidth: Int, dtx: Int, vbr: Int,
        bitrateKbps: Int, fec: Int, packetLoss: Int, vbrConstraint: Int
    ): Boolean {
        val h = handle
        if (h == 0L) return false
        val bitrate = Udp2CalProtocol.clampBitrateKbps(bitrateKbps)
        return try {
            val ok = OpusNative.encoderUpdate(
                h, complexity, signalType, bandwidth, dtx, vbr,
                bitrate, fec, packetLoss, vbrConstraint
            )
            if (ok) {
                lastRejectedUpdate = null
            } else {
                val key = "$complexity|$signalType|$bandwidth|$dtx|$vbr|$bitrate|" +
                    "$fec|$packetLoss|$vbrConstraint"
                if (key != lastRejectedUpdate) {
                    lastRejectedUpdate = key
                    Log.w(TAG, "Encoder update rejected by native: $key")
                }
            }
            ok
        } catch (e: Exception) {
            Log.e(TAG, "Encoder update failed", e)
            false
        }
    }

    @Synchronized
    fun stop() {
        val h = handle
        if (h != 0L) {
            try { OpusNative.encoderDestroy(h) } catch (_: Exception) {}
            handle = 0
        }
        lastRejectedUpdate = null
    }

    /** native 句柄是裸指针：调用方遗漏 [stop] 时兜底释放（stop 幂等且加锁）。 */
    @Suppress("deprecation")
    protected fun finalize() {
        stop()
    }
}
