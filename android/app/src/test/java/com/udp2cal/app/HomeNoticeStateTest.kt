package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HomeNoticeStateTest {

    @Test
    fun persistentError_shownOnceThenSuppressedUntilExplicitRetry() {
        var state = HomeNoticeState()
        state = state.onServiceStatus(100, emptyList())
        assertTrue(state.banner.hasContent)
        assertEquals(100, state.banner.errorRes)
        assertTrue(state.banner.errorArgs.isEmpty())
        assertEquals("", state.banner.message)
        assertTrue(state.banner.isError)
        assertEquals("100|", state.banner.statusKey)

        // 状态刷新再次发射同一条持续错误：不应重置/改变提示
        val repeat = state.onServiceStatus(100, emptyList())
        assertEquals(state, repeat)

        // 3 秒到期后消失并记下 key
        state = state.onBannerTimeout(state.banner)
        assertFalse(state.banner.hasContent)
        assertEquals("100|", state.dismissedStatusErrorKey)

        // 持续错误再次发射被抑制
        val suppressed = state.onServiceStatus(100, emptyList())
        assertFalse(suppressed.banner.hasContent)
        assertEquals("100|", suppressed.dismissedStatusErrorKey)

        // 不同错误（参数不同 → key 不同）仍可显示
        val other = suppressed.onServiceStatus(100, listOf(2))
        assertTrue(other.banner.hasContent)
        assertEquals(100, other.banner.errorRes)
        assertEquals(listOf<Any>(2), other.banner.errorArgs)
        assertEquals("100|2", other.banner.statusKey)

        // 用户显式重试后同一错误允许再次提示
        val retried = suppressed.onUserRetry()
        assertEquals("", retried.dismissedStatusErrorKey)
        val shownAgain = retried.onServiceStatus(100, emptyList())
        assertTrue(shownAgain.banner.hasContent)
        assertEquals(100, shownAgain.banner.errorRes)
        assertTrue(shownAgain.banner.errorArgs.isEmpty())
        assertTrue(shownAgain.banner.isError)
    }

    @Test
    fun serviceError_keepsResourceAndArgsForRuntimeTranslation() {
        val state = HomeNoticeState().onServiceStatus(123, listOf(7, "x"))
        assertEquals(123, state.banner.errorRes)
        assertEquals(listOf<Any>(7, "x"), state.banner.errorArgs)
        assertEquals("", state.banner.message)
        assertTrue(state.banner.isError)
    }

    @Test
    fun retryWhileErrorVisible_clearsBannerAndSuppression() {
        val state = HomeNoticeState()
            .onServiceStatus(100, emptyList())
            .onUserRetry()
        assertFalse(state.banner.hasContent)
        assertEquals(0, state.banner.errorRes)
        assertEquals("", state.dismissedStatusErrorKey)
    }

    @Test
    fun staleTimer_doesNotSwallowNewerErrorOrDismissIt() {
        var state = HomeNoticeState()
        state = state.onServiceStatus(100, emptyList())
        val shownE1 = state.banner

        // E1 定时器到期前 E2 到达
        state = state.onServiceStatus(200, emptyList())
        assertEquals(200, state.banner.errorRes)

        // 旧定时器以 E1 快照到期：当前已不是 E1，必须原样保留 E2，也不能抑制 E1
        val afterOldTimer = state.onBannerTimeout(shownE1)
        assertEquals(state, afterOldTimer)
        assertTrue(afterOldTimer.banner.hasContent)
        assertEquals(200, afterOldTimer.banner.errorRes)
        assertEquals("", afterOldTimer.dismissedStatusErrorKey)

        // 新定时器到期：清除 E2 并只抑制 E2
        val afterNewTimer = afterOldTimer.onBannerTimeout(afterOldTimer.banner)
        assertFalse(afterNewTimer.banner.hasContent)
        assertEquals("200|", afterNewTimer.dismissedStatusErrorKey)
    }

    @Test
    fun localDiscoveryError_timeoutDoesNotSuppressStatusError() {
        var state = HomeNoticeState()
        state = state.onLocalMessage("searching", isError = false)
        assertFalse(state.banner.isError)

        // 发现失败：本地错误消息，不关联服务状态错误 key
        state = state.onLocalMessage("not found", isError = true)
        assertTrue(state.banner.isError)
        assertEquals("not found", state.banner.message)
        assertEquals(0, state.banner.errorRes)
        assertEquals("", state.banner.statusKey)

        state = state.onBannerTimeout(state.banner)
        assertFalse(state.banner.hasContent)
        assertEquals("", state.dismissedStatusErrorKey)

        // 后续服务错误仍应正常显示
        val shown = state.onServiceStatus(300, emptyList())
        assertTrue(shown.banner.hasContent)
        assertEquals(300, shown.banner.errorRes)
        assertTrue(shown.banner.isError)
    }

    @Test
    fun discoverySuccess_resetsErrorStyleAndStatusKey() {
        var state = HomeNoticeState()
            .onServiceStatus(100, emptyList())
        state = state.onLocalMessage("searching", isError = false)
        assertFalse(state.banner.isError)
        assertEquals(0, state.banner.errorRes)
        assertEquals("", state.banner.statusKey)
        state = state.onLocalMessage("Found 2 devices", isError = false)
        assertFalse(state.banner.isError)
        assertEquals("", state.banner.statusKey)
        assertEquals("Found 2 devices", state.banner.message)

        // 先有本地错误再成功，同样不能沿用错误样式
        state = state.onLocalMessage("not found", isError = true)
        state = state.onLocalMessage("Found 1 device", isError = false)
        assertFalse(state.banner.isError)
    }

    @Test
    fun statusCleared_clearsErrorBannerAndDismissedButKeepsLocalInfo() {
        var state = HomeNoticeState()
            .onServiceStatus(100, emptyList())
        state = state.onBannerTimeout(state.banner)
        assertEquals("100|", state.dismissedStatusErrorKey)

        val cleared = state.onServiceStatus(0, emptyList())
        assertFalse(cleared.banner.hasContent)
        assertEquals(0, cleared.banner.errorRes)
        assertEquals("", cleared.dismissedStatusErrorKey)

        val info = HomeNoticeState().onLocalMessage("searching", isError = false)
        val afterStatus = info.onServiceStatus(0, emptyList())
        assertTrue(afterStatus.banner.hasContent)
        assertEquals("searching", afterStatus.banner.message)
        assertFalse(afterStatus.banner.isError)
    }

    @Test
    fun overlayOpen_holdsStatusErrorUntilHomeVisibleTimeout() {
        // 高级设置覆盖层打开（homeActive=false）时不计时：错误保留且不被抑制
        assertFalse(shouldRunBannerTimeout(hasBanner = true, homeActive = false))
        assertTrue(shouldRunBannerTimeout(hasBanner = true, homeActive = true))
        assertFalse(shouldRunBannerTimeout(hasBanner = false, homeActive = true))

        var state = HomeNoticeState().onServiceStatus(100, emptyList())
        // 覆盖层打开期间状态重复刷新：错误保持不变
        state = state.onServiceStatus(100, emptyList())
        assertTrue(state.banner.hasContent)
        assertEquals(100, state.banner.errorRes)
        assertEquals("", state.dismissedStatusErrorKey)

        // 关闭覆盖层回到首页后才允许计时到期并抑制
        if (shouldRunBannerTimeout(state.banner.hasContent, homeActive = true)) {
            state = state.onBannerTimeout(state.banner)
        }
        assertFalse(state.banner.hasContent)
        assertEquals("100|", state.dismissedStatusErrorKey)
    }
}
