"""ADB 调试流程：编译 Debug APK、安装、清理日志、Logcat 监控。

对应原 debug_adb.bat 的 --build / --install / --clear / --monitor / --winlog / --all。
"""

from __future__ import annotations

import copy
import os
import subprocess
import zipfile
from pathlib import Path
from typing import List, Optional, Tuple

from . import android as androidmod, config, deps, env as envmod, runner

PACKAGE_NAME = "com.udp2cal.app"
# 应用内实际使用的 Log tag（Kotlin 常量与 JNI/C 的 ANDROID_LOG_* TAG），
# 外加崩溃/系统错误相关 tag 与 `*:E` 兜底，避免只看到业务日志而漏掉崩溃堆栈。
LOGCAT_TAGS = (
    "MainActivity:V CaptureService:V UdpSender:V AudioPlayer:V DiscoveryManager:V "
    "WifiNetworkBinder:V OpusEncoder:V OpusDecoder:V OpusNative:V OpusDecodeNative:V "
    "ProtocolNative:V OpusJNI:V OpusDecodeJNI:V "
    "AndroidRuntime:E ActivityManager:W libc:F *:E"
)
WIN_DEBUG_LOG = Path(os.environ.get("LOCALAPPDATA", "")) / "UDP2CAL" / "udp2cal.log"


def _resolve_sdk_for_adb(ctx, logger):
    """与 Android 构建一致：local.properties 的 sdk.dir 优先于探测结果。"""
    project_dir = Path(config.ANDROID_TARGETS["modern"]["dir"])
    roots = [Path(ctx.sdk_dir)] if getattr(ctx, "sdk_dir", None) else []
    sdks = envmod.detect_sdks(roots)
    if sdks:
        return deps.resolve_sdk(project_dir, sdks[0], logger)
    # 环境变量/常见位置都没找到 SDK 时，仍尊重 local.properties（Gradle 也在读它）
    local = deps.read_sdk_dir(project_dir)
    if local:
        path = deps.resolve_sdk_path(project_dir, local)
        if envmod.is_valid_sdk(path):
            logger.detail("SDK: {} (local.properties)".format(path))
            return envmod.SdkInfo(root=path, source="local.properties")
    return None


def _resolve_adb(ctx, logger) -> Optional[Path]:
    sdk = _resolve_sdk_for_adb(ctx, logger)
    adb = envmod.detect_adb(sdk, getattr(ctx, "adb_path", None))
    if adb is None:
        logger.error("未找到 adb")
        logger.hint("在 Android SDK 的 platform-tools 目录中，或用 --adb 指定路径")
        return None
    logger.detail("adb: {}".format(adb))
    return adb


_DEVICE_STATES = frozenset((
    "device", "offline", "unauthorized", "authorizing", "recovery",
    "sideload", "bootloader", "failed", "no",
))


def _list_device_states(adb: Path) -> List[Tuple[str, str]]:
    """返回 adb devices 列出的全部 (serial, state)，保留 unauthorized/offline。"""
    result = runner.capture([str(adb), "devices"], timeout=30)
    entries: List[Tuple[str, str]] = []
    for line in result.lines:
        text = line.strip()
        # 跳过表头、空行与 adb 守护进程启动/版本提示
        if not text or text.startswith("*") or text.startswith("List of devices"):
            continue
        parts = text.split()
        if len(parts) >= 2 and parts[1] in _DEVICE_STATES:
            entries.append((parts[0], parts[1]))
    return entries


def _list_devices(adb: Path) -> List[str]:
    return [serial for serial, state in _list_device_states(adb) if state == "device"]


def _requested_serial(ctx) -> Optional[str]:
    """目标设备 serial：优先 --serial（若提供），其次环境变量 ANDROID_SERIAL。"""
    value = (getattr(ctx, "adb_serial", None) or "").strip()
    if not value:
        value = (os.environ.get("ANDROID_SERIAL") or "").strip()
    return value or None


