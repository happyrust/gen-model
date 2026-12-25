"""Compare Design readback and two independently exported RVM trees for one SITE."""
from dataclasses import replace
import hashlib
import json
import math
from pathlib import Path
import re
import struct

from site_inventory import REF, db_of, ref, require, unique

# Q POS follows the project display units and compass notation. Refuse unknown formats.
LENGTH = r"([+-]?(?:\d+(?:\.\d*)?|\.\d+))\s*(mm|cm|m|in|ft)"
SCALE = {"mm": 1, "cm": 10, "m": 1000, "in": 25.4, "ft": 304.8}


def length(token):
    m = re.fullmatch(LENGTH, token.strip(), re.I)
    require(m, "不能确认 Design 长度单位")
    mm = float(m[1]) * SCALE[m[2].lower()]
    require(math.isfinite(mm), "Design 长度无效")
    return mm


def position(token):
    m = re.fullmatch(r"\s*([EW])\s*(.+?)\s+([NS])\s*(.+?)\s+([UD])\s*(.+?)\s*", token, re.I)
    require(m, "不能确认世界坐标格式")
    return [length(m[j+1]) * (1 if m[j].upper() in "ENU" else -1) for j in (1, 3, 5)]


def values_match(a, b, delta, mm=0.1):
    return len(a) == len(b) == len(delta) and all(
        math.isfinite(x) and math.isfinite(y) and abs(y-x-d) <= mm
        for x, y, d in zip(a, b, delta))


def verify_readback(before, after, clone, op, member, old, new, created=None):
    require((before.project, before.mdb, before.worlds, set(before.sites)) ==
            (after.project, after.mdb, after.worlds, set(after.sites)), "项目或 SITE 清单改变")
    counts = list(clone.counts)
    counts[1] += {"add": 1, "remove": -1}.get(op, 0)
    require(after.sites == {**before.sites, clone.ref: replace(clone, counts=tuple(counts))},
            "副本范围外发生变化或副本数量不符")
    rid = member["ref"]
    added = {created} if op == "add" else set()
    removed = {rid} if op == "remove" else set()
    require(set(new)-set(old) == added and set(old)-set(new) == removed, "实际增删与预期不符")
    for k in old.keys() & new.keys():
        a, b = old[k], new[k]
        for field in ("kind", "parent", "ref", "writable"):
            require(a[field] == b[field], "元件类型、归属或可写状态改变")
        if a["name"].startswith("/") or b["name"].startswith("/"):
            require(a["name"] == b["name"], "已命名元件发生意外更名")
        if k != rid or op == "add":
            require(a["value"] == b["value"], "对照元件被意外修改")
    if op == "add":
        box = new[created]
        require(box["name"] == clone.name + "-NEW" and box["kind"] == "BOX" and
                box["parent"] == rid and abs(length(box["value"]) - 700) < 0.1, "新增 BOX 回读不符")
    if op == "move":
        require(values_match(position(old[rid]["value"]), position(new[rid]["value"]), [0, 0, 500]),
                "设备实际位移与世界 Z 轴 +500 mm 不符")
    if op == "resize":
        require(abs(length(new[rid]["value"]) - length(old[rid]["value"]) - 50) < 0.1,
                "BOX 实际长度变化与 +50 mm 不符")


def export_evidence(driver, site):
    log, row = driver.invoke("export", export=site.ref)
    require(row["element"] == "=" + site.ref and
            unique(log.split("SUITE-ATT-DUMP-BEGIN")[0], rf"^Ref +=?({REF})$") == site.ref,
            "Design 导出对象与指定 SITE 不符")
    rvm = Path(row["rvm"])
    index = row["snapshot"]
    require(rvm.parent == Path(row["log"]).parent and rvm.stat().st_size > 0 and
            index and index["root_refno"] == site.ref and index["dbnum"] == site.db and
            Path(index["file"]) == rvm.with_suffix(".snapshot.json"),
            "RVM 或对象索引缺失，请检查 rvm_verify 配置")
    snapshot_bytes = Path(index["file"]).read_bytes()
    snapshot = json.loads(snapshot_bytes)
    with rvm.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    evidence = dict(receipt=driver.last, sha256=digest, snapshot_sha256=hashlib.sha256(snapshot_bytes).hexdigest(),
                    session=row["sesno_after"].get(str(site.db)),
                    objects=len(snapshot["members"]), geometry=snapshot["meta"]["geometry_count"])
    return evidence, tree(snapshot, site, rvm, digest)


