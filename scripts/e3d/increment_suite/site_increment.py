"""Read-only reconciliation of saved SITE operations with native verification evidence."""
from collections import Counter
import hashlib
from http.client import HTTPConnection, HTTPException
import json
import math
from pathlib import Path
import re
import struct
import subprocess

from preflight import plain
from site_evidence import copy_shape, length, tree, verify_rvm
from site_inventory import PREFIX, Rejected, Site, db_of, ref, require
from site_runner import load_json

RULES = "rvm-increment-v1"


def sha(path):
    plain(path)
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def key(value):
    require(isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value), "无效证据摘要")
    return value


def sealed(folder, digest, prefix="", suffix=".json"):
    path = folder / (prefix + key(digest) + suffix)
    plain(path)
    data = path.read_bytes()
    require(hashlib.sha256(data).hexdigest() == digest, "证据摘要不一致")
    return json.loads(data)


def index_digest(path, session):
    """Match the DESI index at the saved session even after login-only appends."""
    plain(path)
    with path.open("rb") as stream:
        def page(n):
            stream.seek(n * 2048)
            data = stream.read(2048)
            require(len(data) == 2048, "设计库历史页不完整")
            return data

        pg = struct.unpack_from(">I", page(0), 40)[0]
        seen = set()
        while pg not in (0, 0xFFFFFFFF) and pg not in seen:
            seen.add(pg)
            words = struct.unpack_from(">8I", page(pg))
            if words[3] == session:
                require(words[6] == 1 and words[7] not in (0, 0xFFFFFFFF), "历史索引不在单文件库中")
                return hashlib.sha256(page(words[7])).hexdigest()
            if words[3] < session:
                break
            pg = words[1]
    raise Rejected("找不到对应的 Design 历史会话")


def recorded(design, label):
    require(isinstance(label, str) and re.fullmatch(r"SC-[0-9a-f]{16}", label), "回执编号无效")
    paths = list(design.artifacts.glob("*-" + label))
    require(len(paths) == 1, "缺少唯一的本机回执")
    path = paths[0] / "result.json"
    plain(path)
    result = load_json(path)
    require(result["label"] == label and result["verdict"] == "pass" and not result["dry_run"]
            and result["target_mode"] == "host" and result["copy"] == design.target
            and Path(result["root"]) == design.project.parent and result["project"] == design.t["project_code"]
            and result["mdb"] == design.t["mdb"] and len(result["steps"]) == 1, "回执项目、MDB 或执行状态不符")
    row = result["steps"][0]
    require(row["verdict"] == "pass" and Path(row["opened_project"]) == design.project
            and row["done_marker"] and not row["error_lines"] and not row["timed_out"]
            and row["exit"] == 0 and not row["killed_leftover"], "该操作未完整结束")
    return path.parent, row


def snapshot(design, info, site):
    folder, row = recorded(design, info["receipt"])
    path = folder / "01-export.rvm"
    index = path.with_suffix(".snapshot.json")
    require(row["kind"] == "export" and row["element"] == "=" + site.ref
            and Path(row["rvm"]) == path and Path(row["snapshot"]["file"]) == index
            and row["sesno_after"].get(str(site.db)) == info["session"]
            and sha(path) == key(info["sha256"]), "导出回执与原始 RVM 不符")
    plain(index)
    if "snapshot_sha256" in info:
        require(sha(index) == key(info["snapshot_sha256"]), "快照索引已变化")
    else:
        # Legacy receipts have no index digest. Regenerate from the hashed RVM in
        # a private temporary directory, never trust a replacement index.
        import tempfile
        att = path.with_suffix(".att")
        plain(att)
        with tempfile.TemporaryDirectory(dir=design.artifacts) as tmp:
            dest = Path(tmp) / "verify.snapshot.json"
            cmd = [design.settings["rvm_verify_exe"], "import", "--rvm", str(path), "--att", str(att),
                   "--dbnum", str(site.db), "--root-refno", site.ref, "--scope", "narrow", "--out", str(dest)]
            run = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL, timeout=120)
            require(run.returncode == 0 and dest.is_file(), "历史快照无法从 RVM 重建")
            require(tree(load_json(dest), site) == tree(load_json(index), site), "历史快照不匹配")
    data = tree(load_json(index), site, path, info["sha256"])
    require(len(data) == info["objects"] and sum(len(e["geo"]) for e in data.values()) == info["geometry"],
            "导出对象数或几何数量不符")
    return data


