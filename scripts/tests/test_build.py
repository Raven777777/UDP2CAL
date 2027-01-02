"""Doctor exit status must reflect build-blocking environment problems."""

import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import support
import build
from udp2cal import config, env as envmod


class DoctorExitCodeTest(unittest.TestCase):
    def setUp(self):
        self.jdk = envmod.JavaInfo(Path("jdk"), version="21", major=21)
        self.sdk = envmod.SdkInfo(Path("sdk"), source="test")
        self.rust = envmod.RustInfo(Path("cargo"), Path("rustc"), Path("rustup"), "test")
        self.targets = [*config.WINDOWS_TARGETS.values(), *config.ANDROID_RUST_TARGETS.values()]

    def _run_doctor(
        self,
        *,
        sdks=None,
        rust=None,
        cmake=(Path("cmake"), "3.22.1"),
        msvc=Path("msvc"),
        adb=Path("adb"),
        missing_components=(),
        installed_targets=None,
    ):
        logger = support.FakeLogger()
        with patch.object(build, "make_logger", return_value=logger), \
                patch.object(build.proxymod, "report"), \
                patch.object(build.envmod, "detect_javas", return_value=[self.jdk]), \
                patch.object(build.envmod, "detect_sdks", return_value=[self.sdk] if sdks is None else sdks), \
                patch.object(build.envmod, "detect_rust", return_value=self.rust if rust is None else rust), \
                patch.object(build.envmod, "detect_cmake", return_value=cmake), \
                patch.object(build.envmod, "detect_msvc", return_value=msvc), \
                patch.object(build.envmod, "detect_adb", return_value=adb), \
                patch.object(build.envmod, "missing_components", return_value=list(missing_components)), \
                patch.object(
                    build.envmod,
                    "installed_rust_targets",
                    return_value=self.targets if installed_targets is None else installed_targets,
                ), \
                patch.object(build, "_check_projects", return_value=0), \
                patch.object(build.opusmod, "check", return_value=True):
            code = build.doctor(SimpleNamespace(
                verbose=False, java_home=None, sdk_dir=None, adb=None, fix=False
            ))
        return code, logger

    def test_missing_required_tools_return_nonzero(self):
        code, logger = self._run_doctor(sdks=[], rust=False, cmake=(None, ""), msvc=None)

        self.assertEqual(code, 1)
        self.assertIn("未找到 Android SDK", logger.texts("error"))

    def test_missing_sdk_component_returns_nonzero(self):
        code, _ = self._run_doctor(missing_components=("ndk;27.0.12077973",))

        self.assertEqual(code, 1)

    def test_fix_installs_missing_sdk_components_and_rechecks(self):
        with tempfile.TemporaryDirectory() as tmp:
            jdk_home = Path(tmp)
            (jdk_home / "bin").mkdir()
            jdk = envmod.JavaInfo(jdk_home, version="21", major=21)
            logger = support.FakeLogger()
            missing = ["ndk;27.0.12077973"]
            installed = []

            def install(sdk, target, _logger, env=None):
                installed.append((target, env))
                missing.clear()
                return True

            with patch.object(build, "make_logger", return_value=logger), \
                    patch.object(build.proxymod, "report"), \
                    patch.object(build.envmod, "detect_javas", return_value=[jdk]), \
                    patch.object(build.envmod, "detect_sdks", return_value=[self.sdk]), \
                    patch.object(build.envmod, "detect_rust", return_value=self.rust), \
                    patch.object(build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(build.envmod, "detect_adb", return_value=Path("adb")), \
                    patch.object(build.envmod, "missing_components", side_effect=lambda *_: list(missing)), \
                    patch.object(build.envmod, "installed_rust_targets", return_value=self.targets), \
                    patch.object(build, "_check_projects", return_value=0), \
                    patch.object(build.opusmod, "check", return_value=True), \
                    patch.object(build.deps, "ensure_gradle_wrapper", return_value=True), \
                    patch.object(build.deps, "resolve_sdk", return_value=self.sdk), \
                    patch.object(build.deps, "ensure_local_properties"), \
                    patch.object(build.deps, "ensure_sdk_components", side_effect=install), \
                    patch.object(build.deps, "ensure_rust_target", return_value=True):
                code = build.doctor(SimpleNamespace(
                    verbose=False, java_home=None, sdk_dir=None, adb=None, fix=True
                ))

        self.assertEqual(code, 0)
        self.assertEqual(len(installed), 1)
        self.assertEqual(installed[0][0], "modern")
        self.assertEqual(installed[0][1]["JAVA_HOME"], str(jdk_home))
        self.assertIn(str(jdk_home / "bin"), installed[0][1]["PATH"].split(os.pathsep))

    def test_components_follow_local_properties_sdk(self):
        sdk_b = envmod.SdkInfo(Path("sdk-b"), source="local.properties")
        missing_for = lambda sdk, _key: ["ndk;27.0.12077973"] if sdk is sdk_b else []
        logger = support.FakeLogger()

        with patch.object(build, "make_logger", return_value=logger), \
                patch.object(build.proxymod, "report"), \
                patch.object(build.envmod, "detect_javas", return_value=[self.jdk]), \
                patch.object(build.envmod, "detect_sdks", return_value=[self.sdk]), \
                patch.object(build.envmod, "detect_rust", return_value=self.rust), \
                patch.object(build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                patch.object(build.envmod, "detect_msvc", return_value=Path("msvc")), \
                patch.object(build.envmod, "detect_adb", return_value=Path("adb")), \
                patch.object(build.envmod, "missing_components", side_effect=missing_for), \
                patch.object(build.envmod, "installed_rust_targets", return_value=self.targets), \
                patch.object(build, "_check_projects", return_value=0), \
                    patch.object(build.opusmod, "check", return_value=True), \
                patch.object(build.deps, "resolve_sdk", return_value=sdk_b):
            code = build.doctor(SimpleNamespace(
                verbose=False, java_home=None, sdk_dir=None, adb=None, fix=False
            ))

        self.assertEqual(code, 1)
        self.assertTrue(any("ndk;27.0.12077973" in text for text in logger.texts("warn")))

    def test_fix_installs_into_local_properties_sdk_with_java_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            jdk_home = Path(tmp)
            (jdk_home / "bin").mkdir()
            jdk = envmod.JavaInfo(jdk_home, version="21", major=21)
            sdk_b = envmod.SdkInfo(Path("sdk-b"), source="local.properties")
            missing = {sdk_b.root: ["ndk;27.0.12077973"]}
            installed = []

            def missing_for(sdk, _key):
                return list(missing.get(sdk.root, []))

            def install(sdk, target, _logger, env=None):
                installed.append((sdk, target, env))
                missing.clear()
                return True

            logger = support.FakeLogger()
            with patch.object(build, "make_logger", return_value=logger), \
                    patch.object(build.proxymod, "report"), \
                    patch.object(build.envmod, "detect_javas", return_value=[jdk]), \
                    patch.object(build.envmod, "detect_sdks", return_value=[self.sdk]), \
                    patch.object(build.envmod, "detect_rust", return_value=self.rust), \
                    patch.object(build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(build.envmod, "detect_adb", return_value=Path("adb")), \
                    patch.object(build.envmod, "missing_components", side_effect=missing_for), \
                    patch.object(build.envmod, "installed_rust_targets", return_value=self.targets), \
                    patch.object(build, "_check_projects", return_value=0), \
                    patch.object(build.opusmod, "check", return_value=True), \
                    patch.object(build.deps, "resolve_sdk", return_value=sdk_b), \
                    patch.object(build.deps, "ensure_gradle_wrapper", return_value=True), \
                    patch.object(build.deps, "ensure_local_properties"), \
                    patch.object(build.deps, "ensure_sdk_components", side_effect=install), \
                    patch.object(build.deps, "ensure_rust_target", return_value=True):
                code = build.doctor(SimpleNamespace(
                    verbose=False, java_home=None, sdk_dir=None, adb=None, fix=True
                ))

        self.assertEqual(code, 0)
        self.assertEqual(len(installed), 1)
        sdk, target, env = installed[0]
        self.assertIs(sdk, sdk_b)
        self.assertEqual(target, "modern")
        self.assertEqual(env["JAVA_HOME"], str(jdk_home))
        self.assertIn(str(jdk_home / "bin"), env["PATH"].split(os.pathsep))

    def test_missing_rust_target_returns_nonzero(self):
        code, _ = self._run_doctor(installed_targets=self.targets[:-1])

        self.assertEqual(code, 1)

    def test_fix_reports_local_properties_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            jdk_home = Path(tmp) / "jdk"
            (jdk_home / "bin").mkdir(parents=True)
            jdk = envmod.JavaInfo(jdk_home, version="21", major=21)
            project = Path(tmp) / "android"
            project.mkdir()
            target = {"dir": project, "prefix": "udp2cal", "label": "test"}
            logger = support.FakeLogger()

            with patch.object(build, "make_logger", return_value=logger), \
                    patch.object(build.proxymod, "report"), \
                    patch.object(build.envmod, "detect_javas", return_value=[jdk]), \
                    patch.object(build.envmod, "detect_sdks", return_value=[self.sdk]), \
                    patch.object(build.envmod, "detect_rust", return_value=self.rust), \
                    patch.object(build.envmod, "detect_cmake", return_value=(Path("cmake"), "3.22.1")), \
                    patch.object(build.envmod, "detect_msvc", return_value=Path("msvc")), \
                    patch.object(build.envmod, "detect_adb", return_value=Path("adb")), \
                    patch.object(build.envmod, "missing_components", return_value=[]), \
                    patch.object(build.envmod, "installed_rust_targets", return_value=self.targets), \
                    patch.dict(config.ANDROID_TARGETS, {"modern": target}), \
                    patch.object(build, "_check_projects", return_value=0), \
                    patch.object(build.opusmod, "check", return_value=True), \
                    patch.object(build.deps, "ensure_gradle_wrapper", return_value=True), \
                    patch.object(build.deps, "resolve_sdk", return_value=self.sdk), \
                    patch.object(build.deps, "ensure_local_properties", return_value=False), \
                    patch.object(build.deps, "ensure_sdk_components", return_value=True), \
                    patch.object(build.deps, "ensure_rust_target", return_value=True):
                code = build.doctor(SimpleNamespace(
                    verbose=False, java_home=None, sdk_dir=None, adb=None, fix=True
                ))

        self.assertEqual(code, 1)
        self.assertTrue(any("local.properties" in text for text in logger.texts("error")))

    def test_cmake_below_project_minimum_returns_nonzero(self):
        code, _ = self._run_doctor(cmake=(Path("cmake"), "3.21.9"))

        self.assertEqual(code, 1)

    def test_ready_environment_returns_zero(self):
        code, _ = self._run_doctor()

        self.assertEqual(code, 0)


class MenuAndReleaseAllTest(unittest.TestCase):
    """交互菜单一次选择构建组合；一键发布按顺序产出 4 个 Release 文件，失败即停。"""

    def _common_args(self):
        return SimpleNamespace(
            verbose=False,
            proxy="direct",
            mirror="auto",
            no_install_deps=False,
            java_home=None,
            sdk_dir=None,
            adb=None,
        )

    def test_windows_menu_asks_once_for_all_four_combinations(self):
        for choice, arch, win_type in [
            ("1", "x64", "Release"),
            ("2", "x86", "Release"),
            ("3", "x64", "Debug"),
            ("4", "x86", "Debug"),
        ]:
            with self.subTest(choice=choice):
                asks = []
                captured = []

                def fake_ask(prompt, valid, default=None, _choice=choice):
                    asks.append((valid, default))
                    return _choice

                def fake_build(ctx, verbose=False):
                    captured.append((ctx.arch, ctx.win_type, ctx.upx))
                    return 0

                with patch.object(build, "_ask", side_effect=fake_ask), \
                        patch.object(build, "_run_windows_build", side_effect=fake_build), \
                        patch.object(build, "_pause"):
                    code = build._menu_windows()

                self.assertEqual(code, 0)
                self.assertEqual(captured, [(arch, win_type, False)])
                # 只询问一次（不再分别问模式/架构/UPX），默认项为 64 位 Release
                self.assertEqual(len(asks), 1)
                self.assertEqual(asks[0][0], ("1", "2", "3", "4"))
                self.assertEqual(asks[0][1], "1")

    def test_release_all_builds_four_release_targets_in_order(self):
        calls = []

        def fake_win(ctx, verbose=False):
            calls.append(("windows", ctx.arch, ctx.win_type, ctx.upx))
            return 0

        def fake_android(ctx, verbose=False):
            calls.append(("android", ctx.target, ctx.abi, ctx.build_type))
            return 0

        fake_logger = support.FakeLogger()
        with patch.object(build, "_run_windows_build", side_effect=fake_win), \
                patch.object(build, "_run_android_build", side_effect=fake_android), \
                patch.object(build, "Logger", lambda *a, **k: fake_logger):
            code = build.cmd_all(self._common_args())

        self.assertEqual(code, 0)
        self.assertEqual(
            calls,
            [
                ("windows", "x64", "Release", False),
                ("windows", "x86", "Release", False),
                ("android", "modern", "arm64-v8a", "Release"),
                ("android", "modern", "armeabi-v7a", "Release"),
            ],
        )
        summary = " ".join(fake_logger.texts("info"))
        for artifact in (
            "udp2cal_x64.exe",
            "udp2cal_x86.exe",
            "udp2cal_arm64-v8a_Release.apk",
            "udp2cal_armeabi-v7a_Release.apk",
        ):
            self.assertIn(artifact, summary)

    def test_release_all_stops_on_first_failure(self):
        calls = []

        def fake_win(ctx, verbose=False):
            calls.append(("windows", ctx.arch))
            return 3 if ctx.arch == "x86" else 0

        def fake_android(ctx, verbose=False):
            calls.append(("android", ctx.abi))
            return 0

        fake_logger = support.FakeLogger()
        with patch.object(build, "_run_windows_build", side_effect=fake_win), \
                patch.object(build, "_run_android_build", side_effect=fake_android), \
                patch.object(build, "Logger", lambda *a, **k: fake_logger):
            code = build.cmd_all(self._common_args())

        self.assertEqual(code, 3)
        self.assertEqual(calls, [("windows", "x64"), ("windows", "x86")])
        self.assertTrue(any("已停止后续构建" in text for text in fake_logger.texts("error")))
        self.assertFalse(any("全部完成" in text for text in fake_logger.texts("ok")))

    def test_parser_accepts_all_subcommand(self):
        args = build.build_parser().parse_args(["all"])
        self.assertEqual(args.command, "all")
        self.assertIs(args.func, build.cmd_all)
        self.assertEqual(args.proxy, "direct")
        self.assertEqual(args.mirror, "auto")

    def test_interactive_routes_release_all_item(self):
        fake_logger = support.FakeLogger()
        with patch.object(build, "Logger", lambda *a, **k: fake_logger), \
                patch.object(build, "_ask", return_value="5") as ask, \
                patch.object(build, "_menu_all", return_value=0) as menu_all:
            code = build.interactive()

        self.assertEqual(code, 0)
        self.assertTrue(menu_all.called)
        self.assertIn("5", ask.call_args[0][1])

    def test_release_all_menu_runs_and_pauses(self):
        with patch.object(build, "_run_release_all", return_value=0) as run, \
                patch.object(build, "_pause") as pause:
            code = build._menu_all()

        self.assertEqual(code, 0)
        self.assertTrue(run.called)
        self.assertTrue(pause.called)


if __name__ == "__main__":
    unittest.main()
