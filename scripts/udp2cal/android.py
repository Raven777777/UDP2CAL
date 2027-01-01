"""Android APK 构建。

流程：JDK 筛选 → SDK 定位 → 依赖自修复 → Gradle 构建（直连失败自动切镜像）。
"""

from __future__ import annotations

import os
import shutil
from pathlib import Path
from typing import List, Optional

from . import build_common, config, deps, env as envmod, opus, proxy as proxymod, runner

_INIT_SCRIPT = """// 由 scripts/build.py 自动生成：直连官方仓库失败时切换到国内镜像
// 该文件为临时产物，每次构建覆盖，不参与版本管理。

def mirrorUrls = [
{mirrors}
]

settingsEvaluated {{ settings ->
    def rewrite = {{ handler ->
        def previous = handler.toList()
        handler.clear()
        mirrorUrls.each {{ url ->
            handler.maven {{ repo ->
                repo.name = 'mirror_' + Math.abs(url.hashCode())
                repo.url = url
            }}
        }}
        previous.each {{ handler.add(it) }}
    }}
    try {{
        rewrite(settings.pluginManagement.repositories)
        rewrite(settings.dependencyResolutionManagement.repositories)
    }} catch (Throwable ignored) {{
        // 镜像注入失败不应阻断构建
    }}
}}
"""


def _write_init_script(logger) -> Optional[Path]:
    """生成镜像 init 脚本，返回路径。"""
    config.CACHE_DIR.mkdir(parents=True, exist_ok=True)
    path = config.CACHE_DIR / "init-mirrors.gradle"
    lines = "\n".join("    '{}',".format(url) for _, url in config.MAVEN_MIRRORS)
    content = _INIT_SCRIPT.format(mirrors=lines)
    try:
        with config.file_lock(path):
            # 唯一临时名 + os.replace，并发构建不会读到半写文件
            config.atomic_write_text(path, content, encoding="utf-8")
    except OSError as exc:
        logger.warn("无法写入镜像配置脚本: {}".format(exc))
        return None
    return path


def _merge_gradle_opts(existing: str, extra: List[str]) -> str:
    """保留用户已有的 GRADLE_OPTS（如 -Xmx），再追加本次需要的参数。"""
    parts = []
    if existing and existing.strip():
        parts.append(existing.strip())
    parts.extend(extra)
    return " ".join(parts)


def _gradle_env(java: envmod.JavaInfo, sdk: envmod.SdkInfo, proxy) -> dict:
    jvm_args = proxymod.jvm_args(proxy)
    gradle_opts = _merge_gradle_opts(
        os.environ.get("GRADLE_OPTS", ""), ["-Dfile.encoding=UTF-8"] + jvm_args
    )
    try:
        java_home = Path(java.home).resolve()
    except OSError:
        java_home = Path(os.path.abspath(str(java.home)))
    try:
        sdk_root = Path(sdk.root).resolve()
    except OSError:
        sdk_root = Path(os.path.abspath(str(sdk.root)))
    env = runner.clean_env(
        {
            "JAVA_HOME": str(java_home),
            "ANDROID_HOME": str(sdk_root),
            "ANDROID_SDK_ROOT": str(sdk_root),
            "GRADLE_OPTS": gradle_opts,
            "GRADLE_USER_HOME": _gradle_home(),
        },
        unset=("_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS"),
    )
    proxymod.apply_env(env, proxy)
    return runner.prepend_path(env, java_home / "bin", sdk_root / "platform-tools", sdk_root / "cmake" / config.ANDROID_CMAKE_VERSION / "bin")


def _auto_mirror_args(logger) -> Optional[List[str]]:
    """直连失败后生成镜像 init 脚本；写入失败时返回 None 表示放弃重试。"""
    init_script = _write_init_script(logger)
    if init_script is None:
        return None
    return ["-I", str(init_script)]


def _gradle_home() -> str:
    """沿用当前 Gradle 用户目录，避免重复下载发行版（展开 ~ 并绝对化）。"""
    raw = os.environ.get("GRADLE_USER_HOME", "").strip().strip('"')
    if raw:
        try:
            return str(Path(raw).expanduser().resolve())
        except OSError:
            return os.path.abspath(os.path.expanduser(raw))
    return str((Path.home() / ".gradle").resolve())


def _stop_gradle_daemon(project_dir: Path, env: dict, logger) -> None:
    """停止 Gradle daemon；失败只记录细节，不阻断后续构建。"""
    result = runner.run(
        [str(project_dir / "gradlew.bat"), "--stop"],
        logger=logger,
        cwd=project_dir,
        env=env,
        tail_lines=20,
        quiet=True,
    )
    if not result.ok:
        logger.detail("Gradle daemon 停止失败（退出码 {}）".format(result.code))