def read_local(port, query, *, catalog=False):
    require(type(port) is int and 0 < port <= 65535, "本机校核端口无效")
    connection = HTTPConnection("127.0.0.1", port, timeout=12)
    try:
        connection.request("GET", ("/api/v1" if catalog else "/api/v1/increment-verifications") + query)
        response = connection.getresponse()
        require(response.status == 200, "本机增量服务暂不可用")
        return json.loads(response.read())
    finally:
        connection.close()


def service_state(design):
    """Public, path-free description of this project's local verification route."""
    config = design.t.get("verification")
    if not config:
        return dict(mode="design", dbs=[], note="仅核对 Design 和 RVM，尚未关联增量服务")
    if "port" not in config:
        return dict(mode="reports", dbs=[], note="从本机报告目录核对已完成的增量批次")
    try:
        settings = read_local(config["port"], "/settings")
        require(settings["project"] == design.t["project_name"] and settings["mdb"] == design.t["mdb"]
                and settings["rules"] == RULES, "增量服务的项目、MDB 或规则版本不匹配")
        policy = settings["rvm_increment_verify"]
        require(settings["durable"] and settings["rvm_verify"] and settings["data_face"] == "ingest"
                and not settings["preflight"], "实时监控环境预检未通过")
        require(policy["enabled"], "该项目未开启增量校核")
        listing = read_local(config["port"], "/dbnums", catalog=True)
        found = {}
        for row in listing["dbnums"]:
            n = row["dbnum"]
            if n not in policy["dbnums"] or str(n) not in design.t["dbs"]:
                continue
            require(n not in found, "服务返回重复库号")
            path = design.project / design.t["dbs"][str(n)]
            found[n] = (row["db_type"] == "DESI" and not row["not_in_project"] and not row["excluded"]
                        and row["initialized"] and Path(row["file_path"]) == path)
        dbs = sorted(k for k, matched in found.items() if matched)
        require(dbs, "增量服务未启用同一工作副本中的已初始化 Design 库")
        return dict(mode="live", dbs=dbs, revision=policy["revision"],
                    note="已连接实时校核，范围为 " + "、".join("DB " + str(n) for n in dbs))
    except Rejected as exc:
        return dict(mode="unavailable", dbs=[], note=str(exc))
    except (KeyError, TypeError, ValueError, OSError, HTTPException):
        return dict(mode="unavailable", dbs=[], note="本机增量服务不可用或未提供可核对的库清单")


def business_session(design, case):
    """One SAVEWORK must have exactly one non-login session in its receipt."""
    db, start, end = case["db"], case["from_session"], case["to_session"]
    require(all(type(n) is int for n in (db, start, end)) and 0 < start < end and db > 0,
            "操作库号或会话不合法")
    changes = []
    for n in range(start + 1, end + 1):
        if not login_only(design, db, n - 1, n):
            changes.append(n)
            require(len(changes) == 1, "同次保存含多次业务变更，不能单独验收")
    require(changes, "保存回执只包含登录记录，缺少业务变更")
    return changes[0]


def find_report(config, case, business):
    """A batch covers the interval (base, end], not the base itself."""
    db = case["db"]
    require(case["from_session"] < business <= case["to_session"], "业务会话超出保存范围")

    def covers(job):
        return job["dbnum"] == db and job["start_sesno"] < business <= job["end_sesno"]

    if "port" in config:
        port = config["port"]
        listing = read_local(port, f"?dbnum={db}&sesno={business}&limit=200")
        require(listing["total"] == len(listing["items"]), "候选批次不完整")
        jobs = [j for j in listing["items"] if covers(j)]
        if not jobs:
            return None
        require(len(jobs) == 1, "同一操作有多个增量批次，无法唯一匹配")
        job = jobs[0]
        if job["status"] in ("running", "pending", "capturing"):
            return None
        require(job["status"] in ("passed", "different", "incomplete"), "增量批次未完成有效核对")
        report = read_local(port, "/" + key(job["job_key"]) + "/report")
        require(report["job"] == job, "读取时批次已改变，请刷新")
        return report
    directory = Path(config["reports_dir"])
    require(directory.is_absolute() and directory.is_dir(), "请选择本机报告目录")
    plain(directory)
    selected = None
    for file in directory.glob(f"review-{db}-*.json"):
        match = re.fullmatch(rf"review-{db}-([0-9]+)\.json", file.name)
        if not match or int(match[1]) < business:
            continue
        plain(file)
        report = load_json(file)
        job = report["job"]
        require(job["dbnum"] == db and job["end_sesno"] == int(match[1]), "报告文件与批次标识不符")
        if covers(job):
            require(selected is None, "同一操作有多个增量批次，无法唯一匹配")
            selected = report
    return selected


