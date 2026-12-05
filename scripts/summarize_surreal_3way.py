#!/usr/bin/env python3
"""
汇总 SurrealDB 2.1.4-fork、3.3.5 (rocksdb & surrealkv)、4.0.2 三版本四臂同源压测 JSON 与资源限制因子日志。
严格校验：
1. 全部轮次 error_count == 0 与 explain_uses_index == True；
2. 全部轮次及臂之间的表行数（pe, pe_owner, tree_idx, inst_relate, room_relate）及 Q1~Q4 row_count / result_sha256 完全一致。
"""

import glob
import json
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


def pct_improve(base, other):
    # 耗时/延迟指标越小越好：正值代表比 base 更快，负值代表更慢
    if base <= 0:
        return 0.0
    return (base - other) / base * 100.0


def load_rounds(res_dir, prefix, arm):
    pattern = os.path.join(res_dir, f"{prefix}_r*_{arm}.json")
    files = sorted(glob.glob(pattern))
    out = []
    for f in files:
        with open(f, "r", encoding="utf-8") as fp:
            out.append((f, json.load(fp)))
    return out


def verify_arms(name, arms_data, expected_rounds):
    first_arm = next(iter(arms_data.keys()))
    assert arms_data[first_arm], f"{name}: 缺少 {first_arm} 结果"
    ref = arms_data[first_arm][0][1]

    for arm, rows in arms_data.items():
        assert len(rows) == expected_rounds, f"{name} {arm}: 轮次数 {len(rows)} != 期望 {expected_rounds}"
        for f, d in rows:
            assert d["error_count"] == 0, f"{f}: error_count={d['error_count']}"
            for key in ["w2_pe_rows", "w2_owner_rows", "w2_tree_idx_rows", "w3_inst_rows", "w3_room_edges"]:
                assert d[key] == ref[key], f"{f}: {key}={d[key]} != ref {ref[key]}"
            assert len(d["w4_queries"]) == len(ref["w4_queries"]), f"{f}: query count mismatch"
            for q_idx, q in enumerate(d["w4_queries"]):
                ref_q = ref["w4_queries"][q_idx]
                assert q["name"] == ref_q["name"], f"{f}: query name {q['name']} != {ref_q['name']}"
                assert q["explain_uses_index"] is True, f"{f} {q['name']}: explain_uses_index=False ({q['explain_snippet']})"
                assert q["row_count"] == ref_q["row_count"], (
                    f"{f} ({arm}) {q['name']}: row_count {q['row_count']} != {ref_q['row_count']}"
                )
                assert q["result_sha256"] == ref_q["result_sha256"], (
                    f"{f} ({arm}) {q['name']}: sha256 mismatch {q['result_sha256']} != {ref_q['result_sha256']}"
                )

    print(f"[VERIFY OK] {name}: {len(arms_data)} arms x {expected_rounds} rounds verified; rows/SHA256/EXPLAIN 100% match.")
    print(
        f"  Data scale: pe={ref['w2_pe_rows']}, pe_owner={ref['w2_owner_rows']}, "
        f"tree_idx={ref['w2_tree_idx_rows']}, inst_relate={ref['w3_inst_rows']}, room_relate={ref['w3_room_edges']}"
    )
    for q in ref["w4_queries"]:
        print(f"  Query {q['name']}: rows={q['row_count']}, sha256={q['result_sha256'][:16]}...")


def build_metrics(sample_doc):
    metrics = [
        ("W1 schema_ms", lambda d: d["w1_schema_ms"]),
        ("W2 parse_ms", lambda d: d["w2_parse_ms"]),
        ("W2 ingest_ms", lambda d: d["w2_ingest_ms"]),
        ("W3 project_ms", lambda d: d["w3_project_ms"]),
        ("W3 room_ms", lambda d: d["w3_room_ms"]),
        ("W3 total_write_ms", lambda d: d["w2_ingest_ms"] + d["w3_project_ms"] + d["w3_room_ms"]),
    ]
    for idx, q in enumerate(sample_doc["w4_queries"]):
        qn = q["name"]
        metrics.append((f"W4 {qn} p50_ms", lambda d, i=idx: d["w4_queries"][i]["p50_ms"]))
        metrics.append((f"W4 {qn} p95_ms", lambda d, i=idx: d["w4_queries"][i]["p95_ms"]))
    return metrics


