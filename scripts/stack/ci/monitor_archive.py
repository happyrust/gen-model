"""Check archive membership and payload bytes before promoting or running an HD package."""

import json
import re
import stat
import sys
import tarfile
from hashlib import sha256
from pathlib import Path, PurePosixPath
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from prepare_monitor import require

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "history_archive"))
from stage_runtime import PLATFORMS

PORTABLE = ("config", "resource", "schema", "web", "www", "rs-server")
PROGRAMS = ("bin/aios-database", "bin/rs-server", "bin/nginx/nginx", "bin/surreal",
            "bin/jq", "deploy-dash-agent", "stack.sh")
VENDORS = ("e3d-io", "e3d-model", "e3d-attlib", "e3d-draft", "plant-mbd")


def validate_pins(manifest, commit, config, version):
    sources = config["sources"]
    require(manifest["version"] == version and manifest["channel"] == "release",
            "Unexpected release version or channel")
    require(re.fullmatch("[0-9a-f]{40}", commit), "Missing source commit")
    components = {c["id"]: c for c in manifest["components"]}
    require(len(components) == len(manifest["components"]), "Duplicate component")
    for name in ("backend", "rs-server", "plant-ui", "plant3d-web", "stack", "deploy-agent", "deploy-dash"):
        c = components.get(name, {})
        expected = sources[name]["commit"] if name in sources else commit
        require(c.get("dirty") is False and c.get("version") == (sources[name]["version"] if name in sources else config["version"])
                and c.get("commit") == expected, f"Release pin mismatch for {name}")
    backend, server = components["backend"], components["rs-server"]
    require(server.get("branch") == sources["rs-server"]["branch"] == "develop"
            and backend.get("project_variant") == server.get("project_variant") == "hd", "Expected HD")
    require(backend.get("core_commit") == sources["old-aios-core"]["commit"]
            and backend.get("vendor_commits") == {k: sources[k]["commit"] for k in VENDORS},
            "Vendor pins differ from release inputs")


def checked_path(name):
    path = PurePosixPath(name)
    require(name and path.parts and not path.is_absolute() and ".." not in path.parts
            and path.as_posix() == name and not any(c in name for c in "\\:\0\r\n\t")
            and all(not part.endswith((" ", ".")) for part in path.parts), f"Unsafe path {name!r}")
    return path


def inventory(manifest):
    rows = {}
    for entry in manifest["files"]:
        name = checked_path(entry["path"]).as_posix()
        require(name not in rows and isinstance(entry["bytes"], int) and entry["bytes"] >= 0
                and re.fullmatch("[0-9a-f]{64}", entry["sha256"]), f"Invalid manifest entry {name}")
        rows[name] = entry
    return rows


def copy_checked(stream, item, dest):
    path = dest / item["path"]
    path.parent.mkdir(parents=True, exist_ok=True)
    digest = sha256()
    count = 0
    with path.open("xb") as out:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            count += len(block)
            require(count <= item["bytes"], f"Too large: {item['path']}")
            digest.update(block)
            out.write(block)
    require(count == item["bytes"] and digest.hexdigest() == item["sha256"],
            f"File differs from manifest: {item['path']}")


def shared(rows):
    files = {n: row for n, row in rows.items() if n.split("/")[0] in PORTABLE}
    require({n.split("/")[0] for n in files} == set(PORTABLE), "Missing shared directory")
    return files


def extract_zip(archive, dest, *, portable_only=False):
    """Extract only the portable tree. The originating Windows job verifies the full ZIP."""
    require(not dest.exists(), "Destination already exists")
    with ZipFile(archive) as z, TemporaryDirectory(dir=dest.parent) as tmp:
        root = Path(tmp) / "files"
        root.mkdir()
        members = z.infolist()
        names = {checked_path(m.filename).as_posix() for m in members}
        require(len({n.casefold() for n in names}) == len(members)
                and all(stat.S_IFMT(m.external_attr >> 16) in (0, stat.S_IFREG) for m in members)
                and "release.json" in names, "Unexpected ZIP member")
        raw = z.read("release.json")
        manifest = json.loads(raw)
        rows = inventory(manifest)
        expected = shared(rows) if portable_only else rows
        require(names == set(expected) | {"release.json"} and "release.json" not in rows,
                "Unexpected ZIP files")
        for name, item in shared(rows).items():
            with z.open(name) as stream:
                copy_checked(stream, item, root)
        (root / "release.json").write_bytes(raw)
        root.rename(dest)
        return manifest


def verify_linux(archive, dest, windows_manifest=None):
    require(not dest.exists(), "Destination already exists")
    with tarfile.open(archive, "r:gz") as tar, TemporaryDirectory(dir=dest.parent) as tmp:
        prefix = archive.name.removesuffix(".tar.gz")
        members = {}
        dirs = set()
        for entry in tar:
            parts = checked_path(entry.name).parts
            require(parts[0] == prefix and (entry.isdir() or entry.isfile())
                    and entry.name not in dirs and entry.name not in members,
                    f"Invalid tar entry {entry.name}")
            if entry.isdir():
                dirs.add(entry.name)
            else:
                members[entry.name] = entry
        spec = members.pop(prefix + "/release.json", None)
        require(spec and spec.size <= 16 * 1024 * 1024, "Missing Linux manifest")
        raw = tar.extractfile(spec).read()
        manifest = json.loads(raw)
        rows = inventory(manifest)
        require(manifest["name"] == prefix and manifest["channel"] == "release"
                and manifest["platform"] == "linux-x86_64", "Not a Linux release")
        require({prefix + "/" + n for n in rows} == set(members)
                and len(rows) + 1 == manifest["totals"]["files"], "Tar file list mismatch")
        portable = shared(rows)
        required = set(PROGRAMS) | {"README.md", "bin/nginx/conf/mime.types", "stack.default.toml"}
        runtime = {f"bin/duckdb/{name}": digest for name, digest in PLATFORMS["linux-x64"].items()}
        native = rows.keys() - portable.keys()
        require(native == required or native == required | set(runtime), "Unexpected Linux files")
        if windows_manifest is not None:
            win = json.loads(windows_manifest)
            require(manifest["derived_from"]["release_json_sha256"] == sha256(windows_manifest).hexdigest()
                    and manifest["version"] == win["version"] and portable == shared(inventory(win)),
                    "Linux resources differ from the Windows package")
            components = {c["id"]: c for c in manifest["components"]}
            source = {c["id"]: c for c in win["components"]}
            for key in ("backend", "rs-server", "plant-ui", "plant3d-web", "deploy-agent", "stack"):
                c = components[key]
                require(c["version"] == source[key]["version"], f"Wrong version for {key}")
                if key not in ("stack", "deploy-agent"):
                    require(c["commit"] == source[key]["commit"], f"Wrong commit for {key}")
                if key in ("backend", "rs-server"):
                    require(c["project_variant"] == source[key]["project_variant"] == "hd", "Expected HD")
        root = Path(tmp) / "files"
        root.mkdir()
        for name, member in sorted(members.items(), key=lambda pair: pair[1].offset):
            path = name[len(prefix) + 1:]
            if path in PROGRAMS:
                require(member.mode & 0o111 == 0o111, f"Missing executable bit: {path}")
            elif path in runtime:
                require(not member.mode & 0o111 and rows[path]["sha256"] == runtime[path],
                        f"Invalid Linux history runtime: {path}")
            with tar.extractfile(member) as stream:
                copy_checked(stream, rows[path], root)
            (root / path).chmod(0o755 if path in PROGRAMS else 0o644)
        (root / "release.json").write_bytes(raw)
        root.rename(dest)
        return manifest
