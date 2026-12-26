"""审计修复回归测试：路径解析、APK 定位、并发安全、子进程清理、代理与版本。"""

import contextlib
import http.client
import io
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import support
import build
from udp2cal import android, config, deps, env as envmod, logger as loggermod, opus, proxy, runner, windows_build

FakeLogger = support.FakeLogger
ROOT = Path(__file__).resolve().parents[2]


def _make_java(root: Path, version: str = "21.0.1") -> Path:
    (root / "bin").mkdir(parents=True, exist_ok=True)
    (root / "bin" / "java.exe").write_text("", encoding="ascii")
    (root / "release").write_text('JAVA_VERSION="{}"\n'.format(version), encoding="ascii")
    return root


def _make_sdk(root: Path) -> Path:
    (root / "platforms").mkdir(parents=True, exist_ok=True)
    return root


@contextlib.contextmanager
def _chdir(path: Path):
    old = os.getcwd()
    os.chdir(str(path))
    try:
        yield
    finally:
        os.chdir(old)


class _FakeResponse:
    def __init__(self, data: bytes):
        self._bio = io.BytesIO(data)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def read(self, size=-1):
        return self._bio.read(size)


class _FakeOpener:
    def __init__(self, data: bytes):
        self.data = data

    def open(self, url, timeout=None):
        return _FakeResponse(self.data)


# ---------------------------------------------------------------- 1. 相对路径


class RelativePathTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()

    def tearDown(self):
        self._tmp.cleanup()

    def test_detect_java_resolves_relative_home(self):
        _make_java(self.root / "jdk21")
        with _chdir(self.root), patch.dict(
            os.environ, {"JAVA_HOME": "", "PATH": os.environ.get("PATH", "")}
        ), patch.object(envmod.config, "JDK_SEARCH_PATTERNS", ()):
            javas = envmod.detect_javas([Path("jdk21")])
            chosen = envmod.select_java(FakeLogger(), preferred="jdk21", candidates=javas)
        self.assertTrue(javas)
        homes = [item.home for item in javas]
        self.assertIn((self.root / "jdk21").resolve(), homes)
        for home in homes:
            self.assertTrue(home.is_absolute())
        self.assertEqual(chosen.home, (self.root / "jdk21").resolve())

    def test_detect_sdks_resolves_relative_root(self):
        _make_sdk(self.root / "sdk")
        with _chdir(self.root), patch.dict(
            os.environ, {"ANDROID_HOME": "", "ANDROID_SDK_ROOT": ""}
        ), patch.object(envmod.config, "SDK_SEARCH_PATTERNS", ()):
            sdks = envmod.detect_sdks([Path("sdk")])
        self.assertTrue(sdks)
        self.assertTrue(sdks[0].root.is_absolute())
        self.assertEqual(sdks[0].root, (self.root / "sdk").resolve())

    def test_gradle_env_uses_absolute_paths_for_relative_inputs(self):
        java = envmod.JavaInfo(Path("jdk21"), version="21", major=21)
        sdk = envmod.SdkInfo(Path("sdk"), source="test")
        env = android._gradle_env(java, sdk, None)
        for key, expected in (
            ("JAVA_HOME", Path("jdk21")),
            ("ANDROID_HOME", Path("sdk")),
            ("ANDROID_SDK_ROOT", Path("sdk")),
        ):
            self.assertTrue(Path(env[key]).is_absolute(), key)
            self.assertEqual(env[key], str(expected.resolve()), key)

    def test_ensure_local_properties_writes_absolute_path(self):
        project = self.root / "android"
        project.mkdir()
        sdk = envmod.SdkInfo(root=_make_sdk(self.root / "sdk"), source="test")
        logger = FakeLogger()
        props = project / "local.properties"
        props.write_text("sdk.dir=..\\missing\n", encoding="latin-1")
        self.assertTrue(deps.ensure_local_properties(project, sdk, logger))
        written = deps.read_sdk_dir(project)
        self.assertEqual(Path(written), sdk.root.resolve())
        self.assertTrue(Path(written).is_absolute())

    def test_relative_sdk_dir_is_resolved_against_project(self):
        project = self.root / "android"
        project.mkdir()
        sdk_root = _make_sdk(self.root / "sdk")
        (project / "local.properties").write_text("sdk.dir=../sdk\n", encoding="latin-1")
        detected = envmod.SdkInfo(root=_make_sdk(self.root / "other"), source="test")
        sdk = deps.resolve_sdk(project, detected, FakeLogger())
        self.assertEqual(sdk.root, sdk_root.resolve())

    def test_check_projects_accepts_relative_sdk_dir(self):
        project = self.root / "android"
        project.mkdir()
        sdk_root = _make_sdk(self.root / "sdk")
        (project / "local.properties").write_text("sdk.dir=../sdk\n", encoding="latin-1")
        wrapper = project / "gradle" / "wrapper"
        wrapper.mkdir(parents=True)
        (wrapper / "gradle-wrapper.jar").write_bytes(b"jar")
        (wrapper / "gradle-wrapper.properties").write_text("x", encoding="ascii")
        (project / "gradlew.bat").write_text("@echo off\n", encoding="ascii")
        target = {"dir": project, "prefix": "udp2cal", "label": "test"}
        logger = FakeLogger()
        with patch.dict(config.ANDROID_TARGETS, {"modern": target}):
            problems = build._check_projects(logger)
        self.assertEqual(problems, 0, logger.messages)
        self.assertTrue(any("sdk.dir 有效" in text for text in logger.texts("ok")))

    def _check_project_with_sdk_dir(self, sdk_value: str):
        project = self.root / ("android-" + str(abs(hash(sdk_value))))
        project.mkdir()
        wrapper = project / "gradle" / "wrapper"
        wrapper.mkdir(parents=True)
        (wrapper / "gradle-wrapper.jar").write_bytes(b"jar")
        (wrapper / "gradle-wrapper.properties").write_text("x", encoding="ascii")
        (project / "gradlew.bat").write_text("@echo off\n", encoding="ascii")
        (project / "local.properties").write_text(
            "sdk.dir={}\n".format(deps._escape_property(sdk_value)), encoding="latin-1"
        )
        target = {"dir": project, "prefix": "udp2cal", "label": "test"}
        logger = FakeLogger()
        with patch.dict(config.ANDROID_TARGETS, {"modern": target}):
            problems = build._check_projects(logger)
        return problems, logger

    def test_check_projects_treats_empty_sdk_dir_as_missing(self):
        problems, logger = self._check_project_with_sdk_dir("")
        self.assertEqual(problems, 1)
        self.assertTrue(any("未设置 sdk.dir" in text for text in logger.texts("warn")))

    def test_check_projects_rejects_directory_without_sdk_components(self):
        empty = self.root / "empty-dir"
        empty.mkdir()
        problems, logger = self._check_project_with_sdk_dir(str(empty))
        self.assertEqual(problems, 1)
        self.assertTrue(any("sdk.dir 无效" in text for text in logger.texts("warn")))


