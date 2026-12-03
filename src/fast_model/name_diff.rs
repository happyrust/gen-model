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
//! - 引用类属性换成目标的描述再比（D23、P8）：目标有真实名字用名称；没有就用最近的有名祖先的名称加往下
//!   逐级的「类型[同类序号]」；一直到库顶都没有有名祖先的退回参考号；别的库里的目标两侧都用它现在的名称。
//!   同库里被引用的对象改了名，引用方随之判修改（引用方经库文件自带的反向引用表找）；这一步做不完
//!   （表用不了、点查失败、要查的元素超过上限）时不再只比动过的，范围里每个名称都比内容。
//! - 单元自己那一行另带从单元往上各级的 `POS`、`ORI`，逐级比、不用容差（D21 前一半）。
//! - 有名构件挪到了另一个有名祖先或另一个单元下面判修改；上级只是改名不算。
//!
//! 结果按需算、不落库（ADR-081 同一条纪律）。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::data_interface::datacenter_read_set::{
    DatacenterReadAccess, datacenter_read_set_file, name_diff_pure_metadata_names,
};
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

/// 库自带的元数据元素的类型。E3D 每次存盘都会改写它名下的内容（`/*METABLOB HASH` 的 `DBMDAT` 里是整库的校验块），
/// 它不是模型里的构件：有名字，但不出行、不进计数；在上级（WORL）的成员表里照常占一个位置。
/// 真机实测（2026-11-27，8000 与 7998 库）：不排除的话任意两个会话之间都会多出一行 `modified`。
pub const DB_METADATA_NOUNS: [&str; 1] = ["DBMETA"];

pub fn is_db_metadata_noun(noun: &str) -> bool {
    DB_METADATA_NOUNS
        .iter()
        .any(|known| noun.trim().eq_ignore_ascii_case(known))
}

/// 摘要里一个值最多带多少个字符。属性值可以很长（实测一个 `DBMVAL` 近两万个字符），整段放进应答没有人看，
/// 还把一页撑到几十 KB；超出的截断并注明总长。
pub const MAX_CHANGE_VALUE_CHARS: usize = 160;
/// 两个长值开头相同时，从第一处不同之前留这么多个字符的上文开始截。
const CHANGE_VALUE_LEAD_CHARS: usize = 24;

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

/// 按需读内容：成员表（原序）、存着的属性、同库里谁引用了它。
pub trait ContentSource {
    fn members(&self, key: Key) -> Result<Vec<Key>, String>;
    fn attributes(&self, key: Key) -> Result<Vec<(String, AttrValue)>, String>;
    /// 同一个库里经引用类属性指着 `key` 的元素（这一侧的会话上）。
    fn referrers(&self, _key: Key) -> Result<Vec<Key>, String> {
        Ok(Vec::new())
    }
    /// 这一侧能不能找引用方。不能（反向引用表没挂上）时对比不再只比动过的，范围里每个名称都比内容。
    fn referrers_available(&self) -> bool {
        true
    }
    /// 这一侧的反向引用索引是否覆盖指定引用属性（自定义 UDA 引用可能没有反向表）。
    fn has_reverse_table_for(&self, _ref_attr: &str) -> bool {
        self.referrers_available()
    }
}

/// 别的库里的引用目标现在叫什么、是什么类型：两侧用同一份，所以目标只是换了参考号、名称与类型没变时两侧相同。
pub trait ForeignNames {
    fn current_name(&self, key: Key) -> Option<String>;
    fn current_noun(&self, _key: Key) -> Option<String> {
        None
    }
}

/// 不认别的库：外库目标一律退回参考号（偏保守）。
pub struct NoForeignNames;

impl ForeignNames for NoForeignNames {
    fn current_name(&self, _key: Key) -> Option<String> {
        None
    }
}

/// 一侧：元素头 + 内容。
pub struct Side<'a> {
    pub index: &'a SideIndex,
    pub source: &'a dyn ContentSource,
}

/// 提资读取清单的来源登记（回显在 `/api/v1/name-diff` 的 `rules.read_manifest`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadManifestRef {
    pub repo: String,
    pub commit: String,
    pub path: String,
}

/// 清单声明的「从上级读」规则：某级上级身上的 `attr` 变了，下面的单元判修改。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AncestorReadRule {
    pub ancestor_noun: String,
    pub attr: String,
}

/// 清单声明的「经引用读」规则：经 `ref_attr`（及其可选目标祖先 `target_ancestor_noun`）
/// 读到的 `target_attr` 变了，引用方判修改。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViaRefReadRule {
    pub ref_attr: String,
    pub source_nouns: Vec<String>,
    pub target_ancestor_noun: Option<String>,
    pub target_attr: String,
}

fn normalize_manifest_attr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with(':') {
        trimmed.to_string()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

/// 哪些属性算纯元数据（不参与比较）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PureMetadata {
    /// 回显给调用方：`stamps_only` 或 `manifest`。
    pub mode: &'static str,
    /// 除两个戳之外，判定为纯元数据的属性名（大写）。
    pub names: BTreeSet<String>,
    #[serde(skip)]
    pub read_manifest: Option<ReadManifestRef>,
    #[serde(skip)]
    pub ancestor_reads: Vec<AncestorReadRule>,
    #[serde(skip)]
    pub via_ref_reads: Vec<ViaRefReadRule>,
}

impl Default for PureMetadata {
    fn default() -> Self {
        Self {
            mode: "stamps_only",
            names: BTreeSet::new(),
            read_manifest: None,
            ancestor_reads: Vec::new(),
            via_ref_reads: Vec::new(),
        }
    }
}

