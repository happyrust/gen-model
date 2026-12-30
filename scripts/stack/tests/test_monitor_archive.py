"""Offline checks for the release archive boundaries."""
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
import zipfile
from hashlib import sha256
from unittest.mock import patch

CI = Path(__file__).resolve().parents[1] / "ci"
sys.path.insert(0, str(CI))
from monitor_archive import extract_zip, verify_linux, validate_pins, PORTABLE, PROGRAMS
from stage_runtime import PLATFORMS


def file_entry(path, data=b"ok"):
    return {"path": path, "bytes": len(data), "sha256": sha256(data).hexdigest()}


class MonitorArchives(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = self.root / "package.zip"
        self.files = [file_entry(f"{directory}/one") for directory in PORTABLE]
        self.files.append(file_entry("bin/app.exe"))

    def write(self, extra=None, change=None):
        with zipfile.ZipFile(self.package, "w") as z:
            z.writestr("release.json", json.dumps({"files":self.files}))
            for file in self.files:
                z.writestr(file["path"], b"no" if file["path"] == change else b"ok")
            if extra is not None:
                z.writestr(extra, b"ok")

    def test_shared_files_only(self):
        self.write()
        dest = self.root / "extract"
        extract_zip(self.package, dest)
        self.assertTrue((dest / "release.json").is_file())
        self.assertEqual({p.parent.name for p in dest.glob("*/*")}, set(PORTABLE))
        self.assertFalse((dest / "bin").exists())

    def test_tampering_missing_and_extra_files(self):
        for extra, change in [("www/extra",None), (None,"www/one"), ("../escape",None)]:
            self.write(extra,change)
            with self.assertRaises(ValueError):
                extract_zip(self.package, self.root / "out")
            self.assertFalse((self.root / "out").exists())
        self.files.pop(0)
        self.write()
        with self.assertRaises(ValueError):
            extract_zip(self.package, self.root / "missing")

    def test_reject_link_and_windows_collisions(self):
        link = zipfile.ZipInfo("www/link")
        link.create_system = 3
        link.external_attr = 0o120777 << 16
        for name in [link, "WWW/ONE", "www/../x", "www/file:stream", "www/back\\slash"]:
            self.write(name)
            with self.assertRaises(ValueError):
                extract_zip(self.package, self.root / "out")

    def test_pin_change_and_dirty_component(self):
        config = json.loads((CI / "release-inputs.json").read_bytes())
        sources = config["sources"]
        commit = "a" * 40
        rows = [{"id": key, "version": sources.get(key, {}).get("version", config["version"]), "dirty": False,
                 "commit": sources.get(key, {"commit":commit})["commit"]}
                for key in ("backend","rs-server","plant-ui","plant3d-web","stack","deploy-agent","deploy-dash")]
        rows[0].update(project_variant="hd",core_commit=sources["old-aios-core"]["commit"],
                       vendor_commits={k:sources[k]["commit"] for k in ("e3d-io","e3d-model","e3d-attlib","e3d-draft","plant-mbd")})
        rows[1].update(branch="develop",project_variant="hd")
        mf={"components":rows,"channel":"release","version":"candidate"}
        validate_pins(mf,commit,config,"candidate")
        for i, prop, value in [(1,"branch","hh-develop"),(1,"project_variant","hh"),(2,"dirty",True),
                               (0,"commit","0"*40),(1,"version","old"),(4,"version","old"),(0,"vendor_commits",{})]:
            original=rows[i][prop]
            rows[i][prop]=value
            with self.assertRaises(ValueError):
                validate_pins(mf,commit,config,"candidate")
            rows[i][prop]=original

    def linux_package(self, runtime, *, executable=None, tamper=None):
        archive = self.root / "package.tar.gz"
        files = {f"{directory}/one": b"ok" for directory in PORTABLE}
        files.update(dict.fromkeys(PROGRAMS, b"ok"))
        files.update(dict.fromkeys(("README.md", "bin/nginx/conf/mime.types", "stack.default.toml"), b"ok"))
        files.update({f"bin/duckdb/{name}": data for name, data in runtime.items()})
        manifest = {"name": "package", "platform": "linux-x86_64", "channel": "release",
                    "totals": {"files": len(files) + 1},
                    "files": [file_entry(name, data) for name, data in files.items()]}
        files["release.json"] = json.dumps(manifest).encode()
        with tarfile.open(archive, "w:gz") as tar:
            for name, data in files.items():
                info = tarfile.TarInfo(f"package/{name}")
                info.mode = 0o755 if name in PROGRAMS else 0o644
                if name == f"bin/duckdb/{executable}":
                    info.mode |= 0o001
                if name == f"bin/duckdb/{tamper}":
                    data = b"x" * len(data)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        return archive

    def test_linux_without_runtime(self):
        dest = self.root / "plain"
        verify_linux(self.linux_package({}), dest)
        self.assertFalse((dest / "bin/duckdb").exists())

    def test_linux_runtime(self):
        lib, ext = "libduckdb.so", "ducklake.duckdb_extension"
        pair = {lib: b"linux library", ext: b"linux extension"}
        pins = {name: sha256(data).hexdigest() for name, data in pair.items()}
        with patch.dict(PLATFORMS, {"linux-x64": pins}):
            dest = self.root / "paired"
            verify_linux(self.linux_package(pair), dest)
            self.assertEqual({p.name: p.read_bytes() for p in (dest / "bin/duckdb").iterdir()}, pair)
            for payload, options in [
                ({lib: pair[lib]}, {}), ({ext: pair[ext]}, {}),
                ({"duckdb.dll": b"windows", ext: pair[ext]}, {}),
                ({**pair, "extra": b"other"}, {}),
                ({**pair, lib: b"other"}, {}), ({**pair, ext: b"other"}, {}),
                (pair, {"executable": lib}), (pair, {"executable": ext}),
                (pair, {"tamper": lib}), (pair, {"tamper": ext}),
            ]:
                with self.subTest(payload=payload, options=options):
                    archive = self.linux_package(payload, **options)
                    with self.assertRaises(ValueError):
                        verify_linux(archive, self.root / "out")
                    self.assertFalse((self.root / "out").exists())

    def test_tar_safety(self):
        for idx, path in enumerate(("root/../bad","root/secret","/absolute")):
            archive=self.root/f"{idx}.tar.gz"
            with tarfile.open(archive,"w:gz") as tar:
                item=tarfile.TarInfo(path)
                if idx == 1:
                    item.type=tarfile.SYMTYPE
                    item.linkname="elsewhere"
                tar.addfile(item,io.BytesIO())
            with self.assertRaises(ValueError):
                verify_linux(archive, self.root/"out")
            self.assertFalse((self.root/"out").exists())


if __name__ == "__main__":
    unittest.main()
