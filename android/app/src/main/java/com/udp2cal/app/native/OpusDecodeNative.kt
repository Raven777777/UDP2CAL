package com.udp2cal.app.native

object OpusDecodeNative {
    /** native 库加载失败原因；`null` 表示加载成功。失败后调用 native 方法仍会抛 LinkageError。 */
    @Volatile internal var loadError: LinkageError? = null
        private set

    init {
        try {
            System.loadLibrary("opus_jni")
        } catch (e: LinkageError) {
            loadError = e
            try {
                android.util.Log.e("OpusDecodeNative", "加载 libopus_jni 失败", e)
            } catch (_: Throwable) {
                // JVM 单测里 android.util.Log 是未实现桩：忽略日志调用本身，不影响失败状态
            }
        }
    }

    /** 创建 Opus 解码器，返回 handle */
    external fun decoderCreate(sampleRate: Int, channels: Int): Long

    /**
     * 解码 Opus 包为 PCM
     * @return 解码出的交错采样数，或 -1 失败（含帧长不是恰好一帧 10 ms；
     *         帧长不匹配时 libopus 解码器状态可能已推进，调用方按丢包处理退回 PLC）
     */
    external fun decoderDecode(
        handle: Long, opusData: ByteArray, offset: Int, length: Int,
        pcmOut: ShortArray, pcmOffset: Int
    ): Int

    /**
     * 丢包隐藏（PLC）：请求一帧补偿。
     * 库以 OPUS_DEEP_PLC 构建且解码复杂度 >=5 时为神经网络补偿，否则经典 PLC。
     * @return 补偿出的采样数，或 -1 失败
     */
    external fun decoderPlc(handle: Long, pcmOut: ShortArray, pcmOffset: Int): Int

    /**
     * 用**下一个包**里的 LBRR 冗余重建刚刚丢失的那一帧（Opus 带内 FEC）。
     * 包里没有 LBRR 时 libopus 自动退化成 PLC，因此不会比 [decoderPlc] 更差。
     * 调用方必须保证同一个包随后还会用 [decoderDecode] 正常解码一次。
     * @return 重建出的采样数（交错），或 -1 失败
     */
    external fun decoderDecodeFec(
        handle: Long, opusData: ByteArray, offset: Int, length: Int,
        pcmOut: ShortArray, pcmOffset: Int
    ): Int

    /** 销毁解码器 */
    external fun decoderDestroy(handle: Long)
}
