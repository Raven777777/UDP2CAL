package com.udp2cal.app

import android.net.Network
import android.os.SystemClock
import android.util.Log
import com.udp2cal.app.usb.AoaDebugLog
import com.udp2cal.app.usb.AoaTunnel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.security.SecureRandom
import kotlin.coroutines.cancellation.CancellationException

/**
 * UDP 发送器（v3）
 *
 * 主 socket 同时承担两件事：
 *   * 发送 CONNECT 控制包与**正向 RTP**；
 *   * 接收 CONNECT_ACK（控制面）。
 *
 * 反向音频使用独立 socket，**只接收 RTP**，端口在 CONNECT 的 `reverse_port` 中通告。
 *
 * 设计要点：
 *   * 目标地址只解析一次，避免每帧 `InetAddress.getByName`；
 *   * ACK 由独立线程阻塞接收，音频线程只读 `lastAckTime`/`reverseSsrc`；
 *   * `send` 不做协程切换：UDP send 是微秒级系统调用，每帧额外调度只会引入抖动。
 */
internal fun isExpectedAckPeer(
    sourceIp: String?,
    sourcePort: Int,
    expectedIp: String?,
    expectedPort: Int,
    sourceDeviceId: ByteArray,
    expectedDeviceId: ByteArray?
): Boolean = sourceIp == expectedIp &&
    // 负值 = 端口通配。USB（AOA）是点对点链路，主机侧 ACK 由隧道转发，
    // 源端口是隧道的身份端口而不是配置的目标端口，强制比对会让 ACK 永远被丢弃。
    (expectedPort < 0 || sourcePort == expectedPort) &&
    (expectedDeviceId == null || sourceDeviceId.contentEquals(expectedDeviceId))

