//! 读取仓库里 PML 增量更新测试资产的公共层。
//!
//! 四份事实源各自有形状，这里统一成 Rust 结构，测试只写断言。
//! 所有路径都从 `PML_REPO_ROOT` 起（缺省 = 本 crate 的父目录，即仓库根）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

// ─────────────────────────── 仓库根 ───────────────────────────

/// 仓库根。`PML_REPO_ROOT` 优先，否则取本 crate 的父目录。
pub fn repo_root() -> PathBuf {
    if let Some(root) = std::env::var_os("PML_REPO_ROOT") {
        return PathBuf::from(root);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate 要在仓库根下一层")
        .to_path_buf()
}

pub fn suite_dir() -> PathBuf {
    repo_root().join("scripts/e3d/increment_suite")
}

/// 读一份文件并把 CRLF 归一（宏与文档都是 CRLF 存的）。
pub fn read_normalized(path: &Path) -> String {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()));
    text.replace("\r\n", "\n").replace('\u{feff}', "")
}

// ─────────────────────────── 变更类型总表 ───────────────────────────

/// 变更类型总表（`docs/specs/incr-gen-audit-aux/increment-change-types.md`）里的全部编号。
///
/// 直接从文档正文按行首表格解析，而不是在代码里抄一份常量——总表加了一格，
/// 登记表和片段引用它立刻就能通过；总表删了一格，引用它的地方立刻变红。
pub fn change_type_codes() -> BTreeSet<String> {
    let path = repo_root().join("docs/specs/incr-gen-audit-aux/increment-change-types.md");
    let text = read_normalized(&path);
    let mut codes = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('|') else {
            continue;
        };
        let Some(cell) = rest.split('|').next() else {
            continue;
        };
        let cell = cell.trim();
        // 只收 `CT-<族><n>`：族是一个大写字母，n 是不补零的十进制数。
        let Some(body) = cell.strip_prefix("CT-") else {
            continue;
        };
        let mut chars = body.chars();
        let Some(family) = chars.next() else {
            continue;
        };
        if !family.is_ascii_uppercase() {
            continue;
        }
        let digits = chars.as_str();
        if digits.is_empty()
            || digits.starts_with('0')
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        codes.insert(cell.to_string());
    }
    codes
}

// ─────────────────────────── 案例登记表 ───────────────────────────

#[derive(Debug, Deserialize)]
pub struct Registry {
    pub format: String,
    pub plan: String,
    pub cases: Vec<RegistryCase>,
}

#[derive(Debug, Deserialize)]
pub struct RegistryCase {
    pub id: String,
    pub group: String,
    pub layer: String,
    pub title: String,
    pub oracle: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub tests: Vec<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub change_types: Vec<String>,
    #[serde(default)]
    pub assets: Vec<String>,
}

impl RegistryCase {
    /// `INC-A01` → `A`。编号里的组位。
    pub fn group_in_id(&self) -> &str {
        &self.id[4..5]
    }
}

pub fn registry() -> Registry {
    let path = repo_root().join("tests/fixtures/increment_cases.json");
    let text = read_normalized(&path);
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("increment_cases.json 解析失败: {error}"))
}

// ─────────────────────────── 套件主清单 ───────────────────────────

