//! 一个**节点**的模型版本表——按对比范围折叠（plant3d-web ADR 0066 / 词条「对比范围」「属性变化时间线」）。
//! 三张表的分工：
//! 键 `(dbnum, refno, scope, 文件指纹)`，重启即丢（ADR-081，d-179）。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use e3d_io::db_element::DbSet;
use e3d_io::index::{IndexCandidate, IndexCursor, IndexDiff, RecordPosition};
use e3d_io::record::{element::ParsedElement, hunk::resolve_hunks, read_record};
use e3d_io::refno::RefNo;
use serde::Serialize;

use aios_e3d_record::db_file_header::SessionStamp;
use e3d_io::session::{DbView, SessionPage};
use crate::e3d_direct::element_attributes::ElementAttributeService;
use crate::history::attribute_history::has_visible_change;
use crate::history::history_tree::{ChangeKind, RecordKey, record_key};
use crate::model_domain::generation_root::{ configured_delivery_unit_types, is_delivery_unit_noun, };
use crate::model_domain::model_impact::OperationImpact;
use crate::model::service::E3dModelService;
use crate::history::element_versions::{
    SessionSets, ancestor_placement_changed, impact_of, modified_record, resolve_unit_root,
    strict_ancestors_of,
};
use crate::history::historical_model::{source_fingerprint, source_service};
use crate::history::node_diff_summary::{DiffScope, count_units_in_subtree};
use crate::history::unit_versions::{
    COMPUTE_BUDGET, DEFAULT_LIMIT, MAX_LIMIT, RootChange, UnitVersionImpact, UnitVersionsError,
    fold_window_impact,
};

/// #323：`scope=subtree` 下严格祖先位姿（DCHC=3：`POS`/`ORI`/`BFORI`）与 `OWNER` 变化会向下级传播
pub const ANCESTOR_PLACEMENT_PROPAGATED: bool = true;

/// 进程内缓存最多留几张表；满了整体清空。
const CACHE_CAPACITY: usize = 64;
/// owner 链上溯的层数上限：库里 owner 成环（历史脏数据）时不至于在这儿转不出来。
const MAX_OWNER_DEPTH: usize = 64;
/// 回执里最多带几条告警，其余折成一句计数。
const MAX_WARNINGS: usize = 20;
/// #325：`since_sesno` 查询只计算尾段窗口并复用进程内窗口差分与尾段缓存。
pub const SINCE_FASTPATH_ENABLED: bool = true;
/// 进程内尾段版本表缓存上限（`(dbnum, refno, scope, since_sesno, 指纹)`）；满了整体清空。
const TAIL_CACHE_CAPACITY: usize = 128;
/// 进程内跨节点共享的窗口索引差分缓存上限（`(dbnum, base, target, 指纹)`）；满了整体清空。
const WINDOW_DIFF_CACHE_CAPACITY: usize = 512;

/// 节点版本表的一行：同一个会话上，范围内折出来的一档影响 + 动了几个单元 + 节点自身那一格。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeVersion {
    pub sesno: u32,
    /// 会话时刻（RFC3339，本地时区）；会话页上解不出时刻为 `null`。
    pub session_time: Option<String>,
    /// 范围内折出来的影响：节点自身出现 / 被删压过一切，否则子树里最重的那一档（`self` 下 = 节点自身那一格）。
    pub impact: UnitVersionImpact,
    /// 节点**自身记录**在这一会话的变化；`null` = 它自己没变（只有子树变了）。
    pub self_impact: Option<UnitVersionImpact>,
    /// 这一会话有几何要重算的最小交付单元数（折叠影响不是 `noop` 的单元）。
    pub units_changed: usize,
    /// 这一会话记录被动过的最小交付单元数（含只改元数据的 `noop`）。
    pub units_touched: usize,
    /// Present only when the client explicitly requests subtree record history.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub records: Option<RecordSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordSummary {
    /// Direct changes, counting a move between two units once.
    pub changed_nodes: usize,
    pub metadata_nodes: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub change_keys: Vec<RecordKey>,
    /// Displayed as an attribute save. The generator may still recompute unknown UDAs.
    pub attribute_only: bool,
    pub user: String,
    pub comment: String,
}

/// 冷算一张表花在哪。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NodeVersionStats {
    /// 链上的会话数
    pub sessions: usize,
    /// 索引差分非空的窗口数
    pub windows_with_changes: usize,
    /// 差分给出的候选总数
    pub candidates: usize,
    /// 落在范围内的候选数
    pub in_scope: usize,
    /// 按会话建过的 `DbSet` 数
    pub sets_built: usize,
    pub index_diff_ms: u128,
    pub set_build_ms: u128,
    /// owner 链上溯（归属 + 解单元）花的时间
    pub scope_ms: u128,
    /// 两端读终态差分判影响花的时间
    pub classify_ms: u128,
    /// 链头节点已在时枚举过的子树元素数（数「它带着几个单元出现」）
    pub head_subtree_elements: usize,
}

/// 整条链算完的全表（缓存单位）。`versions` 按链序（旧 → 新）。
#[derive(Debug, Clone)]
pub struct NodeVersionTable {
    pub dbnum: u32,
    pub refno: RefNo,
    pub noun: String,
    pub scope: DiffScope,
    pub unit_root: Option<RefNo>,
    pub unit_noun: Option<String>,
    pub file_latest_sesno: u32,
    pub versions: Vec<NodeVersion>,
    /// 逐版本的链位置（与 `versions` 一一对应），`since_sesno` 按它切。
    chain_positions: Vec<usize>,
    /// 整条链上每个会话的链位置，`since_sesno` 落在没有版本的会话上也能切。
    chain_index: HashMap<u32, usize>,
    pub warnings: Vec<String>,
    pub elapsed_ms: u128,
    pub stats: NodeVersionStats,
}

