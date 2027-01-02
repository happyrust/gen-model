"""Offline three-way checks on normalized inventories, never a full surface verdict."""
import argparse
import json
import sys
from pathlib import Path
from rvm_compare_snapshots import compare, inventory, unique


def check(before, design, actual, rebuilt):
    if design["role"] != "design" or before["role"] != "baseline":
        raise ValueError("expected baseline and design inventories")
    if before["session"] == design["session"]:
        raise ValueError("unchanged session")
    for field in ("project", "db", "config", "dictionary", "frame"):
        if before[field] != design[field]:
            raise ValueError("baseline mismatch " + field)
    for field in ("session", "source"):
        if not isinstance(before[field], str) or not before[field].strip():
            raise ValueError("invalid baseline " + field)
    inventory(before, "baseline")
    inventory(actual, "incremental")
    inventory(rebuilt, "full")

    def differences(left, right):
        rows = compare(dict(left, role="full"), dict(right, role="incremental"))["changes"]
        return {(r["ref"], r["instance"]): r["differences"] for r in rows}

    ab = differences(design, actual)
    ac = differences(design, rebuilt)
    cb = differences(rebuilt, actual)
    # Only temporal comparisons may span source versions.
    prior = dict(before, session=design["session"], source=design["source"])
    expected = differences(prior, design)
    observed = differences(prior, actual)
    findings = []
    for key in sorted(ab.keys() | ac.keys() | cb.keys()):
        if key in ab and key in cb and key not in ac:
            cause = "incremental"
        elif key in ab and key in ac and key not in cb:
            cause = "shared_generation_or_mapping"
        elif key in ac and key in cb and key not in ab:
            cause = "full_rebuild"
        else:
            cause = "conflict"
        presence = ab.get(key, {}).get("presence")
        change = expected.get(key, {}).get("presence")
        if key not in ab:
            kind = "reference_disagreement"
        elif presence == "extra":
            kind = "residual" if change == "missing" else "unexpected_instance"
        elif presence == "missing":
            kind = "missing_new" if change == "extra" else "unexpected_deletion"
        elif key not in expected:
            kind = "unintended_change"
        elif key not in observed:
            kind = "missed_update"
        else:
            kind = "incorrect_update"
        findings.append(dict(ref=key[0], instance=key[1], cause=cause, kind=kind,
                             design_actual=ab.get(key), design_full=ac.get(key),
                             full_actual=cb.get(key)))
    return dict(scope="inventory_only", session=design["session"],
                baseline=before["session"], expected_instances=len(expected),
                observed_instances=len(observed), findings=findings,
                status="differences" if findings else "inventory_match")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "design", "incremental", "full"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    try:
        result = check(*(json.loads(p.read_bytes(), object_pairs_hook=unique)
                         for p in vars(args).values()))
        print(json.dumps(result, allow_nan=False))
        return int(bool(result["findings"]))
    except (OSError, KeyError, ValueError, TypeError, OverflowError) as exc:
        print("Incomplete evidence:", exc, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