def validate_batch(batch, case, target, index, business):
    job, manifest = batch["job"], batch["manifest"]
    db, end = case["db"], job["end_sesno"]
    require(case["from_session"] < business <= case["to_session"]
            and job["dbnum"] == db and 0 < job["start_sesno"] < business <= end
            and manifest["project"] == target["project_name"] and manifest["mdb"] == target["mdb"]
            and manifest["base"] == job["start_sesno"] and not manifest["model_only"]
            and business in manifest["sessions"] and manifest["sessions"][-1] == end
            and manifest["sessions"] == sorted(set(manifest["sessions"]))
            and all(job["start_sesno"] < n <= end for n in manifest["sessions"])
            and not manifest["cross_db"] and manifest["rules"] == RULES
            and key(manifest["index_root_sha256"]) == index, "批次项目、库、会话或历史索引不一致")
    policy = manifest["policy"]
    require(policy["enabled"] and db in policy["dbnums"] and policy["revision"] == job["revision"]
            and job["attempt"] == batch["attempt"] and batch["attempt"] > 0, "校核未开启或重验轮次不符")
    attempts = [a for a in batch["attempts"] if a["attempt"] == batch["attempt"]]
    require(len(attempts) == 1 and attempts[0]["status"] == job["status"] == batch["summary"]["verdict"]
            and job["status"] in ("passed", "different", "incomplete")
            and attempts[0]["summary"] == job["summary"] == batch["summary"], "重验状态或摘要不符")
    return key(attempts[0]["report_hash"])


def read_proof(folder, batch, report_hash):
    manifest, summary = batch["manifest"], batch["summary"]
    report = sealed(folder, report_hash, "report-")
    require(report["rules"] == RULES and report["source_sha256"] == key(manifest["source_sha256"])
            and report["evidence_sha256"] == key(batch["job"]["evidence_hash"])
            and all(summary[f] == report[f] for f in ("source_sha256", "evidence_sha256", "truth_sha256",
                    "geometry", "storage", "attributes", "att_sha256", "rules", "objects", "verified_objects"))
            and summary.get("rebuild") == report.get("rebuild")
            and summary.get("rebuild_sha256", "") == report.get("rebuild_sha256", ""), "报告与冻结证据不符")
    ev = sealed(folder, report["evidence_sha256"])
    truth = sealed(folder, report["truth_sha256"], "truth-")
    require(truth["source"] == report["source_sha256"] and truth["rvm"] == report["rvm_sha256"]
            and hashlib.sha256(truth["att"].encode()).hexdigest() == key(report["att_sha256"])
            and sha(folder / (report["att_sha256"] + ".att")) == report["att_sha256"], "TTY 对照版本不符")
    for digest in truth["rvm"].values():
        require(sha(folder / (key(digest) + ".rvm")) == digest, "原始 TTY 几何已变化")
    for name, digest in ev["mesh_sha256"].items():
        require(re.fullmatch("[a-zA-Z0-9_-]+", name) and
                sha(folder / "meshes" / (name + ".mesh")) == key(digest), "落库网格摘要不符")
    rebuilt = None
    if report.get("rebuild_sha256"):
        rebuilt = sealed(folder, report["rebuild_sha256"], "rebuild-")
        require(rebuilt["job_key"] == batch["job"]["job_key"] and rebuilt["rules"] == RULES
                and rebuilt["generator"] == manifest["generator"]
                and rebuilt["source_sha256"] == report["source_sha256"]
                and rebuilt["truth_sha256"] == report["truth_sha256"], "重算与当前轮次不符")
    # Older frozen inventories included a library bookkeeping root. Require the
    # current native report and the original object to agree on its exclusion.
    for rid in report.get("excluded_metadata_roots", []):
        e, st = ev["elements"][rid], ev["stored"][rid]
        require(rid in ev["roots"] and e["noun"] == "MNUM" and e["old_noun"] in (None, "MNUM")
                and not e["owner"] and not e["members"] and not st["owners"] and not st["children"]
                and not st["residual"] and rid not in ev["unreadable_roots"]
                and all(rid not in manifest[k] for k in ("targets", "roots", "removed_roots"))
                and all(rid not in (i["root"], i["refno"]) for i in ev["instances"]),
                "元数据排除条件不符")
        ev["roots"].remove(rid)
    return ev, truth, report, rebuilt


