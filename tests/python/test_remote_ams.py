"""Failure modes of remote AMS transport. The tests never open a network connection."""

import base64
import hashlib
import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SOURCE = Path(__file__).resolve().parents[2] / "scripts/replay/remote_ams.py"
spec = importlib.util.spec_from_file_location("remote_ams", SOURCE)
replay = importlib.util.module_from_spec(spec)
spec.loader.exec_module(replay)


class RemoteAms(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.target = Path(tmp.name) / "ams7998_0001"
        self.data = b"\0" * 8 + (7998).to_bytes(4, "big") + b"\0" * (2048 - 12)
        self.digest = hashlib.sha256(self.data).hexdigest()
        self.meta = {
            "dbnum": 7998,
            "head": 206,
            "target": 205,
            "bytes": len(self.data),
            "sha256": self.digest,
            "source_sha256": "b" * 64,
        }

    def fetch(self, data=None, meta=None, *, expected=None, code=0, rust=205):
        def send(cmd, **kwargs):
            kwargs["stdout"].write(
                json.dumps(self.meta if meta is None else meta).encode() + b"\n"
            )
            kwargs["stdout"].write(self.data if data is None else data)
            return subprocess.CompletedProcess(cmd, code)

        with (
            mock.patch.object(replay.subprocess, "run", side_effect=send),
            mock.patch.object(
                replay.subprocess,
                "check_output",
                return_value=json.dumps({"latest_sesno": rust}),
            ),
        ):
            return replay.fetch(
                "sample", "config", 7998, 205, self.target, Path("fixture"), expected
            )

    def test_publication_never_replaces_a_concurrent_writer(self):
        verify = replay.verify

        def race(*args, **kwargs):
            verify(*args, **kwargs)
            self.target.write_bytes(b"other writer")

        with mock.patch.object(replay, "verify", side_effect=race):
            with self.assertRaises(FileExistsError):
                self.fetch()
        self.assertEqual(self.target.read_bytes(), b"other writer")
        self.assertEqual(list(self.target.parent.iterdir()), [self.target])

    def test_checked_payload_is_published_once(self):
        self.assertEqual(self.fetch(expected="b" * 64)["target"], 205)
        self.assertEqual(self.target.read_bytes(), self.data)
        self.assertEqual(self.target.stat().st_nlink, 1)
        with self.assertRaises(ValueError):
            self.fetch()
        self.assertEqual(self.target.read_bytes(), self.data)

    def test_ssh_failure_and_short_or_corrupt_stream_do_not_publish(self):
        for fields in [
            {"code": 1},
            {"data": self.data[:-1]},
            {"data": self.data + b"z"},
            {"data": b"x" + self.data[1:]},
            {"rust": 204},
            {"expected": "f" * 64},
        ]:
            with self.subTest(fields=list(fields)):
                with self.assertRaises((ValueError, RuntimeError)):
                    self.fetch(**fields)
                self.assertEqual(list(self.target.parent.iterdir()), [])

    def test_wrong_identity_or_invalid_session_cannot_be_published(self):
        for change in (
            {"dbnum": 1112},
            {"target": 206},
            {"head": 200},
            {"sha256": "a" * 64},
            {"source_sha256": "not-a-hash"},
            {"head": 205},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.fetch(meta=self.meta | change)
            self.assertFalse(self.target.exists())

    def test_malformed_header_with_matching_hash_is_rejected(self):
        data = b"\0" * 2048
        with self.assertRaises(ValueError):
            self.fetch(data, self.meta | {"sha256": hashlib.sha256(data).hexdigest()})
        self.assertFalse(self.target.exists())

    def test_alias_and_input_validation(self):
        for raw in ["-F", "x y", "host\\name", "x\n", "x;echo"]:
            with self.assertRaises(ValueError):
                replay.ssh_command(raw, "test")
        for number, seq in [(0, 2), (7998, 0.5), (7998, -1), (7998, 2**31)]:
            with self.assertRaises(ValueError):
                replay.remote_script("config", number, seq)
        path = "a b/配置'.toml"
        command = replay.ssh_command("sample", replay.remote_script(path, 7998, 205))
        self.assertIn("StrictHostKeyChecking=yes", command)
        self.assertIn("BatchMode=yes", command)
        script = base64.b64decode(command[-1].split()[-1]).decode("utf-16-le")
        self.assertNotIn(path, script)
        self.assertIn(base64.b64encode(path.encode()).decode(), script)

    def test_symlink_target_is_not_followed(self):
        self.target.symlink_to(self.target.with_name("other"))
        with self.assertRaises(ValueError):
            self.fetch()
        self.assertTrue(self.target.is_symlink())
        self.assertFalse(self.target.resolve().exists())

    def test_invalid_payload_metadata_is_rejected_before_inspection(self):
        for changes in (
            {"head": "206"},
            {"bytes": True},
            {"bytes": 0},
            {"source_sha256": None},
            {"target": 205.0},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.fetch(meta=self.meta | changes)
            self.assertFalse(self.target.exists())


class RemoteRunner(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        import sys

        spec = importlib.util.spec_from_file_location(
            "runner", SOURCE.with_name("run_remote_ams.py")
        )
        cls.runner = importlib.util.module_from_spec(spec)
        with mock.patch.dict(sys.modules, {"remote_ams": replay}):
            spec.loader.exec_module(cls.runner)

    def test_replay_rejects_missing_reused_or_lagging_receipts(self):
        import copy

        steps = [
            {
                "dbnum": d,
                "target": n,
                "file": n,
                "applied": n,
                "model": n,
                "task_id": str(i),
                "state": "succeeded",
            }
            for i, (d, n) in enumerate(
                [(1112, 721), (7998, 204), (7998, 205), (7998, 206)]
            )
        ]
        transfers = [
            {"dbnum": d, "target": n, "source_sha256": str(d)}
            for d, n in [
                (1112, 720),
                (7998, 203),
                (1112, 721),
                (7998, 204),
                (7998, 205),
                (7998, 206),
            ]
        ]
        data = {
            "passed": True,
            "restored": True,
            "group_override": False,
            "members": 1,
            "rooms": {"room_relate": 1},
            "steps": steps,
            "transfers": transfers,
        }
        self.runner.verify_result(data)
        for mutate in [
            lambda r: r.update(passed=False),
            lambda r: r.update(restored=False),
            lambda r: r.update(group_override=True),
            lambda r: r["steps"].pop(),
            lambda r: r["steps"][1].update(model=203),
            lambda r: r["steps"][1].update(task_id="0"),
            lambda r: r["transfers"][2].update(source_sha256="other"),
            lambda r: r["transfers"].pop(),
        ]:
            altered = copy.deepcopy(data)
            mutate(altered)
            with self.assertRaises(ValueError):
                self.runner.verify_result(altered)

    def test_only_a_marked_physical_tree_can_be_a_template(self):
        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp).resolve()
            shadow = base / "shadow"
            db = shadow / "AvevaMarineSample/ams000"
            db.mkdir(parents=True)
            out = base / "out"
            for n in (*self.runner.REMOTE_FILES, "amssys"):
                (db / n).write_bytes(b"input")
            with self.assertRaises(ValueError):
                self.runner.check_shadow(shadow, out)
            (shadow / ".increment-shadow").touch()
            self.assertEqual(len(self.runner.check_shadow(shadow, out)), 2)
            with self.assertRaises(ValueError):
                self.runner.check_shadow(shadow, shadow / "out")
            (db / "other").symlink_to(db / "amssys")
            with self.assertRaises(ValueError):
                self.runner.check_shadow(shadow, out)
