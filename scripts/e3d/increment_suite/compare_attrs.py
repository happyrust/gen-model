#!/usr/bin/env python3
"""Portable WP-3 attribute comparator, hybrid backend reader, M16 room check, and Tier-1 mutation gate.

Pure stdlib Python 3. Never prints passwords or auth headers.
"""

from __future__ import annotations

import argparse
import base64
from collections import Counter
import copy
import json
import math
import pathlib
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any


# Fallback comparison rules for non-whitelisted nouns and UDAs.
COMMON_ATTR_RULES: dict[str, str] = {
    "POS": "mm_tol",
    "HPOS": "mm_tol",
    "TPOS": "mm_tol",
    "APOS": "mm_tol",
    "LPOS": "mm_tol",
    "PPOS": "mm_tol",
    "ZDIS": "mm_tol",
    "ORI": "ori_matrix",
    "BANG": "deg_tol",
    "ANGL": "deg_tol",
    "HDIR": "dir_vec",
    "TDIR": "dir_vec",
    "DIR": "dir_vec",
    "OWNER": "ref",
    "HREF": "ref",
    "TREF": "ref",
    "SPRE": "ref",
    "CATR": "ref",
    "CREF": "ref",
    "LSTU": "ref",
    "HSTU": "ref",
    "COMPRE": "ref",
    "POSS": "mm_tol",
    "POSE": "mm_tol",
    "JOIS": "ref",
    "JOIE": "ref",
    "STAREF": "ref",
    "ENDREF": "ref",
    "CFRA": "ref_array",
    "PFRE": "ref",
    "BFORI": "ori_matrix",
    "POSREF": "ref",
    "DESP": "float_tol",
}


# ── Orientation & coordinate math ────────────────────────────────────────────────

_AXIS_MAP: dict[str, tuple[float, float, float]] = {
    "E": (1.0, 0.0, 0.0),
    "W": (-1.0, 0.0, 0.0),
    "N": (0.0, 1.0, 0.0),
    "S": (0.0, -1.0, 0.0),
    "U": (0.0, 0.0, 1.0),
    "D": (0.0, 0.0, -1.0),
}


def _norm3(v: tuple[float, float, float]) -> tuple[float, float, float]:
    n = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
    if n < 1e-12:
        raise ValueError(f"zero vector: {v}")
    return (v[0] / n, v[1] / n, v[2] / n)


def _cross3(a: tuple[float, float, float], b: tuple[float, float, float]) -> tuple[float, float, float]:
    return (
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    )


def parse_e3d_dir(expr: str) -> tuple[float, float, float]:
    """Parse E3D direction strings such as 'N', 'W 30 N', 'N 45 U', 'E 10 S 5 D'."""
    tokens = expr.strip().upper().split()
    if not tokens:
        raise ValueError("empty E3D direction")
    if tokens[0] not in _AXIS_MAP:
        raise ValueError(f"unsupported E3D axis token: {tokens[0]}")
    v = _AXIS_MAP[tokens[0]]
    i = 1
    while i + 1 < len(tokens):
        deg = float(tokens[i])
        axis2 = tokens[i + 1]
        if axis2 not in _AXIS_MAP:
            raise ValueError(f"unsupported E3D secondary axis token: {axis2}")
        rad = math.radians(deg)
        u = _AXIS_MAP[axis2]
        v = _norm3((
            v[0] * math.cos(rad) + u[0] * math.sin(rad),
            v[1] * math.cos(rad) + u[1] * math.sin(rad),
            v[2] * math.cos(rad) + u[2] * math.sin(rad),
        ))
        i += 2
    return _norm3(v)


def e3d_ori_to_matrix(expr: str) -> list[list[float]]:
    """Convert E3D 'Y IS <dir> AND Z IS <dir>' (or X/Y/Z pairs) to a 3x3 column-basis rotation matrix."""
    m = re.match(
        r"^\s*([XYZ])\s+IS\s+(.+?)\s+AND\s+([XYZ])\s+IS\s+(.+?)\s*$",
        expr.strip(),
        flags=re.IGNORECASE,
    )
    if not m:
        raise ValueError(f"cannot parse E3D ORI string: {expr!r}")
    a1, d1, a2, d2 = m.group(1).upper(), parse_e3d_dir(m.group(2)), m.group(3).upper(), parse_e3d_dir(m.group(4))
    axes: dict[str, tuple[float, float, float]] = {a1: d1, a2: d2}
    if "X" not in axes:
        axes["X"] = _norm3(_cross3(axes["Y"], axes["Z"]))
    elif "Y" not in axes:
        axes["Y"] = _norm3(_cross3(axes["Z"], axes["X"]))
    elif "Z" not in axes:
        axes["Z"] = _norm3(_cross3(axes["X"], axes["Y"]))
    x, y, z = axes["X"], axes["Y"], axes["Z"]
    return [
        [x[0], y[0], z[0]],
        [x[1], y[1], z[1]],
        [x[2], y[2], z[2]],
    ]


