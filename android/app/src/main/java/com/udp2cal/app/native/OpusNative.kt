package com.udp2cal.app.native

object OpusNative {
    /** native 库加载失败原因；`null` 表示加载成功。失败后调用 native 方法仍会抛 LinkageError。 */
    @Volatile internal var loadError: LinkageError? = null
        private set

    init {
        try {
            System.loadLibrary("opus_jni")
        } catch (e: LinkageError) {
            loadError = e
            try {
                android.util.Log.e("OpusNative", "加载 libopus_jni 失败", e)
            } catch (_: Throwable) {
                // JVM 单测里 android.util.Log 是未实现桩：忽略日志调用本身，不影响失败状态
            }
        }
    }

    /** fec 非 0 即开（UI 哨兵 2 由 JNI 归一化为 Opus 的 1，与 Windows 侧一致） */
    external fun encoderCreate(
        sampleRate: Int, bitrate: Int,
        complexity: Int, signalType: Int, bandwidth: Int,
        dtx: Int, vbr: Int, fec: Int, packetLoss: Int, vbrConstraint: Int
    ): Long
    /** 编码到预分配缓冲区 dest[offset..offset+n]，返回写入字节数，零分配 */
    external fun encoderEncodeTo(handle: Long, pcmData: ShortArray, dest: ByteArray, offset: Int): Int
    external fun encoderGetFrameSize(handle: Long): Int
    external fun encoderDestroy(handle: Long)
    /**
     * 热更新编码参数；任一 OPUS_SET_* 失败返回 false，调用方不得标记为已生效。
     * fec 非 0 由 JNI 归一化为 1。
     */
    external fun encoderUpdate(handle: Long, complexity: Int, signalType: Int, bandwidth: Int, dtx: Int, vbr: Int, bitrate: Int, fec: Int, packetLoss: Int, vbrConstraint: Int): Boolean
}
