"""复核 mbd_delivery_sweep 导出的宿主标注和 mbd-live-sweep 的接收结果。"""

from collections import Counter, defaultdict
from pathlib import Path
import argparse
import csv
import json
import re


def read_lines(path):
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            yield json.loads(line)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def write_csv(path, header, rows):
    with path.open("x", encoding="utf-8-sig", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(header)
        for row in rows:
            writer.writerow(
                [
                    "'" + s if s.startswith(("=", "+", "-", "@")) else s
                    for s in map(str, row)
                ]
            )


def collect(raw, replay):
    index = list(read_lines(raw / "index.jsonl"))
    received = list(read_lines(replay / "results.jsonl"))
    statuses = {row["refno"]: row["status"] for row in index}
    require(
        len(index) == len(statuses) == len(received) > 0,
        "候选重复、为空或回放数量不一致",
    )
    require(statuses.keys() == {r["refno"] for r in received}, "回放缺少候选")
    subjects, outcomes = {}, Counter()
    rooms, owners = defaultdict(set), defaultdict(set)
    missing, off = defaultdict(set), defaultdict(list)
    rules = Counter()
    targets = defaultdict(set)
    for row in received:
        ref = row["refno"]
        code = statuses[ref]
        data = json.loads((raw / (ref + ".json")).read_text(encoding="utf-8"))
        expected = (
            "not_annotatable"
            if code == 422
            else ("ok" if data.get("primitives") else "empty")
        )
        require(
            code in (200, 422)
            and row["httpStatus"] == code
            and row["outcome"] == expected,
            f"{ref} 回放异常 {row['outcome']}",
        )
        if code == 422:
            require(data["code"] == "not_annotatable", f"{ref} 错误信封异常")
            outcomes["not_annotatable"] += 1
            continue
        sub, kind = data["subject"]["refno"], data["annotation_type"]
        require(
            data["branch_refno"] == sub
            and row["subject"]["refno"] == sub
            and row["annotationType"] == kind
            and data["meta"].get("source_version"),
            f"{ref} 归属或版本异常",
        )
        ps = data["primitives"]
        require(len(ps) == len({p["id"] for p in ps}), f"{sub} 图元重复")
        require(ps or data["issues"], f"{sub} 未说明空包")
        summary = (kind, expected, len(ps))
        if sub in subjects:
            require(subjects[sub] == summary, f"{ref} 同主体结局冲突")
            continue
        subjects[sub] = summary
        outcomes[expected] += 1
        rules.update(i.get("rule_id") or "unknown" for i in data["issues"])
        if kind not in ("arch", "civil"):
            continue
        for issue in data["issues"]:
            if issue.get("rule_id") == "civil.member_shape_missing":
                missing[issue["object_refno"]].add(sub)
        for item in ps:
            if item.get("function") == "房间号":
                rooms[(kind, item["text"])].add(sub)
            member = item.get("object_refno")
            if member and (":member:" in item["id"] or ":door:" in item["id"]):
                owners[member].add(sub)
                face = re.search(r":xdis:([AB])$", item["id"])
                if face:
                    targets[(sub, member)].add(face[1])
    for record in read_lines(raw / "off-face.jsonl"):
        require(record["subject"] in subjects, "面外记录的主体未回放")
        off[record["member"]].append(record)
    require(bool(off) and bool(rooms), "缺少墙板或房间数据")
    return subjects, outcomes, rooms, owners, off, missing, targets, rules


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("raw", "replay", "out"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    subjects, outcomes, rooms, owners, off, missing, targets, rules = collect(
        args.raw, args.replay
    )
    ambiguous = {key: sorted(ids) for key, ids in rooms.items() if len(ids) > 1}
    require(not ambiguous, f"同专业房间号跨板重复 {ambiguous}")
    boundary = {
        "17496_105776": "17496_105775",
        "17496_117207": "17496_105880",
        "17496_117260": "17496_106258",
    }
    for member, sub in boundary.items():
        require(
            any(
                r["subject"] == sub and r["reason"] == "NoFace"
                for r in off.get(member, [])
            )
            and member not in owners,
            f"{member} 边界判法发生变化",
        )
    for sub, member, faces in [
        ("17496_106765", "17496_156914", "AB"),
        ("17496_106212", "17496_126066", "A"),
        ("24381_1932", "24381_1995", "A"),
    ]:
        require(
            targets[sub, member] == set(faces),
            f"{member} 弧墙定位面为 {targets[sub,member]}",
        )
    args.out.mkdir()
    unmarked = sorted(off.keys() - owners.keys())
    rows = []
    for member in unmarked:
        failed = off[member]
        reasons = sorted({r["reason"] for r in failed})
        owners_in_model = sorted({r["owner"] for r in failed if r.get("owner")})
        checked = sorted({r["subject"] for r in failed})
        rows.append(
            [
                member,
                failed[0]["noun"],
                " ".join(reasons),
                len(checked),
                " ".join(checked),
                " ".join(owners_in_model),
                "待核实边界" if member in boundary else "未命中有效面",
            ]
        )
    write_csv(
        args.out / "unmarked.csv",
        ["构件", "类型", "原因", "检查主体数", "检查主体", "源属主名", "复核状态"],
        rows,
    )
    write_csv(
        args.out / "missing-geometry.csv",
        ["构件", "报告缺形状的主体", "其他出图主体"],
        (
            [key, " ".join(sorted(missing[key])), " ".join(sorted(owners.get(key, [])))]
            for key in sorted(missing)
        ),
    )
    write_csv(
        args.out / "subjects.csv",
        ["主体", "专业", "结果", "图元数"],
        ([k, *subjects[k]] for k in sorted(subjects)),
    )
    counts = Counter((k, o) for k, o, _ in subjects.values())
    report = dict(
        outcomes=outcomes,
        subjects=len(subjects),
        rooms=len(rooms),
        off_face=len(off),
        unmarked=len(rows),
        unmarked_types=Counter(row[1] for row in rows),
        missing_shape=len(missing),
        groups={
            k: dict(ok=counts[k, "ok"], empty=counts[k, "empty"])
            for k in sorted({k for k, _ in counts})
        },
        diagnostics=rules,
    )
    (args.out / "summary.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print({k: v for k, v in report.items() if k not in ("groups", "diagnostics")})


if __name__ == "__main__":
    main()
