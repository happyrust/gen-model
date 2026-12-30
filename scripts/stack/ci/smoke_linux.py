"""Exercise the shipped HD tarball as an unprivileged user with a fresh PortableBlank."""
import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import json
import ipaddress
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from zipfile import ZipFile

from monitor_archive import verify_linux
from prepare_monitor import require, sha256

LOOPBACK = str(ipaddress.IPv4Address(0x7f000001))
FIXTURE = Path(__file__).resolve().parents[3] / "tests/fixtures/e3d-blank-project/PortableBlank.zip"
ROLES = {"agent": "deploy-agent", "database": "database", "backend": "backend",
         "rs_server": "rs-server", "frontend": "nginx"}


def ports():
    with ExitStack() as stack:
        bound = {}
        for name in ROLES:
            sock = stack.enter_context(socket.socket())
            sock.bind((LOOPBACK, 0))
            sock.listen()
            bound[name] = sock.getsockname()[1]
        return bound


def listeners(portmap):
    lines = subprocess.check_output(["ss", "-Hltpn"], text=True).splitlines()
    matches = {}
    for line in lines:
        host, port = line.split()[3].rsplit(":", 1)
        if int(port) in portmap.values():
            require(host == LOOPBACK, "Unexpected network exposure")
            matches[int(port)] = [int(pid) for pid in re.findall(r"pid=(\d+)", line)]
    return matches


def configure(site, project, portmap):
    config = site / "stack.toml"
    template = site / "stack.default.toml"
    require(config.read_bytes() == template.read_bytes(), "First run changed defaults")
    text = config.read_text(encoding="utf-8")
    defaults = tomllib.loads(text)
    def set_key(key, value, source):
        result, count = re.subn("^" + key + r"\s*=.*$", lambda _: key + " = " + json.dumps(value),
                                source, count=1, flags=re.MULTILINE)
        require(count == 1, f"Missing {key}")
        return result
    for key, value in (("e3d_root", str(project)), ("name", "PortableBlank"),
                       ("loopback_only", True)):
        text = set_key(key, value, text)
    for name, port in portmap.items():
        if name == "agent":
            continue
        original = str(defaults[name]["port"])
        text, count = re.subn(r"^port\s*=\s*" + original + r"\b.*$", f"port = {port}", text, flags=re.MULTILINE)
        require(count == 1, "Expected unique service port")
    text = text.replace("[database]\n", "[database]\nmemory_limit_mb = 0\n")
    text += "\n[database.env]\nSURREAL_ROCKSDB_BLOCK_CACHE_SIZE = 33554432\nSURREAL_ROCKSDB_WRITE_BUFFER_SIZE = 8388608\nSURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER = 2\n"
    data = tomllib.loads(text)
    require(data["listen"]["loopback_only"] and data["project"]["name"] == "PortableBlank"
            and all(data[k]["port"] == p for k, p in portmap.items() if k != "agent"), "Fixture settings invalid")
    config.write_text(text, encoding="utf-8")
    gui = site / "run/gui"
    gui.mkdir(parents=True, exist_ok=True)
    (gui / "agent.toml").write_text(f'listen = "{LOOPBACK}:{portmap["agent"]}"\n')