#[derive(Debug, Deserialize)]
pub struct SuiteManifest {
    pub version: u32,
    pub suite: String,
    #[serde(default)]
    pub description: String,
    pub cases: Vec<SuiteCase>,
    #[serde(default)]
    pub chains: Vec<SuiteChain>,
    #[serde(default)]
    pub probes: Vec<serde_json::Value>,
    #[serde(default)]
    pub not_encoded: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub struct SuiteCase {
    pub id: String,
    #[serde(default)]
    pub apply: Option<String>,
    #[serde(default)]
    pub restore: Option<String>,
    pub expected_net: String,
    pub registration: String,
    #[serde(default)]
    pub chain: Option<serde_json::Value>,
    #[serde(default)]
    pub apply_writes: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub struct SuiteChain {
    pub id: String,
    pub legs: Vec<String>,
}

pub fn suite_manifest() -> SuiteManifest {
    let path = suite_dir().join("suite-manifest.json");
    let text = read_normalized(&path);
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("suite-manifest.json 解析失败: {error}"))
}

// ─────────────────────────── 清单片段 ───────────────────────────

/// 片段里的宏腿可以带 `@库号` 后缀（`create/x_apply.mac@8000`），取路径那一段。
pub fn fragment_macro_path(leg: &str) -> &str {
    leg.split_once('@').map_or(leg, |(path, _)| path)
}

/// 一个 JSON 值里的字符串或字符串数组 → Vec。
pub fn fragment_strings(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(text) => vec![text.clone()],
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// 片段文件：文件名与解析后的值。`serde_json::Value` 而不是强类型，因为片段的字段
/// 各 owner 组差异很大（T1 有 `expect.geometry`，T4 有 `full_gen`），强类型会把它们
/// 全丢掉，而本模块要检查的恰恰是这些字段的存在性。
pub struct Fragment {
    pub name: String,
    pub value: serde_json::Value,
}

pub fn fragments() -> Vec<Fragment> {
    let dir = suite_dir().join("manifest.d");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("读不到 {}: {error}", dir.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "manifest.d 里一个片段都没有");

    paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            let text = read_normalized(&path);
            let value = serde_json::from_str(&text)
                .unwrap_or_else(|error| panic!("{name}: JSON 解析失败: {error}"));
            Fragment { name, value }
        })
        .collect()
}

// ─────────────────────────── 宏文件 ───────────────────────────

/// 一个 PML 宏文件的相对路径（相对 `scripts/e3d/increment_suite`）与正文。
pub struct Macro {
    pub rel: String,
    pub text: String,
}

/// 全部 `*.mac`，按相对路径排序。
pub fn macros() -> Vec<Macro> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<Macro>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|ext| ext == "mac") {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
                out.push(Macro { rel, text });
            }
        }
    }
    let root = suite_dir();
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

/// 宏里出现的占位符（`{{NAME}}` 形态），去重排序。
pub fn placeholders(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b'{' && bytes[index + 1] == b'{' {
            if let Some(end) = text[index + 2..].find("}}") {
                let name = &text[index + 2..index + 2 + end];
                if !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte == b'_' || byte.is_ascii_digit())
                {
                    found.insert(format!("{{{{{name}}}}}"));
                }
                index = index + 2 + end + 2;
                continue;
            }
        }
        index += 1;
    }
    found
}

/// 宏里的哨兵名（`$P <NAME>-ALIVE` / `$P <NAME>-DONE`），返回 (alive, done)。
///
/// 哨兵是套件的崩溃判据：宏在写操作那一行崩掉时 `ALPHA LOG` 不 flush，日志可能是 3 字节，
/// 只有 ALIVE / DONE 两个哨兵都出现在日志里才能说「这段跑完了」。
pub fn sentinels(text: &str) -> (Vec<String>, Vec<String>) {
    let mut alive = Vec::new();
    let mut done = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("$P ") else {
            continue;
        };
        let token = rest.split_whitespace().next().unwrap_or_default();
        if let Some(stem) = token.strip_suffix("-ALIVE") {
            alive.push(stem.to_string());
        } else if let Some(stem) = token.strip_suffix("-DONE") {
            done.push(stem.to_string());
        }
    }
    (alive, done)
}

/// 一个宏文件是否「存盘」（含 SAVEWORK）。只读探针不该存盘。
///
/// 注释行里的 SAVEWORK 不算——好几个探针的抬头写着「本文件**无 SAVEWORK**」，
/// 那句说明本身就会命中朴素搜索。
pub fn saves_work(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim_start();
        !trimmed.starts_with("--") && trimmed.contains("SAVEWORK")
    })
}

