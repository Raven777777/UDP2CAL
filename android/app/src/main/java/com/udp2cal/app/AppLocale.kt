package com.udp2cal.app

import android.content.Context
import android.content.res.Configuration
import android.os.LocaleList
import android.view.ContextThemeWrapper
import androidx.annotation.StringRes
import java.util.WeakHashMap

/**
 * 应用内语言覆盖。
 *
 * 系统语言时直接使用原始 Context；用户选择语言后用 createConfigurationContext
 * 覆盖 locale。Activity 需要保留主题，所以额外套一层 ContextThemeWrapper。
 *
 * 非系统语言按 (基准 Context, 语言 tag, 基准 locale) 缓存配置 Context/Resources：
 * 通知构建与每秒抖动摘要等热路径不再每次 createConfigurationContext。
 */
object AppLocale {
    const val SYSTEM = ""

    private class CachedLocalized(val configKey: String, val context: Context)

    private val cacheLock = Any()
    private val localizedCache = WeakHashMap<Context, MutableMap<String, CachedLocalized>>()

    fun available(context: Context): List<Pair<String, String>> =
        context.resources.getStringArray(R.array.language_tags).map { tag ->
            tag to localized(context, tag).getString(R.string.language_name)
        }

    fun wrapActivity(base: Context): Context {
        val tag = resolveLanguageTag(
            base.resources.getStringArray(R.array.language_tags).asList(),
            Prefs.savedLanguage(base),
        )
        if (tag.isEmpty()) return base
        val wrapper = ContextThemeWrapper(base, R.style.Theme_UDP2CAL)
        wrapper.applyOverrideConfiguration(config(base, tag))
        return wrapper
    }

    /**
     * 运行时 Compose 树使用的本地化 Context（切换语言无需 recreate Activity）。
     * 以应用级系统配置为基准再套目标语言，避免在已本地化的 Activity 上叠加旧 locale；
     * 始终返回 ContextThemeWrapper，跟随系统时可恢复原始系统语言。
     */
    fun forLanguage(base: Context, tag: String): Context {
        val allowed = base.resources.getStringArray(R.array.language_tags).asList()
        val effectiveTag = resolveLanguageTag(allowed, tag)
        val systemBase = base.applicationContext ?: base
        val baseConfig = Configuration(systemBase.resources.configuration)
        if (effectiveTag.isNotEmpty()) {
            baseConfig.setLocales(LocaleList.forLanguageTags(effectiveTag))
        }
        val wrapper = ContextThemeWrapper(base, R.style.Theme_UDP2CAL)
        wrapper.applyOverrideConfiguration(baseConfig)
        return wrapper
    }

    fun s(context: Context, @StringRes id: Int, vararg args: Any): String {
        val resources = localized(context, Prefs.savedLanguage(context)).resources
        return if (args.isEmpty()) resources.getString(id) else resources.getString(id, *args)
    }

    /**
     * 带缓存的本地化 Context。
     *
     * 空 tag 或不在 [R.array.language_tags] 内的脏 tag（旧版/手写）按系统语言处理，
     * 直接返回原 Context，不再新建 ConfigurationContext。
     */
    private fun localized(base: Context, tag: String): Context {
        val allowed = base.resources.getStringArray(R.array.language_tags).asList()
        val effectiveTag = resolveLanguageTag(allowed, tag)
        if (effectiveTag.isEmpty()) return base

        // 基准 locale 也进缓存键：系统语言变化后旧缓存不得命中。
        val baseLocales = base.resources.configuration.locales.toLanguageTags()
        val key = localeCacheKey(effectiveTag, baseLocales)
        synchronized(cacheLock) {
            val perBase = localizedCache.getOrPut(base) { HashMap() }
            perBase[effectiveTag]?.let { cached ->
                if (cached.configKey == key) return cached.context
            }
            val created = base.createConfigurationContext(config(base, effectiveTag))
            perBase[effectiveTag] = CachedLocalized(key, created)
            return created
        }
    }

    /** 仅接受已解析的受支持 tag；调用方负责 [resolveLanguageTag] 回退。 */
    private fun config(base: Context, tag: String): Configuration =
        Configuration(base.resources.configuration).apply {
            setLocales(LocaleList.forLanguageTags(tag))
        }
}

/**
 * 把存储的语言 tag 解析成可生效的 tag：空串或不在支持列表内 → 空串（跟随系统，
 * 由默认 values/ 英文兜底）。纯 Kotlin，便于 JVM 单测。
 */
internal fun resolveLanguageTag(allowed: Collection<String>, tag: String): String =
    if (tag.isNotEmpty() && tag in allowed) tag else ""

/**
 * 本地化 Context 缓存键：必须同时包含目标语言与基准 locale，
 * 保证切换语言后命中各自的缓存、系统语言变化后不命中旧配置。纯 Kotlin，便于 JVM 单测。
 */
internal fun localeCacheKey(effectiveTag: String, baseLocaleTags: String): String =
    "$effectiveTag|$baseLocaleTags"
