"""Reproduce the AMS M5 and R201 spatial checks from immutable session snapshots.
All writes go to a newly created subdirectory of an explicit local scratch root.
"""

import argparse
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import zipfile


def require(value, reason):
    if not value:
        raise ValueError(reason)


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def invoke(args, cwd):
    p = subprocess.run(args, cwd=cwd, capture_output=True, timeout=240)
    if p.returncode:
        raise RuntimeError(
            f"{Path(args[0]).name} failed ({p.returncode}): "
            + p.stderr.decode("utf-8", "replace")[-420:]
        )
    return p.stdout


def path_guard(path):
    path = path.absolute()
    require(path == path.resolve(), f"Unexpected redirection: {path}")
    if os.name == "nt":
        import ctypes

        require(path.drive.upper() in ("D:", "E:"), "Choose a local test drive D or E")
        buffer = ctypes.create_unicode_buffer(1024)
        require(
            ctypes.windll.kernel32.QueryDosDeviceW(path.drive, buffer, len(buffer))
            and buffer.value.startswith("\\Device\\HarddiskVolume"),
            "Choose a physical local drive",
        )
        for p in [path, *path.parents]:
            if p.exists():
                require(
                    not (
                        p.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
                    ),
                    "Reparse point",
                )
    return path


def maximum(a, b):
    differences = [abs(x - y) for x, y in zip(a, b, strict=True)]
    require(all(map(math.isfinite, differences)), "Non-finite coordinates")
    return max(differences)


def panel_bounds(panel, loop, points):
    """UTOP rectangular witness in the AMS R201 fixture. Unknown profiles are rejected."""
    require(
        panel["NAME"].endswith("-RM-R201-P1")
        and loop["NAME"] == panel["NAME"] + "-PLOO",
        "Unexpected panel",
    )
    require(
        loop["SJUS"]["text"] == "UTOP" and loop["HEIG"] == 25,
        "Unexpected justification or thickness",
    )
    require(
        panel["SPRE"]["display"] == loop["SPRE"]["display"] == "0/0", "Profiled panel"
    )
    require(maximum(panel["ORI"], [-90, 0, 43]) < 0.00001, "Unexpected axes")
    require(
        maximum(panel["POS"], [8913, 11077, 6720]) < 0.00001, "Unexpected placement"
    )
    require(len(points) == 4, "Need four vertices")
    left = points[1]["POS"][0]
    expected = [[150, 150, 0], [left, 150, 0], [left, -150, 0], [150, -150, 0]]
    for i, (point, coords) in enumerate(zip(points, expected, strict=True), 1):
        require(point["NAME"] == panel["NAME"] + f"-V{i}", "Unexpected vertex")
        require(all(point[k] == 0 for k in ("BULG", "BANG", "FRAD")), "Curved edge")
        require(
            maximum(point["POS"], coords) < 0.00001 and left < 0, "Non-rectangular loop"
        )
    angle = math.radians(panel["ORI"][2])
    c, s = math.cos(angle), math.sin(angle)
    e, n, u = panel["POS"]
    corners = []
    for point, z in itertools.product(points, (-loop["HEIG"], 0)):
        x, y, _ = point["POS"]
        corners.append([e + x * c - z * s, n + x * s + z * c, u - y])
    return [op(axis) for op in (min, max) for axis in zip(*corners)]


