#!/usr/bin/env python3
"""离线核对模型增量历史，只读水位快照与每日任务归档，输出按库去重的补算建议。"""

import argparse
import json
import sys
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path


def timestamp(value):
    if not isinstance(value, str):
        raise ValueError("缺少收尾时间")
    instant = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if instant.tzinfo is None:
        raise ValueError("时间必须带时区")
    return instant.astimezone(timezone.utc)


def number(value, minimum=0):
    if type(value) is not int or value < minimum:
        raise ValueError("无效库号或会话")
    return value


def identity(row):
    project = row.get("project") or row.get("owner_project")
    if not isinstance(project, str) or not project.strip():
        raise ValueError("缺少项目")
    if "owner_project" in row and row["owner_project"] != project:
        raise ValueError("水位项目与归属项目不一致")
    return project.strip(), number(row["dbnum"], 1)


def read_history(directories, issues):
    files = set()
    for directory in directories:
        if not directory.is_dir():
            raise ValueError(f"历史目录不可读 {directory}")
        files.update(p.resolve() for p in directory.glob("task-history-????-??-??.jsonl"))
    if not files:
        issues.append("没有找到每日任务归档")
    for path in sorted(files):
        with path.open("rb") as lines:
            for n, raw in enumerate(lines, 1):
                if not raw.strip():
                    continue
                try:
                    row = json.loads(raw)
                    if not isinstance(row, dict):
                        raise ValueError
                    if row.get("kind") != "data_batch" or row.get("db_type", "").upper() != "DESI":
                        continue
                    key = identity(row)
                    if not isinstance(row.get("result"), dict) or not row.get("task_id"):
                        raise ValueError
                    yield key, timestamp(row.get("finished_at")), row
                except (ValueError, TypeError, KeyError, AttributeError):
                    issues.append(f"{path.name} 第 {n} 行证据不完整")


def settings_periods(snapshot):
    periods = defaultdict(list)
    for row in snapshot.get("settings", []):
        start, end = timestamp(row["start"]), timestamp(row["end"])
        enabled, types = row["model_incremental"], row["model_incremental_types"]
        if start >= end or type(enabled) is not bool or not isinstance(types, list):
            raise ValueError("配置区间或模型开关无效")
        if any(not isinstance(t, str) or not t.strip() for t in types):
            raise ValueError("类型名单无效")
        periods[row["project"]].append((start, end, enabled, types))
    for group in periods.values():
        group.sort(key=lambda period: period[0])
        if any(a[1] > b[0] for a, b in zip(group, group[1:])):
            raise ValueError("同一项目的历史配置区间不能重叠")
    return periods


def legacy_reason(row, finished, settings):
    result = row["result"]
    warnings = result.get("warnings") or []
    text = "\n".join(str(w) for w in warnings)
    if "model_watermark_discontinuous" in text or "水位闸挡下" in text:
        return "旧任务水位被拒，需复核"
    batch = result.get("batch") or {}
    if batch.get("status") != "applied" or result.get("model_verdict") != "in_sync":
        return None
    if "model_incremental=false" in text:
        return "模型关闭仍报追平"
    if "暂扣" in text and "模型" in text:
        return "暂扣根仍报追平"
    try:
        started = timestamp(row.get("started_at"))
    except ValueError:
        started = None
    for start, end, enabled, types in settings:
        if started is not None and start <= started <= finished < end:
            if not enabled:
                return "模型关闭仍报追平"
            if types:
                return "历史名单受限，缺少暂扣根证据"
            break
    if not result.get("units"):
        return "旧空清单缺少执行证据"
    return None


