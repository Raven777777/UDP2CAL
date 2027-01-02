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
 * 默认路由是否属于蜂窝或无法确认安全（VPN 底层未知 / capabilities 缺失 / 未建模传输）。
 *
 * 安全策略采用**白名单**：只有可确认安全的传输（Wi-Fi、以太网；VPN 需底层全部安全）
 * 才返回 false；其余任何传输——蜂窝、蓝牙/USB 共享、卫星、以及未来新增但未建模的
 * 传输类型——一律按不安全处理，避免未绑定会话悄悄跑在移动数据回传的链路上。
 */
internal fun isCellularOrUnsafeTransport(facts: TransportFacts?): Boolean {
    if (facts == null || !facts.known) return true
    if (facts.cellular) return true
    if (facts.vpn) {
        // VPN 底层未知/为空或任一层不安全（递归白名单）→ 不安全
        if (facts.underlying.isEmpty()) return true
        return facts.underlying.any { isCellularOrUnsafeTransport(it) }
    }
    return !(facts.wifi || facts.ethernet)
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
 * 默认路由安全状态变化检测（纯逻辑）：与上次缓存结果不同（含首次 null→已知）才通知。
 * 首次通知用于补救「会话已连接、默认路由回调才首次送达」的窗口；之后
 * `onCapabilitiesChanged` 等高频回调若结果不变不再重复通知。
 */
internal fun defaultRouteUnsafeNeedsNotify(previous: Boolean?, current: Boolean): Boolean =
    previous != current

/**
 * [WifiNetworkBinder.start] 的幂等注册计划（纯逻辑，便于 JVM 单测）：
 * 两个回调各自独立补注册——Wi-Fi 注册失败而默认回调成功时再次 start 只补 Wi-Fi，
 * 反之只补默认回调，避免重复注册泄漏回调或失败的默认回调永不重试。
 */
internal data class BinderCallbackPlan(val wifi: Boolean, val default: Boolean)

internal fun binderCallbackPlan(
    hasWifiCallback: Boolean,
    hasDefaultCallback: Boolean,
): BinderCallbackPlan = BinderCallbackPlan(
    wifi = !hasWifiCallback,
    default = !hasDefaultCallback,
)

/**
 * Wi-Fi 候选网络的确定性排序（纯逻辑，泛型 token 便于 JVM 单测——
 * `android.net.Network` 在 JVM 单测中不可实例化）。
 *
 * 顺序口径（`currentNetwork()` 与 `candidateNetworks()` 共用）：
 *   1. 只保留 Wi-Fi 且不在 [exclude] 中；按 系统默认 active → 回调上报在线
 *      → 全部在线网络 的顺序去重收集（同组内 active 最先）；
 *   2. 稳定排序：含 IPv4 地址的网络在前，同组内保持上述顺序。
 */
internal fun <T> orderWifiCandidates(
    active: T?,
    fromCallback: Collection<T>,
    all: Collection<T>,
    exclude: Set<T>,
    hasIpv4: (T) -> Boolean,
    isWifi: (T) -> Boolean,
): List<T> {
    val ordered = LinkedHashSet<T>()
    fun add(network: T?) {
        if (network != null && network !in exclude && isWifi(network)) {
            ordered.add(network)
        }
    }
    add(active)
    fromCallback.forEach(::add)
    all.forEach(::add)
    return ordered.sortedByDescending(hasIpv4)
}

/** 发现时命中 PC 的 Wi-Fi 候选选择（纯逻辑，泛型 token 便于 JVM 单测）。 */
internal fun <T> selectPreferredCandidateByHandle(
    candidates: List<T>,
    targetHandle: Long,
    handleOf: (T) -> Long,
): T? {
    if (candidates.isEmpty()) return null
    if (targetHandle != 0L) {
        candidates.firstOrNull { handleOf(it) == targetHandle }?.let { return it }
    }
    // 未指定（0）或目标网络重建/已断开导致 handle 未命中：回退首个候选
    return candidates.first()
}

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
        /** 默认路由的安全状态发生变化（蜂窝⇄安全网络）；默认空实现兼容既有监听者 */
        fun onDefaultRouteChanged() {}
    }

    private val lock = Any()

    @Volatile
    private var connectivity: ConnectivityManager? = null

    /** 回调上报过的在线 Wi-Fi 网络；元素集合整体替换，跨线程读取安全 */
    @Volatile
    private var wifiNetworks: Set<Network> = emptySet()

    private var callback: ConnectivityManager.NetworkCallback? = null
    private var defaultCallback: ConnectivityManager.NetworkCallback? = null
    private var defaultRouteGen = 0L
    /** 上次已通知的默认路由不安全状态；null = 尚未建立基线 */
    @Volatile
    private var lastDefaultRouteUnsafe: Boolean? = null

    fun init(context: Context) {
        if (connectivity != null) return
        synchronized(lock) {
            if (connectivity == null) {
                connectivity = context.applicationContext
                    .getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            }
        }
    }

    /** 开始监听 Wi-Fi 变化。重复调用不会重复注册；缺哪个回调只补注册哪个。 */
    fun start(context: Context, listener: Listener) {
        init(context)
        synchronized(lock) {
            val cm = connectivity ?: return
            val plan = binderCallbackPlan(
                hasWifiCallback = callback != null,
                hasDefaultCallback = defaultCallback != null,
            )
            if (!plan.wifi && !plan.default) return
            if (plan.wifi) {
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
            // 默认网络回调：覆盖未绑定回退会话（默认路由 以太网→蜂窝 / Wi-Fi 绑定失败
            // 回退默认路由后变蜂窝）的安全变化；与 Wi-Fi 回调独立注册，互不影响。
            if (plan.default) {
                val gen = ++defaultRouteGen
                val dcb = object : ConnectivityManager.NetworkCallback() {
                    private fun onChanged() = notifyDefaultRouteIfChanged(listener, gen)
                    override fun onAvailable(network: Network) = onChanged()
                    override fun onLost(network: Network) = onChanged()
                    override fun onCapabilitiesChanged(
                        network: Network,
                        capabilities: NetworkCapabilities,
                    ) = onChanged()
                    override fun onUnavailable() = onChanged()
                }
                try {
                    lastDefaultRouteUnsafe = null
                    cm.registerDefaultNetworkCallback(dcb)
                    defaultCallback = dcb
                    Log.i(TAG, "默认路由监听已启动")
                } catch (e: Exception) {
                    Log.w(TAG, "默认路由监听注册失败", e)
                }
            }
        }
    }

    /** 计算当前默认路由安全状态，仅在与上次缓存结果变化时通知监听者 */
    private fun notifyDefaultRouteIfChanged(listener: Listener, gen: Long) {
        val unsafe = isCellularDefault()
        val changed = synchronized(lock) {
            when {
                gen != defaultRouteGen -> false
                !defaultRouteUnsafeNeedsNotify(lastDefaultRouteUnsafe, unsafe) -> false
                else -> {
                    lastDefaultRouteUnsafe = unsafe
                    true
                }
            }
        }
        if (!changed) return
        try {
            listener.onDefaultRouteChanged()
        } catch (e: Exception) {
            Log.w(TAG, "默认路由变化回调异常：${e.message}")
        }
    }

    fun stop() {
        synchronized(lock) {
            defaultRouteGen++
            lastDefaultRouteUnsafe = null
            val cb = callback
            callback = null
            wifiNetworks = emptySet()
            if (cb != null) {
                try {
                    connectivity?.unregisterNetworkCallback(cb)
                } catch (e: Exception) {
                    Log.w(TAG, "Wi-Fi 网络监听注销失败：${e.message}")
                }
            }
            val dcb = defaultCallback
            defaultCallback = null
            if (dcb != null) {
                try {
                    connectivity?.unregisterNetworkCallback(dcb)
                } catch (e: Exception) {
                    Log.w(TAG, "默认路由监听注销失败：${e.message}")
                }
            }
        }
    }

    /**
     * 当前应绑定的 Wi-Fi 网络：与 [candidateNetworks] 使用同一套确定性排序
     * （系统默认 active Wi-Fi 优先、含 IPv4 的 Wi-Fi 优先、其余按回调/系统顺序），
     * 取首个候选。注意：只要存在可用 Wi-Fi 就优先绑定 Wi-Fi（而不是默认路由的
     * 以太网/USB），这是既有产品策略，本次不改变优先级。
     *
     * [exclude] 是已知丢失的网络集合：系统回调/查询时序可能在 onLost 后
     * 仍返回刚丢失的网络，必须排除，避免重连立即绑回死网络。
     */
    fun currentNetwork(exclude: Set<Network> = emptySet()): Network? {
        val cm = connectivity ?: return null
        return try {
            orderWifiCandidates(
                active = cm.activeNetwork,
                fromCallback = wifiNetworks,
                all = cm.allNetworks.toList(),
                exclude = exclude,
                hasIpv4 = { hasIpv4(cm, it) },
                isWifi = { isWifi(cm, it) },
            ).firstOrNull()
        } catch (e: Exception) {
            Log.w(TAG, "查询 Wi-Fi 网络失败：${e.message}")
            null
        }
    }

    /**
     * 连接时应绑定的 Wi-Fi 网络：若发现时记录了命中网络 [targetHandle]（非 0），
     * 优先在候选网络中按网络句柄匹配（多 Wi-Fi 候选时避免绑到排序首个却到不了 PC 的网络）；
     * 未指定或网络重建/已断开导致 handle 未命中时回退既有候选排序首个。
     */
    fun resolvePreferredNetwork(targetHandle: Long, exclude: Set<Network> = emptySet()): Network? {
        if (targetHandle == 0L) return currentNetwork(exclude)
        return selectPreferredCandidateByHandle(
            candidates = candidateNetworks(exclude),
            targetHandle = targetHandle,
            handleOf = { handleOfNetwork(it) },
        )
    }

    /** 读取 `Network.networkHandle`；异常/Android 桩环境按 0（未指定）处理。 */
    internal fun handleOfNetwork(network: Network): Long = try {
        network.networkHandle
    } catch (_: Throwable) {
        0L
    }

    /**
     * 返回所有可尝试的 Wi-Fi 候选网络（去重）：系统默认 Wi-Fi → 回调上报的在线
     * Wi-Fi → 其余在线网络中的 Wi-Fi，并把含 IPv4 地址的网络排在前面
     * （排序由 [orderWifiCandidates] 统一实现）。
     *
     * 发现广播按候选顺序逐个尝试：多 Wi-Fi 网络（含 VPN 下的底层 Wi-Fi、Wi-Fi
     * Direct 等）或回调时序导致首选网络不对时，仍可在后续候选中发现。
     */
    fun candidateNetworks(exclude: Set<Network> = emptySet()): List<Network> {
        val cm = connectivity ?: return emptyList()
        return try {
            orderWifiCandidates(
                active = cm.activeNetwork,
                fromCallback = wifiNetworks,
                all = cm.allNetworks.toList(),
                exclude = exclude,
                hasIpv4 = { hasIpv4(cm, it) },
                isWifi = { isWifi(cm, it) },
            )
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
