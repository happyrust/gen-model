//! 增量更新自动化测试案例登记表的钉（`docs/plans/2026-10-25-incremental-update-automated-test-suite-plan.md` §5.1，P0）。
//!
//! `tests/fixtures/increment_cases.json` 是「案例在哪一层、认哪条裁判、由哪些测试承载」的单一事实。
//! 这里钉三件事，都不跑任何库、不起任何进程：
//!
//! 1. 表本身形状对：编号唯一且与组一致、层 / 裁判 / 状态取值在定义域里、`todo` / `corpus` / `partial` 都有落地段，
//!    `wontfix`（撤回关单，如 INC-B07 被 ADR-089 的 NameChanged 语义取代）不要求落地段与承载测试，只留证据；
//! 2. **登记了的测试真的存在**：`lib:` / `matrix:`（core3d 一致性矩阵落点）在 `src/**` 里有同名 `fn`，
//!    `test:` 在 `tests/` 下有同名文件，
//!    `l3:` 在 `l3_suite` 的场景表里，`vendor:` 在 `vendor/shared` 下有文件且含同名 `fn`，`script:` / `fixture:` 文件在，
//!    `replay:` 在 `tests/increment_replay/cases/` 下有同名用例。被删 / 改名的测试在这里先红，不让登记表慢慢说谎。
//! 3. **变更类型与执行资产对得上**：`change_types` 只用变更类型总表
//!    （`docs/specs/incr-gen-audit-aux/increment-change-types.md`）里有的编号；`assets` 的 `suite:` 用例在
//!    `scripts/e3d/increment_suite/suite-manifest.json` 里，每个清单用例恰好挂在一条案例下、且就是它
//!    `registration` 指的那条。`inplace:`（原地宏对）的清单未入库，只查形状。
//! 4. **清单片段站得住**：`scripts/e3d/increment_suite/manifest.d/*.json` 是套件用例的第二个来源（新用例先落在
//!    片段里，还没有挂到登记表的案例下，所以第 3 条看不见它们）。片段里的用例号全套唯一、宏文件都在、
//!    变更类型是总表里有的、状态与净效果取值在定义域里；写了 `registration` 的，指的案例在登记表里。
//!    与 `scripts/e3d/increment_suite/SuiteManifest.ps1` 的核对是同一套规矩。
//! 5. **回放互查**（TH-4）：`replay:` 引用与回放用例 `registry` 字段双向互指，单边登记即红；
//!    `GH-<数字>` 仅验形状、合法放行；另有纯函数正反例自测钉住双方向缺失拦截。
//!
//! 跑法：`cargo test --test increment_cases_registry`。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Registry {
    format: String,
    plan: String,
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
struct Case {
    id: String,
    group: String,
    layer: String,
    title: String,
    oracle: Vec<String>,
    status: String,
    #[serde(default)]
    tests: Vec<String>,
    #[serde(default)]
    stage: Option<String>,
    #[serde(default)]
    change_types: Vec<String>,
    #[serde(default)]
    assets: Vec<String>,
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn registry() -> Registry {
    let path = repo().join("tests/fixtures/increment_cases.json");
    let text = fs::read_to_string(&path).expect("read tests/fixtures/increment_cases.json");
    serde_json::from_str(&text).expect("increment_cases.json parses")
}

/// 把一棵目录下所有 `.rs` 读成一串（CRLF 归一，文件间用 `\x0c` 分隔），给 `has_fn` 查找用。
/// 只读源码，不跳进联接点外的其他目录（`vendor/shared` 单独按文件读）。
fn rust_sources_under(root: &Path) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                if let Ok(text) = fs::read_to_string(&path) {
                    out.push_str(&text.replace("\r\n", "\n"));
                    out.push_str("\n\x0c\n");
                }
            }
        }
    }
    let mut out = String::new();
    walk(root, &mut out);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TestFnInfo {
    ignored: bool,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_test_attr(attr: &str) -> bool {
    let trimmed = attr.trim();
    if trimmed == "test" {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("tokio::test") {
        let rest = rest.trim_start();
        return rest.is_empty() || rest.starts_with('(');
    }
    false
}

fn is_ignore_attr(attr: &str) -> bool {
    let trimmed = attr.trim();
    if let Some(rest) = trimmed.strip_prefix("ignore") {
        let rest = rest.trim_start();
        return rest.is_empty() || rest.starts_with('=') || rest.starts_with('(');
    }
    false
}

/// 跳过从 `i` 开始的原始字符串（`r"..."` / `r#"..."#` / `br#"..."#` / `cr#"..."#`）。
/// 不是原始字符串回 `None`；是但未闭合回 `Some(Err(()))`；闭合回 `Some(Ok(end_index))`。
fn skip_raw_string(bytes: &[u8], i: usize) -> Option<Result<usize, ()>> {
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    let prefix_ok = i == 0
        || !is_ident_byte(bytes[i - 1])
        || ((bytes[i - 1] == b'b' || bytes[i - 1] == b'c')
            && (i == 1 || !is_ident_byte(bytes[i - 2])));
    if !prefix_ok {
        return None;
    }
    let mut hashes = 0usize;
    while bytes.get(i + 1 + hashes) == Some(&b'#') {
        hashes += 1;
    }
    if bytes.get(i + 1 + hashes) != Some(&b'"') {
        return None;
    }
    let mut j = i + 1 + hashes + 1;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && bytes.get(j + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(Ok(j + 1 + hashes));
            }
        }
        j += 1;
    }
    Some(Err(()))
}

