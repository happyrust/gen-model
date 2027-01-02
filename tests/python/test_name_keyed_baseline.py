"""名称提资基准的只读汇总回归。"""
import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch


with patch.object(sys, "path", [str(Path(__file__).resolve().parents[2] / "scripts"), *sys.path]):
    import check_name_keyed_baseline as check


def unit(source=None, problem=None, new=False):
    return dict(name="/private", refno="24384/741", category="added" if new else "modified",
                baseline_source=source, baseline_problem=problem, never_published=new,
                baseline_sesno=10 if source else None)


def response():
    return dict(dbnum=8000, a=None, target_sesno=70, baseline="published", rows=[], truncated=False, next_cursor=None,
                elapsed_ms=5, stats=dict(baseline_groups=2, non_unit_version_records=10, scan_ms=3, compare_ms=2),
                units=[unit("published_sesno"), unit("superseded_record"), unit("fingerprint_sesno"),
                       unit(problem="no_baseline"), unit("published_sesno", "baseline_not_on_chain"),
                       unit(new=True), unit()],
                duplicates=[{"name": "/private"}], warnings=["private warning"],
                skipped={"unnamed_units": 3}, stale_predecessors=["24384/741"])


class BaselineTest(unittest.TestCase):
    def test_published_only_separate_counts_and_no_business_details(self):
        requests = []

        def get(route, params):
            requests.append((route, dict(params)))
            data = response()
            data["elapsed_ms"] += len(requests)
            return data

        report = check.check(get, 8000, "24384/741")
        self.assertEqual(requests, [("name-diff", dict(rows=0, dbnum=8000, refno="24384/741"))] * 2
                         + [("name-diff", dict(rows=0, dbnum=8000))] * 2)
        db = report["scopes"]["database"]
        self.assertEqual(db["units"], 7)
        self.assertEqual(db["baselines"]["never_published"], 1)
        self.assertEqual(db["baselines"]["unclassified"], 1)
        self.assertEqual((db["usable"], db["unusable"], db["unusable_percent"]), (3, 2, 40))
        self.assertEqual((db["warnings"], db["duplicates"], db["stale_predecessors"]), (1, 1, 1))
        self.assertEqual(db["non_unit_version_records"], 10)
        self.assertNotIn("non_unit_version_records", report["scopes"]["site"])
        self.assertNotIn("private", json.dumps(report))
        self.assertNotIn("24384", json.dumps(report))
        self.assertEqual([r["server_ms"] for r in db["samples"]], [8, 9])

    def test_no_versions_cannot_measure_baseline_coverage(self):
        for units in [[], [unit(new=True)]]:
            summary = check.summarize({**response(), "units": units}, 8000)
            self.assertIsNone(summary["unusable_percent"])
            self.assertEqual((summary["usable"], summary["unusable"]), (0, 0))

    def test_reject_wrong_scope_incomplete_and_mixed_results(self):
        for bad in [dict(baseline="sessions"), dict(dbnum=7000), dict(a=4), dict(target_sesno=0),
                    dict(truncated=True), dict(rows=[{}]), dict(next_cursor="3"),
                    dict(units=[unit(problem="unknown")]), dict(units=[unit(problem="no_baseline", new=True)])]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                check.summarize({**response(), **bad}, 8000)
        for changes in [dict(target_sesno=71), dict(warnings=[]), dict(units=[])]:
            replies = iter([response(), {**response(), **changes}])
            with self.assertRaisesRegex(ValueError, "复查期间"):
                check.check(lambda *_: next(replies), 8000)
        for site in ["/name", "1/2,3/4", "1/0", "0/1"]:
            with self.assertRaisesRegex(ValueError, "SITE"):
                check.check(lambda *_: self.fail("不应查询"), 8000, site)


if __name__ == "__main__":
    unittest.main()
