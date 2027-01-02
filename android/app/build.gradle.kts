import java.util.Properties

plugins {
    id("com.android.application")
    // AGP 9+ 内置 Kotlin 支持，不再应用 org.jetbrains.kotlin.android
    id("org.jetbrains.kotlin.plugin.compose")
}

// ── 发布签名 ─────────────────────────────────────────────────────────
// 密钥库路径与口令一律来自 local.properties 或环境变量，**禁止写进仓库**。
// 历史上此处直接引用了入库的 lanmic-debug.keystore 且口令为 "android"，
// 任何人都能用同一签名构造可覆盖安装的 APK。
val signingProps = Properties().apply {
    val f = rootProject.file("local.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}

fun signingValue(key: String, env: String): String? =
    listOfNotNull(
        signingProps.getProperty(key)?.trim()?.takeIf { it.isNotEmpty() },
        System.getenv(env)?.trim()?.takeIf { it.isNotEmpty() },
    ).firstOrNull()

// 只要提供了密钥库路径就视为“已配置”：路径不存在或口令/别名缺失必须直接报错，
// 不能静默回落到 debug 签名（否则 release 能构建成功却被 CN=Android Debug 签名）。
val releaseStorePath = signingValue("RELEASE_STORE_FILE", "UDP2CAL_STORE_FILE")
val releaseStoreFile: File? = releaseStorePath?.let { raw ->
    val file = rootProject.file(raw)
    if (!file.isFile) {
        throw GradleException(
            "配置了发布密钥库但文件不存在：$raw（解析为 ${file.absolutePath}）；" +
                "请检查 RELEASE_STORE_FILE / UDP2CAL_STORE_FILE（相对 android/ 目录）或清空该配置"
        )
    }
    file
}
val releaseStorePassword = signingValue("RELEASE_STORE_PASSWORD", "UDP2CAL_STORE_PASSWORD")
val releaseKeyAlias = signingValue("RELEASE_KEY_ALIAS", "UDP2CAL_KEY_ALIAS")
val releaseKeyPassword = signingValue("RELEASE_KEY_PASSWORD", "UDP2CAL_KEY_PASSWORD")
if (releaseStoreFile != null) {
    val missing = buildList {
        if (releaseStorePassword == null) add("RELEASE_STORE_PASSWORD / UDP2CAL_STORE_PASSWORD")
        if (releaseKeyAlias == null) add("RELEASE_KEY_ALIAS / UDP2CAL_KEY_ALIAS")
        if (releaseKeyPassword == null) add("RELEASE_KEY_PASSWORD / UDP2CAL_KEY_PASSWORD")
    }
    if (missing.isNotEmpty()) {
        throw GradleException(
            "配置了发布密钥库 ${releaseStoreFile.absolutePath} 但缺少必需字段：${missing.joinToString("、")}；" +
                "请在 android/local.properties 或环境变量中补齐（空值视为未配置）"
        )
    }
}

/** android {} 块内无法直接访问 Project.logger，先取出来 */
val scriptLogger = logger

// ── 协议层：Rust 单源（v1.4.0 之后的 L1） ─────────────────────────────
// Kotlin 不再持有 Udp2CalProtocol 的实现，只通过 JNI 调 protocol crate。
// 两个产物：
//   * Android: libudp2cal_protocol.so（按 -PtargetAbi 交叉编译，NDK clang 做链接器）
//   * 桌面 JVM: udp2cal_protocol.dll（`cargo build --release --features jni`），
//     让现有 Kotlin 单测能在 JVM 上原样跑——等于给 JNI 层做一致性回归。
// 仓库布局：`android/` 是 Gradle 根，Rust crate 在它的同级 `protocol/`
val protocolDir = rootProject.file("../protocol").canonicalFile
val ndkVersionStr = "27.0.12077973"

/**
 * cargo 可执行文件：Gradle 从 Git Bash 继承的 PATH 是 POSIX 路径（`/c/...`），
 * Java 的 `ProcessBuilder` 无法解析，所以直接定位 `~/.cargo/bin`。
 */
fun cargoExe(): String {
    System.getenv("CARGO")?.takeIf { it.isNotBlank() }?.let { return File(it).absolutePath }
    val home = System.getProperty("user.home")
    listOf("$home/.cargo/bin/cargo.exe", "$home/.cargo/bin/cargo")
        .firstOrNull { File(it).isFile }
        ?.let { return File(it).absolutePath }
    // 自定义 CARGO_HOME / 非常规安装：从 PATH 里逐个目录找
    val exe = if (System.getProperty("os.name").lowercase().contains("win")) "cargo.exe" else "cargo"
    System.getenv("PATH")
        ?.split(File.pathSeparatorChar)
        ?.filter { it.isNotBlank() }
        ?.map { File(it, exe) }
        ?.firstOrNull { it.isFile }
        ?.let { return it.absolutePath }
    throw GradleException(
        "找不到 cargo：请安装 Rust（https://rustup.rs）并把 ~/.cargo/bin 加入 PATH，" +
            "或设 CARGO=<cargo 绝对路径>"
    )
}

/** NDK 根目录：sdk.dir / ANDROID_HOME / LOCALAPPDATA 逐个回退 */
fun cargoBuildArgs(vararg extra: String): List<String> {
    val args = mutableListOf(cargoExe(), "build", "--release", "--features", "jni")
    // 首次构建要拉 jni-sys，默认联网；离线环境（缓存已暖）加 `-PcargoOffline=true`
    if (project.providers.gradleProperty("cargoOffline").map { it.toBoolean() }.getOrElse(false)) {
        args += "--offline"
    }
    args += extra
    return args
}

fun ndkRoot(): File {
    val sdk = (signingProps.getProperty("sdk.dir")
        ?: System.getenv("ANDROID_HOME")
        ?: System.getenv("ANDROID_SDK_ROOT")
        ?: "${System.getenv("LOCALAPPDATA")}/Android/Sdk")
    val ndk = File(sdk, "ndk/$ndkVersionStr")
    if (!ndk.isDirectory) {
        throw GradleException(
            "找不到 NDK：$ndk\n" +
                "请用 SDK Manager 安装 NDK $ndkVersionStr（与 android { ndkVersion } 一致）"
        )
    }
    return ndk
}

/** 当前主机的 NDK 预编译工具链目录名 */
fun ndkHostTag(): String {
    val os = System.getProperty("os.name").lowercase()
    return when {
        os.contains("win") -> "windows-x86_64"
        os.contains("mac") -> "darwin-x86_64"
        else -> "linux-x86_64"
    }
}

val targetAbiName = (project.findProperty("targetAbi") as? String) ?: "arm64-v8a"
val rustAbi = mapOf(
    "arm64-v8a" to Triple("aarch64-linux-android", "aarch64-linux-android", "arm64-v8a"),
    "armeabi-v7a" to Triple("armv7-linux-androideabi", "armv7a-linux-androideabi", "armeabi-v7a")
)[targetAbiName]
    ?: throw GradleException("targetAbi=$targetAbiName 不受支持（仅 arm64-v8a / armeabi-v7a）")

// Rust 协议 crate 的源（仓库布局：protocol/ 根下直接放 .rs 与 rtp/ jni/ 子目录）。
// 显式声明给 cargo 任务作为 inputs，否则 Gradle 会认为每次构建都需重跑 cargo。
val protocolInputs = rootProject.fileTree(protocolDir) {
    include("Cargo.toml", "Cargo.lock", "*.rs", "rtp/**", "jni/**")
    exclude("target/**")
}

val androidProtocolLib = File(protocolDir, "target/${rustAbi.first}/release/libudp2cal_protocol.so")

val cargoBuildAndroidProtocol = tasks.register<Exec>("cargoBuildAndroidProtocol") {
    inputs.files(protocolInputs)
    inputs.property("targetAbi", targetAbiName)
    inputs.property("ndkVersion", ndkVersionStr)
    outputs.file(androidProtocolLib)
    val ndk = ndkRoot()
    val toolchain = File(ndk, "toolchains/llvm/prebuilt/${ndkHostTag()}")
    val clangName = if (ndkHostTag().startsWith("windows")) "clang.exe" else "clang"
    val clang = File(toolchain, "bin/$clangName")
    // NDK r23+ 的 sysroot 在 toolchain 里，不在 ndk 根下
    val sysroot = File(toolchain, "sysroot")
    if (!clang.isFile || !sysroot.isDirectory) {
        throw GradleException("NDK 工具链不完整：$clang / $sysroot（ndkVersion=$ndkVersionStr）")
    }
    val rustTriple = rustAbi.first
    val clangTriple = rustAbi.second
    // 与 minSdk 对齐的 API 级别（交叉编译的链接目标）
    val androidApi = 29
    workingDir = protocolDir
    // NDK 里的 <triple>29-clang 是 sh 脚本 / .cmd，Rust 无法直接 spawn；
    // 用 clang.exe + --target/--sysroot 等价实现。
    environment(
        "CARGO_TARGET_${rustTriple.uppercase().replace('-', '_')}_LINKER",
        clang.absolutePath
    )
    // 用 CARGO_ENCODED_RUSTFLAGS（0x1f 分隔 token）而不是 RUSTFLAGS：路径里的空格
    // 会被 RUSTFLAGS 按空白切分，导致 --sysroot 被截断。这里保留用户已有的 flag。
    val encodedFlags = mutableListOf<String>()
    System.getenv("CARGO_ENCODED_RUSTFLAGS")?.let { raw ->
        encodedFlags += raw.split('\u001f').filter { it.isNotEmpty() }
    }
    System.getenv("RUSTFLAGS")?.let { raw ->
        encodedFlags += raw.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
    }
    encodedFlags += "-Clink-arg=--target=$clangTriple$androidApi"
    encodedFlags += "-Clink-arg=--sysroot=${sysroot.absolutePath}"
    // Android 15+ 的 16 KB 页设备要求 .so 的 LOAD 段按 16 KB 对齐
    encodedFlags += "-Clink-arg=-Wl,-z,max-page-size=16384"
    environment("CARGO_ENCODED_RUSTFLAGS", encodedFlags.joinToString("\u001f"))
    // 固定到 protocol/target，避免用户全局 CARGO_TARGET_DIR 把产物移走而破坏任务输出声明
    environment("CARGO_TARGET_DIR", File(protocolDir, "target").absolutePath)
    commandLine(cargoBuildArgs("--target", rustTriple))
}

val syncRustJniLibs = tasks.register<Sync>("syncRustJniLibs") {
    dependsOn(cargoBuildAndroidProtocol)
    // 从 cargoBuildAndroidProtocol 的声明输出取文件，保持任务依赖与产物关联。
    from(cargoBuildAndroidProtocol.map { androidProtocolLib })
    into(layout.buildDirectory.dir("rustJniLibs/${rustAbi.third}"))
}

val hostOsName = System.getProperty("os.name").lowercase()
val hostProtocolLibName = when {
    hostOsName.contains("win") -> "udp2cal_protocol.dll"
    hostOsName.contains("mac") -> "libudp2cal_protocol.dylib"
    else -> "libudp2cal_protocol.so"
}
val hostProtocolLib = File(protocolDir, "target/release/$hostProtocolLibName")

val cargoBuildHostProtocol = tasks.register<Exec>("cargoBuildHostProtocol") {
    inputs.files(protocolInputs)
    outputs.file(hostProtocolLib)
    workingDir = protocolDir
    // 与交叉编译任务一致：忽略用户全局 CARGO_TARGET_DIR，产物固定回 protocol/target
    environment("CARGO_TARGET_DIR", File(protocolDir, "target").absolutePath)
    commandLine(cargoBuildArgs())
}

tasks.withType<Test>().configureEach {
    dependsOn(cargoBuildHostProtocol)
    // System.loadLibrary("udp2cal_protocol") 从 java.library.path 找 dll
    systemProperty("java.library.path", File(protocolDir, "target/release").absolutePath)
}

tasks.named("preBuild").configure { dependsOn(syncRustJniLibs) }

android {
    namespace = "com.udp2cal.app"
    compileSdk = 37
    compileSdkMinor = 2
    ndkVersion = ndkVersionStr

    defaultConfig {
        applicationId = "com.udp2cal.app"
        minSdk = 29
        targetSdk = 37
        versionCode = 15
        versionName = "1.5.6"

        ndk {
            // -PtargetAbi=armeabi-v7a | arm64-v8a (default)
            val targetAbi = project.findProperty("targetAbi") as? String ?: "arm64-v8a"
            abiFilters += listOf(targetAbi)
        }

        externalNativeBuild {
            cmake {
                arguments += listOf(
                    "-DANDROID_STL=c++_static",
                    "-DCMAKE_BUILD_TYPE=MinSizeRel",
                    // 16 KB 页对齐（NDK r27 需显式开启）
                    "-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON"
                )
            }
        }
    }

    signingConfigs {
        if (releaseStoreFile != null) {
            create("release") {
                storeFile = releaseStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            // 发布密钥来自 local.properties / 环境变量；未配置时回落到本机调试密钥，
            // 只告警不阻断（开发者未上架前需要用 GitHub 出包）。
            val releaseSigning = signingConfigs.findByName("release")
            if (releaseSigning == null) {
                // 用任务图而不是 packaging 任务的 doFirst：后者 UP-TO-DATE 时不执行，
                // 未配置密钥时就不会告警。
                project.gradle.taskGraph.addTaskExecutionGraphListener { graph ->
                    val packaging = graph.allTasks.any {
                        it.name.endsWith("Release") &&
                            (it.name.startsWith("package") || it.name.startsWith("bundle"))
                    }
                    if (packaging) {
                        scriptLogger.warn(
                            "UDP2CAL: 未配置发布密钥（RELEASE_STORE_FILE / UDP2CAL_STORE_FILE），" +
                            "本次 Release 使用本机调试密钥签名（~/.android/debug.keystore）；" +
                            "只有同一台机器签出的新版能覆盖升级，正式分发前请配置正式密钥库。"
                        )
                    }
                }
            }
            signingConfig = releaseSigning ?: signingConfigs.getByName("debug")
        }
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    lint {
        // lint 门禁重新启用：此前 checkReleaseBuilds/abortOnError 全关，
        // 正是清单里未使用权限、签名配置等问题没被拦下的原因
        // 恢复"发布构建必跑 lint"；abortOnError 保持非阻断：
        // 2027-01-02 实测 :app:lintRelease 仍有 3 个 Compose lint error
        // （MainActivity LocalContext 强转 Activity、MainScreen/OpusSettingsScreen 用
        // LocalContext.current 取资源），清零后再改为 true 作为硬门禁
        checkReleaseBuilds = true
        abortOnError = false
        warningsAsErrors = false
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    // 内置 Kotlin 的 jvmTarget 默认跟随 compileOptions.targetCompatibility（17）

    buildFeatures {
        compose = true
    }

    sourceSets["main"].jniLibs.directories.add(layout.buildDirectory.dir("rustJniLibs").get().asFile.absolutePath)
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.12.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")

    // 显式声明：NotificationCompat / ContextCompat / ServiceCompat 均来自 androidx.core，
    // 此前仅靠 Compose 的传递依赖引入，上游一旦裁剪就会直接编译失败。
    implementation("androidx.core:core-ktx:1.20.0")

    // 协议层 JVM 单测（ReorderBuffer 的乱序/重复/跳变时序与跨端常量一致性）
    testImplementation("junit:junit:4.13.2")

    // (TFLite 降噪已移除)
}
