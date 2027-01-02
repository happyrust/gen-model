"""Build the Windows monitor with sibling checkouts, pinned Cargo dependencies and fresh UIs."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from pack_monitor import ROOT, STACK, check_ui, read_toml
from prepare_monitor import git, require, revision

BASE = ROOT.parent
RS_SOURCE = "https://gitee.com/happydpc/rs-server.git"
NIGHTLY = "nightly-2026-12-12"
FEATURES = "project_hh,http_api,rvm_verify,collab_relay"


def run(*cmd, cwd=BASE, **env):
    subprocess.run(cmd, cwd=cwd, env={**os.environ, **env}, check=True)


def release_sources(variant):
    inputs = "release-inputs-hd.json" if variant == "hd" else "release-inputs.json"
    pins = json.loads((STACK / "ci" / inputs).read_text(encoding="utf-8"))["sources"]
    expected = "develop" if variant == "hd" else "hh-develop"
    require(pins["rs-server"]["branch"] == expected, "Mismatched rs-server branch")
    return pins


def checkout_sources(variant):
    pins = release_sources(variant)
    core = next(p["source"].split("#")[-1] for p in read_toml(ROOT / "Cargo.lock")["package"]
                if p["name"] == "aios_core")
    require(pins["old-aios-core"]["commit"] == core, "old-aios-core pin differs from Cargo.lock")
    for repo in ("e3d-io", "e3d-attlib", "e3d-model", "e3d-draft", "plant-mbd", "old-aios-core",
                 "plant-ui", "plant3d-web", "rs-server"):
        dest = BASE / repo if repo in ("plant-ui", "plant3d-web", "rs-server") else BASE / "vendor" / repo
        sha = pins[repo]["commit"]
        require(re.fullmatch("[0-9a-f]{40}", sha), f"Invalid release input {repo}")
        url = (RS_SOURCE if repo == "rs-server"
               else f"https://github.com/happyrust/{repo}.git")
        run("git", "init", "-q", dest)
        run("git", "remote", "add", "origin", url, cwd=dest)
        if repo == "plant-ui":
            run("git", "sparse-checkout", "set", "web/public", cwd=dest)
        ref = "refs/heads/" + pins[repo]["branch"] if repo == "rs-server" else sha
        fetch = ["git", "fetch", "--quiet", "--depth=1", "--no-tags"]
        if repo == "plant-ui":
            fetch.append("--filter=blob:none")
            run("git", "config", "remote.origin.promisor", "true", cwd=dest)
            run("git", "config", "remote.origin.partialclonefilter", "blob:none", cwd=dest)
        run(*fetch, "origin", ref, cwd=dest)
        if repo == "rs-server":
            run("git", "update-ref", "refs/remotes/origin/" + pins[repo]["branch"], sha, cwd=dest)
        run("git", "checkout", "--detach", "--quiet", "FETCH_HEAD", cwd=dest)
        require(revision(dest) == sha, f"Source revision differs from the release pin for {repo}")
        print(repo, sha)
    (ROOT / "vendor").mkdir(exist_ok=True)
    if os.name == "nt":
        run("powershell.exe", "-NoProfile", "-Command",
            "New-Item -ItemType Junction -Path gen-model/vendor/shared -Target (Resolve-Path vendor).Path | Out-Null")
    else:
        (ROOT / "vendor/shared").symlink_to(BASE / "vendor", target_is_directory=True)
    require((ROOT / "vendor/shared/e3d-io/Cargo.toml").is_file(), "Missing vendor link")
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        print("RS_SERVER_COMMIT=" + pins["rs-server"]["commit"], file=env)
    target = "x86_64-pc-windows-msvc" if os.name == "nt" else "x86_64-unknown-linux-gnu"
    for repo in (ROOT, BASE / "rs-server"):
        run("cargo", f"+{NIGHTLY}", "fetch", "--locked", "--target", target, cwd=repo)


def build_web():
    dash = ROOT / "tools/deploy-dash/web-vue"
    web = BASE / "plant3d-web"
    check_ui(BASE / "plant-ui/web/public")
    npm = "npm.cmd" if os.name == "nt" else "npm"
    for directory in (dash, BASE / "rs-server/web/metadata", web):
        run(npm, "ci", "--no-audit", "--no-fund", cwd=directory)
        if directory == dash:
            run("node", "scripts/gate.mjs", "--write", cwd=dash)
            run(npm, "run", "check", cwd=dash)
            run("node", "scripts/gate.mjs", "--check", cwd=dash)
            require(not git(ROOT, "status", "--porcelain", "--untracked-files=no"),
                    "Commit the regenerated dashboard.html before release")
        else:
            run(npm, "run", "build", cwd=directory, NODE_OPTIONS="--max-old-space-size=6144")


def build_rust(work, variant):
    stable = dict(RUSTFLAGS="-C link-arg=/DEBUG:NONE", CARGO_PROFILE_DEV_DEBUG="0")
    dash = ROOT / "tools/deploy-dash"
    # Run outside gen-model so stable does not inherit its nightly flags.
    with tempfile.TemporaryDirectory(dir=work) as target:
        run("cargo", "+stable", "test", "--manifest-path", dash / "Cargo.toml", "--locked",
            "--workspace", "--target-dir", target, RUST_TEST_THREADS="3", **stable)
    run("cargo", "+stable", "build", "--manifest-path", dash / "Cargo.toml", "--locked",
        "--release", "-p", "deploy-dash", "--bins", **stable)
    for exe in ("deploy-dash.exe", "deploy-dash-agent.exe"):
        run(dash / "target/release" / exe, "--self-test", cwd=work)
    io = BASE / "vendor/e3d-io"
    run("cargo", f"+{NIGHTLY}" if variant == "hd" else "+stable", "build", "--locked", "--bin", "e3d-descriptor", cwd=io, **stable)
    shutil.copytree(io / "schema", work / "schema")
    schema = "schema/e3d31"
    (work / schema / "metadata").mkdir(exist_ok=True)
    run(io / "target/debug/e3d-descriptor.exe", "compile-metadata",
        "--template-dir", f"{schema}/binaries", "--attlib", f"{schema}/binaries/attlib.dat",
        "--catalog-layout", f"{schema}/catalog/noun_layout.json",
        "--catalog-fields", f"{schema}/catalog/noun_attr_fields.json",
        "--output", f"{schema}/metadata/parser_metadata.v1.json", cwd=work)
    # LLVM for the model and the HTTP server can exhaust commit space if they overlap.
    options = dict(RUSTFLAGS="-Z threads=2 -C link-arg=/DEBUG:NONE",
                   CARGO_PROFILE_RELEASE_DEBUG="0", CARGO_BUILD_JOBS="1")
    features = ["-p", "aios-server", "--no-default-features", "--features",
                FEATURES.replace("project_hh", "project_" + variant)]
    tree = subprocess.check_output(["cargo", f"+{NIGHTLY}", "tree", "--locked", "--offline",
                                    *features, "-e", "features", "-i", "aios_core"], cwd=ROOT,
                                   env={**os.environ, **options})
    other = "hd" if variant == "hh" else "hh"
    require(f'aios_core feature "project_{variant}"'.encode() in tree
            and f'aios_core feature "project_{other}"'.encode() not in tree,
            "Unexpected model backend features")
    for repo, binary, flags in ((ROOT, "aios-database", features),
                                (work / "rs-build", "rs-server", ["--no-default-features", "--features", variant])):
        # Keep just the executable between the two large builds on hosted runners.
        with tempfile.TemporaryDirectory(dir=work) as target:
            run("cargo", f"+{NIGHTLY}", "build", "--release", "--locked", "--offline",
                *flags, "--bin", binary, "--target-dir", target, cwd=repo, **options)
            output = repo / "target/release"
            output.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(Path(target) / "release" / f"{binary}.exe", output / f"{binary}.exe")


def main():
    if sys.argv[1:] == ["rs-url"]:
        print(RS_SOURCE)
        return
    if sys.argv[1:] == ["toolchain"]:
        print(NIGHTLY)
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("sources", "build"))
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--variant", type=str.lower, choices=("hd", "hh"), default="hh")
    args = parser.parse_args()
    if args.variant == "hd" and args.phase == "build":
        require(os.environ.get("AIOS_HISTORY_RUNTIME_INPUT"), "Missing verified Windows history runtime")
    if args.phase == "sources":
        checkout_sources(args.variant)
        return
    work = args.work.resolve()
    # Test fixtures and browser caches must not fall back to a system profile.
    home = work / "home"
    for path in (home / "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
                 home / "AppData/Local"):
        path.mkdir(parents=True, exist_ok=True)
    os.environ.update(HOME=str(home), USERPROFILE=str(home), HOMEDRIVE=home.drive,
                      HOMEPATH=str(home)[len(home.drive):], APPDATA=str(home / "AppData/Roaming"),
                      LOCALAPPDATA=str(home / "AppData/Local"))
    run(sys.executable, "-B", STACK / "ci/prepare_monitor.py", "--work", work, "--rs-source",
        BASE / "rs-server", "--rs-commit", os.environ["RS_SERVER_COMMIT"])
    run(sys.executable, "-B", ROOT / "scripts/check_repo_invariants.py", cwd=ROOT)
    run(sys.executable, "-B", "-m", "unittest", "discover", "-s", STACK / "tests",
        "-p", "test_*monitor*.py", cwd=ROOT)
    run("pwsh", "-NoProfile", "-File", STACK / "tests/Run-StackTests.ps1",
        "-Nginx", work / "runtime/bin/nginx/nginx.exe")
    build_web()
    build_rust(work, args.variant)
    run(sys.executable, "-B", STACK / "ci/pack_monitor.py", "--work", work, "--version",
        os.environ["MONITOR_VERSION"], "--commit", os.environ["GITHUB_SHA"],
        "--rs-commit", os.environ["RS_SERVER_COMMIT"], "--variant", args.variant)


if __name__ == "__main__":
    main()
