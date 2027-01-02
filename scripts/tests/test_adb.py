"""adb 安装失败后不自动卸载，避免清除应用数据。"""

import os
import tempfile
import unittest
import zipfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import support  # noqa: F401  (把 scripts/ 加入 sys.path)
from udp2cal import adb, deps, runner
import build

FakeLogger = support.FakeLogger


class InstallFailurePolicyTest(unittest.TestCase):
    def _install_with_results(self, results):
        logger = FakeLogger()
        with patch.object(adb.runner, "run", side_effect=results) as run:
            ok = adb._install(Path("adb"), Path("app-debug.apk"), logger)
        return ok, run, logger

    def test_version_downgrade_retries_with_downgrade_flag(self):
        ok, run, logger = self._install_with_results([
            runner.RunResult(code=1, lines=["Failure [INSTALL_FAILED_VERSION_DOWNGRADE: Downgrade detected]"]),
            runner.RunResult(code=0, lines=["Success"]),
        ])
        self.assertTrue(ok)
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual(commands, [
            ["adb", "install", "-r", "app-debug.apk"],
            ["adb", "install", "-r", "-d", "app-debug.apk"],
        ])
        self.assertNotIn("uninstall", [arg for command in commands for arg in command])
        self.assertTrue(any("版本降级" in text for text in logger.texts("warn")))

    def test_version_downgrade_retry_failure_keeps_data(self):
        ok, run, logger = self._install_with_results([
            runner.RunResult(code=1, lines=["Failure [INSTALL_FAILED_VERSION_DOWNGRADE]"]),
            runner.RunResult(code=1, lines=["Failure [INSTALL_FAILED_VERSION_DOWNGRADE]"]),
        ])
        self.assertFalse(ok)
        self.assertEqual(run.call_count, 2)
        self.assertNotIn("uninstall", run.call_args.args[0])
        self.assertTrue(any("未卸载" in text for text in logger.texts("error")))
        self.assertTrue(any("手动卸载" in text for text in logger.texts("hint")))

    def test_signature_conflict_does_not_uninstall(self):
        ok, run, logger = self._install_with_results([
            runner.RunResult(code=1, lines=[
                "adb: failed to install app.apk: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: signatures do not match]",
            ]),
        ])
        self.assertFalse(ok)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args[0], ["adb", "install", "-r", "app-debug.apk"])
        self.assertTrue(any("未卸载" in text for text in logger.texts("error")))
        self.assertTrue(any("手动卸载" in text and "私有数据" in text for text in logger.texts("hint")))

    def test_failure_reason_line(self):
        output = "Performing Streamed Install\nadb: failed to install app.apk: Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]"
        self.assertIn("INSTALL_FAILED_INSUFFICIENT_STORAGE", adb._failure_reason(output))
        self.assertEqual(adb._failure_reason("Performing Streamed Install"), "")


class DeviceSelectionTest(unittest.TestCase):
    def test_multiple_devices_is_rejected(self):
        logger = FakeLogger()
        with patch.object(adb, "_list_device_states", return_value=[("serial-a", "device"), ("serial-b", "device")]):
            self.assertFalse(adb._ensure_device(Path("adb"), logger))
        self.assertTrue(any("多台设备" in text for text in logger.texts("error")))
        self.assertTrue(any("ANDROID_SERIAL" in text for text in logger.texts("hint")))

    def test_single_device_is_accepted(self):
        logger = FakeLogger()
        with patch.object(adb, "_list_device_states", return_value=[("serial-a", "device")]):
            self.assertEqual(adb._ensure_device(Path("adb"), logger), "serial-a")
        self.assertTrue(logger.texts("ok"))

    def test_online_plus_unauthorized_is_rejected_with_state_hint(self):
        logger = FakeLogger()
        entries = [("serial-a", "device"), ("serial-b", "unauthorized")]
        with patch.object(adb, "_list_device_states", return_value=entries):
            self.assertIsNone(adb._ensure_device(Path("adb"), logger))
        self.assertTrue(any("serial-b" in text and "unauthorized" in text for text in logger.texts("warn")))
        self.assertTrue(any("多台设备" in text for text in logger.texts("error")))

    def test_unauthorized_only_reports_state(self):
        logger = FakeLogger()
        with patch.object(adb, "_list_device_states", return_value=[("serial-a", "unauthorized")]):
            self.assertIsNone(adb._ensure_device(Path("adb"), logger))
        self.assertTrue(any("unauthorized" in text for text in logger.texts("warn")))
        self.assertTrue(any("授权" in text for text in logger.texts("hint")))

    def test_explicit_serial_selects_among_multiple(self):
        logger = FakeLogger()
        entries = [("serial-a", "device"), ("serial-b", "device")]
        with patch.object(adb, "_list_device_states", return_value=entries):
            self.assertEqual(adb._ensure_device(Path("adb"), logger, "serial-b"), "serial-b")
        self.assertTrue(any("serial-b" in text for text in logger.texts("ok")))

    def test_explicit_serial_not_connected_reports_devices(self):
        logger = FakeLogger()
        with patch.object(adb, "_list_device_states", return_value=[("serial-a", "device")]):
            self.assertIsNone(adb._ensure_device(Path("adb"), logger, "missing"))
        self.assertTrue(any("missing" in text for text in logger.texts("error")))
        self.assertTrue(any("serial-a" in text for text in logger.texts("error")))

    def test_explicit_serial_offline_rejected(self):
        logger = FakeLogger()
        with patch.object(adb, "_list_device_states", return_value=[("serial-a", "offline")]):
            self.assertIsNone(adb._ensure_device(Path("adb"), logger, "serial-a"))
        self.assertTrue(any("offline" in text for text in logger.texts("error")))