def close_vector(a, b, size, mm):
    return (len(a) == len(b) == size and all(math.isfinite(x) and math.isfinite(y)
            and abs(x-y) <= mm for x, y in zip(a, b)))


def same_instance(a, b, tolerance, degrees):
    if not (close_vector(a["translation"], b["translation"], 3, tolerance)
            and close_vector(a["bounds"], b["bounds"], 6, tolerance)):
        return False
    x, y = a["rotation"], b["rotation"]
    if not all(len(q) == 4 and abs(math.hypot(*q)-1) < 0.001 for q in (x, y)):
        return False
    dot = abs(sum(u*v for u, v in zip(x, y))) / (math.hypot(*x) * math.hypot(*y))
    if math.degrees(2 * math.acos(min(1, dot))) > degrees:
        return False
    if not a["meshes"] or len(a["meshes"]) != len(b["meshes"]):
        return False
    for (name, m), (other, n) in zip(sorted(a["meshes"]), sorted(b["meshes"])):
        if (name != other or len(m) != 16 or len(n) != 16
                or not close_vector(m[12:15], n[12:15], 3, tolerance)
                or not all(math.isfinite(u) and math.isfinite(v) and
                           math.isclose(u, v, rel_tol=1e-6, abs_tol=1e-6)
                           for u, v in zip(m[:12]+m[15:], n[:12]+n[15:]))):
            return False
    return True


def classified_attributes(ev, truth, report, summary):
    """Non-value checks must refer to the same live objects and be counted separately."""
    result = {}
    for category in ("not_applicable", "reserved_slots"):
        rows = report.get(category, {})
        require(isinstance(rows, dict), "属性分类明细格式无效")
        count = 0
        for rid, names in rows.items():
            element = ev["elements"].get(rid)
            obj = truth["objects"].get(rid)
            stored = ev["stored"].get(rid)
            require(element and not element["deleted"] and obj and not obj["missing"]
                    and element["noun"] == obj["noun"] and stored, "属性分类缺少同版对象")
            require(isinstance(names, list) and names and all(isinstance(k, str) for k in names)
                    and len(set(names)) == len(names), "属性分类为空或重复")
            for name in names:
                fields = element.get("fields", {})
                require(name not in obj.get("values", {}), "属性分类与 Design 读值冲突")
                if category == "not_applicable":
                    lists = obj.get("lists") or {}
                    definition = ev.get("allp_only", {}).get(rid, {}).get(name)
                    require(definition and ev.get("uda_defs", {}).get(definition) == name
                            and definition in ev.get("uda_schema", {})
                            and name in obj.get("rejected_udas", [])
                            and name in obj.get("unavailable", {})
                            and name not in lists.get("attlist", [name])
                            and name not in lists.get("udalis", [name])
                            and name not in lists.get("exact", {name: None})
                            and not stored["residual"]
                            and re.fullmatch(r":[A-Z0-9_.-]{1,127}", name)
                            and name in ev.get("uda_names", {}).get(element["noun"], [])
                            and name not in ev.get("ambiguous_udas", {}).get(rid, [])
                            and name not in stored["udas"]
                            and fields.get(name, {}).get("origin") in ("unset", "uda-default"),
                            "不适用 UDA 与字典、查询或存值冲突")
                else:
                    slot = fields.get(name, {})
                    require(name == "UNUSED" and rid in ev.get("empty_unused", [])
                            and slot.get("origin") == "stored" and slot.get("kind") == "ref"
                            and slot.get("value") in ("0/0", "=0/0"), "保留槽与物理属性不符")
            count += len(names)
        if summary is not None:
            total = summary.get(category, 0)  # Older reports have neither counts nor detail.
            require(type(total) is int and total == count, "属性分类明细与摘要不一致")
        result[category] = rows
    return result


