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
 * 生命周期与坑（都是实测踩出来的，改动前请先读）：
 * - 配件事件时间点不可靠：attach 意图可能先于设备可用，因此**轮询** getAccessoryList。
 * - 没有 App 打开配件 FD 时，部分 ROM（vivo）几秒内把设备踢回 MTP：必须常驻。
 * - 断开（read 抛 ENODEV）后必须把 pfd 置空并回到轮询，否则重连逻辑一直以为还连着。
 * - **每个会话必须能识别"这个 pfd 是不是我的"**：`ParcelFileDescriptor` 关闭后
 *   fd 号会被系统立即回收复用；上一轮的读/写线程若在超时后仍然活着，它退出时
 *   关闭字段里"当前那个" pfd，就会把**新会话**掐死，表现为
 *   `OPEN → write failed: EBADF → 释放 → 再 OPEN` 每 1 秒一轮的死循环。
 *   因此：① 打开新会话前必须确认旧线程已退出；② 线程只能释放自己持有的那个 pfd。
 */
class AoaLink(
    context: Context,
    private val listener: Listener,
) {
    interface Listener {
        fun onState(state: State)

        /**
         * 收到一帧（已去掉长度前缀）。
         *
         * 回调在读取线程上，禁止阻塞；`payload` 是读取线程的复用缓冲，**只在
         * 回调期间有效**，禁止保存引用或扔给其他线程。消费方需要跨线程数据时
         * 自行复制。
         */
        fun onFrame(payload: ByteArray, offset: Int, length: Int)
    }

    enum class State { IDLE, WAITING_ACCESSORY, NEED_PERMISSION, OPEN, CLOSED, ERROR }

    companion object {
        private const val TAG = "UDP2CAL/Aoa"
        private const val ACTION_PERMISSION = "com.udp2cal.app.USB_ACCESSORY_PERMISSION"
        private const val POLL_MS = 400L
        /** 等待读/写线程退出的上限 */
        private const val JOIN_TIMEOUT_MS = 600L
        /** 与主机侧 windows/src/usb/frame.rs 的 MAX_FRAME 一致 */
        const val MAX_FRAME = 8192
    }

    private val usbManager =
        context.applicationContext.getSystemService(Context.USB_SERVICE) as UsbManager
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

    /** 链路未打开时的丢帧数（诊断"App 在发但链路关了"） */
    @Volatile var droppedNoLink = 0L
        private set
    @Volatile private var queueFull = 0L

    private val permissionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != ACTION_PERMISSION) return
            val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
            Log.i(TAG, if (granted) "配件权限已授予" else "配件权限被拒绝")
            AoaDebugLog.log("permission ${if (granted) "granted" else "denied"}")
            permissionAsked = granted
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
        pollThread = Thread({ pollLoop() }, "aoa-poll").apply {
            isDaemon = true
            start()
        }
        setState(State.WAITING_ACCESSORY)
    }

    fun stop() {
        running = false
        closeAccessory("stop()")
        joinLoops(JOIN_TIMEOUT_MS)
        try {
            appContext.unregisterReceiver(permissionReceiver)
        } catch (_: Exception) {
        }
        pollThread?.interrupt()
        pollThread = null
        setState(State.CLOSED)
    }

    /** 入队发送（异步）。队列满返回 false —— 上层应当丢帧而不是阻塞音频线程。 */
    fun send(payload: ByteArray): Boolean {
        if (payload.isEmpty() || payload.size > MAX_FRAME) return false
        if (pfd == null) {
            if (droppedNoLink++ % 50L == 0L) {
                AoaDebugLog.log("send dropped: link closed (total=$droppedNoLink)")
            }
            return false
        }
        val ok = outQueue.offer(payload)
        if (!ok && queueFull++ % 50L == 0L) {
            AoaDebugLog.log("send dropped: queue full (total=$queueFull)")
        }
        return ok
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
                AoaDebugLog.log("poll exception: ${e.javaClass.simpleName}: ${e.message}")
            }
            try {
                Thread.sleep(POLL_MS)
            } catch (_: InterruptedException) {
                break
            }
        }
    }

    /**
     * 打开配件。
     *
     * 顺序不可省：先拆旧会话 → **确认旧线程已退出** → 才 openAccessory。
     * 只要旧线程还活着，它退出时可能关掉新会话的 fd（fd 号会复用），
     * 于是新链路立刻 EBADF，形成每秒一轮的死循环。旧线程没退出就放弃本轮，
     * 下一轮轮询再试，绝不带病打开。
     */
    private fun open(acc: UsbAccessory) {
        closeAccessory("reopen")
        if (!joinLoops(JOIN_TIMEOUT_MS)) {
            Log.w(TAG, "上一轮读/写线程仍未退出，本轮跳过打开")
            AoaDebugLog.log("defer open: previous loops still alive")
            return
        }
        val p = usbManager.openAccessory(acc) ?: run {
            setState(State.ERROR)
            Log.w(TAG, "openAccessory() 返回 null")
            AoaDebugLog.log("openAccessory returned null")
            return
        }
        pfd = p
        permissionAsked = false
        Log.i(TAG, "配件已打开 fd=${p.fd} (${acc.manufacturer}/${acc.model})")
        AoaDebugLog.log("accessory opened fd=${p.fd}")
        setState(State.OPEN)
        readThread = Thread({ readLoop(p) }, "aoa-read").apply {
            isDaemon = true
            start()
        }
        writeThread = Thread({ writeLoop(p) }, "aoa-write").apply {
            isDaemon = true
            start()
        }
    }

    /** 等读/写线程真正退出。返回是否全部已退出（有上限，绝不无限等待）。 */
    private fun joinLoops(timeoutMs: Long): Boolean {
        val self = Thread.currentThread()
        var allDead = true
        for (t in listOfNotNull(readThread, writeThread)) {
            if (t === self) continue
            if (!t.isAlive) continue
            try {
                t.join(timeoutMs)
            } catch (_: InterruptedException) {
            }
            if (t.isAlive) allDead = false
        }
        if (allDead) {
            readThread = null
            writeThread = null
        }
        return allDead
    }

    private fun readLoop(mine: ParcelFileDescriptor) {
        val buf = ByteArray(65536)
        // 环形累积 + 游标：避免每帧 toByteArray() 的 O(n²) 拷贝
        var pending = ByteArray(65536)
        var pendingLen = 0
        try {
            FileInputStream(mine.fileDescriptor).use { ins ->
                while (running && pfd === mine) {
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
                        val frameOffset = offset + 2
                        offset += 2 + len
                        rxFrames.incrementAndGet()
                        // 零拷贝：直接借出 pending 的窗口，不再每帧 copyOfRange
                        listener.onFrame(pending, frameOffset, len)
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
            releaseSession(mine, "read loop exit")
        }
    }

    private fun writeLoop(mine: ParcelFileDescriptor) {
        // 一次 Bulk 写尽量合并队列里已就绪的帧：反向串流/突发时把 N 次
        // write+flush 摊成 1 次，稳态仍是一条即写（不额外等待）。
        // 旧实现每帧一次 ByteArrayOutputStream.reset + toByteArray，等于
        // 每帧 2 次拷贝 + 2 次分配；现在复用 batch，只有 1 次拷贝、0 分配。
        val batch = ByteArray(64 * 1024 + 2)
        try {
            FileOutputStream(mine.fileDescriptor).use { outs ->
                while (running && pfd === mine) {
                    val first = outQueue.poll(200, TimeUnit.MILLISECONDS) ?: continue
                    var n = appendFrame(batch, 0, first)
                    while (n < batch.size) {
                        val next = outQueue.peek() ?: break
                        if (n + next.size + 2 > batch.size) break
                        outQueue.poll()
                        n = appendFrame(batch, n, next)
                    }
                    outs.write(batch, 0, n)
                    outs.flush()
                    txBytes.addAndGet(n.toLong())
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
            releaseSession(mine, "write loop exit")
        }
    }

    /** 把 `u16 LE 长度 + payload` 追加进 batch，返回新的写入位置。 */
    private fun appendFrame(dst: ByteArray, off: Int, payload: ByteArray): Int {
        val n = payload.size
        dst[off] = (n and 0xFF).toByte()
        dst[off + 1] = ((n ushr 8) and 0xFF).toByte()
        System.arraycopy(payload, 0, dst, off + 2, n)
        return off + 2 + n
    }

    /**
     * 只释放**自己那一轮**的会话。
     *
     * `pfd !== mine` 说明已经被更新的会话接管：此时绝不能动全局状态，
     * 更不能 close（那会关掉新会话用的 fd 号，导致新链路立即 EBADF）。
     */
    @Synchronized
    private fun releaseSession(mine: ParcelFileDescriptor, reason: String) {
        if (pfd !== mine) {
            AoaDebugLog.log("stale session cleanup ignored: $reason")
            return
        }
        pfd = null
        outQueue.clear()
        try {
            mine.close()
        } catch (_: Exception) {
        }
        Log.i(TAG, "配件已释放（$reason）")
        AoaDebugLog.log("accessory released: $reason")
        if (running) setState(State.WAITING_ACCESSORY)
    }

    /** 主动关闭当前会话（stop / 打开新会话前），语义是"关闭当下这一个"。 */
    @Synchronized
    private fun closeAccessory(reason: String) {
        val old = pfd ?: return
        pfd = null
        outQueue.clear()
        try {
            old.close()
        } catch (_: Exception) {
        }
        Log.i(TAG, "配件已释放（$reason）")
        AoaDebugLog.log("accessory released: $reason")
        if (running) setState(State.WAITING_ACCESSORY)
    }
}
