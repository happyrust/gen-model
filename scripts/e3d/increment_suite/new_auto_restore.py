#!/usr/bin/env python3
"""Tier-A idempotent auto-reverse PML generator from baseline vs after-apply local Q attributes.

Strict engineering discipline (from case-buckets REPORT.md):
1. Only supports Tier-A scalar/local-pose mutations (POS, ORI, XLEN, YLEN, ZLEN, DIAM, HEIG,
   DESC, PURP, FUNC, GTYP, HPOS, TPOS, HREF, TREF, SPRE, HSTU, LSTU, BANG, etc.).
2. Refuses structural / delete-create / Tier-B / Tier-C mutations (caller must keep handwritten restore).
3. Always emits delta-only local absolute write-backs (idempotent on repeated runs, never writes unchanged defaults).
"""

from __future__ import annotations

import argparse
import json
import math
import pathlib
import re
import sys
from typing import Any

TIER_A_ATTRS: frozenset[str] = frozenset({
    "POS", "ORI",
    "XLEN", "YLEN", "ZLEN", "DIAM", "HEIG", "RADI", "FRAD", "ANGL", "BANG",
    "HEADH", "HEADW", "TAILH", "TAILW", "HBOR", "TBOR", "BORE", "LBOR",
    "DESC", "PURP", "FUNC", "GTYP",
    "HPOS", "TPOS", "HREF", "TREF", "SPRE", "PSPE", "ISPE", "HSTU", "LSTU", "CATR",
})

FORBIDDEN_TIER_BC_ATTRS: frozenset[str] = frozenset({
    "NAME", "OWNER", "OWNE", "TYPE", "DESP", "PARA",
})

_NUM_RE = r"[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
_MM_SCALAR_RE = re.compile(rf"^\s*({_NUM_RE})\s*(?:mm)?\s*$", flags=re.IGNORECASE)
_POS_TOKEN_RE = re.compile(rf"([ENSWUD])\s*({_NUM_RE})\s*(?:mm)?", flags=re.IGNORECASE)
_POS_FULL_RE = re.compile(
    rf"^\s*(?:[ENSWUD]\s*{_NUM_RE}\s*(?:mm)?(?:\s+|$)){{1,3}}$",
    flags=re.IGNORECASE,
)
_ORI_RE = re.compile(
    rf"^[XYZ]\s+IS\s+[ENSWUD](?:\s+{_NUM_RE}\s+[ENSWUD]){{0,2}}\s+AND\s+[XYZ]\s+IS\s+[ENSWUD](?:\s+{_NUM_RE}\s+[ENSWUD]){{0,2}}$",
    flags=re.IGNORECASE,
)
_ELEM_NAME_RE = re.compile(r"^(?:\{\{RUN_PREFIX\}\}|/[A-Za-z0-9_.-]+)[A-Za-z0-9_./:-]*$")
_REF_TOKEN_RE = re.compile(r"^(?:/[A-Za-z0-9_./:+=-]+|\{\{RUN_PREFIX\}\}[A-Za-z0-9_./:-]*|\{\{CATA_[A-Z0-9_]+\}\})$")
_E3D_ERROR_RE = re.compile(r"^\(\d+,\s*\d+\)")


def _format_num(val: Any) -> str:
    if isinstance(val, bool):
        raise ValueError(f"boolean not valid numeric value: {val!r}")
    num = float(val)
    if not math.isfinite(num):
        raise ValueError(f"non-finite numeric value: {val!r}")
    s = f"{num:.4f}".rstrip("0").rstrip(".")
    return "0" if s in ("", "-0") else s


def _reject_control_chars(label: str, text: str) -> None:
    if "\r" in text or "\n" in text or "\x00" in text:
        raise ValueError(f"{label} contains forbidden control character (PML injection rejected)")


def _parse_mm_scalar(raw: str) -> float:
    m = _MM_SCALAR_RE.fullmatch(raw)
    if not m:
        raise ValueError(f"cannot parse scalar mm value from {raw!r}")
    val = float(m.group(1))
    if not math.isfinite(val):
        raise ValueError(f"non-finite scalar mm value: {raw!r}")
    return val