/// HTTP 回执。
#[derive(Debug, Clone, Serialize)]
pub struct NodeVersionsReport {
    pub dbnum: u32,
    /// `a/b`
    pub refno: String,
    pub noun: String,
    pub scope: DiffScope,
    /// 节点自己所属的最小交付单元根（`a/b`）；节点是容器时为 `null`。
    pub unit_root: Option<String>,
    pub unit_noun: Option<String>,
    pub file_latest_sesno: u32,
    pub truncated: bool,
    pub versions: Vec<NodeVersion>,
    /// 这张表是刚算的还是缓存里的
    pub cached: bool,
    pub elapsed_ms: u128,
    pub stats: NodeVersionStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

type CacheKey = (u32, (u32, u32), DiffScope, bool, String);
type TailCacheKey = (u32, (u32, u32), DiffScope, bool, u32, String);
type WindowDiffCacheKey = (u32, u32, u32, String);

static TABLE_CACHE: OnceLock<Mutex<HashMap<CacheKey, Arc<NodeVersionTable>>>> = OnceLock::new();
static TAIL_CACHE: OnceLock<Mutex<HashMap<TailCacheKey, Arc<NodeVersionTable>>>> = OnceLock::new();
static WINDOW_DIFF_CACHE: OnceLock<Mutex<HashMap<WindowDiffCacheKey, Arc<Vec<IndexCandidate>>>>> =
    OnceLock::new();

fn cache() -> &'static Mutex<HashMap<CacheKey, Arc<NodeVersionTable>>> {
    TABLE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn tail_cache() -> &'static Mutex<HashMap<TailCacheKey, Arc<NodeVersionTable>>> {
    TAIL_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn window_diff_cache() -> &'static Mutex<HashMap<WindowDiffCacheKey, Arc<Vec<IndexCandidate>>>> {
    WINDOW_DIFF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_window(
    dbnum: u32,
    fingerprint: &str,
    view: &mut DbView,
    from: &SessionPage,
    to: &SessionPage,
) -> Result<Arc<Vec<IndexCandidate>>, UnitVersionsError> {
    let (base, current) = (from.sesno, to.sesno);
    let key: WindowDiffCacheKey = (dbnum, base, current, fingerprint.to_owned());
    if let Some(changes) = window_diff_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return Ok(changes);
    }
    let window = IndexDiff::new(view.pages_mut(), from.index_root, to.index_root)
        .finish().map_err(|e| {
        UnitVersionsError::new(
            "INDEX_DIFF_FAILED",
            format!("e3d-io 索引差分 {base}→{current} 失败（{}）：{e}", view.path().display()),
        )
    })?;
    let changes = Arc::new(window.changes);
    {
        let mut guard = window_diff_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= WINDOW_DIFF_CACHE_CAPACITY {
            guard.clear();
        }
        guard.insert(key, changes.clone());
    }
    Ok(changes)
}

/// 按可选 `since_sesno` 决定窗口扫描的起始位置与初始基会话（纯函数）：
/// - `None`：从链头（位置 0、无基会话）全链扫描；
pub(crate) fn resolve_tail_start(
    chain_index: &HashMap<u32, usize>,
    since_sesno: Option<u32>,
    dbnum: u32,
) -> Result<(usize, Option<u32>), UnitVersionsError> {
    match since_sesno {
        None => Ok((0, None)),
        Some(since) => {
            let position = *chain_index.get(&since).ok_or_else(|| {
                UnitVersionsError::new("SESSION_NOT_FOUND", format!("since_sesno {since} 不在 dbnum {dbnum} 的会话链上"))
            })?;
            Ok((position + 1, Some(since)))
        }
    }
}

/// 测试 / 运维：清掉进程内的节点版本表、尾段表与窗口差分缓存。
pub fn forget_all_tables() {
    if let Some(cache) = TABLE_CACHE.get() {
        cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
    if let Some(cache) = TAIL_CACHE.get() {
        cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
    if let Some(cache) = WINDOW_DIFF_CACHE.get() {
        cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}

fn refno_text(refno: RefNo) -> String { format!("{}/{}", refno.word0, refno.word1) }

/// 入口：算（或从缓存取）某节点在某范围下的版本表并按 `since_sesno` / `limit` 切成回执。
/// 同步、重 I/O（调用方负责 `spawn_blocking`）。带 `since_sesno` 时走尾段快算（#325）：
pub fn node_versions(
    dbnum: u32,
    refno: RefNo,
    scope: DiffScope,
    since_sesno: Option<u32>,
    limit: Option<usize>,
) -> Result<NodeVersionsReport, UnitVersionsError> {
    node_versions_with_attributes(dbnum, refno, scope, since_sesno, limit, None)
}

pub fn node_versions_with_attributes(
    dbnum: u32,
    refno: RefNo,
    scope: DiffScope,
    since_sesno: Option<u32>,
    limit: Option<usize>,
    attributes: Option<&ElementAttributeService>,
) -> Result<NodeVersionsReport, UnitVersionsError> {
    if refno.dbno() != dbnum {
        return Err(UnitVersionsError::new(
            "INVALID_REFNO",
            format!("refno {} 属于 dbnum {}，不是请求的 dbnum {dbnum}", refno_text(refno), refno.dbno()),
        ));
    }
    let service = source_service()
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let source_file = service
        .source_file(dbnum)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?
        .to_path_buf();
    let fingerprint = source_fingerprint(&source_file)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let key: CacheKey = (dbnum, (refno.word0, refno.word1), scope, attributes.is_some(), fingerprint.clone());
    if let Some(table) = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return slice_table(&table, since_sesno, limit, true);
    }
    if let Some(since) = since_sesno {
        let tail_key: TailCacheKey = (dbnum, (refno.word0, refno.word1), scope, attributes.is_some(), since, fingerprint.clone());
        if let Some(table) = tail_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&tail_key)
            .cloned()
        {
            return slice_table(&table, Some(since), limit, true);
        }
        let table = Arc::new(compute_table(&service, &source_file, &fingerprint, dbnum, refno, scope, Some(since), attributes)?);
        {
            let mut guard = tail_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= TAIL_CACHE_CAPACITY {
                guard.clear();
            }
            guard.insert(tail_key, table.clone());
        }
        return slice_table(&table, Some(since), limit, false);
    }
    let table = Arc::new(compute_table(&service, &source_file, &fingerprint, dbnum, refno, scope, None, attributes)?);
    {
        let mut guard = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= CACHE_CAPACITY {
            guard.clear();
        }
        guard.insert(key, table.clone());
    }
    slice_table(&table, None, limit, false)
}

/// 把 `since_sesno` / `limit` 切在全表上（纯函数，回执形状在这里定）。口径与单元表 / 构件表一致：
/// `since_sesno` 按链序切、不在链上是 `SESSION_NOT_FOUND`，`limit` 缺省 500 上限 5000、尾部截断。
pub fn slice_table(
    table: &NodeVersionTable,
    since_sesno: Option<u32>,
    limit: Option<usize>,
    cached: bool,
) -> Result<NodeVersionsReport, UnitVersionsError> {
    let start = match since_sesno {
        None => 0,
        Some(since) => {
            let position = *table.chain_index.get(&since).ok_or_else(|| {
                UnitVersionsError::new(
                    "SESSION_NOT_FOUND",
                    format!("since_sesno {since} 不在 dbnum {} 的会话链上", table.dbnum),
                )
            })?;
            table
                .chain_positions
                .partition_point(|candidate| *candidate <= position)
        }
    };
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let remaining = &table.versions[start.min(table.versions.len())..];
    let truncated = remaining.len() > limit;
    Ok(NodeVersionsReport {
        dbnum: table.dbnum,
        refno: refno_text(table.refno),
        noun: table.noun.clone(),
        scope: table.scope,
        unit_root: table.unit_root.map(refno_text),
        unit_noun: table.unit_noun.clone(),
        file_latest_sesno: table.file_latest_sesno,
        truncated,
        versions: remaining.iter().take(limit).cloned().collect(),
        cached,
        elapsed_ms: table.elapsed_ms,
        stats: table.stats.clone(),
        warnings: table.warnings.clone(),
    })
}

/// 一窗里落在范围内的变化，按所属单元归堆（分组前的中间态）。
#[derive(Debug)]
pub struct WindowChanges {
    /// 节点自身记录的变化
    pub node: RootChange,
    /// 每个最小交付单元下成员（含单元根自身、含节点自身）的元素级影响；`None` = 不在任何单元下的元素
    pub by_unit: BTreeMap<Option<(u32, u32)>, Vec<OperationImpact>>,
}

impl WindowChanges {
    pub fn new() -> Self {
        Self { node: RootChange::Untouched, by_unit: BTreeMap::new(), }
    }

    pub fn push(&mut self, unit: Option<RefNo>, impact: OperationImpact) {
        self.by_unit
            .entry(unit.map(|root| (root.word0, root.word1)))
            .or_default().push(impact);
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.node, RootChange::Untouched) && self.by_unit.values().all(Vec::is_empty)
    }
}

