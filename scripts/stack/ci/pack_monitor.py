"""Run the same offline Windows packer used at a local release desk."""

import argparse
from datetime import datetime, timezone
import json
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

from prepare_monitor import RUNTIME_SHA256, RUNTIME_TAG, VC_DLLS, require, revision, sha256

STACK = Path(__file__).resolve().parents[1]
ROOT = STACK.parents[1]
sys.path.insert(0, str(STACK))
from verify_monitor_delivery import verify_delivery, REQUIRED, RESOURCE_FILES, BLANK

TOOL_FILES = ("开始.cmd", "start.cmd", "start-dashboard.cmd", "stack-dashboard.ps1",
              "deploy-dash.exe", "deploy-dash-agent.exe", *VC_DLLS)


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def read_toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8-sig"))


def output(*args, cwd):
    return subprocess.check_output(args, cwd=cwd, encoding="utf-8", errors="replace",
                                   stderr=subprocess.STDOUT, timeout=120).strip()


def factory_template(src, dest):
    # Regenerate single-line values without carrying over comments, secrets or development hosts.
    data = read_toml(src)
    require({"v_user", "v_password", "v_port", "project_name"} <= data.keys(), "Invalid factory template")
    for key in BLANK & data.keys():
        data[key] = ""
    data["v_user"] = "root"
    data["remote_file_server_hosts"] = []
    lines = []
    for key, value in data.items():
        require(re.fullmatch(r"[\w-]+", key) and type(value) in (bool, int, float, str, list),
                f"Review new template key {key}")
        if re.search("pass(word|wd)|secret|token|ukey|api_key|credential", key, re.I):
            require(not value, f"Non-empty secret field {key}")
        lines.append(f"{key} = {json.dumps(value, ensure_ascii=False, allow_nan=False)}")
    text = "\n".join(lines) + "\n"
    require(tomllib.loads(text) == data and not re.search(r'://|\b(?:\d{1,3}\.){3}\d{1,3}\b', text),
            "Review unexpected endpoint or incompatible factory options")
    dest.write_text(text, encoding="utf-8")


def check_ui(ui):
    for name in ("index.html", "pkg/first-frame.js", "pkg/rs-plant.js", "pkg/rs-plant-webgl2.js",
                 "pkg/rs-plant-webgpu.js", "virtual-hole/vendor/manifold.wasm",
                 "assets/textures/viewport-placeholder.jpg"):
        require((ui / name).stat().st_size, f"Missing Plant UI asset {name}")
    # Use Node's built-in Brotli decoder, with no dependency on a preinstalled Python module.
    for wasm in ("rs-plant_bg.wasm", "rs-plant-webgpu_bg.wasm"):
        path = ui / "pkg" / wasm
        subprocess.run(["node", "-e", """
const fs = require('node:fs'), zlib = require('node:zlib');
const file = process.argv[1], bytes = fs.readFileSync(file);
if (!bytes.equals(zlib.brotliDecompressSync(fs.readFileSync(file + '.br'))) ||
    !WebAssembly.validate(bytes) || !bytes.includes('assets_url')) throw Error('Invalid Plant UI: ' + file);
""", path], check=True)


def frontend_redactions(dist):
    # Only the historical changelog's sample link. Never rewrite an API target in executable code.
    pattern = r"(?<=Playwright 开 .)https?://(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?::[0-9]+)?(?=/\?unit_refno=)"
    if any(re.search(pattern, path.read_text(encoding="utf-8"))
           for path in (dist / "assets").glob("index-*.js")):
        return [dict(files="www/assets/index-*.js", pattern=pattern, replacement="[站点]",
                     what="更新日志里的历史站点")]
    return []


