package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HomeNoticeStateTest {

    private fun err(res: Int, vararg args: Any): (Int, List<Any>) -> String =
        { _, _ -> if (args.isEmpty()) "E$res" else "E$res:${args.joinToString(",")}" }

    @Test
    fun persistentError_shownOnceThenSuppressedUntilExplicitRetry() {
        var state = HomeNoticeState()
        state = state.onServiceStatus(100, emptyList(), err(100))
        assertEquals("E100", state.banner.message)
        assertTrue(state.banner.isError)
        assertEquals("100|", state.banner.statusKey)

        // 状态刷新再次发射同一条持续错误：不应重置/改变提示
        val repeat = state.onServiceStatus(100, emptyList(), err(100))
        assertEquals(state, repeat)

        // 3 秒到期后消失并记下 key
        state = state.onBannerTimeout(state.banner)
        assertTrue(state.banner.message.isEmpty())
        assertEquals("100|", state.dismissedStatusErrorKey)

        // 持续错误再次发射被抑制
        val suppressed = state.onServiceStatus(100, emptyList(), err(100))
        assertTrue(suppressed.banner.message.isEmpty())
        assertEquals("100|", suppressed.dismissedStatusErrorKey)

        // 不同错误（参数不同 → key 不同）仍可显示
        val other = suppressed.onServiceStatus(100, listOf(2), err(100, 2))
        assertEquals("E100:2", other.banner.message)

        // 用户显式重试后同一错误允许再次提示
        val retried = suppressed.onUserRetry()
        assertEquals("", retried.dismissedStatusErrorKey)
        val shownAgain = retried.onServiceStatus(100, emptyList(), err(100))
        assertEquals("E100", shownAgain.banner.message)
        assertTrue(shownAgain.banner.isError)
    }

    @Test
    fun retryWhileErrorVisible_clearsBannerAndSuppression() {
        var state = HomeNoticeState()
            .onServiceStatus(100, emptyList(), err(100))
            .onUserRetry()
        assertTrue(state.banner.message.isEmpty())
        assertEquals("", state.dismissedStatusErrorKey)
    }

    @Test
    fun staleTimer_doesNotSwallowNewerErrorOrDismissIt() {
        var state = HomeNoticeState()
        state = state.onServiceStatus(100, emptyList(), err(100))
        val shownE1 = state.banner

        // E1 定时器到期前 E2 到达
        state = state.onServiceStatus(200, emptyList(), err(200))
        assertEquals("E200", state.banner.message)

        // 旧定时器以 E1 快照到期：当前已不是 E1，必须原样保留 E2，也不能抑制 E1
        val afterOldTimer = state.onBannerTimeout(shownE1)
        assertEquals(state, afterOldTimer)
        assertEquals("E200", afterOldTimer.banner.message)
        assertEquals("", afterOldTimer.dismissedStatusErrorKey)

        // 新定时器到期：清除 E2 并只抑制 E2
        val afterNewTimer = afterOldTimer.onBannerTimeout(afterOldTimer.banner)
        assertTrue(afterNewTimer.banner.message.isEmpty())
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
        assertEquals("", state.banner.statusKey)

        state = state.onBannerTimeout(state.banner)
        assertTrue(state.banner.message.isEmpty())
        assertEquals("", state.dismissedStatusErrorKey)

        // 后续服务错误仍应正常显示
        val shown = state.onServiceStatus(300, emptyList(), err(300))
        assertEquals("E300", shown.banner.message)
        assertTrue(shown.banner.isError)
    }

    @Test
    fun discoverySuccess_resetsErrorStyleAndStatusKey() {
        var state = HomeNoticeState()
            .onServiceStatus(100, emptyList(), err(100))
        state = state.onLocalMessage("searching", isError = false)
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
            .onServiceStatus(100, emptyList(), err(100))
        state = state.onBannerTimeout(state.banner)
        assertEquals("100|", state.dismissedStatusErrorKey)

        val cleared = state.onServiceStatus(0, emptyList(), err(0))
        assertTrue(cleared.banner.message.isEmpty())
        assertEquals("", cleared.dismissedStatusErrorKey)

        val info = HomeNoticeState().onLocalMessage("searching", isError = false)
        val afterStatus = info.onServiceStatus(0, emptyList(), err(0))
        assertEquals("searching", afterStatus.banner.message)
        assertFalse(afterStatus.banner.isError)
    }
}
