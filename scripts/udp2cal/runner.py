"""子进程执行封装。

关键点：
- 逐行流式回显，长构建不会"假死"；
- 同时保留尾部若干行，用于失败诊断与网络故障识别；
- Windows 上 .bat/.cmd 必须经 cmd /c 调用。
"""

from __future__ import annotations

import locale
import os
import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable, List, Sequence, Union

from . import config


@dataclass
class RunResult:
    """一次外部命令的执行结果。"""

    code: int
    lines: List[str] = field(default_factory=list)

    @property
    def ok(self) -> bool:
        return self.code == 0

    @property
    def tail(self) -> str:
        return "\n".join(self.lines)

    def matched(self, markers: Iterable[str]) -> bool:
        text = self.tail.lower()
        return any(m.lower() in text for m in markers)

    @property
    def network_failed(self) -> bool:
        return self.matched(config.NETWORK_FAILURE_MARKERS)


def _decode(raw: bytes) -> str:
    """按 UTF-8 → 系统代码页 的顺序尝试解码。"""
    for encoding in ("utf-8", "mbcs", locale.getpreferredencoding(False)):
        try:
            return raw.decode(encoding)
        except (UnicodeDecodeError, LookupError):
            continue
    return raw.decode("utf-8", "replace")


def needs_shell(program: str) -> bool:
    return program.lower().endswith((".bat", ".cmd"))


# cmd 二次解析时仍有特殊含义的字符。双引号只能保住空格，保不住这些。
_CMD_ESCAPE = "&|<>()^%!"
# 可执行文件路径含 % 时会被 cmd 提前展开（如目录名 "%PATH%"）；通过环境变量
# 间接传递，cmd 展开变量值后不会对值里的 % 再次展开。
_BATCH_PATH_ENV = "UDP2CAL_BATCH_PATH"


def _quote_cmd_arg(text: str) -> str:
    """按 cmd.exe 的规则引用一个参数。

    cmd 把参数转交给 `.bat` 时会再解析一次：实测 `"x&y"` 仍会被拆成两条命令，
    必须逐个加 `^` 转义；`^` 自身与 `%`（变量展开）同理。`!` 只在延迟展开时
    生效，这里一并转义，命令串由 build_command 强制 `/v:off`。
    """
    escaped = "".join("^" + char if char in _CMD_ESCAPE else char for char in text)
    return '"{}"'.format(escaped)


def build_command(cmd: Sequence[str]) -> Union[str, List[str]]:
    """返回可直接交给 `subprocess` 的命令行。

    `.bat`/`.cmd` 需要包一层 `cmd /d /v:off /s /c`，否则 CreateProcess 无法
    直接执行。返回 `str` 时表示已按 cmd.exe 的规则拼好（Windows 上传 `str` 给
    Popen 会原样交给 CreateProcess，不再二次转义）：参数加引号（保住空格）并
    转义命令元字符（`line & del` 不会被拆开），整串再包一层引号，`/s` 让 cmd
    剥掉这层引号后执行。可执行文件本身只加引号——引号已能保住其中的 `&`，
    而 `^` 在引号里不会被 cmd 剥掉，会让路径找不到。

    路径含字面 `%`（如 `%PATH%` 目录名）时，双引号也拦不住 cmd 的变量展开；
    此时改用 `%UDP2CAL_BATCH_PATH%` 间接引用，由 runner.run/capture 在子进程
    环境变量里填入真实路径（cmd 不会递归展开变量值里的 `%`）。
    """
    parts = [str(c) for c in cmd]
    if parts and needs_shell(parts[0]):
        args = " ".join(_quote_cmd_arg(part) for part in parts[1:])
        if "%" in parts[0]:
            command = '"%{}%"'.format(_BATCH_PATH_ENV)
        else:
            command = '"{}"'.format(parts[0])
        if args:
            command += " " + args
        return 'cmd /d /v:off /s /c "{}"'.format(command)
    return parts


def _prepare_env(cmd: Sequence[str], env: dict | None) -> dict | None:
    """为含 `%` 的批处理路径注入间接引用环境变量。"""
    parts = [str(c) for c in cmd]
    if parts and needs_shell(parts[0]) and "%" in parts[0]:
        prepared = dict(os.environ if env is None else env)
        prepared[_BATCH_PATH_ENV] = parts[0]
        return prepared
    return env


def _terminate(proc: subprocess.Popen) -> None:
    """结束子进程（Windows 上连同 cmd /c 派生的子进程一起结束）。"""
    if proc.poll() is not None:
        return
    try:
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
            )
        else:
            proc.terminate()
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            proc.kill()
        except OSError:
            pass


