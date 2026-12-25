package com.udp2cal.app

import com.udp2cal.app.native.ProtocolNative
import java.util.concurrent.atomic.AtomicLong

/**
 * 相位连续的多相 FIR 重采样器（JNI 胶水）。
 *
 * 算法只有一份：`protocol/resampler.rs`。Windows 播放（`audio.rs`）、Windows
 * 采集（`capture.rs`）直接调用它，Android 经 [ProtocolNative] 调用同一段
 * 机器码；本类只剩句柄与缓冲管理，不再参与任何 DSP 计算。
 *
 * 为什么不用两点线性插值：它的幅度响应是 |cos(ω/2)|，相位差半个样本时
 * 12 kHz 掉 3 dB、24 kHz 全陷。而比率微调让相位以 u×Fs 持续扫掠，于是
 * 那 3 dB 变成常年高频颤动（u=0.5% 时约 240 Hz）。多相 FIR 把插值误差
 * 变成纯相位表密度问题（1/(2×32) = 0.016 样本），与比率无关。
 *
 * 句柄在 [close] 后不得再用；反向播放循环退出时必须调用（每连接新建一个）。
 */
class StreamResampler(private val channels: Int = 2) : AutoCloseable {

    private val handle = AtomicLong(
        ProtocolNative.rsCreate(channels).also {
            check(it != 0L) { "channels 必须在 1..=32：$channels" }
        }
    )

    /** 当前句柄；0 表示已 close（并发 close 只会有一个线程摘到非 0 值）。 */
    private val h: Long get() = handle.get()

    /** 输出（交错 short）；按 `rsMaxOutputShorts` 的全局最坏上界分配 */
    private val out = ShortArray(ProtocolNative.rsMaxOutputShorts(handle.get()))

    /** 当前实际使用的比率：`源/设备 × (1 + adjust)` */
    val ratio: Double
        get() = ProtocolNative.rsRatio(alive())

    /** 输出缓冲（[process] 的返回值是**short 个数**，不是帧数） */
    fun buffer(): ShortArray = out

    /** 源采样率变化：重建比率并清空历史（换了一条输入时间线） */
    fun setSourceRate(sourceRate: Int, deviceRate: Int) {
        ProtocolNative.rsSetSourceRate(alive(), sourceRate, deviceRate)
    }

    /** 比率微调（±0.5%），由漂移控制器每 10 ms 更新一次；钳位在 Rust 侧 */
    fun setAdjust(u: Double) {
        ProtocolNative.rsSetAdjust(alive(), u)
    }

    /** 清空相位与历史（下一次输出从静音淡入，与全新实例逐样本一致） */
    fun reset() {
        ProtocolNative.rsReset(alive())
    }

    /**
     * 重采样 [frames] 帧（交错、每帧 [channels] 个 short）。
     *
     * `offset` 是 [src] 中第一个样本的下标（单位：short）。
     * `frames` 必须在 `0..=CAPACITY_FRAMES`；越界（负值或超过上界）时 native 返回
     * `-1`，本方法抛出 [IllegalStateException]，且**不改变**重采样器状态（后续正常
     * 输入输出与从未调用过非法参数一致）。
     *
     * 输出写入内部 [buffer]：JNI 侧按本次 `frames` 的最坏输出上界校验容量，但仍
     * 不超过 `rsMaxOutputShorts`（按 `CAPACITY_FRAMES` 分配的最大缓冲）。
     *
     * @return 写入 [buffer] 的 short 个数（0 表示本块没有输出）
     */
    fun process(src: ShortArray, offset: Int, frames: Int): Int {
        val n = ProtocolNative.rsProcess(alive(), src, offset, frames, out)
        check(n >= 0) {
            "重采样器调用失败（frames=$frames, src=${src.size}, out=${out.size}）"
        }
        return n
    }

    /**
     * 释放 native 句柄。幂等且线程安全：`getAndSet(0)` 保证并发 `close()` 只有
     * 一个线程调用 destroy；之后任何方法调用都会看到 `alive()` 抛出
     * [IllegalStateException]（或 native 查不到句柄而返回失败），不会 UAF。
     */
    override fun close() {
        val old = handle.getAndSet(0L)
        if (old != 0L) ProtocolNative.rsDestroy(old)
    }

    @Suppress("deprecation")
    protected fun finalize() {
        close()
    }

    private fun alive(): Long {
        val current = h
        check(current != 0L) { "StreamResampler 已释放" }
        return current
    }

    companion object {
        /** 单次 [process] 允许的最大输入帧数；由 Rust 导出，防止两端常量漂移 */
        val CAPACITY_FRAMES: Int = ProtocolNative.rsMaxInputFrames()
    }
}