def classify(row, finished, periods, applied):
    """仅接受带有整库执行和水位证据的成功回执作为修复分界。"""
    if row.get("state") not in ("succeeded", "partial", "failed"):
        return None
    result = row["result"]
    if result.get("status") in ("absorbed_by_running", "already_applied"):
        return None
    batch = result.get("batch") or {}
    if not isinstance(batch, dict):
        raise ValueError("批次缺失")
    project, dbnum = identity(row)
    if batch.get("dbnum", dbnum) != dbnum or result.get("project", project) != project:
        raise ValueError("任务身份与回执不一致")
    target = number(batch.get("end_sesno", row.get("end_sesno")), 1)
    if target > applied:
        return "review", "任务目标超过快照水位", target
    if result.get("model_request_outcome") not in (None, "covered") or result.get("remainder_task_id"):
        return "review", "模型请求未完成或已交给后继任务", target
    if result.get("room_pending") or result.get("geometry_completed") is False:
        return "review", "几何或房间仍待核对", target
    if "model_roots_planned" in result or "model_roots_succeeded" in result:
        planned = result.get("model_roots_planned")
        succeeded = result.get("model_roots_succeeded")
        if type(planned) is not int or type(succeeded) is not int or planned < 0 or planned != succeeded:
            return "review", "计划根数与成功根数不符或缺失", target
    if result.get("model_execution") is not None:
        if row["state"] != "succeeded" or result.get("status") != "success":
            return "review", "模型任务未成功收口", target
        if (row["state"] == "succeeded" and result.get("status") == "success"
                and result.get("model_scope") == "whole_library"
                and result.get("model_execution") == "complete"
                and type(result.get("model_watermark_advanced")) is bool
                and type(result.get("model_deferred_roots")) is int
                and result["model_deferred_roots"] == 0
                and not result.get("model_pending_reason")
                and result.get("model_verdict") == "in_sync"):
            return "covered", "已核实整库完成", target
        if result.get("model_pending_reason") or result.get("model_execution") != "complete" or result.get("model_deferred_roots") != 0:
            return "review", "新任务有待办，先核对补偿进度", target
        return None
    reason = legacy_reason(row, finished, periods)
    if reason is None:
        return None
    level = "risk" if reason in ("模型关闭仍报追平", "暂扣根仍报追平") else "review"
    return level, reason, target


def unfinished_dependencies(state, snapshot):
    """按项目匹配目录快照与目标库交接，未知和未处理均不能签为已覆盖。"""
    project, dbnum = identity(state)
    reasons = set()
    for pending in snapshot.get("handoffs", []):
        if pending["project"] == project and number(pending["target_dbnum"], 1) == dbnum:
            if not isinstance(pending["elements"], list):
                raise ValueError("交接元素清单无效")
            if pending["elements"]:
                reasons.add("跨库交接仍有待处理元素")
    latest = {}
    for entry in snapshot.get("catalogues", []):
        if entry["project"] != project or entry.get("design_dbnum", dbnum) != dbnum:
            continue
        key = number(entry["dbnum"], 1)
        version = number(entry["session"])
        if key in latest and latest[key] != version:
            raise ValueError("同一设计库的目录快照存在歧义")
        latest[key] = version
    for key in ("model_catalogue_sessions", "model_catalogue_observations"):
        for entry in state.get(key) or []:
            cat = number(entry["dbnum"], 1)
            session = number(entry["session"])
            if cat not in latest:
                reasons.add("目录版本缺少对照")
            elif session < latest[cat]:
                reasons.add("目录落款或观察落后")
    return reasons


