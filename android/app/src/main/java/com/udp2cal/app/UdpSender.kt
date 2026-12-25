package com.udp2cal.app

import android.net.Network
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.security.SecureRandom
import java.util.concurrent.Callable
import java.util.concurrent.ExecutionException
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.coroutines.coroutineContext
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
 *   * `send` 不做协程切换：UDP send 是微秒级系统调用，每帧额外调度只会引入抖动；
 *   * 会话状态（closed/generation/ACK/SSRC）集中在 [SenderSessionGuard]，所有读写
 *     与 `close()` 共用同一把锁，关闭后 ACK 线程的迟到提交会被拒绝。
 */
internal fun isExpectedAckPeer(
    sourceIp: String?,
    sourcePort: Int,
    expectedIp: String?,
    expectedPort: Int,
    sourceDeviceId: ByteArray,
    expectedDeviceId: ByteArray?
): Boolean = sourceIp == expectedIp && sourcePort == expectedPort &&
    (expectedDeviceId == null || sourceDeviceId.contentEquals(expectedDeviceId))

/** 主机名解析超时（毫秒）：避免 DNS 卡死阻塞采集链路/重启。 */
internal const val DNS_RESOLVE_TIMEOUT_MS = 3000L

/** 共享 DNS 线程池：daemon 线程，解析超时后不阻塞后续连接。 */
internal val DNS_RESOLVER_POOL: ExecutorService =
    Executors.newCachedThreadPool { r -> Thread(r, "udp2cal-dns").apply { isDaemon = true } }

/**
 * 阻塞解析主机（只解析一次）。带超时，且 `Future.get` 可被协程取消中断
 * （配合 `runInterruptible`）；解析超时返回 null，不卡住采集/重启路径。
 * 可注入 resolver / pool 便于 JVM 单测。
 */
internal fun resolveHostBlocking(
    host: String,
    timeoutMs: Long = DNS_RESOLVE_TIMEOUT_MS,
    resolver: (String) -> InetAddress = { InetAddress.getByName(it) },
    pool: ExecutorService = DNS_RESOLVER_POOL,
): InetAddress? {
    val future = pool.submit(Callable { resolver(host) })
    return try {
        future.get(timeoutMs, TimeUnit.MILLISECONDS)
    } catch (e: TimeoutException) {
        future.cancel(true)
        null
    } catch (e: InterruptedException) {
        future.cancel(true)
        throw e
    } catch (e: ExecutionException) {
        null
    }
}

/**
 * 会话状态机（与 socket 解耦，便于并发/顺序单测）。
 *
 * `close()` 先把 `closed` 原子置 true 并递增 generation / 清零 ACK 字段；
 * ACK 线程提交必须携带建立连接时捕获的 generation，并在同一把锁内复查
 * `closed` 与 `forward_ssrc`。因此即使 `join(200)` 超时、ACK 线程滞留，
 * 关闭后的任何提交都会被拒绝，`isAckFresh()` 不会复活，也不会在已关闭
 * socket 上启动反向播放。
 */
internal class SenderSessionGuard(private val clock: () -> Long) {
    internal val lock = Any()

    @Volatile var closed: Boolean = false
        private set
    @Volatile var running: Boolean = false
        private set
    @Volatile var generation: Long = 0L
        private set
    @Volatile var forwardSsrc: Int = 0
        private set
    @Volatile var reverseSsrc: Int = 0
        private set
    @Volatile var lastAckTime: Long = 0L
        private set
    @Volatile var expectedRemoteDeviceId: ByteArray? = null
        private set

    /** 发布新连接；已关闭的 guard 拒绝复用（返回 -1）。 */
    fun beginConnect(forwardSsrc: Int, expectedRemoteDeviceId: ByteArray?): Long =
        synchronized(lock) {
            if (closed) return -1L
            generation++
            running = true
            this.forwardSsrc = forwardSsrc
            this.reverseSsrc = 0
            this.lastAckTime = 0L
            this.expectedRemoteDeviceId = expectedRemoteDeviceId?.copyOf()
            generation
        }

