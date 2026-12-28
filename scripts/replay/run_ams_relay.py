#!/usr/bin/env python3
"""在 Mac 的两份一次性 AMS 工程中，用真实 MQTT 和 HTTP 归档验收 7998。"""

import argparse
import base64
import contextlib
import hashlib
import ipaddress
import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import traceback
import urllib.error
import urllib.request
from pathlib import Path

from remote_ams import fetch, file_hash, require
from run_remote_ams import REPO, check_shadow

LOCAL = str(ipaddress.IPv4Address(socket.INADDR_LOOPBACK))
DB = 7998
REL = Path("AvevaMarineSample/ams000/ams7998_0001")
WATER = ("file_latest_sesno", "applied_sesno", "model_sesno")


def save(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")
    tmp.replace(path)


def wait_for(label, probe, seconds=120):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = probe()
        if result:
            return result
        time.sleep(0.4)
    raise TimeoutError(label)


def ports(n):
    with contextlib.ExitStack() as stack:
        result = []
        for _ in range(n):
            sock = stack.enter_context(socket.socket())
            sock.bind((LOCAL, 0))
            result.append(sock.getsockname()[1])
        return result


@contextlib.contextmanager
def child(args, cwd, **overrides):
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("AIOS_", "DB_OPTION", "PLANT_", "SURREAL_"))
    }
    with subprocess.Popen(
        args,
        cwd=cwd,
        env=env | overrides,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.STDOUT,
    ) as p:
        try:
            yield p
        finally:
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(12)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()


def listening(process, port):
    require(process.poll() is None, "隔离进程提前退出")
    try:
        with socket.create_connection((LOCAL, port), timeout=1):
            return True
    except OSError:
        return False


