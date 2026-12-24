"""Run the AMS incremental matrix serially on a dedicated shadow project."""
from __future__ import annotations

import argparse
import collections
import shutil
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

REPO = Path(__file__).resolve().parents[2]
MATRIX = REPO / "tests/fixtures/increment_acceptance.json"
CASES = REPO / "tests/increment_replay/cases"
EXTRA = "queue::merged_rebuild_waits_for_meta_and_matches_one_standalone_rebuild"


LOCAL_CASES = (
    "replay_ams8000_equi_data_fail_park",
    "replay_ams8000_room_pending_restart",
    "replay_ams8000_equi_fail_inject",
    "replay_ams8000_equi_rotate_chain",
    "replay_ams8000_equi_room_cross",
    "replay_db8000_two_delete",
)
LOCAL_SERVER = "replay_server::serve"


def local_plan(names, server_tests):
    if LOCAL_SERVER not in server_tests:
        raise ValueError("local writes require the aios-server --lib test executable")
    missing = set(LOCAL_CASES) - names
    if missing:
        raise ValueError(f"missing local replay cases: {sorted(missing)}")
    return [(name, 1) for name in LOCAL_CASES]


def replay_env(parent, local_writes):
    env = {k: v for k, v in parent.items() if not k.startswith(("AIOS_REPLAY_", "AIOS_TEST_"))}
    if "AIOS_REPLAY_PYTHON" in parent:
        env["AIOS_REPLAY_PYTHON"] = parent["AIOS_REPLAY_PYTHON"]
    if local_writes:
        env.pop("PLANT_SITE_TICKET_SECRET", None)
        env["AIOS_REPLAY_LOCAL_WRITES"] = "1"
        env["AIOS_REPLAY_SEED_CACHE"] = "0"
    elif "AIOS_REPLAY_TICKET_FILE" in parent:
        env["AIOS_REPLAY_TICKET_FILE"] = parent["AIOS_REPLAY_TICKET_FILE"]
    return env


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def matrix(names):
    counts = json.loads(MATRIX.read_text(encoding="utf8"))
    ordinary = {"replay_" + p.stem.replace("-", "_") for p in CASES.glob("*.json")}
    expected = ordinary | {EXTRA} | set(counts)
    if expected - names:
        raise ValueError(f"missing test entry points: {sorted(expected - names)}")
    for name in sorted(expected):
        counts.setdefault(name, 1)
    if not all(type(n) is int and n > 0 for n in counts.values()):
        raise ValueError("invalid repeat count")
    return [(name, r) for r in range(1, max(counts.values()) + 1)
            for name, n in counts.items() if n >= r]


def passed(name, code, output):
    if code or not re.search(r"test result: ok\. 1 passed; 0 failed;", output):
        return False
    if re.search(r"skip increment_replay:|跳过用例|跳过 .*known_red", output):
        return False
    return ("Meta 先完成" if name == EXTRA else "replay-init →") in output


def safe(path):
    resolved = path.resolve()
    if os.name == "nt" and resolved.drive.upper() not in ("D:", "E:"):
        raise ValueError(f"unsafe volume: {resolved}")
    return resolved


