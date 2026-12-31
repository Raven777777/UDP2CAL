package com.udp2cal.app

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.udp2cal.app.service.CaptureService
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** 提示条内容：statusKey 非空时表示该提示来自服务状态错误（可被定时器抑制重弹）。 */
internal data class HomeBanner(
    val message: String = "",
    val isError: Boolean = false,
    val statusKey: String = "",
)

/** 服务状态错误 key：资源 id + 参数；0 表示无错误。 */
internal fun statusErrorKey(errorRes: Int, errorArgs: List<Any>): String =
    if (errorRes == 0) "" else "$errorRes|${errorArgs.joinToString(",")}"

/**
 * 主页提示条状态机（纯逻辑，便于 JVM 单测）。
 *
 * 持续存在的服务错误只在首次出现时提示，3 秒自动消失后按 key 抑制重弹；
 * 用户显式重试后清空抑制，让同一条错误可以再次提示。本地消息（发现/选择设备）
 * 不携带 statusKey，定时消失不会误抑制无关的服务错误。
 */
internal data class HomeNoticeState(
    val banner: HomeBanner = HomeBanner(),
    val dismissedStatusErrorKey: String = "",
) {
    fun onServiceStatus(
        errorRes: Int,
        errorArgs: List<Any>,
        resolve: (Int, List<Any>) -> String,
    ): HomeNoticeState {
        if (errorRes == 0) {
            val cleared = if (banner.isError) HomeBanner() else banner
            return copy(banner = cleared, dismissedStatusErrorKey = "")
        }
        val key = statusErrorKey(errorRes, errorArgs)
        if (key == dismissedStatusErrorKey) return this
        return copy(
            banner = HomeBanner(
                message = resolve(errorRes, errorArgs),
                isError = true,
                statusKey = key,
            ),
        )
    }

    /** 本地提示（发现结果 / 选择设备等）：不关联服务状态错误 key。 */
    fun onLocalMessage(message: String, isError: Boolean): HomeNoticeState =
        copy(banner = HomeBanner(message = message, isError = isError, statusKey = ""))

    /** 用户显式开始/重试：清除上一条服务错误和抑制记录，允许同一条错误再次提示。 */
    fun onUserRetry(): HomeNoticeState = copy(
        banner = if (banner.statusKey.isNotEmpty()) HomeBanner() else banner,
        dismissedStatusErrorKey = "",
    )

    /**
     * 提示条 3 秒到期：仅当当前显示的仍是 [shown] 时才清除；
     * 期间到达的新提示不能被旧定时器吞掉，且只抑制 [shown] 自己的服务错误 key。
     */
    fun onBannerTimeout(shown: HomeBanner): HomeNoticeState {
        if (banner != shown) return this
        val dismissed =
            if (shown.isError && shown.statusKey.isNotEmpty()) shown.statusKey
            else dismissedStatusErrorKey
        return copy(banner = HomeBanner(), dismissedStatusErrorKey = dismissed)
    }
}

/** 连接目标输入框失焦时归一化：IP 去首尾空白。 */
internal fun normalizeTargetIpInput(text: String): String = text.trim()

/** 端口输入框失焦时归一化：非法/越界回退默认端口（1..65535）。 */
internal fun normalizeTargetPortInput(text: String): Int =
    text.trim().toIntOrNull()?.takeIf { it in 1..65535 }
        ?: Udp2CalProtocol.DEFAULT_LISTEN_PORT

/** 首页停留期间自动重扫局域网接收端的间隔（距上次扫描结束开始计时）。 */
private const val DISCOVERY_RESCAN_INTERVAL_MS = 4_000L

/**
 * 首页胶囊形控件（刷新按钮 / 接收端胶囊 / 提示条）统一高度、圆角、内边距与图标间距。
 * 水平内边距 24dp 与 [SettingsCard] 的内容内边距一致，使胶囊文字与卡片内「启动服务」左对齐。
 */
private val CapsuleHeight = 40.dp
private val CapsuleShape = RoundedCornerShape(50)
private val CapsuleHorizontalPadding = 24.dp
private val CapsuleIconSpacing = 6.dp

/** Material3 FilterChip 文字自带的内置水平内边距：Chip 内容 8dp + 标签行 8dp。 */
private val FilterChipBuiltInHorizontalPadding = 16.dp