# ---------------------------------------------------------------- 2. find_apk


class FindApkHardeningTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.project = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def _apk(self, relative: str, mtime: float) -> Path:
        path = self.project / "app" / "build" / "outputs" / "apk" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"apk")
        os.utime(str(path), (mtime, mtime))
        return path

    def test_ignores_android_test_apk_even_if_newer(self):
        expected = self._apk("debug/app-debug.apk", 1000)
        self._apk("androidTest/debug/app-debug-androidTest.apk", 2000)
        self.assertEqual(android.find_apk(self.project, "Debug"), expected)

    def test_only_android_test_apk_returns_none(self):
        self._apk("androidTest/debug/app-debug-androidTest.apk", 2000)
        self.assertIsNone(android.find_apk(self.project, "Debug"))

    def test_exact_app_type_apk_is_preferred(self):
        expected = self._apk("debug/app-debug.apk", 1000)
        self._apk("debug/app-debug-extra.apk", 2000)
        self.assertEqual(android.find_apk(self.project, "Debug"), expected)


# ---------------------------------------------------------------- 3/4. opus 下载与并发辅助


class OpusDownloadTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.dest = self.root / "cache" / "opus-1.6.1.tar.gz"
        self.logger = FakeLogger()

    def tearDown(self):
        self._tmp.cleanup()

    def test_direct_download_disables_default_proxy_handler(self):
        captured = []

        def fake_build_opener(*handlers):
            captured.append(handlers)
            return _FakeOpener(b"payload")

        with patch.object(opus.urllib.request, "build_opener", side_effect=fake_build_opener):
            self.assertTrue(opus._download(self.dest, self.logger, None))

        self.assertEqual(self.dest.read_bytes(), b"payload")
        self.assertEqual(len(captured), 1)
        self.assertEqual(len(captured[0]), 1)
        self.assertIsInstance(captured[0][0], opus.urllib.request.ProxyHandler)
        self.assertEqual(captured[0][0].proxies, {})
        self.assertFalse(list(self.dest.parent.glob("*.part")))

    def test_proxy_download_uses_proxy_url(self):
        captured = []
        info = proxy.ProxyInfo(host="127.0.0.1", port=1080, source="test")

        def fake_build_opener(*handlers):
            captured.append(handlers)
            return _FakeOpener(b"payload")

        with patch.object(opus.urllib.request, "build_opener", side_effect=fake_build_opener):
            self.assertTrue(opus._download(self.dest, self.logger, info))

        self.assertEqual(
            captured[0][0].proxies,
            {"http": "http://127.0.0.1:1080", "https": "http://127.0.0.1:1080"},
        )

    def test_http_exception_returns_false_and_cleans_partial_file(self):
        class RaisingResponse:
            def __init__(self, exc):
                self.exc = exc

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self, size=-1):
                raise self.exc

        class RaisingOpener:
            def __init__(self, response=None, exc=None):
                self.response = response
                self.exc = exc

            def open(self, url, timeout=None):
                if self.exc is not None:
                    raise self.exc
                return self.response

        cases = [
            RaisingOpener(response=RaisingResponse(http.client.IncompleteRead(b"partial"))),
            RaisingOpener(response=RaisingResponse(http.client.BadStatusLine("broken"))),
            RaisingOpener(exc=http.client.BadStatusLine("remote closed connection")),
        ]
        for opener in cases:
            logger = FakeLogger()
            with patch.object(opus.urllib.request, "build_opener", return_value=opener):
                self.assertFalse(opus._download(self.dest, logger, None))
            self.assertTrue(logger.texts("error"))
            self.assertFalse(self.dest.exists())
            self.assertEqual(list(self.dest.parent.glob("*.part")), [])

    def test_keyboard_interrupt_cleans_partial_file_and_propagates(self):
        class InterruptingResponse:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self, size=-1):
                raise KeyboardInterrupt()

        class Opener:
            def open(self, url, timeout=None):
                return InterruptingResponse()

        with patch.object(opus.urllib.request, "build_opener", return_value=Opener()):
            with self.assertRaises(KeyboardInterrupt):
                opus._download(self.dest, self.logger, None)
        self.assertFalse(self.dest.exists())
        self.assertEqual(list(self.dest.parent.glob("*.part")), [])


class ConcurrencyHelpersTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_unique_temp_paths_differ_and_share_parent(self):
        target = self.root / "file.txt"
        first = config.unique_temp_path(target)
        second = config.unique_temp_path(target)
        self.assertNotEqual(first, second)
        self.assertEqual(first.parent, target.parent)
        self.assertTrue(first.name.endswith(".tmp"))

    def test_atomic_write_text_replaces_and_cleans_on_failure(self):
        target = self.root / "data.txt"
        target.write_text("old", encoding="utf-8")
        config.atomic_write_text(target, "new", encoding="utf-8")
        self.assertEqual(target.read_text(encoding="utf-8"), "new")
        self.assertEqual(list(self.root.glob(".*.tmp")), [])

        with patch.object(Path, "write_text", side_effect=OSError("disk full")):
            with self.assertRaises(OSError):
                config.atomic_write_text(target, "broken", encoding="utf-8")
        self.assertEqual(target.read_text(encoding="utf-8"), "new")
        self.assertEqual(list(self.root.glob(".*.tmp")), [])

    def test_file_lock_acquires_releases_and_is_reentrant(self):
        with patch.object(config, "CACHE_DIR", self.root / "cache"):
            with config.file_lock(self.root / "target"):
                # 同一线程重入不能自锁
                with config.file_lock(self.root / "target"):
                    pass
            with config.file_lock(self.root / "target"):
                pass
        self.assertTrue((self.root / "cache" / "locks").is_dir())

    def test_backup_names_are_unique(self):
        source = self.root / "local.properties"
        source.write_text("a=b\n", encoding="latin-1")
        first = deps._backup(source)
        second = deps._backup(source)
        self.assertIsNotNone(first)
        self.assertIsNotNone(second)
        self.assertNotEqual(first, second)
        self.assertTrue(first.exists())
        self.assertTrue(second.exists())