def check(args, scratch, db, name, start):
    def probe(action, session, ref=None):
        cmd = [args.reader, action, "--db", db, "--session", str(session)]
        if ref:
            cmd += ["--schema", args.schema, "--refno", f"24384/{ref}"]
        return json.loads(invoke(cmd, scratch))

    def rows(sn):
        data = probe("spamap", sn)
        require(
            data["sesno"] == sn and len(data["entries"]) == data["entries_in_table"],
            "Incomplete spatial table",
        )
        return sorted(data["entries"])

    def source(sn, ref):
        x = probe("extract", sn, ref)
        require(
            x["refno"]["display"] == f"24384/{ref}"
            and x["selected_session_number"] == sn,
            "Identity mismatch",
        )
        return {a["name"]: a.get("value") for a in x["attributes"]}

    def panel(sn):
        items = [source(sn, i) for i in range(103789, 103795)]
        chain = probe("world-frame", sn, 103790)["chain"]
        require(
            [t["noun"] for t in chain[:2]] == ["PLOO", "PANE"], "Unexpected ownership"
        )
        for level in chain[:1] + chain[2:]:
            for key in ("pos", "ori"):
                require(
                    level[key] is None or maximum(level[key], [0, 0, 0]) < 1e-5,
                    "Parent frame moved",
                )
        return items

    def index_box(table):
        found = [r[4:10] for r in table if r[1:4] == [24384, 103789, 0]]
        require(len(found) == 1, "Panel entry missing or repeated")
        return [v / 10 for v in found[0]]

    def branch_owner(sn, owner):
        chain = probe("world-frame", sn, 103781)["chain"]
        require(
            chain[0]["noun"] == "FTUB" and chain[1]["noun"] == "BRAN",
            "Unexpected branch geometry",
        )
        require(chain[1]["refno"] == f"24384/{owner}", "M5 moved to the wrong branch")
        require(source(sn, 103781)["NAME"] == "/AIOS-SUITE-BRAN-S-M5", "M5 replaced")

    branch = name == "branch"
    managed = {103776, 110484, *range(103777, 103786), *range(110485, 110494)}
    base = rows(start)
    if branch:
        branch_owner(start, 103776)
        require(
            sum(r[1] == 24384 and r[2] in managed for r in base) == 18,
            "Invalid branch baseline",
        )
    else:
        origin, outline, *vertices = panel(start)
        require(
            maximum(panel_bounds(origin, outline, vertices), index_box(base)) <= 0.051,
            "Invalid panel baseline",
        )

    def table_digest(rows):
        return hashlib.sha256(
            json.dumps(rows, separators=(",", ":")).encode()
        ).hexdigest()

    result = {
        "case": name,
        "initial_session": start,
        "baseline_sha256": sha(db),
        "entries": len(base),
        "index_sha256": table_digest(base),
        "steps": [],
    }
    previous = base
    for leg in (0, 1):
        sn = start + leg
        if branch:
            owner = 103776 if leg else 110484
            ops = [
                {
                    "op": "move",
                    "refno": "24384/103781",
                    "owner": f"24384/{owner}",
                    "at": {"after": "24384/103780"} if leg else "first",
                }
            ]
        else:
            width = -150 if leg else -350
            origin, outline, *vertices = panel(sn)
            panel_bounds(origin, outline, vertices)
            ops = []
            for index, y in [(1, 150), (2, -150)]:
                vertices[index]["POS"] = [width, y, 0]
                ops.append(
                    {
                        "op": "set",
                        "refno": f"24384/{103791 + index}",
                        "attrs": {"POS": f"{width} {y} 0"},
                    }
                )
            box = panel_bounds(origin, outline, vertices)
            ops.append({"op": "set", "refno": "24384/103789", "aabb": box})
        plan = scratch / f"{name}-{sn}.json"
        plan.write_text(json.dumps({"ops": ops}), encoding="utf-8")
        before = sha(db)
        cmd = [
            args.writer,
            "apply",
            "--db",
            db,
            "--ops",
            plan,
            "--schema",
            args.schema,
            "--base",
            str(sn),
            "--spatial",
            "require",
        ]
        if branch:
            for catalog in args.catalogue:
                cmd += ["--catalogue", catalog]
        for dry in (True, False):
            receipt = scratch / f"{name}-{sn}-{dry}.json"
            invoke(
                [*cmd, "--report", receipt] + (["--dry-run"] if dry else []), scratch
            )
            info = json.loads(receipt.read_text(encoding="utf-8-sig"))
            spatial = info["spatial"]
            require(
                info["error"] is None
                and info["dry_run"] == dry
                and spatial["policy"] == "require",
                "Rejected write",
            )
            require(
                not any(spatial[k] for k in ("skipped", "unreachable", "unused_aabb")),
                "Incomplete spatial inputs",
            )
            if dry:
                require(
                    sha(db) == before and info["staged"]["rolled_back"],
                    "Preview changed data",
                )
                planned = spatial["elements"]
            else:
                require(
                    info["commit"]["written"]["sesno"] == sn + 1
                    and info["commit"]["previous"]["sesno"] == sn,
                    "Incorrect session",
                )
                require(
                    spatial["elements"] == planned and sha(db) != before,
                    "Preview and commit differ",
                )
        current = rows(sn + 1)
        require(rows(sn) == previous, "Historical spatial rows were changed")
        item = {
            "sesno": sn + 1,
            "before": before,
            "after": sha(db),
            "spatial": spatial["policy"],
            "status": spatial["table"],
        }
        if branch:
            branch_owner(sn + 1, owner)
            require(
                current == base, "Reparenting this coincident pair changed spatial data"
            )
            item.update(owner=owner, checked_entries=18)
        else:
            panel_row, loop_row, *saved_vertices = panel(sn + 1)
            actual = panel_bounds(panel_row, loop_row, saved_vertices)
            gap = maximum(actual, index_box(current))
            require(
                maximum(actual, box) < 0.00001 and gap <= 0.051,
                "SPAMAP and corners disagree",
            )
            require(
                current != previous
                and [r for r in base if r[1:3] != [24384, 103789]]
                == [r for r in current if r[1:3] != [24384, 103789]],
                "Unrelated spatial edit",
            )
            item.update(bounds_mm=actual, max_error_mm=gap, index_mm=index_box(current))
        item["index_sha256"] = table_digest(current)
        item["entries"] = len(current)
        previous = current
        result["steps"].append(item)
    require(
        previous == base and rows(start) == base,
        "Restoration did not match the entire original spatial table",
    )
    return result


