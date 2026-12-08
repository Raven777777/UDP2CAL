package com.udp2cal.app.usb

import android.content.Context
import android.util.Log
import com.udp2cal.app.Prefs
import com.udp2cal.app.service.CaptureService
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketAddress

/**
 * 虚拟 UDP 隧道（安卓侧）：把「本地 UDP 数据报 ↔ AOA 帧」互转。
 *
 * 为什么用隧道：`ForwardLink`/`ReverseLink`/`ControlLoop` 的配对、ACK、SSRC、
 * 反向端口协商全部建立在 UDP 之上。把 USB 伪装成一条 loopback UDP 链路，
 * 音频与协议代码一行都不用改。
 *
 * 端口约定（与 Windows `windows/src/usb/tunnel.rs` 必须一致）：
 * - [PORT_APP]：本隧道监听口，`UdpSender` 的正向目标指向 `127.0.0.1:PORT_APP`
 * - [PORT_REV]：`UdpSender` 反向套接字固定监听此端口；Windows 侧把反向 RTP
 *   发到 `127.0.0.1:PORT_REV`（它用的是协商出来的 reverse_port）
 *
 * 帧格式：`[1 字节 selector][原始 UDP 数据报]`
 * - selector 0 → 投递给 App 的**正向发送套接字**（源地址由本类记住）
 * - selector 1 → 投递给 App 的**反向套接字**（PORT_REV）
 */
object AoaTunnel {
    /** 手机侧隧道监听端口（App 正向目标） */
    const val PORT_APP = 47555

    /** App 反向套接字端口（Windows 反向 RTP 的落点） */
    const val PORT_REV = 47556

    private const val TAG = "UDP2CAL/AoaTunnel"
    private const val SELECT_FORWARD = 0
    private const val SELECT_REVERSE = 1
    /** 控制帧（不转给 UDP）：负载 = [selector, cmd]，cmd 1=开始采集、0=停止采集 */
    private const val SELECT_CONTROL = 2

    @Volatile private var link: AoaLink? = null
    /** 控制帧要拉起前台服务，需要 application context */
    @Volatile private var appContext: Context? = null
    @Volatile private var udp: DatagramSocket? = null

    /** App 正向套接字的源地址：ACK/控制回包必须回到这里（否则 ACK 收不到） */
    @Volatile private var lastAppAddr: SocketAddress? = null

    /** 反向投递的固定目标：不要在每包路径上重建 InetAddress/SocketAddress */
    private val reverseAddr = InetSocketAddress(InetAddress.getLoopbackAddress(), PORT_REV)

    private var upThread: Thread? = null
    /** 投递失败计数（落盘日志限流用） */
    @Volatile private var deliverFailures = 0L
    @Volatile private var upPackets = 0L
    @Volatile private var downPackets = 0L
    private var statsThread: Thread? = null

