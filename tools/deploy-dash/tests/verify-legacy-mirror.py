"""Read-only database checks for a legacy mirror; no rs-server or migration code required.

Set MIRROR_SOURCE_{URL,NS,DB,USER,PASSWORD}, MIRROR_TARGET_{URL,NS,DB,USER,PASSWORD}
to two isolated SurrealDB endpoints using database VIEWER credentials. Use --snapshot
before execution, then --before and --receipt after restarting the destination.
Only aggregate statistics and digests are written. Do not pass credentials on the CLI.
"""
import argparse
import base64
import collections
import hashlib
import json
import os
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path

NAME = re.compile(r"[A-Za-z_][A-Za-z_0-9]*\Z")
HELPERS = {"inst_info", "aabb", "trans"}
EDGE = {"pe_owner", "ref_rev", "inst_relate", "tubi_relate", "geo_relate",
        "nearest_relate", "neg_relate", "room_relate", "room_panel_relate"}
PROTECTED = {"review_tasks", "room_assignment_override", "room_assignment_history",
             "dbnum_write_state", "dbnum_watermark", "storage_version", "queue_control",
             "tree_idx_state", "legacy_export_cursor", "data_face_signature",
             "room_refresh_debt", "model_rebuild_request", "spatial_epoch", "room_member_epoch"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def stable(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                      allow_nan=False).encode("utf8")


def digest(value):
    return hashlib.sha256(stable(value)).hexdigest()


class Database:
    def __init__(self, side):
        prefix = "MIRROR_" + side + "_"
        def env(name):
            return os.environ[prefix + name]
        url = urllib.parse.urlsplit(env("URL"))
        require(url.scheme in ("http", "https") and url.hostname and not url.username
                and not url.password and not url.query and not url.fragment
                and url.path in ("", "/"), "Invalid database URL")
        self.endpoint = url.geturl().rstrip("/") + "/sql"
        self.identity = (url.hostname, url.port, env("NS"), env("DB"))
        auth = base64.b64encode((env("USER") + ":" + env("PASSWORD")).encode()).decode()
        self.headers = {"Authorization": "Basic " + auth, "Accept": "application/json",
                        "surreal-ns": env("NS"), "surreal-db": env("DB"),
                        "surreal-auth-ns": env("NS"), "surreal-auth-db": env("DB")}
        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())

    def one(self, sql):
        req = urllib.request.Request(self.endpoint, data=sql.encode(), headers=self.headers)
        with self.opener.open(req, timeout=900) as response:
            data = json.load(response)
        require(len(data) == 1 and data[0].get("status") == "OK", "Read failed")
        return data[0]["result"]

    def count(self, table, predicate=""):
        require(NAME.fullmatch(table), "Bad table name")
        data = self.one(f"SELECT count() AS n FROM ⟨{table}⟩ {predicate} GROUP ALL;")
        return data[0]["n"] if data else 0

    def stream(self, table, columns="*"):
        require(NAME.fullmatch(table), "Bad table name")
        # Independent of the exporter's record-range pagination. Source and target are stopped.
        start = 0
        while True:
            page = self.one(f"SELECT {columns} FROM ⟨{table}⟩ LIMIT 4096 START {start};")
            require(isinstance(page, list), "Bad response type")
            yield from page
            if len(page) < 4096:
                return
            start += len(page)

    def schema(self):
        data = self.one("INFO FOR DB;")
        return data["tables"], digest(data.get("functions", {}))

    def definition(self, table, tables):
        require(NAME.fullmatch(table), "Bad table name")
        info = self.one(f"INFO FOR TABLE ⟨{table}⟩;")
        return digest([tables.get(table), info])


def hash_table(db, table):
    values = sorted(digest(r) for r in db.stream(table))
    return {"n": len(values), "digest": digest(values)}


def protected(db, mirrored):
    tables, funcs = db.schema()
    keep = {name for name in tables if name not in mirrored} | PROTECTED.intersection(tables)
    result = {"functions": funcs, "tables": {}, "definitions": {}}
    for name in sorted(tables):
        if name.startswith("legacy_stage_"):
            raise ValueError("Unresolved temporary table")
        require(NAME.fullmatch(name), "Nonstandard table needs manual review")
        result["definitions"][name] = db.definition(name, tables)
        if name in keep:
            result["tables"][name] = hash_table(db, name)
    return result


def read_receipt(path):
    data = json.loads(Path(path).read_text(encoding="utf-8-sig"))
    if "legacy_export" in data:
        data = data["legacy_export"]
    return data.get("progress", data)


