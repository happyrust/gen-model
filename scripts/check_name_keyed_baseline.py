#!/usr/bin/env python3
"""按上次提资基准只读核对一个设计库。仅输出汇总，不输出名称、参考号、告警原文或服务地址。

AIOS_DATABASE_URL 指向模型服务。可选的范围只接受当前 SITE 参考号。先看 SITE，再看整库，
每个范围读取两次。未提资、基准缺失、会话不可用分别计数。原始版本表覆盖率另按现场清单核对。
"""
from __future__ import annotations

import argparse
import json
import os
import re
from collections import Counter
from time import perf_counter

from check_increment_view import fetch, require


def summarize(report, dbnum):
    require(report["dbnum"] == dbnum and report["baseline"] == "published" and report["a"] is None,
            "响应库号或基准不符")
    require(report["target_sesno"] > 0 and not report["rows"] and not report["truncated"]
            and report["next_cursor"] is None, "响应没有有效目标或未按单元返回完整结果")
    counts, categories = Counter(), Counter()
    for unit in report["units"]:
        kind = unit["category"]
        require(kind in ("added", "modified", "deleted", "unchanged"), "未知单元类别")
        categories[kind] += 1
        problem = unit["baseline_problem"]
        if problem:
            require(problem in ("no_baseline", "baseline_not_on_chain") and not unit["never_published"],
                    "单元基准异常标记不一致")
            counts[problem] += 1
        elif unit["never_published"]:
            counts["never_published"] += 1
        else:
            source = unit["baseline_source"]
            if source in ("published_sesno", "fingerprint_sesno", "superseded_record") and unit["baseline_sesno"]:
                counts[source] += 1
            else:
                counts["unclassified"] += 1
    known = sum(counts[s] for s in ("published_sesno", "fingerprint_sesno", "superseded_record"))
    problems = counts["no_baseline"] + counts["baseline_not_on_chain"]
    stats = report["stats"]
    return dict(target=report["target_sesno"], units=len(report["units"]), unit_categories=dict(categories),
                baselines=dict(counts), usable=known, unusable=problems,
                unusable_percent=round(100 * problems / (known + problems), 2) if known + problems else None,
                groups=stats["baseline_groups"], non_unit_version_records=stats["non_unit_version_records"],
                duplicates=len(report["duplicates"]), warnings=len(report.get("warnings", [])),
                stale_predecessors=len(report.get("stale_predecessors", [])),
                unnamed_units=report["skipped"]["unnamed_units"])


def check(get, dbnum, site=None):
    require(dbnum > 0, "库号必须为正数")
    if site is not None:
        require(re.fullmatch(r"[1-9][0-9]*[/_][1-9][0-9]*", site), "请使用一个当前 SITE 参考号")
    result = {"dbnum": dbnum, "scopes": {}}
    for scope in (["site", "database"] if site else ["database"]):
        request = {"dbnum": dbnum, "rows": 0}
        if scope == "site":
            request["refno"] = site
        samples = []
        for _ in range(2):
            start = perf_counter()
            report = get("name-diff", request)
            ms = round(1000 * (perf_counter() - start), 1)
            summary = summarize(report, dbnum)
            if scope == "site":
                # 该统计始终针对整库，不能当成 SITE 的数量。
                summary.pop("non_unit_version_records")
            require(result.setdefault("target", summary["target"]) == summary["target"],
                    "复查期间应用水位变化，请在同一水位重查")
            require(result["scopes"].setdefault(scope, summary) == summary,
                    "复查期间基准统计或告警数变化，请核对版本台账和模型服务")
            samples.append(dict(wall_ms=ms, scan_ms=report["stats"]["scan_ms"],
                                compare_ms=report["stats"]["compare_ms"], server_ms=report["elapsed_ms"]))
        result["scopes"][scope]["samples"] = samples
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dbnum", type=int, required=True)
    parser.add_argument("--site-refno", help="可选。当前 SITE 参考号，先查此范围再查整库")
    parser.add_argument("--project")
    parser.add_argument("--mdb")
    parser.add_argument("--namespace")
    args = parser.parse_args()
    if not os.environ.get("AIOS_DATABASE_URL", "").strip():
        parser.error("请用 AIOS_DATABASE_URL 指定模型服务")
    identity = {k: v for k, v in vars(args).items() if k in ("project", "mdb", "namespace") and v}

    def request(route, params):
        return fetch(route, {**params, **identity})

    try:
        result = check(request, args.dbnum, args.site_refno)
    except (ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"核对失败，{error}\n")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
