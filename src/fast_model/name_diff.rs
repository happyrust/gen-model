//! 名称口径（ADR-098，方案 `docs/plans/2026-11-10-name-keyed-increment-dev-plan.md`）：同一个库的两个会话之间
//! 按 E3D 存的 `NAME` 配对构件，不看参考号。
//!
//! 本模块是纯逻辑：输入两侧各一份 [`SideIndex`]（整库每个元素的类型、属主、名称，一次 Named 档扫描给得出）
//! 和一个 [`ContentSource`]（按需读成员表与属性），输出每个有名构件一行、每个有真实名字的单元一条汇总。
//! 读库文件的那一层在 [`crate::fast_model::name_diff_source`]；测试用构造的两侧直接喂这里。
//!
//! 几条口径（方案 §5.1、§5.2）：
//! - 名称只去首尾空白、区分大小写、带前导斜杠；以自动命名前缀开头的不算真实名字（[`NameRules`]）。
//! - 同一侧同一个真实名字对到多个元素是重名：不配对，进重名清单，所在单元按修改处理。
//! - 同名不同类型不配对：旧的删除、新的新增，都标 `noun_changed`。
//! - 内容 = 自己的类型与属性（去掉 `NAME`、`OWNER` 与纯元数据）+ 名下没有真实名字的成员按顺序递归
//!   （不带它们的参考号，自动命名成员的名称不参与）+ 下面的有名成员只占位置（类型 + 名称）；
//!   没有真实名字的交付单元不占位置。读不出来的一律判修改。
//! - 有名构件挪到了另一个有名祖先或另一个单元下面判修改；上级只是改名不算。
//!
//! 结果按需算、不落库（ADR-081 同一条纪律）。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::data_interface::generation_root::is_delivery_unit_noun;

/// 元素键：`RefNo` 的两个字（`word0`, `word1`）。
pub type Key = (u32, u32);

/// owner 链上溯的层数上限：库里 owner 成环（历史脏数据）时不至于转不出来。
const MAX_OWNER_DEPTH: usize = 64;
/// 一行变化摘要的条数上限。
pub const MAX_CHANGES: usize = 20;
/// 单元汇总里带几条单元自己那一行的摘要。
const MAX_UNIT_CHANGES: usize = 5;

/// 自动命名前缀的缺省清单；`{n}` 匹配一个或多个数字。
pub const DEFAULT_AUTO_NAME_PREFIXES: [&str; 2] = ["/Copy-of-", "/Copy-({n})-of-"];

/// 两个戳：Design 随图形重建写下的缓存计数（e3d-model `PLACEMENT_STAMP_ATTRIBUTES`）。
pub const STAMP_ATTRIBUTES: [&str; 2] = ["CACHID", "SPAMAP"];

pub fn key_text(key: Key) -> String {
    format!("{}/{}", key.0, key.1)
}

fn dbno_of(key: Key) -> u32 {
    e3d_io::refno::RefNo::new(key.0, key.1).dbno()
}

fn is_null_key(key: Key) -> bool {
    !e3d_io::refno::RefNo::new(key.0, key.1).is_valid()
}

// ── 名称 ──────────────────────────────────────────────────────────────────

/// 一个名称属于哪一类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    /// 没有 `NAME`（或只有空白）。
    Unnamed,
    /// 命中自动命名前缀清单。
    Auto,
    /// 真实名字。
    Real,
}

/// 名称口径的命名规则：自动命名前缀清单（配置项 `name_keyed_auto_name_prefixes`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameRules {
    pub auto_name_prefixes: Vec<String>,
}

impl Default for NameRules {
    fn default() -> Self {
        Self {
            auto_name_prefixes: DEFAULT_AUTO_NAME_PREFIXES
                .iter()
                .map(|prefix| prefix.to_string())
                .collect(),
        }
    }
}

impl NameRules {
    /// 配置给了非空清单就用它（去掉空白项），否则用缺省两条。
    pub fn from_config(configured: Option<&[String]>) -> Self {
        let configured: Vec<String> = configured
            .unwrap_or_default()
            .iter()
            .map(|prefix| prefix.trim().to_string())
            .filter(|prefix| !prefix.is_empty())
            .collect();
        if configured.is_empty() {
            Self::default()
        } else {
            Self {
                auto_name_prefixes: configured,
            }
        }
    }

    pub fn kind(&self, raw: Option<&str>) -> NameKind {
        match raw.map(str::trim).filter(|name| !name.is_empty()) {
            None => NameKind::Unnamed,
            Some(name) if self.is_auto(name) => NameKind::Auto,
            Some(_) => NameKind::Real,
        }
    }

