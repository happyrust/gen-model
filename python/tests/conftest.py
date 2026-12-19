# -*- coding: utf-8 -*-
"""绑定测试的进程级编排（两条轨：离线档 + 在线档）。

一个 pytest 进程 = 一个 aios_db 绑定实例 = 一次 full_init：配置是进程级
OnceCell、SUL_DB 是全局连接，所以 SurrealDB 实例与执行层初始化都做成 session
夹具。

两条轨：

- **离线档**（`-m offline`）：只吃仓内 issue-019 夹具与打桩 HTTP 服务，不连
  SurrealDB、不碰项目目录、不做任何初始化——CI 唯一能跑的一档。
- **在线档**（默认全跑）：对 conftest 自起的一次性 rocksdb SurrealDB 跑净窗口 A/B、
  回退重初始化等要真库的用例，需要 `bin/surreal.exe` 与 testbed 项目副本。

隔离与残留纪律：
- SurrealDB 用 bin/surreal.exe（fork 2.1.4）的一次性 rocksdb 实例 @8071，数据在
  target/pytest-surreal 下、session 前后清空；进程放进 Windows Job，提交内存硬上限
  默认 2048 MB（AIOS_PYTEST_SURREAL_MEM_MB），结束时打印峰值。内存后端只增不还，
  反复整库重建会涨到 7 GB 以上，所以不再用。8009 / 8019 / 9099 一概不碰。端口被占
  直接 skip 并说明。
- full_init 的 load_project_tree_verified / 空间树落盘会在仓库根写
  accel_tree_{project}.bin(.meta.json)——与真实项目树文件同名。session 开始前
  把已存在的挪到 .bak-roomtest，结束后删掉测试产物并挪回来，谁的都不毁。
- full_init 拿 testbed 项目副本的单实例锁：测试期间勿并行跑 testbed 脚本。
"""

from __future__ import annotations

import ctypes
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

import pytest

# 执行链（execute_manual → worker → 解析/生成）在默认 2MB 的线程栈上会溢出
# （2026-08-13 Rust live 同样现象），testbed 脚本的惯例就是先抬栈再 full_init。
# 必须在 aios_db 首次初始化（创建 tokio 运行时线程）之前生效，所以放在
# conftest 导入期而不是任何 fixture 里。
os.environ.setdefault("RUST_MIN_STACK", "16777216")

TESTS = Path(__file__).resolve().parent
REPO_ROOT = TESTS.parents[1]
CONFIG = Path(os.environ.get("AIOS_ROOMTEST_CONFIG", TESTS / "DbOption-roomtest")).resolve()
CI_CONFIG = TESTS / "DbOption-ci"
SURREAL_EXE = REPO_ROOT / "bin" / "surreal.exe"
SURREAL_PORT = 8071
# 在线档默认 rocksdb，与部署同档；数据目录在 ./target 下（已忽略），session 前后清空。
SURREAL_DATA_DIR = REPO_ROOT / "target" / "pytest-surreal" / f"rocksdb-{SURREAL_PORT}"
# 数据库进程提交内存硬上限（MB），AIOS_PYTEST_SURREAL_MEM_MB 可覆写，0 = 不设上限只记峰值。
SURREAL_MEMORY_LIMIT_MB = int(os.environ.get("AIOS_PYTEST_SURREAL_MEM_MB", "2048"))
# RocksDB 缓存要装进上面的上限：512 MiB block cache + 2×64 MiB memtable，其余留给
# SurrealDB 自身。同名环境变量已设时以环境变量为准。
SURREAL_ROCKSDB_ENV = {
    "SURREAL_ROCKSDB_BLOCK_CACHE_SIZE": str(512 << 20),
    "SURREAL_ROCKSDB_WRITE_BUFFER_SIZE": str(64 << 20),
    "SURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER": "2",
    "SURREAL_ROCKSDB_MAX_OPEN_FILES": "256",
    "SURREAL_ROCKSDB_BACKGROUND_FLUSH": "true",
}
MESH_DIR = TESTS / ".meshes"

if os.environ.get("AIOS_NET_AB") == "1" and "GEN_MODEL_RUN_DIR" not in os.environ:
    os.environ["GEN_MODEL_RUN_DIR"] = tempfile.mkdtemp(prefix="aios-net-ab-run-")

# aios_client.py 是 python/ 下的单文件模块，不在包里；pytest 只会把用例自己的
# 目录（python/tests）放进 sys.path。
sys.path.insert(0, str(TESTS.parent))

# 本进程认定的那一份配置，由 pytest_collection_modifyitems 按选中集合裁定。
_SESSION_CONFIG: Path = CI_CONFIG


def pytest_collection_modifyitems(config, items):
    """裁定本进程唯一的一份 DbOption（OnceCell，换库只能换进程）。

    只要选中集合里有非 offline 用例，就必须用 roomtest 配置——它要连 8071。
    离线用例在任何一份合法配置下都成立（纯文件解析只读全局 debug 选项），
    所以让给在线档，避免两轨互斥、非要分两次跑。
    """
    global _SESSION_CONFIG
    _SESSION_CONFIG = (
        CONFIG if any("offline" not in item.keywords for item in items) else CI_CONFIG
    )