fn skip_quoted_string(bytes: &[u8], start_quote: usize) -> Result<usize, ()> {
    let mut j = start_quote + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return Ok(j + 1),
            _ => j += 1,
        }
    }
    Err(())
}

/// 识别字符字面量（`'a'` / `'\''` / `'"'` / `'\x7f'` / `'\u{1234}'`），避免与生命周期 `'a` 混淆。
fn skip_char_literal(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(i) != Some(&b'\'') {
        return None;
    }
    if bytes.get(i + 1) == Some(&b'\\') {
        let mut j = i + 2;
        if j >= bytes.len() {
            return None;
        }
        j += 1;
        let limit = (i + 16).min(bytes.len());
        while j < limit && bytes[j] != b'\n' {
            if bytes[j] == b'\'' {
                return Some(j + 1);
            }
            j += 1;
        }
        return None;
    }
    let ch = text[i + 1..].chars().next()?;
    if ch == '\'' || ch == '\n' || ch == '\r' {
        return None;
    }
    let close = i + 1 + ch.len_utf8();
    (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
}

fn skip_block_comment(bytes: &[u8], start: usize) -> Result<usize, ()> {
    let mut depth = 1usize;
    let mut j = start + 2;
    while j < bytes.len() {
        if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'*') {
            depth += 1;
            j += 2;
        } else if bytes[j] == b'*' && bytes.get(j + 1) == Some(&b'/') {
            depth -= 1;
            j += 2;
            if depth == 0 {
                return Ok(j);
            }
        } else {
            j += 1;
        }
    }
    Err(())
}

/// 扫描 `[...]` 内部直至配对 `]`，正确跳过其中的字符串、原始字符串、字符字面量与注释。
fn scan_balanced_brackets(text: &str, open_bracket: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut i = open_bracket + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_block_comment(bytes, i).ok()?;
            }
            b'r' => {
                if let Some(res) = skip_raw_string(bytes, i) {
                    i = res.ok()?;
                } else {
                    i += 1;
                }
            }
            b'"' => {
                i = skip_quoted_string(bytes, i).ok()?;
            }
            b'\'' => {
                if let Some(next) = skip_char_literal(text, i) {
                    i = next;
                } else {
                    i += 1;
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// 若 `name_pos` 处恰好是 `[pub[(...)]] [async] fn <name>(` 的函数声明，返回声明起始偏移。
fn fn_decl_start(sources: &str, name_pos: usize, name: &str) -> Option<usize> {
    let bytes = sources.as_bytes();
    let mut after = name_pos + name.len();
    while matches!(bytes.get(after), Some(b' ' | b'\t')) {
        after += 1;
    }
    if bytes.get(after) != Some(&b'(') {
        return None;
    }
    // `name` 之前至少有一个水平空白，再往前紧接 `fn`
    let mut p = name_pos;
    while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
        p -= 1;
    }
    if p == name_pos || p < 2 || &bytes[p - 2..p] != b"fn" {
        return None;
    }
    let fn_pos = p - 2;
    if fn_pos > 0 && is_ident_byte(bytes[fn_pos - 1]) {
        return None;
    }
    let mut decl_start = fn_pos;

    // 可选 `async`
    let mut q = decl_start;
    while q > 0 && matches!(bytes[q - 1], b' ' | b'\t') {
        q -= 1;
    }
    if q < decl_start
        && q >= 5
        && &bytes[q - 5..q] == b"async"
        && (q == 5 || !is_ident_byte(bytes[q - 6]))
    {
        decl_start = q - 5;
    }

    // 可选 `pub` 或 `pub(...)`
    let mut q = decl_start;
    while q > 0 && matches!(bytes[q - 1], b' ' | b'\t') {
        q -= 1;
    }
    if q < decl_start {
        if q >= 3
            && &bytes[q - 3..q] == b"pub"
            && (q == 3 || !is_ident_byte(bytes[q - 4]))
        {
            decl_start = q - 3;
        } else if q > 0 && bytes[q - 1] == b')' {
            if let Some(open) = sources[..q].rfind('(') {
                let mut r = open;
                while r > 0 && matches!(bytes[r - 1], b' ' | b'\t') {
                    r -= 1;
                }
                if r >= 3
                    && &bytes[r - 3..r] == b"pub"
                    && (r == 3 || !is_ident_byte(bytes[r - 4]))
                    && !sources[open..q].contains('\n')
                {
                    decl_start = r - 3;
                }
            }
        }
    }
    Some(decl_start)
}

/// 词法扫描单个文件从开头到 `decl_start` 的前缀：
/// - 若 `decl_start` 落在注释、块注释或字符串字面量内部，回 `None`；
/// - 否则返回紧邻 `decl_start` 之前的全部外层属性 `#[...]` 文本（遇到任何非空白/非注释代码即清空）。
fn preceding_outer_attrs(file_prefix: &str) -> Option<Vec<String>> {
    let bytes = file_prefix.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                if i >= bytes.len() {
                    // `decl_start` 就在同一行的 `//` 注释里
                    return None;
                }
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_block_comment(bytes, i).ok()?;
            }
            b'#' if bytes.get(i + 1) == Some(&b'[') => {
                let close = scan_balanced_brackets(file_prefix, i + 1)?;
                attrs.push(file_prefix[i + 2..close].trim().to_string());
                i = close + 1;
            }
            b'#' if bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'[') => {
                let close = scan_balanced_brackets(file_prefix, i + 2)?;
                attrs.clear();
                i = close + 1;
            }
            b'r' => {
                if let Some(res) = skip_raw_string(bytes, i) {
                    attrs.clear();
                    i = res.ok()?;
                } else {
                    attrs.clear();
                    i += 1;
                }
            }
            b'"' => {
                attrs.clear();
                i = skip_quoted_string(bytes, i).ok()?;
            }
            b'\'' => {
                attrs.clear();
                if let Some(next) = skip_char_literal(file_prefix, i) {
                    i = next;
                } else {
                    i += 1;
                }
            }
            _ => {
                attrs.clear();
                i += 1;
            }
        }
    }
    Some(attrs)
}

