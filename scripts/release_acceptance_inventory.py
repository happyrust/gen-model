#!/usr/bin/env python3
"""First-hand inventory for the release acceptance plan.

Scans source, never docs: HTTP endpoints, UI views, test entry points, CI jobs and
package scripts of gen-model (with tools/deploy-dash) and its three sibling repos.
Read-only. Writes one JSON file and prints a short summary.

    python scripts/release_acceptance_inventory.py [--out output/release-acceptance/inventory.json]

Run it from the gen-model repository root. Sibling repos are expected next to it
(../rs-server, ../plant-ui, ../plant3d-web); a missing one is reported, not fatal.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

SKIP_DIRS = {
    ".git", "node_modules", "target", "dist", "build", ".venv", "vendor", "output", "outputs",
    "artifacts", "logs", "tmp", "test-results", "playwright-report", "coverage", ".tgrep",
    ".astrolabe", ".context", ".agent-chat", ".agent-tmp", ".scratch", ".cursor", ".kiro",
    ".claude", ".codex", "__pycache__", ".pytest_cache", "releases", "wiki", "attachments",
    ".cloud-attachments", "test_data", "test-data", "examples_output", ".surreal", "runtime",
}

RUST_TEST = re.compile(r"#\[(?:tokio::)?test\b")
AXUM_ROUTE = re.compile(r"\.(route|nest)\(\s*\"([^\"]+)\"")
ROUTE_METHOD = re.compile(r"\b(get|post|put|delete|patch)\(")
AGENT_ROUTE = re.compile(r"\(\s*\"(GET|POST|PUT|DELETE|PATCH)\"\s*,\s*\[([^\]]*)\]\s*\)")
MATCH_HANDLER = re.compile(r"=>\s*([A-Za-z_][\w:]*)")
TEST_MODULE = re.compile(r"#\[cfg\(test\)\]\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+\w+")


def production_part(text: str) -> str:
    """Source up to the first test module. A lone #[cfg(test)] item does not end it."""
    found = TEST_MODULE.search(text)
    return text[: found.start()] if found else text
PATH_LITERAL = re.compile(r"\"(/(?:api|files|ws|health|metrics)[A-Za-z0-9_\-/{}:.*]*)\"")
CLIENT_PATH = re.compile(r"[`'\"](/(?:api|files|ws)/[^`'\"\s?#]*)")
JS_CASE = re.compile(r"(?<![\w.])(?:it|test)(?:\.(?:only|skip|each\([^)]*\)))?\(\s*[`'\"]")
CI_JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")
JS_TEST_NAME = re.compile(r"\.(?:test|spec)\.(?:ts|tsx|js|mjs|cjs)$")


def walk(root: Path, suffixes: tuple[str, ...]):
    stack = [root]
    while stack:
        cur = stack.pop()
        try:
            entries = list(cur.iterdir())
        except OSError:
            continue
        for entry in entries:
            if entry.is_dir():
                if entry.name not in SKIP_DIRS and not entry.is_symlink():
                    stack.append(entry)
            elif entry.name.endswith(suffixes):
                yield entry


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def rel(path: Path, root: Path) -> str:
    return path.relative_to(root).as_posix()


def git_state(root: Path) -> dict:
    def run(*args: str) -> str:
        try:
            return subprocess.run(
                ["git", "-C", str(root), *args], capture_output=True, text=True, timeout=60
            ).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            return ""

    dirty = [ln for ln in run("status", "--porcelain").splitlines() if ln.strip()]
    return {"branch": run("rev-parse", "--abbrev-ref", "HEAD"), "head": run("rev-parse", "--short", "HEAD"), "dirty_files": len(dirty)}


