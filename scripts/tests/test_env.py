"""JDK 选择：超出 Gradle 支持上限的版本必须直接拒绝。"""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import support
from udp2cal import env as envmod

FakeLogger = support.FakeLogger


def _java(major: int) -> envmod.JavaInfo:
    return envmod.JavaInfo(Path("jdk{}".format(major)), version=str(major), major=major)


def _make_java(root: Path, version: str) -> Path:
    (root / "bin").mkdir(parents=True, exist_ok=True)
    (root / "bin" / "java.exe").write_text("", encoding="ascii")
    (root / "release").write_text('JAVA_VERSION="{}"\n'.format(version), encoding="ascii")
    return root


class SelectJavaTest(unittest.TestCase):
    def test_jdk_above_max_is_rejected(self):
        for major in (28, 29):
            logger = FakeLogger()
            self.assertIsNone(envmod.select_java(logger, candidates=[_java(major)]))
            self.assertTrue(any("超出" in text for text in logger.texts("error")))

    def test_jdk_within_new_gradle_range_is_accepted(self):
        # Gradle 9.9.4 支持 JDK 17~27：25/27 不再被误拒
        for major in (21, 25, 27):
            self.assertEqual(
                envmod.select_java(FakeLogger(), candidates=[_java(major)]).major, major
            )

    def test_jdk_below_min_is_rejected(self):
        logger = FakeLogger()
        self.assertIsNone(envmod.select_java(logger, candidates=[_java(16)]))
        self.assertTrue(logger.texts("warn"))

    def test_supported_jdk_is_selected(self):
        self.assertEqual(envmod.select_java(FakeLogger(), candidates=[_java(21)]).major, 21)

    def test_relative_java_home_selects_matching_supported_jdk(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            jdk17 = _make_java(root / "jdk17", "17.0.9")
            jdk21 = _make_java(root / "jdk21", "21.0.1")
            candidates = [
                envmod.JavaInfo(jdk21, "21.0.1", 21),
                envmod.JavaInfo(jdk17, "17.0.9", 17),
            ]
            old_cwd = os.getcwd()
            os.chdir(str(root))
            try:
                with patch.dict(os.environ, {"JAVA_HOME": "jdk17"}):
                    chosen = envmod.select_java(FakeLogger(), candidates=candidates)
                self.assertEqual(chosen.major, 17)
                with patch.dict(os.environ, {"JAVA_HOME": str(jdk17)}):
                    chosen = envmod.select_java(FakeLogger(), candidates=candidates)
                self.assertEqual(chosen.major, 17)
                with patch.dict(os.environ, {"JAVA_HOME": str(jdk21) + os.sep}):
                    chosen = envmod.select_java(FakeLogger(), candidates=candidates)
                self.assertEqual(chosen.major, 21)
            finally:
                os.chdir(old_cwd)

    def test_explicit_preferred_wins_over_java_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            preferred = Path(tmp)
            (preferred / "bin").mkdir()
            (preferred / "bin" / "java.exe").write_text("")
            (preferred / "release").write_text('JAVA_VERSION="21.0.1"\n')
            env_java = _java(17)

            with patch.dict(os.environ, {"JAVA_HOME": str(env_java.home)}):
                chosen = envmod.select_java(
                    FakeLogger(), preferred=str(preferred), candidates=[env_java]
                )

        self.assertEqual(chosen.home, preferred)
        self.assertEqual(chosen.major, 21)


if __name__ == "__main__":
    unittest.main()