def _run_gradle_build(base_cmd: List[str], project_dir: Path, env: dict, logger, mirror_mode: str):
    """执行 Gradle 构建；auto 模式下网络失败自动追加镜像重试。"""
    if mirror_mode == "auto":
        return build_common.run_with_mirror(
            runner.run,
            base_cmd,
            lambda: _auto_mirror_args(logger),
            logger,
            warn_message="检测到官方仓库访问失败，切换国内镜像重试",
            cwd=project_dir,
            env=env,
            tail_lines=250,
        )
    return runner.run(base_cmd, logger=logger, cwd=project_dir, env=env, tail_lines=250)


def find_apk(project_dir: Path, build_type: str) -> Optional[Path]:
    """在 AGP 的 `outputs/apk/<build_type>/` 中定位目标 APK。

    只查精确的 build_type 目录，避免把 androidTest 等子目录中的
    `*-androidTest.apk` 当成应用产物；优先精确的 `app-<type>.apk`。
    """
    lowered = build_type.lower()
    apk_dir = project_dir / "app" / "build" / "outputs" / "apk" / lowered
    if not apk_dir.is_dir():
        return None
    exact = apk_dir / "app-{}.apk".format(lowered)
    if exact.is_file():
        return exact
    candidates: List[Path] = [
        path
        for path in apk_dir.iterdir()
        if path.is_file() and path.suffix.lower() == ".apk"
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda p: p.stat().st_mtime)


def preflight(ctx, logger) -> Optional[dict]:
    """公共前置检查，返回 {java, sdk} 或 None。"""
    javas = envmod.detect_javas()
    java = envmod.select_java(logger, preferred=ctx.java_home, candidates=javas)
    if java is None:
        logger.error("未找到可用的 JDK（需要 {}-{}）".format(config.JDK_MIN_MAJOR, config.JDK_MAX_MAJOR))
        return None
    logger.ok("Java: {}".format(java.describe()))

    roots = [Path(ctx.sdk_dir)] if getattr(ctx, "sdk_dir", None) else []
    sdks = envmod.detect_sdks(roots)
    if not sdks:
        logger.error("未找到 Android SDK")
        logger.hint("设置环境变量 ANDROID_HOME，或在 --sdk-dir 中指定路径")
        return None
    sdk = sdks[0]
    logger.ok("SDK: {}".format(sdk.root))

    if java.major < 21:
        logger.detail("提示: Gradle 9.9.4 支持 JDK 17~27（推荐 JDK 21）")
    return {"java": java, "sdk": sdk}