def _ensure_device(adb: Path, logger, serial: Optional[str] = None) -> Optional[str]:
    """确认唯一目标设备；返回要传给 adb -s 的 serial，失败返回 None。"""
    entries = _list_device_states(adb)
    if not entries:
        logger.error("未检测到 Android 设备")
        logger.hint("确认 1) USB 调试已开启  2) adb 驱动已安装  3) 已在设备上授权本机")
        return None
    for item_serial, state in entries:
        if state != "device":
            logger.warn("设备 {} 状态为 {}（需在手机上确认 USB 调试授权或重新连接）".format(item_serial, state))
    if serial:
        matches = [(s, st) for s, st in entries if s == serial]
        if not matches:
            logger.error("指定的设备 {} 不在已连接列表中: {}".format(
                serial, ", ".join("{} [{}]".format(s, st) for s, st in entries)))
            logger.hint("请检查 ANDROID_SERIAL / --serial，或断开其他设备后重试")
            return None
        state = matches[0][1]
        if state != "device":
            logger.error("指定的设备 {} 状态为 {}，无法使用".format(serial, state))
            logger.hint("请在手机上确认 USB 调试授权后重试")
            return None
        logger.ok("使用指定设备: {}".format(serial))
        return serial
    if len(entries) > 1:
        # adb 不会自动挑设备，必须用 -s 指定；保留未授权/离线设备在列表中说明原因
        logger.error("检测到多台设备: {}".format(
            ", ".join("{} [{}]".format(s, st) for s, st in entries)))
        logger.hint("请用 --serial <设备序列号> 或环境变量 ANDROID_SERIAL=<设备序列号> 指定目标设备，或断开其他设备后重试")
        return None
    serial_found, state = entries[0]
    if state != "device":
        logger.error("设备 {} 状态为 {}，无法使用".format(serial_found, state))
        logger.hint("请在手机上确认 USB 调试授权后重试")
        return None
    logger.ok("设备已连接: {}".format(serial_found))
    return serial_found


def _adb_args(adb: Path, serial: Optional[str], *args: str) -> List[str]:
    cmd = [str(adb)]
    if serial:
        cmd += ["-s", serial]
    cmd += [str(arg) for arg in args]
    return cmd


def apk_abis(apk: Path) -> Optional[List[str]]:
    """读取 APK 内 `lib/<abi>/` 目录返回 ABI 列表；不是有效 zip 时返回 None。"""
    try:
        with zipfile.ZipFile(str(apk)) as zf:
            abis = set()
            for name in zf.namelist():
                if not name.startswith("lib/"):
                    continue
                parts = name.split("/")
                if len(parts) >= 3 and parts[1]:
                    abis.add(parts[1])
            return sorted(abis)
    except (OSError, zipfile.BadZipFile):
        return None


def _failure_reason(output: str) -> str:
    """从 adb 输出里取一行失败原因，用于日志。"""
    for line in output.splitlines():
        text = line.strip()
        if "Failure [" in text or text.startswith("adb: failed"):
            return text
    return ""


def _install(adb: Path, apk: Path, logger, serial: Optional[str] = None) -> bool:
    logger.info("安装 {} ...".format(apk.name))
    result = runner.run(
        _adb_args(adb, serial, "install", "-r", str(apk)), logger=logger, tail_lines=40
    )
    # 版本降级可用 -d 保留数据；签名冲突手动卸载会清空应用私有数据，绝不自动 uninstall
    if not result.ok and "INSTALL_FAILED_VERSION_DOWNGRADE" in result.tail.upper():
        logger.warn("版本降级，使用 install -r -d 保留数据重试")
        result = runner.run(
            _adb_args(adb, serial, "install", "-r", "-d", str(apk)), logger=logger, tail_lines=40
        )
    if result.ok:
        logger.ok("安装成功")
        return True

    reason = _failure_reason(result.tail)
    logger.error("安装失败（未卸载，已保留应用数据）: {}".format(reason or "原因见上方 adb 输出"))
    logger.hint("若需卸载重装，请先在设备上手动卸载 {}（会清除应用私有数据）".format(PACKAGE_NAME))
    return False


