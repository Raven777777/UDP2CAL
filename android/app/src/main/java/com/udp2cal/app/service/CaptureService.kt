package com.udp2cal.app.service

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Network
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import com.udp2cal.app.AppLocale
import com.udp2cal.app.MainActivity
import com.udp2cal.app.R
import com.udp2cal.app.WifiNetworkBinder
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 前台通知/会话代际状态机（纯逻辑，独立于 Android Service，便于并发测试）。
 *
 * 解决的问题：
 * * 通知收集器在途的 `startForeground` 无法靠 `cancel()` 阻止 → 收集器必须在
 *   同一把锁内复查 foregroundActive/generation 才调用 startForeground；
 * * `finishSession` 的 `stopForeground/stopSelf` 与快速 stop→start 竞态 →
 *   每次 startCapture 分配递增 session token，只有匹配 token 才会停前台；
 * * 快速停止后重启时，旧会话的结束不会移除新会话的前台状态。
 */
internal sealed class StartOutcome {
    object Failed : StartOutcome()
    object Ended : StartOutcome()
    data class Active(val collectorGen: Long) : StartOutcome()
}

internal class ForegroundGate {
    private val lock = Any()
    private var sessionGen = 0L
    private var sessionActive = false
    private var collectorGen = 0L
    private var activeCollectorGen = 0L
    private var foregroundActive = false
    private var lastStartId = 0
    private var destroyed = false

    /** 新用户会话：分配唯一 token 并标记会话活跃 */
    fun beginSession(): Long = synchronized(lock) {
        sessionActive = true
        sessionGen++
        sessionGen
    }

    /**
     * 会话自然结束：仅当 token 仍是当前会话时才停前台（避免旧会话误停新会话）。
     * 返回是否执行了停止；stopForeground 在锁内调用以保证不与新的 startForeground 交错。
     */
    fun endSession(token: Long, stopForeground: () -> Unit): Boolean = synchronized(lock) {
        if (destroyed || token != sessionGen) return false
        sessionActive = false
        activeCollectorGen = 0L
        collectorGen++
        foregroundActive = false
        try { stopForeground() } catch (_: Exception) {}
        true
    }

    /**
     * 撤销尚未启动的会话 token（explicit 重启排队期间用户点了停止）：
     * 该 token 的 captureJob 永远不会运行、不会有 finally 来调 [endSession]，
     * 必须在此结束会话并清理前台，否则 sessionActive/foregroundActive 永久残留。
     * 递增 sessionGen 让该 token 彻底作废，迟到的 endSession 仍会被拒绝。
     */
    fun cancelSession(token: Long, stopForeground: () -> Unit): Boolean = synchronized(lock) {
        if (destroyed || token != sessionGen) return false
        sessionActive = false
        // 递增代际使该 token 彻底作废：之后迟到的 endSession(token) 也必须被拒绝
        sessionGen++
        activeCollectorGen = 0L
        collectorGen++
        val wasActive = foregroundActive
        foregroundActive = false
        if (wasActive) try { stopForeground() } catch (_: Exception) {}
        true
    }

    /** 用户停止采集：立即让在途收集器失效（不放前台；由会话 finally 的 finishSession 收尾） */
    fun stopCollector() {
        synchronized(lock) {
            activeCollectorGen = 0L
            collectorGen++
        }
    }

