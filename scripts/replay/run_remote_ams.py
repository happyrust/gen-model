#!/usr/bin/env python3
"""Mac 端按已部署的 AMS 工程回放 1112 和 7998，使用独立数据库和临时工程。"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from remote_ams import file_hash, require

REPO = Path(__file__).resolve().parents[2]
TEST = "remote::ams_dual_site"
REMOTE_FILES = ("ams1112_0001", "ams7998_0001")


def check_shadow(source, evidence):
    require(
        source.is_absolute() and source.resolve() == source,
        "请传入影子工程的物理绝对路径",
    )
    marker = source / ".increment-shadow"
    require(
        marker.is_file() and not marker.is_symlink(),
        "缺少独立工程标记 .increment-shadow",
    )
    require(
        evidence.is_absolute() and evidence.resolve() == evidence,
        "证据目录需要物理绝对路径",
    )
    require(not evidence.exists(), "证据目录已存在，请为此次运行指定新目录")
    for root in (source, REPO):
        require(not evidence.is_relative_to(root), "证据目录必须位于工程和仓库外")
    for entry in source.rglob("*"):
        require(
            not entry.is_symlink() and (entry.is_dir() or entry.is_file()),
            "工程包含链接或特殊文件",
        )
    db = source / "AvevaMarineSample/ams000"
    for name in (*REMOTE_FILES, "amssys"):
        path = db / name
        require(path.is_file() and path.stat().st_nlink == 1, f"缺少独立库文件 {name}")
    return {name: file_hash(db / name) for name in REMOTE_FILES}


def verify_result(receipt):
    require(
        receipt.get("passed") is True and receipt.get("restored") is True,
        "验收或恢复未成功",
    )
    require(receipt.get("group_override") is False, "不能使用覆盖后的生成分组")
    require(
        receipt.get("members", 0) > 0
        and receipt.get("rooms", {}).get("room_relate", 0) > 0,
        "模型成员或房间关系缺失",
    )
    steps = receipt["steps"]
    require(
        [(s["dbnum"], s["target"]) for s in steps]
        == [(1112, 721), (7998, 204), (7998, 205), (7998, 206)],
        "数据窗口缺失或乱序",
    )
    require(len({s["task_id"] for s in steps}) == len(steps), "重复任务回执")
    for s in steps:
        require(
            s["state"] == "succeeded"
            and s["target"] == s["file"] == s["applied"] == s["model"],
            "任务未成功或水位未追平",
        )
    transfers = receipt["transfers"]
    require(
        [(m["dbnum"], m["target"]) for m in transfers]
        == [(1112, 720), (7998, 203)] + [(s["dbnum"], s["target"]) for s in steps],
        "远端取样不完整",
    )
    for db in (1112, 7998):
        require(
            len({m["source_sha256"] for m in transfers if m["dbnum"] == db}) == 1,
            "回放期间源文件有变化",
        )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "--source", type=Path, required=True, help="已标记 .increment-shadow 的只读模板"
    )
    p.add_argument("--out", type=Path, required=True, help="仓库外的新目录")
    p.add_argument(
        "--surreal", type=Path, required=True, help="项目配套的本机 SurrealDB"
    )
    p.add_argument(
        "--built", action="store_true", help="复用本工作树已构建的后端与夹具"
    )
    args = p.parse_args()
    require(
        sys.platform == "darwin" and sys.version_info >= (3, 11),
        "需要 macOS 和 Python 3.11 以上",
    )
    for name in ("AIOS_REPLAY_SSH_HOST", "AIOS_REPLAY_REMOTE_CONFIG"):
        require(os.environ.get(name), f"缺少 {name}")
    source, out = args.source, args.out
    before = check_shadow(source, out)
    require(args.surreal.is_absolute() and args.surreal.is_file(), "缺少本机数据库程序")
    version = subprocess.check_output(
        [args.surreal, "version"], text=True, timeout=15
    ).strip()
    require(
        "2.1.4" in version and "45013fc9" in version, "SurrealDB 与项目锁定版本不匹配"
    )
    out.mkdir(mode=0o700, parents=True)
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("AIOS_", "DB_OPTION", "PLANT_", "SURREAL_"))
    }
    env.update(
        {
            k: os.environ[k]
            for k in ("AIOS_REPLAY_SSH_HOST", "AIOS_REPLAY_REMOTE_CONFIG")
        }
    )
    env.update(
        PYTHONDONTWRITEBYTECODE="1",
        AIOS_REPLAY_PYTHON=sys.executable,
        AIOS_REPLAY_SURREAL_EXE=str(args.surreal),
        AIOS_REPLAY_EVIDENCE=str(out / "evidence"),
    )
    server = REPO / "target/debug/aios-database"
    fixture = REPO / "target/debug/db_session_fixture"
    if not args.built:
        subprocess.run(
            [
                "forge",
                "build",
                "--locked",
                "-p",
                "aios-server",
                "--bin",
                "aios-database",
                "-p",
                "aios-probes",
                "--bin",
                "db_session_fixture",
            ],
            cwd=REPO,
            env=env,
            check=True,
        )
    require(server.is_file() and fixture.is_file(), "后端或夹具不存在")
    env.update(AIOS_REPLAY_SERVER_EXE=str(server), AIOS_REPLAY_FIXTURE_EXE=str(fixture))
    require(shutil.disk_usage(out).free >= 2 * 1024**3, "本次运行的可用空间不足 2 GiB")
    receipt = {
        "revision": subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=REPO, text=True
        ).strip(),
        "source": before,
        "surreal": version,
        "server_sha256": file_hash(server),
        "fixture_sha256": file_hash(fixture),
        "passed": False,
    }
    try:
        with tempfile.TemporaryDirectory(dir=out, prefix="work-") as temp:
            shadow = Path(temp) / "shadow"
            subprocess.run(["cp", "-cR", source, shadow], check=True)
            require(
                check_shadow(shadow, out / "evidence") == before,
                "工作副本与原模板不一致",
            )
            env["AIOS_REPLAY_PROJECT_ROOT"] = str(shadow)
            with (out / "run.log").open("x") as log:
                result = subprocess.run(
                    [
                        "forge",
                        "test",
                        "--locked",
                        "-p",
                        "aios-database",
                        "--test",
                        "increment_replay",
                        "--",
                        TEST,
                        "--exact",
                        "--ignored",
                        "--nocapture",
                        "--test-threads=1",
                    ],
                    cwd=REPO,
                    env=env,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=False,
                )
            require(result.returncode == 0, "回放失败，请查看本轮 run.log")
            require(
                "test result: ok. 1 passed; 0 failed;" in (out / "run.log").read_text(),
                "未实际执行双库回放",
            )
            result_path = out / "evidence/result.json"
            data = json.loads(result_path.read_text())
            verify_result(data)
            require(check_shadow(shadow, out / "unused") == before, "临时工程未恢复")
            receipt["evidence_sha256"] = file_hash(result_path)
            receipt["passed"] = True
    finally:
        receipt["source_preserved"] = check_shadow(source, out / "unused") == before
        receipt["binaries_preserved"] = (
            file_hash(server) == receipt["server_sha256"]
            and file_hash(fixture) == receipt["fixture_sha256"]
        )
        receipt["passed"] &= (
            receipt["source_preserved"] and receipt["binaries_preserved"]
        )
        (out / "summary.json").write_text(json.dumps(receipt, indent=2) + "\n")
    require(receipt["passed"], "输入或回执不一致")
    print("双库异地回放通过", out / "evidence/result.json")


if __name__ == "__main__":
    os.umask(0o077)
    main()
