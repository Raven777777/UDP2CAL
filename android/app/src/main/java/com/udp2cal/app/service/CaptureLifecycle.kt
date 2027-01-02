package com.udp2cal.app.service

import android.content.Context
import android.net.Network
import android.net.wifi.WifiManager
import android.os.PowerManager
import android.util.Log
import androidx.annotation.StringRes
import com.udp2cal.app.DiscoveryManager
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.Udp2CalProtocol
import com.udp2cal.app.UdpSender
import com.udp2cal.app.WifiNetworkBinder
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExecutorCoroutineDispatcher
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.coroutineContext
import kotlin.coroutines.cancellation.CancellationException

/** Wi-Fi 恢复决策结果（纯逻辑） */
internal enum class WifiAction { NONE, RESTART, PARK_WAIT }

/** Wi-Fi 恢复期连接失败后的处理决定（纯逻辑） */
internal sealed class RecoveryFailure {
    /** 网络集合刚发生新的 onAvailable 变化：立即重建一次 */
    object RetryImmediately : RecoveryFailure()

    /** 无可用网络：挂起等待下一次 Wi-Fi 回调 */
    object ParkWait : RecoveryFailure()

    /** 退避等待 [delayMs] 后再试（500ms 起指数增长，封顶 5s） */
    data class RetryAfter(val delayMs: Long) : RecoveryFailure()
}

/**
 * Wi-Fi 断连/恢复状态机（纯状态，便于表驱动/顺序 JVM 单测）。
 *
 * 与旧的一次性 `wifiReconnectPending` 标志不同：
 * * 丢失的网络进入 [lostNetworks]，选择网络时必须排除它（避免回调时序
 *   让 `currentNetwork()` 仍返回刚丢失的网络而立刻绑回死网络）；
 * * `recoveryActive` 只有在真正绑定到一张非丢失的 Wi-Fi 后才清除；
 * * 恢复期间再次 `onAvailable`/`onLost`（A 断→B 就绪、B 又断→C 就绪、
 *   重启排队期间事件）都不会丢失，决策基于当前可用集合。
 */
internal class WifiRecoveryState {
    var hasSession: Boolean = false; private set
    var bound: Boolean = false; private set
    var sessionNetwork: Any? = null; private set
    var recoveryActive: Boolean = false; private set
    var waitingForWifi: Boolean = false; private set
    var lastLossSwitched: Boolean = false; private set
    /** 会话因默认路由不安全（蜂窝/无法确认）而挂起等待安全网络 */
    private var unsafeDefaultParked = false
    private val lost = mutableSetOf<Any>()
    val lostNetworks: Set<Any> get() = lost.toSet()

    /** 当前已绑定且未绑定任何网络：走系统默认路由的会话（回退默认路由/无 Wi-Fi） */
    fun isUnboundSession(): Boolean = hasSession && bound && sessionNetwork == null

    /**
     * 等待安全默认路由唤醒：未绑定会话因不安全默认路由 park 后，即使中途因
     * Wi-Fi 回调误入 `recoveryActive` 的等待态（如重试期间 onLost 触发
     * `markWaiting`），只要仍标记 `unsafeDefaultParked` 且处于等待，安全默认
     * 路由恢复即应唤醒；[beginConnectAttempt] 会清掉默认路由会话的 Wi-Fi 恢复态。
     */
    fun isWaitingSafeDefaultRoute(): Boolean =
        hasSession && waitingForWifi && unsafeDefaultParked

    /** 安全默认路由唤醒后的连接尝试中（重试失败且路由仍不安全时可重新挂起） */
    fun isUnsafeDefaultAttempt(): Boolean =
        hasSession && unsafeDefaultParked && !waitingForWifi && !recoveryActive

    /** 每次 onAvailable 回调递增：只有连接尝试期间出现的新回调才允许立即重建 */
    var availableEventGen: Long = 0L; private set
    private var attemptAvailableGen: Long = 0L

    /** 恢复期连续连接失败次数（用于指数退避，连接成功后归零） */
    var recoveryFailureCount: Int = 0; private set

    fun beginSessionIntent() {
        hasSession = true
        bound = false
        sessionNetwork = null
        recoveryActive = false
        waitingForWifi = false
        lastLossSwitched = false
        unsafeDefaultParked = false
        availableEventGen = 0L
        attemptAvailableGen = 0L
        recoveryFailureCount = 0
        lost.clear()
    }

    fun endSession() {
        hasSession = false
        bound = false
        sessionNetwork = null
        recoveryActive = false
        waitingForWifi = false
        lastLossSwitched = false
        unsafeDefaultParked = false
        availableEventGen = 0L
        attemptAvailableGen = 0L
        recoveryFailureCount = 0
        lost.clear()
    }

    /**
     * 开始一次连接尝试（保留恢复期丢失集合，直到 onConnected 成功才清空）。
     * 注意 `unsafeDefaultParked` 故意保留到 onConnected/endSession：从「等待安全
     * 默认路由」唤醒后的重试若因路由又变不安全而失败，需要据此重新挂起而非终态失败。
     * 若本会话仍在「不安全默认路由」标记期内，它是未绑定默认路由会话：清掉可能
     * 混入的 Wi-Fi 恢复态/丢失集合，避免安全默认路由唤醒后的重试被 `onConnected(null)`
     * 的恢复期校验拒绝。
     */
    fun beginConnectAttempt() {
        bound = false
        sessionNetwork = null
        waitingForWifi = false
        attemptAvailableGen = availableEventGen
        if (unsafeDefaultParked) {
            recoveryActive = false
            recoveryFailureCount = 0
            lost.clear()
        }
    }

    /**
     * 连接成功后的绑定确认：
     * * 正常会话：记录实际绑定的网络（null 表示未绑定默认路由会话：无 Wi-Fi，
     *   或 Wi-Fi 绑定失败后回退默认路由——此时 Wi-Fi 回调与之无关）；
     * * 恢复期：必须绑定到非 null 且不在丢失集合中的网络，否则拒绝（调用方关闭 socket）。
     */
    fun onConnected(boundNetwork: Any?): Boolean {
        if (!hasSession) return false
        if (recoveryActive && (boundNetwork == null || boundNetwork in lost)) return false
        bound = true
        sessionNetwork = boundNetwork
        recoveryActive = false
        waitingForWifi = false
        lastLossSwitched = false
        unsafeDefaultParked = false
        recoveryFailureCount = 0
        lost.clear()
        return true
    }

    /**
     * 未绑定默认路由会话（sessionNetwork == null）的默认路由切到蜂窝/无法确认：
     * 关闭当前连接并挂起等待安全默认路由。不把事件塞进 lost（那是 Wi-Fi 网络
     * token 集合，会污染 excludedNetworks/recoveringLostWifi 语义）。
     * 仅当 `hasSession && bound && sessionNetwork == null && !waitingForWifi` 生效。
     */
    fun markDefaultRouteUnsafe(): Boolean {
        if (!hasSession || !bound || sessionNetwork != null || waitingForWifi) return false
        bound = false
        sessionNetwork = null
        waitingForWifi = true
        recoveryActive = false
        lastLossSwitched = false
        unsafeDefaultParked = true
        lost.clear()
        return true
    }

    fun isRecoveringConnectFailure(): Boolean = hasSession && recoveryActive

    /**
     * 恢复期连接失败后的决策（纯逻辑）：
     * * 无可用网络 → 挂起等待回调；
     * * 本次尝试期间收到过新的 onAvailable 回调（网络集合发生变化）→ 立即重建一次；
     * * 否则进入指数退避（500ms 起，封顶 5s），避免持续失败时热循环占满 CPU/耗电。
     */
    fun onRecoveryConnectFailure(
        isAvailable: Boolean,
        baseBackoffMs: Long = 500L,
        maxBackoffMs: Long = 5_000L,
    ): RecoveryFailure {
        if (!isAvailable) {
            recoveryFailureCount = 0
            return RecoveryFailure.ParkWait
        }
        if (availableEventGen != attemptAvailableGen) {
            recoveryFailureCount = 0
            return RecoveryFailure.RetryImmediately
        }
        recoveryFailureCount++
        val shift = (recoveryFailureCount - 1).coerceAtMost(20)
        val delay = (baseBackoffMs shl shift).coerceAtMost(maxBackoffMs)
        return RecoveryFailure.RetryAfter(delay)
    }

