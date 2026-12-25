"""多语言资源一致性：中英文 key、占位符与语言索引。"""

import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RES = ROOT / "android" / "app" / "src" / "main" / "res"
PLACEHOLDER = re.compile(r"%(?:\d+\$)?[a-zA-Z]")


def _read(path: Path):
    root = ET.parse(path).getroot()
    strings = {e.get("name"): (e.text or "") for e in root.findall("string")}
    plurals = {
        e.get("name"): [item.text or "" for item in e.findall("item")]
        for e in root.findall("plurals")
    }
    return strings, plurals


def _placeholders(text: str):
    return sorted(PLACEHOLDER.findall(text))


class AndroidLocaleTest(unittest.TestCase):
    def setUp(self):
        root = ET.parse(RES / "values" / "arrays.xml").getroot()
        self.tags = [
            item.text.strip()
            for item in root.find("string-array").findall("item")
            if item.text and item.text.strip()
        ]
        self.locales = {}
        for tag in self.tags:
            folder = RES / "values" if tag == "en" else RES / "values-{}".format(tag)
            self.locales[tag] = _read(folder / "strings.xml")
        self.en_strings, self.en_plurals = self.locales["en"]

    def test_locales_have_same_keys(self):
        for tag in self.tags:
            strings, plurals = self.locales[tag]
            self.assertEqual(set(self.en_strings), set(strings), "{} strings key 不一致".format(tag))
            self.assertEqual(set(self.en_plurals), set(plurals), "{} plurals key 不一致".format(tag))

    def test_placeholders_match(self):
        for tag in self.tags:
            strings, plurals = self.locales[tag]
            for name in self.en_strings:
                self.assertEqual(
                    _placeholders(self.en_strings[name]),
                    _placeholders(strings[name]),
                    "{} 占位符不一致: {}".format(tag, name),
                )
            for name in self.en_plurals:
                expected = {p for text in self.en_plurals[name] for p in _placeholders(text)}
                actual = {p for text in plurals[name] for p in _placeholders(text)}
                self.assertEqual(
                    expected,
                    actual,
                    "{} 复数占位符不一致: {}".format(tag, name),
                )
                for item_text in plurals[name]:
                    self.assertLessEqual(
                        set(_placeholders(item_text)),
                        expected,
                        "{} 复数条目占位符超出默认语言: {}".format(tag, name),
                    )

    def test_language_tags_have_resources(self):
        self.assertIn("en", self.tags)
        self.assertIn("zh", self.tags)
        for tag in self.tags:
            folder = RES / "values" if tag == "en" else RES / "values-{}".format(tag)
            self.assertTrue(folder.is_dir(), "缺少资源目录: {}".format(folder))
            strings, _ = _read(folder / "strings.xml")
            self.assertIn("language_name", strings, "{} 缺少 language_name".format(tag))

    def test_no_undeclared_language_resource_directories(self):
        declared = {"values" if tag == "en" else "values-{}".format(tag) for tag in self.tags}
        language_dir = re.compile(r"^values-[a-z]{2}(?:-r[A-Z]{2})?$")
        for folder in RES.iterdir():
            if not folder.is_dir() or not (folder / "strings.xml").is_file():
                continue
            # 只检查语言目录（排除 values-night 等非语言配置目录）
            if language_dir.match(folder.name):
                self.assertIn(folder.name, declared, "未在 language_tags 声明的翻译目录: {}".format(folder.name))

    def test_language_name_is_native(self):
        self.assertEqual(self.en_strings["language_name"], "English")
        self.assertEqual(self.locales["zh"][0]["language_name"], "简体中文")
        self.assertEqual(self.locales["ja"][0]["language_name"], "日本語")


if __name__ == "__main__":
    unittest.main()