def copy_resources(repo, core, work):
    rev = revision(core)
    packages = read_toml(ROOT / "Cargo.lock")["package"]
    locked = next(p["source"] for p in packages if p["name"] == "aios_core")
    require(locked.endswith("#" + rev), "old-aios-core does not match Cargo.lock")
    tables = work / "backend-resource"
    rs = work / "rs-resource"
    tables.mkdir()
    rs.mkdir()
    for name in ("ssc_level.xlsx", "专业分类.xlsx"):
        shutil.copyfile(ROOT / "resource" / name, tables / name)
    for name in RESOURCE_FILES:
        shutil.copyfile(repo / "resource" / name, rs / name)
    for table in (repo / "resource/meta-data-rules").glob("*.xlsx"):
        if not table.name.startswith("~$"):
            (rs / "meta-data-rules").mkdir(exist_ok=True)
            shutil.copyfile(table, rs / "meta-data-rules" / table.name)
    for target in (tables, rs):
        (target / "surreal").mkdir()
        for script in (core / "resource/surreal").glob("*.surql"):
            shutil.copyfile(script, target / "surreal" / script.name)
    return rev


def check_backend(info, commit):
    require(info["product"] == "aios-database" and info["profile"] == "release"
            and info["target"] == "x86_64-pc-windows-msvc" and info["git_dirty"] is False
            and re.fullmatch("[0-9a-f]{12,40}", info["git_commit"])
            and commit.startswith(info["git_commit"]) and ".dirty" not in info["build_id"],
            "Backend build does not match clean release revision")


