"""共享 libopus 源码树：自动下载、SHA256 校验、解包与本地补丁。

仓库不再保存 `opus-src/`（约 30 MB），首次构建或 `build.bat opus` 时准备：
优先使用 `scripts/.cache/opus/` 的缓存包，缺失则从 xiph.org 下载并校验，
解包到仓库根后立即应用 armeabi-v7a 所需的本地补丁。
"""

from __future__ import annotations

import hashlib
import http.client
import os
import re
import shutil
import tarfile
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from typing import Optional

from . import config

OPUS_VERSION = "1.6.1"
TARBALL_NAME = "opus-{}.tar.gz".format(OPUS_VERSION)
TARBALL_URL = "https://downloads.xiph.org/releases/opus/" + TARBALL_NAME
# 官方下载页公布的 SHA256（https://opus-codec.org/downloads/）；升级版本时同步更新
TARBALL_SHA256 = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1"

_CHUNK = 256 * 1024
_PATCH_REL = "dnn/arm/arm_dnn_map.c"
_PATCH_OLD = "#if (defined(OPUS_ARM_MAY_HAVE_DOTPROD) && !defined(OPUS_ARM_PRESUME_DOTPROD))"
_PATCH_NEW = (
    "/* 本地补丁：armv7 只有 NEON 没有 DOTPROD，nnet.h 的 RTCD 宏同样按\n"
    "   (MAY_HAVE_DOTPROD || MAY_HAVE_NEON) 选用 DNN_COMPUTE_LINEAR_IMPL，\n"
    "   此处的条件必须一致，否则 32 位 Android 链接报 undefined symbol。 */\n"
    "#if ((defined(OPUS_ARM_MAY_HAVE_DOTPROD) || defined(OPUS_ARM_MAY_HAVE_NEON)) && "
    "!defined(OPUS_ARM_PRESUME_DOTPROD))"
)


def archive_path() -> Path:
    return config.OPUS_ARCHIVE_DIR / TARBALL_NAME


def sha256sum(path: Path) -> str:
    digest = hashlib.sha256()
    with open(str(path), "rb") as handle:
        for block in iter(lambda: handle.read(_CHUNK), b""):
            digest.update(block)
    return digest.hexdigest()


def _version(tree: Path) -> Optional[str]:
    try:
        text = (tree / "package_version").read_text(encoding="utf-8")
    except OSError:
        return None
    return text.strip().partition("=")[2].strip().strip('"') or None


def check(logger) -> Optional[bool]:
    """检查源码树：True 就绪 / None 未下载 / False 存在但不完整或版本不符。"""
    tree = config.OPUS_DIR
    if not tree.exists():
        logger.warn("未下载（构建时自动准备）")
        return None
    version = _version(tree)
    if version != OPUS_VERSION:
        logger.error("{} 版本异常: {}（需要 {}）".format(tree, version or "无法识别", OPUS_VERSION))
        logger.hint("确认无需保留后删除该目录再重试")
        return False
    if not _patched(tree):
        logger.warn("{} 尚未应用本地补丁（构建前会自动补上）".format(_PATCH_REL))
        return False
    logger.ok("Opus {} ({})".format(version, tree))
    return True


def _patched(tree: Path) -> bool:
    try:
        return _PATCH_NEW in (tree / _PATCH_REL).read_text(encoding="utf-8")
    except OSError:
        return False


def _apply_patch(tree: Path, logger) -> bool:
    path = tree / _PATCH_REL
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        logger.error("读取 {} 失败: {}".format(path, exc))
        return False
    if _PATCH_NEW in text:
        return True
    if _PATCH_OLD not in text:
        logger.error("{} 未找到预期代码，无法应用本地补丁".format(_PATCH_REL))
        logger.hint("Opus 版本可能已变化，请更新 scripts/udp2cal/opus.py 中的补丁")
        return False
    try:
        with path.open("w", encoding="utf-8", newline="") as handle:
            handle.write(text.replace(_PATCH_OLD, _PATCH_NEW, 1))
    except OSError as exc:
        logger.error("写入 {} 失败: {}".format(path, exc))
        return False
    logger.ok("已应用本地补丁: {}".format(_PATCH_REL))
    return True


def _download(dest: Path, logger, proxy) -> bool:
    temp = dest.with_name("{}.{}.part".format(dest.name, config.unique_token()))
    if proxy is None:
        # 默认 build_opener() 会带上读取环境变量/注册表的 ProxyHandler，
        # 失效的系统代理会让直连下载失败；显式传空 ProxyHandler 禁用代理。
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    else:
        logger.info("代理: {}".format(proxy.describe()))
        opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({"http": proxy.url, "https": proxy.url})
        )
    logger.info("下载 {}".format(TARBALL_URL))
    try:
        # 缓存目录不可创建（只读检出/父路径是文件/权限）时应记录错误并返回 False，
        # 与下载失败保持同一错误处理路径，而不是把 OSError 抛给调用方。
        dest.parent.mkdir(parents=True, exist_ok=True)
        with opener.open(TARBALL_URL, timeout=60) as response, open(str(temp), "wb") as handle:
            shutil.copyfileobj(response, handle, _CHUNK)
        os.replace(str(temp), str(dest))
    except (OSError, urllib.error.URLError, http.client.HTTPException) as exc:
        logger.error("下载失败: {}".format(exc))
        return False
    finally:
        # 任何失败（含 IncompleteRead 等 HTTPException、KeyboardInterrupt）都不留 .part；
        # 成功时 os.replace 已移走临时文件，此处不存在也无害。
        try:
            if temp.exists():
                temp.unlink()
        except OSError:
            pass
    logger.ok("已下载 {}（{:.1f} MB）".format(TARBALL_NAME, dest.stat().st_size / 1048576.0))
    return True


