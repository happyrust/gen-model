"""离线核对整库复核的摘要与逐行证据，导出主房间差异和待核项。"""
import argparse
import csv
import hashlib
import json
import math
import tempfile
from collections import Counter, defaultdict
from pathlib import Path

from e3d.increment_suite.verify_portable_backend import dbnum_from_refno


SCHEMA_VERSION = 4
MANIFEST_FIELDS = ("run_id", "dbnum", "roots", "mode", "schema_version", "generation",
                   "watermark", "predicate_version", "oracle_version")
CLASSES = {"wrong", "stale_edge", "room_model_failed", "element_model_missing",
           "no_room", "undecidable"}
FAILURES = {"empty_room", "multiple_panel_owners", "topology_missing",
            "topology_mismatch", "orphan_edge", "primary_query_mismatch"}
UNKNOWN = {"protected_edge", "invalid_solid", "missing_panel", "unnumbered_panel", "query_unavailable",
           "source_without_instance", "unaccounted_edge"}
SHADOW = {"shadow_primary", "room_union", "invalid_solid"}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def text(value):
    require(isinstance(value, str) and value.strip(), "标识缺失或为空")
    return value


def count(value):
    require(type(value) is int and 0 <= value < 2**64, f"无效计数 {value!r}")
    return value


def number(value):
    require(type(value) in (int, float) and math.isfinite(value), "数值无效")
    return value


def root_key(root):
    parts = text(root).split("/")
    require(len(parts) == 2 and all(p.isascii() and p.isdecimal() and str(int(p)) == p
                                    for p in parts), f"无效来源根 {root}")
    a, b = map(int, parts)
    require(0 < a < 2**32 and 0 <= b < 2**31, f"无效来源根 {root}")
    return a, b


def ids(values):
    require(isinstance(values, list), "需要标识列表")
    result = set(map(text, values))
    require(len(result) == len(values), "标识列表有重复")
    return result


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"重复的 JSON 字段 {key}")
        result[key] = value
    return result


def rank_key(entry):
    require(isinstance(entry, list) and len(entry) == 5, "排名字段错误")
    room, fraction, corners, distance, name = entry
    require(0 <= number(fraction) <= 1 and count(corners) <= 8 and number(distance) >= 0
            and (name is None or isinstance(name, str)), "排名数值错误")
    return -fraction, -corners, distance, name is not None, name or "", text(room)


def edge_id(value):
    word = text(value).split("_")
    require(len(word) == 2, "无效房间或面板标识")
    return root_key("/".join(word))


def validate_v2(row, pairs):
    direct = row["v2_ranked"]
    require(isinstance(direct, list), "V2 排名缺失")
    seen, rooms = set(), set()
    previous = None
    pending = row["status"] == "unknown"
    for edge in direct:
        require(isinstance(edge, dict) and set(edge) == {"panel", "room", "number", "fraction", "corners", "distance"},
                "V2 排名字段无效")
        room, panel = edge_id(edge["room"]), edge_id(edge["panel"])
        frac = edge["fraction"]
        require(panel not in seen and count(edge["corners"]) <= 8 and number(edge["distance"]) >= 0
                and ((frac is None and pending) or 0 <= number(frac) <= 1), "重复面板或 V2 强度无效")
        seen.add(panel)
        rooms.add(edge["room"])
        order = (1 if frac is None else -frac, -edge["corners"], edge["distance"], text(edge["number"]), room, panel)
        require(previous is None or previous < order, "V2 排名顺序错误")
        previous = order
    expected = {r for r, item in pairs.items() if item["v2_member"]}
    require(expected <= rooms and all(r in expected or (pending and r not in pairs) for r in rooms)
            and row["v2_primary"] == (direct[0]["room"] if direct else None), "V2 主房间、排名与候选不符")


