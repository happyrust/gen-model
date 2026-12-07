#!/usr/bin/env python3
"""把 tests/fixtures/increment_cases.json 渲成 markdown（计划 2026-10-25 §5.1，R3 守门位置拆账）。

登记表是单一事实，这里只是它的读法：按组一张表（含自动算出的「守门位置」列）+
`status=has` 按守门位置拆账表 + 末尾总账行。
不连库、不跑测试；测试是否存在由 tests/increment_cases_registry.rs 钉。

用法：
    python scripts/increment_cases_report.py                 # 打到 stdout
    python scripts/increment_cases_report.py --out <file.md> # 写文件
    python scripts/increment_cases_report.py --summary       # 只要总账与拆账摘要
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter, OrderedDict
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
REGISTRY = REPO / "tests" / "fixtures" / "increment_cases.json"

GROUP_TITLES = {
    "A": "变化分类与根归结（planner）",
    "B": "窗口与会话链（collector）",
    "C": "便宜路：刚体前移与单元级发布",
    "D": "新旧判据与登录",
    "E": "目录版本核对",
    "F": "落库、任务与重启",
    "G": "房间归属",
    "H": "失败与自愈",
    "I": "性能预算",
    "J": "服务面契约",
    "M": "core3d 一致性矩阵（L0 lib 落点）",
    "T": "变更类型分桶（CT 专项）",
    "U": "原地宏对（run-owned 对象，E3D 真机）",
}
STATUS_LABEL = {
    "has": "有",
    "partial": "部分",
    "todo": "补",
    "corpus": "语料",
    "wontfix": "撤回",
}

GATE_ORDER = ("ci", "local_shadow", "local_real", "manual", "unresolved")
GATE_SHORT_LABEL = {
    "ci": "CI",
    "local_shadow": "本机影子根",
    "local_real": "本机真数据",
    "manual": "手工/证据",
    "unresolved": "未解析",
}
GATE_FULL_LABEL = {
    "ci": "CI 自动守门（非 ignore 的 lib/matrix、`tests/*.rs`）",
    "local_shadow": "本机影子根（`replay:`，无 CI 承载）",
    "local_real": "本机真数据（`#[ignore]` / `vendor:`，无 CI/影子根承载）",
    "manual": "仅手工/证据（`script:` / `fixture:` / `l3:`，无自动门）",
    "unresolved": "未解析引用（异常）",
}

_FN_DECL_RE = re.compile(
    r"^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?fn[ \t]+([A-Za-z_][A-Za-z0-9_]*)[ \t]*\("
)
_TEST_ATTR_RE = re.compile(r"^#\[\s*(?:tokio::)?test(?:\s*\(|\s*\])")
_IGNORE_ATTR_RE = re.compile(r"^#\[\s*ignore(?:\s*=|\s*\(|\s*\])")
_INLINE_TEST_FN_RE = re.compile(
    r"^[ \t]*((?:#\[[^\]]+\][ \t]*)+)(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?fn[ \t]+([A-Za-z_][A-Za-z0-9_]*)[ \t]*\("
)
_INLINE_ATTR_RE = re.compile(r"#\[[^\]]+\]")


def load(path: Path = REGISTRY) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _strip_block_comments(text: str) -> str:
    """移除 Rust 嵌套块注释（保留换行），跳过字符串字面量，避免注释里的 #[test]/fn 误判。"""
    out: list[str] = []
    n = len(text)
    i = 0
    depth = 0
    while i < n:
        ch = text[i]
        if depth > 0:
            if ch == "/" and i + 1 < n and text[i + 1] == "*":
                depth += 1
                i += 2
            elif ch == "*" and i + 1 < n and text[i + 1] == "/":
                depth -= 1
                i += 2
            else:
                if ch == "\n":
                    out.append("\n")
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            nl = text.find("\n", i)
            if nl == -1:
                out.append(text[i:])
                break
            out.append(text[i : nl + 1])
            i = nl + 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            i += 2
            continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(text[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _scan_rust_test_fns(text: str) -> dict[str, bool]:
    """扫描单份 Rust 源码，返回 {测试函数名: 是否带 #[ignore]}。"""
    cleaned = _strip_block_comments(text.replace("\r\n", "\n"))
    found: dict[str, bool] = {}
    attrs: list[str] = []
    in_multiline_attr = False
    attr_buf: list[str] = []
    bracket_depth = 0

    for line in cleaned.splitlines():
        s = line.strip()
        if in_multiline_attr:
            attr_buf.append(s)
            bracket_depth += s.count("[") - s.count("]")
            if bracket_depth <= 0:
                attrs.append(" ".join(attr_buf))
                attr_buf.clear()
                in_multiline_attr = False
                bracket_depth = 0
            continue

        if not s or s.startswith("//"):
            continue

        inline_m = _INLINE_TEST_FN_RE.match(line)
        if inline_m:
            all_attrs = attrs + _INLINE_ATTR_RE.findall(inline_m.group(1))
            if any(_TEST_ATTR_RE.match(a) for a in all_attrs):
                name = inline_m.group(2)
                ignored = any(_IGNORE_ATTR_RE.match(a) for a in all_attrs)
                found[name] = found.get(name, True) and ignored
            attrs = []
            continue

        if s.startswith("#["):
            depth = s.count("[") - s.count("]")
            if depth <= 0:
                attrs.append(s)
            else:
                in_multiline_attr = True
                attr_buf = [s]
                bracket_depth = depth
            continue

        m = _FN_DECL_RE.match(line)
        if m and any(_TEST_ATTR_RE.match(a) for a in attrs):
            name = m.group(1)
            ignored = any(_IGNORE_ATTR_RE.match(a) for a in attrs)
            found[name] = found.get(name, True) and ignored
        attrs = []

    return found


class GateIndex:
    """扫描仓内源码一次，自动判定每条 tests[] 引用的实际守门位置。"""

    def __init__(self, repo: Path = REPO) -> None:
        self.repo = repo
        self.lib_tests: dict[str, tuple[bool, bool]] = {}
        workflow = repo / ".github" / "workflows" / "windows-tests.yml"
        if workflow.is_file():
            wf_text = workflow.read_text(encoding="utf-8", errors="replace")
            wf_clean = "\n".join(line.split("#", 1)[0] for line in wf_text.splitlines())
            self.ci_test_targets: set[str] | None = set(
                re.findall(r"--test\s+([A-Za-z0-9_]+)", wf_clean)
            )
            self.ci_lib_crates: set[str] | None = set(
                re.findall(r"-p\s+([A-Za-z0-9_-]+)\s+--lib\b", wf_clean)
            )
        else:
            self.ci_test_targets = None
            self.ci_lib_crates = None

        scan_crates: list[tuple[str, Path]] = [("aios-database", repo / "src")]
        crates_dir = repo / "crates"
        if crates_dir.is_dir():
            for crate_dir in sorted(crates_dir.iterdir()):
                if crate_dir.is_dir():
                    scan_crates.append((crate_dir.name, crate_dir / "src"))
        for crate_name, src_dir in scan_crates:
            if not src_dir.is_dir():
                continue
            crate_in_ci = (self.ci_lib_crates is None) or (crate_name in self.ci_lib_crates)
            for path in src_dir.rglob("*.rs"):
                try:
                    text = path.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    continue
                for name, ignored in _scan_rust_test_fns(text).items():
                    prev = self.lib_tests.get(name)
                    if prev is None:
                        self.lib_tests[name] = (ignored, crate_in_ci and not ignored)
                    else:
                        merged_ignored = prev[0] and ignored
                        merged_in_ci = prev[1] or (crate_in_ci and not ignored)
                        self.lib_tests[name] = (merged_ignored, merged_in_ci)
        self._test_file_cache: dict[str, str] = {}

    def _classify_test_file(self, target: str) -> str:
        if target in self._test_file_cache:
            return self._test_file_cache[target]
        path = self.repo / "tests" / f"{target}.rs"
        if not path.is_file():
            gate = "unresolved"
        else:
            fns = _scan_rust_test_fns(path.read_text(encoding="utf-8", errors="replace"))
            has_active = (not fns) or any(not ignored for ignored in fns.values())
            in_ci = (self.ci_test_targets is None) or (target in self.ci_test_targets)
            gate = "ci" if (has_active and in_ci) else "local_real"
        self._test_file_cache[target] = gate
        return gate

    def classify_ref(self, reference: str) -> str:
        if ":" not in reference:
            return "unresolved"
        kind, target = reference.split(":", 1)
        if kind in ("lib", "matrix"):
            info = self.lib_tests.get(target)
            if info is None:
                return "unresolved"
            _ignored, in_ci = info
            return "ci" if in_ci else "local_real"
        if kind == "test":
            return self._classify_test_file(target)
        if kind == "replay":
            return "local_shadow"
        if kind == "vendor":
            return "local_real"
        if kind in ("script", "fixture", "l3"):
            return "manual"
        return "unresolved"

    def case_gates(self, case: dict) -> list[str]:
        present = {self.classify_ref(ref) for ref in case.get("tests", [])}
        return [gate for gate in GATE_ORDER if gate in present]

    def primary_gate(self, case: dict) -> str | None:
        gates = self.case_gates(case)
        return gates[0] if gates else None


def cell(text: str) -> str:
    return text.replace("|", "\\|")


def render_tests(tests: list[str]) -> str:
    return "<br>".join(f"`{t}`" for t in tests) if tests else "—"


def render_change_types(codes: list[str]) -> str:
    return " ".join(codes) if codes else "—"


def render_gates(gates: list[str]) -> str:
    if not gates:
        return "—"
    return " + ".join(GATE_SHORT_LABEL.get(g, g) for g in gates)


def compute_has_gate_stats(registry: dict, index: GateIndex) -> dict:
    has_cases = [c for c in registry["cases"] if c["status"] == "has"]
    primary_counts: Counter[str] = Counter()
    primary_ids: dict[str, list[str]] = {g: [] for g in GATE_ORDER}
    any_hit_counts: Counter[str] = Counter()
    ref_counts: Counter[str] = Counter()

    for case in has_cases:
        gates = index.case_gates(case)
        primary = gates[0] if gates else "unresolved"
        primary_counts[primary] += 1
        primary_ids[primary].append(case["id"])
        for g in gates:
            any_hit_counts[g] += 1
        for ref in case.get("tests", []):
            ref_counts[index.classify_ref(ref)] += 1

    return {
        "has_total": len(has_cases),
        "primary_counts": primary_counts,
        "primary_ids": primary_ids,
        "any_hit_counts": any_hit_counts,
        "ref_counts": ref_counts,
    }


def render_gate_breakdown(registry: dict, index: GateIndex) -> list[str]:
    stats = compute_has_gate_stats(registry, index)
    has_total = stats["has_total"]
    primary_counts = stats["primary_counts"]
    primary_ids = stats["primary_ids"]
    any_hit_counts = stats["any_hit_counts"]
    ref_counts = stats["ref_counts"]

    lines = [
        "## 守门位置拆账（`status=has`）",
        "",
        f"按最高自动守门位置互斥拆账（合计 {has_total} 条 `has`）：",
        "",
        "| 守门位置 | 互斥条目数（最高门） | 占 `has` 比例 | 命中条目数（可叠加） | 引用条数 | 仅落此层示例 / 名单 |",
        "|---|---:|---:|---:|---:|---|",
    ]
    for gate in ("ci", "local_shadow", "local_real", "manual", "unresolved"):
        p_count = primary_counts[gate]
        if gate == "unresolved" and p_count == 0 and any_hit_counts[gate] == 0:
            continue
        pct = (100.0 * p_count / has_total) if has_total else 0.0
        ids = primary_ids[gate]
        if gate == "ci":
            sample = "—"
        elif len(ids) <= 8:
            sample = "、".join(ids) if ids else "—"
        else:
            sample = "、".join(ids[:6]) + f" 等 {len(ids)} 条"
        lines.append(
            f"| {GATE_FULL_LABEL[gate]} | {p_count} | {pct:.1f}% | {any_hit_counts[gate]} | {ref_counts[gate]} | {sample} |"
        )
    lines.append("")
    return lines


def render(registry: dict, index: GateIndex) -> str:
    groups: "OrderedDict[str, list[dict]]" = OrderedDict()
    for case in registry["cases"]:
        groups.setdefault(case["group"], []).append(case)
    lines = [
        "# 增量更新自动化测试案例登记表（生成稿）",
        "",
        f"> 由 `scripts/increment_cases_report.py` 从 `{REGISTRY.relative_to(REPO).as_posix()}` 渲成；计划：`{registry['plan']}`。改表不改这里。",
        "",
    ]
    for group in sorted(groups):
        lines.append(f"## {group} · {GROUP_TITLES.get(group, '')}".rstrip(" ·"))
        lines.append("")
        lines.append("| ID | 层 | 案例 | 判据 | 变更类型 | 状态 | 守门位置 | 承载 | 资产 | 关联 |")
        lines.append("|---|---|---|---|---|---|---|---|---|---|")
        for case in groups[group]:
            status = STATUS_LABEL.get(case["status"], case["status"])
            if case.get("stage"):
                status = f"{status}（{case['stage']}）"
            links = " ".join(case.get("issues", []) + case.get("adrs", []))
            gates = index.case_gates(case)
            lines.append(
                (
                    "| {id} | {layer} | {title} | {oracle} | {change_types} | {status} "
                    "| {gates} | {tests} | {assets} | {links} |"
                ).format(
                    id=case["id"],
                    layer=case["layer"],
                    title=cell(case["title"]),
                    oracle=" ".join(case["oracle"]),
                    change_types=render_change_types(case.get("change_types", [])),
                    status=status,
                    gates=cell(render_gates(gates)),
                    tests=cell(render_tests(case.get("tests", []))),
                    assets=cell(render_tests(case.get("assets", []))),
                    links=cell(links) or "—",
                )
            )
        lines.append("")
    lines.extend(render_gate_breakdown(registry, index))
    lines.append(summary_line(registry, index))
    lines.append("")
    return "\n".join(lines)


def summary_line(registry: dict, index: GateIndex | None = None) -> str:
    if index is None:
        index = GateIndex(REPO)
    counts = Counter(case["status"] for case in registry["cases"])
    total = len(registry["cases"])
    covered = counts["has"] + counts["partial"]
    share = (100.0 * covered / total) if total else 0.0
    stages = Counter(case.get("stage") for case in registry["cases"] if case.get("stage"))
    stage_text = " ".join(f"{stage}:{n}" for stage, n in sorted(stages.items()))
    wontfix_seg = f" / 撤回 {counts['wontfix']}" if counts["wontfix"] else ""

    stats = compute_has_gate_stats(registry, index)
    pc = stats["primary_counts"]
    ah = stats["any_hit_counts"]
    unresolved_seg = f" / 未解析 {pc['unresolved']}" if pc["unresolved"] else ""

    line1 = (
        f"总账：{total} 条；有 {counts['has']} / 部分 {counts['partial']} / 补 {counts['todo']} / 语料 {counts['corpus']}{wontfix_seg}；"
        f"有承载（有 + 部分）占 {share:.0f} %；待落地段 {stage_text}。"
    )
    line2 = (
        f"has 守门拆账（{stats['has_total']} 条，按最高门互斥）："
        f"CI 自动守门 {pc['ci']} / 本机影子根 {pc['local_shadow']} / 本机真数据 {pc['local_real']} / 仅手工证据 {pc['manual']}{unresolved_seg}"
        f"（可叠加命中：CI {ah['ci']}、影子根 {ah['local_shadow']}、真数据 {ah['local_real']}、手工/证据 {ah['manual']}）。"
    )
    return f"{line1}\n{line2}"


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        try:
            sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--registry", type=Path, default=REGISTRY)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--summary", action="store_true", help="只打总账与守门位置拆账摘要")
    args = parser.parse_args()
    registry = load(args.registry)
    index = GateIndex(REPO)
    text = summary_line(registry, index) + "\n" if args.summary else render(registry, index)
    if args.out:
        args.out.write_text(text, encoding="utf-8")
        print(f"wrote {args.out}")
    else:
        print(text, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
