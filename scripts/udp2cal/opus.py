"""共享 libopus 源码树：自动下载、SHA256 校验、解包与本地补丁。

仓库不再保存 `opus-src/`（约 30 MB），首次构建或 `build.bat opus` 时准备：
优先使用 `scripts/.cache/opus/` 的缓存包，缺失则从 xiph.org 下载并校验，
解包到仓库根后立即应用 armeabi-v7a 所需的本地补丁。
"""

from __future__ import annotations

import hashlib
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
    dest.parent.mkdir(parents=True, exist_ok=True)
    temp = dest.with_name(dest.name + ".part")
    opener = urllib.request.build_opener()
    if proxy is not None:
        logger.info("代理: {}".format(proxy.describe()))
        opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({"http": proxy.url, "https": proxy.url})
        )
    logger.info("下载 {}".format(TARBALL_URL))
    try:
        with opener.open(TARBALL_URL, timeout=60) as response, open(str(temp), "wb") as handle:
            shutil.copyfileobj(response, handle, _CHUNK)
        temp.replace(dest)
    except (OSError, urllib.error.URLError) as exc:
        logger.error("下载失败: {}".format(exc))
        try:
            temp.unlink()
        except OSError:
            pass
        return False
    logger.ok("已下载 {}（{:.1f} MB）".format(TARBALL_NAME, dest.stat().st_size / 1048576.0))
    return True


def _extract(archive: Path, logger) -> bool:
    tree = config.OPUS_DIR
    if tree.exists():
        logger.error("{} 已存在但不是可用的 Opus {} 源码树".format(tree, OPUS_VERSION))
        logger.hint("确认无需保留后删除该目录再重试")
        return False
    config.CACHE_DIR.mkdir(parents=True, exist_ok=True)
    temp = Path(tempfile.mkdtemp(prefix="opus-", dir=str(config.CACHE_DIR)))
    try:
        with tarfile.open(str(archive), "r:gz") as tar:
            if hasattr(tarfile, "data_filter"):
                tar.extractall(str(temp), filter="data")
            else:
                tar.extractall(str(temp))
        root = temp / "opus-{}".format(OPUS_VERSION)
        if not _apply_patch(root, logger):
            return False
        shutil.move(str(root), str(tree))
        logger.ok("已解包到 {}".format(tree))
        return True
    except (OSError, tarfile.TarError) as exc:
        logger.error("解包失败: {}".format(exc))
        return False
    finally:
        shutil.rmtree(str(temp), ignore_errors=True)


def ensure(logger, proxy=None) -> bool:
    """确保 `opus-src/` 可用；必要时下载、校验、解包并打补丁。"""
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