/// 在源码中查找带 `#[test]` 或 `#[tokio::test]` 的 `fn <name>(`，并识别是否带 `#[ignore]`。
fn inspect_test_fn(sources: &str, name: &str) -> Option<TestFnInfo> {
    for (pos, _) in sources.match_indices(name) {
        let Some(decl_start) = fn_decl_start(sources, pos, name) else {
            continue;
        };
        let file_start = sources[..decl_start]
            .rfind('\x0c')
            .map_or(0, |sep| sep + 1);
        let Some(attrs) = preceding_outer_attrs(&sources[file_start..decl_start]) else {
            continue;
        };
        if attrs.iter().any(|attr| is_test_attr(attr)) {
            let ignored = attrs.iter().any(|attr| is_ignore_attr(attr));
            return Some(TestFnInfo { ignored });
        }
    }
    None
}

fn has_fn(sources: &str, name: &str) -> bool {
    inspect_test_fn(sources, name).is_some()
}

/// 变更类型总表（`docs/specs/incr-gen-audit-aux/increment-change-types.md`）各族的最大编号。
/// 2026-11-12：D 族加了 CT-D11（被支撑的管件换规格 → 支撑件重算，gen-model #143），总表共 45 类。
const CHANGE_TYPE_FAMILIES: [(char, u32); 5] =
    [('S', 7), ('A', 13), ('C', 4), ('D', 11), ('W', 10)];

fn is_known_change_type(code: &str) -> bool {
    let Some(rest) = code.strip_prefix("CT-") else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(family) = chars.next() else {
        return false;
    };
    let digits = chars.as_str();
    let well_shaped = (1..=2).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    let Ok(number) = digits.parse::<u32>() else {
        return false;
    };
    well_shaped
        && CHANGE_TYPE_FAMILIES
            .iter()
            .any(|&(name, max)| name == family && (1..=max).contains(&number))
}

/// 一条 `tests[]` 引用解不解得开。解不开返回原因。
fn resolve(reference: &str, lib_sources: &str, l3_suite: &str) -> Result<(), String> {
    let (kind, target) = reference
        .split_once(':')
        .ok_or_else(|| format!("{reference:?} 没有 `kind:` 前缀"))?;
    match kind {
        // `matrix:` = core3d 一致性矩阵声明的落点（`docs/specs/core3d-partial-update-test-cases.md`），
        // 解析面与 `lib:` 相同；单列前缀让「这条 lib 测试是矩阵落点」成为可查的登记事实。
        "lib" | "matrix" => has_fn(lib_sources, target)
            .then_some(())
            .ok_or_else(|| format!("src/** 里没有带 #[test] / #[tokio::test] 的 `fn {target}(`")),
        "test" => {
            let path = repo().join("tests").join(format!("{target}.rs"));
            path.is_file()
                .then_some(())
                .ok_or_else(|| format!("没有 tests/{target}.rs"))
        }
        "l3" => l3_suite
            .contains(&format!("id: \"{target}\","))
            .then_some(())
            .ok_or_else(|| format!("l3_suite 场景表里没有 id {target:?}")),
        "vendor" => {
            let (rel, func) = target
                .split_once("::")
                .ok_or_else(|| format!("vendor 引用 {target:?} 要是 `<相对路径>::<fn>`"))?;
            let path = repo().join("vendor/shared").join(rel);
            let text = fs::read_to_string(&path)
                .map_err(|error| format!("读不到 vendor/shared/{rel}: {error}"))?
                .replace("\r\n", "\n");
            has_fn(&text, func).then_some(()).ok_or_else(|| {
                format!("vendor/shared/{rel} 里没有带 #[test] / #[tokio::test] 的 `fn {func}(`")
            })
        }
        "script" | "fixture" => {
            let path = repo().join(target);
            path.is_file()
                .then_some(())
                .ok_or_else(|| format!("没有文件 {target}"))
        }
        "replay" => {
            let path = repo()
                .join("tests/increment_replay/cases")
                .join(format!("{target}.json"));
            path.is_file()
                .then_some(())
                .ok_or_else(|| format!("没有 tests/increment_replay/cases/{target}.json"))
        }
        other => Err(format!("不认识的引用种类 {other:?}（{reference}）")),
    }
}

