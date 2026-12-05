#!/usr/bin/env python3
"""
汇总 SurrealDB 3.3.5 (rocksdb) 优化前/后 vs 2.1.4-fork (rocksdb) 5 轮循环轮转性能验收结果。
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
    return {
        "median": statistics.median(vals),
        "p95": pct95(vals),
        "min": min(vals),
        "max": max(vals),
    }


def load_rounds(res_dir, prefix, arm):
    pattern = os.path.join(res_dir, f"{prefix}_r*_{arm}.json")
    out = []
    for f in sorted(glob.glob(pattern)):
        with open(f, "r", encoding="utf-8") as fp:
            out.append((f, json.load(fp)))
    return out


def verify_all(groups_arms, expected_rounds=5):
    ref = None
    total_files = 0
    for gname, arms_data in groups_arms.items():
        for arm, rows in arms_data.items():
            assert len(rows) == expected_rounds, f"{gname}/{arm}: 轮次数 {len(rows)} != {expected_rounds}"
            for f, d in rows:
                total_files += 1
                assert d["error_count"] == 0, f"{f}: error_count={d['error_count']}"
                if ref is None:
                    ref = d
                for key in ["w2_pe_rows", "w2_owner_rows", "w2_tree_idx_rows", "w3_inst_rows", "w3_room_edges"]:
                    assert d[key] == ref[key], f"{f}: {key}={d[key]} != ref {ref[key]}"
                assert len(d["w4_queries"]) == len(ref["w4_queries"]), f"{f}: query count mismatch"
                for qi, q in enumerate(d["w4_queries"]):
                    rq = ref["w4_queries"][qi]
                    assert q["name"] == rq["name"]
                    assert q["explain_uses_index"] is True, f"{f} {q['name']}: explain_uses_index=False"
                    assert q["row_count"] == rq["row_count"], f"{f} {q['name']}: rows {q['row_count']} != {rq['row_count']}"
                    assert q["result_sha256"] == rq["result_sha256"], (
                        f"{f} {q['name']}: sha256 {q['result_sha256']} != {rq['result_sha256']}"
                    )
    print(f"[VERIFY OK] {total_files} runs across all arms verified: error_count=0, rows/SHA256/EXPLAIN 100% match.")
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


def summarize_table(title, arms_data, baseline_arm, v21_arm):
    sample_doc = next(iter(arms_data.values()))[0][1]
    metrics = build_metrics(sample_doc)
    print(f"\n=== {title} ===")
    out = {}
    for label, fn in metrics:
        row_stats = {}
        for arm, rows in arms_data.items():
            row_stats[arm] = fmt_stats([fn(d) for _, d in rows])
        before_med = row_stats[baseline_arm]["median"]
        v21_med = row_stats[v21_arm]["median"]
        speedup_vs_before = {
            arm: (before_med / st["median"]) if st["median"] > 0 else 0.0
            for arm, st in row_stats.items()
        }
        ratio_vs_21 = {
            arm: (st["median"] / v21_med) if v21_med > 0 else 0.0
            for arm, st in row_stats.items()
        }
        out[label] = {
            "stats": row_stats,
            "speedup_vs_335_before": speedup_vs_before,
            "ratio_vs_21": ratio_vs_21,
        }
        parts = [f"{label:28s}"]
        for arm, st in row_stats.items():
            if arm == baseline_arm:
                parts.append(f"{arm}={st['median']:7.2f} [{st['min']:.1f}..{st['max']:.1f}]")
            else:
                parts.append(
                    f"{arm}={st['median']:7.2f} [{st['min']:.1f}..{st['max']:.1f}] ({speedup_vs_before[arm]:.2f}x vs 3.3.5-pre, {ratio_vs_21[arm]:.2f}x vs 2.1)"
                )
        print(" | ".join(parts))
    return out


def main():
    bench_root = sys.argv[1]
    pre_dir = os.path.join(bench_root, "results_3way")
    opt_dir = os.path.join(bench_root, "results_rocksdb_opt")

    legacy_arms = {
        "335_rocksdb_before": load_rounds(pre_dir, "disk", "335_rocksdb"),
        "21_rocksdb": load_rounds(opt_dir, "legacy", "21_rocksdb"),
        "335_rocksdb_opt_never": load_rounds(opt_dir, "legacy", "335_rocksdb_opt_never"),
        "335_rocksdb_opt_200ms": load_rounds(opt_dir, "legacy", "335_rocksdb_opt_200ms"),
    }
    batch_arms = {
        "335_rocksdb_before": load_rounds(pre_dir, "disk", "335_rocksdb"),
        "21_rocksdb_batch": load_rounds(opt_dir, "batch", "21_rocksdb_batch"),
        "335_rocksdb_opt_never_batch": load_rounds(opt_dir, "batch", "335_rocksdb_opt_never_batch"),
    }

    verify_all({"legacy": legacy_arms, "batch": batch_arms}, expected_rounds=5)

    s_legacy = summarize_table(
        "主对比 (legacy-upsert 默认口径, N=5 循环轮转)",
        legacy_arms,
        baseline_arm="335_rocksdb_before",
        v21_arm="21_rocksdb",
    )
    s_batch = summarize_table(
        "补充对比 (batch-insert 双臂同口径, N=5 循环轮转)",
        batch_arms,
        baseline_arm="335_rocksdb_before",
        v21_arm="21_rocksdb_batch",
    )

    prof_path = os.path.join(opt_dir, "profile_summary.json")
    profile = {}
    if os.path.exists(prof_path):
        with open(prof_path, "r", encoding="utf-8") as fp:
            profile = json.load(fp)
        print("\n=== Bottleneck Profile ===")
        print(json.dumps(profile, indent=2, ensure_ascii=False))

    out = {
        "legacy": s_legacy,
        "batch": s_batch,
        "profile": profile,
        "ws_roundtrips": {
            "legacy": {k: v[0][1]["ws_roundtrips"] for k, v in legacy_arms.items()},
            "batch": {k: v[0][1]["ws_roundtrips"] for k, v in batch_arms.items()},
        },
    }
    out_path = os.path.join(opt_dir, "summary_rocksdb_opt.json")
    with open(out_path, "w", encoding="utf-8") as fp:
        json.dump(out, fp, indent=2, ensure_ascii=False)
    print(f"\nSaved summary to {out_path}")


if __name__ == "__main__":
    main()
