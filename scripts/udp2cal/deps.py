"""依赖补装与项目文件自修复。

处理三类实际存在的不一致：
1. gradle wrapper 不完整（缺 wrapper jar 或 properties）；
2. local.properties 里的 sdk.dir 缺失或指向不存在的目录；
3. 构建所需 SDK 组件（platform / build-tools / ndk / cmake）缺失。

所有对已有文件的修改都会先写 `<file>.bak` 备份。
"""

from __future__ import annotations

import datetime
import os
import re
import shutil
import time
from pathlib import Path
from typing import List, Optional

from . import config, env as envmod, runner


def _backup(path: Path, logger=None) -> Optional[Path]:
    """生成带时间戳的备份，避免覆盖上一次备份（并发时也保证唯一名）。"""
    if not path.exists():
        return None
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    target = path.with_name("{}.{}-{}.bak".format(path.name, stamp, os.getpid()))
    if target.exists():
        target = path.with_name("{}.{}-{}-{}.bak".format(path.name, stamp, os.getpid(), config.unique_token()))
    try:
        shutil.copy2(str(path), str(target))
    except OSError as exc:
        if logger:
            logger.error("备份 {} 失败: {}".format(path.name, exc))
        return None
    return target


# ---------------------------------------------------------------- Gradle wrapper


def wrapper_ready(project_dir: Path) -> bool:
    wrapper = project_dir / "gradle" / "wrapper"
    return (
        (project_dir / "gradlew.bat").exists()
        and (wrapper / "gradle-wrapper.jar").exists()
        and (wrapper / "gradle-wrapper.properties").exists()
    )


def ensure_gradle_wrapper(project_dir: Path, logger) -> bool:
    if wrapper_ready(project_dir):
        logger.detail("gradle wrapper: 完整")
        return True

    logger.error("{} 缺少 gradlew.bat 或 gradle/wrapper".format(project_dir.name))
    logger.hint("请在 {} 下执行一次 `gradle wrapper --gradle-version 9.9.4`".format(project_dir.name))
    return False


# ---------------------------------------------------------------- local.properties


_ESCAPES = {"t": "\t", "n": "\n", "r": "\r", "f": "\f"}
_ESCAPES_REVERSE = {value: "\\" + key for key, value in _ESCAPES.items()}


def _join_surrogates(text: str) -> str:
    r"""把 `\uD83D\uDE00` 这类 UTF-16 代理对合并成一个字符。"""
    out = []
    index = 0
    while index < len(text):
        char = text[index]
        if (
            "\ud800" <= char <= "\udbff"
            and index + 1 < len(text)
            and "\udc00" <= text[index + 1] <= "\udfff"
        ):
            out.append(chr(0x10000 + ((ord(char) - 0xD800) << 10) + (ord(text[index + 1]) - 0xDC00)))
            index += 2
            continue
        out.append(char)
        index += 1
    return "".join(out)


def _unescape_property(value: str) -> str:
    r"""按 Java Properties.load 的规则还原转义（含 \uXXXX 与代理对）。"""
    out = []
    index = 0
    while index < len(value):
        char = value[index]
        if char != "\\" or index + 1 >= len(value):
            out.append(char)
            index += 1
            continue
        nxt = value[index + 1]
        if nxt == "u":
            digits = value[index + 2:index + 6]
            if len(digits) == 4 and all(c in "0123456789abcdefABCDEF" for c in digits):
                out.append(chr(int(digits, 16)))
                index += 6
                continue
            # 非法 \u 序列：保留反斜杠，避免丢信息
            out.append(char)
            index += 1
            continue
        out.append(_ESCAPES.get(nxt, nxt))
        index += 2
    return _join_surrogates("".join(out))


def _escape_property(value: str) -> str:
    r"""写成 ASCII 安全的转义形式。

    Java 的 Properties.load 固定按 ISO-8859-1 读文件，中文用户名/emoji 必须转
    成 \uXXXX（超出 BMP 的拆成代理对），否则报 "SDK location not found"。
    """
    out = []
    for char in value:
        if char == "\\":
            out.append("\\\\")
        elif char == ":":
            out.append("\\:")
        elif char in _ESCAPES_REVERSE:
            out.append(_ESCAPES_REVERSE[char])
        elif " " <= char <= "~":
            out.append(char)
        else:
            code = ord(char)
            if code > 0xFFFF:
                code -= 0x10000
                out.append("\\u{:04X}".format(0xD800 + (code >> 10)))
                out.append("\\u{:04X}".format(0xDC00 + (code & 0x3FF)))
            else:
                out.append("\\u{:04X}".format(code))
    return "".join(out)


