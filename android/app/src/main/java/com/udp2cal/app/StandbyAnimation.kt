package com.udp2cal.app

import androidx.compose.animation.core.InfiniteTransition
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate

/** 原生 Canvas 复刻 android-modern-alwayson.svg：viewBox 1000x2000，中心组 translate(540 990) scale(1.6)。无 WebView。 */
@Composable
internal fun StandbySvgAnimation(modifier: Modifier = Modifier) {
    val transition = rememberInfiniteTransition(label = "standbySvg")
    val squareRotate = transition.svgPhase(18_000, "squareRotate")
    val squareX = transition.svgPhase(13_000, "squareX")
    val squareY = transition.svgPhase(13_000, "squareY")
    val circleX = transition.svgPhase(16_000, "circleX")
    val circleY = transition.svgPhase(16_000, "circleY")
    val circleScale = transition.svgPhase(8_000, "circleScale")
    val dotRadius = transition.svgPhase(5_000, "dotRadius")
    val dotAlpha = transition.svgPhase(5_000, "dotAlpha")
    val smallRotate = transition.svgPhase(14_000, "smallRotate")
    val smallX = transition.svgPhase(11_000, "smallX")
    val smallY = transition.svgPhase(11_000, "smallY")

    Canvas(modifier) {
        drawRect(Color.Black)
        val viewScale = minOf(size.width / 1000f, size.height / 2000f)
        translate(
            left = (size.width - 1000f * viewScale) / 2f,
            top = (size.height - 2000f * viewScale) / 2f
        ) {
            scale(viewScale, pivot = Offset.Zero) {
                translate(540f, 990f) {
                    scale(1.6f, pivot = Offset.Zero) {
                        drawSvgShapes(
                            squareRotate.value, squareX.value, squareY.value,
                            circleX.value, circleY.value, circleScale.value,
                            dotRadius.value, dotAlpha.value,
                            smallRotate.value, smallX.value, smallY.value
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun InfiniteTransition.svgPhase(durationMs: Int, label: String): State<Float> =
    animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(durationMs, easing = LinearEasing), RepeatMode.Restart),
        label = label
    )

private fun DrawScope.drawSvgShapes(
    squareRotatePhase: Float,
    squareXPhase: Float,
    squareYPhase: Float,
    circleXPhase: Float,
    circleYPhase: Float,
    circleScalePhase: Float,
    dotRadiusPhase: Float,
    dotAlphaPhase: Float,
    smallRotatePhase: Float,
    smallXPhase: Float,
    smallYPhase: Float
) {
    // 中央大正方形：rect rotate + 父 g translate
    translate(
        left = svgKeyframe(floatArrayOf(0f, 3f, 0f, -3f, 0f), squareXPhase, ::svgEase),
        top = svgKeyframe(floatArrayOf(0f, -7f, -2f, 5f, 0f), squareYPhase, ::svgEase)
    ) {
        rotate(
            degrees = svgKeyframe(floatArrayOf(10f, 12f, 10f), squareRotatePhase, ::svgEase),
            pivot = Offset.Zero
        ) {
            drawRoundRect(
                brush = Brush.linearGradient(
                    colorStops = SQ_STOPS,
                    start = Offset(-102f, -102f),
                    end = Offset(102f, 102f)
                ),
                topLeft = Offset(-102f, -102f),
                size = Size(204f, 204f),
                cornerRadius = CornerRadius(2f),
                style = Stroke(2.5f)
            )
        }
    }

    // 左上中圆：g translate + additive scale（与 SVG 的变换顺序一致）
    translate(
        left = svgKeyframe(floatArrayOf(0f, 5f, 2f, -4f, 0f), circleXPhase, ::svgEase),
        top = svgKeyframe(floatArrayOf(0f, -7f, -3f, 4f, 0f), circleYPhase, ::svgEase)
    ) {
        scale(
            svgKeyframe(floatArrayOf(1f, 1.025f, 1f), circleScalePhase) { it },
            pivot = Offset.Zero
        ) {
            drawCircle(
                brush = Brush.linearGradient(
                    colorStops = CI_STOPS,
                    start = Offset(-157f, -127f),
                    end = Offset(-13f, 17f)
                ),
                radius = 72f,
                center = Offset(-85f, -55f),
                style = Stroke(2.5f)
            )
        }
    }

    // 右下实心小圆：r/opacity 各自 5s 动画
    val radius = svgKeyframe(floatArrayOf(22f, 24f, 22f), dotRadiusPhase, ::svgEase)
    drawCircle(
        brush = Brush.linearGradient(
            colorStops = DT_STOPS,
            start = Offset(105f - radius, 75f - radius),
            end = Offset(105f + radius, 75f + radius)
        ),
        radius = radius,
        center = Offset(105f, 75f),
        alpha = svgKeyframe(floatArrayOf(.9f, 1f, .9f), dotAlphaPhase) { it }
    )

    // 左下小正方形：g translate + rect rotate（SVG 的旋转中心是组原点）
    translate(
        left = svgKeyframe(floatArrayOf(0f, 5f, 0f, -3f, 0f), smallXPhase, ::svgEase),
        top = svgKeyframe(floatArrayOf(0f, -5f, 0f, 4f, 0f), smallYPhase, ::svgEase)
    ) {
        rotate(
            degrees = svgKeyframe(floatArrayOf(-2f, 2f, -2f), smallRotatePhase) { it },
            pivot = Offset.Zero
        ) {
            drawRoundRect(
                brush = Brush.linearGradient(
                    colorStops = SS_STOPS,
                    start = Offset(-180f, 110f),
                    end = Offset(-146f, 144f)
                ),
                topLeft = Offset(-180f, 110f),
                size = Size(34f, 34f),
                cornerRadius = CornerRadius(1f),
                style = Stroke(2.5f)
            )
        }
    }
}

/** 等分关键帧采样：phase 为 0..1，ease 只在每一段内生效（对应 SVG keySplines）。 */
internal fun svgKeyframe(values: FloatArray, phase: Float, ease: (Float) -> Float): Float {
    val last = values.lastIndex
    val p = (phase * last).coerceIn(0f, last.toFloat())
    val index = minOf(p.toInt(), last - 1)
    val t = ease((p - index).coerceIn(0f, 1f))
    return values[index] + (values[index + 1] - values[index]) * t
}

/** SVG keySplines=".45 0 .55 1"：求 x(u)=t 的 u，再取 y(u)。 */
internal fun svgEase(t: Float): Float {
    var lo = 0f
    var hi = 1f
    repeat(16) {
        val mid = (lo + hi) / 2f
        if (bezier(mid, .45f, .55f) < t) lo = mid else hi = mid
    }
    return bezier((lo + hi) / 2f, 0f, 1f)
}

private fun bezier(u: Float, c1: Float, c2: Float): Float {
    val v = 1f - u
    return 3f * v * v * u * c1 + 3f * v * u * u * c2 + u * u * u
}

private val SQ_STOPS = arrayOf(
    0f to Color(0xFF36D0F5),
    .48f to Color(0xFF718CF5),
    1f to Color(0xFFD94AD8)
)
private val CI_STOPS = arrayOf(0f to Color(0xFF20C9F0), 1f to Color(0xFF62E99B))
private val DT_STOPS = arrayOf(0f to Color(0xFFFF9B83), .5f to Color(0xFFE77BD9), 1f to Color(0xFF9669F5))
private val SS_STOPS = arrayOf(0f to Color(0xFFFF966B), 1f to Color(0xFFF2DF42))