def broker(stack, work, port, group):
    pw = secrets.token_hex(24)
    path = work / "broker.pass"
    path.write_text(f"{group}:{pw}\n")
    subprocess.run(
        ["mosquitto_passwd", "-U", path],
        check=True,
        timeout=10,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    conf = work / "broker.conf"
    conf.write_text(
        f"listener {port} {LOCAL}\nallow_anonymous false\n"
        f"password_file {path}\npersistence false\n"
    )
    p = stack.enter_context(child(["mosquitto", "-c", conf], work))
    wait_for("MQTT 代理启动超时", lambda: listening(p, port), 15)
    return {"host": LOCAL, "port": port, "username": group, "password": pw}


def config(project, http, rpc, pw):
    text = (REPO / "DbOption.toml").read_text()
    values = {
        "project_path": str(project),
        "project_name": "AvevaMarineSample",
        "project_code": "AMS",
        "surreal_ns": 1516,
        "mdb_name": "ALL",
        "e3d_version": "e3d210",
        "watch_dbnums": [DB],
        "auto_initialize_new_dbnums": True,
        "http_api_addr": f"{LOCAL}:{http}",
        "v_ip": LOCAL,
        "v_port": rpc,
        "v_user": "root",
        "v_password": pw,
    }
    for key, value in values.items():
        text, count = re.subn(
            rf"(?m)^[ \t]*{key}\s*=.*$",
            lambda _, k=key, v=value: f"{k} = {json.dumps(v, ensure_ascii=False)}",
            text,
        )
        require(count == 1, f"缺少或重复的配置键 {key}")
    data = tomllib.loads(text)
    require(all(data[k] == v for k, v in values.items()), "隔离配置不符")
    require(
        data["model_incremental"] and data["data_incremental"],
        "未同时启用数据和模型增量",
    )
    require(
        not data.get("project_search_paths") and not data.get("included_projects"),
        "测试工程不能使用额外搜索根",
    )
    return text


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        raise ValueError("隔离 API 不允许重定向")


class Site:
    def __init__(self, work, name, group, http, rpc):
        self.home = work / name
        self.name, self.group = name, group
        self.project = self.home / "projects"
        self.target = self.project / REL
        self.http, self.rpc = http, rpc
        self.first = None
        self.url = f"http://{LOCAL}:{http}"
        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}), NoRedirect()
        )

    def api(self, path, obj=None, *, deleted_root=False):
        request = urllib.request.Request(
            self.url + "/api/v1/" + path,
            data=None if obj is None else json.dumps(obj).encode(),
            headers={"Content-Type": "application/json"},
        )
        try:
            with self.opener.open(request, timeout=35) as resp:
                return json.load(resp)
        except urllib.error.HTTPError as exc:
            if (
                deleted_root
                and path == "model/records"
                and exc.code == 400
                and "索引里没有它" in exc.read(8192).decode(errors="replace")
            ):
                return {"items": [], "truncated": False}
            raise ValueError(f"{self.name} {path} HTTP {exc.code}") from None

    def start(self, stack, args, first):
        print(f"正在启动 {self.name}", flush=True)
        self.home.mkdir()
        subprocess.run(["cp", "-cR", args.source, self.project], check=True)
        path = self.target
        require(
            path.resolve() == path
            and path.stat().st_nlink == 1
            and not path.samefile(args.source / REL),
            "工作库未隔离",
        )
        path.chmod(0o600)
        shutil.copyfile(first, path)
        if self.name == "receiver":
            path.chmod(0o400)
        require(file_hash(path) == file_hash(first), "初始化副本字节不匹配")
        pw = secrets.token_hex(20)
        self._db_password = pw
        (self.home / "assets").mkdir()
        shutil.copytree(args.resource, self.home / "resource/surreal")
        (self.home / "DbOption.toml").write_text(
            config(self.project, self.http, self.rpc, pw)
        )
        env = {"SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE": "0"}
        db = stack.enter_context(
            child(
                [
                    args.surreal,
                    "start",
                    "--user",
                    "root",
                    "--bind",
                    f"{LOCAL}:{self.rpc}",
                    "rocksdb:" + str(self.home / "store"),
                ],
                self.home,
                **env,
                SURREAL_PASS=pw,
            )
        )
        wait_for("数据库未启动", lambda: listening(db, self.rpc), 45)
        proc = stack.enter_context(
            child(
                [args.server],
                self.home,
                **env,
                DB_OPTION_FILE=str(self.home / "DbOption"),
                AIOS_STORE_MODE="rocksdb",
                AIOS_DATA_FACE="ingest",
                AIOS_STARTUP_AUTORUN="1",
                AIOS_SKIP_STARTUP_ROOM_BUILD="1",
                AIOS_STARTUP_CAL_EQUIP="0",
                PLANT_ASSET_ROOT=str(self.home / "assets"),
                RUST_MIN_STACK="134217728",
                AIOS_E3D_SCHEMA_ROOT=str(
                    (REPO.parent / "vendor/e3d-io/schema").resolve()
                ),
            )
        )
        wait_for("模型服务未启动", lambda: listening(proc, self.http), 180)
        print(f"{self.name} HTTP 已就绪", flush=True)
        c = self.api("collab/config")
        require(
            c["backend_project_code"] == "AMS"
            and c["backend_project_name"] == "AvevaMarineSample"
            and not c["configured"]
            and c.get("write_guard")
            and not c.get("parse_error")
            and not self.status()["active"],
            "需要尚未配置协同的独立 AMS 实例",
        )
        self.member = c["write_guard"]["member"]

    def relations(self, root, child_ref):
        """直接查测试库，避免模型 API 的缺失响应掩盖持久层残留。"""
        require(
            all(re.fullmatch(r"[0-9]+/[0-9]+", v) for v in (root, child_ref)),
            "非法对象标识",
        )
        a, b = map(int, root.split("/"))
        objects = ",".join(
            f"type::thing('pe','{v.replace('/', '_')}')" for v in (root, child_ref)
        )
        query = f"""SELECT count() AS n FROM inst_relate
          WHERE anc CONTAINS {(a << 32) | b} OR in IN [{objects}] OR owner IN [{objects}] GROUP ALL;
          SELECT count() AS n FROM room_relate WHERE out IN [{objects}] GROUP ALL;"""
        auth = base64.b64encode(("root:" + self._db_password).encode()).decode()
        req = urllib.request.Request(
            f"http://{LOCAL}:{self.rpc}/sql",
            data=query.encode(),
            headers={
                "Authorization": "Basic " + auth,
                "Accept": "application/json",
                "Content-Type": "text/plain",
                "surreal-ns": "1516",
                "surreal-db": "AvevaMarineSample",
            },
        )
        with self.opener.open(req, timeout=60) as response:
            rows = json.load(response)
        require(
            len(rows) == 2 and all(r["status"] == "OK" for r in rows),
            "模型与房间关系查询失败",
        )
        return {
            name: sum(int(i["n"]) for i in row["result"])
            for name, row in zip(("inst_relate", "room_relate"), rows, strict=True)
        }

    def status(self):
        return self.api("collab/status")

    def manage(self, action, data=None):
        snap = self.api("collab/config")
        guard = snap["write_guard"]
        require(
            guard["member"] == self.member and guard["project_code"] == "AMS",
            "成员身份变化",
        )
        if action == "config":
            require(
                not snap["configured"] and not self.status()["active"],
                "不接管已配置站点",
            )
        else:
            require(snap["config"]["group_id"] == self.group, "成员已切换测试组")
        body = {"action": action, "guard": guard}
        if data is not None:
            body["input"] = data
        self.api("collab/management", body)

    def configure(self, settings, owned):
        self.manage(
            "config",
            dict(
                **settings,
                location=self.name,
                location_dbs=owned,
                advertise_base=self.url,
            ),
        )
        self.manage("activate")

    def ready(self, other):
        state = self.status()
        require(
            not state["conflicts"] and state["group_id"] == self.group, "协同身份冲突"
        )
        require(
            state["location_dbs"] == ([DB] if self.name == "source" else []),
            "自有库配置错误",
        )
        peers = self.api("collab/peers")["items"]
        return (
            state["active"]
            and all(
                (state.get(k) or {}).get("state") == "connected"
                for k in ["publisher", "subscriber"]
            )
            and (state.get("watch") or {}).get("last_round_at")
            and len(peers) == 1
            and peers[0]["location"] == other.name
            and not peers[0]["stale"]
        )

    def tasks(self):
        return {
            t["task_id"]: t
            for t in self.api("tasks?limit=100")["tasks"]
            if t.get("dbnum") == DB and t["kind"] == "data_batch"
        }

    def water(self):
        row = next((r for r in self.api("dbnums")["dbnums"] if r["dbnum"] == DB), {})
        return [row.get(k) for k in WATER]

    def settled(self, seq, prior=None):
        tasks = self.tasks()
        ids = set(tasks) - (prior or set())
        require(len(ids) <= 1, "出现重复摄入批次")
        if not ids:
            return None
        key = next(iter(ids))
        state = tasks[key]["state"]
        require(state not in ("failed", "partial", "cancelled"), "模型批次未成功")
        if state != "succeeded" or self.water() != [seq] * 3:
            return None
        t = self.api("tasks/" + key)
        require(
            t["end_sesno"] == seq
            and t["start_sesno"] == (seq if prior is not None else 1)
            and t["detail"]["intent"] == "apply_window",
            "并非预期会话窗口",
        )
        v = t["result"]
        require(
            v["model_verdict"] == "in_sync"
            and not v["room_pending"]
            and v["geometry_completed"],
            "模型或房间尚未完成",
        )
        return {
            "id": key,
            "intent": "apply_window",
            "start": t["start_sesno"],
            "end": seq,
            "water": [seq] * 3,
        }

    def receipt(self, seq, digest, outcome):
        inbox = self.api("collab/inbox")["items"]
        rows = [
            t
            for t in inbox
            if t["group_id"] == self.group
            and t["dbnum"] == DB
            and t["declared_sesno"] == seq
            and t["declared_hash"] == digest
            and t["state"] == "done"
        ]
        if not rows:
            return None
        ids = {t["id"] for t in rows}
        hits = [
            t
            for t in self.api("collab/activity")["landed"]
            if t["inbox_id"] in ids
            and t["from"] == "source"
            and t["outcome"] == outcome
        ]
        require(len(hits) < 2, "重复落盘")
        if not hits:
            return None
        msg = next(t for t in rows if t["id"] == hits[0]["inbox_id"])
        return {
            "via": "manifest" if msg["msg_id"].startswith("manifest:") else "sync",
            "outcome": outcome,
            "increment": hits[0]["increment"],
            "water": hits[0]["water"],
        }


