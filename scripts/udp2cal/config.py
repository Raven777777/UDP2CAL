"""全局常量：路径、构建目标、镜像源、工具链搜索位置。

所有路径均基于仓库根目录推导，脚本可从任意工作目录调用。
"""

from __future__ import annotations

import contextlib
import hashlib
import os
import threading
import time
import uuid
from pathlib import Path

# ---------------------------------------------------------------- 路径

SCRIPTS_DIR = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS_DIR.parent
LOG_DIR = SCRIPTS_DIR / "logs"
CACHE_DIR = SCRIPTS_DIR / ".cache"

# 共享 libopus 源码树：不入库，由 scripts/udp2cal/opus.py 自动拉取并校验
OPUS_DIR = ROOT / "opus-src"
OPUS_ARCHIVE_DIR = CACHE_DIR / "opus"

# ---------------------------------------------------------------- Android 构建目标

ANDROID_TARGETS = {
    "modern": {
        "dir": ROOT / "android",
        "prefix": "udp2cal",
        "label": "Modern (minSdk 29 / Android 10+)",
        "compile_sdk": "android-37.2",
        # 项目锁定的 NDK 版本（与 build.gradle.kts 的 ndkVersionStr 一致）；启用了 externalNativeBuild，必须存在
        "ndk": "27.0.12077973",
    },
}

ANDROID_ABIS = ("arm64-v8a", "armeabi-v7a")
# 协议层（`protocol/`）由 Rust 交叉编译成 `libudp2cal_protocol.so`，每个 ABI 对应一个 rust target
ANDROID_RUST_TARGETS = {
    "arm64-v8a": "aarch64-linux-android",
    "armeabi-v7a": "armv7-linux-androideabi",
}
ANDROID_BUILD_TOOLS = "37.0.0"
ANDROID_CMAKE_VERSION = "3.22.1"

# ---------------------------------------------------------------- Windows 构建

WINDOWS_DIR = ROOT / "windows"
WINDOWS_TARGETS = {
    "x64": "x86_64-pc-windows-msvc",
    "x86": "i686-pc-windows-msvc",
}

# ---------------------------------------------------------------- JDK 约束
#
# AGP 9.5.3 + Gradle 9.9.4 的实际支持区间：
#   - Gradle 9.9.4 支持 Java 17~27，Java 28+ 无法启动
#   - AGP 9.5 要求至少 JDK 17
# 因此只接受 17 <= major <= 27，JDK 28+ 会被显式跳过。

JDK_MIN_MAJOR = 17
JDK_MAX_MAJOR = 27

JDK_SEARCH_PATTERNS = (
    r"C:\Program Files\Microsoft\jdk-*",
    r"C:\Program Files\Java\jdk-*",
    r"C:\Program Files\Java\jdk1.*",
    r"C:\Program Files\Eclipse Adoptium\jdk-*",
    r"C:\Program Files\Zulu\zulu-*",
    r"C:\Program Files\BellSoft\LibericaJDK-*",
    r"C:\Program Files\Amazon Corretto\jdk*",
    r"%LOCALAPPDATA%\Programs\Eclipse Adoptium\jdk-*",
    r"%LOCALAPPDATA%\Programs\Microsoft\jdk-*",
    r"%USERPROFILE%\.jdks\*",
    # Android Studio 自带 JBR 也一并探测（可能高于受支持上限，由版本过滤排除）
    r"C:\Program Files\Android\Android Studio\jbr",
)

# ---------------------------------------------------------------- Android SDK 搜索位置

SDK_SEARCH_PATTERNS = (
    r"%LOCALAPPDATA%\Android\Sdk",
    r"%USERPROFILE%\AppData\Local\Android\Sdk",
    r"C:\Android\sdk",
    r"C:\Android\Sdk",
    r"C:\Program Files\Android\sdk",
)

SDK_COMPONENT_SUBDIRS = ("platforms", "build-tools", "cmdline-tools", "platform-tools")

# ---------------------------------------------------------------- 代理

# 常见本地代理监听端口（按使用频率排序），用于系统未配置代理时兜底探测
COMMON_PROXY_PORTS = (10808, 10809, 7890, 7897, 1080, 8889, 2080, 33210, 8080)

PROXY_ENV_KEYS = ("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy")

# ---------------------------------------------------------------- 镜像