def _parse_local_pos_line(raw: str) -> list[float]:
    _reject_control_chars("POS", raw)
    # Strip optional trailing E3D WRT clause before strict full-line coordinate validation.
    coord_part = re.sub(r"\s+WRT\s+.*$", "", raw.strip(), flags=re.IGNORECASE)
    if not _POS_FULL_RE.fullmatch(coord_part):
        raise ValueError(f"invalid E3D Position syntax: {raw!r}")
    e = n = u = 0.0
    seen_axes: set[str] = set()
    for axis, val_s in _POS_TOKEN_RE.findall(coord_part):
        v = float(val_s)
        if not math.isfinite(v):
            raise ValueError(f"non-finite coordinate in Position: {raw!r}")
        a = axis.upper()
        if a in ("E", "W"):
            if "EW" in seen_axes:
                raise ValueError(f"duplicate E/W axis in Position: {raw!r}")
            seen_axes.add("EW")
            e = v if a == "E" else -v
        elif a in ("N", "S"):
            if "NS" in seen_axes:
                raise ValueError(f"duplicate N/S axis in Position: {raw!r}")
            seen_axes.add("NS")
            n = v if a == "N" else -v
        elif a in ("U", "D"):
            if "UD" in seen_axes:
                raise ValueError(f"duplicate U/D axis in Position: {raw!r}")
            seen_axes.add("UD")
            u = v if a == "U" else -v
    return [e, n, u]


def _format_pml_assignment(attr: str, val: Any) -> str:
    u = attr.upper()
    if u in ("POS", "HPOS", "TPOS"):
        if isinstance(val, (list, tuple)) and len(val) == 3:
            coords = [float(val[0]), float(val[1]), float(val[2])]
        elif isinstance(val, str):
            coords = _parse_local_pos_line(val)
        else:
            raise ValueError(f"{u} must be a 3-element coordinate or E3D position string, got {val!r}")
        e, n, up = (_format_num(coords[0]), _format_num(coords[1]), _format_num(coords[2]))
        return f"{u} E {e} N {n} U {up}"
    if u == "ORI":
        if not isinstance(val, str):
            raise ValueError(f"ORI must be an E3D axis string from local Q ORI, got {type(val).__name__}")
        _reject_control_chars("ORI", val)
        s = " ".join(val.strip().upper().split())
        if not _ORI_RE.fullmatch(s):
            raise ValueError(f"ORI violates E3D orientation grammar: {val!r}")
        return f"ORI {s}"
    if u in ("DESC", "FUNC"):
        s = "" if val is None else str(val)
        _reject_control_chars(u, s)
        # Escape both single quotes and PML '$' preprocessor sigils inside single-quoted strings.
        escaped = s.replace("$", "$$").replace("'", "''")
        return f"{u} '{escaped}'"
    if u in ("PURP", "GTYP"):
        # E3D WORD attributes are unquoted 1..4-char tokens or UNSET; quoting triggers (2,10).
        if val is None:
            return f"{u} UNSET"
        raw_s = str(val)
        _reject_control_chars(u, raw_s)
        s = raw_s.strip()
        if not s or s.upper() == "UNSET":
            return f"{u} UNSET"
        if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{0,3}", s):
            raise ValueError(f"{u} must be a 1..4-char E3D WORD or UNSET, got {s!r}")
        return f"{u} {s.upper()}"
    if u in ("HREF", "TREF", "SPRE", "PSPE", "ISPE", "HSTU", "LSTU", "CATR"):
        if val is None:
            return f"{u} =0/0"
        raw_s = str(val)
        _reject_control_chars(u, raw_s)
        s = raw_s.strip()
        if not s or s.upper() in ("UNSET", "NULREF", "NONE", "0/0", "=0/0"):
            return f"{u} =0/0"
        if re.fullmatch(r"=?\d+/\d+", s):
            raise ValueError(f"{u} hardcoded non-zero refno {s!r} breaks portable contract; supply element name or placeholder")
        if not _REF_TOKEN_RE.fullmatch(s):
            raise ValueError(f"{u} contains invalid ref token {s!r}")
        return f"{u} {s}"
    # Remaining Tier-A attributes are strictly numeric dimensions/angles/bores.
    if isinstance(val, (int, float)) and not isinstance(val, bool):
        return f"{u} {_format_num(val)}"
    if isinstance(val, str):
        _reject_control_chars(u, val)
        return f"{u} {_format_num(_parse_mm_scalar(val))}"
    raise ValueError(f"{u} expects numeric value, got {val!r}")


