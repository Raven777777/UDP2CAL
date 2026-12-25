package com.udp2cal.app.native

object OpusNative {
    init {
        System.loadLibrary("opus_jni")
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
