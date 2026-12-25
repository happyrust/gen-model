#!/usr/bin/env python3
"""只读核对增量查看的四种组合、固定会话复查、分页和名称对比结果。

AIOS_DATABASE_URL 指向服务根路径。标准输出只有统计，不输出服务地址、SITE 名称或模型明细。
首次请求可能命中进程内已有缓存。要量冷查，请在独立测试进程启动后运行。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
from collections import Counter
from datetime import datetime
from http.client import HTTPException
from pathlib import Path
from time import perf_counter
from urllib.error import HTTPError
from urllib.parse import urlencode, urlsplit
from urllib.request import urlopen

KINDS = ("added", "deleted", "modified")
ROW_FIELDS = ("category", "name", "noun", "old_refno", "new_refno")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def service_root(value):
    base = value.strip().rstrip("/")
    message = "请提供无凭据、无查询串的 HTTP(S) 服务根路径"
    try:
        url = urlsplit(base)
        port = url.port
    except ValueError:
        raise ValueError(message) from None
    require(url.scheme in ("http", "https") and url.hostname and url.username is None
            and port != 0 and not url.query and not url.fragment, message)
    return base if base.endswith("/api/v1") else base + "/api/v1"


def fetch(route, params):
    base = service_root(os.environ["AIOS_DATABASE_URL"])
    try:
        with urlopen(f"{base}/{route}?{urlencode(params)}", timeout=330) as response:
            return json.load(response)
    except HTTPError as error:
        error.close()
        raise ValueError(f"HTTP {error.code}") from None
    except (OSError, HTTPException):
        raise ValueError("请检查服务连接或请求超时") from None
    except ValueError:
        raise ValueError("请检查模型服务地址和响应格式") from None


def page(get, params, pair=None):
    start = perf_counter()
    data = get("increment-view", params)
    duration = round(1000 * (perf_counter() - start), 1)
    require(data["dbnum"] == params["dbnum"], "响应 DB 不一致")
    for key in ("by_name", "by_unit"):
        require(data[key] is (params[key] == "true"), f"{key} 与请求不一致")
    hidden = data.get("hidden_coordinate_roundoff")
    if params.get("ignore_coordinate_roundoff") == "true":
        require(type(hidden) is int and hidden >= 0, "服务未确认坐标尾差筛选")
    else:
        require(hidden is None, "未启用筛选却返回坐标尾差计数")
    if pair is not None:
        require((data["a"], data["b"]) == pair, "会话窗口发生变化")
    total = data["total"]
    require(total == sum(data[k] for k in KINDS), "分类数之和不等于总数")
    start_at = params.get("cursor", 0)
    end = min(start_at + params["limit"], total)
    require(len(data["items"]) == max(0, end - start_at), "本页条数不符")
    require(data["next_cursor"] == (end if end < total else None), "下一页游标不符")
    require(all(row["category"] in KINDS for row in data["items"]), "结果混入未变化项")
    return data, duration


def identity(row):
    return tuple(row.get(field) for field in ROW_FIELDS)


def check_names(get, pinned, reports, rows, site_ref):
    params = {k: pinned[k] for k in ("dbnum", "a", "b")}
    if site_ref:
        params["refno"] = site_ref
    params.update(unchanged="none", limit=len(rows["name"]) or 1)
    diff = get("name-diff", params)
    require((diff["dbnum"], diff["a"], diff["target_sesno"]) ==
            (pinned["dbnum"], pinned["a"], pinned["b"]), "名称对比窗口不符")
    units = [u for u in diff["units"] if u["category"] in KINDS]
    for kind in KINDS:
        require(diff["counts"][kind] == reports["name"][kind], f"名称分类 {kind} 不符")
        require(sum(u["category"] == kind for u in units) == reports["name_unit"][kind],
                f"名称单元分类 {kind} 不符")
    for mode, expected in (("name", diff["rows"]), ("name_unit", units)):
        actual = rows[mode]
        require(actual == list(map(identity, expected[:len(actual)])), f"{mode} 逐行核对失败")
    # renumbered 合计也包括换号后有修改的行，不能直接拿来当隐藏数。
    hidden_units = sum(u["category"] == "unchanged" and u.get("renumbered", False) for u in diff["units"])
    require(hidden_units == reports["name_unit"]["hidden_renumbered"], "名称单元纯换号数不符")
    if diff["counts"].get("renumbered", 0) or reports["name"]["hidden_renumbered"]:
        hidden = 0
        cursor = 0
        while True:
            pure = get("name-diff", {**params, "category": "unchanged", "unchanged": "renumbered",
                                     "cursor": cursor, "limit": 5000})
            require((pure["dbnum"], pure["a"], pure["target_sesno"]) ==
                    (pinned["dbnum"], pinned["a"], pinned["b"]), "纯换号窗口不符")
            require(all(r["category"] == "unchanged" and r["renumbered"] for r in pure["rows"]),
                    "纯换号核对结果混入其他变化")
            hidden += len(pure["rows"])
            if pure["next_cursor"] is None:
                break
            next_cursor = int(pure["next_cursor"])
            require(next_cursor == hidden and next_cursor > cursor, "纯换号游标未连续前进")
            cursor = next_cursor
        require(hidden == reports["name"]["hidden_renumbered"], "名称明细纯换号数不符")
    return diff["stats"]


def check_repeat(get, original, pinned, pair, mode, data, repeat):
    # 时间窗口可能多出首次保存或无时间会话的提示。用相同条件复查两次，
    # 不依赖具体提示文案，也不放宽明细、计数或固定会话分页的校验。
    if data["warnings"] != repeat["warnings"] and ("since" in original or "until" in original):
        require(data == page(get, original, pair)[0], f"{mode} 时间窗口复查不一致")
        require(repeat == page(get, pinned, pair)[0], f"{mode} 固定会话复查不一致")
        data = {**data, "warnings": repeat["warnings"]}
    require(data == repeat, f"{mode} 固定会话复查不一致")


def check_pages(get, params, pair, mode, first, all_pages, windows=(), *, digest=None, identities=None):
    """始终检查前两页拼接。全量核对时只保留键、计数和前两页内容。"""
    current = first
    sample = []
    seen = set()
    counts = Counter()
    page_count = 0
    next_ms = previous = None
    while True:
        cursor = len(seen)
        page_count += 1
        for window in windows:
            other = {k: v for k, v in params.items() if k not in ("a", "b")}
            other.update(window, cursor=cursor)
            response, _ = page(get, other, pair)
            check_repeat(get, other, {**params, "cursor": cursor}, pair, mode, response, current)
        for row in current["items"]:
            if first["by_name"]:
                key = (row["name"], row["noun"])
                order = row["name"]
            else:
                key = order = tuple(map(int, (row["new_refno"] or row["old_refno"]).split("/")))
            require(key not in seen, f"{mode} 页内或跨页重复")
            require(previous is None or order >= previous, f"{mode} 结果排序异常")
            previous = order
            seen.add(key)
            counts[row["category"]] += 1
            if identities is not None:
                identities.append(identity(row))
            if digest is not None:
                # 与历史验收基线一致。整行按键排序后逐条追加，保留数组和行的顺序，忽略页界。
                digest.update(json.dumps(row, sort_keys=True, ensure_ascii=False).encode("utf-8"))
        if page_count <= 2:
            sample.extend(current["items"])
        cursor = current["next_cursor"]
        if cursor is None or (page_count == 2 and not all_pages):
            break
        current, ms = page(get, {**params, "cursor": cursor}, pair)
        if page_count == 1:
            next_ms = ms
        require(first.get("hidden_coordinate_roundoff") == current.get("hidden_coordinate_roundoff"),
                f"{mode} 翻页后坐标尾差计数不一致")
        for k in (*KINDS, "total", "hidden_renumbered", "unassigned", "sites",
                  "first_save", "last_save", "warnings"):
            require(first[k] == current[k], f"{mode} 翻页后 {k} 不一致")
    if page_count > 1:
        joined, _ = page(get, {**params, "limit": params["limit"] * 2}, pair)
        require(sample == joined["items"], f"{mode} 两页拼接与一次取回不一致")
    if current["next_cursor"] is None:
        require(len(seen) == first["total"], f"{mode} 明细总数不符")
        for kind in KINDS:
            require(counts[kind] == first[kind], f"{mode} {kind} 明细与合计不符")
    return list(map(identity, sample)), len(seen), page_count, next_ms


def applied_batch(get, task_id, dbnum, project):
    """只接受带匹配回执的实际数据批次，不拿任务结束时间推测保存时间。"""
    require(re.fullmatch(r"[a-zA-Z0-9_-]+", task_id), "无效的任务号")
    task = get("tasks/" + task_id, {})
    require(task["task_id"] == task_id and task["dbnum"] == dbnum
            and (not project or task.get("project") == project), "任务与指定的项目、库或任务号不符")
    result = task.get("result") or {}
    batch = result.get("batch") or {}
    require(task["kind"] == "data_batch" and task["state"] in ("succeeded", "partial")
            and (task.get("detail") or {}).get("intent", "apply_window") == "apply_window"
            and not result.get("absorbed") and result.get("status") != "absorbed_by_running"
            and batch.get("status") == "applied", "任务没有已应用的增量数据回执")
    start, end = task["start_sesno"], task["end_sesno"]
    require(type(start) is int and type(end) is int and 1 < start <= end, "首次导入或无效的批次区间")
    require(all(batch.get(k) == task[k] for k in ("dbnum", "start_sesno", "end_sesno")),
            "任务与入库回执的库号或会话不一致")
    return task


def check_batch_times(task, data):
    for key, field in (("start_sesno_time", "first_save"), ("end_sesno_time", "last_save")):
        for source in (task, task["result"]["batch"]):
            if source.get(key):
                require(data[field] and datetime.fromisoformat(source[key].replace("Z", "+00:00"))
                        == datetime.fromisoformat(data[field].replace("Z", "+00:00")),
                        "任务或入库回执的保存时间与查询不符")


def check_roundoff(get, params, pair, exact, original_rows, windows, rows_sha256):
    """核实筛选后的有序子集，只允许移除修改行，不输出名称或参考号。"""
    filtered = {**params, "ignore_coordinate_roundoff": "true"}
    first, _ = page(get, filtered, pair)
    hidden = first["hidden_coordinate_roundoff"]
    for field in ("added", "deleted", "hidden_renumbered", "sites", "first_save", "last_save"):
        require(first[field] == exact[field], f"坐标尾差筛选改变了 {field}")
    require(first["total"] + hidden == exact["total"] and first["modified"] + hidden == exact["modified"],
            "坐标尾差隐藏数量与修改数量不符")
    kept = []
    digest = hashlib.sha256() if rows_sha256 else None
    _, checked, count, _ = check_pages(get, filtered, pair, "坐标尾差", first, True, windows,
                                       digest=digest, identities=kept)
    pending = iter(kept)
    current = next(pending, None)
    for row in original_rows:
        if current == row:
            current = next(pending, None)
        else:
            require(row[0] == "modified", "坐标尾差筛选移除了新增或删除项")
    require(current is None, "坐标尾差筛选引入了未匹配的行或改变了顺序")
    require(page(get, filtered, pair)[0] == first, "坐标尾差复查不一致")
    require(page(get, params, pair)[0] == exact, "关闭尾差筛选后未恢复精确结果")
    summary = {k: first[k] for k in (*KINDS, "total", "hidden_renumbered", "hidden_coordinate_roundoff", "unassigned")}
    summary.update(checked_rows=checked, checked_pages=count)
    if digest is not None:
        summary["rows_sha256"] = digest.hexdigest()
    return summary


def measure(get, query, limit=100, expected=None, all_pages=False, *, task_id=None, project="",
            rows_sha256=False, verify_roundoff=False):
    require(1 <= limit <= 2500, "每页应在 1 至 2500 条之间")
    reports, rows, filtered = {}, {}, {}
    pair = expected
    windows = []
    task = None
    if task_id is not None:
        task = applied_batch(get, task_id, query["dbnum"], project)
        times = {k: query[k] for k in ("since", "until") if k in query}
        batch = {"from": task["start_sesno"], "b": task["end_sesno"]}
        windows.append(batch)
        if times:
            windows.append(times)
        query = {k: v for k, v in query.items() if k not in times}
        query.update(batch)
    site_ref = None
    pinned = {"dbnum": query["dbnum"]}
    if query.get("site"):
        pinned["site"] = query["site"]
    for mode, name, unit in (("reference", False, False), ("unit", False, True),
                             ("name", True, False), ("name_unit", True, True)):
        flags = dict(by_name=str(name).lower(), by_unit=str(unit).lower(), limit=limit)
        original = {**(query if not reports else pinned), **flags}
        data, first_ms = page(get, original, pair)
        if not reports:
            pair = (data["a"], data["b"])
            require(None not in pair, "范围内无可比较的保存，不能作为性能样本")
            if task:
                require(0 < pair[0] < task["start_sesno"] and pair[1] == task["end_sesno"],
                        "批次解析成了错误的会话范围")
                check_batch_times(task, data)
            pinned.update(a=pair[0], b=pair[1])
            if "site" in pinned:
                site = pinned["site"].strip()
                refs = {s["refno"] for s in data["sites"]
                        if site in (s["name"].strip(), s.get("previous_name"))
                        or site.replace("_", "/") == s["refno"]}
                # 同名 SITE 重建后，两端各有一个不同参考号。名称对比接口接受根的并集。
                require(1 <= len(refs) <= 2, "无法确定两端的 SITE 参考号，请用参考号重试")
                site_ref = ",".join(sorted(refs))
            first_save, last_save = data["first_save"], data["last_save"]
        require((data["first_save"], data["last_save"]) == (first_save, last_save),
                "切换勾选后保存时刻发生变化")
        params = {**pinned, **flags}
        repeat, repeat_ms = page(get, params, pair)
        check_repeat(get, original, params, pair, mode, data, repeat)
        digest = hashlib.sha256() if rows_sha256 else None
        original_rows = [] if verify_roundoff and name else None
        rows[mode], checked, pages, next_ms = check_pages(
            get, params, pair, mode, repeat, all_pages or rows_sha256 or original_rows is not None,
            windows, digest=digest, identities=original_rows
        )
        if original_rows is not None:
            filtered[mode] = check_roundoff(get, params, pair, repeat, original_rows, windows, rows_sha256)
        reports[mode] = {k: data[k] for k in (*KINDS, "total", "hidden_renumbered", "unassigned")}
        reports[mode].update(first_ms=first_ms, repeat_ms=repeat_ms, next_ms=next_ms,
                             checked_rows=checked, checked_pages=pages, warnings=len(data["warnings"]))
        if digest is not None:
            reports[mode]["rows_sha256"] = digest.hexdigest()
    stats = check_names(get, pinned, reports, rows, site_ref)
    result = dict(dbnum=pinned["dbnum"], site="site" in pinned, a=pair[0], b=pair[1],
                  first_save=first_save, last_save=last_save, limit=limit,
                  modes=reports, name_diff_stats=stats)
    if filtered:
        result["ignore_coordinate_roundoff"] = filtered
    if task:
        result["batch"] = dict(state=task["state"], start=task["start_sesno"], end=task["end_sesno"],
                               applied=True, checked_time_range=len(windows) == 2)
    return result


def case_path(path):
    """对照数据包含模型明细，只能显式新建在仓库以外的目录。"""
    target = Path(path).expanduser().resolve()
    require(target.parent.is_dir(), "请先创建对照文件的父目录")
    require(not any((parent / ".git").exists() for parent in target.parents),
            "对照文件含模型明细，请将它保存在仓库外的临时目录")
    require(not target.exists(), "对照文件已存在，请指定新文件")
    return target


def capture_plant_case(get, query, pair, identity_params, *, verify_roundoff=False):
    """按 Plant UI 的固定页长复取。第一笔用保存时间，之后用已经核对的会话。"""
    pages = {}
    a, b = pair
    for name, unit in ((False, False), (True, False), (True, True), (False, True)):
        for cursor in (0, 100):
            params = {**query, "cursor": cursor, "limit": 100,
                      "by_name": str(name).lower(), "by_unit": str(unit).lower()}
            if pages:
                params.pop("since")
                params.pop("until")
                params.update(a=a, b=b)
            key = f"{int(name)}{int(unit)}-{cursor}"
            pages[key] = page(get, params, pair)[0]
            if verify_roundoff and name:
                params["ignore_coordinate_roundoff"] = "true"
                pages[f"roundoff-{key}"] = page(get, params, pair)[0]
    return dict({"site": "", **query, **identity_params}, a=a, b=b, pages=pages)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dbnum", type=int, required=True)
    parser.add_argument("--site", help="SITE 参考号或完整名称，支持同名 SITE 换号")
    parser.add_argument("--since", help="含起点，RFC 3339 带时区")
    parser.add_argument("--until", help="不含终点，RFC 3339 带时区")
    parser.add_argument("--task-id", help="核对已入库的增量批次。若指定保存时间，两种查询必须命中相同会话")
    parser.add_argument("--expect", nargs=2, type=int, metavar=("A", "B"))
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--all-pages", action="store_true", help="逐页核对全部结果的顺序、唯一性、分类和总数")
    parser.add_argument("--check-roundoff", action="store_true", help="同时逐页核对忽略坐标尾差的名称明细和单元，复查关闭后恢复精确结果")
    parser.add_argument("--rows-sha256", action="store_true", help="核对全部页并输出每种查看方式的完整有序明细 SHA-256")
    parser.add_argument("--project", default="", help="模型服务项目身份")
    parser.add_argument("--mdb", default="", help="模型服务 MDB 身份")
    parser.add_argument("--namespace", default="", help="模型服务命名空间")
    parser.add_argument("--plant-case", help="可选。另存 Plant UI 验收明细到仓库外的新文件。--check-roundoff 额外保存 4 页")
    args = parser.parse_args()
    if args.plant_case and not (args.since and args.until):
        parser.error("另存 Plant UI 对照文件需要 --since 和 --until")
    if not os.environ.get("AIOS_DATABASE_URL", "").strip():
        parser.error("请用 AIOS_DATABASE_URL 指定测试服务")
    query = {k: v for k, v in vars(args).items() if k in ("dbnum", "site", "since", "until") and v is not None}
    identity_params = {key: getattr(args, key) for key in ("project", "mdb", "namespace")}
    identity_query = {k: v for k, v in identity_params.items() if v}

    def request(route, params):
        return fetch(route, {**params, **identity_query})

    try:
        target = case_path(args.plant_case) if args.plant_case else None
        result = measure(request, query, args.limit, tuple(args.expect) if args.expect else None, args.all_pages,
                         task_id=args.task_id, project=args.project, rows_sha256=args.rows_sha256,
                         verify_roundoff=args.check_roundoff)
        if target:
            case = capture_plant_case(request, query, (result["a"], result["b"]), identity_params,
                                      verify_roundoff=args.check_roundoff)
            with target.open("x", encoding="utf-8") as output:
                json.dump(case, output, ensure_ascii=False)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"核对失败，{error}\n")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
