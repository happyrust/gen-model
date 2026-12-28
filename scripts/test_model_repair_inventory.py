import json
import tempfile
import unittest
from pathlib import Path

from model_repair_inventory import inventory


def state(dbnum, project="A", **extra):
    base = dict(project=project, dbnum=dbnum, db_type="DESI", applied_sesno=26, model_sesno=26, model_generator="new")
    return {**base, **extra}


def task(name, dbnum=8000, project="A", day="01", **extra):
    result = dict(status="success", model_verdict="in_sync", units=[], batch=dict(status="applied", end_sesno=26))
    return dict(project=project, dbnum=dbnum, db_type="DESI", state="succeeded", task_id=name, kind="data_batch",
                started_at=f"2026-09-{day}T06:00:00Z", finished_at=f"2026-09-{day}T06:10:00Z",
                end_sesno=26, result={**result, **extra})


PROOF = dict(model_scope="whole_library", model_execution="complete", model_watermark_advanced=False,
             model_deferred_roots=0, batch=None)


class InventoryTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name)

    def log(self, *tasks, name="2026-10-01"):
        with (self.path / f"task-history-{name}.jsonl").open("a", encoding="utf-8") as output:
            for row in tasks:
                print(json.dumps(row) if isinstance(row, dict) else row, file=output)

    def scan(self, *watermarks, **kwargs):
        return inventory(dict(watermarks=watermarks, **kwargs), [self.path], 2)

    def test_old_archives_and_generator_candidates_are_deduplicated_per_project(self):
        risk = task("old", warnings=["model_incremental=false"])
        self.log(risk, risk, name="2026-01-01")
        for day in range(1, 32):
            self.log(*([task("skip", dbnum=9999)] * 170), name=f"2026-10-{day:02}")
        report = self.scan(*(state(i, model_generator="old") for i in range(8000, 8004)),
                           state(8000, project="B"), target_generator="new")
        self.assertEqual(report["batches"], [dict(project="A", pilot=8000, subsequent=[[8001, 8002], [8003]])])
        self.assertEqual(report["libraries"][0]["task_ids"], ["old"])
        self.assertEqual(len(report["libraries"][0]["reasons"]), 2)
        self.assertEqual(report["libraries"][-1]["action"], "review")

    def test_only_a_later_verified_whole_library_closes_evidence(self):
        self.log(task("risk", warnings=["model_incremental=false"]),
                 task("roots", day="02", **{**PROOF, "model_scope": "explicit_roots"}),
                 task("partial", day="03", **PROOF, model_pending_reason="blocked_by_data"))
        self.assertEqual(self.scan(state(8000))["libraries"][0]["action"], "rebuild")
        self.log(task("full", day="04", **PROOF))
        self.assertEqual(self.scan(state(8000))["libraries"][0]["action"], "covered")
        self.log(task("again", day="05", warnings=["模型暂扣 3 个根"]))
        self.assertEqual(self.scan(state(8000))["libraries"][0]["task_ids"], ["again"])

    def test_missing_logs_invalid_lines_and_legacy_empty_are_not_proof(self):
        self.assertTrue(self.scan(state(8000))["issues"])
        self.log("{", task("empty"), task("new", dbnum=8001, model_execution="deferred", model_pending_reason="disabled"))
        report = self.scan(state(8000), state(8001, model_sesno=24), state(8002, writing=True, model_generator=None),
                           target_generator="new")
        self.assertEqual(len(report["issues"]), 1)
        self.assertEqual([r["action"] for r in report["libraries"]], ["review", "recover", "review"])
        self.assertFalse(report["batches"])

    def test_only_settings_covering_the_entire_run_count(self):
        self.log(task("inside"), task("outside", dbnum=8001, day="02"))
        setting = dict(project="A", start="2026-09-01T14:00:00+08:00", end="2026-09-01T14:11:00+08:00",
                       model_incremental=False, model_incremental_types=[])
        report = self.scan(state(8000), state(8001), settings=[setting])
        self.assertEqual([r["action"] for r in report["libraries"]], ["rebuild", "review"])
        with self.assertRaises(ValueError):
            self.scan(state(8000), settings=[setting, setting])

    def test_pending_handoff_or_stale_catalogue_prevents_coverage(self):
        self.log(task("full", **PROOF))
        row = state(8000, model_catalogue_observations=[dict(dbnum=7000, session=12)])
        def action(version, elements, project="A"):
            return self.scan(row, catalogues=[dict(project="A", dbnum=7000, session=version)],
                             handoffs=[dict(project=project, target_dbnum=8000, elements=elements)])["libraries"][0]["action"]
        self.assertEqual(action(13, []), "review")
        self.assertEqual(action(12, ["24384/1"]), "review")
        self.assertEqual(action(12, []), "covered")
        self.assertEqual(action(12, ["24384/1"], "B"), "covered")
        self.assertEqual(self.scan(row)["libraries"][0]["action"], "review")

    def test_default_batches_have_only_one_library(self):
        self.log(task("old", warnings=["model_incremental=false"]))
        snapshot = dict(watermarks=[state(i, model_generator="old") for i in range(8000, 8004)],
                        target_generator="new")
        report = inventory(snapshot, [self.path])
        self.assertEqual(report["batches"][0]["subsequent"], [[8001], [8002], [8003]])

    def test_failed_or_malformed_newer_task_cannot_become_clean_history(self):
        failed = task("failed", day="02", **PROOF)
        failed["state"] = "failed"
        malformed = task("bad", dbnum=8001, day="02", **PROOF)
        malformed["result"]["batch"] = {"dbnum": 8000}
        self.log(task("full", **PROOF), task("other", dbnum=8001, **PROOF), failed, malformed)
        a = state(8000)
        a["owner_project"] = a.pop("project")
        result = self.scan(a, state(8001))
        self.assertEqual([r["action"] for r in result["libraries"]], ["review", "review"])
        self.assertEqual(len(result["issues"]), 1)

    def test_unfinished_rebuild_excludes_duplicate_pilot_across_restarts(self):
        self.log(task("old", warnings=["model_incremental=false"]))
        for status in ("pending", "review", "failed", "unknown"):
            request = dict(project="A", dbnum=8000, status=status, request_id="req1", target_sesno=26)
            report = self.scan(state(8000, model_generator="old"), state(8001, model_generator="old"),
                               state(8000, "B", model_generator="old"), target_generator="new",
                               rebuild_requests=[request])
            self.assertEqual(report["libraries"][0]["action"], "review")
            self.assertEqual(report["libraries"][0]["rebuild_request_id"], "req1")
            self.assertEqual([(b["project"], b["pilot"]) for b in report["batches"]], [("A", 8001), ("B", 8000)])

    def test_completed_request_must_match_confirmed_task_and_version(self):
        self.log(task("new", **PROOF, model_request_outcome="covered", geometry_completed=True,
                      room_pending=False, model_roots_planned=2, model_roots_succeeded=2, rebuild_request_id="req1"))
        request = dict(project="A", dbnum=8000, request_id="req1", task_id="new", status="completed",
                       target_sesno=25, completed_sesno=26, generator="new")
        def check(**changes):
            return self.scan(state(8000), target_generator="new",
                             rebuild_requests=[{**request, **changes}])["libraries"][0]["action"]
        self.assertEqual(check(), "covered")
        for changes in (dict(status="pending"), dict(request_id="another"), dict(task_id="another"),
                        dict(completed_sesno=27), dict(completed_sesno=24), dict(target_sesno=27)):
            self.assertEqual(check(**changes), "review", changes)
        self.assertEqual(check(generator="old", completed_sesno=25, target_sesno=25), "review")

    def test_partial_or_inconsistent_receipts_never_prove_coverage(self):
        for i, bad in enumerate([dict(model_request_outcome="partial"), dict(model_request_outcome="handed_off"),
                                 dict(room_pending=True), dict(geometry_completed=False),
                                 dict(model_roots_planned=2, model_roots_succeeded=1),
                                 dict(model_roots_planned=0), dict(model_roots_succeeded=-1),
                                 dict(model_roots_planned=True, model_roots_succeeded=1),
                                 dict(remainder_task_id="still-running"), dict(model_execution="failed")]):
            self.log(task("new", dbnum=9000+i, **{**PROOF, **bad}))
            self.assertEqual(self.scan(state(9000+i))["libraries"][0]["action"], "review", bad)

    def test_pending_dependency_blocks_upgrade_pilot_and_recovery(self):
        self.log(task("new", **PROOF))
        for model in (24, 26):
            report = self.scan(state(8000, model_generator="old", model_sesno=model), target_generator="new",
                               handoffs=[dict(project="A", target_dbnum=8000, elements=["24384/1"])])
            self.assertEqual(report["libraries"][0]["action"], "review")
            self.assertFalse(report["batches"])

    def test_reject_conflicting_identity_and_duplicate_request_rows(self):
        self.log(task("new", **PROOF))
        request = dict(project="A", dbnum=8000, status="pending", request_id="r")
        with self.assertRaises(ValueError):
            self.scan(state(8000), rebuild_requests=[request, request])
        with self.assertRaises(ValueError):
            self.scan(state(8000, owner_project="B"))
        with self.assertRaises(ValueError):
            self.scan(state(8000, writing="false"))

    def test_malformed_history_must_not_release_a_pilot(self):
        self.log("{", task("new", **PROOF))
        report = self.scan(state(8000, model_generator="old"), target_generator="new")
        self.assertTrue(report["issues"])
        self.assertFalse(report["batches"])

    def test_no_missing_snapshot_or_invalid_batch_size(self):
        with self.assertRaises(ValueError):
            inventory({"watermarks": []}, [self.path])
        with self.assertRaises(ValueError):
            inventory({"watermarks": [state(8000)]}, [self.path], 0)
        with self.assertRaises(ValueError):
            self.scan(state(8000), state(8000))


if __name__ == "__main__":
    unittest.main()