def validate_primary(row, pairs, legacy):
    key = row["element"]
    require(count(row["candidates"]) == len(pairs), f"{key} 候选数量不一致")
    if not legacy or "candidate_rooms" in row:
        require(ids(row["candidate_rooms"]) == pairs.keys(), f"{key} 候选身份不一致")
    pending = row["status"] == "unknown"
    require((pending or row["status"] == "review") and row["provisional"] is pending
            and (pending or not row.get("incomplete_input")),
            f"{key} 待核标志错误")
    require(pending or not any(p["status"] in ("unknown", "fail") or p.get("incomplete_input")
                               for p in pairs.values()), f"{key} 候选待核却给出确定结论")
    ranked = row["ranked"]
    require(isinstance(ranked, list) and ranked == sorted(ranked, key=rank_key), f"{key} 排名错误")
    expected = {room: pair["v3_fraction"] for room, pair in pairs.items()
                if "v3_fraction" in pair and (pair["v3_fraction"] > 0 or pair["contact"])}
    require(len(expected) == len(ranked) and expected == {e[0]: e[1] for e in ranked},
            f"{key} 排名的房间、比例或数量与候选不一致")
    old, best = row["v2_primary"], row["v3_primary"]
    require(best == (ranked[0][0] if ranked else None) and row["changed"] is (old != best),
            f"{key} 主房间或变化标志错误")
    members = {r for r, pair in pairs.items() if pair["v2_member"]}
    if old is None:
        require(not members, f"{key} 存在 V2 成员却没有主房间")
    else:
        require(text(old) in members or (pending and old not in pairs), f"{key} 原主房间不符")


