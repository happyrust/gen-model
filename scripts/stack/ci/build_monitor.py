"""Build the Windows monitor with sibling checkouts, pinned Cargo dependencies and fresh UIs."""

import argparse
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
NIGHTLY = "nightly-2026-12-12"
FEATURES = "project_hh,http_api,rvm_verify,collab_relay"


def run(*cmd, cwd=BASE, **env):
    subprocess.run(cmd, cwd=cwd, env={**os.environ, **env}, check=True)


def checkout_sources():
    # Authentication is restricted to the fetch step, scoped to the GitHub organization.
    core = next(p["source"].split("#")[-1] for p in read_toml(ROOT / "Cargo.lock")["package"]
                if p["name"] == "aios_core")
    require(re.fullmatch("[a-f0-9]{40}", core), "No locked core revision")
    for repo in ("e3d-io", "e3d-attlib", "e3d-model", "e3d-draft", "plant-mbd", "old-aios-core"):
        dest = BASE / "vendor" / repo
        run("git", "init", "-q", dest)
        ref = core if repo == "old-aios-core" else "refs/heads/main"
        run("git", "fetch", "--quiet", "--depth=1", "--no-tags",
            f"https://github.com/happyrust/{repo}.git", ref, cwd=dest)
        run("git", "checkout", "--detach", "--quiet", "FETCH_HEAD", cwd=dest)
        print(repo, revision(dest))
    (ROOT / "vendor").mkdir(exist_ok=True)
    run("powershell.exe", "-NoProfile", "-Command",
        "New-Item -ItemType Junction -Path gen-model/vendor/shared -Target (Resolve-Path vendor).Path | Out-Null")
    require((ROOT / "vendor/shared/e3d-io/Cargo.toml").is_file(), "Missing vendor junction")
    for repo, branch in (("plant-ui", "master"), ("plant3d-web", "main")):
        options = ["--filter=blob:none", "--sparse"] if repo == "plant-ui" else []
        run("git", "clone", "--quiet", "--depth=1", "--branch", branch, *options,
            f"https://github.com/happyrust/{repo}.git", repo)
        if options:
            run("git", "sparse-checkout", "set", "web/public", cwd=BASE / repo)
        print(repo, revision(BASE / repo))
    server = BASE / "rs-server"
    run("git", "clone", "--quiet", "--single-branch", "--depth=1", "--branch", "hh-develop",
        "https://gitee.com/happydpc/rs-server.git", server)
    rs_commit = git(server, "ls-remote", "--exit-code", "origin", "refs/heads/hh-develop").split()[0]
    require(revision(server) == rs_commit, "hh-develop changed while fetching")
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        print(f"RS_SERVER_COMMIT={rs_commit}", file=env)
    print("rs-server hh-develop", rs_commit)
    # Fetch private Cargo dependencies before removing GitHub authorization.
    for repo in (ROOT, server):
        run("cargo", f"+{NIGHTLY}", "fetch", "--locked", "--target", "x86_64-pc-windows-msvc", cwd=repo)


def build_web():
    dash = ROOT / "tools/deploy-dash/web-vue"
    web = BASE / "plant3d-web"
    check_ui(BASE / "plant-ui/web/public")
    for directory in (dash, BASE / "rs-server/web/metadata", web):
        run("npm.cmd", "ci", "--no-audit", "--no-fund", cwd=directory)
        if directory == dash:
            run("node", "scripts/gate.mjs", "--write", cwd=dash)
            run("npm.cmd", "run", "check", cwd=dash)
            run("node", "scripts/gate.mjs", "--check", cwd=dash)
            require(not git(ROOT, "status", "--porcelain", "--untracked-files=no"),
                    "Commit the regenerated dashboard.html before release")
        else:
            run("npm.cmd", "run", "build", cwd=directory, NODE_OPTIONS="--max-old-space-size=6144")


def build_rust(work):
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
    run("cargo", "+stable", "build", "--locked", "--bin", "e3d-descriptor", cwd=io, **stable)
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
    features = ["-p", "aios-server", "--no-default-features", "--features", FEATURES]
    tree = subprocess.check_output(["cargo", f"+{NIGHTLY}", "tree", "--locked", "--offline",
                                    *features, "-e", "features", "-i", "aios_core"], cwd=ROOT,
                                   env={**os.environ, **options})
    require(b'aios_core feature "project_hh"' in tree and b'aios_core feature "project_hd"' not in tree,
            "Unexpected model backend features")
    for repo, binary, flags in ((ROOT, "aios-database", features),
                                (work / "rs-build", "rs-server", ["--no-default-features", "--features", "hh"])):
        # Keep just the executable between the two large builds on hosted runners.
        with tempfile.TemporaryDirectory(dir=work) as target:
            run("cargo", f"+{NIGHTLY}", "build", "--release", "--locked", "--offline",
                *flags, "--bin", binary, "--target-dir", target, cwd=repo, **options)
            output = repo / "target/release"
            output.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(Path(target) / "release" / f"{binary}.exe", output / f"{binary}.exe")


def main():
    if sys.argv[1:] == ["toolchain"]:
        print(NIGHTLY)
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("sources", "build"))
    parser.add_argument("--work", required=True, type=Path)
    args = parser.parse_args()
    if args.phase == "sources":
        checkout_sources()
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
    build_rust(work)
    run(sys.executable, "-B", STACK / "ci/pack_monitor.py", "--work", work, "--version",
        os.environ["MONITOR_VERSION"], "--commit", os.environ["GITHUB_SHA"],
        "--rs-commit", os.environ["RS_SERVER_COMMIT"])


if __name__ == "__main__":
    main()
