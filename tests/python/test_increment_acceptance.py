import importlib.util
from pathlib import Path
import json
import unittest
import contextlib
import io
import tempfile
from types import SimpleNamespace
from unittest import mock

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

    def test_site_plan_and_local_plan_cover_the_same_six_cases(self):
        names = set(matrix.LOCAL_CASES)
        self.assertEqual(matrix.write_plan(names), matrix.local_plan(names, {matrix.LOCAL_SERVER}))
        with self.assertRaises(ValueError):
            matrix.write_plan(names - {"replay_db8000_two_delete"})

    def test_real_authorization_rejects_unmarked_local_or_denied_runs(self):
        name = "replay_ams8000_equi_fail_inject"
        valid = "SITE_PREFLIGHT_OK case=ams8000-equi-fail-inject scopes=2"
        self.assertTrue(matrix.site_confirmed(name, valid))
        for bad in ("", valid.replace("=2", "=0"), valid.replace("8000", "7997"),
                    valid + "\nSITE_LOCAL_REPLAY_ACTIVE",
                    valid + "\n受控接口 model/generate 返回 401",
                    valid + "\n受控接口 pbs/rebuild 返回 403",
                    valid + "\nSITE 预检返回 503"):
            with self.subTest(output=bad):
                self.assertFalse(matrix.site_confirmed(name, bad))

    def test_only_rotating_file_and_server_configuration_reach_replay(self):
        supplied = {key: "unused" for key in (
            "AIOS_REPLAY_RS_SERVER", "AIOS_REPLAY_ACCESS_TOKEN_FILE",
            "PLANT_FORWARD_PROXY_SECRET", "AIOS_REPLAY_SITE_PREFLIGHT",
            "PLANT_SITE_TICKET_SECRET", "AIOS_REPLAY_LOCAL_WRITES",
        )}
        self.assertEqual(matrix.replay_env(supplied, False), {"PLANT_SITE_TICKET_SECRET": "unused"})
        self.assertNotIn("PLANT_SITE_TICKET_SECRET", matrix.replay_env(supplied, True))

    def test_failed_site_preflight_stops_before_a_second_replay(self):
        plan = matrix.write_plan(set(matrix.LOCAL_CASES))
        session = mock.Mock()
        def simulate(*args, **kwargs):
            kwargs["stdout"].write("受控接口 site-access/check 返回 403".encode())
            return SimpleNamespace(returncode=101)

        with tempfile.TemporaryDirectory() as root, mock.patch.object(
            matrix.subprocess, "run", side_effect=simulate
        ) as launch, mock.patch.object(
            matrix.shutil, "disk_usage", return_value=SimpleNamespace(free=10 * 1024**3)
        ), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            output = Path(root)
            code = matrix.run_plan(plan, {}, output, output, output, "replay", {}, False, session)
            row = json.loads((output / "results.jsonl").read_text(encoding="utf8"))
            self.assertEqual(code, 1)
            self.assertEqual(launch.call_count, 1)
            self.assertFalse(row["ok"])
            self.assertEqual(row["authorization"], "site_verification_failed")

    def test_authenticated_runner_exchanges_before_replay_and_removes_ticket(self):
        from http.client import HTTPSConnection
        from urllib.parse import urlunsplit
        import os
        import subprocess
        with tempfile.TemporaryDirectory() as storage:
            private = Path(storage)
            access = private / "access"
            access.write_text("opaque-login", encoding="ascii")
            access.chmod(0o600)
            supplied = {
                "AIOS_REPLAY_RS_SERVER": urlunsplit(("https", "issuer.invalid", "", "", "")),
                "AIOS_REPLAY_ACCESS_TOKEN_FILE": str(access),
                "PLANT_SITE_TICKET_SECRET": "测" * 11,
                "TMPDIR": str(private),
            }
            child = matrix.replay_env(supplied, False)
            child["AIOS_REPLAY_SITE_PREFLIGHT"] = "1"
            with mock.patch.dict(os.environ, supplied), mock.patch.object(
                HTTPSConnection, "request"
            ) as post, mock.patch.object(HTTPSConnection, "getresponse") as response:
                response.return_value.status = 200
                response.return_value.read.return_value = json.dumps(
                    {"ticket": "opaque-model", "expires_in": 60}
                ).encode()
                with matrix.site_session(True, child) as session:
                    ticket = Path(child["AIOS_REPLAY_TICKET_FILE"])
                    self.assertEqual(ticket.read_text(encoding="ascii"), "opaque-model")
                    self.assertNotIn("AIOS_REPLAY_ACCESS_TOKEN_FILE", child)
                    self.assertNotIn("AIOS_REPLAY_RS_SERVER", child)
                    post.assert_called_once()
                    session.check()
                    def reject(*args, **kwargs):
                        self.assertEqual(kwargs["env"]["AIOS_REPLAY_TICKET_FILE"], str(ticket))
                        kwargs["stdout"].write("受控接口 site-access/check 返回 401".encode())
                        return subprocess.CompletedProcess(args, 101)

                    with mock.patch.object(matrix.subprocess, "run", side_effect=reject) as launch, \
                            mock.patch.object(matrix.shutil, "disk_usage",
                                              return_value=SimpleNamespace(free=10 * 1024**3)), \
                            contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                        result = matrix.run_plan(matrix.write_plan(set(matrix.LOCAL_CASES)),
                                                 {}, private, private, private, "replay", child, False, session)
                        self.assertEqual(result, 1)
                        self.assertEqual(launch.call_count, 1)
                self.assertNotIn("AIOS_REPLAY_TICKET_FILE", child)
                self.assertFalse(ticket.parent.exists())
                self.assertEqual(access.read_text(encoding="ascii"), "opaque-login")
                self.assertNotIn("opaque-", (private / "results.jsonl").read_text(encoding="utf8"))

    def test_failed_renewal_cannot_be_recorded_as_a_pass(self):
        name = matrix.LOCAL_CASES[0]
        session = mock.Mock()
        session.check.side_effect = [None, RuntimeError("renewal stopped")]
        def simulated_success(*args, **kwargs):
            kwargs["stdout"].write((
                "SITE_PREFLIGHT_OK case=ams8000-equi-data-fail-park scopes=1\n"
                "replay-init →\ntest result: ok. 1 passed; 0 failed;\n"
            ).encode())
            return SimpleNamespace(returncode=0)
        with tempfile.TemporaryDirectory() as storage, mock.patch.object(
            matrix.subprocess, "run", side_effect=simulated_success
        ) as launch, mock.patch.object(
            matrix.shutil, "disk_usage", return_value=SimpleNamespace(free=10 * 1024**3)
        ):
            output = Path(storage)
            with self.assertRaisesRegex(RuntimeError, "renewal stopped"):
                matrix.run_plan([(name, 1)], {}, output, output, output, "replay", {}, False, session)
            self.assertEqual(launch.call_count, 1)
            self.assertFalse((output / "results.jsonl").exists())
