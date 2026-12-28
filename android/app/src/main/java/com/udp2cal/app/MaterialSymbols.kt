package com.udp2cal.app

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.unit.dp

@Suppress("CheckReturnValue")
val AutorenewIcon: ImageVector by lazy {
        ImageVector.Builder(
            name = "autorenew",
            defaultWidth = 40.dp,
            defaultHeight = 40.dp,
            viewportWidth = 40f,
            viewportHeight = 40f,
        )
            .apply {
                path(
                    fill = SolidColor(Color.Black),
                    fillAlpha = 1f,
                    stroke = null,
                    strokeAlpha = 1f,
                    strokeLineWidth = 1f,
                    strokeLineCap = StrokeCap.Butt,
                    strokeLineJoin = StrokeJoin.Bevel,
                    strokeLineMiter = 1f,
                    pathFillType = PathFillType.Companion.NonZero,
                ) {
                    moveTo(8.28f, 26.39f)
                    quadTo(7.42f, 24.86f, 7.04f, 23.29f)
                    reflectiveQuadTo(6.67f, 20.08f)
                    quadToRelative(0f, -5.5f, 3.92f, -9.43f)
                    reflectiveQuadTo(20f, 6.72f)
                    horizontalLineToRelative(1.29f)
                    lineTo(18.18f, 3.61f)
                    lineTo(20.04f, 1.75f)
                    lineTo(26.4f, 8.11f)
                    lineToRelative(-6.36f, 6.36f)
                    lineTo(18.15f, 12.58f)
                    lineTo(21.24f, 9.5f)
                    horizontalLineTo(20f)
                    quadToRelative(-4.36f, 0f, -7.46f, 3.1f)
                    reflectiveQuadToRelative(-3.1f, 7.48f)
                    quadToRelative(0f, 1.17f, 0.24f, 2.24f)
                    reflectiveQuadToRelative(0.62f, 2.04f)
                    lineTo(8.28f, 26.39f)
                    close()
                    moveTo(19.9f, 38.33f)
                    lineTo(13.54f, 31.97f)
                    lineTo(19.9f, 25.61f)
                    lineToRelative(1.86f, 1.86f)
                    lineToRelative(-3.11f, 3.11f)
                    horizontalLineTo(20f)
                    quadToRelative(4.36f, 0f, 7.46f, -3.1f)
                    reflectiveQuadTo(30.56f, 20f)
                    quadToRelative(0f, -1.17f, -0.22f, -2.24f)
                    reflectiveQuadTo(29.67f, 15.72f)
                    lineToRelative(2.03f, -2.03f)
                    quadToRelative(0.86f, 1.53f, 1.25f, 3.1f)
                    reflectiveQuadTo(33.33f, 20f)
                    quadToRelative(0f, 5.5f, -3.92f, 9.43f)
                    reflectiveQuadTo(20f, 33.36f)
                    horizontalLineTo(18.65f)
                    lineToRelative(3.11f, 3.11f)
                    lineTo(19.9f, 38.33f)
                    close()
                }
            }
            .build()
}

/** Material Symbols: play_arrow（24dp） */
val PlayArrowIcon: ImageVector by lazy {
    ImageVector.Builder(
        name = "play_arrow",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    )
        .apply {
            path(
                fill = SolidColor(Color.Black),
                fillAlpha = 1f,
                stroke = null,
                strokeAlpha = 1f,
                strokeLineWidth = 1f,
                strokeLineCap = StrokeCap.Butt,
                strokeLineJoin = StrokeJoin.Bevel,
                strokeLineMiter = 1f,
                pathFillType = PathFillType.Companion.NonZero,
            ) {
                moveTo(8f, 6.82f)
                verticalLineTo(17.18f)
                quadToRelative(0f, 0.79f, 0.64f, 1.16f)
                quadToRelative(0.64f, 0.37f, 1.36f, -0.09f)
                lineToRelative(8.1f, -5.18f)
                quadToRelative(0.56f, -0.37f, 0.56f, -1.07f)
                quadToRelative(0f, -0.7f, -0.56f, -1.07f)
                lineToRelative(-8.1f, -5.18f)
                quadToRelative(-0.72f, -0.46f, -1.36f, -0.09f)
                quadToRelative(-0.64f, 0.37f, -0.64f, 1.16f)
                close()
            }
        }
        .build()
}

