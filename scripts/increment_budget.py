#!/usr/bin/env python3
"""增量性能预算（计划 2026-10-25 §5.4 / INC-I01 I02 I04 I05）：从一次 L2 回放运行目录里把服务日志解成
`{metric, value_ms, …}` 样本，写成 `output/increment-budget/<case>-<stamp>.json`；再拿基线文件对：
「中位数超基线 50 % 或最大值超绝对上限即红；中位数低于基线 50 % 打 WARN（可能是没干活）」。
基线里 `required` 的指标一个样本都没采到也是红——多半是服务日志改了格式、这里的正则没跟上，门不能因为没量到就
放行；`"gate": false` 的指标只记不判；带 `max_elements` 的指标只拿元素数不超过它的窗对基线，更大的窗只记不判
（基线是 1–2 元素的小窗量出来的，大窗拿去比只会误红）。

只读日志、不连库、不起进程；量的是服务自己打的账（`IncrementPipeline 阶段耗时`、`[单元快照]`、`[增量] 执行完毕 … 总耗时`、
`[http.model.generate]` → `[处理结束] … elapsed_ms`），和 harness / l3_suite 怎么跑无关。

指标（都是毫秒）：
- `plan_ms`               窗口规划器 `plan=`（INC-I02），每个增量窗一样；样本带 `elements`（`元素=`）；
- `window_batch_ms`       增量窗批次 `总耗时`（INC-I04 的批次半边；不含监听器轮询与排队），只计 succeeded 的增量窗（起点 > 1）；
                          样本带 `elements`（`合计=`）与 `sessions`（会话区间跨几个会话）；
- `sys_batch_ms`          `window_batch_ms` 的子集分流：批次库在任务史里登记 db_type ∈ {SYST, DICT, COMM, MISC, GLB, GLOB}
                          （与 `DataPhase::of_db_type` 的 Meta 名单一致）时同值再记一条（INC-I03：SYS 批次 ≤ 2 s）；
- `room_snapshot_ms_per_root`  `[单元快照] 开工前 / 刷盘后` 的房间毫秒 ÷ 根数（INC-I01），根数 0 不计；也认 0.1.43 及以前
                          的 `收尾后 … 房间 X ms 几何 Y ms`（#71 把房间的「后」改到刷盘 ACK 之后单独打一行）；
- `generate_cached_ms`    未触根 `/model/generate` 往返（INC-I05）：`[http.model.generate]` 到同 op 的 `[处理结束]` 之间
                          没有 `[准备模型数据源] … roots=[这根]` 的那些（凭证命中也有 `[模型后台任务开始]`，
                          只有真要算的才开数据源）；
- `generate_rebuild_ms`   有后台任务的（补常驻根 / 真生成），只记不判（基线里 `"gate": false`）。
- `room_topology_ms`      每窗房间拓扑重算 `[ams-phase] phase=room_topology ... elapsed_ms`（只收非 `cached=true` 的
                          真重算；ams7997 链 2026-11-17 实测 7.5s/窗——文件版本变导致组缓存失效，是 batch 第一大头）；
- `task_queue_ms`         排队段 = 任务 `started_at` − `created_at`（`logs/task-history-*.jsonl` 的账，INC-I04 排队半边）；
                          只取 `kind=data_batch` 且 `state=succeeded` 且增量窗（start_sesno > 1）的样本；被 supersede / 重排
                          过的任务这段可以很大，属正常，所以基线里 `"gate": false` 只记不判；
- `initial_queue_ms` 与 `{initial,task}_wait_*_ms`  仅当连续触发回放写出 `queue-samples.jsonl` 时统计。
                          初次摄入与增量分开。每个成功批次用相邻快照左端原因估计等待，间隔或往返超过一秒的
                          区间归入 unsampled。分位数按每批一个值取最近秩。小样本的 P95 可能就是最大值。
- `listener_ms`           落盘→检测段 = 任务 `created_at` − harness `steps.jsonl` 的 `applied_at`（INC-I04 前半，
                          锚键 dbnum+end_sesno；回放用例才产 steps.jsonl，没有就无样本——不算欠）。

用法：
    python scripts/increment_budget.py collect <run_dir> [--case NAME] [--dbnum N]... [--out FILE]
    python scripts/increment_budget.py check <budget.json>... [--baseline tests/fixtures/increment_budget_baseline.json]
    python scripts/increment_budget.py collect <run_dir> --check          # 采完顺手对基线

退出码：check 有 FAIL（含必需指标没样本）回 1，否则 0（WARN 与只记不判的都不影响退出码）。
"""
from __future__ import annotations