def validate_files(folder, index):
    require(
        folder.is_absolute() and folder.resolve() == folder and folder.is_dir(),
        "样本目录必须为物理绝对路径",
    )
    require(isinstance(index, list) and 4 <= len(index) <= 20, "需要基线和三次以上变更")
    result = []
    for entry in index:
        require(isinstance(entry, dict), "样本清单行格式错误")
        name = entry["file"]
        require(re.fullmatch(r"[a-zA-Z0-9_-]+\.db", name), "样本文件名非法")
        p = folder / name
        require(
            p.resolve() == p
            and p.is_file()
            and p.stat().st_nlink == 1
            and 2048 <= p.stat().st_size <= 64 * 1024**2,
            "样本不是独立的 7998 库文件",
        )
        require(file_hash(p) == entry["sha256"], "样本哈希与清单不符")
        data = p.read_bytes()
        page = int.from_bytes(data[40:44], "big") * 2048
        seq = entry["session"]
        require(
            type(seq) is int
            and seq > 0
            and len(data) % 2048 == 0
            and int.from_bytes(data[8:12], "big") == DB
            and 0 < page < len(data)
            and int.from_bytes(data[page + 12 : page + 16], "big") == seq,
            "库号或会话不符",
        )
        if result:
            old = result[-1]
            require(seq in (old["session"], old["session"] + 1), "会话倒退或跳号")
            if seq == old["session"]:
                before = old["path"].read_bytes()
                require(
                    entry["sha256"] != old["sha256"]
                    and data[:383] == before[:383]
                    and data[384:] == before[384:],
                    "同会话样本只允许登录计数变化",
                )
        result.append(
            {
                "path": p,
                "session": seq,
                "sha256": entry["sha256"],
                "blake": hashlib.blake2b(data).hexdigest(),
            }
        )
    require(
        [i["session"] for i in result[:4]]
        == list(range(result[0]["session"], result[0]["session"] + 4)),
        "前三步必须依次新增、修改、删除",
    )
    return result