class _Scene(dict):
    """Keep the sealed RVM location out of tree equality and serialized evidence."""
    rvm = None
    digest = None


def tree(doc, site, rvm=None, digest=None):
    """An implied tube is identified by its resolved branch and export ordinal only."""
    meta, rows = doc["meta"], doc["members"]
    require(meta["dbnum"] == site.db and meta["root_name"] == "=" + site.ref and
            len(rows) == meta["member_count"] and len(rows) > 0 and
            sum(len(m["geometries"]) for m in rows) == meta["geometry_count"],
            "RVM 目标、库号或数量不符")
    ids, data, labels = {}, _Scene(), {}
    data.rvm, data.digest = rvm, digest
    for row in rows:
        if row["parent_stable_id"] is None:
            require(not ids and (row["refno"] == site.ref or
                    (not row["resolved"] and not row["refno"] and not row["geometries"]
                     and (not site.name or row["name"] == site.name))), "RVM 根节点不匹配")
            key, parent = site.ref, None
        else:
            require(row["parent_stable_id"] in ids, "RVM 子对象 Owner 未解析")
            parent = ids[row["parent_stable_id"]]
            require(not parent.startswith("implicit-"), "隐式管段不能作为其他对象的 Owner")
            if row["noun"] == "TUBI" and row["refno"] is None and row["resolved"] is False:
                ordinal = row.get("ordinal")
                owner = labels[parent]
                branch = owner if owner.startswith("BRANCH ") else "BRANCH " + owner
                require(data[parent]["kind"] in ("BRAN", "BRANCH") and parent != site.ref
                        and type(ordinal) is int and ordinal > 0 and row["geometries"]
                        and row.get("identity_source") == "stable_hash"
                        and row["name"] == f"TUBE {ordinal} of {branch}",
                        "RVM 隐式管段的分支或序号未确认")
                key = f"implicit-{parent.replace('/', '_')}-{ordinal}"
            else:
                key = ref(row["refno"])
                require(row["resolved"] and db_of(key) == site.db, "RVM 子对象身份未解析")
        require(key not in data and row["stable_id"] not in ids, "RVM 对象身份重复")
        ids[row["stable_id"]] = key
        labels[key] = row["name"]
        geo = [{k: v for k, v in g.items() if k != "index"} for g in row["geometries"]]
        data[key] = dict(parent=parent, kind=row["noun"], pos=row["translation_mm"],
                         bbox=row["aabb_world_mm"], geo=geo)
    require(site.ref in data, "缺少 RVM 根节点")
    return data


def verify_resize(a, b):
    require(a["kind"] == "BOX" and a["pos"] == b["pos"] and len(a["geo"]) == 1
            and a["bbox"] and b["bbox"], "RVM 未确认单个 BOX 的位置和几何")
    x, y = a["geo"][0], b["geo"][0]
    require(x["kind"] in ("Box", "FacetGroup")
            and all(x[k] == y[k] for k in ("kind", "geo_type", "transform", "extra")),
            "RVM 中 BOX 的几何表示、变换或外观意外改变")
    if x["kind"] == "Box":
        require(values_match(x["detail"]["lengths"], y["detail"]["lengths"], [50, 0, 0]),
                "RVM 中 BOX 的实际尺寸变化不符")
    # Faceted BOXes have no lengths in the snapshot. Check both world envelopes
    # against the projected local X axis, including rotated and mirrored boxes.
    matrix = x["transform"]["matrix3"]
    scale = math.hypot(*matrix[:3])
    require(len(matrix) == 9 and math.isfinite(scale) and scale > 0, "BOX 的 X 轴无效")
    growth = [25 * abs(v) / scale for v in matrix[:3]]
    delta = [-v for v in growth] + growth
    require(values_match(a["bbox"], b["bbox"], delta)
            and values_match(x["bbox_world_mm"], y["bbox_world_mm"], delta),
            "RVM 的包围盒未沿 BOX 局部 X 轴按预期扩展")


