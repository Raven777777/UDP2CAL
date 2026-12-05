package com.udp2cal.app

/**
 * 解析连接目标：IP 去空白后不能为空；端口留空取默认端口，否则必须在 1..65535。
 * 返回 (去空白的 IP, 端口)；非法输入返回 null，调用方据此禁用「开始」。
 * 纯 Kotlin，不碰 Android 类，便于 JVM 单测。
 */
internal fun parseTarget(ip: String, portText: String): Pair<String, Int>? {
    val host = ip.trim()
    if (host.isEmpty()) return null
    val text = portText.trim()
    val port = if (text.isEmpty()) Udp2CalProtocol.DEFAULT_LISTEN_PORT else text.toIntOrNull() ?: return null
    return if (port in 1..65535) host to port else null
}