/**
 * 主页（Material 3）。
 *
 * 内容区自上而下为 目标设备卡片（IP/端口输入 + 启停拨动开关）→ 提示条 → 局域网接收端胶囊
 * （自动扫描到的设备胶囊，刷新胶囊固定位于其下方）；提示条与胶囊/刷新按钮统一为 40dp 胶囊形
 * （RoundedCornerShape(50)）、labelLarge 文案、24dp 水平内边距（与卡片内容左对齐）；
 * 底部栏左下角为三态服务指示，右下角为齿轮形高级设置入口。
 *
 * [homeActive] 为 false（如高级设置覆盖层打开）或服务运行中时暂停自动扫描。
 * 麦克风音源与预期延迟已移至高级设置运行时状态区之后（见 OpusSettingsScreen）。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainScreen(
    onStart: (String, Int) -> Unit,
    onStop: () -> Unit,
    service: CaptureService?,
    onOpenSettings: () -> Unit,
    homeActive: Boolean
) {
    var targetIp by remember { mutableStateOf(Prefs.targetIp) }
    var targetPort by remember { mutableStateOf(Prefs.targetPort.toString()) }
    var isRunning by remember { mutableStateOf(false) }
    var connected by remember { mutableStateOf(false) }
    // 服务状态错误可能持续存在并在后续状态刷新时重复发射；自动消失后按 key 抑制重弹
    var notice by remember { mutableStateOf(HomeNoticeState()) }
    // 局域网自动发现结果与扫描状态
    var discoveredDevices by remember { mutableStateOf<List<DiscoveryManager.DiscoverResult>>(emptyList()) }
    var isScanning by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current

    LaunchedEffect(service) {
        service?.status?.collect { status ->
            isRunning = status.isRunning
            connected = status.connected
            notice = notice.onServiceStatus(status.errorRes, status.errorArgs) { res, args ->
                ctx.getString(res, *args.toTypedArray())
            }
        }
    }

    // 提示条出现后 3 秒自动消失；新提示（banner 变化）会取消旧计时并重新开始
    val shownBanner = notice.banner
    LaunchedEffect(shownBanner) {
        if (shownBanner.message.isNotEmpty()) {
            delay(3_000)
            notice = notice.onBannerTimeout(shownBanner)
        }
    }

    val scanOnce: suspend () -> Unit = {
        if (!isScanning) {
            isScanning = true
            try {
                discoveredDevices = DiscoveryManager.discoverServers()
            } finally {
                isScanning = false
            }
        }
    }

    // 仅 Activity 可见（RESUMED）时允许扫描；切后台自动停止，回到前台立即重扫
    var isResumed by remember {
        mutableStateOf(lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED))
    }
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> isResumed = true
                Lifecycle.Event.ON_PAUSE -> isResumed = false
                else -> {}
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    // 首页可见且服务未运行时自动扫描；停留在首页期间周期重扫，
    // 设备列表按 IP 去重（DiscoveryManager 保证）并整体刷新以反映上下线。
    LaunchedEffect(homeActive, isRunning, isResumed) {
        if (!homeActive || isRunning || !isResumed) return@LaunchedEffect
        while (true) {
            scanOnce()
            delay(DISCOVERY_RESCAN_INTERVAL_MS)
        }
    }

    val selectDevice: (DiscoveryManager.DiscoverResult) -> Unit = { device ->
        targetIp = device.ip
        targetPort = device.port.toString()
        Prefs.targetIp = device.ip
        Prefs.targetPort = device.port
        Prefs.targetDeviceId = Udp2CalProtocol.deviceIdToString(device.deviceId)
        notice = notice.onLocalMessage(
            ctx.getString(
                R.string.device_selected,
                device.ip,
                device.port,
                device.deviceName,
            ),
            isError = false,
        )
    }

    // 目标非法时禁用「启动服务」，避免存下空 IP / 越界端口后永远连不上
    val target = parseTarget(targetIp, targetPort)

    Scaffold(
        modifier = Modifier.fillMaxSize(),
        containerColor = MaterialTheme.colorScheme.background,
        bottomBar = {
            Row(
                modifier = Modifier.fillMaxWidth()
                    .navigationBarsPadding()
                    .padding(start = 16.dp, end = 8.dp, top = 4.dp, bottom = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                ServiceStatusIndicator(connected = connected, isRunning = isRunning)
                IconButton(onClick = hapticClick(onOpenSettings)) {
                    Icon(
                        imageVector = SettingsIcon,
                        contentDescription = stringResource(R.string.action_advanced),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                }
            }
        }
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(innerPadding),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            // ── 目标设备（无分区标题，输入框直接位于卡片顶部） ──
            item {
                SettingsCard {
                    // IP / 端口始终显示在卡片顶部，启停开关在其下方
                    OutlinedTextField(
                        value = targetIp,
                        onValueChange = {
                            if (it != targetIp) Prefs.targetDeviceId = ""
                            targetIp = it
                        },
                        label = { Text(stringResource(R.string.target_ip)) },
                        singleLine = true,
                        enabled = !isRunning,
                        shape = RoundedCornerShape(16.dp),
                        modifier = Modifier.fillMaxWidth().onFocusChanged { fs ->
                            if (!fs.isFocused) {
                                val normalized = normalizeTargetIpInput(targetIp)
                                if (normalized != targetIp) targetIp = normalized
                                Prefs.targetIp = normalized
                            }
                        }
                    )
                    OutlinedTextField(
                        value = targetPort,
                        onValueChange = {
                            if (it != targetPort) Prefs.targetDeviceId = ""
                            targetPort = it
                        },
                        label = { Text(stringResource(R.string.target_port)) },
                        singleLine = true,
                        enabled = !isRunning,
                        shape = RoundedCornerShape(16.dp),
                        modifier = Modifier.fillMaxWidth().onFocusChanged { fs ->
                            if (!fs.isFocused) {
                                val port = normalizeTargetPortInput(targetPort)
                                Prefs.targetPort = port
                                val text = port.toString()
                                if (text != targetPort) targetPort = text
                            }
                        }
                    )

                    // 启停拨动开关（与高级设置 1kHz 测试音同款 SettingSwitchRow）
                    SettingSwitchRow(
                        title = stringResource(R.string.action_start),
                        checked = isRunning,
                        enabled = isRunning || target != null,
                        onCheckedChange = { checked ->
                            if (checked) {
                                target?.let {
                                    notice = notice.onUserRetry()
                                    onStart(it.first, it.second)
                                }
                            } else {
                                onStop()
                            }
                        },
                        titleColor = if (isRunning) MaterialTheme.colorScheme.primary
                        else MaterialTheme.colorScheme.onSurface
                    )
                }
            }

            // ── 状态 / 错误提示条（位于目标卡片与接收端胶囊之间） ──
            val banner = notice.banner
            if (banner.message.isNotEmpty()) {
                item {
                    Surface(
                        modifier = Modifier.fillMaxWidth().heightIn(min = CapsuleHeight),
                        shape = CapsuleShape,
                        color = if (banner.isError) MaterialTheme.colorScheme.errorContainer
                        else MaterialTheme.colorScheme.secondaryContainer
                    ) {
                        Box(
                            modifier = Modifier.fillMaxWidth()
                                .padding(horizontal = CapsuleHorizontalPadding, vertical = 8.dp),
                            contentAlignment = Alignment.CenterStart
                        ) {
                            Text(
                                text = banner.message,
                                style = MaterialTheme.typography.labelLarge,
                                color = if (banner.isError) MaterialTheme.colorScheme.onErrorContainer
                                else MaterialTheme.colorScheme.onSecondaryContainer
                            )
                        }
                    }
                }
            }

            // ── 局域网接收端：设备胶囊在上，刷新胶囊固定在其下方 ──
            item {
                DeviceCapsules(
                    devices = discoveredDevices,
                    targetIp = targetIp.trim(),
                    targetPort = targetPort.trim(),
                    isScanning = isScanning,
                    refreshEnabled = !isRunning && !isScanning,
                    onRefresh = { scope.launch { scanOnce() } },
                    enabled = !isRunning,
                    onSelect = selectDevice
                )
            }

        }
    }
}

/** 刷新胶囊：点击立即发起一次扫描；图标/扫描进度圈位于文字右侧，保证文字左对齐。 */
@Composable
private fun RefreshDevicesButton(
    isScanning: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    FilledTonalButton(
        onClick = hapticClick(onClick),
        enabled = enabled,
        shape = CapsuleShape,
        contentPadding = PaddingValues(horizontal = CapsuleHorizontalPadding, vertical = 0.dp),
        modifier = Modifier.height(CapsuleHeight)
    ) {
        // 文字从 24dp 开始，与设备胶囊、提示胶囊及卡片内「启动服务」左对齐；图标/进度圈放右侧
        Text(
            text = stringResource(R.string.action_refresh),
            style = MaterialTheme.typography.labelLarge
        )
        Spacer(Modifier.width(CapsuleIconSpacing))
        if (isScanning) {
            CircularProgressIndicator(
                modifier = Modifier.size(16.dp),
                strokeWidth = 2.dp,
                color = LocalContentColor.current
            )
        } else {
            Icon(
                imageVector = AutorenewIcon,
                contentDescription = null,
                modifier = Modifier.size(18.dp)
            )
        }
    }
}