@pytest.fixture(scope="session")
def configured():
    """进程内唯一一次 `set_config`，返回 `aios_db` 模块（不连库、不初始化）。"""
    import aios_db

    aios_db.set_config(str(_SESSION_CONFIG))
    return aios_db

# 与 DbOption-roomtest.toml 的 project_name 对应的空间树产物（写在仓库根 = cwd）。
#
# 三个都要列：V2 单文件快照 `.snapshot` 是现行介质，`.bin` + `.meta.json` 是
# 一次性迁移候选（旧格式，读侧仍认）。漏掉 `.snapshot` 的后果最重——测试对着
# 一次性内存库算出的快照会**顶掉真项目的快照**；漏掉旧两件只是留下过期文件
# （对不上指纹即重建），代价小得多。介质再演进时这张表要跟着加。
TREE_ARTIFACTS = [
    REPO_ROOT / "accel_tree_AvevaMarineSample.snapshot",
    REPO_ROOT / "accel_tree_AvevaMarineSample.bin",
    REPO_ROOT / "accel_tree_AvevaMarineSample.meta.json",
]
BACKUP_SUFFIX = ".bak-roomtest"


def _preload_net_ab_baseline() -> tuple[Path, Path] | None:
    """Install issue-019 @24 before full_init pins the project sources."""
    if os.environ.get("AIOS_NET_AB") != "1":
        return None

    db_file = (
        REPO_ROOT
        / "python"
        / "testbed"
        / "projects"
        / "AvevaMarineSample"
        / "ams000"
        / "ams8000_0001"
    )
    fixture = (
        REPO_ROOT
        / "tests"
        / "fixtures"
        / "issues"
        / "issue-019-cross-session-parent-child-delete"
    )
    manifest = json.loads((fixture / "manifest.json").read_text("utf-8"))
    baseline = next(row for row in manifest["snapshots"] if row["role"] == "baseline")
    archive = fixture / manifest["archive"]["path"]
    with zipfile.ZipFile(archive) as packed:
        baseline_bytes = packed.read(baseline["path"])

    backup_fd, backup_name = tempfile.mkstemp(prefix="aios-net-ab-original-", dir=TESTS)
    os.close(backup_fd)
    backup = Path(backup_name)
    backup.write_bytes(db_file.read_bytes())
    swap = db_file.with_name(f"{db_file.name}.net-ab-swap")
    swap.write_bytes(baseline_bytes)
    os.replace(swap, db_file)
    return db_file, backup


def _restore_net_ab_source(preloaded: tuple[Path, Path] | None) -> None:
    if preloaded is None:
        return
    db_file, backup = preloaded
    # 仅在本进程已经导入 aios_db 时放句柄。释放失败不跳过还原；
    # 文件若仍被占，os.replace 照旧抛 PermissionError。
    pending = sys.exc_info()[1]
    release_error = None
    aios_db = sys.modules.get("aios_db")
    if aios_db is not None:
        try:
            aios_db.incr.release_source_handles()
        except Exception as error:
            release_error = error
    os.replace(backup, db_file)
    if release_error is not None and pending is None:
        raise release_error


def _port_in_use(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.settimeout(0.5)
        return probe.connect_ex(("127.0.0.1", port)) == 0


class _BasicLimit(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_int64),
        ("PerJobUserTimeLimit", ctypes.c_int64),
        ("LimitFlags", ctypes.c_uint32),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", ctypes.c_uint32),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", ctypes.c_uint32),
        ("SchedulingClass", ctypes.c_uint32),
    ]


class _ExtendedLimit(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", _BasicLimit),
        ("IoInfo", ctypes.c_uint64 * 6),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


_JOB_EXTENDED_LIMIT_INFORMATION = 9
_JOB_LIMIT_PROCESS_MEMORY = 0x100
_JOB_LIMIT_KILL_ON_JOB_CLOSE = 0x2000


def _cap_process_memory(proc: subprocess.Popen, limit_mb: int):
    """把 surreal 放进 Windows Job：提交内存硬上限 + 句柄关闭即杀；返回 job 句柄。

    超限时 surreal 的分配直接失败、进程退出，用例随之报连接错误——宁可红也不让它
    悄悄吃满整机。limit_mb=0 只建 job 记峰值、不设上限。非 Windows 返回 None。
    """
    if os.name != "nt":
        return None
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateJobObjectW.restype = ctypes.c_void_p
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())
    info = _ExtendedLimit()
    info.BasicLimitInformation.LimitFlags = _JOB_LIMIT_KILL_ON_JOB_CLOSE
    if limit_mb > 0:
        info.BasicLimitInformation.LimitFlags |= _JOB_LIMIT_PROCESS_MEMORY
        info.ProcessMemoryLimit = limit_mb << 20
    if not kernel32.SetInformationJobObject(
        ctypes.c_void_p(job), _JOB_EXTENDED_LIMIT_INFORMATION,
        ctypes.byref(info), ctypes.sizeof(info),
    ):
        raise ctypes.WinError(ctypes.get_last_error())
    if not kernel32.AssignProcessToJobObject(ctypes.c_void_p(job), ctypes.c_void_p(int(proc._handle))):
        raise ctypes.WinError(ctypes.get_last_error())
    return job