def inputs(args, work):
    if args.samples:
        folder = args.samples
        require(
            folder.is_absolute() and folder.resolve() == folder and folder.is_dir(),
            "现场样本必须位于独立物理目录",
        )
        manifest = folder / "index.json"
        require(manifest.is_file() and not manifest.is_symlink(), "样本缺少 index.json")
        meta = json.loads(manifest.read_text())
    else:
        folder = work / "input"
        folder.mkdir()
        code = os.environ.get("AIOS_REPLAY_SSH_HOST")
        config_path = os.environ.get("AIOS_REPLAY_REMOTE_CONFIG")
        require(code and config_path, "缺少远程回放配置")
        meta = {"root": "24382/1135", "child": "24382/1136", "files": []}
        pinned = None
        for seq in range(203, 207):
            path = folder / f"s{seq}.db"
            info = fetch(code, config_path, DB, seq, path, args.fixture, pinned)
            pinned = info["source_sha256"]
            meta["files"].append(
                {"file": path.name, "session": seq, "sha256": info["sha256"]}
            )
    for key in ("root", "child"):
        require(re.fullmatch(r"[0-9]+/[0-9]+", meta[key]), "模型标识格式异常")
    require(meta["root"] != meta["child"], "设备与 BOX 不能相同")
    return validate_files(folder, meta["files"]), meta["root"], meta["child"]


