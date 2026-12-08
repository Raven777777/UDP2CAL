package com.udp2cal.app.usb

import android.content.Context
import android.util.Log
import com.udp2cal.app.Prefs

/**
 * 第 3 步的连通性探针：把 AoaLink 收到的帧原样回显，并每秒打印统计。
 *
 * 存在的意义只有一个——在接业务（RTP/Opus）之前，先用 Windows 端的
 * `aoa_selftest --framed-echo` 验证链路。第 4 步接好 RTP 后本文件即删除。
 */
object AoaEchoProbe {
    private const val TAG = "UDP2CAL/AoaEcho"

    @Volatile private var link: AoaLink? = null
    private var statsThread: Thread? = null

    /** 幂等：已启动直接返回。仅在 Prefs.usbLink 打开时才工作。 */
    @Synchronized
    fun ensureStarted(ctx: Context) {
        if (!Prefs.usbLink) {
            Log.i(TAG, "USB 链路未启用（设置里打开后再插线）")
            return
        }
        if (link != null) return

        lateinit var created: AoaLink
        created = AoaLink(
            ctx.applicationContext,
            object : AoaLink.Listener {
                override fun onState(state: AoaLink.State) {
                    Log.i(TAG, "link state=$state")
                }

                override fun onFrame(payload: ByteArray) {
                    // 回显：原样丢回去，主机侧逐帧校验内容与顺序
                    created.send(payload)
                }
            }
        )
        link = created
        created.start()
        statsThread = Thread({
            var lastRx = 0L
            var lastTx = 0L
            while (link === created) {
                try {
                    Thread.sleep(1000)
                } catch (_: InterruptedException) {
                    break
                }
                val rx = created.rxBytes.get()
                val tx = created.txBytes.get()
                if (rx != lastRx || tx != lastTx) {
                    Log.i(
                        TAG,
                        "回显 rx=${rx}B(${created.rxFrames.get()} 帧) tx=${tx}B " +
                            "收=${rx - lastRx}B/s 发=${tx - lastTx}B/s"
                    )
                    lastRx = rx
                    lastTx = tx
                }
            }
        }, "aoa-echo-stats").apply { isDaemon = true; start() }
    }

    @Synchronized
    fun stop() {
        link?.stop()
        link = null
        statsThread?.interrupt()
        statsThread = null
    }
}