def _job_peak_memory_mb(job) -> int | None:
    if job is None:
        return None
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    info = _ExtendedLimit()
    if not kernel32.QueryInformationJobObject(
        ctypes.c_void_p(job), _JOB_EXTENDED_LIMIT_INFORMATION,
        ctypes.byref(info), ctypes.sizeof(info), None,
    ):
        return None
    return info.PeakProcessMemoryUsed >> 20


def _wait_port(port: int, timeout: float = 30.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if _port_in_use(port):
            return True
        time.sleep(0.2)
    return False


@pytest.fixture(scope="session")
def surreal():
    """一次性 rocksdb SurrealDB @8071，内存受 Job 硬上限约束；session 结束杀进程并删数据目录。"""
    if not SURREAL_EXE.exists():
        pytest.skip(f"缺 {SURREAL_EXE}（仓库自带 fork 2.1.4 服务端）")
    if _port_in_use(SURREAL_PORT):
        pytest.skip(
            f"127.0.0.1:{SURREAL_PORT} 已被占用——先停掉占用者（可能是上次没清理的"
            " surreal，或有人手动起了 8071）"
        )
    log_path = TESTS / ".surreal-roomtest.log"
    shutil.rmtree(SURREAL_DATA_DIR, ignore_errors=True)
    SURREAL_DATA_DIR.parent.mkdir(parents=True, exist_ok=True)
    env = {**SURREAL_ROCKSDB_ENV, **os.environ}
    with open(log_path, "w", encoding="utf-8") as log:
        proc = subprocess.Popen(
            [
                str(SURREAL_EXE),
                "start",
                "--user", "root",
                "--pass", "root",
                "--bind", f"127.0.0.1:{SURREAL_PORT}",
                f"rocksdb:{SURREAL_DATA_DIR}",
            ],
            cwd=str(REPO_ROOT),
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    job = _cap_process_memory(proc, SURREAL_MEMORY_LIMIT_MB)
    if not _wait_port(SURREAL_PORT):
        proc.kill()
        proc.wait()
        pytest.skip(f"SurrealDB 没能在 30s 内监听 {SURREAL_PORT}，日志见 {log_path}")
    yield proc
    exit_code = proc.poll()
    peak_mb = _job_peak_memory_mb(job)
    proc.kill()
    proc.wait()
    report = (
        f"[surreal@{SURREAL_PORT}] rocksdb peak_commit={peak_mb} MB"
        f" limit={SURREAL_MEMORY_LIMIT_MB or 'off'} MB exited_early={exit_code is not None}"
    )
    with open(log_path, "a", encoding="utf-8") as log:
        log.write(report + "\n")
    sys.__stderr__.write("\n" + report + "\n")
    shutil.rmtree(SURREAL_DATA_DIR, ignore_errors=True)


def _shelve_existing_tree_files() -> list[tuple[Path, Path]]:
    shelved = []
    for artifact in TREE_ARTIFACTS:
        if artifact.exists():
            backup = artifact.with_name(artifact.name + BACKUP_SUFFIX)
            backup.unlink(missing_ok=True)
            artifact.rename(backup)
            shelved.append((backup, artifact))
    return shelved


def _restore_tree_files(shelved: list[tuple[Path, Path]]) -> None:
    # 先删测试期间写出的产物（对着内存库的指纹，对真库毫无意义），再把原件挪回。
    for artifact in TREE_ARTIFACTS:
        artifact.unlink(missing_ok=True)
    for backup, original in shelved:
        backup.rename(original)


@pytest.fixture(scope="session")
def binding(surreal, configured):
    """full_init 一次（配置由 `configured` 钉死，本档必须是 roomtest 那份）。"""
    if _SESSION_CONFIG != CONFIG:
        pytest.skip(f"本进程的配置是 {_SESSION_CONFIG.name}，在线档要 {CONFIG.name}")
    MESH_DIR.mkdir(exist_ok=True)
    shelved = _shelve_existing_tree_files()
    preloaded = _preload_net_ab_baseline()
    try:
        # force=True：沙箱与在跑服务只是**工程重名**，不是真冲突——库是本
        # conftest 自起的 8071 内存实例、锁在 testbed 项目副本根、mesh 在
        # tests/.meshes，三条资源全独立。full_init 的活服务探测在服务端报
        # sul_db.endpoint（0.1.19+ 的 /health）时能自己分清「同工程、不同库」，
        # 但本机 9099 还跑着 0.1.13 的老部署包，不报端点 → 探测按最坏情况拦，
        # 沙箱仍被误伤。等同机部署全部升到带 endpoint 的版本，这个 force 可撤。
        configured.full_init(cwd=str(REPO_ROOT), force=True)
        yield configured
    finally:
        _restore_tree_files(shelved)
        _restore_net_ab_source(preloaded)