def summarize_group(title, arms_data, base_arm):
    arm_names = list(arms_data.keys())
    sample_doc = arms_data[base_arm][0][1]
    metrics = build_metrics(sample_doc)
    n_rounds = len(arms_data[base_arm])

    print(f"\n=== {title} (N={n_rounds}, base={base_arm}) ===")
    summary = {}
    for label, fn in metrics:
        row_stats = {}
        base_med = None
        for arm in arm_names:
            vals = [fn(d) for _, d in arms_data[arm]]
            st = fmt_stats(vals)
            row_stats[arm] = st
            if arm == base_arm:
                base_med = st["median"]

        deltas = {}
        ratio_vs_base = {}
        for arm in arm_names:
            if arm == base_arm:
                continue
            med = row_stats[arm]["median"]
            deltas[arm] = pct_improve(base_med, med)
            ratio_vs_base[arm] = (med / base_med) if base_med > 0 else 0.0

        summary[label] = {
            "stats": row_stats,
            "delta_pct_vs_base": deltas,
            "ratio_vs_base": ratio_vs_base,
        }

        parts = [f"{label:28s}"]
        for arm in arm_names:
            st = row_stats[arm]
            if arm == base_arm:
                parts.append(f"{arm} med={st['median']:8.2f} [{st['min']:.1f}..{st['max']:.1f}]")
            else:
                parts.append(
                    f"{arm} med={st['median']:8.2f} ({deltas[arm]:+6.1f}%, {ratio_vs_base[arm]:.2f}x)"
                )
        print(" | ".join(parts))

    rt_str = "  ".join(f"{arm}={arms_data[arm][0][1]['ws_roundtrips']}" for arm in arm_names)
    print(f"ws_roundtrips: {rt_str}")
    return summary


def main():
    base = sys.argv[1]
    res_dir = os.path.join(base, "results_3way")

    disk_arms = {
        arm: load_rounds(res_dir, "disk", arm)
        for arm in ["21_rocksdb", "335_rocksdb", "335_surrealkv", "402_surrealkv"]
    }
    mem_arms = {
        arm: load_rounds(res_dir, "mem", arm)
        for arm in ["21_mem", "335_mem", "402_mem"]
    }

    verify_arms("Disk Persistent 4-Arm", disk_arms, expected_rounds=5)
    verify_arms("In-Memory 3-Arm", mem_arms, expected_rounds=3)

    s_disk = summarize_group(
        "Disk Persistent 4-Arm (2.1.4 rocksdb | 3.3.5 rocksdb | 3.3.5 surrealkv | 4.0.2 surrealkv)",
        disk_arms,
        base_arm="21_rocksdb",
    )
    s_mem = summarize_group(
        "In-Memory Control 3-Arm (2.1.4 | 3.3.5 | 4.0.2)",
        mem_arms,
        base_arm="21_mem",
    )

    prof_path = os.path.join(res_dir, "profile_summary.json")
    profile = {}
    if os.path.exists(prof_path):
        with open(prof_path, "r", encoding="utf-8") as fp:
            profile = json.load(fp)
        print("\n=== Bottleneck Profile (Disk 4-Arm) ===")
        print(json.dumps(profile, indent=2, ensure_ascii=False))

    out = {
        "disk": s_disk,
        "memory": s_mem,
        "profile": profile,
        "explains": {
            arm: {q["name"]: q["explain_snippet"] for q in rows[0][1]["w4_queries"]}
            for arm, rows in disk_arms.items()
        },
        "ws_roundtrips": {
            "disk": {arm: rows[0][1]["ws_roundtrips"] for arm, rows in disk_arms.items()},
            "memory": {arm: rows[0][1]["ws_roundtrips"] for arm, rows in mem_arms.items()},
        },
    }
    out_path = os.path.join(res_dir, "summary_3way.json")
    with open(out_path, "w", encoding="utf-8") as fp:
        json.dump(out, fp, indent=2, ensure_ascii=False)
    print(f"\nSaved summary to {out_path}")


if __name__ == "__main__":
    main()