    /// 真实名字（去首尾空白）；没有名字或自动命名回 `None`。
    pub fn real_name(&self, raw: Option<&str>) -> Option<String> {
        match self.kind(raw) {
            NameKind::Real => raw.map(|name| name.trim().to_string()),
            _ => None,
        }
    }

    pub fn is_auto(&self, name: &str) -> bool {
        self.auto_name_prefixes
            .iter()
            .any(|pattern| prefix_matches(pattern, name))
    }
}

/// `pattern` 是不是 `name` 的前缀；`{n}` 匹配一个或多个 ASCII 数字，其余逐字（区分大小写）。
fn prefix_matches(pattern: &str, name: &str) -> bool {
    let mut rest = name;
    let mut parts = pattern.split("{n}").peekable();
    while let Some(literal) = parts.next() {
        let Some(after) = rest.strip_prefix(literal) else {
            return false;
        };
        rest = after;
        if parts.peek().is_some() {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return false;
            }
            rest = &rest[digits..];
        }
    }
    true
}

// ── 输入 ──────────────────────────────────────────────────────────────────

/// 一个元素的头：类型、属主、存的名称原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub noun: String,
    pub owner: Option<Key>,
    pub name: Option<String>,
}

/// 一侧（一个会话）整库的元素头。
#[derive(Debug, Clone, Default)]
pub struct SideIndex {
    pub sesno: u32,
    headers: HashMap<Key, Header>,
    children: HashMap<Key, Vec<Key>>,
}

impl SideIndex {
    pub fn new(sesno: u32, headers: impl IntoIterator<Item = (Key, Header)>) -> Self {
        let headers: HashMap<Key, Header> = headers.into_iter().collect();
        let mut children: HashMap<Key, Vec<Key>> = HashMap::new();
        for (key, header) in &headers {
            if let Some(owner) = header.owner {
                children.entry(owner).or_default().push(*key);
            }
        }
        for list in children.values_mut() {
            list.sort_unstable();
        }
        Self {
            sesno,
            headers,
            children,
        }
    }

    pub fn header(&self, key: Key) -> Option<&Header> {
        self.headers.get(&key)
    }

    pub fn len(&self) -> usize {
        self.headers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key, &Header)> {
        self.headers.iter()
    }

    /// 自己加全部后代（按头里的属主反推，不读成员表）。
    pub fn subtree(&self, root: Key) -> Vec<Key> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        let mut seen = std::collections::HashSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            out.push(current);
            if let Some(children) = self.children.get(&current) {
                stack.extend(children.iter().copied());
            }
        }
        out
    }

    /// 自己与全部祖先，自下而上；链断或成环就停。
    pub fn chain(&self, key: Key) -> Vec<Key> {
        let mut out = Vec::new();
        let mut current = Some(key);
        while let Some(at) = current {
            if out.len() >= MAX_OWNER_DEPTH || out.contains(&at) || !self.headers.contains_key(&at) {
                break;
            }
            out.push(at);
            current = self.headers[&at].owner;
        }
        out
    }
}

/// 一个属性值的规范写法。引用单列：比较时要换成目标的描述。
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    Text(String),
    Refs(Vec<Key>),
}

/// 按需读内容：成员表（原序）与存着的属性。
pub trait ContentSource {
    fn members(&self, key: Key) -> Result<Vec<Key>, String>;
    fn attributes(&self, key: Key) -> Result<Vec<(String, AttrValue)>, String>;
}

/// 一侧：元素头 + 内容。
pub struct Side<'a> {
    pub index: &'a SideIndex,
    pub source: &'a dyn ContentSource,
}

/// 哪些属性算纯元数据（不参与比较）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PureMetadata {
    /// 回显给调用方：`stamps_only` 或 `manifest`。
    pub mode: &'static str,
    /// 除两个戳之外，判定为纯元数据的属性名（大写）。
    pub names: BTreeSet<String>,
}

impl Default for PureMetadata {
    fn default() -> Self {
        Self {
            mode: "stamps_only",
            names: BTreeSet::new(),
        }
    }
}

impl PureMetadata {
    pub fn is_pure(&self, attribute: &str) -> bool {
        let upper = attribute.trim().to_ascii_uppercase();
        STAMP_ATTRIBUTES.contains(&upper.as_str()) || self.names.contains(&upper)
    }
}

/// 一次两会话对比的输入。
pub struct DiffInput<'a> {
    pub dbnum: u32,
    pub a: Side<'a>,
    pub b: Side<'a>,
    /// 范围节点；空 = 整个库。一个名称只要有一侧落在某个节点的子树里就算在范围内。
    pub scope: &'a [Key],
    /// 两会话之间动过的元素（索引差分的候选）；`None` = 每个名称都逐个比内容。
    pub candidates: Option<&'a [Key]>,
    pub unit_types: &'a [String],
    pub rules: &'a NameRules,
    pub metadata: &'a PureMetadata,
}

