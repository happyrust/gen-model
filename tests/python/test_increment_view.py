"""增量查看验收脚本的离线回归。"""
import importlib.util
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[2] / "scripts/check_increment_view.py"
SPEC = importlib.util.spec_from_file_location("check_increment_view", SCRIPT)
iv = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(iv)


class IncrementViewTests(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.query = dict(dbnum=7352, since="2016-01-08T00:00:00+08:00", site="/A")
        self.rows = [dict(category="added", name=f"/E{i}", noun="EQUI",
                          old_refno=None, new_refno=f"23736/{i}") for i in range(3)]

    def get(self, route, params):
        self.calls.append((route, params))
        counts = dict(added=3, deleted=0, modified=0)
        if route == "name-diff":
            return dict(dbnum=7352, a=2, target_sesno=50, counts=counts, rows=self.rows,
                        units=self.rows, stats={"target_elements": 100})
        cursor = params.get("cursor", 0)
        end = cursor + params["limit"]
        return dict(**counts, dbnum=7352, a=2, b=50, total=3,
                    by_name=params["by_name"] == "true", by_unit=params["by_unit"] == "true",
                    first_save="2016-01-08T02:00:00Z", last_save="2016-01-08T04:00:00Z",
                    sites=[dict(name="/A", refno="23736/11")], hidden_renumbered=0, unassigned=0,
                    items=[dict(r) for r in self.rows[cursor:end]],
                    next_cursor=end if end < len(self.rows) else None, warnings=[])

    def test_pin_scope_then_compare_two_pages_and_both_name_views(self):
        report = iv.measure(self.get, self.query, 2, (2, 50))
        self.assertEqual(set(report["modes"]), {"reference", "unit", "name", "name_unit"})
        self.assertTrue(all(mode["checked_rows"] == 3 for mode in report["modes"].values()))
        self.assertIn("since", self.calls[0][1])
        for route, q in self.calls[1:]:
            self.assertNotIn("since", q)
            self.assertEqual((q["a"], q["b"]), (2, 50))
            if route == "name-diff":
                self.assertEqual(q["refno"], "23736/11")
            else:
                self.assertEqual(q["site"], "/A")
        self.assertEqual(sum("cursor" in q for _, q in self.calls), 4)

    def test_rows_sha256_reads_every_page_and_hashes_full_rows_in_order(self):
        import hashlib
        import json

        for i, row in enumerate(self.rows):
            row["reasons"] = [f"修改成员 {i}"]
        original = iv.measure(self.get, self.query, limit=1)
        self.assertTrue(all(m["checked_rows"] == 2 and "rows_sha256" not in m
                            for m in original["modes"].values()))
        expected = hashlib.sha256(b"".join(
            json.dumps(r, ensure_ascii=False, sort_keys=True).encode("utf-8") for r in self.rows
        )).hexdigest()
        for size in (1, 2, 3):
            report = iv.measure(self.get, self.query, limit=size, rows_sha256=True)
            for mode in report["modes"].values():
                self.assertEqual(mode["checked_rows"], 3)
                self.assertEqual(mode["rows_sha256"], expected)
        self.rows[2] = dict(reversed(self.rows[2].items()))
        same = iv.measure(self.get, self.query, limit=1, rows_sha256=True)
        self.assertEqual(same["modes"]["name_unit"]["rows_sha256"], expected)
        self.rows[2]["reasons"] = ["末页变化"]
        changed = iv.measure(self.get, self.query, limit=1, rows_sha256=True)
        self.assertNotEqual(changed["modes"]["name_unit"]["rows_sha256"], expected)
        self.assertNotIn("末页变化", json.dumps(changed, ensure_ascii=False))

    def test_rows_sha256_of_empty_view_is_defined(self):
        import hashlib

        def empty(route, params):
            data = self.get(route, params)
            if route == "name-diff":
                data.update(rows=[], units=[], counts=dict(added=0, deleted=0, modified=0))
            else:
                data.update(total=0, added=0, items=[], next_cursor=None)
            return data

        report = iv.measure(empty, self.query, rows_sha256=True)
        for mode in report["modes"].values():
            self.assertEqual(mode["rows_sha256"], hashlib.sha256(b"").hexdigest())
            self.assertEqual(mode["checked_rows"], 0)

    def test_roundoff_only_removes_modified_rows_and_pins_the_same_pair(self):
        self.rows[1]["category"] = "modified"

        def filtered(route, params):
            data = self.get(route, params)
            if route == "name-diff":
                data["counts"].update(added=2, modified=1)
            elif params.get("ignore_coordinate_roundoff") == "true":
                self.assertEqual((params["a"], params["b"], params["by_name"]), (2, 50, "true"))
                cursor = params.get("cursor", 0)
                end = cursor + params["limit"]
                items = [self.rows[0], self.rows[2]]
                data.update(added=2, total=2, hidden_coordinate_roundoff=1,
                            items=items[cursor:end], next_cursor=end if end < 2 else None)
            else:
                data.update(added=2, modified=1)
            return data

        result = iv.measure(filtered, self.query, 1, verify_roundoff=True, rows_sha256=True)
        for key in ("name", "name_unit"):
            self.assertEqual(result["modes"][key]["total"], 3)
            stats = result["ignore_coordinate_roundoff"][key]
            self.assertEqual((stats["total"], stats["checked_pages"], stats["hidden_coordinate_roundoff"]), (2, 2, 1))
            self.assertNotEqual(stats["rows_sha256"], result["modes"][key]["rows_sha256"])

        for bad, error in [("missing", "服务未确认"), ("bool", "服务未确认"), ("negative", "服务未确认"),
                           ("wrong", "隐藏数量"), ("page", "翻页后坐标尾差"), ("drop", "移除了新增")]:
            with self.subTest(bad=bad):
                def corrupt(route, params):
                    data = filtered(route, params)
                    if params.get("ignore_coordinate_roundoff") == "true":
                        if bad == "missing":
                            data.pop("hidden_coordinate_roundoff")
                        if bad in ("bool", "negative", "wrong"):
                            data["hidden_coordinate_roundoff"] = {"bool": True, "negative": -1, "wrong": 0}[bad]
                        if bad == "page" and params.get("cursor"):
                            data["hidden_coordinate_roundoff"] += 1
                        if bad == "drop" and not params.get("cursor"):
                            data["items"][0] = {**self.rows[0], "name": "/E00"}
                    return data

                with self.assertRaisesRegex(ValueError, error):
                    iv.measure(corrupt, self.query, 1, verify_roundoff=True)

    def test_roundoff_zero_still_requires_explicit_confirmation(self):
        def unchanged(route, params):
            data = self.get(route, params)
            if "ignore_coordinate_roundoff" in params:
                data["hidden_coordinate_roundoff"] = 0
            return data

        self.assertNotIn("ignore_coordinate_roundoff", iv.measure(self.get, self.query))
        result = iv.measure(unchanged, self.query, 1, verify_roundoff=True)
        self.assertEqual(result["ignore_coordinate_roundoff"]["name_unit"]["hidden_coordinate_roundoff"], 0)
        self.assertEqual(result["ignore_coordinate_roundoff"]["name"]["checked_pages"], 3)
        case = iv.capture_plant_case(unchanged, {**self.query, "until": "2016-01-09T00:00:00+08:00"},
                                     (2, 50), {}, verify_roundoff=True)
        self.assertEqual(len(case["pages"]), 12)
        self.assertEqual({k for k in case["pages"] if k.startswith("roundoff-")},
                         {f"roundoff-{mode}-{cursor}" for mode in ("10", "11") for cursor in (0, 100)})
        self.assertEqual(case["pages"]["roundoff-11-100"]["hidden_coordinate_roundoff"], 0)

    def test_normalize_site_reference_for_name_comparison(self):
        iv.measure(self.get, {**self.query, "site": "23736_11"})
        self.assertEqual(self.calls[-1][1]["refno"], "23736/11")

    def test_site_rebuilt_under_the_same_name_uses_both_refs(self):
        def rebuilt(route, params):
            result = self.get(route, params)
            if route == "increment-view":
                result["sites"].append(dict(name="/A", refno="23736/12"))
            return result

        iv.measure(rebuilt, self.query)
        self.assertEqual(self.calls[-1][1]["refno"], "23736/11,23736/12")

    def test_renamed_site_matches_the_previous_name_and_reference_stays_exact(self):
        def renamed(route, params):
            result = self.get(route, params)
            if route == "increment-view":
                result["sites"] = [
                    dict(name="/A", refno="23736/11", previous_name="/OLD"),
                    dict(name="/OLD", refno="23736/12", paired_refno="23736/11"),
                ]
            return result

        for site, expected in (("/OLD", "23736/11,23736/12"), ("/A", "23736/11"), ("23736_12", "23736/12")):
            iv.measure(renamed, {**self.query, "site": site})
            self.assertEqual(self.calls[-1][1]["refno"], expected)

    def test_pure_renumbering_counts_exclude_modified_pairs_and_check_both_modes(self):
        def changed(route, params):
            data = self.get(route, params)
            if route == "increment-view":
                data["hidden_renumbered"] = 1 if params["by_unit"] == "true" else 2
            elif params.get("category") == "unchanged":
                data["rows"] = [dict(category="unchanged", renumbered=True)]
                data["next_cursor"] = "1" if not params["cursor"] else None
            else:
                data["counts"]["renumbered"] = 3
                data["units"] = [*self.rows, dict(category="unchanged", renumbered=True)]
            return data

        iv.measure(changed, self.query)
        self.assertEqual(self.calls[-1][1]["cursor"], 1)
        for flag, error in [("true", "单元纯换号"), ("false", "明细纯换号")]:
            def corrupt(route, params):
                data = changed(route, params)
                if route == "increment-view" and params["by_unit"] == flag:
                    data["hidden_renumbered"] += 1
                return data

            with self.assertRaisesRegex(ValueError, error):
                iv.measure(corrupt, self.query)

    def test_time_warnings_stay_with_original_query(self):
        def with_warning(route, params):
            result = self.get(route, params)
            if "since" in params:
                result["warnings"] = ["首次保存没有前一会话，仅作为比较基准", "2 个会话缺少保存时间，无法按时间选中"]
            return result

        report = iv.measure(with_warning, self.query, 1, all_pages=True)
        self.assertEqual(report["modes"]["reference"]["warnings"], 2)
        self.assertTrue(all(m["checked_pages"] == 3 for m in report["modes"].values()))
        self.assertTrue(all(m["checked_rows"] == 3 for m in report["modes"].values()))
        self.assertEqual(sum("since" in q for _, q in self.calls), 2)

    def test_time_warning_does_not_hide_row_or_page_drift(self):
        for change, message in [("row", "复查不一致"), ("time", "时间窗口复查不一致"),
                                ("page", "翻页后 warnings"), ("late", "跨页重复"),
                                ("order", "排序异常")]:
            with self.subTest(change=change):
                self.calls.clear()

                def corrupt(route, params):
                    result = self.get(route, params)
                    if "since" in params:
                        result["warnings"] = ["首次保存没有前一会话，仅作为比较基准"]
                        if change == "row":
                            result["items"][0]["name"] = "/NEW"
                        if change == "time" and len(self.calls) > 1:
                            result["warnings"] = []
                    if params.get("cursor") == 2:
                        if change == "page":
                            result["warnings"] = ["窗口提示泄漏"]
                        if change == "late":
                            result["items"][0] = self.rows[0]
                        if change == "order":
                            result["items"][0]["new_refno"] = "1/1"
                    return result

                with self.assertRaisesRegex(ValueError, message):
                    iv.measure(corrupt, self.query, 1, all_pages=True)

    def task(self):
        batch = dict(dbnum=7352, start_sesno=49, end_sesno=50, status="applied",
                     start_sesno_time="2016-01-08T10:00:00+08:00", end_sesno_time="2016-01-08T12:00:00+08:00")
        return dict(task_id="t-1", kind="data_batch", state="partial", project="A", dbnum=7352,
                    start_sesno=49, end_sesno=50, detail={"intent": "apply_window"}, result={"batch": batch})

    def test_applied_task_matches_time_and_pinned_windows_on_all_pages(self):
        def read(route, params):
            if route == "tasks/t-1":
                return self.task()
            return self.get(route, params)

        result = iv.measure(read, self.query, 1, (2, 50), True, task_id="t-1", project="A")
        self.assertEqual(result["batch"], dict(state="partial", start=49, end=50,
                                              applied=True, checked_time_range=True))
        for flag in ("from", "since", "a"):
            calls = [q for route, q in self.calls if route == "increment-view" and flag in q]
            self.assertEqual(sum(q.get("cursor") == 2 for q in calls), 4)
            self.assertTrue(all(sum(k in q for k in ("from", "since", "a")) == 1 for q in calls))
        self.calls.clear()
        result = iv.measure(read, {"dbnum": 7352}, task_id="t-1")
        self.assertFalse(result["batch"]["checked_time_range"])
        self.assertFalse(any("since" in q for _, q in self.calls))

    def test_task_rejects_unapplied_baseline_mismatched_or_absorbed_receipt(self):
        for field, values in [
            ("", dict(dbnum=7333)), ("", dict(project="B")), ("", dict(task_id="t-2")),
            ("", dict(kind="model_only")), ("", dict(state="failed")), ("", dict(state="running")),
            ("", dict(start_sesno=1)), ("", dict(start_sesno=51)),
            ("detail", dict(intent="model_only")), ("detail", dict(intent="reinitialize")),
            ("result", dict(absorbed=True)), ("result", dict(status="absorbed_by_running")),
            ("result", dict(batch=None)), ("batch", dict(status="skipped")), ("batch", dict(status="failed")),
            ("batch", dict(dbnum=7333)), ("batch", dict(start_sesno=48)), ("batch", dict(end_sesno=51)),
        ]:
            with self.subTest(field=field, values=values):
                task = self.task()
                node = task["result"]["batch"] if field == "batch" else task[field] if field else task
                node.update(values)
                with self.assertRaises(ValueError):
                    iv.applied_batch(lambda *_: task, "t-1", 7352, "A")
        for task_id in ("", "../health", "x?dbnum=1", "t#x", "t/changes"):
            with self.assertRaisesRegex(ValueError, "任务号"):
                iv.applied_batch(lambda *_: self.fail("无效任务号不应发出请求"), task_id, 7352, "")

    def test_task_rejects_wrong_times_pairs_and_late_page_drift(self):
        for change, message in [("first", "保存时间"), ("last", "保存时间"), ("end", "会话范围"),
                                ("base", "会话范围"), ("batch_page", "复查不一致"), ("time_page", "复查不一致")]:
            with self.subTest(change=change):
                def read(route, params):
                    if route == "tasks/t-1":
                        task = self.task()
                        if change == "last":
                            task["result"]["batch"]["end_sesno_time"] = "2016-01-08T12:01:00+08:00"
                        if change == "first":
                            task["start_sesno_time"] = "2016-01-08T10:01:00+08:00"
                        return task
                    data = self.get(route, params)
                    if change == "end":
                        data["b"] = 51
                    if change == "base":
                        data["a"] = 49
                    if (params.get("cursor") == 2 and params["by_unit"] == "true"
                            and ((change == "batch_page" and "from" in params)
                                 or (change == "time_page" and "since" in params))):
                        data["items"][0]["reasons"] = ["变化原因不一致"]
                    return data

                with self.assertRaisesRegex(ValueError, message):
                    iv.measure(read, self.query, 1, all_pages=True, task_id="t-1")

    def test_reject_invalid_boundaries_before_comparison(self):
        with self.assertRaisesRegex(ValueError, "会话窗口"):
            iv.measure(self.get, self.query, 2, (49, 50))
        self.assertEqual(len(self.calls), 1)
        for size in [0, 2501]:
            with self.assertRaisesRegex(ValueError, "每页"):
                iv.measure(self.get, self.query, size)

    def test_service_root_rejects_non_http_and_embedded_credentials(self):
        from urllib.parse import urlunsplit

        root = urlunsplit(("https", "example.invalid", "", "", ""))
        for value in ("file:/data", "http:", root.replace("//", "//name@"), root + "?q=1",
                      root + ":private", root + ":0", root + ":65536"):
            with self.assertRaisesRegex(ValueError, "服务根路径"):
                iv.service_root(value)
        self.assertEqual(iv.service_root(f" {root}/api/v1/ "), iv.service_root(root))

    def test_fetch_failure_hides_service_address_and_request_details(self):
        from http.client import IncompleteRead
        from unittest.mock import patch
        from urllib.error import HTTPError, URLError
        from urllib.parse import urlunsplit

        root = urlunsplit(("https", "example.invalid", "/private", "", ""))
        for error, message in [
            (HTTPError(root, 503, "private", {}, None), "HTTP 503"),
            (URLError(root), "请检查服务连接或请求超时"),
            (IncompleteRead(b"private"), "请检查服务连接或请求超时"),
            (ValueError(root), "请检查模型服务地址和响应格式"),
        ]:
            with self.subTest(error=type(error).__name__), patch.dict(iv.os.environ, AIOS_DATABASE_URL=root), \
                    patch.object(iv, "urlopen", side_effect=error), self.assertRaises(ValueError) as caught:
                iv.fetch("increment-view", {"site": "/private"})
            self.assertEqual(str(caught.exception), message)

    def test_plant_case_is_private_and_does_not_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            target = directory / "capture.json"
            self.assertEqual(iv.case_path(target), target.resolve())
            target.touch()
            with self.assertRaisesRegex(ValueError, "已存在"):
                iv.case_path(target)
            (directory / ".git").touch()
            with self.assertRaisesRegex(ValueError, "仓库外"):
                iv.case_path(directory / "other.json")

    def test_plant_capture_pins_seven_followup_requests_and_checks_identity(self):
        query = {**self.query, "until": "2016-01-09T00:00:00+08:00"}
        scope = dict(project="test", mdb="/ALL", namespace="test")
        case = iv.capture_plant_case(self.get, query, (2, 50), scope)
        self.assertEqual(set(case["pages"]), {f"{m}-{i}" for m in ("00", "01", "10", "11") for i in (0, 100)})
        self.assertEqual(case["project"], scope["project"])
        self.assertEqual(case["pages"]["11-100"]["items"], [])
        self.assertIn("since", self.calls[0][1])
        for _, params in self.calls[1:]:
            self.assertEqual((params["a"], params["b"], params["limit"]), (2, 50, 100))
            self.assertNotIn("since", params)
            self.assertNotIn("until", params)
        with self.assertRaisesRegex(ValueError, "会话窗口"):
            iv.capture_plant_case(self.get, query, (3, 50), scope)

    def test_reject_inconsistent_data(self):
        for bad, message in [
            ("total", "分类数"), ("cursor", "游标"), ("session", "会话窗口"),
            ("page", "两页拼接"), ("duplicate", "重复"), ("name", "逐行核对"),
            ("unit", "名称单元分类"), ("repeat", "复查不一致"),
        ]:
            with self.subTest(bad=bad):
                self.calls.clear()

                def corrupt(route, params):
                    data = self.get(route, params)
                    if route == "name-diff":
                        if bad == "name":
                            data["rows"] = self.rows[::-1]
                        if bad == "unit":
                            data["units"] = self.rows[:-1]
                    elif bad == "total":
                        data["total"] += 1
                    elif bad == "cursor":
                        data["next_cursor"] = 0
                    elif bad == "session" and "a" in params:
                        data["b"] += 1
                    elif bad == "page" and "cursor" in params:
                        data["items"][0]["name"] = "/OTHER"
                    elif bad == "duplicate" and data["by_name"]:
                        for row in data["items"]:
                            row["name"] = "/SAME"
                    elif bad == "repeat" and len(self.calls) == 2:
                        data["warnings"] = ["读取异常"]
                    return data

                with self.assertRaisesRegex(ValueError, message):
                    iv.measure(corrupt, self.query, 2)


if __name__ == "__main__":
    unittest.main()