    /**
     * `onStartCommand` 的前台启动步骤（在锁内串行化 startForeground/stopForeground）。
     * * intent 缺失 / startForeground 抛异常 → Failed（调用方负责回滚采集链并 stopSelf）；
     * * 会话已结束（快速失败/已停）→ 启动后立即停止并 Ended；
     * * 正常 → Active(collectorGen)，收集器必须带着该代际调用 [collectorUpdate]。
     */
    fun onStartCommand(
        intentPresent: Boolean,
        startId: Int,
        startForeground: () -> Boolean,
        stopForeground: () -> Unit,
    ): StartOutcome = synchronized(lock) {
        lastStartId = startId
        if (destroyed) return StartOutcome.Ended
        val wasActive = foregroundActive
        // 会话已经结束/被取消（例如 start→start→stop 后迟到的 onStartCommand）：
        // 不再抢先 startForeground（否则通知栏短暂闪现前台通知），直接 Ended 并
        // 由调用方 stopSelf(startId)。MainActivity 走 startService（非
        // startForegroundService），不触发 Android 5 s 必须 startForeground 的约束。
        if (!sessionActive) {
            activeCollectorGen = 0L
            collectorGen++
            foregroundActive = false
            if (wasActive) try { stopForeground() } catch (_: Exception) {}
            return StartOutcome.Ended
        }
        foregroundActive = false
        if (!intentPresent) {
            activeCollectorGen = 0L
            collectorGen++
            if (wasActive) try { stopForeground() } catch (_: Exception) {}
            return StartOutcome.Failed
        }
        val ok = try { startForeground() } catch (_: Exception) { false }
        if (!ok) {
            activeCollectorGen = 0L
            collectorGen++
            if (wasActive) try { stopForeground() } catch (_: Exception) {}
            return StartOutcome.Failed
        }
        foregroundActive = true
        val gen = ++collectorGen
        activeCollectorGen = gen
        StartOutcome.Active(gen)
    }

    /**
     * 收集器刷新通知：必须在锁内复查 foregroundActive 与代际，才调用 startForeground。
     * 返回 false 表示本次更新已失效（停止/收尾/新代际），调用方不得调用 startForeground。
     */
    fun collectorUpdate(gen: Long, startForeground: () -> Unit): Boolean = synchronized(lock) {
        if (destroyed || !foregroundActive || gen == 0L || gen != activeCollectorGen) return false
        try { startForeground() } catch (_: Exception) {}
        true
    }

    /** 语言切换等显式刷新：只有前台活跃且收集器仍有效时才重建通知 */
    fun refresh(startForeground: () -> Unit): Boolean = synchronized(lock) {
        if (destroyed || !foregroundActive || activeCollectorGen == 0L) return false
        try { startForeground() } catch (_: Exception) {}
        true
    }

    fun currentStartId(): Int = synchronized(lock) { lastStartId }

    /** onDestroy：禁止后续任何 startForeground（含在途收集器）并移除前台通知 */
    fun onDestroy(stopForeground: () -> Unit) {
        synchronized(lock) {
            destroyed = true
            sessionActive = false
            foregroundActive = false
            activeCollectorGen = 0L
            collectorGen++
            try { stopForeground() } catch (_: Exception) {}
        }
    }

    internal fun isForegroundActiveForTest(): Boolean = synchronized(lock) { foregroundActive }
}

/**
 * 前台启动回滚时的错误提示：
 * 麦克风未授权或 startForeground 因权限（如 API 34+ 缺 RECORD_AUDIO 的 microphone
 * 前台类型权限）抛 SecurityException → `error_mic_init_denied`；其余保底 `error_unknown`。
 */
internal fun rollbackStartErrorRes(micPermissionGranted: Boolean, permissionFailure: Boolean): Int =
    if (!micPermissionGranted || permissionFailure) R.string.error_mic_init_denied else R.string.error_unknown

/**
 * `onStartCommand` 编排（可注入回调，便于 JVM 单测）：
 * 启动前台失败/缺 intent → 回滚已启动的采集链、置错误状态、停服务；
 * 会话已结束 → 停服务；正常 → 启动通知收集器。
 */
internal fun runServiceStartCommand(
    gate: ForegroundGate,
    intentPresent: Boolean,
    startId: Int,
    startForeground: () -> Boolean,
    stopForeground: () -> Unit,
    rollbackCapture: () -> Unit,
    onCollector: (Long) -> Unit,
    stopSelf: (Int) -> Unit,
) {
    when (val outcome = gate.onStartCommand(intentPresent, startId, startForeground, stopForeground)) {
        is StartOutcome.Active -> onCollector(outcome.collectorGen)
        StartOutcome.Ended -> stopSelf(startId)
        StartOutcome.Failed -> {
            rollbackCapture()
            stopSelf(startId)
        }
    }
}

