package com.udp2cal.app

import android.content.Context
import android.content.SharedPreferences
import kotlin.math.abs

object Prefs {
    private const val NAME = "udp2cal_prefs"

    internal fun sanitizeOpusComplexity(value: Int): Int = value.coerceIn(1, 10)

    /** 麦克风音源码：UI/ForwardLink 使用 3001..3004（与 Opus signal 枚举 0..2 的映射见 ControlLoop）。 */
    internal fun sanitizeOpusSignal(value: Int): Int = if (value in 3001..3004) value else 3002

    /** 带宽码：UI/mapBandwidth 使用 1101..1105（WB 建议 MB；非法值回落到全频 1105）。 */
    internal fun sanitizeOpusBandwidth(value: Int): Int = if (value in 1101..1105) value else 1105

    /** FEC 档位 0..2（0=关，非零=开；JNI OPUS_SET_INBAND_FEC 只认非零语义）。 */
    internal fun sanitizeOpusFec(value: Int): Int = value.coerceIn(0, 2)

    /** 0/1 开关：只有恰好 1 视为开（与 EncoderCfg「非 1 即关」的约定一致）。 */
    internal fun sanitizeFlag01(value: Int): Int = if (value == 1) 1 else 0

    internal fun sanitizePacketLoss(value: Int): Int = value.coerceIn(0, 100)

    /**
     * 水位目标吸附到主页滑块的五档 [Udp2CalProtocol.WATER_TARGET_STEPS_MS]。
     * 历史配置/测试可能写入 150/600 等非档位值；不吸附会让滑块位置与实际值不一致。
     * 等距时取较小档（与码率吸附一致）。
     */
    internal fun sanitizeWaterTargetMs(value: Int): Int =
        Udp2CalProtocol.WATER_TARGET_STEPS_MS.minByOrNull { abs(it - value) }
            ?: Udp2CalProtocol.WATER_TARGET_MS

    internal fun sanitizeOpusBitrateKbps(value: Int): Int {
        val snapped = Udp2CalProtocol.snapBitrateKbps(value.coerceIn(0, Udp2CalProtocol.BITRATE_MAX_KBPS))
        return if (snapped > 0) snapped else DEFAULT_BITRATE_KBPS
    }

    /** 编码复杂度默认档位 */
    const val DEFAULT_OPUS_COMPLEXITY = 3

    /** 码率默认档位（自动档已移除，新装与旧版"自动"都落到这里） */
    const val DEFAULT_BITRATE_KBPS = 128

    /** 主线程 init、工作线程读取；volatile 保证安全发布 */
    @Volatile private lateinit var prefs: SharedPreferences

    fun init(ctx: Context) {
        prefs = ctx.applicationContext.getSharedPreferences(NAME, Context.MODE_PRIVATE)
    }

    /** JVM 单测注入内存 SharedPreferences（不触碰 Android 框架） */
    internal fun bindForTest(sharedPreferences: SharedPreferences) {
        prefs = sharedPreferences
    }

    /** 供 attachBaseContext 在 init 之前读取界面语言；空串 = 跟随系统。 */
    internal fun savedLanguage(ctx: Context): String =
        ctx.getSharedPreferences(NAME, Context.MODE_PRIVATE)
            .getString("language", "") ?: ""

    var language: String
        get() = prefs.getString("language", "") ?: ""
        set(v) = prefs.edit().putString("language", v).apply()

    var targetIp: String
        get() = prefs.getString("target_ip", "192.168.1.100") ?: "192.168.1.100"
        set(v) = prefs.edit().putString("target_ip", v).apply()

    var targetPort: Int
        get() = prefs.getInt("target_port", Udp2CalProtocol.DEFAULT_LISTEN_PORT)
        set(v) = prefs.edit().putInt("target_port", v).apply()

    /** Last discovered Windows identity; blank for manually configured targets. */
    var targetDeviceId: String
        get() = prefs.getString("target_device_id", "") ?: ""
        set(v) = prefs.edit().putString("target_device_id", v).apply()