# ---------------------------------------------------------------- 5. logger / runner


class LoggerHardeningTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.log_dir = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_same_second_log_names_do_not_collide(self):
        fixed = loggermod.datetime.datetime(2025, 1, 2, 3, 4, 5)
        fake = SimpleNamespace(now=Mock(return_value=fixed))
        with patch.object(loggermod.datetime, "datetime", fake):
            first = loggermod.Logger(name="build", log_dir=self.log_dir)
            second = loggermod.Logger(name="build", log_dir=self.log_dir)
        try:
            self.assertNotEqual(first.path, second.path)
            self.assertTrue(first.path.exists())
            self.assertTrue(second.path.exists())
        finally:
            first.close()
            second.close()

    def test_emit_file_write_failure_is_swallowed(self):
        logger = loggermod.Logger(name="build", log_dir=self.log_dir)
        bad = Mock()
        bad.write.side_effect = OSError("disk full")
        logger._fp = bad
        logger.info("hello")
        self.assertIsNone(logger._fp)
        bad.close.assert_called_once()
        logger.close()


class RunnerHardeningTest(unittest.TestCase):
    def test_run_terminates_child_when_logger_raises(self):
        stdout = Mock()
        stdout.__iter__ = Mock(return_value=iter([b"line\n"]))
        proc = SimpleNamespace(stdout=stdout, stdin=None, wait=Mock(return_value=0))
        bad_logger = SimpleNamespace(raw=Mock(side_effect=RuntimeError("log failed")))
        with patch.object(runner.subprocess, "Popen", return_value=proc), \
                patch.object(runner, "_terminate") as terminate:
            with self.assertRaises(RuntimeError):
                runner.run(["fake"], logger=bad_logger)
        terminate.assert_called_once_with(proc)
        stdout.close.assert_called_once()

    def test_run_terminates_child_on_stream_error(self):
        stdout = Mock()
        stdout.__iter__ = Mock(side_effect=OSError("pipe broken"))
        proc = SimpleNamespace(stdout=stdout, stdin=None, wait=Mock(return_value=0))
        with patch.object(runner.subprocess, "Popen", return_value=proc), \
                patch.object(runner, "_terminate") as terminate:
            with self.assertRaises(OSError):
                runner.run(["fake"])
        terminate.assert_called_once_with(proc)
        stdout.close.assert_called_once()

    def test_capture_timeout_terminates_process_tree_and_reads_remainder(self):
        proc = Mock()
        proc.communicate.side_effect = [
            subprocess.TimeoutExpired(cmd="fake", timeout=1),
            (b"partial output\n", None),
        ]
        with patch.object(runner.subprocess, "Popen", return_value=proc), \
                patch.object(runner, "_terminate") as terminate:
            result = runner.capture(["fake"], timeout=1)
        terminate.assert_called_once_with(proc)
        self.assertEqual(proc.communicate.call_count, 2)
        self.assertEqual(result.code, 127)
        self.assertEqual(result.lines, ["partial output"])

    def test_capture_keyboard_interrupt_terminates_process(self):
        proc = Mock()
        proc.communicate.side_effect = KeyboardInterrupt()
        with patch.object(runner.subprocess, "Popen", return_value=proc), \
                patch.object(runner, "_terminate") as terminate:
            with self.assertRaises(KeyboardInterrupt):
                runner.capture(["fake"])
        terminate.assert_called_once_with(proc)

    def test_capture_popen_failure_returns_127(self):
        with patch.object(runner.subprocess, "Popen", side_effect=FileNotFoundError):
            result = runner.capture(["missing"])
        self.assertEqual(result.code, 127)
        self.assertEqual(result.lines, [])


# ---------------------------------------------------------------- 6. % 路径批处理


class PercentBatchPathTest(unittest.TestCase):
    def test_build_command_uses_env_indirection_for_percent_path(self):
        path = r"C:\repo\%PATH%\build.bat"
        command = runner.build_command([path, "a b"])
        self.assertIsInstance(command, str)
        self.assertNotIn(path, command)
        self.assertIn("%{}%".format(runner._BATCH_PATH_ENV), command)
        self.assertIn('"a b"', command)

    def test_prepare_env_injects_path_without_mutating_caller_env(self):
        env = {"A": "1"}
        prepared = runner._prepare_env([r"C:\tmp\%PATH%\x.bat"], env)
        self.assertIsNot(prepared, env)
        self.assertNotIn(runner._BATCH_PATH_ENV, env)
        self.assertEqual(prepared[runner._BATCH_PATH_ENV], r"C:\tmp\%PATH%\x.bat")
        self.assertEqual(prepared["A"], "1")
        self.assertIs(runner._prepare_env(["python"], env), env)


@unittest.skipUnless(os.name == "nt", "cmd.exe 仅在 Windows 上可用")
class PercentBatchExecutionTest(unittest.TestCase):
    def test_batch_in_percent_path_directory_executes(self):
        root = Path(tempfile.mkdtemp(prefix="udp2cal pct "))
        try:
            folder = root / "%PATH% & test"
            folder.mkdir()
            bat = folder / "echo args.bat"
            bat.write_text(
                "@echo off\r\n"
                ":loop\r\n"
                'if "%~1"=="" goto end\r\n'
                "echo ARG=[%~1]\r\n"
                "shift\r\n"
                "goto loop\r\n"
                ":end\r\n",
                encoding="ascii",
            )
            result = runner.run([str(bat), "a b", "100%PATH%", "x&y"], tail_lines=50)
            self.assertEqual(result.code, 0, result.tail)
            args = [line[5:-1] for line in result.lines if line.startswith("ARG=[")]
            self.assertEqual(args, ["a b", "100%PATH%", "x&y"])
        finally:
            shutil.rmtree(str(root), ignore_errors=True)


