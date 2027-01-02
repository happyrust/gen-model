"""Verify a Windows monitor ZIP against the selected project and rs-server revision."""

import argparse
import hashlib
import json
import re
import sys
import tomllib
from pathlib import Path
from zipfile import BadZipFile, ZipFile


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "history_archive"))
from stage_runtime import PLATFORMS, VERSION


REQUIRED = {
    "database": "bin/surreal.exe", "backend": "bin/aios-database.exe",
    "rs-server": "bin/rs-server.exe", "plant-ui": "web/index.html",
    "plant3d-web": "www/index.html", "stack": "stack.ps1",
    "deploy-dash": "deploy-dash.exe", "deploy-agent": "deploy-dash-agent.exe",
    "nginx": "bin/nginx/nginx.exe", "mosquitto": "bin/mosquitto/mosquitto.exe",
    "vc-redist": "redist/VC_redist.x64.exe",
    "e3d-schema": "schema/e3d31/metadata/parser_metadata.v1.json",
}
RESOURCE_FILES = ("布置密码本-新元数据标准映射.xlsx", "公称直径对照表.txt",
                  "安装物项零件类元数据.xlsx", "电气专业大宗材料属性对应关系表.xls",
                  "管道支吊架编码清单.xlsx")
BLANK = {"v_password", "password", "user", "ip", "puhua_database_user", "puhua_database_password",
         "puhua_database_ip", "arangodb_url", "arangodb_user", "arangodb_password",
         "mqtt_host", "http_api_addr", "server_release_ip", "v_ip", "plat_url",
         "http_public_addr", "file_server_host", "location"}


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


BRANCH = {"hd": "develop", "hh": "hh-develop"}


def matches_variant(entry, variant):
    # The stack packer writes variant, the original CI packer writes project_variant.
    tags = [entry[k] for k in ("variant", "project_variant") if k in entry]
    return bool(tags) and all(isinstance(v, str) and v.lower() == variant for v in tags)


def verify_server(archive, server, expected, variant):
    require(server["branch"] == BRANCH[variant] and server["commit"] == expected
            and matches_variant(server, variant)
            and server.get("dirty") is False, "rs-server 分支、变体、提交或工作区状态不符")
    require(server["path"] == "bin/rs-server.exe", "rs-server 路径不符")
    binary = archive.read(server["path"])
    marker = b"rs-server-commit=" + expected.encode("ascii") + b"\0"
    commits = re.findall(rb"rs-server-commit=[0-9a-f]{40}(?:-dirty)?\0", binary)
    require(commits == [marker] and hashlib.sha256(binary).hexdigest() == server["sha256"],
            "rs-server 程序提交标记或指纹不符")
    if variant == "hd":
        require(b"/get_gy_bran_data_excel" not in binary, "HD 包混入了 HH 数据服务")


def verify_hd_backend(archive, backend):
    require(matches_variant(backend, "hd") and backend["path"] == REQUIRED["backend"],
            "HD 后端变体或路径不符")
    binary = archive.read(backend["path"])
    variants = re.findall(rb"aios-project-variant=(hd|hh)\0", binary)
    builds = re.findall(rb"aios-package-build=(\d+\.\d+\.\d+)/([0-9a-f]{12,40})/(true|false)\0", binary)
    require(variants == [b"hd"] and len(builds) == 1, "HD 后端内嵌标记缺失或不唯一")
    version, revision, dirty = builds[0]
    require(backend["version"] == version.decode("ascii")
            and re.fullmatch(r"[0-9a-f]{12,40}", backend["commit"])
            and backend["commit"].startswith(revision.decode("ascii")) and dirty == b"false",
            "HD 后端内嵌版本、提交或工作区状态不符")