def mirror_rows(db, table, source):
    if table in ("inst_relate", "tubi_relate"):
        cols = "*, (aabb_d ?? aabb.d) AS aabb_d, (world_trans_d ?? world_trans.d) AS world_trans_d"
    else:
        cols = "*"
    for r in db.stream(table, cols):
        key = r["id"]
        if table in ("inst_relate", "tubi_relate"):
            r.pop("aabb", None)
            r.pop("world_trans", None)
            if table == "inst_relate":
                if source and not r.get("out"):
                    r["out"] = "inst_info:" + key.split(":", 1)[1]
                if str(r.get("booled_id") or "").lower() in ("", "none"):
                    r.pop("booled_id", None)
        if table == "inst_info" and isinstance(r.get("ptset"), dict) and r["ptset"].get("legacy_export"):
            r.pop("ptset")
        if table == "pe" and r.get("old_pe") is None:
            r.pop("old_pe", None)
        yield key, r


def verify_table(src, dst, item):
    name = item["name"]
    expected = {}
    existing_old = set()
    for key, row in mirror_rows(src, name, True):
        require(key not in expected, f"Duplicate source id: {name}")
        if name == "pe" and "old_pe" in row:
            existing_old.add(key)
        expected[key] = digest(row)
    source_count = len(expected)
    extras = mismatches = target_count = 0
    ids = set()
    for key, row in mirror_rows(dst, name, False):
        target_count += 1
        require(key not in ids, f"Duplicate target id: {name}")
        ids.add(key)
        if name == "pe" and key not in existing_old:
            row.pop("old_pe", None)
        want = expected.pop(key, None)
        if want is None:
            extras += 1
        elif digest(row) != want:
            mismatches += 1
    require(source_count == item["total"] == item["inserted"], f"Source count mismatch: {name}")
    require(not mismatches and not expected, f"Projected row mismatch: {name} ({mismatches}, {len(expected)} missing)")
    require((name in HELPERS or not extras) and extras == item["generated"], f"Unexpected extras: {name}")
    require(target_count == item["verified"] == source_count + extras, f"Target count mismatch: {name}")
    return {"source": source_count, "target": target_count, "extra": extras}


def check_links(db, available):
    checks = {"pe": "refno != NONE AND !record::exists(refno)"}
    for t in ("inst_relate", "tubi_relate"):
        checks[t] = ("!record::exists(in) OR !record::exists(out) OR aabb.d=NONE OR world_trans.d=NONE "
                     "OR aabb.d!=aabb_d OR world_trans.d!=world_trans_d")
    for t in ("room_relate", "room_panel_relate", "geo_relate"):
        checks[t] = "!record::exists(in) OR !record::exists(out)"
    result = {name: db.count(name, "WHERE " + predicate) for name, predicate in checks.items()
              if name in available}
    require(not any(result.values()), "Required attribute, model or room links are incomplete")
    return result



def relevant_key(key):
    match = re.fullmatch(r"(?:inst_info|inst_relate|pe|pe_ptset|his_pe):([a-zA-Z0-9_]+)", key)
    return match[1] if match else None


def check_points(src, dst, names):
    if "inst_info" not in names:
        return 0
    expected = {}
    if "pe_ptset" in names:
        for row in src.stream("pe_ptset", "id, ptset"):
            key = relevant_key(row["id"])
            values = row.get("ptset")
            if key and values:
                expected[key] = [values[p]["pt"] for p in sorted(values, key=int)]
    manual = set()
    for row in src.stream("inst_info", "id, ptset"):
        value = row.get("ptset")
        if value is not None and not (isinstance(value, dict) and value.get("legacy_export") is True):
            manual.add(row["id"])
    checked = 0
    for row in dst.stream("inst_info", "id, ptset"):
        key = relevant_key(row["id"])
        if key and row["id"] not in manual:
            pts = row.get("ptset")
            want = expected.get(key)
            if want is None:
                require(pts is None, "Stale generated point set")
            else:
                require(pts == {"d": {"pt": want}, "legacy_export": True}, "Wrong generated point set")
                checked += 1
    return checked


def check_graph(dst, table):
    require(table in EDGE, "Unknown edge type")
    # Deduplicate endpoints first. A single panel or mesh may have thousands of edges.
    # The strings in the query are quoted literals, never identifiers or expressions.
    total = 0
    for end, direction in (("in", "->"), ("out", "<-")):
        seen = collections.defaultdict(list)
        for row in dst.stream(table, f"id, {end}"):
            seen[row[end]].append(row["id"])
        vertices = list(seen)
        total = 0
        start = 0
        while start < len(vertices):
            stop = start
            size = 0
            while stop < min(start + 512, len(vertices)) and size < 8192:
                size += len(seen[vertices[stop]])
                stop += 1
            batch = vertices[start:stop]
            encoded = json.dumps(batch, ensure_ascii=False)
            groups = dst.one(f"RETURN array::map({encoded}, |$v| {{LET $id=<record>$v; "
                             f"RETURN $id{direction}⟨{table}⟩;}});")
            require(len(groups) == len(batch), f"Truncated traversal: {table} {end}")
            for vertex, actual in zip(batch, groups):
                require(sorted(seen[vertex]) == sorted(actual), f"Edge index mismatch: {table} {end}")
                total += len(actual)
            start = stop
        require(total == dst.count(table), f"Incomplete traversal: {table} {end}")
    return total