def verify_model(site, root, child, step):
    counts = site.relations(root, child)
    if step == 3:
        view = site.api(
            f"increment-view?dbnum={DB}&a={site.first}&b={site.first + 3}&view=saves&limit=200"
        )
        require(
            view["saves"]["checked"] == 3 and not view.get("next_cursor"),
            "历史保存缺失",
        )
        for obj in (root, child):
            changes = {
                t["category"]
                for t in view["items"]
                if obj in (t.get("new_refno"), t.get("old_refno"))
            }
            require({"added", "modified", "deleted"} <= changes, "目标历史不完整")
        deleted = site.api(
            "model/records", {"generation_root": root, "limit": 50}, deleted_root=True
        )
        require(not deleted["items"] and not deleted.get("truncated"), "删除后仍有模型")
        require(
            counts == {"inst_relate": 0, "room_relate": 0}, "删除后残留模型或房间关系"
        )
        return {"deleted": True, "relations": counts}
    response = site.api("model/records", {"generation_root": root, "limit": 50})
    rows = response["items"]
    require(not response.get("truncated") and len(rows) == 1, "目标模型缺失或重复")
    row = rows[0]
    require(row["generic"] == "BOX" and len(row["insts"]) == 1, "BOX 几何不唯一")
    require(
        row["refno"] == child.replace("/", "_")
        and row["owner"] == root.replace("/", "_"),
        "模型归属错误",
    )
    xyz = [1000, 2000, 500] if step == 1 else [2500, 3000, 800]
    dims = [1000 if step == 1 else 1500, 800, 600]
    require(
        row["world_trans"]["translation"] == xyz
        and row["insts"][0]["transform"]["scale"] == dims,
        "BOX 位置或尺寸错误",
    )
    require(
        row["world_aabb"]
        == {
            "mins": [v - d / 2 for v, d in zip(xyz, dims)],
            "maxs": [v + d / 2 for v, d in zip(xyz, dims)],
        },
        "BOX 包围盒错误",
    )
    require(counts["inst_relate"] == 1, "目标模型持久化成员数错误")
    return {"position": xyz, "size": dims, "relations": counts}


def replay_step(a, b, n, item, prev, history):
    """只写入发送端副本，接收端必须经归档、只读落盘、核对水位。"""
    seq = item["session"]
    repair = seq == prev["session"]
    require(
        file_hash(a.target) == file_hash(b.target) == prev["sha256"],
        "基线文件漂移",
    )
    prior = set(b.tasks())
    source_prior = set(a.tasks())
    if n == 2:
        b.manage("stop")
        require(not b.status()["active"], "未真正停收")
    start = time.monotonic()
    data = item["path"].read_bytes()
    require(hashlib.sha256(data).hexdigest() == item["sha256"], "样本发生变化")
    require(
        a.target.resolve() == a.target and a.target.stat().st_nlink == 1,
        "发送端工作库被替换为链接",
    )
    with a.target.open("r+b") as stream:
        stream.write(data)
        stream.truncate()
        stream.flush()
        os.fsync(stream.fileno())
    if n == 2:
        wait_for(
            "离线期间没有发布",
            lambda: any(
                t["dbnum"] == DB and t["sesno_to"] == seq and t["status"] == "ok"
                for t in a.api("collab/activity")["published"]
            ),
        )
        require(
            file_hash(b.target) == prev["sha256"]
            and set(b.tasks()) == prior
            and b.water() == [seq - 1] * 3
            and not b.status()["active"],
            "离线隔离失败",
        )
        b.manage("activate")
        wait_for("未恢复互认", lambda: b.ready(a) and a.ready(b))
    receipt = wait_for(
        "没有匹配的归档落盘回执",
        lambda: b.receipt(seq, item["blake"], "landed"),
    )
    require(
        b.target.stat().st_mode & 0o222 == 0
        and file_hash(b.target) == file_hash(a.target) == item["sha256"],
        "副本内容或只读保护异常",
    )
    backups = [file_hash(f) for f in b.target.parent.glob(b.target.name + ".bak.*")]
    require(
        sorted(backups) == sorted(history),
        "备份内容丢失或覆盖",
    )
    if repair:
        require(receipt["via"] == "manifest", "同会话修复必须来自清单")
        stamp = a.status()["manifest"]["last_published_at"]
        wait_for(
            "未经过下一轮对账",
            lambda: a.status()["manifest"]["last_published_at"] != stamp,
        )
        require(
            b.water() == [seq] * 3
            and set(b.tasks()) == prior
            and a.water() == [seq] * 3
            and set(a.tasks()) == source_prior
            and not any(
                t["dbnum"] == DB and t["sesno_from"] == seq and t["sesno_to"] == seq
                for t in a.api("collab/activity")["published"]
            ),
            "同会话修复触发重复摄入",
        )
        task = None
    else:
        task = wait_for("接收端三水位未追平", lambda: b.settled(seq, prior))
        wait_for("发送端三水位未追平", lambda: a.settled(seq, source_prior))
        receipt = wait_for("归档未关联增量批次", lambda: matched(b, item, task))
    return {
        "session": seq,
        "sha256": item["sha256"],
        "received_by": receipt["via"],
        "readonly": True,
        "watermarks": b.water(),
        "new_tasks": len(set(b.tasks()) - prior),
        "backups": len(backups),
        "task": task,
        "repair": repair,
        "offline": n == 2,
        "elapsed_s": round(time.monotonic() - start, 3),
    }


