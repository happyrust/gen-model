"""Offline project preflight and read-only Design discovery macro generation."""
import argparse
import json
import os
import re
import stat
from pathlib import Path


def plain(path):
    for entry in [path, *path.parents]:
        info = entry.lstat()
        if entry.is_symlink() or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("linked project path")
        if entry.is_file() and info.st_nlink != 1:
            raise ValueError("shared file")


def prepare(config):
    for key, pattern in (("project_name", r"[A-Za-z0-9_ -]+"),
                         ("project_code", r"[A-Za-z0-9]+"),
                         ("mdb", r"/?[A-Za-z0-9_-]+")):
        value = config[key]
        if not re.fullmatch(pattern, value) or value.strip() != value:
            raise ValueError(key)
    root = Path(config["private_root"])
    source = Path(config["source_root"])
    for path in (root, source):
        if not path.is_absolute() or ".." in path.parts or not path.is_dir():
            raise ValueError("invalid root")
        plain(path)
    if root.is_relative_to(source) or source.is_relative_to(root):
        raise ValueError("overlapping roots")
    marker = root / ".private-copy.json"
    plain(marker)
    identity = json.loads(marker.read_bytes())
    for field in ("project_name", "project_code"):
        if identity[field] != config[field]:
            raise ValueError("copy identity mismatch")
    project = root / config["project_name"]
    plain(project)
    if not project.is_dir():
        raise ValueError("missing project")
    def fail(error):
        raise error
    for base, dirs, files in os.walk(project, onerror=fail):
        for name in dirs + files:
            plain(Path(base) / name)
    kinds = config["types"]
    if not isinstance(kinds, list) or not kinds or any(
            kind not in ("EQUI", "BRAN", "BOX", "CYLI", "ELBO", "VALV") for kind in kinds):
        raise ValueError("unsupported discovery type")
    lines = ["Q PROJECT", "Q MDB", "Q DBLIST"]
    for kind in sorted(set(kinds)):
        lines.extend([f"VAR !refs COLLECT ALL {kind} FOR WORLD",
                      "DO !item VALUES !refs", "$!item", "Q REF", "Q TYPE",
                      "Q OWNER", "ENDDO"])
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    settings = json.loads(args.config.read_bytes())
    macro = prepare(settings)
    output = args.output.resolve()
    if any(output.is_relative_to(Path(settings[key]).resolve())
           for key in ("private_root", "source_root")):
        parser.error("output must be outside both project trees")
    with output.open("x", encoding="ascii") as stream:
        stream.write(macro)