import argparse
import json
import re
import statistics
import sys
from datetime import datetime
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
DEFAULT_BASELINE = REPO / "tests" / "fixtures" / "increment_budget_baseline.json"
DEFAULT_OUT_DIR = REPO / "output" / "increment-budget"
FORMAT = "increment-budget-v1"

RE_PLAN = re.compile(
    r"IncrementPipeline 阶段耗时 dbnum=(?P<dbnum>\d+) db_type=(?P<db_type>\w+) 元素=(?P<elements>\d+): "
    r"collect=(?P<collect>\d+)ms plan=(?P<plan>\d+)ms"
)
RE_TOTAL = re.compile(
    r"\[增量\] 执行完毕 task=(?P<task>\S+) dbnum=(?P<dbnum>\d+) 状态=(?P<state>\w+) .*?"
    r"会话区间=(?P<start>\d+)\.\.=(?P<end>\d+) .*?合计=(?P<elements>\d+) 总耗时=(?P<total>\d+)ms"
)
RE_SNAP_BEFORE = re.compile(
    r"\[单元快照\] 开工前 根=(?P<roots>\d+) 房间 (?P<room>\d+)ms（拍到 (?P<room_roots>\d+) 根） 几何 (?P<geom>\d+)ms"
)
# 0.1.43 及以前：房间与几何的「后」在单元收尾时同一行；#71 之后房间的「后」在刷盘 ACK 之后单独打 `刷盘后`。
RE_SNAP_AFTER = re.compile(r"\[单元快照\] 收尾后 根=(?P<roots>\d+) 房间 (?P<room>\d+)ms 几何 (?P<geom>\d+)ms")
RE_SNAP_FLUSHED = re.compile(r"\[单元快照\] 刷盘后 根=(?P<roots>\d+) 房间 (?P<room>\d+)ms（拍到 (?P<room_roots>\d+) 根")
RE_ROOM_TOPO = re.compile(
    r"\[ams-phase\] phase=room_topology dbnum=(?P<dbnum>\d+) sesno=(?P<sesno>\d+)"
    r"(?:\s+cached=(?P<cached>\w+))?.*?elapsed_ms=(?P<ms>\d+)"
)
RE_GEN_START = re.compile(r"\[http\.model\.generate\] op=(?P<op>\d+) refno=(?P<refno>\S+)")
RE_GEN_PREPARE = re.compile(r"\[准备模型数据源\] op=\d+ dbnum=\d+ roots=\[(?P<roots>[^\]]*)\]")
RE_GEN_END = re.compile(r"\[处理结束\] op=(?P<op>\d+) elapsed_ms=(?P<ms>\d+) generated refno=(?P<refno>\S+)")


def read_dbnums(run_dir: Path) -> set[int] | None:
    # 数组可以跨行、带 `#` 注释；没有这一项就是不限库。
    config = run_dir / "DbOption.toml"
    if not config.is_file():
        return None
    text = config.read_text(encoding="utf-8", errors="replace")
    match = re.search(r"^\s*watch_dbnums\s*=\s*\[([^\]]*)\]", text, re.M)
    if not match:
        return None
    listed = re.sub(r"#[^\n]*", "", match.group(1))
    return {int(number) for number in re.findall(r"\d+", listed)} or None


def service_logs(run_dir: Path) -> list[Path]:
    # stdout.log 是第一次起的进程，stdout-restartN.log 是冷重启后的（INC-F02）；都算。
    return sorted(run_dir.glob("stdout*.log"))


def task_history_logs(run_dir: Path) -> list[Path]:
    # 任务表的日转账：logs/task-history-YYYY-MM-DD.jsonl，一行一个终态任务。
    return sorted((run_dir / "logs").glob("task-history-*.jsonl"))


# 与 `DataPhase::of_db_type` 的 Meta 名单同一份（SYST/DICT/COMM/MISC/GLB/GLOB 无模型半边）。
META_DB_TYPES = {"SYST", "DICT", "COMM", "MISC", "GLB", "GLOB"}