def inventory(snapshot, directories, batch_size=1):
    number(batch_size, 1)
    issues = []
    periods = settings_periods(snapshot)
    target_generator = snapshot.get("target_generator")
    if target_generator is not None and (not isinstance(target_generator, str) or not target_generator.strip()):
        raise ValueError("目标生成器指纹无效")
    states = {}
    for row in snapshot["watermarks"]:
        if row.get("db_type", "").upper() != "DESI":
            continue
        key = identity(row)
        if key in states:
            raise ValueError(f"重复水位 {key}")
        number(row["applied_sesno"])
        number(row["model_sesno"])
        if type(row.get("writing", False)) is not bool:
            raise ValueError("写入标志无效")
        states[key] = row
    if not states:
        raise ValueError("快照没有设计库")
    requests = {}
    for request in snapshot.get("rebuild_requests", []):
        key = identity(request)
        if key in requests:
            raise ValueError(f"重复重建请求 {key}")
        requests[key] = request
    proofs = defaultdict(set)
    evidence = defaultdict(list)
    seen = set()
    invalid = set()
    for key, finished, task in read_history(directories, issues):
        if key not in states:
            continue
        try:
            fact = classify(task, finished, periods[key[0]], states[key]["applied_sesno"])
            if fact:
                level, reason, target = fact
                evidence[key].append((finished, str(task["task_id"]), level, reason, target))
                if level == "covered" and target <= states[key]["model_sesno"]:
                    proofs[key].add((task["task_id"], task["result"].get("rebuild_request_id"), target))
            seen.add(key)
        except (ValueError, TypeError, AttributeError):
            invalid.add(key)
            issues.append(f"{key[0]}/{key[1]} 任务 {task.get('task_id')} 缺乏有效回执")
    rows, batches = [], []
    for key, state in sorted(states.items()):
        project, dbnum = key
        applied, model = state["applied_sesno"], state["model_sesno"]
        facts = sorted(set(evidence[key]))
        covered = [(when, target) for when, _, level, _, target in facts if level == "covered" and target <= model]
        outstanding = [f for f in facts if f[2] != "covered" and not any(
            when > f[0] and target >= f[4] for when, target in covered
        )]
        reasons = {f[3] for f in outstanding}
        suspect = any(f[2] == "risk" for f in outstanding)
        changed = bool(target_generator and model > 0 and state.get("model_generator") != target_generator)
        if changed:
            reasons.add("生成器指纹不符或缺失")
        pending = unfinished_dependencies(state, snapshot)
        request = requests.get(key)
        if request is not None:
            request_id = request.get("request_id")
            if request.get("status") != "completed":
                pending.add("已有重建请求未完成，先核对原请求，禁止重复排工")
            else:
                completed = number(request["completed_sesno"], 1)
                if (not request_id or completed < number(request["target_sesno"], 1)
                        or completed > model
                        or (request.get("task_id"), request_id, completed) not in proofs[key]):
                    pending.add("重建请求与实际完成任务或会话不符")
        if key in invalid:
            pending.add("历史回执不完整")
        reasons.update(pending)
        if applied == 0 or model > applied or state.get("writing"):
            level = "review"
            reasons.add("先核实数据水位与写入状态")
        elif pending:
            level = "review"
        elif suspect or changed:
            level = "rebuild"
        elif model < applied:
            level = "recover"
            reasons.add("已有水位缺口，先走正常恢复")
        elif outstanding or key not in seen or not covered:
            level = "review"
            if not reasons:
                reasons.add("缺少可核实的整库完成记录")
        else:
            level = "covered"
        rows.append(dict(project=project, dbnum=dbnum, applied_sesno=applied, model_sesno=model,
                         action=level, reasons=sorted(reasons), generator_change=changed,
                         task_ids=sorted({f[1] for f in outstanding})))
        if request is not None:
            rows[-1]["rebuild_request_id"] = request.get("request_id")
    for project in sorted({row["project"] for row in rows}):
        ids = [row["dbnum"] for row in rows if row["project"] == project and row["action"] == "rebuild"]
        if ids:
            batches.append(dict(project=project, pilot=ids[0],
                                subsequent=[ids[i:i+batch_size] for i in range(1, len(ids), batch_size)]))
    return dict(read_only=True, generator_compared=bool(target_generator), issues=issues,
                libraries=rows, batches=[] if issues else batches)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", type=Path, required=True)
    parser.add_argument("--logs", nargs="+", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=1)
    args = parser.parse_args()
    try:
        report = inventory(json.loads(args.snapshot.read_text(encoding="utf-8")), args.logs, args.batch_size)
    except (OSError, KeyError, ValueError, TypeError, AttributeError) as exc:
        parser.error(str(exc))
    json.dump(report, sys.stdout, indent=2, ensure_ascii=False)
    print()
    return 2 if report["issues"] else 0


if __name__ == "__main__":
    sys.exit(main())
