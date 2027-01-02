package com.udp2cal.app

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.udp2cal.app.service.CaptureMode
import com.udp2cal.app.service.CaptureService
import com.udp2cal.app.service.CaptureStatus
import com.udp2cal.app.service.labelRes
import com.udp2cal.app.service.vbrModeOf
import com.udp2cal.app.service.vbrRes

/**
 * 高级设置（Material 3）。
 *
 * 包含 Opus 编码器参数、语言与关于信息；麦克风音源与预期延迟组成的「采集设置」
 * 卡片位于运行时状态区（「Opus 编码状态」与「反向串流」）之后、「编码参数」之前（自首页移入）。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OpusSettingsScreen(
    onBack: () -> Unit,
    service: CaptureService?,
    onLanguageChanged: (String) -> Unit
) {
    val context = LocalContext.current
    val versionName = remember {
        runCatching {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName
        }.getOrNull().orEmpty().ifEmpty { "?" }
    }
    // ── Opus 编码参数 ──
    // 开关初值表示**归一化后的用户意图**（非 1 即关，脏值如 2 视为关）。
    // 生效值由 `vbr || dtx`（DTX 强制 VBR）与 EncoderCfg 统一推导，因此 VBR /
    // VBR-约束必须读各自的 Prefs 意图，不能直接取 EncoderCfg 的推导值：否则
    // dtx=1、vbr=0 时开关会显示"VBR 已开"，用户关掉 DTX 后界面仍停在 VBR 开，
    // 而编码器实际按 CBR 运行。
    val initialCfg = remember { EncoderCfg.fromPrefs() }
    var complexity by remember { mutableStateOf(Prefs.opusComplexity.toFloat()) }
    var bandwidth by remember { mutableStateOf(Prefs.opusBandwidth) }
    // dtx 归一化与 EncoderCfg 一致（等价于 Prefs.opusDtx == 1）
    var dtx by remember { mutableStateOf(initialCfg.dtx == 1) }
    var vbr by remember { mutableStateOf(Prefs.opusVbr == 1) }
    // 码率固定为具体档位：不再有"自动分配"（它等价于用上限，且会强制开 VBR）
    var bitrate by remember { mutableStateOf(Prefs.opusBitrateKbps) }
    // UI 哨兵值保持"非 0 即开"（Preference 中写作 2 以兼容旧版）；JNI 传给
    // libopus 前会归一化为 1，两端 FEC 语义一致（见 cpp/opus_jni.c）。
    var fec by remember { mutableStateOf(Prefs.opusFec != 0) }
    var packetLoss by remember { mutableStateOf(Prefs.opusPacketLoss.toFloat()) }
    var vbrConstraint by remember { mutableStateOf(Prefs.opusVbrConstraint == 1) }

    // ── 采集设置（自首页移入） ──
    var micSource by remember { mutableStateOf(Prefs.opusSignal) }
    var waterTargetMs by remember { mutableStateOf(Prefs.waterTargetMs) }

    // ── 运行时状态 ──
    var status by remember { mutableStateOf(CaptureStatus()) }

    // 1kHz 测试音
    var testToneMode by remember { mutableStateOf(Prefs.testToneMode) }

    LaunchedEffect(service) {
        service?.status?.collect { status = it }
    }

    Scaffold(
        modifier = Modifier.fillMaxSize(),
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                title = {},
                navigationIcon = {
                    TextButton(onClick = hapticClick(onBack)) {
                        Text(
                            text = stringResource(R.string.action_back),
                            style = MaterialTheme.typography.titleMedium
                        )
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.background,
                    titleContentColor = MaterialTheme.colorScheme.primary,
                    navigationIconContentColor = MaterialTheme.colorScheme.primary
                )
            )
        }
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(innerPadding),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            // ═══ 1kHz 测试音 ═══
            item {
                SettingsCard {
                    SettingSwitchRow(
                        title = stringResource(R.string.test_tone_title),
                        checked = testToneMode,
                        onCheckedChange = {
                            testToneMode = it
                            Prefs.testToneMode = it
                        },
                        titleColor = if (testToneMode) MaterialTheme.colorScheme.tertiary
                        else MaterialTheme.colorScheme.onSurface
                    )
                }
            }

            // ═══ 最近错误（即使服务已停止也显示，覆盖层内也能看到失败原因） ═══
            if (status.errorRes != 0) {
                item {
                    SettingsCard(containerColor = MaterialTheme.colorScheme.errorContainer) {
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = stringResource(R.string.settings_last_error),
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.onErrorContainer
                            )
                            Text(
                                text = stringResource(
                                    status.errorRes,
                                    *status.errorArgs.toTypedArray()
                                ),
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.onErrorContainer
                            )
                        }
                    }
                }
            }

            // ═══ 运行时状态（仅采集运行时显示） ═══
            if (status.isRunning) {
                item { SectionTitle(stringResource(R.string.opus_status_title)) }
                item {
                    SettingsCard {
                        StatusRow(
                            label = stringResource(R.string.opus_status_title),
                            value = stringResource(
                                if (status.connected) R.string.opus_exclusive else R.string.opus_not_connected
                            ),
                            valueColor = if (status.connected) MaterialTheme.colorScheme.primary
                            else MaterialTheme.colorScheme.error
                        )
                        StatusRow(
                            label = stringResource(R.string.opus_mode),
                            value = stringResource(status.mode.labelRes),
                            valueColor = if (status.mode == CaptureMode.VOICE) MaterialTheme.colorScheme.tertiary
                            else MaterialTheme.colorScheme.secondary
                        )
                        // 运行时显示**已生效**值（编码器上报），未运行时显示**已配置**值
                        StatusRow(
                            label = stringResource(R.string.opus_bandwidth),
                            value = bwDisplayName(if (status.isRunning) status.opusBandwidth else bandwidth).ifEmpty { "—" }
                        )
                        // 采集/编码输入固定 48 kHz；"带宽"指的是编码后保留的频率范围，
                        // 两者不是一回事，标签写清楚免得看起来自相矛盾
                        StatusRow(
                            label = stringResource(R.string.opus_input_sample_rate),
                            value = if (status.sampleRateHz > 0) "${status.sampleRateHz / 1000}kHz" else "48kHz"
                        )
                        StatusRow(
                            label = stringResource(R.string.opus_realtime_bitrate),
                            value = if (status.bitrateKbps > 0f) "%.1fkbps".format(status.bitrateKbps) else "—",
                            valueColor = MaterialTheme.colorScheme.primary
                        )
                        val shownKbps = if (status.isRunning && status.bitrateTargetKbps > 0) status.bitrateTargetKbps else bitrate
                        StatusRow(
                            label = stringResource(R.string.opus_target_bitrate),
                            value = "${shownKbps}kbps"
                        )
                        // 与 EncoderCfg.vbrMode() 共用同一推导：DTX 会强制 VBR
                        val shownVbr = vbrModeOf(if (vbr || dtx) 1 else 0, if (vbrConstraint) 1 else 0)
                        StatusRow(
                            label = stringResource(R.string.opus_vbr_mode),
                            value = stringResource((if (status.isRunning) status.vbrMode else shownVbr).vbrRes)
                        )
                    }
                }
            }

            // ── 反向串流（反向活跃或暂不可用时显示；不可用时提示正在自动重建） ──
            if (status.isRunning && (status.reverseAudio || status.reverseUnavailable)) {
                item { SectionTitle(stringResource(R.string.reverse_title)) }
                item {
                    SettingsCard {
                        if (status.reverseUnavailable) {
                            StatusRow(
                                label = stringResource(R.string.reverse_title),
                                value = stringResource(R.string.reverse_unavailable),
                                valueColor = MaterialTheme.colorScheme.error
                            )
                        } else {
                            StatusRow(
                                label = stringResource(R.string.reverse_title),
                                value = stringResource(R.string.reverse_active),
                                valueColor = MaterialTheme.colorScheme.primary
                            )
                        }
                        if (status.reverseAudio) {
                            if (status.reverseBitrateKbps > 0f) {
                                StatusRow(
                                    label = stringResource(R.string.reverse_bitrate),
                                    value = "%.1fkbps".format(status.reverseBitrateKbps),
                                    valueColor = MaterialTheme.colorScheme.primary
                                )
                            }
                            if (status.reverseJitter.isNotEmpty()) {
                                StatusRow(
                                    label = stringResource(R.string.reverse_jitter),
                                    value = status.reverseJitter
                                )
                            }
                            StatusRow(
                                label = stringResource(R.string.reverse_bandwidth),
                                value = stringResource(R.string.reverse_fb_stereo)
                            )
                        }
                    }
                }
            }

            // ═══ 采集设置（麦克风音源 + 预期延迟，自首页移入） ═══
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

            // ═══ 编码参数 ═══
            item { SectionTitle(stringResource(R.string.settings_encoding)) }
            item {
                SettingsCard {
                    ValueSlider(
                        label = stringResource(R.string.settings_complexity, complexity.toInt()),
                        value = complexity,
                        onValueChange = { complexity = it },
                        onValueChangeFinished = {
                            val value = complexity.toInt()
                            if (value != Prefs.opusComplexity) Prefs.opusComplexity = value
                        },
                        valueRange = 1f..10f,
                        steps = 8
                    )

                    SettingDivider()

                    StepSlider(
                        label = stringResource(R.string.settings_bandwidth),
                        value = bandwidth,
                        values = BW_CODES,
                        tickLabels = BW_SHORT_RES.map { stringResource(it) },
                        onValueChange = { v ->
                            if (v != bandwidth) bandwidth = v
                        },
                        onValueChangeFinished = {
                            if (bandwidth != Prefs.opusBandwidth) Prefs.opusBandwidth = bandwidth
                        }
                    )

                    SettingDivider()

                    // 码率：五档滑块。协议上限 512 kbps（10 ms 帧下 640 字节/帧，远低于 1275）
                    run {
                        val steps = Udp2CalProtocol.BITRATE_STEPS_KBPS
                        StepSlider(
                            label = stringResource(R.string.settings_bitrate),
                            value = bitrate,
                            values = steps,
                            tickLabels = steps.map { it.toString() },
                            onValueChange = { v ->
                                if (v != bitrate) bitrate = v
                            },
                            onValueChangeFinished = {
                                if (bitrate != Prefs.opusBitrateKbps) Prefs.opusBitrateKbps = bitrate
                            }
                        )
                    }

                    SettingDivider()

                    SettingSwitchRow(
                        title = stringResource(R.string.settings_dtx),
                        checked = dtx,
                        onCheckedChange = {
                            dtx = it
                            Prefs.opusDtx = if (it) 1 else 0
                            if (it) {
                                vbr = true
                                Prefs.opusVbr = 1
                            }
                        }
                    )

                    SettingSwitchRow(
                        title = stringResource(R.string.settings_vbr),
                        checked = vbr || dtx,
                        onCheckedChange = { vbr = it; Prefs.opusVbr = if (it) 1 else 0 },
                        enabled = !dtx
                    )

                    if (vbr || dtx) {
                        SettingSwitchRow(
                            title = stringResource(R.string.settings_vbr_constraint),
                            checked = vbrConstraint,
                            onCheckedChange = {
                                vbrConstraint = it
                                Prefs.opusVbrConstraint = if (it) 1 else 0
                            }
                        )
                    }
                }
            }

            // ═══ 前向纠错与丢包容错 ═══
            item { SectionTitle(stringResource(R.string.settings_fec_section)) }
            item {
                SettingsCard {
                    SettingSwitchRow(
                        title = stringResource(R.string.settings_fec),
                        checked = fec,
                        onCheckedChange = {
                            fec = it
                            Prefs.opusFec = if (it) 2 else 0
                        }
                    )

                    SettingDivider()

                    ValueSlider(
                        label = stringResource(R.string.settings_packet_loss, packetLoss.toInt()),
                        value = packetLoss,
                        onValueChange = { packetLoss = it },
                        onValueChangeFinished = {
                            val value = packetLoss.toInt()
                            if (value != Prefs.opusPacketLoss) Prefs.opusPacketLoss = value
                        },
                        valueRange = 0f..30f,
                        steps = 29
                    )
                }
            }

            // ═══ 语言 ═══
            item {
                val languageOptions = remember(context) {
                    listOf(AppLocale.SYSTEM to context.getString(R.string.language_system)) +
                        AppLocale.available(context)
                }
                // 语言 tag 不是数值，滑块按选项下标定位，选中后再映射回 tag。
                val tags = remember(languageOptions) { languageOptions.map { it.first } }
                // 拖动过程中只预览本地下标，松手（onValueChangeFinished）才提交一次语言切换
                var languageIndex by remember(tags) {
                    mutableStateOf(tags.indexOf(Prefs.language).takeIf { it >= 0 } ?: 0)
                }
                SettingsCard {
                    StepSlider(
                        label = stringResource(R.string.language_title),
                        valueText = languageOptions[languageIndex].second,
                        value = languageIndex,
                        values = IntArray(tags.size) { it },
                        tickLabels = languageOptions.map { it.second },
                        onValueChange = { languageIndex = it },
                        onValueChangeFinished = {
                            languageTagToCommit(languageIndex, tags, Prefs.language)
                                ?.let(onLanguageChanged)
                        },
                        fallbackIndex = 0
                    )
                }
            }

            // ═══ 关于 ═══
            item { SectionTitle(stringResource(R.string.about_title)) }
            item {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    shape = MaterialTheme.shapes.large,
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.surfaceContainer
                    )
                ) {
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 24.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Text(
                            text = "UDP2CAL",
                            style = MaterialTheme.typography.headlineSmall,
                            color = MaterialTheme.colorScheme.primary
                        )
                        Text(
                            text = stringResource(R.string.about_version, versionName),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Spacer(Modifier.height(6.dp))
                        Text(
                            text = stringResource(R.string.about_author),
                            style = MaterialTheme.typography.bodyMedium
                        )
                        Text(
                            text = stringResource(R.string.about_license),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Spacer(Modifier.height(10.dp))
                        Text(
                            text = stringResource(R.string.about_tagline),
                            style = MaterialTheme.typography.titleSmall,
                            color = MaterialTheme.colorScheme.secondary
                        )
                        Text(
                            text = stringResource(R.string.about_desc),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Text(
                            text = stringResource(R.string.about_features),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Spacer(Modifier.height(10.dp))
                        Text(
                            text = "https://github.com/Raven777777/UDP2CAL",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.primary,
                            textAlign = TextAlign.Center
                        )
                    }
                }
            }
        }
    }
}

/** 运行时状态的一行"名称 → 值"，值贴右对齐。 */
@Composable
private fun StatusRow(
    label: String,
    value: String,
    valueColor: Color = MaterialTheme.colorScheme.onSurface
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        Text(
            text = value,
            style = MaterialTheme.typography.bodyMedium,
            color = valueColor
        )
    }
}

/**
 * 语言滑块松手时决定是否提交语言切换：下标越界或选中的仍是当前语言时返回 null，
 * 避免无意义的通知刷新与界面重组。纯 Kotlin，便于 JVM 单测。
 */
internal fun languageTagToCommit(selectedIndex: Int, tags: List<String>, currentTag: String): String? =
    tags.getOrNull(selectedIndex)?.takeIf { it != currentTag }