/// 宏的文件名（最后一段）。
pub fn macro_file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// 一个宏是不是「只读探针」。套件里三种命名都算：
/// `probe_*` / `capture_*` / `verify_*` 前缀，`*_probe.mac` 后缀，以及 `*_nosave` 后缀。
pub fn is_probe_macro(rel: &str) -> bool {
    let name = macro_file_name(rel);
    name.starts_with("probe_")
        || name.starts_with("capture_")
        || name.starts_with("verify_")
        || name.ends_with("_probe.mac")
        || name.contains("_nosave")
}

// ─────────────────────────── 原地宏对清单 ───────────────────────────

/// `scripts/e3d/increment_suite/ams-inplace-manifest.json` 的一条用例。
///
/// 这份清单是宏对的**第四个事实源**：它把 action / restore 与 setup / teardown 绑在一起，
/// 所以「round3/p79_apply.mac 没有 p79_restore.mac」不是缺陷——它的 restore 是
/// `round3/site_restore.mac`，teardown 是 `round3/site_teardown.mac`。
#[derive(Debug, Deserialize)]
pub struct InPlaceCase {
    pub id: String,
    #[serde(default)]
    pub action_macro: Option<String>,
    #[serde(default)]
    pub restore_macro: Option<String>,
    #[serde(default)]
    pub setup_macro: Option<String>,
    #[serde(default)]
    pub teardown_macro: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub chain: Option<serde_json::Value>,
}

pub fn inplace_cases() -> Vec<InPlaceCase> {
    let path = suite_dir().join("ams-inplace-manifest.json");
    #[derive(Deserialize)]
    struct File {
        cases: Vec<InPlaceCase>,
    }
    let text = read_normalized(&path);
    let parsed: File = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("ams-inplace-manifest.json 解析失败: {error}"));
    parsed.cases
}

/// 原地宏对清单里出现过的全部宏路径（action / restore / setup / teardown / chain 腿）。
pub fn inplace_macro_paths() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for case in inplace_cases() {
        for field in [
            case.action_macro.as_deref(),
            case.restore_macro.as_deref(),
            case.setup_macro.as_deref(),
            case.teardown_macro.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            out.insert(fragment_macro_path(field).to_string());
        }
        if let Some(chain) = &case.chain {
            for leg in fragment_strings(chain) {
                out.insert(fragment_macro_path(&leg).to_string());
            }
        }
    }
    out
}

/// 一条腿（宏相对路径，可带 `@库号`）→ 宏正文；找不到返回 None。
pub fn macro_by_leg<'a>(all: &'a [Macro], leg: &str) -> Option<&'a Macro> {
    let rel = fragment_macro_path(leg);
    all.iter().find(|entry| entry.rel == rel)
}

// ─────────────────────────── 派生统计 ───────────────────────────

/// 主清单 + 全部片段里的用例总数与去重后的 id 集合。
pub fn all_case_ids(manifest: &SuiteManifest, fragments: &[Fragment]) -> BTreeMap<String, String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for case in &manifest.cases {
        seen.insert(case.id.clone(), "suite-manifest.json".to_string());
    }
    for fragment in fragments {
        for case in fragment.value["cases"].as_array().into_iter().flatten() {
            if let Some(id) = case["id"].as_str() {
                seen.insert(id.to_string(), fragment.name.clone());
            }
        }
    }
    seen
}

// ─────────────────────────── 项目无关便携宏契约 ───────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortableMacroMode {
    Design,
    Admin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableViolation {
    pub line: usize,
    pub rule: &'static str,
    pub detail: String,
}

/// 枚举 `scripts/e3d/increment_suite/portable/*.mac`（按相对路径排序）。
pub fn portable_macros() -> Vec<Macro> {
    macros()
        .into_iter()
        .filter(|entry| entry.rel.starts_with("portable/"))
        .collect()
}

pub fn infer_portable_mode(rel: &str) -> PortableMacroMode {
    let name = macro_file_name(rel);
    if name.contains("_admin") || name.starts_with("admin_") {
        PortableMacroMode::Admin
    } else {
        PortableMacroMode::Design
    }
}

