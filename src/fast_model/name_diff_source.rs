//! 名称口径接库文件的那一层：按会话钉住读库文件，喂给 [`crate::fast_model::name_diff`] 的纯逻辑。
//!
//! - 名称表：每一侧一次 Named 档全库扫描（`ReadOnlyEngine::scan_elements`），得到每个元素的类型、属主、
//!   名称原文；进进程内缓存，键是（库号、会话号、文件指纹）。不逐个名称去全库查找。
//! - 内容：两侧各一个会话钉死的 `DbSet`（[`SessionSets`]），按需读成员表与存着的属性
//!   （只取文件里真存了的，模板默认值与推导值不算；显式流里名字表之外的条目按 `#%08X` 伪名带上）。
//! - 动过的元素：`e3d_model::increment::collect_window` 的索引差分候选。
//!
//! 只读：不写任何表，结果不落库。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use e3d_io::db_element::{DbSet, template_file_for};
use e3d_io::record::descriptor::{AttributeExtractionStatus, DescriptorValue};
use e3d_io::record::explicit::ExplicitValue;
use e3d_io::refno::RefNo;
use e3d_io::{ReadOnlyEngine, ScanTier};
use serde::Serialize;

use crate::data_interface::db_file_header::session_chain;
use crate::data_interface::generation_root::configured_delivery_unit_types;
use crate::data_interface::reverse_reference::reference_tables_of;
use crate::fast_model::e3d_model_service::E3dModelService;
use crate::fast_model::element_versions::{
    SessionSets, open_pinned_session_with_retry, shared_session_schema,
};
use crate::fast_model::historical_model::{source_fingerprint, source_service};
use crate::fast_model::name_diff::{
    AttrValue, Category, ContentSource, DiffInput, DiffOutcome, Duplicate, ForeignNames, Header,
    Key, NameRow, NameRules, PureMetadata, Side, SideIndex, Skipped, UnitSummary, diff_by_name,
    key_text,
};
pub use crate::fast_model::name_diff::ReadManifestRef;
use crate::fast_model::unit_versions::{COMPUTE_BUDGET, DEFAULT_LIMIT, MAX_LIMIT, UnitVersionsError};

/// 名称表缓存最多留几张；满了整体清空。
const SIDE_CACHE_CAPACITY: usize = 16;
/// 回执里最多带几条告警。
const MAX_WARNINGS: usize = 20;

fn key_of(refno: RefNo) -> Key {
    (refno.word0, refno.word1)
}

fn refno_of(key: Key) -> RefNo {
    RefNo::new(key.0, key.1)
}

/// 项目配置的命名规则（`name_keyed_auto_name_prefixes`，缺省两条）。
pub fn configured_name_rules() -> NameRules {
    static INSTANCE: OnceLock<NameRules> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let ext = crate::options::get_db_option_ext();
            NameRules::from_config(ext.name_keyed_auto_name_prefixes.as_deref())
        })
        .clone()
}

/// 接入 rs-server 提资读取清单后的纯元数据判定（懒构建一次）。
pub fn configured_pure_metadata() -> PureMetadata {
    static INSTANCE: OnceLock<PureMetadata> = OnceLock::new();
    INSTANCE.get_or_init(PureMetadata::manifest).clone()
}

// ── 名称表 ────────────────────────────────────────────────────────────────

type SideCacheKey = (u32, u32, String);

static SIDE_CACHE: OnceLock<Mutex<HashMap<SideCacheKey, Arc<SideIndex>>>> = OnceLock::new();

/// 一侧的元素头（缓存）。扫描里读坏的元素不进表，记一条告警：它们在内容里按读不出处理（判修改）。
pub fn side_index(
    file: &Path,
    dbnum: u32,
    sesno: u32,
    warnings: &mut Vec<String>,
) -> Result<Arc<SideIndex>, UnitVersionsError> {
    let fingerprint = source_fingerprint(file)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let key = (dbnum, sesno, fingerprint);
    let cache = SIDE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let (index, bad) = scan_side(file, sesno)?;
    if bad > 0 {
        warnings.push(format!("会话 {sesno} 的名称表里有 {bad} 个元素读不出，涉及它们的内容按修改处理"));
    }
    let index = Arc::new(index);
    let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() >= SIDE_CACHE_CAPACITY {
        guard.clear();
    }
    guard.insert(key, index.clone());
    Ok(index)
}

