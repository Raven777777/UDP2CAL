package com.udp2cal.app

import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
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

/**
 * 主页（Material 3）。
 *
 * 版式遵循 M3 的"分区 + 卡片"结构：TopAppBar 承载三态服务指示与高级设置入口，
 * 内容区自上而下为 目标设备（IP/端口输入 + 发现/启停）→ 提示条 → 采集参数 → 省电引导。
 *
 * 麦克风音源与预期延迟两项**常用**参数已从高级设置移到此处（原始写 Prefs 的行为不变），
 * 采集链路重建 / 反向水位下发仍由既有业务逻辑响应，这里只做 UI 读写。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainScreen(
    onStart: (String, Int) -> Unit,
    onStop: () -> Unit,
    service: CaptureService?,
    onOpenSettings: () -> Unit,
    onEnterStandby: () -> Unit,
    batteryWhitelisted: Boolean
) {
    var targetIp by remember { mutableStateOf(Prefs.targetIp) }
    var targetPort by remember { mutableStateOf(Prefs.targetPort.toString()) }
    var isRunning by remember { mutableStateOf(false) }
    var connected by remember { mutableStateOf(false) }
    // 服务状态错误可能持续存在并在后续状态刷新时重复发射；自动消失后按 key 抑制重弹
    var notice by remember { mutableStateOf(HomeNoticeState()) }
    var isSearching by remember { mutableStateOf(false) }
    // 设备发现列表
    var showDeviceDialog by remember { mutableStateOf(false) }
    var discoveredDevices by remember { mutableStateOf<List<DiscoveryManager.DiscoverResult>>(emptyList()) }
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current

    // ── 采集参数（自高级设置上移） ──
    var micSource by remember { mutableStateOf(Prefs.opusSignal) }
    var waterTargetMs by remember { mutableStateOf(Prefs.waterTargetMs) }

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

    val discover: () -> Unit = {
        scope.launch {
            isSearching = true
            notice = notice.onLocalMessage(ctx.getString(R.string.discover_searching), isError = false)
            val devices = DiscoveryManager.discoverServers()
            if (devices.isEmpty()) {
                notice = notice.onLocalMessage(ctx.getString(R.string.discover_not_found), isError = true)
            } else {
                discoveredDevices = devices
                showDeviceDialog = true
                notice = notice.onLocalMessage(
                    ctx.resources.getQuantityString(
                        R.plurals.discover_found, devices.size, devices.size
                    ),
                    isError = false,
                )
            }
            isSearching = false
        }
        Unit
    }

    // 目标非法时禁用「启动服务」，避免存下空 IP / 越界端口后永远连不上
    val target = parseTarget(targetIp, targetPort)

    Scaffold(
        modifier = Modifier.fillMaxSize(),
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                title = {
                    ServiceStatusIndicator(connected = connected, isRunning = isRunning)
                },
                actions = {
                    TextButton(onClick = hapticClick(onOpenSettings)) {
                        Text(
                            text = stringResource(R.string.action_advanced),
                            style = MaterialTheme.typography.titleMedium
                        )
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.background,
                    titleContentColor = MaterialTheme.colorScheme.primary,
                    actionIconContentColor = MaterialTheme.colorScheme.onSurfaceVariant
                )
            )
        }
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(innerPadding),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            // ── 目标设备 ──
            item {
                SectionTitle(stringResource(R.string.target_title))
            }
            item {
                SettingsCard {
                    // IP / 端口始终显示在卡片顶部，按钮在其下方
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

                    // 底部左右等宽双按钮：左=自动发现/息屏挂机，右=启动/停止服务
                    val stopContainer by animateColorAsState(
                        targetValue = if (isRunning) MaterialTheme.colorScheme.errorContainer
                        else MaterialTheme.colorScheme.primary,
                        animationSpec = tween(220),
                        label = "startStopContainer"
                    )
                    val stopContent by animateColorAsState(
                        targetValue = if (isRunning) MaterialTheme.colorScheme.onErrorContainer
                        else MaterialTheme.colorScheme.onPrimary,
                        animationSpec = tween(220),
                        label = "startStopContent"
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        FilledTonalButton(
                            onClick = hapticClick(if (connected) onEnterStandby else discover),
                            enabled = if (connected) true else !isSearching && !isRunning,
                            modifier = Modifier.weight(1f).height(48.dp),
                            shape = RoundedCornerShape(16.dp),
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp)
                        ) {
                            if (!connected && !isSearching) {
                                Icon(
                                    imageVector = AutorenewIcon,
                                    contentDescription = null,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(6.dp))
                            }
                            Text(
                                maxLines = 1,
                                text = when {
                                    connected -> stringResource(R.string.action_standby)
                                    isSearching -> stringResource(R.string.action_searching)
                                    else -> stringResource(R.string.action_auto_discover)
                                }
                            )
                        }

                        Button(
                            onClick = hapticClick {
                                if (isRunning) {
                                    onStop()
                                } else {
                                    target?.let {
                                        notice = notice.onUserRetry()
                                        onStart(it.first, it.second)
                                    }
                                }
                            },
                            enabled = if (isRunning) true else target != null && !isSearching,
                            modifier = Modifier.weight(1f).height(48.dp),
                            shape = RoundedCornerShape(16.dp),
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = stopContainer,
                                contentColor = stopContent,
                                disabledContainerColor = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.12f),
                                disabledContentColor = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f)
                            )
                        ) {
                            Icon(
                                imageVector = if (isRunning) StopIcon else PlayArrowIcon,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                maxLines = 1,
                                text = stringResource(if (isRunning) R.string.action_stop else R.string.action_start)
                            )
                        }
                    }
                }
            }

            // ── 状态 / 错误提示条（发现提示紧贴目标设备卡片下方） ──
            val banner = notice.banner
            if (banner.message.isNotEmpty()) {
                item {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = MaterialTheme.shapes.medium,
                        color = if (banner.isError) MaterialTheme.colorScheme.errorContainer
                        else MaterialTheme.colorScheme.secondaryContainer
                    ) {
                        Text(
                            text = banner.message,
                            style = MaterialTheme.typography.bodyMedium,
                            color = if (banner.isError) MaterialTheme.colorScheme.onErrorContainer
                            else MaterialTheme.colorScheme.onSecondaryContainer,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 12.dp)
                        )
                    }
                }
            }

            // ── 采集设置（麦克风音源 + 预期延迟，自高级设置上移） ──
            item {
                SectionTitle(stringResource(R.string.home_section_capture))
            }
            item {
                SettingsCard {
                    StepSlider(
                        label = stringResource(R.string.settings_mic_source),
                        valueText = stringResource(MIC_SIGNAL_LABEL_RES[
                            MIC_SIGNAL_CODES.indexOf(micSource).takeIf { it >= 0 } ?: 1
                        ]),
                        value = micSource,
                        values = MIC_SIGNAL_CODES,
                        tickLabels = MIC_SIGNAL_LABEL_RES.map { stringResource(it) },
                        onValueChange = { v ->
                            if (v != micSource) micSource = v
                        },
                        onValueChangeFinished = {
                            if (micSource != Prefs.opusSignal) Prefs.opusSignal = micSource
                        },
                        fallbackIndex = 1
                    )

                    SettingDivider()

                    StepSlider(
                        label = stringResource(R.string.home_latency_title),
                        valueText = "$waterTargetMs ms",
                        value = waterTargetMs,
                        values = Udp2CalProtocol.WATER_TARGET_STEPS_MS,
                        tickLabels = Udp2CalProtocol.WATER_TARGET_STEPS_MS.map { it.toString() },
                        onValueChange = { ms ->
                            if (ms != waterTargetMs) waterTargetMs = ms
                        },
                        onValueChangeFinished = {
                            if (waterTargetMs != Prefs.waterTargetMs) {
                                Prefs.waterTargetMs = waterTargetMs
                                service?.setReverseWaterTargetMs(waterTargetMs)
                            }
                        },
                        fallbackIndex = Udp2CalProtocol.WATER_TARGET_STEPS_MS
                            .indexOf(Udp2CalProtocol.WATER_TARGET_MS).coerceAtLeast(0)
                    )
                }
            }

            // ── 息屏断流引导：仅当未加入电池优化白名单时显示 ──
            // 每秒一次的 CONNECT 心跳就是系统认账的保活，白名单足够，无需加密心跳。
            if (!batteryWhitelisted) {
                item {
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        shape = MaterialTheme.shapes.large,
                        colors = CardDefaults.cardColors(
                            containerColor = MaterialTheme.colorScheme.surfaceContainerHigh
                        )
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth().padding(start = 24.dp, end = 12.dp, top = 18.dp, bottom = 18.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = stringResource(R.string.battery_title),
                                    style = MaterialTheme.typography.titleSmall,
                                    color = MaterialTheme.colorScheme.tertiary
                                )
                                Text(
                                    text = stringResource(R.string.battery_desc),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            TextButton(
                                onClick = hapticClick {
                                    // 优先直跳"请求忽略电池优化"确认页；个别 ROM 拦截该意图时
                                    // 退回电池优化设置列表页
                                    try {
                                        ctx.startActivity(
                                            Intent(
                                                Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                                Uri.parse("package:" + ctx.packageName)
                                            )
                                        )
                                    } catch (_: Exception) {
                                        try {
                                            ctx.startActivity(
                                                Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
                                            )
                                        } catch (_: Exception) {
                                        }
                                    }
                                }
                            ) { Text(stringResource(R.string.action_settings)) }
                        }
                    }
                }
            }

        }
    }

    // ── 设备选择弹窗 ──
    if (showDeviceDialog && discoveredDevices.isNotEmpty()) {
        AlertDialog(
            onDismissRequest = { showDeviceDialog = false },
            title = { Text(stringResource(R.string.device_title)) },
            text = {
                LazyColumn(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    items(discoveredDevices) { device ->
                        Row(
                            modifier = Modifier.fillMaxWidth()
                                .clip(MaterialTheme.shapes.medium)
                                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                                .clickable(onClick = hapticClick {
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
                                    showDeviceDialog = false
                                })
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = device.deviceName,
                                    style = MaterialTheme.typography.titleSmall,
                                    color = MaterialTheme.colorScheme.primary
                                )
                                Text(
                                    text = "${device.ip}:${device.port}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            Text(
                                text = stringResource(R.string.action_select),
                                style = MaterialTheme.typography.labelLarge,
                                color = MaterialTheme.colorScheme.primary
                            )
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = hapticClick { showDeviceDialog = false }) {
                    Text(stringResource(R.string.action_cancel))
                }
            }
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