def generate_tier_a_restore_macro(
    baseline: dict[str, Any],
    after_apply: dict[str, Any],
    *,
    case_id: str,
    run_prefix: str = "{{RUN_PREFIX}}",
) -> tuple[str, dict[str, list[str]]]:
    """Generate a portable Tier-A restore macro from local baseline vs after-apply diffs."""
    _reject_control_chars("case_id", case_id)
    if not re.fullmatch(r"[A-Za-z0-9_-]+", case_id):
        raise ValueError(f"invalid case_id: {case_id!r}")
    _reject_control_chars("run_prefix", run_prefix)

    b_elems = baseline.get("elements", {})
    a_elems = after_apply.get("elements", {})

    if set(b_elems.keys()) != set(a_elems.keys()):
        raise ValueError(
            f"{case_id}: element set changed (structural/create/delete -> Tier C, must keep handwritten restore)"
        )

    lines: list[str] = [
        'ALPHA LOG "{{LOG_PATH}}" OVER',
        f"$P PORTABLE-AUTO-RESTORE-{case_id.upper()}-ALIVE",
    ]
    changed_summary: dict[str, list[str]] = {}

    for elem_name in sorted(b_elems.keys()):
        _reject_control_chars("element_name", elem_name)
        if not _ELEM_NAME_RE.fullmatch(elem_name):
            raise ValueError(f"{case_id}: invalid element name {elem_name!r}")
        b_rec = b_elems[elem_name]
        a_rec = a_elems[elem_name]
        if bool(b_rec.get("exists", True)) != bool(a_rec.get("exists", True)):
            raise ValueError(f"{case_id}: {elem_name} existence changed (Tier C, handwritten restore required)")

        b_attrs = b_rec.get("attrs", {})
        a_attrs = a_rec.get("attrs", {})
        diffs: list[str] = []
        for k in sorted(set(b_attrs.keys()) | set(a_attrs.keys())):
            ku = k.upper()
            if b_attrs.get(k) == a_attrs.get(k):
                continue
            if ku in FORBIDDEN_TIER_BC_ATTRS or ku.startswith(":"):
                raise ValueError(f"{case_id}: {elem_name}.{ku} is Tier B/C (handwritten restore required)")
            if ku not in TIER_A_ATTRS:
                raise ValueError(f"{case_id}: {elem_name}.{ku} is not in Tier-A allowlist")
            if k not in b_attrs:
                raise ValueError(f"{case_id}: {elem_name}.{ku} absent in baseline (cannot auto-restore unset)")
            diffs.append(k)

        if not diffs:
            continue

        nav = elem_name
        if not nav.startswith(run_prefix) and not nav.startswith("{{RUN_PREFIX}}"):
            raise ValueError(f"{case_id}: element {nav!r} does not carry portable run prefix {run_prefix!r}")
        lines.append(nav)
        for k in diffs:
            lines.append(_format_pml_assignment(k, b_attrs[k]))
        changed_summary[elem_name] = diffs

    if not changed_summary:
        raise ValueError(f"{case_id}: no Tier-A attribute deltas detected between baseline and after-apply")

    lines.append(f"SAVEWORK 'AIOS portable auto-restore {case_id}'")
    lines.append(f"$P PORTABLE-AUTO-RESTORE-{case_id.upper()}-DONE")
    lines.append("ALPHA LOG END")
    return "\n".join(lines) + "\n", changed_summary


