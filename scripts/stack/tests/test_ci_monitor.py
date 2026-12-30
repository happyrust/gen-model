"""Fast offline release tests. Each test creates only synthetic files."""

import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

STACK = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(STACK / "ci"))
sys.path.insert(0, str(STACK))
from prepare_monitor import unpack_runtime, sha256, VC_DLLS
from pack_monitor import check_backend, factory_template, make_tools, verify_tools, TOOL_FILES
from publish_monitor import checked_files, verify_uploaded
from verify_monitor_delivery import verify_delivery, REQUIRED, RESOURCE_FILES

COMMIT = "a" * 40


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = self.root / "Plant-Monitor-v1-HD-win64.zip"

    def test_published_state_is_checked_independently(self):
        assets = [{"name": "monitor.zip.age", "digest": "sha256:" + COMMIT}]
        expected = {"monitor.zip.age": COMMIT}
        verify_uploaded(dict(isDraft=False, assets=assets), expected, draft=False)
        with self.assertRaises(ValueError):
            verify_uploaded(dict(isDraft=True, assets=assets), expected, draft=False)
        with self.assertRaises(ValueError):
            verify_uploaded(dict(isDraft=False, assets=[]), expected, draft=False)

    def test_runtime_rejects_wrong_checksum_before_extracting(self):
        self.package.write_bytes(b"invalid")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            unpack_runtime(self.package, self.root / "files")
        self.assertFalse((self.root / "files").exists())

    def test_remote_assets_must_match_and_still_be_draft(self):
        expected = {"monitor.zip": "a" * 64}
        asset = {"name": "monitor.zip", "digest": "sha256:" + "a" * 64}
        verify_uploaded(dict(isDraft=True, assets=[asset]), expected)
        for draft, assets in ((False, [asset]), (True, []), (True, [asset, asset]),
                              (True, [{**asset, "digest": "sha256:" + "b" * 64}])):
            with self.assertRaises(ValueError):
                verify_uploaded(dict(isDraft=draft, assets=assets), expected)

    def test_runtime_takes_no_old_apps_or_site_config(self):
        names = ["bin/surreal.exe", "bin/nginx/nginx.exe", "bin/nginx/conf/mime.types",
                 "redist/VC_redist.x64.exe", "bin/mosquitto/mosquitto.exe",
                 "bin/mosquitto/edl-v10", "bin/mosquitto/epl-v20", "bin/mosquitto/mosquitto_passwd.exe",
                 "bin/mosquitto/libssl.dll", *("bin/" + x for x in VC_DLLS)]
        with ZipFile(self.package, "w") as z:
            for name in names + ["bin/aios-database.exe", "bin/rs-server.exe", "stack.toml",
                                 "run/gui/agent.token", "bin/mosquitto/../old.dll", "www/index.html"]:
                z.writestr(name, b"x")
        dest = self.root / "files"
        with patch("prepare_monitor.RUNTIME_SHA256", sha256(self.package)):
            unpack_runtime(self.package, dest)
        self.assertEqual(set(names), {f.relative_to(dest).as_posix() for f in dest.rglob("*") if f.is_file()})

    def test_frontend_build_uses_its_own_commit(self):
        import build_monitor as build

        web = build.BASE / "plant3d-web"
        with (patch.object(build, "check_ui"), patch.object(build, "git", return_value=""),
              patch.object(build, "revision", side_effect=lambda repo: COMMIT if repo == web else "b" * 40),
              patch.object(build, "run") as run):
            build.build_web()
        self.assertEqual([c.kwargs.get("GIT_COMMIT_FULL") for c in run.call_args_list
                          if c.kwargs.get("cwd") == web and c.args[-1] == "build"], [COMMIT])

    def test_backend_build_identity(self):
        info = dict(product="aios-database", profile="release", git_dirty=False,
                    target="x86_64-pc-windows-msvc", build_id="x", git_commit=COMMIT[:12])
        check_backend(info, COMMIT)
        for key, value in (("profile", "debug"), ("git_dirty", True), ("build_id", "x.dirty"),
                           ("target", "linux"), ("git_commit", ""), ("git_commit", "b" * 12)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_backend({**info, key: value}, COMMIT)

    def test_factory_never_copies_site_settings(self):
        src, dest = self.root / "in.toml", self.root / "out.toml"
        data = 'project_name = ""\nv_port = 10\nv_user = "example"\nv_password = "example"\n'
        src.write_text(data + 'puhua_database_ip = "example"\n# example\n')
        factory_template(src, dest)
        self.assertNotIn("example", dest.read_text())
        self.assertIn('v_password = ""', dest.read_text())
        src.write_text(data + 'new_api_key = "example"\n')
        with self.assertRaisesRegex(ValueError, "new_api_key"):
            factory_template(src, dest)

    def make_zip(self, remove=None, change=None):
        files = dict.fromkeys([*TOOL_FILES, *REQUIRED.values(), "stack.cmd", "stack.example.toml",
                              "README.txt", "安装和测试说明.md", "停止.cmd", "状态.cmd", "stop.cmd",
                              "status.cmd", "deploy-dash.real.toml", "bin/nginx/conf/mime.types",
                              "bin/scripts/e3d/run_ams_c_entrymacro.bat", "bin/scripts/e3d/launch_detached.ps1",
                              "bin/mosquitto/mosquitto_passwd.exe", "bin/mosquitto/epl-v20",
                              "bin/mosquitto/edl-v10", "bin/mosquitto/libcrypto-3-x64.dll",
                              "bin/mosquitto/libssl-3-x64.dll", "resource/ssc_level.xlsx",
                              "resource/专业分类.xlsx", "web/assets/textures/viewport-placeholder.jpg",
                              "www/assets/index.js", "rs-server/assets/metadata/assets/index.js",
                              "rs-server/assets/metadata/index.html", *("bin/" + x for x in VC_DLLS),
                              *("rs-server/resource/" + x for x in RESOURCE_FILES)], b"x")
        for version in ("e3d210", "e3d31"):
            for name in ("manifest.json", "binaries/desvir.dat", "binaries/dicvir.dat", "binaries/attlib.dat"):
                files[f"schema/{version}/{name}"] = b"x"
        for prefix in ("", "rs-server/"):
            for suffix in ("web/pkg/rs-plant.js", "web/pkg/rs-plant-webgpu.js", "web/pkg/first-frame.js",
                           "web/pkg/rs-plant-webgl2.js", "web/pkg/rs-plant_bg.wasm", "web/pkg/rs-plant_bg.wasm.br",
                           "web/pkg/rs-plant-webgpu_bg.wasm", "web/pkg/rs-plant-webgpu_bg.wasm.br",
                           "web/virtual-hole/vendor/manifold.wasm", "resource/surreal/common.surql",
                           "resource/surreal/fn_query_room_code.surql"):
                files[prefix + suffix] = b"resource"
        files[REQUIRED["backend"]] = b"aios-project-variant=hd\0aios-package-build=1.0.0/" + COMMIT.encode() + b"/false\0"
        files["bin/rs-server.exe"] = b"rs-server-commit=" + COMMIT.encode() + b"\0"
        files["stack.default.toml"] = b"[listen]\nloopback_only = false\n"
        files["config/DbOption.factory.toml"] = b'v_user = "db"\nv_password = ""\n'
        files["www/version.json"] = json.dumps({"commit": COMMIT}).encode()
        for name in ("开始.cmd", "start.cmd", "start-dashboard.cmd"):
            files[name] = b"stack-dashboard.ps1"
        if remove:
            files.pop(remove)
        if change:
            files.update(change)
        items = {name: dict(path=name, bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
                 for name, body in files.items()}
        components = {key: dict(items[name], id=key, version="1", commit=COMMIT, dirty=False)
                      for key, name in REQUIRED.items() if name in files}
        components["rs-server"].update(branch="develop", project_variant="hd")
        components["backend"].update(project_variant="hd", version="1.0.0")
        manifest = dict(project_variant="hd", files=list(items.values()), totals=dict(files=len(items) + 1),
                        components=list(components.values()), agent=components["deploy-agent"])
        raw = json.dumps(manifest).encode()
        with ZipFile(self.package, "w") as z:
            z.writestr("release.json", raw)
            for name, body in files.items():
                z.writestr(name, body)
        self.package.with_suffix(".release.json").write_bytes(raw)
        self.package.with_suffix(".zip.sha256").write_text(f"{sha256(self.package)}  {self.package.name}\n")

    def test_full_contract_rejects_incomplete_but_consistently_hashed_zip(self):
        self.make_zip()
        self.assertGreater(verify_delivery(self.package, COMMIT, complete=True, variant="hd"), 60)
        for name in ("resource/surreal/fn_query_room_code.surql", "bin/surreal.exe", "bin/nginx/nginx.exe", "bin/mosquitto/mosquitto_passwd.exe",
                     "schema/e3d210/binaries/desvir.dat", "web/pkg/rs-plant-webgpu_bg.wasm.br",
                     "rs-server/assets/metadata/assets/index.js", "www/assets/index.js", "bin/msvcp140.dll",
                     "rs-server/resource/公称直径对照表.txt", "resource/ssc_level.xlsx"):
            self.make_zip(remove=name)
            with self.subTest(name=name), self.assertRaises((KeyError, ValueError)):
                verify_delivery(self.package, COMMIT, complete=True, variant="hd")
        for change in ({"rs-server/resource/surreal/common.surql": b"stale"},
                       {"www/version.json": b'{"commit":"old"}'}, {"nested/.env.dev": b"test"},
                       {"config/DbOption.factory.toml": b'v_user="db"\nv_password="nonempty"'}):
            self.make_zip(change=change)
            with self.subTest(key=list(change)), self.assertRaises(ValueError):
                verify_delivery(self.package, COMMIT, complete=True, variant="hd")

    def test_tools_and_publication_are_bound_to_tested_zip(self):
        self.make_zip()
        tools = make_tools(self.package, "1", "1")
        verify_tools(tools, self.package)
        (self.root / "deployment-wizard.md").write_text("guide")
        (self.root / "smoke.json").write_text(json.dumps(dict(package=self.package.name, sha256=sha256(self.package))))
        checksums = "".join(f"{sha256(p)}  {p.name}\n" for p in self.root.iterdir())
        (self.root / "SHA256SUMS.txt").write_text(checksums)
        self.assertEqual(len(checked_files(self.root, "v1")), 8)
        with ZipFile(tools, "a") as z:
            z.writestr("stack.toml", "x")
        with self.assertRaises(ValueError):
            verify_tools(tools, self.package)
        with self.assertRaises(ValueError):
            checked_files(self.root, "v1")
        (self.root / "debug.log").write_bytes(b"x")
        with self.assertRaises(ValueError):
            checked_files(self.root, "v1")


if __name__ == "__main__":
    unittest.main()