class UdpSender(
    private val host: String,
    private val port: Int
) {
    private companion object {
        const val TAG = "UdpSender"

        /** ACK 有效期：超过该窗口未收到新 ACK 即视为断连 */
        const val ACK_WINDOW_MS = 3000L

        /** DSCP EF（46）= IP TOS 字节 0xB8：音频流的最高转发优先级 */
        const val DSCP_EF_TOS = 0xB8

        /**
         * 套接字缓冲（借鉴 Sunshine 的 socket 调优）：把内核收发队列放大到 1 MiB。
         * Android 默认只有几十 KiB，Wi-Fi 一次漫游/重传退避就可能把突发直接丢掉；
         * 这里放大的是**内核队列**而不是应用层积压——每帧立即 send/recv，
         * 队列只用来吸收空口级突发，不引入延迟。
         */
        const val SOCKET_BUFFER_BYTES = 1 shl 20

        /**
         * ACK 线程连续出错时的退避。`receive` 抛异常但 socket 未关（瞬时错误）时
         * 若直接 `continue`，循环会变成忙等把 CPU 烧在死循环上；10 ms 与一个
         * RTP 帧同尺度，而 ACK 每秒才 1 个，不会错过。
         */
        const val ACK_ERROR_BACKOFF_MS = 10L
    }

    // 跨线程访问：connect()/close() 在 IO 线程，send() 在采集线程，
    // ACK 线程回调 lastAckTime。全部 @Volatile 保证可见性。
    @Volatile private var socket: DatagramSocket? = null
    @Volatile private var remoteAddr: InetSocketAddress? = null
    @Volatile private var remoteIp: String? = null
    @Volatile private var expectedRemoteDeviceId: ByteArray? = null
    /** 期望的 ACK 源端口；-1 = 通配（USB 隧道模式，主机侧端口不可预知） */
    @Volatile private var expectedAckPort: Int = port
    private var ackThread: Thread? = null

    @Volatile private var running = false
    @Volatile private var lastAckTime: Long = 0L

    /** 反向音频专用 socket（只收 RTP） */
    @Volatile var reverseSock: DatagramSocket? = null; private set
    @Volatile var reversePort: Int = 0; private set

    /**
     * 本次会话选定的 Wi-Fi 网络（即使绑定失败、回退默认路由也记录）；
     * null 表示连接时没有 Wi-Fi。服务层据此区分"我选的 Wi-Fi 断了"
     * 与无关网络的回调。
     */
    @Volatile var boundNetwork: Network? = null; private set

    /** 会话锁：保证 forward_ssrc 换代与 ACK 提交原子化 */
    private val sessionLock = Any()

    /** 本次会话的正向 SSRC：每次 connect 重新生成，重连必须换新值 */
    @Volatile var forwardSsrc: Int = 0; private set

    /** ACK 下发的反向 SSRC；0 表示反向未启用 */
    @Volatile var reverseSsrc: Int = 0; private set

    suspend fun connect(): Boolean = try {
        connectInner()
    } catch (e: CancellationException) {
        // connect 体本身没有挂起点：取消可能发生在两个 socket 建好、字段已赋值
        // 之后，由 withContext 退出时抛出。调用方拿不到 sender 引用，只能在这里
        // 回收两个套接字与 ACK 线程。
        close()
        throw e
    }

    private suspend fun connectInner(): Boolean = withContext(Dispatchers.IO) {
        var sockLocal: DatagramSocket? = null
        var revSockLocal: DatagramSocket? = null
        try {
            // USB（AOA）模式：目标改成隧道监听口，整套 UDP 协议原样跑在 loopback 上
            val usb = Prefs.usbLink
            val addr = if (usb) {
                InetSocketAddress(InetAddress.getLoopbackAddress(), AoaTunnel.PORT_APP)
            } else {
                // 只解析一次；之后每帧发送不再触碰 DNS / IP 解析
                InetSocketAddress(InetAddress.getByName(host), port)
            }

            // ── Wi-Fi 网络绑定（P1）──
            // 手机同时有蜂窝/VPN 时，未绑定的 socket 走默认路由：Wi-Fi 一断，
            // 发往局域网 IP 的包就会被交给外壳网络。优先把两个 socket 都钉在
            // Wi-Fi 上；连 Wi-Fi 都没有、默认路由还是蜂窝时直接拒绝连接，
            // 避免音频流悄悄跑在移动数据上。
            // loopback 不需要也不应该绑 Wi-Fi：USB 模式下直接跳过网络绑定与蜂窝拦截
            val wifi = if (usb) null else WifiNetworkBinder.currentNetwork()
            if (wifi == null && !usb) {
                if (WifiNetworkBinder.isCellularDefault()) {
                    Log.w(TAG, "当前无 Wi-Fi 且默认路由为蜂窝，拒绝建立未绑定的 UDP 会话")
                    return@withContext false
                }
                Log.w(TAG, "未找到 Wi-Fi 网络，使用系统默认路由")
            }
            var bound = false

            val sock = DatagramSocket()
            sockLocal = sock
            if (wifi != null) {
                bound = WifiNetworkBinder.bind(sock, wifi)
                if (!bound) {
                    if (WifiNetworkBinder.isCellularDefault()) {
                        // 有 Wi-Fi 却绑不上（受限网络/厂商策略）：继续用默认
                        // 路由就会把音频交给蜂窝，宁可失败也不偷偷耗流量。
                        Log.w(TAG, "Wi-Fi 绑定失败且默认路由为蜂窝，拒绝连接")
                        try { sock.close() } catch (_: Exception) {}
                        return@withContext false
                    }
                    Log.w(TAG, "正向套接字绑定 Wi-Fi 失败，回退默认路由")
                }
            }
            // ── DSCP EF（A2）：正向 RTP 流标记最高优先级 ──
            // 让接入点把音频排在其他流量前，抑制排队抖动。设置可能被系统
            // 拒绝（权限/厂商策略），失败不影响功能，仅记录。
            try {
                sock.trafficClass = DSCP_EF_TOS
            } catch (e: Exception) {
                Log.w(TAG, "正向套接字 DSCP 标记失败：${e.message}")
            }
            // 收发队列放大：失败（厂商限制/权限）只告警，继续用系统默认值。
            // 这个套接字也要收 CONNECT_ACK（每秒 1 个），接收队列同样别用默认值。
            try {
                sock.sendBufferSize = SOCKET_BUFFER_BYTES
            } catch (e: Exception) {
                Log.w(TAG, "正向发送缓冲设置失败：${e.message}")
            }
            try {
                sock.receiveBufferSize = SOCKET_BUFFER_BYTES
            } catch (e: Exception) {
                Log.w(TAG, "正向接收缓冲（ACK）设置失败：${e.message}")
            }
            // USB 模式下反向套接字必须固定在隧道反向口，Windows 侧才知道往哪发。
            // 重连时旧 socket 可能尚未释放（关闭是异步的），bind 会抛 EADDRINUSE；
            // 若直接向上抛，connect 失败会让 ControlLoop 立刻重连，形成"反复中断"死循环。
            // 因此这里重试，最后退化到临时端口：反向不可用，但正向音频不受影响。
            val revSock = if (usb) {
                var bound: DatagramSocket? = null
                for (attempt in 1..10) {
                    val candidate = DatagramSocket(null)
                    try {
                        candidate.reuseAddress = true
                        candidate.bind(
                            InetSocketAddress(InetAddress.getLoopbackAddress(), AoaTunnel.PORT_REV)
                        )
                        bound = candidate
                        break
                    } catch (e: Exception) {
                        try { candidate.close() } catch (_: Exception) {}
                        Log.w(TAG, "反向口 ${AoaTunnel.PORT_REV} 绑定失败(第 $attempt 次): ${e.message}")
                        AoaDebugLog.log("rev bind attempt $attempt failed: ${e.message}")
                        Thread.sleep(150)
                    }
                }
                if (bound == null) {
                    Log.e(TAG, "反向口 ${AoaTunnel.PORT_REV} 无法绑定，退化为临时端口（反向串流不可用）")
                    AoaDebugLog.log("rev port fallback to ephemeral")
                    DatagramSocket()
                } else {
                    bound
                }
            } else {
                DatagramSocket()
            }
            revSockLocal = revSock
            if (wifi != null && bound) {
                if (!WifiNetworkBinder.bind(revSock, wifi)) {
                    // 正向已绑定而反向失败：仍以 Wi-Fi 会话上报，断网时服务层
                    // 会一并关闭两个 socket，不会留下走默认路由的接收口。
                    Log.w(TAG, "反向套接字绑定 Wi-Fi 失败，回退默认路由")
                }
            }
            try {
                revSock.receiveBufferSize = SOCKET_BUFFER_BYTES
            } catch (e: Exception) {
                Log.w(TAG, "反向接收缓冲设置失败：${e.message}")
            }
            reverseSock = revSock
            reversePort = revSock.localPort
            synchronized(sessionLock) {
                forwardSsrc = newSsrc()
                lastAckTime = 0L
                reverseSsrc = 0
            }
            socket = sock
            remoteAddr = addr
            // 记录选定的 Wi-Fi 而不是"绑定成功"：绑定失败回退默认路由时，
            // 这张 Wi-Fi 断开仍必须触发会话重建（否则永远停在"等待重连"）。
            boundNetwork = wifi
            remoteIp = addr.address?.hostAddress
            // USB 隧道模式下主机 ACK 的源端口由隧道分配，无法预知 → 端口通配
            expectedAckPort = if (usb) -1 else port
            expectedRemoteDeviceId = DiscoveryManager.parseStoredDeviceId(Prefs.targetDeviceId)
            startAckLoop()
            Log.i(TAG, "已连接 $addr，正向 SSRC=${"%08x".format(forwardSsrc)}，反向端口=$reversePort")
            // 连接期间被 Stop/重启/Wi-Fi 切换取消：withContext 随后会抛
            // CancellationException，调用方拿不到 sender 引用，必须在此回收。
            if (!coroutineContext.isActive) {
                close()
                return@withContext false
            }
            true
        } catch (e: Exception) {
            // 失败路径必须回收已创建的 socket（第二个 DatagramSocket 抛错时第一个会泄漏）
            Log.e(TAG, "connect 失败", e)
            try { sockLocal?.close() } catch (_: Exception) {}
            try { revSockLocal?.close() } catch (_: Exception) {}
            socket = null
            reverseSock = null
            remoteAddr = null
            boundNetwork = null
            false
        }
    }

    /**
     * 发送任意数据报（控制包或 RTP 包）。音频线程直接调用，不切协程。
     *
     * 包对象由调用方持有并复用（目标地址每帧只写入两个字段），
     * 避免 100 包/秒的热路径上每帧分配 `DatagramPacket`。
     * 调用方不得在两次发送之间跨线程共享同一个包。
     */
    fun send(packet: DatagramPacket): Boolean {
        if (packet.length <= 0) return false
        return try {
            val sock = socket ?: return false
            val addr = remoteAddr ?: return false
            packet.socketAddress = addr
            sock.send(packet)
            true
        } catch (_: Exception) {
            false
        }
    }

    /**
     * ACK 是否"新鲜"。只表示"最近 3 秒内收到过 ACK"（Windows 侧绑定超时为
     * 4.5 秒，刻意比本窗口长，避免单次控制包丢失时先拆后知），
     * 不能退化成"历史上收到过 ACK"——否则超时判定会与它互相打脸。
     */
    fun isAckFresh(nowMs: Long = SystemClock.elapsedRealtime(), windowMs: Long = ACK_WINDOW_MS): Boolean {
        val t = lastAckTime
        return t > 0L && nowMs - t <= windowMs
    }

    /**
     * 目标 IP 的 [InetAddress] 对象。反向接收每包都要校验来源，
     * 用对象比较可避免每包一次 `hostAddress` 字符串分配。
     */
    fun getRemoteAddress(): InetAddress? = remoteAddr?.address

    /**
     * 断连后主动更换正向 SSRC：下一次 CONNECT 会让接收端把它识别为
     * "新会话"，清空旧抖动缓冲并重建反向音频链路。普通保活不会调用。
     */
    fun regenerateForwardSsrc(): Int = synchronized(sessionLock) {
        forwardSsrc = newSsrc()
        // 旧会话的 ACK 不再属于当前 forward_ssrc；同时立即失效，避免旧 ACK
        // 在下一轮控制 tick 之前把连接状态"救活"。
        lastAckTime = 0L
        reverseSsrc = 0
        forwardSsrc
    }

    private fun newSsrc(): Int {
        val rnd = SecureRandom()
        while (true) {
            val v = rnd.nextInt()
            if (v != 0) return v
        }
    }

    /**
     * ACK 接收线程：**阻塞** receive，socket 被 close 时抛异常退出，
     * 不需要靠超时轮询唤醒。
     */
    private fun startAckLoop() {
        if (ackThread != null) return
        running = true
        ackThread = Thread({
            // ACK 每秒才来一个，但阻塞 recv 一旦被后台任务挤出调度，读到的就是
            // 晚一拍的 ACK（`isAckFresh` 窗口 3 s，抖动直接表现为“已断开”）。
            // 用 AUDIO 而不是 URGENT_AUDIO：它是控制面，不该排在采集/播放线程之上。
            // 专用线程、随会话存活，不需要还原优先级。
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_AUDIO)
            val buf = ByteArray(2048)
            val pkt = DatagramPacket(buf, buf.size)
            while (running) {
                val sock = socket ?: break
                try {
                    pkt.length = buf.size
                    sock.receive(pkt)
                } catch (e: Exception) {
                    if (!running || sock.isClosed) break
                    try {
                        Thread.sleep(ACK_ERROR_BACKOFF_MS)
                    } catch (_: InterruptedException) {
                        break
                    }
                    continue
                }
                val len = pkt.length
                val hdr = Udp2CalProtocol.parseControl(buf, len) ?: continue
                if (hdr.msgType != Udp2CalProtocol.TYPE_CONNECT_ACK.toInt()) continue
                // ACK 必须来自已配置的确切端点；发现选择时还要匹配 Windows device_id。
                if (!isExpectedAckPeer(
                        pkt.address?.hostAddress, pkt.port, remoteIp, expectedAckPort,
                        hdr.deviceId, expectedRemoteDeviceId
                    )) continue
                val ack = Udp2CalProtocol.ConnectAckPayload.decode(
                    buf, Udp2CalProtocol.CONTROL_HEADER_SIZE, hdr.payloadLen
                ) ?: continue
                // 不能只看到 CONNECT_ACK 类型就认：payload 必须描述我们支持的
                // 媒体格式（PT/10ms），否则是错版本/错会话的对端。
                if (!ack.isValid()) continue
                // ACK 必须回显当前 forward_ssrc；旧会话/重复 ACK 直接丢弃。
                // 提交与 regenerateForwardSsrc 同锁，避免"校验通过后恰好换号"
                // 让旧 ACK 把 lastAckTime/reverseSsrc 写回来。
                synchronized(sessionLock) {
                    if (ack.forwardSsrc != forwardSsrc) return@synchronized
                    reverseSsrc = ack.reverseSsrc
                    lastAckTime = SystemClock.elapsedRealtime()
                }
            }
        }, "udp2cal-ack").apply {
            isDaemon = true
            start()
        }
    }

    fun close() {
        running = false
        try { socket?.close() } catch (_: Exception) {}
        try { reverseSock?.close() } catch (_: Exception) {}
        ackThread?.let { t ->
            try { t.join(200) } catch (_: InterruptedException) {}
        }
        ackThread = null
        reverseSock = null
        socket = null
        remoteAddr = null
        boundNetwork = null
        expectedRemoteDeviceId = null
        lastAckTime = 0L
        reverseSsrc = 0
        forwardSsrc = 0
    }
}
