package com.udp2cal.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.util.Log
import java.net.DatagramSocket
import java.net.Inet4Address

/**
 * 默认路由/传输层判定事实（纯数据，便于 JVM 单测）。
 * 未知（capabilities 查询失败/null）必须按「无法确认安全」保守处理。
 */
internal data class TransportFacts(
    val known: Boolean = true,
    val wifi: Boolean = false,
    val cellular: Boolean = false,
    val vpn: Boolean = false,
    val ethernet: Boolean = false,
    /** VPN 的底层网络；空 = 无法解析底层（按未知处理） */
    val underlying: List<TransportFacts> = emptyList(),
)

/**
 * 默认路由是否属于蜂窝或无法确认非蜂窝（VPN 底层未知 / capabilities 缺失）。
 *
 * 安全策略：无 Wi-Fi 回退默认路由时，任何「无法确认」都按不安全拒绝，
 * 避免 VPN 承载于蜂窝时 activeNetwork 是 TRANSPORT_VPN（不报 CELLULAR）
 * 而绕过了「禁止走移动数据」的保护。
 */
internal fun isCellularOrUnsafeTransport(facts: TransportFacts?): Boolean {
    if (facts == null || !facts.known) return true
    if (facts.cellular) return true
    if (facts.vpn) {
        if (facts.underlying.isEmpty()) return true
        return facts.underlying.any { isCellularOrUnsafeTransport(it) }
    }
    return false
}

/**
 * 是否允许**未绑定 Wi-Fi** 的会话（正向 socket 回退默认路由）：
 * 只有不处于「Wi-Fi 恢复」且默认路由已确认非蜂窝时才允许。
 */
internal fun allowUnboundSession(
    hasWifiSelected: Boolean,
    recoveringLostWifi: Boolean,
    defaultRouteUnsafe: Boolean,
): Boolean = hasWifiSelected || (!recoveringLostWifi && !defaultRouteUnsafe)

/**
 * 反向 socket 绑定失败后是否允许回退默认路由。
 * 正向已绑定 Wi-Fi 时反向也必须绑定（不能留下走默认路由/蜂窝的接收口）；
 * 只有正向本来就回退默认路由、未处于 Wi-Fi 恢复且默认路由确认非蜂窝时才允许。
 */
internal fun allowUnboundReverseFallback(
    forwardBound: Boolean,
    recoveringLostWifi: Boolean,
    defaultRouteUnsafe: Boolean,
): Boolean = !forwardBound && !recoveringLostWifi && !defaultRouteUnsafe

/**
 * Wi-Fi 网络选择与 socket 绑定（P1）。
 *
 * 手机同时有蜂窝/VPN 时，未绑定的 UDP socket 走系统默认路由：Wi-Fi 一断，
 * 发往局域网 IP 的包会被外壳网络接走，表现为"莫名其妙断开"，网络切换时
 * 也可能短暂走错接口。这里统一选出 TRANSPORT_WIFI 的 [Network]，让正向、
 * 反向 socket 和发现广播都钉在同一张 Wi-Fi 上。
 *
 * [start] 注册的 [ConnectivityManager.NetworkCallback] 只负责通知上层
 * "Wi-Fi 来了/走了"；选择网络时仍以同步查询为准，避免回调尚未送达时
 * 拿到过期的缓存。回调时序不可靠（onLost 时查询仍可能返回刚丢失的网络、
 * onAvailable 也可能先于 onLost），因此选择函数支持排除已知丢失网络集合。
 */
object WifiNetworkBinder {
    private const val TAG = "WifiNetworkBinder"

    interface Listener {
        fun onWifiAvailable(network: Network)
        fun onWifiLost(network: Network)
    }

    private val lock = Any()

    @Volatile
    private var connectivity: ConnectivityManager? = null

    /** 回调上报过的在线 Wi-Fi 网络；元素集合整体替换，跨线程读取安全 */
    @Volatile
    private var wifiNetworks: Set<Network> = emptySet()

    private var callback: ConnectivityManager.NetworkCallback? = null