/**
 * 撤销尚未启动、已被停止作废的显式重启会话 token：
 * 先取当前 startId，再在 [ForegroundGate.cancelSession] 内清理前台会话
 * （代际递增使迟到 finishSession 失效），最后停服务到该 startId。
 * 返回是否真正执行了撤销（token 不匹配或服务已销毁时 false）。
 */
internal fun revokeDiscardedSession(
    gate: ForegroundGate,
    token: Long,
    stopForeground: () -> Unit,
    stopSelf: (Int?) -> Unit,
): Boolean {
    val sid = gate.currentStartId()
    val stopped = gate.cancelSession(token, stopForeground)
    if (!stopped) return false
    stopSelf(if (sid > 0) sid else null)
    return true
}

/**
 * 服务作用域：SupervisorJob + CoroutineExceptionHandler。
 * 子协程未捕获异常不再直接导致进程崩溃：记录日志、置错误状态并安全停止会话/服务。
 */
internal fun createSupervisedScope(
    dispatcher: CoroutineDispatcher,
    onUncaught: (Throwable) -> Unit,
): CoroutineScope {
    val handler = CoroutineExceptionHandler { _, e -> onUncaught(e) }
    return CoroutineScope(dispatcher + SupervisorJob() + handler)
}

/**
 * 等待会话协程全部退出（最多两轮 timeoutMs，每轮都可能被旧快照漏掉的新收尾
 * 协程补上）。只有返回 true 时调用方才允许 closeNative（避免 use-after-free）。
 */
internal suspend fun awaitJobsQuiescent(
    initial: List<Job>,
    snapshot: () -> List<Job>,
    timeoutMs: Long = 1000L,
): Boolean {
    withTimeoutOrNull(timeoutMs) {
        initial.forEach { it.cancelAndJoin() }
        true
    }
    val remaining = snapshot()
    val joined = withTimeoutOrNull(timeoutMs) {
        remaining.forEach { it.cancelAndJoin() }
        true
    } ?: false
    val after = snapshot()
    return joined && after.all { it.isCompleted }
}

/**
 * 服务停机收尾（在后台守护线程执行，避免 onDestroy 主线程阻塞约 2 s 触发 ANR）：
 * 先等待协程静默（不阻塞主线程），再关闭执行器，最后仅在确认全部退出且
 * 停止动作线程已排空后才归还原生句柄。
 */
internal class ShutdownGate(
    private val snapshot: () -> List<Job>,
    private val closeThreads: () -> Boolean,
    private val closeNative: () -> Unit,
    private val timeoutMs: Long = 1000L,
) {
    suspend fun run(initial: List<Job>): Boolean {
        val allExited = awaitJobsQuiescent(initial, snapshot, timeoutMs)
        val threadsClosed = try {
            closeThreads()
        } catch (_: Exception) {
            false
        }
        if (!allExited || !threadsClosed) return false
        closeNative()
        return true
    }
}

/**
 * 采集服务（v3）：Service 外壳。
 *
 * 具体会话编排在 [CaptureLifecycle]，正向/反向/控制分别封装在
 * [ForwardLink] / [ReverseLink] / [ControlLoop]。本类只负责：
 *   * Binder 与前台通知（[ForegroundGate] 串行化 start/stopForeground）；
 *   * Wi-Fi 网络回调转发；
 *   * 服务停机时的协程 join 与原生句柄归还顺序。
 */
class CaptureService : Service(), WifiNetworkBinder.Listener {
    companion object {
        private const val TAG = SERVICE_TAG
        /** 通知栏「停止」动作：onStartCommand 识别后停止采集并撤下前台服务 */
        internal const val ACTION_STOP = "com.udp2cal.app.action.STOP_CAPTURE"
    }

