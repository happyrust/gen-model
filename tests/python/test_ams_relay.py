"""AMS 双站回放的拒收和任务归属条件，无需网络、E3D 或构建产物。"""

import hashlib
import io
import os
import sys
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

REPLAY = Path(__file__).resolve().parents[2] / "scripts/replay"
with mock.patch.object(sys, "path", [str(REPLAY), *sys.path]):
    import run_ams_relay as relay


class Captures(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name).resolve()
        self.entries = []
        for seq in range(206, 210):
            self.add(seq)

    def add(self, seq, db=7998, offset=None):
        data = bytearray(4096)
        data[8:12] = db.to_bytes(4, "big")
        data[40:44] = (1).to_bytes(4, "big")
        data[2060:2064] = seq.to_bytes(4, "big")
        if offset:
            data[offset] ^= 1
        name = f"step-{len(self.entries)}.db"
        (self.folder / name).write_bytes(data)
        self.entries.append(
            {"file": name, "session": seq, "sha256": hashlib.sha256(data).hexdigest()}
        )

    def check(self):
        return relay.validate_files(self.folder, self.entries)

    def test_login_then_advance(self):
        self.add(209, offset=383)
        self.add(210)
        steps = self.check()
        self.assertEqual([s["session"] for s in steps], [206, 207, 208, 209, 209, 210])
        self.assertNotEqual(steps[3]["blake"], steps[4]["blake"])

    def test_same_session_rejects_identical_or_other_changes(self):
        for offset in (None, 382, 384, 4095):
            with self.subTest(offset=offset):
                self.add(209, offset=offset)
                with self.assertRaisesRegex(ValueError, "同会话"):
                    self.check()
                self.entries.pop()

    def test_wrong_database_and_session(self):
        self.add(210, db=7997)
        with self.assertRaisesRegex(ValueError, "库号"):
            self.check()
        self.entries.pop()
        self.entries[-1]["session"] = 210
        with self.assertRaisesRegex(ValueError, "会话"):
            self.check()

    def test_backward_and_gap(self):
        for seq in (208, 211):
            with self.subTest(seq=seq):
                self.add(seq)
                with self.assertRaisesRegex(ValueError, "倒退或跳号"):
                    self.check()
                self.entries.pop()

    def test_modified_bytes(self):
        path = self.folder / self.entries[1]["file"]
        path.write_bytes(bytes(4096))
        with self.assertRaisesRegex(ValueError, "哈希"):
            self.check()

    def test_path_and_link_rejected(self):
        name = self.entries[0]["file"]
        self.entries[0]["file"] = "../" + name
        with self.assertRaisesRegex(ValueError, "文件名"):
            self.check()
        self.entries[0]["file"] = name
        file = self.folder / name
        copy = self.folder / "original"
        file.rename(copy)
        file.symlink_to(copy)
        with self.assertRaisesRegex(ValueError, "独立"):
            self.check()
        file.unlink()
        os.link(copy, file)
        with self.assertRaisesRegex(ValueError, "独立"):
            self.check()


class Receipts(unittest.TestCase):
    def setUp(self):
        self.site = relay.Site(Path("work"), "receiver", "group", 0, 0)
        self.site.tasks = mock.Mock(
            return_value={"old": {"state": "succeeded"}, "new": {"state": "succeeded"}}
        )
        self.site.water = mock.Mock(return_value=[209] * 3)
        self.detail = {
            "start_sesno": 209,
            "end_sesno": 209,
            "detail": {"intent": "apply_window"},
            "result": {
                "model_verdict": "in_sync",
                "geometry_completed": True,
                "room_pending": False,
            },
        }
        self.site.api = mock.Mock(return_value=self.detail)

    def test_only_new_successful_window(self):
        self.assertEqual(self.site.settled(209, {"old"})["id"], "new")
        self.assertIsNone(self.site.settled(209, {"old", "new"}))
        self.site.water.return_value = [209, 209, 208]
        self.assertIsNone(self.site.settled(209, {"old"}))

    def test_wrong_window_or_partial_model(self):
        self.detail["detail"]["intent"] = "reinitialize"
        with self.assertRaisesRegex(ValueError, "窗口"):
            self.site.settled(209, {"old"})
        self.detail["detail"]["intent"] = "apply_window"
        self.detail["result"]["room_pending"] = True
        with self.assertRaisesRegex(ValueError, "房间"):
            self.site.settled(209, {"old"})

    def test_duplicated_task(self):
        with self.assertRaisesRegex(ValueError, "重复摄入"):
            self.site.settled(209, {"unrelated"})

    def test_wrong_task_link_is_rejected(self):
        proof = {
            "increment": {
                "state": "done",
                "task_id": "old",
                "start_sesno": 209,
                "end_sesno": 209,
            },
            "water": {"caught_up": True, "file": 209, "applied": 209, "model": 209},
        }
        self.site.receipt = mock.Mock(return_value=proof)
        step = {"session": 209, "blake": "sample"}
        with self.assertRaisesRegex(ValueError, "不匹配"):
            relay.matched(self.site, step, {"id": "new"})
        proof["increment"]["task_id"] = "new"
        self.assertEqual(relay.matched(self.site, step, {"id": "new"}), proof)
        proof["water"]["model"] = 208
        with self.assertRaisesRegex(ValueError, "不匹配"):
            relay.matched(self.site, step, {"id": "new"})

    def test_duplicate_landing(self):
        row = {
            "id": "one",
            "group_id": "group",
            "dbnum": 7998,
            "declared_sesno": 209,
            "declared_hash": "test",
            "state": "done",
            "msg_id": "m",
        }
        landed = {
            "inbox_id": "one",
            "from": "source",
            "outcome": "landed",
            "increment": None,
            "water": {},
        }
        self.site.api.side_effect = [{"items": [row]}, {"landed": [landed, landed]}]
        with self.assertRaisesRegex(ValueError, "重复落盘"):
            self.site.receipt(209, "test", "landed")

    def test_guard_rejects_changed_member(self):
        self.site.member = "a"
        self.site.api.return_value = {
            "write_guard": {"member": "b", "project_code": "AMS"}
        }
        with self.assertRaisesRegex(ValueError, "身份"):
            self.site.manage("stop")
        self.site.api.assert_called_once_with("collab/config")

    def test_absent_model_does_not_mask_different_http_errors(self):
        site = relay.Site(Path("work"), "receiver", "group", 0, 0)
        for code, message, absent in [
            (400, "索引里没有它", True),
            (400, "其他错误", False),
            (401, "索引里没有它", False),
        ]:
            with self.subTest(code=code, message=message):
                site.opener.open = mock.Mock(
                    side_effect=urllib.error.HTTPError(
                        site.url, code, "error", {}, io.BytesIO(message.encode())
                    )
                )
                if absent:
                    self.assertEqual(
                        site.api("model/records", {}, deleted_root=True)["items"], []
                    )
                else:
                    with self.assertRaisesRegex(ValueError, f"HTTP {code}"):
                        site.api("model/records", {}, deleted_root=True)


if __name__ == "__main__":
    unittest.main()