#[test]
fn the_registry_is_well_formed() {
    let registry = registry();
    assert_eq!(registry.format, "increment-cases-v1");
    assert!(
        repo().join(&registry.plan).is_file(),
        "计划文档不在：{}",
        registry.plan
    );
    assert!(!registry.cases.is_empty());

    let layers: BTreeSet<&str> = ["L0", "L1", "L1'", "L2", "L3", "L4"].into();
    let oracles: BTreeSet<&str> = ["O1", "O2", "O3", "O4", "O5"].into();
    let statuses: BTreeSet<&str> = ["has", "partial", "todo", "corpus", "wontfix"].into();
    let stages: BTreeSet<&str> = ["P0", "P1", "P2", "P3", "P4", "P5"].into();

    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for case in &registry.cases {
        let id = &case.id;
        if !seen.insert(id.clone()) {
            problems.push(format!("{id}: 编号重复"));
        }
        let well_shaped = id.len() == 7
            && id.starts_with("INC-")
            && id.as_bytes()[4].is_ascii_uppercase()
            && id[5..].bytes().all(|b| b.is_ascii_digit());
        if !well_shaped {
            problems.push(format!("{id}: 编号不是 INC-<组><nn>"));
        }
        if &id[4..5] != case.group {
            problems.push(format!("{id}: group {:?} 与编号里的组不一致", case.group));
        }
        if !layers.contains(case.layer.as_str()) {
            problems.push(format!("{id}: layer {:?} 不在定义域", case.layer));
        }
        if case.oracle.is_empty() || case.oracle.iter().any(|o| !oracles.contains(o.as_str())) {
            problems.push(format!("{id}: oracle {:?} 不在 O1–O5 里", case.oracle));
        }
        if !statuses.contains(case.status.as_str()) {
            problems.push(format!("{id}: status {:?} 不在定义域", case.status));
        }
        if case.title.trim().is_empty() {
            problems.push(format!("{id}: 没有标题"));
        }
        match case.status.as_str() {
            "has" if case.tests.is_empty() => {
                problems.push(format!("{id}: status=has 却没有承载测试"));
            }
            "partial" if case.tests.is_empty() => {
                problems.push(format!("{id}: status=partial 却没有已有的承载测试"));
            }
            "partial" | "todo" | "corpus" => match case.stage.as_deref() {
                Some(stage) if stages.contains(stage) => {}
                other => problems.push(format!(
                    "{id}: status={} 要有 P0–P5 的落地段，现在是 {other:?}",
                    case.status
                )),
            },
            _ => {}
        }
    }
    assert!(
        problems.is_empty(),
        "登记表形状不对：\n{}",
        problems.join("\n")
    );
}

