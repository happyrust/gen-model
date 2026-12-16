"""Python 测试统一使用官方 4.0.2 和临时目录。"""

from __future__ import annotations

import json
import os
import re
import secrets
import socket
import subprocess
import time
from pathlib import Path

EXE = Path(os.environ.get(
    "AIOS_SURREAL_EXE", Path(__file__).resolve().parents[2] / "bin" / "surreal.exe"
)).resolve()
LOOPBACK = socket.inet_ntoa(socket.INADDR_LOOPBACK.to_bytes(4, "big"))


def check_version() -> None:
    version = subprocess.check_output([str(EXE), "version"], text=True, timeout=15)
    release = version.strip().partition(" ")[0].split("+", 1)[0].removeprefix("surrealdb-")
    if release != "4.0.2":
        raise RuntimeError(f"需要官方 SurrealDB 4.0.2，实际为 {version.strip()}")


def write_config(directory: Path, template: Path, **fields) -> Path:
    if not template.is_file():
        template = Path(f"{template}.toml")
    text = template.read_text(encoding="utf-8")
    for key, value in fields.items():
        text, count = re.subn(
            rf"(?m)^[ \t]*{re.escape(key)}[ \t]*=.*$",
            lambda _: f"{key} = {json.dumps(value, ensure_ascii=False)}",
            text,
        )
        if count != 1:
            raise ValueError(f"{template} 应恰有一项 {key}")
    path = directory / "secrets.env"
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w",
                   encoding="utf-8") as file:
        file.write(text)
    # Core 可直接读取 secrets.env，扩展配置加载器按后缀识别 TOML。
    # 同一临时目录内只写一份凭据，两个入口共用同一文件和权限。
    config = directory / "DbOption.toml"
    config.hardlink_to(path)
    return config


class Sandbox:
    """调用方持有临时目录，负责在停止进程后清理。"""

    def __init__(self, directory: Path, port: int = 0):
        self.directory = directory
        with socket.socket() as sock:
            sock.bind((LOOPBACK, port))
            self.port = sock.getsockname()[1]
        self.env = {
            "SURREAL_BIND": f"{LOOPBACK}:{self.port}",
            "SURREAL_USER": "test_" + secrets.token_hex(8),
            "SURREAL_PASS": secrets.token_urlsafe(32),
        }

    def config(self, template: Path, **overrides) -> Path:
        """DbOption 在首读时缓存，须在加载绑定前准备好进程专用配置。"""
        return write_config(
            self.directory, template,
            v_ip=LOOPBACK, v_port=self.port, v_user=self.env["SURREAL_USER"],
            v_password=self.env["SURREAL_PASS"], **overrides,
        )

    def start(self, *, memory: bool = False) -> subprocess.Popen:
        check_version()
        env = {
            "SURREAL_SURREALKV_BLOCK_CACHE_CAPACITY": str(512 << 20),
            "SURREAL_SURREALKV_MAX_MEMTABLE_SIZE": str(128 << 20),
            "SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE": "0",
            **os.environ,
            **self.env,
        }
        store = "memory" if memory else "surrealkv://test-db"
        with (self.directory / "server.log").open("w", encoding="utf-8") as log:
            return subprocess.Popen(
                [str(EXE), "start", "--log", "warn", store], cwd=self.directory, env=env,
                stdout=log, stderr=subprocess.STDOUT,
            )

    def wait_ready(self, proc: subprocess.Popen, timeout: float = 30.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"SurrealDB 启动失败，退出码 {proc.returncode}")
            try:
                with socket.create_connection((LOOPBACK, self.port), timeout=0.5):
                    return
            except OSError:
                time.sleep(0.1)
        raise TimeoutError("临时 SurrealDB 启动超时")


def stop(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