def run_adb(ctx, logger) -> int:
    actions = {
        "build": bool(getattr(ctx, "adb_build", False)),
        "install": bool(getattr(ctx, "adb_install", False)),
        "clear": bool(getattr(ctx, "adb_clear", False)),
        "monitor": bool(getattr(ctx, "adb_monitor", False)),
        "winlog": bool(getattr(ctx, "adb_winlog", False)),
    }
    if getattr(ctx, "adb_all", False):
        actions = {key: True for key in actions}

    if not any(actions.values()):
        _print_usage(logger)
        return 0

    logger.banner("udp2cal ADB 调试")

    # 仅打开 Windows 日志 / 只编译时不需要设备，也不应因 adb 缺失而失败
    needs_device = actions["install"] or actions["clear"] or actions["monitor"]
    adb: Optional[Path] = None
    serial: Optional[str] = None
    if needs_device:
        adb = _resolve_adb(ctx, logger)
        if adb is None:
            return 1
        serial = _ensure_device(adb, logger, _requested_serial(ctx))
        if not serial:
            return 1

    steps = [name for name, enabled in actions.items() if enabled]
    total = len(steps)
    index = 0

    if actions["build"]:
        index += 1
        logger.step(index, total, "编译 Debug APK")
        sub_ctx = copy.copy(ctx)
        sub_ctx.target = getattr(ctx, "target", "modern")
        sub_ctx.build_type = "Debug"
        sub_ctx.abi = getattr(ctx, "abi", None) or "arm64-v8a"
        code = androidmod.build(sub_ctx, logger)
        if code != 0:
            logger.error("编译失败，中止后续步骤")
            return code

    apk: Optional[Path] = None
    if actions["install"]:
        index += 1
        logger.step(index, total, "安装 APK 到设备")
        assert adb is not None
        project_dir = config.ANDROID_TARGETS[getattr(ctx, "target", "modern")]["dir"]
        apk = androidmod.find_apk(project_dir, "Debug")
        if apk is None:
            logger.error("未找到 Debug APK，请先执行 --build")
            logger.hint("期望路径: {}/app/build/outputs/apk/debug/app-debug.apk".format(project_dir))
            return 1
        requested_abi = getattr(ctx, "abi", None) or "arm64-v8a"
        apk_abi_list = apk_abis(apk)
        if apk_abi_list is None:
            logger.warn("无法读取 APK（不是有效 zip），跳过 ABI 校验: {}".format(apk))
        elif not apk_abi_list:
            logger.warn("APK 内未发现 lib/<abi>/ 原生库，无法校验 --abi {}（继续安装）".format(requested_abi))
        elif requested_abi not in apk_abi_list:
            logger.error("APK 内置 ABI ({}) 与 --abi {} 不匹配: {}".format(
                ", ".join(apk_abi_list), requested_abi, apk))
            logger.hint("请先执行 --build --abi {} 重新构建，避免安装上一次留下的其他 ABI 包".format(requested_abi))
            return 1
        if not _install(adb, apk, logger, serial=serial):
            return 1

    if actions["clear"]:
        index += 1
        logger.step(index, total, "清空 Logcat 缓冲")
        assert adb is not None
        result = runner.run(_adb_args(adb, serial, "logcat", "-c"), logger=logger, tail_lines=10)
        if not result.ok:
            logger.error("清空 Logcat 失败（退出码 {}）".format(result.code))
            return 1
        logger.ok("缓冲已清空")

    if actions["winlog"]:
        index += 1
        logger.step(index, total, "打开 Windows 调试日志")
        _open_winlog(logger)

    if actions["monitor"]:
        index += 1
        logger.step(index, total, "Logcat 监控")
        assert adb is not None
        if not _monitor(adb, logger, serial=serial):
            return 1

    return 0


def _monitor(adb: Path, logger, serial: Optional[str] = None) -> bool:
    logger.blank()
    logger.info("请在手机上：打开 udp2cal → 点击「开始采集」")
    logger.info("按 Ctrl+C 退出监控")
    logger.blank()
    try:
        result = runner.run(
            _adb_args(adb, serial, "logcat", "-v", "time", "-s") + LOGCAT_TAGS.split(),
            logger=logger,
            tail_lines=10,
        )
    except KeyboardInterrupt:
        logger.blank()
        logger.ok("已停止 Logcat 监控")
        return True
    if not result.ok:
        logger.error("Logcat 监控异常退出（退出码 {}）".format(result.code))
    return result.ok


def _open_winlog(logger) -> None:
    if not WIN_DEBUG_LOG.exists():
        logger.warn("Windows 调试日志尚未生成（需用 debug 构建运行）")
        logger.hint("期望路径: {}".format(WIN_DEBUG_LOG))
        return
    logger.info("打开 {}".format(WIN_DEBUG_LOG))
    try:
        subprocess.Popen(["notepad.exe", str(WIN_DEBUG_LOG)])
    except OSError as exc:
        logger.warn("无法启动记事本: {}".format(exc))


def _print_usage(logger) -> None:
    logger.blank()
    logger.info("用法: build.bat adb [选项]")
    logger.blank()
    logger.info("选项:")
    logger.info("  --build     编译 Debug APK")
    logger.info("  --install   安装 APK 到设备")
    logger.info("  --clear     清空 Logcat 缓冲")
    logger.info("  --monitor   启动 Logcat 监控 (应用各 Log tag + 崩溃/系统错误)")
    logger.info("  --winlog    打开 Windows 调试日志 (%LOCALAPPDATA%\\UDP2CAL\\udp2cal.log)")
    logger.info("  --all       执行全部上述操作")
    logger.info("  --abi ABI   目标 ABI: arm64-v8a(默认) | armeabi-v7a")
    logger.info("  --serial S  目标设备序列号（默认取环境变量 ANDROID_SERIAL）")
    logger.blank()
    logger.info("多设备时用 --serial <serial> 或环境变量 ANDROID_SERIAL=<serial> 指定目标设备。")
    logger.blank()
    logger.info("示例:")
    logger.hint("build.bat adb --all        一键编译 + 安装 + 监控")
    logger.hint("build.bat adb --monitor    仅启动 Logcat 监控")