# ---------------------------------------------------------------- 7/9/16. Windows 构建


class WindowsBuildHardeningTest(unittest.TestCase):
    def test_cargo_env_unsets_external_target_dir(self):
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": r"C:\elsewhere", "HTTP_PROXY": "http://p:1"}):
            env = windows_build._cargo_env(None)
        self.assertNotIn("CARGO_TARGET_DIR", env)
        self.assertNotIn("HTTP_PROXY", env)
        self.assertEqual(env["CMAKE_POLICY_VERSION_MINIMUM"], "3.5")
        self.assertEqual(env["CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP"], "none")
        self.assertEqual(env["NO_PROXY"], "*")

    def test_cargo_command_locked_and_release_flags(self):
        release = windows_build.build_cargo_command("cargo", "x86_64-pc-windows-msvc", "Release", locked=True)
        self.assertEqual(
            release,
            ["cargo", "build", "--target", "x86_64-pc-windows-msvc", "--release", "--locked"],
        )
        debug = windows_build.build_cargo_command("cargo", "x86_64-pc-windows-msvc", "Debug", locked=False)
        self.assertEqual(debug, ["cargo", "build", "--target", "x86_64-pc-windows-msvc"])

    def test_artifact_path(self):
        self.assertEqual(
            windows_build.artifact_path(Path("proj"), "triple", "release"),
            Path("proj") / "target" / "triple" / "release" / "udp2cal.exe",
        )

    def test_cmake_below_minimum_fails_before_build(self):
        logger = FakeLogger()
        rust = envmod.RustInfo(Path("cargo"), Path("rustc"), None, "rustc 1.0")
        ctx = SimpleNamespace(arch="x64", win_type="Release", proxy_mode="direct", mirror_mode="off")
        with patch.object(windows_build.envmod, "detect_rust", return_value=rust), \
                patch.object(windows_build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.21.9")), \
                patch.object(windows_build.opus, "ensure", side_effect=AssertionError("不应继续构建")):
            code = windows_build.build(ctx, logger)
        self.assertEqual(code, 1)
        self.assertTrue(any("不满足版本要求" in text for text in logger.texts("error")))

    def _run_build_capture_cmd(self, locked, with_lock):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp) / "win"
            project.mkdir()
            if with_lock:
                (project / "Cargo.lock").write_text("# lock\n", encoding="ascii")
            captured = []
            rust = envmod.RustInfo(Path("cargo"), Path("rustc"), None, "rustc 1.0")

            def fake_run(cmd, logger=None, **kwargs):
                captured.append(list(cmd))
                return runner.RunResult(code=101, lines=[])

            ctx = SimpleNamespace(
                arch="x64",
                win_type="Release",
                upx=False,
                locked=locked,
                install_deps=False,
                proxy_mode="direct",
                mirror_mode="off",
            )
            with patch.object(windows_build.envmod, "detect_rust", return_value=rust), \
                    patch.object(windows_build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(windows_build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(windows_build.proxymod, "resolve", return_value=None), \
                    patch.object(windows_build.opus, "ensure", return_value=True), \
                    patch.object(windows_build.config, "WINDOWS_DIR", project), \
                    patch.object(windows_build.runner, "run", side_effect=fake_run):
                code = windows_build.build(ctx, FakeLogger())
        self.assertEqual(code, 101)
        self.assertEqual(len(captured), 1)
        return captured[0]

    def test_locked_follows_cargo_lock_and_no_locked_override(self):
        self.assertIn("--locked", self._run_build_capture_cmd(None, with_lock=True))
        self.assertNotIn("--locked", self._run_build_capture_cmd(None, with_lock=False))
        self.assertNotIn("--locked", self._run_build_capture_cmd(False, with_lock=True))
        self.assertIn("--locked", self._run_build_capture_cmd(True, with_lock=False))

    def test_cmd_win_passes_unspecified_and_no_locked_semantics(self):
        seen = []
        logger = FakeLogger()
        parser = build.build_parser()
        with patch.object(build, "make_logger", return_value=logger), \
                patch.object(build.winmod, "build", side_effect=lambda ctx, _l: seen.append(ctx) or 0):
            build.cmd_win(parser.parse_args(["win"]))
            build.cmd_win(parser.parse_args(["win", "--no-locked"]))
        self.assertIs(None, seen[0].locked)
        self.assertIs(False, seen[1].locked)
        self.assertIs(None, build.Ctx().locked)

    def test_find_rust_lld_uses_sysroot_host(self):
        rust = envmod.RustInfo(Path("cargo"), Path("rustc"), None, "rustc 1.0")
        with tempfile.TemporaryDirectory() as tmp:
            sysroot = Path(tmp) / "toolchain"
            lld = sysroot / "lib" / "rustlib" / "x86_64-pc-windows-msvc" / "bin" / "rust-lld.exe"
            lld.parent.mkdir(parents=True)
            lld.write_bytes(b"")
            responses = {
                ("rustc", "--print", "sysroot"): runner.RunResult(code=0, lines=[str(sysroot)]),
                ("rustc", "-vV"): runner.RunResult(
                    code=0,
                    lines=["rustc 1.0", "host: x86_64-pc-windows-msvc", "release: 1.0"],
                ),
            }

            def fake_capture(cmd, **kwargs):
                return responses[tuple(str(x) for x in cmd)]

            with patch.object(windows_build.runner, "capture", side_effect=fake_capture):
                self.assertEqual(windows_build.find_rust_lld(rust), lld)
            self.assertEqual(
                windows_build.linker_env("i686-pc-windows-msvc", lld),
                {"CARGO_TARGET_I686_PC_WINDOWS_MSVC_LINKER": str(lld)},
            )
            lld.unlink()
            with patch.object(windows_build.runner, "capture", side_effect=fake_capture):
                self.assertIsNone(windows_build.find_rust_lld(rust))
        with patch.object(windows_build.runner, "capture", return_value=runner.RunResult(code=127, lines=[])):
            self.assertIsNone(windows_build.find_rust_lld(rust))

    def _run_build_capture_env(self, no_lld, lld):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp) / "win"
            project.mkdir()
            captured = []
            rust = envmod.RustInfo(Path("cargo"), Path("rustc"), None, "rustc 1.0")

            def fake_run(cmd, logger=None, **kwargs):
                captured.append(dict(kwargs.get("env") or {}))
                return runner.RunResult(code=101, lines=[])

            ctx = SimpleNamespace(
                arch="x64",
                win_type="Release",
                upx=False,
                locked=False,
                install_deps=False,
                no_lld=no_lld,
                proxy_mode="direct",
                mirror_mode="off",
            )
            with patch.object(windows_build.envmod, "detect_rust", return_value=rust), \
                    patch.object(windows_build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(windows_build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(windows_build.proxymod, "resolve", return_value=None), \
                    patch.object(windows_build.opus, "ensure", return_value=True), \
                    patch.object(windows_build, "find_rust_lld", return_value=lld), \
                    patch.object(windows_build.config, "WINDOWS_DIR", project), \
                    patch.object(windows_build.runner, "run", side_effect=fake_run):
                windows_build.build(ctx, FakeLogger())
        self.assertEqual(len(captured), 1)
        return captured[0]

    def test_lld_linker_env_default_on_and_opt_out(self):
        key = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER"
        lld = Path("rust-lld.exe")
        self.assertEqual(self._run_build_capture_env(False, lld).get(key), str(lld))
        self.assertNotIn(key, self._run_build_capture_env(True, lld))
        self.assertNotIn(key, self._run_build_capture_env(False, None))

    def test_cmd_win_no_lld_flag(self):
        seen = []
        parser = build.build_parser()
        with patch.object(build, "make_logger", return_value=FakeLogger()), \
                patch.object(build.winmod, "build", side_effect=lambda ctx, _l: seen.append(ctx) or 0):
            build.cmd_win(parser.parse_args(["win"]))
            build.cmd_win(parser.parse_args(["win", "--no-lld"]))
        self.assertFalse(seen[0].no_lld)
        self.assertTrue(seen[1].no_lld)


class ProbeMeasureScriptTest(unittest.TestCase):
    SCRIPT = ROOT / "tools" / "probe" / "measure.ps1"

    def test_measure_script_has_no_hardcoded_user_profile_path(self):
        text = self.SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("21248", text)
        self.assertIsNone(re.search(r"C:\\Users\\", text))
        self.assertIn("LOCALAPPDATA", text)
        self.assertIn("ANDROID_HOME", text)
        self.assertIn("Resolve-Path -LiteralPath $probePath", text)
        self.assertRegex(text, r"Start-Job\s+-ArgumentList\s+\$probePath")

    @unittest.skipUnless(
        os.name == "nt" and shutil.which("powershell.exe"),
        "需要 Windows PowerShell 5.1",
    )
    def test_relative_probe_path_works_in_start_job(self):
        root = Path(tempfile.mkdtemp(prefix="measure-mock-"))
        try:
            mock = root / "mock"
            mock.mkdir()
            (mock / "probe.cmd").write_text(
                "@echo off\r\n"
                'if "%~1"=="recv" (\r\n'
                "  ping -n 8 127.0.0.1 >nul\r\n"
                "  exit /b 0\r\n"
                ")\r\n"
                "exit /b 0\r\n",
                encoding="ascii",
            )
            (mock / "adb.cmd").write_text(
                "@echo off\r\n"
                'if "%~1"=="pull" (\r\n'
                '  echo stream,sent> "%~3"\r\n'
                '  echo 0,1>> "%~3"\r\n'
                "  exit /b 0\r\n"
                ")\r\n"
                'if "%~1"=="shell" (\r\n'
                "  echo started\r\n"
                "  exit /b 0\r\n"
                ")\r\n"
                "exit /b 0\r\n",
                encoding="ascii",
            )
            out = root / "out"
            out.mkdir()
            proc = subprocess.run(
                [
                    "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                    "-File", str(self.SCRIPT),
                    "-Label", "mockrel1", "-Port", "9000", "-Dur", "5",
                    "-PhoneKa", "1000", "-LocalDir", str(out),
                    "-Probe", r"mock\probe.cmd", "-Adb", r"mock\adb.cmd",
                    "-PhoneIp", "127.0.0.1", "-PcIp", "127.0.0.1",
                ],
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("CSV=", proc.stdout)
            self.assertTrue((out / "mockrel1.csv").is_file())
        finally:
            shutil.rmtree(str(root), ignore_errors=True)

    @unittest.skipUnless(
        os.name == "nt" and shutil.which("powershell.exe"),
        "需要 Windows PowerShell 5.1",
    )
    def test_measure_bare_relative_paths_and_adb_stderr_notice(self):
        root = Path(tempfile.mkdtemp(prefix="measure-mock-"))
        try:
            (root / "probe.cmd").write_text("@echo off\r\nexit /b 0\r\n", encoding="ascii")
            (root / "adb.cmd").write_text(
                "@echo off\r\n"
                "* daemon not running; starting now at tcp:5037 1>&2\r\n"
                'if "%~1"=="pull" (\r\n'
                '  echo stream,sent> "%~3"\r\n'
                '  echo 0,1>> "%~3"\r\n'
                "  exit /b 0\r\n"
                ")\r\n"
                'if "%~1"=="shell" (\r\n'
                "  echo started\r\n"
                "  exit /b 0\r\n"
                ")\r\n"
                "exit /b 0\r\n",
                encoding="ascii",
            )
            (root / "out").mkdir()
            proc = subprocess.run(
                [
                    "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                    "-File", str(self.SCRIPT),
                    "-Label", "mockrel2", "-Port", "9000", "-Dur", "5",
                    "-LocalDir", "out",
                    "-Probe", "probe.cmd", "-Adb", "adb.cmd",
                    "-PhoneIp", "127.0.0.1", "-PcIp", "127.0.0.1",
                ],
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            csv_lines = [line for line in proc.stdout.splitlines() if line.startswith("CSV=")]
            self.assertEqual(len(csv_lines), 1, proc.stdout + proc.stderr)
            csv_path = Path(csv_lines[0][len("CSV="):])
            self.assertTrue(csv_path.is_absolute(), csv_path)
            self.assertEqual(csv_path.resolve(), (root / "out" / "mockrel2.csv").resolve())
            self.assertTrue(csv_path.is_file())
        finally:
            shutil.rmtree(str(root), ignore_errors=True)

    @unittest.skipUnless(
        os.name == "nt" and shutil.which("powershell.exe"),
        "需要 Windows PowerShell 5.1",
    )
    def test_measure_adb_nonzero_exit_fails(self):
        root = Path(tempfile.mkdtemp(prefix="measure-mock-"))
        try:
            (root / "probe.cmd").write_text("@echo off\r\nexit /b 0\r\n", encoding="ascii")
            (root / "adb.cmd").write_text(
                "@echo off\r\n"
                "adb: device offline 1>&2\r\n"
                'if "%~1"=="shell" exit /b 1\r\n'
                "exit /b 0\r\n",
                encoding="ascii",
            )
            proc = subprocess.run(
                [
                    "powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                    "-File", str(self.SCRIPT),
                    "-Label", "mockfail", "-Port", "9000", "-Dur", "5",
                    "-LocalDir", str(root),
                    "-Probe", "probe.cmd", "-Adb", "adb.cmd",
                    "-PhoneIp", "127.0.0.1", "-PcIp", "127.0.0.1",
                ],
                cwd=str(root),
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertNotEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("adb shell failed", proc.stderr)
        finally:
            shutil.rmtree(str(root), ignore_errors=True)


class VersionHelperTest(unittest.TestCase):
    def test_cmake_version_comparison(self):
        self.assertTrue(envmod.version_at_least("3.22.0", (3, 22)))
        self.assertTrue(envmod.version_at_least("3.22", (3, 22)))
        self.assertTrue(envmod.version_at_least("4.0", (3, 22)))
        self.assertFalse(envmod.version_at_least("3.21.9", (3, 22)))
        self.assertFalse(envmod.version_at_least("3", (3, 22)))
        self.assertFalse(envmod.version_at_least("", (3, 22)))
        self.assertTrue(envmod.cmake_version_supported("3.22.1"))
        self.assertFalse(envmod.cmake_version_supported("3.21.1"))


# ---------------------------------------------------------------- 8. doctor 代理


class DoctorProxyTest(unittest.TestCase):
    def test_parser_accepts_proxy_and_mirror_for_doctor(self):
        parser = build.build_parser()
        args = parser.parse_args(["doctor", "--proxy", "auto", "--mirror", "force", "--fix"])
        self.assertEqual(args.proxy, "auto")
        self.assertEqual(args.mirror, "force")
        self.assertTrue(args.fix)
        defaults = parser.parse_args(["doctor"])
        self.assertEqual(defaults.proxy, "direct")
        self.assertEqual(defaults.mirror, "auto")

    def test_fix_uses_selected_proxy_for_opus_sdkmanager_and_rustup(self):
        with tempfile.TemporaryDirectory() as tmp:
            jdk_home = _make_java(Path(tmp) / "jdk")
            jdk = envmod.JavaInfo(jdk_home, version="21", major=21)
            sdk = envmod.SdkInfo(root=_make_sdk(Path(tmp) / "sdk"), source="test")
            rust = envmod.RustInfo(Path("cargo"), Path("rustc"), Path("rustup"), "test")
            targets = [*config.WINDOWS_TARGETS.values(), *config.ANDROID_RUST_TARGETS.values()]
            logger = FakeLogger()
            seen = {"opus": [], "sdk": [], "rust": []}

            def install(sdk_info, target, _logger, env=None):
                seen["sdk"].append((target, env))
                return True

            def ensure_target(rust_info, triple, _logger, env=None):
                seen["rust"].append((triple, env))
                return True

            with patch.object(build, "make_logger", return_value=logger), \
                    patch.object(build.proxymod, "report"), \
                    patch.object(build.envmod, "detect_javas", return_value=[jdk]), \
                    patch.object(build.envmod, "detect_sdks", return_value=[sdk]), \
                    patch.object(build.envmod, "detect_rust", return_value=rust), \
                    patch.object(build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(build.envmod, "detect_adb", return_value=Path("adb")), \
                    patch.object(build.envmod, "missing_components", return_value=[]), \
                    patch.object(build.envmod, "installed_rust_targets", return_value=targets), \
                    patch.object(build, "_check_projects", return_value=0), \
                    patch.object(build.opusmod, "check", return_value=False), \
                    patch.object(build.opusmod, "ensure", side_effect=lambda _l, p=None: seen["opus"].append(p) or True), \
                    patch.object(build.deps, "ensure_gradle_wrapper", return_value=True), \
                    patch.object(build.deps, "resolve_sdk", return_value=sdk), \
                    patch.object(build.deps, "ensure_local_properties"), \
                    patch.object(build.deps, "ensure_sdk_components", side_effect=install), \
                    patch.object(build.deps, "ensure_rust_target", side_effect=ensure_target):
                code = build.doctor(SimpleNamespace(
                    verbose=False,
                    java_home=None,
                    sdk_dir=None,
                    adb=None,
                    fix=True,
                    proxy="127.0.0.1:8080",
                    mirror="auto",
                ))

        self.assertEqual(code, 0, logger.messages)
        self.assertEqual(len(seen["opus"]), 1)
        self.assertEqual(seen["opus"][0].url, "http://127.0.0.1:8080")
        self.assertTrue(seen["sdk"])
        for _target, env in seen["sdk"] + seen["rust"]:
            self.assertIsNotNone(env)
            self.assertEqual(env["HTTP_PROXY"], "http://127.0.0.1:8080")
            self.assertEqual(env["HTTPS_PROXY"], "http://127.0.0.1:8080")
            self.assertIn("-Dhttp.proxyHost=127.0.0.1", env["JAVA_TOOL_OPTIONS"])


# ---------------------------------------------------------------- 10/11. deps 与 sdkmanager


class LocalPropertiesEncodingTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.project = self.root / "android"
        self.project.mkdir()
        self.sdk = envmod.SdkInfo(root=_make_sdk(self.root / "sdk"), source="test")
        self.logger = FakeLogger()

    def tearDown(self):
        self._tmp.cleanup()

    def test_preserves_gbk_bytes_and_removes_duplicate_sdk_dir(self):
        props = self.project / "local.properties"
        # 含 0x85 尾字节的“GBK”数据：不得被 splitlines 误当换行拆开
        raw = b"# \xd6\xd0\xce\xc4 \xb0\x85\nsdk.dir=C\\:\\\\old1\nsdk.dir=..\\missing\nfoo=bar\n"
        props.write_bytes(raw)
        self.assertTrue(deps.ensure_local_properties(self.project, self.sdk, self.logger))
        data = props.read_bytes()
        self.assertIn(b"\xd6\xd0\xce\xc4 \xb0\x85", data)
        self.assertIn(b"foo=bar", data)
        self.assertEqual(data.count(b"sdk.dir="), 1)
        self.assertEqual(deps.read_sdk_dir(self.project), str(self.sdk.root.resolve()))
        backups = list(self.project.glob("local.properties.*.bak"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), raw)
        self.assertFalse(list(self.project.glob(".*.tmp")))

    def test_read_sdk_dir_last_duplicate_wins(self):
        (self.project / "local.properties").write_text(
            "sdk.dir=first\nsdk.dir=second\n", encoding="latin-1"
        )
        self.assertEqual(deps.read_sdk_dir(self.project), "second")

    def test_duplicate_cleanup_when_last_is_wrong(self):
        props = self.project / "local.properties"
        props.write_text("sdk.dir={}\nsdk.dir=missing\n".format(self.sdk.root), encoding="latin-1")
        self.assertTrue(deps.ensure_local_properties(self.project, self.sdk, self.logger))
        lines = props.read_text(encoding="latin-1").splitlines()
        self.assertEqual(sum(1 for line in lines if line.startswith("sdk.dir=")), 1)


class FindSdkManagerTest(unittest.TestCase):
    def test_numeric_version_sort_prefers_16_over_9(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdk_root = Path(tmp)
            paths = []
            for version in ("9.0", "16.0"):
                manager = sdk_root / "cmdline-tools" / version / "bin" / "sdkmanager.bat"
                manager.parent.mkdir(parents=True)
                manager.write_text("@echo off\n", encoding="ascii")
                paths.append(manager)
            found = envmod.find_sdkmanager(envmod.SdkInfo(root=sdk_root))
            self.assertEqual(found, paths[1])

    def test_latest_directory_has_priority(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdk_root = Path(tmp)
            for version in ("9.0", "16.0", "latest"):
                manager = sdk_root / "cmdline-tools" / version / "bin" / "sdkmanager.bat"
                manager.parent.mkdir(parents=True)
                manager.write_text("@echo off\n", encoding="ascii")
            found = envmod.find_sdkmanager(envmod.SdkInfo(root=sdk_root))
            self.assertEqual(found.parent.parent.name, "latest")


# ---------------------------------------------------------------- 12. 代理


class ProxyHardeningTest(unittest.TestCase):
    def test_redaction_strips_query_fragment_and_scheme_less_tokens(self):
        self.assertEqual(
            proxy._redact_url_credentials("http://user:secret@example.test:8080/a/b.pac?token=t#frag"),
            "http://example.test:8080",
        )
        self.assertNotIn("secret", proxy._redact_url_credentials("example.test/a.pac?token=secret"))
        self.assertNotIn("secret", proxy._redact_url_credentials("?token=secret"))
        self.assertNotIn("secret", proxy._redact_url_credentials("http://example.test/?token=secret"))

    def test_parse_server_accepts_scheme_and_rejects_bad_hosts(self):
        self.assertEqual(proxy._parse_server("http://127.0.0.1:8080"), ("127.0.0.1", 8080))
        self.assertEqual(
            proxy._parse_server("http=127.0.0.1:10808;https=127.0.0.1:10808"),
            ("127.0.0.1", 10808),
        )
        for value in ("http://bad host:8080", "http://127.0.0.1:70000", "socks5://127.0.0.1:1080"):
            self.assertIsNone(proxy._parse_server(value), value)

    def test_manual_proxy_validates_host_and_port(self):
        for value in (
            "a|b:8080",
            "a&b:8080",
            "a b:8080",
            "host:0",
            "host:65536",
            "host:abc",
            "http://x$(calc):8080",
            "ftp://127.0.0.1:21",
        ):
            self.assertIsNone(proxy.parse_manual(value), value)
        info = proxy.parse_manual("http://proxy.example.com:3128/")
        self.assertEqual((info.host, info.port), ("proxy.example.com", 3128))
        info = proxy.parse_manual("127.0.0.1")
        self.assertEqual((info.host, info.port), ("127.0.0.1", 1080))

    def test_jvm_args_quote_every_property(self):
        info = proxy.ProxyInfo(host="127.0.0.1", port=7890, source="test")
        args = proxy.jvm_args(info)
        self.assertTrue(args)
        for arg in args:
            self.assertTrue(arg.startswith('"') and arg.endswith('"'), arg)
        self.assertEqual(proxy.jvm_args(None), [])
        self.assertEqual(proxy.jvm_args(proxy.ProxyInfo(host="a&b", port=1, source="x")), [])

    def test_from_env_rejects_invalid_entries(self):
        with patch.dict(os.environ, {"HTTP_PROXY": "127.0.0.1:70000"}, clear=True):
            self.assertIsNone(proxy.from_env())
        with patch.dict(os.environ, {"HTTP_PROXY": "http://127.0.0.1:7890/"}, clear=True):
            info = proxy.from_env()
            self.assertEqual((info.host, info.port), ("127.0.0.1", 7890))


# ---------------------------------------------------------------- 13. tar 安全解包


class OpusSafeExtractTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.tree = self.root / "opus-src"
        self.cache = self.root / "cache"
        self._patches = [
            patch.object(config, "OPUS_DIR", self.tree),
            patch.object(config, "CACHE_DIR", self.cache),
            patch.object(config, "OPUS_ARCHIVE_DIR", self.cache / "opus"),
        ]
        for item in self._patches:
            item.start()
        self.logger = FakeLogger()

    def tearDown(self):
        for item in self._patches:
            item.stop()
        self._tmp.cleanup()

    def _archive(self, members):
        path = self.root / "evil.tar.gz"
        with tarfile.open(str(path), "w:gz") as tar:
            for info, data in members:
                tar.addfile(info, io.BytesIO(data) if data is not None else None)
        return path

    def _file_info(self, name, data=b"x"):
        info = tarfile.TarInfo(name)
        info.size = len(data)
        return info, data

    def _assert_rejected(self, members):
        archive = self._archive(members)
        self.assertFalse(opus._extract(archive, self.logger))
        self.assertFalse(self.tree.exists())
        self.assertFalse((self.root / "evil.txt").exists())
        self.assertEqual([p for p in self.cache.iterdir() if p.is_dir()], [])

    def test_rejects_parent_traversal(self):
        self._assert_rejected([self._file_info("../evil.txt")])

    def test_rejects_absolute_and_drive_paths(self):
        self._assert_rejected([self._file_info("/abs/evil.txt")])
        self._assert_rejected([self._file_info("C:/evil.txt")])

    def test_rejects_unexpected_top_level(self):
        self._assert_rejected([self._file_info("other-1.6.1/CMakeLists.txt")])

    def test_rejects_symlink_and_hardlink(self):
        symlink = tarfile.TarInfo("opus-{}/link".format(opus.OPUS_VERSION))
        symlink.type = tarfile.SYMTYPE
        symlink.linkname = "/etc/passwd"
        self._assert_rejected([(symlink, None)])
        hardlink = tarfile.TarInfo("opus-{}/hard".format(opus.OPUS_VERSION))
        hardlink.type = tarfile.LNKTYPE
        hardlink.linkname = "opus-{}/CMakeLists.txt".format(opus.OPUS_VERSION)
        self._assert_rejected([(hardlink, None)])

    def test_rejects_fifo_member(self):
        fifo = tarfile.TarInfo("opus-{}/fifo".format(opus.OPUS_VERSION))
        fifo.type = tarfile.FIFOTYPE
        self._assert_rejected([(fifo, None)])


# ---------------------------------------------------------------- 14. gradle env / init 脚本


class AndroidGradleEnvTest(unittest.TestCase):
    def test_preserves_existing_gradle_opts(self):
        java = envmod.JavaInfo(Path("jdk21"), version="21", major=21)
        sdk = envmod.SdkInfo(Path("sdk"), source="test")
        with patch.dict(os.environ, {"GRADLE_OPTS": "-Xmx2g -Dfoo=bar"}):
            env = android._gradle_env(java, sdk, None)
        opts = env["GRADLE_OPTS"]
        self.assertIn("-Xmx2g", opts)
        self.assertIn("-Dfoo=bar", opts)
        self.assertIn("-Dfile.encoding=UTF-8", opts)

    def test_gradle_home_expands_and_resolves(self):
        with patch.dict(os.environ, {"GRADLE_USER_HOME": "relative-gradle"}):
            resolved = android._gradle_home()
        self.assertTrue(Path(resolved).is_absolute())
        self.assertEqual(Path(resolved), Path("relative-gradle").resolve())
        with patch.dict(os.environ, {"GRADLE_USER_HOME": "~/.gradle-alt"}):
            expanded = Path(android._gradle_home())
        self.assertTrue(expanded.is_absolute())
        self.assertNotIn("~", str(expanded))

    def test_init_script_written_atomically_and_reused(self):
        logger = FakeLogger()
        with tempfile.TemporaryDirectory() as tmp, patch.object(config, "CACHE_DIR", Path(tmp)):
            first = android._write_init_script(logger)
            second = android._write_init_script(logger)
            self.assertEqual(first, second)
            self.assertIsNotNone(first)
            text = first.read_text(encoding="utf-8")
            self.assertIn(config.MAVEN_MIRRORS[0][1], text)
            self.assertFalse(list(Path(tmp).glob(".*.tmp")))


# ---------------------------------------------------------------- 15. 版本与 build.bat


class VersionAndBatchTest(unittest.TestCase):
    def test_package_version_matches_project_files(self):
        cargo = (ROOT / "windows" / "Cargo.toml").read_text(encoding="utf-8")
        cargo_match = re.search(r'(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"', cargo)
        self.assertIsNotNone(cargo_match)
        gradle = (ROOT / "android" / "app" / "build.gradle.kts").read_text(encoding="utf-8")
        gradle_match = re.search(r'versionName\s*=\s*"([^"]+)"', gradle)
        self.assertIsNotNone(gradle_match)
        import udp2cal

        self.assertEqual(udp2cal.__version__, cargo_match.group(1))
        self.assertEqual(udp2cal.__version__, gradle_match.group(1))

    def test_build_bat_saves_and_restores_codepage(self):
        text = (ROOT / "build.bat").read_text(encoding="utf-8", errors="replace")
        self.assertRegex(text, r"for /f .*chcp")
        self.assertIn(":restore_cp", text)
        self.assertGreaterEqual(text.count("call :restore_cp"), 3)
        self.assertIn('%PY% "%~dp0scripts\\build.py" %*', text)

    @unittest.skipUnless(os.name == "nt", "build.bat 仅在 Windows 上可执行")
    def test_build_bat_version_and_codepage_restore(self):
        env = dict(os.environ)
        env["UDP2CAL_PYTHON"] = sys.executable
        bat = str(ROOT / "build.bat")
        with tempfile.TemporaryDirectory() as tmp:
            wrapper = Path(tmp) / "run.bat"
            wrapper.write_text(
                "@echo off\r\n"
                "chcp 437 >nul\r\n"
                'call "{}" --version\r\n'
                "chcp\r\n".format(bat),
                encoding="ascii",
            )
            proc = subprocess.run(
                ["cmd", "/d", "/c", str(wrapper)],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                timeout=60,
            )
        output = (proc.stdout or b"").decode("utf-8", "replace")
        self.assertIn("1.5.6", output)
        self.assertIn("437", output.strip().splitlines()[-1])


if __name__ == "__main__":
    unittest.main()
