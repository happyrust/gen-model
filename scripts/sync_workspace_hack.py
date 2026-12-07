#!/usr/bin/env python3
"""Synchronize dev-only crates/aios-workspace-hack across the gen-model workspace."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
HACK_DIR = REPO_ROOT / "crates" / "aios-workspace-hack"
HACK_TOML = HACK_DIR / "Cargo.toml"
HACK_LIB = HACK_DIR / "src" / "lib.rs"

BENCH_TARGETS = [
    ("aios-increment", ["-p", "aios-increment"]),
    ("aios-rule-check", ["-p", "aios-rule-check"]),
    ("aios-database", ["-p", "aios-database"]),
    ("aios-server", ["-p", "aios-server"]),
    ("default-members", []),
]

EXCLUDE_FROM_HACK = {
    "aios_core",
    "surrealdb",
    "surrealdb-core",
    "e3d-model",
    "e3d-io",
    "e3d-attlib",
    "e3d-draft",
    "plant-mbd",
    "rvm-rs",
    "windows-sys",
    "windows",
    "gpui",
    "winresource",
}

# Packages that opt into the dev-only workspace hack.
HACK_CONSUMERS = [
    REPO_ROOT / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-increment" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-rule-check" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-server" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-review" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-relay" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-rvm-check" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-surface-clearance" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-mesh-tessellate" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-mbd" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-scosel" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-e3d-record" / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-db-hex" / "Cargo.toml",
    REPO_ROOT / "pipe-model" / "Cargo.toml",
    REPO_ROOT / "tools" / "aios-patch" / "Cargo.toml",
    REPO_ROOT / "tools" / "aios-probes" / "Cargo.toml",
]


def load_metadata() -> dict:
    raw = subprocess.check_output(
        ["forge", "metadata", "--format-version", "1"],
        cwd=str(REPO_ROOT),
        text=True,
    )
    return json.loads(raw)


def parse_tree_features(extra_args: list[str], edges: str) -> dict[tuple[str, str], set[str]]:
    proc = subprocess.run(
        ["forge", "tree", "-e", edges, "--prefix", "depth"] + extra_args,
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=True,
    )
    depth_re = re.compile(r"^(\d+)(.+)$")
    ver_re = re.compile(r"^(\S+)\s+v(\S+)")
    pending_features_at_depth: dict[int, tuple[str, str]] = {}
    out: dict[tuple[str, str], set[str]] = {}

    for raw in proc.stdout.splitlines():
        m = depth_re.match(raw.strip())
        if not m:
            continue
        depth = int(m.group(1))
        text = m.group(2).strip()
        for k in [d for d in list(pending_features_at_depth) if d >= depth]:
            del pending_features_at_depth[k]

        if " feature " in text:
            crate, right = text.split(" feature ", 1)
            crate = crate.strip()
            feat = right.strip().strip('"').split()[0].strip('"')
            pending_features_at_depth[depth] = (crate, feat)
        else:
            vm = ver_re.match(text)
            if vm:
                crate, ver = vm.group(1), vm.group(2)
                out.setdefault((crate, ver), set())
                for d, (fc, fn) in list(pending_features_at_depth.items()):
                    if fc == crate and d < depth:
                        out[(crate, ver)].add(fn)
    return out


def parse_crate_level_diffs(targets: list[tuple[str, list[str]]]) -> dict[str, dict[str, tuple[str, ...]]]:
    """Same metric as bench_test_compile.py (`forge tree -e features --prefix none`)."""
    res = {}
    for name, extra in targets:
        proc = subprocess.run(
            ["forge", "tree", "-e", "features", "--prefix", "none"] + extra,
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        feats: dict[str, set[str]] = {}
        for line in proc.stdout.splitlines():
            line = line.strip()
            if " feature " in line:
                parts = line.split(" feature ", 1)
                crate = parts[0].strip()
                feat = parts[1].strip().strip('"').split()[0].strip('"')
                feats.setdefault(crate, set()).add(feat)
        res[name] = feats
    all_crates = set().union(*[d.keys() for d in res.values()])
    diffs = {}
    for c in sorted(all_crates):
        sets = {name: tuple(sorted(res[name][c])) for name in res if c in res[name]}
        if len(set(sets.values())) > 1:
            diffs[c] = sets
    return diffs


def analyze_versioned_diffs(
    targets: list[tuple[str, list[str]]],
    edges: str,
) -> dict[tuple[str, str], dict]:
    meta = load_metadata()
    ws_ids = set(meta["workspace_members"])
    ws_names = {p["name"] for p in meta["packages"] if p["id"] in ws_ids}
    pkg_meta = {(p["name"], p["version"]): p for p in meta["packages"]}

    per_t = {name: parse_tree_features(args, edges) for name, args in targets}
    all_kv = set().union(*[d.keys() for d in per_t.values()])
    diffs = {}
    for kv in sorted(all_kv):
        if kv[0] in ws_names or kv[0] in EXCLUDE_FROM_HACK:
            continue
        sets = {t: tuple(sorted(per_t[t][kv])) for t, _ in targets if kv in per_t[t]}
        if len(set(sets.values())) > 1:
            union_f = sorted(set().union(*sets.values()))
            p = pkg_meta.get(kv, {})
            declared_features = set(p.get("features", {}).keys())
            valid_f = [f for f in union_f if f == "default" or f in declared_features]
            if not valid_f and not union_f:
                continue
            diffs[kv] = {
                "union": valid_f,
                "source": p.get("source"),
                "per_target": sets,
            }
    return diffs


def format_dep_entry(alias: str, name: str, ver: str, source: str | None, features: list[str]) -> str:
    has_default = "default" in features
    non_default = [f for f in features if f != "default"]
    parts = []
    if alias != name:
        parts.append(f'package = "{name}"')
    if source and source.startswith("git+"):
        url = source.split("+", 1)[1].split("?")[0].split("#")[0]
        rev = source.split("#", 1)[1] if "#" in source else None
        parts.append(f'git = "{url}"')
        if rev:
            parts.append(f'rev = "{rev}"')
    else:
        ver_req = ver.split("+", 1)[0]
        parts.append(f'version = "={ver_req}"')
    if not has_default:
        parts.append("default-features = false")
    if non_default:
        feat_str = ", ".join(f'"{f}"' for f in non_default)
        parts.append(f"features = [{feat_str}]")
    return f"{alias} = {{ " + ", ".join(parts) + " }"


def generate_hack_crate(include_host: bool = False) -> tuple[int, int]:
    t_diffs = analyze_versioned_diffs(BENCH_TARGETS, "features,no-build,no-proc-macro")
    h_diffs = analyze_versioned_diffs(BENCH_TARGETS, "features") if include_host else {}

    target_entries: dict[tuple[str, str], dict] = dict(t_diffs)
    host_entries: dict[tuple[str, str], dict] = {
        kv: info for kv, info in h_diffs.items() if kv not in target_entries
    }

    def render_entries(entries: dict[tuple[str, str], dict]) -> list[str]:
        by_name: dict[str, list[tuple[str, dict]]] = {}
        for (name, ver), info in sorted(entries.items()):
            by_name.setdefault(name, []).append((ver, info))
        lines = []
        for name, items in sorted(by_name.items()):
            for idx, (ver, info) in enumerate(items):
                if len(items) == 1:
                    alias = name
                else:
                    safe_ver = re.sub(r"[^a-zA-Z0-9]+", "_", ver).strip("_")
                    alias = f"{name}_{safe_ver}"
                lines.append(format_dep_entry(alias, name, ver, info["source"], info["union"]))
        return lines

    HACK_DIR.mkdir(parents=True, exist_ok=True)
    (HACK_DIR / "src").mkdir(parents=True, exist_ok=True)
    if not HACK_LIB.exists():
        HACK_LIB.write_text("// Auto-generated dev/test workspace-hack crate.\n", encoding="utf-8")

    lines = [
        "# Generated by scripts/sync_workspace_hack.py. Do not edit manually.",
        "[package]",
        'name = "aios-workspace-hack"',
        'version = "0.1.0"',
        'edition = "2024"',
        "publish = false",
        'description = "Dev/test-only feature unification crate to eliminate cross-package Cargo rebuilds"',
        "",
        "[lints.cargo]",
        'unused_dependencies = "allow"',
        "",
        "[dependencies]",
    ]
    lines.extend(render_entries(target_entries))
    if host_entries:
        lines.extend(["", "[build-dependencies]"])
        lines.extend(render_entries(host_entries))
    lines.append("")
    HACK_TOML.write_text("\n".join(lines), encoding="utf-8")
    return len(target_entries), len(host_entries)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--generate", action="store_true", help="Generate crates/aios-workspace-hack")
    parser.add_argument("--include-host", action="store_true", help="Include host-only crates in [build-dependencies]")
    parser.add_argument("--check", action="store_true", help="Fail if any feature differences remain across 5 bench targets")
    args = parser.parse_args()

    if args.generate:
        t_cnt, h_cnt = generate_hack_crate(include_host=args.include_host)
        print(f"Generated {HACK_TOML}: {t_cnt} target deps, {h_cnt} build deps")
        return 0

    t_diffs = analyze_versioned_diffs(BENCH_TARGETS, "features,no-build,no-proc-macro")
    crate_diffs = parse_crate_level_diffs(BENCH_TARGETS)
    print(f"target-only versioned diffs (excluding aios_core/surrealdb): {len(t_diffs)}")
    for (name, ver), info in sorted(t_diffs.items()):
        print(f"  {name} {ver}: {info['union']}")
    print(f"crate-level all-edge diffs (bench_test_compile metric): {len(crate_diffs)}")
    for c in sorted(crate_diffs):
        print(f"  {c}: { {k: list(v) for k, v in crate_diffs[c].items()} }")
    if args.check:
        return 1 if len(t_diffs) > 0 else 0
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