    @Synchronized
    fun ensureStarted(ctx: Context) {
        if (!Prefs.usbLink) {
            Log.i(TAG, "USB 链路未启用")
            return
        }
        if (link != null) return

        val socket = try {
            DatagramSocket(null).apply {
                reuseAddress = true
                bind(InetSocketAddress(InetAddress.getLoopbackAddress(), PORT_APP))
            }
        } catch (e: Exception) {
            Log.e(TAG, "绑定 127.0.0.1:$PORT_APP 失败: $e")
            return
        }
        udp = socket
        appContext = ctx.applicationContext
        AoaDebugLog.init(ctx)
        AoaDebugLog.log("tunnel bind 127.0.0.1:$PORT_APP ok, rev=$PORT_REV")

        lateinit var created: AoaLink
        created = AoaLink(
            ctx.applicationContext,
            object : AoaLink.Listener {
                override fun onState(state: AoaLink.State) {
                    Log.i(TAG, "link state=$state")
                }

                override fun onFrame(payload: ByteArray, offset: Int, length: Int) {
                    deliver(payload, offset, length)
                }
            }
        )
        link = created
        created.start()

        upThread = Thread({ udpToUsb(socket, created) }, "aoa-tun-up").apply {
            isDaemon = true
            start()
        }
        statsThread = Thread({
            var lastUp = 0L
            var lastDown = 0L
            var tick = 0
            while (link === created) {
                try {
                    Thread.sleep(1000)
                    tick++
                    // 每 5 秒无条件写一行：区分"链路关了/队列满/App 停发"
                    if (tick % 5 == 0) {
                        AoaDebugLog.log(
                            "hb open=${created.isOpen()} upPackets=$upPackets downPackets=$downPackets " +
                                "noLink=${created.droppedNoLink} txQ=${created.txBytes.get()}"
                        )
                    }
                } catch (_: InterruptedException) {
                    break
                }
                val up = created.txBytes.get()
                val down = created.rxBytes.get()
                if (up != lastUp || down != lastDown) {
                    Log.i(
                        TAG,
                        "隧道 up=${up - lastUp}B/s down=${down - lastDown}B/s " +
                            "(累计 up=${up}B down=${down}B)"
                    )
                    AoaDebugLog.log(
                        "tunnel up=${up - lastUp}B/s down=${down - lastDown}B/s " +
                            "pkts(up=$upPackets down=$downPackets) failures=$deliverFailures"
                    )
                    lastUp = up
                    lastDown = down
                }
            }
        }, "aoa-tun-stats").apply { isDaemon = true; start() }
        Log.i(TAG, "隧道已启动: 127.0.0.1:$PORT_APP ↔ USB，反向口 $PORT_REV")
    }

    @Synchronized
    fun stop() {
        val l = link
        link = null
        l?.stop()
        try {
            udp?.close()
        } catch (_: Exception) {
        }
        udp = null
        lastAppAddr = null
        upThread?.interrupt()
        statsThread?.interrupt()
        upThread = null
        statsThread = null
    }

    /** UDP → USB：App 发出的每个数据报前面加 selector 后成帧发送 */
    private fun udpToUsb(socket: DatagramSocket, link: AoaLink) {
        val buf = ByteArray(2048)
        val pkt = DatagramPacket(buf, buf.size)
        while (link === this.link) {
            pkt.length = buf.size
            try {
                socket.receive(pkt)
            } catch (e: Exception) {
                if (socket.isClosed) break
                continue
            }
            lastAppAddr = pkt.socketAddress
            upPackets++
            val payload = ByteArray(pkt.length + 1)
            payload[0] = SELECT_FORWARD.toByte()
            System.arraycopy(buf, 0, payload, 1, pkt.length)
            link.send(payload)
        }
    }

    /**
     * USB → UDP：按 selector 投递给正向套接字或反向套接字。
     *
     * `frame/offset/length` 是 AoaLink 读取线程的借用窗口，本函数同步消费完
     * （`DatagramSocket.send` 返回即已交给内核），不再复制整个数据报。
     */
    private fun deliver(frame: ByteArray, offset: Int, length: Int) {
        if (length < 2) return
        downPackets++
        val selector = frame[offset].toInt() and 0xFF
        if (selector == SELECT_CONTROL) {
            // Windows 端在「启动」时下发，让手机端直接进入采集态
            val cmd = frame[offset + 1].toInt() and 0xFF
            AoaDebugLog.log("control cmd=$cmd")
            val ctx = appContext ?: return
            when (cmd) {
                1 -> CaptureService.autoStart(ctx)
                0 -> CaptureService.autoStop(ctx)
                else -> Log.w(TAG, "未知控制指令 $cmd")
            }
            return
        }
        val dataOffset = offset + 1
        val dataLength = length - 1
        val target: SocketAddress = if (selector == SELECT_REVERSE) {
            reverseAddr
        } else {
            lastAppAddr ?: run {
                Log.w(TAG, "尚未看到 App 的发送源地址，丢弃 ${dataLength}B")
                return
            }
        }
        try {
            // DatagramPacket(buf, offset, length, addr) 直接引用窗口，不复制
            udp?.send(DatagramPacket(frame, dataOffset, dataLength, target))
        } catch (e: Exception) {
            Log.w(TAG, "投递到 $target 失败: $e")
            if (deliverFailures++ % 50L == 0L) {
                AoaDebugLog.log("deliver failed ($deliverFailures): ${e.javaClass.simpleName}: ${e.message}")
            }
        }
    }
}