def resolve_sdk_path(project_dir: Path, value: str) -> Path:
    """把 local.properties 里的 sdk.dir 解析为绝对路径。

    Gradle 以项目目录（android/）为基准解析相对路径，这里必须保持一致；
    否则脚本在仓库根判断“无效”并改写，Gradle 仍可能读到另一个目录。
    """
    path = Path(str(value).strip())
    if not path.is_absolute():
        path = Path(project_dir) / path
    try:
        return path.resolve()
    except OSError:
        return Path(os.path.abspath(str(path)))


def resolve_sdk(project_dir: Path, detected: envmod.SdkInfo, logger) -> envmod.SdkInfo:
    """确定唯一生效的 SDK。

    build.gradle.kts 的 ndkRoot() 优先读 local.properties，若这里继续用检测到的
    另一个 SDK，NDK/CMake 会被装到 Gradle 根本不看的地方，永远报「找不到 NDK」。
    因此：local.properties 指向有效 SDK 时以它为准，否则用检测到的。
    """
    current = read_sdk_dir(project_dir)
    if not current:
        return detected
    path = resolve_sdk_path(project_dir, current)
    if not path.is_dir() or not envmod.is_valid_sdk(path):
        logger.warn(
            "local.properties 的 sdk.dir 无效: {}（改用 {}）".format(current, detected.root)
        )
        return detected
    if path.resolve() != Path(detected.root).resolve():
        logger.warn(
            "local.properties 的 sdk.dir({}) 与检测到的 SDK 不同，按 Gradle 的优先级使用它".format(current)
        )
    return envmod.SdkInfo(root=path, source="local.properties")


def _read_properties_lines(path: Path) -> Optional[List[str]]:
    """按 ISO-8859-1 读 Properties 文件，保留 GBK/ANSI 等原始字节。

    不能用 str.splitlines()：它会把 U+0085 等控制字符也当换行，而 GBK
    双字节字符的尾字节恰好可能落在这些字节上，导致重新写回时内容被拆坏。
    """
    try:
        raw = path.read_bytes()
    except OSError:
        return None
    lines = re.split(r"\r\n|\n|\r", raw.decode("latin-1"))
    if lines and lines[-1] == "":
        lines.pop()
    return lines


def read_sdk_dir(project_dir: Path) -> Optional[str]:
    props = project_dir / "local.properties"
    if not props.exists():
        return None
    lines = _read_properties_lines(props)
    if lines is None:
        return None
    found: Optional[str] = None
    for line in lines:
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        key, _, value = stripped.partition("=")
        if key.strip() == "sdk.dir":
            # Java Properties 以最后一条同名键为准；空/纯空白值视为未设置。
            parsed = _unescape_property(value.strip()).strip()
            found = parsed or None
    return found


def ensure_local_properties(project_dir: Path, sdk: envmod.SdkInfo, logger) -> bool:
    """校验并修正 local.properties 中的 sdk.dir（修改前备份）。"""
    props = project_dir / "local.properties"
    try:
        sdk_root = resolve_sdk_path(project_dir, str(sdk.root))
    except OSError:
        sdk_root = Path(sdk.root)
    with config.file_lock(props):
        return _ensure_local_properties_locked(project_dir, props, sdk_root, logger)