/// 一次 Named 档扫描：每个元素的类型、属主、名称原文。返回（表, 读坏的元素数）。
pub fn scan_side(file: &Path, sesno: u32) -> Result<(SideIndex, usize), UnitVersionsError> {
    let mut engine = ReadOnlyEngine::open_at(file, sesno).map_err(|e| {
        UnitVersionsError::new(
            "SESSION_NOT_FOUND",
            format!("以会话 {sesno} 打开 {} 失败: {e}", file.display()),
        )
    })?;
    let scan = engine.scan_elements(ScanTier::Named).map_err(|e| {
        UnitVersionsError::new(
            "SOURCE_NOT_FOUND",
            format!("扫描 {} 会话 {sesno} 失败: {e}", file.display()),
        )
    })?;
    let mut headers = Vec::new();
    let mut bad = 0usize;
    for item in scan {
        let Ok(element) = item else {
            bad += 1;
            continue;
        };
        let noun = e3d_attlib::db1_dehash(element.noun_hash)
            .unwrap_or_else(|| format!("#{:08X}", element.noun_hash));
        headers.push((
            key_of(element.refno),
            Header {
                noun,
                owner: element.owner.is_valid().then(|| key_of(element.owner)),
                name: element.name,
            },
        ));
    }
    Ok((SideIndex::new(sesno, headers), bad))
}

// ── 内容 ──────────────────────────────────────────────────────────────────

/// 会话钉死的 `DbSet` 上按需读成员表与属性；挂上同一会话的反向引用表之后还能找引用方。
pub struct SetContent {
    set: Arc<DbSet>,
    references: Option<RefCell<ReferenceTables>>,
}

/// 库文件自带的反向引用表（只认引用者全是本库的那些表，判据与 `reverse_reference` 相同），钉在一个会话上点查。
struct ReferenceTables {
    engine: ReadOnlyEngine,
    tables: Vec<(String, u32)>,
}

impl SetContent {
    pub fn new(set: Arc<DbSet>) -> Self {
        Self {
            set,
            references: None,
        }
    }

    /// 挂上 `file` 在会话 `sesno` 上的反向引用表（V4：`ReadOnlyEngine::open_at` 钉住的是那个会话的表根，
    /// 基准会话上同样能点查）。
    pub fn attach_references(&mut self, file: &Path, sesno: u32) -> Result<(), String> {
        let mut engine = ReadOnlyEngine::open_at(file, sesno)
            .map_err(|e| format!("以会话 {sesno} 打开 {} 失败: {e}", file.display()))?;
        let tables = reference_tables_of(&mut engine);
        self.references = Some(RefCell::new(ReferenceTables { engine, tables }));
        Ok(())
    }
}

fn persisted(status: &AttributeExtractionStatus) -> bool {
    matches!(
        status,
        AttributeExtractionStatus::Decoded | AttributeExtractionStatus::DecodedExplicit
    )
}

fn descriptor_value(value: &DescriptorValue) -> AttrValue {
    match value {
        DescriptorValue::RefNo(refno) => AttrValue::Refs(vec![key_of(*refno)]),
        DescriptorValue::RefNoArray(refnos) => {
            AttrValue::Refs(refnos.iter().map(|refno| key_of(*refno)).collect())
        }
        other => AttrValue::Text(other.to_string()),
    }
}

fn explicit_value(value: &ExplicitValue) -> AttrValue {
    match value {
        ExplicitValue::RefNo(refno) => AttrValue::Refs(vec![key_of(*refno)]),
        ExplicitValue::RefNoArray(refnos) => {
            AttrValue::Refs(refnos.iter().map(|refno| key_of(*refno)).collect())
        }
        other => AttrValue::Text(format!("{other:?}")),
    }
}

