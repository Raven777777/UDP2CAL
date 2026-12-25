package com.udp2cal.app

import android.content.SharedPreferences

/** 内存 SharedPreferences 假实现：JVM 单测验证 Prefs 读写对称性/并发 ID 生成 */
internal class FakeSharedPreferences : SharedPreferences {
    private val lock = Any()
    private val map = mutableMapOf<String, Any?>()

    fun putRaw(key: String, value: Any?) {
        synchronized(lock) { map[key] = value }
    }

    fun rawInt(key: String): Int? = synchronized(lock) { map[key] as? Int }

    override fun getAll(): Map<String, *> = synchronized(lock) { map.toMap() }

    override fun getString(key: String, defValue: String?): String? =
        synchronized(lock) { map[key] as? String ?: defValue }

    override fun getStringSet(key: String, defValues: Set<String>?): Set<String>? =
        synchronized(lock) {
            @Suppress("UNCHECKED_CAST")
            (map[key] as? Set<String>) ?: defValues
        }

    override fun getInt(key: String, defValue: Int): Int =
        synchronized(lock) { map[key] as? Int ?: defValue }

    override fun getLong(key: String, defValue: Long): Long =
        synchronized(lock) { map[key] as? Long ?: defValue }

    override fun getFloat(key: String, defValue: Float): Float =
        synchronized(lock) { map[key] as? Float ?: defValue }

    override fun getBoolean(key: String, defValue: Boolean): Boolean =
        synchronized(lock) { map[key] as? Boolean ?: defValue }

    override fun contains(key: String): Boolean = synchronized(lock) { map.containsKey(key) }

    override fun edit(): SharedPreferences.Editor = EditorImpl()

    override fun registerOnSharedPreferenceChangeListener(
        listener: SharedPreferences.OnSharedPreferenceChangeListener?,
    ) {
    }

    override fun unregisterOnSharedPreferenceChangeListener(
        listener: SharedPreferences.OnSharedPreferenceChangeListener?,
    ) {
    }

    private inner class EditorImpl : SharedPreferences.Editor {
        private val changes = mutableMapOf<String, Any?>()
        private var clearRequested = false

        override fun putString(key: String, value: String?): SharedPreferences.Editor {
            changes[key] = value
            return this
        }

        override fun putStringSet(key: String, values: MutableSet<String>?): SharedPreferences.Editor {
            changes[key] = values
            return this
        }

        override fun putInt(key: String, value: Int): SharedPreferences.Editor {
            changes[key] = value
            return this
        }

        override fun putLong(key: String, value: Long): SharedPreferences.Editor {
            changes[key] = value
            return this
        }

        override fun putFloat(key: String, value: Float): SharedPreferences.Editor {
            changes[key] = value
            return this
        }

        override fun putBoolean(key: String, value: Boolean): SharedPreferences.Editor {
            changes[key] = value
            return this
        }

        override fun remove(key: String): SharedPreferences.Editor {
            changes[key] = REMOVED
            return this
        }

        override fun clear(): SharedPreferences.Editor {
            clearRequested = true
            return this
        }

        override fun commit(): Boolean {
            apply()
            return true
        }

        override fun apply() {
            synchronized(lock) {
                if (clearRequested) map.clear()
                changes.forEach { (k, v) ->
                    if (v === REMOVED) map.remove(k) else map[k] = v
                }
            }
        }

        private val REMOVED = Any()
    }
}