class SerialForwardingTest(unittest.TestCase):
    def _run(self, env_extra, actions, ensure_return="serial-a"):
        ctx = SimpleNamespace(
            adb_build=False,
            adb_install=actions.get("install", False),
            adb_clear=actions.get("clear", False),
            adb_monitor=actions.get("monitor", False),
            adb_winlog=False,
            adb_all=False,
            abi="arm64-v8a",
            sdk_dir=None,
            adb_path=None,
        )
        logger = FakeLogger()
        calls = []
        with patch.dict(os.environ, env_extra, clear=False), \
                patch.object(adb, "_resolve_adb", return_value=Path("adb")), \
                patch.object(adb, "_ensure_device", return_value=ensure_return), \
                patch.object(adb.runner, "run", side_effect=lambda cmd, **kw: calls.append(list(cmd)) or runner.RunResult(code=0, lines=[])):
            code = adb.run_adb(ctx, logger)
        return code, calls, logger

    def test_android_serial_is_forwarded_with_dash_s(self):
        with patch.dict(os.environ, {"ANDROID_SERIAL": "  serial-env  "}, clear=False):
            code, calls, _ = self._run({}, {"clear": True, "monitor": True}, ensure_return="serial-env")
        self.assertEqual(code, 0)
        self.assertTrue(calls)
        for cmd in calls:
            self.assertEqual(cmd[:3], ["adb", "-s", "serial-env"])

    def test_resolved_single_device_serial_is_forwarded(self):
        code, calls, _ = self._run({"ANDROID_SERIAL": ""}, {"clear": True})
        self.assertEqual(code, 0)
        self.assertEqual(calls, [["adb", "-s", "serial-a", "logcat", "-c"]])

    def test_requested_serial_prefers_ctx_then_env(self):
        ctx = SimpleNamespace(adb_serial="ctx-serial")
        with patch.dict(os.environ, {"ANDROID_SERIAL": " env-serial "}, clear=False):
            self.assertEqual(adb._requested_serial(ctx), "ctx-serial")
            self.assertEqual(adb._requested_serial(SimpleNamespace()), "env-serial")
        with patch.dict(os.environ, {"ANDROID_SERIAL": "   "}, clear=False):
            self.assertIsNone(adb._requested_serial(SimpleNamespace()))

    def test_install_forwards_serial(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "app-debug.apk"
            with zipfile.ZipFile(str(apk), "w") as zf:
                zf.writestr("lib/arm64-v8a/libudp2cal_protocol.so", b"so")
            ctx = SimpleNamespace(
                adb_build=False, adb_install=True, adb_clear=False,
                adb_monitor=False, adb_winlog=False, adb_all=False,
                abi="arm64-v8a", sdk_dir=None, adb_path=None, target="modern",
            )
            logger = FakeLogger()
            calls = []
            with patch.dict(os.environ, {"ANDROID_SERIAL": "serial-env"}, clear=False), \
                    patch.object(adb, "_resolve_adb", return_value=Path("adb")), \
                    patch.object(adb, "_ensure_device", return_value="serial-env"), \
                    patch.object(adb.androidmod, "find_apk", return_value=apk), \
                    patch.object(adb.runner, "run", side_effect=lambda cmd, **kw: calls.append(list(cmd)) or runner.RunResult(code=0, lines=[])):
                code = adb.run_adb(ctx, logger)
        self.assertEqual(code, 0)
        self.assertEqual(calls, [["adb", "-s", "serial-env", "install", "-r", str(apk)]])


class LogcatConfigTest(unittest.TestCase):
    def test_tags_cover_app_and_crash_tags(self):
        tokens = set(adb.LOGCAT_TAGS.split())
        for expected in (
            "MainActivity:V", "CaptureService:V", "UdpSender:V", "AudioPlayer:V",
            "DiscoveryManager:V", "WifiNetworkBinder:V", "OpusEncoder:V", "OpusDecoder:V",
            "ProtocolNative:V", "OpusNative:V", "OpusDecodeNative:V",
            "OpusJNI:V", "OpusDecodeJNI:V",
            "AndroidRuntime:E", "ActivityManager:W", "libc:F", "*:E",
        ):
            self.assertIn(expected, tokens)


class ApkAbiTest(unittest.TestCase):
    def test_lists_lib_abis(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "app.apk"
            with zipfile.ZipFile(str(apk), "w") as zf:
                zf.writestr("lib/arm64-v8a/liba.so", b"x")
                zf.writestr("lib/armeabi-v7a/liba.so", b"x")
                zf.writestr("AndroidManifest.xml", b"x")
            self.assertEqual(adb.apk_abis(apk), ["arm64-v8a", "armeabi-v7a"])

    def test_apk_without_native_libs_returns_empty(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "app.apk"
            with zipfile.ZipFile(str(apk), "w") as zf:
                zf.writestr("AndroidManifest.xml", b"x")
            self.assertEqual(adb.apk_abis(apk), [])

    def test_invalid_zip_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "app.apk"
            apk.write_bytes(b"not a zip")
            self.assertIsNone(adb.apk_abis(apk))

    def test_abi_mismatch_aborts_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "app-debug.apk"
            with zipfile.ZipFile(str(apk), "w") as zf:
                zf.writestr("lib/arm64-v8a/liba.so", b"x")
            ctx = SimpleNamespace(
                adb_build=False, adb_install=True, adb_clear=False,
                adb_monitor=False, adb_winlog=False, adb_all=False,
                abi="armeabi-v7a", sdk_dir=None, adb_path=None, target="modern",
            )
            logger = FakeLogger()
            with patch.object(adb, "_resolve_adb", return_value=Path("adb")), \
                    patch.object(adb, "_ensure_device", return_value="serial-a"), \
                    patch.object(adb.androidmod, "find_apk", return_value=apk), \
                    patch.object(adb.runner, "run") as run:
                code = adb.run_adb(ctx, logger)
        self.assertEqual(code, 1)
        run.assert_not_called()
        self.assertTrue(any("不匹配" in text for text in logger.texts("error")))
        self.assertTrue(any("--build" in text for text in logger.texts("hint")))


class AdbSdkResolutionTest(unittest.TestCase):
    def test_local_properties_sdk_is_used_when_detect_finds_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            project = root / "android"
            project.mkdir()
            sdk = root / "sdk"
            (sdk / "platforms").mkdir(parents=True)
            (sdk / "platform-tools").mkdir(parents=True)
            adb_exe = sdk / "platform-tools" / "adb.exe"
            adb_exe.write_bytes(b"adb")
            (project / "local.properties").write_text(
                "sdk.dir={}\n".format(deps._escape_property(str(sdk))), encoding="utf-8"
            )
            ctx = SimpleNamespace(sdk_dir=None, adb_path=None)
            logger = FakeLogger()
            with patch.dict(adb.config.ANDROID_TARGETS, {"modern": {"dir": project}}, clear=False), \
                    patch.object(adb.envmod, "detect_sdks", return_value=[]):
                resolved = adb._resolve_adb(ctx, logger)
        self.assertEqual(resolved, adb_exe)


class LogcatResultTest(unittest.TestCase):
    def test_failed_clear_returns_nonzero(self):
        ctx = SimpleNamespace(
            adb_build=False,
            adb_install=False,
            adb_clear=True,
            adb_monitor=False,
            adb_winlog=False,
            adb_all=False,
        )
        logger = FakeLogger()
        with patch.object(adb, "_resolve_adb", return_value=Path("adb")), \
                patch.object(adb, "_ensure_device", return_value="serial-a"), \
                patch.object(adb.runner, "run", return_value=runner.RunResult(code=1, lines=["error: device offline"])):
            code = adb.run_adb(ctx, logger)

        self.assertEqual(code, 1)
        self.assertNotIn("缓冲已清空", logger.texts("ok"))
        self.assertTrue(logger.texts("error"))


if __name__ == "__main__":
    unittest.main()


class AdbSerialCliTest(unittest.TestCase):
    def test_serial_option_is_parsed_and_forwarded_to_ctx(self):
        parser = build.build_parser()
        self.assertIsNone(parser.parse_args(["adb"]).serial)
        args = parser.parse_args(["adb", "--serial", " serial-x "])
        self.assertIs(args.func, build.cmd_adb)

        captured = {}

        def fake_run(ctx, logger):
            captured["ctx"] = ctx
            return 0

        logger = FakeLogger()
        with patch.object(build, "make_logger", return_value=logger), \
                patch.object(build.adbmod, "run_adb", side_effect=fake_run):
            code = build.cmd_adb(args)
        self.assertEqual(code, 0)
        self.assertEqual(captured["ctx"].adb_serial, " serial-x ")
        self.assertEqual(adb._requested_serial(captured["ctx"]), "serial-x")

    def test_serial_option_defaults_to_none(self):
        args = build.build_parser().parse_args(["adb", "--install"])
        captured = {}

        def fake_run(ctx, logger):
            captured["ctx"] = ctx
            return 0

        logger = FakeLogger()
        with patch.object(build, "make_logger", return_value=logger), \
                patch.object(build.adbmod, "run_adb", side_effect=fake_run):
            build.cmd_adb(args)
        self.assertIsNone(captured["ctx"].adb_serial)
