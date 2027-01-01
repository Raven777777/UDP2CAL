package com.udp2cal.app

import android.net.Network
import android.util.Log
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException

/**
 * 局域网发现（v3）
 *
 * Android 从临时 socket 广播 DISCOVER_REQ 到 255.255.255.255:44043；
 * Windows 单播回复 DISCOVER_REPLY，负载里带 `listen_port` 与设备名——
 * **后续 CONNECT 的目标端口取自该字段**，而不是 44044。
 *
 * 规范 §5.6：DISCOVER_REPLY 的源端口为 44043；控制头中的设备 ID 必须
 * 与发现/连接使用的是同一种有效性判定（8 字节且非全零），否则全零 ID
 * 会让 ACK 的 device_id 校验退化成通配。
 *
 * 多网卡/虚拟网卡/VPN/TUN 环境下只发受限广播可能被路由到错误接口或丢失：
 * 这里按候选 Wi-Fi 网络逐个绑定 socket，同时发送受限广播与各 IPv4 网段的
 * 子网定向广播，绑定失败显式记录并尝试下一个候选。
 */
object DiscoveryManager {
    private const val TAG = "DiscoveryManager"
    private const val BROADCAST_PORT = Udp2CalProtocol.DISCOVER_PORT
    private const val RECEIVE_TIMEOUT_MS = 500L
    private const val DISCOVERY_ATTEMPTS = 3

    private val LIMITED_BROADCAST_V4: InetAddress =
        InetAddress.getByName("255.255.255.255")

    @Suppress("ArrayInDataClass")
    data class DiscoverResult(
        val ip: String,
        val port: Int,
        val deviceId: ByteArray,
        val deviceName: String
    )

    /**
     * 由 IPv4 地址与前缀长度计算子网定向广播地址（如 192.168.1.10/24 → 192.168.1.255）。
     * 仅处理 1..=30 前缀：/31 点对点与 /32 主机路由没有定向广播。
     * 返回 null 表示无需/不能生成；等于本机地址的广播地址也跳过。
     */
    internal fun directedBroadcastV4(address: ByteArray, prefixLength: Int): ByteArray? {
        if (address.size != 4 || prefixLength !in 1..30) return null
        val ip = ((address[0].toInt() and 0xFF) shl 24) or
            ((address[1].toInt() and 0xFF) shl 16) or
            ((address[2].toInt() and 0xFF) shl 8) or
            (address[3].toInt() and 0xFF)
        val mask = -1 shl (32 - prefixLength)
        val broadcast = ip or mask.inv()
        if (broadcast == ip) return null
        return byteArrayOf(
            (broadcast ushr 24).toByte(),
            (broadcast ushr 16).toByte(),
            (broadcast ushr 8).toByte(),
            broadcast.toByte(),
        )
    }

    /** 合并发现目标：受限广播在前，定向广播去重后追加，保持顺序。 */
    internal fun mergeDiscoveryTargets(
        limited: InetAddress,
        directed: List<InetAddress>,
    ): List<InetAddress> {
        val merged = LinkedHashSet<InetAddress>()
        merged.add(limited)
        directed.forEach { merged.add(it) }
        return merged.toList()
    }

    /**
     * 发起局域网广播搜索 PC 端，收集所有回复
     */
    suspend fun discoverServers(): List<DiscoverResult> = withContext(Dispatchers.IO) {
        val results = mutableListOf<DiscoverResult>()
        val deviceId = getOrCreateDeviceId()
        val reqPacket = Udp2CalProtocol.buildControl(
            Udp2CalProtocol.TYPE_DISCOVER_REQ, deviceId, ByteArray(0)
        )

        val candidates = WifiNetworkBinder.candidateNetworks()
        if (candidates.isEmpty()) {
            Log.w(TAG, "未找到 Wi-Fi 候选网络，使用系统默认路由发现")
        }
        var boundAttempted = false
        for (network in candidates) {
            currentCoroutineContext().ensureActive()
            val bound = scanWithSocket(
                network = network,
                reqPacket = reqPacket,
                targets = targetsForNetwork(network),
                results = results,
            )
            if (bound) boundAttempted = true
            if (results.isNotEmpty()) return@withContext results
        }

        // 没有任何 Wi-Fi 候选成功绑定（无 Wi-Fi 或全部绑定失败）时兜底默认路由。
        // 若已绑定的 Wi-Fi 扫描过则不再走可能落到 VPN/蜂窝的默认路由。
        if (!boundAttempted) {
            if (candidates.isNotEmpty()) {
                Log.w(TAG, "所有 Wi-Fi 候选网络绑定失败，回退系统默认路由发现")
            }
            currentCoroutineContext().ensureActive()
            scanWithSocket(
                network = null,
                reqPacket = reqPacket,
                targets = unboundTargets(),
                results = results,
            )
        }
        return@withContext results
    }