class Evidence:
    def __init__(self, summary):
        self.summary = summary
        self.current = (summary.get("schema_version") == SCHEMA_VERSION and
                        summary.get("oracle_version") == "winding-union-column-v7")
        self.has_replay = summary.get("schema_version") in (3, SCHEMA_VERSION)
        self.replayed, self.replay_summary = {}, None
        self.zones, self.gaps, self.outside, self.no_member = set(), set(), set(), set()
        if self.has_replay:
            require(summary["predicate_version"] == "room-predicate-exact-mesh-v2.2" and
                    (self.current or summary["oracle_version"] == "winding-union-column-v6"), "验收版本不符")
        else:
            require("v2_verdict" not in summary, "旧报告不能签发 V2 验收")
        self.legacy = "schema_version" not in summary
        require(summary["status"] == "completed" and summary.get("error") is None
                and count(summary["processed"]) == count(summary["scanned_roots"])
                == count(summary["roots"]) > 0, "任务未完整执行")
        run_id = text(summary["run_id"])
        require(run_id.isascii() and run_id.isdecimal() and len(run_id) <= 40, "任务编号无效")
        if self.legacy:
            require("findings_sha256" not in summary and "findings_rows" not in summary,
                    "报告缺少格式版本")
        else:
            require(count(summary["schema_version"]) in (2, 3, SCHEMA_VERSION)
                    and summary["mode"] == "manual" and count(summary["dbnum"]) > 0
                    and text(summary["generation"]) and text(summary["predicate_version"])
                    and text(summary["oracle_version"]), "报告版本或范围无效")
        self.digest = hashlib.sha256()
        self.kinds, self.checks, self.reasons = Counter(), Counter(), Counter()
        self.nouns, self.unknown_rooms = Counter(), Counter()
        self.issues = self.unchecked = self.observed_failures = 0
        self.sources, self.elements, self.changes = {}, {}, {}
        self.classes, self.invalid_rooms, self.notes = set(), set(), set()
        self.empty, self.failed, self.failed_elements = set(), set(), set()
        self.roots, self.pairs = {}, defaultdict(dict)
        self.evaluated, self.unmarked, self.complete = set(), set(), set()
        self.without_instances = set()
        self.rows = 0

    def scoped_root(self, root):
        parts = root_key(root)
        if self.has_replay:
            require(dbnum_from_refno(root) == self.summary["dbnum"], f"根或分区不属于本库 {root}")
        return parts

    def source(self, row):
        key = text(row["element"])
        roots = row["source_roots"]
        require(key not in self.sources and ids(roots) and roots == sorted(roots, key=self.scoped_root)
                and row["root"] == roots[0], f"{key} 重复来源、根顺序或记账根错误")
        records, instances = count(row["records"]), count(row["instances"])
        conflict = row["bounds_conflict"]
        require(0 < instances <= records and records >= len(roots) and type(conflict) is bool
                and (not conflict or records > instances)
                and row["status"] == ("unknown" if conflict else "info"), f"{key} 来源统计错误")
        self.sources[key] = row

    def root(self, row):
        root = row["root"]
        self.scoped_root(root)
        elements = row["elements"]
        require(root not in self.roots and isinstance(elements, dict)
                and all(text(key) and count(n) > 0 for key, n in elements.items()), "重复或无效根清单")
        failures = ids(row["failed_elements"])
        require(failures <= elements.keys(), "失败构件不属于本根")
        if failures:
            self.failed.add(root)
            self.failed_elements.update(failures)
        stored = row["stored_checked"]
        require(type(stored) is bool and row["status"] == (
            "info" if stored or root in self.notes else "unknown"), "根检查状态错误")
        for key, n in row["evaluated"].items():
            require(key not in self.evaluated and self.sources[key]["root"] == root and
                    self.sources[key]["instances"] == count(n), f"{key} 本根实际计算实例与来源不符")
            self.evaluated.add(key)
        self.roots[root] = (elements, count(row["excluded_panels"]))

    def candidate(self, row):
        key, room, status = row["element"], text(row["room"]), row["status"]
        require(key not in self.elements and room not in self.pairs[key], f"{key} 重复或乱序候选 {room}")
        require(status in ("agree", "unknown", "review", "fail")
                and type(row["v2_member"]) is bool
                and row["contact"] in (None, "touch_face", "touch_edge", "touch_point"),
                f"{key} 无效候选")
        if "v3_fraction" in row:
            require(0 <= number(row["v3_fraction"]) <= 1, f"{key} 试算比例越界")
        else:
            require(status == "unknown", f"{key} 候选缺少比例")
        if self.has_replay and status in ("agree", "review"):
            lo, hi = map(number, row["interval"])
            value = number(row["v3_fraction"])
            contact = row["contact"] is not None
            require(0 <= lo <= hi <= 1 and abs(lo-value) <= 0.001 and abs(hi-value) <= 0.001
                    and (lo > 0 or hi == 0) and (lo > 0) == (value > 0)
                    and row["v2_member"] == (lo > 0 or contact)
                    and (status == "review") == contact and (not contact or hi == 0),
                    "独立积分、接触或归属不符")
        if status == "unknown":
            self.unknown_rooms[room] += 1
            if not self.legacy:
                text(row["reason"])
        self.pairs[key][room] = row
        self.checks[status] += 1

    def element(self, row):
        kind = row["kind"]
        key = text((row["evidence"] if kind == "pair" else row)["element"])
        root = row["root"]
        self.scoped_root(root)
        if not self.legacy:
            require(key in self.sources and self.sources[key]["root"] == root, f"{key} 来源缺失或根不符")
        if kind in SHADOW and not row.get("incomplete_input"):
            self.unmarked.add(key)
        if kind == "room_union":
            self.candidate(row)
        elif kind in ("shadow_primary", "invalid_solid"):
            require(key not in self.elements, f"{key} 构件结论重复")
            pairs = self.pairs.pop(key, {})
            require(all(pair["root"] == root for pair in pairs.values()), f"{key} 候选根不一致")
            if kind == "invalid_solid":
                require(not pairs and row["status"] == "unknown", f"{key} 无效实体仍有候选")
            else:
                validate_primary(row, pairs, self.legacy)
                if self.summary.get("schema_version") == SCHEMA_VERSION:
                    validate_v2(row, pairs)
                if row["status"] == "review" and row["v2_primary"] is None and row["v3_primary"] is None:
                    self.no_member.add(key)
                if row["changed"]:
                    self.changes[key] = row
                if row["status"] == "review":
                    self.complete.add(key)
            self.elements[key] = root
        elif kind in CLASSES:
            require(key not in self.classes, f"{key} 构件分类重复")
            self.classes.add(key)
        return key

    def accept(self, row):
        self.rows += 1
        kind, status = text(row["kind"]), row.get("status")
        self.kinds[kind] += 1
        if self.rows == 1 and not self.legacy:
            manifest = {k: self.summary[k] for k in MANIFEST_FIELDS}
            require(row == dict(manifest, kind="manifest", status="info"), "明细任务、版本或水位不符")
            return False
        if self.has_replay and kind == "root_replay":
            root = row["root"]
            self.scoped_root(root)
            self.scoped_root(row["zone"])
            self.zones.add(row["zone"])
            elements = row["elements"]
            if status == "unknown":
                gaps = ids(row["unverified_nodes"])
                self.failed.add(root)
                require(row["reason"] == "unexplained_empty_root" and not elements and gaps
                        and len(gaps) <= count(row["nodes"]), "无效的空根待核证据")
                for node in gaps:
                    self.scoped_root(node)
            else:
                require(status == "info" and "unverified_nodes" not in row and "reason" not in row,
                        "根重放状态不符")
            require(root not in self.replayed
                    and count(row["session"]) == self.summary["watermark"]["model_sesno"]
                    and count(row["nodes"]) > 0 and count(row["line_only"]) <= row["nodes"]
                    and isinstance(elements, dict) and all(text(k) and count(n) > 0 for k, n in elements.items())
                    and row["empty"] is (not elements), "根重放凭据错误")
            self.replayed[root] = elements
        elif self.has_replay and kind == "source_replay":
            require(self.replay_summary is None and status == "info" and
                    count(row["session"]) == self.summary["watermark"]["model_sesno"], "源重放会话错误")
            self.replay_summary = row
        elif self.has_replay and kind == "catalogue_gap":
            self.scoped_root(row["zone"])
            key = text(row["element"])
            require(status == "review" and text(row["noun"]) and text(row["detail"])
                    and key not in self.gaps, "目录缺口记录无效")
            self.gaps.add(key)
        elif self.has_replay and kind == "source_explained":
            key, proof = text(row["element"]), row["proof"]
            self.scoped_root(proof["zone"])
            require(status == "info" and key not in self.without_instances and text(row["noun"]) == proof["noun"]
                    and count(proof["session"]) == self.summary["watermark"]["model_sesno"]
                    and proof["basis"] in ("consumed", "non_solid", "line_only", "no_visible_solid")
                    and text(proof["detail"]), "非独立来源记录无效")
            self.without_instances.add(key)
        elif self.has_replay and kind == "source_unverified":
            require(status == "unknown", "未重放来源状态错误")
        elif self.has_replay and kind == "outside_verified":
            key = self.element(row)
            require(status == "info" and row["sub"] == "outside" and row["rooms"] == []
                    and key not in self.classes, "未匹配构件证据无效")
            self.classes.add(key)
            self.outside.add(key)
        elif kind == "root_inventory" and not self.legacy:
            self.root(row)
        elif kind == "instance_sources":
            self.source(row)
        elif kind in ("empty_root", "read_failure"):
            root = row["root"]
            self.scoped_root(root)
            require(root not in self.notes, f"{root} 重复根异常")
            self.notes.add(root)
            self.failed.add(root)
            if kind == "empty_root":
                self.empty.add(root)
            if self.legacy and status is None:
                status = "unknown"
            require(status == "unknown", "根异常状态错误")
        elif kind == "room_model_failed" and "element" not in row:
            room = text(row["room"])
            require(status == "unknown" and room not in self.invalid_rooms, "重复或无效的房间模型错误")
            self.invalid_rooms.add(room)
        elif kind in SHADOW | CLASSES | {"pair", "stored_fields", "primary_query_mismatch"}:
            self.element(row)
            if kind in CLASSES or kind == "primary_query_mismatch":
                expected = "unknown" if kind in ("no_room", "undecidable") else "fail"
                if self.legacy and status is None:
                    status = expected
                require(status == expected, "构件状态错误")
            elif kind in ("pair", "stored_fields"):
                require("status" not in row, "附属明细状态错误")
        elif kind in UNKNOWN:
            require(status == "unknown", f"{kind} 待核证据无效")
            if kind == "protected_edge":
                require(text(row["element"]) in self.sources and text(row["panel"]), "受保护边来源无效")
            if kind == "source_without_instance":
                key = text(row["element"])
                require(key not in self.without_instances, f"{key} 重复无实例来源")
                self.without_instances.add(key)
                self.nouns[text(row["noun"])] += 1
        elif kind in FAILURES:
            require(status == "fail", f"{kind} 差异状态错误")
        else:
            require(kind == "shared_room_number" and status == "review", f"未知或无效明细 {kind}")

        incomplete = row.get("incomplete_input", False)
        require(type(incomplete) is bool and (not incomplete or self.legacy
                or row.get("confidence") == "incomplete"), "输入不全标志错误")
        if status == "fail":
            self.observed_failures += 1
            self.issues += int(not incomplete)
        if status == "unknown" or incomplete:
            self.unchecked += 1
            reason = row.get("reason") or ("incomplete_input" if incomplete else kind)
            if self.legacy and kind == "room_union" and "budget_exceeded" in str(row.get("detail")):
                reason = "budget_exceeded"
            self.reasons[text(reason)] += 1
            return True
        return False

    def finish(self):
        s = self.summary
        require(not self.pairs and self.classes <= self.elements.keys()
                and self.sources.keys() <= self.elements.keys()
                and self.without_instances.isdisjoint(self.elements), "存在没有构件结论的房间对、分类或来源冲突")
        require(all(self.elements[key] == src["root"] for key, src in self.sources.items()),
                "构件与来源根不符")
        require(not self.complete or (not self.invalid_rooms and not self.kinds["missing_panel"]),
                "房间模型不全却给出确定结论")
        shared = sum(len(r["source_roots"]) > 1 for r in self.sources.values())
        provisional = sum(r["provisional"] for r in self.changes.values())
        observed = dict(distinct_elements=len(self.elements), shared_elements=shared,
                        empty_roots=len(self.empty), provisional_changes=provisional,
                        changed_primary=len(self.changes) - provisional,
                        issues=self.issues, unchecked=self.unchecked)
        if self.legacy:
            roots = set(self.elements.values()) | self.notes
            roots.update(r for src in self.sources.values() for r in src["source_roots"])
            require(len(roots) <= s["roots"] and len(self.failed) <= count(s["failed_roots"]) <= s["roots"],
                    "来源根或失败根统计超出范围")
        else:
            require(self.digest.hexdigest() == s["findings_sha256"], "明细 SHA-256 不符")
            require(len(self.roots) == s["roots"] and self.failed <= self.roots.keys()
                    and self.evaluated == self.elements.keys()
                    and self.sources.keys() == self.elements.keys(), "根或来源清单不完整")
            if self.replay_summary:
                proof = self.replay_summary
                require(self.replayed == {k: v[0] for k, v in self.roots.items()}
                        and count(proof["zones"]) >= len(self.zones) and count(proof["nodes"]) >= len(self.roots)
                        and count(proof["roots"]) == len(self.roots) and count(proof["elements"]) == len(self.sources)
                        and count(proof["instances"]) == sum(v["instances"] for v in self.sources.values())
                        and count(proof["catalogue_gaps"]) == len(self.gaps) and self.gaps.isdisjoint(self.elements)
                        and count(proof["without_instances"]) == len(self.without_instances), "源重放清单不符")
            else:
                require(not self.replayed and not self.gaps and not self.kinds["source_explained"], "缺少源重放总账")
            require(self.outside <= self.no_member, "构件未匹配与候选矛盾")
            by_element = defaultdict(dict)
            for root, (elements, excluded) in self.roots.items():
                if not elements and not excluded:
                    require(root in self.replayed or (root in self.notes and (root in self.empty or not self.unmarked)),
                            "空根或读取失败未标记")
                else:
                    require(root not in self.empty, "空根存在记录")
                for key, n in elements.items():
                    by_element[key][root] = n
            require(by_element.keys() == self.elements.keys(), "根清单与构件清单不符")
            for key, roots in by_element.items():
                src = self.sources[key]
                require(roots.keys() == set(src["source_roots"]) and sum(roots.values()) == src["records"]
                        and (not src["bounds_conflict"] or key not in self.unmarked),
                        f"{key} 来源根、记录总数或冲突标志错误")
            require(number(s["root_coverage"]) == (len(self.roots) - len(self.failed)) / len(self.roots),
                    "根覆盖率不符")
            observed.update(findings_rows=self.rows, failed_roots=len(self.failed),
                            observed_failures=self.observed_failures)
            for key, tally in (("evidence_counts", self.kinds), ("union_counts", self.checks),
                               ("reason_counts", self.reasons)):
                require(isinstance(s[key], dict) and {k: count(v) for k, v in s[key].items()} == dict(tally),
                        f"{key} 摘要与证据不符")
        for key, n in observed.items():
            require(count(s[key]) == n, f"{key} 摘要与证据不符")
        watermark = s.get("watermark")
        watermarked = isinstance(watermark, dict) and all(
            type(watermark.get(k)) is int and watermark[k] >= 0
            for k in ("applied_sesno", "model_sesno", "state_revision"))
        complete = not s["failed_roots"] and not self.unchecked and watermarked
        confidence = "complete" if complete else "incomplete"
        verdict = "failed" if self.issues else ("review_required" if complete else "incomplete")
        require(s["verdict"] == verdict and (self.legacy or s["confidence"] == confidence),
                "摘要结论或可信度不符")
        if self.current:
            verified = (complete and not self.observed_failures and not self.issues and not provisional
                        and watermark["model_sesno"] == watermark["applied_sesno"] > 0
                        and watermark.get("model_room_generation") == s["generation"]
                        and self.elements and self.replay_summary and self.kinds["shadow_primary"] == len(self.elements)
                        and self.kinds["room_union"] and not self.kinds["pair"] and not self.kinds["stored_fields"])
            expected = "failed" if self.issues else ("passed" if verified else "incomplete")
            require(s["v2_verdict"] == expected, "V2 验收结论不符")
            require(not verified or self.outside == self.no_member == self.classes, "未匹配构件清单不全")
            observed.update(v2_verdict=expected)
        old_report = self.legacy or (self.has_replay and not self.current)
        return dict(observed, run_id=s["run_id"], verdict=verdict, schema_version=s.get("schema_version"),
                    legacy_read_only=old_report, confidence="legacy_read_only" if old_report else confidence,
                    findings_rows=self.rows, findings_sha256=self.digest.hexdigest(),
                    observed_failures=self.observed_failures, reason_counts=self.reasons,
                    unknown_by_room=dict(self.unknown_rooms.most_common()), evidence=self.kinds,
                    room_union=self.checks, source_without_instance=self.nouns)

    def export(self, folder):
        causes = Counter()
        with (folder / "primary_changes.csv").open("w", encoding="utf-8-sig", newline="") as stream:
            writer = csv.writer(stream)
            writer.writerow(["构件", "来源根", "原主房间", "试算主房间", "试算比例", "状态", "核查重点", "证据格式"])
            for key, row in sorted(self.changes.items()):
                roots = self.sources.get(key, {}).get("source_roots", [row["root"]])
                ranked = row["ranked"]
                fraction = ranked[0][1] if ranked else ""
                if row["v2_primary"] in self.invalid_rooms:
                    cause = "原房间网格无效"
                elif len(ranked) > 1 and abs(ranked[0][1] - ranked[1][1]) <= 1e-9:
                    cause = "前两名比例相同或接近"
                else:
                    cause = "核对候选及实体交叠"
                causes[cause] += 1
                writer.writerow([safe_cell(key), safe_cell(" ".join(roots)), safe_cell(row["v2_primary"]), safe_cell(row["v3_primary"]),
                                 fraction, "无法验证" if row["provisional"] else "待复查", cause,
                                 "旧格式，仅供查阅" if not self.current else "v" + str(self.summary["schema_version"])])
        return causes


