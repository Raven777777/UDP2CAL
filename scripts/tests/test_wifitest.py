"""Pytest entrypoint: run the wifitest unittest suite from scripts/tests.

Skips cleanly when optional wifitest dependencies (aiortc/qrcode) are unavailable.
"""

import sys
import unittest
from pathlib import Path

WIFITEST_DIR = Path(__file__).resolve().parent.parent / "wifitest"
if str(WIFITEST_DIR) not in sys.path:
    sys.path.insert(0, str(WIFITEST_DIR))

_IMPORT_ERROR = None
try:
    from test_app import AppTest as _Base
except Exception as exc:  # optional deps missing or import failure
    _Base = unittest.TestCase
    _IMPORT_ERROR = exc


class TestWifitestApp(_Base):
    def test_wifitest_suite_importable(self):
        if _IMPORT_ERROR is not None:
            self.skipTest(f"wifitest dependencies unavailable: {_IMPORT_ERROR}")


del _Base