def db_types(run_dir: Path) -> dict[int, str]:
    # dbnum → db_type：任务史每行自带 `db_type`（`dbnum_watermark` 里登记的那份），
    # 任何一条批次/房间账都能提供；取先看到的那份即可，类型不会中途变。
    types: dict[int, str] = {}
    for path in task_history_logs(run_dir):
        with path.open(encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line:
                    continue
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                dbnum, db_type = entry.get("dbnum"), entry.get("db_type")
                if isinstance(dbnum, int) and isinstance(db_type, str) and dbnum not in types:
                    types[dbnum] = db_type
    return types


def queue_intervals(run_dir: Path) -> dict[str, list[tuple[int, int, str]]]:
    """仅相邻快照间隔不超过一秒时，用左端的排队原因估算这段等待。"""
    path = run_dir / "queue-samples.jsonl"
    intervals: dict[str, list[tuple[int, int, str]]] = {}
    if not path.is_file():
        return intervals
    previous = None
    with path.open(encoding="utf-8-sig") as lines:
        for line in lines:
            if not line.strip():
                continue
            current = json.loads(line)
            if previous is not None:
                start, end = previous["time"], current["time"]
                if end < start:
                    raise ValueError("队列采样时间倒退，不能估算等待分段")
                if (0 < end - start <= 1000 and previous.get("rtt_ms", 0) <= 1000
                        and current.get("rtt_ms", 0) <= 1000):
                    for row in previous["rows"]:
                        if row["state"] == "queued" and row.get("reason"):
                            intervals.setdefault(row["id"], []).append((start, end, row["reason"]))
            previous = current
    return intervals


def collect_queue_samples(run_dir: Path, dbnums: set[int] | None) -> list[dict]:
    samples: list[dict] = []
    intervals = queue_intervals(run_dir)
    sampled = (run_dir / "queue-samples.jsonl").is_file()
    for path in task_history_logs(run_dir):
        with path.open(encoding="utf-8", errors="replace") as handle:
            for lineno, line in enumerate(handle, 1):
                line = line.strip()
                if not line:
                    continue
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if entry.get("kind") != "data_batch" or entry.get("state") != "succeeded":
                    continue
                initial = int(entry.get("start_sesno") or 0) <= 1
                if initial and not sampled:
                    continue
                if dbnums is not None and entry.get("dbnum") not in dbnums:
                    continue
                try:
                    created = datetime.fromisoformat(entry["created_at"])
                    started = datetime.fromisoformat(entry["started_at"])
                except (KeyError, TypeError, ValueError):
                    continue
                task = entry.get("task_id")
                fields = {
                    "task": task, "dbnum": entry.get("dbnum"),
                    "window": f"{entry.get('start_sesno')}..={entry.get('end_sesno')}",
                    "at": f"{path.name}:{lineno}",
                }
                prefix = "initial" if initial else "task"
                wait = round((started - created).total_seconds() * 1000, 1)
                samples.append({**fields, "metric": f"{prefix}_queue_ms", "value_ms": wait})
                if sampled:
                    # 每个任务只贡献一个样本。无观测的部分单列，不把累计 queued_ms 当分段。
                    lo, hi = created.timestamp() * 1000, started.timestamp() * 1000
                    parts = {"running_batch": 0.0, "queued": 0.0, "phase": 0.0, "room_resident": 0.0, "other": 0.0}
                    for start, end, reason in intervals.get(task, []):
                        duration = max(0, min(hi, end) - max(lo, start))
                        key = reason if reason in parts else "other"
                        parts[key] += duration
                    parts["unsampled"] = max(0, hi - lo - sum(parts.values()))
                    for name, value in parts.items():
                        samples.append({**fields, "metric": f"{prefix}_wait_{name}_ms",
                                        "value_ms": round(value, 1)})
    return samples


def collect_listener_samples(run_dir: Path, dbnums: set[int] | None) -> list[dict]:
    """INC-I04 落盘→检测段：harness `steps.jsonl` 的 `applied_at`（fixture 写盘完成时刻）对
    task-history 里 `data_batch` 任务的 `created_at`，锚键 = (dbnum, end_sesno)——一步把文件
    推到 S，监听器检测后建的任务窗尾正是 S。锚点比真实写盘晚一个子进程收尾，只记不判。"""
    steps_path = run_dir / "steps.jsonl"
    if not steps_path.is_file():
        return []
    applied: dict[tuple[int, int], list[datetime]] = {}
    for line in steps_path.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            entry = json.loads(line)
            key = (int(entry["dbnum"]), int(entry["applied_sesno"]))
            applied.setdefault(key, []).append(datetime.fromisoformat(entry["applied_at"]))
        except (json.JSONDecodeError, KeyError, TypeError, ValueError):
            continue
    for times in applied.values():
        times.sort()
    samples: list[dict] = []
    for path in task_history_logs(run_dir):
        with path.open(encoding="utf-8", errors="replace") as handle:
            for lineno, line in enumerate(handle, 1):
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if (entry.get("kind") != "data_batch" or entry.get("state") != "succeeded"
                        or int(entry.get("start_sesno") or 0) <= 1):
                    continue
                if dbnums is not None and entry.get("dbnum") not in dbnums:
                    continue
                try:
                    created = datetime.fromisoformat(entry["created_at"])
                    key = (int(entry["dbnum"]), int(entry["end_sesno"]))
                except (KeyError, TypeError, ValueError):
                    continue
                candidates = [t for t in applied.get(key, ()) if t <= created]
                if not candidates:
                    continue
                applied_at = candidates[-1]
                samples.append({
                    "metric": "listener_ms",
                    "value_ms": round((created - applied_at).total_seconds() * 1000, 1),
                    "task": entry.get("task_id"),
                    "dbnum": entry.get("dbnum"),
                    "window": f"{entry.get('start_sesno')}..={entry.get('end_sesno')}",
                    "at": f"{path.name}:{lineno}",
                })
    return samples


def collect(run_dir: Path, case: str | None, dbnums: set[int] | None) -> dict:
    dbnums = dbnums or read_dbnums(run_dir)
    types = db_types(run_dir)
    samples: list[dict] = []
    for log in service_logs(run_dir):
        pending_generate: dict[str, dict] = {}
        with log.open(encoding="utf-8", errors="replace") as handle:
            for lineno, line in enumerate(handle, 1):
                line = line.rstrip("\n")
                where = f"{log.name}:{lineno}"
                if (m := RE_PLAN.search(line)) and (dbnums is None or int(m["dbnum"]) in dbnums):
                    samples.append({"metric": "plan_ms", "value_ms": int(m["plan"]), "elements": int(m["elements"]),
                                    "dbnum": int(m["dbnum"]), "at": where})
                    continue
                if (m := RE_TOTAL.search(line)) and (dbnums is None or int(m["dbnum"]) in dbnums):
                    start, end = int(m["start"]), int(m["end"])
                    if m["state"] == "succeeded" and start > 1:
                        sample = {"metric": "window_batch_ms", "value_ms": int(m["total"]),
                                  "elements": int(m["elements"]), "sessions": end - start + 1,
                                  "window": f"{start}..={end}", "task": m["task"], "dbnum": int(m["dbnum"]), "at": where}
                        samples.append(sample)
                        db_type = types.get(int(m["dbnum"]))
                        if db_type in META_DB_TYPES:
                            samples.append({**sample, "metric": "sys_batch_ms", "db_type": db_type})
                    continue
                if m := RE_SNAP_BEFORE.search(line):
                    roots = int(m["roots"])
                    if roots > 0:
                        samples.append({"metric": "room_snapshot_ms_per_root", "value_ms": int(m["room"]) / roots,
                                        "phase": "before", "roots": roots, "at": where})
                    continue
                if m := (RE_SNAP_FLUSHED.search(line) or RE_SNAP_AFTER.search(line)):
                    roots = int(m["roots"])
                    if roots > 0:
                        samples.append({"metric": "room_snapshot_ms_per_root", "value_ms": int(m["room"]) / roots,
                                        "phase": "after", "roots": roots, "at": where})
                    continue
                if (m := RE_ROOM_TOPO.search(line)) and (dbnums is None or int(m["dbnum"]) in dbnums):
                    # cached=true 的对账轮是 0ms 的，过滤掉只剩真重算；值照样全记（含 0）在 cached=false 样本上没区别。
                    if m["cached"] != "true":
                        samples.append({"metric": "room_topology_ms", "value_ms": int(m["ms"]),
                                        "dbnum": int(m["dbnum"]), "sesno": int(m["sesno"]), "at": where})
                    continue
                if m := RE_GEN_START.search(line):
                    pending_generate[m["op"]] = {"refno": m["refno"], "background": False, "at": where}
                    continue
                if m := RE_GEN_PREPARE.search(line):
                    # 数据源的 op 是自己的号，按 roots 里的 refno 把正在等的那次 generate 标成「真要算」。
                    roots = {root.strip().strip('"') for root in m["roots"].split(",")}
                    for entry in pending_generate.values():
                        if entry["refno"] in roots:
                            entry["background"] = True
                    continue
                if m := RE_GEN_END.search(line):
                    entry = pending_generate.pop(m["op"], None)
                    if entry is None:
                        continue
                    metric = "generate_rebuild_ms" if entry["background"] else "generate_cached_ms"
                    samples.append({"metric": metric, "value_ms": int(m["ms"]), "refno": m["refno"], "at": where})
    samples.extend(collect_queue_samples(run_dir, dbnums))
    samples.extend(collect_listener_samples(run_dir, dbnums))
    return {
        "format": FORMAT,
        "run_dir": str(run_dir),
        "case": case or run_dir.name,
        "dbnums": sorted(dbnums) if dbnums else None,
        "collected_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "summary": summarize(samples),
        "samples": samples,
    }


def stats_of(values: list[float]) -> dict:
    values = sorted(values)
    return {
        "n": len(values),
        "min_ms": round(values[0], 1),
        "median_ms": round(statistics.median(values), 1),
        "max_ms": round(values[-1], 1),
    }


def summarize(samples: list[dict]) -> dict:
    by_metric: dict[str, list[float]] = {}
    for sample in samples:
        by_metric.setdefault(sample["metric"], []).append(float(sample["value_ms"]))
    summary = {metric: stats_of(values) for metric, values in sorted(by_metric.items())}
    for metric, values in by_metric.items():
        if metric.endswith("_queue_ms") or metric.startswith(("task_wait_", "initial_wait_")):
            ordered = sorted(values)
            for p in (50, 95, 99):
                summary[metric][f"p{p}_ms"] = ordered[(len(values) * p - 1) // 100]
    return summary


def check(budgets: list[dict], baseline: dict) -> tuple[list[str], list[str], list[str], list[str]]:
    """回 (fails, warns, oks, notes)，每条一句话；基线没有的指标不看。

    `required` 的指标一个样本都没有判 FAIL（日志格式一漂样本就全空，不能当没事）；`"gate": false` 的只记不判、
    进 notes；`max_elements` 只拿 `elements` 不超过它的样本算中位数 / 最大值，全都超了打 WARN（量到了，只是比
    基线口径大）。统计按样本现算，不读 budget 里的 summary（那是全部样本的）。

    `case_overrides`：基线文件里按用例名对单条指标的覆盖（如某用例的窗天然没有该指标的工作——required:false
    不再算欠样本，只记 note）。覆盖只允许 `required` 与 `note` 两个键、`required:false` 必须附原因——能改
    `limit_ms`/`baseline_ms`/`gate`/`max_elements` 就成了后门降闸通道，所以白名单外的键一律判 FAIL。
    这是显式声明不适用，不是静默放行格式漂移。
    """
    fails, warns, oks, notes = [], [], [], []
    allowed_keys = {"required", "note"}
    for case_label, case_ov in baseline.get("case_overrides", {}).items():
        for metric, ov in case_ov.items():
            bad = set(ov) - allowed_keys
            if bad:
                fails.append(f"[{case_label}] {metric}: case_overrides 含白名单外字段 {sorted(bad)}"
                             "（只许 required/note，降闸改基线请改 metrics 并留评审痕迹）")
            if ov.get("required") is False and not str(ov.get("note", "")).strip():
                fails.append(f"[{case_label}] {metric}: case_overrides 豁免 required 却没写 note 原因")
    for budget in budgets:
        label = budget.get("case", "?")
        samples = budget.get("samples", [])
        overrides = baseline.get("case_overrides", {}).get(label, {})
        for metric, rule in baseline["metrics"].items():
            if metric in overrides:
                rule = {**rule, **overrides[metric]}
            gated = rule.get("gate", True)
            max_elements = rule.get("max_elements")
            mine = [sample for sample in samples if sample.get("metric") == metric]
            judged = [sample for sample in mine if max_elements is None or sample.get("elements", 0) <= max_elements]
            wider = len(mine) - len(judged)
            if not judged:
                if mine:
                    (warns if gated else notes).append(
                        f"[{label}] {metric}: {wider} 个样本全是超过 {max_elements} 元素的窗，不对基线")
                elif gated and rule.get("required", True):
                    fails.append(f"[{label}] {metric}: 没有样本——服务日志改了格式，还是这次运行没走到这条路？")
                elif gated:
                    tag = "case_overrides" if metric in overrides else "required=false"
                    notes.append(f"[{label}] {metric}: 无样本（{tag}：{rule.get('note', '见基线')}）")
                continue
            stats = stats_of([float(sample["value_ms"]) for sample in judged])
            base = float(rule["baseline_ms"])
            limit = rule.get("limit_ms")
            median, maximum = stats["median_ms"], stats["max_ms"]
            line = (f"[{label}] {metric}: n={stats['n']} 中位数 {median} ms 最大 {maximum} ms（基线 {base}，上限 {limit}）"
                    + (f"（另有 {wider} 个超过 {max_elements} 元素的窗只记不判）" if wider else ""))
            if not gated:
                notes.append(line + "：只记不判")
                continue
            verdict = "ok"
            why = []
            if median > base * 1.5:
                verdict = "fail"
                why.append(f"中位数 {median} > 基线 {base} × 1.5")
            if limit is not None and maximum > float(limit):
                verdict = "fail"
                why.append(f"最大值 {maximum} > 绝对上限 {limit}")
            if verdict == "ok" and median < base * 0.5:
                verdict = "warn"
                why.append(f"中位数 {median} < 基线 {base} × 0.5，可能是没干活")
            {"fail": fails, "warn": warns, "ok": oks}[verdict].append(line + ("：" + "；".join(why) if why else ""))
    return fails, warns, oks, notes


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    collect_cmd = sub.add_parser("collect", help="从运行目录采预算样本")
    collect_cmd.add_argument("run_dir", type=Path)
    collect_cmd.add_argument("--case", help="用例名（缺省取运行目录名）")
    collect_cmd.add_argument("--dbnum", type=int, action="append",
                             help="只计这个库，可重复（缺省读运行目录里 DbOption.toml 的 watch_dbnums，全部）")
    collect_cmd.add_argument("--out", type=Path, help="写到这个文件（缺省 output/increment-budget/<case>-<stamp>.json）")
    collect_cmd.add_argument("--check", action="store_true", help="采完顺手对基线")
    collect_cmd.add_argument("--baseline", type=Path, default=DEFAULT_BASELINE)

    check_cmd = sub.add_parser("check", help="拿预算 JSON 对基线")
    check_cmd.add_argument("budgets", nargs="+", type=Path)
    check_cmd.add_argument("--baseline", type=Path, default=DEFAULT_BASELINE)

    args = parser.parse_args(argv)

    if args.command == "collect":
        run_dir = args.run_dir.resolve()
        if not run_dir.is_dir():
            print(f"运行目录不存在：{run_dir}", file=sys.stderr)
            return 2
        budget = collect(run_dir, args.case, set(args.dbnum) if args.dbnum else None)
        out = args.out
        if out is None:
            DEFAULT_OUT_DIR.mkdir(parents=True, exist_ok=True)
            stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
            out = DEFAULT_OUT_DIR / f"{budget['case']}-{stamp}.json"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(budget, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"预算样本 {len(budget['samples'])} 条 → {out}")
        for metric, stats in budget["summary"].items():
            print(f"  {metric}: n={stats['n']} min {stats['min_ms']} 中位 {stats['median_ms']} max {stats['max_ms']} ms")
        if not args.check:
            return 0
        budgets = [budget]
    else:
        budgets = [json.loads(path.read_text(encoding="utf-8")) for path in args.budgets]

    baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
    fails, warns, oks, notes = check(budgets, baseline)
    for line in notes:
        print("INFO " + line)
    for line in oks:
        print("OK   " + line)
    for line in warns:
        print("WARN " + line)
    for line in fails:
        print("FAIL " + line)
    print(f"预算门：ok {len(oks)} / warn {len(warns)} / fail {len(fails)} / 只记 {len(notes)}（基线 {args.baseline.name}）")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