impl ContentSource for SetContent {
    fn members(&self, key: Key) -> Result<Vec<Key>, String> {
        self.set
            .element(refno_of(key))
            .member_refnos()
            .map(|members| members.into_iter().map(key_of).collect())
            .map_err(|e| format!("读 {} 的成员失败: {e}", key_text(key)))
    }

    fn attributes(&self, key: Key) -> Result<Vec<(String, AttrValue)>, String> {
        let element = self.set.element(refno_of(key));
        let extraction = element
            .extraction()
            .map_err(|e| format!("读 {} 的属性失败: {e}", key_text(key)))?;
        let mut out = Vec::new();
        let mut known = BTreeSet::new();
        for attribute in &extraction.attributes {
            known.insert(attribute.hash);
            if !persisted(&attribute.status) {
                continue;
            }
            match &attribute.value {
                None | Some(DescriptorValue::Unset) => {}
                Some(value) => out.push((attribute.name.clone(), descriptor_value(value))),
            }
        }
        let parsed = element
            .parsed()
            .map_err(|e| format!("读 {} 的记录失败: {e}", key_text(key)))?;
        for attribute in &parsed.explicit_attributes {
            if !known.contains(&attribute.hash) {
                out.push((format!("#{:08X}", attribute.hash), explicit_value(&attribute.value)));
            }
        }
        Ok(out)
    }

    fn referrers(&self, key: Key) -> Result<Vec<Key>, String> {
        let Some(references) = &self.references else {
            return Ok(Vec::new());
        };
        let mut guard = references.borrow_mut();
        let ReferenceTables { engine, tables } = &mut *guard;
        let mut out = Vec::new();
        for (name, hash) in tables.iter() {
            let found = engine
                .referrers_of(*hash, refno_of(key))
                .map_err(|e| format!("反向引用表 {name} 查 {} 失败: {e}", key_text(key)))?;
            out.extend(found.into_iter().filter(RefNo::is_valid).map(key_of));
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    fn referrers_available(&self) -> bool {
        self.references.is_some()
    }

    fn has_reverse_table_for(&self, ref_attr: &str) -> bool {
        let Some(references) = &self.references else {
            return false;
        };
        let target = ref_attr.trim();
        references
            .borrow()
            .tables
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(target))
    }
}

/// 别的库里引用目标现在的名称与类型：按库号开一个钉在文件最新会话上的 `DbSet`，读存的 `NAME` 与 `noun`。
/// 打不开的库、没有名字的目标回 `None`（核心退回参考号，偏保守）。
pub struct CurrentNames<'s> {
    service: &'s E3dModelService,
    sets: RefCell<HashMap<u32, Option<Arc<DbSet>>>>,
    names: RefCell<HashMap<Key, Option<String>>>,
    nouns: RefCell<HashMap<Key, Option<String>>>,
}

impl<'s> CurrentNames<'s> {
    pub fn new(service: &'s E3dModelService) -> Self {
        Self {
            service,
            sets: RefCell::new(HashMap::new()),
            names: RefCell::new(HashMap::new()),
            nouns: RefCell::new(HashMap::new()),
        }
    }

    fn set_for(&self, key: Key) -> Option<Arc<DbSet>> {
        let dbnum = refno_of(key).dbno();
        self.sets
            .borrow_mut()
            .entry(dbnum)
            .or_insert_with(|| open_latest(self.service, dbnum).ok())
            .clone()
    }
}

fn open_latest(service: &E3dModelService, dbnum: u32) -> Result<Arc<DbSet>, String> {
    let (file, db_type) = service.source_pin(dbnum).map_err(|e| format!("{e:#}"))?;
    let (template_dir, attlib) = shared_session_schema().map_err(|e| e.message)?;
    let template = template_file_for(&template_dir, &db_type).map_err(|e| e.to_string())?;
    let latest = ReadOnlyEngine::open(&file)
        .map_err(|e| e.to_string())?
        .session()
        .sesno;
    open_pinned_session_with_retry(attlib, &file, &template, &db_type, dbnum, latest)
        .map(Arc::new)
        .map_err(|e| e.message)
}