def rust_endpoints(root: Path, sub: str) -> list[dict]:
    found: dict[tuple[str, str], dict] = {}
    base = root / sub
    for path in walk(base, (".rs",)):
        text = read(path)
        if "/tests/" in path.as_posix() or path.name.endswith("tests.rs"):
            continue
        body = production_part(text)
        for m in AXUM_ROUTE.finditer(body):
            lineno = body.count("\n", 0, m.start()) + 1
            tail = body[m.end() : m.end() + 200].split(".route(")[0].split(".nest(")[0]
            methods = sorted({name.upper() for name in ROUTE_METHOD.findall(tail)})
            found.setdefault((m.group(2), m.group(1)), {"path": m.group(2), "kind": m.group(1), "methods": methods, "file": rel(path, root), "line": lineno})
        for m in PATH_LITERAL.finditer(body):
            lineno = body.count("\n", 0, m.start()) + 1
            found.setdefault((m.group(1), "literal"), {"path": m.group(1), "kind": "literal", "file": rel(path, root), "line": lineno})
    by_path: dict[str, dict] = {}
    for (path_value, kind), item in sorted(found.items()):
        if path_value not in by_path or kind != "literal":
            by_path[path_value] = item
    return sorted(by_path.values(), key=lambda item: item["path"])


def agent_routes(root: Path, sub: str) -> list[dict]:
    """Routes written as match arms: ("GET", ["v1", "sites", _]) => handler."""
    found: dict[tuple[str, str], dict] = {}
    for path in walk(root / sub, (".rs",)):
        body = production_part(read(path))
        for m in AGENT_ROUTE.finditer(body):
            segments = [part.strip() for part in m.group(2).split(",") if part.strip()]
            route = "/" + "/".join(seg.strip('"') if seg.startswith('"') else "{}" for seg in segments)
            handler = MATCH_HANDLER.search(body, m.end())
            name = handler.group(1) if handler and handler.start() - m.end() < 400 else ""
            found.setdefault((m.group(1), route), {"method": m.group(1), "path": route, "kind": "match-arm", "handler": name, "file": rel(path, root), "line": body.count("\n", 0, m.start()) + 1})
    return sorted(found.values(), key=lambda item: (item["path"], item["method"]))


def rust_tests(root: Path, sub: str = "") -> dict:
    per_dir: dict[str, int] = {}
    integration: list[str] = []
    base = root / sub if sub else root
    for path in walk(base, (".rs",)):
        count = len(RUST_TEST.findall(read(path)))
        relative = rel(path, root)
        parts = relative.split("/")
        if "tests" in parts[:-1] and "src" not in parts[:-1]:
            integration.append(relative)
        if count:
            key = "/".join(parts[: 2 if parts[0] in ("crates", "tools") else 1])
            if parts[0] == "tools" and len(parts) > 2:
                key = "/".join(parts[:3])
            per_dir[key] = per_dir.get(key, 0) + count
    return {"test_attrs_by_area": dict(sorted(per_dir.items())), "test_attrs_total": sum(per_dir.values()), "integration_files": sorted(integration)}


def js_tests(root: Path, sub: str = "") -> dict:
    files: list[dict] = []
    base = root / sub if sub else root
    for path in walk(base, (".ts", ".tsx", ".js", ".mjs", ".cjs")):
        if JS_TEST_NAME.search(path.name):
            files.append({"file": rel(path, root), "cases": len(JS_CASE.findall(read(path)))})
    files.sort(key=lambda item: item["file"])
    by_top: dict[str, list[int]] = {}
    for item in files:
        parts = item["file"].split("/")
        top = "/".join(parts[: min(len(parts) - 1, 2 + (1 if sub else 0))]) or "."
        slot = by_top.setdefault(top, [0, 0])
        slot[0] += 1
        slot[1] += item["cases"]
    return {"files": files, "file_count": len(files), "case_count": sum(item["cases"] for item in files), "by_area": {k: {"files": v[0], "cases": v[1]} for k, v in sorted(by_top.items())}}


def listed(root: Path, sub: str, suffixes: tuple[str, ...], name_filter=None) -> list[str]:
    base = root / sub
    if not base.exists():
        return []
    out = [rel(p, root) for p in walk(base, suffixes) if name_filter is None or name_filter(p.name)]
    return sorted(out)


def ci_jobs(root: Path) -> dict:
    jobs: dict[str, list[str]] = {}
    workflows = root / ".github" / "workflows"
    if not workflows.exists():
        return jobs
    for path in sorted(workflows.glob("*.y*ml")):
        names: list[str] = []
        in_jobs = False
        for line in read(path).splitlines():
            if line.startswith("jobs:"):
                in_jobs = True
                continue
            if in_jobs and line and not line.startswith(" ") and not line.startswith("#"):
                in_jobs = False
            if in_jobs:
                m = CI_JOB.match(line)
                if m:
                    names.append(m.group(1))
        jobs[path.name] = names
    return jobs


