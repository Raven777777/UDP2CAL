package com.udp2cal.app

import android.media.AudioManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 共享音频路由所有权回归：旧会话延迟 stop 不得破坏新会话语音路由，
 * 全部停止后才恢复进入应用前的原始状态。
 */
class AudioRouteControllerTest {

    private class FakePort(
        mode: Int = AudioManager.MODE_NORMAL,
        speakerphoneOn: Boolean = true,
    ) : AudioRoutePort {
        override var mode: Int = mode
        override var speakerphoneOn: Boolean = speakerphoneOn
    }

    @Test
    fun delayedP1Stop_doesNotBreakActiveP2_routeRestoredOnlyAfterP2Stops() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = true)
        val controller = AudioRouteController()
        val p1 = Any()
        val p2 = Any()

        // 会话 1 语音模式激活：首次 owner 捕获进入应用前的原始状态
        controller.acquireVoice(p1, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
        // 记录此刻用于确认 p2 不会重新捕获被 p1 污染的 IN_COMMUNICATION
        val p1BaselineMode = AudioManager.MODE_NORMAL

        // 会话 1 teardown 把 p1 交给 DeferredStopper（尚未 stop），会话 2 p2 语音模式启动
        controller.acquireVoice(p2, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
        assertEquals(2, controller.activeOwnerCount())

        // 旧播放协程 >1s 后退出，p1 迟到 stop：p2 仍活跃 → 不得恢复 p1 旧快照
        controller.release(p1, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse("p1 延迟 stop 不得覆盖 p2 的听筒/语音路由", port.speakerphoneOn)
        assertEquals(1, controller.activeOwnerCount())

        // 会话 2 停止：最后一个 owner 释放，恢复首次激活前原始状态（不是 p1 留下的 IN_COMMUNICATION）
        controller.release(p2, port)
        assertEquals(p1BaselineMode, port.mode)
        assertTrue(port.speakerphoneOn)
        assertEquals(0, controller.activeOwnerCount())

        // 重复释放幂等
        controller.release(p2, port)
        assertEquals(p1BaselineMode, port.mode)
        assertTrue(port.speakerphoneOn)
    }

    @Test
    fun fallbackMedia_restoresOriginalRouteOnlyOnLastRelease() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = false)
        val controller = AudioRouteController()
        val p1 = Any()
        controller.acquireVoice(p1, port)
        controller.fallbackToMedia(p1, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)

        controller.release(p1, port)
        // 恢复的是首次激活前的原始状态（NORMAL + 原始 speakerphone=false）
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertFalse(port.speakerphoneOn)
    }

    @Test
    fun failedStartRelease_restoresBaseline_andNextSessionCapturesTrueOriginal() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = true)
        val controller = AudioRouteController()
        val p1 = Any()
        controller.acquireVoice(p1, port)
        // AudioTrack 创建/play 失败路径立即 release
        controller.release(p1, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)

        // 下一会话重新捕获原始状态，而不是继续沿用旧基线
        val p2 = Any()
        controller.acquireVoice(p2, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
        controller.release(p2, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)
    }

    @Test
    fun releaseWithoutAcquire_doesNotTouchRoute() {
        val port = FakePort(AudioManager.MODE_IN_COMMUNICATION, speakerphoneOn = false)
        val controller = AudioRouteController()
        controller.release(Any(), port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
        assertEquals(0, controller.activeOwnerCount())
        // fallback 也要求 owner 已激活
        controller.fallbackToMedia(Any(), port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
    }

    @Test
    fun lingeringVoiceOwner_newMediaOwner_switchesToMediaDefaults() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = false)
        val controller = AudioRouteController()
        val voice = Any()
        val media = Any()
        controller.acquireVoice(voice, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)

        // 旧语音 owner 尚未 stop（延迟释放）时，新会话以音乐模式激活
        controller.acquireMedia(media, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue("媒体模式应恢复扬声器默认", port.speakerphoneOn)
        assertEquals(2, controller.activeOwnerCount())

        // 旧语音 owner 迟到释放：仍有 media owner，保持媒体路由，不恢复基线
        controller.release(voice, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)
        assertEquals(1, controller.activeOwnerCount())

        // 最后 media owner 释放：恢复进入应用前原始状态（speakerphone=false）
        controller.release(media, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertFalse(port.speakerphoneOn)
        assertEquals(0, controller.activeOwnerCount())
    }

    @Test
    fun mixedOwnership_latestActiveExpectationWins() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = false)
        val controller = AudioRouteController()
        val a = Any()
        val b = Any()
        val c = Any()

        controller.acquireMedia(a, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)
        controller.acquireVoice(b, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)
        // 最新激活的是媒体期望：立刻切回媒体默认
        controller.acquireMedia(c, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)
        // 旧 owner 重新以语音期望激活，成为最新 -> 语音路由
        controller.acquireVoice(b, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        assertFalse(port.speakerphoneOn)

        // 释放非最后 owner 不改路由；仅最后一个释放恢复基线
        controller.release(c, port)
        controller.release(a, port)
        assertEquals(AudioManager.MODE_IN_COMMUNICATION, port.mode)
        controller.release(b, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertFalse(port.speakerphoneOn)
    }

    @Test
    fun mediaOnlyOwner_capturesBaseline_andRestoresOnRelease() {
        val port = FakePort(AudioManager.MODE_NORMAL, speakerphoneOn = false)
        val controller = AudioRouteController()
        val owner = Any()
        controller.acquireMedia(owner, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertTrue(port.speakerphoneOn)
        controller.release(owner, port)
        assertEquals(AudioManager.MODE_NORMAL, port.mode)
        assertFalse(port.speakerphoneOn)
        assertEquals(0, controller.activeOwnerCount())
    }

}
