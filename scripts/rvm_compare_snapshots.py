"""Compare independent full and incremental inventories. Equality is not RVM approval."""
import argparse
import json
import math
import sys
from pathlib import Path


def unique(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def number(value):
    return type(value) in (float, int) and math.isfinite(value)


def inventory(doc, role):
    if doc["role"] != role or doc["complete"] is not True:
        raise ValueError("wrong role or incomplete export")
    rows = doc["objects"]
    if not isinstance(rows, list) or not rows or len(rows) != doc["count"]:
        raise ValueError("empty or truncated inventory")
    index = {}
    for row in rows:
        key = (row["ref"], row["instance"])
        if not all(isinstance(x, str) and x.strip() for x in key):
            raise ValueError("invalid identity")
        if key in index:
            raise ValueError(f"duplicate instance {key}")
        for field, size in (("position_mm", 3), ("bbox_mm", 6), ("quaternion", 4)):
            vector = row[field]
            if not isinstance(vector, list) or len(vector) != size or not all(map(number, vector)):
                raise ValueError(field)
        if not math.isclose(math.hypot(*row["quaternion"]), 1, abs_tol=1e-6):
            raise ValueError("invalid rotation")
        box = row["bbox_mm"]
        if any(a > b for a, b in zip(box, box[3:])):
            raise ValueError("inverted bbox")
        if not isinstance(row["attributes"], dict) or not isinstance(row["connections"], list):
            raise ValueError("invalid attributes or connections")
        if not all(isinstance(x, str) and x for x in row["connections"]):
            raise ValueError("invalid connection")
        if not isinstance(row["owner"], str) or not row["owner"].strip():
            raise ValueError("missing owner")
        index[key] = row
    return index


def compare(full, incremental, mm=1.0, degrees=0.05):
    if not number(mm) or mm < 0 or not number(degrees) or not 0 <= degrees <= 180:
        raise ValueError("invalid tolerance")
    for field in ("project", "db", "session", "source", "config", "dictionary", "frame"):
        value = full[field]
        if not isinstance(value, str) or not value.strip() or value != incremental[field]:
            raise ValueError("invalid or mismatched " + field)
    left = inventory(full, "full")
    right = inventory(incremental, "incremental")
    changes = []
    for key in sorted(left.keys() | right.keys()):
        a, b = left.get(key), right.get(key)
        diff = {}
        if a is None or b is None:
            diff["presence"] = "extra" if a is None else "missing"
        else:
            for field in ("position_mm", "bbox_mm"):
                delta = max(math.dist(a[field][i:i+3], b[field][i:i+3])
                            for i in range(0, len(a[field]), 3))
                if delta > mm:
                    diff[field] = delta
            p, q = a["quaternion"], b["quaternion"]
            cosine = abs(math.sumprod(p, q)) / (math.hypot(*p) * math.hypot(*q))
            angle = math.degrees(2 * math.acos(min(1, cosine)))
            if angle > degrees:
                diff["angle_deg"] = angle
            if a["owner"] != b["owner"]:
                diff["owner"] = True
            if sorted(a["connections"]) != sorted(b["connections"]):
                diff["connections"] = True
            if json.dumps(a["attributes"], sort_keys=True, allow_nan=False) != json.dumps(
                    b["attributes"], sort_keys=True, allow_nan=False):
                diff["attributes"] = True
        if diff:
            changes.append(dict(ref=key[0], instance=key[1], differences=diff))
    return dict(scope="inventory_only", session=full["session"], full=len(left),
                incremental=len(right), position_mm=mm, angle_deg=degrees, changes=changes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("full", type=Path)
    parser.add_argument("incremental", type=Path)
    parser.add_argument("--mm", type=float, default=1)
    parser.add_argument("--degrees", type=float, default=0.05)
    args = parser.parse_args()
    try:
        docs = [json.loads(path.read_bytes(), object_pairs_hook=unique)
                for path in (args.full, args.incremental)]
        result = compare(*docs, args.mm, args.degrees)
        print(json.dumps(result, allow_nan=False))
        return int(bool(result["changes"]))
    except (OSError, KeyError, ValueError, TypeError, OverflowError) as exc:
        print("Invalid snapshot:", exc, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
