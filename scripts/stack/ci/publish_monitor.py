"""Stage encrypted assets on read-only builders. Publish one verified release from the coordinator."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
from zipfile import ZipFile, ZIP_DEFLATED

from prepare_monitor import git, require, sha256
from monitor_archive import validate_pins, inventory, shared

HERE = Path(__file__).resolve().parent
CHECKS = {"agent-auth", "dashboard", "process-hashes", "database-loopback", "backend-connected",
          "essential-data", "metadata-hh", "nginx-proxy", "plant-ui", "shutdown"}


def checked_files(dist, version):
    stem = f"Plant-Monitor-{version}-HH-win64"
    names = {f"{stem}.zip", f"{stem}.release.json", f"{stem}.zip.sha256",
             f"Plant-Monitor-{version}-HH-tools-win64.zip",
             f"Plant-Monitor-{version}-HH-tools-win64.zip.sha256",
             "deployment-wizard.md", "smoke.json"}
    require({p.name for p in dist.iterdir()} == names | {"SHA256SUMS.txt"}, "Unexpected release files")
    hashes = {name: sha256(dist / name) for name in names}
    lines = (dist / "SHA256SUMS.txt").read_text(encoding="ascii").splitlines()
    require(sorted(lines) == sorted(f"{v}  {k}" for k, v in hashes.items()), "Release checksums differ")
    report = json.loads((dist / "smoke.json").read_text(encoding="utf-8-sig"))
    require(report["package"] == stem + ".zip" and report["sha256"] == hashes[stem + ".zip"],
            "Smoke report refers to a different ZIP")
    hashes["SHA256SUMS.txt"] = sha256(dist / "SHA256SUMS.txt")
    return hashes


def verify_uploaded(release, hashes, *, draft=True):
    assets = release["assets"]
    require(release["isDraft"] is draft and len(assets) == len(hashes)
            and {a["name"]: a["digest"] for a in assets} == {k: "sha256:" + v for k, v in hashes.items()},
            "Check uploaded draft asset hashes")


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sums(hashes):
    return "".join(f"{v}  {k}\n" for k, v in sorted(hashes.items()))


def package_names(version, linux):
    require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,79}", version)
            and ".." not in version and not version.endswith("."), "Invalid release name")
    base = f"Plant-Monitor-{version}-HH"
    if linux:
        stem = base + "-linux-x86_64"
        return [stem + ".tar.gz"], [stem + ".release.json", "smoke-linux.json"]
    stem = base + "-win64"
    return [stem + ".zip", base + "-tools-win64.zip"], [stem + ".release.json", "smoke.json", "deployment-wizard.md"]


def smoke(report, name, digest, manifest):
    components = {row["id"]:row for row in manifest["components"]}
    checks = CHECKS | ({"strict-smoke"} if name.endswith(".tar.gz") else set())
    require(report["package"] == name and report["sha256"] == digest and report["fixture"] == "PortableBlank"
            and report["backend"] == components["backend"]["build_id"]
            and report["rs_commit"] == components["rs-server"]["commit"]
            and report["essential_libraries"] > 0 and checks <= set(report["checks"]),
            "Incomplete or unrelated smoke evidence")


def seal(src, target, recipient):
    require(re.fullmatch(r"age1[a-z0-9]{58}", recipient), "Expected an age public recipient")
    require(not target.exists(), "Sealed file already exists")
    subprocess.run(["age", "-r", recipient, "-o", target, src], check=True)


def stage(dist, output, version, linux, recipient):
    packages, meta = package_names(version, linux)
    if not linux:
        checked_files(dist, version)
    manifest = read(dist / meta[0])
    smoke(read(dist / meta[1]), packages[0], sha256(dist / packages[0]), manifest)
    require(not output.exists(), "Use a fresh staging directory")
    with tempfile.TemporaryDirectory(dir=output.parent) as folder:
        sealed = Path(folder) / "sealed"
        sealed.mkdir()
        for name in packages:
            digest = sha256(dist / name)
            require((dist / (name + ".sha256")).read_text(encoding="ascii").strip() == digest + "  " + name,
                    f"Archive checksum mismatch for {name}")
            seal(dist / name, sealed / (name + ".age"), recipient)
            shutil.copyfile(dist / (name + ".sha256"), sealed / (name + ".sha256"))
        for name in meta:
            shutil.copyfile(dist / name, sealed / name)
        sealed.rename(output)


def checked_stage(directory, version, linux, plain):
    packages, meta = package_names(version, linux)
    expected = {name + ext for name in packages for ext in (".age", ".sha256")} | set(meta)
    require({p.name for p in directory.iterdir()} == expected and
            all(p.is_file() and not p.is_symlink() for p in directory.iterdir()), "Unexpected staged content")
    for name in packages:
        with (directory / (name + ".age")).open("rb") as fp:
            require(fp.readline(64) == b"age-encryption.org/v1\n", "Missing encrypted package")
        line = (directory / (name + ".sha256")).read_text(encoding="ascii").strip()
        require(re.fullmatch("[0-9a-f]{64}  " + re.escape(name), line), "Invalid checksum file")
        plain[name] = line[:64]
        plain[name + ".sha256"] = sha256(directory / (name + ".sha256"))
    for name in meta:
        plain[name] = sha256(directory / name)
    manifest = read(directory / meta[0])
    smoke(read(directory / meta[1]), packages[0], plain[packages[0]], manifest)
    return manifest


def collect(work, version, commit, both):
    config = read(HERE / "release-inputs.json")
    plain = {}
    win = checked_stage(work / "windows", version, False, plain)
    validate_pins(win, commit, config, version)
    if both:
        linux = checked_stage(work / "ubuntu", version, True, plain)
        sidecar = package_names(version, False)[1][0]
        require(linux["version"] == version and linux["channel"] == "release"
                and linux["platform"] == "linux-x86_64"
                and linux["derived_from"]["release_json_sha256"] == plain[sidecar]
                and shared(inventory(win)) == shared(inventory(linux)), "Cross-platform manifest mismatch")
        source = {c["id"]:c for c in win["components"]}
        target = {c["id"]:c for c in linux["components"]}
        for name in ("backend", "rs-server", "plant-ui", "plant3d-web", "deploy-agent", "stack"):
            require(target[name]["version"] == source[name]["version"], f"Version mismatch: {name}")
            if name not in ("deploy-agent", "stack"):
                require(target[name]["commit"] == source[name]["commit"], f"Commit mismatch: {name}")
        require(target["backend"]["project_variant"] == target["rs-server"]["project_variant"] == "hh"
                and target["rs-server"]["branch"] == "hh-develop", "Linux HH mismatch")
    dist = work / "release"
    dist.mkdir()
    for platform in (["windows", "ubuntu"] if both else ["windows"]):
        for p in (work / platform).iterdir():
            p.rename(dist / p.name)
    (dist / "SHA256SUMS.txt").write_text(sums(plain), encoding="ascii")
    hashes = {p.name: sha256(p) for p in dist.iterdir()}
    checksum = dist / "SHA256SUMS.age.txt"
    checksum.write_text(sums(hashes), encoding="ascii")
    hashes[checksum.name] = sha256(checksum)
    return dist, hashes


def github(*args):
    return subprocess.check_output(["gh", *args], text=True, encoding="utf-8")


def get_artifact(name, dest, seconds):
    repo = os.environ["GITHUB_REPOSITORY"]
    run = os.environ["GITHUB_RUN_ID"]
    api = f"repos/{repo}/actions/runs/{run}"
    expiry = time.monotonic() + seconds
    while time.monotonic() < expiry:
        listing = json.loads(github("api", f"repos/{repo}/actions/runs/{run}/artifacts?per_page=100"))
        found = [a for a in listing["artifacts"] if a["name"] == name and not a["expired"]]
        if found:
            require(len(found) == 1, "Duplicate transfer")
            github("run", "download", run, "--repo", repo, "--name", name, "--dir", str(dest))
            return
        jobs = json.loads(github("api", f"{api}/jobs?filter=latest"))["jobs"]
        peer = "windows-monitor" if name.startswith("hh-transfer") else "ubuntu-monitor"
        require(not any(j["name"] == peer and j["conclusion"] in ("failure", "cancelled", "timed_out")
                        for j in jobs), f"Peer build failed: {peer}")
        time.sleep(25)
    raise TimeoutError(f"Missing artifact {name}")


def exchange(work, version, receive):
    suffix = os.environ["GITHUB_RUN_ATTEMPT"]
    if receive:
        get_artifact("hh-transfer-" + suffix, work / "received", 13000)
        with (work / "windows.zip").open("xb") as out:
            subprocess.run(["age", "-d", "-i", work / "identity", work / "received/portable.age"],
                           check=True, stdout=out)
    else:
        get_artifact("hh-recipient-" + suffix, work / "recipient", 1200)
        public = (work / "recipient/key.txt").read_text(encoding="ascii").strip()
        with tempfile.TemporaryDirectory(dir=work) as tmp:
            selected = Path(tmp) / "shared.zip"
            original = work / "dist" / package_names(version, False)[0][0]
            with ZipFile(original) as src, ZipFile(selected, "x", ZIP_DEFLATED, compresslevel=3) as dest:
                raw = src.read("release.json")
                manifest = json.loads(raw)
                validate_pins(manifest, os.environ["GITHUB_SHA"], read(HERE / "release-inputs.json"), version)
                dest.writestr("release.json", raw)
                for name in shared(inventory(manifest)):
                    with src.open(name) as source, dest.open(name, "w") as target:
                        shutil.copyfileobj(source, target)
            seal(selected, work / "portable.age", public)


def publish(work, version, both):
    env = os.environ
    mode, repo, commit = env["DELIVERY"], env["GITHUB_REPOSITORY"], env["GITHUB_SHA"]
    require(mode in ("draft", "publish"), "Invalid publication mode")
    require(mode != "publish" or env["GITHUB_EVENT_NAME"] == "workflow_dispatch", "Explicit dispatch required")
    tag = env["GITHUB_REF_NAME"] if env["GITHUB_REF_TYPE"] == "tag" else f"monitor-{version}"
    require(re.fullmatch(r"[\w.-]+", tag), "Invalid release tag")
    dist, hashes = collect(work, version, commit, both)
    current = git(Path("rs-server"), "ls-remote", "--exit-code", "origin", "refs/heads/hh-develop").split()[0]
    require(current == read(HERE / "release-inputs.json")["sources"]["rs-server"]["commit"],
            "hh-develop advanced during the build. Rebuild before release.")
    api = f"repos/{repo}"
    releases = github("api", "--paginate", f"{api}/releases?per_page=100", "--jq", ".[].tag_name").splitlines()
    require(tag not in releases, f"Release {tag} already exists. Use a new revision.")
    if env["GITHUB_REF_TYPE"] == "tag":
        obj = gh_json(f"{api}/git/ref/tags/{tag}")["object"]
        while obj["type"] == "tag":
            obj = gh_json(f"{api}/git/tags/{obj['sha']}")["object"]
        require(obj["type"] == "commit" and obj["sha"] == commit, "Tag no longer points at this build")
        target = ["--verify-tag"]
    else:
        existing = gh_json(f"{api}/git/matching-refs/tags/{tag}")
        require(not any(item["ref"] == f"refs/tags/{tag}" for item in existing), "Tag already exists")
        target = ["--target", commit]
    v = read(HERE / "release-inputs.json")["version"]
    notes = (HERE.parents[2] / "docs/release-notes" / f"{v}.md").read_text(encoding="utf-8")
    label = "Windows + Ubuntu" if both else "Windows"
    notes += f"\n\n本次资产包含 {label} 安装包。授权用户用 age 解密，核对 SHA-256 后再解压。"
    notes += f"\n\ngen-model {commit}\n\nrs-server hh-develop {current}\n"
    github("release", "create", tag, "--repo", repo, "--draft", *target, "--title",
           f"{label} 监控部署包 {version} HH", "--notes", notes, *(str(dist / n) for n in sorted(hashes)))
    def check(draft):
        release = json.loads(github("release", "view", tag, "--repo", repo,
                                    "--json", "isDraft,assets,url,targetCommitish"))
        if env["GITHUB_REF_TYPE"] != "tag":
            require(release["targetCommitish"] == commit, "Wrong draft target")
        verify_uploaded(release, hashes, draft=draft)
        return release
    release = check(True)
    if mode == "publish":
        github("release", "edit", tag, "--repo", repo, "--draft=false")
        release = check(False)
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"\n[GitHub Release ({mode})]({release['url']})", file=out)


def gh_json(endpoint):
    return json.loads(github("api", endpoint))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("send", "receive", "stage", "publish"))
    parser.add_argument("--linux", action="store_true")
    args = parser.parse_args()
    work = Path(os.environ["MONITOR_WORK"])
    version = os.environ["MONITOR_VERSION"]
    if args.phase == "publish":
        publish(work, version, os.environ.get("PLATFORMS") == "both")
    elif args.phase == "stage":
        if not args.linux:
            checked_files(work / "dist", version)
            validate_pins(read(work / "dist" / package_names(version, False)[1][0]),
                          os.environ["GITHUB_SHA"], read(HERE / "release-inputs.json"), version)
        if os.environ["DELIVERY"] != "verify":
            stage(work / "dist", work / "sealed", version, args.linux, os.environ["RELEASE_RECIPIENT"])
    else:
        exchange(work, version, args.phase == "receive")


if __name__ == "__main__":
    main()
