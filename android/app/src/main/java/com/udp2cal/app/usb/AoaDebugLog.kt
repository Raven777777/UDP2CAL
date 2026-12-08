package com.udp2cal.app.usb

import android.content.Context
import android.util.Log
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * USB 链路的落盘日志。
 *
 * 为什么需要：AOA 配件模式下 USB 调试必须关闭，`adb logcat` 拿不到现场；
 * 而反向串流等问题只在"配件模式 + 真实数据"下才复现。这里把少量关键事件
 * （状态迁移、读写异常、投递失败）落到应用私有目录，复现后拔线开 adb 取回：
 *
 * ```
 * adb shell run-as com.udp2cal.app cat files/aoa_debug.log
 * ```
 *
 * 只在 USB 链路上写，量级是"每次状态变化一行"，不影响音频线程。
 */
object AoaDebugLog {
    private const val TAG = "UDP2CAL/AoaDbg"
    private const val FILE = "aoa_debug.log"
    private const val MAX_BYTES = 256 * 1024

    private val fmt = SimpleDateFormat("HH:mm:ss.SSS", Locale.US)
    private val lock = Any()

    @Volatile private var file: File? = null

    fun init(ctx: Context) {
        if (file == null) file = File(ctx.applicationContext.filesDir, FILE)
    }

    fun log(msg: String) {
        Log.i(TAG, msg)
        val f = file ?: return
        synchronized(lock) {
            try {
                if (f.length() > MAX_BYTES) {
                    // 简单截断：保留后半段
                    val text = f.readText()
                    f.writeText(text.takeLast(MAX_BYTES / 2))
                }
                f.appendText("${fmt.format(Date())} $msg\n")
            } catch (e: Exception) {
                Log.w(TAG, "写日志失败: $e")
            }
        }
    }
}