impl PureMetadata {
    /// 接入 #135 / #136 提资读取清单：三票（DCHC=0、生成器不读、提资不读）判纯元数据，
    /// 并把清单声明的「从上级读」「经引用读」纳入比较。
    pub fn manifest() -> Self {
        let file = datacenter_read_set_file();
        let nouns_by_attr: HashMap<String, Vec<String>> = file
            .entries
            .iter()
            .map(|entry| {
                (
                    normalize_manifest_attr(&entry.attribute),
                    entry
                        .nouns
                        .iter()
                        .map(|n| n.trim().to_ascii_uppercase())
                        .collect(),
                )
            })
            .collect();
        let mut ancestor_rules = BTreeSet::new();
        let mut via_ref_rules = BTreeSet::new();
        for entry in &file.entries {
            let attr_norm = normalize_manifest_attr(&entry.attribute);
            for access in &entry.access {
                match access {
                    DatacenterReadAccess::Direct => {}
                    DatacenterReadAccess::FromAncestor { ancestor_noun } => {
                        let noun = ancestor_noun.trim().to_ascii_uppercase();
                        // POS/ORI 已由 `placements` 覆盖；BRAN 自身是交付单元根。
                        if noun != "BRAN" && attr_norm != "POS" && attr_norm != "ORI" {
                            ancestor_rules.insert(AncestorReadRule {
                                ancestor_noun: noun,
                                attr: attr_norm.clone(),
                            });
                        }
                    }
                    DatacenterReadAccess::ViaRef { ref_attr } => {
                        let ref_norm = normalize_manifest_attr(ref_attr);
                        // 标准引用属性的 NAME 在缩小候选时靠反向表跟踪，已在 D23 `describe_target` 比较；
                        // 自定义 UDA 引用（如 :NphsAsr）无反向表，需保留 NAME 规则供候选回退判定。
                        if attr_norm != "NAME" || ref_norm.starts_with(':') {
                            let source_nouns = nouns_by_attr
                                .get(&ref_norm)
                                .cloned()
                                .unwrap_or_default();
                            via_ref_rules.insert(ViaRefReadRule {
                                ref_attr: ref_norm,
                                source_nouns,
                                target_ancestor_noun: None,
                                target_attr: attr_norm.clone(),
                            });
                        }
                    }
                    DatacenterReadAccess::ViaRefAncestor {
                        ref_attr,
                        ancestor_noun,
                    } => {
                        let ref_norm = normalize_manifest_attr(ref_attr);
                        let source_nouns = nouns_by_attr
                            .get(&ref_norm)
                            .cloned()
                            .unwrap_or_default();
                        via_ref_rules.insert(ViaRefReadRule {
                            ref_attr: ref_norm,
                            source_nouns,
                            target_ancestor_noun: Some(ancestor_noun.trim().to_ascii_uppercase()),
                            target_attr: attr_norm.clone(),
                        });
                    }
                }
            }
        }
        Self {
            mode: "manifest",
            names: name_diff_pure_metadata_names(),
            read_manifest: Some(ReadManifestRef {
                repo: file.source_repo.clone(),
                commit: file.source_commit.clone(),
                path: file.source_path.clone(),
            }),
            ancestor_reads: ancestor_rules.into_iter().collect(),
            via_ref_reads: via_ref_rules.into_iter().collect(),
        }
    }

