package com.udp2cal.app

import android.app.Activity
import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.core.content.ContextCompat
import com.udp2cal.app.service.CaptureService

class MainActivity : ComponentActivity() {
    override fun attachBaseContext(newBase: Context) {
        super.attachBaseContext(AppLocale.wrapActivity(newBase))
    }

    private var captureService: CaptureService? = null
    /** bindService() 的返回值：为 true 就必须 unbind，即使 onServiceConnected 还没回调 */
    private var bindRequested = false
    private var pendingStart: (() -> Unit)? = null
    private val serviceState = mutableStateOf<CaptureService?>(null)

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            captureService = (service as CaptureService.LocalBinder).getService()
            serviceState.value = captureService
            pendingStart?.invoke(); pendingStart = null
        }
        override fun onServiceDisconnected(name: ComponentName?) {
            captureService = null; serviceState.value = null
        }
    }

    /** 麦克风权限被拒（Compose 侧据此弹窗） */
    private val permissionDenied = mutableStateOf(false)

    /** 已点击「去设置」跳到系统设置；返回时若麦克风已授权需补跑通知/电池权限流程 */
    private var awaitingSettingsReturn = false

    companion object {
        /** 本次进程是否已启动过通知/电池权限流程（避免 onResume / Activity 重建重复触发） */
        @Volatile private var notifFlowStarted = false

        /** 本次进程是否已发起过电池优化白名单申请（避免 onResume / Activity 重建反复弹系统确认页） */
        @Volatile private var batteryPromptRequested = false
    }

    /**
     * 息屏后 Doze/国产 ROM 可能掐断 UDP 心跳：启动时随录音/通知权限一起申请加入电池优化白名单。
     * 优先直跳"请求忽略电池优化"确认页；个别 ROM 拦截该意图时退回电池优化设置列表页。
     */
    private fun requestBatteryWhitelistIfNeeded() {
        if (batteryPromptRequested) return
        val ignoring = try {
            (getSystemService(Context.POWER_SERVICE) as PowerManager)
                .isIgnoringBatteryOptimizations(packageName)
        } catch (_: Exception) {
            true
        }
        if (ignoring) return
        batteryPromptRequested = true
        try {
            startActivity(
                Intent(
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.parse("package:$packageName")
                )
            )
        } catch (_: Exception) {
            try {
                startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
            } catch (_: Exception) {
            }
        }
    }

    private val micPermLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        // 拒绝后必须给出明确指引：否则用户点"开始采集"只会看到
        // "网络连接失败 / 麦克风初始化失败"，完全看不出根因是权限
        permissionDenied.value = !granted
        if (granted) requestNotifIfNeeded()
    }
    private val notifPermLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        // 通知权限回调后再申请电池白名单，避免两个系统对话框互相覆盖
        requestBatteryWhitelistIfNeeded()
    }

    private fun openAppSettings() {
        awaitingSettingsReturn = true
        try {
            startActivity(
                Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.fromParts("package", packageName, null)
                )
            )
        } catch (_: Exception) {
            awaitingSettingsReturn = false
        }
    }

    override fun onResume() {
        super.onResume()
        // 用户从系统设置返回后重新判定麦克风权限
        val micGranted = ContextCompat.checkSelfPermission(
            this, Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        val wasDenied = permissionDenied.value
        val returningFromSettings = awaitingSettingsReturn
        awaitingSettingsReturn = false
        if (wasDenied && micGranted) {
            permissionDenied.value = false
        }
        // 「去设置」路径在点击时已清 permissionDenied，旧条件不会触发；
        // 用独立标志补跑通知/电池权限流程，且每个进程只启动一次。
        if (shouldStartNotifFlow(micGranted, notifFlowStarted, returningFromSettings, wasDenied)) {
            requestNotifIfNeeded()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // M3 界面统一走 edge-to-edge：内容由各页面的 Scaffold 通过 WindowInsets 自行避让，
        // 状态栏/导航栏保持透明，卡片可以自然滑到系统栏下方。
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
        )

        Prefs.init(applicationContext)
        // 发现广播/连接前就要能选 Wi-Fi 网络；监听本身由 CaptureService 起停
        WifiNetworkBinder.init(applicationContext)
        bindRequested = bindService(Intent(this, CaptureService::class.java), connection, Context.BIND_AUTO_CREATE)

        if (ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
        } else {
            requestNotifIfNeeded()
        }

        setContent {
            val activity = LocalContext.current as Activity
            var showOpusSettings by rememberSaveable { mutableStateOf(false) }
            // 语言切换直接在 Compose 树内替换本地化 Context，不再 recreate Activity：
            // 主页与高级设置覆盖层都留在原位，不会闪烁或重置滚动/提示状态。
            var languageTag by remember { mutableStateOf(Prefs.language) }
            val localizedContext = remember(languageTag) {
                AppLocale.forLanguage(this@MainActivity, languageTag)
            }

            BackHandler(enabled = true) {
                if (showOpusSettings) showOpusSettings = false
                else activity.moveTaskToBack(false)
            }

            CompositionLocalProvider(
                LocalContext provides localizedContext,
                LocalConfiguration provides localizedContext.resources.configuration,
                LocalResources provides localizedContext.resources
            ) {
            Udp2CalTheme {
                Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize()) {
                        // 主页始终保留在底层，返回时不会重建/刷新状态
                        MainScreen(
                            onStart = { ip, port -> doStart(ip, port) },
                            onStop = { doStop() },
                            service = serviceState.value,
                            onOpenSettings = { showOpusSettings = true },
                            homeActive = !showOpusSettings
                        )

                        // 高级设置覆盖层：自右侧滑入覆盖主页，返回时向右滑出
                        AnimatedVisibility(
                            visible = showOpusSettings,
                            enter = slideInHorizontally(tween(280)) { it },
                            exit = slideOutHorizontally(tween(280)) { it },
                            modifier = Modifier.fillMaxSize()
                        ) {
                            Box(
                                Modifier.fillMaxSize()
                                    .background(MaterialTheme.colorScheme.background)
                                    // 消费触摸，避免点击穿透到下方主页
                                    .pointerInput(Unit) { detectTapGestures { } }
                            ) {
                                OpusSettingsScreen(
                                    onBack = { showOpusSettings = false },
                                    service = serviceState.value,
                                    onLanguageChanged = { tag ->
                                        // 同语言不触发刷新；滑块已改为松手提交一次
                                        if (tag != Prefs.language) {
                                            Prefs.language = tag
                                            captureService?.refreshNotification()
                                            languageTag = tag
                                        }
                                    }
                                )
                            }
                        }
                    }
                }

                // 麦克风权限被拒：必须明确告知，否则用户只会看到"初始化失败"
                if (permissionDenied.value) {
                    AlertDialog(
                        onDismissRequest = { permissionDenied.value = false },
                        title = { Text(stringResource(R.string.permission_title)) },
                        text = { Text(stringResource(R.string.permission_message)) },
                        confirmButton = {
                            TextButton(onClick = {
                                permissionDenied.value = false
                                openAppSettings()
                            }) { Text(stringResource(R.string.action_settings)) }
                        },
                        dismissButton = {
                            TextButton(onClick = { permissionDenied.value = false }) {
                                Text(stringResource(R.string.action_later))
                            }
                        }
                    )
                }
            }
            }
        }
    }

    private fun doStart(ip: String, port: Int) {
        // 未授权麦克风时不得启动采集/前台服务：API 34+ 的 microphone 前台服务类型
        // 缺 RECORD_AUDIO 会在 startForeground 抛 SecurityException。直接引导授权，
        // 不调用 startService（避免无意义的服务启动与回滚提示）。
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        Prefs.targetIp = ip; Prefs.targetPort = port

        val action = {
            startService(Intent(this, CaptureService::class.java))
            captureService?.startCapture(ip, port, Prefs.testToneMode)
            Unit
        }
        if (captureService != null) action() else pendingStart = action
    }

    private fun doStop() {pendingStart = null; captureService?.stopCapture(); stopService(Intent(this, CaptureService::class.java))}

    private fun requestNotifIfNeeded() {
        if (notifFlowStarted) return
        notifFlowStarted = true
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            requestBatteryWhitelistIfNeeded()
        }
    }

    override fun onDestroy() {
        pendingStart = null
        if (bindRequested) {
            bindRequested = false
            runCatching { unbindService(connection) }
        }
        super.onDestroy()
    }
}

/**
 * 是否应补启动通知/电池权限流程（纯逻辑，便于 JVM 单测）：
 * 麦克风权限已授予、流程尚未在本进程启动，且本次 onResume 来自授权返回
 * （「去设置」返回，或权限被拒后重新授权）。
 */
internal fun shouldStartNotifFlow(
    micGranted: Boolean,
    notifFlowStarted: Boolean,
    awaitingSettingsReturn: Boolean,
    micPermissionDenied: Boolean,
): Boolean = micGranted && !notifFlowStarted &&
    (awaitingSettingsReturn || micPermissionDenied)