def inputs(shadow, cases=None):
    files = set()
    if cases is None:
        cases = CASES.glob("*.json")
    for p in cases:
        data = json.loads(p.read_text(encoding="utf8"))
        paths = [item["db_file"] for item in [data, *data.get("companions", [])]]
        if "catalogue_seed" in data:
            paths.append(data["catalogue_seed"]["file"])
        for relative in paths:
            path = shadow / relative
            if ".." in path.parts or not path.is_file() or path.resolve() != path or not path.is_relative_to(shadow):
                raise ValueError(f"missing or linked input: {path}")
            if path.stat().st_nlink != 1:
                raise ValueError(f"shared input: {path}")
            files.add(path)
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "fixture", "replay", "shadow", "out"):
        parser.add_argument("--" + arg, required=True, type=Path)
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--surreal", type=Path, help="SurrealDB executable for isolated replay")
    parser.add_argument("--local-writes", action="store_true",
                        help="run six isolated AMS cases without SITE tickets using the aios-server --lib test binary")
    opts = parser.parse_args()
    server, fixture, replay, shadow, out = map(safe, (opts.server, opts.fixture, opts.replay, opts.shadow, opts.out))
    runs = safe(REPO / "output/increment-replay")
    env = replay_env(os.environ, opts.local_writes)
    if os.name == "nt":
        for k in ("TEMP", "TMP", "TMPDIR", "LOCALAPPDATA", "APPDATA", "USERPROFILE"):
            safe(Path(env[k]))
    env.update(AIOS_REPLAY_SERVER_EXE=str(server), AIOS_REPLAY_FIXTURE_EXE=str(fixture),
               AIOS_REPLAY_PROJECT_ROOT=str(shadow), AIOS_REPLAY_INCLUDE_KNOWN_RED="1",
               AIOS_REPLAY_SEED_DIR=str(out / "seeds"))
    stdout = subprocess.check_output([replay, "--ignored", "--list"], cwd=REPO, env=env, text=True)
    names = {line[:-6] for line in stdout.splitlines() if line.endswith(": test")}
    if opts.local_writes:
        try:
            listing = subprocess.check_output(
                [server, "--list", "--ignored"], cwd=REPO, env=env, text=True,
                stderr=subprocess.PIPE, timeout=30,
            )
            plan = local_plan(names, {line[:-6] for line in listing.splitlines() if line.endswith(": test")})
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            parser.error(str(error) if isinstance(error, ValueError) else
                         "--local-writes requires the aios-server --lib test executable")
        case_files = [
            CASES / (name.removeprefix("replay_").replace("_", "-") + ".json")
            for name, _ in plan
        ]
        print("Isolated AMS replay only. SITE authorization is not tested.", file=sys.stderr)
    else:
        plan = matrix(names)
        case_files = list(CASES.glob("*.json"))
    if opts.list:
        print(json.dumps(collections.Counter(n for n, _ in plan), indent=2))
        return 0
    marker = shadow / ".increment-shadow"
    if not marker.is_file() or marker.is_symlink():
        raise ValueError("mark the dedicated test copy with .increment-shadow before running")
    if opts.shadow.absolute() != shadow:
        raise ValueError("the shadow project must be a physical directory")
    surreal = opts.surreal or os.environ.get("AIOS_REPLAY_SURREAL_EXE")
    native = REPO / "bin" / ("surreal.exe" if os.name == "nt" else "surreal")
    binary = safe(Path(surreal)) if surreal else (native if native.is_file() else REPO / "bin/surreal.exe")
    env["AIOS_REPLAY_SURREAL_EXE"] = str(binary)
    files = inputs(shadow, case_files) | {server, fixture, replay, binary, MATRIX, REPO / "DbOption.toml"}
    files.update(case_files)
    if opts.local_writes:
        for case_path in case_files:
            case = json.loads(case_path.read_text(encoding="utf8"))
            if "source_zip" in case:
                files.add(REPO / case["source_zip"]["path"])
            if "fixture_dir" in case:
                files.update((REPO / case["fixture_dir"]).glob("*.zip"))
    else:
        files.update((REPO / "tests/fixtures/sessions").glob("*/*.zip"))
    sealed = {str(p): sha(p) for p in sorted(files)}
    out.mkdir(parents=True, exist_ok=False)
    (out / "inputs.json").write_text(json.dumps(sealed, indent=2), encoding="utf8")
    runs.mkdir(parents=True, exist_ok=True)
    lock = shadow / ".increment-acceptance.lock"
    with lock.open("x", encoding="utf8") as handle:
        handle.write(str(os.getpid()))
    try:
        good = 0
        for name, r in plan:
            if any(sha(Path(k)) != v for k, v in sealed.items()):
                raise RuntimeError("input drift")
            for directory in (runs, out, shadow):
                if shutil.disk_usage(directory if directory.exists() else directory.parent).free < 5 * 1024**3:
                    raise RuntimeError(f"insufficient free space at {directory}")
            log = out / f"{r:02}-{name.replace('::', '-')}.log"
            started = time.monotonic()
            with log.open("xb") as stream:
                result = subprocess.run([replay, name, "--exact", "--ignored", "--test-threads=1",
                                         "--nocapture"], cwd=REPO, env=env, stdout=stream,
                                        stderr=subprocess.STDOUT, check=False)
            output = log.read_text(encoding="utf8", errors="replace")
            ok = passed(name, result.returncode, output)
            if opts.local_writes:
                ok = ok and "SITE_LOCAL_REPLAY_ACTIVE" in output
            good += int(ok)
            row = dict(test=name, repeat=r, ok=ok, exit=result.returncode,
                       elapsed=round(time.monotonic() - started, 3), log=log.name, sha256=sha(log))
            if opts.local_writes:
                row["authorization"] = "local_replay_without_site"
            with (out / "results.jsonl").open("a", encoding="utf8") as stream:
                print(json.dumps(row), file=stream)
            print(row, flush=True)
            if any(sha(Path(k)) != v for k, v in sealed.items()):
                raise RuntimeError("changed input after replay")
        print(f"{good}/{len(plan)}")
        return int(good != len(plan))
    finally:
        lock.unlink()


if __name__ == "__main__":
    sys.exit(main())