    pub fn is_pure(&self, attribute: &str) -> bool {
        let trimmed = attribute.trim();
        if trimmed.starts_with(':') {
            return false;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper == "NAME" || upper == "DESC" {
            return false;
        }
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
    pub foreign: &'a dyn ForeignNames,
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub noun: String,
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
    ref_nouns: Vec<String>,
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

/// 上级的一级：类型、名称（给人看）、位置与方向原文。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Level {
    noun: String,
    label: String,
    placement: Placement,
}

/// 决定世界位置的两项（e3d-model `PLACEMENT_ATTRIBUTES`），按属性原文比。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Placement {
    pos: Option<String>,
    ori: Option<String>,
}

fn placement_of(attributes: Vec<(String, AttrValue)>) -> Placement {
    let mut placement = Placement::default();
    for (name, value) in attributes {
        let AttrValue::Text(text) = value else {
            continue;
        };
        match name.trim().to_ascii_uppercase().as_str() {
            "POS" => placement.pos = Some(text),
            "ORI" => placement.ori = Some(text),
            _ => {}
        }
    }
    placement
}

struct Reader<'a, 'b> {
    dbnum: u32,
    side: &'a Side<'b>,
    unit_types: &'a [String],
    rules: &'a NameRules,
    metadata: &'a PureMetadata,
    foreign: &'a dyn ForeignNames,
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
                    ref_nouns: Vec::new(),
                    is_ref: false,
                },
                AttrValue::Refs(targets) => CanonValue {
                    text: targets
                        .iter()
                        .map(|target| self.describe_target(*target))
                        .collect::<Vec<_>>()
                        .join(" "),
                    ref_nouns: targets
                        .iter()
                        .map(|target| self.target_noun(*target))
                        .collect(),
                    is_ref: true,
                },
            };
            out.insert(upper, canon);
        }
        Ok(out)
    }

    fn target_noun(&self, target: Key) -> String {
        if is_null_key(target) {
            return String::new();
        }
        if dbno_of(target) != self.dbnum {
            return self.foreign.current_noun(target).unwrap_or_default();
        }
        let index = self.side.index;
        let Some(target_header) = index.header(target) else {
            return String::new();
        };
        if self.rules.real_name(target_header.name.as_deref()).is_some() {
            return target_header.noun.clone();
        }
        for at in index.chain(target).into_iter().skip(1) {
            if let Some(anc) = index.header(at)
                && self.rules.real_name(anc.name.as_deref()).is_some()
            {
                return format!("{}@{}", target_header.noun, anc.noun);
            }
        }
        target_header.noun.clone()
    }

    /// 引用目标的描述（D23、P8）。
    fn describe_target(&self, target: Key) -> String {
        if is_null_key(target) {
            return "<空引用>".to_string();
        }
        if dbno_of(target) != self.dbnum {
            return match self.foreign.current_name(target) {
                Some(name) => name,
                None => format!("外库 {}", key_text(target)),
            };
        }
        let index = self.side.index;
        if index.header(target).is_none() {
            return "<目标不存在>".to_string();
        }
        let mut steps = Vec::new();
        for at in index.chain(target) {
            let header = index.header(at).expect("chain stays inside the index");
            if let Some(name) = self.rules.real_name(header.name.as_deref()) {
                steps.reverse();
                return std::iter::once(name).chain(steps).collect::<Vec<_>>().join("/");
            }
            let Some(owner) = header.owner else {
                break;
            };
            let ordinal = self
                .side
                .source
                .members(owner)
                .ok()
                .and_then(|members| {
                    members
                        .iter()
                        .filter(|member| {
                            index
                                .header(**member)
                                .is_some_and(|other| other.noun == header.noun)
                        })
                        .position(|member| *member == at)
                })
                .map(|position| (position + 1).to_string())
                .unwrap_or_else(|| "?".to_string());
            steps.push(format!("{}[{ordinal}]", header.noun));
        }
        key_text(target)
    }

    /// 从 `key` 的属主往上各级的位置与方向（D21），自下而上。
    fn placements(&self, key: Key) -> Result<Vec<Level>, String> {
        let index = self.side.index;
        let mut out = Vec::new();
        for at in index.chain(key).into_iter().skip(1) {
            let header = index.header(at).expect("chain stays inside the index");
            out.push(Level {
                noun: header.noun.clone(),
                label: self
                    .rules
                    .real_name(header.name.as_deref())
                    .unwrap_or_else(|| "无名".to_string()),
                placement: placement_of(self.side.source.attributes(at)?),
            });
        }
        Ok(out)
    }

    fn attributes_cached<'s>(
        &self,
        key: Key,
        cache: &'s mut HashMap<Key, Vec<(String, AttrValue)>>,
    ) -> Result<&'s [(String, AttrValue)], String> {
        if !cache.contains_key(&key) {
            let loaded = self.side.source.attributes(key)?;
            cache.insert(key, loaded);
        }
        Ok(cache.get(&key).map(Vec::as_slice).unwrap_or(&[]))
    }

    fn read_single_attr_cached(
        &self,
        key: Key,
        attr_name: &str,
        cache: &mut HashMap<Key, Vec<(String, AttrValue)>>,
    ) -> Result<Option<String>, String> {
        let header = self
            .side
            .index
            .header(key)
            .ok_or_else(|| format!("{} 不在名称表里", key_text(key)))?;
        if attr_name.eq_ignore_ascii_case("NAME") {
            return Ok(header
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string));
        }
        if attr_name.eq_ignore_ascii_case("TYPE") {
            return Ok(Some(header.noun.clone()));
        }
        let attrs = self.attributes_cached(key, cache)?;
        for (name, value) in attrs {
            if name.trim().eq_ignore_ascii_case(attr_name) {
                let text = match value {
                    AttrValue::Text(text) => text.clone(),
                    AttrValue::Refs(targets) => targets
                        .iter()
                        .map(|target| self.describe_target(*target))
                        .collect::<Vec<_>>()
                        .join(" "),
                };
                return Ok(Some(text));
            }
        }
        Ok(None)
    }

    /// 单元往上各级匹配 `ancestor_reads` 清单规则的属性快照。
    fn ancestor_reads(&self, key: Key) -> Result<Vec<(usize, String, String, String, Option<String>)>, String> {
        if self.metadata.ancestor_reads.is_empty() {
            return Ok(Vec::new());
        }
        let index = self.side.index;
        let mut cache = HashMap::new();
        let mut out = Vec::new();
        for (depth, at) in index.chain(key).into_iter().skip(1).enumerate() {
            let level = depth + 1;
            let header = index.header(at).expect("chain stays inside the index");
            let label = self
                .rules
                .real_name(header.name.as_deref())
                .unwrap_or_else(|| "无名".to_string());
            let mut seen_attrs = BTreeSet::new();
            for rule in &self.metadata.ancestor_reads {
                let matched = header.noun.eq_ignore_ascii_case(&rule.ancestor_noun)
                    || (rule.ancestor_noun == "OWNER" && level == 1);
                if matched && seen_attrs.insert(rule.attr.clone()) {
                    let value = self.read_single_attr_cached(at, &rule.attr, &mut cache)?;
                    out.push((
                        level,
                        header.noun.clone(),
                        label.clone(),
                        rule.attr.clone(),
                        value,
                    ));
                }
            }
        }
        Ok(out)
    }

    /// 构件及其名下无名成员经 `via_ref_reads` 规则读到的同库引用目标（及目标祖先、HREF 多跳）属性。
    fn via_ref_reads(&self, key: Key) -> Result<ViaRefMap, String> {
        let mut out = BTreeMap::new();
        if self.metadata.via_ref_reads.is_empty() {
            return Ok(out);
        }
        let mut cache = HashMap::new();
        self.collect_via_ref_reads(key, "", 0, &mut cache, &mut out)?;
        Ok(out)
    }

    fn record_via_ref_rules(
        &self,
        path: &str,
        idx: usize,
        hop: usize,
        cur: Key,
        cur_label: &str,
        rules: &[&ViaRefReadRule],
        cache: &mut HashMap<Key, Vec<(String, AttrValue)>>,
        out: &mut ViaRefMap,
    ) -> Result<(), String> {
        for rule in rules {
            if hop > 0 && rule.target_ancestor_noun.is_none() {
                continue;
            }
            if rule.target_ancestor_noun.is_none() && rule.target_attr.eq_ignore_ascii_case("NAME") {
                continue;
            }
            match &rule.target_ancestor_noun {
                None => {
                    let val = self.read_single_attr_cached(cur, &rule.target_attr, cache)?;
                    out.insert(
                        (
                            path.to_string(),
                            rule.ref_attr.clone(),
                            idx,
                            hop,
                            String::new(),
                            rule.target_attr.clone(),
                        ),
                        (cur_label.to_string(), val),
                    );
                }
                Some(anc_noun) => {
                    let anc = self.side.index.chain(cur).into_iter().find(|at| {
                        self.side
                            .index
                            .header(*at)
                            .is_some_and(|hdr| hdr.noun.eq_ignore_ascii_case(anc_noun))
                    });
                    let entry = match anc {
                        Some(anc_key) => {
                            let anc_label = self.describe_target(anc_key);
                            let val = self.read_single_attr_cached(anc_key, &rule.target_attr, cache)?;
                            (anc_label, val)
                        }
                        None => (cur_label.to_string(), None),
                    };
                    out.insert(
                        (
                            path.to_string(),
                            rule.ref_attr.clone(),
                            idx,
                            hop,
                            anc_noun.clone(),
                            rule.target_attr.clone(),
                        ),
                        entry,
                    );
                }
            }
        }
        Ok(())
    }

    fn record_href_valves(
        &self,
        path: &str,
        idx: usize,
        hop: usize,
        cur: Key,
        cur_label: &str,
        out: &mut ViaRefMap,
    ) -> Result<(), String> {
        if !self
            .side
            .index
            .header(cur)
            .is_some_and(|hdr| hdr.noun.eq_ignore_ascii_case("BRAN"))
        {
            return Ok(());
        }
        let mut valves = Vec::new();
        for member in self.side.source.members(cur)? {
            if self
                .side
                .index
                .header(member)
                .is_some_and(|hdr| hdr.noun.eq_ignore_ascii_case("VALV"))
            {
                valves.push(self.describe_target(member));
            }
        }
        if !valves.is_empty() {
            valves.sort();
            out.insert(
                (
                    path.to_string(),
                    "HREF".to_string(),
                    idx,
                    hop,
                    String::new(),
                    "VALV.NAME".to_string(),
                ),
                (cur_label.to_string(), Some(valves.join(", "))),
            );
        }
        Ok(())
    }

    fn next_href_target(
        &self,
        cur: Key,
        cache: &mut HashMap<Key, Vec<(String, AttrValue)>>,
    ) -> Result<Option<Key>, String> {
        for (name, value) in self.attributes_cached(cur, cache)? {
            if !name.trim().eq_ignore_ascii_case("HREF") {
                continue;
            }
            if let AttrValue::Refs(targets) = value {
                return Ok(targets.iter().copied().find(|t| {
                    !is_null_key(*t)
                        && dbno_of(*t) == self.dbnum
                        && self.side.index.header(*t).is_some()
                }));
            }
        }
        Ok(None)
    }

    fn collect_via_ref_reads(
        &self,
        key: Key,
        path: &str,
        depth: usize,
        cache: &mut HashMap<Key, Vec<(String, AttrValue)>>,
        out: &mut ViaRefMap,
    ) -> Result<(), String> {
        if depth > MAX_OWNER_DEPTH {
            return Err(format!("{} 下成员嵌套超过 {MAX_OWNER_DEPTH} 层", key_text(key)));
        }
        let own_attrs = self.attributes_cached(key, cache)?.to_vec();
        for (name, value) in own_attrs {
            let AttrValue::Refs(targets) = value else {
                continue;
            };
            let ref_trimmed = name.trim();
            let ref_key = normalize_manifest_attr(ref_trimmed);
            let rules: Vec<&ViaRefReadRule> = self
                .metadata
                .via_ref_reads
                .iter()
                .filter(|rule| rule.ref_attr.eq_ignore_ascii_case(ref_trimmed))
                .collect();
            if rules.is_empty() {
                continue;
            }
            for (idx, target) in targets.into_iter().enumerate() {
                if is_null_key(target)
                    || dbno_of(target) != self.dbnum
                    || self.side.index.header(target).is_none()
                {
                    continue;
                }
                if ref_key == "HREF" {
                    let mut cur = target;
                    let mut visited = BTreeSet::from([key, target]);
                    for hop in 0..MAX_HREF_HOPS {
                        let cur_label = self.describe_target(cur);
                        if hop > 0 {
                            out.insert(
                                (
                                    path.to_string(),
                                    "HREF".to_string(),
                                    idx,
                                    hop,
                                    String::new(),
                                    "NAME".to_string(),
                                ),
                                (cur_label.clone(), Some(cur_label.clone())),
                            );
                        }
                        self.record_via_ref_rules(
                            path, idx, hop, cur, &cur_label, &rules, cache, out,
                        )?;
                        self.record_href_valves(path, idx, hop, cur, &cur_label, out)?;
                        match self.next_href_target(cur, cache)? {
                            Some(next_target) if visited.insert(next_target) => {
                                cur = next_target;
                            }
                            _ => break,
                        }
                    }
                } else {
                    let target_label = self.describe_target(target);
                    self.record_via_ref_rules(
                        path, idx, 0, target, &target_label, &rules, cache, out,
                    )?;
                }
            }
        }
        for (idx, member) in self.side.source.members(key)?.into_iter().enumerate() {
            let Some(header) = self.side.index.header(member) else {
                return Err(format!("{} 不在名称表里", key_text(member)));
            };
            if self.rules.real_name(header.name.as_deref()).is_some()
                || is_delivery_unit_noun(&header.noun, self.unit_types)
            {
                continue;
            }
            let child_path = if path.is_empty() {
                format!("{}", idx + 1)
            } else {
                format!("{path}.{}", idx + 1)
            };
            self.collect_via_ref_reads(member, &child_path, depth + 1, cache, out)?;
        }
        Ok(())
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

/// 一对新旧值在摘要里的写法：都不超过 [`MAX_CHANGE_VALUE_CHARS`] 就原样；否则各截一段并注明总长。
/// 两个值开头相同的，从第一处不同的地方附近截，看得出差在哪。
fn clip_pair(old: Option<&str>, new: Option<&str>) -> (Option<String>, Option<String>) {
    let longest = old
        .into_iter()
        .chain(new)
        .map(|text| text.chars().count())
        .max()
        .unwrap_or(0);
    if longest <= MAX_CHANGE_VALUE_CHARS {
        return (old.map(str::to_string), new.map(str::to_string));
    }
    let common = match (old, new) {
        (Some(old), Some(new)) => old
            .chars()
            .zip(new.chars())
            .take_while(|(before, after)| before == after)
            .count(),
        _ => 0,
    };
    let start = common.saturating_sub(CHANGE_VALUE_LEAD_CHARS);
    let clip = |text: &str| {
        let total = text.chars().count();
        if start == 0 && total <= MAX_CHANGE_VALUE_CHARS {
            return text.to_string();
        }
        let body: String = text.chars().skip(start).take(MAX_CHANGE_VALUE_CHARS).collect();
        let head = if start > 0 { "…" } else { "" };
        let tail = if start + MAX_CHANGE_VALUE_CHARS < total { "…" } else { "" };
        format!("{head}{body}{tail}（共 {total} 个字符）")
    };
    (old.map(clip), new.map(clip))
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
        let same_ref_text = is_ref && old.map(|v| v.text.as_str()) == new.map(|v| v.text.as_str());
        let with_nouns = |v: &CanonValue| -> String {
            let nouns: Vec<&str> = v
                .ref_nouns
                .iter()
                .map(String::as_str)
                .filter(|noun| !noun.is_empty())
                .collect();
            if nouns.is_empty() {
                v.text.clone()
            } else {
                format!("{} ({})", v.text, nouns.join(", "))
            }
        };
        let (from, to) = if same_ref_text {
            let old_text = old.map(with_nouns);
            let new_text = new.map(with_nouns);
            clip_pair(old_text.as_deref(), new_text.as_deref())
        } else {
            clip_pair(
                old.map(|value| value.text.as_str()),
                new.map(|value| value.text.as_str()),
            )
        };
        let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "（无）".to_string());
        let text = if is_ref {
            format!("{prefix}{name} 的引用从 {} 换成 {}", shown(&from), shown(&to))
        } else {
            format!("{prefix}{name} 从 {} 改成 {}", shown(&from), shown(&to))
        };
        log.push(Change {
            kind: if is_ref { ChangeKind::Ref } else { ChangeKind::Attr },
            attr: Some(name.clone()),
            member_index,
            from,
            to,
            text,
        });
    }
}