def make_spec(args):
    variant = args.variant
    branch = "develop" if variant == "hd" else "hh-develop"
    work = args.work
    base = ROOT.parent
    runtime = work / "runtime"
    server = base / "rs-server"
    ui = base / "plant-ui"
    web = base / "plant3d-web"
    io = base / "vendor/e3d-io"
    dash = ROOT / "tools/deploy-dash"
    gen_rev = revision(ROOT)
    rs_rev = revision(server)
    transform = read_json(work / "rs-source.json")
    require(rs_rev == args.rs_commit == transform["commit"]
            and transform["provider_sha256"] == sha256(work / "rs-build/src/datacenter/plat_auth.rs"),
            "rs-server must be built from the selected revision")
    require(gen_rev == args.commit, "gen-model commit mismatch")
    if variant == "hd":
        pins = read_json(STACK / "ci/release-inputs-hd.json")["sources"]
        for name, pin in pins.items():
            repo = base / name if name in ("rs-server", "plant-ui", "plant3d-web") else base / "vendor" / name
            require(revision(repo) == pin["commit"], f"HD input drift: {name}")
        require(pins["rs-server"]["branch"] == branch, "Wrong HD rs-server branch")
    core_rev = copy_resources(server, args.core, work)
    factory_template(ROOT / "scripts/templates/DbOption.factory.toml", work / "factory.toml")
    check_ui(ui / "web/public")
    web_rev, ui_rev = revision(web), revision(ui)
    web_version = read_json(web / "package.json")["version"]
    ui_version = read_toml(ui / "Cargo.toml")["workspace"]["package"]["version"]
    rs_version = read_toml(server / "Cargo.toml")["package"]["version"]
    dash_version = read_toml(dash / "deploy-dash/Cargo.toml")["package"]["version"]
    entry_version = re.search(r"[$]script:StackVersion\s*=\s*'([^']+)'",
                              (STACK / "stack.ps1").read_text(encoding="utf-8-sig"))[1]
    backend = ROOT / "target/release/aios-database.exe"
    info = json.loads(output(backend, "version", "--json", cwd=work).splitlines()[-1])
    check_backend(info, gen_rev)
    rs_exe = work / "rs-build/target/release/rs-server.exe"
    rs_bytes = rs_exe.read_bytes()
    require(b"RS_SERVER_PLAT_UKEY" in rs_bytes and
            b"rs-server-commit=" + rs_rev.encode() + b"\0" in rs_bytes,
            "rs-server identity or platform credential provider mismatch")
    ensure_versions = {
        "backend": info["version"], "rs-server": rs_version, "plant-ui": ui_version,
        "plant3d-web": web_version, "stack": entry_version, "deploy-dash": dash_version,
        "deploy-agent": read_toml(dash / "deploy-agent/Cargo.toml")["package"]["version"],
        "web-vue": read_json(dash / "web-vue/package.json")["version"],
        "metadata-web": read_json(server / "web/metadata/package.json")["version"],
    }
    if variant == "hh":
        require(set(ensure_versions.values()) == {info["version"]}, f"Component version skew: {ensure_versions}")
    else:
        # HD services and web packages have independent release trains.
        require(all(ensure_versions.values()) and all(ensure_versions[key] == info["version"]
                for key in ("stack", "deploy-agent", "deploy-dash", "web-vue")),
                f"HD monitor version skew: {ensure_versions}")
    require(b"rs-server-version=" + rs_version.encode() + b"\0" in rs_bytes,
            "rs-server version mismatch")
    require("2.1.4+20250317.45013fc9" in output(runtime / "bin/surreal.exe", "version", cwd=work),
            "Unexpected database fork")
    for exe in ("deploy-dash", "deploy-dash-agent"):
        version = output(dash / f"target/release/{exe}.exe", "--version", cwd=work)
        require(f"{exe} {dash_version}" in version, f"{exe} version mismatch")
    components = []

    def add(key, version, title, repo="", commit="", **extra):
        component = dict(id=key, title=title, version=version, path=REQUIRED[key], dirty=False,
                         source=f"{repo} {commit[:12]}" if repo else f"gen-model {RUNTIME_TAG}", **extra)
        if repo:
            component.update(repo=repo, commit=commit)
        components.append(component)

    add("backend", info["version"], "模型后端", "gen-model", gen_rev, build_id=info["build_id"],
        project_variant=variant, core_commit=core_rev, vendor_commits={
            name: revision(base / "vendor" / name)
            for name in ("e3d-model", "e3d-io", "e3d-attlib", "plant-mbd", "e3d-draft")})
    add("rs-server", rs_version, "元数据服务", "rs-server", rs_rev, branch=branch,
        project_variant=variant, credential_provider=transform["credential_provider"], note="平台令牌由站点运行时提供")
    add("plant-ui", ui_version, "Plant UI", "plant-ui", ui_rev)
    add("plant3d-web", web_version, "三维网页", "plant3d-web", web_rev)
    add("stack", entry_version, "部署入口", "gen-model", gen_rev)
    add("deploy-dash", dash_version, "监控面板", "gen-model", gen_rev)
    add("deploy-agent", dash_version, "监控代理", "gen-model", gen_rev)
    add("e3d-schema", read_toml(io / "Cargo.toml")["package"]["version"], "工程结构定义",
        "e3d-io", revision(io))
    for key, version in (("database", "2.1.4+20250317.45013fc9"), ("nginx", "1.30.5"),
                         ("mosquitto", "2.1.2"), ("vc-redist", "14.44.35211.0")):
        add(key, version, "SurrealDB" if key == "database" else key, archive_sha256=RUNTIME_SHA256)
    name = f"Plant-Monitor-{args.version}-{variant.upper()}-win64"
    sources = dict(database_exe=runtime / REQUIRED["database"], backend_exe=backend,
                   rs_server_exe=rs_exe, nginx_exe=runtime / REQUIRED["nginx"],
                   nginx_mime_types=runtime / "bin/nginx/conf/mime.types",
                   mosquitto_dir=runtime / "bin/mosquitto", vc_runtime_dir=runtime / "bin",
                   vc_redist_installer=runtime / REQUIRED["vc-redist"],
                   backend_config_template=work / "factory.toml", backend_resource=work / "backend-resource",
                   rs_server_resource=work / "rs-resource", rs_server_assets=server / "assets",
                   frontend_dist=web / "dist", plant_ui_web=ui / "web/public", e3d_schema=work / "schema",
                   deploy_dash_exe=dash / "target/release/deploy-dash.exe",
                   deploy_agent_exe=dash / "target/release/deploy-dash-agent.exe")
    spec = dict(package_name=name, version=args.version, channel="release", components=components,
                stage_dir=str(work / "stage"), out_dir=str(work / "dist"),
                redactions=frontend_redactions(web / "dist"),
                sources={k: str(v) for k, v in sources.items()}, include_backend_pdb=False,
                backend_config_keep_keys=["v_user"], backend_config_blank_keys=["v_password"],
                default_ports=dict(database=8009, backend=8022, rs_server=9098, frontend=3100),
                frontend_version=dict(version=web_version, commit=web_rev,
                                      buildDate=datetime.now(timezone.utc).isoformat()),
                release_note=f"{args.version} Windows x64 {variant.upper()} 完整包。解压到可写的新目录，双击「开始.cmd」打开部署向导。"
                             "首次准备时自动创建本地数据库密码。请妥善保管站点配置。")

    if variant == "hd":
        spec["variants"] = {"hd": dict(rs_server_repo=str(server), backend_repo=str(ROOT),
            **{k: spec["sources"][k] for k in ("backend_exe", "rs_server_exe",
                "rs_server_resource", "rs_server_assets")})}
    return spec