def parse_local_attr_probe_log(
    log_text: str,
    *,
    concrete_prefix: str | None = None,
    run_prefix_token: str = "{{RUN_PREFIX}}",
) -> dict[str, Any]:
    """Parse E3D TTY output from `portable/probe_local_attrs.mac` into a snapshot dict.

    Fail-closed: requires `PORTABLE-PROBE-LOCAL-ATTRS-DONE`, rejects E3D `(d+, d+)` error
    lines, rejects unclosed/nested/duplicate element blocks, and preserves literal unquoted
    E3D `Description` values.
    """
    elements: dict[str, dict[str, Any]] = {}
    cur_name: str | None = None
    cur_noun: str = ""
    cur_attrs: dict[str, Any] = {}
    saw_done = False

    for lineno, raw in enumerate(log_text.replace("\r\n", "\n").lstrip("\ufeff").splitlines(), 1):
        s = raw.strip()
        if not s:
            continue
        if _E3D_ERROR_RE.match(s):
            raise ValueError(f"probe log line {lineno} contains E3D error: {s!r}")
        if s == "PORTABLE-PROBE-LOCAL-ATTRS-DONE":
            if cur_name is not None:
                raise ValueError(f"unclosed PORTABLE-ATTR-ELEM block before DONE: {cur_name!r}")
            saw_done = True
            continue
        if s.startswith("PORTABLE-ATTR-ELEM "):
            if cur_name is not None:
                raise ValueError(f"nested PORTABLE-ATTR-ELEM before PORTABLE-ATTR-END at line {lineno}")
            parts = s.split()
            if len(parts) < 3:
                raise ValueError(f"malformed PORTABLE-ATTR-ELEM line {lineno}: {s!r}")
            name = parts[1]
            if concrete_prefix and name.startswith(concrete_prefix):
                name = run_prefix_token + name[len(concrete_prefix):]
            if name in elements:
                raise ValueError(f"duplicate PORTABLE-ATTR-ELEM block for {name!r} at line {lineno}")
            cur_name = name
            cur_noun = parts[2].upper()
            cur_attrs = {}
            continue
        if s == "PORTABLE-ATTR-END":
            if cur_name is None:
                raise ValueError(f"unexpected PORTABLE-ATTR-END without open block at line {lineno}")
            elements[cur_name] = {"exists": True, "noun": cur_noun, "attrs": cur_attrs}
            cur_name = None
            cur_attrs = {}
            continue
        if cur_name is None:
            continue

        if s.startswith("Position "):
            cur_attrs["POS"] = _parse_local_pos_line(s[len("Position "):])
        elif s.startswith("Orientation "):
            cur_attrs["ORI"] = " ".join(s[len("Orientation "):].strip().upper().split())
        elif s.startswith("Xlength "):
            cur_attrs["XLEN"] = _parse_mm_scalar(s[len("Xlength "):])
        elif s.startswith("Ylength "):
            cur_attrs["YLEN"] = _parse_mm_scalar(s[len("Ylength "):])
        elif s.startswith("Zlength "):
            cur_attrs["ZLEN"] = _parse_mm_scalar(s[len("Zlength "):])
        elif s.startswith("Diameter "):
            cur_attrs["DIAM"] = _parse_mm_scalar(s[len("Diameter "):])
        elif s.startswith("Height "):
            cur_attrs["HEIG"] = _parse_mm_scalar(s[len("Height "):])
        elif s.startswith("Description "):
            val = s[len("Description "):].strip()
            # Real E3D `Q DESC` emits unquoted text (`Description AIOS baseline`) or `Description unset`.
            cur_attrs["DESC"] = "" if val.lower() == "unset" else val
        elif s.startswith("Purpose "):
            val = s[len("Purpose "):].strip()
            cur_attrs["PURP"] = "UNSET" if val.lower() == "unset" else val.upper()

    if cur_name is not None:
        raise ValueError(f"unclosed PORTABLE-ATTR-ELEM block at EOF: {cur_name!r}")
    if not saw_done:
        raise ValueError("probe log truncated: missing PORTABLE-PROBE-LOCAL-ATTRS-DONE")
    return {"elements": elements}


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate Tier-A idempotent restore macro")
    ap.add_argument("--baseline", required=True, help="Baseline JSON snapshot or probe_local_attrs log")
    ap.add_argument("--after-apply", required=True, help="After-apply JSON snapshot or probe_local_attrs log")
    ap.add_argument("--from-probe-logs", action="store_true", help="Parse inputs as E3D probe_local_attrs.mac TTY logs")
    ap.add_argument("--concrete-prefix", default="", help="Concrete RUN_PREFIX in probe logs to normalize back to {{RUN_PREFIX}}")
    ap.add_argument("--case-id", required=True)
    ap.add_argument("--run-prefix", default="{{RUN_PREFIX}}")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    b_text = pathlib.Path(args.baseline).read_text(encoding="utf-8")
    a_text = pathlib.Path(args.after_apply).read_text(encoding="utf-8")
    if args.from_probe_logs:
        cp = args.concrete_prefix or None
        b = parse_local_attr_probe_log(b_text, concrete_prefix=cp, run_prefix_token=args.run_prefix)
        a = parse_local_attr_probe_log(a_text, concrete_prefix=cp, run_prefix_token=args.run_prefix)
    else:
        b = json.loads(b_text)
        a = json.loads(a_text)
    macro_text, summary = generate_tier_a_restore_macro(b, a, case_id=args.case_id, run_prefix=args.run_prefix)
    out_p = pathlib.Path(args.out)
    out_p.parent.mkdir(parents=True, exist_ok=True)
    out_p.write_text(macro_text, encoding="utf-8", newline="\n")
    sys.stdout.write(json.dumps({"out": str(out_p), "restored_attrs": summary}, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