    /**
     * 在一个绑定（或未绑定）socket 上完成 3 轮「发送所有目标 → 收 500ms 回复」。
     * 返回是否成功绑定到指定网络（未绑定兜底视为 true）。
     */
    private suspend fun scanWithSocket(
        network: Network?,
        reqPacket: ByteArray,
        targets: List<InetAddress>,
        results: MutableList<DiscoverResult>,
    ): Boolean {
        var socket: DatagramSocket? = null
        var bound = network == null
        try {
            socket = DatagramSocket()
            socket.broadcast = true
            if (network != null) {
                if (!WifiNetworkBinder.bind(socket, network)) {
                    Log.w(TAG, "发现 socket 绑定 Wi-Fi 网络失败")
                    return false
                }
                bound = true
            }

            repeat(DISCOVERY_ATTEMPTS) { attempt ->
                currentCoroutineContext().ensureActive()
                var sentAny = false
                for (target in targets) {
                    try {
                        socket.send(
                            DatagramPacket(reqPacket, reqPacket.size, target, BROADCAST_PORT)
                        )
                        sentAny = true
                    } catch (e: Exception) {
                        if (attempt == 0) {
                            Log.w(TAG, "发现请求发送失败 target=$target: ${e.message}")
                        }
                    }
                }
                if (!sentAny) {
                    Log.w(TAG, "发现请求全部发送失败（targets=${targets.size}）")
                    return bound
                }

                val deadlineNs = System.nanoTime() + RECEIVE_TIMEOUT_MS * 1_000_000L
                val recvBuf = ByteArray(1024)
                while (true) {
                    val remainingNs = deadlineNs - System.nanoTime()
                    if (remainingNs <= 0L) break
                    val remainingMs = (remainingNs / 1_000_000L)
                        .coerceIn(1L, RECEIVE_TIMEOUT_MS)
                        .toInt()
                    socket.soTimeout = remainingMs
                    try {
                        val recvPacket = DatagramPacket(recvBuf, recvBuf.size)
                        socket.receive(recvPacket)
                        handleReply(recvBuf, recvPacket, results)
                    } catch (_: SocketTimeoutException) {
                        break
                    }
                }
            }
            return bound
        } catch (e: CancellationException) {
            // 自动扫描在切后台/启动服务时会被取消：不能被下面的网络异常兜底吞掉
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "发现扫描失败: ${e.message}")
            return bound
        } finally {
            socket?.close()
        }
    }

    private fun handleReply(
        recvBuf: ByteArray,
        recvPacket: DatagramPacket,
        results: MutableList<DiscoverResult>,
    ) {
        val len = recvPacket.length
        val hdr = Udp2CalProtocol.parseControl(recvBuf, len) ?: return
        if (hdr.msgType != Udp2CalProtocol.TYPE_DISCOVER_REPLY.toInt()) return

        val pcIp = recvPacket.address?.hostAddress ?: return
        if (results.any { it.ip == pcIp }) return
        // 规范 §5.6：DISCOVER_REPLY 源端口为 44043，且设备 ID 不得全零
        if (!isAcceptableDiscoverReply(recvPacket.port, hdr.deviceId)) return

        val reply = Udp2CalProtocol.DiscoverReply.decode(
            recvBuf, Udp2CalProtocol.CONTROL_HEADER_SIZE, hdr.payloadLen
        ) ?: return

        results.add(
            DiscoverResult(pcIp, reply.listenPort, hdr.deviceId, reply.deviceName)
        )
    }

    /** 指定 Wi-Fi 网络的发现目标：受限广播 + 其 IPv4 网段的子网定向广播。 */
    private fun targetsForNetwork(network: Network): List<InetAddress> {
        val directed = mutableListOf<InetAddress>()
        val linkProperties = WifiNetworkBinder.linkProperties(network)
        linkProperties?.linkAddresses?.forEach { linkAddress ->
            val addr = linkAddress.address
            if (addr is Inet4Address) {
                directedBroadcastV4(addr.address, linkAddress.prefixLength)?.let { bytes ->
                    try {
                        directed.add(InetAddress.getByAddress(bytes))
                    } catch (_: Exception) {
                    }
                }
            }
        }
        return mergeDiscoveryTargets(LIMITED_BROADCAST_V4, directed)
    }

    /** 未绑定 socket 兜底目标：受限广播 + 所有本地接口的 IPv4 定向广播。 */
    private fun unboundTargets(): List<InetAddress> {
        val directed = mutableListOf<InetAddress>()
        try {
            val interfaces = NetworkInterface.getNetworkInterfaces()
            while (interfaces != null && interfaces.hasMoreElements()) {
                val nif = interfaces.nextElement()
                for (ifAddr in nif.interfaceAddresses) {
                    val broadcast = ifAddr.broadcast
                    if (broadcast is Inet4Address) directed.add(broadcast)
                }
            }
        } catch (_: Exception) {
        }
        return mergeDiscoveryTargets(LIMITED_BROADCAST_V4, directed)
    }

    /**
     * 首次并发调用必须生成并持久化同一个设备 ID：
     * 读取-生成-写入包在同步块内，否则两个调用会各自生成并覆盖，返回的
     * ID 与 Prefs 中的不一致（发现/绑定身份漂移）。
     */
    @Synchronized
    fun getOrCreateDeviceId(): ByteArray {
        parseStoredDeviceId(Prefs.deviceId)?.let { return it }
        val newId = Udp2CalProtocol.generateDeviceId()
        Prefs.deviceId = Udp2CalProtocol.deviceIdToString(newId)
        return newId
    }

    /** 设备 ID 合法性：长度 8 且非全零（全零会被 Windows 静默丢弃/退化成通配） */
    internal fun isValidDeviceId(id: ByteArray): Boolean =
        Udp2CalProtocol.DEVICE_ID_SIZE == id.size && id.any { it != 0.toByte() }

    /** 发现回复校验：源端口必须是 44043，且 device_id 有效 */
    internal fun isAcceptableDiscoverReply(sourcePort: Int, deviceId: ByteArray): Boolean =
        sourcePort == Udp2CalProtocol.DISCOVER_PORT && isValidDeviceId(deviceId)

    /**
     * 解析已保存的 device_id；长度不符或全零（prefs 损坏/旧版写坏）都返回 null，
     * 由调用方重新生成。全零 ID 会被 Windows 静默丢弃，表现为永久重连。
     */
    internal fun parseStoredDeviceId(hex: String): ByteArray? {
        if (hex.length != Udp2CalProtocol.DEVICE_ID_SIZE * 2) return null
        // Character.digit 对非十六进制返回 -1；必须先拒绝，否则会拼出 0xEF 之类的垃圾字节
        if (hex.any { Character.digit(it, 16) < 0 }) return null
        val bytes = hexStringToByteArray(hex)
        return bytes.takeIf { isValidDeviceId(it) }
    }

    internal fun hexStringToByteArray(s: String): ByteArray {
        val len = s.length
        val data = ByteArray(len / 2)
        var i = 0
        while (i < len) {
            data[i / 2] = ((Character.digit(s[i], 16) shl 4) + Character.digit(s[i + 1], 16)).toByte()
            i += 2
        }
        return data
    }
}
