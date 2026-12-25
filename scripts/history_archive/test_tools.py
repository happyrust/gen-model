import hashlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import stage_runtime


class StageRuntimeTests(unittest.TestCase):
    def test_stages_once_and_rejects_corruption(self):
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            source = d / "source"
            source.mkdir()
            wanted = {}
            for key in ("library", "extension"):
                (source / key).write_bytes(key.encode())
                wanted[key] = hashlib.sha256(key.encode()).hexdigest()
            with patch.dict(stage_runtime.PLATFORMS, {"test": wanted}):
                stage_runtime.stage(source, d / "bin", "test")
                stage_runtime.stage(source, d / "bin", "test")
                (source / "library").write_bytes(b"broken")
                with self.assertRaises(ValueError):
                    stage_runtime.stage(source, d / "bin", "test")
                self.assertEqual((d / "bin/duckdb/library").read_bytes(), b"library")

    def test_missing_input_preserves_destination(self):
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            with self.assertRaises(ValueError):
                stage_runtime.stage(d, d / "bin", "linux-x64")
            self.assertFalse((d / "bin").exists())


if __name__ == "__main__":
    unittest.main()