pub fn is_allowed_portable_placeholder(name: &str) -> bool {
    matches!(
        name,
        "LOG_PATH"
            | "WORLD_REFNO"
            | "WORLD_REFNO_2"
            | "RUN_PREFIX"
            | "RUN_PREFIX_LOWER"
            | "RUN_PREFIX_STEM"
            | "SITE_ORIGIN"
            | "SC_COPY"
            | "SC_MEMBER"
            | "SC_OWNER"
            | "SC_PARENT"
            | "SC_PROJECT"
            | "SC_SOURCE"
            | "DB_TEAM"
            | "DB_NAME"
            | "DB_NO"
            | "DB_TEAM_2"
            | "DB_NAME_2"
            | "DB_NO_2"
            | "MDB_NAME"
            | "TARGET_DB"
            | "TARGET_DB_2"
    ) || name.starts_with("CATA_")
        || name.starts_with("UDA_")
}

fn is_allowed_portable_copy_target(token: &str) -> bool {
    token.starts_with("{{RUN_PREFIX}}")
        || token.starts_with("{{RUN_PREFIX_LOWER}}")
        || token.starts_with("/Copy-of-{{RUN_PREFIX_STEM}}-")
        || token.starts_with("{{CATA_")
}

pub fn is_allowed_multi_save_portable_macro(rel: &str) -> bool {
    rel == "portable/cases/window_two_saves_apply.mac"
}

fn is_allowed_portable_element_ref(token: &str) -> bool {
    is_allowed_portable_copy_target(token)
        || token.starts_with("{{MDB_NAME}}")
        || token == "/*"
}

