#!/usr/bin/env python3
"""对串行初始化日志按任务结束点验收，退出码 1 表示增长超标，2 表示样本无效。"""
import argparse
import json
import math
import statistics


def tasks(lines, require_registry=False):
    active = None
    for line in lines:
        if line.startswith(("INIT|", "BASELINE|")):
            kind, _, db, status, *fields = line.strip().split("|")
            if status == "failed":
                raise ValueError(f"{db} 初始化失败")
            if status != "ok" or active is None:
                continue
            if active != int(db) or ok:
                raise ValueError("结果与任务不匹配")
            values = dict(field.split("=", 1) for field in fields if "=" in field)
            if kind == "INIT":
                roots = int(values["roots"])
                if int(values["failed"]) or (int(values["roots"]) and
                                             values["model_sesno_stamped"] != "true"):
                    raise ValueError(f"{db} 模型未完整提交")
            ok = True
        elif line.startswith("REGISTRY|"):
            _, db, value = line.strip().split("|")
            if active != int(db) or checked or roots is None or value != f"round_trip_units={roots}":
                raise ValueError(f"{db} 注册表读回与初始化结果不匹配")
            checked = True
        elif "[dbnum-memory] " in line:
            sample = json.loads(line.split("[dbnum-memory] ", 1)[1])
            db, phase = sample["dbnum"], sample["phase"]
            if phase == "task_begin":
                if active is not None:
                    raise ValueError("任务重叠")
                active, synced, ok = db, False, False
                checked, roots = False, None
            elif phase in ("spatial_synced", "task_released"):
                if phase == "spatial_synced" and active is None:  # SYS 预热在采样窗口外
                    continue
                if active != db:
                    raise ValueError("任务边界不匹配")
                if phase == "spatial_synced":
                    synced = True
                else:
                    if not synced or not ok:
                        raise ValueError(f"{db} 缺少空间同步或成功记录")
                    if require_registry:
                        if not checked:
                            raise ValueError(f"{db} 未核对归档和注册表")
                        if any(sample[key] for key in ("registry_units", "input_dbnums", "writer_bytes", "root_cache_bytes")):
                            raise ValueError(f"{db} 任务结束仍有逐库残留")
                    active = None
                    yield sample
    if active is not None:
        raise ValueError("日志在任务结束前截断")


def slope(values):
    return statistics.linear_regression(range(len(values)), values).slope / 2**20


def evaluate(rows, mode, tree_bytes=None):
    count, unique, warmup, limit = {"repeat": (20, 1, 5, 1), "distinct": (50, 50, 10, 2)}[mode]
    if len(rows) != count or len({r["dbnum"] for r in rows}) != unique:
        raise ValueError(f"需要 {count} 轮，{unique} 个不同库")
    metric = "private" if all(r["process"]["private"] > 0 for r in rows) else "rss"
    raw = [r["process"][metric] for r in rows[warmup:]]
    tree = [r["tree_entries"] for r in rows[warmup:]]
    if min(raw) <= 0 or None in tree:
        raise ValueError("缺少有效内存或树读数")
    if tree_bytes is not None and (not math.isfinite(tree_bytes) or tree_bytes <= 0):
        raise ValueError("标定值必须为有限正数")
    if mode == "distinct" and len(set(tree)) > 1 and tree_bytes is None:
        raise ValueError("空间树有变化，需要 --tree-bytes")
    adjusted = [v - (n-tree[0]) * (tree_bytes or 0) for v, n in zip(raw, tree)]
    rate, tail = slope(adjusted), slope(adjusted[-10:])
    result = dict(metric=metric, raw_mib_per_task=slope(raw), adjusted_mib_per_task=rate,
                  last_10_mib_per_task=tail,
                  registry_units_delta=rows[-1]["registry_units"] - rows[0]["registry_units"],
                  passed=rate <= limit and (mode == "repeat" or tail <= limit))
    if all("heap" in r for r in rows):
        result["heap_in_use_mib_per_task"] = slope([r["heap"]["size_in_use"] for r in rows[warmup:]])
    for key in ("input_dbnums", "writer_bytes", "root_cache_bytes"):
        if all(key in r for r in rows):
            result["max_" + key] = max(r[key] for r in rows)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log")
    parser.add_argument("--mode", choices=["repeat", "distinct"], required=True)
    parser.add_argument("--tree-bytes", type=float)
    parser.add_argument("--require-registry", action="store_true",
                        help="核对每次任务和归档读回，检查任务结束时各临时缓存归零")
    args = parser.parse_args()
    try:
        with open(args.log, encoding="utf-8") as fp:
            result = evaluate(list(tasks(fp, args.require_registry)), args.mode, args.tree_bytes)
    except (OSError, KeyError, ValueError, TypeError) as exc:
        parser.error(str(exc))
    print(json.dumps(result))
    raise SystemExit(int(not result["passed"]))
