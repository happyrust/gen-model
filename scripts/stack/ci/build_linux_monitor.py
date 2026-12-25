"""Assemble the native Linux installation from a verified Windows ZIP."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

from build_monitor import BASE, FEATURES, NIGHTLY, ROOT, STACK, run
from monitor_archive import extract_zip, validate_pins, verify_linux
from prepare_monitor import require, revision, sha256

RUNTIME_ID = "825190200"
RUNTIME_SHA = "d327fa5eb1bc2c0946919c9cddb9a5e3194bca044586f4c9928e3ef986acac84"
RUNTIME = {
    "bin/surreal": "2f43ea9ccf06c43e8281522f7836222a0d96233247464c8d127c1ef44459be60",
    "bin/nginx/nginx": "6fa7bcff852a5498e63940784fb42f1419e7a54ac4272ea470bec9c46f2fb254",
    "bin/nginx/conf/mime.types": "36c77daa2d85803e87c91ba723dd2bc6aaa6543ae4bd4a569034a7bf8bce464d",
    "bin/jq": "b1c22172dd303f3be49e935aa56aa48a8b7a46e0bc838b4997d3bb451495870f",
}


def runtime(work):
    with tempfile.TemporaryDirectory(dir=work) as scratch:
        path = Path(scratch) / "runtime.tar.gz"
        with path.open("xb") as fp:
            subprocess.run(["gh", "api", "repos/happyrust/gen-model/releases/assets/" + RUNTIME_ID,
                            "-H", "Accept: application/octet-stream"], check=True, stdout=fp)
        require(sha256(path) == RUNTIME_SHA, "Unexpected Linux runtime archive")
        with tarfile.open(path) as tar:
            for item in tar:
                key = item.name.partition("/")[2]
                if key not in RUNTIME or not item.isfile():
                    continue
                target = work / key
                target.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(item) as src, target.open("xb") as out:
                    shutil.copyfileobj(src, out)
                require(sha256(target) == RUNTIME[key], f"Unexpected runtime {key}")
                target.chmod(0o755)
        require(all((work / key).is_file() for key in RUNTIME), "Incomplete Linux runtime")
    run("bash", STACK / "linux/tests/run.sh", cwd=ROOT, JQ=str(work / "bin/jq"))


def build(work):
    dash = ROOT / "tools/deploy-dash/Cargo.toml"
    flags = ["--manifest-path", dash, "--locked", "-p", "deploy-dash", "--bin",
             "deploy-dash-agent", "--features", "headless-agent"]
    with tempfile.TemporaryDirectory(dir=work) as target:
        run("cargo", "+stable", "test", *flags, "--target-dir", target, CARGO_PROFILE_DEV_DEBUG="0")
        run("cargo", "+stable", "build", "--release", *flags, "--target-dir", target)
        shutil.copy2(Path(target) / "release/deploy-dash-agent", work / "deploy-dash-agent")
    options = ["-p", "aios-server", "--no-default-features", "--features", FEATURES]
    cargo = ["cargo", "+" + NIGHTLY]
    tree = subprocess.check_output([*cargo, "tree", "--offline", "--locked", *options,
                                    "-e", "features", "-i", "aios_core"], cwd=ROOT)
    require(b'aios_core feature "project_hh"' in tree and b'aios_core feature "project_hd"' not in tree,
            "Expected HH model backend")
    for repo, binary, features in [(ROOT, "aios-database", options),
                                   (BASE / "rs-server", "rs-server", ["--no-default-features", "--features", "hh"])]:
        with tempfile.TemporaryDirectory(dir=work) as target:
            # rustix 0.37 in rs-server uses removed nightly attributes in its linux_raw backend.
            opts = {"RUSTFLAGS": "--cfg rustix_use_libc"} if binary == "rs-server" else {}
            run(*cargo, "build", "--offline", "--locked", "--release", *features, "--bin", binary,
                "--target-dir", target, cwd=repo, CARGO_PROFILE_RELEASE_DEBUG="0",
                CARGO_BUILD_JOBS="2", CARGO_PROFILE_RELEASE_LTO="off", **opts)
            shutil.copy2(Path(target) / "release" / binary, work / binary)
    info = json.loads(subprocess.check_output([work / "aios-database", "version", "--json"], cwd=work).splitlines()[-1])
    require(info["profile"] == "release" and not info["git_dirty"] and len(info["git_commit"]) >= 12
            and revision(ROOT).startswith(info["git_commit"]) and info["target"] == "x86_64-unknown-linux-gnu",
            "Linux binary has wrong source")
    require(b"RS_SERVER_PLAT_UKEY" in (work / "rs-server").read_bytes(), "Check platform credential provider")


def assemble(work):
    version = os.environ["MONITOR_VERSION"]
    commit = os.environ["GITHUB_SHA"]
    config = json.loads((STACK / "ci/release-inputs.json").read_bytes())
    windows = work / "windows"
    archive = work / "windows.zip"
    manifest = extract_zip(archive, windows, portable_only=True)
    validate_pins(manifest, commit, config, version)
    require(revision(ROOT) == commit and revision(BASE / "rs-server") == config["sources"]["rs-server"]["commit"],
            "Check Linux checkout")
    require(all(sha256(work / k) == v for k, v in RUNTIME.items()), "Changed runtime")
    dist = work / "dist"
    name = f"Plant-Monitor-{version}-HH"
    run("bash", STACK / "linux/pack-release.sh", "--from", windows, "--surreal", work / "bin/surreal",
        "--backend", work / "aios-database", "--agent", work / "deploy-dash-agent",
        "--nginx", work / "bin/nginx/nginx", "--mime", work / "bin/nginx/conf/mime.types",
        "--jq", work / "bin/jq", "--rs-server", work / "rs-server", "--package-name", name, "--out", dist)
    package = dist / (name + "-linux-x86_64.tar.gz")
    with tempfile.TemporaryDirectory(dir=work) as scratch:
        checked = verify_linux(package, Path(scratch) / "site", (windows / "release.json").read_bytes())
        require(checked == json.loads((dist / (name + "-linux-x86_64.release.json")).read_bytes()),
                "Linux sidecar mismatch")
    run("python3", "-B", STACK / "ci/smoke_linux.py", package, "--work", work,
        "--windows", windows / "release.json", "--output", dist / "smoke-linux.json", cwd=ROOT)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("runtime", "build", "assemble"))
    parser.add_argument("--work", type=Path, required=True)
    args = parser.parse_args()
    {"runtime": runtime, "build": build, "assemble": assemble}[args.phase](args.work.resolve())
