"""Opt-in acceptance for a private Windows AMS copy and extracted ZIP."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest


def isolated(path: Path, root: Path):
    path = path.absolute()
    if not path.is_relative_to(root) or path == root or path.resolve() != path:
        raise ValueError("require a separate non-linked path under TEMP")
    for part in (path, *path.parents):
        if part.is_symlink() or getattr(part, "is_junction", lambda: False)():
            raise ValueError("linked path: " + str(part))


@unittest.skipUnless(os.getenv("PILOT_TEST_PACKAGE"), "requires a private AMS copy and extracted pilot")
class PilotTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = Path(os.environ["TEMP"]).absolute()
        if os.name == "nt" and temp.drive.upper() not in ("D:", "E:"):
            raise ValueError("Windows TEMP must be on D or E")
        if not all(Path(os.environ[k]).samefile(temp) for k in ("TMP", "TMPDIR")):
            raise ValueError("inconsistent temporary directories")
        if not Path(tempfile.gettempdir()).samefile(temp) or temp.resolve() != temp:
            raise ValueError("unexpected temp location")
        cls.exe = Path(os.environ["PILOT_TEST_PACKAGE"]) / "bin" / "aios-database.exe"
        cls.wd = Path(os.environ["PILOT_TEST_PROJECT"])
        for item in (cls.exe, cls.wd, cls.wd / "DbOption.toml"):
            isolated(item, temp)
        import tomllib
        source = tomllib.loads((cls.wd / "DbOption.toml").read_text("utf-8-sig"))
        project = Path(source["project_path"])
        isolated(project, temp)
        if source["project_name"] != "AvevaMarineSample" or not project.is_dir():
            raise ValueError("only a private AMS source is allowed")

    def setUp(self):
        ctx = tempfile.TemporaryDirectory(prefix="archive-smoke-")
        self.addCleanup(ctx.cleanup)
        self.testdir = Path(ctx.name)
        self.archive = self.testdir / "中文 archive"
        self.env = os.environ.copy()
        for key in ["PLANT_UI_WEB_ROOT", "AIOS_DUCKDB_DIR"]:
            self.env.pop(key, None)
        self.env.update(PLANT_ASSET_ROOT=str(self.testdir / "assets"),
                        DB_OPTION_FILE=str(self.wd / "DbOption.toml"))
        (self.testdir / "assets" / "meshes").mkdir(parents=True)

    def invoke(self, *args, ok=True, **extra):
        result = subprocess.run([self.exe, *args], cwd=self.wd, env=self.env | extra,
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, timeout=360)
        msg = result.stdout.decode("utf8", errors="replace")
        self.assertEqual(result.returncode == 0, ok, msg[-1500:])
        return msg

    def verify(self, path):
        msg = self.invoke("history-verify", "--root", path)
        return json.loads(next(line for line in msg.splitlines() if line.startswith('{"ok":')))

    def test_prefix_restore_and_corruption(self):
        export = ["history-export", "--dbnum", "8000", "--root", self.archive]
        self.invoke(*export, "--through", "3")
        report = self.verify(self.archive)
        self.assertEqual(report["schema_version"], 4)
        self.assertEqual(report["generations"][0]["chain"], [1, 2, 3])
        self.invoke(*export, "--through", "3")
        self.assertEqual(report, self.verify(self.archive))
        msg = self.invoke(*export, "--through", "4", ok=False,
                          AIOS_HISTORY_MIN_FREE_MIB="1000000000")
        self.assertIn("保留量", msg)
        self.assertEqual(report, self.verify(self.archive))
        backup, restored = self.testdir / "backup", self.testdir / "restored"
        self.invoke("history-backup", "--root", self.archive, "--out", backup)
        self.assertEqual(report, self.verify(backup))
        self.invoke("history-restore", "--backup", backup, "--root", restored)
        self.assertEqual(report, self.verify(restored))
        self.invoke("history-restore", "--backup", backup, "--root", restored, ok=False)
        (backup / "complete").unlink()
        self.invoke("history-restore", "--backup", backup, "--root", self.testdir / "no", ok=False)
        mesh = next((restored / "meshes").glob("*.mesh"))
        mesh.write_bytes(b"broken")
        self.invoke("history-verify", "--root", restored, ok=False)
        self.assertEqual(report, self.verify(self.archive))

    def test_interrupted_export(self):
        export = ["history-export", "--dbnum", "8000", "--root", self.archive, "--through", "5"]
        log = self.testdir / "worker.log"
        with log.open("wb") as output:
            child = subprocess.Popen([self.exe, *export], cwd=self.wd, env=self.env,
                                     stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 180
                while child.poll() is None and time.monotonic() < deadline:
                    if b"published 2/5 " in log.read_bytes():
                        break
                    time.sleep(.05)
                self.assertIn(b"published 2/5 ", log.read_bytes())
                self.assertIsNone(child.poll())
                self.assertIn("已有写入进程", self.invoke(*export, ok=False))
                self.assertIsNone(child.poll())
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=15)
        msg = self.invoke(*export)
        self.assertIn("已完成 2", msg)
        self.assertEqual(self.verify(self.archive)["generations"][0]["chain"], [1, 2, 3, 4, 5])


if __name__ == "__main__":
    unittest.main()
