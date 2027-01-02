package com.udp2cal.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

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

    @Test
    fun stringResources_haveIdenticalKeysAcrossEnZhJa() {
        // 三语文案一致性：新增/删除 key 必须三套 strings.xml 同步
        val resDir = listOf(File("src/main/res"), File("app/src/main/res"))
            .firstOrNull { File(it, "values/strings.xml").isFile }
        assertTrue("找不到 res 目录（工作目录=${File("").absolutePath}）", resDir != null)
        val regex = Regex("""<string\s+name="([^"]+)"""")
        fun keysOf(dir: String): Set<String> {
            val file = File(resDir!!, "$dir/strings.xml")
            assertTrue("缺少 $file", file.isFile)
            return regex.findAll(file.readText()).map { it.groupValues[1] }.toSet()
        }
        val en = keysOf("values")
        val zh = keysOf("values-zh")
        val ja = keysOf("values-ja")
        assertTrue("en 缺少 zh key: ${zh - en}", en.containsAll(zh))
        assertTrue("en 缺少 ja key: ${ja - en}", en.containsAll(ja))
        assertTrue("zh 缺少 en key: ${en - zh}", zh.containsAll(en))
        assertTrue("ja 缺少 en key: ${en - ja}", ja.containsAll(en))
        // 新增文案抽查，防止三语只加一套
        assertTrue("status_cellular_blocked" in en)
        assertTrue("notification_stop" in en)
        assertTrue("reverse_unavailable" in en)
        assertTrue("settings_last_error" in en)
    }
}
