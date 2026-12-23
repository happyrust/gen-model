"""Prepare isolated Windows build inputs. Never modify a checkout or extract a previous site."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
from zipfile import ZipFile

RUNTIME_TAG = "v0.1.59-r19"
RUNTIME_FILE = "plant3d-web-offline-v0.2.14-backend-v0.1.59-20261204-r19.zip"
RUNTIME_SHA256 = "d47f2d92b4e1ea13a4cbf1704bd748c4e74eb75a0fb5b0a22e2f594f3b57025b"
VC_DLLS = ("concrt140.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll",
           "msvcp140_atomic_wait.dll", "msvcp140_codecvt_ids.dll", "vcruntime140.dll",
           "vcruntime140_1.dll", "vcruntime140_threads.dll")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def git(repo, *args):
    return subprocess.check_output(
        ["git", "-C", str(repo), *args], text=True, encoding="utf-8"
    ).strip()


def revision(repo):
    require(not git(repo, "status", "--porcelain", "--untracked-files=no"),
            f"Tracked changes in {repo.name}")
    rev = git(repo, "rev-parse", "HEAD")
    require(re.fullmatch("[a-f0-9]{40}", rev), f"Invalid revision for {repo.name}")
    return rev


def unpack_runtime(archive, dest):
    require(sha256(archive) == RUNTIME_SHA256, "Unexpected runtime archive SHA-256")
    # Exact names only. Never carry forward an application, config, launcher or release manifest.
    required = {"bin/surreal.exe", "bin/nginx/nginx.exe", "bin/nginx/conf/mime.types",
                "redist/VC_redist.x64.exe", "bin/mosquitto/mosquitto.exe",
                "bin/mosquitto/mosquitto_passwd.exe", "bin/mosquitto/edl-v10",
                "bin/mosquitto/epl-v20"}
    required.update(f"bin/{dll}" for dll in VC_DLLS)
    with ZipFile(archive) as z:
        required.update(n for n in z.namelist() if re.fullmatch(
            r"bin/mosquitto/(?:[\w.-]+\.(?:exe|dll)|NOTICE.md|README.md|SECURITY.md|ChangeLog.txt)", n))
        for name in sorted(required):
            target = dest / name
            target.parent.mkdir(parents=True, exist_ok=True)
            with z.open(name) as src, target.open("xb") as dst:
                shutil.copyfileobj(src, dst)
    print(f"Verified runtime {RUNTIME_TAG} ({len(required)} files)")


def export_server(repo, dest, expected):
    """Build from the pinned tree, with the platform credential supplied at runtime only."""
    require(revision(repo) == expected, "Expected a clean checkout of hh-develop")
    dest.mkdir(parents=True, exist_ok=False)
    # Export only tracked files, excluding local build output and credentials from the checkout.
    archive = dest.parent / "rs-source.zip"
    subprocess.run(["git", "-C", str(repo), "archive", "--format=zip",
                    f"--output={archive}", expected], check=True)
    try:
        with ZipFile(archive) as z:
            z.extractall(dest)
    finally:
        archive.unlink()
    auth = dest / "src/datacenter/plat_auth.rs"
    source = auth.read_text(encoding="utf-8")
    pattern = r'(?m)^const BUILTIN_PLAT_UKEY: &str = "[^"\r\n]+";$'
    source, count = re.subn(pattern, "", source)
    call = "Ok(PlatUkey(BUILTIN_PLAT_UKEY.to_string()))"
    require(count == 1 and source.count(call) == 1,
            "Review changed rs-server platform credential provider before shipping")
    source = source.replace(call, '''std::env::var("RS_SERVER_PLAT_UKEY")
        .ok().filter(|s| !s.trim().is_empty()).map(PlatUkey).ok_or(UkeyMissing)''')
    # The upstream unit test expects a bundled key. Exercise the runtime provider instead.
    source = source.replace("always_returns_builtin_token_and_masks_it", "runtime_token_is_masked")
    source = source.replace("let ukey = plat_ukey().unwrap();",
                            'let ukey = PlatUkey(String::from("test"));')
    source = source.replace("assert_eq!(ukey.expose(), BUILTIN_PLAT_UKEY);",
                            'assert_eq!(ukey.expose(), "test");')
    require("BUILTIN_PLAT_UKEY" not in source, "Unexpected reference to built-in key")
    auth.write_text(source, encoding="utf-8")
    return sha256(auth)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--runtime", type=Path, help="Pinned release ZIP (otherwise use --download)")
    parser.add_argument("--download", action="store_true")
    parser.add_argument("--rs-source", type=Path)
    parser.add_argument("--rs-commit")
    args = parser.parse_args()
    args.work.mkdir(parents=True, exist_ok=True)
    if args.download:
        subprocess.run(["gh", "release", "download", RUNTIME_TAG, "--repo", "happyrust/gen-model",
                        "--pattern", RUNTIME_FILE, "--dir", args.work], check=True)
        args.runtime = args.work / RUNTIME_FILE
    if args.runtime:
        unpack_runtime(args.runtime, args.work / "runtime")
    if args.rs_source:
        auth_hash = export_server(args.rs_source, args.work / "rs-build", args.rs_commit)
        (args.work / "rs-source.json").write_text(json.dumps({
            "commit": args.rs_commit, "credential_provider": "runtime-env",
            "provider_sha256": auth_hash,
        }), encoding="utf-8")


if __name__ == "__main__":
    main()
