"""Gradle 调用路径与 --no-install-deps 行为。"""

import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import support
from udp2cal import android, env as envmod, runner

FakeLogger = support.FakeLogger


class FindApkTest(unittest.TestCase):
    def test_missing_build_type_returns_none(self):
        # 只有 Release APK 时，找 Debug 不应回退到任意最新 APK
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            release = project / "app" / "build" / "outputs" / "apk" / "release"
            release.mkdir(parents=True)
            (release / "app-release.apk").write_bytes(b"apk")
            self.assertIsNone(android.find_apk(project, "Debug"))

    def test_matching_build_type_is_found(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            debug = project / "app" / "build" / "outputs" / "apk" / "debug"
            debug.mkdir(parents=True)
            apk = debug / "app-debug.apk"
            apk.write_bytes(b"apk")
            self.assertEqual(android.find_apk(project, "Debug"), apk)


class AndroidBuildTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.project = self.root / "android"
        self.project.mkdir()
        (self.project / "gradlew.bat").write_text("@echo off\n", encoding="ascii")
        self.apk = self.root / "app-debug.apk"
        self.apk.write_bytes(b"apk")
        self.java = envmod.JavaInfo(self.root / "jdk", version="21", major=21)
        self.sdk = envmod.SdkInfo(self.root / "sdk", source="test")
        self.target = {"dir": self.project, "prefix": "udp2cal", "label": "test"}
        self.logger = FakeLogger()

    def tearDown(self):
        self._tmp.cleanup()

    def _build(self, install_deps, run_side_effect=None):
        calls = []
        rust_calls = []

        def fake_run(cmd, **kwargs):
            calls.append(list(cmd))
            if run_side_effect is not None:
                return run_side_effect(list(cmd), calls)
            return runner.RunResult(code=0, lines=[])

        def fake_target(rust, triple, logger, env=None):
            rust_calls.append((triple, env))
            return True

        ctx = SimpleNamespace(
            target="modern",
            abi="arm64-v8a",
            build_type="Debug",
            install_deps=install_deps,
            java_home=None,
            sdk_dir=None,
            proxy_mode="direct",
            mirror_mode="off",
        )
        with patch.dict(android.config.ANDROID_TARGETS, {"modern": self.target}), \
                patch.object(android.config, "ROOT", self.root), \
                patch.object(android, "preflight", return_value={"java": self.java, "sdk": self.sdk}), \
                patch.object(android.deps, "resolve_sdk", return_value=self.sdk), \
                patch.object(android.proxymod, "resolve", return_value=None), \
                patch.object(android.deps, "ensure_gradle_wrapper", return_value=True), \
                patch.object(android.deps, "ensure_local_properties", return_value=True), \
                patch.object(android.deps, "ensure_sdk_components", return_value=True), \
                patch.object(android.deps, "ensure_rust_target", side_effect=fake_target), \
                patch.object(
                    android.envmod,
                    "detect_rust",
                    return_value=envmod.RustInfo(self.root / "cargo", self.root / "rustc"),
                ), \
                patch.object(android.deps, "heal_daemon_registry"), \
                patch.object(android.deps, "heal_gradle_transforms", return_value=0), \
                patch.object(android, "_gradle_home", return_value=str(self.root / "gradle-home")), \
                patch.object(android, "_gradle_env", return_value={}), \
                patch.object(android.build_common, "success_box"), \
                patch.object(android, "find_apk", return_value=self.apk), \
                patch.object(android.runner, "run", side_effect=fake_run):
            code = android.build(ctx, self.logger)
        return code, calls, rust_calls

    def test_gradlew_is_invoked_by_absolute_path(self):
        code, calls, _ = self._build(install_deps=True)

        self.assertEqual(code, 0)
        self.assertEqual(len(calls), 1)
        gradlew = Path(calls[0][0])
        self.assertTrue(gradlew.is_absolute())
        self.assertEqual(gradlew, self.project / "gradlew.bat")

    def test_no_install_deps_skips_rust_target(self):
        code, _, rust_calls = self._build(install_deps=False)

        self.assertEqual(code, 0)
        self.assertEqual(rust_calls, [])

    def test_rust_target_install_receives_env(self):
        code, _, rust_calls = self._build(install_deps=True)

        self.assertEqual(code, 0)
        self.assertEqual(len(rust_calls), 1)
        self.assertIsNotNone(rust_calls[0][1])


class GradleCacheHealTest(unittest.TestCase):
    def _make_cache(self, root):
        transforms = Path(root) / "gradle-home" / "caches" / "9.9.4" / "transforms"
        transforms.mkdir(parents=True)
        return transforms

    def test_corrupt_entries_detected_and_removed(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            transforms = self._make_cache(tmp)
            good = transforms / "good"
            good.mkdir()
            (good / "metadata.bin").write_bytes(b"data")
            missing = transforms / "missing"
            missing.mkdir()
            (missing / "results.bin").write_bytes(b"data")
            empty = transforms / "empty"
            empty.mkdir()
            (empty / "metadata.bin").write_bytes(b"")

            corrupt = set(deps.corrupt_transform_entries(Path(tmp) / "gradle-home", min_age_s=0))
            self.assertEqual(corrupt, {missing, empty})

            removed = deps.heal_gradle_transforms(
                Path(tmp) / "gradle-home", FakeLogger(), min_age_s=0
            )
            self.assertEqual(removed, 2)
            self.assertTrue(good.is_dir())
            self.assertFalse(missing.exists())
            self.assertFalse(empty.exists())

    def test_fresh_entry_skipped_by_prepass(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            transforms = self._make_cache(tmp)
            fresh = transforms / "fresh"
            fresh.mkdir()
            removed = deps.heal_gradle_transforms(Path(tmp) / "gradle-home", FakeLogger())
            self.assertEqual(removed, 0)
            self.assertTrue(fresh.is_dir())

    def test_internal_state_directory_is_not_treated_as_corrupt(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            transforms = self._make_cache(tmp)
            internal = transforms / ".internal"
            locks = internal / "locks"
            locks.mkdir(parents=True)
            lock_file = locks / "abc.lock"
            lock_file.write_bytes(b"\0")

            corrupt = deps.corrupt_transform_entries(Path(tmp) / "gradle-home", min_age_s=0)
            self.assertEqual(corrupt, [])
            removed = deps.heal_gradle_transforms(Path(tmp) / "gradle-home", FakeLogger(), min_age_s=0)
            self.assertEqual(removed, 0)
            self.assertTrue(internal.is_dir())
            self.assertTrue(lock_file.exists())

    def test_hash_named_corrupt_entries_still_detected(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            transforms = self._make_cache(tmp)
            missing_meta = transforms / ("a" * 32)
            missing_meta.mkdir()
            (missing_meta / "results.bin").write_bytes(b"data")
            empty_meta = transforms / ("b" * 32)
            empty_meta.mkdir()
            (empty_meta / "metadata.bin").write_bytes(b"")
            good = transforms / ("c" * 32)
            good.mkdir()
            (good / "metadata.bin").write_bytes(b"index")
            unrelated = transforms / "not-a-transform"
            unrelated.mkdir()
            hidden_entry = transforms / (".d" * 16)
            hidden_entry.mkdir()

            corrupt = set(deps.corrupt_transform_entries(Path(tmp) / "gradle-home", min_age_s=0))
            self.assertEqual(corrupt, {missing_meta, empty_meta})
            removed = deps.heal_gradle_transforms(Path(tmp) / "gradle-home", FakeLogger(), min_age_s=0)
            self.assertEqual(removed, 2)
            self.assertFalse(missing_meta.exists())
            self.assertFalse(empty_meta.exists())
            self.assertTrue(good.is_dir())
            self.assertTrue(unrelated.is_dir())
            self.assertTrue(hidden_entry.is_dir())

    def test_metadata_failure_entries_limited_to_transform_cache(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            transforms = self._make_cache(tmp)
            entry = transforms / "deadbeef"
            entry.mkdir()
            outside = Path(tmp) / "elsewhere" / "abc"
            outside.mkdir(parents=True)
            result = runner.RunResult(
                code=1,
                lines=[
                    "> Could not read workspace metadata from {}\\metadata.bin".format(entry),
                    "Could not read workspace metadata from {}\\metadata.bin".format(outside),
                ],
            )
            found = deps.metadata_failure_entries(result, Path(tmp) / "gradle-home")
            self.assertEqual(found, [entry])


class GradleRetryTest(unittest.TestCase):
    def test_metadata_failure_retries_after_cleanup(self):
        from udp2cal import android as android_mod, deps as depsmod

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "gradle-home"
            transforms = home / "caches" / "9.9.4" / "transforms"
            transforms.mkdir(parents=True)
            project = root / "android"
            project.mkdir()
            (project / "gradlew.bat").write_text("@echo off\n", encoding="ascii")

            calls = []

            def fake_run(cmd, **kwargs):
                calls.append(list(cmd))
                if len(calls) == 1:
                    entry = transforms / "deadbeef"
                    entry.mkdir()
                    return runner.RunResult(
                        code=1,
                        lines=["Could not read workspace metadata from {}\\metadata.bin".format(entry)],
                    )
                return runner.RunResult(code=0, lines=[])

            logger = FakeLogger()
            with patch.object(android_mod.deps, "heal_daemon_registry"), \
                    patch.object(android_mod.deps, "heal_gradle_transforms", return_value=0), \
                    patch.object(android_mod.deps, "metadata_failure_entries", wraps=depsmod.metadata_failure_entries), \
                    patch.object(android_mod, "_gradle_home", return_value=str(home)), \
                    patch.object(android_mod, "_gradle_env", return_value={}), \
                    patch.object(android_mod, "preflight", return_value={"java": envmod.JavaInfo(root / "jdk"), "sdk": envmod.SdkInfo(root / "sdk")}), \
                    patch.object(android_mod.deps, "resolve_sdk", return_value=envmod.SdkInfo(root / "sdk")), \
                    patch.object(android_mod.proxymod, "resolve", return_value=None), \
                    patch.object(android_mod.deps, "ensure_gradle_wrapper", return_value=True), \
                    patch.object(android_mod.deps, "ensure_local_properties", return_value=True), \
                    patch.object(android_mod.deps, "ensure_sdk_components", return_value=True), \
                    patch.object(android_mod.deps, "ensure_rust_target", return_value=True), \
                    patch.object(android_mod.envmod, "detect_rust", return_value=envmod.RustInfo(root / "cargo", root / "rustc")), \
                    patch.object(android_mod, "find_apk", return_value=root / "app-debug.apk"), \
                    patch.object(android_mod.shutil, "copy2", side_effect=lambda src, dst: Path(dst).write_bytes(b"apk")), \
                    patch.object(android_mod.build_common, "success_box"), \
                    patch.dict(android_mod.config.ANDROID_TARGETS, {"modern": {"dir": project, "prefix": "udp2cal", "label": "test"}}), \
                    patch.object(android_mod.config, "ROOT", root), \
                    patch.object(android_mod.runner, "run", side_effect=fake_run):
                (root / "app-debug.apk").write_bytes(b"apk")
                ctx = SimpleNamespace(
                    target="modern", abi="arm64-v8a", build_type="Debug",
                    install_deps=False, java_home=None, sdk_dir=None,
                    proxy_mode="direct", mirror_mode="off",
                )
                code = android_mod.build(ctx, logger)

            self.assertEqual(code, 0)
            # 第一次失败 + --stop + 重试
            self.assertEqual(len(calls), 3)
            self.assertEqual(calls[1][1], "--stop")
            self.assertFalse((transforms / "deadbeef").exists())


class WrapperCheckTest(unittest.TestCase):
    def test_missing_gradlew_bat_is_incomplete(self):
        from udp2cal import deps

        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            wrapper = project / "gradle" / "wrapper"
            wrapper.mkdir(parents=True)
            (wrapper / "gradle-wrapper.jar").write_bytes(b"jar")
            (wrapper / "gradle-wrapper.properties").write_text("distributionUrl=x", encoding="ascii")
            self.assertFalse(deps.wrapper_ready(project))
            (project / "gradlew.bat").write_text("@echo off\n", encoding="ascii")
            self.assertTrue(deps.wrapper_ready(project))


if __name__ == "__main__":
    unittest.main()