    fun init(context: Context) {
        if (connectivity != null) return
        synchronized(lock) {
            if (connectivity == null) {
                connectivity = context.applicationContext
                    .getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            }
        }
    }

    /** 开始监听 Wi-Fi 变化。重复调用不会重复注册。 */
    fun start(context: Context, listener: Listener) {
        init(context)
        synchronized(lock) {
            if (callback != null) return
            val cm = connectivity ?: return
            val request = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .build()
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    synchronized(lock) { wifiNetworks = wifiNetworks + network }
                    listener.onWifiAvailable(network)
                }

                override fun onLost(network: Network) {
                    synchronized(lock) { wifiNetworks = wifiNetworks - network }
                    listener.onWifiLost(network)
                }
            }
            try {
                cm.registerNetworkCallback(request, cb)
                callback = cb
                Log.i(TAG, "Wi-Fi 网络监听已启动")
            } catch (e: Exception) {
                Log.w(TAG, "Wi-Fi 网络监听注册失败", e)
            }
        }
    }

    fun stop() {
        synchronized(lock) {
            val cb = callback ?: return
            callback = null
            wifiNetworks = emptySet()
            try {
                connectivity?.unregisterNetworkCallback(cb)
            } catch (e: Exception) {
                Log.w(TAG, "Wi-Fi 网络监听注销失败：${e.message}")
            }
        }
    }

    /**
     * 当前应绑定的 Wi-Fi 网络。优先系统默认路由（若它本身是 Wi-Fi），
     * 否则从在线网络里挑一张 Wi-Fi——VPN 场景下默认路由是 VPN，
     * 底层 Wi-Fi 仍能被这里选中。
     *
     * [exclude] 是已知丢失的网络集合：系统回调/查询时序可能在 onLost 后
     * 仍返回刚丢失的网络，必须排除，避免重连立即绑回死网络。
     */
    fun currentNetwork(exclude: Set<Network> = emptySet()): Network? {
        val cm = connectivity ?: return null
        return try {
            val active = cm.activeNetwork
            if (active != null && active !in exclude && isWifi(cm, active)) {
                active
            } else {
                wifiNetworks.firstOrNull { it !in exclude && isWifi(cm, it) }
                    ?: cm.allNetworks.firstOrNull { it !in exclude && isWifi(cm, it) }
            }
        } catch (e: Exception) {
            Log.w(TAG, "查询 Wi-Fi 网络失败：${e.message}")
            null
        }
    }

    /**
     * 返回所有可尝试的 Wi-Fi 候选网络（去重）：系统默认 Wi-Fi → 回调上报的在线
     * Wi-Fi → 其余在线网络中的 Wi-Fi，并把含 IPv4 地址的网络排在前面。
     *
     * 发现广播按候选顺序逐个尝试：多 Wi-Fi 网络（含 VPN 下的底层 Wi-Fi、Wi-Fi
     * Direct 等）或回调时序导致首选网络不对时，仍可在后续候选中发现。
     */
    fun candidateNetworks(exclude: Set<Network> = emptySet()): List<Network> {
        val cm = connectivity ?: return emptyList()
        return try {
            val ordered = LinkedHashSet<Network>()
            fun add(network: Network?) {
                if (network != null && network !in exclude && isWifi(cm, network)) {
                    ordered.add(network)
                }
            }
            add(cm.activeNetwork)
            wifiNetworks.forEach(::add)
            cm.allNetworks.forEach(::add)
            ordered.sortedByDescending { hasIpv4(cm, it) }
        } catch (e: Exception) {
            Log.w(TAG, "枚举 Wi-Fi 候选网络失败：${e.message}")
            emptyList()
        }
    }

    /** 查询网络链路属性（发现时用于计算子网定向广播地址）；失败返回 null。 */
    fun linkProperties(network: Network): LinkProperties? {
        val cm = connectivity ?: return null
        return try {
            cm.getLinkProperties(network)
        } catch (e: Exception) {
            Log.w(TAG, "查询网络链路属性失败：${e.message}")
            null
        }
    }

    private fun hasIpv4(cm: ConnectivityManager, network: Network): Boolean = try {
        cm.getLinkProperties(network)?.linkAddresses?.any { it.address is Inet4Address } == true
    } catch (_: Exception) {
        false
    }

    /**
     * 把 socket 绑定到指定网络。失败返回 false，调用方可回退默认路由。
     */
    fun bind(socket: DatagramSocket, network: Network): Boolean = try {
        network.bindSocket(socket)
        true
    } catch (e: Exception) {
        Log.w(TAG, "UDP socket 绑定 Wi-Fi 网络失败：${e.message}")
        false
    }

    /**
     * 默认路由是否为蜂窝**或无法确认非蜂窝**（VPN 底层未知、capabilities 查询失败等）。
     * 无 Wi-Fi 时据此拒绝把音频流交给移动数据；异常分支 fail-closed。
     */
    fun isCellularDefault(): Boolean {
        val cm = connectivity ?: return true
        return try {
            val active = cm.activeNetwork ?: return true
            val facts = transportFactsOf(cm, active, depth = 0)
                ?: return true
            isCellularOrUnsafeTransport(facts)
        } catch (e: Exception) {
            Log.w(TAG, "查询默认网络失败：${e.message}")
            true
        }
    }

    /**
     * 读取网络传输层事实。VPN 尝试通过隐藏的 `getUnderlyingNetworks`
     * （API 31+ NetworkCapabilities / VpnTransportInfo）解析底层；解析不到时
     * 保守回退到 `allNetworks`（任一下层蜂窝即判不安全），仍无法确认则 unknown。
     */
    private fun transportFactsOf(
        cm: ConnectivityManager,
        network: Network,
        depth: Int,
    ): TransportFacts? {
        if (depth > 4) return TransportFacts(known = false)
        return try {
            val caps = cm.getNetworkCapabilities(network) ?: return TransportFacts(known = false)
            val vpn = caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
            val facts = TransportFacts(
                known = true,
                wifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI),
                cellular = caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR),
                vpn = vpn,
                ethernet = caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET),
            )
            if (!vpn) return facts
            val explicit = underlyingNetworksOf(caps)
            if (explicit != null && explicit.isNotEmpty()) {
                return facts.copy(
                    underlying = explicit.map { net ->
                        transportFactsOf(cm, net, depth + 1) ?: TransportFacts(known = false)
                    }
                )
            }
            // 隐藏 API 不可用：用所有网络做保守回退（任一蜂窝即视为可能承载于蜂窝）
            val all = try { cm.allNetworks.toList() } catch (_: Exception) { emptyList() }
            val nonVpn = all.filter { it != network && !isVpn(cm, it) }
            if (nonVpn.isEmpty()) {
                facts.copy(underlying = listOf(TransportFacts(known = false)))
            } else {
                facts.copy(
                    underlying = nonVpn.map { net ->
                        transportFactsOf(cm, net, depth + 1) ?: TransportFacts(known = false)
                    }
                )
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun underlyingNetworksOf(caps: NetworkCapabilities): List<Network>? {
        try {
            val m = caps.javaClass.getMethod("getUnderlyingNetworks")
            val arr = m.invoke(caps) as? Array<*>
            if (arr != null) return arr.filterIsInstance<Network>()
        } catch (_: Throwable) {
        }
        try {
            val info = caps.transportInfo
            if (info != null) {
                val m = info.javaClass.getMethod("getUnderlyingNetworks")
                val arr = m.invoke(info) as? Array<*>
                if (arr != null) return arr.filterIsInstance<Network>()
            }
        } catch (_: Throwable) {
        }
        return null
    }

    private fun isVpn(cm: ConnectivityManager, network: Network): Boolean = try {
        cm.getNetworkCapabilities(network)
            ?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
    } catch (_: Exception) {
        false
    }

    private fun isWifi(cm: ConnectivityManager, network: Network): Boolean =
        try {
            cm.getNetworkCapabilities(network)
                ?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        } catch (_: Exception) {
            false
        }
}
