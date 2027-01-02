"""One operator session. All mutation parameters come from verified server-side state."""
from dataclasses import asdict
from datetime import datetime, timezone
import json
import re
import secrets
import time
from collections import Counter
from functools import partial

from preflight import plain
from site_increment import evaluate, recorded, service_state

from site_evidence import (copy_shape, export_evidence, fingerprint, length, position, values_match,
                           verify_readback, verify_rvm)
from site_inventory import REF, Rejected, copy_name, ref, require, unique, verify_copy
from site_runner import OPERATIONS, members

TITLES = {"move": "设备沿世界 Z 轴上移 500 mm", "resize": "BOX 的 X 长度增加 50 mm",
          "add": "在设备下新增 700 × 800 × 900 mm 的 BOX", "remove": "删除本轮新增的 BOX"}


def confirmed_ref(log, marker, name, row):
    key, label = unique(log, rf"^{marker}\nRef +=?({REF})\nName +(.+)$")
    require(label == name and row["refs"].get(name) == key, "新对象身份未确认")
    return ref(key)


def binding(source, clone, dest, member=None):
    variables = dict(SOURCE=source.ref, COPY=clone.ref)
    if member:
        variables.update(MEMBER=member["ref"], PARENT=member["parent"])
    return dict(dest=dest, name=clone.name, variables=variables)


# Q POS and Q XLEN can be rounded to integer millimetres. This allowance is
# only for candidate matching, never for the measured before/after delta.
DISPLAY_MM = 0.51


def match_members(data, scene, added, clone):
    """Associate each candidate with its audited device, using the actual RVM hierarchy."""
    roots, counts = {}, Counter()
    for rid, node in scene.items():
        parent = node["parent"]
        if node["kind"] in ("EQUI", "EQUIPMENT"):
            roots[rid] = rid
        elif parent in roots:
            roots[rid] = roots[parent]
        if rid in roots:
            counts[roots[rid]] += len(node["geo"])

    def match(obj):
        rid = obj["ref"]
        root = roots.get(rid)
        node = scene.get(rid)
        if not obj["writable"]:
            return [], "只读或已锁定"
        if obj["kind"] not in ("EQUI", "BOX"):
            return [], "本类型仅作对照"
        if not node or node["parent"] != obj["parent"]:
            return [], "RVM 缺少对象或 Owner 不符"
        if not root or not counts[root] or root not in data or data[root]["kind"] != "EQUI":
            return [], "缺少可核对的设备根或几何"
        try:
            if obj["kind"] == "EQUI":
                if root != rid or not node["pos"] or not values_match(
                        position(obj["value"]), node["pos"], [0, 0, 0], DISPLAY_MM):
                    return [], "设备的世界坐标与 RVM 不符"
                return ["move"] + ([] if added else ["add"]), f"设备含 {counts[root]} 份可核几何"
            if node["kind"] != "BOX" or not node["bbox"] or len(node["geo"]) != 1:
                return [], "缺少可单独核对的 BOX 几何"
            geometry = node["geo"][0]
            if geometry["kind"] not in ("Box", "FacetGroup"):
                return [], "不支持此 BOX 几何表达"
            size = length(obj["value"])
            if geometry["kind"] == "Box" and not values_match(
                    [size], geometry["detail"]["lengths"][:1], [0], DISPLAY_MM):
                return [], "BOX 的 X 长度与 RVM 不符"
        except Rejected as exc:
            return [], str(exc)
        created = rid == added and obj["name"] == clone.name + "-NEW" and node["parent"] == root
        label = "本轮新增" if created else "面片 BOX" if geometry["kind"] == "FacetGroup" else "BOX"
        return ["resize"] + (["remove"] if created else []), f"{label} · 设备根 {root}"

    matches = {}
    for rid, obj in data.items():
        ops, reason = match(obj)
        matches[rid] = dict(operations=ops, reason=reason, root=roots.get(rid))
    return matches