def build(ctx, logger) -> int:
    target = config.ANDROID_TARGETS[ctx.target]
    project_dir: Path = target["dir"]
    build_type = ctx.build_type
    logger.banner("UDP2CAL Android Build")
    logger.info("Project: {}  ({})".format(project_dir.name, target["label"]))
    logger.info("ABI:     {}".format(ctx.abi))
    logger.info("Type:    {}".format(build_type))
    if not project_dir.exists():
        logger.error("项目目录不存在: {}".format(project_dir))
        return 1

    logger.step(1, 3, "依赖自修复与组件校验")
    base = preflight(ctx, logger)
    if base is None:
        return 1
    java, sdk = base["java"], base["sdk"]
    # Gradle 优先读 local.properties；组件安装必须装进同一个 SDK，否则 --fix 也治不好
    sdk = deps.resolve_sdk(project_dir, sdk, logger)

    proxy = proxymod.resolve(getattr(ctx, "proxy_mode", "direct"), logger)
    mirror_mode = getattr(ctx, "mirror_mode", "auto")

    if not opus.ensure(logger, proxy):
        logger.hint("也可手动执行: build.bat opus")
        return 1

    if not deps.ensure_gradle_wrapper(project_dir, logger):
        return 1
    if not deps.ensure_local_properties(project_dir, sdk, logger):
        return 1

    env = _gradle_env(java, sdk, proxy)
    tool_env = dict(env)
    if proxy is not None:
        tool_env["JAVA_TOOL_OPTIONS"] = " ".join(proxymod.jvm_args(proxy))
    if getattr(ctx, "install_deps", True):
        if not deps.ensure_sdk_components(sdk, ctx.target, logger, env=tool_env):
            logger.warn("组件校验未通过，仍尝试构建（Gradle 可能自行下载）")
    else:
        logger.detail("已禁用依赖自动安装")

    # 协议层已合并为一份 Rust 实现，Gradle 在 preBuild 交叉编译 `protocol/`；
    # 缺工具链时提前给出能看懂的错误，而不是让 Gradle 报进程启动失败。
    rust = envmod.detect_rust()
    if rust is None:
        logger.error("未找到 Rust 工具链（Android 端协议层需把 protocol/ 编成 libudp2cal_protocol.so）")
        logger.hint("安装: https://rustup.rs  (winget install Rustlang.Rustup)")
        return 1
    logger.ok("Rust: {}".format(rust.version or rust.cargo))
    rust_triple = config.ANDROID_RUST_TARGETS.get(ctx.abi, "aarch64-linux-android")
    if getattr(ctx, "install_deps", True):
        if not deps.ensure_rust_target(rust, rust_triple, logger, env=tool_env):
            logger.hint("也可手动执行: rustup target add {}".format(rust_triple))
            return 1
    logger.step(2, 3, "Gradle assemble{} ({})".format(build_type, ctx.abi))
    task = "assemble{}".format(build_type)
    # 绝对路径：设置 NoDefaultCurrentDirectoryInExePath 时 cmd 不会搜索 cwd
    base_cmd = [str(project_dir / "gradlew.bat"), task, "-PtargetAbi={}".format(ctx.abi), "--console=plain"]

    init_script: Optional[Path] = None
    if mirror_mode == "force":
        init_script = _write_init_script(logger)
        if init_script:
            logger.info("已强制启用镜像: {}".format(config.MAVEN_MIRRORS[0][1]))
            base_cmd += ["-I", str(init_script)]

    # 半卸载的 JDK 会在 ~/.gradle/daemon/*/registry.bin 里留下死记录：目录还在但
    # bin/java 已缺失，Gradle 9.x 的 DaemonCompatibilitySpec.jvmCompatible 会对它
    # 调用 Jvm.forHome 并抛 JavaHomeException，直接构建失败。
    # 注册表只是缓存，构建前先清掉指向失效 JDK 的条目。
    gradle_home = _gradle_home()
    deps.heal_daemon_registry(gradle_home, logger)

    # 损坏的 transform 缓存条目（缺 metadata.bin）会让 merge*GlobalSynthetics 等
    # 任务直接失败；构建前清理，并重启仍持有旧索引的 daemon。
    if deps.heal_gradle_transforms(gradle_home, logger):
        logger.info("重启 Gradle daemon 以丢弃已失效的缓存索引")
        _stop_gradle_daemon(project_dir, env, logger)

    result = _run_gradle_build(base_cmd, project_dir, env, logger, mirror_mode)

    # 构建过程中新出现的缓存损坏：按错误里的精确路径清理后重试一次
    if not result.ok:
        broken = deps.metadata_failure_entries(result, gradle_home)
        removed = deps.remove_gradle_transform_entries(broken, logger)
        if removed:
            logger.blank()
            logger.warn("检测到 Gradle transform 缓存损坏，已清理 {} 个条目并重试".format(removed))
            _stop_gradle_daemon(project_dir, env, logger)
            result = _run_gradle_build(base_cmd, project_dir, env, logger, mirror_mode)

    if not result.ok:
        logger.blank()
        logger.error("构建失败（退出码 {}）".format(result.code))
        build_common.print_failure_tail(
            result,
            logger,
            ("error", "failed", "caused by", "what went wrong", "exception"),
        )
        return result.code if result.code else 1

    logger.step(3, 3, "收集产物")
    apk = find_apk(project_dir, build_type)
    if apk is None:
        logger.error("构建成功但未找到 APK 产物")
        logger.hint("检查目录: {}".format(project_dir / "app" / "build" / "outputs" / "apk"))
        return 1

    output = config.ROOT / "{}_{}_{}.apk".format(target["prefix"], ctx.abi, build_type)
    try:
        shutil.copy2(str(apk), str(output))
    except OSError as exc:
        logger.error("复制产物失败: {}".format(exc))
        return 1

    size_kb = output.stat().st_size // 1024
    logger.ok("{} ({} KB)".format(output.name, size_kb))
    logger.blank()
    build_common.success_box(
        logger,
        [
            "BUILD SUCCESS",
            "project: {}".format(target["label"]),
            "abi:     {}".format(ctx.abi),
            "type:    {}".format(build_type),
            "output:  {}".format(output.name),
            "size:    {} KB".format(size_kb),
        ],
    )
    return 0