    /**
     * Wi-Fi 丢失。`isAvailable(lostSet)` 必须**排除 lostSet** 判断还有没有可用 Wi-Fi。
     * 返回 RESTART（有别的 Wi-Fi 立即重建）或 PARK_WAIT（无可用 Wi-Fi，挂起等待）。
     */
    fun markLost(network: Any, isAvailable: (Set<Any>) -> Boolean): WifiAction {
        if (!hasSession) return WifiAction.NONE
        if (!recoveryActive && bound) {
            val current = sessionNetwork
            // 默认路由/无 Wi-Fi 会话与 Wi-Fi 回调无关；其他网络的丢失也无关。
            if (current == null || current != network) return WifiAction.NONE
        }
        if (waitingForWifi) {
            lost.add(network)
            return WifiAction.NONE
        }
        lost.add(network)
        recoveryActive = true
        bound = false
        sessionNetwork = null
        recoveryFailureCount = 0
        val other = isAvailable(lost.toSet())
        lastLossSwitched = other
        return if (other) WifiAction.RESTART else WifiAction.PARK_WAIT
    }

    /**
     * Wi-Fi 可用。不再只看一次性 pending 标志：
     * * 挂起等待/恢复中：有可用 Wi-Fi 就返回 RESTART；
     * * 已绑定且链路健康（sender 未关闭、仍绑定同一网络）：忽略重复回调；
     * * 已绑定但 sender 已关闭/绑定失效：需要重建。
     * [linkHealthy] 由调用方根据 sender 状态计算（避免仅凭 ACK 时序在首次
     * ACK 前误重启健康会话）。
     */
    fun onAvailable(
        network: Any,
        linkHealthy: Boolean,
        isAvailable: (Set<Any>) -> Boolean,
    ): WifiAction {
        lost.remove(network)
        if (!hasSession) return WifiAction.NONE
        availableEventGen++
        if (recoveryActive || waitingForWifi) {
            if (isAvailable(lost.toSet())) {
                recoveryFailureCount = 0
                return WifiAction.RESTART
            }
            return WifiAction.NONE
        }
        if (!bound) return WifiAction.NONE
        if (linkHealthy) return WifiAction.NONE
        return if (isAvailable(lost.toSet())) {
            recoveryFailureCount = 0
            WifiAction.RESTART
        } else {
            recoveryActive = true
            bound = false
            sessionNetwork = null
            lastLossSwitched = false
            WifiAction.PARK_WAIT
        }
    }

    fun markWaiting() {
        bound = false
        sessionNetwork = null
        recoveryActive = true
        waitingForWifi = true
        // 已进入等待态（无网络可重连）：不得再沿用「网络已切换（重连中）」文案
        lastLossSwitched = false
    }
}

/** 可释放的持有锁句柄（WakeLock / WifiLock 的测试可注入抽象） */
internal interface LifecycleLock {
    val isHeld: Boolean
    fun release()
}

/**
 * 采集生命周期依赖的平台桥：测试可注入，不触碰 Android Service / ConnectivityManager。
 *
 * Wi-Fi 可用性用 `Set<Any>` 传递，生产实现过滤出 [Network] 交给 WifiNetworkBinder；
 * 状态机的 lost 集合本来就以 `Any` 为 token，测试可直接用字符串 token。
 */
internal interface LifecycleBridge {
    val appContext: Context?
    fun acquireWakeLock(): LifecycleLock?
    fun acquireWifiLock(): LifecycleLock?
    fun finishSession(token: Long)
    fun isWifiAvailable(exclude: Set<Any>): Boolean
    fun deviceId(): ByteArray
    /** 当前默认路由是否为蜂窝/无法确认安全（fail-closed） */
    fun isDefaultRouteUnsafe(): Boolean
}

/** 未绑定默认路由会话在默认路由不安全时是否必须中止当前 CONNECT/采集 */
internal fun evaluateUnboundSessionUnsafe(
    unsafeRoute: Boolean,
    hasNewCapture: Boolean,
    isUnboundSession: Boolean,
): Boolean = unsafeRoute && hasNewCapture && isUnboundSession

/** 测试可注入的会话体：由 [CaptureLifecycle.doStartCapture] 在真实 captureJob/finally 内执行 */
internal fun interface SessionRunner {
    suspend fun run(lifecycle: CaptureLifecycle, params: CaptureLifecycle.CaptureParams)
}

private class ServiceLifecycleBridge(private val service: CaptureService) : LifecycleBridge {
    override val appContext: Context? get() = service.applicationContext

    override fun acquireWakeLock(): LifecycleLock? = try {
        val pm = service.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return null
        val lock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "UDP2CAL:Capture")
        try { lock.acquire() } catch (_: Exception) {}
        object : LifecycleLock {
            override val isHeld: Boolean get() = try { lock.isHeld } catch (_: Exception) { false }
            override fun release() {
                try { if (lock.isHeld) lock.release() } catch (_: Exception) {}
            }
        }
    } catch (_: Exception) {
        null
    }

    override fun acquireWifiLock(): LifecycleLock? {
        val wm = service.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            ?: return null
        val lock = wm.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "UDP2CAL:Wifi")
            ?: return null
        lock.setReferenceCounted(false)
        lock.acquire()
        return object : LifecycleLock {
            override val isHeld: Boolean
                get() = try { lock.isHeld } catch (_: Exception) { false }
            override fun release() {
                try { lock.release() } catch (_: Exception) {}
            }
        }
    }

    override fun finishSession(token: Long) = service.finishSession(token)

    override fun isWifiAvailable(exclude: Set<Any>): Boolean =
        WifiNetworkBinder.currentNetwork(
            exclude = exclude.filterIsInstance<Network>().toSet()
        ) != null

    override fun deviceId(): ByteArray = DiscoveryManager.getOrCreateDeviceId()

    override fun isDefaultRouteUnsafe(): Boolean = WifiNetworkBinder.isCellularDefault()
}

/**
 * 采集会话生命周期：安装/拆除链路、Wi-Fi 断连重连、重启排队。
 *
 * 这里只保留**跨链路共享**的状态（任务槽、UdpSender、重启参数、Wi-Fi 恢复状态机）；
 * 正向与反向各自的运行时状态分别封装在 [ForwardLink] / [ReverseLink] 中。
 *
 * 前台通知与 `stopSelf` 由 [CaptureService] 统一负责，本类只回报会话状态：
 * 自然结束调用 `finishSession(token)`，链路硬失败同样由 finally 收尾后回报。
 *
 * 线程/协程模型（规范第七、八章）：
 * ```
 * 采集协程（AudioRecord 阻塞读 480 采样 → Opus 10 ms → RTP → 主 socket）
 * 控制协程（每秒 CONNECT，200 ms 轮询 ACK 新鲜度）
 * 反向接收协程（reverse socket 阻塞 receive → 校验 → 抖动缓冲）
 * 反向播放协程（AudioTrack 播放头拉取 → 解码/PLC → 阻塞写）
 * ```
 * 音频路径上**没有**应用层 PCM 队列、没有 `soTimeout` 驱动、没有 PLC 定时器。
 */