fn contains_hardcoded_refno(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            let prev_ok = i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b'(' | b',' | b'\'' | b'"');
            if prev_ok {
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start && j < bytes.len() && bytes[j] == b'/' {
                    let slash = j;
                    j += 1;
                    let el_start = j;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > el_start {
                        let boundary_ok = j == bytes.len()
                            || bytes[j].is_ascii_whitespace()
                            || matches!(bytes[j], b')' | b',' | b'\'' | b'"');
                        if boundary_ok {
                            let refno = &line[i..j];
                            if &line[start..slash] != "0" || &line[el_start..j] != "0" {
                                return Some(refno.to_string());
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_copy_target(trimmed: &str) -> Option<&str> {
    let mut parts = trimmed.split_whitespace();
    let first = parts.next()?;
    if !first.eq_ignore_ascii_case("COPY") {
        return None;
    }
    let second = parts.next()?;
    if second.starts_with('/') || second.starts_with("{{") {
        return Some(second);
    }
    if second.eq_ignore_ascii_case("PREVIOUS")
        || second.eq_ignore_ascii_case("NEXT")
        || second.eq_ignore_ascii_case("OWNER")
    {
        return None;
    }
    // `COPY <NOUN> /NAME` 形式
    let third = parts.next()?;
    if third.starts_with('/') || third.starts_with("{{") {
        return Some(third);
    }
    None
}

/// 便携宏静态契约检查（供 Rust 契约测试与 Invoke-SuiteMacro.ps1 -Target 对齐）。
pub fn check_portable_macro(
    rel: &str,
    text: &str,
    mode: PortableMacroMode,
) -> Vec<PortableViolation> {
    let mut violations = Vec::new();
    let probe = is_probe_macro(rel);
    let mut savework_count = 0usize;
    let mut log_opens = 0usize;
    let mut log_closes = 0usize;
    let mut has_done = false;

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();

        if trimmed.contains("{{WORLD_ANCHOR}}") {
            violations.push(PortableViolation {
                line: line_no,
                rule: "no_world_anchor",
                detail: "便携宏禁止使用 {{WORLD_ANCHOR}}，须改用 ={{WORLD_REFNO}}".to_string(),
            });
        }

        for ph in placeholders(trimmed) {
            let name = ph
                .strip_prefix("{{")
                .and_then(|s| s.strip_suffix("}}"))
                .unwrap_or_default();
            if name != "WORLD_ANCHOR" && !is_allowed_portable_placeholder(name) {
                violations.push(PortableViolation {
                    line: line_no,
                    rule: "allowed_placeholders",
                    detail: format!("未登记的便携占位符 {ph}"),
                });
            }
        }

        if let Some(refno) = contains_hardcoded_refno(trimmed) {
            violations.push(PortableViolation {
                line: line_no,
                rule: "no_hardcoded_refno",
                detail: format!("禁止硬编码 refno {refno}，须改用 ={{{{WORLD_REFNO}}}} 或探针占位符"),
            });
        }

        if trimmed.starts_with('/') {
            let token = trimmed.split_whitespace().next().unwrap_or_default();
            if !is_allowed_portable_element_ref(token) {
                violations.push(PortableViolation {
                    line: line_no,
                    rule: "no_prod_navigation",
                    detail: format!("禁止直接导航到非前缀元素 {token}"),
                });
            }
        }

        if let Some(target) = extract_copy_target(trimmed) {
            if !is_allowed_portable_copy_target(target) {
                violations.push(PortableViolation {
                    line: line_no,
                    rule: "no_prod_copy",
                    detail: format!("禁止 COPY 非前缀元素 {target}"),
                });
            }
        }

        let first_word = upper.split_whitespace().next().unwrap_or_default();
        match mode {
            PortableMacroMode::Design => {
                if first_word == "QUIT" || first_word == "FINISH" {
                    violations.push(PortableViolation {
                        line: line_no,
                        rule: "no_session_exit",
                        detail: format!("DESIGN 宏不得自带 {first_word}，由驱动器收尾"),
                    });
                }
            }
            PortableMacroMode::Admin => {
                if first_word == "QUIT" {
                    violations.push(PortableViolation {
                        line: line_no,
                        rule: "no_session_exit",
                        detail: "ADMIN 宏严禁使用 QUIT（Administration 1.8 会挂起），由启动器收尾 FINISH".to_string(),
                    });
                }
                let words: Vec<&str> = upper.split_whitespace().collect();
                if words.len() >= 2 && words[0] == "CREATE" && words[1] == "DB" && !words.contains(&"DBNO") {
                    violations.push(PortableViolation {
                        line: line_no,
                        rule: "admin_explicit_dbno",
                        detail: "CREATE DB 必须显式指定 DBNO，避免重跑变号".to_string(),
                    });
                }
            }
        }

        if matches!(first_word, "MERGE" | "PURGE" | "COMPACT") {
            violations.push(PortableViolation {
                line: line_no,
                rule: "no_session_rewrite",
                detail: format!("便携宏不得包含 {first_word}（会改写会话链）"),
            });
        }

        if first_word == "SAVEWORK"
            || (first_word == "SAVE" && upper.split_whitespace().nth(1) == Some("WORK"))
        {
            savework_count += 1;
            if probe {
                violations.push(PortableViolation {
                    line: line_no,
                    rule: "probe_no_savework",
                    detail: "只读探针宏不得包含 SAVEWORK".to_string(),
                });
            }
        }

        if upper.starts_with("ALPHA LOG ") {
            if upper.starts_with("ALPHA LOG END") {
                log_closes += 1;
            } else {
                log_opens += 1;
            }
        }

        if let Some(rest) = trimmed.strip_prefix("$P ") {
            let token = rest.split_whitespace().next().unwrap_or_default();
            if token.ends_with("-DONE") {
                has_done = true;
            }
        }
    }

    let max_saves = if is_allowed_multi_save_portable_macro(rel) {
        2
    } else {
        1
    };
    if mode == PortableMacroMode::Design && savework_count > max_saves {
        violations.push(PortableViolation {
            line: 1,
            rule: "single_savework",
            detail: format!("单步写宏含 {savework_count} 次 SAVEWORK，应拆分为每步 1 次"),
        });
    }
    if log_opens == 0 || log_opens != log_closes {
        violations.push(PortableViolation {
            line: 1,
            rule: "paired_alpha_log",
            detail: format!("ALPHA LOG 未成对（开 {log_opens} 关 {log_closes}）"),
        });
    }
    if !has_done {
        violations.push(PortableViolation {
            line: 1,
            rule: "done_sentinel",
            detail: "缺少 `$P ...-DONE` 结束哨兵".to_string(),
        });
    }

    violations
}