def _ensure_local_properties_locked(
    project_dir: Path, props: Path, sdk_root: Path, logger
) -> bool:
    current = read_sdk_dir(project_dir)
    backup: Optional[Path] = None
    if current:
        current_path = resolve_sdk_path(project_dir, current)
        raw_absolute = Path(str(current).strip()).is_absolute()
        if current_path.is_dir():
            # 相对路径即使恰好指向正确的 SDK 也要改写：Gradle daemon 的工作目录
            # 不一定在 android/，build.gradle.kts 的 ndkRoot() 会把相对路径解析错。
            if (
                raw_absolute
                and current_path.resolve() == sdk_root.resolve()
                and envmod.is_valid_sdk(current_path)
            ):
                logger.detail("local.properties: sdk.dir 正确")
                return True
            if not envmod.is_valid_sdk(current_path):
                logger.warn("local.properties 的 sdk.dir 不是有效的 SDK: {}，将改写".format(current))
            elif current_path.resolve() != sdk_root.resolve():
                logger.warn(
                    "local.properties 的 sdk.dir({}) 与本次使用的 SDK 不同，将改写为 {}".format(
                        current, sdk_root
                    )
                )
            else:
                logger.detail(
                    "local.properties 的 sdk.dir 为相对路径（{}），将改写为绝对路径 {}".format(
                        current, sdk_root
                    )
                )
        else:
            logger.warn("local.properties 的 sdk.dir 指向不存在的目录: {}".format(current))
    elif props.exists():
        logger.detail("local.properties: 未设置 sdk.dir，将补写")

    if props.exists():
        backup = _backup(props, logger)
        if backup is None:
            logger.error("无法备份 local.properties，已中止写入")
            return False
        logger.hint("已备份至 {}".format(backup.name))

    lines = _read_properties_lines(props) if props.exists() else []
    if lines is None:
        lines = []

    entry = "sdk.dir={}".format(_escape_property(str(sdk_root)))
    # 删除全部重复的 sdk.dir 行，只保留文件末尾这一条，避免 Java 按最后一条取值
    kept: List[str] = []
    for line in lines:
        stripped = line.strip()
        if stripped and not stripped.startswith("#") and "=" in stripped:
            key = stripped.split("=", 1)[0].strip()
            if key == "sdk.dir":
                continue
        kept.append(line)
    kept.append(entry)

    text = "\n".join(kept).rstrip("\n") + "\n"
    temp = config.unique_temp_path(props)
    try:
        # 使用 Path.write_text 保持单测可 mock；写入唯一临时文件后再原子替换
        temp.write_text(text, encoding="latin-1")
        os.replace(str(temp), str(props))
    except OSError as exc:
        try:
            temp.unlink()
        except OSError:
            pass
        logger.error("写入 local.properties 失败: {}".format(exc))
        return False
    logger.ok("已写入 sdk.dir={}".format(sdk_root))
    return True


# ---------------------------------------------------------------- Gradle daemon 注册表


# 注册表里的字符串是「长度前缀 + UTF-8 字节」，后面**没有**终止符；真实样例中
# javaHome 之后紧跟着 javaVersion 的整数字节（首位恰好是 0x00），daemonRegistryDir
# 之后则直接是 0x01。因此按 NUL 截断会把下一条记录的首字节并进路径，拼出一个并
# 不存在的目录；这里统一砍掉结尾的控制字节。
_REGISTRY_PATH_RE = re.compile(r"[A-Za-z]:[\\/][^\x00]*")


def _strip_control_tail(text: str) -> str:
    end = len(text)
    while end and ord(text[end - 1]) < 0x20:
        end -= 1
    return text[:end]


def _norm_path(path) -> str:
    return os.path.normcase(os.path.abspath(str(path)))


def _is_under(path, parent) -> bool:
    child = _norm_path(path)
    root = _norm_path(parent)
    return child == root or child.startswith(root + os.sep)

def heal_daemon_registry(gradle_home, logger) -> int:
    """删除指向失效 JDK 的 Gradle daemon 注册表缓存。

    Gradle 9.x 的 DaemonCompatibilitySpec.jvmCompatible 会对注册表里**每一条**
    daemon 记录的 javaHome 做 `javaHome.exists() && Jvm.forHome(javaHome)`：
    目录还在、但 bin/java 已缺失（半卸载的 JDK）时 Jvm.forHome 抛
    JavaHomeException 并中断整个构建：
        The supplied javaHome seems to be invalid. I cannot find the java executable.
    目录被彻底删除时 Gradle 只判为不兼容，不会抛异常。
    注册表只是缓存（registry.bin.lock 负责跨进程互斥，保留不动），删掉后 Gradle
    会重建，因此这里是安全的自修复。

    Returns:
        实际清理掉的失效记录条数；0 表示没有失效记录或清理失败。
    """
    root = Path(gradle_home) / "daemon"
    if not root.is_dir():
        return 0

    exe = "java.exe" if os.name == "nt" else "java"
    # 注册表里只存两个路径字段：javaHome 和 daemonRegistryDir（<gradle_home>/daemon）。
    # 后者本身也是个「有目录、没 bin/java」的目录，不排掉会被当成失效 JDK，
    # 导致每次构建都重清一次注册表；即使 GRADLE_USER_HOME 变了，名称也仍是 daemon。
    home_itself = _norm_path(gradle_home)

    healed = 0
    for version_dir in sorted(root.iterdir()):
        registry = version_dir / "registry.bin"
        if not version_dir.is_dir() or not registry.is_file():
            continue
        try:
            text = registry.read_bytes().decode("utf-8", "ignore")
        except OSError:
            continue

        stale: List[str] = []
        for match in _REGISTRY_PATH_RE.finditer(text):
            home = _strip_control_tail(match.group(0)).strip()
            if not home or _norm_path(home) == home_itself:
                continue
            if _is_under(home, root) or Path(home).name.lower() == "daemon":
                continue
            path = Path(home)
            # 目录已彻底消失：Gradle 不会对这条记录调用 Jvm.forHome，无需处理。
            if not path.is_dir():
                continue
            if (path / "bin" / exe).is_file():
                continue
            stale.append(home)
        if not stale:
            continue

        try:
            registry.unlink()
        except OSError as exc:
            logger.warn("Gradle {} 的 daemon 注册表清理失败: {}".format(version_dir.name, exc))
            continue
        healed += len(stale)
        logger.warn(
            "已清理 Gradle {} 的 daemon 注册表缓存（{} 条记录指向失效 JDK）".format(
                version_dir.name, len(stale)
            )
        )
        for home in sorted(set(stale)):
            logger.detail("  失效 JDK: {}".format(home))
    return healed