def check_scope(case, left, right, ev, truth, report, rebuilt, policy, *, summary=None):
    """Derive the expected subtree from Design, never from the increment's changed list."""
    op, member = case["op"], case["member"]
    target = case["created"] or member
    root = member
    while root in left and left[root]["kind"] not in ("EQUI", "EQUIPMENT"):
        root = left[root]["parent"]
    require(root in left and root in right, "无法由 Design 确定唯一的设备根，本场景未覆盖")
    require(root in ev["roots"] and root in truth["rvm"], "增量批次未覆盖应核设备根")
    require(ev["roots"] == [root] and not ev["gaps"] and not ev["unreadable_roots"] and not truth["gaps"],
            "存在其他生成根或范围缺证，需单独复核")
    scope = {root}
    for rid, obj in right.items():
        if obj["parent"] in scope:
            scope.add(rid)
    expected = {rid for rid in scope if right[rid]["geo"]}
    require(expected and target in ev["changes"], "操作目标或独立几何清单缺失")
    errors, gaps = [], []
    def diff(text):
        if text not in errors:
            errors.append(text)
    tolerance = policy["position_mm"]
    require(all(math.isfinite(v) and v >= 0 for v in (tolerance, policy["angle_deg"], policy["number"])),
            "比较容差无效")
    for rid in sorted(scope):
        e = ev["elements"].get(rid)
        s = ev["stored"].get(rid)
        parent = right[rid]["parent"]
        if not e or not s or not s["pe"] or not s["row"]:
            gaps.append("缺少对象或持久行 " + rid)
            continue
        if (e["deleted"] or s["pe"]["deleted"] or e["owner"] != parent or s["owners"] != [parent]
                or s["pe"]["dbnum"] != case["db"] or s["pe"]["noun"] != e["noun"]
                or ev["root_of"].get(rid) != root or s["residual"]):
            diff("对象类型、归属或残留异常 " + rid)
        # Design exports long noun names for some primitives. Only apply known
        # aliases, without guessing from the first four letters of a custom type.
        kind = right[rid]["kind"]
        expected_kind = {"EQUIPMENT": "EQUI", "CYLINDER": "CYLI"}.get(kind, kind)
        if expected_kind in ("EQUI", "BOX", "CONE", "CYLI") and e["noun"] != expected_kind:
            diff("增量类型与 Design RVM 不符 " + rid)
        if (rid not in truth["objects"] or truth["objects"][rid]["missing"]
                or not truth["objects"][rid].get("noun")):
            gaps.append("缺少同版 TTY 身份 " + rid)
        elif truth["objects"][rid]["noun"] != e["noun"]:
            diff("增量类型与同版 TTY 不符 " + rid)
    stored = ev["stored"].get(target)
    if op == "remove":
        if not (ev["delete_witnesses"].get(member) == left[member]["parent"]
                and member in truth["deletions"] and ev["elements"].get(member, {}).get("deleted")):
            gaps.append("缺少同版删除见证 " + member)
        if not stored:
            gaps.append("没有删除后的持久记录证据 " + member)
        elif ((stored["pe"] and not stored["pe"]["deleted"]) or stored["row"] is not None
              or any(stored[k] for k in ("owners", "children", "residual", "udas"))
              or any(member in s["children"] for s in ev["stored"].values())):
            diff("删除后仍有索引或属性残留 " + member)
    if op in ("resize", "add") and stored and stored["row"]:
        dims = {"XLEN": length(case["current"])} if op == "resize" else {"XLEN": 700, "YLEN": 800, "ZLEN": 900}
        for field, value in dims.items():
            actual = stored["row"].get(field)
            if not isinstance(actual, (int, float)) or not math.isfinite(actual) or abs(actual-value) > policy["number"]:
                diff(f"{target} {field} 未按操作更新")
    def collect(proof, label):
        result = {}
        for item in proof["instances"]:
            rid = ref(item["refno"])
            if item["tube"] is not None or item["root"] != root:
                gaps.append(label + "包含范围外实例 " + rid)
                continue
            if rid in result:
                diff(label + "存在重复实例 " + rid)
            result[rid] = item
            if not item["meshes"] or any(k not in proof["mesh_sha256"] for k, _ in item["meshes"]):
                gaps.append(label + "缺少网格 " + rid)
        for rid in sorted(expected - result.keys()):
            diff(label + "漏件 " + rid)
        for rid in sorted(result.keys() - expected):
            diff(label + ("删除残留 " if rid in left and rid not in right else "多余实例 ") + rid)
        for rid in sorted(expected & result.keys()):
            if not close_vector(result[rid]["translation"], right[rid]["pos"], 3, tolerance):
                diff(label + ("误改对照对象 " if left.get(rid) == right[rid] else "世界坐标不符 ") + rid)
        return result

    actual = collect(ev, "增量")
    classified = classified_attributes(ev, truth, report, summary)
    if summary is not None:
        if summary["verdict"] == "different":
            diff("服务报告存在已证实差异")
        elif summary["verdict"] != "passed":
            gaps.append("服务报告未通过")
    if ("objects" in report and (not report["objects"] or report.get("verified_objects") != report["objects"])):
        gaps.append("服务报告未核实全部对象")
    if ev.get("attribute_gaps"):
        gaps.append("冻结证据含未核实属性")
    for category in ("geometry", "storage", "attributes"):
        counts = report[category]
        require(all(type(counts[k]) is int and counts[k] >= 0 for k in ("checked", "different", "unavailable")),
                "检查计数无效")
        if counts["different"]:
            diff({"geometry": "几何", "storage": "落库", "attributes": "属性"}[category] + "存在已证实差异")
        if not counts["checked"] or counts["unavailable"]:
            gaps.append("检查项不完整 " + category)
    if report["geometry"]["checked"] < 4 * len(expected):
        gaps.append("逐对象几何检查不足")
    attribute_gaps = Counter()
    for finding in report["findings"]:
        if finding["gap"] and finding["category"] == "attributes":
            attribute_gaps[(finding["field"], finding.get("reason") or "未提供原因")] += 1
        if not finding["gap"]:
            diff(finding["refno"] + " " + finding["field"] + " 差异")
        else:
            gaps.append(finding["refno"] + " " + finding["field"] + " 缺证")

    if sum(attribute_gaps.values()) != report["attributes"]["unavailable"]:
        gaps.append("属性缺证明细与报告计数不一致")
    if rebuilt is not None:
        require(rebuilt["roots"] == [root], "重算范围不一致")
        # Old geometry-only snapshots cannot prove independent attribute coverage.
        attrs = rebuilt.get("attributes") or {}
        if rebuilt.get("verdict") == "different" or attrs.get("different"):
            diff("同版重算存在已证实差异")
        if (rebuilt.get("verdict") != "passed" or not attrs.get("checked")
                or not all(type(attrs.get(k)) is int and attrs[k] >= 0
                           for k in ("checked", "different", "unavailable"))
                or attrs.get("unavailable") or attrs.get("checked") != report["attributes"]["checked"]
                or rebuilt.get("objects") != report.get("objects", len(ev["elements"]))
                or rebuilt.get("verified_objects") != rebuilt.get("objects")
                or any(rebuilt.get(k) != classified[k] for k in classified)):
            gaps.append("重算属性、分类或对象覆盖不完整")
        counts = rebuilt["geometry"]
        if rebuilt["gaps"] or rebuilt["unreadable_roots"] or counts["unavailable"] or counts["checked"] < 4*len(expected):
            gaps.append("重算检查不完整")
        if counts["different"]:
            diff("同版重算与 Design 存在差异")
        independent = collect(rebuilt, "重算")
        for rid in sorted(actual.keys() & independent.keys()):
            if not same_instance(actual[rid], independent[rid], tolerance, policy["angle_deg"]):
                diff("增量与重算变换或网格不一致 " + rid)
        if ev["mesh_sha256"] != rebuilt["mesh_sha256"]:
            diff("增量与重算网格内容不一致")
    return dict(status="different" if errors else "incomplete" if gaps else
                "reconciled" if rebuilt is not None else "two_way",
                root=root, expected=len(expected), instances=len(actual), rebuilt=rebuilt is not None,
                errors=errors, gaps=list(dict.fromkeys(gaps)), geometry=report["geometry"],
                storage=report["storage"], attributes=report["attributes"], **classified,
                attribute_gaps=[dict(field=field, reason=reason, count=count)
                                for (field, reason), count in attribute_gaps.most_common()])