GAP_ACTIONS = {
    "catalogue_gap": ("源目录引用不完整，未产生独立实体", "核对源目录和绑定会话"),
    "source_unverified": ("未确认源模型重放结果", "核对源文件及会话"),
    "root_replay": ("空根存在未解释的节点", "按 unverified_nodes 核对该根的源节点及面板登记"),
    "missing_panel": ("房间没有可用的面板几何，旧边受保护", "检查原面板闭合及预热日志"),
    "room_model_failed": ("房间实体不可验证", "核对拓扑、绕序和闭壳"),
    "invalid_solid": ("构件不能参加整件排名", "检查构件网格、变换与并集"),
    "empty_root": ("根未计入有效覆盖", "核实是否应生成独立实例"),
    "source_without_instance": ("源树候选无独立实例", "按类型复查负体、辅助节点或漏建"),
    "shared_room_number": ("同号房间按标识分开排名", "核对房间标识及登记关系"),
    "read_failure": ("无法确认输入范围", "重新读取同水位数据"),
    "room_union": ("候选交叠未确认", "复算候选几何和接触类型"),
    "protected_edge": ("旧归属仍在保护集", "恢复面板后重算并复验"),
    "unnumbered_panel": ("未参与有号房间计算", "核实命名规则"),
}


def gap_row(row, line):
    kind = row["kind"]
    if kind not in GAP_ACTIONS or (kind in ("room_union", "root_replay") and row.get("status") != "unknown"):
        return None
    impact, action = GAP_ACTIONS[kind]
    root = row.get("root") if row.get("element") or kind in ("empty_root", "read_failure") else None
    return [line, kind, root, row.get("element"), row.get("noun"),
            row.get("panel"), row.get("room") or " ".join(row.get("rooms", [])),
            row.get("room_num"), row.get("reason") or row.get("detail"), impact, action]


