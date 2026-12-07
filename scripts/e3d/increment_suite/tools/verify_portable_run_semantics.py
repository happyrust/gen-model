"""Semantic verifier for completed portable E3D increment runs.

Verifies three classes of ground-truth evidence in a `Run-PortableIncrement.ps1`
output directory:
1. Zero E3D `(n, m)` or `Catalogue error` diagnostics in any step or probe log.
2. Binary RVM (`CNTB` / `PRIM` / `CNTE`) geometry deltas match `portable-manifest.json`
   expectations (`expected_net != "unchanged"` with geometric `oracle` must mutate
   RVM geometry; `expected_net == "unchanged"` must leave RVM geometry identical;
   `restore` steps must return RVM geometry to pre-apply baseline).
3. Case-specific runtime invariants (non-zero `Cutlength` / `prim_count` for vertical
   `GENSEC`, non-zero `Delposition` under Rule V for `D5-sjoi-jfre-delp`).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import struct
import sys
from pathlib import Path
from typing import Any

_RVM_TAGS: dict[bytes, str] = {
    b"".join(b"\x00\x00\x00" + bytes([c]) for c in tag): tag.decode("ascii")
    for tag in (b"HEAD", b"MODL", b"CNTB", b"PRIM", b"CNTE", b"END:")
}
_ERROR_LINE_RE = re.compile(r"^\s*(?:\(\d+,\s*\d+\)|Catalogue error\b)", re.MULTILINE)
_CUTLENGTH_RE = re.compile(r"\bCutlength\s+([-+]?\d+(?:\.\d+)?)\s*mm\b", re.IGNORECASE)
_DELP_RE = re.compile(
    r"\bDelposition\s+[EW]\s+([-+]?\d+(?:\.\d+)?)mm\s+[NS]\s+([-+]?\d+(?:\.\d+)?)mm\s+[UD]\s+([-+]?\d+(?:\.\d+)?)mm\b",
    re.IGNORECASE,
)


def _decode_rvm_tag(chunk16: bytes) -> str | None:
    if len(chunk16) < 16:
        return None
    chars = bytearray()
    for k in (0, 4, 8, 12):
        if chunk16[k : k + 3] != b"\x00\x00\x00":
            return None
        b = chunk16[k + 3]
        if not (32 <= b < 127):
            return None
        chars.append(b)
    return chars.decode("ascii")


def parse_rvm_geometry(rvm_path: Path) -> dict[str, list[tuple[int, str]]]:
    """Walk an AVEVA RVM binary file and return sorted per-CNTB-path primitive hashes."""
    data = rvm_path.read_bytes()
    stack: list[str] = []
    child_seq: dict[tuple[str, ...], int] = {}
    groups: dict[str, list[tuple[int, str]]] = {}

    pos = 0
    end = len(data)
    while pos + 24 <= end:
        tag = _decode_rvm_tag(data[pos : pos + 16])
        if tag is None:
            raise ValueError(f"{rvm_path}: unknown RVM chunk tag at offset {pos}")
        nxt, _ver = struct.unpack(">II", data[pos + 16 : pos + 24])
        if tag == "END:":
            break
        if nxt <= pos or nxt > end:
            raise ValueError(f"{rvm_path}: invalid RVM next offset {nxt} at {pos} (len={end})")

        if tag == "CNTB":
            nlen = struct.unpack(">I", data[pos + 28 : pos + 32])[0]
            name_end = pos + 32 + nlen * 4
            if name_end > nxt:
                raise ValueError(f"{rvm_path}: CNTB name length overflows chunk at {pos}")
            raw_name = data[pos + 32 : name_end].decode("latin1", errors="replace").rstrip("\x00")
            key_parent = tuple(stack)
            idx = child_seq.get(key_parent, 0)
            child_seq[key_parent] = idx + 1
            node_label = raw_name if raw_name.startswith("/") else f"{raw_name}#{idx}"
            stack.append(node_label)
            tail_hash = hashlib.sha256(data[name_end:nxt]).hexdigest()
            groups.setdefault("/".join(stack), []).append((-1, tail_hash))
        elif tag == "PRIM":
            if len(data) < pos + 28:
                raise ValueError(f"{rvm_path}: truncated PRIM chunk at {pos}")
            kind = struct.unpack(">I", data[pos + 24 : pos + 28])[0]
            prim_hash = hashlib.sha256(data[pos + 24 : nxt]).hexdigest()
            owner_key = "/".join(stack) if stack else "<root>"
            groups.setdefault(owner_key, []).append((kind, prim_hash))
        elif tag == "CNTE":
            if stack:
                stack.pop()

        pos = nxt

    return {k: sorted(v) for k, v in groups.items()}


def diff_rvm_geometry(
    before: dict[str, list[tuple[int, str]]],
    after: dict[str, list[tuple[int, str]]],
) -> dict[str, list[str]]:
    """Return added, removed, and modified geometry group paths between two RVM snapshots."""
    b_keys = set(before.keys())
    a_keys = set(after.keys())
    added = sorted(a_keys - b_keys)
    removed = sorted(b_keys - a_keys)
    modified = sorted(k for k in (b_keys & a_keys) if before[k] != after[k])
    return {"added": added, "removed": removed, "modified": modified}


def _has_diff(diff: dict[str, list[str]]) -> bool:
    return bool(diff["added"] or diff["removed"] or diff["modified"])


def _clean_step_spec(spec: str) -> str:
    s = re.sub(r"^(?:phase=[a-z]+:|noop:|multisave:)+", "", spec)
    return re.sub(r"@(?:[0-9+]+|primary|secondary|both)$", "", s)


def _match_candidate_legs(
    steps: list[dict[str, Any]],
    start_idx: int,
    legs: list[str],
) -> bool:
    """Return True if consecutive write steps (ignoring interleaved exports) match all expected legs."""
    cursor = start_idx
    for leg_idx, expected_leg in enumerate(legs):
        if cursor >= len(steps):
            return False
        cur_step = steps[cursor]
        if leg_idx > 0 and cur_step.get("kind") != "write":
            return False
        if _clean_step_spec(str(cur_step.get("spec") or "")) != expected_leg:
            return False
        cursor += 1
        while cursor < len(steps) and steps[cursor].get("kind") == "export":
            cursor += 1
    return True


def _find_case_segments(
    steps: list[dict[str, Any]],
    cases_by_first_leg: dict[str, list[dict[str, Any]]],
) -> list[dict[str, Any]]:
    """Group sequential Run-PortableIncrement steps into per-case pre/post/restore exports."""
    last_export_by_elem: dict[str, dict[str, Any]] = {}
    segments: list[dict[str, Any]] = []
    i = 0
    while i < len(steps):
        st = steps[i]
        kind = st.get("kind")
        if kind == "export" and st.get("element") and st.get("rvm"):
            last_export_by_elem[str(st["element"])] = st
            i += 1
            continue

        spec_clean = _clean_step_spec(str(st.get("spec") or ""))
        cands = cases_by_first_leg.get(spec_clean) or []
        case_meta = None
        if cands and st.get("phase") == "apply":
            ordered = sorted(cands, key=lambda c: len(c.get("legs") or [spec_clean]), reverse=True)
            for cand in ordered:
                cand_legs = [str(x).split("@", 1)[0] for x in (cand.get("legs") or [spec_clean])]
                if _match_candidate_legs(steps, i, cand_legs):
                    case_meta = cand
                    break
            if case_meta is None:
                case_meta = ordered[-1]
        if case_meta is not None and st.get("phase") == "apply":
            legs = [re.sub(r"@(?:[0-9+]+|primary|secondary|both)$", "", str(x)) for x in (case_meta.get("legs") or [spec_clean])]
            pre_exports: list[dict[str, Any]] = []
            post_apply_exports: list[dict[str, Any]] = []
            apply_steps: list[dict[str, Any]] = []
            apply_exports: list[list[dict[str, Any]]] = []
            restore_step = None
            post_restore_exports: list[dict[str, Any]] = []

            cursor = i
            for leg_idx, expected_leg in enumerate(legs):
                if cursor >= len(steps):
                    break
                cur_step = steps[cursor]
                if leg_idx > 0 and _clean_step_spec(str(cur_step.get("spec") or "")) != expected_leg:
                    break
                cursor += 1
                exp_group: list[dict[str, Any]] = []
                while cursor < len(steps) and steps[cursor].get("kind") == "export":
                    exp_step = steps[cursor]
                    exp_group.append(exp_step)
                    elem = str(exp_step.get("element") or "")
                    if leg_idx == 0:
                        prev_step = last_export_by_elem.get(elem)
                        if prev_step is not None:
                            pre_exports.append(prev_step)
                    last_export_by_elem[elem] = exp_step
                    cursor += 1

                if cur_step.get("phase") == "restore" or (
                    case_meta.get("restore")
                    and leg_idx == len(legs) - 1
                    and expected_leg == re.sub(r"@(?:[0-9+]+|primary|secondary|both)$", "", str(case_meta["restore"]))
                ):
                    restore_step = cur_step
                    post_restore_exports = exp_group
                else:
                    apply_steps.append(cur_step)
                    if exp_group:
                        apply_exports.append(exp_group)
                        post_apply_exports = exp_group

            segments.append({
                "case": case_meta,
                "apply_step": st,
                "apply_steps": apply_steps or [st],
                "pre_export": pre_exports[0] if pre_exports else None,
                "pre_exports": pre_exports,
                "post_apply_export": post_apply_exports[0] if post_apply_exports else None,
                "post_apply_exports": post_apply_exports,
                "apply_exports": apply_exports,
                "restore_step": restore_step,
                "post_restore_export": post_restore_exports[0] if post_restore_exports else None,
                "post_restore_exports": post_restore_exports,
            })
            i = cursor
            continue
        i += 1
    return segments


def _step_advanced_sesno(step_obj: dict[str, Any] | None) -> bool:
    if not step_obj:
        return False
    sb = step_obj.get("sesno_before") or {}
    sa = step_obj.get("sesno_after") or {}
    return any(
        sa.get(db) is not None and sb.get(db) is not None and int(sa[db]) > int(sb[db])
        for db in sa
        if db in sb
    )


def verify_run_directory(
    run_dir: Path,
    manifest_path: Path,
    *,
    allow_zero_cases: bool = False,
) -> dict[str, Any]:
    """Verify logs and binary RVM geometry semantics for a portable run directory."""
    result_path = run_dir / "result.json"
    if not result_path.is_file():
        raise FileNotFoundError(f"missing result.json in {run_dir}")

    result = json.loads(result_path.read_text(encoding="utf-8"))
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    failures: list[str] = []

    if result.get("verdict") != "pass":
        failures.append(f"run result verdict is {result.get('verdict')!r}, expected 'pass'")

    # 1. Scan all *.log files in run_dir (including sibling probe logs if passed separately via steps)
    checked_logs: set[Path] = set()
    for lf in sorted(run_dir.glob("*.log")):
        if lf.name.endswith(".import.log"):
            continue
        checked_logs.add(lf.resolve())
        txt = lf.read_text(encoding="utf-8", errors="replace")
        hits = _ERROR_LINE_RE.findall(txt)
        if hits:
            failures.append(f"{lf.name}: found {len(hits)} error line(s), first={hits[0].strip()!r}")

    steps: list[dict[str, Any]] = result.get("steps") or []
    for st in steps:
        lp_str = st.get("log")
        if not lp_str:
            continue
        lp = Path(lp_str)
        if not lp.is_file():
            failures.append(f"step {st.get('index')}: missing log file {lp}")
            continue
        if lp.resolve() not in checked_logs:
            txt = lp.read_text(encoding="utf-8", errors="replace")
            hits = _ERROR_LINE_RE.findall(txt)
            if hits:
                failures.append(f"step {st.get('index')} ({lp.name}): found error {hits[0].strip()!r}")

    # Build lookup by legs[0] (falling back to apply) so 3-leg chains sharing another case's apply leg match uniquely
    cases_by_first_leg: dict[str, list[dict[str, Any]]] = {}
    for c in manifest.get("cases") or []:
        legs_raw = c.get("legs") or ([c.get("apply")] if c.get("apply") else [])
        first_leg = re.sub(r"@(?:[0-9+]+|primary|secondary|both)$", "", str(legs_raw[0])) if legs_raw else ""
        if first_leg:
            cases_by_first_leg.setdefault(first_leg, []).append(c)

    segments = _find_case_segments(steps, cases_by_first_leg)
    rvm_cache: dict[Path, dict[str, list[tuple[int, str]]]] = {}

    def _get_rvm(step_obj: dict[str, Any] | None) -> dict[str, list[tuple[int, str]]] | None:
        if not step_obj or not step_obj.get("rvm"):
            return None
        rp = Path(str(step_obj["rvm"]))
        if not rp.is_file():
            failures.append(f"missing RVM file {rp}")
            return None
        if rp not in rvm_cache:
            rvm_cache[rp] = parse_rvm_geometry(rp)
        return rvm_cache[rp]

    def _get_merged_rvm(step_list: list[dict[str, Any]] | None) -> dict[str, list[tuple[int, str]]] | None:
        if not step_list:
            return None
        merged: dict[str, list[tuple[int, str]]] = {}
        any_loaded = False
        for step_obj in step_list:
            g = _get_rvm(step_obj)
            if g is not None:
                any_loaded = True
                merged.update(g)
        return merged if any_loaded else None

    verified_cases: list[dict[str, Any]] = []
    for seg in segments:
        c = seg["case"]
        cid = str(c["id"])
        expected_net = str(c.get("expected_net") or "")
        oracle = str(c.get("oracle") or "rvm_and_attr")
        apply_log_path = Path(str(seg["apply_step"]["log"])) if seg["apply_step"].get("log") else None
        apply_log = apply_log_path.read_text(encoding="utf-8", errors="replace") if (apply_log_path and apply_log_path.is_file()) else ""

        pre_g = _get_merged_rvm(seg.get("pre_exports"))
        post_g = _get_merged_rvm(seg.get("post_apply_exports"))
        rest_g = _get_merged_rvm(seg.get("post_restore_exports"))
        all_apply_diffs = [
            diff_rvm_geometry(pre_g, g)
            for exp_group in (seg.get("apply_exports") or [])
            if pre_g is not None and (g := _get_merged_rvm(exp_group)) is not None
        ]
        per_leg_diffs: list[dict[str, list[str]]] = []
        prev_g = pre_g
        for exp_group in (seg.get("apply_exports") or []):
            cur_g = _get_merged_rvm(exp_group)
            if prev_g is not None and cur_g is not None:
                per_leg_diffs.append(diff_rvm_geometry(prev_g, cur_g))
                prev_g = cur_g

        apply_diff = diff_rvm_geometry(pre_g, post_g) if (pre_g is not None and post_g is not None) else None
        restore_diff = diff_rvm_geometry(pre_g, rest_g) if (pre_g is not None and rest_g is not None) else None

        # Geometric & attr-only oracle checks
        if oracle in ("rvm_and_attr", "rvm_attr_room"):
            if apply_diff is None:
                failures.append(f"{cid}: oracle={oracle} requires RVM exports, but pre/post RVM diff is missing")
            elif expected_net == "unchanged":
                if any(_has_diff(d) for d in (all_apply_diffs or [apply_diff])):
                    failures.append(f"{cid}: expected_net=unchanged but RVM geometry changed: {apply_diff}")
            else:
                if not any(_has_diff(d) for d in (all_apply_diffs or [apply_diff])):
                    failures.append(f"{cid}: expected_net={expected_net} (oracle={oracle}) produced ZERO RVM geometry diff!")
                elif len(per_leg_diffs) > 1 and not bool(c.get("allow_noop_savework")):
                    for idx_d, leg_d in enumerate(per_leg_diffs):
                        if not _has_diff(leg_d):
                            failures.append(f"{cid}: apply leg {idx_d + 1} produced ZERO incremental RVM diff vs previous leg!")
        elif oracle == "attr_only" and not bool(c.get("allow_noop_savework")) and expected_net != "unchanged":
            apply_legs = seg.get("apply_steps") or [seg.get("apply_step")]
            for leg_idx_a, a_step in enumerate(apply_legs):
                if not _step_advanced_sesno(a_step):
                    failures.append(f"{cid}: attr_only apply step leg {leg_idx_a + 1} produced ZERO session advance")
            if seg.get("restore_step") is not None and not _step_advanced_sesno(seg.get("restore_step")):
                failures.append(f"{cid}: attr_only restore step produced ZERO session advance")

        if restore_diff is not None and _has_diff(restore_diff):
            post_vs_rest = diff_rvm_geometry(post_g, rest_g) if (post_g is not None and rest_g is not None) else None
            failures.append(f"{cid}: post-restore RVM did not match pre-apply baseline: {restore_diff} (post->restore={post_vs_rest})")

        # Case-specific semantic checks
        if cid in ("D5-loosejoint-desp", "D5-loosejoint-mixed", "D5-loosejoint-pnod") and apply_diff is not None:
            mod_names = apply_diff.get("modified") or []
            if not any("J2-LJ-FR1-SC3" in name for name in mod_names):
                failures.append(f"{cid}: expected cut beam J2-LJ-FR1-SC3 to mutate in RVM, got modified={mod_names}")

        if cid == "D5-loosejoint-become" and len(seg.get("apply_exports") or []) >= 2:
            leg1_g = _get_merged_rvm(seg["apply_exports"][0])
            leg2_g = _get_merged_rvm(seg["apply_exports"][1])
            if leg1_g is not None and leg2_g is not None:
                leg1_pn5_prims = sum(1 for k, v in leg1_g.items() if "J2-PJ-FR1-PN5-PJ1" in k for (kind, _) in v if kind >= 0)
                leg2_pn5_prims = sum(1 for k, v in leg2_g.items() if "J2-PJ-FR1-PN5-PJ1" in k for (kind, _) in v if kind >= 0)
                if leg1_pn5_prims < 1 or leg2_pn5_prims != 0:
                    failures.append(f"{cid}: expected PN5-PJ1 transition from drawn ({leg1_pn5_prims}) to cut-only (0, got {leg2_pn5_prims})")
                leg2_diff = diff_rvm_geometry(leg1_g, leg2_g)
                if not any("J2-PJ-FR1-PN5-PJ1" in name or "J2-PJ-FR1-SC3" in name for name in (leg2_diff.get("modified") or [])):
                    failures.append(f"{cid}: expected leg 2 to mutate PN5-PJ1 or SC3 vs leg 1, got {leg2_diff}")

        if cid == "C3-compre-hstu-xdb":
            ap_step = seg["apply_step"]
            raw_dbs = ap_step.get("dbs")
            ap_dbs = [raw_dbs] if isinstance(raw_dbs, str) else [str(d) for d in (raw_dbs or [])]
            if len(ap_dbs) != 1:
                failures.append(f"{cid}: expected single primary DB target on apply step, got dbs={ap_dbs}")
            sb = ap_step.get("sesno_before") or {}
            sa = ap_step.get("sesno_after") or {}
            sec_moved = [db for db in sa if db not in ap_dbs and sa.get(db) is not None and sb.get(db) is not None and int(sa[db]) > int(sb[db])]
            if sec_moved:
                failures.append(f"{cid}: secondary DB(s) {sec_moved} must NOT advance sessions during primary HSTU write!")
            rest_step = seg.get("restore_step")
            if rest_step is not None:
                raw_rdbs = rest_step.get("dbs")
                rest_dbs = [raw_rdbs] if isinstance(raw_rdbs, str) else [str(d) for d in (raw_rdbs or [])]
                rsb = rest_step.get("sesno_before") or {}
                rsa = rest_step.get("sesno_after") or {}
                rsec_moved = [db for db in rsa if db not in rest_dbs and rsa.get(db) is not None and rsb.get(db) is not None and int(rsa[db]) > int(rsb[db])]
                if rsec_moved:
                    failures.append(f"{cid}: secondary DB(s) {rsec_moved} must NOT advance sessions during primary HSTU restore!")
            if not re.search(r"CompReference\s+/\S*W4-SP-B1\b", apply_log):
                failures.append(f"{cid}: apply log missing cross-DB CompReference link to W4-SP-B1")
            if apply_diff is not None:
                mod_all = (apply_diff.get("modified") or []) + (apply_diff.get("added") or []) + (apply_diff.get("removed") or [])
                if not any("W4-SP-B1" in name for name in mod_all):
                    failures.append(f"{cid}: expected primary branch W4-SP-B1 to mutate in RVM, got {apply_diff}")

        if cid == "D11-compre-both-libs":
            ap_step = seg["apply_step"]
            raw_dbs = ap_step.get("dbs")
            ap_dbs = [raw_dbs] if isinstance(raw_dbs, str) else [str(d) for d in (raw_dbs or [])]
            if len(ap_dbs) != 2:
                failures.append(f"{cid}: expected 2 DB targets on dual-DB apply step, got dbs={ap_dbs}")
            sb = ap_step.get("sesno_before") or {}
            sa = ap_step.get("sesno_after") or {}
            not_moved = [db for db in ap_dbs if sa.get(db) is None or sb.get(db) is None or int(sa[db]) <= int(sb[db])]
            if not_moved:
                failures.append(f"{cid}: dual-DB write must advance both DBs, unadvanced={not_moved}")
            if apply_diff is not None:
                mod_all = (apply_diff.get("modified") or []) + (apply_diff.get("added") or []) + (apply_diff.get("removed") or [])
                if not any("W4-SP-B1" in name for name in mod_all):
                    failures.append(f"{cid}: expected primary branch W4-SP-B1 to mutate in RVM, got {apply_diff}")

        # Case-specific semantic checks
        if cid == "D7-gensec-spine-move":
            cuts = [float(x) for x in _CUTLENGTH_RE.findall(apply_log)]
            if not cuts or any(v <= 0.0 for v in cuts):
                failures.append(f"{cid}: expected positive Cutlength in log, got {cuts}")
            if pre_g is not None:
                ge2_prims = sum(1 for k, v in pre_g.items() if "GENSEC-FR1-GE2" in k for (kind, _) in v if kind >= 0)
                if ge2_prims < 1:
                    failures.append(f"{cid}: GENSEC-FR1-GE2 missing primitives in baseline RVM (got {ge2_prims})")

        if cid == "D5-sjoi-jfre-delp":
            delps = [tuple(float(x) for x in m) for m in _DELP_RE.findall(apply_log)]
            if not delps or all(abs(x) < 1e-6 and abs(y) < 1e-6 and abs(z) < 1e-6 for (x, y, z) in delps):
                failures.append(f"{cid}: expected non-zero Delposition in apply log after JFRE TRUE, got {delps}")

        verified_cases.append({
            "id": cid,
            "expected_net": expected_net,
            "apply_diff_counts": {k: len(v) for k, v in apply_diff.items()} if apply_diff else None,
            "restore_clean": (not _has_diff(restore_diff)) if restore_diff is not None else None,
        })

    if len(verified_cases) == 0 and not allow_zero_cases:
        failures.append("no manifest cases matched in run directory (0 cases verified)")

    return {
        "status": "pass" if not failures else "fail",
        "run_dir": str(run_dir),
        "cases_verified": len(verified_cases),
        "cases": verified_cases,
        "failures": failures,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify semantic RVM/log correctness of a portable run directory.")
    parser.add_argument("--run-dir", required=True, type=Path, help="Run evidence directory containing result.json")
    parser.add_argument(
        "--manifest",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "portable" / "portable-manifest.json",
        help="Path to portable-manifest.json",
    )
    parser.add_argument(
        "--allow-zero-cases",
        action="store_true",
        help="Allow verifying utility/probe runs with zero matched manifest cases",
    )
    parser.add_argument("--report", type=Path, default=None, help="Optional JSON report output path")
    args = parser.parse_args(argv)
    report = verify_run_directory(
        args.run_dir,
        args.manifest,
        allow_zero_cases=args.allow_zero_cases,
    )
    rendered = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(rendered, encoding="utf-8")
    print(rendered, end="")
    return 0 if report["status"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
