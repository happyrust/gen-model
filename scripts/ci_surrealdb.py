"""CI 中校验数据库版本，保证随包 Core 资源与 Rust 依赖来自同一提交。"""

import argparse
import re
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-release", action="store_true", help="只允许现网 2.1.4 fork 走旧发布流程")
    args = parser.parse_args()

    with (ROOT / "Cargo.toml").open("rb") as file:
        deps = tomllib.load(file)["workspace"]["dependencies"]
    with (ROOT / "Cargo.lock").open("rb") as file:
        packages = tomllib.load(file)["package"]

    def locked(name: str) -> dict:
        matches = [p for p in packages if p["name"] == name]
        if len(matches) != 1:
            raise SystemExit(f"Cargo.lock 中必须恰好有一个 {name}")
        return matches[0]

    sdk = locked("surrealdb")
    if args.legacy_release:
        git = deps["surrealdb"].get("git")
        if not git or sdk["version"] != "2.1.4" or not sdk.get("source", "").startswith(f"git+{git}#"):
            raise SystemExit("旧发布通道只接受 SurrealDB 2.1.4 fork，禁止发布评估版")
        return

    if deps["surrealdb"].get("version") != "=4.0.2" or sdk["version"] != "4.0.2":
        raise SystemExit("评估构建要求 Cargo.toml 与 Cargo.lock 同时锁定 SurrealDB 4.0.2")
    core = deps["aios_core"]
    rev = core.get("rev", "")
    if not re.fullmatch(r"[0-9a-f]{40}", rev):
        raise SystemExit("aios_core 必须锁定完整的 git rev")
    if locked("aios_core").get("source") != f"git+{core['git']}?rev={rev}#{rev}":
        raise SystemExit("Cargo.lock 与 Cargo.toml 的 aios_core 提交不一致")
    print(f"core_rev={rev}")


if __name__ == "__main__":
    main()