def _facet_records(scene):
    """Read facet records in export order from the RVM bound to this snapshot."""
    require(getattr(scene, "rvm", None) and scene.digest, "面片位移缺少原始 RVM")
    buf = scene.rvm.read_bytes()
    require(hashlib.sha256(buf).hexdigest() == scene.digest, "面片 RVM 摘要不符")
    tags = {struct.pack(">4I", *name): kind for name, kind in
            [(b"PRIM", "Primitive"), (b"OBST", "Obstruction"), (b"INSU", "Insulation")]}
    geometries = iter((key, i, g) for key, node in scene.items() for i, g in enumerate(node["geo"]))
    records = {}
    start = 0
    while start + 24 <= len(buf):
        tag = buf[start:start+16]
        if tag == struct.pack(">4I", *b"END:"):
            require(next(geometries, None) is None, "RVM 几何记录缺失")
            return records
        end = struct.unpack_from(">I", buf, start+16)[0]
        require(start + 24 <= end <= len(buf), "RVM 记录越界")
        if tag in tags:
            entry = next(geometries, None)
            require(entry and start + 104 <= end, "RVM 几何记录数量或长度异常")
            key, i, geo = entry
            facet = struct.unpack_from(">I", buf, start+28)[0] == 11
            require(tags[tag] == geo["geo_type"] and facet == (geo["kind"] == "FacetGroup"),
                    "RVM 面片记录与快照顺序不符")
            if facet:
                records[key, i] = memoryview(buf)[start:end]
        start = end
    require(False, "RVM 缺少结束记录")


