package com.udp2cal.app.service

import android.util.Log
import com.udp2cal.app.DiscoveryManager
import com.udp2cal.app.EncoderCfg
import com.udp2cal.app.Prefs
import com.udp2cal.app.R
import com.udp2cal.app.Udp2CalProtocol
import com.udp2cal.app.UdpSender
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import java.net.DatagramPacket
import kotlin.coroutines.coroutineContext

/**
 * CONNECT `opus_flags` 推导（规范 §5.4）：
 * bit0=VBR，bit1=DTX，bit2=VBR 约束，bit3=FEC。
 * * DTX 强制 VBR（即使调用方直接构造 EncoderCfg 未归一）；
 * * VBR 约束只在 VBR 开启时置位；
 * * FEC 位由 `fec > 0` 决定。
 */
internal fun connectOpusFlags(cfg: EncoderCfg): Int {
    val vbrOn = cfg.vbr == 1 || cfg.dtx == 1
    var flags = 0
    if (vbrOn) flags = flags or Udp2CalProtocol.OPUS_FLAG_VBR
    if (cfg.dtx == 1) flags = flags or Udp2CalProtocol.OPUS_FLAG_DTX
    if (vbrOn && cfg.vbrConstraint == 1) flags = flags or Udp2CalProtocol.OPUS_FLAG_VBR_CONSTRAINT
    if (cfg.fec > 0) flags = flags or Udp2CalProtocol.OPUS_FLAG_FEC
    return flags
}

/**
 * 构造 CONNECT 负载（纯函数，便于表驱动单测）。
 *
 * @return 15 字节负载；配置不合法（`ConnectPayload.isValid()` 为 false）
 *         或原生编码返回 null 时返回 null——调用方必须跳过本次发送，
 *         不得伪造全零/非法负载。
 */
internal fun buildConnectPayloadFor(
    reversePort: Int,
    forwardSsrc: Int,
    cfg: EncoderCfg,
): ByteArray? {
    val payload = Udp2CalProtocol.ConnectPayload(
        reversePort = reversePort,
        forwardSsrc = forwardSsrc,
        payloadType = Udp2CalProtocol.OPUS_PAYLOAD_TYPE,
        frameMs = Udp2CalProtocol.OPUS_FRAME_MS,
        complexity = cfg.complexity,
        signal = mapSignal(cfg.signal),
        bandwidth = mapBandwidth(cfg.bandwidth),
        opusFlags = connectOpusFlags(cfg),
        // 码率归一：0（自动）→ 512，>512 → 512（规范 §5.4）
        bitrateKbps = Udp2CalProtocol.clampBitrateKbps(cfg.bitrateKbps),
        packetLoss = cfg.packetLoss,
    )
    if (!payload.isValid()) return null
    return payload.encode()
}

/**
 * 控制环退出时是否应复位共享状态总线上的连接态：
 * 仅当本环确实建立过连接（`connected`）且仍属于当前会话时才写。
 * 旧会话的 controlJob 若因收尾 join 超时而滞留，其 finally 迟到执行时
 * 必须放弃写入，避免覆盖新会话已发布的状态。
 */
internal fun shouldResetControlStatusOnExit(connected: Boolean, isCurrentSession: Boolean): Boolean =
    connected && isCurrentSession

/**
 * 控制面：CONNECT 保活 + ACK 状态 + 反向开关。
 *
 * 只读 UdpSender 的 ACK/SSRC 状态，把反向动作全部交给 [ReverseLink]；
 * 自身不持有任何跨协程状态。
 */
