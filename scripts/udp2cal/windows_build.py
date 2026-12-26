"""Windows 可执行文件构建（Rust + MSVC）。

保留原 build_windows.bat 的关键环境设置：
    CMAKE_POLICY_VERSION_MINIMUM=3.5
    CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP=none
这两项是 cmake 依赖与 release 符号处理能通过的前提，不做所谓"优化"。
"""

from __future__ import annotations

import glob
import shutil
from pathlib import Path
from typing import List, Optional

from . import build_common, config, deps, env as envmod, opus, proxy as proxymod, runner


def find_upx() -> Optional[Path]:
    """在仓库根与 PATH 中定位 upx.exe（兼容任意版本目录名）。"""
    for pattern in ("upx*/upx.exe", "upx*/upx64.exe", "upx.exe"):
        hits = sorted(glob.glob(str(config.ROOT / pattern)))
        if hits:
            return Path(hits[-1])
    found = shutil.which("upx")
    return Path(found) if found else None


def _cargo_env(proxy) -> dict:
    env = runner.clean_env(
        {
            "CMAKE_POLICY_VERSION_MINIMUM": "3.5",
            "CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP": "none",
            "CARGO_TERM_COLOR": "always",
        },
        # 显式移除 CARGO_TARGET_DIR：下面按 windows/target/<triple>/<profile>
        # 定位产物与清理旧文件，外部 target 目录会让构建成功却找不到产物。
        unset=("_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "CARGO_TARGET_DIR"),
    )
    proxymod.apply_env(env, proxy)
    return env


def artifact_path(project_dir: Path, triple: str, profile: str) -> Path:
    """cargo 在本项目下的固定产物路径（与 _cargo_env 清除 CARGO_TARGET_DIR 配套）。"""
    return project_dir / "target" / triple / profile / "udp2cal.exe"


def build_cargo_command(cargo, triple: str, build_type: str, locked: bool = False) -> List[str]:
    cmd = [str(cargo), "build", "--target", triple]
    if build_type == "Release":
        cmd.append("--release")
    if locked:
        # 仓库带 Cargo.lock，默认锁定依赖版本保证可复现
        cmd.append("--locked")
    return cmd


def find_rust_lld(rust) -> Optional[Path]:
    """定位 Rust 工具链随附的 rust-lld（LLD 的 PE/COFF 驱动）。

    rustup 安装的 windows-msvc 工具链在
    ``<sysroot>/lib/rustlib/<host>/bin/rust-lld.exe`` 提供多调用 LLD；
    rustc 识别该文件名后会自动以 ``-flavor link`` 调用，可替代 MSVC link.exe。
    未随工具链提供时返回 None，调用方回退到默认链接器。
    """
    sysroot = runner.capture([str(rust.rustc), "--print", "sysroot"], timeout=20)
    if not sysroot.ok or not sysroot.lines:
        return None
    version = runner.capture([str(rust.rustc), "-vV"], timeout=20)
    host = ""
    if version.ok:
        for line in version.lines:
            if line.startswith("host:"):
                host = line.split(":", 1)[1].strip()
                break
    if not host:
        return None
    lld = Path(sysroot.lines[0].strip()) / "lib" / "rustlib" / host / "bin" / "rust-lld.exe"
    return lld if lld.is_file() else None


def linker_env(triple: str, lld: Path) -> dict:
    """让 cargo 对指定目标改用 rust-lld 的环境变量（不覆盖用户 RUSTFLAGS）。"""
    key = "CARGO_TARGET_{}_LINKER".format(triple.upper().replace("-", "_"))
    return {key: str(lld)}


def _mirror_args() -> List[str]:
    return [
        "--config",
        'source.crates-io.replace-with="{}"'.format(config.CARGO_MIRROR_NAME),
        "--config",
        'source.{}.registry="{}"'.format(config.CARGO_MIRROR_NAME, config.CARGO_MIRROR_REGISTRY),
    ]


def build(ctx, logger) -> int:
    arch = getattr(ctx, "arch", "x64")
    build_type = getattr(ctx, "win_type", "Release")
    triple = config.WINDOWS_TARGETS[arch]
    profile = "debug" if build_type == "Debug" else "release"

    logger.banner("UDP2CAL Windows Build")
    logger.info("Mode:   {}".format(build_type))
    logger.info("Target: {}  (_{})".format(triple, "x64" if arch == "x64" else "x86"))

    project_dir = config.WINDOWS_DIR
    if not project_dir.exists():
        logger.error("目录不存在: {}".format(project_dir))
        return 1

    # ---------------- 步骤 1：工具链
    logger.step(1, 3, "工具链检查")
    rust = envmod.detect_rust()
    if rust is None:
        logger.error("未找到 Rust 工具链")
        logger.hint("安装: https://rustup.rs  (winget install Rustlang.Rustup)")
        return 1
    logger.ok("Rust: {}".format(rust.version or rust.rustc))

    lld = None if getattr(ctx, "no_lld", False) else find_rust_lld(rust)
    if lld is not None:
        logger.ok("Linker: rust-lld ({})".format(lld))
    else:
        logger.detail("Linker: 系统默认（MSVC link.exe）")

    cmake_path, cmake_version = envmod.detect_cmake()
    if cmake_path is None:
        logger.error("未找到 CMake（构建脚本依赖 cmake）")
        logger.hint("安装: winget install Kitware.CMake，并确保加入 PATH")
        return 1
    if not envmod.cmake_version_supported(cmake_version):
        logger.error("CMake {} 不满足版本要求（需要 3.22+）".format(cmake_version or "版本未知"))
        logger.hint("请升级 CMake 至 3.22 或更高版本")
        return 1
    logger.ok("CMake: {} ({})".format(cmake_version or "?", cmake_path))

    msvc = envmod.detect_msvc()
    if msvc is None:
        logger.warn("未检测到 MSVC 工具链，链接阶段可能失败")
        logger.hint("安装 Visual Studio Build Tools（含 C++ 生成工具）")
    else:
        logger.ok("MSVC: {}".format(msvc))

    proxy = proxymod.resolve(getattr(ctx, "proxy_mode", "direct"), logger)
    mirror_mode = getattr(ctx, "mirror_mode", "auto")

    if not opus.ensure(logger, proxy):
        logger.hint("也可手动执行: build.bat opus")
        return 1

    if getattr(ctx, "install_deps", True):
        dep_env = _cargo_env(proxy)
        if not deps.ensure_rust_target(rust, triple, logger, env=dep_env):
            return 1
    else:
        logger.detail("已禁用依赖自动安装")

    # ---------------- 步骤 2：编译
    logger.step(2, 3, "cargo build ({})".format(build_type))
    stale = artifact_path(project_dir, triple, profile)
    if stale.exists():
        try:
            stale.unlink()
            logger.detail("已清理旧产物: target/{}/{}/udp2cal.exe".format(triple, profile))
        except OSError:
            pass

    env = _cargo_env(proxy)
    if lld is not None:
        env.update(linker_env(triple, lld))

    locked_flag = getattr(ctx, "locked", None)
    if locked_flag is None:
        locked_flag = (project_dir / "Cargo.lock").is_file()
    cmd = build_cargo_command(rust.cargo, triple, build_type, locked=bool(locked_flag))
    if mirror_mode == "force":
        cmd += _mirror_args()
        logger.info("已强制启用 Cargo 镜像: {}".format(config.CARGO_MIRROR_REGISTRY))

    if mirror_mode == "auto":
        result = build_common.run_with_mirror(
            runner.run,
            cmd,
            _mirror_args,
            logger,
            warn_message="检测到 crates.io 访问失败，切换国内镜像重试",
            cwd=project_dir,
            env=env,
            tail_lines=250,
        )
    else:
        result = runner.run(cmd, logger=logger, cwd=project_dir, env=env, tail_lines=250)

    if not result.ok:
        logger.blank()
        logger.error("编译失败（退出码 {}）".format(result.code))
        build_common.print_failure_tail(
            result,
            logger,
            ("error", "failed", "cannot find", "undefined reference"),
        )
        return result.code if result.code else 1

    # ---------------- 步骤 3：产物处理
    logger.step(3, 3, "收集产物")
    source = artifact_path(project_dir, triple, profile)
    if not source.exists():
        logger.error("未找到构建产物: {}".format(source))
        return 1

    size_kb = source.stat().st_size // 1024
    logger.ok("原始产物: {} KB".format(size_kb))

    suffix = "_x64" if arch == "x64" else "_x86"
    tag = "-debug" if build_type == "Debug" else ""
    upx_tag = ""
    release_like = build_type != "Debug"
    use_upx = bool(getattr(ctx, "upx", False))
    upx_path = find_upx() if use_upx and release_like else None

    if use_upx and release_like:
        if upx_path is None:
            logger.warn("未找到 upx.exe，跳过压缩")
        else:
            logger.info("UPX 压缩: {}".format(upx_path))
            upx_result = runner.run(
                [str(upx_path), "--best", "--quiet", str(source)],
                logger=logger,
                env=env,
                tail_lines=40,
            )
            if upx_result.ok:
                compressed_kb = source.stat().st_size // 1024
                logger.ok("UPX: {} KB -> {} KB".format(size_kb, compressed_kb))
                upx_tag = ".upx"
                size_kb = compressed_kb
            else:
                logger.warn("UPX 压缩失败，保留未压缩产物")
    elif use_upx and not release_like:
        logger.detail("Debug 构建不进行 UPX 压缩")

    output = config.ROOT / "udp2cal{}{}{}.exe".format(suffix, tag, upx_tag)
    try:
        shutil.copy2(str(source), str(output))
    except OSError as exc:
        logger.error("复制产物失败: {}".format(exc))
        return 1

    final_kb = output.stat().st_size // 1024
    logger.blank()
    build_common.success_box(
        logger,
        [
            "BUILD SUCCESS",
            "mode:   {}".format(build_type),
            "target: {}".format(triple),
            "output: {}".format(output.name),
            "size:   {} KB".format(final_kb),
        ],
    )
    return 0