/// 把一窗归好堆的变化折成一版（纯函数）：范围影响走单元表同一把尺子，单元数按「折叠影响是不是 noop」分两格。
/// 一个都没碰到 → `None`（这一会话不是这个节点的版本）。
pub fn fold_window(changes: &WindowChanges) -> Option<(UnitVersionImpact, Option<UnitVersionImpact>, usize, usize)> {
    let members = changes.by_unit.values().flatten().copied();
    let impact = fold_window_impact(changes.node, members)?;
    let self_impact = match changes.node {
        RootChange::Untouched => None,
        RootChange::Inserted => Some(UnitVersionImpact::Delivery),
        RootChange::Deleted => Some(UnitVersionImpact::Tombstone),
        RootChange::Modified(operation) => Some(impact_of(operation)),
    };
    let mut touched = 0usize;
    let mut changed = 0usize;
    for (unit, impacts) in &changes.by_unit {
        if unit.is_none() || impacts.is_empty() {
            continue;
        }
        touched += 1;
        if impacts
            .iter()
            .any(|impact| !matches!(impact, OperationImpact::Skip))
        {
            changed += 1;
        }
    }
    Some((impact, self_impact, changed, touched))
}

// 新增和删除只需要归属、类型与存储名，差分已有精确记录地址。
// 仍完整解码并核对身份，任何异常都交由原会话读取路径报告。
struct ChangeRecord {
    noun: String,
    name: Option<String>,
    owner: Option<RefNo>,
}

impl ChangeRecord {
    fn read(view: &mut DbView, id: RefNo, pos: RecordPosition) -> Option<Self> {
        if id.dbno() != view.descriptor().db_mark {
            return None;
        }
        let record = read_record(view.pages_mut(), pos.page, pos.offset_words).ok()?;
        if record.refno != id {
            return None;
        }
        let mut parsed = ParsedElement::parse_as(&record.bytes, view.text_format()).ok()?;
        if parsed.refno != id {
            return None;
        }
        resolve_hunks(view.pages_mut(), pos.page.ext, &mut parsed).ok()?;
        Some(Self {
            noun: e3d_attlib::db1_dehash(parsed.noun_hash)
                .unwrap_or_else(|| format!("0x{:08X}", parsed.noun_hash)),
            name: e3d_io::element_name::stored_name(&parsed),
            owner: parsed.owner.is_valid().then_some(parsed.owner),
        })
    }
}

#[derive(Clone, Copy)]
struct OwnerStep {
    owner: Option<RefNo>,
    is_unit: bool,
}

// 仅复用同一侧的父节点。仍逐层计数，循环、缺失和已找到最近单元时的提前返回与单独上溯一致。
#[derive(Default)]
struct OwnerSteps(HashMap<RefNo, OwnerStep>);

impl OwnerSteps {
    fn ascend(
        &mut self,
        side: &Arc<DbSet>,
        start: RefNo,
        node: RefNo,
        unit_types: &[String],
        record: Option<&ChangeRecord>,
    ) -> Result<(bool, Option<RefNo>), String> {
        let mut here = start;
        let mut in_subtree = false;
        let mut unit = None;
        for depth in 0..MAX_OWNER_DEPTH {
            in_subtree |= here == node;
            if in_subtree && unit.is_some() {
                return Ok((true, unit));
            }
            let step = match (self.0.get(&here), record.filter(|_| depth == 0)) {
                (Some(step), _) => *step,
                (None, Some(record)) => OwnerStep {
                    is_unit: is_delivery_unit_noun(&record.noun, unit_types),
                    owner: record.owner,
                },
                (None, None) => {
                    let element = side.element(here);
                    let noun = element.element_type().map_err(|e| {
                        let field = if unit.is_none() { "类型" } else { " owner " };
                        format!("读 {} 的{field}失败: {e}", refno_text(here))
                    })?;
                    let step = OwnerStep {
                        is_unit: is_delivery_unit_noun(&noun, unit_types),
                        owner: element.owner()
                            .map_err(|e| format!("读 {} 的 owner 失败: {e}", refno_text(here)))?
                            .map(|owner| owner.refno()),
                    };
                    if depth > 0 {
                        self.0.insert(here, step);
                    }
                    step
                }
            };
            if unit.is_none() && step.is_unit {
                unit = Some(here);
            }
            if in_subtree && unit.is_some() {
                return Ok((true, unit));
            }
            let Some(owner) = step.owner else {
                return Ok((in_subtree, unit));
            };
            here = owner;
        }
        Err(format!("从 {} 上溯 {MAX_OWNER_DEPTH} 层还没到 WORLD，按不在子树、解不到单元处理", refno_text(start)))
    }
}