    fun isRunning(gen: Long): Boolean = synchronized(lock) {
        !closed && running && generation == gen
    }

    /** ACK 线程提交：锁内校验 closed + generation + forward_ssrc。 */
    fun commitAck(gen: Long, ackForwardSsrc: Int, ackReverseSsrc: Int): Boolean =
        synchronized(lock) {
            if (closed || !running || gen != generation || ackForwardSsrc != forwardSsrc) {
                return false
            }
            reverseSsrc = ackReverseSsrc
            lastAckTime = clock()
            true
        }

    fun isAckFresh(nowMs: Long, windowMs: Long): Boolean = synchronized(lock) {
        if (closed) return false
        val t = lastAckTime
        t > 0L && nowMs - t <= windowMs
    }

    fun regenerateForwardSsrcLocked(newSsrc: Int): Int = synchronized(lock) {
        if (closed) return forwardSsrc
        forwardSsrc = newSsrc
        lastAckTime = 0L
        reverseSsrc = 0
        forwardSsrc
    }

    /** 调用方必须持有 [lock]；返回本次是否完成 closed 迁移。 */
    fun closeLocked(): Boolean {
        if (closed) return false
        closed = true
        running = false
        generation++
        lastAckTime = 0L
        reverseSsrc = 0
        forwardSsrc = 0
        expectedRemoteDeviceId = null
        return true
    }

    /** 调用方必须持有 [lock]：连接建立失败/取消时阻止旧 ACK 线程再提交。 */
    fun abortConnectLocked() {
        if (closed) return
        closed = true
        running = false
        generation++
        lastAckTime = 0L
        reverseSsrc = 0
        forwardSsrc = 0
        expectedRemoteDeviceId = null
    }
}