def package_scripts(path: Path) -> dict:
    try:
        return json.loads(read(path)).get("scripts", {})
    except (ValueError, AttributeError):
        return {}


def client_paths(root: Path, sub: str) -> list[dict]:
    found: dict[str, dict] = {}
    for path in walk(root / sub, (".ts", ".tsx", ".vue", ".js", ".mjs")):
        if JS_TEST_NAME.search(path.name):
            continue
        for lineno, line in enumerate(read(path).splitlines(), 1):
            for m in CLIENT_PATH.finditer(line):
                value = re.sub(r"\$\{[^}]*\}", "{}", m.group(1)).rstrip("/")
                entry = found.setdefault(value, {"path": value, "file": rel(path, root), "line": lineno, "uses": 0})
                entry["uses"] += 1
    return sorted(found.values(), key=lambda item: item["path"])


def views(root: Path, sub: str) -> list[str]:
    return listed(root, sub, (".vue", ".tsx"))


def prefix_histogram(items: list[dict], depth: int = 3) -> dict:
    hist: dict[str, int] = {}
    for item in items:
        key = "/".join(item["path"].split("/")[: depth + 1])
        hist[key] = hist.get(key, 0) + 1
    return dict(sorted(hist.items(), key=lambda kv: (-kv[1], kv[0])))


def is_check_script(name: str) -> bool:
    low = name.lower()
    return low.startswith(("test-", "verify-", "run-", "walk", "webcheck", "invoke-")) or "e2e" in low or "check" in low or "gate" in low


def scan(gen_model: Path) -> dict:
    parent = gen_model.parent
    repos: dict[str, dict] = {}

    gm: dict = {"path": str(gen_model), "git": git_state(gen_model)}
    gm["endpoints"] = rust_endpoints(gen_model, "crates/aios-server/src")
    gm["rust_tests"] = rust_tests(gen_model)
    gm["ci"] = ci_jobs(gen_model)
    gm["python_tests"] = listed(gen_model, "python/tests", (".py",), lambda n: n.startswith("test_")) + listed(gen_model, "tests/python", (".py",), lambda n: n.startswith("test_"))
    gm["check_scripts"] = listed(gen_model, "scripts", (".ps1", ".py", ".mjs"), is_check_script)
    repos["gen-model"] = gm

    dd_root = gen_model / "tools" / "deploy-dash"
    dd: dict = {"path": str(dd_root), "git": gm["git"]}
    dd["endpoints"] = agent_routes(dd_root, "deploy-agent/src")
    dd["upstream_paths"] = rust_endpoints(dd_root, "deploy-agent/src")
    dd["rust_tests"] = rust_tests(dd_root)
    dd["views"] = views(dd_root, "web-vue/src/views")
    dd["js_tests"] = js_tests(dd_root, "web-vue")
    dd["package_scripts"] = package_scripts(dd_root / "web-vue" / "package.json")
    dd["check_scripts"] = listed(dd_root, "tests", (".ps1", ".js", ".mjs", ".json")) + listed(dd_root, "web-vue/scripts", (".mjs", ".js", ".ps1"))
    dd["client_paths"] = client_paths(dd_root, "web-vue/src")
    repos["deploy-dash"] = dd

    for name in ("rs-server", "plant-ui", "plant3d-web"):
        root = parent / name
        if not root.exists():
            repos[name] = {"path": str(root), "missing": True}
            continue
        item: dict = {"path": str(root), "git": git_state(root), "ci": ci_jobs(root)}
        if (root / "Cargo.toml").exists():
            item["endpoints"] = rust_endpoints(root, "src") if (root / "src").exists() else []
            if (root / "crates").exists():
                item["endpoints"] += rust_endpoints(root, "crates")
            item["rust_tests"] = rust_tests(root)
            if name == "plant-ui":
                item["upstream_paths"] = item.pop("endpoints")
        for web in (".", "web", "ui"):
            pkg = root / web / "package.json"
            if pkg.exists():
                item.setdefault("package_scripts", {})[web] = package_scripts(pkg)
        item["js_tests"] = js_tests(root)
        if (root / "src").exists() and name == "plant3d-web":
            item["client_paths"] = client_paths(root, "src")
            item["views"] = views(root, "src/views") or views(root, "src/pages")
            item["src_top"] = sorted(p.name for p in (root / "src").iterdir() if p.is_dir())
        item["check_scripts"] = listed(root, "scripts", (".ps1", ".py", ".mjs", ".sh", ".ts"), is_check_script)
        item["e2e_files"] = [f for f in (listed(root, "e2e", (".ts", ".js", ".mjs")) + listed(root, "test", (".ts", ".js", ".mjs")))]
        repos[name] = item

    return {"generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"), "repos": repos}