def exercise(site, project, manifest, work):
    portmap = ports()
    components = {c["id"]: c for c in manifest["components"]}
    def stack(cmd, expected=0, timeout=180):
        with (work / (cmd + ".log")).open("wb") as log:
            code = subprocess.run(["./stack.sh", cmd], cwd=site, stdout=log, stderr=subprocess.STDOUT,
                                  timeout=timeout).returncode
        require(code == expected, f"stack {cmd} returned {code}")
    def request(key, path, auth=False, raw=False):
        headers = {}
        if auth:
            token = (site / "run/gui/agent.token").read_text().strip()
            require(token, "Missing monitor identity")
            headers["Authorization"] = "Bearer " + token
        url = "http://" + LOOPBACK + ":" + str(portmap[key]) + path
        req = urllib.request.Request(url, headers=headers)
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=35) as res:
            buf = res.read()
            return buf if raw else json.loads(buf)
    require(not (site / "stack.toml").exists(), "Package contains a site config")
    stack("up", 2)
    require(not listeners(portmap), "Unexpected service before configuration")
    configure(site, project, portmap)
    stack("doctor")
    agent = None
    attempted = False
    clean = False
    try:
        agent = subprocess.Popen(["./deploy-dash-agent", "--root", str(site),
                                  "--listen", LOOPBACK + ":" + str(portmap["agent"])],
                                 cwd=site, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
        for _ in range(90):
            require(agent.poll() is None, "Agent exited during startup")
            try:
                info = request("agent", "/v1/info", auth=True)
                break
            except (OSError, ValueError):
                time.sleep(.4)
        else:
            raise RuntimeError("Agent timeout")
        require(not info["mock"] and Path(info["root"]) == site and
                info["agent_version"] == components["deploy-agent"]["version"], "Wrong agent")
        try:
            request("agent", "/v1/status")
        except urllib.error.HTTPError as error:
            require(error.code in (401, 403), "Unexpected unauthenticated response")
        else:
            raise ValueError("Unauthenticated monitor access")
        require(len(request("agent", "/", raw=True)) > 1000, "Dashboard not embedded")
        attempted = True
        stack("up", timeout=1050)
        sockets = listeners(portmap)
        for name, role in ROLES.items():
            component = components[role]
            path = site / component["path"]
            pids = sockets.get(portmap[name], [])
            require(pids and all((Path("/proc") / str(pid) / "exe").resolve() == path for pid in pids)
                    and sha256(path) == component["sha256"], f"Wrong process: {role}")
        health = request("backend", "/api/v1/health")
        require(health.get("mode") != "setup" and health["sul_db"]["connected"]
                and health["build_id"] == components["backend"]["build_id"], "Backend not ready")
        essential = health["essential_data"]
        require(essential["total"] == essential["reached"] > 0 and not essential["failed"], "Incomplete fixture")
        require(b"2.1.4" in request("database", "/version", raw=True), "Unexpected database")
        meta = request("rs_server", "/api/metadata/meta")
        server = components["rs-server"]
        require(server["branch"] == "develop" and server["project_variant"] == "hd", "Wrong HD service")
        require("projectVariant" not in meta or meta["projectVariant"] == "hd", "Wrong metadata variant")
        require(meta["project"]["name"] == "PortableBlank"
                and meta["database"]["address"].endswith(":" + str(portmap["database"])), "Wrong metadata")
        require(b'id="app"' in request("rs_server", "/assets/metadata/index.html", raw=True), "Missing metadata UI")
        require(b'id="app"' in request("frontend", "/", raw=True) and
                request("frontend", "/api/v1/health")["build_id"] == health["build_id"], "Wrong proxy")
        for role in ("backend", "rs_server"):
            js = request(role, "/pkg/rs-plant.js", raw=True)
            require(len(js) > 500 and b"<html" not in js[:160].lower(), "Missing Plant UI")
        stack("smoke", timeout=270)
        stack("down", timeout=240)
        attempted = False
        clean = True
    finally:
        try:
            if attempted:
                stack("down", timeout=240)
        finally:
            if agent is not None and agent.poll() is None:
                agent.terminate()
                agent.wait(timeout=25)
            for _ in range(60):
                if not listeners(portmap):
                    break
                time.sleep(.25)
            require(not listeners(portmap), "Test ports still occupied")
    require(clean, "Unclean shutdown")
    return {"backend": health["build_id"], "essential_libraries": essential["reached"],
            "rs_commit": components["rs-server"]["commit"], "fixture": "PortableBlank",
            "checks": ["agent-auth", "dashboard", "process-hashes", "database-loopback", "backend-connected",
                       "essential-data", "metadata-hd", "nginx-proxy", "plant-ui", "shutdown", "strict-smoke"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--windows", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    require(os.geteuid() != 0, "Run the isolated release test as a regular user")
    require(sha256(FIXTURE) == "437849877e79665155963206793bfb6c775777fdb3e48bb4f424276165f2753b", "Fixture changed")
    require(not args.output.exists(), "Smoke report already exists")
    with tempfile.TemporaryDirectory(dir=args.work.resolve()) as folder:
        work = Path(folder)
        site = work / "deploy"
        manifest = verify_linux(args.package, site, args.windows.read_bytes())
        project = work / "projects"
        with ZipFile(FIXTURE) as z:
            z.extractall(project)
        report = exercise(site, project, manifest, work)
        report.update(package=args.package.name, sha256=sha256(args.package),
                      checked_at=datetime.now(timezone.utc).isoformat())
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print("PortableBlank verified", args.package.name, report["checks"])


if __name__ == "__main__":
    main()
