package com.udp2cal.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress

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
 */
object DiscoveryManager {
    private const val BROADCAST_PORT = Udp2CalProtocol.DISCOVER_PORT

    @Suppress("ArrayInDataClass")
    data class DiscoverResult(
        val ip: String,
        val port: Int,
        val deviceId: ByteArray,
        val deviceName: String
    )

    /**
     * 发起局域网广播搜索 PC 端，收集所有回复
     */
    suspend fun discoverServers(): List<DiscoverResult> = withContext(Dispatchers.IO) {
        val results = mutableListOf<DiscoverResult>()
        var socket: DatagramSocket? = null
        try {
            socket = DatagramSocket()
            socket.broadcast = true
            socket.soTimeout = 500

            // 发现广播与后续 RTP 使用同一张 Wi-Fi 网络：默认路由是蜂窝/VPN 时，
            // 未绑定的广播可能从错误接口发出，扫描结果为空或来源不可达。
            WifiNetworkBinder.currentNetwork()?.let { wifi ->
                WifiNetworkBinder.bind(socket, wifi)
            }

            val deviceId = getOrCreateDeviceId()
            val reqPacket = Udp2CalProtocol.buildControl(
                Udp2CalProtocol.TYPE_DISCOVER_REQ, deviceId, ByteArray(0)
            )
            val broadcastAddr = InetAddress.getByName("255.255.255.255")

            repeat(3) {
                socket.send(
                    DatagramPacket(reqPacket, reqPacket.size, broadcastAddr, BROADCAST_PORT)
                )

                val recvBuf = ByteArray(1024)
                while (true) {
                    try {
                        val recvPacket = DatagramPacket(recvBuf, recvBuf.size)
                        socket.receive(recvPacket)
                        val len = recvPacket.length
                        val hdr = Udp2CalProtocol.parseControl(recvBuf, len) ?: continue
                        if (hdr.msgType != Udp2CalProtocol.TYPE_DISCOVER_REPLY.toInt()) continue

                        val pcIp = recvPacket.address?.hostAddress ?: continue
                        if (results.any { it.ip == pcIp }) continue
                        // 规范 §5.6：DISCOVER_REPLY 源端口为 44043，且设备 ID 不得全零
                        if (!isAcceptableDiscoverReply(recvPacket.port, hdr.deviceId)) continue

                        val reply = Udp2CalProtocol.DiscoverReply.decode(
                            recvBuf, Udp2CalProtocol.CONTROL_HEADER_SIZE, hdr.payloadLen
                        ) ?: continue

                        results.add(
                            DiscoverResult(pcIp, reply.listenPort, hdr.deviceId, reply.deviceName)
                        )
                    } catch (_: java.net.SocketTimeoutException) {
                        break
                    }
                }
            }
        } catch (e: kotlinx.coroutines.CancellationException) {
            // 自动扫描在切后台/启动服务时会被取消：不能被下面的网络异常兜底吞掉
            throw e
        } catch (e: Exception) {
            e.printStackTrace()
        } finally {
            socket?.close()
        }
        return@withContext results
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
