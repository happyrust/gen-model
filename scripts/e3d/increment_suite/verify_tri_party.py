#!/usr/bin/env python3
"""WP-7 Tri-party reconciliation: PML intent vs db_session_fixture actual session vs backend planned roots."""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
from typing import Any


def reconcile_window(
    *,
    sesno_before: int,
    sesno_after: int,
    pml_intent_refnos: list[str],
    db_actual_refnos: list[str],
    backend_planned_refnos: list[str],
    oracle_passed: bool,
    expect_no_change: bool = False,
) -> dict[str, Any]:
    """Classify window outcome per plan section 2.1 tri-party truth table."""
    intent_set = {r.strip().lstrip("=") for r in pml_intent_refnos if r.strip()}
    actual_set = {r.strip().lstrip("=") for r in db_actual_refnos if r.strip()}
    planned_set = {r.strip().lstrip("=") for r in backend_planned_refnos if r.strip()}
    delta = sesno_after - sesno_before

    if expect_no_change:
        if not oracle_passed:
            return {
                "verdict": "gen_or_ingest_bug",
                "sesno_delta": delta,
                "reason": "no-op window failed oracle check",
            }
        return {"verdict": "ok", "sesno_delta": delta, "reason": "no-op window verified"}

    # (1) != (2): PML intent did not materialize in DB file session
    missing_in_db = sorted(intent_set - actual_set)
    if delta <= 0 or (intent_set and missing_in_db):
        return {
            "verdict": "macro_invalid",
            "sesno_delta": delta,
            "missing_in_db": missing_in_db,
            "reason": "PML intent did not match db_session_fixture actual changes (macro bug or no-op)",
        }

    # (1) == (2) != (3): DB changed, but backend planner missed affected root(s)
    missed_by_planner = sorted(intent_set - planned_set) if intent_set else sorted(actual_set - planned_set)
    if missed_by_planner:
        return {
            "verdict": "planner_bug",
            "sesno_delta": delta,
            "missed_by_planner": missed_by_planner,
            "oracle_passed": oracle_passed,
            "reason": "DB session mutated target refnos, but backend planner omitted them",
        }

    # (1) == (2) == (3) but RVM/attr oracle red
    if not oracle_passed:
        return {
            "verdict": "gen_or_ingest_bug",
            "sesno_delta": delta,
            "reason": "PML intent, DB session, and backend plan aligned, but RVM/attribute oracle failed",
        }

    return {
        "verdict": "ok",
        "sesno_delta": delta,
        "reason": "tri-party aligned and oracles passed",
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Tri-party window reconciliation")
    ap.add_argument("--input", required=True, help="JSON payload with window reconciliation fields")
    ap.add_argument("--report", help="Optional output report path")
    args = ap.parse_args()

    payload = json.loads(pathlib.Path(args.input).read_text(encoding="utf-8"))
    res = reconcile_window(**payload)
    rendered = json.dumps(res, ensure_ascii=False, indent=2) + "\n"
    if args.report:
        pathlib.Path(args.report).write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0 if res["verdict"] == "ok" else 1


if __name__ == "__main__":
    raise SystemExit(main())