def make_tools(package, version, web_version):
    tools = package.with_name(package.stem.removesuffix("-win64") + "-tools-win64.zip")
    with ZipFile(package) as src, ZipFile(tools, "x", ZIP_DEFLATED) as out:
        records = {f["path"]: f for f in json.loads(src.read("release.json"))["files"]}
        selected = [records[name] for name in TOOL_FILES]
        for item in selected:
            out.writestr(item["path"], src.read(item["path"]))
        out.writestr("监控工具清单.json", json.dumps(dict(version=version, web=web_version,
                     files=selected), ensure_ascii=False, indent=2).encode())
        out.writestr("升级说明.txt", ("仅供已安装兼容版本的站点更新监控工具。\r\n"
                       "备份原工具并停止本目录的监控代理和面板后，解压覆盖同名文件，再双击开始.cmd。\r\n"
                       "保留原站点配置、运行目录及业务数据。首次安装请使用完整包。\r\n").encode("utf-8-sig"))
    tools.with_suffix(".zip.sha256").write_text(f"{sha256(tools)}  {tools.name}\n", encoding="ascii")
    return tools


def verify_tools(tools, package):
    with ZipFile(tools) as update, ZipFile(package) as full:
        expected = set(TOOL_FILES) | {"监控工具清单.json", "升级说明.txt"}
        require(set(update.namelist()) == expected and len(update.namelist()) == len(expected),
                "Unexpected tools content")
        manifest = json.loads(full.read("release.json"))
        data = json.loads(update.read("监控工具清单.json"))
        records = {f["path"]: f for f in manifest["files"]}
        require(data["version"] == manifest["agent"]["version"]
                and data["files"] == [records[name] for name in TOOL_FILES], "Invalid tools manifest")
        for name in TOOL_FILES:
            require(update.read(name) == full.read(name), f"Tool mismatch {name}")
    require(tools.with_suffix(".zip.sha256").read_text().strip() == f"{sha256(tools)}  {tools.name}",
            "Tools checksum mismatch")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--rs-commit", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--core", type=Path, default=ROOT.parent / "vendor/old-aios-core")
    parser.add_argument("--variant", type=str.lower, choices=("hd", "hh"), default="hh")
    args = parser.parse_args()
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,79}", args.version), "Invalid version")
    args.work = args.work.resolve()
    spec = make_spec(args)
    path = args.work / "spec.json"
    write_json(path, spec)
    selection = ["-Variant", "HD"] if args.variant == "hd" else []
    subprocess.run(["pwsh", "-NoProfile", "-File", STACK / "New-StackRelease.ps1", "-Spec", path,
                    *selection], check=True)
    package = args.work / "dist" / (spec["package_name"] + ".zip")
    verify_delivery(package, args.rs_commit, complete=True, variant=args.variant)
    tools = make_tools(package, next(c["version"] for c in spec["components"] if c["id"] == "deploy-agent"),
                       read_json(ROOT / "tools/deploy-dash/web-vue/package.json")["version"])
    verify_tools(tools, package)
    shutil.copyfile(ROOT / "docs/guides/deployment-wizard.md", package.parent / "deployment-wizard.md")
    print(f"Verified {package.name} and {tools.name}")


if __name__ == "__main__":
    main()