def _facet_vertices(record, geo):
    matrix = struct.unpack_from(">12f", record, 32)
    transform = geo["transform"]
    require(values_match(matrix[:9], transform["matrix3"], [0]*9, 1e-10)
            and values_match([v*1000 for v in matrix[9:]], transform["translation_mm"], [0]*3),
            "RVM 面片矩阵与快照不符")
    cursor = 104

    def count():
        nonlocal cursor
        require(cursor + 4 <= len(record), "RVM 面片计数截断")
        n = struct.unpack_from(">I", record, cursor)[0]
        cursor += 4
        require(0 < n <= (len(record)-cursor)//4, "RVM 面片计数越界")
        return n

    layout, points, normals = [], [], []
    for _ in range(count()):
        contours = []
        for _ in range(count()):
            size = count()
            require(size >= 3 and cursor + size*24 <= len(record), "RVM 轮廓顶点数无效")
            contours.append(size)
            for _ in range(size):
                row = struct.unpack_from(">6f", record, cursor)
                cursor += 24
                require(all(map(math.isfinite, row)), "RVM 面片数值无效")
                points.append([1000*(sum(row[j]*matrix[3*j+k] for j in range(3)) + matrix[9+k])
                               for k in range(3)])
                normals.append(row[3:])
        layout.append(contours)
    bounds = [fn(pt[k] for pt in points) for fn in (min, max) for k in range(3)]
    require(cursor == len(record) and values_match(bounds, geo["bbox_world_mm"], [0]*6)
            and geo["detail"] == dict(polygons=len(layout), contours=sum(map(len, layout)),
                                      vertices=len(points)), "RVM 面片与快照不符")
    return layout, points, normals


def verify_rvm(left, right, op, member, created=None):
    rid = member["ref"]
    require(rid in left, "操作对象未进入前版 RVM")
    require(right.keys()-left.keys() == ({created} if op == "add" else set()) and
            left.keys()-right.keys() == ({rid} if op == "remove" else set()), "RVM 增删范围不符")
    if op == "add":
        require(right[created]["parent"] == rid and right[created]["geo"]
                and right[created]["kind"] == "BOX" and len(right[created]["geo"]) == 1
                and right[created]["geo"][0]["kind"] == "Box"
                and right[created]["geo"][0]["detail"].get("lengths") == [700, 800, 900],
                "RVM 未确认新增 BOX 的归属或三轴尺寸")
    if op == "remove":
        require(left[rid]["kind"] == "BOX" and left[rid]["geo"], "前版 RVM 未包含待删除 BOX 几何")
    affected = {rid}
    if op == "move":
        for key, node in left.items():  # tree() preserves parent-before-child order
            if node["parent"] in affected:
                affected.add(key)
    shifted = 0
    facets = None
    for key in left.keys() & right.keys():
        a, b = left[key], right[key]
        if key not in affected or op in ("add", "remove"):
            require(a == b, "RVM 中出现预期范围外的变化")
            continue
        require(a["parent"] == b["parent"] and a["kind"] == b["kind"]
                and len(a["geo"]) == len(b["geo"]), "RVM 归属或几何数意外改变")
        if op == "resize":
            verify_resize(a, b)
        elif op == "move":
            delta = [0, 0, 500]
            if key == rid or a["geo"]:
                require(values_match(a["pos"], b["pos"], delta), "RVM 设备或子对象实际位移不符")
            if a["bbox"] or b["bbox"]:
                require(a["bbox"] and b["bbox"] and values_match(a["bbox"], b["bbox"], delta*2),
                        "RVM 子对象包围盒位移不符")
            for i, (x, y) in enumerate(zip(a["geo"], b["geo"])):
                require(x["transform"]["matrix3"] == y["transform"]["matrix3"]
                        and values_match(x["bbox_world_mm"], y["bbox_world_mm"], delta*2)
                        and all(x[k] == y[k] for k in ("geo_type", "kind", "detail", "extra")),
                        "RVM 子几何未同步移动或形状意外改变")
                if x["kind"] == "FacetGroup" and x["transform"] == y["transform"]:
                    # Design may bake the move into the vertices with a fixed transform.
                    if facets is None:
                        facets = _facet_records(left), _facet_records(right)
                    layout, pts, normals = _facet_vertices(facets[0][key, i], x)
                    shape, moved, directions = _facet_vertices(facets[1][key, i], y)
                    require(layout == shape and all(values_match(u, v, delta)
                            for u, v in zip(pts, moved, strict=True)) and all(
                            values_match(u, v, [0]*3, 1e-5)
                            for u, v in zip(normals, directions, strict=True)),
                            "RVM 面片轮廓、顶点位移或法线不符")
                else:
                    require(values_match(x["transform"]["translation_mm"],
                                         y["transform"]["translation_mm"], delta),
                            "RVM 子几何变换位移不符")
                shifted += 1
    require(op != "move" or shifted > 0, "设备没有可核对的下游几何，联动未覆盖")
    return dict(changed=sum(left.get(k) != right.get(k) for k in left.keys() | right.keys()),
                protected=sum(left[k] == right[k] for k in left.keys() & right.keys()),
                moved_geometry=shifted)



def copy_shape(tree_data):
    # New IDs and generated display labels differ. Retain tree order and world transforms.
    ordinal = {key: n for n, key in enumerate(tree_data)}
    return [{**node, "parent": ordinal.get(node["parent"])} for node in tree_data.values()]


def fingerprint(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False,
                                     separators=(",", ":")).encode("utf-8")).hexdigest()
