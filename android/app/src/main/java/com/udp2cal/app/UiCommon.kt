package com.udp2cal.app

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt

/** 带宽码（Opus 枚举值）→ 滑块与状态卡片共用的文案资源 */
internal val BW_CODES = intArrayOf(1101, 1102, 1103, 1104, 1105)
private val BW_LABEL_RES = intArrayOf(
    R.string.bw_nb,
    R.string.bw_mb,
    R.string.bw_wb,
    R.string.bw_swb,
    R.string.bw_fb,
)
internal val BW_SHORT_RES = intArrayOf(
    R.string.bw_short_nb,
    R.string.bw_short_mb,
    R.string.bw_short_wb,
    R.string.bw_short_swb,
    R.string.bw_short_fb,
)

/** 麦克风音源档位 → 短标签资源 */
internal val MIC_SIGNAL_CODES = intArrayOf(3001, 3002, 3003, 3004)
internal val MIC_SIGNAL_LABEL_RES = intArrayOf(
    R.string.mic_voice,
    R.string.mic_direct,
    R.string.mic_raw,
    R.string.mic_recognition,
)

@Composable
internal fun bwDisplayName(bw: Int): String {
    val index = BW_CODES.indexOf(bw)
    return if (index >= 0) stringResource(BW_LABEL_RES[index]) else ""
}

// ═══════════════════════════════════════════════════════════════════════════
// 以下为 Material 3 界面的复用构件：主页与高级设置页共用，避免两页样式漂移。
// ═══════════════════════════════════════════════════════════════════════════

/** 分区标题：M3 titleSmall + primary，用于把若干卡片编成一组。 */
@Composable
internal fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text = text,
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = modifier.padding(start = 4.dp, top = 16.dp, bottom = 2.dp)
    )
}

/**
 * 统一的分组卡片：surfaceContainer + 24dp 圆角。
 * M3 用"容器层级"而不是阴影表达高度，因此这里不用 elevation。
 */
@Composable
internal fun SettingsCard(
    modifier: Modifier = Modifier,
    spacing: Dp = 16.dp,
    containerColor: Color = MaterialTheme.colorScheme.surfaceContainer,
    content: @Composable ColumnScope.() -> Unit
) {
    Card(
        modifier = modifier.fillMaxWidth(),
        shape = MaterialTheme.shapes.large,
        colors = CardDefaults.cardColors(containerColor = containerColor)
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 24.dp, vertical = 20.dp),
            verticalArrangement = Arrangement.spacedBy(spacing),
            content = content
        )
    }
}

/** 卡片内的细分隔线（M3 divider：outlineVariant）。 */
@Composable
internal fun SettingDivider(modifier: Modifier = Modifier) {
    HorizontalDivider(modifier = modifier, color = MaterialTheme.colorScheme.outlineVariant)
}

/**
 * 开关行：标题 + 尾部 Switch。
 * M3 规范里列表型设置项左文右开关，点击热区覆盖整行。
 */
@Composable
internal fun SettingSwitchRow(
    title: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    titleColor: Color = MaterialTheme.colorScheme.onSurface
) {
    val haptic = LocalHapticFeedback.current
    Row(
        modifier = modifier.fillMaxWidth().toggleable(
            value = checked,
            enabled = enabled,
            role = Role.Switch,
            onValueChange = {
                // 切换开关也给一次触感反馈（与滑块档位一致）
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onCheckedChange(it)
            }
        ),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = title,
            style = MaterialTheme.typography.bodyLarge,
            color = if (enabled) titleColor else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f),
            modifier = Modifier.weight(1f).padding(end = 12.dp)
        )
        // 整行已由 toggleable 处理点击与无障碍语义；Switch 只负责显示状态，
        // onCheckedChange = null 避免点击开关时切换两次/抢占整行语义。
        Switch(
            checked = checked,
            onCheckedChange = null,
            enabled = enabled
        )
    }
}

/**
 * 连续档位滑块：标题行（左侧名称、右侧当前值）+ M3 Slider。
 * 统一约定：调用方在 [onValueChange] 中只更新本地预览状态（驱动滑块与文字），
 * 真正的 Prefs 落盘 / 服务下发放到 [onValueChangeFinished] 松手提交一次，
 * 拖动过程不产生配置副作用。
 */
