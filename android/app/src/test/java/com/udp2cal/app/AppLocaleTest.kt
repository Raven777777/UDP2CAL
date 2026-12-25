package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test

class AppLocaleTest {

    private val tags = listOf("en", "zh", "ja")

    @Test
    fun supportedTags_arePreserved() {
        assertEquals("en", resolveLanguageTag(tags, "en"))
        assertEquals("zh", resolveLanguageTag(tags, "zh"))
        assertEquals("ja", resolveLanguageTag(tags, "ja"))
    }

    @Test
    fun systemAndUnknownOrDirtyTags_fallBackToSystemLanguage() {
        // 空串 = 跟随系统
        assertEquals("", resolveLanguageTag(tags, ""))
        // 旧版/手写脏 tag 不在 arrays.xml 中 → 跟随系统语言（由默认 values/ 英文兜底）
        assertEquals("", resolveLanguageTag(tags, "fr"))
        assertEquals("", resolveLanguageTag(tags, "zh-CN"))
        assertEquals("", resolveLanguageTag(tags, "ZH"))
    }

    @Test
    fun cacheKey_distinguishesLanguageAndBaseLocale() {
        val zh = localeCacheKey("zh", "en-US")
        val ja = localeCacheKey("ja", "en-US")
        val zhOtherSystem = localeCacheKey("zh", "ja-JP")

        assertNotEquals(zh, ja)
        assertNotEquals(zh, zhOtherSystem)
        assertEquals(localeCacheKey("zh", "en-US"), zh)
    }
}