internal class CaptureLifecycle(
    service: CaptureService?,
    private val scope: CoroutineScope,
    private val status: StatusBus,
    private val bridge: LifecycleBridge = ServiceLifecycleBridge(
        requireNotNull(service) { "service 必填（除非注入 bridge）" }
    ),
    private val sessionRunner: SessionRunner? = null,
    private val recoveryBaseBackoffMs: Long = 500L,
    private val logInfo: (String) -> Unit = { Log.i(SERVICE_TAG, it) },
    private val logWarn: (String, Throwable?) -> Unit = { msg, t ->
        if (t != null) Log.w(SERVICE_TAG, msg, t) else Log.w(SERVICE_TAG, msg)
    },
    private val logError: (String, Throwable?) -> Unit = { msg, t ->
        if (t != null) Log.e(SERVICE_TAG, msg, t) else Log.e(SERVICE_TAG, msg)
    },
) : ForwardLink.Host {

    internal data class CaptureParams(
        val targetIp: String,
        val targetPort: Int,
        val testTone: Boolean,
        val sessionToken: Long = 0L,
    )

    private val lifecycleLock = Any()
    @Volatile private var captureJob: Job? = null
    @Volatile private var controlJob: Job? = null
    /** 会话代次（lifecycleLock 保护）：每次 doStartCapture 递增，用于识别旧控制环的迟到收尾 */
    private var sessionGeneration = 0L

    /**
     * 收尾时 join 超时、引用已从任务槽清掉的协程。
     *
     * 它们仍可能在原生调用里（如控制协程的 jitter.reset()）；服务停机必须
     * 能 join 到，否则 closeNative 会与它们竞争同一块 Rust 内存。
     */
    private val lingeringJobs = CopyOnWriteArrayList<Job>()
    @Volatile private var activeForward: ForwardLink? = null
    @Volatile private var udpSender: UdpSender? = null

    private var pendingRestart: CaptureParams? = null
    private var pendingRestartIsExplicit = false

    /** 当前会话的采集参数（重启时复用；码率以 Prefs 为准，见 requestLinkRestart） */
    @Volatile private var activeParams: CaptureParams? = null

    /** 主线程置位、IO 协程读取，必须 volatile */
    @Volatile private var hasNewCapture = false

    /** Wi-Fi 断连/恢复状态机（读写均在 lifecycleLock 内） */
    private val wifiState = WifiRecoveryState()

    /** 已因参数变化投递重启，避免 100 ms 检查重复触发 */
    @Volatile private var restartPending = false

    /**
     * 本次 captureJob 是否由用户停止（stopCapture 且会话仍在运行）触发。
     * finally 据此落清空错误的终态；真实失败（host.fail/onCaptureStalled/异常）
     * 保留 errorRes，不因收尾被抹掉。
     */
    @Volatile private var userStopRequested = false

    /**
     * 显式中止（[abortSessionWithError]）要保留到 captureJob finally 的终端错误；
     * 0 表示无。在 lifecycleLock 内读写，由 finally 原子消费并写入终态。
     */
    @Volatile private var terminalErrorRes = 0
    @Volatile private var terminalErrorArgs: List<Any> = emptyList()

    /** 恢复期连接失败后的退避重试任务；代次用于丢弃已被新事件/停止取代的定时任务 */
    private var recoveryRetryJob: Job? = null
    private var recoveryRetryGen = 0L

    /** Wi-Fi 低延迟锁：采集期间阻止网卡进入省电聚合 */
    private var wifiLock: LifecycleLock? = null

    // ── 音频热循环专用线程 ──
    // 协程跑在 Dispatchers.IO 上时，delay/yield 之后可能被换到另一个池线程：
    // setThreadPriority 设在“当时的线程”上不稳定，还会把 URGENT_AUDIO 留给
    // 后续复用该线程的任务。三个单线程执行器让热循环从首次 dispatch 到退出
    // 都钉在同一线程，优先级在线程体里设置一次即全程有效。
    // 执行器随服务创建，跨重启复用；停机时统一 close。
    private val micDispatcher = singleThreadDispatcher("udp2cal-mic")
    private val reverseRxDispatcher = singleThreadDispatcher("udp2cal-rx")
    private val reversePlayDispatcher = singleThreadDispatcher("udp2cal-play")

    /**
     * 阻塞唤醒/停止动作专用线程：`AudioRecord.stop()`、`UdpSender.close()`、
     * `reverse.stop()` 可能卡在 HAL/JNI 锁上，不能占用主线程（ANR）。
     * 任务串行执行，顺序：stopRecord → closeSender → stopReverse。
     */
    private val stopExecutor: Executor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "udp2cal-stop").apply { isDaemon = true }
    }

    private val reverse = ReverseLink(
        context = bridge.appContext,
        status = status,
        scope = scope,
        rxDispatcher = reverseRxDispatcher,
        playDispatcher = reversePlayDispatcher,
    )

    // ══════════════════════════════════════════════════════════
    // 会话启停
    // ══════════════════════════════════════════════════════════

    fun startCapture(
        targetIp: String,
        targetPort: Int,
        testTone: Boolean = false,
        sessionToken: Long = 0L,
    ) {
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        synchronized(lifecycleLock) {
            val params = CaptureParams(targetIp, targetPort, testTone, sessionToken)
            cancelRecoveryRetryLocked()
            val old = captureJob
            if (old != null) {
                // 旧任务可能仍在拆除对象（已 cancel 但 finally 没跑完）：先登记
                // 重启，由它自己的 finally 在收尾**完全结束**后再安装新链路。
                // 若在旧 finally 之前直接 doStartCapture，旧任务会关掉新对象。
                pendingRestart = params
                pendingRestartIsExplicit = true
                restartPending = true
                forwardToWake = activeForward
                senderToWake = udpSender
                old.cancel()
            } else {
                pendingRestart = null
                pendingRestartIsExplicit = false
                restartPending = false
                wifiState.beginSessionIntent()
                doStartCapture(params)
            }
        }
        if (forwardToWake != null || senderToWake != null) {
            scheduleStopActions(
                stopExecutor,
                stopRecord = { forwardToWake?.stopRecord() },
                closeSender = { senderToWake?.close() },
            )
        }
    }

    private fun doStartCapture(params: CaptureParams) {
        // 调用方持有 lifecycleLock
        val wakeLock = try {
            bridge.acquireWakeLock()
        } catch (_: Exception) {
            null
        }

        if (wifiLock == null) {
            try {
                val lock = bridge.acquireWifiLock()
                if (lock != null) {
                    wifiLock = lock
                    logInfo("WifiLock 已持有 (FULL_LOW_LATENCY)")
                }
            } catch (e: Exception) {
                logWarn("WifiLock 获取失败（继续运行）", e)
            }
        }

        // 恢复期保留 lost 集合（排除丢失网络），只有 onConnected 成功才清空
        wifiState.beginConnectAttempt()
        hasNewCapture = true
        activeParams = params
        restartPending = false
        userStopRequested = false
        terminalErrorRes = 0
        terminalErrorArgs = emptyList()

        val forward: ForwardLink? = if (sessionRunner == null) {
            ForwardLink(
                context = requireNotNull(bridge.appContext) { "production session requires Context" },
                status = status,
                dispatcher = micDispatcher,
                host = this,
            )
        } else {
            null
        }
        activeForward = forward
        val sessionToken = params.sessionToken
        val sessionGen = ++sessionGeneration

        // ATOMIC：launch 后立刻 stopCapture 也不会在“未启动”状态被取消，
        // 否则协程体（含 finally 拆除）永远不跑，captureJob 会永久占位。
        captureJob = scope.launch(start = CoroutineStart.ATOMIC) {
            try {
                // 显式中止可能先于 ATOMIC 启动体执行并已写入终态：不得再用启动态
                // 覆盖 isRunning/errorRes（界面瞬态闪回运行中）；直接交 finally 落
                // 终止错误（terminalErrorRes 由 abortSessionWithError 锁内写入且 volatile）。
                if (terminalErrorRes != 0) return@launch
                status.update {
                    it.copy(
                        isRunning = true,
                        connected = false,
                        reverseAudio = false,
                        bitrateKbps = 0f,
                        errorRes = 0,
                        errorArgs = emptyList(),
                        fatal = false,
                    )
                }
                // 被 stop 取消时尽早失败，finally 仍会执行完整拆除
                ensureActive()
                val runner = sessionRunner
                if (runner != null) {
                    // 测试可注入会话体：复用同一套 captureJob/finally 状态迁移
                    runner.run(this@CaptureLifecycle, params)
                    return@launch
                }
                val realForward = requireNotNull(forward) { "真实会话缺少 ForwardLink" }
                // ── 网络层 ──
                val sender = UdpSender(
                    params.targetIp,
                    params.targetPort,
                    excludedNetworks = {
                        synchronized(lifecycleLock) {
                            wifiState.lostNetworks.filterIsInstance<Network>().toSet()
                        }
                    },
                )
                if (!sender.connect()) {
                    // 连接失败时 socket 可能已创建：必须显式关闭，否则句柄泄漏
                    sender.close()
                    val recovering = synchronized(lifecycleLock) {
                        wifiState.isRecoveringConnectFailure()
                    }
                    if (recovering) {
                        // Wi-Fi 恢复期连接失败（目标网络又断了/尚未就绪）：
                        // 不杀会话，有可用网络就排队重建，否则挂起等待。
                        handleRecoveryConnectFailure()
                        return@launch
                    }
                    // 从「等待安全默认路由」唤醒后的重试再次失败（默认路由又切到
                    // 蜂窝/无法确认）：不结束会话，重新挂起等待安全网络。
                    val unsafeAttempt = synchronized(lifecycleLock) {
                        wifiState.isUnsafeDefaultAttempt()
                    }
                    if (unsafeAttempt && isDefaultRouteUnsafeSafe()) {
                        var parked = false
                        var forwardToWake: ForwardLink? = null
                        var senderToWake: UdpSender? = null
                        synchronized(lifecycleLock) {
                            if (hasNewCapture && wifiState.onConnected(null)) {
                                parked = parkUnsafeDefaultLocked { f, s ->
                                    forwardToWake = f
                                    senderToWake = s
                                }
                            }
                        }
                        if (parked) {
                            scheduleStopActions(
                                stopExecutor,
                                stopRecord = { forwardToWake?.stopRecord() },
                                closeSender = { senderToWake?.close() },
                            )
                            return@launch
                        }
                    }
                    fail(R.string.error_network_connect)
                    return@launch
                }

                // 校验绑定：恢复期必须绑定到非丢失的新 Wi-Fi；与状态更新同锁。
                val stillActive = coroutineContext.isActive
                // connect 成功后、发布/启动采集前复核默认路由：未绑定 Wi-Fi 的回退会话
                // 若在 connect 期间默认路由切到蜂窝/无法确认，不得开始发包/录音。
                if (sender.boundNetwork == null && isDefaultRouteUnsafeSafe()) {
                    var parked = false
                    var acceptedUnsafe = false
                    var forwardToWake: ForwardLink? = null
                    var senderToWake: UdpSender? = null
                    synchronized(lifecycleLock) {
                        if (hasNewCapture && wifiState.onConnected(null)) {
                            acceptedUnsafe = true
                            if (udpSender == null) udpSender = sender
                            cancelRecoveryRetryLocked()
                            parked = parkUnsafeDefaultLocked { f, s ->
                                forwardToWake = f
                                senderToWake = s
                            }
                        }
                    }
                    if (parked) {
                        scheduleStopActions(
                            stopExecutor,
                            stopRecord = { forwardToWake?.stopRecord() },
                            closeSender = { senderToWake?.close() },
                        )
                        return@launch
                    }
                    sender.close()
                    if (!acceptedUnsafe && stillActive) handleRecoveryConnectFailure()
                    return@launch
                }
                val accepted = stillActive &&
                    acceptConnection(sender.boundNetwork, sender)
                if (!accepted) {
                    sender.close()
                    if (stillActive) handleRecoveryConnectFailure()
                    return@launch
                }

                // ── 正向编码器（固定 48 kHz / 10 ms / 单声道）──
                val cfg = realForward.prepare() ?: return@launch
                // 音源/路由/AEC 都用 prepare() 的同一快照，避免连接期间切
                // 音乐↔语音时 AudioRecord 与 voiceMode 来自两个不同时刻。
                val voiceMode = cfg.voiceMode()

                // ── 反向链路：解码器 + 接收协程（PC→Phone，立体声）──
                reverse.startSession(sender)
                val deviceId = bridge.deviceId()
                status.update {
                    it.copy(
                        isRunning = true,
                        sampleRateHz = Udp2CalProtocol.OPUS_SAMPLE_RATE,
                        bitrateTargetKbps = cfg.bitrateKbps,
                        vbrMode = cfg.vbrMode(),
                        // 状态卡片的「带宽」一行读的就是这个字段；以前从没赋过值，
                        // 于是永远渲染成 "—"，看起来像"改了带宽没反应"
                        opusBandwidth = cfg.bandwidth,
                        mode = if (voiceMode) CaptureMode.VOICE else CaptureMode.FULLBAND,
                        connected = false,
                        reverseAudio = false,
                        deviceId = Udp2CalProtocol.deviceIdToString(deviceId),
                    )
                }

                // ── 控制协程 ──
                controlJob = launch {
                    guardedLoop(
                        onError = { e ->
                            // 控制面异常不能崩进程：记录 + 受控重建采集链路
                            logError("控制循环异常，请求重建采集链路", e)
                            status.update {
                                it.copy(
                                    connected = false,
                                    reverseAudio = false,
                                    errorRes = R.string.error_unknown,
                                    errorArgs = emptyList(),
                                )
                            }
                            requestLinkRestart()
                        },
                    ) {
                        ControlLoop(
                            sender = sender,
                            status = status,
                            reverse = reverse,
                            isWifiAwaitingReconnect = {
                                synchronized(lifecycleLock) {
                                    wifiState.recoveryActive || wifiState.waitingForWifi
                                }
                            },
                            isCurrentSession = {
                                synchronized(lifecycleLock) { sessionGeneration == sessionGen }
                            },
                            isUnboundSessionUnsafe = {
                                // 锁外探测 binder，再持锁查状态：锁序无环且不持锁做慢调用
                                evaluateUnboundSessionUnsafe(
                                    unsafeRoute = isDefaultRouteUnsafeSafe(),
                                    hasNewCapture = hasNewCapture,
                                    isUnboundSession = synchronized(lifecycleLock) {
                                        wifiState.isUnboundSession()
                                    },
                                )
                            },
                            onUnboundSessionUnsafe = { handleDefaultRouteChanged() },
                        ).run()
                    }
                }

                // 采集热循环钉到专用线程（见 micDispatcher）
                realForward.run(sender, cfg)
            } catch (_: CancellationException) {
            } catch (e: Exception) {
                // 内部异常文本不直接当 UI 文案：日志保留细节，界面显示可翻译的通用错误
                logError("采集异常", e)
                synchronized(lifecycleLock) {
                    hasNewCapture = false
                    wifiState.endSession()
                }
                status.update {
                    it.copy(
                        isRunning = false,
                        connected = false,
                        reverseAudio = false,
                        bitrateKbps = 0f,
                        errorRes = R.string.error_unknown,
                        errorArgs = emptyList(),
                    )
                }
            } finally {
                // 控制协程可能在 NonCancellable 里调用 jitter.reset()；必须确认它
                // 退出后才能 closeNative，否则原生堆已释放而它还在调用
                // （use-after-free）。HAL 卡住时不能无限等：超时后保留引用，
                // 服务停机前再 join。
                val ctrl = controlJob
                controlJob = null
                withContext(NonCancellable) {
                    val joined = withTimeoutOrNull(2000) {
                        ctrl?.cancelAndJoin()
                        true
                    } ?: false
                    if (!joined) {
                        ctrl?.let { lingeringJobs.add(it) }
                        logWarn("控制协程 2 s 内未退出，继续收尾", null)
                    }
                }
                reverse.stopAndJoin()
                forward?.teardown()
                try { udpSender?.close() } catch (_: Exception) {}
                udpSender = null
                reverse.teardownSession()
                try {
                    if (wakeLock?.isHeld == true) wakeLock.release()
                } catch (_: Exception) {}

                // 硬件初始化硬故障时不得无限重启。
                val fatal = status.value.fatal
                if (fatal) logError("硬件初始化硬故障，禁止自动重试", null)

                var ended = false
                synchronized(lifecycleLock) {
                    captureJob = null
                    activeForward = null
                    if (fatal && !pendingRestartIsExplicit) {
                        // 硬件硬故障不自动重试，但不能丢弃用户刚明确请求的新会话。
                        pendingRestart = null
                        restartPending = false
                    }
                    val rawRestart = pendingRestart
                    val explicit = pendingRestartIsExplicit
                    // 非显式重启只在会话仍有效时消费：fail()/onCaptureStalled() 已把
                    // hasNewCapture 置 false 并清掉非显式 pendingRestart，这里再兜底
                    // 防止竞态下已失败的会话被排队重启悄悄拉起并清掉错误提示。
                    val restart = if (rawRestart != null && (hasNewCapture || explicit)) rawRestart else null
                    pendingRestart = null
                    pendingRestartIsExplicit = false
                    if (restart != null) {
                        restartPending = false
                        cancelRecoveryRetryLocked()
                        if (explicit) wifiState.beginSessionIntent()
                        // 对象已全部拆除，此时才安装下一条链路（持锁，与 startCapture 互斥）
                        doStartCapture(restart)
                    } else if (wifiState.waitingForWifi && hasNewCapture && !fatal) {
                        // 等待 Wi-Fi 恢复/安全默认路由：保留会话意图与 activeParams、释放 Wi-Fi
                        // 低延迟锁；暂停采集（AudioRecord/socket 已拆除），回调到达后再重建。
                        // 恢复期连接失败的退避重试任务保持存活（由它或下一次 onAvailable 唤醒）。
                        restartPending = false
                        // 暂停期间无实时码率：清掉上一个采样窗口的码率/反向统计，保留 isRunning 与错误提示
                        status.update {
                            it.copy(
                                bitrateKbps = 0f,
                                reverseBitrateKbps = 0f,
                                reverseJitter = "",
                            )
                        }
                        try { wifiLock?.release() } catch (_: Exception) {}
                        wifiLock = null
                    } else {
                        // 会话真正结束（失败/读失败/停采集/无网络等待溢出）：归还锁并结束。
                        ended = true
                        restartPending = false
                        cancelRecoveryRetryLocked()
                        hasNewCapture = false
                        activeParams = null
                        wifiState.endSession()
                        val terminalRes = terminalErrorRes
                        val terminalArgs = terminalErrorArgs
                        terminalErrorRes = 0
                        terminalErrorArgs = emptyList()
                        try { wifiLock?.release() } catch (_: Exception) {}
                        wifiLock = null
                        status.update {
                            when {
                                // 显式中止（如前台启动失败回滚）：保留终止错误，不被用户停止路径清 0
                                terminalRes != 0 -> it.copy(
                                    isRunning = false,
                                    connected = false,
                                    reverseAudio = false,
                                    bitrateKbps = 0f,
                                    reverseBitrateKbps = 0f,
                                    reverseJitter = "",
                                    errorRes = terminalRes,
                                    errorArgs = terminalArgs,
                                )
                                userStopRequested -> {
                                    // 用户主动停止：与挂起态停止路径一致，清错误与码率统计
                                    it.afterSessionStopped()
                                }
                                else -> {
                                    // 失败/读失败/无网络溢出结束：保留 errorRes 提示，但连接态必须复位
                                    it.copy(
                                        isRunning = false,
                                        connected = false,
                                        reverseAudio = false,
                                        bitrateKbps = 0f,
                                        reverseBitrateKbps = 0f,
                                        reverseJitter = "",
                                    )
                                }
                            }
                        }
                    }
                }
                if (ended) {
                    // 前台通知/stopSelf 的 binder 调用移出 lifecycleLock（Service 侧
                    // 用 ForegroundGate 与并发 startForeground 串行化并按 token 防误停）
                    bridge.finishSession(sessionToken)
                }
            }
        }
    }

    /**
     * 连接失败/绑定被拒后的恢复决策（调用方在 captureJob 内，随后 finally 收尾）：
     * * 无可用 Wi-Fi → 挂起等待；
     * * 有可用 Wi-Fi 但尝试期间出现了新的 onAvailable → 立即排队重建一次；
     * * 否则退避（500ms 起指数到 5s）后重建：挂起并调度定时重试，避免持续失败热循环。
     */
    internal fun handleRecoveryConnectFailure() {
        synchronized(lifecycleLock) {
            if (!hasNewCapture) return
            if (pendingRestartIsExplicit) return
            val available = wifiAvailableExcludingLocked(wifiState.lostNetworks)
            when (val decision = wifiState.onRecoveryConnectFailure(
                available,
                baseBackoffMs = recoveryBaseBackoffMs,
            )) {
                RecoveryFailure.RetryImmediately -> {
                    cancelRecoveryRetryLocked()
                    val p = activeParams
                    if (p != null) {
                        pendingRestart = p.copy(testTone = Prefs.testToneMode)
                        pendingRestartIsExplicit = false
                        restartPending = true
                    }
                }
                is RecoveryFailure.RetryAfter -> {
                    wifiState.markWaiting()
                    pendingRestart = null
                    pendingRestartIsExplicit = false
                    restartPending = false
                    if (activeParams != null) scheduleRecoveryRetryLocked(decision.delayMs)
                    status.update {
                        it.copy(
                            connected = false,
                            reverseAudio = false,
                            bitrateKbps = 0f,
                            reverseBitrateKbps = 0f,
                            reverseJitter = "",
                            errorRes = wifiErrorResLocked(),
                            errorArgs = emptyList(),
                        )
                    }
                }
                RecoveryFailure.ParkWait -> {
                    cancelRecoveryRetryLocked()
                    wifiState.markWaiting()
                    pendingRestart = null
                    pendingRestartIsExplicit = false
                    restartPending = false
                    status.update {
                        it.copy(
                            connected = false,
                            reverseAudio = false,
                            bitrateKbps = 0f,
                            reverseBitrateKbps = 0f,
                            reverseJitter = "",
                            errorRes = wifiErrorResLocked(),
                            errorArgs = emptyList(),
                        )
                    }
                }
            }
        }
    }

    /** 取消挂起的恢复退避重试（调用方持有 lifecycleLock） */
    private fun cancelRecoveryRetryLocked() {
        recoveryRetryGen++
        recoveryRetryJob?.cancel()
        recoveryRetryJob = null
    }

    /**
     * 调度恢复期连接失败的退避重试（调用方持有 lifecycleLock）。
     * 等待期间会话保持 parked；新的 onAvailable 或停止/新会话会取消并取代本任务。
     */
    private fun scheduleRecoveryRetryLocked(delayMs: Long) {
        recoveryRetryJob?.cancel()
        val gen = ++recoveryRetryGen
        recoveryRetryJob = scope.launch(Dispatchers.IO) {
            var waitMs = delayMs
            while (true) {
                try {
                    delay(waitMs)
                } catch (_: CancellationException) {
                    return@launch
                }
                var done = false
                synchronized(lifecycleLock) {
                    if (gen != recoveryRetryGen || !hasNewCapture || activeParams == null ||
                        pendingRestartIsExplicit || !wifiState.waitingForWifi
                    ) {
                        done = true
                        return@synchronized
                    }
                    if (captureJob != null) {
                        // 旧 captureJob 的 finally 还没收尾：稍后再确认，不能直接放弃重试
                        waitMs = 50L
                        return@synchronized
                    }
                    if (!wifiAvailableExcludingLocked(wifiState.lostNetworks)) {
                        // 仍无可用 Wi-Fi：保持等待，由下一次 onAvailable 回调唤醒
                        done = true
                        return@synchronized
                    }
                    recoveryRetryJob = null
                    val p = activeParams!!
                    wifiState.beginConnectAttempt()
                    // 挂起期间用户可能切换了测试音：重试前从 Prefs 刷新快照
                    doStartCapture(p.copy(testTone = Prefs.testToneMode))
                    done = true
                }
                if (done) return@launch
            }
        }
    }

    /**
     * 停止当前采集会话。
     *
     * @return 因停止而作废的显式重启排队 token（若存在）。该 token 已由
     *   [CaptureService.startCapture] 分配但尚未启动（旧 captureJob 仍在收尾），
     *   调用方需同步取消它，避免前台通知/会话状态永久停留在该 token。
     */
    fun stopCapture(): Long? {
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        var parkedToken: Long? = null
        var parkedStop = false
        var discardedExplicitToken: Long? = null
        var reverseStopGeneration: Long? = null
        var wasRunning = false
        synchronized(lifecycleLock) {
            wasRunning = status.value.isRunning
            if (wasRunning) userStopRequested = true
            val hadSession = hasNewCapture
            if (captureJob == null && hadSession) {
                parkedStop = true
                parkedToken = activeParams?.sessionToken
            }
            if (pendingRestartIsExplicit) {
                discardedExplicitToken = pendingRestart?.sessionToken
            }
            cancelRecoveryRetryLocked()
            pendingRestart = null
            pendingRestartIsExplicit = false
            activeParams = null
            restartPending = false
            hasNewCapture = false
            wifiState.endSession()
            try { wifiLock?.release() } catch (_: Exception) {}
            wifiLock = null
            // 停止动作绑定当前反向会话代次：旧任务 finally 收尾后新会话可能已拉起
            // 播放，排队中的旧 reverse.stop() 不得误停新会话。
            reverseStopGeneration = reverse.currentGeneration()
            // 不在这里把 captureJob 置空：旧任务的 finally 拆除完对象后才清空。
            // 提前置空会让下一次 startCapture 与旧收尾并行，旧 finally 会关掉
            // 新任务的 audioRecord/encoder/udpSender/audioPlayer。
            captureJob?.cancel()
            controlJob?.cancel()
            forwardToWake = activeForward
            senderToWake = udpSender
        }
        // 阻塞在 AudioRecord.read 里的采集线程只有 stop() 能唤醒；阻塞在反向
        // socket receive 的协程只有关闭 socket 能唤醒。全部放到专用停止线程，
        // 避免主线程（用户点停止 / onDestroy）被 HAL/JNI 阻塞导致 ANR。
        val reverseGen = reverseStopGeneration
        scheduleStopActions(
            stopExecutor,
            stopRecord = { forwardToWake?.stopRecord() },
            closeSender = { senderToWake?.close() },
            stopReverse = { reverse.stop(reverseGen) },
        )
        if (wasRunning) {
            // 用户主动停止：与挂起态停止路径一致，立即清除错误/码率/连接态；
            // 旧 captureJob 的 finally 随后也会落同一终态（userStopRequested）。
            status.update { it.afterSessionStopped() }
        } else {
            // 会话已结束（如失败后）：保留错误提示，只复位连接态与码率
            status.update {
                it.copy(
                    connected = false,
                    reverseAudio = false,
                    bitrateKbps = 0f,
                    reverseBitrateKbps = 0f,
                    reverseJitter = "",
                )
            }
        }
        // 挂起等待 Wi-Fi 的会话没有 captureJob 会去走 finally → 直接结束前台会话，
        // 并补齐完整终态（否则 isRunning 永久为 true、errorRes 残留，无法重新开始）。
        if (parkedStop) {
            var finish = false
            synchronized(lifecycleLock) {
                finish = captureJob == null && !hasNewCapture && activeParams == null
                if (finish) status.update { it.afterSessionStopped() }
            }
            if (finish) parkedToken?.let { bridge.finishSession(it) }
        }
        return discardedExplicitToken
    }

    /**
     * 显式中止当前会话并保留终止错误（如前台启动失败回滚）。
     *
     * 与 [stopCapture] 不同：收尾阶段无论是否已有 captureJob，errorRes 都保持为 [id]，
     * 不会被 `userStopRequested` 的 afterSessionStopped 或启动体开头的 errorRes=0 覆盖
     * （最终态由 captureJob finally 落盘，启动体只会在 ATOMIC 启动后再次被 finally 覆盖）。
     *
     * @return 被作废的显式重启排队 token（若存在），调用方需同步撤销其前台会话。
     */
    fun abortSessionWithError(@StringRes id: Int, args: List<Any> = emptyList()): Long? {
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        var parkedToken: Long? = null
        var discardedExplicitToken: Long? = null
        var reverseStopGeneration: Long? = null
        var hasRunningJob = false
        synchronized(lifecycleLock) {
            val wasRunning = status.value.isRunning
            val hadSession = hasNewCapture
            hasRunningJob = captureJob != null
            if (wasRunning || hasRunningJob) userStopRequested = true
            if (captureJob == null && hadSession) {
                parkedToken = activeParams?.sessionToken
            }
            if (pendingRestartIsExplicit) {
                discardedExplicitToken = pendingRestart?.sessionToken
            }
            cancelRecoveryRetryLocked()
            pendingRestart = null
            pendingRestartIsExplicit = false
            activeParams = null
            restartPending = false
            hasNewCapture = false
            wifiState.endSession()
            if (hasRunningJob) {
                // 留给 captureJob finally 在完整拆除后落终态
                terminalErrorRes = id
                terminalErrorArgs = args
            } else {
                // 没有 finally 会消费：终态由下面的 status.update 直接落盘
                terminalErrorRes = 0
                terminalErrorArgs = emptyList()
            }
            try { wifiLock?.release() } catch (_: Exception) {}
            wifiLock = null
            reverseStopGeneration = reverse.currentGeneration()
            captureJob?.cancel()
            controlJob?.cancel()
            forwardToWake = activeForward
            senderToWake = udpSender
        }
        val reverseGen = reverseStopGeneration
        scheduleStopActions(
            stopExecutor,
            stopRecord = { forwardToWake?.stopRecord() },
            closeSender = { senderToWake?.close() },
            stopReverse = { reverse.stop(reverseGen) },
        )
        status.update {
            it.copy(
                isRunning = false,
                connected = false,
                reverseAudio = false,
                bitrateKbps = 0f,
                reverseBitrateKbps = 0f,
                reverseJitter = "",
                errorRes = id,
                errorArgs = args,
            )
        }
        if (parkedToken != null && !hasRunningJob) {
            bridge.finishSession(parkedToken)
        }
        return discardedExplicitToken
    }

    /** onDestroy 用：在 stopCapture 清空任务槽之前取一份待 join 的协程快照 */
    fun sessionJobs(): List<Job> = synchronized(lifecycleLock) {
        // 只清彻底完成的：已取消但仍在 finally/挂起恢复中的 Job 满足
        // isActive == false 而 isCompleted == false，绝不能在这里移除，
        // 否则服务停机会 join 不到它，closeNative 与它的 JNI 调用竞争。
        lingeringJobs.removeAll(lingeringJobs.filter { it.isCompleted })
        buildList {
            controlJob?.let(::add)
            captureJob?.let(::add)
            addAll(reverse.jobs())
            addAll(lingeringJobs)
        }
    }

    /**
     * 服务停机：关闭热循环专用执行器（shutdown 不打断进行中的任务）。
     * 返回停止线程上的收尾任务是否在超时内结束——`reverse.stop()` 会触达
     * 原生 jitter，必须等它结束才允许 closeNative（否则 use-after-free）。
     */
    fun closeThreads(): Boolean {
        runCatching { micDispatcher.close() }
        runCatching { reverseRxDispatcher.close() }
        runCatching { reversePlayDispatcher.close() }
        val exec = stopExecutor as? java.util.concurrent.ExecutorService
            ?: return true
        runCatching { exec.shutdown() }
        return try {
            exec.awaitTermination(500, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    }

    /** 服务停机：归还反向链路的原生句柄（见 ReverseLink.closeNative） */
    fun closeNative() = reverse.closeNative()

    /** 高级设置 → 采集设置：反向（PC→手机）目标水位，运行时立即生效 */
    fun setReverseWaterTargetMs(ms: Int) = reverse.setWaterTarget(ms)

    // ══════════════════════════════════════════════════════════
    // Wi-Fi 网络回调（由 CaptureService 转发）
    // ══════════════════════════════════════════════════════════

    /** 调用方持有 lifecycleLock。排除已知丢失网络后是否还有可用 Wi-Fi。 */
    private fun wifiAvailableExcludingLocked(lost: Set<Any>): Boolean =
        bridge.isWifiAvailable(lost)

    private fun wifiErrorResLocked(): Int =
        if (wifiState.lastLossSwitched) R.string.status_network_switched else R.string.status_wifi_lost

    /** 默认路由是否不安全（fail-closed：桥接查询异常按不安全处理） */
    private fun isDefaultRouteUnsafeSafe(): Boolean = try {
        bridge.isDefaultRouteUnsafe()
    } catch (_: Exception) {
        true
    }

    /**
     * 持锁：把未绑定默认路由会话转入等待安全网络（默认路由切到蜂窝/无法确认）。
     * 仅当状态机判定当前是未绑定会话时生效；不结束会话意图，等待安全路由/Wi-Fi 回调唤醒。
     * 返回 true 表示已 park（调用方负责在锁外派发停止动作）。
     */
    private fun parkUnsafeDefaultLocked(
        onWake: (ForwardLink?, UdpSender?) -> Unit,
    ): Boolean {
        if (!wifiState.markDefaultRouteUnsafe()) return false
        cancelRecoveryRetryLocked()
        onWake(activeForward, udpSender)
        status.update {
            it.copy(
                connected = false,
                reverseAudio = false,
                bitrateKbps = 0f,
                reverseBitrateKbps = 0f,
                reverseJitter = "",
                errorRes = R.string.status_cellular_blocked,
                errorArgs = emptyList(),
            )
        }
        if (!pendingRestartIsExplicit) {
            pendingRestart = null
            pendingRestartIsExplicit = false
            restartPending = false
            captureJob?.cancel()
        }
        return true
    }

    /**
     * 默认路由变化（由 WifiNetworkBinder 默认网络回调或控制环兜底检查触发，任意线程）：
     * * 默认路由不安全且当前是未绑定默认路由会话 → 立即停采/关 socket，挂起等待安全网络；
     * * 默认路由恢复安全且会话正因默认路由不安全挂起 → 重建采集链路。
     * 已绑定 Wi-Fi 的会话不受默认路由变化影响（包被钉在 Wi-Fi socket 上）。
     */
    internal fun handleDefaultRouteChanged() {
        val unsafe = isDefaultRouteUnsafeSafe()
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        var parked = false
        var woke = false
        synchronized(lifecycleLock) {
            if (unsafe) {
                if (hasNewCapture && wifiState.isUnboundSession()) {
                    parked = parkUnsafeDefaultLocked { f, s ->
                        forwardToWake = f
                        senderToWake = s
                    }
                }
            } else if (hasNewCapture && activeParams != null &&
                wifiState.isWaitingSafeDefaultRoute()
            ) {
                woke = requestLinkRestartLocked { f, s ->
                    forwardToWake = f
                    senderToWake = s
                }
            }
        }
        if (parked) {
            logWarn("默认路由已切换到蜂窝/无法确认网络，暂停未绑定会话并等待安全网络", null)
        } else if (woke) {
            logInfo("默认路由已恢复安全，重建采集链路")
        }
        if (forwardToWake != null || senderToWake != null) {
            scheduleStopActions(
                stopExecutor,
                stopRecord = { forwardToWake?.stopRecord() },
                closeSender = { senderToWake?.close() },
            )
        }
    }

    /**
     * 校验绑定：恢复期必须绑定到非丢失的新 Wi-Fi；与状态更新同锁。
     * 测试会话体可通过它模拟连接成功（[sender] 为 null 时不写 udpSender）。
     */
    internal fun acceptConnection(boundNetwork: Any?, sender: UdpSender?): Boolean {
        var accepted = false
        synchronized(lifecycleLock) {
            if (hasNewCapture) {
                accepted = wifiState.onConnected(boundNetwork)
                if (accepted) {
                    if (sender != null) udpSender = sender
                    cancelRecoveryRetryLocked()
                }
            }
        }
        return accepted
    }

    /**
     * Wi-Fi 恢复：不再依赖一次性 pending 标志。只要处于恢复/等待态、或 sender
     * 已关闭/绑定失效，且有可用 Wi-Fi 就重建；健康会话的重复 onAvailable 被忽略。
     * 回调线程不是主线程，restart 自带生命周期锁，可直接调用。
     *
     * 决定重启、写 pendingRestart、取消 captureJob 与取消恢复定时器都在**同一个**
     * lifecycleLock 临界区内完成：避免旧 captureJob 的 finally 在锁释放后先收尾成
     * parked、而重启只挂起在 pendingRestart 上无人消费（会话永久卡死）。
     */
    fun onWifiAvailable(network: Network) = handleWifiAvailable(network)

    internal fun handleWifiAvailable(network: Any) {
        var needRestart = false
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        var parkNow = false
        synchronized(lifecycleLock) {
            val sender = udpSender
            val linkHealthy = sender != null && !sender.isClosed &&
                sender.boundNetwork == wifiState.sessionNetwork
            val action = wifiState.onAvailable(
                network,
                linkHealthy,
                isAvailable = { lost -> wifiAvailableExcludingLocked(lost) },
            )
            if (action == WifiAction.RESTART && hasNewCapture && activeParams != null) {
                when {
                    captureJob == null -> {
                        // 挂起等待 Wi-Fi 或旧 finally 已收尾：锁内直接重建
                        needRestart = requestLinkRestartLocked { f, s ->
                            forwardToWake = f
                            senderToWake = s
                        }
                    }
                    wifiState.waitingForWifi || wifiState.bound || !wifiState.recoveryActive -> {
                        needRestart = requestLinkRestartLocked { f, s ->
                            forwardToWake = f
                            senderToWake = s
                        }
                    }
                    // 否则：恢复期连接/重启已在途，connect 失败后会重新检查可用网络
                }
            } else if (action == WifiAction.PARK_WAIT && hasNewCapture && activeParams != null) {
                // 已绑定但 sender 已失效且当前无可用 Wi-Fi：与 onWifiLost 一样进入等待
                cancelRecoveryRetryLocked()
                wifiState.markWaiting()
                parkNow = true
                forwardToWake = activeForward
                senderToWake = udpSender
                status.update {
                    it.copy(
                        connected = false,
                        reverseAudio = false,
                        bitrateKbps = 0f,
                        reverseBitrateKbps = 0f,
                        reverseJitter = "",
                        errorRes = wifiErrorResLocked(),
                        errorArgs = emptyList(),
                    )
                }
                if (captureJob != null && !pendingRestartIsExplicit) {
                    pendingRestart = null
                    pendingRestartIsExplicit = false
                    restartPending = false
                    captureJob?.cancel()
                }
            }
        }
        if ((parkNow || needRestart) && (forwardToWake != null || senderToWake != null)) {
            scheduleStopActions(
                stopExecutor,
                stopRecord = { forwardToWake?.stopRecord() },
                closeSender = { senderToWake?.close() },
            )
        }
        if (needRestart) {
            logInfo("Wi-Fi 已恢复（$network），重建采集链路")
        }
    }

    /**
     * 绑定的 Wi-Fi 丢失：立即关闭 socket，既不空转发送，也杜绝等待期间
     * 未显式绑定的包被系统默认路由（蜂窝）接走。
     * * 还有其他可用 Wi-Fi → 排队重建（排除丢失网络）；
     * * 没有任何 Wi-Fi → 停止采集并释放锁，挂起等待（onWifiAvailable 恢复）。
     */
    fun onWifiLost(network: Network) = handleWifiLost(network)

    internal fun handleWifiLost(network: Any) {
        var action = WifiAction.NONE
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        synchronized(lifecycleLock) {
            action = wifiState.markLost(network) { lost -> wifiAvailableExcludingLocked(lost) }
            if (action == WifiAction.NONE) return
            val statusRes = wifiErrorResLocked()
            forwardToWake = activeForward
            senderToWake = udpSender
            // 先置位状态，避免控制环在这段窗口里用通用“已断开”覆盖 Wi-Fi 专属提示。
            status.update {
                it.copy(
                    connected = false,
                    reverseAudio = false,
                    bitrateKbps = 0f,
                    reverseBitrateKbps = 0f,
                    reverseJitter = "",
                    errorRes = statusRes,
                    errorArgs = emptyList(),
                )
            }
            when (action) {
                WifiAction.PARK_WAIT -> {
                    cancelRecoveryRetryLocked()
                    if (!pendingRestartIsExplicit) {
                        wifiState.markWaiting()
                        pendingRestart = null
                        pendingRestartIsExplicit = false
                        restartPending = false
                        captureJob?.cancel()
                    }
                }
                WifiAction.RESTART -> {
                    // 持锁直接走同一套重启决策（含挂起态直接启动 / 排队并取消
                    // captureJob / 取消恢复定时器），不再锁外二次入口留窗口。
                    requestLinkRestartLocked { f, s ->
                        forwardToWake = f
                        senderToWake = s
                    }
                }
                else -> {}
            }
        }
        logWarn(
            when (action) {
                WifiAction.RESTART -> "Wi-Fi 网络已切换，重建采集链路"
                WifiAction.PARK_WAIT -> "Wi-Fi 网络丢失，暂停采集并等待恢复"
                else -> "Wi-Fi 回调已忽略"
            },
            null,
        )
        if (forwardToWake != null || senderToWake != null) {
            scheduleStopActions(
                stopExecutor,
                stopRecord = { forwardToWake?.stopRecord() },
                closeSender = { senderToWake?.close() },
            )
        }
    }

    // ══════════════════════════════════════════════════════════
    // ForwardLink.Host
    // ══════════════════════════════════════════════════════════

    override fun fail(@StringRes id: Int, vararg args: Any) {
        status.update {
            it.copy(
                isRunning = false,
                connected = false,
                reverseAudio = false,
                bitrateKbps = 0f,
                errorRes = id,
                errorArgs = args.toList(),
            )
        }
        synchronized(lifecycleLock) {
            hasNewCapture = false
            wifiState.endSession()
            // 失败后不得再被排队中的非显式重启拉起（用户显式重试的 pending 保留）
            if (!pendingRestartIsExplicit) {
                pendingRestart = null
                restartPending = false
                cancelRecoveryRetryLocked()
            }
        }
        // 不在此直接 stopSelf：由 captureJob finally 完成拆除后经 finishSession(token)
        // 统一停前台通知/服务，避免旧会话误停新会话。
    }

    override fun onCaptureStalled() {
        status.update {
            it.copy(
                connected = false,
                reverseAudio = false,
                errorRes = R.string.error_mic_read,
                errorArgs = emptyList(),
            )
        }
        synchronized(lifecycleLock) {
            hasNewCapture = false
            wifiState.endSession()
            // 同上：读失败终态不得被非显式排队重启覆盖并清掉 error_mic_read
            if (!pendingRestartIsExplicit) {
                pendingRestart = null
                restartPending = false
                cancelRecoveryRetryLocked()
            }
        }
    }

    /**
     * 因参数变化重建采集链路；返回 false 表示已有重启在途（调用方无需重复记日志）。
     *
     * 复用 `startCapture` 已有的 restart 通道：置 `pendingRestart` 后取消当前任务，
     * `doStartCapture` 的 finally 会以**同一套参数**重新起一条采集链。
     * 码率取当前 Prefs（用户可能在触发重建的同一时刻也改了码率）。
     *
     * 取消后立即唤醒阻塞中的采集/接收：`stopRecord()` 打断 HAL 暂停供数时的
     * `AudioRecord.read(READ_BLOCKING)`，`close()` 关闭 socket 唤醒反向 receive；
     * 否则重启入口会永久卡住并继续持有旧 AudioRecord/WakeLock/WifiLock。
     */
    override fun requestLinkRestart(): Boolean {
        var forwardToWake: ForwardLink? = null
        var senderToWake: UdpSender? = null
        val result = synchronized(lifecycleLock) {
            requestLinkRestartLocked { f, s ->
                forwardToWake = f
                senderToWake = s
            }
        }
        if (forwardToWake != null || senderToWake != null) {
            scheduleStopActions(
                stopExecutor,
                stopRecord = { forwardToWake?.stopRecord() },
                closeSender = { senderToWake?.close() },
            )
        }
        return result
    }

    /**
     * 持锁请求重建采集链路（调用方持有 lifecycleLock）。返回 false 表示已有重启
     * 在途或当前没有可重建的会话。
     *
     * * 会话已挂起（captureJob == null，如等待 Wi-Fi 或旧 finally 已收尾）：锁内
     *   直接 `doStartCapture`，绝不停留在没有消费者会取走的 pendingRestart 上；
     * * 否则写 pendingRestart/restartPending、取消 captureJob，由其 finally 收尾后
     *   以同一套参数重建；
     * * 仅在重启确实排队或已启动后才取消恢复退避定时器（cancelRecoveryRetryLocked）。
     */
    private fun requestLinkRestartLocked(
        onWake: (ForwardLink?, UdpSender?) -> Unit,
    ): Boolean {
        if (restartPending) {
            // 排队等待重启期间用户又切换了测试音：刷新待重启参数，避免用旧快照
            // 启动后立刻再触发一次重启（显式 startCapture 的参数保持不动）。
            if (!pendingRestartIsExplicit) {
                pendingRestart = pendingRestart?.copy(testTone = Prefs.testToneMode)
            }
            return false
        }
        val p = activeParams
        if (!hasNewCapture || p == null) return false
        cancelRecoveryRetryLocked()
        if (captureJob == null) {
            // 先记下旧对象（挂起态通常已是 null），再安装新链路，避免把新对象交给停止动作
            onWake(activeForward, udpSender)
            pendingRestart = null
            pendingRestartIsExplicit = false
            restartPending = false
            // 挂起期间（等待 Wi-Fi/旧 finally 已收尾）测试音可能已切换：用当前值
            doStartCapture(p.copy(testTone = Prefs.testToneMode))
            return true
        }
        // 与 stopCapture 串行，防止 stop 清空后又被旧采集线程排入重启。
        if (pendingRestart == null) {
            pendingRestart = p.copy(testTone = Prefs.testToneMode)
            pendingRestartIsExplicit = false
        } else if (!pendingRestartIsExplicit) {
            pendingRestart = pendingRestart!!.copy(testTone = Prefs.testToneMode)
        }
        restartPending = true
        onWake(activeForward, udpSender)
        captureJob?.cancel()
        return true
    }

    override fun ensurePlayer(voiceMode: Boolean, sessionId: Int) {
        reverse.ensurePlayer(voiceMode, sessionId)
    }

    override fun runDiagnostic(block: () -> Unit) {
        scope.launch(Dispatchers.Default) { runCatching(block) }
    }
}

/**
 * 停止/唤醒动作串行派发：默认放到后台单线程执行，避免阻塞主线程；
 * 顺序固定：stopRecord → closeSender → stopReverse。
 * 执行器已关闭（服务停机收尾之后）时直接忽略：此时协程 finally 已完成拆除，
 * 不能在内联执行里再次触达已归还的原生句柄。
 */
internal fun scheduleStopActions(
    executor: Executor,
    stopRecord: () -> Unit,
    closeSender: () -> Unit,
    stopReverse: (() -> Unit)? = null,
) {
    val task = Runnable {
        runCatching { stopRecord() }
        runCatching { closeSender() }
        stopReverse?.let { runCatching { it() } }
    }
    try {
        executor.execute(task)
    } catch (_: RejectedExecutionException) {
        // 停机阶段：不再调度
    }
}

/** 单线程执行器 → 协程调度器（热循环专用） */
private fun singleThreadDispatcher(name: String): ExecutorCoroutineDispatcher =
    Executors.newSingleThreadExecutor { r -> Thread(r, name) }.asCoroutineDispatcher()