def run_pair(args, work, proof):
    samples, root, box = inputs(args, work)
    group = "ams" + secrets.token_hex(10)
    m, ha, da, hb, db = ports(5)
    a = Site(work, "source", group, ha, da)
    b = Site(work, "receiver", group, hb, db)
    first = samples[0]
    proof["input_sha256"] = [t["sha256"] for t in samples]
    seq = first["session"]
    with contextlib.ExitStack() as stack:
        settings = {
            "group_id": group,
            "project_code": "AMS",
            "broker": broker(stack, work, m, group),
            "shared_secret": secrets.token_hex(32),
            "require_signature": True,
            "readonly_copies": True,
            "manifest_interval_secs": 10,
            "detect_interval_secs": 1,
            "backup_keep": len(samples),
            "inbox_max_attempts": 3,
        }
        for site in (a, b):
            site.first = seq
            site.start(stack, args, first["path"])
            print(f"{site.name} 正在追平", flush=True)
            wait_for("基线未完成", lambda current=site: current.settled(seq), 240)
            require(site.api("health")["status"] == "ok", "初始化健康检查失败")
        require(a.member != b.member, "两站实例不能相同")
        print("开始协同配置", flush=True)
        b.configure(settings, [])
        a.configure(settings, [DB])
        wait_for("协同站点未互认", lambda: a.ready(b) and b.ready(a))
        wait_for("同版基线未确认", lambda: b.receipt(seq, first["blake"], "skipped"))
        proof["baseline"] = {"session": seq, "sha256": first["sha256"]}
        require(not any(b.relations(root, box).values()), "目标在基线已存在")
        print(f"基线 {seq} 完成，双站已连接", flush=True)
        for n, item in enumerate(samples[1:], 1):
            row = replay_step(
                a, b, n, item, samples[n - 1], [t["sha256"] for t in samples[:n]]
            )
            if n <= 3:
                row["model"] = verify_model(b, root, box, n)
            proof["steps"].append(row)
            save(args.out / "progress.json", proof)
            print(
                f"会话 {row['session']} 核对通过，备份 {row['backups']} 份", flush=True
            )
        expected = [r["task"]["id"] for r in proof["steps"] if r["task"]]
        require(
            len(expected) == len(set(expected)) and len(b.tasks()) == len(expected) + 1,
            "批次数量不符",
        )
        for site in (b, a):
            require(
                site.water() == [samples[-1]["session"]] * 3
                and len(site.tasks()) == len(expected) + 1,
                "终点三水位或任务数不符",
            )
            state = site.status()
            require(
                not state["conflicts"]
                and not any(
                    state["inbox"][k]
                    for k in (
                        "dead",
                        "quarantined",
                        "retrying",
                        "unavailable",
                        "settlement_pending",
                    )
                ),
                "收件箱异常",
            )
            site.manage("stop")
            site.manage("delete-config")
            require(
                not site.status()["active"]
                and not site.api("collab/config")["configured"],
                "站点未释放",
            )