def euler_deg_to_matrix(rx_deg: float, ry_deg: float, rz_deg: float) -> list[list[float]]:
    """Compute Rz(rz) * Ry(ry) * Rx(rx) matching vendor/e3d-model/src/transform.rs:61-65."""
    cx, sx = math.cos(math.radians(rx_deg)), math.sin(math.radians(rx_deg))
    cy, sy = math.cos(math.radians(ry_deg)), math.sin(math.radians(ry_deg))
    cz, sz = math.cos(math.radians(rz_deg)), math.sin(math.radians(rz_deg))
    return [
        [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
        [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
        [-sy, cy * sx, cy * cx],
    ]


def rotation_angle_diff_deg(m1: list[list[float]], m2: list[list[float]]) -> float:
    """Geodesic angle in degrees between two 3x3 rotation matrices."""
    trace = sum(m1[r][c] * m2[r][c] for r in range(3) for c in range(3))
    cos_val = max(-1.0, min(1.0, (trace - 1.0) * 0.5))
    return math.degrees(math.acos(cos_val))


def parse_e3d_pos(expr: Any) -> list[float]:
    """Parse E3D position string like 'E 1000mm N -500mm U 250mm' or [x, y, z] -> [E, N, U] in mm."""
    if isinstance(expr, (list, tuple)) and len(expr) == 3:
        return [float(expr[0]), float(expr[1]), float(expr[2])]
    if not isinstance(expr, str):
        raise ValueError(f"unsupported POS value: {expr!r}")
    s = re.sub(r"\s+WRT\s+.*$", "", expr.strip(), flags=re.IGNORECASE)
    vec = [0.0, 0.0, 0.0]
    matches = re.findall(r"([ENSWUD])\s*(-?\d+(?:\.\d+)?)\s*(?:mm)?", s, flags=re.IGNORECASE)
    if not matches:
        raise ValueError(f"cannot parse E3D POS: {expr!r}")
    for axis, raw_num in matches:
        val = float(raw_num)
        ax = axis.upper()
        if ax == "E":
            vec[0] += val
        elif ax == "W":
            vec[0] -= val
        elif ax == "N":
            vec[1] += val
        elif ax == "S":
            vec[1] -= val
        elif ax == "U":
            vec[2] += val
        elif ax == "D":
            vec[2] -= val
    return vec


def normalize_refno(val: Any) -> str:
    """Normalize '=24384/26549', 'pe:24384_26549', 'EQUI:24384_26549', '24384/26549' -> '24384/26549'."""
    if val is None:
        return "0/0"
    s = str(val).strip()
    if not s or s.upper() in ("UNSET", "NULREF", "NONE"):
        return "0/0"
    m = re.search(r"(\d+)[/_](\d+)$", s)
    if m:
        return f"{int(m.group(1))}/{int(m.group(2))}"
    return s


def normalize_ori_matrix(val: Any) -> list[list[float]]:
    if isinstance(val, (list, tuple)) and len(val) == 3 and not isinstance(val[0], (list, tuple)):
        return euler_deg_to_matrix(float(val[0]), float(val[1]), float(val[2]))
    if isinstance(val, str):
        return e3d_ori_to_matrix(val)
    raise ValueError(f"unsupported ORI representation: {val!r}")


# ── Whitelist attribute comparison ───────────────────────────────────────────────

def compare_single_attr(
    rule: str,
    e3d_val: Any,
    backend_val: Any,
    tolerances: dict[str, float],
) -> tuple[bool, str]:
    if rule == "exact":
        e_str = "" if e3d_val is None else str(e3d_val).strip()
        b_str = "" if backend_val is None else str(backend_val).strip()
        if e_str == b_str:
            return True, "exact"
        return False, f"exact mismatch: e3d={e_str!r} vs backend={b_str!r}"

    if rule == "ref_array" or (
        rule == "ref"
        and (isinstance(e3d_val, (list, tuple)) or isinstance(backend_val, (list, tuple)))
    ):
        return _compare_by_value_type("ref-array", e3d_val, backend_val, tolerances)

    if rule == "ref":
        e_ref = normalize_refno(e3d_val)
        b_ref = normalize_refno(backend_val)
        if e_ref == b_ref:
            return True, "ref"
        return False, f"ref mismatch: e3d={e_ref!r} vs backend={b_ref!r}"

    if rule == "mm_tol":
        tol = float(tolerances.get("mm_tol", 1.0))
        if isinstance(e3d_val, (int, float)) and isinstance(backend_val, (int, float)):
            diff = abs(float(e3d_val) - float(backend_val))
            return (diff <= tol, f"delta_mm={diff:.4f}")
        if isinstance(e3d_val, str) and re.fullmatch(r"\s*-?\d+(?:\.\d+)?\s*(?:mm)?\s*", e3d_val, re.I):
            ev = float(re.sub(r"mm", "", e3d_val, flags=re.I).strip())
            bv = float(backend_val)
            diff = abs(ev - bv)
            return (diff <= tol, f"delta_mm={diff:.4f}")
        ev3 = parse_e3d_pos(e3d_val)
        bv3 = parse_e3d_pos(backend_val)
        diffs = [abs(ev3[i] - bv3[i]) for i in range(3)]
        mx = max(diffs)
        return (mx <= tol, f"max_pos_delta_mm={mx:.4f} e3d={ev3} backend={bv3}")

    if rule in ("deg_tol", "float_tol"):
        tol = float(tolerances.get(rule, 0.05))
        if isinstance(e3d_val, (list, tuple)) and isinstance(backend_val, (list, tuple)):
            if len(e3d_val) != len(backend_val):
                return False, f"len mismatch {len(e3d_val)} vs {len(backend_val)}"
            mx = max((abs(float(a) - float(b)) for a, b in zip(e3d_val, backend_val)), default=0.0)
            return (mx <= tol, f"max_delta={mx:.4f}")
        diff = abs(float(e3d_val) - float(backend_val))
        return (diff <= tol, f"delta={diff:.4f}")

    if rule == "ori_matrix":
        tol = float(tolerances.get("ori_deg_tol", 0.05))
        m1 = normalize_ori_matrix(e3d_val)
        m2 = normalize_ori_matrix(backend_val)
        ang = rotation_angle_diff_deg(m1, m2)
        return (ang <= tol, f"ori_angle_diff_deg={ang:.4f}")

    if rule == "dir_vec":
        tol = float(tolerances.get("ori_deg_tol", 0.05))
        v1 = parse_e3d_dir(e3d_val) if isinstance(e3d_val, str) else _norm3(tuple(float(x) for x in e3d_val))
        v2 = parse_e3d_dir(backend_val) if isinstance(backend_val, str) else _norm3(tuple(float(x) for x in backend_val))
        dot = max(-1.0, min(1.0, v1[0] * v2[0] + v1[1] * v2[1] + v1[2] * v2[2]))
        ang = math.degrees(math.acos(dot))
        return (ang <= tol, f"dir_angle_diff_deg={ang:.4f}")

    return False, f"unknown compare rule: {rule}"


def compare_attribute_snapshots(
    e3d_snapshot: dict[str, Any],
    backend_snapshot: dict[str, Any],
    whitelist: dict[str, Any],
) -> dict[str, Any]:
    """Compare element-keyed E3D and backend attribute maps using whitelist rules."""
    tolerances = whitelist.get("tolerances", {})
    nouns_wl = whitelist.get("nouns", {})

    e3d_elems = e3d_snapshot.get("elements", {})
    be_elems = backend_snapshot.get("elements", {})

    missing_in_backend: list[str] = []
    extra_in_backend: list[str] = []
    mismatches: list[dict[str, Any]] = []
    checked_fields = 0
    checked_uda_fields = 0

    for key in sorted(e3d_elems.keys()):
        e_rec = e3d_elems[key]
        e_exists = bool(e_rec.get("exists", True))
        b_rec = be_elems.get(key)
        if not e_exists:
            if b_rec and bool(b_rec.get("exists", True)):
                mismatches.append({
                    "element": key,
                    "field": "__exists__",
                    "detail": "expected deleted (exists=false) but backend still has element",
                })
            continue
        if b_rec is None or not bool(b_rec.get("exists", True)):
            missing_in_backend.append(key)
            continue

        noun = str(e_rec.get("noun") or b_rec.get("noun") or "").upper()
        wl_attrs = nouns_wl.get(noun, {}).get("attributes", {})
        e_attrs = e_rec.get("attrs", {})
        b_attrs = b_rec.get("attrs", {})

        for attr_name, e_val in sorted(e_attrs.items()):
            canon = "OWNER" if attr_name == "OWNE" else attr_name
            is_uda = canon.startswith(":")
            if wl_attrs and not is_uda and canon not in wl_attrs:
                continue
            rule = wl_attrs.get(canon, {}).get("compare_rule") or COMMON_ATTR_RULES.get(canon, "exact")
            if canon not in b_attrs:
                # Unnamed element rule: backend omits NAME when empty
                if canon == "NAME" and (e_val is None or str(e_val).strip() == ""):
                    checked_fields += 1
                    continue
                mismatches.append({
                    "element": key,
                    "noun": noun,
                    "field": canon,
                    "detail": f"missing_in_backend (e3d={e_val!r})",
                })
                continue
            b_val = b_attrs[canon]
            try:
                ok, detail = compare_single_attr(rule, e_val, b_val, tolerances)
            except Exception as exc:
                ok, detail = False, f"parse_error: {exc}"
            checked_fields += 1
            if is_uda:
                checked_uda_fields += 1
            if not ok:
                mismatches.append({
                    "element": key,
                    "noun": noun,
                    "field": canon,
                    "rule": rule,
                    "detail": detail,
                })

    for key in sorted(be_elems.keys()):
        if key not in e3d_elems and bool(be_elems[key].get("exists", True)):
            extra_in_backend.append(key)

    passed = (
        len(missing_in_backend) == 0
        and len(extra_in_backend) == 0
        and len(mismatches) == 0
    )
    return {
        "verdict": "pass" if passed else "fail",
        "elements_e3d": len(e3d_elems),
        "elements_backend": len(be_elems),
        "checked_fields": checked_fields,
        "checked_uda_fields": checked_uda_fields,
        "missing_in_backend": missing_in_backend,
        "extra_in_backend": extra_in_backend,
        "mismatched_fields": len(mismatches),
        "mismatches": mismatches,
    }


# ── Hybrid backend fetcher (attributes-at + optional SurrealDB ingest check) ────

def _http_json(url: str, method: str = "GET", body: bytes | None = None, headers: dict[str, str] | None = None, timeout: float = 15.0) -> Any:
    req = urllib.request.Request(url, data=body, headers=headers or {}, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_backend_attributes_at(api_base: str, dbnum: int, refno: str, sesno: int) -> dict[str, Any]:
    """Fetch pinned attributes from GET /api/v1/element/attributes-at (read-only, skipped-pinned)."""
    norm = normalize_refno(refno)
    qs = urllib.parse.urlencode({"dbnum": str(dbnum), "refno": norm, "sesno": str(sesno)})
    url = f"{api_base.rstrip('/')}/api/v1/element/attributes-at?{qs}"
    raw = _http_json(url)
    exists = bool(raw.get("exists", True))
    attrs: dict[str, Any] = {}
    persisted: dict[str, Any] = {}
    persisted_udas: dict[str, Any] = {}
    value_types: dict[str, str] = {}
    for item in raw.get("attributes", []):
        raw_name = str(item.get("name", "")).upper()
        if not raw_name:
            continue
        is_uda = bool(item.get("is_uda", False))
        name = f":{raw_name}" if (is_uda and not raw_name.startswith(":")) else raw_name
        val = item.get("value")
        vtype = str(item.get("value_type") or "").lower()
        attrs[name] = val
        if vtype:
            value_types[name] = vtype
        origin = item.get("origin")
        if origin in ("stored", "explicit"):
            persisted[name] = val
        elif origin == "uda-stored":
            persisted_udas[name] = val
    return {
        "exists": exists,
        "noun": str(raw.get("noun") or "").upper(),
        "refno": norm,
        "sesno": raw.get("sesno", sesno),
        "attrs": attrs,
        "value_types": value_types,
        "persisted_attrs": persisted,
        "persisted_udas": persisted_udas,
    }


def _read_dboption_creds(dboption_path: pathlib.Path) -> tuple[str, str]:
    txt = dboption_path.read_text(encoding="utf-8", errors="replace")
    user, pwd = "", ""
    for line in txt.splitlines():
        m_u = re.match(r'^\s*v_user\s*=\s*["\']([^"\']*)["\']', line)
        if m_u:
            user = m_u.group(1)
        m_p = re.match(r'^\s*v_password\s*=\s*["\']([^"\']*)["\']', line)
        if m_p:
            pwd = m_p.group(1)
    return user, pwd


def _compare_by_value_type(
    vtype: str,
    expected_val: Any,
    got_val: Any,
    tolerances: dict[str, float],
) -> tuple[bool, str]:
    if vtype == "ref":
        return compare_single_attr("ref", expected_val, got_val, tolerances)
    if vtype == "ref-array":
        if not isinstance(expected_val, (list, tuple)) or not isinstance(got_val, (list, tuple)):
            return False, f"ref-array shape mismatch: expected={expected_val!r} got={got_val!r}"
        if len(expected_val) != len(got_val):
            return False, f"ref-array length mismatch: expected={len(expected_val)} got={len(got_val)}"
        for idx, (ev, gv) in enumerate(zip(expected_val, got_val)):
            ok, detail = compare_single_attr("ref", ev, gv, tolerances)
            if not ok:
                return False, f"[{idx}] {detail}"
        return True, "ref-array"
    if vtype == "real":
        return compare_single_attr("float_tol", expected_val, got_val, tolerances)
    if vtype == "vec3":
        return compare_single_attr("mm_tol", expected_val, got_val, tolerances)
    if vtype == "real-array":
        if not isinstance(expected_val, list) or not isinstance(got_val, list):
            return False, f"real-array shape mismatch: expected={expected_val!r} got={got_val!r}"
        if len(expected_val) != len(got_val):
            return False, f"real-array length mismatch: expected={len(expected_val)} got={len(got_val)}"
        tol = float(tolerances.get("float_tol", 0.01))
        for idx, (ev, gv) in enumerate(zip(expected_val, got_val)):
            diff = abs(float(ev) - float(gv))
            if diff > tol:
                return False, f"[{idx}] delta={diff:.5f} > {tol}"
        return True, "real-array"
    if got_val == expected_val:
        return True, "exact"
    return False, f"expected={expected_val!r} got={got_val!r}"


def verify_surreal_ingest_parity(
    surreal_url: str,
    ns: str,
    db: str,
    user: str,
    password: str,
    refno: str,
    noun: str,
    expected_persisted: dict[str, Any],
    expected_sesno: int,
    expected_exists: bool,
    whitelist: dict[str, Any] | None = None,
    *,
    expected_value_types: dict[str, str] | None = None,
    expected_udas: dict[str, Any] | None = None,
    min_sesno: int | None = None,
    max_sesno: int | None = None,
    check_deleted_inst_relate: bool = False,
) -> dict[str, Any]:
    """Mandatory rocksdb companion check: point-lookup pe:{id} + <NOUN>:{id} (+ ATT_UDA:{id} if UDAs present)."""
    rid = normalize_refno(refno).replace("/", "_")
    if not re.fullmatch(r"\d+_\d+", rid):
        raise ValueError(f"invalid refno for SurrealQL point lookup: {refno!r}")
    noun_u = str(noun or "").strip().upper()
    if expected_exists and not re.fullmatch(r"[A-Z][A-Z0-9_]*", noun_u):
        raise ValueError(f"invalid noun table name for SurrealQL point lookup: {noun!r}")
    has_noun_table = bool(noun_u) and bool(re.fullmatch(r"[A-Z][A-Z0-9_]*", noun_u))

    check_udas = bool(expected_udas) and expected_exists
    sql = f"SELECT * FROM pe:{rid};"
    stmt_labels: list[tuple[int, str]] = [(0, "pe")]
    noun_stmt_idx: int | None = None
    uda_stmt_idx: int | None = None
    del_inst_stmt_idx: int | None = None
    if has_noun_table and (expected_exists or expected_persisted):
        noun_stmt_idx = len(stmt_labels)
        stmt_labels.append((noun_stmt_idx, noun_u))
        sql += f" SELECT * FROM {noun_u}:{rid};"
    if check_udas:
        uda_stmt_idx = len(stmt_labels)
        stmt_labels.append((uda_stmt_idx, "ATT_UDA"))
        sql += f" SELECT * FROM ATT_UDA:{rid};"
    if not expected_exists and check_deleted_inst_relate:
        del_inst_stmt_idx = len(stmt_labels)
        stmt_labels.append((del_inst_stmt_idx, "inst_relate"))
        sql += f" SELECT id FROM inst_relate WHERE in = pe:{rid} OR out = pe:{rid};"

    token = base64.b64encode(f"{user}:{password}".encode("utf-8")).decode("ascii")
    headers = {
        "Accept": "application/json",
        "surreal-ns": ns,
        "surreal-db": db,
        "NS": ns,
        "DB": db,
        "Authorization": f"Basic {token}",
    }
    resp = _http_json(f"{surreal_url.rstrip('/')}/sql", method="POST", body=sql.encode("utf-8"), headers=headers)
    if not isinstance(resp, list) or len(resp) < len(stmt_labels):
        return {"verdict": "fail", "issues": [f"unexpected SurrealDB /sql response shape: {type(resp).__name__}"]}

    issues: list[str] = []
    for idx, label in stmt_labels:
        entry = resp[idx]
        if not isinstance(entry, dict) or entry.get("status") != "OK" or not isinstance(entry.get("result"), list):
            issues.append(f"SurrealDB {label} query error: {entry.get('result') if isinstance(entry, dict) else entry!r}")
    if issues:
        return {"verdict": "fail", "issues": issues}

    pe_rows = resp[0]["result"]
    noun_rows = resp[noun_stmt_idx]["result"] if noun_stmt_idx is not None else []
    uda_rows = resp[uda_stmt_idx]["result"] if uda_stmt_idx is not None else []
    pe = pe_rows[0] if pe_rows and isinstance(pe_rows[0], dict) else None
    nrow = noun_rows[0] if noun_rows and isinstance(noun_rows[0], dict) else None

    if not expected_exists:
        if pe and not bool(pe.get("deleted", False)):
            issues.append(f"pe:{rid} still active in SurrealDB after delete")
        if del_inst_stmt_idx is not None:
            inst_rows = resp[del_inst_stmt_idx]["result"]
            if inst_rows:
                issues.append(f"inst_relate still has {len(inst_rows)} lingering row(s) for deleted pe:{rid}")
        return {"verdict": "pass" if not issues else "fail", "issues": issues}

    if pe is None:
        issues.append(f"pe:{rid} missing in SurrealDB (ingest lag or drop)")
        return {"verdict": "fail", "issues": issues}
    if bool(pe.get("deleted", False)):
        issues.append(f"pe:{rid} marked deleted in SurrealDB")

    pe_sesno = pe.get("sesno")
    eff_min = int(min_sesno) if min_sesno is not None else int(expected_sesno)
    if pe_sesno is None or int(pe_sesno) < eff_min:
        issues.append(f"pe:{rid} stale sesno in SurrealDB: got={pe_sesno} expected>={eff_min}")
    elif max_sesno is not None and int(pe_sesno) > int(max_sesno):
        issues.append(f"pe:{rid} sesno out of range in SurrealDB: got={pe_sesno} expected<={max_sesno}")

    tolerances = (whitelist or {}).get("tolerances", {})
    wl_attrs = (whitelist or {}).get("nouns", {}).get(noun_u, {}).get("attributes", {})
    if nrow is None:
        issues.append(f"{noun_u}:{rid} row missing in SurrealDB")
    else:
        for k, expected_val in sorted(expected_persisted.items()):
            ku = k.upper()
            if ku == "REFNO":
                continue
            if ku == "NAME":
                pe_name = str(pe.get("name") or "").strip()
                exp_name = str(expected_val or "").strip()
                if pe_name != exp_name:
                    issues.append(f"pe:{rid}.NAME mismatch: expected={exp_name!r} got={pe_name!r}")
                continue
            if ku == "OWNER":
                ok, detail = compare_single_attr("ref", expected_val, pe.get("owner"), tolerances)
                if not ok:
                    issues.append(f"pe:{rid}.OWNER mismatch: {detail}")
                continue
            if ku == "TYPE":
                pe_noun = str(pe.get("noun") or "").strip().upper()
                exp_noun = str(expected_val or "").strip().upper()
                if pe_noun != exp_noun:
                    issues.append(f"pe:{rid}.TYPE mismatch: expected={exp_noun!r} got={pe_noun!r}")
                continue
            if ku not in nrow:
                issues.append(f"{noun_u}:{rid} missing persisted key {ku}")
                continue
            rule = wl_attrs.get(ku, {}).get("compare_rule") or COMMON_ATTR_RULES.get(ku)
            if rule:
                ok, detail = compare_single_attr(rule, expected_val, nrow[ku], tolerances)
                if not ok:
                    issues.append(f"{noun_u}:{rid}.{ku} value mismatch: {detail}")
            else:
                vtype = (expected_value_types or {}).get(ku, "")
                ok, detail = _compare_by_value_type(vtype, expected_val, nrow[ku], tolerances)
                if not ok:
                    issues.append(f"{noun_u}:{rid}.{ku} value mismatch ({vtype or 'exact'}): {detail}")

    if check_udas:
        uda_row = uda_rows[0] if uda_rows and isinstance(uda_rows[0], dict) else None
        if uda_row is None:
            issues.append(f"ATT_UDA:{rid} row missing in SurrealDB for uda-stored attributes")
        else:
            stored_vals: list[Any] = []
            for entry in uda_row.get("udas") or []:
                if isinstance(entry, dict) and "v" in entry:
                    stored_vals.append(entry["v"])
            for uk, uv in uda_row.items():
                if str(uk).startswith("UDA:"):
                    stored_vals.append(uv)
            stored_norm = {str(v).strip() for v in stored_vals if v is not None}
            stored_refs = {
                normalize_refno(v)
                for v in stored_vals
                if isinstance(v, str) and re.search(r"\d+[/_]\d+$", v.strip())
            }
            for uname, exp_uval in sorted((expected_udas or {}).items()):
                if exp_uval is None or str(exp_uval).strip() == "":
                    continue
                exp_str = str(exp_uval).strip()
                exp_ref = normalize_refno(exp_uval) if re.search(r"\d+[/_]\d+$", exp_str) else None
                if (
                    exp_uval not in stored_vals
                    and exp_str not in stored_norm
                    and not (exp_ref and exp_ref in stored_refs)
                ):
                    issues.append(f"ATT_UDA:{rid} missing stored UDA value for {uname}: expected={exp_uval!r}")

    return {
        "verdict": "pass" if not issues else "fail",
        "pe_sesno": pe_sesno,
        "expected_sesno": expected_sesno,
        "issues": issues,
    }


def compare_room_edges(incremental_edges: list[tuple[str, str]], rebuild_edges: list[tuple[str, str]]) -> dict[str, Any]:
    """M16 room companion check: exact multiset equality between incremental room_relate and rooms/rebuild."""
    inc_counts = Counter(incremental_edges)
    reb_counts = Counter(rebuild_edges)
    extra = sorted((inc_counts - reb_counts).elements())
    missing = sorted((reb_counts - inc_counts).elements())
    diff_count = len(extra) + len(missing)
    return {
        "verdict": "pass" if diff_count == 0 else "fail",
        "room_edges_diff_count": diff_count,
        "extra_in_incremental": extra,
        "missing_in_incremental": missing,
    }


# ── Tier-1 Negative-Control Gate (6 data-level deterministic mutations) ──────────

def run_tier1_negative_control_gate(whitelist: dict[str, Any]) -> dict[str, Any]:
    """Verify comparator + RVM diff kill 6/6 deterministic mutations with 0% false red."""
    base_e3d = {
        "elements": {
            "/AIOS-PT-EQ-A": {
                "exists": True,
                "noun": "EQUI",
                "attrs": {
                    "NAME": "/AIOS-PT-EQ-A",
                    "TYPE": "EQUI",
                    "OWNER": "=24384/100",
                    "POS": "E 1000mm N 2000mm U 0mm",
                    "ORI": "Y IS N AND Z IS U",
                    "DESC": "AIOS portable baseline",
                },
            },
            "/AIOS-PT-BOX-A1": {
                "exists": True,
                "noun": "BOX",
                "attrs": {
                    "NAME": "/AIOS-PT-BOX-A1",
                    "TYPE": "BOX",
                    "OWNER": "=24384/101",
                    "XLEN": 2000.0,
                    "YLEN": 1000.0,
                    "ZLEN": 500.0,
                },
            },
        }
    }
    base_be = {
        "elements": {
            "/AIOS-PT-EQ-A": {
                "exists": True,
                "noun": "EQUI",
                "attrs": {
                    "NAME": "/AIOS-PT-EQ-A",
                    "TYPE": "EQUI",
                    "OWNER": "24384/100",
                    "POS": [1000.0, 2000.0, 0.0],
                    "ORI": [0.0, 0.0, 0.0],
                    "DESC": "AIOS portable baseline",
                },
            },
            "/AIOS-PT-BOX-A1": {
                "exists": True,
                "noun": "BOX",
                "attrs": {
                    "NAME": "/AIOS-PT-BOX-A1",
                    "TYPE": "BOX",
                    "OWNER": "24384/101",
                    "XLEN": 2000.0,
                    "YLEN": 1000.0,
                    "ZLEN": 500.0,
                },
            },
        }
    }

    def check_rvm_pair(a: dict[str, list[float]], b: dict[str, list[float]], tol: float = 1.0) -> dict[str, Any]:
        extra = [k for k in b if k not in a]
        missing = [k for k in a if k not in b]
        aabb_mismatch = []
        for k in a:
            if k in b:
                if max(abs(a[k][i] - b[k][i]) for i in range(6)) > tol:
                    aabb_mismatch.append(k)
        ok = not extra and not missing and not aabb_mismatch
        return {
            "verdict": "pass" if ok else "fail",
            "extra_in_gen": len(extra),
            "missing_in_gen": len(missing),
            "aabb_mismatch": len(aabb_mismatch),
        }

    base_rvm = {"/AIOS-PT-BOX-A1": [0.0, 0.0, 0.0, 2000.0, 1000.0, 500.0]}

    # Baseline must be 0 false red
    r_attr_base = compare_attribute_snapshots(base_e3d, base_be, whitelist)
    r_rvm_base = check_rvm_pair(base_rvm, copy.deepcopy(base_rvm))
    false_red = (r_attr_base["verdict"] != "pass") or (r_rvm_base["verdict"] != "pass")

    controls: list[dict[str, Any]] = []

    # (a) RVM +2 mm shift
    m_rvm_a = copy.deepcopy(base_rvm)
    m_rvm_a["/AIOS-PT-BOX-A1"][0] += 2.0
    res_a = check_rvm_pair(base_rvm, m_rvm_a)
    controls.append({"id": "NC-1-rvm-shift-2mm", "killed": res_a["verdict"] == "fail" and res_a["aabb_mismatch"] == 1, "report": res_a})

    # (b) RVM delete 1 member in E3D -> extra_in_gen
    res_b = check_rvm_pair({}, base_rvm)
    controls.append({"id": "NC-2-rvm-extra-in-gen", "killed": res_b["verdict"] == "fail" and res_b["extra_in_gen"] == 1, "report": res_b})

    # (c) RVM add 1 fake member in E3D -> missing_in_gen
    m_rvm_c = copy.deepcopy(base_rvm)
    m_rvm_c["/AIOS-PT-GHOST"] = [0.0, 0.0, 0.0, 100.0, 100.0, 100.0]
    res_c = check_rvm_pair(m_rvm_c, base_rvm)
    controls.append({"id": "NC-3-rvm-missing-in-gen", "killed": res_c["verdict"] == "fail" and res_c["missing_in_gen"] == 1, "report": res_c})

    # (d) Attr DESC drift
    m_be_d = copy.deepcopy(base_be)
    m_be_d["elements"]["/AIOS-PT-EQ-A"]["attrs"]["DESC"] = "DRIFTED"
    res_d = compare_attribute_snapshots(base_e3d, m_be_d, whitelist)
    controls.append({"id": "NC-4-attr-desc-drift", "killed": res_d["verdict"] == "fail" and res_d["mismatched_fields"] == 1, "report": res_d})

    # (e) Attr dropped whitelist field
    m_be_e = copy.deepcopy(base_be)
    del m_be_e["elements"]["/AIOS-PT-BOX-A1"]["attrs"]["XLEN"]
    res_e = compare_attribute_snapshots(base_e3d, m_be_e, whitelist)
    controls.append({"id": "NC-5-attr-missing-field", "killed": res_e["verdict"] == "fail" and res_e["mismatched_fields"] == 1, "report": res_e})

    # (f) Attr POS +2 mm shift
    m_be_f = copy.deepcopy(base_be)
    m_be_f["elements"]["/AIOS-PT-EQ-A"]["attrs"]["POS"][0] += 2.0
    res_f = compare_attribute_snapshots(base_e3d, m_be_f, whitelist)
    controls.append({"id": "NC-6-attr-pos-2mm", "killed": res_f["verdict"] == "fail" and res_f["mismatched_fields"] == 1, "report": res_f})

    killed_count = sum(1 for c in controls if c["killed"])
    return {
        "verdict": "pass" if (not false_red and killed_count == len(controls)) else "fail",
        "false_red": false_red,
        "killed": killed_count,
        "total": len(controls),
        "kill_rate": killed_count / len(controls),
        "controls": controls,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="WP-3 portable attribute comparator & Tier-1 gate")
    ap.add_argument("--whitelist", default=str(pathlib.Path(__file__).with_name("attr-whitelist.json")))
    ap.add_argument("--e3d", help="Path to attrs-e3d-<sesno>.json")
    ap.add_argument("--backend", help="Path to attrs-backend-<sesno>.json")
    ap.add_argument("--report", help="Output report JSON path")
    ap.add_argument("--run-tier1-gate", action="store_true", help="Run 6-item Tier-1 negative-control gate")
    args = ap.parse_args()

    wl = json.loads(pathlib.Path(args.whitelist).read_text(encoding="utf-8"))
    if args.run_tier1_gate:
        out = run_tier1_negative_control_gate(wl)
    else:
        if not args.e3d or not args.backend:
            ap.error("--e3d and --backend are required unless --run-tier1-gate is set")
        e3d = json.loads(pathlib.Path(args.e3d).read_text(encoding="utf-8"))
        be = json.loads(pathlib.Path(args.backend).read_text(encoding="utf-8"))
        out = compare_attribute_snapshots(e3d, be, wl)

    rendered = json.dumps(out, ensure_ascii=False, indent=2) + "\n"
    if args.report:
        rp = pathlib.Path(args.report)
        rp.parent.mkdir(parents=True, exist_ok=True)
        rp.write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0 if out.get("verdict") == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