/** Material Symbols: settings（24dp，齿轮） */
val SettingsIcon: ImageVector by lazy {
    ImageVector.Builder(
        name = "settings",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    )
        .addPath(
            pathData = addPathNodes(
                "M19.14,12.94c0.04,-0.3 0.06,-0.61 0.06,-0.94c0,-0.32 -0.02,-0.64 -0.07,-0.94" +
                    "l2.03,-1.58c0.18,-0.14 0.23,-0.41 0.12,-0.61l-1.92,-3.32" +
                    "c-0.12,-0.22 -0.37,-0.29 -0.59,-0.22l-2.39,0.96c-0.5,-0.38 -1.03,-0.7 -1.62,-0.94" +
                    "l-0.36,-2.54c-0.04,-0.24 -0.24,-0.41 -0.48,-0.41h-3.84c-0.24,0 -0.43,0.17 -0.47,0.41" +
                    "l-0.36,2.54c-0.59,0.24 -1.13,0.57 -1.62,0.94l-2.39,-0.96c-0.22,-0.08 -0.47,0 -0.59,0.22" +
                    "l-1.92,3.32c-0.12,0.21 -0.08,0.47 0.12,0.61l2.03,1.58c-0.05,0.3 -0.09,0.63 -0.09,0.94" +
                    "s0.02,0.64 0.07,0.94l-2.03,1.58c-0.18,0.14 -0.23,0.41 -0.12,0.61l1.92,3.32" +
                    "c0.12,0.22 0.37,0.29 0.59,0.22l2.39,-0.96c0.5,0.38 1.03,0.7 1.62,0.94l0.36,2.54" +
                    "c0.05,0.24 0.24,0.41 0.48,0.41h3.84c0.24,0 0.44,-0.17 0.47,-0.41l0.36,-2.54" +
                    "c0.59,-0.24 1.13,-0.56 1.62,-0.94l2.39,0.96c0.22,0.08 0.47,0 0.59,-0.22l1.92,-3.32" +
                    "c0.12,-0.22 0.07,-0.47 -0.12,-0.61l-2.01,-1.58z" +
                    "M12,15.6c-1.98,0 -3.6,-1.62 -3.6,-3.6s1.62,-3.6 3.6,-3.6s3.6,1.62 3.6,3.6S13.98,15.6 12,15.6z"
            ),
            fill = SolidColor(Color.Black),
            fillAlpha = 1f,
            stroke = null,
            strokeAlpha = 1f,
            strokeLineWidth = 1f,
            strokeLineCap = StrokeCap.Butt,
            strokeLineJoin = StrokeJoin.Bevel,
            strokeLineMiter = 1f,
            pathFillType = PathFillType.Companion.NonZero,
        )
        .build()
}

/** Material Symbols: stop（24dp，圆角方块） */
val StopIcon: ImageVector by lazy {
    ImageVector.Builder(
        name = "stop",
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    )
        .apply {
            path(
                fill = SolidColor(Color.Black),
                fillAlpha = 1f,
                stroke = null,
                strokeAlpha = 1f,
                strokeLineWidth = 1f,
                strokeLineCap = StrokeCap.Butt,
                strokeLineJoin = StrokeJoin.Bevel,
                strokeLineMiter = 1f,
                pathFillType = PathFillType.Companion.NonZero,
            ) {
                moveTo(8f, 6f)
                horizontalLineTo(16f)
                quadToRelative(2f, 0f, 2f, 2f)
                verticalLineTo(16f)
                quadToRelative(0f, 2f, -2f, 2f)
                horizontalLineTo(8f)
                quadToRelative(-2f, 0f, -2f, -2f)
                verticalLineTo(8f)
                quadToRelative(0f, -2f, 2f, -2f)
                close()
            }
        }
        .build()
}