def primary_rooms(db):
    strongest = {}
    for row in db.stream("room_relate", "out, out.deleted AS deleted, room_num, overlap_fraction, inside_count, center_dist"):
        if row.get("deleted") is True:
            continue
        def descending(field):
            value = row.get(field)
            return (value is None, -(value or 0))
        distance = row.get("center_dist")
        rank = (descending("overlap_fraction"), descending("inside_count"),
                (distance is not None, distance or 0), row.get("room_num") or "")
        key = row["out"]
        if key not in strongest or rank < strongest[key]:
            strongest[key] = rank
    return strongest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--receipt", required=True, help="preview JSON or completed progress/job JSON")
    parser.add_argument("--out", required=True)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--snapshot", action="store_true")
    group.add_argument("--before")
    parser.add_argument("--graph", action="store_true", help="also traverse every distinct endpoint in both directions")
    args = parser.parse_args()
    dst = Database("TARGET")
    report = read_receipt(args.receipt)
    names = {t["name"] for t in report["tables"]}
    require(all(NAME.fullmatch(n) and not n.startswith('legacy_stage_') for n in names),
            "Illegal table name in the receipt")
    require(len(names) == len(report["tables"]) and "pe" in names and not names.intersection(PROTECTED),
            "Invalid mirror set")
    result = {"plan": report["digest"], "target_identity": digest(dst.identity),
              "protected": protected(dst, names)}
    if not args.snapshot:
        before = json.loads(Path(args.before).read_text(encoding="utf-8-sig"))
        require(before["plan"] == result["plan"] and before["target_identity"] == result["target_identity"],
                "Snapshot belongs to another plan or target")
        require(report["state"] == "succeeded" and report["phase"] == "finished", "target execution must be complete")
        require(report["commit"] == "committed" and report["verified"] and not report["cleanup_pending"],
                "Unconfirmed commit or cleanup")
        src = Database("SOURCE")
        require(src.identity != dst.identity, "Source and destination must differ")
        saved = before["protected"]
        after = result["protected"]
        require(saved["tables"] == after["tables"] and saved["functions"] == after["functions"]
                and all(after["definitions"].get(k) == v for k, v in saved["definitions"].items()),
                "Protected data, schema, indexes or functions changed")
        require(names.issubset(after["definitions"]), "Missing table definition")
        require(all(t["state"] == "succeeded" and t["staged"] == t["total"]
                    and t["cleared"] == t["target_count"] for t in report["tables"]),
                "Incomplete per-table report")
        result["trial"] = report["trial"]
        result["counts"] = {}
        for i, item in enumerate(report["tables"], 1):
            result["counts"][item["name"]] = verify_table(src, dst, item)
            if i % 50 == 0:
                print(f"Checked {i} tables", flush=True)
        result["links"] = check_links(dst, names)
        if "pe_owner" in names:
            bad = "WHERE !record::exists(in) OR !record::exists(out)"
            result["source_owner_gaps"] = src.count("pe_owner", bad)
            require(dst.count("pe_owner", bad) == result["source_owner_gaps"], "New pe_owner gaps")
        if "room_relate" in names:
            sql = "SELECT room_num, count() AS n FROM room_relate GROUP BY room_num ORDER BY room_num;"
            groups = src.one(sql)
            require(groups == dst.one(sql), "Room distribution differs")
            result["room_groups"] = len(groups)
            rooms = primary_rooms(src)
            require(rooms == primary_rooms(dst), "Strongest room assignment differs")
            result["primary_rooms"] = len(rooms)
        result["point_sets"] = check_points(src, dst, names)
        if args.graph:
            result["graph"] = {}
            for name in sorted(EDGE.intersection(names)):
                result["graph"][name] = check_graph(dst, name)
                print(f"Graph checked: {name}", flush=True)
        result["checked"] = True
    path = Path(args.out).resolve()
    if os.name == "nt":
        require(path.drive.upper() in ("D:", "E:"), "Use a non-system output drive")
    with path.open("x", encoding="utf8") as output:
        json.dump(result, output, ensure_ascii=False, indent=2)
    print("Snapshot saved" if args.snapshot else ("Trial verified" if result["trial"] else "Mirror verified"))


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        print("Verification failed:", str(e) if isinstance(e, ValueError) and type(e) is ValueError
              else type(e).__name__, file=sys.stderr)
        sys.exit(1)
