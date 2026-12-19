"""Run selected SITE operations through the existing, serialized Design runner."""
from __future__ import annotations

import hashlib
import json
import os
from collections import Counter
from pathlib import Path
import re
import secrets
import subprocess

from preflight import plain
from site_inventory import (REF, PREFIX, TYPES, read_inventory,
                            db_of, ref, require, unique)

HERE = Path(__file__).resolve().parent
OPERATIONS = {"move": "EQUI", "add": "EQUI", "resize": "BOX", "remove": "BOX"}
PROBES = {"probe_site_inventory", "probe_site_members"}
MACROS = PROBES | {"site_clone"} | {"site_" + op for op in OPERATIONS}


def load_json(path):
    return json.loads(path.read_bytes())


def validate_target(config, key):
    require(re.fullmatch(r"[A-Za-z0-9_-]+", key), "目标配置名称无效")
    t = config["targets"][key]
    require(t["mode"] == "host" and not t.get("dedicated") and not t.get("dedicated_secondary"),
            "只允许使用现有宿主 Design 库")
    require(re.fullmatch(r"[A-Za-z0-9_]+", t["project_code"]) and
            re.fullmatch(r"[A-Za-z0-9_ -]+", t["project_name"]) and
            re.fullmatch(r"/[A-Za-z0-9_/-]+", t["mdb"]), "请指定项目名称、代号和 MDB")
    root = Path(t["root"])
    logs = Path(config["runs_dir"])
    for path in (root, logs):
        require(path.is_absolute() and path.is_dir() and ".." not in path.parts and
                not re.search(r'[\s"$%&!^|<>,]', str(path)), "项目或日志路径不符合 Design 启动要求")
        plain(path)
    require(not logs.is_relative_to(root) and not root.is_relative_to(logs), "日志必须与工程分开")
    marker = root / ".private-copy.json"
    plain(marker)
    identity = load_json(marker)
    project = root / t["project_name"]
    require(Path(identity["root"]) == root and
            all(identity[k] == t[k] for k in ("project_name", "project_code")),
            "工作副本标记与目标不一致")
    plain(project)
    evars = project / ("evars" + t["project_name"] + ".bat")
    plain(evars)
    # Refuse fallback to a global project tree, chained launchers or shared DB paths.
    bound = {}
    for line in evars.read_text(encoding="utf-8-sig").splitlines():
        if line.strip().lower() in ("", "@echo off"):
            continue
        match = re.fullmatch(r'set "([A-Za-z0-9_]+)=([^"%!&^|<>]+)"', line.strip(), re.I)
        require(match, "项目环境必须使用独立目录的静态绑定")
        name, value = match.groups()
        name = name.upper()
        path = Path(value)
        personal = name in {"PDMSUSER", "PDMSWK", "AVEVA_DESIGN_WORK", "AVEVA_DESIGN_USER"}
        require(name not in bound and path.is_absolute() and ".." not in path.parts and
                path.is_relative_to(root.parent if personal else root) and path.is_dir(),
                "目录变量重复或指向工作副本之外")
        plain(path)
        bound[name] = path
    db_folders = {path for key, path in bound.items() if
                  re.fullmatch(re.escape(t["project_code"].upper()) + r"[0-9]{3}", key)
                  and path.parent == project}
    require(bound.get("PROJECTS_DIR") == root and db_folders,
            "实际项目根目录与配置不一致")
    require(not config.get("launcher"), "SITE 模式使用套件自带的 Design 启动器")
    for base, dirs, files in os.walk(root, onerror=lambda error: require(False, "工程目录不可读")):
        for item in dirs + files:
            plain(Path(base) / item)
    require(t.get("dbs"), "未登记已有 Design 库文件")
    for db, file in t["dbs"].items():
        path = project / file
        require(re.fullmatch(r"[1-9][0-9]*", db) and path.is_file() and
                ".." not in path.parts and path.parent in db_folders and
                re.fullmatch(re.escape(t["project_code"]) + "0*" + db + r"_[0-9]+", path.name, re.I),
                "已有 Design 库文件无效")
        plain(path)
    require(len(set((project / f).resolve() for f in t["dbs"].values())) == len(t["dbs"]),
            "同一文件绑定了多个库")
    return t, logs, hashlib.sha256(evars.read_bytes()).hexdigest()


def members(log, clone):
    text = "\n".join(line.strip() for line in log.removeprefix("\ufeff").splitlines() if line.strip())
    require(text.endswith("\nISC-MATCH-DONE") and text.count("ISC-MATCH-DONE") == 1 and
            text.count("ISC-CLONE") == 1 and not re.search(r"^(?:\(\d+,\s*\d+\)|Catalogue error)", text, re.M | re.I)
            and unique(text, rf"^ISC-CLONE\nRef +=?({REF})\nName +(.+)\nDbnumber +([0-9]+)$") ==
            (clone.ref, clone.name, str(clone.db)), "副本身份与回读不符")
    result = {}
    for block in re.split(r"(?m)^ISC-ITEM\b", text)[1:]:
        header, _, body = block.partition("\n")
        match = re.fullmatch(rf" (EQUI|BOX|CYLI|FRMW|BRAN) =({REF}) =({REF}) (TRUE|FALSE) (TRUE|FALSE)", header)
        require(match, "元件回读不完整")
        key, rid, parent, writable, locked = match.groups()
        require(rid not in result and rid != clone.ref and rid != parent and
                db_of(rid) == clone.db == db_of(parent), "重复的元件标识")
        label = unique(body, r"^Name +(.+)$")
        value = None
        if key in ("EQUI", "BOX"):
            attr = "Position" if key == "EQUI" else "Xlength"
            value = unique(body, rf"^{attr} +(.+)$")
        result[rid] = dict(kind=key, ref=ref(rid), parent=ref(parent), name=label, value=value,
                           writable=writable == "TRUE" and locked == "FALSE")
    require(Counter(item["kind"] for item in result.values()) ==
            Counter(dict(zip(TYPES[:-1], clone.counts))), "元件类型或数量与 SITE 清单不符")
    return result