/// 单元往上各级的位置逐级比（V5：逐级比 `POS`、`ORI`，不折成世界矩阵、不用容差；上级之间互相抵消的移动
/// 也判修改，偏保守）。
fn diff_levels(before: &[Level], after: &[Level], log: &mut ChangeLog) {
    if before.len() != after.len() {
        log.push(Change {
            kind: ChangeKind::ParentMoved,
            attr: None,
            member_index: None,
            from: Some(before.len().to_string()),
            to: Some(after.len().to_string()),
            text: format!("上级从 {} 级变成 {} 级", before.len(), after.len()),
        });
    }
    for (depth, (old, new)) in before.iter().zip(after).enumerate() {
        for (attr, from, to) in [
            ("POS", &old.placement.pos, &new.placement.pos),
            ("ORI", &old.placement.ori, &new.placement.ori),
        ] {
            if from == to {
                continue;
            }
            let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "（无）".to_string());
            log.push(Change {
                kind: ChangeKind::ParentMoved,
                attr: Some(attr.to_string()),
                member_index: None,
                from: from.clone(),
                to: to.clone(),
                text: format!(
                    "上级第 {} 级 {} {} 的 {attr} 从 {} 改成 {}",
                    depth + 1,
                    new.noun,
                    new.label,
                    shown(from),
                    shown(to)
                ),
            });
        }
    }
}

