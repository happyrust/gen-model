"""任务级 changes 与宏真值逐元素对拍（INC-F03 余量）。

读取回放运行目录 `logs/task-changes-*.jsonl`（services 侧落盘的元素级变化
清单），把每个窗口的模型项集合（`disposition != "no_model"` 的
`(refno, op)` 多重集）与 fixtures 里登记的宏真值期望比较。

用法:
    python scripts/check_task_changes_parity.py --case ams8000-equi-move-chain
    python scripts/check_task_changes_parity.py --run-dir output/increment-replay/<dir> \
        --expect tests/fixtures/task_changes_expectations/<case>.json

退出码: 0 全等；1 有差异或缺数据。
"""
from __future__ import annotations

import argparse
import glob
import json
import sys
from collections import Counter
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


def load_rows(logs: Path) -> list[dict]:
    rows = []
    for path in sorted(logs.glob("task-changes-*.jsonl")):
        for line in path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line:
                rows.append(json.loads(line))
    return rows


def model_items(row: dict) -> Counter:
    return Counter(
        (item.get("refno"), item.get("op"))
        for item in row.get("items", [])
        if item.get("disposition") != "no_model"
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", help="回放用例名；自动定位最新 run dir 与期望文件")
    parser.add_argument("--run-dir", type=Path)
    parser.add_argument("--expect", type=Path)
    args = parser.parse_args()

    run_dir = args.run_dir
    expect_path = args.expect
    if args.case:
        if run_dir is None:
            candidates = sorted(
                glob.glob(str(REPO / "output" / "increment-replay" / f"{args.case}-*"))
            )
            if not candidates:
                print(f"FAIL: 找不到 {args.case} 的运行目录", file=sys.stderr)
                return 1
            run_dir = Path(candidates[-1])
        if expect_path is None:
            expect_path = (
                REPO / "tests" / "fixtures" / "task_changes_expectations" / f"{args.case}.json"
            )

    if not run_dir or not expect_path:
        parser.error("需要 --case 或同时给 --run-dir 与 --expect")
    expectations = json.loads(expect_path.read_text(encoding="utf-8"))
    rows = load_rows(run_dir / "logs")
    if not rows:
        print(f"FAIL: {run_dir}/logs 里没有 task-changes 行", file=sys.stderr)
        return 1

    failures = []
    seen_windows = set()
    for row in rows:
        window = f"{row['start_sesno']}-{row['end_sesno']}"
        seen_windows.add(window)
        expected = Counter(
            (item["refno"], item["op"])
            for item in expectations["windows"].get(window, {}).get("model_items", [])
        )
        actual = model_items(row)
        if window not in expectations["windows"]:
            failures.append(f"{window}: 期望表无此窗口（{row['task_id']}）")
        elif actual != expected:
            failures.append(
                f"{window}: 期望 {sorted(expected.elements())} 实际 {sorted(actual.elements())}（{row['task_id']}）"
            )

    missing = set(expectations["windows"]) - seen_windows
    for window in sorted(missing):
        failures.append(f"{window}: 期望有窗口但 task-changes 无记录")

    if failures:
        for line in failures:
            print(f"FAIL {line}", file=sys.stderr)
        return 1
    print(
        f"PASS: {len(rows)} 条任务行 / {len(seen_windows)} 窗口，模型项集合与宏真值全等"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
