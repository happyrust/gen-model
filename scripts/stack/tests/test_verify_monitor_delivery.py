"""Exercise both Windows variants with small, self-contained ZIPs."""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from verify_monitor_delivery import verify_delivery


COMMIT = "a" * 40


class MonitorDeliveryTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.zip = Path(temp.name) / "monitor.zip"
        self.files = {
            "bin/rs-server.exe": b"rs-server-commit=" + COMMIT.encode() + b"\0",
            "bin/aios-database.exe": b"backend",
            "bin/scripts/e3d/run_ams_c_entrymacro.bat": b"driver",
            "bin/scripts/e3d/launch_detached.ps1": b"launcher",
            "deploy-dash.exe": b"panel",
            "deploy-dash-agent.exe": b"agent",
            "web/index.html": b"ui",
            "web/pkg/rs-plant_bg.wasm": b"model",
            "rs-server/web/pkg/rs-plant_bg.wasm": b"model",
            "rs-server/assets/metadata/index.html": b"metadata",
            "stack.default.toml": b"[listen]\nloopback_only = false\n",
        }
        for entry in ("开始.cmd", "start.cmd", "start-dashboard.cmd"):
            self.files[entry] = b"stack-dashboard.ps1"
        self.server = dict(branch="hh-develop", commit=COMMIT, project_variant="hh")

    def write(self, tamper=None, *, variant=None, backend=None, runtime=None):
        files = {name: dict(path=name, bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
                 for name, body in self.files.items()}
        paths = {"rs-server": "bin/rs-server.exe", "backend": "bin/aios-database.exe",
                 "deploy-dash": "deploy-dash.exe", "deploy-agent": "deploy-dash-agent.exe",
                 "plant-ui": "web/index.html"}
        parts = {k: dict(files[v], id=k, version="1", dirty=False) for k, v in paths.items()}
        parts["rs-server"].update(self.server)
        if backend:
            parts["backend"].update(backend)
        agent = parts["deploy-agent"]
        manifest = dict(files=list(files.values()), totals={"files": len(files) + 1},
                        components=list(parts.values()), agent=agent)
        if variant is not None:
            manifest["project_variant"] = variant
        if runtime is not None:
            manifest["history_runtime"] = runtime
        raw = json.dumps(manifest).encode()
        with ZipFile(self.zip, "w") as z:
            for name, body in self.files.items():
                z.writestr(name, body if name != tamper else body + b"!")
            z.writestr("release.json", raw)
        self.zip.with_suffix(".release.json").write_bytes(raw)
        checksum = hashlib.sha256(self.zip.read_bytes()).hexdigest()
        self.zip.with_suffix(".zip.sha256").write_text(f"{checksum}  {self.zip.name}\n")

    def test_intact(self):
        self.write()
        self.assertEqual(verify_delivery(self.zip, COMMIT), len(self.files) + 1)

    def hd(self):
        self.server = dict(branch="develop", commit=COMMIT, variant="hd")
        self.files["bin/aios-database.exe"] = (
            b"aios-project-variant=hd\0aios-package-build=1.0.0/0123456789ab/false\0"
        )
        return dict(variant="hd", version="1.0.0", commit="0123456789ab")

    def test_history_requires_a_pinned_pair_even_if_manifest_is_rehashed(self):
        from unittest.mock import patch
        import verify_monitor_delivery as verify
        libs = {"duckdb.dll": b"test-library", "ducklake.duckdb_extension": b"test-extension"}
        pins = {name: hashlib.sha256(blob).hexdigest() for name, blob in libs.items()}
        backend = self.hd()
        def check(required=True):
            return verify_delivery(self.zip, COMMIT, variant="hd", require_history_runtime=required)
        self.write(variant="hd", backend=backend)
        with self.assertRaisesRegex(ValueError, "DuckLake"):
            check()
        with patch.dict(verify.PLATFORMS, {"windows-x64": pins}):
            meta = dict(schema_version=4, platform="windows-x64", version=verify.VERSION)
            for name, blob in libs.items():
                self.files["bin/duckdb/" + name] = blob
            self.write(variant="hd", backend=backend, runtime=meta)
            self.assertEqual(check(), len(self.files) + 1)
            for bad in (None, meta | {"version": "0"}, meta | {"platform": "linux-x64"},
                        meta | {"schema_version": 3}):
                self.write(variant="hd", backend=backend, runtime=bad)
                with self.assertRaisesRegex(ValueError, "DuckLake"):
                    check()
            for name in libs:
                path = "bin/duckdb/" + name
                saved = self.files.pop(path)
                self.write(variant="hd", backend=backend, runtime=meta)
                with self.assertRaisesRegex(ValueError, "DuckLake"):
                    check(False)
                self.files[path] = b"changed"
                self.write(variant="hd", backend=backend, runtime=meta)
                with self.assertRaisesRegex(ValueError, "DuckLake"):
                    check()
                self.files[path] = saved

    def test_hd_checks_both_binaries_and_the_requested_variant(self):
        self.write(variant="hd", backend=self.hd())
        self.assertEqual(verify_delivery(self.zip, COMMIT, variant="hd"), len(self.files) + 1)
        for wrong in ("hh", "unknown"):
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                verify_delivery(self.zip, COMMIT, variant=wrong)

    def test_hd_rejects_wrong_or_conflicting_identity(self):
        backend = self.hd()
        for changed in (dict(variant="hh"), dict(project_variant="hh"), dict(dirty=True),
                        dict(commit="123456789abc"), dict(version="1.0.1")):
            self.write(variant="hd", backend=backend | changed)
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                verify_delivery(self.zip, COMMIT, variant="hd")
        for changed in (dict(branch="hh-develop"), dict(variant="hh"), dict(project_variant="hh")):
            self.hd()
            self.server.update(changed)
            self.write(variant="hd", backend=backend)
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                verify_delivery(self.zip, COMMIT, variant="hd")

    def test_hd_rejects_relabelled_executables_even_after_rehash(self):
        backend = self.hd()
        for path, suffix in (("bin/aios-database.exe", b"aios-project-variant=hh\0"),
                             ("bin/rs-server.exe", b"/get_gy_bran_data_excel"),
                             ("bin/rs-server.exe", b"rs-server-commit=" + b"b" * 40 + b"\0")):
            saved = self.files[path]
            self.files[path] = saved + suffix
            self.write(variant="hd", backend=backend)
            with self.subTest(path=path), self.assertRaises(ValueError):
                verify_delivery(self.zip, COMMIT, variant="hd")
            self.files[path] = saved

    def test_incremental_launchers_are_mandatory_even_with_a_valid_manifest(self):
        for name in ("run_ams_c_entrymacro.bat", "launch_detached.ps1"):
            path = "bin/scripts/e3d/" + name
            original = self.files.pop(path)
            for missing in (True, False):
                if not missing:
                    self.files[path] = b""
                self.write()
                with self.assertRaisesRegex(ValueError, "RVM"):
                    verify_delivery(self.zip, COMMIT)
            self.files[path] = original

    def test_wrong_server_identity(self):
        for key, value in (("branch", "develop"), ("commit", "b" * 40),
                           ("project_variant", "hd"), ("dirty", True)):
            with self.subTest(key=key):
                old = self.server.copy()
                self.server[key] = value
                self.write()
                with self.assertRaises(ValueError):
                    verify_delivery(self.zip, COMMIT)
                self.server = old

    def test_wrong_embedded_marker(self):
        self.files["bin/rs-server.exe"] = b"rs-server-commit=" + COMMIT.encode() + b"-dirty\0"
        self.write()
        with self.assertRaises(ValueError):
            verify_delivery(self.zip, COMMIT)

    def test_bad_files(self):
        for path, data in (("开始.cmd", b"stack-dashboard.ps1 -LocalDefault"),
                           ("start.cmd", b"stack-dashboard.ps1 -NoAuth"),
                           ("stack.default.toml", b"[listen]\nloopback_only = true\n"),
                           ("web/pkg/rs-plant_bg.wasm", b"stale"),
                           ("run/state.json", b"runtime"), ("../outside", b"bad")):
            with self.subTest(path=path):
                old = self.files.copy()
                self.files[path] = data
                self.write()
                with self.assertRaises(ValueError):
                    verify_delivery(self.zip, COMMIT)
                self.files = old

    def test_file_tampering_and_sidecars(self):
        self.write(tamper="web/index.html")
        with self.assertRaises(ValueError):
            verify_delivery(self.zip, COMMIT)
        self.write()
        self.zip.with_suffix(".release.json").write_bytes(b"{}")
        with self.assertRaises(ValueError):
            verify_delivery(self.zip, COMMIT)
        self.write()
        self.zip.with_suffix(".zip.sha256").write_text("0" * 64 + "  monitor.zip")
        with self.assertRaises(ValueError):
            verify_delivery(self.zip, COMMIT)


if __name__ == "__main__":
    unittest.main()