impl ForeignNames for CurrentNames<'_> {
    fn current_name(&self, key: Key) -> Option<String> {
        if let Some(hit) = self.names.borrow().get(&key) {
            return hit.clone();
        }
        let name = self
            .set_for(key)
            .and_then(|set| set.element(refno_of(key)).stored_name().ok().flatten())
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        self.names.borrow_mut().insert(key, name.clone());
        name
    }

    fn current_noun(&self, key: Key) -> Option<String> {
        if let Some(hit) = self.nouns.borrow().get(&key) {
            return hit.clone();
        }
        let noun = self
            .set_for(key)
            .and_then(|set| set.element(refno_of(key)).parsed().ok())
            .and_then(|parsed| e3d_attlib::db1_dehash(parsed.noun_hash));
        self.nouns.borrow_mut().insert(key, noun.clone());
        noun
    }
}

// ── 显式两会话入口 ────────────────────────────────────────────────────────

/// 未修改的行出不出。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnchangedRows {
    /// 只出换了号的（缺省）。
    #[default]
    Renumbered,
    All,
    None,
}

impl UnchangedRows {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "renumbered" => Some(Self::Renumbered),
            "all" => Some(Self::All),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// 出参的取舍：类别筛选、未修改的行、要不要元素行、分页。
#[derive(Debug, Clone, Default)]
pub struct NameDiffQuery {
    /// 空 = 四类都要。
    pub categories: BTreeSet<Category>,
    pub unchanged: UnchangedRows,
    /// `false` = 只出单元汇总（rs-server 提资时用）。
    pub rows: bool,
    pub limit: Option<usize>,
    pub cursor: usize,
}

/// 本次用的规则，联调时两边对一下是不是同一份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RulesEcho {
    pub auto_name_prefixes: Vec<String>,
    /// `stamps_only` | `manifest`
    pub pure_metadata: &'static str,
    pub read_manifest: Option<ReadManifestRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NameDiffCounts {
    pub added: usize,
    pub deleted: usize,
    pub modified: usize,
    pub unchanged: usize,
    pub renumbered: usize,
    pub never_published: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SameNameElsewhere {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub noun: String,
    pub dbnum: u32,
    pub refno: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NameDiffStats {
    /// 两侧名称表的元素数
    pub base_elements: usize,
    pub target_elements: usize,
    /// 索引差分的候选数
    pub candidates: usize,
    /// 逐个比过内容的名称数
    pub compared: usize,
    pub index_diff_ms: u128,
    pub scan_ms: u128,
    pub compare_ms: u128,
    /// 缺省入口：不同基准会话的组数（每组一次两会话对比）。
    pub baseline_groups: usize,
    /// 缺省入口：版本记录对到的元素在应用水位上存在、但类型不属于最小交付单元的条数（V10）。
    pub non_unit_version_records: usize,
}

/// `GET /api/v1/name-diff` 的应答。
#[derive(Debug, Clone, Serialize)]
pub struct NameDiffReport {
    pub dbnum: u32,
    /// `sessions`（显式两会话）| `published`（以上一次提资为基准）
    pub baseline: &'static str,
    /// 显式入口的基准会话号；缺省入口为 `null`（每个单元的基准在 `units[].baseline_sesno`）。
    pub a: Option<u32>,
    pub target_sesno: u32,
    pub rules: RulesEcho,
    pub counts: NameDiffCounts,
    pub units: Vec<UnitSummary>,
    pub rows: Vec<NameRow>,
    pub duplicates: Vec<Duplicate>,
    pub same_name_elsewhere: Vec<SameNameElsewhere>,
    pub skipped: Skipped,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub elapsed_ms: u128,
    pub stats: NameDiffStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

pub fn rules_echo(rules: &NameRules, metadata: &PureMetadata) -> RulesEcho {
    RulesEcho {
        auto_name_prefixes: rules.auto_name_prefixes.clone(),
        pure_metadata: metadata.mode,
        read_manifest: metadata.read_manifest.clone(),
    }
}

/// 计数、筛选、分页（纯函数）：计数按筛选之前的全部行；行按类别与 `unchanged` 筛，再按 `cursor` / `limit` 切。
pub fn shape_report(
    outcome: DiffOutcome,
    query: &NameDiffQuery,
) -> (NameDiffCounts, Vec<UnitSummary>, Vec<NameRow>, bool, Option<String>) {
    let mut counts = NameDiffCounts::default();
    for row in &outcome.rows {
        match row.category {
            Category::Added => counts.added += 1,
            Category::Deleted => counts.deleted += 1,
            Category::Modified => counts.modified += 1,
            Category::Unchanged => counts.unchanged += 1,
        }
        if row.renumbered {
            counts.renumbered += 1;
        }
        if row.never_published {
            counts.never_published += 1;
        }
    }
    let wanted = |category: Category| query.categories.is_empty() || query.categories.contains(&category);
    let units = outcome
        .units
        .into_iter()
        .filter(|unit| wanted(unit.category))
        .collect();
    if !query.rows {
        return (counts, units, Vec::new(), false, None);
    }
    let filtered: Vec<NameRow> = outcome
        .rows
        .into_iter()
        .filter(|row| wanted(row.category))
        .filter(|row| {
            row.category != Category::Unchanged
                || match query.unchanged {
                    UnchangedRows::All => true,
                    UnchangedRows::Renumbered => row.renumbered,
                    UnchangedRows::None => false,
                }
        })
        .collect();
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let start = query.cursor.min(filtered.len());
    let end = (start + limit).min(filtered.len());
    let truncated = end < filtered.len();
    let next_cursor = truncated.then(|| end.to_string());
    let page = filtered.into_iter().skip(start).take(end - start).collect();
    (counts, units, page, truncated, next_cursor)
}

pub(crate) fn cap_warnings(warnings: &mut Vec<String>) {
    let total = warnings.len();
    if total > MAX_WARNINGS {
        warnings.truncate(MAX_WARNINGS);
        warnings.push(format!("…另有 {} 条告警未列出", total - MAX_WARNINGS));
    }
}

/// 校验 `a`、`b` 都在会话链上且 `a` 在前（按链序）。
pub fn check_session_pair(file: &Path, dbnum: u32, a: u32, b: u32) -> Result<(), UnitVersionsError> {
    let chain = session_chain(file)
        .map_err(|e| UnitVersionsError::new("SESSION_TIME_UNAVAILABLE", format!("{e:#}")))?;
    let position = |sesno: u32| chain.iter().position(|stamp| stamp.sesno == sesno);
    let (Some(pos_a), Some(pos_b)) = (position(a), position(b)) else {
        let missing = if position(a).is_none() { a } else { b };
        return Err(UnitVersionsError::new(
            "SESSION_NOT_FOUND",
            format!("会话 {missing} 不在 dbnum {dbnum} 的会话链上"),
        ));
    };
    if pos_a >= pos_b {
        return Err(UnitVersionsError::new(
            "INVALID_VERSION_PAIR",
            format!("a 必须早于 b（链序）：a={a} b={b}"),
        ));
    }
    Ok(())
}

/// 批次窗口 `from..=b`（一批增量入库的会话区间）的基准：会话链（旧 → 新）上 `from` 之前最近的那个会话。
/// `from` 自己不必在链上（区间左端是「水位 + 1」，会话号有空洞时它不是链上的会话）；`b` 要在链上。
/// 窗口从链首开始（首次导入）时没有基准。
pub fn window_baseline(chain: &[u32], dbnum: u32, from: u32, b: u32) -> Result<u32, UnitVersionsError> {
    let Some(end) = chain.iter().position(|sesno| *sesno == b) else {
        return Err(UnitVersionsError::new(
            "SESSION_NOT_FOUND",
            format!("会话 {b} 不在 dbnum {dbnum} 的会话链上"),
        ));
    };
    let start = chain
        .iter()
        .position(|sesno| *sesno >= from)
        .unwrap_or(chain.len());
    if start > end {
        return Err(UnitVersionsError::new(
            "INVALID_VERSION_PAIR",
            format!("from 必须不晚于 b（链序）：from={from} b={b}"),
        ));
    }
    if start == 0 {
        return Err(UnitVersionsError::new(
            "INVALID_VERSION_PAIR",
            format!("窗口 {from}..={b} 从 dbnum {dbnum} 会话链的第一个会话开始，前面没有可比的基准"),
        ));
    }
    Ok(chain[start - 1])
}

/// 批次窗口入口：基准取 [`window_baseline`]，其余同显式两会话入口（应答的 `a` 是解出来的基准）。
pub fn name_diff_window(
    dbnum: u32,
    from: u32,
    b: u32,
    scope: &[RefNo],
    query: &NameDiffQuery,
) -> Result<NameDiffReport, UnitVersionsError> {
    let service = source_service()
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let file = service
        .source_file(dbnum)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?
        .to_path_buf();
    let chain: Vec<u32> = session_chain(&file)
        .map_err(|e| UnitVersionsError::new("SESSION_TIME_UNAVAILABLE", format!("{e:#}")))?
        .iter()
        .map(|stamp| stamp.sesno)
        .collect();
    let a = window_baseline(&chain, dbnum, from, b)?;
    name_diff_sessions(dbnum, a, b, scope, query)
}

/// 一次两会话对比（不分页、不筛选）：给缺省入口按基准分组复用。
#[allow(clippy::too_many_arguments)]
pub fn compare_sessions(
    file: &Path,
    sets: &mut SessionSets,
    dbnum: u32,
    a: u32,
    b: u32,
    scope: &[Key],
    rules: &NameRules,
    metadata: &PureMetadata,
    foreign: &dyn ForeignNames,
    stats: &mut NameDiffStats,
    warnings: &mut Vec<String>,
    started: Instant,
) -> Result<DiffOutcome, UnitVersionsError> {
    let budget = |stage: &str| -> Result<(), UnitVersionsError> {
        if started.elapsed() > COMPUTE_BUDGET {
            return Err(UnitVersionsError::new(
                "COMPUTATION_TIMEOUT",
                format!(
                    "dbnum {dbnum} 名称口径对比 {a}→{b} 在{stage}时已超过 {} s，放弃",
                    COMPUTE_BUDGET.as_secs()
                ),
            ));
        }
        Ok(())
    };
    let diff_started = Instant::now();
    let candidates: Vec<Key> = if a == b {
        Vec::new()
    } else {
        e3d_model::increment::collect_window(file, a, b)
            .map_err(|e| {
                UnitVersionsError::new(
                    "INDEX_DIFF_FAILED",
                    format!("e3d-io 索引差分 {a}→{b} 失败（{}）：{e}", file.display()),
                )
            })?
            .diff
            .changes
            .iter()
            .map(|candidate| key_of(candidate.refno()))
            .collect()
    };
    stats.candidates += candidates.len();
    stats.index_diff_ms += diff_started.elapsed().as_millis();
    budget("索引差分")?;

    let scan_started = Instant::now();
    let index_a = side_index(file, dbnum, a, warnings)?;
    let index_b = side_index(file, dbnum, b, warnings)?;
    stats.base_elements = index_a.len();
    stats.target_elements = index_b.len();
    stats.scan_ms += scan_started.elapsed().as_millis();
    budget("建名称表")?;

    let compare_started = Instant::now();
    let mut content_a = SetContent::new(sets.at(a)?);
    let mut content_b = SetContent::new(sets.at(b)?);
    for (content, sesno) in [(&mut content_a, a), (&mut content_b, b)] {
        if let Err(reason) = content.attach_references(file, sesno) {
            warnings.push(format!(
                "会话 {sesno} 的反向引用表打不开（{reason}）：找不了引用方"
            ));
        }
    }
    let unit_types = configured_delivery_unit_types();
    let outcome = diff_by_name(&DiffInput {
        dbnum,
        a: Side {
            index: &index_a,
            source: &content_a,
        },
        b: Side {
            index: &index_b,
            source: &content_b,
        },
        scope,
        candidates: Some(&candidates),
        unit_types: &unit_types,
        rules,
        metadata,
        foreign,
    });
    stats.compared += outcome.compared;
    stats.compare_ms += compare_started.elapsed().as_millis();
    budget("比内容")?;
    Ok(outcome)
}

/// 显式两会话入口：同一个库的会话 `a`、`b` 之间按名称对比。同步、重 I/O，调用方负责 `spawn_blocking`。
pub fn name_diff_sessions(
    dbnum: u32,
    a: u32,
    b: u32,
    scope: &[RefNo],
    query: &NameDiffQuery,
) -> Result<NameDiffReport, UnitVersionsError> {
    let started = Instant::now();
    if let Some(foreign) = scope.iter().find(|refno| refno.dbno() != dbnum) {
        return Err(UnitVersionsError::new(
            "INVALID_REFNO",
            format!(
                "refno {}/{} 属于 dbnum {}，不是请求的 dbnum {dbnum}",
                foreign.word0,
                foreign.word1,
                foreign.dbno()
            ),
        ));
    }
    let service = source_service()
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let file = service
        .source_file(dbnum)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?
        .to_path_buf();
    check_session_pair(&file, dbnum, a, b)?;

    let mut warnings = Vec::new();
    let mut stats = NameDiffStats::default();
    let scope: Vec<Key> = scope.iter().map(|refno| key_of(*refno)).collect();
    for node in &scope {
        let found = [a, b].iter().any(|sesno| {
            side_index(&file, dbnum, *sesno, &mut Vec::new())
                .is_ok_and(|index| index.header(*node).is_some())
        });
        if !found {
            return Err(UnitVersionsError::new(
                "REFNO_NOT_FOUND",
                format!("{} 在会话 {a} 与 {b} 都不存在", key_text(*node)),
            ));
        }
    }
    let rules = configured_name_rules();
    let metadata = configured_pure_metadata();
    let mut sets = SessionSets::open(&service, dbnum)?;
    let foreign = CurrentNames::new(&service);
    let outcome = compare_sessions(
        &file,
        &mut sets,
        dbnum,
        a,
        b,
        &scope,
        &rules,
        &metadata,
        &foreign,
        &mut stats,
        &mut warnings,
        started,
    )?;
    let duplicates = outcome.duplicates.clone();
    let skipped = outcome.skipped.clone();
    warnings.extend(outcome.warnings.iter().cloned());
    let (counts, units, rows, truncated, next_cursor) = shape_report(outcome, query);
    cap_warnings(&mut warnings);
    Ok(NameDiffReport {
        dbnum,
        baseline: "sessions",
        a: Some(a),
        target_sesno: b,
        rules: rules_echo(&rules, &metadata),
        counts,
        units,
        rows,
        duplicates,
        same_name_elsewhere: Vec::new(),
        skipped,
        truncated,
        next_cursor,
        elapsed_ms: started.elapsed().as_millis(),
        stats,
        warnings,
    })
}

/// 应答里新增、删除两类行与单元的（名称, 类型）：拿去查别的库里有没有同名同类型元素（只提示，不配对）。
pub fn names_to_check_elsewhere(report: &NameDiffReport) -> Vec<(String, String)> {
    let mut targets: BTreeSet<(String, String)> = report
        .rows
        .iter()
        .filter(|row| matches!(row.category, Category::Added | Category::Deleted))
        .map(|row| (row.name.clone(), row.noun.clone()))
        .collect();
    targets.extend(
        report
            .units
            .iter()
            .filter(|unit| matches!(unit.category, Category::Added | Category::Deleted))
            .map(|unit| (unit.name.clone(), unit.noun.clone())),
    );
    targets.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::name_diff::Category;

    fn row(name: &str, category: Category, renumbered: bool) -> NameRow {
        NameRow {
            name: name.to_string(),
            noun: "EQUI".to_string(),
            category,
            old_refno: None,
            new_refno: None,
            renumbered,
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

    fn outcome() -> DiffOutcome {
        DiffOutcome {
            rows: vec![
                row("/A", Category::Added, false),
                row("/B", Category::Unchanged, true),
                row("/C", Category::Unchanged, false),
                row("/D", Category::Modified, true),
                row("/E", Category::Deleted, false),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn counts_cover_every_row_and_unchanged_rows_default_to_renumbered_only() {
        let query = NameDiffQuery {
            rows: true,
            ..Default::default()
        };
        let (counts, _, rows, truncated, next) = shape_report(outcome(), &query);
        assert_eq!(
            counts,
            NameDiffCounts {
                added: 1,
                deleted: 1,
                modified: 1,
                unchanged: 2,
                renumbered: 2,
                never_published: 0
            }
        );
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["/A", "/B", "/D", "/E"]);
        assert!(!truncated);
        assert_eq!(next, None);
    }

    #[test]
    fn category_filter_unchanged_modes_rows_off_and_paging() {
        let only = |categories: &[Category], unchanged: UnchangedRows| NameDiffQuery {
            categories: categories.iter().copied().collect(),
            unchanged,
            rows: true,
            ..Default::default()
        };
        let names = |query: &NameDiffQuery| -> Vec<String> {
            shape_report(outcome(), query).2.into_iter().map(|row| row.name).collect()
        };
        assert_eq!(names(&only(&[Category::Unchanged], UnchangedRows::All)), vec!["/B", "/C"]);
        assert_eq!(names(&only(&[], UnchangedRows::None)), vec!["/A", "/D", "/E"]);
        assert_eq!(names(&only(&[Category::Added, Category::Deleted], UnchangedRows::All)), vec!["/A", "/E"]);

        let units_only = NameDiffQuery::default();
        let (counts, _, rows, truncated, _) = shape_report(outcome(), &units_only);
        assert!(rows.is_empty(), "rows=0 只出单元汇总");
        assert!(!truncated);
        assert_eq!(counts.added, 1, "计数照算");

        let page = NameDiffQuery {
            unchanged: UnchangedRows::All,
            rows: true,
            limit: Some(2),
            cursor: 2,
            ..Default::default()
        };
        let (_, _, rows, truncated, next) = shape_report(outcome(), &page);
        assert_eq!(rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), vec!["/C", "/D"]);
        assert!(truncated);
        assert_eq!(next.as_deref(), Some("4"));
    }

    /// 批次窗口的基准是窗口起点之前最近的会话；起点不在链上也解得出；从链首开始的窗口没有基准。
    #[test]
    fn window_baseline_is_the_session_just_before_the_window() {
        let chain = [100, 101, 103, 105];
        let code = |from: u32, b: u32| window_baseline(&chain, 8000, from, b).map_err(|error| error.code);
        assert_eq!(code(101, 103), Ok(100));
        assert_eq!(code(102, 105), Ok(101), "from 不在链上：取它之前最近的会话");
        assert_eq!(code(105, 105), Ok(103));
        assert_eq!(code(100, 103), Err("INVALID_VERSION_PAIR"), "窗口从链首开始，没有基准");
        assert_eq!(code(104, 103), Err("INVALID_VERSION_PAIR"));
        assert_eq!(code(106, 105), Err("INVALID_VERSION_PAIR"));
        assert_eq!(code(101, 102), Err("SESSION_NOT_FOUND"), "b 要在链上");
    }

    #[test]
    fn unchanged_param_and_rules_echo() {
        assert_eq!(UnchangedRows::parse(" ALL "), Some(UnchangedRows::All));
        assert_eq!(UnchangedRows::parse("some"), None);
        let echo = rules_echo(&NameRules::default(), &PureMetadata::default());
        assert_eq!(
            serde_json::to_value(&echo).unwrap(),
            serde_json::json!({
                "auto_name_prefixes": ["/Copy-of-", "/Copy-({n})-of-"],
                "pure_metadata": "stamps_only",
                "read_manifest": null
            })
        );

        let manifest_meta = configured_pure_metadata();
        let manifest_echo = rules_echo(&NameRules::default(), &manifest_meta);
        let manifest_json = serde_json::to_value(&manifest_echo).unwrap();
        assert_eq!(manifest_json["pure_metadata"], "manifest");
        assert_eq!(manifest_json["read_manifest"]["repo"], "happyrust/rs-server");
        assert_eq!(manifest_json["read_manifest"]["path"], "data/datacenter_read_set.json");
        assert_eq!(
            manifest_json["read_manifest"]["commit"]
                .as_str()
                .map(str::len),
            Some(40)
        );
    }
}