class Design:
    def __init__(self, config, target):
        self.config = Path(config).resolve(strict=True)
        self.target = target
        self.settings = load_json(self.config)
        self.t, self.logs, self.env_hash = validate_target(self.settings, target)
        self.project = Path(self.t["root"]) / self.t["project_name"]
        self.artifacts = self.logs / "SiteCopies"
        self.artifacts.mkdir(exist_ok=True)
        plain(self.artifacts)
        self.last = None

    def guard(self):
        require(load_json(self.config) == self.settings and
                validate_target(self.settings, self.target)[2] == self.env_hash,
                "项目配置已变化，请重新打开选择器")

    def invoke(self, macro, *, dest=None, name=None, variables=None, export=None, check=False, retry=True):
        self.guard()
        require(macro in MACROS or (macro == "export" and export), "不允许执行该操作")
        write = macro not in PROBES and macro != "export"
        label = "SC-" + secrets.token_hex(8)
        step = "exportnp:=" + ref(export) if export else "portable/" + macro + ".mac"
        if write:
            require(dest and dest.writable and str(dest.db) in self.t["dbs"] and
                    re.fullmatch(PREFIX + "[A-F0-9]{16}", name or ""), "无效的目标库或副本名")
            step += "@" + str(dest.db)
        args = ["pwsh", "-NoProfile", "-File", str(HERE / "Invoke-SuiteMacro.ps1"),
                "-LocalConfig", str(self.config), "-Target", self.target, "-ConfirmHostMode",
                "-Who", "SiteCopies", "-Label", label, "-Macro", step, "-WaitMinutes", "5"]
        if dest:
            args += ["-WorldRefno", ref(dest.ref), "-RunPrefix", name]
        if variables:
            require(set(variables) <= {"SOURCE", "COPY", "OWNER", "MEMBER", "PARENT"}, "变量无效")
            params = ["SC_PROJECT=" + self.t["project_code"]]
            params.extend("SC_" + k + "=" + ref(v) for k, v in variables.items())
            args += ["-Var", ",".join(params)]
        if check:
            args.append("-CheckOnly")
        self.last = label
        with (self.artifacts / (label + ".txt")).open("xb") as console:
            env = {k: v for k, v in os.environ.items()
                   if not re.fullmatch(r"[A-Za-z0-9_]+[0-9]{3}(?:ID)?", k, re.I)}
            tmp = self.artifacts / (label + "-temp")
            tmp.mkdir()
            env.update(TEMP=str(tmp), TMP=str(tmp))
            proc = subprocess.run(args, cwd=HERE, stdin=subprocess.DEVNULL, stdout=console, env=env,
                                  stderr=subprocess.STDOUT, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if proc.returncode and not write and not check:
            # A competing Design session can win between the queue and the driver.
            # Only retry a read if the driver never even opened the project.
            failures = list(self.artifacts.glob("*-" + label + "/result.json"))
            if len(failures) == 1:
                steps = load_json(failures[0])["steps"]
                if len(steps) == 1 and steps[0]["external_e3d"] and not steps[0]["opened_project"] and not steps[0]["done_marker"] and retry:
                    return self.invoke(macro, dest=dest, name=name, variables=variables, export=export, retry=False)
        require(proc.returncode == 0, f"Design 未完成，停止后续操作。请核对本机记录 {label}，勿重复提交")
        matches = list(self.artifacts.glob("*-" + label))
        require(len(matches) == 1, "无法唯一确定执行回执")
        path = matches[0]
        if check:
            return load_json(path / "check-plan.json")
        report = load_json(path / "result.json")
        require(report["verdict"] == "pass" and report["label"] == label and not report["dry_run"]
                and Path(report["root"]) == self.project.parent and report["target_mode"] == "host"
                and report["copy"] == self.target and report["project"] == self.t["project_code"]
                and report["mdb"] == self.t["mdb"] and len(report["steps"]) == 1
                and set(report["leftover_e3d"]) <= set(report["steps"][0]["external_e3d"]),
                "执行回执或登录环境不符，或本轮 Design 进程未正常退出")
        row = report["steps"][0]
        require(row["verdict"] == "pass" and row["done_marker"] and not row["error_lines"]
                and Path(row["opened_project"]) == self.project and not row["module"] and not row["timed_out"]
                and row["exit"] == 0 and not row["killed_leftover"] and Path(row["log"]).parent == path
                and row["kind"] == ("write" if write else "export" if export else "probe"),
                "Design 执行未确认，请检查现场")
        if write:
            db = str(dest.db)
            require(list(map(str, row["dbs"])) == [db], "目标库与回执不符")
            start, end = row["sesno_before"].get(db), row["sesno_after"].get(db)
            require(isinstance(start, int) and isinstance(end, int) and end > start,
                    "目标库会话未推进，结果待复核")
        return Path(row["log"]).read_text(encoding="utf-8-sig"), row

    def scan(self):
        text, _ = self.invoke("probe_site_inventory")
        return read_inventory(text, self.t["project_code"], self.t["mdb"])
