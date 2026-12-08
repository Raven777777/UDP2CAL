package com.udp2cal.app.usb

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.ParcelFileDescriptor
import android.util.Log
import androidx.core.content.ContextCompat
import java.io.FileInputStream
import java.io.FileOutputStream
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * AOA（Android Open Accessory）配件端：把 Bulk 字节流包装成「带长度前缀的帧通道」。
 *
 * 主机侧（Windows）与这里必须使用同一套分帧：`u16 LE 长度 + 负载`，
 * 因为 Bulk 是字节流、RTP 头不带长度、Opus 负载长度可变。
 *
 * 生命周期与坑（都是实测踩出来的）：
 * - 配件事件的时间点不可靠：attach 意图可能先于设备可用，所以这里**轮询**
 *   `getAccessoryList()`，不依赖一次性回调。
 * - 没有 App 打开配件 FD 时，部分 ROM（vivo）几秒内就把设备踢回 MTP：
 *   所以必须常驻（前台服务持有）而不是"用完就关"。
 * - 断开（read 抛 ENODEV）后必须把 ParcelFileDescriptor 置空并重新进入轮询，
 *   否则重连逻辑会一直以为还连着。
 */
class AoaLink(
    context: Context,
    private val listener: Listener,
) {
    interface Listener {
        fun onState(state: State)
        /** 收到一帧（已去掉长度前缀）。回调在读取线程上，禁止阻塞。 */
        fun onFrame(payload: ByteArray)
    }

    enum class State { IDLE, WAITING_ACCESSORY, NEED_PERMISSION, OPEN, CLOSED, ERROR }

    companion object {
        private const val TAG = "UDP2CAL/Aoa"
        private const val ACTION_PERMISSION = "com.udp2cal.app.USB_ACCESSORY_PERMISSION"
        private const val POLL_MS = 400L
        /** 等待读/写线程退出的上限；超过就放弃等待（宁可偶发一次 EBADF 也不能卡住） */
        private const val JOIN_TIMEOUT_MS = 600L
        /** 与主机侧 windows/src/usb/frame.rs 的 MAX_FRAME 一致 */
        const val MAX_FRAME = 8192
    }

    private val usbManager = context.applicationContext.getSystemService(Context.USB_SERVICE) as UsbManager
    private val appContext = context.applicationContext

    @Volatile private var pfd: ParcelFileDescriptor? = null
    @Volatile private var running = false
    @Volatile private var permissionAsked = false
    @Volatile private var state = State.IDLE

    private val outQueue = LinkedBlockingQueue<ByteArray>(256)
    private var pollThread: Thread? = null
    private var readThread: Thread? = null
    private var writeThread: Thread? = null

    val rxBytes = AtomicLong()
    val txBytes = AtomicLong()
    val rxFrames = AtomicLong()

    private val permissionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != ACTION_PERMISSION) return
            val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
            Log.i(TAG, if (granted) "配件权限已授予" else "配件权限被拒绝")
            permissionAsked = !granted
            if (!granted) setState(State.NEED_PERMISSION)
        }
    }

    private fun setState(next: State) {
        if (state == next) return
        state = next
        Log.i(TAG, "状态 -> $next")
        AoaDebugLog.log("link state -> $next")
        listener.onState(next)
    }

    /** 幂等：重复调用不会起第二套线程。 */
    fun start() {
        if (running) return
        running = true
        try {
            // targetSdk 34+ 必须显式指定导出性；该广播由系统 UsbManager 发出
            ContextCompat.registerReceiver(
                appContext,
                permissionReceiver,
                IntentFilter(ACTION_PERMISSION),
                ContextCompat.RECEIVER_EXPORTED
            )
        } catch (e: Exception) {
            Log.w(TAG, "注册权限接收器失败: $e")
        }
        pollThread = Thread({ pollLoop() }, "aoa-poll").apply { isDaemon = true; start() }
        setState(State.WAITING_ACCESSORY)
    }

    fun stop() {
        running = false
        closeAccessory("stop()")
        try { appContext.unregisterReceiver(permissionReceiver) } catch (_: Exception) { }
        pollThread?.interrupt()
        readThread?.interrupt()
        writeThread?.interrupt()
        pollThread = null
        joinLoops(JOIN_TIMEOUT_MS)
        setState(State.CLOSED)
    }

    /** 入队发送（异步）。队列满返回 false —— 上层应当丢帧而不是阻塞音频线程。 */
    fun send(payload: ByteArray): Boolean {
        if (payload.isEmpty() || payload.size > MAX_FRAME) return false
        if (pfd == null) return false
        return outQueue.offer(payload)
    }

    fun isOpen(): Boolean = pfd != null

    private fun pollLoop() {
        while (running) {
            try {
                if (pfd == null) {
                    val list = usbManager.accessoryList
                    if (list.isNullOrEmpty()) {
                        setState(State.WAITING_ACCESSORY)
                    } else {
                        val acc = list[0]
                        if (!usbManager.hasPermission(acc)) {
                            if (!permissionAsked) {
                                permissionAsked = true
                                setState(State.NEED_PERMISSION)
                                Log.i(TAG, "请求配件权限: ${acc.manufacturer}/${acc.model}")
                                val pi = PendingIntent.getBroadcast(
                                    appContext, 0,
                                    Intent(ACTION_PERMISSION).setPackage(appContext.packageName),
                                    PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
                                )
                                usbManager.requestPermission(acc, pi)
                            }
                        } else {
                            open(acc)
                        }
                    }
                }
            } catch (e: Exception) {
                Log.w(TAG, "轮询异常: $e")
            }
            try { Thread.sleep(POLL_MS) } catch (_: InterruptedException) { break }
        }
    }

    /**
     * 打开配件。
     *
     * **必须先等上一轮的读/写线程退出再 open**：`ParcelFileDescriptor` 关闭后
     * fd 号会被系统立即回收复用；旧线程 `finally` 里关闭自己的流时会关掉
     * **新链路的 fd**，表现为新链路刚 OPEN 就 `write failed: EBADF`，
     * 然后无线循环（实测：每 ~1 秒 OPEN → EBADF → 释放 → 再 OPEN）。
     */
    private fun open(acc: UsbAccessory) {
        closeAccessory("reopen")
        joinLoops(JOIN_TIMEOUT_MS)
        val p = usbManager.openAccessory(acc) ?: run {
            setState(State.ERROR)
            Log.w(TAG, "openAccessory() 返回 null")
            return
        }
        pfd = p
        permissionAsked = false
        Log.i(TAG, "配件已打开 fd=${p.fd} (${acc.manufacturer}/${acc.model})")
        setState(State.OPEN)
        readThread = Thread({ readLoop() }, "aoa-read").apply { isDaemon = true; start() }
        writeThread = Thread({ writeLoop() }, "aoa-write").apply { isDaemon = true; start() }
    }

    /** 等读/写线程真正退出（有上限，绝不无限等待 UI/轮询线程）。 */
    private fun joinLoops(timeoutMs: Long) {
        val self = Thread.currentThread()
        for (t in listOfNotNull(readThread, writeThread)) {
            if (t === self || !t.isAlive) continue
            try {
                t.join(timeoutMs)
            } catch (_: InterruptedException) {
            }
        }
        readThread = null
        writeThread = null
    }

    private fun readLoop() {
        val buf = ByteArray(65536)
        // 环形累积 + 游标：避免每帧 toByteArray() 的 O(n²) 拷贝
        var pending = ByteArray(65536)
        var pendingLen = 0
        try {
            val input = pfd ?: return
            FileInputStream(input.fileDescriptor).use { ins ->
                while (running && pfd === input) {
                    val n = ins.read(buf)
                    if (n < 0) {
                        // EOF：端点已被主机/系统关闭。绝不能 continue —— 那会变成
                        // 100% CPU 的忙等自旋（反向串流时踩过：设备 1 秒后就被拖死）
                        AoaDebugLog.log("read EOF, closing accessory")
                        break
                    }
                    if (n == 0) {
                        Thread.sleep(1)
                        continue
                    }
                    rxBytes.addAndGet(n.toLong())
                    if (pendingLen + n > pending.size) {
                        pending = pending.copyOf(maxOf(pending.size * 2, pendingLen + n))
                    }
                    System.arraycopy(buf, 0, pending, pendingLen, n)
                    pendingLen += n
                    // 按 u16 LE 长度前缀切帧
                    var offset = 0
                    while (pendingLen - offset >= 2) {
                        val len = (pending[offset].toInt() and 0xFF) or
                            ((pending[offset + 1].toInt() and 0xFF) shl 8)
                        if (len <= 0 || len > MAX_FRAME) {
                            Log.e(TAG, "帧长度非法 $len，丢弃缓冲 $pendingLen B")
                            AoaDebugLog.log("bad frame len=$len, drop $pendingLen B")
                            offset = pendingLen
                            break
                        }
                        if (pendingLen - offset < 2 + len) break
                        val frame = pending.copyOfRange(offset + 2, offset + 2 + len)
                        offset += 2 + len
                        rxFrames.incrementAndGet()
                        listener.onFrame(frame)
                    }
                    if (offset > 0) {
                        System.arraycopy(pending, offset, pending, 0, pendingLen - offset)
                        pendingLen -= offset
                    }
                }
            }
        } catch (e: Exception) {
            if (running) {
                Log.w(TAG, "读取结束: $e")
                AoaDebugLog.log("read loop exit: ${e.javaClass.simpleName}: ${e.message}")
            }
        } finally {
            closeAccessory("read loop exit")
        }
    }

    private fun writeLoop() {
        val frame = java.io.ByteArrayOutputStream(16384)
        try {
            val pf = pfd ?: return
            FileOutputStream(pf.fileDescriptor).use { outs ->
                while (running) {
                    val payload = outQueue.poll(200, TimeUnit.MILLISECONDS) ?: continue
                    frame.reset()
                    frame.write(payload.size and 0xFF)
                    frame.write((payload.size shr 8) and 0xFF)
                    frame.write(payload)
                    outs.write(frame.toByteArray())
                    outs.flush()
                    txBytes.addAndGet((payload.size + 2).toLong())
                }
            }
        } catch (e: InterruptedException) {
            // 正常停止
        } catch (e: Exception) {
            if (running) {
                Log.w(TAG, "写入结束: $e")
                AoaDebugLog.log("write loop exit: ${e.javaClass.simpleName}: ${e.message}")
            }
        } finally {
            closeAccessory("write loop exit")
        }
    }

    /**
     * 关掉配件句柄并把状态归零，让轮询线程可以重新接管（拔插/ROM 踢回 MTP）。
     *
     * **必须 @Synchronized**：读、写两个线程都会调用它，且"读 pfd → 置 null"之间
     * 不是原子的。并发下会双关闭，另一个线程的流当场失效（反向串流时踩过）。
     */
    @Synchronized
    private fun closeAccessory(reason: String) {
        val old = pfd ?: return
        pfd = null
        outQueue.clear()
        try { old.close() } catch (_: Exception) { }
        Log.i(TAG, "配件已释放（$reason）")
        AoaDebugLog.log("accessory released: $reason")
        if (running) setState(State.WAITING_ACCESSORY)
    }
}