// ── 输出 ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Added,
    Deleted,
    Modified,
    Unchanged,
}

impl Category {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "added" => Some(Self::Added),
            "deleted" => Some(Self::Deleted),
            "modified" => Some(Self::Modified),
            "unchanged" => Some(Self::Unchanged),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Attr,
    Member,
    Order,
    ParentMoved,
    Moved,
    Ref,
}

/// 一处差异。`text` 是给人看的一句中文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnitRef {
    pub refno: String,
    pub noun: String,
    pub name: String,
}

/// 行上所属单元为空的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitScope {
    /// 不在任何单元里（SITE、ZONE、PIPE 等容器）。
    NoUnit,
    /// 所在单元没有真实名字（P1）。
    UnitUnnamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MovedFrom {
    /// 旧的最近有名祖先的名称；没有为 `null`。
    pub owner: Option<String>,
    pub unit: Option<UnitRef>,
}

/// 每个有名构件一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameRow {
    pub name: String,
    pub noun: String,
    pub category: Category,
    pub old_refno: Option<String>,
    pub new_refno: Option<String>,
    pub renumbered: bool,
    pub never_published: bool,
    pub unit: Option<UnitRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_scope: Option<UnitScope>,
    pub changes: Vec<Change>,
    pub changes_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<MovedFrom>,
    pub noun_changed: bool,
    /// 行所在一侧的单元（名称, 类型）；单元汇总按它归。
    #[serde(skip)]
    pub unit_identity: Option<(String, String)>,
    /// 挪动前的单元（名称, 类型）：挪动时新旧两个单元都判修改。
    #[serde(skip)]
    pub moved_from_unit: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RowCounts {
    pub added: usize,
    pub deleted: usize,
    pub modified: usize,
    pub unchanged: usize,
}

impl RowCounts {
    fn bump(&mut self, category: Category) {
        match category {
            Category::Added => self.added += 1,
            Category::Deleted => self.deleted += 1,
            Category::Modified => self.modified += 1,
            Category::Unchanged => self.unchanged += 1,
        }
    }
}

/// 每个有真实名字的单元一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnitSummary {
    pub refno: String,
    pub noun: String,
    pub name: String,
    pub category: Category,
    pub old_refno: Option<String>,
    pub new_refno: Option<String>,
    pub renumbered: bool,
    pub never_published: bool,
    pub renamed_from: Option<String>,
    pub renamed_to: Option<String>,
    pub baseline_sesno: Option<u32>,
    pub baseline_source: Option<String>,
    pub baseline_problem: Option<String>,
    pub superseded_refno: Option<String>,
    pub changes: Vec<String>,
    pub row_counts: RowCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Duplicate {
    pub name: String,
    /// `base` | `target`
    pub side: &'static str,
    pub refnos: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// 范围内（目标一侧）没有名字的元素数。
    pub unnamed: usize,
    /// 范围内（目标一侧）自动命名的元素数。
    pub auto_named: usize,
    /// 范围内（目标一侧）没有真实名字的单元数。
    pub unnamed_units: usize,
}

#[derive(Debug, Clone, Default)]
pub struct DiffOutcome {
    /// 范围内每个有名构件的行（名称序；同名不同类型时删除在前）。
    pub rows: Vec<NameRow>,
    /// 范围内每个有真实名字的单元（名称序）。
    pub units: Vec<UnitSummary>,
    pub duplicates: Vec<Duplicate>,
    pub skipped: Skipped,
    /// 逐个比过内容的名称数（其余没动过、直接记未修改）。
    pub compared: usize,
    pub warnings: Vec<String>,
}

// ── 内容 ──────────────────────────────────────────────────────────────────

/// 一个属性值比较用的写法。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CanonValue {
    text: String,
    is_ref: bool,
}

/// 成员表里的一个位置。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    /// 有名成员只占位置。
    Named { noun: String, name: String },
    /// 没有真实名字的成员：类型、属性、它自己的成员，不带参考号。
    Unnamed {
        noun: String,
        attrs: BTreeMap<String, CanonValue>,
        members: Vec<Node>,
    },
    Unreadable(String),
}

