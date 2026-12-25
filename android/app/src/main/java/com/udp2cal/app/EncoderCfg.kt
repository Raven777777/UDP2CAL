package com.udp2cal.app

/**
 * 编码器参数快照：正向 Opus 参数的**唯一推导点**。
 *
 * 本地编码器（[com.udp2cal.app.native.OpusEncoder]）与发给 Windows 的 CONNECT
 * 负载都从这里取数，不再各自推导「DTX 强制 VBR、VBR 关闭则约束清零」。
 *
 * 旧实现用 `coerceIn(0, 1)` 接受越界值；现在统一为「非 1 即关」（例如
 * `opusDtx = 2` 视为关闭）。合法 0/1 配置下两者完全等价，脏配置下更保守。
 */
internal data class EncoderCfg(
    val bitrateKbps: Int,
    val complexity: Int,
    val signal: Int,
    val bandwidth: Int,
    val dtx: Int,
    val vbr: Int,
    val vbrConstraint: Int,
    val fec: Int,
    val packetLoss: Int,
) {
    companion object {
        fun fromPrefs(): EncoderCfg = deriveEncoderCfg(
            bitrateKbps = Prefs.opusBitrateKbps,
            complexity = Prefs.opusComplexity,
            signal = Prefs.opusSignal,
            bandwidth = Prefs.opusBandwidth,
            dtx = Prefs.opusDtx,
            vbr = Prefs.opusVbr,
            vbrConstraint = Prefs.opusVbrConstraint,
            fec = Prefs.opusFec,
            packetLoss = Prefs.opusPacketLoss,
        )
    }
}

/**
 * 纯推导：把原始配置值归一成一致的编码器快照。
 * * DTX 强制 VBR；
 * * VBR 关闭时 VBR 约束清零；
 * * 码率/复杂度/信号/带宽/FEC/丢包率走与 Prefs 同一套钳制/吸附。
 */
internal fun deriveEncoderCfg(
    bitrateKbps: Int,
    complexity: Int,
    signal: Int,
    bandwidth: Int,
    dtx: Int,
    vbr: Int,
    vbrConstraint: Int,
    fec: Int,
    packetLoss: Int,
): EncoderCfg {
    val dtxOn = if (dtx == 1) 1 else 0
    val vbrOn = if (dtxOn == 1 || vbr == 1) 1 else 0
    return EncoderCfg(
        bitrateKbps = Prefs.sanitizeOpusBitrateKbps(bitrateKbps),
        complexity = Prefs.sanitizeOpusComplexity(complexity),
        signal = Prefs.sanitizeOpusSignal(signal),
        bandwidth = Prefs.sanitizeOpusBandwidth(bandwidth),
        dtx = dtxOn,
        vbr = vbrOn,
        vbrConstraint = if (vbrOn == 1 && vbrConstraint == 1) 1 else 0,
        fec = Prefs.sanitizeOpusFec(fec),
        packetLoss = Prefs.sanitizePacketLoss(packetLoss),
    )
}