    private val binder = LocalBinder()
    private val gate = ForegroundGate()
    private val serviceScope = createSupervisedScope(Dispatchers.IO, ::onServiceScopeUncaught)
    private val statusBus = StatusBus()
    @Volatile private var notificationJob: Job? = null

    private lateinit var lifecycle: CaptureLifecycle

    val status: StateFlow<CaptureStatus> = statusBus.flow

    inner class LocalBinder : Binder() {
        fun getService(): CaptureService = this@CaptureService
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onCreate() {
        super.onCreate()
        lifecycle = CaptureLifecycle(this, serviceScope, statusBus)
        // 整个服务生命周期监听 Wi-Fi：绑定网络与断网重连都以这里为准
        WifiNetworkBinder.start(applicationContext, this)
    }

    override fun onWifiAvailable(network: Network) = lifecycle.onWifiAvailable(network)

    override fun onWifiLost(network: Network) = lifecycle.onWifiLost(network)

    // 默认网络回调线程转发：未绑定回退会话在默认路由切到蜂窝时立即停采
    override fun onDefaultRouteChanged() = lifecycle.handleDefaultRouteChanged()

    // startForeground 必须在 startService→onStartCommand 时立即调用（5s 限制）
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // 通知栏「停止」动作：不新建会话、不走 startForeground；直接停采集并撤下通知/服务。
        // 运行中会话的 token 由 captureJob finally 的 finishSession 正常回收（gate 串行）。
        if (intent?.action == ACTION_STOP) {
            stopCapture()
            try {
                stopForeground(Service.STOP_FOREGROUND_REMOVE)
            } catch (_: Exception) {
            }
            stopSelf()
            return START_NOT_STICKY
        }
        var foregroundPermissionFailure = false
        runServiceStartCommand(
            gate = gate,
            intentPresent = intent != null,
            startId = startId,
            startForeground = {
                try {
                    createNotificationChannel()
                    startForeground(1, buildNotification())
                    true
                } catch (e: SecurityException) {
                    // 例如 API 34+ 拒绝 RECORD_AUDIO 后 microphone 类型前台服务抛 SecurityException
                    foregroundPermissionFailure = true
                    throw e
                }
            },
            stopForeground = {
                try {
                    stopForeground(Service.STOP_FOREGROUND_REMOVE)
                } catch (_: Exception) {
                }
            },
            rollbackCapture = { rollbackCaptureOnStartFailure(foregroundPermissionFailure) },
            onCollector = ::launchNotificationCollector,
            stopSelf = { id -> stopSelf(id) },
        )
        return START_NOT_STICKY
    }

