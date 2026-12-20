"""Check the Windows HH monitor delivery before handing it to users."""

import argparse
import hashlib
import json
import re
import sys
import tomllib
from pathlib import Path
from zipfile import BadZipFile, ZipFile


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(stream):
    h = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        h.update(block)
    return h.hexdigest()


def check_hash(path, expected):
    with path.open("rb") as stream:
        require(digest(stream) == expected.lower(), f"SHA-256 不符 {path.name}")


def read_manifest(archive):
    names = archive.namelist()
    require(len(set(n.casefold() for n in names)) == len(names), "压缩包有重名文件")
    for name in names:
        parts = name.casefold().split("/")
        require(not any(x in ("", ".", "..") for x in parts)
                and "\\" not in name and ":" not in name, f"非法包内路径 {name}")
        require(parts[0] not in ("logs", "data", "work", "run", "sites")
                and parts[-1] not in ("agent.token", "relay.toml", "stack.toml", ".env")
                and not name.lower().endswith((".pem", ".key")), f"包含站点私有文件 {name}")
    raw = archive.read("release.json")
    manifest = json.loads(raw)
    files = manifest["files"]
    require(len(names) == len(files) + 1 == manifest["totals"]["files"]
            and set(names) == {x["path"] for x in files} | {"release.json"},
            "清单与压缩包文件列表不符")
    for item in files:
        path = item["path"]
        with archive.open(path) as data:
            require(archive.getinfo(path).file_size == item["bytes"]
                    and digest(data) == item["sha256"], f"清单校验失败 {path}")
    return manifest, raw


def verify_server(archive, server, expected):
    require(server["branch"] == "hh-develop" and server["commit"] == expected
            and server.get("project_variant", "").lower() == "hh"
            and server.get("dirty") is False, "rs-server 分支、变体、提交或工作区状态不符")
    require(server["path"] == "bin/rs-server.exe", "rs-server 路径不符")
    binary = archive.read(server["path"])
    marker = b"rs-server-commit=" + expected.encode("ascii") + b"\0"
    require(marker in binary and hashlib.sha256(binary).hexdigest() == server["sha256"],
            "rs-server 程序提交标记或指纹不符")


def verify_delivery(path, expected):
    require(re.fullmatch(r"[a-f0-9]{40}", expected), "请提供独立核对过的 hh-develop 完整提交号")
    checksum, name = path.with_suffix(".zip.sha256").read_text(encoding="utf-8-sig").strip().split(maxsplit=1)
    require(name.lstrip("*") == path.name, "校验文件指向其他包")
    check_hash(path, checksum)
    with ZipFile(path) as archive:
        manifest, raw = read_manifest(archive)
        require(raw == path.with_suffix(".release.json").read_bytes(), "内外清单不一致")
        components = {c["id"]: c for c in manifest["components"]}
        require(len(components) == len(manifest["components"]), "清单有重复组件")
        verify_server(archive, components["rs-server"], expected)
        for key in ("deploy-dash", "deploy-agent", "plant-ui", "backend"):
            entry = components[key]
            with archive.open(entry["path"]) as data:
                require(digest(data) == entry["sha256"] and entry.get("dirty") is False,
                        f"组件指纹或工作区状态不符 {key}")
        agent = components["deploy-agent"]
        require(manifest["agent"]["sha256"] == agent["sha256"]
                and manifest["agent"]["version"] == agent["version"], "代理升级清单不一致")
        for name in ("开始.cmd", "start.cmd", "start-dashboard.cmd"):
            script = archive.read(name).lower()
            require(b"stack-dashboard.ps1" in script and b"-localdefault" not in script
                    and b"-noauth" not in script, f"监控启动参数不符 {name}")
        template = archive.read("stack.default.toml").decode("utf-8-sig")
        require(tomllib.loads(template).get("listen", {}).get("loopback_only") is False,
                "首次部署未默认允许外部访问")
        for name in ("web/pkg/rs-plant_bg.wasm", "rs-server/web/pkg/rs-plant_bg.wasm",
                     "rs-server/assets/metadata/index.html"):
            require(archive.getinfo(name).file_size > 0, f"缺少网页资源 {name}")
        hashes = {item["path"]: item["sha256"] for item in manifest["files"]}
        require(hashes["web/pkg/rs-plant_bg.wasm"] == hashes["rs-server/web/pkg/rs-plant_bg.wasm"],
                "两份 Plant UI WASM 不一致")
        return len(manifest["files"]) + 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path, help="Windows 监控完整包 ZIP")
    parser.add_argument("--rs-commit", required=True, help="远端 hh-develop 完整提交号")
    args = parser.parse_args()
    try:
        count = verify_delivery(args.package, args.rs_commit)
    except (ValueError, OSError, BadZipFile, KeyError, TypeError, AttributeError, RuntimeError) as exc:
        print(f"监控包校验失败　{exc}", file=sys.stderr)
        return 1
    print(f"监控包静态校验通过　{count} 个文件　hh-develop {args.rs_commit}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
