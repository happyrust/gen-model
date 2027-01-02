"""Preview and prune unused model inputs in an offline, local RocksDB store.

Run only with writers stopped. A preview is mandatory. An apply rechecks the
preview, checks references while RocksDB is exclusively open, and verifies the
remaining inventory. Only content-addressed model_input rows are eligible.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

HEX = re.compile(r"[0-9a-f]{64}")
BATCH = 64
USAGE = """SELECT input_sha256, input_version FROM {} WHERE input_sha256 != NONE OR input_version != NONE GROUP BY input_sha256, input_version"""
INVENTORY = "SELECT <string>record::id(id) AS k, crypto::sha256(payload) AS digest FROM model_input"
TABLES = ("inst_relate", "tubi_relate")


def check(condition, message):
    if not condition:
        raise ValueError(message)


def valid(key):
    return isinstance(key, str) and HEX.fullmatch(key) is not None


def key_of(row):
    full = row.get("input_sha256")
    check(valid(full), "Invalid input digest. Stop and inspect geometry rows.")
    encoded = row.get("input_version")
    if encoded is None:
        return full
    check(isinstance(encoded, str), "Unexpected input version type.")
    version = json.loads(encoded)
    check(isinstance(version, list) and len(version) == 3, "Unknown input version.")
    key, session, digest = version
    check(
        valid(key)
        and type(session) is int
        and 0 < session <= 0xFFFFFFFF
        and isinstance(digest, str)
        and encoded.startswith('["' + key + '",'),
        "Invalid version. Do not remove any input.",
    )
    return key


def plan(store_id, rows, *tables):
    check(len(tables) == 2, "Need both geometry tables.")
    available = set()
    for row in rows:
        key = row["k"]
        check(valid(key) and key == row["digest"], "Unknown or damaged model input.")
        available.add(key)
    used = {key_of(row) for table in tables for row in table}
    check(not used - available, "Live geometry references a missing input.")
    candidates = sorted(available - used)
    signature = hashlib.sha256(
        json.dumps(
            [store_id, sorted(available), sorted(used)], separators=(",", ":")
        ).encode()
    ).hexdigest()
    return {
        "total": len(available),
        "referenced": len(used),
        "unreferenced": len(candidates),
        "batch": candidates[:BATCH],
        "plan": signature,
    }


def inspect(query, identity):
    sql = ";".join([INVENTORY, *(USAGE.format(t) for t in TABLES)]) + ";"
    result = query(sql)
    check(
        len(result) == 3 and all(isinstance(t, list) for t in result),
        "Incomplete inventory.",
    )
    return plan(identity, *result)


def removal(keys):
    check(
        0 < len(keys) <= BATCH and all(valid(k) for k in keys), "Invalid cleanup list"
    )
    statements = ["BEGIN TRANSACTION", "LET $keys = " + json.dumps(keys)]
    for table in TABLES:
        # Check both legacy references and the dependency ID at the beginning
        # of the canonical version tuple, even if a writer ran since preview.
        statements.append(
            "LET $"
            + table
            + "_uses = (SELECT id FROM "
            + table
            + " WHERE input_sha256 IN $keys OR "
            "(input_version != NONE AND (!type::is::string(input_version) OR "
            "!string::starts_with(input_version, '[\"') OR "
            "string::slice(input_version,2,64) IN $keys)) LIMIT 1)"
        )
        statements.append(
            "IF array::len($" + table + "_uses) > 0 { THROW 'geometry changed'; }"
        )
    ids = ", ".join("model_input:⟨" + key + "⟩" for key in keys)
    statements.append(
        "DELETE "
        + ids
        + " WHERE crypto::sha256(payload) = <string>record::id(id) RETURN NONE"
    )
    statements.append("RETURN 'pruned'")
    statements.append("COMMIT TRANSACTION")
    return "; ".join(statements) + ";"


def prune(query, identity, confirmation=None):
    before = inspect(query, identity)
    if confirmation is None:
        return before
    check(confirmation == before["plan"], "Preview no longer matches this store.")
    keys = before["batch"]
    if not keys:
        return {**before, "removed": 0}
    result = query(removal(keys))
    check(
        result
        and result[0] == "pruned"
        and all(not isinstance(r, str) or r == "pruned" for r in result),
        "Cleanup aborted or unconfirmed. Recheck the store.",
    )
    after = inspect(query, identity)
    check(
        after["referenced"] == before["referenced"]
        and after["total"] == before["total"] - len(keys)
        and set(after["batch"]).isdisjoint(keys),
        "Unexpected post-cleanup inventory.",
    )
    return {**after, "removed": len(keys)}


def offline_command(cli, store, ns, db):
    check(
        store.is_absolute() and store.is_dir() and store == store.resolve(),
        "Use an existing absolute local RocksDB directory without redirects.",
    )
    check(
        all(
            (store / n).is_file() and not (store / n).is_symlink()
            for n in ("CURRENT", "IDENTITY", "LOCK")
        ),
        "Not a RocksDB directory.",
    )
    check(
        not any(ch in store.as_posix() for ch in ("?", "#", "\n", "\r"))
        and not store.as_posix().startswith("//"),
        "Only local paths supported.",
    )
    if os.name == "nt":
        import ctypes

        check(
            ctypes.windll.kernel32.GetDriveTypeW(store.anchor) == 3,
            "Use a fixed local drive.",
        )
    check(all(re.fullmatch(r"[\w.-]+", s) for s in (ns, db)), "Invalid database scope.")
    identity = [
        store.as_posix(),
        (store / "IDENTITY").read_text(encoding="ascii").strip(),
        ns,
        db,
    ]
    check(identity[1], "Empty store identity.")
    command = [
        str(cli.resolve(strict=True)),
        "sql",
        "--endpoint",
        "rocksdb:" + store.as_posix(),
        "--namespace",
        ns,
        "--database",
        db,
        "--json",
        "--hide-welcome",
        "--log",
        "none",
    ]

    def query(sql):
        env = {
            k: v for k, v in os.environ.items() if not k.upper().startswith("SURREAL_")
        }
        p = subprocess.run(
            command,
            input=(sql + "\n").encode(),
            capture_output=True,
            timeout=600,
            env=env,
        )
        check(not p.returncode, "Cannot open offline RocksDB or query failed.")
        check(
            p.stdout.strip() and not p.stderr.strip(),
            "Database command did not produce a clean reply. Check the CLI version and the exclusive database lock.",
        )
        reply = json.loads(p.stdout.decode("utf-8-sig"))
        check(isinstance(reply, list), "Unexpected database reply.")
        return reply

    return query, identity


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--surreal", type=Path, required=True)
    parser.add_argument("--store", type=Path, required=True)
    parser.add_argument("--namespace", required=True)
    parser.add_argument("--database", required=True)
    parser.add_argument("--apply", metavar="PREVIEW_DIGEST")
    opts = parser.parse_args()
    query, identity = offline_command(
        opts.surreal, opts.store, opts.namespace, opts.database
    )
    print(json.dumps(prune(query, identity, opts.apply), indent=2))


if __name__ == "__main__":
    main()
