import json
import unittest

from check_dbnum_memory import evaluate, tasks


def phase(name, db=1):
    return "[dbnum-memory] " + json.dumps({"dbnum": db, "phase": name})


def samples(n, step, distinct=True):
    return [dict(dbnum=i if distinct else 1, tree_entries=i if distinct else 1,
                 registry_units=i, process=dict(private=2**28 + step*i, rss=2**29))
            for i in range(n)]


class MemoryTests(unittest.TestCase):
    def test_sys_warmup_ignored(self):
        log = [phase("spatial_synced", 3), phase("task_begin"), phase("spatial_synced"),
               "INIT|x|1|ok|roots=0|failed=0|model_sesno_stamped=false", phase("task_released")]
        self.assertEqual(len(list(tasks(log))), 1)

    def test_registry_round_trip_and_cleanup_required(self):
        end = dict(dbnum=1, phase="task_released", registry_units=0, writer_bytes=0,
                   input_dbnums=0, root_cache_bytes=0)
        head = [phase("task_begin"), phase("spatial_synced"),
                "INIT|x|1|ok|roots=3|failed=0|model_sesno_stamped=true"]
        success = "REGISTRY|1|round_trip_units=3"
        for extra, held in [([], 0), ([success], 1), (["REGISTRY|1|round_trip_units=2"], 0),
                            ([success, success], 0)]:
            log = head + extra + ["[dbnum-memory] " + json.dumps(dict(end, registry_units=held))]
            with self.assertRaises(ValueError):
                list(tasks(log, True))
        self.assertEqual(list(tasks(head + [success, "[dbnum-memory] " + json.dumps(end)], True)), [end])

    def test_invalid_windows(self):
        for middle in [[], [phase("task_begin")], [phase("spatial_synced", 2)],
                       ["BASELINE|x|1|failed"], ["INIT|x|1|ok|failed=2|roots=3"],
                       ["INIT|x|1|ok|failed=0|roots=1|model_sesno_stamped=false"]]:
            with self.subTest(middle=middle), self.assertRaises(ValueError):
                list(tasks([phase("task_begin"), phase("spatial_synced"), *middle, phase("task_released")]))
        with self.assertRaises(ValueError):
            list(tasks([phase("task_begin")]))

    def test_distinct_requires_calibration(self):
        rows = samples(50, 2*2**20 + 400)
        with self.assertRaises(ValueError):
            evaluate(rows, "distinct")
        result = evaluate(rows, "distinct", 400)
        self.assertTrue(result["passed"])
        self.assertEqual(result["registry_units_delta"], 49)
        rows[-1]["dbnum"] = rows[0]["dbnum"]
        with self.assertRaises(ValueError):
            evaluate(rows, "distinct", 400)

    def test_tail_growth_fails_even_if_overall_passes(self):
        rows = samples(50, 400)
        for i, row in enumerate(rows[-10:]):
            row["process"]["private"] += i * 3 * 2**20
        result = evaluate(rows, "distinct", 400)
        self.assertLess(result["adjusted_mib_per_task"], 2)
        self.assertFalse(result["passed"])

    def test_repeat_requires_same_library_and_complete_series(self):
        rows = samples(20, 2**20 + 1, False)
        self.assertFalse(evaluate(rows, "repeat")["passed"])
        rows[1]["process"]["private"] = 0
        self.assertEqual(evaluate(rows, "repeat")["metric"], "rss")
        with self.assertRaises(ValueError):
            evaluate(rows[:-1], "repeat")
        with self.assertRaises(ValueError):
            evaluate(samples(20, 1), "repeat")


if __name__ == "__main__":
    unittest.main()
