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
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import com.udp2cal.app.service.CaptureService
import com.udp2cal.app.usb.AoaEchoProbe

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

    /** 是否已加入电池优化白名单（息屏不断流；Compose 侧据此显示引导按钮） */
    private val batteryWhitelisted = mutableStateOf(true)

    private fun refreshBatteryWhitelist() {
        batteryWhitelisted.value = try {
            (getSystemService(Context.POWER_SERVICE) as PowerManager)
                .isIgnoringBatteryOptimizations(packageName)
        } catch (_: Exception) {
            true
        }
    }

    private val micPermLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        // 拒绝后必须给出明确指引：否则用户点"开始采集"只会看到
        // "网络连接失败 / 麦克风初始化失败"，完全看不出根因是权限
        permissionDenied.value = !granted
        requestNotifIfNeeded()
    }
    private val notifPermLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
    }

    private fun openAppSettings() {
        try {
            startActivity(
                Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.fromParts("package", packageName, null)
                )
            )
        } catch (_: Exception) {
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        // 配件插入/重新插入时系统会带 USB_ACCESSORY_ATTACHED 再次进来
        if (Prefs.usbLink) AoaEchoProbe.ensureStarted(applicationContext)
    }

    override fun onResume() {
        super.onResume()
        // 用户从系统设置返回后重新判定（电池优化白名单 + 麦克风权限）
        refreshBatteryWhitelist()
        if (permissionDenied.value &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        ) {
            permissionDenied.value = false
            requestNotifIfNeeded()
        }
    }

    override fun onPause() {
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        super.onPause()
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
        // AOA 配件意图只能由 Activity 接住（Service 无法声明该 intent-filter），
        // 这里把配件链路的生命周期挂到 AoaEchoProbe（第 4 步换成业务传送层）。
        if (Prefs.usbLink) AoaEchoProbe.ensureStarted(applicationContext)
        // 发现广播/连接前就要能选 Wi-Fi 网络；监听本身由 CaptureService 起停
        WifiNetworkBinder.init(applicationContext)
        refreshBatteryWhitelist()
        bindRequested = bindService(Intent(this, CaptureService::class.java), connection, Context.BIND_AUTO_CREATE)

        if (ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
        } else {
            requestNotifIfNeeded()
        }

        setContent {
            val activity = LocalContext.current as Activity
            var showOpusSettings by rememberSaveable { mutableStateOf(false) }
            // 息屏挂机只由用户手动开启/退出，不再倒计时自动进入。
            var blackout by rememberSaveable { mutableStateOf(false) }
            val window = activity.window

            // 息屏画面：静态黑底 + 隐藏系统栏，触屏/返回退出。
            // 常亮只属于息屏挂机；普通界面跟随系统超时灭屏（采集由前台服务继续）。
            DisposableEffect(blackout) {
                val controller = WindowCompat.getInsetsController(window, window.decorView)
                if (blackout) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    controller.systemBarsBehavior =
                        WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                    controller.hide(WindowInsetsCompat.Type.systemBars())
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    controller.show(WindowInsetsCompat.Type.systemBars())
                }
                onDispose {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    if (blackout) controller.show(WindowInsetsCompat.Type.systemBars())
                }
            }

            LifecycleEventEffect(Lifecycle.Event.ON_RESUME) {
                if (blackout) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    WindowCompat.getInsetsController(window, window.decorView)
                        .hide(WindowInsetsCompat.Type.systemBars())
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                }
            }

            BackHandler(enabled = true) {
                if (blackout) blackout = false
                else if (showOpusSettings) showOpusSettings = false
                else activity.moveTaskToBack(false)
            }

            Udp2CalTheme {
                Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize()) {
                        AnimatedContent(
                            targetState = showOpusSettings,
                            modifier = Modifier.fillMaxSize(),
                            // 设置页从右侧跟进，主页向左让位（反向退出）
                            transitionSpec = {
                                if (targetState) {
                                    slideInHorizontally(tween(280)) { it } togetherWith
                                        slideOutHorizontally(tween(280)) { -it / 4 }
                                } else {
                                    slideInHorizontally(tween(280)) { -it / 4 } togetherWith
                                        slideOutHorizontally(tween(280)) { it }
                                }
                            },
                            label = "settingsNav"
                        ) { settingsOpen ->
                            if (settingsOpen) {
                                OpusSettingsScreen(
                                    onBack = { showOpusSettings = false },
                                    service = serviceState.value,
                                    onLanguageChanged = { tag ->
                                        Prefs.language = tag
                                        captureService?.refreshNotification()
                                        recreate()
                                    }
                                )
                            } else {
                                MainScreen(
                                    onStart = { ip, port -> doStart(ip, port) },
                                    onStop = { doStop() },
                                    service = serviceState.value,
                                    onOpenSettings = { showOpusSettings = true },
                                    onEnterStandby = { blackout = true },
                                    batteryWhitelisted = batteryWhitelisted.value
                                )
                            }
                        }

                        if (blackout) {
                            // 静态黑屏：不重绘、不常驻动画，触屏任意处退出
                            Box(
                                Modifier.fillMaxSize()
                                    .background(Color.Black)
                                    .pointerInput(Unit) {
                                        detectTapGestures { blackout = false }
                                    },
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = stringResource(R.string.standby_exit_hint),
                                    color = Color.White.copy(alpha = 0.16f),
                                    style = MaterialTheme.typography.bodySmall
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

    private fun doStart(ip: String, port: Int) {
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
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED)
            notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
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
