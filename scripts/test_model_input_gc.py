"""Exercise deletion against a disposable, local RocksDB store only."""

import os
from pathlib import Path
import unittest
import hashlib
import json
import tempfile
import subprocess

import model_input_gc as gc


def key(word):
    return hashlib.sha256(word.encode()).hexdigest()


def rows(*words):
    return [{"k": key(w), "digest": key(w)} for w in words]


def use(word, legacy=False):
    return {
        "input_sha256": key(word) if legacy else key("model " + word),
        "input_version": None
        if legacy
        else json.dumps([key(word), 42, "source"], separators=(",", ":")),
    }


class Inventory(unittest.TestCase):
    def test_both_table_formats_and_batch_bound(self):
        data = rows("old", "current", "many", "tube", *(str(n) for n in range(91)))
        p = gc.plan(
            "a",
            data,
            [use("old", True), use("current")],
            [use("tube"), use("many", True)],
        )
        self.assertEqual(
            (p["total"], p["referenced"], p["unreferenced"], len(p["batch"])),
            (95, 4, 91, 64),
        )
        self.assertFalse(
            set(p["batch"]) & {key(w) for w in ["old", "current", "tube", "many"]}
        )
        self.assertNotEqual(
            p["plan"],
            gc.plan(
                "b",
                data,
                [use("old", True), use("current")],
                [use("tube"), use("many", True)],
            )["plan"],
        )

    def test_damaged_input_or_unknown_reference_is_not_collectable(self):
        for d in [
            {"input_sha256": "bad"},
            use("missing"),
            {"input_sha256": key("a"), "input_version": "{}"},
            {"input_sha256": key("a"), "input_version": "[]"},
        ]:
            with self.assertRaises(ValueError):
                gc.plan("store", rows("a"), [d], [])
        with self.assertRaises(ValueError):
            gc.plan("store", [{"k": key("a"), "digest": key("b")}], [], [])

    def test_rejected_preview_never_sends_mutation(self):
        calls = []

        def query(statement):
            calls.append(statement)
            return [rows("a"), [], []]

        with self.assertRaises(ValueError):
            gc.prune(query, "test", "wrong")
        self.assertEqual(len(calls), 1)
        self.assertTrue(calls[0].startswith("SELECT"))
        with self.assertRaises(ValueError):
            gc.prune(lambda _: ["unexpected"], "test")

    def test_invalid_ids_rejected(self):
        for values in [[], ["not_a_key"], [key("a")] * 65]:
            with self.assertRaises(ValueError):
                gc.removal(values)

    @unittest.skipUnless(
        os.environ.get("AIOS_REPLAY_SURREAL_EXE"), "requires local SurrealDB CLI"
    )
    def test_rocksdb_round_trip_and_reference_change(self):
        exe = Path(os.environ["AIOS_REPLAY_SURREAL_EXE"])
        root = Path(tempfile.gettempdir()).resolve()
        if os.name == "nt":
            self.assertIn(root.drive.upper(), ("D:", "E:"))
        with tempfile.TemporaryDirectory(dir=root, prefix="model-input-gc-") as d:
            store = Path(d) / "db"
            words = ["old", "tube", "inst", "other", "reference", "dangling", "unused"]

            def insert(name):
                return (
                    "CREATE model_input:⟨" + key(name) + "⟩ SET payload='" + name + "'"
                )

            def reference(name, table, record, legacy=False):
                row = use(name, legacy)
                fields = "input_sha256='" + row["input_sha256"] + "'"
                if not legacy:
                    fields += ",input_version='" + row["input_version"] + "'"
                return "CREATE " + table + ":" + record + " SET " + fields

            queries = [insert(w) for w in words] + [
                reference("old", "inst_relate", "one", True),
                reference("tube", "tubi_relate", "two"),
                reference("inst", "inst_relate", "three"),
                reference("other", "tubi_relate", "four", True),
                "CREATE inst_relate:plain SET model_sesno=4",
            ]
            result = subprocess.run(
                [
                    exe,
                    "sql",
                    "--endpoint",
                    "rocksdb:" + store.as_posix(),
                    "--namespace",
                    "test",
                    "--database",
                    "gc",
                    "--json",
                    "--hide-welcome",
                    "--log",
                    "none",
                ],
                input=("; ".join(queries) + ";\n").encode(),
                capture_output=True,
                timeout=90,
                cwd=d,
                env={
                    k: v
                    for k, v in os.environ.items()
                    if not k.upper().startswith("SURREAL_")
                },
            )
            self.assertEqual(result.returncode, 0)
            q, ident = gc.offline_command(exe, store, "test", "gc")
            before = gc.prune(q, ident)
            self.assertEqual(
                (before["total"], before["referenced"], before["unreferenced"]),
                (7, 4, 3),
            )
            self.assertEqual(gc.prune(q, ident), before)
            q(reference("reference", "tubi_relate", "changed") + ";")
            with self.assertRaises(ValueError):
                gc.prune(q, ident, before["plan"])
            fresh = gc.prune(q, ident)
            self.assertEqual(fresh["referenced"], 5)
            for obj in ("old", "tube", "inst", "other", "reference"):
                reply = q(gc.removal([key("unused"), key(obj)]))
                self.assertNotIn("pruned", reply)
                self.assertEqual(gc.prune(q, ident), fresh)
            moved = gc.prune(q, ident, fresh["plan"])
            self.assertEqual(
                (moved["total"], moved["removed"], moved["referenced"]), (5, 2, 5)
            )
            self.assertEqual(gc.prune(q, ident, moved["plan"])["removed"], 0)
            self.assertEqual(
                q(
                    "SELECT count() AS n FROM inst_relate GROUP ALL; SELECT count() AS n FROM tubi_relate GROUP ALL;"
                ),
                [[{"n": 3}], [{"n": 3}]],
            )


if __name__ == "__main__":
    unittest.main()