/**
 * 局域网接收端胶囊区：每个设备一个胶囊（名称 + IP:端口，选中高亮），
 * 刷新胶囊固定位于设备胶囊下方；无设备时只有刷新胶囊。
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun DeviceCapsules(
    devices: List<DiscoveryManager.DiscoverResult>,
    targetIp: String,
    targetPort: String,
    isScanning: Boolean,
    refreshEnabled: Boolean,
    onRefresh: () -> Unit,
    enabled: Boolean,
    onSelect: (DiscoveryManager.DiscoverResult) -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        if (devices.isNotEmpty()) {
            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                devices.forEach { device ->
                    val selected = device.ip == targetIp && device.port.toString() == targetPort
                    FilterChip(
                        selected = selected,
                        onClick = hapticClick { onSelect(device) },
                        enabled = enabled,
                        shape = CapsuleShape,
                        modifier = Modifier.height(CapsuleHeight),
                        label = {
                            // 补足 FilterChip 内置 16dp 到统一的 24dp 水平内边距
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = Modifier.padding(
                                    horizontal = CapsuleHorizontalPadding - FilterChipBuiltInHorizontalPadding
                                )
                            ) {
                                Text(
                                    text = device.deviceName,
                                    style = MaterialTheme.typography.labelLarge,
                                    maxLines = 1
                                )
                                Spacer(Modifier.width(CapsuleIconSpacing))
                                Text(
                                    text = "${device.ip}:${device.port}",
                                    style = MaterialTheme.typography.labelLarge,
                                    color = LocalContentColor.current.copy(alpha = 0.72f),
                                    maxLines = 1
                                )
                            }
                        }
                    )
                }
            }
        }
        RefreshDevicesButton(
            isScanning = isScanning,
            enabled = refreshEnabled,
            onClick = onRefresh
        )
    }
}

/**
 * 顶栏三态服务指示灯：未运行（中性）/ 正在连接（青蓝 + 进度环）/ 已连接（薄荷绿）。
 * 只切换指示色与文案，颜色过渡 220ms。
 */
@Composable
private fun ServiceStatusIndicator(connected: Boolean, isRunning: Boolean) {
    val colors = MaterialTheme.colorScheme
    val statusColor by animateColorAsState(
        targetValue = when {
            connected && isRunning -> colors.primary
            isRunning -> colors.secondary
            else -> colors.onSurfaceVariant
        },
        animationSpec = tween(220),
        label = "serviceStatusColor"
    )
    val statusText = stringResource(
        when {
            connected && isRunning -> R.string.status_connected
            isRunning -> R.string.status_connecting
            else -> R.string.status_disconnected
        }
    )
    Row(verticalAlignment = Alignment.CenterVertically) {
        if (isRunning && !connected) {
            CircularProgressIndicator(
                modifier = Modifier.size(12.dp),
                strokeWidth = 1.8.dp,
                color = statusColor
            )
        } else {
            Box(
                Modifier.size(8.dp)
                    .background(statusColor, CircleShape)
            )
        }
        Spacer(Modifier.width(8.dp))
        Text(
            text = statusText,
            style = MaterialTheme.typography.titleMedium,
            color = statusColor
        )
    }
}