#[test]
fn every_registered_test_exists() {
    let registry = registry();
    let lib_sources = rust_sources_under(&repo().join("src"));
    let l3_suite = fs::read_to_string(repo().join("tools/aios-probes/src/bin/l3_suite.rs"))
        .expect("tools/aios-probes/src/bin/l3_suite.rs")
        .replace("\r\n", "\n");
    let mut problems = Vec::new();
    for case in &registry.cases {
        for reference in &case.tests {
            if let Err(reason) = resolve(reference, &lib_sources, &l3_suite) {
                problems.push(format!("{} → {reference}: {reason}", case.id));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "登记了的测试解不开（被删了、改名了，或表里写错了）：\n{}",
        problems.join("\n")
    );
}

/// 计划 §4 的各组（A–J 与原地宏对 U）都要在表里，每组至少一条——某一组被整组删掉不该是没声音的事。
#[test]
fn every_plan_group_is_registered() {
    let registry = registry();
    let mut per_group: BTreeMap<&str, usize> = BTreeMap::new();
    for case in &registry.cases {
        *per_group.entry(case.group.as_str()).or_default() += 1;
    }
    for group in [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "M", "T", "U",
    ] {
        assert!(
            per_group.get(group).copied().unwrap_or(0) > 0,
            "组 {group} 一条案例都没有：{per_group:?}"
        );
    }
}

/// `change_types` 只用总表里有的编号；`suite:` 资产对得上套件清单：清单里每个用例恰好挂在一条案例下，
/// 而且就是它 `registration` 指的那条——清单和登记表只改了一边时这里先红。
#[test]
fn change_types_and_assets_are_consistent() {
    #[derive(Deserialize)]
    struct Suite {
        cases: Vec<SuiteCase>,
    }
    #[derive(Deserialize)]
    struct SuiteCase {
        id: String,
        registration: String,
    }

    let registry = registry();
    let text = fs::read_to_string(repo().join("scripts/e3d/increment_suite/suite-manifest.json"))
        .expect("read scripts/e3d/increment_suite/suite-manifest.json");
    let suite: Suite = serde_json::from_str(&text).expect("suite-manifest.json parses");
    let registration: BTreeMap<&str, &str> = suite
        .cases
        .iter()
        .map(|case| (case.id.as_str(), case.registration.as_str()))
        .collect();

    let mut owners: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut problems = Vec::new();
    for case in &registry.cases {
        let id = case.id.as_str();
        let mut seen = BTreeSet::new();
        for code in &case.change_types {
            if !is_known_change_type(code) {
                problems.push(format!("{id}: 变更类型 {code:?} 不是总表里的 CT-<族><n>"));
            }
            if !seen.insert(code.as_str()) {
                problems.push(format!("{id}: 变更类型 {code} 重复"));
            }
        }
        for asset in &case.assets {
            match asset.split_once(':') {
                Some(("suite", name)) => {
                    owners.entry(name).or_default().push(id);
                    match registration.get(name) {
                        None => problems.push(format!("{id}: 套件清单里没有用例 {name:?}")),
                        Some(reg) if id.strip_prefix("INC-") != Some(*reg) => {
                            problems.push(format!(
                                "{id}: 套件用例 {name} 登记在 {reg}，与挂靠的案例不一致"
                            ));
                        }
                        Some(_) => {}
                    }
                }
                Some(("inplace", name)) if !name.is_empty() => {}
                _ => problems.push(format!(
                    "{id}: 资产 {asset:?} 要是 `suite:<用例>` 或 `inplace:<宏对>`"
                )),
            }
        }
    }
    for (name, reg) in &registration {
        match owners.get(*name).map(Vec::as_slice) {
            Some([_]) => {}
            None => problems.push(format!(
                "套件用例 {name}（registration {reg}）没有挂到任何案例的 assets"
            )),
            Some(many) => problems.push(format!("套件用例 {name} 挂在多条案例下：{many:?}")),
        }
    }
    assert!(
        problems.is_empty(),
        "变更类型 / 执行资产对不上：\n{}",
        problems.join("\n")
    );
}

/// 片段里一条腿：宏的相对路径，可以带 `@库号` 或 `@库号+库号`。
fn fragment_macro_path(leg: &str) -> &str {
    leg.split_once('@').map_or(leg, |(path, _)| path)
}

/// `"x"` → `["x"]`，`["a", "b"]` → 两条，其余（`null`、缺席）→ 空。
fn fragment_strings(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(text) => vec![text.clone()],
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// 片段的用例号：变更类型的格号（不带 `CT-`、不补零）加短名，小写字母、数字、短横。
fn is_fragment_case_id(id: &str) -> bool {
    let Some((cell, short)) = id.split_once('-') else {
        return false;
    };
    is_known_change_type(&format!("CT-{cell}"))
        && !short.is_empty()
        && !short.starts_with('-')
        && short
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// 清单片段（`manifest.d/*.json`）自身站得住：用例号全套唯一（连主清单一起）、宏文件都在、变更类型与取值在定义域里。
/// 新用例先落在片段里、还没挂到登记表的案例下，所以这里不要求它们出现在 `assets` 里；写了 `registration` 的要指得到。
/// 规矩与 `scripts/e3d/increment_suite/SuiteManifest.ps1` 的核对一致，两边要一起改。
#[test]
fn manifest_fragments_are_well_formed() {
    use serde_json::Value;

    let suite_dir = repo().join("scripts/e3d/increment_suite");
    let main_text = fs::read_to_string(suite_dir.join("suite-manifest.json"))
        .expect("read scripts/e3d/increment_suite/suite-manifest.json");
    let main: Value = serde_json::from_str(&main_text).expect("suite-manifest.json parses");
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for case in main["cases"].as_array().into_iter().flatten() {
        if let Some(id) = case["id"].as_str() {
            seen.insert(id.to_string(), "suite-manifest.json".to_string());
        }
    }
    let registry = registry();
    let registered: BTreeSet<&str> = registry.cases.iter().map(|case| case.id.as_str()).collect();
    let nets = ["modified", "cancelled", "deleted", "unchanged", "added"];
    let statuses = ["draft", "macro_ok", "verified", "known_gap"];
    let macro_exists = |leg: &str| suite_dir.join(fragment_macro_path(leg)).is_file();

    let mut files: Vec<PathBuf> = fs::read_dir(suite_dir.join("manifest.d"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();

    let mut problems = Vec::new();
    for path in &files {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                problems.push(format!("{name}: 读不到：{error}"));
                continue;
            }
        };
        let fragment: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(value) => value,
            Err(error) => {
                problems.push(format!("{name}: JSON 解析失败：{error}"));
                continue;
            }
        };
        let prefix = name.split_once('-').map_or("", |(prefix, _)| prefix);
        let prefix_ok = prefix.len() >= 2
            && prefix.starts_with('T')
            && prefix[1..].bytes().all(|b| b.is_ascii_digit());
        if !prefix_ok {
            problems.push(format!("{name}: 文件名要是 <T1|T2|…>-<主题>.json"));
        }
        if fragment["owner"].as_str() != Some(prefix) {
            problems.push(format!(
                "{name}: owner {:?} 与文件名前缀 {prefix:?} 不一致",
                fragment["owner"]
            ));
        }
        if fragment["version"].as_u64() != Some(1) {
            problems.push(format!("{name}: version 要是 1"));
        }
        let copy = fragment["copy"].as_str().unwrap_or("ams");
        if !["ams", "aps"].contains(&copy) {
            problems.push(format!("{name}: copy {copy:?} 不认识（ams / aps）"));
        }
        let mut chains: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for chain in fragment["chains"].as_array().into_iter().flatten() {
            let id = chain["id"].as_str().unwrap_or_default().to_string();
            let legs = fragment_strings(&chain["legs"]);
            for leg in &legs {
                if !macro_exists(leg) {
                    problems.push(format!("{name}: 链 {id} 的宏不存在 {leg}"));
                }
            }
            chains.insert(id, legs);
        }
        for key in ["setup", "teardown"] {
            for leg in fragment_strings(&fragment[key]) {
                if !macro_exists(&leg) {
                    problems.push(format!("{name}: {key} 的宏不存在 {leg}"));
                }
            }
        }
        for probe in fragment["probes"].as_array().into_iter().flatten() {
            let leg = probe["macro"].as_str().unwrap_or_default();
            if !macro_exists(leg) {
                problems.push(format!("{name}: 探针宏不存在 {leg:?}"));
            }
        }
        for case in fragment["cases"].as_array().into_iter().flatten() {
            let id = case["id"].as_str().unwrap_or_default();
            let place = format!("{name} 的 {id}");
            if !is_fragment_case_id(id) {
                problems.push(format!(
                    "{place}: 用例号要是 <格号>-<短名>（如 D5-pjoi-only）"
                ));
            }
            if let Some(other) = seen.insert(id.to_string(), name.clone()) {
                problems.push(format!("{place}: 用例号和 {other} 里的撞了"));
            }
            let db_ok = match &case["db"] {
                Value::Number(number) => number.is_u64(),
                Value::Array(items) => !items.is_empty() && items.iter().all(Value::is_u64),
                _ => false,
            };
            if !db_ok {
                problems.push(format!("{place}: db 要是库号或库号数组"));
            }
            let mut legs = Vec::new();
            match &case["chain"] {
                Value::String(chain) => match chains.get(chain) {
                    Some(defined) => legs.extend(defined.iter().cloned()),
                    None => {
                        problems.push(format!("{place}: 引用的链 {chain} 不在本片段的 chains 里"))
                    }
                },
                Value::Array(_) => legs.extend(fragment_strings(&case["chain"])),
                _ => {
                    if case["apply"].as_str().is_none() {
                        problems.push(format!("{place}: 没有 apply，也没有 chain"));
                    }
                }
            }
            legs.extend(fragment_strings(&case["apply"]));
            legs.extend(fragment_strings(&case["restore"]));
            for leg in &legs {
                if !macro_exists(leg) {
                    problems.push(format!("{place}: 宏不存在 {leg}"));
                }
            }
            let change_types = fragment_strings(&case["change_types"]);
            if change_types.is_empty() {
                problems.push(format!("{place}: 没有 change_types"));
            }
            for code in &change_types {
                if !is_known_change_type(code) {
                    problems.push(format!(
                        "{place}: 变更类型 {code:?} 不是总表里的 CT-<族><n>"
                    ));
                }
            }
            let net = case["expected_net"].as_str().unwrap_or_default();
            if !nets.contains(&net) {
                problems.push(format!("{place}: expected_net {net:?} 不在定义域"));
            }
            let status = case["status"].as_str().unwrap_or_default();
            if !statuses.contains(&status) {
                problems.push(format!("{place}: status {status:?} 不在定义域"));
            }
            if status == "known_gap" && case["known_gap"].is_null() {
                problems.push(format!("{place}: status=known_gap 要写 known_gap"));
            }
            let registration = case["registration"].as_str().unwrap_or_default();
            if !registration.is_empty() {
                let inc = if registration.starts_with("INC-") {
                    registration.to_string()
                } else {
                    format!("INC-{registration}")
                };
                if !registered.contains(inc.as_str()) {
                    problems.push(format!(
                        "{place}: registration {registration:?} 不是登记表里的案例"
                    ));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "清单片段站不住：\n{}",
        problems.join("\n")
    );
}

/// TH-4（`docs/plans/2026-11-03-increment-test-suite-hardening-plan.md` /
/// `docs/plans/2026-11-16-increment-test-completion-spec.md` §WP-T2）：
/// 纯函数核查登记表 `replay:<name>` 引用与回放用例 `registry` 字段的双向映射。
///
/// - `registered_ids`：登记表里全部已知的 `INC-*` 案例编号；
/// - `registry_replay_refs`：登记表各案例引用的 `replay:<name>`（`INC-*` → `<name>` 集合）；
/// - `replay_case_registries`：回放用例 JSON 中声明的 `registry` 字段（`<name>` → 条目列表）。
///
/// 规则：
/// 1. 用例 `registry` 条目只允许 `INC-*` 或 `GH-<纯数字>`（GitHub issue，如 `GH-170`，只查形状、不参与互查）；
/// 2. 反向（`<-`）：用例 `registry` 声明了 `INC-X`，则 `INC-X` 必须在登记表里且其 `tests` 引用了 `replay:<name>`；
/// 3. 正向（`->`）：登记表 `INC-X` 引用了 `replay:<name>`，则 `<name>` 必须存在且其 `registry` 声明了 `INC-X`。
fn check_replay_registry_bijection(
    registered_ids: &BTreeSet<String>,
    registry_replay_refs: &BTreeMap<String, BTreeSet<String>>,
    replay_case_registries: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, declared) in replay_case_registries {
        for entry in declared {
            if let Some(rest) = entry.strip_prefix("GH-") {
                if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                    problems.push(format!("{name}: registry {entry:?} 形状不对（应为 GH-<数字>）"));
                }
            } else if entry.starts_with("INC-") {
                if !registered_ids.contains(entry) {
                    problems.push(format!("{name}: registry {entry:?} 不是登记表里的案例"));
                    continue;
                }
                let referenced = registry_replay_refs
                    .get(entry)
                    .is_some_and(|refs| refs.contains(name));
                if !referenced {
                    problems.push(format!(
                        "反向缺失 {entry} <- {name}（{name}.json 的 registry 声明了 {entry}，但登记表 {entry} 未引用 replay:{name}）"
                    ));
                }
            } else {
                problems.push(format!(
                    "{name}: registry {entry:?} 不是 INC-* 或 GH-<数字>"
                ));
            }
        }
    }
    for (inc_id, replay_names) in registry_replay_refs {
        for name in replay_names {
            match replay_case_registries.get(name) {
                Some(declared) if declared.iter().any(|d| d == inc_id) => {}
                Some(_) => problems.push(format!(
                    "正向缺失 {inc_id} -> {name}（登记表 {inc_id} 引用了 replay:{name}，但 {name}.json 的 registry 未声明 {inc_id}）"
                )),
                None => problems.push(format!("{inc_id}: replay:{name} 没有同名回放用例")),
            }
        }
    }
    problems
}

/// TH-4 真数据测试：磁盘上的 `tests/fixtures/increment_cases.json` 与全部
/// `tests/increment_replay/cases/*.json` 双向映射零单向孤立引用。
#[test]
fn replay_cases_and_registry_references_match_bidirectionally() {
    let registry = registry();
    let registered_ids: BTreeSet<String> = registry.cases.iter().map(|c| c.id.clone()).collect();
    let mut registry_replay_refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for case in &registry.cases {
        for test in &case.tests {
            if let Some(name) = test.strip_prefix("replay:") {
                registry_replay_refs
                    .entry(case.id.clone())
                    .or_default()
                    .insert(name.to_string());
            }
        }
    }

    let mut replay_case_registries: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut file_problems = Vec::new();
    for entry in fs::read_dir(repo().join("tests/increment_replay/cases"))
        .expect("read tests/increment_replay/cases")
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json") {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let doc: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&path).expect("read replay case"))
                    .expect("replay case parses");
            let name = doc["name"].as_str().unwrap_or_default().to_string();
            if name != stem {
                file_problems.push(format!(
                    "{stem}.json: name 字段 {name:?} 与文件名不一致"
                ));
            }
            let declared: Vec<String> = doc["registry"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            replay_case_registries.insert(name, declared);
        }
    }

    let mut problems = file_problems;
    problems.extend(check_replay_registry_bijection(
        &registered_ids,
        &registry_replay_refs,
        &replay_case_registries,
    ));
    assert!(
        problems.is_empty(),
        "登记表与回放用例 registry 双向互查失败：\n{}",
        problems.join("\n")
    );
}

/// TH-4 正例自测：双向对称的 `INC-*` 与 `replay:<name>` 放行；
/// 非 `INC-*` 的 GitHub issue 标识（如 `GH-170`）合法放行且不要求登记表反指。
#[test]
fn replay_registry_bijection_accepts_symmetric_pairs_and_github_issue_ids() {
    let registered_ids: BTreeSet<String> = ["INC-A06".into(), "INC-B06".into()].into();
    let registry_replay_refs: BTreeMap<String, BTreeSet<String>> = [
        ("INC-A06".into(), ["chain-a".into()].into()),
        ("INC-B06".into(), ["chain-a".into()].into()),
    ]
    .into();
    let replay_case_registries: BTreeMap<String, Vec<String>> = [
        ("chain-a".into(), vec!["INC-A06".into(), "INC-B06".into()]),
        ("t4-retry".into(), vec!["GH-170".into()]),
    ]
    .into();

    let problems = check_replay_registry_bijection(
        &registered_ids,
        &registry_replay_refs,
        &replay_case_registries,
    );
    assert!(
        problems.is_empty(),
        "对称映射与 GH-<数字> 应放行，实际报错：{problems:?}"
    );
}

/// TH-4 负向自测：正向缺失（登记表引了 `replay:X` 但 `X.json` 没列该 `INC-*`）、
/// 反向缺失（`X.json` 列了 `INC-*` 但登记表没引 `replay:X`）、以及非法标识均必须明确报错。
#[test]
fn replay_registry_bijection_rejects_one_way_drift_in_both_directions() {
    // 1. 正向缺失：INC-A06 引用 replay:chain-x，但 chain-x.json 的 registry 没列 INC-A06。
    let registered_ids: BTreeSet<String> = ["INC-A06".into(), "INC-B06".into()].into();
    let forward_refs: BTreeMap<String, BTreeSet<String>> =
        [("INC-A06".into(), ["chain-x".into()].into())].into();
    let forward_cases: BTreeMap<String, Vec<String>> = [("chain-x".into(), vec![])].into();
    let forward_errors =
        check_replay_registry_bijection(&registered_ids, &forward_refs, &forward_cases);
    assert!(
        forward_errors
            .iter()
            .any(|e| e.contains("正向缺失") && e.contains("INC-A06 -> chain-x")),
        "正向缺失必须报错，实际：{forward_errors:?}"
    );

    // 2. 反向缺失：chain-y.json 列了 INC-B06，但登记表 INC-B06 没引用 replay:chain-y。
    let backward_refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let backward_cases: BTreeMap<String, Vec<String>> =
        [("chain-y".into(), vec!["INC-B06".into()])].into();
    let backward_errors =
        check_replay_registry_bijection(&registered_ids, &backward_refs, &backward_cases);
    assert!(
        backward_errors
            .iter()
            .any(|e| e.contains("反向缺失") && e.contains("INC-B06 <- chain-y")),
        "反向缺失必须报错，实际：{backward_errors:?}"
    );

    // 3. 形状错误与未知引用：非数字 GH-*、未知前缀、未登记 INC-*、缺失的回放用例均应报错。
    let invalid_refs: BTreeMap<String, BTreeSet<String>> =
        [("INC-A06".into(), ["missing-chain".into()].into())].into();
    let invalid_cases: BTreeMap<String, Vec<String>> = [(
        "bad-case".into(),
        vec!["GH-abc".into(), "ISSUE-1".into(), "INC-Z99".into()],
    )]
    .into();
    let invalid_errors =
        check_replay_registry_bijection(&registered_ids, &invalid_refs, &invalid_cases);
    assert_eq!(
        invalid_errors.len(),
        4,
        "4 类非法输入都应逐条报错，实际：{invalid_errors:?}"
    );
}

/// R3 正例：`has_fn` / `inspect_test_fn` 正确识别 `#[test]`、`#[tokio::test]`（含参数）、
/// 文档注释与辅助属性穿插、单行写法，以及 `#[ignore]` / `#[ignore = "..."]`（任意顺序）。
#[test]
fn has_fn_recognizes_test_tokio_test_and_ignore_attributes() {
    let source = r#"
        #[test]
        fn plain_unit_test() {}

        #[tokio::test]
        async fn async_tokio_test() {}

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        /// 文档注释与别的属性夹在中间也算数
        #[allow(dead_code)]
        pub async fn parameterized_tokio_test() {}

        #[test]
        #[ignore = "manual live; needs real data [with brackets]"]
        fn ignored_after_test() {}

        #[ignore]
        /// 顺序反过来也认
        #[test]
        pub(crate) fn ignored_before_test() {}

        // #[ignore]
        #[test]
        fn commented_ignore_is_not_ignored() {}

        #[test] fn inline_test() {}
    "#;

    assert!(has_fn(source, "plain_unit_test"));
    assert_eq!(
        inspect_test_fn(source, "plain_unit_test"),
        Some(TestFnInfo { ignored: false })
    );
    assert_eq!(
        inspect_test_fn(source, "async_tokio_test"),
        Some(TestFnInfo { ignored: false })
    );
    assert_eq!(
        inspect_test_fn(source, "parameterized_tokio_test"),
        Some(TestFnInfo { ignored: false })
    );
    assert_eq!(
        inspect_test_fn(source, "ignored_after_test"),
        Some(TestFnInfo { ignored: true })
    );
    assert_eq!(
        inspect_test_fn(source, "ignored_before_test"),
        Some(TestFnInfo { ignored: true })
    );
    assert_eq!(
        inspect_test_fn(source, "commented_ignore_is_not_ignored"),
        Some(TestFnInfo { ignored: false })
    );
    assert_eq!(
        inspect_test_fn(source, "inline_test"),
        Some(TestFnInfo { ignored: false })
    );
}

/// R3 反例：普通函数、紧跟在真测试后的普通函数、`#[cfg(test)]` 辅助函数、
/// 注释掉的 `#[test]` / `fn`、块注释、字符串字面量、以及前缀撞名一律拒绝。
#[test]
fn has_fn_rejects_comments_plain_functions_and_non_test_attributes() {
    let source = r##"
        fn ordinary_helper() {}

        #[test]
        fn real_test_before_helper() {}

        fn helper_right_after_real_test() {}

        #[cfg(test)]
        fn cfg_test_helper_only() {}

        // #[test]
        fn commented_out_attr() {}

        // #[test]
        // fn commented_out_both() {}

        /* #[test] */
        fn block_commented_attr() {}

        /*
        #[test]
        fn inside_block_comment() {}
        */

        const FAKE: &str = "
        #[test]
        fn inside_string_literal() {}
        ";

        const FAKE_RAW: &str = r#"
        #[tokio::test]
        async fn inside_raw_string() {}
        "#;

        #[test]
        fn prefix_match_longer_name() {}
    "##;

    for rejected in [
        "ordinary_helper",
        "helper_right_after_real_test",
        "cfg_test_helper_only",
        "commented_out_attr",
        "commented_out_both",
        "block_commented_attr",
        "inside_block_comment",
        "inside_string_literal",
        "inside_raw_string",
        "prefix_match",
    ] {
        assert!(
            !has_fn(source, rejected),
            "反例 {rejected:?} 不该被 has_fn 当成真测试"
        );
    }

    // 同文件前面出现注释/普通函数，后面另有同名真测试时仍应能找到后面的真测试。
    let shadowed = r#"
        // fn shadowed_name() {}
        fn shadowed_name_helper() {}
        #[test]
        #[ignore]
        fn shadowed_name() {}
    "#;
    assert_eq!(
        inspect_test_fn(shadowed, "shadowed_name"),
        Some(TestFnInfo { ignored: true })
    );
}