// 小窗口先沿两个保存各自的索引根检查 OWNER。只在能证明整窗无关时跳过打开 DbSet。
// 任何坏记录、跨库、超深链或不确定的祖先都回到原先的完整分类。
fn unaffected_window(
    view: &mut DbView,
    from: &SessionPage,
    to: &SessionPage,
    node: RefNo,
    changes: &[IndexCandidate],
) -> Option<bool> {
    for (page, before) in [(from, true), (to, false)] {
        let mut parents = HashMap::<RefNo, Option<RefNo>>::new();
        let mut walk = |start: RefNo, pos: Option<RecordPosition>, ancestors: bool| {
            let mut here = start;
            for depth in 0..MAX_OWNER_DEPTH {
                if !ancestors && here == node {
                    return Some(false);
                }
                if ancestors && changes.iter().any(|c| c.refno() == here) {
                    return Some(false);
                }
                let parent = if let Some(parent) = parents.get(&here) {
                    *parent
                } else {
                    let at = match pos.filter(|_| depth == 0) {
                        Some(at) => at,
                        None => {
                            let found = IndexCursor::at_root(view.pages_mut(), page.index_root)
                                .seek(here).ok()?.found;
                            if ancestors && depth == 0 && found.is_none() {
                                return Some(true);
                            }
                            found?.position()
                        }
                    };
                    let owner = ChangeRecord::read(view, here, at)?.owner;
                    parents.insert(here, owner);
                    owner
                };
                let Some(owner) = parent else { return Some(true) };
                here = owner;
            }
            None
        };
        if !before && !walk(node, None, true)? {
            return Some(false);
        }
        for change in changes {
            let at = match (before, change) {
                (true, IndexCandidate::Deleted { base, .. } | IndexCandidate::Modified { base, .. }) => base,
                (false, IndexCandidate::Inserted { target, .. } | IndexCandidate::Modified { target, .. }) => target,
                _ => continue,
            };
            if !walk(change.refno(), Some(*at), false)? {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn compute_table(
    service: &E3dModelService,
    source_file: &Path,
    fingerprint: &str,
    dbnum: u32,
    node: RefNo,
    scope: DiffScope,
    since_sesno: Option<u32>,
    attributes: Option<&ElementAttributeService>,
) -> Result<NodeVersionTable, UnitVersionsError> {
    let started = Instant::now();
    let session_error = |e: e3d_io::E3dReaderError| {
        UnitVersionsError::new("SESSION_TIME_UNAVAILABLE", format!("{}: {e}", source_file.display()))
    };
    let mut view = DbView::open(source_file).map_err(session_error)?;
    if view.descriptor().db_mark != dbnum {
        return Err(UnitVersionsError::new("SOURCE_CHANGED", "历史数据库身份不匹配"));
    }
    let mut chain = view.walk_sessions().map_err(session_error)?;
    chain.reverse();
    let mut diff_time = Duration::ZERO;
    let mut scope_time = Duration::ZERO;
    let mut classify_time = Duration::ZERO;
    let latest = chain.last().map(|stamp| stamp.sesno).ok_or_else(|| {
        UnitVersionsError::new("SESSION_NOT_FOUND", format!("{} 的会话链是空的", source_file.display()))
    })?;
    let chain_index: HashMap<u32, usize> = chain
        .iter()
        .enumerate()
        .map(|(position, stamp)| (stamp.sesno, position))
        .collect();
    let (start_position, mut previous) = resolve_tail_start(&chain_index, since_sesno, dbnum)?;
    let unit_types = configured_delivery_unit_types();
    let mut sets = SessionSets::open(service, dbnum)?;
    let mut warnings: Vec<String> = Vec::new();
    let mut stats = NodeVersionStats { sessions: chain.len(),..NodeVersionStats::default() };
    let mut noun: Option<String> = None;
    // 最后一个「节点还在」的会话：解它自己的所属单元在那一会话上做（节点已被删也解得出）
    let mut last_alive: Option<u32> = None;
    let mut versions: Vec<NodeVersion> = Vec::new();
    let mut chain_positions: Vec<usize> = Vec::new();

    let read_noun = |set: &Arc<DbSet>| -> Result<String, UnitVersionsError> {
        set.element(node).element_type().map_err(|e| {
            UnitVersionsError::new("SESSION_NOT_FOUND", format!("读 {} 的类型失败: {e}", refno_text(node)))
        })
    };

    for (position, page) in chain.iter().enumerate().skip(start_position) {
        let current = page.sesno;
        let mut records = RecordSummary::default();
        if started.elapsed() > COMPUTE_BUDGET {
            return Err(UnitVersionsError::new(
                "COMPUTATION_TIMEOUT",
                format!(
                    "dbnum {dbnum} 节点 {} 的版本表（{scope:?}）算到会话 {current} 已超过 {} s，放弃",
                    refno_text(node),
                    COMPUTE_BUDGET.as_secs()
                ),
            ));
        }
        let folded = match previous {
            // 链头：没有基会话，能问的只有「节点在不在」——在就是它出现的那一版，子树里的单元一并算「出现」
            None => {
                let set = sets.at(current)?;
                let exists = set.element(node).exists().map_err(|e| {
                    UnitVersionsError::new(
                        "SESSION_NOT_FOUND",
                        format!("查 {} 在会话 {current} 是否存在失败: {e}", refno_text(node)),
                    )
                })?;
                if exists {
                    noun = Some(read_noun(&set)?);
                    last_alive = Some(current);
                    let (units, walked) = match scope {
                        DiffScope::SelfOnly => (
                            usize::from(resolve_unit_root(&set, node, &unit_types).ok().flatten().is_some()),
                            0,
                        ),
                        DiffScope::Subtree => {
                            let (units, walked, complete) = count_units_in_subtree(&set, node, &unit_types);
                            if !complete {
                                warnings.push(format!(
                                    "链头会话 {current}：子树太大没数完，单元数只算到已枚举的部分"
                                ));
                            }
                            // 节点自己在单元里但不是单元根时，「出现」的单元是它所属的那一个
                            let units = if units == 0 {
                                usize::from(resolve_unit_root(&set, node, &unit_types).ok().flatten().is_some())
                            } else {
                                units
                            };
                            (units, walked)
                        }
                    };
                    records.changed_nodes = 1;
                    stats.head_subtree_elements = walked;
                    Some((UnitVersionImpact::Delivery, Some(UnitVersionImpact::Delivery), units, units))
                } else {
                    None
                }
            }
            Some(base) => {
                let diff_started = Instant::now();
                let candidates = cached_window(
                    dbnum, fingerprint, &mut view, &chain[position - 1], page,
                )?;
                diff_time += diff_started.elapsed();
                if candidates.is_empty() {
                    previous = Some(current);
                    continue;
                }
                stats.windows_with_changes += 1;
                stats.candidates += candidates.len();
                // `self` 下候选先按 refno 粗筛，一窗没有它就不建会话集
                if matches!(scope, DiffScope::SelfOnly)
                    && !candidates
                        .iter()
                        .any(|candidate| candidate.refno() == node)
                {
                    previous = Some(current);
                    continue;
                }
                if matches!(scope, DiffScope::Subtree) && candidates.len() <= 128 {
                    let started = Instant::now();
                    let unrelated = unaffected_window(&mut view, &chain[position - 1], page, node, &candidates);
                    scope_time += started.elapsed();
                    if unrelated == Some(true) {
                        previous = Some(current);
                        continue;
                    }
                }
                let target = sets.at(current)?;
                let base_set = sets.at(base)?;
                // #323：`scope=subtree` 下若严格祖先（如 ZONE / STRU / FRMW / SITE）改了位姿或 OWNER，
                let strict_ancestors = if matches!(scope, DiffScope::Subtree) {
                    strict_ancestors_of(&target, node)
                } else {
                    Vec::new()
                };
                let mut node_unit_root_cached: Option<Option<RefNo>> = None;
                let mut changes = WindowChanges::new();
                let mut old_steps = OwnerSteps::default();
                let mut new_steps = OwnerSteps::default();
                for candidate in candidates.iter() {
                    let other = candidate.refno();
                    // 变化那一侧：删除看 S 端，其余看 T 端
                    let (side, steps) = match candidate {
                        IndexCandidate::Deleted { .. } => (&base_set, &mut old_steps),
                        _ => (&target, &mut new_steps),
                    };
                    let scope_started = Instant::now();
                    let direct = match (scope, candidate) {
                        (DiffScope::Subtree, IndexCandidate::Inserted { target: pos, .. }
                            | IndexCandidate::Deleted { base: pos, .. }) => ChangeRecord::read(&mut view, other, *pos),
                        _ => None,
                    };
                    let (in_scope, unit) = match scope {
                        DiffScope::SelfOnly => {
                            if other != node {
                                (false, None)
                            } else {
                                match resolve_unit_root(side, node, &unit_types) {
                                    Ok(unit) => (true, unit.map(|(id, _)| id)),
                                    Err(reason) => {
                                        warnings.push(format!(
                                            "会话 {current}：解节点所属单元失败：{reason}"
                                        ));
                                        (true, None)
                                    }
                                }
                            }
                        }
                        DiffScope::Subtree => match steps.ascend(side, other, node, &unit_types, direct.as_ref()) {
                            Ok(answer) => answer,
                            Err(reason) => {
                                warnings.push(format!("会话 {current}：{reason}"));
                                (false, None)
                            }
                        },
                    };
                    // Modified records can leave the selected subtree. Resolve both
                    // endpoints and keep the old unit for an outgoing member.
                    let old_unit = if matches!(scope, DiffScope::Subtree)
                        && matches!(candidate, IndexCandidate::Modified { .. })
                    {
                        match old_steps.ascend(&base_set, other, node, &unit_types, None) {
                            Ok((true, old)) => Some(old),
                            Ok((false, _)) => None,
                            Err(reason) => {
                                warnings.push(format!("会话 {base}：{reason}"));
                                None
                            }
                        }
                    } else { None };
                    if let Some(old_root) = old_unit {
                        if !in_scope || old_root != unit {
                            changes.push(old_root, OperationImpact::Regen);
                        }
                    }
                    let mut index_change = |kind| -> Result<(), UnitVersionsError> {
                        if let Some(reader) = attributes {
                            let key = match &direct {
                                Some(record) => RecordKey {
                                    refno: format!("{}_{}", other.word0, other.word1),
                                    noun: record.noun.clone(),
                                    name: record.name.clone(),
                                    kind,
                                    attributes: Vec::new(),
                                },
                                None => record_key(
                                    reader, &sets, (&base_set, base), (&target, current), other, kind,
                                )?,
                            };
                            records.change_keys.push(key);
                        }
                        Ok(())
                    };
                    if !in_scope && old_unit.is_some() {
                        index_change(ChangeKind::Left)?;
                        records.changed_nodes += 1;
                        stats.in_scope += 1;
                        scope_time += scope_started.elapsed();
                        continue;
                    }
                    scope_time += scope_started.elapsed();
                    if !in_scope {
                        if matches!(scope, DiffScope::Subtree)
                            && matches!(candidate, IndexCandidate::Modified { .. })
                            && strict_ancestors.contains(&other)
                        {
                            let classify_started = Instant::now();
                            let ancestor_moved =
                                match ancestor_placement_changed(&base_set, &target, other) {
                                    Ok(moved) => moved,
                                    Err(reason) => {
                                        warnings.push(format!(
                                            "会话 {current} 祖先 {}：{reason}，按影响位姿记",
                                            refno_text(other)
                                        ));
                                        true
                                    }
                                };
                            classify_time += classify_started.elapsed();
                            if ancestor_moved {
                                stats.in_scope += 1;
                                if noun.is_none() {
                                    noun = read_noun(&target).ok();
                                }
                                last_alive = Some(current);
                                let unit_root = *node_unit_root_cached.get_or_insert_with(|| {
                                    match resolve_unit_root(&target, node, &unit_types) {
                                        Ok(found) => found.map(|(root, _)| root),
                                        Err(reason) => {
                                            warnings.push(format!(
                                                "会话 {current}：解节点所属单元失败：{reason}"
                                            ));
                                            None
                                        }
                                    }
                                });
                                changes.push(unit_root, OperationImpact::TransformOnly);
                            }
                        }
                        continue;
                    }
                    stats.in_scope += 1;
                    let unit_root = unit;
                    let classify_started = Instant::now();
                    match candidate {
                        IndexCandidate::Inserted { .. } => {
                            index_change(ChangeKind::Added)?;
                            records.changed_nodes += 1;
                            if other == node {
                                changes.node = RootChange::Inserted;
                                if noun.is_none() {
                                    noun = Some(read_noun(&target)?);
                                }
                                last_alive = Some(current);
                            }
                            changes.push(unit_root, OperationImpact::Regen);
                        }
                        IndexCandidate::Deleted { .. } => {
                            index_change(ChangeKind::Deleted)?;
                            records.changed_nodes += 1;
                            if other == node {
                                changes.node = RootChange::Deleted;
                                if noun.is_none() {
                                    noun = read_noun(&base_set).ok();
                                }
                                if last_alive.is_none() {
                                    last_alive = Some(base);
                                }
                            }
                            changes.push(unit_root, OperationImpact::Regen);
                        }
                        IndexCandidate::Modified { .. } => {
                            if other == node {
                                if noun.is_none() {
                                    noun = read_noun(&target).ok();
                                }
                                last_alive = Some(current);
                            }
                            let moved = matches!(scope, DiffScope::Subtree)
                                && old_unit != Some(unit_root);
                            let owner_changed = attributes.is_some() && base_set.element(other).owner()
                                .map_err(|e| UnitVersionsError::new("HISTORY_INCOMPLETE", e))?.map(|v| v.refno())
                                != target.element(other).owner()
                                .map_err(|e| UnitVersionsError::new("HISTORY_INCOMPLETE", e))?.map(|v| v.refno());
                            let operation = match modified_record(&base_set, &target, other, current) {
                                // Direct UDA edits belong on the attribute timeline.
                                // The normal model query still schedules regeneration.
                                Ok(Some(record)) if attributes.is_some() && !moved && !owner_changed && record.uda_only => {
                                    index_change(ChangeKind::Metadata)?;
                                    records.changed_nodes += 1;
                                    records.metadata_nodes += 1;
                                    classify_time += classify_started.elapsed();
                                    continue;
                                }
                                Ok(record) => record.map(|v| v.impact),
                                Err(reason) => {
                                    warnings.push(format!(
                                        "会话 {current} {}：{reason}，按重生成记",
                                        refno_text(other)
                                    ));
                                    Some(OperationImpact::Regen)
                                }
                            };
                            if let Some(operation) = if moved || owner_changed { Some(OperationImpact::Regen) } else { operation } {
                                index_change(if matches!(scope, DiffScope::Subtree) && old_unit.is_none() {
                                    ChangeKind::Entered
                                } else if owner_changed { ChangeKind::Reparented }
                                else if matches!(operation, OperationImpact::Skip) { ChangeKind::Metadata }
                                else { ChangeKind::Modified })?;
                                records.changed_nodes += 1;
                                if matches!(operation, OperationImpact::Skip) {
                                    records.metadata_nodes += 1;
                                }
                                if other == node {
                                    changes.node = RootChange::Modified(operation);
                                }
                                changes.push(unit_root, operation);
                            } else if let Some(reader) = attributes {
                                if has_visible_change(reader, &sets, (&base_set, base), (&target, current), other)? {
                                    index_change(ChangeKind::Metadata)?;
                                    records.changed_nodes += 1;
                                    records.metadata_nodes += 1;
                                }
                            }
                        }
                    }
                    classify_time += classify_started.elapsed();
                }
                if changes.is_empty() {
                    None
                } else {
                    fold_window(&changes)
                }
            }
        };
        // Keep attribute-only saves off the model clock. Folding them into
        // WindowChanges would incorrectly change unit watermarks and counts.
        let folded = folded.or_else(|| {
            records.attribute_only = records.metadata_nodes > 0;
            records.attribute_only.then_some((UnitVersionImpact::Noop, None, 0, 0))
        });
        if let Some((impact, self_impact, units_changed, units_touched)) = folded {
            let stamp = SessionStamp::from_page(page);
            versions.push(NodeVersion {
                sesno: current,
                session_time: stamp.rfc3339(),
                records: attributes.map(|_| RecordSummary {
                    user: stamp.user.clone(),
                    comment: stamp.comment.clone(),
                    ..records
                }),
                impact,
                self_impact,
                units_changed,
                units_touched,
            });
            chain_positions.push(position);
        }
        previous = Some(current);
    }

    // 节点在整条链上一次都没出现在候选里、链头也不在：最新会话还在就是「存在但没变过」（空表），否则 404
    let noun = match noun {
        Some(noun) => noun,
        None => {
            let set = sets.at(latest)?;
            let exists = set.element(node).exists().map_err(|e| {
                UnitVersionsError::new(
                    "SESSION_NOT_FOUND",
                    format!("查 {} 在会话 {latest} 是否存在失败: {e}", refno_text(node)),
                )
            })?;
            if !exists {
                // 尾段里没见到这个节点且最新会话也不存在：可能是 since_sesno 之前已删的历史节点，退回全链核实保持 100% 同口径
                if since_sesno.is_some() {
                    return compute_table(service, source_file, fingerprint, dbnum, node, scope, None, attributes);
                }
                return Err(UnitVersionsError::new(
                    "REFNO_NOT_FOUND",
                    format!("dbnum {dbnum} 的整条会话链上都没有 {}", refno_text(node)),
                ));
            }
            last_alive = Some(latest);
            read_noun(&set)?
        }
    };

    // 节点自己所属的单元：在「它最后还活着」的那一会话上溯 owner 链
    let mut unit_root = None;
    let mut unit_noun = None;
    if let Some(alive) = last_alive.or(Some(latest)) {
        let set = sets.at(alive)?;
        match resolve_unit_root(&set, node, &unit_types) {
            Ok(Some((root, root_noun))) => {
                unit_root = Some(root);
                unit_noun = Some(root_noun);
            }
            Ok(None) => {}
            Err(reason) => warnings.push(format!("解节点所属单元失败：{reason}")),
        }
    }

    if source_fingerprint(source_file)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", e))? != fingerprint {
        return Err(UnitVersionsError::new("SOURCE_CHANGED", "计算子树历史期间数据源已变化，请重新查询"));
    }
    stats.index_diff_ms = diff_time.as_millis();
    stats.scope_ms = scope_time.as_millis();
    stats.classify_ms = classify_time.as_millis();
    stats.sets_built = sets.built;
    stats.set_build_ms = sets.build_time.as_millis();
    let total = warnings.len();
    if total > MAX_WARNINGS {
        warnings.truncate(MAX_WARNINGS);
        warnings.push(format!("…另有 {} 条告警未列出", total - MAX_WARNINGS));
    }

    Ok(NodeVersionTable {
        dbnum,
        refno: node,
        noun,
        scope,
        unit_root,
        unit_noun,
        file_latest_sesno: latest,
        versions,
        chain_positions,
        chain_index,
        warnings,
        elapsed_ms: started.elapsed().as_millis(),
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(a: u32) -> Option<RefNo> { Some(RefNo::new(24384, a)) }

    #[test]
    fn untouched_window_is_not_a_version() {
        let changes = WindowChanges::new();
        assert!(changes.is_empty());
        assert!(fold_window(&changes).is_none());
    }

    #[test]
    fn subtree_fold_takes_the_heaviest_impact_and_counts_units_two_ways() {
        let mut changes = WindowChanges::new();
        changes.push(unit(1), OperationImpact::Skip);
        changes.push(unit(2), OperationImpact::TransformOnly);
        changes.push(unit(3), OperationImpact::Regen);
        changes.push(None, OperationImpact::Skip);
        let (impact, self_impact, changed, touched) = fold_window(&changes).expect("a version");
        assert_eq!(impact, UnitVersionImpact::Mesh);
        assert_eq!(self_impact, None);
        assert_eq!(changed, 2, "noop 的单元不算「变了」");
        assert_eq!(touched, 3, "但算「动过」");
    }

    #[test]
    fn node_insert_and_delete_override_everything_and_show_in_the_self_column() {
        let mut inserted = WindowChanges::new();
        inserted.node = RootChange::Inserted;
        inserted.push(unit(1), OperationImpact::Regen);
        inserted.push(unit(2), OperationImpact::Skip);
        let (impact, self_impact, changed, touched) = fold_window(&inserted).expect("a version");
        assert_eq!(impact, UnitVersionImpact::Delivery);
        assert_eq!(self_impact, Some(UnitVersionImpact::Delivery));
        assert_eq!((changed, touched), (1, 2));
        let mut deleted = WindowChanges::new();
        deleted.node = RootChange::Deleted;
        let (impact, self_impact, changed, touched) = fold_window(&deleted).expect("a version");
        assert_eq!(impact, UnitVersionImpact::Tombstone);
        assert_eq!(self_impact, Some(UnitVersionImpact::Tombstone));
        assert_eq!((changed, touched), (0, 0));
    }

    #[test]
    fn node_metadata_only_change_is_a_noop_version_with_its_own_column_filled() {
        let mut changes = WindowChanges::new();
        changes.node = RootChange::Modified(OperationImpact::Skip);
        changes.push(unit(7), OperationImpact::Skip);
        let (impact, self_impact, changed, touched) = fold_window(&changes).expect("a version");
        assert_eq!(impact, UnitVersionImpact::Noop);
        assert_eq!(self_impact, Some(UnitVersionImpact::Noop));
        assert_eq!((changed, touched), (0, 1));
    }

    fn table(versions: Vec<(u32, UnitVersionImpact, usize)>, chain: &[u32]) -> NodeVersionTable {
        let chain_index: HashMap<u32, usize> = chain
            .iter()
            .enumerate()
            .map(|(position, sesno)| (*sesno, position))
            .collect();
        let chain_positions = versions
            .iter()
            .map(|(sesno, _, _)| chain_index[sesno])
            .collect();
        NodeVersionTable {
            dbnum: 8000,
            refno: RefNo::new(24384, 22399),
            noun: "SITE".to_owned(),
            scope: DiffScope::Subtree,
            unit_root: None,
            unit_noun: None,
            file_latest_sesno: *chain.last().unwrap(),
            versions: versions
                .into_iter()
                .map(|(sesno, impact, units)| NodeVersion {
                    sesno,
                    session_time: None,
                    impact,
                    self_impact: None,
                    units_changed: units,
                    units_touched: units,
                    records: None,
                })
                .collect(),
            chain_positions,
            chain_index,
            warnings: Vec::new(),
            elapsed_ms: 0,
            stats: NodeVersionStats::default(),
        }
    }

    #[test]
    fn since_sesno_slices_by_chain_order_and_limit_truncates_the_tail() {
        let chain = [1, 5, 7, 9, 12];
        let table = table(
            vec![
                (1, UnitVersionImpact::Delivery, 3),
                (7, UnitVersionImpact::Mesh, 1),
                (12, UnitVersionImpact::Placement, 2),
            ],
            &chain,
        );
        let all = slice_table(&table, None, None, false).expect("full table");
        assert_eq!(all.refno, "24384/22399");
        assert_eq!(all.scope, DiffScope::Subtree);
        assert_eq!(all.unit_root, None);
        assert_eq!(all.versions.len(), 3);
        assert!(!all.truncated);
        let tail = slice_table(&table, Some(5), None, false).expect("sliced table");
        assert_eq!(
            tail.versions.iter().map(|v| v.sesno).collect::<Vec<_>>(),
            vec![7, 12]
        );
        let limited = slice_table(&table, None, Some(1), true).expect("limited table");
        assert!(limited.truncated);
        assert!(limited.cached);
        assert_eq!(limited.versions[0].units_changed, 3);
        let missing = slice_table(&table, Some(6), None, false).expect_err("6 不在链上");
        assert_eq!(missing.code, "SESSION_NOT_FOUND");
    }

    #[test]
    fn resolve_tail_start_skips_prefix_and_rejects_unknown_session() {
        let chain_index: HashMap<u32, usize> = [(1, 0), (5, 1), (7, 2), (12, 3)].into_iter().collect();
        assert_eq!(resolve_tail_start(&chain_index, None, 8000).unwrap(), (0, None));
        assert_eq!(resolve_tail_start(&chain_index, Some(1), 8000).unwrap(), (1, Some(1)));
        assert_eq!(resolve_tail_start(&chain_index, Some(7), 8000).unwrap(), (3, Some(7)));
        assert_eq!(resolve_tail_start(&chain_index, Some(12), 8000).unwrap(), (4, Some(12)));
        let err = resolve_tail_start(&chain_index, Some(6), 8000).expect_err("不在链上");
        assert_eq!(err.code, "SESSION_NOT_FOUND");
    }

    #[test]
    fn tail_only_table_slices_identically_to_full_table_for_since_sesno() {
        let chain = [1, 5, 7, 9, 12];
        let full = table(
            vec![
                (1, UnitVersionImpact::Delivery, 3),
                (7, UnitVersionImpact::Mesh, 1),
                (12, UnitVersionImpact::Placement, 2),
            ],
            &chain,
        );
        let tail_only = table(vec![(7, UnitVersionImpact::Mesh, 1), (12, UnitVersionImpact::Placement, 2),], &chain);
        let from_full = slice_table(&full, Some(5), None, false).expect("full slice");
        let from_tail = slice_table(&tail_only, Some(5), None, false).expect("tail slice");
        assert_eq!(from_tail.versions, from_full.versions);
        assert_eq!(from_tail.truncated, from_full.truncated);
        assert_eq!(from_tail.file_latest_sesno, from_full.file_latest_sesno);
        assert!(SINCE_FASTPATH_ENABLED);
    }

    #[test]
    fn forget_all_tables_clears_full_tail_and_window_diff_caches() {
        let sample = Arc::new(table(vec![(7, UnitVersionImpact::Mesh, 1)], &[1, 7]));
        cache().lock().unwrap().insert((8000, (24384, 1), DiffScope::Subtree, false, "fp".to_owned()), sample.clone());
        assert!(!cache().lock().unwrap().contains_key(&(8000, (24384, 1), DiffScope::Subtree, true, "fp".to_owned())));
        tail_cache().lock().unwrap().insert((8000, (24384, 1), DiffScope::Subtree, true, 1, "fp".to_owned()), sample);
        assert!(!tail_cache().lock().unwrap().contains_key(&(8000, (24384, 1), DiffScope::Subtree, false, 1, "fp".to_owned())));
        window_diff_cache().lock().unwrap().insert((8000, 1, 7, "fp".to_owned()), Arc::new(Vec::new()));
        forget_all_tables();
        assert!(cache().lock().unwrap().is_empty());
        assert!(tail_cache().lock().unwrap().is_empty());
        assert!(window_diff_cache().lock().unwrap().is_empty());
    }

    #[test]
    fn attribute_save_is_pageable_and_does_not_modify_the_model_response() {
        let mut sample = table(vec![(5, UnitVersionImpact::Delivery, 2), (15, UnitVersionImpact::Noop, 0)], &[5, 10, 15]);
        let plain = serde_json::to_value(&sample.versions[0]).unwrap();
        assert!(plain.get("changed_nodes").is_none());
        sample.versions[1].records = Some(RecordSummary {
            changed_nodes: 4, metadata_nodes: 4, attribute_only: true,
            ..RecordSummary::default()
        });
        let tail = slice_table(&sample, Some(10), Some(1), false).unwrap();
        let page = serde_json::to_value(tail).unwrap();
        assert_eq!(page["versions"][0]["sesno"], 15);
        assert_eq!(page["versions"][0]["changed_nodes"], 4);
        assert_eq!(page["versions"][0]["attribute_only"], true);
        assert_eq!(page["versions"][0]["units_changed"], 0);
        assert!(page["versions"][0]["self_impact"].is_null());
    }

    #[test]
    fn report_serializes_with_the_shared_vocabulary() {
        let table = table(vec![(7, UnitVersionImpact::Mesh, 1)], &[1, 7]);
        let report = slice_table(&table, None, None, false).expect("report");
        let json = serde_json::to_value(&report).expect("json");
        assert_eq!(json["scope"], "subtree");
        assert_eq!(json["versions"][0]["impact"], "mesh");
        assert_eq!(json["versions"][0]["self_impact"], serde_json::Value::Null);
        assert_eq!(json["versions"][0]["units_changed"], 1);
        assert!(json.get("warnings").is_none(), "空告警不进回执");
    }

    /// #323（K32 场景）：上级 ZONE 移动时，页面仅装载下级 EQUI 或子图元 BOX——
    #[test]
    fn ancestor_placement_lifts_noop_or_untouched_descendant_to_placement() {
        let mut eq_with_stamp = WindowChanges::new();
        eq_with_stamp.node = RootChange::Modified(OperationImpact::Skip);
        eq_with_stamp.push(unit(33545), OperationImpact::Skip);
        eq_with_stamp.push(unit(33545), OperationImpact::TransformOnly);
        let (impact, self_impact, changed, touched) =
            fold_window(&eq_with_stamp).expect("ancestor move produces a placement version");
        assert_eq!(impact, UnitVersionImpact::Placement);
        assert_eq!(self_impact, Some(UnitVersionImpact::Noop));
        assert_eq!((changed, touched), (1, 1));

        // K32 子件 BOX 自身完全未变，上级 ZONE 挪了 POS → 折为 placement，self 为 None
        let mut untouched_box = WindowChanges::new();
        untouched_box.push(unit(33545), OperationImpact::TransformOnly);
        let (impact, self_impact, changed, touched) =
            fold_window(&untouched_box).expect("ancestor move surfaces on untouched descendant");
        assert_eq!(impact, UnitVersionImpact::Placement);
        assert_eq!(self_impact, None);
        assert_eq!((changed, touched), (1, 1));
        let mut eq_with_mesh = WindowChanges::new();
        eq_with_mesh.node = RootChange::Modified(OperationImpact::Regen);
        eq_with_mesh.push(unit(33545), OperationImpact::Regen);
        eq_with_mesh.push(unit(33545), OperationImpact::TransformOnly);
        let (impact, self_impact, changed, touched) = fold_window(&eq_with_mesh).expect("heavier regen still wins");
        assert_eq!(impact, UnitVersionImpact::Mesh);
        assert_eq!(self_impact, Some(UnitVersionImpact::Mesh));
        assert_eq!((changed, touched), (1, 1));
    }
}