def check_complete(archive, manifest, components, variant):
    """Strict CI contract, separate from the checks supported by earlier deliveries."""
    # Python -I omits the script directory. Only load the repository's CI helpers.
    stack_dir = str(Path(__file__).resolve().parent)
    if stack_dir not in sys.path:
        sys.path.insert(0, stack_dir)
    from ci.prepare_monitor import VC_DLLS

    files = {entry["path"]: entry for entry in manifest["files"]}
    for key, path in REQUIRED.items():
        component = components.get(key, {})
        require(component.get("path") == path and component.get("dirty") is False
                and component.get("version") and path in files and files[path]["bytes"] > 0
                and component.get("sha256") == files[path]["sha256"]
                and component.get("bytes") == files[path]["bytes"], f"组件不完整 {key}")
    for key in ("backend", "stack", "deploy-dash", "deploy-agent", "plant3d-web", "plant-ui", "e3d-schema"):
        require(re.fullmatch(r"[0-9a-f]{40}", components[key]["commit"]), f"提交号不完整 {key}")
    require(matches_variant(components["backend"], variant)
            and all(components[k]["commit"] == components["backend"]["commit"]
                    for k in ("stack", "deploy-dash", "deploy-agent")), "模型后端、入口和工具版本不匹配")
    must = ["stack.cmd", "stack-dashboard.ps1", "stack.example.toml", "停止.cmd", "状态.cmd",
            "stop.cmd", "status.cmd", "deploy-dash.real.toml", "README.txt", "安装和测试说明.md",
            "bin/nginx/conf/mime.types", "bin/mosquitto/mosquitto_passwd.exe",
            "bin/mosquitto/epl-v20", "bin/mosquitto/edl-v10", "bin/mosquitto/libcrypto-3-x64.dll",
            "bin/mosquitto/libssl-3-x64.dll", "resource/ssc_level.xlsx", "resource/专业分类.xlsx",
            "resource/surreal/common.surql", "resource/surreal/fn_query_room_code_hh.surql",
            "www/version.json", "web/assets/textures/viewport-placeholder.jpg"]
    must.extend("rs-server/resource/" + name for name in RESOURCE_FILES)
    for ver in ("e3d210", "e3d31"):
        must.extend(f"schema/{ver}/{rel}" for rel in ("manifest.json", "binaries/attlib.dat",
                                                     "binaries/desvir.dat", "binaries/dicvir.dat"))
    for name in must:
        require(name in files and files[name]["bytes"] > 0, f"完整包缺少 {name}")
    for prefix in ("www/assets/", "rs-server/assets/metadata/assets/"):
        require(any(n.startswith(prefix) and n.endswith(".js") and f["bytes"] > 0
                    for n, f in files.items()), f"缺少网页脚本 {prefix}")
    for name in VC_DLLS:
        require(files[name]["bytes"] and files[name]["sha256"] == files["bin/" + name]["sha256"],
                f"运行库不一致 {name}")
    for name in ("pkg/rs-plant.js", "pkg/rs-plant-webgl2.js", "pkg/rs-plant-webgpu.js",
                 "pkg/first-frame.js", "pkg/rs-plant_bg.wasm", "pkg/rs-plant_bg.wasm.br",
                 "pkg/rs-plant-webgpu_bg.wasm", "pkg/rs-plant-webgpu_bg.wasm.br",
                 "virtual-hole/vendor/manifold.wasm"):
        require(files["web/" + name]["bytes"] > 0, f"缺少 Plant UI 资源 {name}")
    for name, item in files.items():
        if name.startswith(("web/pkg/", "web/virtual-hole/", "resource/surreal/")):
            require(files["rs-server/" + name]["sha256"] == item["sha256"], f"服务资源不一致 {name}")
        leaf = name.lower().split("/")[-1]
        require(not leaf.endswith((".log", ".pfx", ".pdb", ".token", ".sqlite", ".dmp"))
                and not leaf.startswith(("~$", ".env", "id_rsa"))
                and not (leaf.startswith("dboption") and leaf.endswith(".toml")
                         and name != "config/DbOption.factory.toml"), f"不应分发 {name}")
    factory = tomllib.loads(archive.read("config/DbOption.factory.toml").decode("utf-8-sig"))
    require(factory.get("v_user") and factory.get("v_password") == ""
            and not any(factory.get(k) for k in BLANK), "配置模板含凭据或现场设置")
    require(json.loads(archive.read("www/version.json"))["commit"] == components["plant3d-web"]["commit"],
            "前端提交不一致")


def verify_history(manifest, required):
    expected = {"bin/duckdb/" + name: digest for name, digest in PLATFORMS["windows-x64"].items()}
    found = {f["path"]: f["sha256"] for f in manifest["files"]
             if f["path"].lower().startswith("bin/duckdb/")}
    if not required and not found and "history_runtime" not in manifest:
        return
    require(found == expected, "DuckLake 运行库缺失、平台错误或文件指纹不符")
    require(manifest.get("history_runtime") == dict(
        schema_version=4, platform="windows-x64", version=VERSION),
        "DuckLake 归档能力和运行库版本不符")


def verify_delivery(path, expected, *, complete=False, variant="hh", require_history_runtime=False):
    """Keep the original HH CI contract for existing Python callers. The CLI selects HD by default."""
    require(variant in BRANCH, "未知项目类型")
    require(re.fullmatch(r"[a-f0-9]{40}", expected), f"请提供独立核对过的 {BRANCH[variant]} 完整提交号")
    checksum, name = path.with_suffix(".zip.sha256").read_text(encoding="utf-8-sig").strip().split(maxsplit=1)
    require(name.lstrip("*") == path.name, "校验文件指向其他包")
    check_hash(path, checksum)
    with ZipFile(path) as archive:
        manifest, raw = read_manifest(archive)
        require(raw == path.with_suffix(".release.json").read_bytes(), "内外清单不一致")
        components = {c["id"]: c for c in manifest["components"]}
        require(len(components) == len(manifest["components"]), "清单有重复组件")
        if variant == "hd" or "project_variant" in manifest or "variant" in manifest:
            require(matches_variant(manifest, variant), "清单项目类型与目标不符")
        verify_history(manifest, require_history_runtime or (complete and variant == "hd"))
        verify_server(archive, components["rs-server"], expected, variant)
        if variant == "hd":
            verify_hd_backend(archive, components["backend"])
        for script in ("run_ams_c_entrymacro.bat", "launch_detached.ps1"):
            name = "bin/scripts/e3d/" + script
            require(name in archive.namelist() and archive.getinfo(name).file_size > 0,
                    f"完整包缺少增量 RVM 启动脚本 {name}")
        if complete:
            check_complete(archive, manifest, components, variant)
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
    parser.add_argument("--variant", type=str.lower, choices=tuple(BRANCH), default="hd",
                        help="目标变体，默认 HD；HH 发布须显式指定 hh")
    parser.add_argument("--rs-commit", required=True, help="目标 rs-server 分支的完整提交号")
    parser.add_argument("--complete", action="store_true", help="要求 CI 的完整 Windows 运行时、资源和版本清单")
    parser.add_argument("--require-history-runtime", action="store_true",
                        help="要求已固定版本的 Windows DuckDB 和 DuckLake 运行库")
    args = parser.parse_args()
    try:
        count = verify_delivery(args.package, args.rs_commit, complete=args.complete, variant=args.variant,
                                require_history_runtime=args.require_history_runtime)
    except (ValueError, OSError, BadZipFile, KeyError, TypeError, AttributeError, RuntimeError) as exc:
        print(f"监控包校验失败　{exc}", file=sys.stderr)
        return 1
    print(f"监控包静态校验通过　{count} 个文件　{BRANCH[args.variant]} {args.rs_commit}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