def run(
    cmd: Sequence[str],
    logger=None,
    cwd: Path | str | None = None,
    env: dict | None = None,
    tail_lines: int = 200,
    stdin_text: str | None = None,
    quiet: bool = False,
) -> RunResult:
    """执行命令并流式回显输出。

    Args:
        cmd: 命令与参数列表（不要传 shell 字符串）。
        logger: Logger 实例，用于逐行回显。
        cwd: 工作目录。
        env: 完整的环境变量字典（调用方负责基于 os.environ 构造）。
        tail_lines: 保留的尾部行数。
        stdin_text: 非交互场景下的标准输入内容（如 sdkmanager 许可确认）。
        quiet: 为 True 时不回显输出（仅用于探测类命令）。
    """
    argv = build_command(cmd)
    env = _prepare_env(cmd, env)
    try:
        proc = subprocess.Popen(
            argv,
            cwd=str(cwd) if cwd else None,
            env=env,
            stdin=subprocess.PIPE if stdin_text is not None else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
    except FileNotFoundError:
        msg = "找不到可执行文件: {}".format(cmd[0])
        if logger:
            logger.error(msg)
        return RunResult(code=127, lines=[msg])
    except OSError as exc:
        msg = "无法启动进程: {} ({})".format(cmd[0], exc)
        if logger:
            logger.error(msg)
        return RunResult(code=126, lines=[msg])

    if stdin_text is not None and proc.stdin is not None:
        try:
            proc.stdin.write(stdin_text.encode("utf-8", "replace"))
        except OSError:
            pass
        finally:
            try:
                proc.stdin.close()
            except OSError:
                pass

    collected: List[str] = []
    assert proc.stdout is not None
    try:
        for raw in proc.stdout:
            line = _decode(raw).rstrip("\r\n")
            collected.append(line)
            if len(collected) > tail_lines * 4:
                del collected[: len(collected) - tail_lines * 2]
            if logger and not quiet:
                logger.raw(line)
        code = proc.wait()
    except BaseException:
        # 任何异常（含 KeyboardInterrupt、日志写入失败）都必须结束子进程，
        # 否则 gradle/cargo 会残留在后台并继续持有锁。
        _terminate(proc)
        raise
    finally:
        try:
            proc.stdout.close()
        except OSError:
            pass

    return RunResult(code=code, lines=collected[-tail_lines:])


def capture(cmd: Sequence[str], cwd: Path | str | None = None, env: dict | None = None, timeout: int = 30) -> RunResult:
    """静默执行并捕获输出（用于版本探测）。

    使用 Popen 自行管理超时：超时后通过 _terminate 结束整棵进程树（Windows
    上 taskkill /T），再读取剩余输出，避免 .bat/.cmd 包装器孙进程持有管道导致卡死。
    """
    argv = build_command(cmd)
    env = _prepare_env(cmd, env)
    try:
        proc = subprocess.Popen(
            argv,
            cwd=str(cwd) if cwd else None,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
    except (FileNotFoundError, OSError):
        return RunResult(code=127, lines=[])

    try:
        out, _ = proc.communicate(timeout=timeout)
        code = proc.returncode
    except subprocess.TimeoutExpired:
        _terminate(proc)
        try:
            out, _ = proc.communicate(timeout=5)
        except (subprocess.TimeoutExpired, OSError, ValueError):
            out = b""
            try:
                proc.kill()
            except OSError:
                pass
        text = _decode(out or b"")
        return RunResult(code=127, lines=text.splitlines())
    except BaseException:
        _terminate(proc)
        raise

    text = _decode(out or b"")
    return RunResult(code=code, lines=text.splitlines())


def clean_env(extra: dict | None = None, unset: Iterable[str] = ()) -> dict:
    """构造子进程环境变量：继承当前环境，去除干扰项后覆盖。"""
    env = dict(os.environ)
    for key in unset:
        env.pop(key, None)
    if extra:
        for key, value in extra.items():
            if value is None:
                env.pop(key, None)
            else:
                env[str(key)] = str(value)
    return env


def prepend_path(env: dict, *entries: Path | str) -> dict:
    """把目录插入 PATH 头部（去重、忽略不存在的项）。"""
    existing = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    fresh = [str(e) for e in entries if e and Path(str(e)).exists()]
    merged = fresh + [p for p in existing if p not in fresh]
    env["PATH"] = os.pathsep.join(merged)
    return env
