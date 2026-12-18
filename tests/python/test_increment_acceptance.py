import importlib.util
from pathlib import Path
import json
import unittest

root = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("incmatrix", root / "scripts/replay/increment_acceptance.py")
matrix = importlib.util.module_from_spec(spec)
spec.loader.exec_module(matrix)


class IncrementMatrix(unittest.TestCase):
    def test_complete_and_missing(self):
        names = {"replay_" + p.stem.replace("-", "_") for p in matrix.CASES.glob("*.json")}
        names.update(json.loads(matrix.MATRIX.read_text(encoding="utf8")))
        names.add(matrix.EXTRA)
        plan = matrix.matrix(names)
        self.assertGreaterEqual(len(plan), 75)
        self.assertEqual(len(set(plan)), len(plan))
        self.assertEqual({n for n, r in plan}, names)
        with self.assertRaises(ValueError):
            matrix.matrix(names - {matrix.EXTRA})

    def test_silent_skip_or_unrelated_success_does_not_count(self):
        result = "test result: ok. 1 passed; 0 failed;"
        ok = "replay-init →\n" + result
        self.assertFalse(matrix.passed("n", 0, result))
        self.assertFalse(matrix.passed("n", 0, "跳过用例\n" + ok))
        self.assertFalse(matrix.passed("n", 1, ok))
        self.assertTrue(matrix.passed("n", 0, ok))
        self.assertFalse(matrix.passed(matrix.EXTRA, 0, ok))
        self.assertTrue(matrix.passed(matrix.EXTRA, 0, "Meta 先完成\n" + result))
