#!/usr/bin/env python3
"""Which tests mention which endpoint: the coverage half of the release acceptance inventory.

Reads output/release-acceptance/inventory.json (run release_acceptance_inventory.py first),
scans the test sources of gen-model and its sibling repos, and counts for every endpoint
the test files that mention its path. A mention is not proof of a good assertion. An
endpoint that no test mentions is a gap candidate.

    python scripts/release_acceptance_coverage.py            # write the generated files
    python scripts/release_acceptance_coverage.py --check docs/plans/<plan>.md

Writes output/release-acceptance/coverage.json and
docs/plans/release-acceptance/inventory.generated.md. With --check it also verifies that
the plan names every endpoint group and every deploy-dash view area, and exits 1 if not.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_acceptance_inventory as inv  # noqa: E402

TOKEN = re.compile(r"/?(?:api|v1)/[A-Za-z0-9_\-/.]+")
SCRIPT_SUFFIXES = (".ps1", ".py", ".mjs", ".json", ".sh")


def segments(path: str) -> tuple[str, ...]:
    parts = [p for p in path.strip("/").rstrip(".").split("/") if p]
    if parts and parts[0] == "api":
        parts = parts[1:]
    return tuple("{}" if p.startswith(("{", ":", "*")) or p == "{}" else p for p in parts)


def group_of(segs: tuple[str, ...]) -> str:
    if not segs:
        return "(root)"
    if segs[0] == "v1" and len(segs) > 1:
        return segs[1]
    return "/".join(segs[:2]) if segs[0] in ("mbd", "metadata") else segs[0]


def mentions(endpoint: tuple[str, ...], token: tuple[str, ...]) -> bool:
    if len(token) > len(endpoint):
        return False
    static = [i for i, seg in enumerate(endpoint) if seg != "{}"]
    if not static or len(token) <= static[-1]:
        return False
    return all(endpoint[i] == "{}" or endpoint[i] == seg for i, seg in enumerate(token))


def test_corpus(roots: dict[str, Path]) -> dict[str, dict[tuple[str, ...], set[str]]]:
    corpus: dict[str, dict[tuple[str, ...], set[str]]] = {"rust": {}, "js": {}, "script": {}}

    def add(kind: str, label: str, text: str) -> None:
        for match in TOKEN.finditer(text):
            segs = segments(match.group(0))
            if len(segs) >= 2:
                corpus[kind].setdefault(segs, set()).add(label)

    for name, root in roots.items():
        for path in inv.walk(root, (".rs",) + (".ts", ".tsx", ".js", ".mjs", ".cjs") + SCRIPT_SUFFIXES):
            posix = path.as_posix()
            label = f"{name}:{inv.rel(path, root)}"
            if path.suffix == ".rs":
                text = inv.read(path)
                in_tests = "/tests/" in posix or path.name.endswith("tests.rs") or path.name == "tests.rs"
                if in_tests:
                    add("rust", label, text)
                else:
                    found = inv.TEST_MODULE.search(text)
                    if found:
                        add("rust", label, text[found.start():])
            elif inv.JS_TEST_NAME.search(path.name) or "/e2e/" in posix:
                add("js", label, inv.read(path))
            elif path.suffix in SCRIPT_SUFFIXES or path.suffix == ".js":
                parents = set(path.relative_to(root).parts[:-1])
                if parents & {"tests", "scripts", "e2e", "test", "harness", "verification", "workflows"}:
                    add("script", label, inv.read(path))
    return corpus


def count_refs(endpoint: tuple[str, ...], corpus: dict) -> dict[str, int]:
    out = {}
    for kind, tokens in corpus.items():
        files: set[str] = set()
        for token, labels in tokens.items():
            if mentions(endpoint, token):
                files |= labels
        out[kind] = len(files)
    return out


def build(gen_model: Path) -> dict:
    inventory = json.loads((gen_model / "output/release-acceptance/inventory.json").read_text(encoding="utf-8"))
    parent = gen_model.parent
    roots = {"gen-model": gen_model}
    for name in ("rs-server", "plant-ui", "plant3d-web"):
        if (parent / name).exists():
            roots[name] = parent / name
    corpus = test_corpus(roots)

    services: dict[str, list[dict]] = {}
    backend = {item["path"]: item for item in inv.rust_endpoints(gen_model, "crates") if item["kind"] in ("route", "nest")}
    services["gen-model"] = list(backend.values())
    services["deploy-dash"] = inventory["repos"]["deploy-dash"]["endpoints"]
    rs = inventory["repos"].get("rs-server", {})
    services["rs-server"] = [item for item in rs.get("endpoints", []) if item["kind"] != "literal"]

    rows: list[dict] = []
    for service, items in services.items():
        for item in items:
            segs = segments(item["path"])
            methods = item.get("methods") or ([item["method"]] if item.get("method") else [])
            rows.append({
                "service": service, "path": item["path"], "methods": methods, "group": group_of(segs),
                "where": f"{item['file']}:{item['line']}", "refs": count_refs(segs, corpus),
            })

    dd = inventory["repos"]["deploy-dash"]
    dd_root = gen_model / "tools" / "deploy-dash"
    test_texts = [inv.read(dd_root / item["file"]) for item in dd["js_tests"]["files"]]
    views = []
    for view in dd["views"]:
        parts = view.split("/")
        idx = parts.index("views")
        area = parts[idx + 1] if len(parts) > idx + 2 else "(top)"
        stem = Path(view).stem
        views.append({"view": view, "area": area, "test_files": sum(1 for text in test_texts if stem in text)})

    client = []
    web = inventory["repos"].get("plant3d-web", {})
    known = [segments(row["path"]) for row in rows if row["service"] == "gen-model"]
    for item in web.get("client_paths", []):
        segs = segments(item["path"])
        served = any(mentions(endpoint, segs) or endpoint == segs for endpoint in known)
        client.append({"path": item["path"], "group": group_of(segs), "where": f"{item['file']}:{item['line']}", "served_by_backend_route": served})
    return {"generated_at": inventory["generated_at"], "endpoints": rows, "views": views, "frontend_client_paths": client}


def group_table(rows: list[dict], service: str) -> list[tuple]:
    groups: dict[str, list[dict]] = {}
    for row in rows:
        if row["service"] == service:
            groups.setdefault(row["group"], []).append(row)
    table = []
    for name, items in sorted(groups.items(), key=lambda kv: (-len(kv[1]), kv[0])):
        rust = sum(1 for r in items if r["refs"]["rust"])
        js = sum(1 for r in items if r["refs"]["js"])
        script = sum(1 for r in items if r["refs"]["script"])
        none = sum(1 for r in items if not any(r["refs"].values()))
        table.append((name, len(items), rust, js, script, none))
    return table


def render(data: dict) -> str:
    out = [
        "# Release acceptance inventory (generated)",
        "",
        "Generated by `python scripts/release_acceptance_inventory.py` followed by",
        "`python scripts/release_acceptance_coverage.py`. Do not edit by hand.",
        "",
        f"Source scan time: {data['generated_at']}.",
        "",
        "The three count columns are the number of test files that mention the path:",
        "Rust tests, JavaScript or TypeScript tests (unit and e2e), and check scripts.",
        "A mention is not proof of a good assertion. Zero in all three is a gap candidate.",
    ]
    for service in ("gen-model", "deploy-dash", "rs-server"):
        rows = [r for r in data["endpoints"] if r["service"] == service]
        out += ["", f"## {service}: {len(rows)} routes", "", "| Group | Routes | Rust | JS | Script | None |", "|---|---|---|---|---|---|"]
        out += [f"| `{g}` | {n} | {a} | {b} | {c} | {d} |" for g, n, a, b, c, d in group_table(data["endpoints"], service)]
        out += ["", "| Method | Path | Declared at | Rust | JS | Script |", "|---|---|---|---|---|---|"]
        for r in sorted(rows, key=lambda r: (r["group"], r["path"], r["methods"])):
            out.append(f"| {' '.join(r['methods']) or '-'} | `{r['path']}` | `{r['where']}` | {r['refs']['rust']} | {r['refs']['js']} | {r['refs']['script']} |")
    out += ["", f"## deploy-dash views: {len(data['views'])} files", "", "| View file | Area | Test files that name it |", "|---|---|---|"]
    out += [f"| `{v['view']}` | `{v['area']}` | {v['test_files']} |" for v in data["views"]]
    unserved = [c for c in data["frontend_client_paths"] if not c["served_by_backend_route"]]
    out += ["", f"## plant3d-web client paths: {len(data['frontend_client_paths'])}, of which {len(unserved)} match no gen-model route", "", "| Path | Used at |", "|---|---|"]
    out += [f"| `{c['path']}` | `{c['where']}` |" for c in unserved]
    return "\n".join(out) + "\n"


def check(data: dict, plan: Path) -> int:
    text = plan.read_text(encoding="utf-8")
    missing = []
    for service in ("gen-model", "deploy-dash", "rs-server"):
        for name, *_ in group_table(data["endpoints"], service):
            if f"`{name}`" not in text:
                missing.append(f"{service} group {name}")
    for area in sorted({v["area"] for v in data["views"]}):
        if f"`{area}`" not in text:
            missing.append(f"deploy-dash view area {area}")
    for item in missing:
        print("not in plan:", item)
    print(f"check: {len(missing)} missing")
    return 1 if missing else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", help="plan file that must name every group and view area")
    args = parser.parse_args()
    gen_model = Path.cwd()
    data = build(gen_model)
    (gen_model / "output/release-acceptance/coverage.json").write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8")
    generated = gen_model / "docs/plans/release-acceptance/inventory.generated.md"
    generated.parent.mkdir(parents=True, exist_ok=True)
    generated.write_text(render(data), encoding="utf-8")
    for service in ("gen-model", "deploy-dash", "rs-server"):
        table = group_table(data["endpoints"], service)
        total = sum(row[1] for row in table)
        none = sum(row[5] for row in table)
        print(f"== {service}: routes={total} no-test-mention={none}")
        print("   group(routes/rust/js/script/none): " + " ".join(f"{g}({n}/{a}/{b}/{c}/{d})" for g, n, a, b, c, d in table))
    areas: dict[str, list[int]] = {}
    for v in data["views"]:
        slot = areas.setdefault(v["area"], [0, 0])
        slot[0] += 1
        slot[1] += 1 if v["test_files"] else 0
    print("== deploy-dash view areas (files/with-test): " + " ".join(f"{k}({v[0]}/{v[1]})" for k, v in sorted(areas.items())))
    unserved = [c for c in data["frontend_client_paths"] if not c["served_by_backend_route"]]
    print(f"== plant3d-web client paths={len(data['frontend_client_paths'])} matching no gen-model route={len(unserved)}")
    print(f"wrote {generated}")
    return check(data, Path(args.check)) if args.check else 0


if __name__ == "__main__":
    sys.exit(main())