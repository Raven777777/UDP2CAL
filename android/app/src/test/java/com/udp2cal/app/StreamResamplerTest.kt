package com.udp2cal.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamResamplerTest {
    @Test
    fun process_fullBlockAtMinimumRatio_fitsOutputBuffer() {
        StreamResampler(channels = 2).use { resampler ->
            resampler.setSourceRate(sourceRate = 100, deviceRate = 1000)
            resampler.setAdjust(-0.005)

            val input = ShortArray(StreamResampler.CAPACITY_FRAMES * 2)
            val outputShorts = resampler.process(
                input,
                offset = 0,
                frames = StreamResampler.CAPACITY_FRAMES,
            )

            assertTrue(
                "minimum supported ratio should expand a full input block",
                outputShorts > 0,
            )
            assertTrue(
                "returned length must fit the exposed output buffer",
                outputShorts <= resampler.buffer().size,
            )
        }
    }

    @Test
    fun reset_restartsLikeFreshInstance() {
        val input = ShortArray(960) { i ->
            (kotlin.math.sin(2.0 * Math.PI * 440.0 * i / 48000.0) * 12000.0).toInt().toShort()
        }
        StreamResampler(2).use { used ->
            used.setSourceRate(48000, 44100)
            // 先跑一段真实输入，确保 reset 必须清掉上一段残留的相位与历史
            used.process(ShortArray(960) { 1000 }, 0, 480)
            used.reset()

            StreamResampler(2).use { fresh ->
                fresh.setSourceRate(48000, 44100)
                val nUsed = used.process(input, 0, 480)
                val nFresh = fresh.process(input, 0, 480)
                assertEquals("reset 后首块输出长度必须与全新实例一致", nFresh, nUsed)
                assertArrayEquals(
                    "reset 后输出必须与全新实例逐样本一致",
                    fresh.buffer().copyOf(nFresh),
                    used.buffer().copyOf(nUsed),
                )
            }
        }
    }

    @Test
    fun setSourceRateBackTo48k_thenResetMatchesFresh() {
        // 先切到 96k→48k（比率 2.0：96 抽头、97 帧历史），喂入足够帧让状态与
        // 历史充分建立，再切回 48k→48k（缩回 48 抽头、49 帧历史）并 reset，
        // 输出必须与全新 48k→48k 实例逐样本一致。
        val input = ShortArray(960) { 500 }
        StreamResampler(2).use { r ->
            r.setSourceRate(96000, 48000)
            assertEquals(2.0, r.ratio, 1e-12)
            val block = ShortArray(960 * 2) { 500 }
            repeat(2) { r.process(block, 0, 960) }
            r.setSourceRate(48000, 48000)
            assertEquals(1.0, r.ratio, 1e-12)
            r.reset()

            StreamResampler(2).use { fresh ->
                fresh.setSourceRate(48000, 48000)
                val n = r.process(input, 0, 480)
                val m = fresh.process(input, 0, 480)
                assertEquals("切回 48k→48k 并 reset 后应与全新实例一致", m, n)
                assertArrayEquals(
                    "切回 48k→48k 并 reset 后输出样本应一致",
                    fresh.buffer().copyOf(m),
                    r.buffer().copyOf(n),
                )
            }
        }
    }

    @Test
    fun invalidFramesFailWithoutChangingState() {
        val input = ShortArray(StreamResampler.CAPACITY_FRAMES * 2) { i ->
            ((i % 2000) - 1000).toShort()
        }
        StreamResampler(2).use { r ->
            r.setSourceRate(48000, 44100)
            assertThrows(IllegalStateException::class.java) { r.process(input, 0, -1) }
            assertThrows(IllegalStateException::class.java) {
                r.process(input, 0, StreamResampler.CAPACITY_FRAMES + 1)
            }
            val n = r.process(input, 0, 480)

            StreamResampler(2).use { fresh ->
                fresh.setSourceRate(48000, 44100)
                val m = fresh.process(input, 0, 480)
                assertEquals("非法 frames 不得改变后续输出长度", m, n)
                assertArrayEquals(
                    "非法 frames 不得改变后续输出样本",
                    fresh.buffer().copyOf(m),
                    r.buffer().copyOf(n),
                )
            }
        }
    }

    @Test
    fun close_isIdempotentAndRejectsLaterUse() {
        val r = StreamResampler(2)
        r.close()
        r.close()
        assertThrows(IllegalStateException::class.java) { r.process(ShortArray(4), 0, 2) }
        assertThrows(IllegalStateException::class.java) { r.reset() }
    }

    @Test
    fun close_fromConcurrentThreadsDoesNotCrash() {
        repeat(10) {
            val r = StreamResampler(2)
            val threads = List(4) { Thread { r.close() } }
            threads.forEach { it.start() }
            threads.forEach { it.join() }
            assertThrows(IllegalStateException::class.java) { r.reset() }
        }
    }

    @Test
    fun twentyKhzPassband_isFlatAt44k1To48k() {
        // 端到端回归（经 JNI）：44.1k→48k 的 20 kHz 正弦通带增益应接近 0 dB。
        val srcRate = 44100
        val frames = srcRate / 2 // 0.5 s
        val input = ShortArray(frames * 2) { i ->
            val n = i / 2
            (kotlin.math.sin(2.0 * Math.PI * 20000.0 * n / srcRate) * 16000.0)
                .toInt()
                .toShort()
        }
        StreamResampler(2).use { r ->
            r.setSourceRate(srcRate, 48000)
            var sumSq = 0.0
            var outputFrames = 0
            val blockFrames = srcRate / 100 // 10 ms 输入块
            var pos = 0
            while (pos + blockFrames <= frames) {
                val n = r.process(input, pos * 2, blockFrames)
                val produced = n / 2
                for (f in 0 until produced) {
                    // 跳过前 480 帧（10 ms）启动瞬态
                    if (outputFrames + f >= 480) {
                        val l = r.buffer()[f * 2].toDouble()
                        val rr = r.buffer()[f * 2 + 1].toDouble()
                        sumSq += l * l + rr * rr
                    }
                }
                outputFrames += produced
                pos += blockFrames
            }
            val bodyFrames = maxOf(outputFrames - 480, 1)
            val rms = kotlin.math.sqrt(sumSq / (bodyFrames * 2.0))
            val amp = rms * kotlin.math.sqrt(2.0) / 16000.0
            val attenuationDb = -20.0 * kotlin.math.log10(maxOf(amp, 1e-12))
            assertTrue(
                "44.1k→48k 20 kHz 通带衰减 $attenuationDb dB（应基本平坦）",
                attenuationDb < 0.5,
            )
        }
    }
}