fn diff_ancestor_reads(
    before: &[(usize, String, String, String, Option<String>)],
    after: &[(usize, String, String, String, Option<String>)],
    log: &mut ChangeLog,
) {
    let before_map: BTreeMap<(usize, &str), (&str, &str, &Option<String>)> = before
        .iter()
        .map(|(depth, noun, label, attr, val)| {
            ((*depth, attr.as_str()), (noun.as_str(), label.as_str(), val))
        })
        .collect();
    let after_map: BTreeMap<(usize, &str), (&str, &str, &Option<String>)> = after
        .iter()
        .map(|(depth, noun, label, attr, val)| {
            ((*depth, attr.as_str()), (noun.as_str(), label.as_str(), val))
        })
        .collect();
    let keys: BTreeSet<(usize, &str)> = before_map
        .keys()
        .chain(after_map.keys())
        .copied()
        .collect();
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "（无）".to_string());
    for (depth, attr) in keys {
        let old = before_map.get(&(depth, attr));
        let new = after_map.get(&(depth, attr));
        let old_val = old.and_then(|(_, _, val)| val.as_deref());
        let new_val = new.and_then(|(_, _, val)| val.as_deref());
        if old_val == new_val {
            continue;
        }
        let (noun, label) = new
            .or(old)
            .map(|(noun, label, _)| (*noun, *label))
            .unwrap_or(("?", "无名"));
        let (from, to) = clip_pair(old_val, new_val);
        log.push(Change {
            kind: ChangeKind::Attr,
            attr: Some(attr.to_string()),
            member_index: None,
            from: from.clone(),
            to: to.clone(),
            text: format!(
                "上级第 {depth} 级 {noun} {label} 的 {attr} 从 {} 改成 {}",
                shown(&from),
                shown(&to)
            ),
        });
    }
}

const MAX_HREF_HOPS: usize = 5;
const MAX_REFERRER_HOPS: usize = 5;
type ViaRefKey = (String, String, usize, usize, String, String);
type ViaRefMap = BTreeMap<ViaRefKey, (String, Option<String>)>;

