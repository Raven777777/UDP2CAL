package com.udp2cal.app

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Material Design 3 主题。
 *
 * 色板以品牌绿（原 #00E676）为种子生成 M3 的**角色色**：主色取 T80（深色背景上的
 * 可读浅绿），容器色取 T30/T90 配对。这样界面里不再出现"某个控件用某个固定 HEX"
 * 的情况——所有颜色都从 colorScheme 语义角色取，亮/暗与可选的高对比变体都一致。
 *
 * 应用本身是常暗工具类界面（息屏省电、录音场景），因此固定使用 darkColorScheme，
 * 不跟随系统亮色，避免录制时白底刺眼。
 *
 * 页面背景为纯黑（#000000），卡片与浮层用中性深灰层级（surfaceContainer*）与黑色区分。
 */
private val Udp2CalDarkColors = darkColorScheme(
    primary = Color(0xFF75E6B5),             // 薄荷绿：深色面上的可读主色
    onPrimary = Color(0xFF123A2C),
    primaryContainer = Color(0xFF1F5D46),
    onPrimaryContainer = Color(0xFFC0F5DD),

    secondary = Color(0xFF8CD6F8),           // 浅青蓝：深色面上的辅助文字/图标
    onSecondary = Color(0xFF003549),
    secondaryContainer = Color(0xFF08718A),  // 青蓝容器（按钮/提示条底色）
    onSecondaryContainer = Color(0xFFD5F1FF),

    tertiary = Color(0xFFF6BD6A),            // 提示/警告
    onTertiary = Color(0xFF412D00),
    tertiaryContainer = Color(0xFF5E4200),
    onTertiaryContainer = Color(0xFFFFDEA8),

    // 停止/错误：低饱和暗红底 + 柔和浅红文字，避免高饱和粉色抢占视觉
    error = Color(0xFFFFB4AB),
    onError = Color(0xFF690005),
    errorContainer = Color(0xFF542E32),
    onErrorContainer = Color(0xFFFFDAD9),

    background = Color(0xFF000000),
    onBackground = Color(0xFFE1E9E4),

    surface = Color(0xFF000000),
    onSurface = Color(0xFFE1E9E4),
    surfaceVariant = Color(0xFF3F4A44),
    onSurfaceVariant = Color(0xFFAAB8B0),
    surfaceTint = Color(0xFF75E6B5),

    inverseSurface = Color(0xFFE1E9E4),
    inverseOnSurface = Color(0xFF2C322E),
    inversePrimary = Color(0xFF006C46),

    outline = Color(0xFF89938C),
    outlineVariant = Color(0xFF3F4A44),
    scrim = Color(0xFF000000),

    // 升降层（M3 用 surface container 层级代替阴影表达高度）：中性深灰，浮于纯黑背景之上
    surfaceBright = Color(0xFF3A3A3A),
    surfaceDim = Color(0xFF000000),
    surfaceContainerLowest = Color(0xFF0A0A0A),
    surfaceContainerLow = Color(0xFF141414),
    surfaceContainer = Color(0xFF1E1E1E),
    surfaceContainerHigh = Color(0xFF282828),
    surfaceContainerHighest = Color(0xFF333333)
)

/** 形状标度：卡片 24/28dp、内部控件 16dp、小元素 8dp */
private val Udp2CalShapes = Shapes(
    extraSmall = androidx.compose.foundation.shape.RoundedCornerShape(4.dp),
    small = androidx.compose.foundation.shape.RoundedCornerShape(8.dp),
    medium = androidx.compose.foundation.shape.RoundedCornerShape(16.dp),
    large = androidx.compose.foundation.shape.RoundedCornerShape(24.dp),
    extraLarge = androidx.compose.foundation.shape.RoundedCornerShape(28.dp)
)

/**
 * 只微调标题字重：M3 默认的 Roboto 字标度在中文下略轻，标题统一提到 Medium/SemiBold
 * 更接近 Android 原生观感；其余字号/行高严格沿用 M3 标度。
 */
private val Udp2CalTypography = Typography().let { base ->
    base.copy(
        headlineSmall = base.headlineSmall.copy(fontWeight = FontWeight.SemiBold),
        titleLarge = base.titleLarge.copy(fontWeight = FontWeight.SemiBold, letterSpacing = 0.5.sp),
        titleMedium = base.titleMedium.mergeWeight(FontWeight.Medium),
        titleSmall = base.titleSmall.mergeWeight(FontWeight.Medium),
        labelLarge = base.labelLarge.copy(fontWeight = FontWeight.Medium)
    )
}

private fun TextStyle.mergeWeight(weight: FontWeight): TextStyle = copy(fontWeight = weight)

@Composable
fun Udp2CalTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = Udp2CalDarkColors,
        typography = Udp2CalTypography,
        shapes = Udp2CalShapes,
        content = content
    )
}