def matched(site, item, task):
    result = site.receipt(item["session"], item["blake"], "landed")
    if not result or not result["water"]["caught_up"]:
        return None
    inc = result["increment"]
    require(
        inc
        and inc["task_id"] == task["id"]
        and inc["state"] == "done"
        and inc["start_sesno"] == inc["end_sesno"] == item["session"]
        and all(
            result["water"][k] == item["session"] for k in ["file", "applied", "model"]
        ),
        "落盘和模型任务不匹配",
    )
    return result


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    for opt in ("source", "out", "surreal"):
        parser.add_argument("--" + opt, required=True, type=Path)
    parser.add_argument(
        "--samples", type=Path, help="现场样本目录，省略时通过 SSH 取 203 到 206"
    )
    parser.add_argument(
        "--server", type=Path, default=REPO / "target/debug/aios-database"
    )
    parser.add_argument(
        "--fixture", type=Path, default=REPO / "target/debug/db_session_fixture"
    )
    args = parser.parse_args()
    require(
        sys.platform == "darwin" and sys.version_info >= (3, 11),
        "需要 macOS 及 Python 3.11 以上",
    )
    args.resource = REPO / "resource/surreal"
    if not args.resource.is_dir():
        args.resource = REPO.parent / "vendor/old-aios-core/resource/surreal"
    before = check_shadow(args.source, args.out)
    require(
        args.resource.is_dir()
        and args.server.is_absolute()
        and args.server.is_file()
        and args.surreal.is_absolute()
        and args.surreal.is_file(),
        "缺少程序或数据库资源",
    )
    require(
        all(shutil.which(t) for t in ("mosquitto", "mosquitto_passwd")),
        "缺少 Mosquitto 工具",
    )
    version = subprocess.check_output([args.surreal, "version"], text=True, timeout=15)
    require("2.1.4" in version and "45013fc9" in version, "数据库版本不匹配")
    if args.samples:
        require(
            not args.out.is_relative_to(args.samples.resolve()), "证据目录不能写入样本"
        )
    else:
        require(args.fixture.is_absolute() and args.fixture.is_file(), "缺少会话夹具")
    args.out.mkdir(mode=0o700, parents=True)
    proof = {
        "passed": False,
        "steps": [],
        "server_sha256": file_hash(args.server),
        "input": "captures" if args.samples else "ssh",
        "transport": "mac-loopback-mqtt-http",
    }
    try:
        with tempfile.TemporaryDirectory(dir=args.out, prefix="stations-") as folder:
            run_pair(args, Path(folder), proof)
        proof["passed"] = True
    finally:
        proof["source_preserved"] = (
            check_shadow(args.source, args.out / "unused") == before
        )
        proof["passed"] = proof["passed"] and proof["source_preserved"]
        save(args.out / "result.json", proof)
        require(proof["source_preserved"], "影子模板发生变化")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TimeoutError) as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
    except (
        OSError,
        KeyError,
        TypeError,
        IndexError,
        subprocess.SubprocessError,
        RuntimeError,
    ) as error:
        line = traceback.extract_tb(error.__traceback__)[-1].lineno
        print(
            f"回放失败，异常类型 {type(error).__name__}，位置 {line}", file=sys.stderr
        )
        sys.exit(1)