# ---------------------------------------------------------------- Gradle transform 缓存

# 正常条目同时有 metadata.bin（索引）与 results.bin；daemon 异常退出/磁盘写满后
# 可能只剩 results.bin + transformed，Gradle 之后会在 merge*GlobalSynthetics 等
# 任务读取 workspace metadata 时报：
#   Could not read workspace metadata from <home>/caches/<ver>/transforms/<hash>/metadata.bin
# 条目是可重建缓存，删除即可恢复；清理后还需停掉仍持有旧索引的 daemon。

_TRANSFORM_METADATA = "metadata.bin"
# 预扫描跳过刚写入的条目，避免误删并发生成的构建正在使用的缓存
_FRESH_TRANSFORM_SECONDS = 60.0
_METADATA_FAILURE_RE = re.compile(
    r"([A-Za-z]:[\\/][^\r\n\"']*?metadata\.bin|/[^\r\n\"']*?metadata\.bin)",
    re.IGNORECASE,
)


def gradle_transform_roots(gradle_home) -> List[Path]:
    """列出 Gradle 用户目录下的 transform 缓存根目录。"""
    caches = Path(gradle_home) / "caches"
    if not caches.is_dir():
        return []
    roots: List[Path] = []
    try:
        children = list(caches.iterdir())
    except OSError:
        return []
    for child in children:
        if not child.is_dir():
            continue
        for name in ("transforms", "transforms-4"):
            candidate = child / name
            if candidate.is_dir():
                roots.append(candidate)
    for name in ("transforms", "transforms-4"):
        candidate = caches / name
        if candidate.is_dir():
            roots.append(candidate)
    return roots


_TRANSFORM_HASH_RE = re.compile(r"[0-9a-fA-F]{32}\Z")


def _looks_like_transform_entry(entry: Path) -> bool:
    """判断目录是否像 Gradle transform 缓存条目。

    Gradle 9.x 在 transforms/ 下还有 `.internal`（仅放自身锁文件等状态），
    不是缓存条目；若按条目清理，每次构建都会误删锁目录并停 daemon（并发构建
    时还会破坏 Gradle 自身的锁）。隐藏目录一律跳过，其余目录要求 32 位十六进制
    hash 名，或包含条目特征（metadata.bin / results.bin / transformed 子目录），
    以免误伤旧版本 Gradle 或其他工具留下的无关目录。
    """
    if entry.name.startswith("."):
        return False
    if _TRANSFORM_HASH_RE.match(entry.name):
        return True
    if (entry / _TRANSFORM_METADATA).exists() or (entry / "results.bin").exists():
        return True
    return (entry / "transformed").is_dir()


def _transform_entry_corrupt(entry: Path) -> bool:
    meta = entry / _TRANSFORM_METADATA
    try:
        return not meta.is_file() or meta.stat().st_size == 0
    except OSError:
        return True


def corrupt_transform_entries(gradle_home, min_age_s: float = 0.0) -> List[Path]:
    """返回缺失/空 metadata.bin 的 transform 缓存条目目录。"""
    now = time.time()
    found: List[Path] = []
    for root in gradle_transform_roots(gradle_home):
        try:
            entries = list(root.iterdir())
        except OSError:
            continue
        for entry in entries:
            if not entry.is_dir() or not _looks_like_transform_entry(entry):
                continue
            if not _transform_entry_corrupt(entry):
                continue
            if min_age_s > 0:
                try:
                    if now - entry.stat().st_mtime < min_age_s:
                        continue
                except OSError:
                    continue
            found.append(entry)
    return found