def run():
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("writer", "reader", "fixture", "schema", "scratch", "out"):
        p.add_argument("--" + k, required=True, type=Path)
    p.add_argument("--catalogue", type=Path, action="append", required=True)
    p.add_argument(
        "--chain",
        type=Path,
        default=Path(__file__).resolve().parents[3]
        / "tests/fixtures/sessions/ams8000-room-structure-chain",
    )
    args = p.parse_args()
    root = path_guard(args.scratch)
    require(
        root.is_dir() and shutil.disk_usage(root).free > 6 * 1024**3,
        "Need an existing writable scratch drive",
    )
    if os.name == "nt":
        require(
            all(
                os.environ.get(k) and path_guard(Path(os.environ[k])) == root
                for k in ("TEMP", "TMP", "TMPDIR")
            ),
            "Set all temporary paths to scratch",
        )
        require(
            Path(tempfile.gettempdir()).resolve() == root,
            "Unexpected temporary directory",
        )
    report = path_guard(args.out)
    require(not report.exists() and report.parent.is_dir(), "Use a new report path")
    for k in ("writer", "reader", "fixture", "schema", "chain"):
        setattr(args, k, getattr(args, k).resolve(strict=True))
    require(
        len(args.catalogue) == 2
        and {x.name.lower() for x in args.catalogue}
        == {"ams5052_0001", "ams7351_0001"},
        "Use the AMS 5052 and 7351 catalogues",
    )
    m = json.loads((args.chain / "manifest.json").read_text(encoding="utf-8-sig"))
    archive = args.chain / m["archive"]["path"]
    require(sha(archive) == m["archive"]["sha256"], "Source archive mismatch")
    with tempfile.TemporaryDirectory(prefix="ams-spatial-", dir=root) as d:
        scratch = path_guard(Path(d))
        final = scratch / "archive"
        with (
            zipfile.ZipFile(archive) as z,
            z.open(m["final"]["path"]) as f,
            final.open("xb") as handle,
        ):
            shutil.copyfileobj(f, handle)
        require(sha(final) == m["final"]["sha256"], "Final source mismatch")
        copies = []
        for path in args.catalogue:
            copy = scratch / path.name
            shutil.copyfile(path, copy)
            require(
                not path.samefile(copy) and sha(copy) == sha(path),
                "Catalogue copy mismatch",
            )
            copies.append(copy)
        args.catalogue = copies
        identities = {p.name: sha(p) for p in copies}
        data = {
            "archive": sha(final),
            "catalogues": identities,
            "writer": sha(args.writer),
            "reader": sha(args.reader),
            "fixture": sha(args.fixture),
            "results": [],
        }
        for sub, sn in (("branch", 1718), ("panel", 1929)):
            db = scratch / sub / "ams8000_0001"
            db.parent.mkdir()
            invoke(
                [
                    args.fixture,
                    "replay-init",
                    "--source",
                    final,
                    "--to",
                    str(sn),
                    "--out",
                    db,
                ],
                scratch,
            )
            require(
                db.is_file()
                and db.stat().st_nlink == 1
                and not db.samefile(final)
                and path_guard(db).is_relative_to(scratch),
                "Not a disposable snapshot",
            )
            data["results"].append(check(args, scratch, db, sub, sn))
            print(sub, "restored", flush=True)
        require({p.name: sha(p) for p in copies} == identities, "Catalogue modified")
    with report.open("x", encoding="utf-8") as out:
        json.dump(data, out, ensure_ascii=False, indent=2)


if __name__ == "__main__":
    run()