internal class ControlLoop(
    private val sender: UdpSender,
    private val status: StatusBus,
    private val reverse: ReverseLink,
    /** Wi-Fi 断网等待恢复期间保留更具指导性的提示，不被通用“已断开”覆盖 */
    private val isWifiAwaitingReconnect: () -> Boolean,
    /** 退出复位前确认本控制环仍属当前会话（默认恒真，兼容既有测试注入） */
    private val isCurrentSession: () -> Boolean = { true },
    /**
     * 未绑定默认路由会话在当前默认路由为蜂窝/无法确认时为 true：
     * 控制环在发送下一包 CONNECT 之前中止（先回调 [onUnboundSessionUnsafe] 再 return）。
     */
    private val isUnboundSessionUnsafe: () -> Boolean = { false },
    private val onUnboundSessionUnsafe: () -> Unit = {},
) {
    companion object {
        private const val TAG = SERVICE_TAG

        /** ACK 轮询周期：只用于检测连接状态与发送保活 */
        private const val TICK_MS = 200L
    }

    suspend fun run() {
        var connected = false
        var sinceConnect = 0L
        var invalidPayloadLogged = false
        var invalidControlLogged = false
        // CONNECT 每秒按当前 reversePort/forwardSsrc 重建负载；包对象复用，
        // 只换数据与长度（发送时 send 会补上目标地址）。
        val connectPacket = DatagramPacket(ByteArray(0), 0)
        try {
            while (coroutineContext.isActive) {
                if (sinceConnect <= 0) {
                    // 未绑定默认路由且默认路由切到蜂窝/无法确认：先中止并不发 CONNECT，
                    // 避免任何控制包被系统默认路由交给移动数据（finally 复位连接态）。
                    // 回调与谓词探测之间路由可能已恢复安全（回调重新探测后不 park）：
                    // 必须复查，不能无条件 return，否则控制环退出而采集继续（半死会话）。
                    // park 成功会取消 captureJob（本控制环随之取消）→ isActive=false；
                    // 路由已安全 → 谓词为 false，继续下一包 CONNECT；仍不安全且未 park
                    // （极端竞态）则退出，绝不继续发包。
                    if (isUnboundSessionUnsafe()) {
                        onUnboundSessionUnsafe()
                        if (!coroutineContext.isActive || isUnboundSessionUnsafe()) return
                    }
                    val payload = buildConnectPayload()
                    if (payload != null) {
                        invalidPayloadLogged = false
                        val packet = Udp2CalProtocol.buildControl(
                            Udp2CalProtocol.TYPE_CONNECT,
                            DiscoveryManager.getOrCreateDeviceId(),
                            payload
                        )
                        if (packet != null) {
                            invalidControlLogged = false
                            connectPacket.data = packet
                            connectPacket.length = packet.size
                            sender.send(connectPacket)
                        } else if (!invalidControlLogged) {
                            invalidControlLogged = true
                            Log.w(TAG, "CONNECT 控制包构造失败，跳过发送")
                        }
                    } else if (!invalidPayloadLogged) {
                        invalidPayloadLogged = true
                        Log.w(TAG, "CONNECT 负载无效（配置越界/编码失败），跳过发送")
                    }
                    sinceConnect = 1000
                }
                sinceConnect -= TICK_MS

                val fresh = sender.isAckFresh()
                if (fresh != connected) {
                    // 取消后不再写状态：停止/重建时由会话收尾落终态，避免旧控制环
                    // 把“已断开”错误写进停止后的状态总线。
                    if (!coroutineContext.isActive) break
                    connected = fresh
                    if (fresh) {
                        // 取消后不再写“已连接”：停止/park 收尾可能已落终态
                        if (!coroutineContext.isActive) break
                        status.update {
                            it.copy(connected = true, errorRes = 0, errorArgs = emptyList())
                        }
                    } else {
                        // 写断连态前复核取消与默认路由安全：控制环可能在 isActive 检查后
                        // 到此处之间被 park 取消（park 已落 status_cellular_blocked 并
                        // 取消 captureJob），不得再用通用断连错误覆盖 park 终态。
                        // park 成功 → isActive=false 直接退出；路由已恢复安全 → 谓词为
                        // false，正常写入断连态；仍不安全 → 交给 park 路径，不写通用错误。
                        if (isUnboundSessionUnsafe()) {
                            onUnboundSessionUnsafe()
                            if (!coroutineContext.isActive) break
                        }
                        if (isUnboundSessionUnsafe()) break
                        if (!coroutineContext.isActive) break
                        status.update {
                            it.copy(
                                connected = false, reverseAudio = false,
                                errorRes = if (isWifiAwaitingReconnect()) {
                                    R.string.status_wifi_lost
                                } else {
                                    R.string.status_disconnected_waiting
                                },
                                errorArgs = emptyList(),
                            )
                        }
                        reverse.resetSession()
                        // ACK 超时说明旧会话已不可用：换一个正向 SSRC，让对端在
                        // 下一次 CONNECT 时走显式新会话路径（清抖动缓冲/重建反向流）。
                        sender.regenerateForwardSsrc()
                    }
                }

                if (connected) reverse.applyRemoteSsrc(sender.reverseSsrc)

                delay(TICK_MS)
            }
        } finally {
            // 控制环退出（停止/取消/异常）时复位它维护的连接态：否则旧会话的
            // connected 会残留在状态总线（重启/连接失败窗口会误报“已连接”）。
            // 会话已换代时不得写入：旧控制环滞留后的迟到收尾会覆盖新会话状态。
            if (shouldResetControlStatusOnExit(connected, isCurrentSession())) {
                status.update { it.copy(connected = false, reverseAudio = false) }
            }
        }
    }

    /** CONNECT 负载固定 15 字节；Opus 参数只描述**反向**（Windows 编码器） */
    private fun buildConnectPayload(): ByteArray? {
        // 自动档已移除：始终发送具体档位（0 仅作跨版本兼容保留在协议里）
        val cfg = EncoderCfg.fromPrefs()
        return buildConnectPayloadFor(sender.reversePort, sender.forwardSsrc, cfg)
    }
}

// CONNECT 参数 → Opus 枚举：内部协议码固定，未知值保守地按音乐/全带宽处理。
internal fun mapSignal(sig: Int): Int = when (sig) {
    3001 -> 1 // OPUS_SIGNAL_VOICE
    else -> 2 // OPUS_SIGNAL_MUSIC（3002/3003/3004 均按音乐信号提示编码器）
}

internal fun mapBandwidth(bw: Int): Int = when (bw) {
    1101 -> 0
    1102 -> 1
    1103 -> 2
    1104 -> 3
    else -> 4
}