    /** 前台启动失败（intent 缺失/startForeground 抛异常）：回滚已启动的采集链并让 UI 见错误 */
    private fun rollbackCaptureOnStartFailure(permissionFailure: Boolean) {
        notificationJob?.let { runCatching { it.cancel() } }
        notificationJob = null
        gate.stopCollector()
        val micGranted = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO,
        ) == PackageManager.PERMISSION_GRANTED
        val errorRes = rollbackStartErrorRes(micGranted, permissionFailure)
        // 用显式中止而非 stopCapture：终止错误由 finally 保留，不会被 userStopRequested
        // 的 afterSessionStopped() 或启动体开头的 errorRes=0 清掉。
        val discardedToken = lifecycle.abortSessionWithError(errorRes)
        if (discardedToken != null) cancelDiscardedSession(discardedToken)
    }

    private fun launchNotificationCollector(gen: Long) {
        val previous = notificationJob
        notificationJob = serviceScope.launch {
            previous?.cancel()
            try {
                // 通知只展示连接状态/模式/音源。码率与反向统计每秒都在变，
                // 但通知文本不变——按内容去重，避免每次 _status 发射都
                // 走一遍 startForeground（binder 调用 + SystemUI 唤醒）。
                statusBus.flow
                    .map { notificationKey(it) }
                    .distinctUntilChanged()
                    .collect {
                        // startForeground 在 gate 锁内复查 active/generation 后执行：
                        // 停止/收尾与在途更新串行化，不会在 stopForeground 后残留通知。
                        gate.collectorUpdate(gen) {
                            startForeground(1, buildNotification())
                        }
                    }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "前台通知收集器异常", e)
            }
        }
    }

    fun startCapture(
        targetIp: String,
        targetPort: Int,
        testTone: Boolean = false,
    ) {
        // 每个用户会话分配唯一 token：旧会话迟到的 finishSession 不会误停新前台
        val token = gate.beginSession()
        lifecycle.startCapture(targetIp, targetPort, testTone, token)
    }

    fun stopCapture() {
        // 先停通知收集器：否则 IO 侧收到 connected=false 后会在
        // finishSession 的 stopForeground 之后再次 startForeground，
        // 停止后仍显示"等待连接"的通知。
        gate.stopCollector()
        val job = notificationJob
        notificationJob = null
        job?.cancel()
        val discardedToken = lifecycle.stopCapture()
        // start→start→stop：第二次 start 分配的 token 只登记为 explicit 重启排队，
        // 被 stop 清掉后没有 captureJob 的 finally 来结束它，需同步撤销前台会话。
        if (discardedToken != null) cancelDiscardedSession(discardedToken)
    }

    /** 撤销被停止作废、尚未启动的显式重启会话 token，并停前台/服务 */
    private fun cancelDiscardedSession(token: Long) {
        revokeDiscardedSession(
            gate = gate,
            token = token,
            stopForeground = {
                val job = notificationJob
                notificationJob = null
                job?.cancel()
                try {
                    stopForeground(Service.STOP_FOREGROUND_REMOVE)
                } catch (_: Exception) {
                }
            },
            stopSelf = { sid ->
                if (sid != null && sid > 0) stopSelf(sid) else stopSelf()
            },
        )
    }

    /** 高级设置 → 采集设置：反向（PC→手机）目标水位，运行时立即生效 */
    fun setReverseWaterTargetMs(ms: Int) = lifecycle.setReverseWaterTargetMs(ms)

    /**
     * 会话在无重启的情况下自然结束（失败/读失败/停采集）。
     *
     * 前台通知的停止与 `stopSelf` 统一由 Service 负责，Lifecycle 只回报
     * 会话已结束。顺序固定为：停通知收集器 → 移除前台通知 → 停止服务。
     * 只有 [sessionToken] 仍是当前会话时才执行，避免旧会话误停新会话的前台；
     * binder 调用在 gate 锁内与并发 startForeground 串行化，但不再持
     * lifecycleLock（Lifecycle 在锁外调用本方法）。
     */
    internal fun finishSession(sessionToken: Long) {
        val sid = gate.currentStartId()
        val stopped = gate.endSession(sessionToken) {
            val job = notificationJob
            notificationJob = null
            job?.cancel()
            try {
                stopForeground(Service.STOP_FOREGROUND_REMOVE)
            } catch (_: Exception) {
            }
        }
        if (!stopped) return
        if (sid > 0) stopSelf(sid) else stopSelf()
    }

    /** 语言切换后立即重建前台通知（通知文本不随状态变化，需显式刷新）。 */
    fun refreshNotification() {
        if (notificationJob == null) return
        createNotificationChannel()
        gate.refresh {
            startForeground(1, buildNotification())
        }
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            getSystemService(NotificationManager::class.java).createNotificationChannel(
                NotificationChannel(
                    "udp2cal_capture",
                    AppLocale.s(this, R.string.channel_name),
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = AppLocale.s(this@CaptureService, R.string.channel_desc)
                    setShowBadge(false)
                }
            )
        }
    }

    /** 通知栏实际展示的内容：只有这些字段变化才需要重建前台通知 */
    private data class NotificationKey(
        val connected: Boolean,
        val mode: CaptureMode,
        val source: AudioSource,
        val aec: AecState,
    )

    private fun notificationKey(status: CaptureStatus): NotificationKey = NotificationKey(
        connected = status.connected,
        mode = status.mode,
        source = status.audioSource,
        aec = status.aec,
    )

    private fun buildNotification(): Notification {
        val key = notificationKey(statusBus.value)
        val connected = AppLocale.s(
            this,
            if (key.connected) R.string.notification_connected else R.string.notification_waiting,
        )
        val mode = AppLocale.s(this, key.mode.labelRes)
        var source = AppLocale.s(this, key.source.sourceRes)
        if (key.aec != AecState.NONE) {
            source += " + " + AppLocale.s(this, key.aec.aecRes)
        }
        val text = AppLocale.s(this, R.string.notification_text, connected, mode, source)
        // targetSdk 37 必须显式 IMMUTABLE/MUTABLE；requestCode 区分内容点击与停止动作
        val piFlags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        val contentIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                addFlags(
                    Intent.FLAG_ACTIVITY_NEW_TASK or
                        Intent.FLAG_ACTIVITY_SINGLE_TOP or
                        Intent.FLAG_ACTIVITY_CLEAR_TOP
                )
            },
            piFlags,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, CaptureService::class.java).setAction(ACTION_STOP),
            piFlags,
        )
        return NotificationCompat.Builder(this, "udp2cal_capture")
            .setContentTitle(AppLocale.s(this, R.string.app_name))
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setOngoing(true)
            .setContentIntent(contentIntent)
            .addAction(
                android.R.drawable.ic_menu_close_clear_cancel,
                AppLocale.s(this, R.string.notification_stop),
                stopIntent,
            )
            .build()
    }

    /** 服务作用域未捕获异常：记录/置错误状态/安全停止会话与服务，避免进程崩溃 */
    private fun onServiceScopeUncaught(e: Throwable) {
        Log.e(TAG, "服务协程未捕获异常", e)
        statusBus.update {
            it.copy(
                isRunning = false,
                connected = false,
                reverseAudio = false,
                errorRes = R.string.error_unknown,
                errorArgs = emptyList(),
            )
        }
        gate.stopCollector()
        val job = notificationJob
        notificationJob = null
        job?.cancel()
        if (::lifecycle.isInitialized) {
            val discardedToken = runCatching { lifecycle.stopCapture() }.getOrNull()
            if (discardedToken != null) cancelDiscardedSession(discardedToken)
        }
        stopSelf()
    }

    override fun onDestroy() {
        // 在 stopCapture 清空任务槽之前取快照；实际 join 与 closeNative 放到
        // 后台守护线程执行（主线程不阻塞最长 2 s，避免 ANR/HAL 卡顿）。
        // 顺序保证不变：先等 control/reverse/采集协程全部退出，才 closeNative。
        val oldJobs = lifecycle.sessionJobs()
        gate.onDestroy {
            val job = notificationJob
            notificationJob = null
            job?.cancel()
            try {
                stopForeground(Service.STOP_FOREGROUND_REMOVE)
            } catch (_: Exception) {
            }
        }
        lifecycle.stopCapture()
        serviceScope.cancel()
        WifiNetworkBinder.stop()
        val shutdownGate = ShutdownGate(
            snapshot = { lifecycle.sessionJobs() },
            closeThreads = { lifecycle.closeThreads() },
            closeNative = { lifecycle.closeNative() },
        )
        Thread({
            val exited = runBlocking { shutdownGate.run(oldJobs) }
            if (!exited) {
                // 仍有协程没退出（如 receive()/HAL 卡死）：句柄宁可不归还——泄漏
                // 一小块 Rust 堆，远好于与还在执行的原生调用竞争（use-after-free）。
                Log.w(TAG, "协程未在 1s 内退出，保留原生句柄以避免 use-after-free")
            }
        }, "udp2cal-shutdown").apply {
            isDaemon = true
            start()
        }
        super.onDestroy()
    }
}