def login_only(design, db, start, end):
    """Allow different session numbers only when every intervening edit is login metadata."""
    require(type(start) is int and type(end) is int and 0 < start <= end, "Design 会话先后顺序错误")
    if start == end:
        return True
    path = design.project / design.t["dbs"][str(db)]
    plain(path)
    cmd = [design.settings["fixture_exe"], "login-only", "--source", str(path),
           "--from", str(start), "--to", str(end)]
    run = subprocess.run(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, timeout=120,
                         creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    require(run.returncode == 0, "无法复核追加会话，请检查 db_session_fixture 是否包含 login-only")
    result = json.loads(run.stdout)
    require(result.get("from") == start and result.get("to") == end and type(result.get("login_only")) is bool,
            "登录检查回执与指定会话不符")
    return result["login_only"]


def require_login_gap(design, db, start, end):
    require(login_only(design, db, start, end), "操作与导出之间存在其他业务变更，不能使用该版本")


def verify_batch_edges(design, case, job, business):
    # The entire batch outside the single measured save must be bookkeeping.
    require_login_gap(design, case["db"], job["start_sesno"], business - 1)
    require_login_gap(design, case["db"], business, job["end_sesno"])


def write_receipt(design, event, clone, parent=None):
    folder, row = recorded(design, event["receipt"])
    op = event.get("op", "clone")
    db = str(clone.db)
    require(op in ("clone", "move", "resize", "add", "remove") and
            row["kind"] == "write" and row["spec"] == f"portable/site_{op}.mac@{db}"
            and list(map(str, row["dbs"])) == [db], "保存回执的库号或动作不符")
    macro, log = Path(row["macro"]), Path(row["log"])
    require(macro == folder / f"01-site_{op}.mac" and log == macro.with_suffix(".log"),
            "保存回执的文件不符")
    plain(macro)
    plain(log)
    text = macro.read_text(encoding="utf-8-sig")
    lines = log.read_text(encoding="utf-8-sig")
    require(lines.splitlines().count("ISC-" + ("COPY" if op == "clone" else op.upper()) + "-DONE") == 1,
            "保存回执缺少唯一的完成标记")
    if op == "clone":
        require(re.findall(r"(?mi)^\s*COPY =([0-9]+/[0-9]+)\s*$", text) == [event["source"]],
                "复制脚本的源 SITE 不符")
        require(row["refs"].get(clone.name) == clone.ref and
                re.findall(r"^ISC-NEW-SITE\nRef +=?([0-9]+/[0-9]+)\nName +(.+)$", lines, re.M) ==
                [(clone.ref, clone.name)], "复制回执的副本身份不符")
    else:
        require(f"!site = object DBREF('={clone.ref}')" in text and
                f"!site.NAME EQ '{clone.name}'" in text and
                f"!site.REFNO.STRING() NEQ '={event['source']}'" in text and
                f"!item.REFNO.STRING() EQ '={event['member']}'" in text and
                f"!item.OWNER.REFNO.STRING() EQ '={parent}'" in text, "保存脚本不属于该副本或 Owner")
        require(row["sesno_before"][db] == event["from_session"] and row["sesno_after"][db] == event["to_session"]
                and re.findall(r"^ISC-BEFORE\nRef +=?([0-9]+/[0-9]+)$", lines, re.M) == [event["member"]]
                and (row["refs"].get(clone.name + "-NEW") == event["created"] if op == "add"
                     else event["created"] is None), "保存回执的版本或操作对象错误")
    return row


def check_interleaved(design, history, previous, before, case):
    """Account for other confirmed copies or operations in the same Design DB."""
    db, cursor = case["db"], previous["exported"]["session"]
    begin = history.index(previous) + 1
    for i in range(begin, before):
        event = history[i]
        if event["stage"] not in ("copy_saved", "change_saved") or event["db"] != db:
            continue
        other = ref(event["copy"])
        require(other != case["copy"] and db_of(other) == db, "本副本存在未经核对的保存")
        saved_copy = event["stage"] == "copy_saved"
        verified = "copy_verified" if saved_copy else "design_verified"
        completed = next((r for r in history[i+1:before] if r["stage"] == verified
                          and r.get("copy") == other and r.get("source") == event["source"]), None)
        require(completed and completed["db"] == db, "同库其他副本保存后未完成核对")
        parent = None
        if saved_copy:
            name = event["name"]
            require(completed["name"] == name, "同库副本名称不符")
        else:
            require(all(completed[k] == event[k] for k in ("op", "from_session", "to_session",
                    "member", "created")), "同库操作回执不符")
            copies = [e for e in history[:i] if e["stage"] == "copy_verified" and e["copy"] == other]
            require(len(copies) == 1 and copies[0]["source"] == event["source"], "缺少同库副本回执")
            name = copies[0]["name"]
            starts = [e for e in history[:i] if e["stage"] == "change_start" and e["copy"] == other
                      and e["receipt"] == completed["baseline"]["receipt"]]
            require(len(starts) == 1, "缺少同库操作预检回执")
            parent = ref(starts[0]["parent"])
        require(re.fullmatch(PREFIX + "[A-F0-9]{16}", name), "同库副本名称无效")
        row = write_receipt(design, event, Site(other, name, db, "", ()), parent)
        start, end = row["sesno_before"][str(db)], row["sesno_after"][str(db)]
        require_login_gap(design, db, cursor, start)
        require(start < end <= completed["exported"]["session"], "同库操作会话不连续")
        cursor = end
    require_login_gap(design, db, cursor, case["from_session"])


def verified_history(design, history, case, cache):
    """Verify the original copy, unchanged source, and continuity of saved operations."""
    def read(info, site):
        index = (site.ref, site.name, json.dumps(info, sort_keys=True))
        if index not in cache:
            cache[index] = snapshot(design, info, site)
        return cache[index]

    def one(stage, **match):
        hits = [(i, row) for i, row in enumerate(history)
                if row["stage"] == stage and all(row.get(k) == v for k, v in match.items())]
        require(len(hits) == 1, "缺少唯一的 " + stage + " 回执")
        return hits[0]

    copy, db, src = ref(case["copy"]), case["db"], ref(case["source"])
    require(copy != src and db_of(copy) == db, "副本与源 SITE 身份不符")
    identity = dict(copy=copy, db=db, source=src)
    ci, copied = one("copy_verified", **identity)
    clone = Site(copy, copied["name"], db, "", ())
    require(re.fullmatch(PREFIX + "[A-F0-9]{16}", clone.name), "副本名称无效")
    si, start = one("copy_start", name=clone.name, source=src, db=db)
    wi, saved = one("copy_saved", name=clone.name, **identity)
    vi, completed = one("design_verified", receipt=case["receipt"])
    require(si < wi < ci < vi and completed == case and start["receipt"] == start["baseline"]["receipt"]
            and copied["receipt"] == copied["source_check"]["receipt"], "副本回执顺序不符")
    source = Site(src, "", db_of(src), "", ())
    origin = read(start["baseline"], source)
    initial = read(copied["exported"], clone)
    require(not origin.keys() & initial.keys() and copy_shape(origin) == copy_shape(initial)
            and read(copied["source_check"], source) == origin, "源与首次保存的副本不符")
    creation = write_receipt(design, saved, clone)
    require_login_gap(design, db, creation["sesno_after"][str(db)], copied["exported"]["session"])
    wi, written = one("change_saved", copy=copy, to_session=case["to_session"])
    bi, before = one("change_start", copy=copy, receipt=case["baseline"]["receipt"])
    require(ci < bi < wi < vi and case["receipt"] == case["source_check"]["receipt"]
            and all(written[k] == case[k] for k in ("source", "db", "op", "member", "created", "from_session"))
            and all(before[k] == case[k] for k in ("source", "db", "op", "member", "baseline"))
            and before["value"] == case["previous"] and case["baseline"]["session"] == case["from_session"],
            "缺少与操作对应的保存记录")
    earlier = [e for e in history[ci+1:bi] if e.get("copy") == copy and e["stage"] == "design_verified"]
    prior = earlier[-1] if earlier else copied
    check_interleaved(design, history, prior, bi, case)
    require_login_gap(design, db, case["to_session"], case["exported"]["session"])
    write_receipt(design, written, clone, ref(before["parent"]))
    left, right = [read(case[k], clone) for k in ("baseline", "exported")]
    require(read(prior["exported"], clone) == left and left[case["member"]]["parent"] == before["parent"]
            and read(case["source_check"], source) == origin, "副本快照不连续或源 SITE 已变化")
    if case["op"] == "remove":
        additions = [e for e in earlier if e["op"] in ("add", "remove")]
        require(additions and additions[-1]["op"] == "add" and additions[-1]["created"] == case["member"]
                and additions[-1]["member"] == before["parent"], "缺少本轮新增 BOX 的对应回执")
    require(verify_rvm(left, right, case["op"], {"ref": case["member"]}, case["created"]) == case["delta"],
            "前后 RVM 差分与回执不符")
    return left, right


def evaluate(design, history, case, configuration, cache=None):
    business = business_session(design, case)
    batch = find_report(configuration, case, business)
    if not batch:
        return dict(status="pending", reason="尚未找到已完成的对应批次")
    db = str(case["db"])
    job = batch["job"]
    digest = index_digest(design.project / design.t["dbs"][db], job["end_sesno"])
    report_hash = validate_batch(batch, case, design.t, digest, business)
    verify_batch_edges(design, case, job, business)
    folder = Path(configuration["evidence_dir"]) / key(job["job_key"])
    require(folder.is_absolute() and folder.is_dir(), "找不到本机冻结证据目录")
    ev, truth, report, rebuilt = read_proof(folder, batch, report_hash)
    left, right = verified_history(design, history, case, {} if cache is None else cache)
    result = check_scope(case, left, right, ev, truth, report, rebuilt, batch["manifest"]["policy"],
                         summary=batch["summary"])
    result.update(attempt=job["attempt"], job=job["job_key"], first=job["start_sesno"], end=job["end_sesno"],
                  report=report_hash, overall=job["status"], index=digest, business=business)
    if configuration.get("require_rebuild") and not rebuilt:
        result["gaps"].append("未取得独立重算证据")
        if result["status"] != "different":
            result["status"] = "incomplete"
    return result
