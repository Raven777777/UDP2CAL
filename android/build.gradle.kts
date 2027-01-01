// Top-level build file
plugins {
    id("com.android.application") version "9.5.3" apply false
    // AGP 9 内置 Kotlin；Compose 编译器插件版本对齐 KGP 2.5.0
    id("org.jetbrains.kotlin.plugin.compose") version "2.5.0" apply false
}