# Maven 镜像按优先级排列；仅在直连失败时注入
MAVEN_MIRRORS = (
    ("aliyun-google", "https://maven.aliyun.com/repository/google"),
    ("aliyun-public", "https://maven.aliyun.com/repository/public"),
    ("aliyun-central", "https://maven.aliyun.com/repository/central"),
    ("aliyun-gradle-plugin", "https://maven.aliyun.com/repository/gradle-plugin"),
    ("tencent-public", "https://mirrors.cloud.tencent.com/nexus/repository/maven-public/"),
)

# Cargo 镜像通过 `cargo --config` 注入，不修改任何全局配置文件
CARGO_MIRROR_NAME = "udp2cal"
CARGO_MIRROR_REGISTRY = "sparse+https://rsproxy.cn/index/"

# 直连失败的特征串（小写匹配），用于决定是否切换镜像重试
NETWORK_FAILURE_MARKERS = (
    "could not resolve",
    "could not get",
    "connection timed out",
    "read timed out",
    "connect timed out",
    "connection refused",
    "network is unreachable",
    "no route to host",
    "spurious network error",
    "failed to download",
    "ssl handshake",
    "remote host terminated",
    "temporary failure in name resolution",
    "unknownhostexception",
    "unable to access",
    "timeout was reached",
)


def expand(path_pattern: str) -> str:
    """展开路径中的 Windows 环境变量（含 %VAR% 语法）。"""
    return os.path.expandvars(path_pattern)


# ---------------------------------------------------------------- 并发安全辅助
#
# 多个 build.bat 并发执行时，缓存下载、local.properties、Gradle init 脚本与
# 日志文件都可能是同一路径。这里集中提供唯一临时名、原子替换与跨进程文件锁，
# 避免固定 .part 文件互相覆盖、半写文件被对方读到，以及同秒日志被截断。


def unique_token() -> str:
    """返回在进程内/跨进程都足够唯一的短标识。"""
    return "{}-{}-{}".format(os.getpid(), time.time_ns(), uuid.uuid4().hex[:8])


def unique_temp_path(path) -> Path:
    """在目标文件同目录生成唯一临时文件路径（保证 os.replace 同盘原子）。"""
    target = Path(path)
    return target.with_name(".{}.{}.tmp".format(target.name, unique_token()))


def atomic_write_text(path, text: str, encoding: str = "utf-8", errors: str = "strict") -> None:
    """先写唯一临时文件再 os.replace，读到的一定是完整内容。"""
    target = Path(path)
    temp = unique_temp_path(target)
    try:
        temp.write_text(text, encoding=encoding, errors=errors)
        os.replace(str(temp), str(target))
    except BaseException:
        try:
            temp.unlink()
        except OSError:
            pass
        raise


_LOCK_STATE = threading.local()


@contextlib.contextmanager
def file_lock(target):
    """基于目标路径的跨进程互斥锁（Windows msvcrt / POSIX fcntl）。

    锁文件放在 CACHE_DIR/locks 下，不污染项目目录；进程异常退出时由 OS
    释放。同一线程对同一目标的重入不会自锁。若锁目录不可写则降级为不加锁，
    避免只读环境完全无法构建。
    """
    lock_dir = CACHE_DIR / "locks"
    key = hashlib.sha1(str(Path(target).resolve()).lower().encode("utf-8")).hexdigest()
    held = getattr(_LOCK_STATE, "held", None)
    if held is None:
        held = set()
        _LOCK_STATE.held = held
    if key in held:
        yield
        return
    lock_path = lock_dir / (key + ".lock")
    try:
        lock_dir.mkdir(parents=True, exist_ok=True)
        handle = open(str(lock_path), "a+b")
    except OSError:
        yield
        return
    try:
        if os.name == "nt":
            import msvcrt

            try:
                handle.seek(0, os.SEEK_END)
                if handle.tell() == 0:
                    handle.write(b"\0")
                    handle.flush()
            except OSError:
                pass
            while True:
                try:
                    handle.seek(0)
                    msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError:
                    time.sleep(0.05)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        held.add(key)
        try:
            yield
        finally:
            held.discard(key)
            if os.name == "nt":
                try:
                    import msvcrt

                    handle.seek(0)
                    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                except OSError:
                    pass
            else:
                try:
                    import fcntl

                    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
                except OSError:
                    pass
    finally:
        handle.close()
