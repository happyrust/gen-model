"""Verify the official host archive before exposing any executable to later steps."""
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile

VERSION = "v0.2.0"
REVISION = "3d67651fed3d7c99d6664f549d66b2c7a3504063"
URL = "https://github.com/0xtlt/forge/releases/download/" + VERSION
ARCHIVES = {
    ("Linux", "x86_64"): ("x86_64-unknown-linux-gnu", "d7393143ce863f1f8987c6c6735146918d42846a2f5b22df7fa3643b02dabcd1"),
    ("Windows", "AMD64"): ("x86_64-pc-windows-msvc", "862892ffd862edc5d5d81eb24db211d0ed3e0c2a3624c73011212e1c8d59151c"),
}
IDENTITY = "releases@forge.prismsdk.dev"
PUBKEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPxKcLxTyESB03w5BRvfMhwcy0bmDVygSPo6IH/Ulu2f"


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def verify_extract(archive, signature, target, expected):
    if digest(archive) != expected:
        raise ValueError("Forge archive SHA-256 mismatch")
    with tempfile.TemporaryDirectory() as td:
        signers = Path(td) / "allowed_signers"
        signers.write_text(f"{IDENTITY} namespaces=\"file\" {PUBKEY}\n", encoding="ascii")
        with archive.open("rb") as payload:
            subprocess.run(["ssh-keygen", "-Y", "verify", "-f", str(signers), "-I", IDENTITY,
                            "-n", "file", "-s", str(signature)], stdin=payload, check=True)
    # Only the checksum- and signature-verified release is extracted.
    with tarfile.open(archive, "r:gz") as tf:
        tf.extractall(target, filter="data")
    metadata = json.loads((target / "manifest.json").read_text(encoding="utf-8"))
    if metadata.get("version") != VERSION or metadata.get("git_sha") != REVISION:
        raise ValueError("Unexpected Forge release manifest")
    executable = target / "bin" / ("forge.exe" if os.name == "nt" else "forge")
    reported = subprocess.check_output([str(executable), "--forge-version"], text=True)
    if f"forge {VERSION}" not in reported or REVISION[:12] not in reported:
        raise ValueError("Forge executable/version mismatch: " + reported)
    print(reported, end="")
    return executable


def main():
    host = (platform.system(), platform.machine())
    if host not in ARCHIVES:
        raise SystemExit(f"Unsupported Forge CI host: {host}")
    triple, expected = ARCHIVES[host]
    name = f"forge-{VERSION}-{triple}.tar.gz"
    target = Path(tempfile.mkdtemp(prefix="genmodel-forge-", dir=os.environ["RUNNER_TEMP"]))
    with tempfile.TemporaryDirectory(dir=target.parent) as td:
        archive = Path(td) / name
        sig = archive.with_suffix(".gz.sig")
        for file in (archive, sig):
            subprocess.run(["curl", "--fail", "--show-error", "--silent", "--location", "--retry", "3",
                            "--max-time", "300", "--output", str(file), f"{URL}/{file.name}"], check=True)
        exe = verify_extract(archive, sig, target, expected)
    env = {"FORGE_HOME": str(target), "FORGE_NO_LLVM_FALLBACK": "1"}
    if os.name == "nt":
        env["FORGE_EXPERIMENTAL_WINDOWS"] = "1"
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as f:
        for key, val in env.items():
            print(f"{key}={val}", file=f)
    with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as f:
        print(exe.parent, file=f)


if __name__ == "__main__":
    main()
