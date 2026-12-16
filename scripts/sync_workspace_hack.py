#!/usr/bin/env python3
"""Synchronize dev-only crates/aios-workspace-hack across all gen-model workspace members."""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
from pathlib import Path

CARGO_CMD = shutil.which("forge") or "cargo"

REPO_ROOT = Path(__file__).resolve().parent.parent
HACK_DIR = REPO_ROOT / "crates" / "aios-workspace-hack"
HACK_TOML = HACK_DIR / "Cargo.toml"
HACK_LIB = HACK_DIR / "src" / "lib.rs"
LOCK_FILE = REPO_ROOT / "Cargo.lock"

EXCLUDED_MEMBERS = {"aios-py", "aios-workspace-hack"}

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

SPECIAL_UNIFIED_CRATES = ("aios_core", "surrealdb", "surrealdb-core")

HACK_CONSUMERS = [
    REPO_ROOT / "Cargo.toml",
    REPO_ROOT / "crates" / "aios-surreal-compat" / "Cargo.toml",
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

LINE_RE = re.compile(r"^(\S+)\s+v(\S+)(?:\s+\([^)]+\))?\s+\[([^\]]*)\]")


def load_metadata() -> dict:
    raw = subprocess.check_output(
        [CARGO_CMD, "metadata", "--format-version", "1"],
        cwd=str(REPO_ROOT),
        text=True,
    )
    return json.loads(raw)


def discover_scan_targets(meta: dict) -> tuple[list[tuple[str, list[str]]], list[Path], set[str]]:
    ws_ids = set(meta["workspace_members"])
    ws_pkgs = [p for p in meta["packages"] if p["id"] in ws_ids]
    ws_names = {p["name"] for p in ws_pkgs}
    managed = sorted(
        (p for p in ws_pkgs if p["name"] not in EXCLUDED_MEMBERS),
        key=lambda p: p["name"],
    )
    targets: list[tuple[str, list[str]]] = [
        (p["name"], ["-p", p["name"]]) for p in managed
    ]
    targets.append(("default-members", []))
    manifest_paths = [Path(p["manifest_path"]).resolve() for p in managed]
    return targets, manifest_paths, ws_names


def parse_resolved_features(
    extra_args: list[str],
    edges: str,
    skip_proc_macro: bool,
    target: str | None = None,
) -> dict[tuple[str, str], tuple[str, ...]]:
    target_args = ["--target", target] if target else []
    proc = subprocess.run(
        [CARGO_CMD, "tree", "-e", edges, "--prefix", "none", "-f", "{p} [{f}]"] + extra_args + target_args,
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=True,
    )
    merged: dict[tuple[str, str], set[str]] = {}
    for raw in proc.stdout.splitlines():
        line = raw.strip()
        if not line:
            continue
        if skip_proc_macro and "(proc-macro)" in line:
            continue
        m = LINE_RE.match(line)
        if not m:
            continue
        crate, ver, feat_str = m.group(1), m.group(2), m.group(3)
        feats = {f.strip() for f in feat_str.split(",") if f.strip()}
        merged.setdefault((crate, ver), set()).update(feats)
    return {kv: tuple(sorted(fs)) for kv, fs in merged.items()}


def analyze_versioned_diffs(
    meta: dict,
    targets: list[tuple[str, list[str]]],
    ws_names: set[str],
    edges: str,
    skip_proc_macro: bool,
    target: str | None = None,
) -> tuple[dict[tuple[str, str], dict], dict[str, dict[tuple[str, str], tuple[str, ...]]]]:
    pkg_meta = {(p["name"], p["version"]): p for p in meta["packages"]}
    per_t = {name: parse_resolved_features(args, edges, skip_proc_macro, target) for name, args in targets}
    all_kv = set().union(*[d.keys() for d in per_t.values()])
    diffs: dict[tuple[str, str], dict] = {}
    for kv in sorted(all_kv):
        if kv[0] in ws_names or kv[0] in EXCLUDE_FROM_HACK:
            continue
        sets = {t: per_t[t][kv] for t, _ in targets if kv in per_t[t]}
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
    return diffs, per_t


def check_special_crates(
    per_t: dict[str, dict[tuple[str, str], tuple[str, ...]]],
) -> dict[str, dict[str, list[str]]]:
    mismatches: dict[str, dict[str, list[str]]] = {}
    for crate_name in SPECIAL_UNIFIED_CRATES:
        observed: dict[str, list[str]] = {}
        for target_name, fmap in per_t.items():
            for (name, _ver), feats in fmap.items():
                if name == crate_name:
                    observed[target_name] = list(feats)
        if len({tuple(v) for v in observed.values()}) > 1:
            mismatches[crate_name] = observed
    return mismatches


def format_dep_entry(alias: str, name: str, ver: str, source: str | None, features: list[str]) -> str:
    has_default = "default" in features
    non_default = [f for f in features if f != "default"]
    parts = []
    if alias != name:
        parts.append(f'package = "{name}"')
    if source and source.startswith("git+"):
        url = source.split("+", 1)[1].split("?")[0].split("#")[0]
        parts.append(f'git = "{url}"')
        query = source.split("?", 1)[1].split("#", 1)[0] if "?" in source else ""
        for key in ("rev", "branch", "tag"):
            m_q = re.search(rf"(?:^|&){key}=([^&#]+)", query)
            if m_q:
                parts.append(f'{key} = "{m_q.group(1)}"')
                break
    else:
        ver_req = ver.split("+", 1)[0]
        parts.append(f'version = "={ver_req}"')
    if not has_default:
        parts.append("default-features = false")
    if non_default:
        feat_str = ", ".join(f'"{f}"' for f in non_default)
        parts.append(f"features = [{feat_str}]")
    return f"{alias} = {{ " + ", ".join(parts) + " }"


def render_hack_toml(
    target_entries: dict[tuple[str, str], dict],
    host_entries: dict[tuple[str, str], dict],
) -> str:
    def render_entries(entries: dict[tuple[str, str], dict]) -> list[str]:
        by_name: dict[str, list[tuple[str, dict]]] = {}
        for (name, ver), info in sorted(entries.items()):
            by_name.setdefault(name, []).append((ver, info))
        lines = []
        for name, items in sorted(by_name.items()):
            for ver, info in items:
                if len(items) == 1:
                    alias = name
                else:
                    safe_ver = re.sub(r"[^a-zA-Z0-9]+", "_", ver).strip("_")
                    alias = f"{name}_{safe_ver}"
                lines.append(format_dep_entry(alias, name, ver, info["source"], info["union"]))
        return lines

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
    return "\n".join(lines)


def minimal_hack_toml() -> str:
    return (
        "# Temporary empty manifest for idempotent feature-diff discovery.\n"
        "[package]\n"
        'name = "aios-workspace-hack"\n'
        'version = "0.1.0"\n'
        'edition = "2024"\n'
        "publish = false\n\n"
        "[lints.cargo]\n"
        'unused_dependencies = "allow"\n'
    )


def generate_hack_crate(include_host: bool = False) -> tuple[int, int]:
    HACK_DIR.mkdir(parents=True, exist_ok=True)
    (HACK_DIR / "src").mkdir(parents=True, exist_ok=True)
    if not HACK_LIB.exists():
        HACK_LIB.write_text("// Auto-generated dev/test workspace-hack crate.\n", encoding="utf-8")

    prev_toml = HACK_TOML.read_text(encoding="utf-8") if HACK_TOML.exists() else None
    prev_lock = LOCK_FILE.read_text(encoding="utf-8") if LOCK_FILE.exists() else None

    try:
        HACK_TOML.write_text(minimal_hack_toml(), encoding="utf-8")
        meta = load_metadata()
        targets, _, ws_names = discover_scan_targets(meta)
        t_diffs, _ = analyze_versioned_diffs(
            meta, targets, ws_names, "no-build,no-proc-macro", skip_proc_macro=True
        )
        h_diffs, _ = (
            analyze_versioned_diffs(
                meta, targets, ws_names, "normal,dev,build", skip_proc_macro=False
            )
            if include_host
            else ({}, {})
        )

        target_entries: dict[tuple[str, str], dict] = dict(t_diffs)
        host_entries: dict[tuple[str, str], dict] = {}
        for _pass in range(3):
            host_entries = {}
            for kv, info in h_diffs.items():
                if kv not in target_entries:
                    host_entries[kv] = info
                elif set(info["union"]) - set(target_entries[kv]["union"]):
                    combined = sorted(set(info["union"]) | set(target_entries[kv]["union"]))
                    host_entries[kv] = {
                        "union": combined,
                        "source": info["source"],
                        "per_target": info["per_target"],
                    }
            HACK_TOML.write_text(render_hack_toml(target_entries, host_entries), encoding="utf-8")
            meta_pass = load_metadata()
            t_extra, _ = analyze_versioned_diffs(
                meta_pass, targets, ws_names, "no-build,no-proc-macro", skip_proc_macro=True
            )
            h_extra, _ = (
                analyze_versioned_diffs(
                    meta_pass, targets, ws_names, "normal,dev,build", skip_proc_macro=False
                )
                if include_host
                else ({}, {})
            )
            changed = False
            for kv, info in t_extra.items():
                if kv not in target_entries:
                    target_entries[kv] = info
                    changed = True
                else:
                    merged_u = sorted(set(target_entries[kv]["union"]) | set(info["union"]))
                    if merged_u != target_entries[kv]["union"]:
                        target_entries[kv]["union"] = merged_u
                        changed = True
            for kv, info in h_extra.items():
                if kv not in h_diffs:
                    h_diffs[kv] = info
                    changed = True
                else:
                    merged_u = sorted(set(h_diffs[kv]["union"]) | set(info["union"]))
                    if merged_u != h_diffs[kv]["union"]:
                        h_diffs[kv]["union"] = merged_u
                        changed = True
            if not changed:
                break
    finally:
        if prev_lock is not None:
            LOCK_FILE.write_text(prev_lock, encoding="utf-8")
        if prev_toml is not None:
            HACK_TOML.write_text(prev_toml, encoding="utf-8")

    rendered = render_hack_toml(target_entries, host_entries)
    HACK_TOML.write_text(rendered, encoding="utf-8")
    load_metadata()
    return len(target_entries), len(host_entries)


def verify_consumer_wiring(expected_manifests: list[Path]) -> list[str]:
    errors: list[str] = []
    configured = {p.resolve() for p in HACK_CONSUMERS}
    expected = set(expected_manifests)
    missing_from_list = sorted(str(p.relative_to(REPO_ROOT)) for p in expected - configured)
    extra_in_list = sorted(str(p.relative_to(REPO_ROOT)) for p in configured - expected)
    if missing_from_list:
        errors.append(f"HACK_CONSUMERS missing members: {missing_from_list}")
    if extra_in_list:
        errors.append(f"HACK_CONSUMERS unexpected members: {extra_in_list}")
    for path in sorted(expected):
        text = path.read_text(encoding="utf-8")
        if "aios-workspace-hack" not in text:
            errors.append(f"{path.relative_to(REPO_ROOT)} missing aios-workspace-hack dev-dependency")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--generate", action="store_true", help="Generate crates/aios-workspace-hack idempotently")
    parser.add_argument("--include-host", action="store_true", help="Include host/build diffs in [build-dependencies]")
    parser.add_argument("--check", action="store_true", help="Read-only check across all 16 members and default-members")
    parser.add_argument(
        "--target",
        help="Resolve features for this target triple instead of the host (read-only check only). "
        "The hack crate is generated on one platform; other hosts resolve platform-only crates differently.",
    )
    args = parser.parse_args()
    if args.generate and args.target:
        parser.error("--target only applies to the read-only check")

    if args.generate:
        t_cnt, h_cnt = generate_hack_crate(include_host=args.include_host)
        print(f"Generated {HACK_TOML}: {t_cnt} target deps, {h_cnt} build deps")
        return 0

    meta = load_metadata()
    targets, expected_manifests, ws_names = discover_scan_targets(meta)
    wiring_errors = verify_consumer_wiring(expected_manifests)
    t_diffs, per_t = analyze_versioned_diffs(
        meta, targets, ws_names, "no-build,no-proc-macro", skip_proc_macro=True, target=args.target
    )
    special_mismatches = check_special_crates(per_t)

    print(f"features resolved for: {args.target or 'host'}")
    print(f"managed workspace members covered: {len(expected_manifests)} (+ default-members)")
    print(f"consumer wiring errors: {len(wiring_errors)}")
    for err in wiring_errors:
        print(f"  ERROR: {err}")
    print(f"target-only versioned diffs (excluding aios_core/surrealdb): {len(t_diffs)}")
    for (name, ver), info in sorted(t_diffs.items()):
        print(f"  {name} {ver}: {info['union']}")
    print(f"special crate feature mismatches ({', '.join(SPECIAL_UNIFIED_CRATES)}): {len(special_mismatches)}")
    for name, observed in sorted(special_mismatches.items()):
        print(f"  {name}: {observed}")

    if args.check and (wiring_errors or t_diffs or special_mismatches):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
