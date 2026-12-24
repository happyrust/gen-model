"""Run the AMS incremental matrix serially on a dedicated shadow project."""
from __future__ import annotations

import argparse
import contextlib
import importlib.util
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


def write_plan(names):
    missing = set(LOCAL_CASES) - names
    if missing:
        raise ValueError(f"missing AMS replay cases: {sorted(missing)}")
    return [(name, 1) for name in LOCAL_CASES]


def local_plan(names, server_tests):
    if LOCAL_SERVER not in server_tests:
        raise ValueError("local writes require the aios-server --lib test executable")
    return write_plan(names)


def replay_env(parent, local_writes):
    env = {k: v for k, v in parent.items() if not k.startswith(("AIOS_REPLAY_", "AIOS_TEST_"))}
    env.pop("PLANT_FORWARD_PROXY_SECRET", None)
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


def site_confirmed(name, output):
    case = name.removeprefix("replay_").replace("_", "-")
    return (
        re.search(rf"^SITE_PREFLIGHT_OK case={re.escape(case)} scopes=[1-9][0-9]*$", output, re.M) is not None
        and not re.search(r"SITE_LOCAL_REPLAY_ACTIVE|受控接口 .*返回 (401|403)|SITE 预检返回", output)
    )


@contextlib.contextmanager
def site_session(enabled, env):
    if not enabled:
        yield None
        return
    spec = importlib.util.spec_from_file_location("site_session", Path(__file__).with_name("site_session.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    try:
        with module.SiteSession.from_env(os.environ, REPO) as session:
            env["AIOS_REPLAY_TICKET_FILE"] = str(session.ticket_file)
            try:
                yield session
            finally:
                env.pop("AIOS_REPLAY_TICKET_FILE", None)
    except module.SiteError as error:
        raise SystemExit(f"SITE verification unavailable: {error}") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "fixture", "replay", "shadow", "out"):
        parser.add_argument("--" + arg, required=True, type=Path)
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--surreal", type=Path, help="SurrealDB executable for isolated replay")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--site-writes", action="store_true",
                           help="run the six AMS cases on the normal server with rs-server ticket renewal and SITE preflight")
    selection.add_argument("--local-writes", action="store_true",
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
    listing_env = dict(env)
    for key in ("PLANT_SITE_TICKET_SECRET", "AIOS_REPLAY_TICKET_FILE", "PLANT_FORWARD_PROXY_SECRET"):
        listing_env.pop(key, None)
    stdout = subprocess.check_output([replay, "--ignored", "--list"], cwd=REPO, env=listing_env, text=True)
    names = {line[:-6] for line in stdout.splitlines() if line.endswith(": test")}
    if opts.local_writes:
        try:
            listing = subprocess.check_output(
                [server, "--list", "--ignored"], cwd=REPO, env=listing_env, text=True,
                stderr=subprocess.PIPE, timeout=30,
            )
            plan = local_plan(names, {line[:-6] for line in listing.splitlines() if line.endswith(": test")})
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            parser.error(str(error) if isinstance(error, ValueError) else
                         "--local-writes requires the aios-server --lib test executable")
        print("Isolated AMS replay only. SITE authorization is not tested.", file=sys.stderr)
    elif opts.site_writes:
        try:
            plan = write_plan(names)
        except ValueError as error:
            parser.error(str(error))
    else:
        plan = matrix(names)
    if opts.local_writes or opts.site_writes:
        case_files = [
            CASES / (name.removeprefix("replay_").replace("_", "-") + ".json")
            for name, _ in plan
        ]
    else:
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
    if opts.local_writes or opts.site_writes:
        for case_path in case_files:
            case = json.loads(case_path.read_text(encoding="utf8"))
            if "source_zip" in case:
                files.add(REPO / case["source_zip"]["path"])
            if "fixture_dir" in case:
                files.update((REPO / case["fixture_dir"]).glob("*.zip"))
    else:
        files.update((REPO / "tests/fixtures/sessions").glob("*/*.zip"))
    sealed = {str(p): sha(p) for p in sorted(files)}
    if opts.site_writes:
        if "AIOS_REPLAY_TICKET_FILE" in env:
            parser.error("choose either an external ticket file or --site-writes")
        available = subprocess.check_output(
            [replay, "--list"], cwd=REPO, env=listing_env, text=True, timeout=30
        )
        if "harness::site_preflight_covers_the_six_original_write_scenarios: test" not in available.splitlines():
            parser.error("rebuild increment_replay with SITE preflight support")
        try:
            probe = subprocess.run(
                [server, "--version"], cwd=REPO, env=listing_env,
                text=True, capture_output=True, timeout=30, check=False,
            )
        except (OSError, subprocess.SubprocessError):
            parser.error("cannot verify the model server version")
        if probe.returncode or not probe.stdout.startswith("aios-database "):
            parser.error("--site-writes requires the normal aios-database service")
        env["AIOS_REPLAY_SEED_CACHE"] = "0"
        env["AIOS_REPLAY_SITE_PREFLIGHT"] = "1"
    if out.exists():
        parser.error("choose a new replay output directory")
    with site_session(opts.site_writes, env) as session:
        out.mkdir(parents=True, exist_ok=False)
        (out / "inputs.json").write_text(json.dumps(sealed, indent=2), encoding="utf8")
        runs.mkdir(parents=True, exist_ok=True)
        lock = shadow / ".increment-acceptance.lock"
        with lock.open("x", encoding="utf8") as handle:
            handle.write(str(os.getpid()))
        try:
            return run_plan(plan, sealed, runs, out, shadow, replay, env, opts.local_writes, session)
        finally:
            lock.unlink()


def run_plan(plan, sealed, runs, out, shadow, replay, env, local_writes, session):
    good = 0
    for name, r in plan:
        if session:
            session.check()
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
        if local_writes:
            ok = ok and "SITE_LOCAL_REPLAY_ACTIVE" in output
        if session:
            ok = ok and site_confirmed(name, output)
        if any(sha(Path(k)) != v for k, v in sealed.items()):
            raise RuntimeError("changed input after replay")
        if session:
            session.check()
        good += int(ok)
        row = dict(test=name, repeat=r, ok=ok, exit=result.returncode,
                   elapsed=round(time.monotonic() - started, 3), log=log.name, sha256=sha(log))
        if local_writes:
            row["authorization"] = "local_replay_without_site"
        elif session:
            row["authorization"] = "site_preflight_verified" if ok else "site_verification_failed"
        with (out / "results.jsonl").open("a", encoding="utf8") as stream:
            print(json.dumps(row), file=stream)
        print(row, flush=True)
        if session and not ok:
            print("SITE replay stopped at the first failure. Check the case log.", file=sys.stderr)
            return 1
    print(f"{good}/{len(plan)}")
    return int(good != len(plan))


if __name__ == "__main__":
    sys.exit(main())