def remove_gradle_transform_entries(entries, logger) -> int:
    """删除指定 transform 缓存条目，返回实际删除数量。"""
    removed = 0
    for entry in entries:
        try:
            shutil.rmtree(str(entry))
        except FileNotFoundError:
            continue
        except OSError as exc:
            logger.warn("清理 Gradle 缓存失败 {}: {}".format(entry, exc))
            continue
        removed += 1
        logger.detail("已清理损坏的 Gradle 缓存: {}".format(entry))
    return removed


def heal_gradle_transforms(
    gradle_home, logger, min_age_s: float = _FRESH_TRANSFORM_SECONDS
) -> int:
    """构建前清理损坏的 transform 缓存条目；返回清理数量。"""
    entries = corrupt_transform_entries(gradle_home, min_age_s=min_age_s)
    removed = remove_gradle_transform_entries(entries, logger)
    if removed:
        logger.warn("已清理 {} 个损坏的 Gradle transform 缓存条目".format(removed))
    return removed


def metadata_failure_entries(result, gradle_home) -> List[Path]:
    """从 Gradle 失败输出中提取被报错的 transform 缓存条目目录。

    只接受位于本机 Gradle transform 缓存根目录下的路径，避免把输出里的
    任意路径当作删除目标。
    """
    roots = {_norm_path(root) for root in gradle_transform_roots(gradle_home)}
    if not roots:
        return []
    found: List[Path] = []
    seen = set()
    for line in getattr(result, "lines", []) or []:
        if "metadata.bin" not in line.lower():
            continue
        for match in _METADATA_FAILURE_RE.finditer(line):
            entry = Path(match.group(1).strip()).parent
            try:
                resolved = entry.resolve()
            except OSError:
                continue
            key = _norm_path(resolved)
            if key in seen or _norm_path(resolved.parent) not in roots:
                continue
            if not entry.is_dir():
                continue
            seen.add(key)
            found.append(entry)
    return found


# ---------------------------------------------------------------- SDK 组件


def ensure_sdk_components(
    sdk: envmod.SdkInfo,
    target_key: str,
    logger,
    env: Optional[dict] = None,
) -> bool:
    missing = envmod.missing_components(sdk, target_key)
    if not missing:
        logger.detail("SDK 组件: 齐全")
        return True

    logger.warn("缺少 SDK 组件: {}".format(", ".join(missing)))
    manager = envmod.find_sdkmanager(sdk)
    if manager is None:
        logger.error("未找到 sdkmanager，无法自动安装")
        logger.hint("请通过 Android Studio SDK Manager 安装上述组件")
        return False

    logger.info("调用 sdkmanager 安装（首次安装可能耗时数分钟）")
    stdin_text = "y\n" * 60
    cmd = [str(manager), "--sdk_root={}".format(sdk.root)] + missing
    result = runner.run(cmd, logger=logger, env=env, stdin_text=stdin_text, tail_lines=80)
    if not result.ok:
        logger.error("sdkmanager 安装失败（退出码 {}）".format(result.code))
        logger.hint("请手动执行: {} --sdk_root={} {}".format(manager, sdk.root, " ".join(missing)))
        return False

    still_missing = envmod.missing_components(sdk, target_key)
    if still_missing:
        logger.error("安装后仍缺少: {}".format(", ".join(still_missing)))
        return False
    logger.ok("SDK 组件安装完成")
    return True


# ---------------------------------------------------------------- Rust target


def ensure_rust_target(rust: envmod.RustInfo, triple: str, logger, env: Optional[dict] = None) -> bool:
    installed = envmod.installed_rust_targets(rust)
    if triple in installed:
        logger.detail("Rust target {}: 已安装".format(triple))
        return True
    if rust.rustup is None:
        # 非 rustup 安装无法列出 target；宿主 target 交给 cargo 判定
        if triple == config.WINDOWS_TARGETS["x64"]:
            logger.warn("未找到 rustup，跳过 {} 的 target 检查（由 cargo 判定）".format(triple))
            return True
        logger.error("未找到 rustup，无法自动添加 target {}".format(triple))
        return False

    logger.info("rustup target add {}".format(triple))
    result = runner.run([str(rust.rustup), "target", "add", triple], logger=logger, env=env, tail_lines=40)
    if not result.ok:
        logger.error("添加 target 失败（退出码 {}）".format(result.code))
        return False
    logger.ok("Rust target {} 已就绪".format(triple))
    return True