def summary(data: dict) -> str:
    lines: list[str] = []
    for name, repo in data["repos"].items():
        if repo.get("missing"):
            lines.append(f"== {name}: MISSING at {repo['path']}")
            continue
        git = repo.get("git", {})
        lines.append(f"== {name}  branch={git.get('branch')} head={git.get('head')} dirty_files={git.get('dirty_files')}")
        if "endpoints" in repo:
            kinds: dict[str, int] = {}
            for item in repo["endpoints"]:
                kinds[item["kind"]] = kinds.get(item["kind"], 0) + 1
            lines.append(f"  server path literals: {len(repo['endpoints'])} {kinds}")
            top = list(prefix_histogram(repo["endpoints"]).items())[:14]
            lines.append("    by prefix: " + ", ".join(f"{k}={v}" for k, v in top))
        if "upstream_paths" in repo:
            lines.append(f"  upstream path literals (calls to another service): {len(repo['upstream_paths'])}")
        if "client_paths" in repo:
            lines.append(f"  client path literals: {len(repo['client_paths'])}")
            top = list(prefix_histogram(repo["client_paths"]).items())[:14]
            lines.append("    by prefix: " + ", ".join(f"{k}={v}" for k, v in top))
        if "views" in repo:
            lines.append(f"  view files: {len(repo['views'])}")
        if "src_top" in repo:
            lines.append("  src dirs: " + " ".join(repo["src_top"]))
        if "rust_tests" in repo:
            rt = repo["rust_tests"]
            lines.append(f"  rust #[test] attrs: {rt['test_attrs_total']}; integration files: {len(rt['integration_files'])}")
            top = sorted(rt["test_attrs_by_area"].items(), key=lambda kv: -kv[1])[:12]
            lines.append("    by area: " + ", ".join(f"{k}={v}" for k, v in top))
        if "js_tests" in repo:
            jt = repo["js_tests"]
            lines.append(f"  js test files: {jt['file_count']}; cases: {jt['case_count']}")
            top = sorted(jt["by_area"].items(), key=lambda kv: -kv[1]["cases"])[:10]
            lines.append("    by area: " + ", ".join(f"{k}={v['files']}f/{v['cases']}c" for k, v in top))
        if repo.get("e2e_files"):
            lines.append(f"  e2e/test dir files: {len(repo['e2e_files'])}")
        if repo.get("python_tests"):
            lines.append(f"  python test files: {len(repo['python_tests'])}")
        if repo.get("check_scripts"):
            lines.append(f"  check scripts: {len(repo['check_scripts'])}")
        if repo.get("ci"):
            lines.append("  ci: " + "; ".join(f"{k}[{len(v)}]" for k, v in repo["ci"].items()))
        scripts = repo.get("package_scripts")
        if scripts:
            if all(isinstance(v, dict) for v in scripts.values()):
                for web, table in scripts.items():
                    lines.append(f"  package scripts ({web}): " + " ".join(sorted(table)))
            else:
                lines.append("  package scripts: " + " ".join(sorted(scripts)))
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", default="output/release-acceptance/inventory.json")
    args = parser.parse_args()
    gen_model = Path.cwd()
    if not (gen_model / "crates" / "aios-server").exists():
        print("run this from the gen-model repository root", file=sys.stderr)
        return 2
    data = scan(gen_model)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8")
    print(summary(data))
    print(f"wrote {out} ({out.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
