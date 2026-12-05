#!/usr/bin/env python3
"""
汇总 SurrealDB 2.1.4-fork 与 4.0.2 A/B 压测 JSON 与限制因子剖析日志。
严格校验 error_count == 0、explain_uses_index == True 及双端结果一致性（行数与 result_sha256）。
"""

import glob
import json
import math
import os
import statistics
import sys


def pct95(vals):
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, round((len(s) - 1) * 0.95))
    return s[idx]


def fmt_stats(vals):
    med = statistics.median(vals)
    p95 = pct95(vals)
    lo, hi = min(vals), max(vals)
    return {"median": med, "p95": p95, "min": lo, "max": hi}


def pct_improve(v21, v40):
    # 对耗时/延迟指标，越小越好：improve% = (v21 - v40) / v21 * 100
    if v21 <= 0:
        return 0.0
    return (v21 - v40) / v21 * 100.0


def load_rounds(pattern):
    files = sorted(glob.glob(pattern))
    out = []
    for f in files:
        with open(f, "r", encoding="utf-8") as fp:
            out.append((f, json.load(fp)))
    return out


def verify_group(name, r21, r40):
    assert len(r21) == len(r40) and len(r21) > 0, f"{name}: 轮次数量异常 21={len(r21)} 40={len(r40)}"
    ref = r21[0][1]
    for tag, rows in [("2.1.4", r21), ("4.0.2", r40)]:
        for f, d in rows:
            assert d["error_count"] == 0, f"{f}: error_count={d['error_count']}"
            for key in ["w2_pe_rows", "w2_owner_rows", "w2_tree_idx_rows", "w3_inst_rows", "w3_room_edges"]:
                assert d[key] == ref[key], f"{f}: {key}={d[key]} != ref {ref[key]}"
            for q_idx, q in enumerate(d["w4_queries"]):
                ref_q = ref["w4_queries"][q_idx]
                assert q["name"] == ref_q["name"]
                assert q["explain_uses_index"] is True, f"{f} {q['name']}: explain_uses_index=False ({q['explain_snippet']})"
                assert q["row_count"] == ref_q["row_count"], (
                    f"{f} ({tag}) {q['name']}: row_count {q['row_count']} != {ref_q['row_count']}"
                )
                assert q["result_sha256"] == ref_q["result_sha256"], (
                    f"{f} ({tag}) {q['name']}: sha256 mismatch {q['result_sha256']} != {ref_q['result_sha256']}"
                )
    print(f"[VERIFY OK] {name}: {len(r21)} pairs verified; rows/SHA256/EXPLAIN 100% match.")
    print(f"  Data scale: pe={ref['w2_pe_rows']}, pe_owner={ref['w2_owner_rows']}, tree_idx={ref['w2_tree_idx_rows']}, inst_relate={ref['w3_inst_rows']}, room_relate={ref['w3_room_edges']}")
    for q in ref["w4_queries"]:
        print(f"  Query {q['name']}: rows={q['row_count']}, sha256={q['result_sha256'][:16]}...")


def summarize_pair(title, r21, r40):
    print(f"\n=== {title} (N={len(r21)}) ===")
    metrics = [
        ("W1 schema_ms", lambda d: d["w1_schema_ms"]),
        ("W2 parse_ms", lambda d: d["w2_parse_ms"]),
        ("W2 ingest_ms", lambda d: d["w2_ingest_ms"]),
        ("W3 project_ms", lambda d: d["w3_project_ms"]),
        ("W3 room_ms", lambda d: d["w3_room_ms"]),
        ("W3 total_write_ms", lambda d: d["w2_ingest_ms"] + d["w3_project_ms"] + d["w3_room_ms"]),
    ]
    q_names = [q["name"] for q in r21[0][1]["w4_queries"]]
    for idx, qn in enumerate(q_names):
        metrics.append((f"W4 {qn} p50_ms", lambda d, i=idx: d["w4_queries"][i]["p50_ms"]))
        metrics.append((f"W4 {qn} p95_ms", lambda d, i=idx: d["w4_queries"][i]["p95_ms"]))

    summary = {}
    for label, fn in metrics:
        v21 = [fn(d) for _, d in r21]
        v40 = [fn(d) for _, d in r40]
        s21 = fmt_stats(v21)
        s40 = fmt_stats(v40)
        imp = pct_improve(s21["median"], s40["median"])
        summary[label] = {"2.1.4": s21, "4.0.2": s40, "improve_pct": imp}
        print(
            f"{label:28s} | 2.1.4 med={s21['median']:8.2f} (p95={s21['p95']:8.2f}, [{s21['min']:.2f}..{s21['max']:.2f}]) "
            f"| 4.0.2 med={s40['median']:8.2f} (p95={s40['p95']:8.2f}, [{s40['min']:.2f}..{s40['max']:.2f}]) "
            f"| delta={imp:+6.2f}%"
        )
    print(f"ws_roundtrips: 2.1.4={r21[0][1]['ws_roundtrips']}  4.0.2={r40[0][1]['ws_roundtrips']}")
    return summary


def main():
    base = sys.argv[1]
    disk_21 = load_rounds(os.path.join(base, "results", "disk_r*_21.json"))
    disk_40 = load_rounds(os.path.join(base, "results", "disk_r*_40.json"))
    mem_21 = load_rounds(os.path.join(base, "results", "mem_r*_21.json"))
    mem_40 = load_rounds(os.path.join(base, "results", "mem_r*_40.json"))

    verify_group("Disk (rocksdb vs surrealkv)", disk_21, disk_40)
    verify_group("Memory (mem vs mem)", mem_21, mem_40)

    s_disk = summarize_pair("Disk Persistent A/B (rocksdb:// vs surrealkv://)", disk_21, disk_40)
    s_mem = summarize_pair("In-Memory Control A/B (memory vs memory)", mem_21, mem_40)

    prof_path = os.path.join(base, "results", "profile_summary.json")
    profile = {}
    if os.path.exists(prof_path):
        with open(prof_path, "r", encoding="utf-8") as fp:
            profile = json.load(fp)
        print("\n=== Bottleneck Profile ===")
        print(json.dumps(profile, indent=2, ensure_ascii=False))

    out = {
        "disk": s_disk,
        "memory": s_mem,
        "profile": profile,
        "explain_21": {q["name"]: q["explain_snippet"] for q in disk_21[0][1]["w4_queries"]},
        "explain_40": {q["name"]: q["explain_snippet"] for q in disk_40[0][1]["w4_queries"]},
    }
    with open(os.path.join(base, "results", "summary.json"), "w", encoding="utf-8") as fp:
        json.dump(out, fp, indent=2, ensure_ascii=False)


if __name__ == "__main__":
    main()