def _safe_extract(tar: tarfile.TarFile, dest: Path, logger) -> bool:
    """手动逐条安全解包，兼容老版本 Python 且不受 tarfile filter 可用性影响。

    只接受 `opus-<version>/` 下的普通文件与目录；拒绝绝对路径、`..`、
    符号链接/硬链接、设备文件等，避免 tar slip。
    """
    dest = dest.resolve()
    expected_root = "opus-{}".format(OPUS_VERSION)
    dest_text = str(dest)
    for member in tar.getmembers():
        name = member.name.replace("\\", "/")
        while name.startswith("./"):
            name = name[2:]
        if not name or name == ".":
            continue
        if name.startswith("/") or re.match(r"^[A-Za-z]:", name):
            logger.error("归档包含绝对路径，拒绝解包: {}".format(member.name))
            return False
        parts = [part for part in name.split("/") if part not in ("", ".")]
        if not parts:
            continue
        if any(part == ".." for part in parts):
            logger.error("归档路径越界，拒绝解包: {}".format(member.name))
            return False
        if parts[0] != expected_root:
            logger.error("归档包含非预期路径，拒绝解包: {}".format(member.name))
            return False
        if member.issym() or member.islnk() or not (member.isdir() or member.isfile()):
            logger.error("归档包含链接或特殊文件，拒绝解包: {}".format(member.name))
            return False
        target = dest.joinpath(*parts)
        try:
            resolved = target.resolve()
            if os.path.commonpath([dest_text, str(resolved)]) != dest_text:
                logger.error("归档路径越界，拒绝解包: {}".format(member.name))
                return False
        except (OSError, ValueError):
            logger.error("归档路径非法，拒绝解包: {}".format(member.name))
            return False
        if member.isdir():
            try:
                target.mkdir(parents=True, exist_ok=True)
            except OSError as exc:
                logger.error("解包目录失败: {}".format(exc))
                return False
            continue
        if target.exists() and target.is_dir():
            logger.error("归档路径类型冲突: {}".format(member.name))
            return False
        source = tar.extractfile(member)
        if source is None:
            logger.error("归档文件无法读取: {}".format(member.name))
            return False
        try:
            target.parent.mkdir(parents=True, exist_ok=True)
            with source, open(str(target), "wb") as handle:
                shutil.copyfileobj(source, handle, _CHUNK)
        except OSError as exc:
            logger.error("解包文件失败: {} ({})".format(member.name, exc))
            return False
    return True


def _extract(archive: Path, logger) -> bool:
    tree = config.OPUS_DIR
    if tree.exists():
        logger.error("{} 已存在但不是可用的 Opus {} 源码树".format(tree, OPUS_VERSION))
        logger.hint("确认无需保留后删除该目录再重试")
        return False
    try:
        config.CACHE_DIR.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        logger.error("缓存目录不可创建: {}".format(exc))
        return False
    try:
        temp = Path(tempfile.mkdtemp(prefix="opus-", dir=str(config.CACHE_DIR)))
    except OSError as exc:
        logger.error("无法创建临时解包目录: {}".format(exc))
        return False
    try:
        with tarfile.open(str(archive), "r:gz") as tar:
            if not _safe_extract(tar, temp, logger):
                return False
        root = temp / "opus-{}".format(OPUS_VERSION)
        if not root.is_dir():
            logger.error("归档缺少 {} 目录".format(root.name))
            return False
        if not _apply_patch(root, logger):
            return False
        if tree.exists():
            # 并发解包或用户目录在解包期间出现：不覆盖，复用/报错由 ensure 判断
            if _version(tree) == OPUS_VERSION and _patched(tree):
                logger.ok("检测到已存在的 Opus {} 源码树，复用 {}".format(OPUS_VERSION, tree))
                return True
            logger.error("{} 已存在但不是可用的 Opus {} 源码树".format(tree, OPUS_VERSION))
            return False
        try:
            os.rename(str(root), str(tree))
        except OSError:
            if tree.exists() and _version(tree) == OPUS_VERSION and _patched(tree):
                logger.ok("检测到并发解包结果，复用 {}".format(tree))
                return True
            raise
        logger.ok("已解包到 {}".format(tree))
        return True
    except (OSError, tarfile.TarError) as exc:
        logger.error("解包失败: {}".format(exc))
        return False
    finally:
        shutil.rmtree(str(temp), ignore_errors=True)


def _ensure_locked(logger, proxy) -> bool:
    state = check(logger)
    if state is True:
        return True
    if state is False:
        # 已存在但版本/内容异常时不动用户数据，只有“版本正确、缺补丁”可自动修复
        if _version(config.OPUS_DIR) == OPUS_VERSION:
            return _apply_patch(config.OPUS_DIR, logger)
        return False

    archive = archive_path()
    if archive.is_file() and sha256sum(archive) == TARBALL_SHA256:
        logger.ok("使用缓存 {}（SHA256 校验通过）".format(archive))
    else:
        if archive.exists():
            logger.warn("缓存校验失败，重新下载: {}".format(archive))
            try:
                archive.unlink()
            except OSError:
                pass
        if not _download(archive, logger, proxy):
            return False
        digest = sha256sum(archive)
        if digest != TARBALL_SHA256:
            logger.error("SHA256 不匹配: {}".format(digest))
            logger.hint("期望 {}".format(TARBALL_SHA256))
            try:
                archive.unlink()
            except OSError:
                pass
            return False
        logger.ok("SHA256 校验通过")
    return _extract(archive, logger)


def ensure(logger, proxy=None) -> bool:
    """确保 `opus-src/` 可用；必要时下载、校验、解包并打补丁。"""
    with config.file_lock(config.OPUS_DIR):
        return _ensure_locked(logger, proxy)