class UdpSender(
    private val host: String,
    private val port: Int,
    /** 已知丢失的 Wi-Fi 网络：连接选择时排除，避免重连绑回死网络 */
    private val excludedNetworks: () -> Set<Network> = { emptySet() },
    private val clock: () -> Long = { SystemClock.elapsedRealtime() },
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

    private val guard = SenderSessionGuard(clock)
    private val closeLock = Any()

    // 跨线程访问：connect()/close() 在 IO 线程，send() 在采集线程，
    // ACK 线程回调 lastAckTime。字段由 guard.lock 保护，@Volatile 便于无锁读。
    @Volatile private var socket: DatagramSocket? = null
    @Volatile private var remoteAddr: InetSocketAddress? = null
    @Volatile private var remoteIp: String? = null
    private var ackThread: Thread? = null

    /** 反向音频专用 socket（只收 RTP） */
    @Volatile var reverseSock: DatagramSocket? = null; private set
    @Volatile var reversePort: Int = 0; private set

    /**
     * 本次会话选定的 Wi-Fi 网络（即使绑定失败、回退默认路由也记录）；
     * null 表示连接时没有 Wi-Fi。服务层据此区分"我选的 Wi-Fi 断了"
     * 与无关网络的回调。
     */
    @Volatile var boundNetwork: Network? = null; private set

    /** 本次会话的正向 SSRC：每次 connect 重新生成，重连必须换新值 */
    val forwardSsrc: Int get() = guard.forwardSsrc

    /** ACK 下发的反向 SSRC；0 表示反向未启用 */
    val reverseSsrc: Int get() = guard.reverseSsrc

    /** 是否已关闭（关闭后所有发送/ACK 提交/新鲜度查询都被拒绝） */
    val isClosed: Boolean get() = guard.closed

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
            val lost = excludedNetworks()
            // ── Wi-Fi 网络绑定（P1）──
            // 手机同时有蜂窝/VPN 时，未绑定的 socket 走默认路由：Wi-Fi 一断，
            // 发往局域网 IP 的包就会被交给外壳网络。优先把两个 socket 都钉在
            // Wi-Fi 上；连 Wi-Fi 都没有、默认路由是蜂窝/无法确认、或正在
            // Wi-Fi 恢复期时直接拒绝连接，避免音频流悄悄跑在移动数据上。
            val wifi = WifiNetworkBinder.currentNetwork(exclude = lost)
            if (wifi == null) {
                if (!allowUnboundSession(
                        hasWifiSelected = false,
                        recoveringLostWifi = lost.isNotEmpty(),
                        defaultRouteUnsafe = WifiNetworkBinder.isCellularDefault(),
                    )
                ) {
                    Log.w(TAG, "当前无可用 Wi-Fi 且默认路由为蜂窝/无法确认，拒绝建立未绑定的 UDP 会话")
                    return@withContext false
                }
                Log.w(TAG, "未找到 Wi-Fi 网络，使用系统默认路由")
            }

            // 只解析一次；DNS 解析带超时并可被协程取消中断
            val resolved = runInterruptible { resolveHostBlocking(host) }
            if (resolved == null) {
                Log.w(TAG, "目标主机解析失败或超时：$host")
                return@withContext false
            }
            val addr = InetSocketAddress(resolved, port)

            var bound = false
            val sock = DatagramSocket()
            sockLocal = sock
            if (wifi != null) {
                bound = WifiNetworkBinder.bind(sock, wifi)
                if (!bound) {
                    if (!allowUnboundSession(
                            hasWifiSelected = false,
                            recoveringLostWifi = lost.isNotEmpty(),
                            defaultRouteUnsafe = WifiNetworkBinder.isCellularDefault(),
                        )
                    ) {
                        // 有 Wi-Fi 却绑不上（受限网络/厂商策略）：继续用默认路由就会把
                        // 音频交给蜂窝/未知网络，宁可失败也不偷偷耗流量。
                        Log.w(TAG, "Wi-Fi 绑定失败且默认路由不可用（蜂窝/无法确认），拒绝连接")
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
            val revSock = DatagramSocket()
            revSockLocal = revSock
            if (wifi != null && bound) {
                if (!WifiNetworkBinder.bind(revSock, wifi)) {
                    // 正向已绑定 Wi-Fi：反向也必须绑定，不能回退到可能走蜂窝/VPN
                    // 的默认路由（否则反向接收口在默认网络不可预测）。
                    if (!allowUnboundReverseFallback(
                            forwardBound = true,
                            recoveringLostWifi = lost.isNotEmpty(),
                            defaultRouteUnsafe = WifiNetworkBinder.isCellularDefault(),
                        )
                    ) {
                        Log.w(TAG, "反向套接字绑定 Wi-Fi 失败，拒绝留下走默认路由的接收口")
                        try { sock.close() } catch (_: Exception) {}
                        try { revSock.close() } catch (_: Exception) {}
                        return@withContext false
                    }
                    Log.w(TAG, "反向套接字绑定 Wi-Fi 失败，回退默认路由")
                }
            } else if (wifi != null && !bound) {
                // 正向已回退默认路由：反向同样不绑定，再确认默认路由仍安全
                if (!allowUnboundReverseFallback(
                        forwardBound = false,
                        recoveringLostWifi = lost.isNotEmpty(),
                        defaultRouteUnsafe = WifiNetworkBinder.isCellularDefault(),
                    )
                ) {
                    Log.w(TAG, "正向回退默认路由后状态变化（蜂窝/无法确认），拒绝反向 socket")
                    try { sock.close() } catch (_: Exception) {}
                    try { revSock.close() } catch (_: Exception) {}
                    return@withContext false
                }
            }
            try {
                revSock.receiveBufferSize = SOCKET_BUFFER_BYTES
            } catch (e: Exception) {
                Log.w(TAG, "反向接收缓冲设置失败：${e.message}")
            }

            // 发布会话：字段与 ACK 线程在锁内一次完成，与 close() 串行化。
            val expectedId = DiscoveryManager.parseStoredDeviceId(Prefs.targetDeviceId)
            val ssrc = newSsrc()
            var publishedGen = -1L
            synchronized(guard.lock) {
                publishedGen = guard.beginConnect(ssrc, expectedId)
                if (publishedGen >= 0) {
                    socket = sock
                    remoteAddr = addr
                    remoteIp = addr.address?.hostAddress
                    boundNetwork = wifi
                    reverseSock = revSock
                    reversePort = revSock.localPort
                    startAckLoopLocked(publishedGen, expectedId, remoteIp)
                }
            }
            if (publishedGen < 0) {
                Log.w(TAG, "连接在发布前已被关闭")
                try { sock.close() } catch (_: Exception) {}
                try { revSock.close() } catch (_: Exception) {}
                return@withContext false
            }
            Log.i(TAG, "已连接 $addr，正向 SSRC=${"%08x".format(ssrc)}，反向端口=$reversePort")
            // 连接期间被 Stop/重启/Wi-Fi 切换取消：withContext 随后会抛
            // CancellationException，调用方拿不到 sender 引用，必须在此回收。
            if (!coroutineContext.isActive) {
                close()
                return@withContext false
            }
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // 失败路径必须回收已创建的 socket（第二个 DatagramSocket 抛错时第一个会泄漏）
            Log.e(TAG, "connect 失败", e)
            try { sockLocal?.close() } catch (_: Exception) {}
            try { revSockLocal?.close() } catch (_: Exception) {}
            synchronized(guard.lock) {
                if (socket === sockLocal) socket = null
                if (reverseSock === revSockLocal) reverseSock = null
                remoteAddr = null
                remoteIp = null
                boundNetwork = null
                guard.abortConnectLocked()
            }
            false
        }
    }

    /**
     * 发送任意数据报（控制包或 RTP 包）。音频线程直接调用，不切协程。
     *
     * 包对象由调用方持有并复用（目标地址每帧只写入两个字段），
     * 避免 100 包/秒的热路径上每帧分配 `DatagramPacket`。
     * 调用方不得在两次发送之间跨线程共享同一个包。
     * 与 `close()` 共用 guard 锁：关闭后（含并发关闭）拒绝发送。
     */
    fun send(packet: DatagramPacket): Boolean {
        if (packet.length <= 0) return false
        return try {
            synchronized(guard.lock) {
                if (guard.closed) return false
                val sock = socket ?: return false
                val addr = remoteAddr ?: return false
                packet.socketAddress = addr
                sock.send(packet)
                true
            }
        } catch (_: Exception) {
            false
        }
    }

    /**
     * ACK 是否"新鲜"。只表示"最近 3 秒内收到过 ACK"（Windows 侧绑定超时为
     * 4.5 秒，刻意比本窗口长，避免单次控制包丢失时先拆后知），
     * 不能退化成"历史上收到过 ACK"——否则超时判定会与它互相打脸。
     * 关闭后恒为 false。
     */
    fun isAckFresh(nowMs: Long = clock(), windowMs: Long = ACK_WINDOW_MS): Boolean =
        guard.isAckFresh(nowMs, windowMs)

    /**
     * 目标 IP 的 [InetAddress] 对象。反向接收每包都要校验来源，
     * 用对象比较可避免每包一次 `hostAddress` 字符串分配。
     */
    fun getRemoteAddress(): InetAddress? = remoteAddr?.address

    /**
     * 断连后主动更换正向 SSRC：下一次 CONNECT 会让接收端把它识别为
     * "新会话"，清空旧抖动缓冲并重建反向音频链路。普通保活不会调用。
     */
    fun regenerateForwardSsrc(): Int = synchronized(guard.lock) {
        guard.regenerateForwardSsrcLocked(newSsrc())
    }

    private fun newSsrc(): Int {
        val rnd = SecureRandom()
        while (true) {
            val v = rnd.nextInt()
            if (v != 0) return v
        }
    }

    /**
     * ACK 接收线程（调用方必须持有 guard.lock）：**阻塞** receive，socket
     * 被 close 时抛异常退出，不需要靠超时轮询唤醒。
     */
    private fun startAckLoopLocked(gen: Long, expectedId: ByteArray?, expectedIp: String?) {
        if (ackThread != null) return
        val thread = Thread({
            // ACK 每秒才来一个，但阻塞 recv 一旦被后台任务挤出调度，读到的就是
            // 晚一拍的 ACK（`isAckFresh` 窗口 3 s，抖动直接表现为“已断开”）。
            // 用 AUDIO 而不是 URGENT_AUDIO：它是控制面，不该排在采集/播放线程之上。
            // 专用线程、随会话存活，不需要还原优先级。
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_AUDIO)
            val buf = ByteArray(2048)
            val pkt = DatagramPacket(buf, buf.size)
            while (guard.isRunning(gen)) {
                val sock = socket ?: break
                try {
                    pkt.length = buf.size
                    sock.receive(pkt)
                } catch (e: Exception) {
                    if (!guard.isRunning(gen) || sock.isClosed) break
                    try {
                        Thread.sleep(ACK_ERROR_BACKOFF_MS)
                    } catch (_: InterruptedException) {
                        break
                    }
                    continue
                }
                // receive 返回后先确认本次会话仍有效：close() 后不解析/不提交。
                if (!guard.isRunning(gen)) break
                val len = pkt.length
                val hdr = Udp2CalProtocol.parseControl(buf, len) ?: continue
                if (hdr.msgType != Udp2CalProtocol.TYPE_CONNECT_ACK.toInt()) continue
                // ACK 必须来自已配置的确切端点；发现选择时还要匹配 Windows device_id。
                if (!isExpectedAckPeer(
                        pkt.address?.hostAddress, pkt.port, expectedIp, port,
                        hdr.deviceId, expectedId
                    )) continue
                val ack = Udp2CalProtocol.ConnectAckPayload.decode(
                    buf, Udp2CalProtocol.CONTROL_HEADER_SIZE, hdr.payloadLen
                ) ?: continue
                // 不能只看到 CONNECT_ACK 类型就认：payload 必须描述我们支持的
                // 媒体格式（PT/10ms），否则是错版本/错会话的对端。
                if (!ack.isValid()) continue
                // ACK 必须回显当前 forward_ssrc；旧会话/重复 ACK 直接丢弃。
                // 提交与 close()/regenerateForwardSsrc 同锁：关闭后（含 join 超时
                // 滞留的 ACK 线程）提交会被拒绝，避免 lastAckTime/reverseSsrc 复活。
                guard.commitAck(gen, ack.forwardSsrc, ack.reverseSsrc)
            }
        }, "udp2cal-ack").apply {
            isDaemon = true
        }
        ackThread = thread
        thread.start()
    }

    /**
     * 关闭会话：幂等、并发安全。
     *
     * 先在锁内置 `closed` 并清零 ACK/SSRC 状态，再关闭 socket（唤醒阻塞
     * receive 的 ACK/反向接收线程），超时 join ACK 线程；即使 join 超时，
     * 滞留线程后续提交也会因 `closed` 被拒绝。并发调用方串行经过 [closeLock]，
     * 任意一次返回时 socket 已关闭、状态已清零。
     */
    fun close() {
        synchronized(closeLock) {
            val sock: DatagramSocket?
            val rev: DatagramSocket?
            val thread: Thread?
            synchronized(guard.lock) {
                if (guard.closed) return
                guard.closeLocked()
                sock = socket
                rev = reverseSock
                thread = ackThread
                socket = null
                reverseSock = null
                remoteAddr = null
                remoteIp = null
                boundNetwork = null
                ackThread = null
            }
            try { sock?.close() } catch (_: Exception) {}
            try { rev?.close() } catch (_: Exception) {}
            try {
                thread?.join(200)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
    }
}
