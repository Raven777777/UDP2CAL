package com.udp2cal.app

import com.udp2cal.app.native.OpusDecoder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * OpusDecoder 生命周期中不依赖 `libopus_jni` 的可测路径（JVM 单测不加载 native 库）。
 *
 * 重点守住：未启动时 `reset()` 不得凭空创建 native 解码器，且必须返回成功；
 * 以及 `stop()` 后重复 `reset()`/`stop()` 保持幂等（验证 stop 幂等）。
 */
class OpusDecoderLifecycleTest {

    @Test
    fun resetBeforeStart_succeedsWithoutCreatingHandle() {
        val dec = OpusDecoder()
        // 未 start()：handle 为 0，reset() 直接返回 true 且不触碰 native
        assertTrue(dec.reset())
        assertTrue(dec.reset())
        // handle 仍为 0：decode/plc 走快速失败路径，不触发 native 加载
        assertEquals(-1, dec.decode(ByteArray(1), 0, 1, ShortArray(2)))
        assertEquals(-1, dec.plc(ShortArray(2)))
    }

    @Test
    fun resetAfterStop_succeedsAndDoesNotRecreateHandle() {
        val dec = OpusDecoder()
        dec.stop()
        assertTrue(dec.reset())
        assertEquals(-1, dec.decode(ByteArray(1), 0, 1, ShortArray(2)))
        // finalize 会再次调用 stop()：幂等且不抛异常
        dec.stop()
    }
}