@Composable
internal fun ValueSlider(
    label: String,
    value: Float,
    onValueChange: (Float) -> Unit,
    valueRange: ClosedFloatingPointRange<Float>,
    modifier: Modifier = Modifier,
    valueText: String? = null,
    steps: Int = 0,
    onValueChangeFinished: (() -> Unit)? = null
) {
    Column(modifier = modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        SliderLabelRow(label, valueText)
        HapticSlider(
            value = value,
            onValueChange = onValueChange,
            valueRange = valueRange,
            steps = steps,
            onValueChangeFinished = onValueChangeFinished,
            modifier = Modifier.fillMaxWidth()
        )
    }
}

/**
 * 离散档位滑块：档位值数组 + 刻度文案。
 * 滑块位置按 [value] 在 [values] 中的下标计算，找不到时回退到 [fallbackIndex]。
 * 提交约定同 [ValueSlider]：拖动只更新调用方本地预览，[onValueChangeFinished] 才提交。
 */
@Composable
internal fun StepSlider(
    label: String,
    value: Int,
    values: IntArray,
    tickLabels: List<String>,
    onValueChange: (Int) -> Unit,
    modifier: Modifier = Modifier,
    valueText: String? = null,
    fallbackIndex: Int = values.lastIndex,
    onValueChangeFinished: (() -> Unit)? = null
) {
    val lastIdx = values.lastIndex
    val idx = values.indexOf(value).takeIf { it >= 0 } ?: fallbackIndex.coerceIn(0, lastIdx)
    // 已上报给调用方的档位：同一帧内先跨档再拖回旧档时，只比较 recomposition 的 idx
    // 会漏报，导致调用方状态停在错误档位（语言滑块松手会提交旧语言）。
    var reportedIdx by remember { mutableIntStateOf(idx) }
    SideEffect { reportedIdx = idx }

    Column(modifier = modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        SliderLabelRow(label, valueText)
        HapticSlider(
            value = idx.toFloat(),
            onValueChange = { v ->
                val i = v.roundToInt().coerceIn(0, lastIdx)
                if (i != reportedIdx) {
                    reportedIdx = i
                    onValueChange(values[i])
                }
            },
            valueRange = 0f..lastIdx.toFloat(),
            steps = (values.size - 2).coerceAtLeast(0),
            onValueChangeFinished = onValueChangeFinished,
            modifier = Modifier.fillMaxWidth()
        )
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            tickLabels.forEachIndexed { i, tick ->
                Text(
                    text = tick,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (i == idx) MaterialTheme.colorScheme.primary
                    else MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
        }
    }
}

/**
 * 滑块 tick 反馈：按档位（整数）变化震动一次，滑动过程中每跨一档只震一次。
 * 连续滑块与离散滑块共用。
 */
@Composable
internal fun HapticSlider(
    value: Float,
    onValueChange: (Float) -> Unit,
    valueRange: ClosedFloatingPointRange<Float>,
    modifier: Modifier = Modifier,
    steps: Int = 0,
    onValueChangeFinished: (() -> Unit)? = null
) {
    val haptic = LocalHapticFeedback.current
    var lastTick by remember { mutableIntStateOf(value.roundToInt()) }
    Slider(
        value = value,
        onValueChange = { v ->
            val tick = v.roundToInt()
            if (tick != lastTick) {
                lastTick = tick
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            }
            onValueChange(v)
        },
        valueRange = valueRange,
        steps = steps,
        onValueChangeFinished = onValueChangeFinished,
        modifier = modifier
    )
}

/** 按钮/可点击行：点击时先给一次系统触感反馈，再执行原动作。 */
@Composable
internal fun hapticClick(onClick: () -> Unit): () -> Unit {
    val haptic = LocalHapticFeedback.current
    return {
        haptic.performHapticFeedback(HapticFeedbackType.ContextClick)
        onClick()
    }
}

@Composable
private fun SliderLabelRow(label: String, valueText: String?) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(text = label, style = MaterialTheme.typography.bodyLarge)
        valueText?.let {
            Text(
                text = it,
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.primary
            )
        }
    }
}