    /**
     * 发现时命中 PC 的 Wi-Fi 候选网络句柄（`Network.networkHandle`）；
     * 0 表示未指定（手动配置或旧配置），连接时按既有候选排序取首个。
     * 句柄可能随网络重建变化，连接时匹配不到会回退默认候选。
     */
    var targetNetworkHandle: Long
        get() = prefs.getLong("target_network_handle", 0L)
        set(v) = prefs.edit().putLong("target_network_handle", v).apply()

    var testToneMode: Boolean
        get() = prefs.getBoolean("test_tone", false)
        set(v) = prefs.edit().putBoolean("test_tone", v).apply()

    // ── Opus 编码器设置 ──
    var opusComplexity: Int
        get() = sanitizeOpusComplexity(
            prefs.getInt("opus_complexity", DEFAULT_OPUS_COMPLEXITY)
        )
        set(v) = prefs.edit()
            .putInt("opus_complexity", sanitizeOpusComplexity(v))
            .apply()

    var opusSignal: Int
        get() = sanitizeOpusSignal(prefs.getInt("opus_signal", 3002)) // OPUS_SIGNAL_MUSIC (默认音乐)
        set(v) = prefs.edit().putInt("opus_signal", sanitizeOpusSignal(v)).apply()

    var opusBandwidth: Int
        get() = sanitizeOpusBandwidth(prefs.getInt("opus_bandwidth", 1105)) // OPUS_BANDWIDTH_FULLBAND
        set(v) = prefs.edit().putInt("opus_bandwidth", sanitizeOpusBandwidth(v)).apply()

    var opusDtx: Int
        get() = sanitizeFlag01(prefs.getInt("opus_dtx", 0)) // 0=OFF, 1=ON
        set(v) = prefs.edit().putInt("opus_dtx", sanitizeFlag01(v)).apply()

    var opusVbr: Int
        get() = sanitizeFlag01(prefs.getInt("opus_vbr", 0)) // 0=CBR, 1=VBR
        set(v) = prefs.edit().putInt("opus_vbr", sanitizeFlag01(v)).apply()

    var opusBitrateKbps: Int
        // 只有具体档位（64/128/256/384/512），自动档已移除。
        // 读出/写入都吸附：历史配置里的 768/960/1000 归一到 512，
        // 旧的"自动(0)"归一到默认 128 —— 否则五档滑块会停在非法位置。
        get() = sanitizeOpusBitrateKbps(prefs.getInt("opus_bitrate_kbps", DEFAULT_BITRATE_KBPS))
        set(v) = prefs.edit()
            .putInt("opus_bitrate_kbps", sanitizeOpusBitrateKbps(v))
            .apply()

    var opusFec: Int
        // 默认开（2 = UI 勾选；0 = 关）
        get() = sanitizeOpusFec(prefs.getInt("opus_fec", 2))
        set(v) = prefs.edit().putInt("opus_fec", sanitizeOpusFec(v)).apply()

    var opusPacketLoss: Int
        // 默认 5%：与 FEC 一起生成 LBRR 冗余。
        get() = sanitizePacketLoss(prefs.getInt("opus_packet_loss", 5))
        set(v) = prefs.edit().putInt("opus_packet_loss", sanitizePacketLoss(v)).apply()

    var opusVbrConstraint: Int
        get() = sanitizeFlag01(prefs.getInt("opus_vbr_constraint", 0)) // 0=无约束, 1=约束（不超码率）
        set(v) = prefs.edit().putInt("opus_vbr_constraint", sanitizeFlag01(v)).apply()

    // ═══ 接收侧调参 ═══
    /** 反向串流（PC→手机）目标总水位（ms），由主页五档滑块写入；读出/写入均吸附到档位。 */
    var waterTargetMs: Int
        get() = sanitizeWaterTargetMs(prefs.getInt("water_target_ms", Udp2CalProtocol.WATER_TARGET_MS))
        set(v) = prefs.edit()
            .putInt("water_target_ms", sanitizeWaterTargetMs(v))
            .apply()

    // ═══ P2P 独占通信配置 ═══
    var deviceId: String
        get() = prefs.getString("device_id", "") ?: ""
        set(v) = prefs.edit().putString("device_id", v).apply()
}
