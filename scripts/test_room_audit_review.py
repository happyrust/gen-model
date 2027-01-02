import copy
import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from room_audit_review import MANIFEST_FIELDS, review


class ReviewTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.summary = dict(status="completed", roots=2, scanned_roots=2, processed=2,
                            run_id="1", dbnum=1, mode="manual", generation="g", verdict="incomplete",
                            empty_roots=0, shared_elements=1, distinct_elements=1, failed_roots=0,
                            changed_primary=0, provisional_changes=1, issues=0, unchecked=2,
                            predicate_version="room-predicate-exact-mesh-v2.1", oracle_version="winding-union-clip-v3",
                            watermark=dict(applied_sesno=1, model_sesno=1, state_revision=2,
                                           model_room_generation="g"))
        self.source = dict(kind="instance_sources", element="1_3", root="1/1",
                           source_roots=["1/1", "1/2"], records=2, instances=1,
                           status="info", bounds_conflict=False)
        self.failed = dict(kind="room_model_failed", room="2_1", status="unknown", root="1/1")
        self.pair = dict(kind="room_union", room="2_2", element="1_3", root="1/1", status="agree",
                         v2_member=False, contact=None, v3_fraction=0.75)
        self.other = dict(self.pair, room="2_3", v3_fraction=0.25)
        self.primary = dict(kind="shadow_primary", element="1_3", root="1/1", status="unknown",
                            candidates=2, provisional=True, changed=True, v2_primary="2_1", v3_primary="2_2",
                            ranked=[["2_2", 0.75, 7, 1.5, "A"], ["2_3", 0.25, 5, 2.5, "B"]])
        self.rows = [self.source, self.failed, self.pair, self.other, self.primary]

    def modern(self):
        self.summary.update(schema_version=2, confidence="incomplete", root_coverage=1.0, observed_failures=0,
                            reason_counts=dict(room_model_failed=1, shadow_primary=1),
                            evidence_counts=dict(manifest=1, instance_sources=1, room_model_failed=1,
                                                 room_union=2, shadow_primary=1, root_inventory=2),
                            union_counts=dict(agree=2))
        self.primary["candidate_rooms"] = ["2_2", "2_3"]
        self.rows.insert(0, dict(kind="manifest", status="info",
                                 **{k: self.summary[k] for k in MANIFEST_FIELDS}))
        for root in self.source["source_roots"]:
            self.rows.append(dict(kind="root_inventory", status="info", root=root, elements={"1_3": 1},
                                  excluded_panels=0, evaluated={"1_3": 1} if root == "1/1" else {},
                                  failed_elements=[], stored_checked=True))

    def export(self, reseal=True):
        raw = "".join(json.dumps(r) + "\n" for r in self.rows).encode()
        if "schema_version" in self.summary and reseal:
            self.summary.update(findings_rows=len(self.rows), findings_sha256=hashlib.sha256(raw).hexdigest())
        (self.folder / "summary.json").write_text(json.dumps(self.summary), encoding="utf-8")
        (self.folder / "findings.jsonl").write_bytes(raw)
        return review(self.folder)

    def test_shared_audit_contract(self):
        fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/room-audit/verification-v1.json"
        cases = json.loads(fixture.read_text(encoding="utf-8"))
        self.assertEqual(cases["version"], 1)
        for case in cases["cases"]:
            with self.subTest(case=case["name"]):
                summary = {**cases["summary"], **case.get("summary_changes", {})}
                text = json.dumps(summary, separators=(",", ":"))
                for before, after in case.get("summary_edits", []):
                    self.assertIn(before, text)
                    text = text.replace(before, after, 1)
                rows = case.get("findings", cases["findings"]).splitlines(keepends=True)
                for index, line in case.get("replace_rows", {}).items():
                    rows[int(index)] = line
                (self.folder / "summary.json").write_bytes(text.encode())
                (self.folder / "findings.jsonl").write_bytes("".join(rows).encode())
                if case["expect"] == "reject":
                    with self.assertRaises(ValueError):
                        review(self.folder)
                else:
                    result = review(self.folder)
                    if case["expect"] == "legacy":
                        self.assertTrue(result["legacy_read_only"])
                    else:
                        self.assertEqual(result["v2_verdict"], case["expect"])
                        self.assertEqual(result["verdict"], "review_required")

    def test_legacy_is_read_only_and_keeps_both_roots_and_invalid_room(self):
        result = self.export()
        self.assertTrue(result["legacy_read_only"])
        self.assertEqual(result["focus"]["原房间网格无效"], 1)
        content = (self.folder / "primary_changes.csv").read_text(encoding="utf-8-sig")
        self.assertIn("1/1 1/2", content)
        self.assertIn("旧格式", content)
        self.assertEqual(len((self.folder / "unverified.jsonl").read_text().splitlines()), 2)

    def test_legacy_corruption_rejected_before_export(self):
        a, b, c, d, e = self.rows
        for name, rows in {
            "删除候选": [a, b, c, e],
            "调换排名": [a, b, c, d, dict(e, ranked=e["ranked"][::-1])],
            "改主房间": [a, b, c, d, dict(e, v3_primary=e["v2_primary"])],
            "改待核标记": [a, b, c, d, dict(e, provisional=False)],
            "重复来源": self.rows + [a],
            "追加拓扑错误": self.rows + [dict(kind="topology_missing", room="2_1", panel="1_1", status="fail")],
            "重复候选": self.rows + [d],
            "缺少结论": self.rows[:-1],
            "重复结论": self.rows + [e],
        }.items():
            with self.subTest(name):
                self.rows = rows
                with self.assertRaises(ValueError):
                    self.export()
                self.assertFalse((self.folder / "review.json").exists())
                self.assertFalse((self.folder / "primary_changes.csv").exists())

    def test_legacy_element_room_model_failure_is_not_a_library_failure(self):
        self.rows[1] = dict(kind="room_model_failed", root="1/1", element="1_3")
        self.summary.update(issues=1, unchecked=1, verdict="failed")
        result = self.export()
        self.assertNotIn("原房间网格无效", result["focus"])
        self.assertEqual(result["observed_failures"], 1)

    def test_integrity_check_and_originals_preserved(self):
        self.modern()
        result = self.export()
        self.assertFalse(result["legacy_read_only"])
        self.assertEqual(result["findings_rows"], len(self.rows))
        self.assertEqual(result["findings_sha256"], self.summary["findings_sha256"])
        self.assertEqual(self.summary, json.loads((self.folder / "summary.json").read_bytes()))
        self.failed["detail"] = "事后改写"
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.export(reseal=False)
        del self.failed["detail"]
        self.summary["findings_rows"] -= 1
        with self.assertRaisesRegex(ValueError, "findings_rows"):
            self.export(reseal=False)

    def test_resealed_inconsistent_rows(self):
        self.modern()
        for row, patch in [
            (self.primary, dict(candidate_rooms=["2_3", "9_1"])),
            (self.primary, dict(candidate_rooms=["2_2", "2_2"])),
            (self.primary, dict(changed=False)),
            (self.primary, dict(status="review", provisional=False)),
            (self.primary, dict(ranked=[self.primary["ranked"][0]] * 2)),
            (self.primary, dict(ranked=[["2_2", 0.75, 7, float("nan"), "A"]] + self.primary["ranked"][1:])),
            (self.pair, dict(root="1/2")),
            (self.pair, dict(v3_fraction=0.7)),
            (self.pair, dict(v3_fraction=True)),
            (self.source, dict(source_roots=["1/1", "1/1"])),
            (self.source, dict(source_roots=["1/1", "1/3"])),
            (self.source, dict(instances=3)),
            (self.source, dict(instances=2)),
            (self.source, dict(records=3)),
            (self.rows[-1], dict(elements={"1_3": 2})),
            (self.rows[-1], dict(root="1/1")),
            (self.rows[0], dict(run_id="3")),
            (self.summary, dict(reason_counts={})),
            (self.summary, dict(observed_failures=1)),
            (self.summary, dict(issues=False)),
            (self.summary, dict(schema_version=3)),
            (self.summary, dict(verdict="review_required")),
        ]:
            with self.subTest(patch=patch):
                saved = copy.deepcopy(row)
                row.update(patch)
                with self.assertRaises(ValueError):
                    self.export()
                row.clear()
                row.update(saved)

    def test_unknown_reasons_and_observed_failure_are_independent(self):
        self.modern()
        self.source.update(bounds_conflict=True, status="unknown")
        for row in (self.pair, self.other, self.primary):
            row.update(incomplete_input=True, confidence="incomplete")
        self.pair.update(status="fail", reason="geometry_conflict")
        self.other.update(status="unknown", reason="budget_cells")
        self.summary.update(unchecked=5, observed_failures=1, union_counts={"fail": 1, "unknown": 1},
                            reason_counts=dict(instance_sources=1, room_model_failed=1, geometry_conflict=1,
                                               budget_cells=1, incomplete_input=1))
        result = self.export()
        self.assertEqual(result["observed_failures"], 1)
        self.assertEqual(result["issues"], 0)
        self.assertEqual(result["reason_counts"]["budget_cells"], 1)
        self.assertEqual(result["confidence"], "incomplete")
        self.assertEqual(result["verdict"], "incomplete")
        self.assertIn(b'"status": "fail"', (self.folder / "unverified.jsonl").read_bytes())

    def test_gap_list_has_traceable_ids_and_rejects_damaged_exports(self):
        import csv
        self.modern()
        self.export()
        path = self.folder / "input_gaps.csv"
        before = path.read_bytes()
        with path.open(encoding="utf-8-sig") as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["房间"], "2_1")
        self.assertEqual(self.rows[int(rows[0]["明细行"]) - 1], self.failed)
        self.primary["changed"] = False
        with self.assertRaises(ValueError):
            self.export()
        self.assertEqual(path.read_bytes(), before)

    def verified(self):
        self.modern()
        self.rows.remove(self.failed)
        self.primary.update(v2_primary="2_3", provisional=False, status="review")
        for pair in (self.pair, self.other):
            pair.update(v2_member=True, interval=[pair["v3_fraction"]] * 2)
        self.primary["v2_ranked"] = [
            dict(room="2_3", panel="2_11", number="B", fraction=0.8, corners=2, distance=1.0),
            dict(room="2_2", panel="2_12", number="A", fraction=0.4, corners=2, distance=1.0),
        ]
        self.summary.update(schema_version=4, confidence="complete", verdict="review_required",
                            provisional_changes=0, changed_primary=1, reason_counts={}, unchecked=0,
                            predicate_version="room-predicate-exact-mesh-v2.2",
                            oracle_version="winding-union-column-v7", v2_verdict="passed")
        self.summary["evidence_counts"].pop("room_model_failed")
        self.summary["evidence_counts"].update(root_replay=2, source_replay=1)
        self.rows[0].update({k: self.summary[k] for k in MANIFEST_FIELDS})
        for root in self.source["source_roots"]:
            self.rows.append(dict(kind="root_replay", status="info", root=root, zone="1/9",
                                  session=1, nodes=2, empty=False, line_only=0, elements={"1_3": 1}))
        self.rows.append(dict(kind="source_replay", status="info", session=1, zones=1, nodes=4,
                              instances=1, elements=1, roots=2, catalogue_gaps=0, without_instances=0))

    def test_replay_binds_the_source_and_preserves_review(self):
        self.verified()
        report = self.export()
        self.assertEqual((report["v2_verdict"], report["verdict"]), ("passed", "review_required"))
        for row, patch in [(self.rows[-1], dict(instances=2)), (self.rows[-2], dict(elements={})),
                           (self.rows[-1], dict(session=2)), (self.rows[-2], dict(empty=True)),
                           (self.rows[-2], dict(root="1/4")),
                           (self.pair, dict(interval=[0.3, 0.4])), (self.pair, dict(v2_member=False)),
                           (self.other, dict(contact="touch_point")), (self.rows[-1], dict(catalogue_gaps=1))]:
            with self.subTest(change=patch):
                saved = copy.deepcopy(row)
                row.update(patch)
                with self.assertRaises(ValueError):
                    self.export()
                row.clear()
                row.update(saved)
        self.rows.pop()
        del self.summary["evidence_counts"]["source_replay"]
        with self.assertRaises(ValueError):
            self.export()

    def test_older_report_cannot_claim_new_acceptance(self):
        self.modern()
        self.summary["v2_verdict"] = "passed"
        with self.assertRaises(ValueError):
            self.export()

    def test_wrong_watermark_cannot_claim_acceptance(self):
        self.verified()
        self.summary["watermark"]["model_room_generation"] = "old"
        with self.assertRaises(ValueError):
            self.export()

    def test_v2_winner_is_replayed_even_if_summary_is_resealed(self):
        self.verified()
        self.primary.update(v2_primary="2_2", changed=False)
        self.summary.update(changed_primary=0)
        with self.assertRaisesRegex(ValueError, "V2 主房间"):
            self.export()

    def test_removing_an_entire_v2_candidate_is_not_a_valid_report(self):
        self.verified()
        self.rows.remove(self.pair)
        self.primary.update(v3_primary="2_3", changed=False, candidates=1, candidate_rooms=["2_3"],
                            ranked=self.primary["ranked"][1:])
        self.summary.update(changed_primary=0, union_counts=dict(agree=1))
        self.summary["evidence_counts"]["room_union"] = 1
        with self.assertRaisesRegex(ValueError, "V2 主房间"):
            self.export()

    def test_wrong_zone_cannot_own_a_replayed_root(self):
        self.verified()
        self.rows[-2].update(zone="2/9")
        with self.assertRaisesRegex(ValueError, "不属于本库"):
            self.export()
        self.rows[-2].update(zone="8193/9")
        self.summary["dbnum"] = 1
        self.rows[-3].update(zone="8193/9")
        self.assertEqual(self.export()["v2_verdict"], "passed")

    def test_v2_same_number_tie_breaks_by_numeric_identity(self):
        self.verified()
        high, low = self.primary["v2_ranked"]
        high.update(number="R", fraction=0.5)
        low.update(number="R", fraction=0.5)
        with self.assertRaisesRegex(ValueError, "V2 排名"):
            self.export()
        self.primary["v2_ranked"].reverse()
        self.primary.update(v2_primary="2_2", changed=False)
        self.summary.update(changed_primary=0)
        self.assertEqual(self.export()["v2_verdict"], "passed")
        high["panel"] = low["panel"]
        with self.assertRaisesRegex(ValueError, "重复面板"):
            self.export()

    def test_format_three_cannot_authorize_v2(self):
        self.verified()
        self.summary["oracle_version"] = self.rows[0]["oracle_version"] = "winding-union-column-v6"
        self.summary["schema_version"] = self.rows[0]["schema_version"] = 3
        del self.primary["v2_ranked"]
        old = self.export()
        self.assertTrue(old["legacy_read_only"])
        self.assertNotIn("v2_verdict", old)

    def test_unexplained_empty_root_keeps_other_replay_evidence(self):
        self.verified()
        self.rows.append(dict(kind="root_inventory", root="1/8", status="info", stored_checked=True,
                              elements={}, evaluated={}, failed_elements=[], excluded_panels=1))
        self.rows.append(dict(kind="root_replay", root="1/8", zone="1/9", session=1, status="unknown",
                              nodes=2, line_only=0, empty=True, elements={}, reason="unexplained_empty_root",
                              unverified_nodes=["1/8"]))
        self.rows[-3]["roots"] = 3
        self.summary.update(roots=3, scanned_roots=3, processed=3, unchecked=1, failed_roots=1,
                            root_coverage=2 / 3, verdict="incomplete",
                            v2_verdict="incomplete", confidence="incomplete", reason_counts={"unexplained_empty_root": 1})
        self.rows[0]["roots"] = 3
        self.summary["evidence_counts"].update(root_replay=3, root_inventory=3)
        self.assertEqual(self.export()["v2_verdict"], "incomplete")
        for patch in (dict(unverified_nodes=[]), dict(unverified_nodes=["2/1"]), dict(status="info")):
            saved = copy.deepcopy(self.rows[-1])
            self.rows[-1].update(patch)
            with self.assertRaises(ValueError):
                self.export()
            self.rows[-1] = saved

    def test_v6_is_read_only_even_for_a_complete_format_four_report(self):
        self.verified()
        self.summary["oracle_version"] = self.rows[0]["oracle_version"] = "winding-union-column-v6"
        result = self.export()
        self.assertTrue(result["legacy_read_only"])
        self.assertNotIn("v2_verdict", result)
        self.primary.update(v2_primary="2_2", changed=False)
        self.summary.update(changed_primary=0)
        with self.assertRaises(ValueError):
            self.export()

    def test_partial_run(self):
        self.summary["processed"] = 1
        with self.assertRaises(ValueError):
            self.export()


if __name__ == "__main__":
    unittest.main()