impl Node {
    fn describe(&self) -> String {
        match self {
            Node::Named { noun, name } => format!("{noun} {name}"),
            Node::Unnamed { noun, .. } => format!("无名 {noun}"),
            Node::Unreadable(reason) => format!("读不出的成员（{reason}）"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    attrs: BTreeMap<String, CanonValue>,
    members: Vec<Node>,
}

struct Reader<'a, 'b> {
    side: &'a Side<'b>,
    unit_types: &'a [String],
    rules: &'a NameRules,
    metadata: &'a PureMetadata,
}

impl Reader<'_, '_> {
    fn attrs(&self, key: Key) -> Result<BTreeMap<String, CanonValue>, String> {
        let mut out = BTreeMap::new();
        for (name, value) in self.side.source.attributes(key)? {
            let upper = name.trim().to_ascii_uppercase();
            if upper == "NAME" || upper == "OWNER" || self.metadata.is_pure(&upper) {
                continue;
            }
            let canon = match value {
                AttrValue::Text(text) => CanonValue {
                    text,
                    is_ref: false,
                },
                AttrValue::Refs(targets) => CanonValue {
                    text: targets
                        .iter()
                        .map(|target| self.describe_target(*target))
                        .collect::<Vec<_>>()
                        .join(" "),
                    is_ref: true,
                },
            };
            out.insert(upper, canon);
        }
        Ok(out)
    }

    fn describe_target(&self, target: Key) -> String {
        if is_null_key(target) {
            return "<空引用>".to_string();
        }
        key_text(target)
    }

    fn content(&self, key: Key) -> Result<Content, String> {
        Ok(Content {
            attrs: self.attrs(key)?,
            members: self.members(key, 0)?,
        })
    }

    fn members(&self, key: Key, depth: usize) -> Result<Vec<Node>, String> {
        if depth > MAX_OWNER_DEPTH {
            return Err(format!("{} 下成员嵌套超过 {MAX_OWNER_DEPTH} 层", key_text(key)));
        }
        let mut out = Vec::new();
        for member in self.side.source.members(key)? {
            if let Some(node) = self.node(member, depth + 1) {
                out.push(node);
            }
        }
        Ok(out)
    }

    /// 成员表里的一个位置；没有真实名字的交付单元不占位置（P2），回 `None`。
    fn node(&self, key: Key, depth: usize) -> Option<Node> {
        let Some(header) = self.side.index.header(key) else {
            return Some(Node::Unreadable(format!("{} 不在名称表里", key_text(key))));
        };
        if let Some(name) = self.rules.real_name(header.name.as_deref()) {
            return Some(Node::Named {
                noun: header.noun.clone(),
                name,
            });
        }
        if is_delivery_unit_noun(&header.noun, self.unit_types) {
            return None;
        }
        let attrs = match self.attrs(key) {
            Ok(attrs) => attrs,
            Err(reason) => return Some(Node::Unreadable(reason)),
        };
        let members = match self.members(key, depth) {
            Ok(members) => members,
            Err(reason) => return Some(Node::Unreadable(reason)),
        };
        Some(Node::Unnamed {
            noun: header.noun.clone(),
            attrs,
            members,
        })
    }
}

// ── 变化摘要 ──────────────────────────────────────────────────────────────

struct ChangeLog {
    changes: Vec<Change>,
    truncated: bool,
}

impl ChangeLog {
    fn new() -> Self {
        Self {
            changes: Vec::new(),
            truncated: false,
        }
    }

    fn push(&mut self, change: Change) {
        if self.changes.len() < MAX_CHANGES {
            self.changes.push(change);
        } else {
            self.truncated = true;
        }
    }

    fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.truncated
    }
}

fn show(value: Option<&CanonValue>) -> String {
    value
        .map(|value| value.text.clone())
        .unwrap_or_else(|| "（无）".to_string())
}

fn diff_attrs(
    before: &BTreeMap<String, CanonValue>,
    after: &BTreeMap<String, CanonValue>,
    member_index: Option<usize>,
    prefix: &str,
    log: &mut ChangeLog,
) {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for name in names {
        let (old, new) = (before.get(name), after.get(name));
        if old == new {
            continue;
        }
        let is_ref = old.is_some_and(|value| value.is_ref) || new.is_some_and(|value| value.is_ref);
        let text = if is_ref {
            format!("{prefix}{name} 的引用从 {} 换成 {}", show(old), show(new))
        } else {
            format!("{prefix}{name} 从 {} 改成 {}", show(old), show(new))
        };
        log.push(Change {
            kind: if is_ref { ChangeKind::Ref } else { ChangeKind::Attr },
            attr: Some(name.clone()),
            member_index,
            from: old.map(|value| value.text.clone()),
            to: new.map(|value| value.text.clone()),
            text,
        });
    }
}

fn diff_members(before: &[Node], after: &[Node], top_index: Option<usize>, prefix: &str, log: &mut ChangeLog) {
    if before == after {
        return;
    }
    let mut sorted_before = before.to_vec();
    let mut sorted_after = after.to_vec();
    sorted_before.sort();
    sorted_after.sort();
    if sorted_before == sorted_after {
        log.push(Change {
            kind: ChangeKind::Order,
            attr: None,
            member_index: top_index,
            from: None,
            to: None,
            text: format!("{prefix}成员顺序变了"),
        });
        return;
    }
    for index in 0..before.len().max(after.len()) {
        let at = top_index.unwrap_or(index);
        let ordinal = index + 1;
        match (before.get(index), after.get(index)) {
            (Some(old), Some(new)) if old == new => {}
            (
                Some(Node::Unnamed {
                    noun: old_noun,
                    attrs: old_attrs,
                    members: old_members,
                }),
                Some(Node::Unnamed {
                    noun: new_noun,
                    attrs: new_attrs,
                    members: new_members,
                }),
            ) if old_noun == new_noun => {
                let inner = format!("{prefix}第 {ordinal} 个成员（{new_noun}）的 ");
                diff_attrs(old_attrs, new_attrs, Some(at), &inner, log);
                let nested = format!("{prefix}第 {ordinal} 个成员（{new_noun}）下：");
                diff_members(old_members, new_members, Some(at), &nested, log);
            }
            (Some(old), Some(new)) => log.push(Change {
                kind: ChangeKind::Member,
                attr: None,
                member_index: Some(at),
                from: Some(old.describe()),
                to: Some(new.describe()),
                text: format!(
                    "{prefix}第 {ordinal} 个成员从 {} 换成 {}",
                    old.describe(),
                    new.describe()
                ),
            }),
            (Some(old), None) => log.push(Change {
                kind: ChangeKind::Member,
                attr: None,
                member_index: Some(at),
                from: Some(old.describe()),
                to: None,
                text: format!("{prefix}第 {ordinal} 个成员 {} 删掉了", old.describe()),
            }),
            (None, Some(new)) => log.push(Change {
                kind: ChangeKind::Member,
                attr: None,
                member_index: Some(at),
                from: None,
                to: Some(new.describe()),
                text: format!("{prefix}新增第 {ordinal} 个成员 {}", new.describe()),
            }),
            (None, None) => {}
        }
    }
}

// ── 主算法 ────────────────────────────────────────────────────────────────

/// 一侧的名称表：真实名字 → 键（重名保留多值）。
struct NameTable {
    by_name: BTreeMap<String, Vec<Key>>,
}

impl NameTable {
    fn build(index: &SideIndex, rules: &NameRules) -> Self {
        let mut by_name: BTreeMap<String, Vec<Key>> = BTreeMap::new();
        for (key, header) in index.iter() {
            if let Some(name) = rules.real_name(header.name.as_deref()) {
                by_name.entry(name).or_default().push(*key);
            }
        }
        for keys in by_name.values_mut() {
            keys.sort_unstable();
        }
        Self { by_name }
    }

    fn unique(&self, name: &str) -> Option<Key> {
        match self.by_name.get(name).map(Vec::as_slice) {
            Some([only]) => Some(*only),
            _ => None,
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }
}

/// 一侧的上下文：头、名称表、范围判定、上卷。
struct SideCtx<'a, 'b> {
    side: &'a Side<'b>,
    names: NameTable,
    rules: &'a NameRules,
    unit_types: &'a [String],
}

impl SideCtx<'_, '_> {
    fn header(&self, key: Key) -> Option<&Header> {
        self.side.index.header(key)
    }

    fn real_name_of(&self, key: Key) -> Option<String> {
        self.header(key)
            .and_then(|header| self.rules.real_name(header.name.as_deref()))
    }

    fn is_unit(&self, key: Key) -> bool {
        self.header(key)
            .is_some_and(|header| is_delivery_unit_noun(&header.noun, self.unit_types))
    }

    fn in_scope(&self, key: Key, scope: &BTreeSet<Key>) -> bool {
        scope.is_empty() || self.side.index.chain(key).iter().any(|at| scope.contains(at))
    }

    /// 最近的、类型属于最小交付单元的祖先（含自己）。
    fn unit_of(&self, key: Key) -> Option<Key> {
        self.side
            .index
            .chain(key)
            .into_iter()
            .find(|at| self.is_unit(*at))
    }

    /// 最近的有真实名字的严格祖先。
    fn named_owner(&self, key: Key) -> Option<Key> {
        self.side
            .index
            .chain(key)
            .into_iter()
            .skip(1)
            .find(|at| self.real_name_of(*at).is_some())
    }

    /// 一个动过的元素上卷到所属的有名构件（含自己），走到所在单元的根为止（P2）。
    fn roll_up(&self, key: Key) -> Option<String> {
        for at in self.side.index.chain(key) {
            if let Some(name) = self.real_name_of(at) {
                return Some(name);
            }
            if self.is_unit(at) {
                return None;
            }
        }
        None
    }

    fn unit_ref(&self, unit: Key) -> Option<UnitRef> {
        let header = self.header(unit)?;
        Some(UnitRef {
            refno: key_text(unit),
            noun: header.noun.clone(),
            name: self.rules.real_name(header.name.as_deref())?,
        })
    }

    /// 行上的所属单元：有真实名字的单元写上，否则给出为空的原因。
    fn placement(&self, key: Key) -> (Option<UnitRef>, Option<UnitScope>, Option<(String, String)>) {
        match self.unit_of(key) {
            None => (None, Some(UnitScope::NoUnit), None),
            Some(unit) => match self.unit_ref(unit) {
                Some(unit_ref) => {
                    let identity = (unit_ref.name.clone(), unit_ref.noun.clone());
                    (Some(unit_ref), None, Some(identity))
                }
                None => (None, Some(UnitScope::UnitUnnamed), None),
            },
        }
    }
}

struct PairJudgement {
    category: Category,
    log: ChangeLog,
    moved_from: Option<MovedFrom>,
    moved_from_unit: Option<(String, String)>,
}

/// 两侧的最近有名祖先（或单元）是不是「同一个」：名称相同，或者就是同一个元素（它自己改了名）。
fn same_anchor(a: &SideCtx, a_key: Option<Key>, b: &SideCtx, b_key: Option<Key>) -> bool {
    match (a_key, b_key) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            old == new || {
                let (old_name, new_name) = (a.real_name_of(old), b.real_name_of(new));
                old_name.is_some() && old_name == new_name
            }
        }
        _ => false,
    }
}

fn anchor_label(ctx: &SideCtx, key: Option<Key>) -> String {
    match key {
        None => "（无）".to_string(),
        Some(key) => ctx
            .real_name_of(key)
            .unwrap_or_else(|| format!("无名 {}（{}）", ctx.header(key).map(|h| h.noun.as_str()).unwrap_or("?"), key_text(key))),
    }
}

fn judge_pair(
    input: &DiffInput,
    a: &SideCtx,
    b: &SideCtx,
    a_key: Key,
    b_key: Key,
) -> PairJudgement {
    let mut log = ChangeLog::new();
    let read = |ctx: &SideCtx, key: Key| -> Result<Content, String> {
        Reader {
            side: ctx.side,
            unit_types: input.unit_types,
            rules: input.rules,
            metadata: input.metadata,
        }
        .content(key)
    };
    match (read(a, a_key), read(b, b_key)) {
        (Ok(before), Ok(after)) => {
            diff_attrs(&before.attrs, &after.attrs, None, "", &mut log);
            diff_members(&before.members, &after.members, None, "", &mut log);
        }
        (before, after) => {
            let reason = before.err().or(after.err()).unwrap_or_default();
            log.push(Change {
                kind: ChangeKind::Attr,
                attr: None,
                member_index: None,
                from: None,
                to: None,
                text: format!("读不出内容（{reason}），按修改处理"),
            });
        }
    }

    let (old_owner, new_owner) = (a.named_owner(a_key), b.named_owner(b_key));
    let (old_unit, new_unit) = (a.unit_of(a_key), b.unit_of(b_key));
    let owner_moved = !same_anchor(a, old_owner, b, new_owner);
    let unit_moved = !same_anchor(a, old_unit, b, new_unit);
    let mut moved_from = None;
    let mut moved_from_unit = None;
    if owner_moved || unit_moved {
        let old_unit_ref = old_unit.and_then(|unit| a.unit_ref(unit));
        moved_from_unit = old_unit_ref
            .as_ref()
            .map(|unit| (unit.name.clone(), unit.noun.clone()));
        log.push(Change {
            kind: ChangeKind::Moved,
            attr: None,
            member_index: None,
            from: Some(anchor_label(a, old_owner)),
            to: Some(anchor_label(b, new_owner)),
            text: format!(
                "从 {} 下（单元 {}）挪到 {} 下（单元 {}）",
                anchor_label(a, old_owner),
                anchor_label(a, old_unit),
                anchor_label(b, new_owner),
                anchor_label(b, new_unit)
            ),
        });
        moved_from = Some(MovedFrom {
            owner: old_owner.and_then(|owner| a.real_name_of(owner)),
            unit: old_unit_ref,
        });
    }

    PairJudgement {
        category: if log.is_empty() {
            Category::Unchanged
        } else {
            Category::Modified
        },
        log,
        moved_from,
        moved_from_unit,
    }
}

fn base_row(name: &str, noun: &str, category: Category) -> NameRow {
    NameRow {
        name: name.to_string(),
        noun: noun.to_string(),
        category,
        old_refno: None,
        new_refno: None,
        renumbered: false,
        never_published: false,
        unit: None,
        unit_scope: None,
        changes: Vec::new(),
        changes_truncated: false,
        renamed_from: None,
        renamed_to: None,
        moved_from: None,
        noun_changed: false,
        unit_identity: None,
        moved_from_unit: None,
    }
}

fn place(row: &mut NameRow, ctx: &SideCtx, key: Key) {
    let (unit, scope, identity) = ctx.placement(key);
    row.unit = unit;
    row.unit_scope = scope;
    row.unit_identity = identity;
}

/// 主入口：两侧按名称配对、比内容、归单元、汇总。
pub fn diff_by_name(input: &DiffInput) -> DiffOutcome {
    let a = SideCtx {
        side: &input.a,
        names: NameTable::build(input.a.index, input.rules),
        rules: input.rules,
        unit_types: input.unit_types,
    };
    let b = SideCtx {
        side: &input.b,
        names: NameTable::build(input.b.index, input.rules),
        rules: input.rules,
        unit_types: input.unit_types,
    };
    let scope: BTreeSet<Key> = input.scope.iter().copied().collect();
    let mut outcome = DiffOutcome::default();

    // 范围内的名称；重名的不配对，所在单元按修改处理。
    let mut in_scope: BTreeSet<String> = BTreeSet::new();
    let mut duplicate_names: BTreeSet<String> = BTreeSet::new();
    let mut forced_units: BTreeSet<(String, String)> = BTreeSet::new();
    for (ctx, label) in [(&a, "base"), (&b, "target")] {
        for (name, keys) in &ctx.names.by_name {
            if !keys.iter().any(|key| ctx.in_scope(*key, &scope)) {
                continue;
            }
            in_scope.insert(name.clone());
            if keys.len() > 1 {
                duplicate_names.insert(name.clone());
                outcome.duplicates.push(Duplicate {
                    name: name.clone(),
                    side: label,
                    refnos: keys.iter().map(|key| key_text(*key)).collect(),
                });
                for key in keys {
                    if let Some(identity) = ctx.placement(*key).2 {
                        forced_units.insert(identity);
                    }
                }
            }
        }
    }

    // 动过的名称：候选上卷到的有名构件；候选的属主一侧也上卷一次（有名成员增删、改名、换号会改变
    // 上级成员表里的占位）；候选换了属主时，它子树里的有名构件也算动过（最近的有名祖先可能变了）。
    // 两侧参考号对不上的名称在配对时另算。
    let touched: Option<BTreeSet<String>> = input.candidates.map(|candidates| {
        let mut touched = BTreeSet::new();
        for candidate in candidates {
            for ctx in [&a, &b] {
                let Some(header) = ctx.header(*candidate) else {
                    continue;
                };
                touched.extend(ctx.roll_up(*candidate));
                if !ctx.is_unit(*candidate)
                    || ctx.real_name_of(*candidate).is_some()
                {
                    touched.extend(header.owner.and_then(|owner| ctx.roll_up(owner)));
                }
            }
            let (old, new) = (a.header(*candidate), b.header(*candidate));
            if let (Some(old), Some(_)) = (old, new)
                && old.owner != new.and_then(|header| header.owner)
            {
                for key in b.side.index.subtree(*candidate) {
                    touched.extend(b.real_name_of(key));
                }
            }
        }
        touched
    });

    // 改名：同一个元素两侧的真实名字不同，而且旧名称在目标一侧已经没有了。
    let mut renamed_to: BTreeMap<String, String> = BTreeMap::new();
    let mut renamed_from: BTreeMap<String, String> = BTreeMap::new();
    for name in &in_scope {
        if duplicate_names.contains(name) || a.names.contains(name) {
            continue;
        }
        let Some(b_key) = b.names.unique(name) else {
            continue;
        };
        if let Some(old) = a.real_name_of(b_key)
            && old != *name
            && !b.names.contains(&old)
            && a.names.unique(&old) == Some(b_key)
        {
            renamed_from.insert(name.clone(), old.clone());
            renamed_to.insert(old, name.clone());
        }
    }

    for name in &in_scope {
        if duplicate_names.contains(name) {
            continue;
        }
        match (a.names.unique(name), b.names.unique(name)) {
            (Some(a_key), Some(b_key)) => {
                let (a_noun, b_noun) = (
                    a.header(a_key).map(|h| h.noun.clone()).unwrap_or_default(),
                    b.header(b_key).map(|h| h.noun.clone()).unwrap_or_default(),
                );
                if a_noun != b_noun {
                    let mut deleted = base_row(name, &a_noun, Category::Deleted);
                    deleted.old_refno = Some(key_text(a_key));
                    deleted.noun_changed = true;
                    place(&mut deleted, &a, a_key);
                    let mut added = base_row(name, &b_noun, Category::Added);
                    added.new_refno = Some(key_text(b_key));
                    added.noun_changed = true;
                    place(&mut added, &b, b_key);
                    outcome.rows.push(deleted);
                    outcome.rows.push(added);
                    continue;
                }
                let is_touched = a_key != b_key
                    || touched.as_ref().is_none_or(|touched| touched.contains(name));
                let mut row = base_row(name, &b_noun, Category::Unchanged);
                row.old_refno = Some(key_text(a_key));
                row.new_refno = Some(key_text(b_key));
                row.renumbered = a_key != b_key;
                place(&mut row, &b, b_key);
                if is_touched {
                    outcome.compared += 1;
                    let judgement = judge_pair(input, &a, &b, a_key, b_key);
                    row.category = judgement.category;
                    row.changes = judgement.log.changes;
                    row.changes_truncated = judgement.log.truncated;
                    row.moved_from = judgement.moved_from;
                    row.moved_from_unit = judgement.moved_from_unit;
                }
                outcome.rows.push(row);
            }
            (None, Some(b_key)) => {
                let noun = b.header(b_key).map(|h| h.noun.clone()).unwrap_or_default();
                let mut row = base_row(name, &noun, Category::Added);
                row.new_refno = Some(key_text(b_key));
                row.renamed_from = renamed_from.get(name).cloned();
                if row.renamed_from.is_some() {
                    row.old_refno = Some(key_text(b_key));
                }
                place(&mut row, &b, b_key);
                outcome.rows.push(row);
            }
            (Some(a_key), None) => {
                let noun = a.header(a_key).map(|h| h.noun.clone()).unwrap_or_default();
                let mut row = base_row(name, &noun, Category::Deleted);
                row.old_refno = Some(key_text(a_key));
                row.renamed_to = renamed_to.get(name).cloned();
                if row.renamed_to.is_some() {
                    row.new_refno = Some(key_text(a_key));
                }
                place(&mut row, &a, a_key);
                outcome.rows.push(row);
            }
            (None, None) => {}
        }
    }

    // 跳过的数量：目标一侧、范围内。
    for (key, header) in input.b.index.iter() {
        if !b.in_scope(*key, &scope) {
            continue;
        }
        let kind = input.rules.kind(header.name.as_deref());
        match kind {
            NameKind::Unnamed => outcome.skipped.unnamed += 1,
            NameKind::Auto => outcome.skipped.auto_named += 1,
            NameKind::Real => {}
        }
        if kind != NameKind::Real && is_delivery_unit_noun(&header.noun, input.unit_types) {
            outcome.skipped.unnamed_units += 1;
        }
    }

    outcome.units = summarize_units(&outcome.rows, &forced_units, input.unit_types);
    outcome
}

/// 按单元汇总（D18、P3、P14）：单元自己那一行是新增或删除就取它；否则属于它的行里有一行不是未修改
/// （或它下面有重名构件、有构件挪进挪出），单元就是修改。
pub fn summarize_units(
    rows: &[NameRow],
    forced: &BTreeSet<(String, String)>,
    unit_types: &[String],
) -> Vec<UnitSummary> {
    let mut by_unit: BTreeMap<(String, String), (RowCounts, bool)> = BTreeMap::new();
    for row in rows {
        if let Some(identity) = &row.unit_identity {
            let entry = by_unit.entry(identity.clone()).or_default();
            entry.0.bump(row.category);
            if row.category != Category::Unchanged {
                entry.1 = true;
            }
        }
        if let Some(identity) = &row.moved_from_unit {
            by_unit.entry(identity.clone()).or_default().1 = true;
        }
    }
    let mut out = Vec::new();
    for row in rows {
        if !is_delivery_unit_noun(&row.noun, unit_types) {
            continue;
        }
        let identity = (row.name.clone(), row.noun.clone());
        if row.unit_identity.as_ref() != Some(&identity) {
            continue;
        }
        let (counts, dirty) = by_unit.get(&identity).cloned().unwrap_or_default();
        let category = match row.category {
            Category::Added | Category::Deleted => row.category,
            _ if dirty || forced.contains(&identity) => Category::Modified,
            _ => Category::Unchanged,
        };
        out.push(UnitSummary {
            refno: row
                .new_refno
                .clone()
                .or_else(|| row.old_refno.clone())
                .unwrap_or_default(),
            noun: row.noun.clone(),
            name: row.name.clone(),
            category,
            old_refno: row.old_refno.clone(),
            new_refno: row.new_refno.clone(),
            renumbered: row.renumbered,
            never_published: row.never_published,
            renamed_from: row.renamed_from.clone(),
            renamed_to: row.renamed_to.clone(),
            baseline_sesno: None,
            baseline_source: None,
            baseline_problem: None,
            superseded_refno: None,
            changes: row
                .changes
                .iter()
                .take(MAX_UNIT_CHANGES)
                .map(|change| change.text.clone())
                .collect(),
            row_counts: counts,
        });
    }
    out
}

#[cfg(test)]
#[path = "name_diff_tests.rs"]
mod tests;
