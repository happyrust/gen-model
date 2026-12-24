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

    def test_local_replay_is_explicit_and_drops_real_credentials(self):
        supplied = {"AIOS_REPLAY_TICKET_FILE": "path", "PLANT_SITE_TICKET_SECRET": "unused",
                    "AIOS_REPLAY_LOCAL_WRITES": "1", "AIOS_TEST_FAIL_ROOTS": "unexpected"}
        normal = matrix.replay_env(supplied, False)
        self.assertEqual(normal["AIOS_REPLAY_TICKET_FILE"], "path")
        self.assertIn("PLANT_SITE_TICKET_SECRET", normal)
        self.assertNotIn("AIOS_REPLAY_LOCAL_WRITES", normal)
        local = matrix.replay_env(supplied, True)
        self.assertEqual(local["AIOS_REPLAY_LOCAL_WRITES"], "1")
        self.assertNotIn("AIOS_REPLAY_TICKET_FILE", local)
        self.assertNotIn("PLANT_SITE_TICKET_SECRET", local)
        self.assertNotIn("AIOS_TEST_FAIL_ROOTS", local)

    def test_local_writes_require_the_test_server_and_all_six_cases(self):
        cases = set(matrix.LOCAL_CASES)
        server = {"replay_server::serve"}
        plan = matrix.local_plan(cases | {matrix.EXTRA}, server)
        self.assertEqual(len(set(plan)), 6)
        self.assertNotIn(matrix.EXTRA, {name for name, _ in plan})
        with self.assertRaises(ValueError):
            matrix.local_plan(cases, set())
        with self.assertRaises(ValueError):
            matrix.local_plan(cases - {"replay_db8000_two_delete"}, server)
