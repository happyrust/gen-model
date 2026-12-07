#!/usr/bin/env python3
"""Stage B backend oracle verifier for Run-PortableIncrement runs.

Pure stdlib Python 3. Coordinates:
1. Polling GET /api/v1/dbnums (with project/mdb identity and data_face check).
2. Non-circular tri-party reconciliation via GET /api/v1/tasks?limit=160 and
   GET /api/v1/tasks/{id}/changes across all apply legs and restore_step.
3. Element attribute parity via GET /api/v1/element/attributes-at (+ optional SurrealDB
   ingest check covering pe.sesno bounds, value_type dispatch, and ATT_UDA:{id}).
4. Async M16 room edge parity against POST /api/v1/rooms/rebuild (polling /api/v1/health
   room_build.reinit.state) for oracle=rvm_attr_room cases.
5. RVM geometry comparison via Invoke-PortableRvmVerify.ps1 using RVM_VERIFY_PASSWORD env.

Never passes SurrealDB passwords via CLI flags or prints raw credentials/URL userinfo.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any, Callable

_SUITE_DIR = Path(__file__).resolve().parent
if str(_SUITE_DIR) not in sys.path:
    sys.path.insert(0, str(_SUITE_DIR))

import compare_attrs  # noqa: E402
import verify_tri_party  # noqa: E402
from tools.verify_portable_run_semantics import _find_case_segments  # noqa: E402

HttpFn = Callable[..., Any]
SurrealFn = Callable[[str, str, str, str, str, str], Any]
RvmFn = Callable[..., dict[str, Any]]

_BASIC_AUTH_RE = re.compile(r"(?i)Basic\s+[A-Za-z0-9+/=]+")
_URL_USERINFO_RE = re.compile(r"(?i)(https?|wss?)://[^/@\s]+@")


def _default_http_json(
    url: str,
    method: str = "GET",
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> Any:
    return compare_attrs._http_json(url, method=method, body=body, headers=headers, timeout=timeout)


def _default_surreal_sql(
    surreal_url: str,
    ns: str,
    db: str,
    user: str,
    password: str,
    sql: str,
) -> Any:
    token = base64.b64encode(f"{user}:{password}".encode("utf-8")).decode("ascii")
    headers = {
        "Accept": "application/json",
        "surreal-ns": ns,
        "surreal-db": db,
        "NS": ns,
        "DB": db,
        "Authorization": f"Basic {token}",
    }
    return _default_http_json(
        f"{surreal_url.rstrip('/')}/sql",
        method="POST",
        body=sql.encode("utf-8"),
        headers=headers,
        timeout=30.0,
    )


def _sanitize_url(url: str) -> str:
    if not url:
        return ""
    try:
        parts = urllib.parse.urlsplit(url)
        if parts.username is not None or parts.password is not None:
            host = parts.hostname or ""
            if ":" in host and not host.startswith("["):
                host = f"[{host}]"
            netloc = f"{host}:{parts.port}" if parts.port else host
            return urllib.parse.urlunsplit((parts.scheme, netloc, parts.path, parts.query, parts.fragment))
    except Exception:
        pass
    return _URL_USERINFO_RE.sub(r"\1://<REDACTED>@", url)


def _redact_text(text: str, secret: str) -> str:
    out = _BASIC_AUTH_RE.sub("Basic <REDACTED>", text)
    out = _URL_USERINFO_RE.sub(r"\1://<REDACTED>@", out)
    if secret and len(secret) >= 2:
        out = out.replace(secret, "<REDACTED>")
    return out


def _load_oracle_rules(path: Path) -> dict[str, Any]:
    data = json.loads(path.read_text(encoding="utf-8"))
    for name, rule in (data.get("rules") or {}).items():
        if bool(rule.get("allow_blanket_ignore")):
            raise ValueError(f"oracle-rules.json rule {name!r} violates allow_blanket_ignore=false")
    return data


def _resolve_surreal_creds(dboption_path: Path | None) -> tuple[str, str]:
    env_user = os.environ.get("SURREAL_USER", "")
    env_pass = os.environ.get("SURREAL_PASS", "")
    if env_user or env_pass:
        return env_user or "root", env_pass
    if dboption_path and dboption_path.is_file():
        return compare_attrs._read_dboption_creds(dboption_path)
    return "", ""


def dbnum_from_refno(refno: str) -> int:
    norm = compare_attrs.normalize_refno(refno)
    word0 = int(norm.split("/", 1)[0])
    return (word0 & 0x1FFF) | ((word0 >> 13) & 0x3E000)


def wait_backend_dbnums_synced(
    backend_url: str,
    required_sesnos: dict[int, int],
    *,
    project: str = "",
    mdb: str = "",
    timeout_sec: float = 120.0,
    poll_interval_sec: float = 2.0,
    http_fn: HttpFn | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> dict[int, dict[str, Any]]:
    """Poll GET /api/v1/dbnums until all required dbnums reach applied==model==file_latest>=target."""
    if not required_sesnos:
        return {}
    fetch = http_fn or _default_http_json
    deadline = time.monotonic() + max(timeout_sec, 0.01)
    q_params: dict[str, str] = {}
    if project:
        q_params["project"] = project
    if mdb:
        q_params["mdb"] = mdb
    qs = f"?{urllib.parse.urlencode(q_params)}" if q_params else ""
    url = f"{backend_url.rstrip('/')}/api/v1/dbnums{qs}"
    while True:
        payload = fetch(url)
        if isinstance(payload, dict):
            data_face = str(payload.get("data_face") or "").strip().lower()
            if data_face in ("read_through", "read-through"):
                raise RuntimeError(f"backend is running data_face={data_face!r}; ingest sync oracle requires data_face='ingest'")
        rows = payload.get("dbnums") if isinstance(payload, dict) else []
        by_db = {int(r["dbnum"]): r for r in (rows or []) if isinstance(r, dict) and "dbnum" in r}
        all_synced = True
        for dbnum, target in required_sesnos.items():
            row = by_db.get(int(dbnum))
            if not row:
                all_synced = False
                break
            applied = int(row.get("applied_sesno") or 0)
            model = int(row.get("model_sesno") or 0)
            latest = int(row.get("file_latest_sesno") or 0)
            if applied < target or model < target or latest < target:
                all_synced = False
                break
            if applied != model or applied != latest:
                all_synced = False
                break
        if all_synced:
            return by_db
        if time.monotonic() >= deadline:
            summary = {db: {"target": tgt, "got": by_db.get(db)} for db, tgt in sorted(required_sesnos.items())}
            raise TimeoutError(f"backend /api/v1/dbnums did not sync within {timeout_sec}s: {summary}")
        sleep_fn(poll_interval_sec)


def find_matching_data_batch_tasks(
    tasks: list[dict[str, Any]],
    dbnum: int,
    ses_before: int,
    ses_after: int,
) -> list[dict[str, Any]]:
    """Return succeeded data_batch or cross-DB model_only tasks overlapping [ses_before + 1, ses_after]."""
    matched: list[dict[str, Any]] = []
    win_lo = int(ses_before) + 1
    win_hi = int(ses_after)
    for task in tasks:
        if not isinstance(task, dict):
            continue
        if task.get("kind") not in ("data_batch", "model_only") or task.get("state") != "succeeded":
            continue
        if int(task.get("dbnum") or -1) != int(dbnum):
            continue
        raw_start = task.get("start_sesno")
        raw_end = task.get("end_sesno")
        fallback_ses = task.get("sesno")
        start_s = int(raw_start if raw_start is not None else (fallback_ses or 0))
        end_s = int(raw_end if raw_end is not None else (fallback_ses or 0))
        if end_s >= win_lo and start_s <= win_hi:
            matched.append(task)
    return matched


def fetch_all_tasks(
    backend_url: str,
    *,
    http_fn: HttpFn | None = None,
    max_pages: int = 50,
) -> list[dict[str, Any]]:
    """Fetch paginated GET /api/v1/tasks?limit=160 pages without dropping tasks beyond 160."""
    fetch = http_fn or _default_http_json
    base = f"{backend_url.rstrip('/')}/api/v1/tasks?limit=160"
    all_tasks: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    cursor: str | None = None
    for page_idx in range(max_pages):
        url = base if cursor is None else f"{base}&before={urllib.parse.quote(cursor, safe='')}"
        payload = fetch(url)
        batch = payload.get("tasks") if isinstance(payload, dict) else []
        if not isinstance(batch, list) or not batch:
            break
        for idx, t in enumerate(batch):
            if not isinstance(t, dict):
                continue
            tid = str(t.get("task_id") or "")
            dedup_key = tid or f"__page{page_idx}_{idx}"
            if dedup_key not in seen_ids:
                seen_ids.add(dedup_key)
                all_tasks.append(t)
        has_more = bool(payload.get("has_more")) if isinstance(payload, dict) else False
        if not has_more:
            break
        nxt = next(
            (str(t.get("created_at") or "").strip() for t in reversed(batch) if isinstance(t, dict) and t.get("created_at")),
            "",
        )
        if not nxt or nxt == cursor:
            break
        cursor = nxt
    return all_tasks


def extract_backend_planned_roots(
    tasks: list[dict[str, Any]],
    dbnum: int,
    ses_before: int,
    ses_after: int | None = None,
) -> list[str]:
    """Return sorted unique root_refno values planned across overlapping succeeded data_batch tasks."""
    hi = int(ses_after) if ses_after is not None else int(ses_before)
    lo = int(ses_before) if ses_after is not None else max(0, int(ses_before) - 1)
    roots: set[str] = set()
    for task in find_matching_data_batch_tasks(tasks, dbnum, lo, hi):
        units = (task.get("result") or {}).get("units") or []
        for u in units:
            if isinstance(u, dict) and u.get("root_refno"):
                roots.add(compare_attrs.normalize_refno(str(u["root_refno"])))
    return sorted(roots)


def fetch_task_changes(
    backend_url: str,
    task_id: str,
    *,
    http_fn: HttpFn | None = None,
) -> list[dict[str, Any]]:
    fetch = http_fn or _default_http_json
    items: list[dict[str, Any]] = []
    cursor: int | None = 0
    while cursor is not None:
        qs = urllib.parse.urlencode({"cursor": str(cursor), "limit": "1000"})
        url = f"{backend_url.rstrip('/')}/api/v1/tasks/{urllib.parse.quote(task_id, safe='')}/changes?{qs}"
        page = fetch(url)
        if not isinstance(page, dict):
            break
        batch = page.get("items") or []
        items.extend([it for it in batch if isinstance(it, dict)])
        nxt = page.get("next_cursor")
        cursor = int(nxt) if nxt is not None else None
    return items


def query_room_edges(
    surreal_url: str,
    ns: str,
    db: str,
    user: str,
    password: str,
    *,
    surreal_fn: SurrealFn | None = None,
) -> tuple[list[tuple[str, str]], list[tuple[str, str]] | None]:
    """Query room_relate (and room_panel_relate when available) preserving duplicates."""
    exec_sql = surreal_fn or _default_surreal_sql
    sql = (
        "SELECT <string>in AS panel, <string>out AS member, room_num FROM room_relate; "
        "SELECT <string>in AS room, <string>out AS panel, room_num FROM room_panel_relate;"
    )
    resp = exec_sql(surreal_url, ns, db, user, password, sql)
    if not isinstance(resp, list) or not resp:
        raise RuntimeError(f"unexpected room_relate /sql response shape: {type(resp).__name__}")
    entry = resp[0]
    if not isinstance(entry, dict) or entry.get("status") != "OK":
        raise RuntimeError(f"room_relate query failed: {entry!r}")
    relate_edges: list[tuple[str, str]] = []
    for row in entry.get("result") or []:
        if not isinstance(row, dict):
            continue
        panel = str(row.get("panel") or "")
        member = str(row.get("member") or "")
        room_num = str(row.get("room_num") or "")
        relate_edges.append((f"{panel}->{member}", room_num))

    panel_edges: list[tuple[str, str]] | None = None
    if len(resp) >= 2:
        p_entry = resp[1]
        if not isinstance(p_entry, dict) or p_entry.get("status") != "OK":
            raise RuntimeError(f"room_panel_relate query failed: {p_entry!r}")
        panel_edges = []
        for row in p_entry.get("result") or []:
            if not isinstance(row, dict):
                continue
            room = str(row.get("room") or "")
            panel = str(row.get("panel") or "")
            room_num = str(row.get("room_num") or "")
            panel_edges.append((f"{room}->{panel}", room_num))
        panel_edges.sort()

    return sorted(relate_edges), panel_edges


def query_room_relate_edges(
    surreal_url: str,
    ns: str,
    db: str,
    user: str,
    password: str,
    *,
    surreal_fn: SurrealFn | None = None,
) -> list[tuple[str, str]]:
    relate_edges, _ = query_room_edges(
        surreal_url,
        ns,
        db,
        user,
        password,
        surreal_fn=surreal_fn,
    )
    return relate_edges


def trigger_rooms_rebuild(backend_url: str, *, http_fn: HttpFn | None = None) -> Any:
    fetch = http_fn or _default_http_json
    return fetch(
        f"{backend_url.rstrip('/')}/api/v1/rooms/rebuild",
        method="POST",
        body=b"{}",
        headers={"Content-Type": "application/json"},
        timeout=120.0,
    )


def wait_rooms_rebuild_settled(
    backend_url: str,
    prev_reinit: Any,
    *,
    timeout_sec: float = 120.0,
    poll_interval_sec: float = 1.0,
    http_fn: HttpFn | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> dict[str, Any]:
    """Poll GET /api/v1/health room_build.reinit until POST /api/v1/rooms/rebuild finishes."""
    fetch = http_fn or _default_http_json
    health_url = f"{backend_url.rstrip('/')}/api/v1/health"
    deadline = time.monotonic() + max(timeout_sec, 0.01)
    saw_running = False
    last_reinit: Any = prev_reinit
    while True:
        health = fetch(health_url)
        reinit = (health.get("room_build") or {}).get("reinit") if isinstance(health, dict) else None
        last_reinit = reinit
        if isinstance(reinit, dict):
            state = str(reinit.get("state") or "").lower()
            if state in ("failed", "interrupted"):
                raise RuntimeError(f"rooms rebuild {state}: {reinit.get('error') or reinit}")
            if state == "running":
                saw_running = True
            elif state == "succeeded" and (prev_reinit is None or reinit != prev_reinit or saw_running):
                return reinit
        if time.monotonic() >= deadline:
            raise TimeoutError(f"rooms rebuild did not settle within {timeout_sec}s: last_reinit={last_reinit!r}")
        sleep_fn(poll_interval_sec)


def _default_invoke_rvm_verify(
    *,
    rvm_verify_exe: str,
    snapshot: str,
    rvm: str,
    url: str,
    ns: str,
    db: str,
    user: str,
    password: str,
    report_path: Path,
    log_path: Path,
    allow_zero_compared: bool = False,
    blind_delegated: bool = False,
) -> dict[str, Any]:
    ps1 = _SUITE_DIR / "Invoke-PortableRvmVerify.ps1"
    cmd = [
        "pwsh",
        "-NoProfile",
        "-NonInteractive",
        "-File",
        str(ps1),
        "-RvmVerifyExe",
        rvm_verify_exe,
        "-Snapshot",
        snapshot,
        "-Rvm",
        rvm,
        "-Url",
        url,
        "-Namespace",
        ns,
        "-Database",
        db,
        "-User",
        user,
        "-Report",
        str(report_path),
        "-LogFile",
        str(log_path),
    ]
    if allow_zero_compared:
        cmd.append("-AllowZeroCompared")
    if blind_delegated:
        cmd.append("-BlindDelegated")
    child_env = dict(os.environ)
    if password:
        child_env["RVM_VERIFY_PASSWORD"] = password
    res = subprocess.run(cmd, capture_output=True, text=True, env=child_env, check=False)
    rep = json.loads(report_path.read_text(encoding="utf-8")) if report_path.is_file() else {}
    return {
        "exit_code": res.returncode,
        "report": rep,
        "stdout": _redact_text(res.stdout or "", password),
        "stderr": _redact_text(res.stderr or "", password),
    }


def _collect_required_sesnos(segments: list[dict[str, Any]]) -> dict[int, int]:
    req: dict[int, int] = {}
    for seg in segments:
        legs = list(seg.get("apply_steps") or [])
        if not legs and seg.get("apply_step"):
            legs.append(seg["apply_step"])
        if seg.get("restore_step"):
            legs.append(seg["restore_step"])
        for st in legs:
            if not isinstance(st, dict):
                continue
            sa = st.get("sesno_after") or {}
            for db_str, ses in sa.items():
                if ses is None:
                    continue
                dbnum = int(db_str)
                req[dbnum] = max(req.get(dbnum, 0), int(ses))
    return req


def _resolve_case_oracle_rule(case_meta: dict[str, Any], oracle_rules: dict[str, Any]) -> str | None:
    rules = oracle_rules.get("rules") or {}
    if not isinstance(rules, dict) or not rules:
        return None
    explicit = str(case_meta.get("oracle_rule") or "").strip()
    if explicit and explicit in rules:
        return explicit
    cid = str(case_meta.get("id") or "").lower()
    if "empty_equi" in rules and ("empty-equi" in cid or "empty_equi" in cid):
        return "empty_equi"
    if "nbox" in rules and "nbox" in cid:
        return "nbox"
    return None


def _verify_oracle_rule_in_surreal(
    *,
    rule_name: str,
    cid: str,
    case_meta: dict[str, Any],
    be_elements: dict[str, dict[str, Any]],
    surreal_url: str,
    surreal_ns: str,
    surreal_db: str,
    surreal_user: str,
    surreal_pass: str,
    surreal_fn: SurrealFn | None,
) -> list[str]:
    issues: list[str] = []
    exec_sql = surreal_fn or _default_surreal_sql
    if not be_elements:
        return [f"{cid} oracle_rule={rule_name}: no backend attributes recorded to locate target pe:{{id}}"]

    if rule_name == "empty_equi":
        equi_refs = [ref for ref, rec in be_elements.items() if str(rec.get("noun") or "").upper() == "EQUI"]
        targets = equi_refs or sorted(be_elements.keys())[:1]
        for ref in targets:
            rid = compare_attrs.normalize_refno(ref).replace("/", "_")
            if not re.fullmatch(r"\d+_\d+", rid):
                issues.append(f"{cid} oracle_rule=empty_equi: invalid target refno {ref!r}")
                continue
            sql = f"SELECT id FROM inst_relate WHERE in = pe:{rid} OR out = pe:{rid};"
            resp = exec_sql(surreal_url, surreal_ns, surreal_db, surreal_user, surreal_pass, sql)
            if not isinstance(resp, list) or not resp or resp[0].get("status") != "OK":
                issues.append(f"{cid} oracle_rule=empty_equi: inst_relate query failed for pe:{rid}: {resp!r}")
                continue
            rows = resp[0].get("result") or []
            if rows:
                issues.append(f"{cid} oracle_rule=empty_equi: empty EQUI pe:{rid} unexpectedly wrote {len(rows)} inst_relate row(s)")
    elif rule_name == "nbox":
        nbox_items = [(ref, rec) for ref, rec in be_elements.items() if str(rec.get("noun") or "").upper() == "NBOX"]
        if not nbox_items:
            nbox_items = sorted(be_elements.items())[:1]
        for ref, rec in nbox_items:
            rid = compare_attrs.normalize_refno(ref).replace("/", "_")
            if not re.fullmatch(r"\d+_\d+", rid):
                issues.append(f"{cid} oracle_rule=nbox: invalid target refno {ref!r}")
                continue
            host_raw = case_meta.get("host_refno") or (rec.get("attrs") or {}).get("OWNER")
            host_rid = compare_attrs.normalize_refno(host_raw).replace("/", "_") if host_raw else ""
            sql = f"SELECT id FROM inst_relate WHERE in = pe:{rid} OR out = pe:{rid};"
            if host_rid and host_rid != "0_0":
                if not re.fullmatch(r"\d+_\d+", host_rid):
                    issues.append(f"{cid} oracle_rule=nbox: invalid host_refno {host_raw!r}")
                    host_rid = ""
                else:
                    sql += f" SELECT id, booled FROM inst_relate WHERE in = pe:{host_rid} OR out = pe:{host_rid};"
            resp = exec_sql(surreal_url, surreal_ns, surreal_db, surreal_user, surreal_pass, sql)
            if not isinstance(resp, list) or not resp or resp[0].get("status") != "OK":
                issues.append(f"{cid} oracle_rule=nbox: inst_relate query failed for pe:{rid}: {resp!r}")
                continue
            nbox_rows = resp[0].get("result") or []
            if nbox_rows:
                issues.append(f"{cid} oracle_rule=nbox: NBOX pe:{rid} unexpectedly wrote {len(nbox_rows)} inst_relate row(s)")
            if host_rid and host_rid != "0_0":
                if len(resp) < 2 or resp[1].get("status") != "OK":
                    issues.append(f"{cid} oracle_rule=nbox: host inst_relate query failed for pe:{host_rid}")
                else:
                    host_rows = resp[1].get("result") or []
                    if not host_rows or not any(bool(r.get("booled")) for r in host_rows if isinstance(r, dict)):
                        issues.append(f"{cid} oracle_rule=nbox: host pe:{host_rid} has no booled inst_relate row")
    return issues


def _collect_exports(seg: dict[str, Any], multi_key: str, single_key: str) -> list[dict[str, Any]]:
    raw = seg.get(multi_key)
    if isinstance(raw, list) and raw:
        return [e for e in raw if isinstance(e, dict)]
    single = seg.get(single_key)
    if isinstance(single, dict):
        return [single]
    return []


def verify_backend_run(
    run_dir: Path,
    manifest_path: Path,
    backend_url: str,
    *,
    project: str = "",
    mdb: str = "",
    whitelist_path: Path | None = None,
    oracle_rules_path: Path | None = None,
    surreal_url: str = "",
    surreal_ns: str = "",
    surreal_db: str = "",
    dboption_path: Path | None = None,
    rvm_verify_exe: str = "",
    timeout_sec: float = 120.0,
    allow_zero_cases: bool = False,
    allow_empty_room_graph: bool = False,
    require_surreal: bool = False,
    require_rvm: bool = False,
    http_fn: HttpFn | None = None,
    attr_fn: Callable[[str, int, str, int], dict[str, Any]] | None = None,
    surreal_ingest_fn: Callable[..., dict[str, Any]] | None = None,
    surreal_sql_fn: SurrealFn | None = None,
    rvm_fn: RvmFn | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> dict[str, Any]:
    """Verify Stage B backend oracles for a completed Run-PortableIncrement run directory."""
    safe_backend_url = _sanitize_url(backend_url)
    safe_surreal_url = _sanitize_url(surreal_url)
    surreal_user, surreal_pass = _resolve_surreal_creds(dboption_path)
    failures: list[str] = []

    try:
        result_path = run_dir / "result.json"
        if not result_path.is_file():
            raise FileNotFoundError(f"missing result.json in {run_dir}")

        result = json.loads(result_path.read_text(encoding="utf-8"))
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        wl_file = whitelist_path or (_SUITE_DIR / "attr-whitelist.json")
        whitelist = json.loads(wl_file.read_text(encoding="utf-8"))
        rules_file = oracle_rules_path or (_SUITE_DIR / "portable" / "oracle-rules.json")
        oracle_rules = _load_oracle_rules(rules_file) if rules_file.is_file() else {}

        eff_project = project or str(result.get("project") or "")
        eff_mdb = mdb or str(result.get("mdb") or "")
        fetch = http_fn or _default_http_json
        fetch_attr = attr_fn or (
            lambda base, dbn, ref, ses: compare_attrs.fetch_backend_attributes_at(base, dbn, ref, ses)
        )
        ingest_parity = surreal_ingest_fn or compare_attrs.verify_surreal_ingest_parity
        run_rvm = rvm_fn or _default_invoke_rvm_verify
        has_surreal = bool(surreal_url and surreal_ns and surreal_db and surreal_user)

        if require_surreal and not has_surreal:
            failures.append("require_surreal set, but SurrealDB connection/credentials are missing")
        if require_rvm and not rvm_verify_exe:
            failures.append("require_rvm set, but rvm_verify_exe is not configured")

        steps: list[dict[str, Any]] = result.get("steps") or []
        cases_by_first_leg: dict[str, list[dict[str, Any]]] = {}
        for c in manifest.get("cases") or []:
            legs_raw = c.get("legs") or ([c.get("apply")] if c.get("apply") else [])
            first_leg = re.sub(r"@(?:[0-9+]+|primary|secondary|both)$", "", str(legs_raw[0])) if legs_raw else ""
            if first_leg:
                cases_by_first_leg.setdefault(first_leg, []).append(c)

        segments = _find_case_segments(steps, cases_by_first_leg)
        if len(segments) == 0 and not allow_zero_cases:
            failures.append("no manifest cases matched in run directory (0 cases verified)")
            return {
                "status": "fail",
                "run_dir": str(run_dir),
                "backend_url": safe_backend_url,
                "cases_verified": 0,
                "cases": [],
                "failures": failures,
            }

        req_sesnos = _collect_required_sesnos(segments)
        synced_dbnums = wait_backend_dbnums_synced(
            backend_url,
            req_sesnos,
            project=eff_project,
            mdb=eff_mdb,
            timeout_sec=timeout_sec,
            http_fn=fetch,
            sleep_fn=sleep_fn,
        )

        tasks = fetch_all_tasks(backend_url, http_fn=fetch)

        case_reports: list[dict[str, Any]] = []
        has_room_case = False
        has_nondeleted_room_case = False

        for seg in segments:
            c = seg["case"]
            cid = str(c["id"])
            oracle = str(c.get("oracle") or "rvm_and_attr")
            expected_net = str(c.get("expected_net") or "")
            allow_noop = bool(c.get("allow_noop_savework")) or expected_net == "unchanged"
            blind_delegated = bool(c.get("blind_delegated") or c.get("aabb_blind"))
            rule_name = _resolve_case_oracle_rule(c, oracle_rules)
            if oracle == "rvm_attr_room":
                has_room_case = True
                if expected_net != "deleted":
                    has_nondeleted_room_case = True

            legs_to_verify: list[tuple[str, dict[str, Any], bool, list[dict[str, Any]]]] = []
            apply_steps = list(seg.get("apply_steps") or ([seg["apply_step"]] if seg.get("apply_step") else []))
            apply_exports_by_leg: list[list[dict[str, Any]]] = list(seg.get("apply_exports") or [])
            post_apply_exports = _collect_exports(seg, "post_apply_exports", "post_apply_export")
            post_restore_exports = _collect_exports(seg, "post_restore_exports", "post_restore_export")
            for idx_leg, a_st in enumerate(apply_steps):
                is_final_apply = (idx_leg == len(apply_steps) - 1)
                leg_exps = (
                    apply_exports_by_leg[idx_leg]
                    if idx_leg < len(apply_exports_by_leg)
                    else (post_apply_exports if is_final_apply else [])
                )
                legs_to_verify.append((f"apply[{idx_leg}]", a_st, is_final_apply, leg_exps))
            if isinstance(seg.get("restore_step"), dict):
                legs_to_verify.append(("restore", seg["restore_step"], False, post_restore_exports))

            tri_verdicts: list[dict[str, Any]] = []
            attr_checked = 0
            checks_executed: list[str] = []
            checks_skipped: list[str] = []
            last_apply_be_elements: dict[str, dict[str, Any]] = {}

            for leg_label, leg_step, is_final_apply, leg_exports in legs_to_verify:
                sa = leg_step.get("sesno_after") or {}
                sb = leg_step.get("sesno_before") or {}
                refs_map: dict[str, str] = leg_step.get("refs") or {}
                intent_refnos = [compare_attrs.normalize_refno(str(v)) for v in refs_map.values() if str(v).strip()]

                if leg_step.get("kind") == "write" and not allow_noop and len(intent_refnos) == 0:
                    failures.append(f"{cid} {leg_label}: write step has 0 logged Q REF entries; refusing empty-refs false green")

                raw_dbs = leg_step.get("dbs")
                if isinstance(raw_dbs, str):
                    target_dbs = [int(raw_dbs)]
                elif isinstance(raw_dbs, list) and raw_dbs:
                    target_dbs = [int(d) for d in raw_dbs]
                else:
                    target_dbs = [int(k) for k in sorted(sa.keys()) if sa.get(k) is not None and sb.get(k) is not None and (int(sa[k]) > int(sb[k]) or allow_noop)]

                # Non-targeted companion DB check (C3 must NEVER advance secondary DB).
                target_db_set = set(target_dbs)
                for db_str in sorted(sa.keys()):
                    db_i = int(db_str)
                    if db_i in target_db_set or sa.get(db_str) is None or sb.get(db_str) is None:
                        continue
                    if cid == "C3-compre-hstu-xdb" and int(sa[db_str]) > int(sb[db_str]):
                        failures.append(f"{cid} {leg_label}: non-target DB {db_i} advanced {sb[db_str]}->{sa[db_str]}")

                deleted_refnos: set[str] = set()
                mutated_refnos: set[str] = set()
                step_changes_by_db: dict[int, dict[str, Any]] = {}
                pending_tri_inputs: list[dict[str, Any]] = []

                for db_i in target_dbs:
                    db_key = str(db_i)
                    if db_key not in sa or db_key not in sb or sa[db_key] is None or sb[db_key] is None:
                        continue
                    ses_b = int(sb[db_key])
                    ses_a = int(sa[db_key])
                    db_intent_refnos = [r for r in intent_refnos if dbnum_from_refno(r) == db_i]

                    matching_tasks = find_matching_data_batch_tasks(tasks, db_i, ses_b, ses_a)
                    if ses_a > ses_b and not matching_tasks:
                        failures.append(f"{cid} {leg_label}: DB {db_i} advanced {ses_b}->{ses_a} but no succeeded data_batch task found")

                    actual_refnos: set[str] = set()
                    db_deleted: set[str] = set()
                    db_mutated: set[str] = set()
                    rolled_up_root: dict[str, str] = {}
                    rolled_up_containers: set[str] = set()
                    no_model_refs: set[str] = set()
                    planned_roots: set[str] = set()

                    for task in matching_tasks:
                        for u in (task.get("result") or {}).get("units") or []:
                            if isinstance(u, dict) and u.get("root_refno"):
                                planned_roots.add(compare_attrs.normalize_refno(str(u["root_refno"])))
                        tid = str(task.get("task_id") or "")
                        if tid and task.get("changes_total") is not None:
                            for ch in fetch_task_changes(backend_url, tid, http_fn=fetch):
                                raw_r = ch.get("refno")
                                if not raw_r:
                                    continue
                                n_ref = compare_attrs.normalize_refno(str(raw_r))
                                actual_refnos.add(n_ref)
                                op = str(ch.get("op") or "").lower()
                                disp = str(ch.get("disposition") or "").lower()
                                if op == "deleted":
                                    db_deleted.add(n_ref)
                                if op != "opaque":
                                    db_mutated.add(n_ref)
                                if disp == "rolled_up":
                                    if ch.get("root_refno"):
                                        rolled_up_root[n_ref] = compare_attrs.normalize_refno(str(ch["root_refno"]))
                                    else:
                                        rolled_up_containers.add(n_ref)
                                elif disp == "no_model":
                                    no_model_refs.add(n_ref)

                    deleted_refnos |= db_deleted
                    mutated_refnos |= db_mutated
                    step_changes_by_db[db_i] = {
                        "ses_b": ses_b,
                        "ses_a": ses_a,
                        "actual_refnos": actual_refnos,
                        "rolled_up_root": rolled_up_root,
                        "rolled_up_containers": rolled_up_containers,
                        "no_model_refs": no_model_refs,
                    }

                    allow_no_model = (oracle == "attr_only" or expected_net == "unchanged")
                    if not allow_no_model:
                        bad_no_model = sorted(r for r in db_intent_refnos if r in no_model_refs)
                        if bad_no_model:
                            failures.append(f"{cid} {leg_label} db={db_i}: geometric write marked refno(s) as no_model: {bad_no_model}")

                    expected_planned = sorted({
                        rolled_up_root.get(r, r)
                        for r in db_intent_refnos
                        if not (allow_no_model and r in no_model_refs)
                        and not (r in rolled_up_containers and planned_roots)
                    })
                    expect_no_change_flag = (expected_net == "unchanged" or (allow_noop and ses_a == ses_b))
                    pending_tri_inputs.append({
                        "db_i": db_i,
                        "ses_b": ses_b,
                        "ses_a": ses_a,
                        "db_intent_refnos": db_intent_refnos,
                        "db_deleted": db_deleted,
                        "actual_refnos": actual_refnos,
                        "planned_roots": planned_roots,
                        "expected_planned": expected_planned,
                        "expect_no_change_flag": expect_no_change_flag,
                    })

                e3d_snap_file = run_dir / f"attrs-e3d-step{leg_step.get('index', 0)}.json"
                e3d_snap_data = (
                    json.loads(e3d_snap_file.read_text(encoding="utf-8"))
                    if e3d_snap_file.is_file()
                    else None
                )
                if e3d_snap_data is None and leg_exports:
                    merged_elements: dict[str, Any] = {}
                    saw_snapshot = False
                    saw_rvm_snapshot = False
                    for exp in leg_exports:
                        snap_path = (exp.get("snapshot") or {}).get("file") if isinstance(exp.get("snapshot"), dict) else None
                        if snap_path and Path(str(snap_path)).is_file():
                            try:
                                cand = json.loads(Path(str(snap_path)).read_text(encoding="utf-8"))
                            except (OSError, json.JSONDecodeError) as exc:
                                checks_skipped.append(f"{leg_label}:snapshot_parse_error:{Path(str(snap_path)).name}:{exc.__class__.__name__}")
                                continue
                            if isinstance(cand, dict) and isinstance(cand.get("elements"), dict):
                                merged_elements.update(cand["elements"])
                                saw_snapshot = True
                            elif isinstance(cand, dict) and isinstance(cand.get("members"), list):
                                saw_rvm_snapshot = True
                    if saw_snapshot:
                        e3d_snap_data = {"elements": merged_elements}
                    elif saw_rvm_snapshot:
                        checks_skipped.append(f"{leg_label}:e3d_attr_snapshot:rvm_snapshot_not_attr_dump")

                be_snap_elements: dict[str, Any] = {}
                leg_oracle_ok = True

                for elem_name, raw_refno in sorted(refs_map.items()):
                    norm_ref = compare_attrs.normalize_refno(str(raw_refno))
                    db_i = dbnum_from_refno(norm_ref)
                    ses_target = int(sa.get(str(db_i)) or max((int(v) for v in sa.values() if v is not None), default=0))
                    if ses_target <= 0:
                        continue
                    be_rec = fetch_attr(backend_url, db_i, norm_ref, ses_target)
                    be_snap_elements[norm_ref] = be_rec
                    attr_checked += 1

                    is_deleted = norm_ref in deleted_refnos
                    if is_deleted:
                        if bool(be_rec.get("exists", True)):
                            leg_oracle_ok = False
                            failures.append(f"{cid} {leg_label}: backend attributes-at still returns exists=true for deleted {elem_name} ({norm_ref}@{ses_target})")
                    else:
                        if not bool(be_rec.get("exists", True)):
                            leg_oracle_ok = False
                            failures.append(f"{cid} {leg_label}: backend attributes-at reports deleted/missing for {elem_name} ({norm_ref}@{ses_target})")
                        elif not be_rec.get("attrs"):
                            leg_oracle_ok = False
                            failures.append(f"{cid} {leg_label}: backend attributes-at returned empty attrs for {elem_name} ({norm_ref}@{ses_target})")

                    if has_surreal and (be_rec.get("noun") or is_deleted):
                        db_info = step_changes_by_db.get(db_i) or {}
                        ses_b_db = int(sb.get(str(db_i)) or 0)
                        is_mutated = norm_ref in mutated_refnos or norm_ref in (db_info.get("actual_refnos") or set())
                        eff_min_ses = (ses_b_db + 1) if is_mutated else 1
                        s_res = ingest_parity(
                            surreal_url,
                            surreal_ns,
                            surreal_db,
                            surreal_user,
                            surreal_pass,
                            norm_ref,
                            be_rec.get("noun") or "",
                            be_rec.get("persisted_attrs") or {},
                            ses_target,
                            not is_deleted,
                            whitelist,
                            expected_value_types=be_rec.get("value_types") or {},
                            expected_udas=be_rec.get("persisted_udas") or {},
                            min_sesno=eff_min_ses,
                            max_sesno=ses_target,
                            check_deleted_inst_relate=is_deleted,
                        )
                        if s_res.get("verdict") != "pass":
                            leg_oracle_ok = False
                            for issue in s_res.get("issues") or []:
                                failures.append(_redact_text(f"{cid} {leg_label}: surreal parity {elem_name}: {issue}", surreal_pass))
                    elif not has_surreal:
                        checks_skipped.append(f"{leg_label}:surreal_ingest({elem_name}):no_surreal_config")

                if is_final_apply and be_snap_elements:
                    last_apply_be_elements = be_snap_elements

                if e3d_snap_data is not None and be_snap_elements:
                    cmp_res = compare_attrs.compare_attribute_snapshots(
                        e3d_snap_data,
                        {"elements": be_snap_elements},
                        whitelist,
                    )
                    if cmp_res.get("verdict") != "pass":
                        leg_oracle_ok = False
                        failures.append(
                            f"{cid} {leg_label}: E3D vs backend attribute mismatch: "
                            f"mismatches={cmp_res.get('mismatches')}, "
                            f"missing_in_backend={cmp_res.get('missing_in_backend')}, "
                            f"extra_in_backend={cmp_res.get('extra_in_backend')}"
                        )
                    checks_executed.append(f"{leg_label}:e3d_attr_snapshot")

                for t_in in pending_tri_inputs:
                    db_i = t_in["db_i"]
                    tri = verify_tri_party.reconcile_window(
                        sesno_before=t_in["ses_b"],
                        sesno_after=t_in["ses_a"],
                        pml_intent_refnos=t_in["db_intent_refnos"],
                        db_actual_refnos=sorted(t_in["actual_refnos"]),
                        backend_planned_refnos=sorted(t_in["planned_roots"]),
                        oracle_passed=leg_oracle_ok,
                        expect_no_change=t_in["expect_no_change_flag"],
                    )
                    if tri["verdict"] == "planner_bug" and set(t_in["expected_planned"]).issubset(t_in["planned_roots"]):
                        tri = (
                            {
                                "verdict": "ok",
                                "sesno_delta": t_in["ses_a"] - t_in["ses_b"],
                                "reason": "tri-party aligned (leaf refs rolled up to delivery unit roots)",
                            }
                            if leg_oracle_ok
                            else {
                                "verdict": "gen_or_ingest_bug",
                                "sesno_delta": t_in["ses_a"] - t_in["ses_b"],
                                "reason": "PML intent, DB session, and backend plan aligned, but attribute/ingest oracle failed",
                            }
                        )
                    tri_verdicts.append({"leg": leg_label, "dbnum": db_i, **tri})
                    if tri["verdict"] != "ok":
                        failures.append(f"{cid} {leg_label} db={db_i}: tri-party failed ({tri['verdict']}: {tri['reason']})")

                    if is_final_apply and expected_net == "deleted" and t_in["db_intent_refnos"]:
                        if not any(r in t_in["db_deleted"] for r in t_in["db_intent_refnos"]):
                            failures.append(f"{cid} {leg_label} db={db_i}: expected_net='deleted' but no ref in {sorted(t_in['db_intent_refnos'])} has op='deleted' in task changes ({sorted(t_in['db_deleted'])})")

                checks_executed.append(f"{leg_label}:tri_party")

            has_restore_step = isinstance(seg.get("restore_step"), dict)
            if rule_name and has_surreal and expected_net != "deleted" and not has_restore_step:
                rule_issues = _verify_oracle_rule_in_surreal(
                    rule_name=rule_name,
                    cid=cid,
                    case_meta=c,
                    be_elements=last_apply_be_elements,
                    surreal_url=surreal_url,
                    surreal_ns=surreal_ns,
                    surreal_db=surreal_db,
                    surreal_user=surreal_user,
                    surreal_pass=surreal_pass,
                    surreal_fn=surreal_sql_fn,
                )
                checks_executed.append(f"oracle_rule:{rule_name}")
                if rule_issues:
                    for issue in rule_issues:
                        failures.append(_redact_text(issue, surreal_pass))
                    for tv in tri_verdicts:
                        if str(tv.get("leg") or "").startswith("apply") and tv.get("verdict") == "ok":
                            tv["verdict"] = "gen_or_ingest_bug"
                            tv["reason"] = f"oracle-rules.json check failed ({rule_name})"
            elif rule_name and has_surreal and has_restore_step:
                checks_skipped.append(f"oracle_rule:{rule_name}:superseded_by_post_restore_state")
            elif rule_name and not has_surreal:
                checks_skipped.append(f"oracle_rule:{rule_name}:no_surreal_config")

            if blind_delegated and attr_checked == 0:
                failures.append(f"{cid}: blind_delegated case requires attribute parity (attr_checked=0)")

            # Verify only the exports aligned with the final SurrealDB state after all legs complete.
            rvm_runs: list[dict[str, Any]] = []
            if oracle in ("rvm_and_attr", "rvm_attr_room"):
                export_jobs: list[tuple[str, dict[str, Any], bool]] = []
                if post_restore_exports or has_restore_step:
                    for idx, _exp in enumerate(post_apply_exports):
                        checks_skipped.append(f"rvm_verify:apply[{idx}]:superseded_by_post_restore_state")
                    restore_allow_zero = (expected_net == "cancelled" or rule_name == "empty_equi")
                    export_jobs = [
                        (f"restore[{idx}]", exp, restore_allow_zero)
                        for idx, exp in enumerate(post_restore_exports)
                    ]
                else:
                    apply_allow_zero = (expected_net == "deleted" or rule_name == "empty_equi")
                    export_jobs = [
                        (f"apply[{idx}]", exp, apply_allow_zero)
                        for idx, exp in enumerate(post_apply_exports)
                    ]
                for exp_label, exp_obj, allow_zero in export_jobs:
                    snap_info = exp_obj.get("snapshot") if isinstance(exp_obj, dict) else None
                    rvm_file = exp_obj.get("rvm") if isinstance(exp_obj, dict) else None
                    if rvm_verify_exe and has_surreal and isinstance(snap_info, dict) and snap_info.get("file") and rvm_file:
                        tag = f"{cid}-{exp_label.replace('[', '-').replace(']', '')}"
                        rep_file = run_dir / f"rvm-verify-{tag}.json"
                        log_file = run_dir / f"rvm-verify-{tag}.log"
                        r_out = run_rvm(
                            rvm_verify_exe=rvm_verify_exe,
                            snapshot=str(snap_info["file"]),
                            rvm=str(rvm_file),
                            url=surreal_url,
                            ns=surreal_ns,
                            db=surreal_db,
                            user=surreal_user,
                            password=surreal_pass,
                            report_path=rep_file,
                            log_path=log_file,
                            allow_zero_compared=allow_zero,
                            blind_delegated=blind_delegated,
                        )
                        redacted_rep = json.loads(_redact_text(json.dumps(r_out.get("report") or {}), surreal_pass))
                        rvm_runs.append({
                            "leg": exp_label,
                            "element": exp_obj.get("element"),
                            "exit_code": r_out.get("exit_code"),
                            "report": redacted_rep,
                        })
                        checks_executed.append(f"rvm_verify:{exp_label}")
                        if int(r_out.get("exit_code", 2)) != 0:
                            failures.append(_redact_text(f"{cid} {exp_label}: RVM verify failed (exit={r_out.get('exit_code')}): {redacted_rep}", surreal_pass))
                            leg_prefix = "restore" if exp_label.startswith("restore") else "apply"
                            for tv in tri_verdicts:
                                if str(tv.get("leg") or "").startswith(leg_prefix) and tv.get("verdict") == "ok":
                                    tv["verdict"] = "gen_or_ingest_bug"
                                    tv["reason"] = f"RVM verification failed on {exp_label}"
                    else:
                        checks_skipped.append(f"rvm_verify:{exp_label}:missing_inputs(exe={bool(rvm_verify_exe)},surreal={has_surreal},snap={bool(snap_info)},rvm={bool(rvm_file)})")
                if require_rvm and not rvm_runs:
                    failures.append(f"{cid}: require_rvm set, but 0 RVM exports were verified (checks_skipped={[s for s in checks_skipped if s.startswith('rvm_verify')]})")

            rvm_res_summary = rvm_runs[0] if rvm_runs else None

            case_reports.append({
                "id": cid,
                "oracle": oracle,
                "tri_party": tri_verdicts,
                "attr_checked": attr_checked,
                "checks_executed": checks_executed,
                "checks_skipped": sorted(set(checks_skipped)),
                "rvm": rvm_res_summary,
                "rvm_runs": rvm_runs,
            })

        # M16 room edge multiset equality check across room_relate + room_panel_relate vs rooms/rebuild
        room_report: dict[str, Any] | None = None
        if has_room_case:
            if not has_surreal:
                failures.append("M16 room_relate verification requires SurrealDB connection/credentials, refusing silent skip")
            else:
                inc_relate, inc_panel = query_room_edges(
                    surreal_url,
                    surreal_ns,
                    surreal_db,
                    surreal_user,
                    surreal_pass,
                    surreal_fn=surreal_sql_fn,
                )
                prev_health = fetch(f"{backend_url.rstrip('/')}/api/v1/health")
                prev_reinit = (prev_health.get("room_build") or {}).get("reinit") if isinstance(prev_health, dict) else None
                trigger_rooms_rebuild(backend_url, http_fn=fetch)
                wait_rooms_rebuild_settled(
                    backend_url,
                    prev_reinit,
                    timeout_sec=timeout_sec,
                    http_fn=fetch,
                    sleep_fn=sleep_fn,
                )
                reb_relate, reb_panel = query_room_edges(
                    surreal_url,
                    surreal_ns,
                    surreal_db,
                    surreal_user,
                    surreal_pass,
                    surreal_fn=surreal_sql_fn,
                )
                relate_rep = compare_attrs.compare_room_edges(inc_relate, reb_relate)
                panel_rep = (
                    compare_attrs.compare_room_edges(inc_panel, reb_panel)
                    if (inc_panel is not None and reb_panel is not None)
                    else None
                )
                if relate_rep.get("verdict") != "pass":
                    failures.append(
                        f"M16 room_relate mismatch vs rebuild: extra={relate_rep.get('extra_in_incremental')} missing={relate_rep.get('missing_in_incremental')}"
                    )
                if panel_rep is not None and panel_rep.get("verdict") != "pass":
                    failures.append(
                        f"M16 room_panel_relate mismatch vs rebuild: extra={panel_rep.get('extra_in_incremental')} missing={panel_rep.get('missing_in_incremental')}"
                    )
                empty_room_graph = bool(
                    has_nondeleted_room_case
                    and not allow_empty_room_graph
                    and not inc_relate
                    and not reb_relate
                    and not (inc_panel or reb_panel)
                )
                if empty_room_graph:
                    failures.append("M16 empty room graph (refusing [] == [] false green; check if teardown/restore cleared the scene)")
                room_report = {
                    **relate_rep,
                    "room_panel_relate": panel_rep,
                    "verdict": "pass"
                    if (
                        not empty_room_graph
                        and relate_rep.get("verdict") == "pass"
                        and (panel_rep is None or panel_rep.get("verdict") == "pass")
                    )
                    else "fail",
                }

        return {
            "status": "pass" if not failures else "fail",
            "run_dir": str(run_dir),
            "backend_url": safe_backend_url,
            "surreal_url": safe_surreal_url,
            "synced_dbnums": sorted(synced_dbnums.keys()),
            "cases_verified": len(case_reports),
            "cases": case_reports,
            "room_parity": room_report,
            "failures": [_redact_text(str(f), surreal_pass) for f in failures],
        }
    except Exception as exc:
        failures.append(_redact_text(f"Stage B verification error: {exc}", surreal_pass))
        return {
            "status": "fail",
            "run_dir": str(run_dir),
            "backend_url": safe_backend_url,
            "surreal_url": safe_surreal_url,
            "cases_verified": 0,
            "cases": [],
            "failures": failures,
        }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Verify Stage B backend oracles for Run-PortableIncrement.")
    ap.add_argument("--run-dir", required=True, type=Path)
    ap.add_argument(
        "--manifest",
        type=Path,
        default=_SUITE_DIR / "portable" / "portable-manifest.json",
    )
    ap.add_argument("--backend-url", required=True)
    ap.add_argument("--project", default="")
    ap.add_argument("--mdb", default="")
    ap.add_argument("--surreal-url", default="")
    ap.add_argument("--surreal-ns", default="")
    ap.add_argument("--surreal-db", default="")
    ap.add_argument("--dboption", type=Path, default=None)
    ap.add_argument("--rvm-verify-exe", default="")
    ap.add_argument("--timeout-sec", type=float, default=120.0)
    ap.add_argument("--allow-zero-cases", action="store_true")
    ap.add_argument("--allow-empty-room-graph", action="store_true")
    ap.add_argument("--require-surreal", action="store_true")
    ap.add_argument("--require-rvm", action="store_true")
    ap.add_argument("--report", type=Path, default=None)
    args = ap.parse_args(argv)

    rep = verify_backend_run(
        args.run_dir,
        args.manifest,
        args.backend_url,
        project=args.project,
        mdb=args.mdb,
        surreal_url=args.surreal_url,
        surreal_ns=args.surreal_ns,
        surreal_db=args.surreal_db,
        dboption_path=args.dboption,
        rvm_verify_exe=args.rvm_verify_exe,
        timeout_sec=args.timeout_sec,
        allow_zero_cases=args.allow_zero_cases,
        allow_empty_room_graph=args.allow_empty_room_graph,
        require_surreal=args.require_surreal,
        require_rvm=args.require_rvm,
    )
    rendered = json.dumps(rep, ensure_ascii=False, indent=2) + "\n"
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(rendered, encoding="utf-8")
    sys.stdout.write(rendered)
    return 0 if rep["status"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