class SiteSession:
    def __init__(self, design, publish=lambda message: None, review=None):
        self.design = design
        self.publish = publish
        self.read_only = review is not None
        self.id = review if self.read_only else secrets.token_hex(10)
        require(re.fullmatch("[0-9a-f]{20}", self.id), "历史会话编号无效")
        self.recovery = None
        self.verification = design.t.get("verification")
        self.route = dict(mode="unknown", dbs=[], note="扫描时将检查增量校核配置") if (
            self.verification and "port" in self.verification) else service_state(design)
        self.results = {}
        self.inventory = None
        self.pending = None
        self.copies = {}
        self.events = []
        self.blocked = False
        self.journal = design.artifacts / ("session-" + self.id + ".jsonl")

        if self.read_only:
            plain(self.journal)
            self.events = [json.loads(line) for line in self.journal.read_text(encoding="utf-8").splitlines()]
            require(self.events and self.events[0]["stage"] == "scan", "缺少原始扫描回执")
            recorded(design, self.events[0]["receipt"])

    def refresh(self):
        require(self.verification and not self.pending, "未配置增量服务或存在未确认的操作")
        self.design.guard()
        self.publish("正在核对同版增量、网格和持久证据")
        self.route = service_state(self.design)
        results, cache = {}, {}
        for event in self.events:
            if event["stage"] != "design_verified":
                continue
            try:
                result = evaluate(self.design, self.events, event, self.verification, cache)
            except Rejected as exc:
                result = dict(status="incomplete", reason=str(exc))
            except Exception:
                result = dict(status="incomplete", reason="证据或本机增量服务不可读，请检查本机配置和历史记录")
            results[event["receipt"]] = result
        self.results = results

    def recover(self):
        require(not self.read_only and self.blocked and self.recovery and not self.pending,
                "本轮没有已保存并可补核的操作")
        self.recovery()
        self.recovery = None
        self.blocked = False

    def record(self, stage, **fields):
        require(not self.read_only, "历史会话仅供查看")
        row = dict(time=datetime.now(timezone.utc).isoformat(timespec="seconds"),
                   stage=stage, receipt=self.design.last, **fields)
        with self.journal.open("a", encoding="utf-8") as file:
            file.write(json.dumps(row, ensure_ascii=False, allow_nan=False) + "\n")
        self.events.append(row)

    def state(self):
        inv = self.inventory
        clones = []
        for rid, context in self.copies.items():
            clone = context["clone"]
            candidates = [{**item, **context["matches"][key]}
                          for key, item in context["members"].items()]
            clones.append(dict(source=context["source"].ref, site=clone.public(),
                               members=candidates, added=context["added"]))
        t = self.design.t
        return dict(project=t["project_code"], mdb=t["mdb"], target=self.design.target,
                    session=self.id, blocked=self.blocked, actions=TITLES, scanned=inv is not None,
                    sites=[s.public() for s in inv.sites.values()] if inv else [],
                    targets=[asdict(w) for w in inv.targets(t["dbs"]).values()] if inv else [],
                    copies=clones, pending=self.pending, recoverable=bool(self.recovery) and self.blocked,
                    read_only=self.read_only, verification=bool(self.verification), route=self.route,
                    events=[{**e, "result": self.results.get(e["receipt"])}
                            if e["stage"] == "design_verified" else e for e in self.events])

    def scan(self):
        require(not self.read_only and not self.recovery, "请先处理已保存的回执")
        self.pending = None
        self.publish("正在读取项目、WORLD 和 SITE")
        inv = self.design.scan()
        if self.copies and self.inventory != inv:
            self.blocked = True
            self.record("blocked", reason="清单与本轮回执不一致，暂停本轮写入")
        self.inventory = inv
        self.route = service_state(self.design)
        self.record("scan", total=len(inv.sites), digest=inv.digest())

    def preview(self, **plan):
        require(not self.read_only and self.inventory and not self.blocked, "请先扫描项目或核对异常回执")
        self.route = service_state(self.design)
        self.pending = dict(plan, route=self.route, confirmation=secrets.token_urlsafe(24),
                            expires=int(time.time()) + 600, inventory=self.inventory.digest())

    def preview_copy(self, selected, db):
        require(self.inventory and not self.blocked, "需要可用清单")
        sources, dest = self.inventory.selection(selected, db, self.design.t["dbs"])
        require(not any(s.ref == c["source"].ref for s in sources for c in self.copies.values()),
                "本轮已复制选中对象，请直接使用已有副本")
        self.preview(kind="copy", db=db, world=dest.ref,
                     jobs=[dict(source=s.ref, label=s.name, name=copy_name()) for s in sources])

    def preview_change(self, copy, member, op):
        ctx = self.copies.get(ref(copy))
        require(ctx and not self.blocked and isinstance(op, str) and op in OPERATIONS, "仅允许操作本轮验证过的副本")
        target = ctx["members"].get(ref(member))
        clone = ctx["clone"]
        require(target and op in ctx["matches"][member]["operations"], "该对象不允许执行所选操作")
        if op == "move":
            position(target["value"])
        if op == "resize":
            length(target["value"])
        self.preview(kind="change", op=op, title=TITLES[op], copy=copy, name=clone.name,
                     source=ctx["source"].ref, db=clone.db, member=target, match=ctx["matches"][member])

    def cancel(self):
        self.pending = None

    def confirm(self, confirmation):
        plan = self.pending
        require(not self.read_only and plan and isinstance(confirmation, str) and confirmation.isascii() and
                secrets.compare_digest(plan["confirmation"], confirmation), "预览已失效或已执行")
        self.pending = None
        require(not self.blocked and time.time() < plan["expires"] and
                self.inventory.digest() == plan["inventory"], "预览已过期，请重新扫描")
        self.route = service_state(self.design)
        require(plan["route"] == self.route, "增量校核配置已变化，请重新预览")
        self.publish("正在复核项目、库权限和 SITE 清单")
        require(self.design.scan() == self.inventory, "预览后清单已变化，请重新扫描")
        try:
            if plan["kind"] == "copy":
                sources, dest = self.inventory.selection([j["source"] for j in plan["jobs"]],
                                                         plan["db"], self.design.t["dbs"])
                for n, (source, job) in enumerate(zip(sources, plan["jobs"]), 1):
                    self.make_copy(source, dest, job["name"], f"{n}/{len(sources)}")
            else:
                self.change(plan)
        except Exception as exc:
            self.blocked = True
            self.record("blocked", reason=str(exc) if isinstance(exc, Rejected) else
                        "执行未完整结束，保留现场并停止本轮写入")
            raise

    def make_copy(self, source, dest, name, progress):
        require(all(s.name.upper() != name for s in self.inventory.sites.values()), "副本名已存在")
        self.publish(progress + "  正在导出源 SITE 作为对照")
        before, original = export_evidence(self.design, source)
        self.record("copy_start", source=source.ref, db=dest.db, name=name, baseline=before)
        self.publish(progress + "  正在现有 Design 库内复制 SITE")
        text, row = self.design.invoke("site_clone", dest=dest, name=name,
                                       variables=dict(SOURCE=source.ref, OWNER=source.owner))
        reported = confirmed_ref(text, "ISC-NEW-SITE", name, row)
        self.record("copy_saved", source=source.ref, copy=reported, db=dest.db, name=name)
        self.recovery = partial(self.verify_saved_copy, source, dest, name, reported, original, progress)
        self.recovery()
        self.recovery = None

    def verify_saved_copy(self, source, dest, name, reported, original, progress):
        self.publish(progress + "  正在重新登录，核对副本身份和子树")
        after = self.design.scan()
        clone = verify_copy(self.inventory, after, source, dest, name, reported)
        data = members(self.design.invoke("probe_site_members", **binding(source, clone, dest))[0], clone)
        self.publish(progress + "  正在比对副本和源 SITE 的 RVM")
        evidence, copied = export_evidence(self.design, clone)
        require(not (original.keys() & copied.keys()) and copy_shape(original) == copy_shape(copied),
                "副本 RVM 的层级或世界几何与源 SITE 不一致")
        source_info, reread = export_evidence(self.design, source)
        require(original == reread, "复制后源 SITE 的 RVM 发生变化")
        matches = match_members(data, copied, None, clone)
        self.record("copy_verified", source=source.ref, copy=clone.ref, db=dest.db, name=name,
                    count=len(data), exported=evidence, source_check=source_info)
        self.inventory = after
        self.copies[clone.ref] = dict(source=source, clone=clone, members=data, added=None, matches=matches,
                                      source_digest=fingerprint(original), copy_digest=fingerprint(copied))

    def change(self, plan):
        ctx = self.copies[plan["copy"]]
        source, clone, op = ctx["source"], ctx["clone"], plan["op"]
        dest = self.inventory.worlds[clone.db]
        args = binding(source, clone, dest)
        self.publish("正在回读副本、锁定状态和修改前 RVM")
        old = members(self.design.invoke("probe_site_members", **args)[0], clone)
        member = plan["member"]
        require(old == ctx["members"] and member == old.get(member["ref"]), "对象已变化或不再可写")
        before, left = export_evidence(self.design, clone)
        require(fingerprint(left) == ctx["copy_digest"], "副本在预览之后已被修改")
        rid = member["ref"]
        match = match_members(old, left, ctx["added"], clone)[rid]
        require(match == plan["match"] and op in match["operations"], "对象不再满足验收条件")
        self.record("change_start", source=source.ref, db=clone.db, copy=clone.ref, member=rid,
                    op=op, baseline=before, parent=member["parent"], value=member["value"])
        self.publish("仅在本轮副本中执行操作并保存")
        text, row = self.design.invoke("site_" + op, **binding(source, clone, dest, member))
        require(unique(text, rf"^ISC-BEFORE\nRef +=?({REF})$") == rid, "执行回执中的目标对象错误")
        created = confirmed_ref(text, "ISC-ADDED", clone.name + "-NEW", row) if op == "add" else None
        db = str(clone.db)
        audit = dict(source=source.ref, db=clone.db, copy=clone.ref, op=op, member=rid,
                     created=created, from_session=row["sesno_before"][db], to_session=row["sesno_after"][db])
        self.record("change_saved", **audit)
        self.recovery = partial(self.verify_saved_change, plan, old, before, left, audit)
        self.recovery()
        self.recovery = None

    def verify_saved_change(self, plan, old, before, left, audit):
        ctx = self.copies[plan["copy"]]
        source, clone, op = ctx["source"], ctx["clone"], plan["op"]
        dest = self.inventory.worlds[clone.db]
        args = binding(source, clone, dest)
        member, rid, created = plan["member"], audit["member"], audit["created"]
        self.publish("正在重新登录，核对实际增删、坐标和长度")
        after = self.design.scan()
        current = after.sites.get(clone.ref)
        require(current and current.owner == dest.ref and current.name == clone.name, "副本身份已变化")
        new = members(self.design.invoke("probe_site_members", **args)[0], current)
        verify_readback(self.inventory, after, clone, op, member, old, new, created)
        self.publish("正在导出修改后 RVM，核对联动和未变对象")
        evidence, right = export_evidence(self.design, current)
        delta = verify_rvm(left, right, op, member, created)
        self.publish("正在复核源 SITE 未被修改")
        source_info, original = export_evidence(self.design, source)
        require(fingerprint(original) == ctx["source_digest"], "源 SITE 发生变化，停止后续操作")
        added = created if op in ("add", "remove") else ctx["added"]
        matches = match_members(new, right, added, current)
        self.record("design_verified", **audit, baseline=before, exported=evidence,
                    match=plan["match"],
                    source_check=source_info, delta=delta, incremental="pending",
                    previous=member["value"], current=new.get(created or rid, {}).get("value"))
        self.inventory = after
        ctx.update(clone=current, members=new, copy_digest=fingerprint(right), added=added, matches=matches)
