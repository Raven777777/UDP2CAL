"""共享 libopus 源码树：SHA256 校验、本地补丁与自动准备流程。"""

import hashlib
import io
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import support
from udp2cal import config, opus

FakeLogger = support.FakeLogger


def _write_tree(root: Path, version: str = opus.OPUS_VERSION, patched: bool = True) -> Path:
    (root / "dnn" / "arm").mkdir(parents=True, exist_ok=True)
    (root / "CMakeLists.txt").write_text("cmake\n", encoding="utf-8")
    (root / "package_version").write_text('PACKAGE_VERSION="{}"\n'.format(version), encoding="utf-8")
    (root / opus._PATCH_REL).write_text(opus._PATCH_NEW if patched else opus._PATCH_OLD, encoding="utf-8")
    return root


def _write_archive(path: Path, patched: bool = False) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    root = "opus-{}".format(opus.OPUS_VERSION)
    files = {
        "{}/CMakeLists.txt".format(root): b"cmake\n",
        "{}/package_version".format(root): 'PACKAGE_VERSION="{}"\n'.format(opus.OPUS_VERSION).encode(),
        "{}/{}".format(root, opus._PATCH_REL): (opus._PATCH_NEW if patched else opus._PATCH_OLD).encode(),
    }
    with tarfile.open(str(path), "w:gz") as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return path


class OpusTreeTest(unittest.TestCase):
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

    def tearDown(self):
        for item in self._patches:
            item.stop()
        self._tmp.cleanup()

    def test_check_distinguishes_missing_ready_and_broken(self):
        logger = FakeLogger()
        self.assertIsNone(opus.check(logger))

        _write_tree(self.tree)
        self.assertTrue(opus.check(logger))

        _write_tree(self.tree, patched=False)
        self.assertFalse(opus.check(logger))

        _write_tree(self.tree, version="1.5.2")
        self.assertFalse(opus.check(logger))
        self.assertTrue(any("版本异常" in text for text in logger.texts("error")))

    def test_ensure_applies_patch_to_existing_tree_without_download(self):
        _write_tree(self.tree, patched=False)
        logger = FakeLogger()

        with patch.object(opus, "_download", side_effect=AssertionError("不应下载")):
            self.assertTrue(opus.ensure(logger))

        self.assertIn(opus._PATCH_NEW, (self.tree / opus._PATCH_REL).read_text(encoding="utf-8"))

    def test_ensure_extracts_cached_verified_archive(self):
        archive = _write_archive(config.OPUS_ARCHIVE_DIR / opus.TARBALL_NAME)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        logger = FakeLogger()

        with patch.object(opus, "TARBALL_SHA256", digest):
            self.assertTrue(opus.ensure(logger))

        self.assertTrue((self.tree / "CMakeLists.txt").exists())
        self.assertIn(opus._PATCH_NEW, (self.tree / opus._PATCH_REL).read_text(encoding="utf-8"))

    def test_corrupt_cache_is_discarded_and_never_trusted(self):
        archive = config.OPUS_ARCHIVE_DIR / opus.TARBALL_NAME
        archive.parent.mkdir(parents=True)
        archive.write_bytes(b"corrupt")
        logger = FakeLogger()

        with patch.object(opus, "_download", return_value=False):
            self.assertFalse(opus.ensure(logger))

        self.assertFalse(archive.exists())
        self.assertTrue(any("缓存校验失败" in text for text in logger.texts("warn")))

    def test_wrong_version_directory_is_not_touched(self):
        _write_tree(self.tree, version="1.5.2")
        marker = self.tree / "keep.txt"
        marker.write_text("user data", encoding="utf-8")
        logger = FakeLogger()

        self.assertFalse(opus.ensure(logger))
        self.assertTrue(marker.exists())

    def test_sha256sum_matches_hashlib(self):
        path = self.root / "blob.bin"
        path.write_bytes(b"x" * (1024 * 1024))
        self.assertEqual(opus.sha256sum(path), hashlib.sha256(path.read_bytes()).hexdigest())

    def test_download_reports_uncreatable_cache_directory(self):
        blocker = self.root / "not-a-directory"
        blocker.write_text("file", encoding="ascii")
        dest = blocker / "opus.tar.gz"
        logger = FakeLogger()

        self.assertFalse(opus._download(dest, logger, None))
        self.assertTrue(logger.texts("error"))
        self.assertFalse(list(self.root.rglob("*.part")))


if __name__ == "__main__":
    unittest.main()