def safe_cell(value):
    # 标识、名字与远端错误文案在表格中只能作文本。
    if isinstance(value, str) and value.lstrip().startswith(("=", "-", "+", "@")):
        return "'" + value
    return value


def review(folder: Path):
    """只读原件。校验全部成功后才发布派生文件，校验与导出共用同一份字节流。"""
    try:
        summary = json.loads((folder / "summary.json").read_bytes(), object_pairs_hook=unique_object)
        evidence = Evidence(summary)
        with tempfile.TemporaryDirectory(dir=folder) as stage:
            temp = Path(stage)
            with (folder / "findings.jsonl").open("rb") as lines, (temp / "unverified.jsonl").open("wb") as out, (
                temp / "input_gaps.csv"
            ).open("w", encoding="utf-8-sig", newline="") as gaps:
                writer = csv.writer(gaps)
                writer.writerow(["明细行", "类型", "根", "构件", "节点类型", "面板", "房间", "房号", "原因", "影响", "复查建议"])
                for index, line in enumerate(lines, 1):
                    require(evidence.legacy or line.endswith(b"\n"), "明细被截断")
                    evidence.digest.update(line)
                    row = json.loads(line, object_pairs_hook=unique_object)
                    if evidence.accept(row):
                        out.write(line)
                    gap = gap_row(row, index)
                    if gap is not None:
                        writer.writerow(map(safe_cell, gap))
            result = evidence.finish()
            result["focus"] = evidence.export(temp)
            (temp / "review.json").write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n",
                                              encoding="utf-8")
            for name in ("primary_changes.csv", "unverified.jsonl", "input_gaps.csv", "review.json"):
                (temp / name).replace(folder / name)
            return result
    except (TypeError, KeyError, IndexError, AttributeError, OverflowError) as exc:
        raise ValueError(f"报告字段缺失或类型错误 {exc}") from exc


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    try:
        print(json.dumps(review(parser.parse_args().folder), ensure_ascii=False))
    except (ValueError, OSError) as error:
        parser.error(str(error))
