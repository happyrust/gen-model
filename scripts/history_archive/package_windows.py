"""Produce the independent, offline-capable Windows pilot ZIP (no site configuration)."""
from __future__ import annotations

import argparse
from hashlib import sha256
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import shutil
from zipfile import ZipFile, ZIP_DEFLATED

import stage_runtime


def digest(path: Path):
    h = sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def build(exe: Path, runtime: Path, out: Path, ui_revision: str):
    if out.exists() or out.suffix.lower() != ".zip":
        raise ValueError("需要一个不存在的 ZIP 文件名")
    if exe.name != "aios-database.exe" or not exe.is_file() or exe.is_symlink():
        raise ValueError("后端文件无效")
    stage_runtime.verify(runtime, "windows-x64")
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        root = Path(tmp) / "pilot"
        (root / "bin").mkdir(parents=True)
        stage_runtime.stage(runtime, root / "bin", "windows-x64")
        shutil.copyfile(exe, root / "bin" / exe.name)
        here = Path(__file__).parent
        for name in ["PILOT.zh.md", "start-offline.ps1", "verify_archive.py"]:
            shutil.copyfile(here / name, root / name)
        manifest = dict(platform="windows-x64", schema_version=4, legacy_read_only=[3],
                        duckdb=stage_runtime.VERSION, ui_revision=ui_revision,
                        web=["webgl2", "webgpu"], embedded=True)
        (root / "version.json").write_text(json.dumps(manifest, indent=2), "utf8")
        files = {p.relative_to(root).as_posix(): digest(p) for p in sorted(root.rglob("*")) if p.is_file()}
        (root / "SHA256SUMS.txt").write_text("".join(f"{v}  {k}\n" for k, v in files.items()), "utf8")
        name = Path(tmp) / "built.zip"
        with ZipFile(name, "x", ZIP_DEFLATED, compresslevel=5) as z:
            for entry in [*files, "SHA256SUMS.txt"]:
                z.write(root / entry, entry)
        with ZipFile(name) as z:
            if set(z.namelist()) != {*files, "SHA256SUMS.txt"} or z.testzip():
                raise RuntimeError("ZIP 内容不一致")
            for entry, expected in files.items():
                with z.open(entry) as f:
                    h = sha256()
                    for block in iter(lambda: f.read(1024 * 1024), b""):
                        h.update(block)
                    if h.hexdigest() != expected:
                        raise RuntimeError(f"ZIP 摘要不一致：{entry}")
        name.rename(out)
    with out.with_suffix(".zip.sha256").open("x", encoding="utf8") as f:
        f.write(f"{digest(out)}  {out.name}\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("exe", "runtime", "out"):
        parser.add_argument("--"+key, type=Path, required=True)
    parser.add_argument("--ui-revision", required=True)
    build(**vars(parser.parse_args()))
