"""Create a draft, verify uploaded asset hashes and publish only on explicit dispatch."""

import json
import os
from pathlib import Path
import re
import subprocess

from prepare_monitor import git, require, sha256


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


def seal_bundles(dist, hashes, recipient):
    """Keep licensed schemas and binaries accessible only to the intended recipient."""
    require(re.fullmatch("age1[a-z0-9]{58}", recipient), "Expected an age public recipient")
    result = {}
    for name, digest in hashes.items():
        if name.endswith((".zip", ".tar.gz")):
            target = dist / (name + ".age")
            subprocess.run(["age", "-r", recipient, "-o", target, dist / name], check=True)
            result[target.name] = sha256(target)
        else:
            result[name] = digest
    return result


def main():
    env = os.environ
    version, mode = env["MONITOR_VERSION"], env["DELIVERY"]
    repo, commit = env["GITHUB_REPOSITORY"], env["GITHUB_SHA"]
    tag = env["GITHUB_REF_NAME"] if env["GITHUB_REF_TYPE"] == "tag" else f"monitor-{version}"
    dist = Path(env["MONITOR_WORK"]) / "dist"
    require(mode in ("verify", "draft", "publish") and re.fullmatch(r"[\w.-]+", tag), "Invalid release")
    require(mode != "publish" or env["GITHUB_EVENT_NAME"] == "workflow_dispatch", "Explicit dispatch required")
    hashes = checked_files(dist, version)
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"### Windows HH {version}\n\n{commit}\n\n", file=out)
        for name, digest in sorted(hashes.items()):
            print(f"- {name}  `{digest}`", file=out)
    if mode == "verify":
        return
    recipient = env.get("RELEASE_RECIPIENT", "")
    if recipient:
        hashes = seal_bundles(dist, hashes, recipient)
        sealed = dist / "SHA256SUMS.age.txt"
        sealed.write_text("".join(f"{v}  {k}\n" for k, v in sorted(hashes.items())), encoding="ascii")
        hashes[sealed.name] = sha256(sealed)
    require(recipient,
            "Publishing licensed packages in public repositories requires an age recipient")
    current = git(Path("rs-server"), "ls-remote", "--exit-code", "origin", "refs/heads/hh-develop").split()[0]
    require(current == env["RS_SERVER_COMMIT"], "hh-develop advanced during the build. Rebuild before release.")
    api = f"repos/{repo}"
    # No clobber. A failed upload leaves an identifiable draft for inspection.
    releases = subprocess.check_output(["gh", "api", "--paginate", f"{api}/releases?per_page=100",
                                        "--jq", ".[].tag_name"], text=True).splitlines()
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
    version_file = Path(__file__).with_name("release-inputs.json")
    release_version = json.loads(version_file.read_text(encoding="utf-8"))["version"]
    notes = (Path(__file__).resolve().parents[3] / "docs/release-notes" /
             f"{release_version}.md").read_text(encoding="utf-8")
    if recipient:
        notes += "\n\n完整包和升级包由 age 加密。授权用户先用对应的身份文件解密，再核对 SHA-256。"
    notes += f"\n\ngen-model {commit}\n\nrs-server hh-develop {current}\n"
    subprocess.run(["gh", "release", "create", tag, "--repo", repo, "--draft", *target,
                    "--title", f"Windows 监控部署包 {version} HH", "--notes", notes,
                    *(str(dist / name) for name in sorted(hashes))], check=True)
    release = json.loads(subprocess.check_output(["gh", "release", "view", tag, "--repo", repo,
                                                 "--json", "isDraft,assets,url"]))
    verify_uploaded(release, hashes)
    if mode == "publish":
        subprocess.run(["gh", "release", "edit", tag, "--repo", repo, "--draft=false"], check=True)
        release = json.loads(subprocess.check_output(["gh", "release", "view", tag, "--repo", repo,
                                                     "--json", "isDraft,assets,url"]))
        verify_uploaded(release, hashes, draft=False)
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"\n[GitHub Release ({mode})]({release['url']})", file=out)


def gh_json(endpoint):
    return json.loads(subprocess.check_output(["gh", "api", endpoint]))


if __name__ == "__main__":
    main()