fn diff_via_ref_reads(
    before: &ViaRefMap,
    after: &ViaRefMap,
    log: &mut ChangeLog,
) {
    let keys: BTreeSet<&ViaRefKey> = before.keys().chain(after.keys()).collect();
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "（无）".to_string());
    for key in keys {
        let old = before.get(key);
        let new = after.get(key);
        let old_val = old.and_then(|(_, val)| val.as_deref());
        let new_val = new.and_then(|(_, val)| val.as_deref());
        if old_val == new_val {
            continue;
        }
        let (path, ref_attr, _, hop, anc_noun, target_attr) = key;
        let label = new
            .or(old)
            .map(|(label, _)| label.as_str())
            .unwrap_or("?");
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("成员[{path}] ")
        };
        let hop_note = if *hop == 0 {
            String::new()
        } else {
            format!("（第 {} 跳）", hop + 1)
        };
        let anc_note = if anc_noun.is_empty() {
            String::new()
        } else {
            format!("的上级 {anc_noun}")
        };
        let (from, to) = clip_pair(old_val, new_val);
        log.push(Change {
            kind: ChangeKind::Ref,
            attr: Some(ref_attr.clone()),
            member_index: None,
            from: from.clone(),
            to: to.clone(),
            text: format!(
                "{prefix}经 {ref_attr}{hop_note} 引用的 {label}{anc_note} 的 {target_attr} 从 {} 改成 {}",
                shown(&from),
                shown(&to)
            ),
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

/// 一侧的名称表：真实名字 → 键（重名保留多值）。库自带的元数据元素（[`DB_METADATA_NOUNS`]）不进表：不配对、不出行。
type NodeKey = (String, String);

struct NameTable {
    by_key: BTreeMap<NodeKey, Vec<Key>>,
}

impl NameTable {
    fn build(index: &SideIndex, rules: &NameRules) -> Self {
        let mut by_key: BTreeMap<NodeKey, Vec<Key>> = BTreeMap::new();
        for (key, header) in index.iter() {
            if is_db_metadata_noun(&header.noun) {
                continue;
            }
            if let Some(name) = rules.real_name(header.name.as_deref()) {
                by_key.entry((name, header.noun.clone())).or_default().push(*key);
            }
        }
        for keys in by_key.values_mut() {
            keys.sort_unstable();
        }
        Self { by_key }
    }

    fn unique(&self, name: &str, noun: &str) -> Option<Key> {
        match self
            .by_key
            .get(&(name.to_string(), noun.to_string()))
            .map(Vec::as_slice)
        {
            Some([only]) => Some(*only),
            _ => None,
        }
    }

    fn contains(&self, name: &str, noun: &str) -> bool {
        self.by_key.contains_key(&(name.to_string(), noun.to_string()))
    }

    fn nouns_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.by_key
            .range((name.to_string(), String::new())..)
            .take_while(move |((n, _), _)| n == name)
            .map(|((_, noun), _)| noun.as_str())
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

    fn real_key_of(&self, key: Key) -> Option<NodeKey> {
        self.header(key).and_then(|header| {
            self.rules
                .real_name(header.name.as_deref())
                .map(|name| (name, header.noun.clone()))
        })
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
    fn roll_up(&self, key: Key) -> Option<NodeKey> {
        for at in self.side.index.chain(key) {
            if let Some(identity) = self.real_key_of(at) {
                return Some(identity);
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

/// 一次对比最多为多少个元素找引用方；超过就不找了，范围里每个名称都比内容。
const MAX_REFERRER_LOOKUPS: usize = 20_000;

/// 两侧都有的元素，位置或方向变没变；读不出算变了。
fn placement_changed(a: &SideCtx, b: &SideCtx, key: Key) -> bool {
    match (a.side.source.attributes(key), b.side.source.attributes(key)) {
        (Ok(before), Ok(after)) => placement_of(before) != placement_of(after),
        _ => true,
    }
}

/// 两侧都有的上级元素，是否改动了清单声明「从上级读」的属性（含上级改名）；读不出算变了。
fn ancestor_attrs_changed(
    input: &DiffInput,
    a: &SideCtx,
    b: &SideCtx,
    key: Key,
    rules: &[AncestorReadRule],
) -> bool {
    if rules.is_empty() {
        return false;
    }
    let (Some(old_hdr), Some(new_hdr)) = (a.header(key), b.header(key)) else {
        return true;
    };
    let mut watched = BTreeSet::new();
    for rule in rules {
        if rule.ancestor_noun == "OWNER"
            || old_hdr.noun.eq_ignore_ascii_case(&rule.ancestor_noun)
            || new_hdr.noun.eq_ignore_ascii_case(&rule.ancestor_noun)
        {
            watched.insert(rule.attr.as_str());
        }
    }
    if watched.is_empty() {
        return false;
    }
    if watched.contains("NAME") {
        let old_name = old_hdr.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let new_name = new_hdr.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if old_name != new_name {
            return true;
        }
    }
    let needs_attrs = watched.iter().any(|attr| *attr != "NAME");
    if !needs_attrs {
        return false;
    }
    let (Ok(before), Ok(after)) = (a.side.source.attributes(key), b.side.source.attributes(key)) else {
        return true;
    };
    let extract =
        |attrs: Vec<(String, AttrValue)>, ctx: &SideCtx| -> BTreeMap<String, (String, Vec<String>)> {
            let r = reader(input, ctx);
            let mut out = BTreeMap::new();
            for (name, val) in attrs {
                let trimmed = name.trim();
                let matched = watched.iter().find(|w| trimmed.eq_ignore_ascii_case(w));
                let Some(&canonical) = matched else {
                    continue;
                };
                let entry = match val {
                    AttrValue::Text(text) => (text, Vec::new()),
                    AttrValue::Refs(targets) => (
                        targets
                            .iter()
                            .map(|target| r.describe_target(*target))
                            .collect::<Vec<_>>()
                            .join(" "),
                        targets
                            .iter()
                            .map(|target| r.target_noun(*target))
                            .collect(),
                    ),
                };
                out.insert(canonical.to_string(), entry);
            }
            out
        };
    extract(before, a) != extract(after, b)
}

fn ancestor_attr_value_on_side(
    input: &DiffInput,
    ctx: &SideCtx,
    key: Key,
    ancestor_noun: &str,
    attr_name: &str,
) -> Result<Option<String>, String> {
    let anc = ctx.side.index.chain(key).into_iter().find(|at| {
        ctx.header(*at)
            .is_some_and(|hdr| hdr.noun.eq_ignore_ascii_case(ancestor_noun))
    });
    let Some(anc_key) = anc else {
        return Ok(None);
    };
    let mut cache = HashMap::new();
    reader(input, ctx).read_single_attr_cached(anc_key, attr_name, &mut cache)
}

fn candidate_may_affect_unindexed_uda_rule(
    input: &DiffInput,
    a: &SideCtx,
    b: &SideCtx,
    candidates: &[Key],
    rule: &ViaRefReadRule,
) -> bool {
    if !rule.source_nouns.is_empty() {
        let has_source = [a, b].into_iter().any(|ctx| {
            ctx.side.index.iter().any(|(_, hdr)| {
                rule.source_nouns
                    .iter()
                    .any(|noun| hdr.noun.eq_ignore_ascii_case(noun))
            })
        });
        if !has_source {
            return false;
        }
    }
    for candidate in candidates {
        let old = a.header(*candidate);
        let new = b.header(*candidate);
        match &rule.target_ancestor_noun {
            Some(anc_noun) => {
                if old.is_some() && new.is_some() {
                    let anc_rule = AncestorReadRule {
                        ancestor_noun: anc_noun.clone(),
                        attr: rule.target_attr.clone(),
                    };
                    if ancestor_attrs_changed(input, a, b, *candidate, &[anc_rule]) {
                        return true;
                    }
                }
                let owner_or_presence_changed = match (old, new) {
                    (Some(o), Some(n)) => o.owner != n.owner,
                    (None, None) => false,
                    _ => true,
                };
                if owner_or_presence_changed {
                    let before_val = ancestor_attr_value_on_side(
                        input,
                        a,
                        *candidate,
                        anc_noun,
                        &rule.target_attr,
                    );
                    let after_val = ancestor_attr_value_on_side(
                        input,
                        b,
                        *candidate,
                        anc_noun,
                        &rule.target_attr,
                    );
                    match (before_val, after_val) {
                        (Ok(bv), Ok(av)) if bv != av => return true,
                        (Err(_), _) | (_, Err(_)) => return true,
                        _ => {}
                    }
                }
            }
            None if rule.target_attr.eq_ignore_ascii_case("NAME") => {
                let target_desc_changed = match (old, new) {
                    (Some(o), Some(n)) => o.name != n.name || o.noun != n.noun || o.owner != n.owner,
                    (None, None) => false,
                    _ => true,
                };
                if target_desc_changed {
                    return true;
                }
            }
            None => {
                let single_rule = AncestorReadRule {
                    ancestor_noun: "OWNER".to_string(),
                    attr: rule.target_attr.clone(),
                };
                if ancestor_attrs_changed(input, a, b, *candidate, &[single_rule]) {
                    return true;
                }
            }
        }
    }
    false
}

/// 引用方的内容里有目标的描述（名称、祖先名称、同类序号）以及经引用读取的属性；目标那边一变，
/// 引用方自己的记录没动也要比（支持到多跳 `via_ref` 与目标祖先/子 VALV 读取）。
///
/// 这一步做不完（某一侧找不了引用方、自定义 UDA 引用缺反向表且命中相关属性变化、点查失败、
/// 或要查的元素超过 `cap`）回 `false`：调用方改成范围里每个名称都比内容。
fn touch_referrers(
    input: &DiffInput,
    a: &SideCtx,
    b: &SideCtx,
    candidates: &[Key],
    cap: usize,
    touched: &mut BTreeSet<NodeKey>,
    warnings: &mut Vec<String>,
) -> bool {
    if !(a.side.source.referrers_available() && b.side.source.referrers_available()) {
        warnings.push("有一侧找不了引用方（反向引用表没挂上）：这一次范围里每个名称都逐个比内容".to_string());
        return false;
    }
    for rule in &input.metadata.via_ref_reads {
        if rule.ref_attr.starts_with(':')
            && (!a.side.source.has_reverse_table_for(&rule.ref_attr)
                || !b.side.source.has_reverse_table_for(&rule.ref_attr))
            && candidate_may_affect_unindexed_uda_rule(input, a, b, candidates, rule)
        {
            warnings.push(format!(
                "反向引用表未覆盖自定义属性 {} 且候选触及 {}：这一次范围里每个名称都逐个比内容",
                rule.ref_attr, rule.target_attr
            ));
            return false;
        }
    }
    let via_ref_ancestor_rules: Vec<AncestorReadRule> = input
        .metadata
        .via_ref_reads
        .iter()
        .filter_map(|rule| {
            rule.target_ancestor_noun
                .as_ref()
                .map(|noun| AncestorReadRule {
                    ancestor_noun: noun.clone(),
                    attr: rule.target_attr.clone(),
                })
        })
        .collect();
    let mut visited: BTreeSet<Key> = BTreeSet::new();
    for candidate in candidates {
        visited.insert(*candidate);
        for ctx in [a, b] {
            if ctx.header(*candidate).is_some()
                && let Ok(members) = ctx.side.source.members(*candidate)
            {
                visited.extend(members);
            }
        }
        let old = a.header(*candidate);
        let new = b.header(*candidate);
        if old.is_some_and(|h| h.noun.eq_ignore_ascii_case("VALV")) {
            if let Some(owner) = old.and_then(|h| h.owner) {
                visited.insert(owner);
            }
        }
        if new.is_some_and(|h| h.noun.eq_ignore_ascii_case("VALV")) {
            if let Some(owner) = new.and_then(|h| h.owner) {
                visited.insert(owner);
            }
        }
        let header_or_anc_changed = match (old, new) {
            (Some(o), Some(n)) => {
                o.name != n.name
                    || o.noun != n.noun
                    || o.owner != n.owner
                    || ancestor_attrs_changed(input, a, b, *candidate, &via_ref_ancestor_rules)
            }
            _ => false,
        };
        if header_or_anc_changed {
            visited.extend(a.side.index.subtree(*candidate));
            visited.extend(b.side.index.subtree(*candidate));
        }
    }
    if visited.len() > cap {
        warnings.push(format!(
            "引用目标可能变了的元素有 {} 个，超过一次找引用方的上限 {cap}：这一次范围里每个名称都逐个比内容",
            visited.len()
        ));
        return false;
    }
    let mut frontier: Vec<Key> = visited.iter().copied().collect();
    let mut failures = 0usize;
    let mut first_failure = None;
    for _hop in 0..MAX_REFERRER_HOPS {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier = Vec::new();
        for key in frontier {
            for ctx in [a, b] {
                match ctx.side.source.referrers(key) {
                    Ok(referrers) => {
                        for referrer in referrers {
                            if ctx.header(referrer).is_none() {
                                continue;
                            }
                            touched.extend(ctx.roll_up(referrer));
                            if visited.insert(referrer) {
                                if visited.len() > cap {
                                    warnings.push(format!(
                                        "多跳追踪引用方超过上限 {cap}：这一次范围里每个名称都逐个比内容"
                                    ));
                                    return false;
                                }
                                next_frontier.push(referrer);
                            }
                            if let Some(unit_key) = ctx.unit_of(referrer)
                                && visited.insert(unit_key)
                            {
                                if visited.len() > cap {
                                    warnings.push(format!(
                                        "多跳追踪引用方超过上限 {cap}：这一次范围里每个名称都逐个比内容"
                                    ));
                                    return false;
                                }
                                next_frontier.push(unit_key);
                            }
                        }
                    }
                    Err(reason) => {
                        failures += 1;
                        first_failure.get_or_insert(reason);
                    }
                }
            }
        }
        if first_failure.is_some() {
            break;
        }
        frontier = next_frontier;
    }
    if let Some(reason) = first_failure {
        warnings.push(format!(
            "有 {failures} 次找引用方失败（第一次：{reason}）：这一次范围里每个名称都逐个比内容"
        ));
        return false;
    }
    true
}

fn reader<'a, 'b>(input: &'a DiffInput, ctx: &'a SideCtx<'a, 'b>) -> Reader<'a, 'b> {
    Reader {
        dbnum: input.dbnum,
        side: ctx.side,
        unit_types: input.unit_types,
        rules: input.rules,
        metadata: input.metadata,
        foreign: input.foreign,
    }
}

struct PairJudgement {
    category: Category,
    log: ChangeLog,
    moved_from: Option<MovedFrom>,
    moved_from_unit: Option<(String, String)>,
}

/// 两侧的最近有名祖先（或单元）是不是「同一个」：类型与名称都要一致，或者就是同一个元素且类型没变（它自己改了名）。
fn same_anchor(a: &SideCtx, a_key: Option<Key>, b: &SideCtx, b_key: Option<Key>) -> bool {
    match (a_key, b_key) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            let old_noun = a.header(old).map(|h| h.noun.as_str());
            let new_noun = b.header(new).map(|h| h.noun.as_str());
            old_noun.is_some()
                && old_noun == new_noun
                && (old == new || {
                    let (old_name, new_name) = (a.real_name_of(old), b.real_name_of(new));
                    old_name.is_some() && old_name == new_name
                })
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
    let unreadable = |log: &mut ChangeLog, reason: String| {
        log.push(Change {
            kind: ChangeKind::Attr,
            attr: None,
            member_index: None,
            from: None,
            to: None,
            text: format!("读不出内容（{reason}），按修改处理"),
        })
    };
    let (read_a, read_b) = (reader(input, a), reader(input, b));
    match (read_a.content(a_key), read_b.content(b_key)) {
        (Ok(before), Ok(after)) => {
            diff_attrs(&before.attrs, &after.attrs, None, "", &mut log);
            diff_members(&before.members, &after.members, None, "", &mut log);
        }
        (before, after) => unreadable(&mut log, before.err().or(after.err()).unwrap_or_default()),
    }
    if !input.metadata.via_ref_reads.is_empty() {
        match (read_a.via_ref_reads(a_key), read_b.via_ref_reads(b_key)) {
            (Ok(before), Ok(after)) => diff_via_ref_reads(&before, &after, &mut log),
            (before, after) => unreadable(&mut log, before.err().or(after.err()).unwrap_or_default()),
        }
    }
    if a.unit_of(a_key) == Some(a_key) && b.unit_of(b_key) == Some(b_key) {
        match (read_a.placements(a_key), read_b.placements(b_key)) {
            (Ok(before), Ok(after)) => diff_levels(&before, &after, &mut log),
            (before, after) => unreadable(&mut log, before.err().or(after.err()).unwrap_or_default()),
        }
        if !input.metadata.ancestor_reads.is_empty() {
            match (read_a.ancestor_reads(a_key), read_b.ancestor_reads(b_key)) {
                (Ok(before), Ok(after)) => diff_ancestor_reads(&before, &after, &mut log),
                (before, after) => unreadable(&mut log, before.err().or(after.err()).unwrap_or_default()),
            }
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
    diff_by_name_capped(input, MAX_REFERRER_LOOKUPS)
}

/// 同 [`diff_by_name`]，一次找引用方的元素数上限可调（测试拿小上限走「超过上限」那条路）。
pub(crate) fn diff_by_name_capped(input: &DiffInput, referrer_cap: usize) -> DiffOutcome {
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

    // 范围内的（名称, 类型）；同名同类型的不配对，所在单元按修改处理。
    let mut in_scope: BTreeSet<NodeKey> = BTreeSet::new();
    let mut duplicate_keys: BTreeSet<NodeKey> = BTreeSet::new();
    let mut forced_units: BTreeSet<(String, String)> = BTreeSet::new();
    for (ctx, label) in [(&a, "base"), (&b, "target")] {
        for (identity, keys) in &ctx.names.by_key {
            if !keys.iter().any(|key| ctx.in_scope(*key, &scope)) {
                continue;
            }
            in_scope.insert(identity.clone());
            if keys.len() > 1 {
                duplicate_keys.insert(identity.clone());
                outcome.duplicates.push(Duplicate {
                    name: identity.0.clone(),
                    noun: identity.1.clone(),
                    side: label,
                    refnos: keys.iter().map(|key| key_text(*key)).collect(),
                });
                for key in keys {
                    if let Some(unit_id) = ctx.placement(*key).2 {
                        forced_units.insert(unit_id);
                    }
                }
            }
        }
    }

    // 动过的节点（名称, 类型）：候选上卷到的有名构件；候选的属主一侧也上卷一次（有名成员增删、改名、换号会改变
    // 上级成员表里的占位）；候选换了属主时，它子树里的有名构件也算动过（最近的有名祖先可能变了）。
    // 两侧参考号对不上的节点在配对时另算。找引用方做不完时不留候选（`None`）：范围里每个节点都比内容。
    let touched: Option<BTreeSet<NodeKey>> = input.candidates.and_then(|candidates| {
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
                    touched.extend(b.real_key_of(key));
                }
            }
            // 单元（含外层单元及其嵌套成员）位置/方向、或清单声明从上级读的属性变了：它下面每个有真实名字的单元都要比（D21）。
            if old.is_some()
                && new.is_some()
                && (placement_changed(&a, &b, *candidate)
                    || ancestor_attrs_changed(
                        input,
                        &a,
                        &b,
                        *candidate,
                        &input.metadata.ancestor_reads,
                    ))
            {
                for key in b.side.index.subtree(*candidate) {
                    if b.is_unit(key) {
                        touched.extend(b.real_key_of(key));
                    }
                }
            }
        }
        touch_referrers(
            input,
            &a,
            &b,
            candidates,
            referrer_cap,
            &mut touched,
            &mut outcome.warnings,
        )
        .then_some(touched)
    });

    // 改名：同一个元素、同一类型在两侧的真实名字不同，而且旧（名称, 类型）在目标一侧已经没有了。
    let mut renamed_to: BTreeMap<NodeKey, String> = BTreeMap::new();
    let mut renamed_from: BTreeMap<NodeKey, String> = BTreeMap::new();
    for (name, noun) in &in_scope {
        let identity = (name.clone(), noun.clone());
        if duplicate_keys.contains(&identity) || a.names.contains(name, noun) {
            continue;
        }
        let Some(b_key) = b.names.unique(name, noun) else {
            continue;
        };
        if let Some((old, old_noun)) = a.real_key_of(b_key)
            && old_noun == *noun
            && old != *name
            && !b.names.contains(&old, &old_noun)
            && a.names.unique(&old, &old_noun) == Some(b_key)
        {
            renamed_from.insert(identity.clone(), old.clone());
            renamed_to.insert((old, old_noun), name.clone());
        }
    }

    for identity in &in_scope {
        if duplicate_keys.contains(identity) {
            continue;
        }
        let (name, noun) = identity;
        match (a.names.unique(name, noun), b.names.unique(name, noun)) {
            (Some(a_key), Some(b_key)) => {
                let is_touched = a_key != b_key
                    || touched.as_ref().is_none_or(|touched| touched.contains(identity));
                let mut row = base_row(name, noun, Category::Unchanged);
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
                let mut row = base_row(name, noun, Category::Added);
                row.new_refno = Some(key_text(b_key));
                row.renamed_from = renamed_from.get(identity).cloned();
                if row.renamed_from.is_some() {
                    row.old_refno = Some(key_text(b_key));
                }
                row.noun_changed = a
                    .names
                    .nouns_of(name)
                    .any(|other| other != noun && !b.names.contains(name, other));
                place(&mut row, &b, b_key);
                outcome.rows.push(row);
            }
            (Some(a_key), None) => {
                let mut row = base_row(name, noun, Category::Deleted);
                row.old_refno = Some(key_text(a_key));
                row.renamed_to = renamed_to.get(identity).cloned();
                if row.renamed_to.is_some() {
                    row.new_refno = Some(key_text(a_key));
                }
                row.noun_changed = b
                    .names
                    .nouns_of(name)
                    .any(|other| other != noun && !a.names.contains(name, other));
                place(&mut row, &a, a_key);
                outcome.rows.push(row);
            }
            (None, None) => {}
        }
    }
    outcome.rows.sort_by(|x, y| {
        (x.name.as_str(), x.category != Category::Deleted, x.noun.as_str()).cmp(&(
            y.name.as_str(),
            y.category != Category::Deleted,
            y.noun.as_str(),
        ))
    });

    outcome.skipped = skipped_in_scope(input.b.index, input.scope, input.rules, input.unit_types);

    outcome.units = summarize_units(&outcome.rows, &forced_units, input.unit_types);
    outcome
}

/// 目标一侧、范围内被跳过的数量：没有名字的元素、自动命名的元素、没有真实名字的单元。
pub fn skipped_in_scope(
    index: &SideIndex,
    scope: &[Key],
    rules: &NameRules,
    unit_types: &[String],
) -> Skipped {
    let scope: BTreeSet<Key> = scope.iter().copied().collect();
    let mut skipped = Skipped::default();
    for (key, header) in index.iter() {
        if !(scope.is_empty() || index.chain(*key).iter().any(|at| scope.contains(at))) {
            continue;
        }
        let kind = rules.kind(header.name.as_deref());
        match kind {
            NameKind::Unnamed => skipped.unnamed += 1,
            NameKind::Auto => skipped.auto_named += 1,
            NameKind::Real => {}
        }
        if kind != NameKind::Real && is_delivery_unit_noun(&header.noun, unit_types) {
            skipped.unnamed_units += 1;
        }
    }
    skipped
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
pub(crate) mod tests;
