"""Typed Design inventory. Never use an element display name as a command."""
from dataclasses import asdict, dataclass
import hashlib
import json
import re
import secrets

TYPES = ("EQUI", "BOX", "BRAN", "CYLI", "FRMW", "ZONE")
REF = r"[0-9]{1,10}/[0-9]{1,10}"
PREFIX = "/AIOS-PT-SC-"


class Rejected(ValueError):
    """Safe to display in the local operator UI."""


def require(condition, reason):
    if not condition:
        raise Rejected(reason)


def ref(value):
    require(isinstance(value, str) and re.fullmatch(REF, value)
            and int(value.split("/")[0]) > 0, "无效 RefNo")
    return value


def db_of(rid):
    word = int(ref(rid).split("/")[0])
    return (word & 0x1FFF) | ((word >> 13) & 0x3E000)


def site_label(label):
    # Unnamed SITE n of WORLD ... is a display ordinal, renumbered on insert.
    return "" if re.fullmatch(r"SITE [0-9]+ of WORLD(?: .+)?", label, re.I) else label


def unique(text, pattern):
    values = re.findall(pattern, text, re.MULTILINE)
    require(len(values) == 1, "Design 回读字段缺少或重复，请重新扫描")
    return values[0]


@dataclass(frozen=True)
class Site:
    ref: str
    name: str
    db: int
    owner: str
    counts: tuple

    @property
    def is_copy(self):
        return self.name.upper().startswith(PREFIX)

    def public(self):
        return {**asdict(self), "counts": dict(zip(TYPES, self.counts)), "copy": self.is_copy}


@dataclass(frozen=True)
class World:
    ref: str
    db: int
    writable: bool


@dataclass
class Inventory:
    project: str
    mdb: str
    worlds: dict
    sites: dict

    def targets(self, mapped):
        return {d: w for d, w in self.worlds.items() if w.writable and str(d) in mapped}

    def selection(self, selected, db, mapped):
        require(type(db) is int and db in self.targets(mapped), "请选择已登记、可写的 Design 库")
        require(isinstance(selected, list) and selected and all(isinstance(r, str) for r in selected),
                "请先选择源 SITE")
        require(len(set(selected)) == len(selected), "不能重复选择同一 SITE")
        result = []
        for key in selected:
            site = self.sites.get(ref(key))
            require(site is not None and not site.is_copy, "源 SITE 不存在或已经是测试副本")
            result.append(site)
        return result, self.worlds[db]

    def digest(self):
        payload = json.dumps(asdict(self), sort_keys=True).encode()
        return hashlib.sha256(payload).hexdigest()


def read_inventory(log, project, mdb):
    lines = [s.strip() for s in log.removeprefix("\ufeff").splitlines() if s.strip()]
    require(lines and lines[0] == "ISC-SCAN-ALIVE" and lines[-1] == "ISC-SCAN-DONE"
            and lines.count("ISC-SCAN-DONE") == 1 and lines.count("ISC-SCAN-ALIVE") == 1,
            "SITE 扫描没有完整结束")
    require(not any(re.match(r"\(\d+,\s*\d+\)|Catalogue error", s, re.I) for s in lines),
            "Design 探测发生错误，无法使用本次清单")
    text = "\n".join(lines)
    p = unique(text, r"^ISC-PROJECT (\S+)$")
    m = unique(text, r"^ISC-MDB (\S+)$")
    require((p.upper(), m.upper()) == (project.upper(), mdb.upper()), "实际项目或 MDB 与配置不符")
    count = int(unique(text, r"^ISC-COUNT ([0-9]+)$"))
    worlds, sites = {}, {}
    for match in re.finditer(rf"^ISC-WORLD\nRef +=?({REF})\nDbnumber +([0-9]+)\nISC-WRITE (TRUE|FALSE)$", text, re.M):
        key, db, write = match.groups()
        db = int(db)
        require(db_of(key) == db and db not in worlds and all(w.ref != key for w in worlds.values()), "重复的 WORLD")
        worlds[db] = World(ref(key), db, write == "TRUE")
    require(0 < len(worlds) == lines.count("ISC-WORLD"), "WORLD 回读不完整")
    for match in re.finditer(rf"^ISC-SITE\nRef +=?({REF})\nName +(.+)\nDbnumber +([0-9]+)\n"
                            rf"ISC-OWNER =?({REF})\nISC-TYPES ([0-9]+(?: [0-9]+){{5}})$", text, re.M):
        key, name, db, owner, counts = match.groups()
        db = int(db)
        require(db_of(key) == db and db in worlds and worlds[db].ref == owner and key not in sites, "SITE 身份或所属 WORLD 不一致")
        sites[key] = Site(ref(key), site_label(name), db, owner, tuple(map(int, counts.split())))
    require(len(sites) == count == lines.count("ISC-SITE"), "SITE 数量不符，不能使用截断的清单")
    return Inventory(p, m, worlds, sites)


def copy_name():
    return PREFIX + secrets.token_hex(8).upper()


def verify_copy(before, after, source, dest, name, reported):
    require(before.project == after.project and before.mdb == after.mdb and
            before.worlds == after.worlds, "项目、MDB 或库权限已变化")
    require(all(after.sites.get(key) == site for key, site in before.sites.items()),
            "原有 SITE 清单发生变化，需要人工复核")
    require(set(after.sites) - set(before.sites) == {reported}, "新增 SITE 数量或 RefNo 与回执不符")
    clone = after.sites[reported]
    require(clone.ref != source.ref and clone.name == name and clone.is_copy
            and clone.db == dest.db and clone.owner == dest.ref and clone.counts == source.counts,
            "副本身份、目标库或六类元件数量不符，已停止")
    return clone
