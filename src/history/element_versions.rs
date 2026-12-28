//! 单个构件的模型版本表（「查看某个构件的所有历史版本，再任选两版对比」）。
//! 与 [`crate::history::unit_versions`] 的分工：那张表回答「这个**最小交付单元**有哪些版本」——
//! `placement` / `noop`。结果只进进程内缓存，键 `(dbnum, refno, 文件指纹)`，重启即丢。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aios_core::pdms_types::RefU64;
use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
use e3d_io::index::IndexCandidate;
use e3d_io::refno::RefNo;
use serde::Serialize;

use aios_e3d_record::db_file_header::session_chain;
use crate::e3d_direct::direct_store::DirectSchema;
use crate::e3d_direct::e3d_collector::read_ele_data;
use crate::e3d_direct::ele_ops::{ EleOperationData, EleOperationDetail, ModifiedElement, diff_ele_data, };
use crate::model_domain::generation_root::{ configured_delivery_unit_types, is_delivery_unit_noun, };
use crate::model_domain::model_impact::{
    OperationImpact, classify_operation_impact, normalize_attribute_name, raw_dchc_code,
};
use crate::model::service::E3dModelService;
use crate::history::historical_model::{source_fingerprint, source_service};
use crate::history::unit_versions::{
    COMPUTE_BUDGET, DEFAULT_LIMIT, MAX_LIMIT, UnitVersionImpact, UnitVersionsError, unit_versions,
};

/// 进程内缓存最多留几张表；满了整体清空（表很小，重算一张的代价才是要省的那个）。
const CACHE_CAPACITY: usize = 64;
/// owner 链上溯的层数上限：库里 owner 成环（历史脏数据）时不至于在这儿转不出来。
const MAX_OWNER_DEPTH: usize = 64;
/// 回执里最多带几条告警，其余折成一句计数。
const MAX_WARNINGS: usize = 20;

/// 构件版本表的一行：同一个会话上，左边是它自己、右边是它所属单元。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ElementVersion {
    pub sesno: u32,
    /// 会话时刻（RFC3339，本地时区）；会话页上解不出时刻为 `null`。
    pub session_time: Option<String>,
    /// 该构件**自身记录**在这一会话的变化；`null` = 它自己没变。
    pub element_impact: Option<UnitVersionImpact>,
    /// **所属单元**在这一会话的折叠影响；`null` = 单元表里没有这一会话（或没解出单元根）。
    pub unit_impact: Option<UnitVersionImpact>,
}

/// 冷算一张表花在哪。与单元表那份的区别：没有归属判断，多一格「并排的单元表花了多久」。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ElementVersionStats {
    /// 链上的会话数
    pub sessions: usize,
    /// 索引差分非空的窗口数
    pub windows_with_changes: usize,
    /// 差分给出的候选总数
    pub candidates: usize,
    /// 候选里就是这个构件的次数
    pub self_hits: usize,
    /// 按会话建过的 `DbSet` 数
    pub sets_built: usize,
    pub index_diff_ms: u128,
    pub set_build_ms: u128,
    /// 并排那张单元表花的时间（命中它自己的缓存时接近 0）
    pub unit_table_ms: u128,
    /// 并排那张单元表给了多少版
    pub unit_versions: usize,
}

/// 整条链算完的全表（缓存单位）。`versions` 按链序（旧 → 新）。
#[derive(Debug, Clone)]
pub struct ElementVersionTable {
    pub dbnum: u32,
    pub refno: RefNo,
    pub noun: String,
    pub unit_root: Option<RefNo>,
    pub unit_noun: Option<String>,
    pub file_latest_sesno: u32,
    pub versions: Vec<ElementVersion>,
    /// 逐版本的链位置（与 `versions` 一一对应），`since_sesno` 按它切。
    chain_positions: Vec<usize>,
    /// 整条链上每个会话的链位置，`since_sesno` 落在没有版本的会话上也能切。
    chain_index: HashMap<u32, usize>,
    pub warnings: Vec<String>,
    pub elapsed_ms: u128,
    pub stats: ElementVersionStats,
}

/// HTTP 回执。
#[derive(Debug, Clone, Serialize)]
pub struct ElementVersionsReport {
    pub dbnum: u32,
    /// `a/b`
    pub refno: String,
    pub noun: String,
    /// 所属最小交付单元根（`a/b`）；owner 链上没有就是 `null`。
    pub unit_root: Option<String>,
    pub unit_noun: Option<String>,
    pub file_latest_sesno: u32,
    pub truncated: bool,
    pub versions: Vec<ElementVersion>,
    /// 这张表是刚算的还是缓存里的
    pub cached: bool,
    pub elapsed_ms: u128,
    pub stats: ElementVersionStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

type CacheKey = (u32, (u32, u32), String);

static TABLE_CACHE: OnceLock<Mutex<HashMap<CacheKey, Arc<ElementVersionTable>>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<CacheKey, Arc<ElementVersionTable>>> {
    TABLE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 测试 / 运维：清掉进程内的构件版本表缓存。
pub fn forget_all_tables() {
    if let Some(cache) = TABLE_CACHE.get() {
        cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}

/// 入口：算（或从缓存取）某构件的版本表并按 `since_sesno` / `limit` 切成回执。
/// 同步、重 I/O（整条链的索引差分），调用方负责 `spawn_blocking`。
pub fn element_versions(
    dbnum: u32,
    refno: RefNo,
    since_sesno: Option<u32>,
    limit: Option<usize>,
) -> Result<ElementVersionsReport, UnitVersionsError> {
    if refno.dbno() != dbnum {
        return Err(UnitVersionsError::new(
            "INVALID_REFNO",
            format!("refno {}/{} 属于 dbnum {}，不是请求的 dbnum {dbnum}", refno.word0, refno.word1, refno.dbno()),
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
    let key: CacheKey = (dbnum, (refno.word0, refno.word1), fingerprint);
    if let Some(table) = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return slice_table(&table, since_sesno, limit, true);
    }
    let table = Arc::new(compute_table(&service, &source_file, dbnum, refno)?);
    {
        let mut guard = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= CACHE_CAPACITY {
            guard.clear();
        }
        guard.insert(key, table.clone());
    }
    slice_table(&table, since_sesno, limit, false)
}

/// 把 `since_sesno` / `limit` 切在全表上（纯函数，回执形状在这里定）。口径与单元表那条一致：
/// `since_sesno` 按链序切、不在链上是 `SESSION_NOT_FOUND`，`limit` 缺省 500 上限 5000、尾部截断。
pub fn slice_table(
    table: &ElementVersionTable,
    since_sesno: Option<u32>,
    limit: Option<usize>,
    cached: bool,
) -> Result<ElementVersionsReport, UnitVersionsError> {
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
    Ok(ElementVersionsReport {
        dbnum: table.dbnum,
        refno: format!("{}/{}", table.refno.word0, table.refno.word1),
        noun: table.noun.clone(),
        unit_root: table
            .unit_root
            .map(|root| format!("{}/{}", root.word0, root.word1)),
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

/// 进程内复用的 `(template_dir, Arc<AttlibData>)`：避免每次 `node_versions` / `element_versions`
/// 请求在 `SessionSets::open` 里重复 `DirectSchema::open_from_env()` + 重新解析 `attlib.dat`（#325）。
pub(crate) fn shared_session_schema() -> Result<(PathBuf, Arc<e3d_attlib::AttlibData>), UnitVersionsError> {
    static SHARED: OnceLock<Result<(PathBuf, Arc<e3d_attlib::AttlibData>), String>> =
        OnceLock::new();
    match SHARED.get_or_init(|| {
        let schema = DirectSchema::shared().map_err(|e| format!("{e:#}"))?;
        let template_dir = schema.template_dir().to_path_buf();
        let attlib_path = template_dir.join("attlib.dat");
        let attlib = e3d_attlib::AttlibData::parse_file(&attlib_path)
            .map_err(|e| format!("解析 attlib {} 失败: {e}", attlib_path.display()))?;
        Ok((template_dir, Arc::new(attlib)))
    }) {
        Ok((dir, attlib)) => Ok((dir.clone(), Arc::clone(attlib))),
        Err(message) => Err(UnitVersionsError::new("SOURCE_NOT_FOUND", message)),
    }
}

/// 会话钉死的单库 `DbSet`，按需建、只留最近两端。
pub(crate) struct SessionSets {
    attlib: Arc<e3d_attlib::AttlibData>,
    file: PathBuf,
    template: PathBuf,
    db_type: String,
    dbnum: u32,
    sets: HashMap<u32, Arc<DbSet>>,
    pub(crate) built: usize,
    pub(crate) build_time: Duration,
}

impl SessionSets {
    /// 这个池对应的库文件与类型，按 `sesno` 钉成属性面板那套渲染器要的 `PinnedRead`
    pub(crate) fn pin(&self, sesno: u32) -> crate::e3d_direct::element_attributes::PinnedRead {
        crate::e3d_direct::element_attributes::PinnedRead {
            dbnum: self.dbnum as i32,
            db_type: self.db_type.clone(),
            file: self.file.clone(),
            sesno,
        }
    }

    pub(crate) fn open(service: &E3dModelService, dbnum: u32) -> Result<Self, UnitVersionsError> {
        let (file, db_type) = service
            .source_pin(dbnum)
            .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
        let (template_dir, attlib) = shared_session_schema()?;
        let template = template_file_for(&template_dir, &db_type).map_err(|e| {
            UnitVersionsError::new("SOURCE_NOT_FOUND", format!("库类型 {db_type} 找不到模板: {e}"))
        })?;
        Ok(Self {
            attlib,
            file,
            template,
            db_type,
            dbnum,
            sets: HashMap::new(),
            built: 0,
            build_time: Duration::ZERO,
        })
    }

    pub(crate) fn attach(&self, set: &Arc<DbSet>, sesno: u32) -> Result<(), UnitVersionsError> {
        let actual = set.add_db(DbFilePin {
            file: self.file.clone(), template: self.template.clone(),
            db_type: Some(self.db_type.clone()), sesno: Some(sesno),
        }).map_err(|e| map_session_open_error(self.dbnum, sesno, &e))?;
        if actual != self.dbnum {
            return Err(UnitVersionsError::new("SOURCE_CHANGED", "历史数据库身份不匹配"));
        }
        Ok(())
    }

    pub(crate) fn at(&mut self, sesno: u32) -> Result<Arc<DbSet>, UnitVersionsError> {
        if let Some(set) = self.sets.get(&sesno) {
            return Ok(set.clone());
        }
        let started = Instant::now();
        let set = open_pinned_session_with_retry(
            self.attlib.clone(),
            &self.file,
            &self.template,
            &self.db_type,
            self.dbnum,
            sesno,
        )?;
        let set = Arc::new(set);
        self.built += 1;
        self.build_time += started.elapsed();
        if self.sets.len() >= 2 {
            let oldest = self.sets.keys().copied().min();
            if let Some(oldest) = oldest.filter(|candidate| *candidate != sesno) {
                self.sets.remove(&oldest);
            }
        }
        self.sets.insert(sesno, set.clone());
        Ok(set)
    }
}

/// E3D 存盘 / 退出瞬间文件正在写时，按会话打开冻结快照会报 `source changed while opening`；
/// 短退避重试三次（共 850 ms），绝大多数写入重叠在进程内直接消化；持续在写时回 503 `SOURCE_CHANGED`（#321）。
const SOURCE_CHANGED_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
];

pub(crate) fn is_source_changed_text(text: &str) -> bool {
    text.contains("source changed while opening")
}

pub(crate) fn is_source_changed_db_error(error: &e3d_io::DbElementError) -> bool {
    match error {
        e3d_io::DbElementError::Open { detail, .. } => is_source_changed_text(detail),
        _ => is_source_changed_text(&error.to_string()),
    }
}

fn session_open_error_detail(error: &e3d_io::DbElementError) -> String {
    match error {
        e3d_io::DbElementError::Open { detail, .. } => detail.clone(),
        e3d_io::DbElementError::DbTypeMismatch {
            expected, actual, ..
        } => format!("库类型不匹配（期望 {expected}，实际 {actual}）"),
        other => other.to_string(),
    }
}

fn map_session_open_error(dbnum: u32, sesno: u32, error: &e3d_io::DbElementError) -> UnitVersionsError {
    if is_source_changed_db_error(error) {
        UnitVersionsError::new("SOURCE_CHANGED", format!("打开 dbnum {dbnum} 会话 {sesno} 时库文件正在写入，请稍后重试"))
    } else {
        UnitVersionsError::new(
            "SESSION_NOT_FOUND",
            format!("以会话 {sesno} 打开 dbnum {dbnum} 失败: {}", session_open_error_detail(error)),
        )
    }
}

fn open_with_retry_delays<T, F>(
    dbnum: u32,
    sesno: u32,
    delays: &[Duration],
    mut attempt: F,
) -> Result<T, UnitVersionsError>
where
    F: FnMut() -> Result<T, e3d_io::DbElementError>,
{
    let mut attempt_idx = 0usize;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if is_source_changed_db_error(&error) && attempt_idx < delays.len() {
                    let delay = delays[attempt_idx];
                    attempt_idx += 1;
                    if !delay.is_zero() {
                        std::thread::sleep(delay);
                    }
                    continue;
                }
                return Err(map_session_open_error(dbnum, sesno, &error));
            }
        }
    }
}

pub(crate) fn open_pinned_session_with_retry(
    attlib: Arc<e3d_attlib::AttlibData>,
    file: &Path,
    template: &Path,
    db_type: &str,
    dbnum: u32,
    sesno: u32,
) -> Result<DbSet, UnitVersionsError> {
    open_with_retry_delays(dbnum, sesno, &SOURCE_CHANGED_RETRY_DELAYS, || {
        let set = DbSet::new(attlib.clone())
            .with_element_cache_limit(crate::options::mdb_read_cache_max_entries());
        set.add_db(DbFilePin {
            file: file.to_path_buf(),
            template: template.to_path_buf(),
            db_type: Some(db_type.to_owned()),
            sesno: Some(sesno),
        })?;
        Ok(set)
    })
}

/// 元素级影响 → 版本词表。与单元表折叠用的是同一把尺子，只是这里没有「折叠」可言。
pub(crate) fn impact_of(operation: OperationImpact) -> UnitVersionImpact {
    match operation {
        OperationImpact::Regen => UnitVersionImpact::Mesh,
        OperationImpact::TransformOnly => UnitVersionImpact::Placement,
        OperationImpact::Skip => UnitVersionImpact::Noop,
    }
}

/// 一个被修改元素在这一窗的影响：两端各读一次终态、差分、走生成路同一把尺子。
/// 差分为空（原样重写换页）是 `None`——那不是它的一版。
pub(crate) fn modified_impact(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    refno: RefNo,
    sesno: u32,
) -> Result<Option<OperationImpact>, String> {
    Ok(modified_record(base, target, refno, sesno)?.map(|record| record.impact))
}

/// Keep the direct edit separate from the generator's conservative handling
/// of unknown UDA dependencies. Only the history UI uses the direct edit.
pub(crate) struct RecordImpact {
    pub impact: OperationImpact,
    pub uda_only: bool,
}

fn only_uda_fields(m: &ModifiedElement) -> bool {
    m.children_changed.is_none()
        && m.added_attrs.is_empty()
        && m.deleted_attrs.is_empty()
        && m.modified_attrs.is_empty()
        && m.added_explicit_attrs.is_empty()
        && m.deleted_explicit_attrs.is_empty()
        && m.modified_explicit_attrs.is_empty()
        && !(m.added_uda_attrs.is_empty()
            && m.deleted_uda_attrs.is_empty()
            && m.modified_uda_attrs.is_empty())
}

pub(crate) fn modified_record(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    refno: RefNo,
    sesno: u32,
) -> Result<Option<RecordImpact>, String> {
    let key = RefU64::from_two_nums(refno.word0, refno.word1);
    let before = read_ele_data(base, key).map_err(|e| format!("{e:#}"))?;
    let after = read_ele_data(target, key).map_err(|e| format!("{e:#}"))?;
    Ok(match (before, after) {
        (Some(before), Some(after)) => diff_ele_data(&before, &after).map(|modified| {
            let uda_only = before.owner == after.owner && only_uda_fields(&modified);
            let op = EleOperationData::new(key, sesno, EleOperationDetail::Modified(modified));
            RecordImpact { impact: classify_operation_impact(&op), uda_only }
        }),
        // A missing endpoint is never evidence of a UDA-only edit.
        _ => Some(RecordImpact { impact: OperationImpact::Regen, uda_only: false }),
    })
}

/// owner 链上溯解出所属最小交付单元根；构件自己就是单元根时返回它自己。
pub(crate) fn resolve_unit_root(
    set: &Arc<DbSet>,
    refno: RefNo,
    unit_types: &[String],
) -> Result<Option<(RefNo, String)>, String> {
    let mut current = set.element(refno);
    for _ in 0..MAX_OWNER_DEPTH {
        let noun = current
            .element_type()
            .map_err(|e| format!("读 {:?} 的类型失败: {e}", current.refno()))?;
        if is_delivery_unit_noun(&noun, unit_types) {
            return Ok(Some((current.refno(), noun)));
        }
        let Some(owner) = current
            .owner()
            .map_err(|e| format!("读 {:?} 的 owner 失败: {e}", current.refno()))?
        else {
            return Ok(None);
        };
        current = owner;
    }
    Err(format!("从 {}/{} 上溯 {MAX_OWNER_DEPTH} 层还没到交付单元根，按解不到处理", refno.word0, refno.word1))
}

/// 返回 `node` 在 `set` 中的全部严格祖先（不含 `node` 自身，沿 `owner` 向上至 `WORL`）。
pub(crate) fn strict_ancestors_of(set: &Arc<DbSet>, node: RefNo) -> Vec<RefNo> {
    let element = set.element(node);
    if !element.exists().unwrap_or(false) {
        return Vec::new();
    }
    let mut ancestors = Vec::new();
    let mut current = element;
    for _ in 0..MAX_OWNER_DEPTH {
        let Ok(Some(owner)) = current.owner() else {
            break;
        };
        let owner_refno = owner.refno();
        if owner_refno == node || ancestors.contains(&owner_refno) {
            break;
        }
        ancestors.push(owner_refno);
        current = owner;
    }
    ancestors
}

/// 严格祖先（如 `SITE` / `ZONE` / `STRU` / `FRMW` / `SBFR` / `EQUI`）的修改是否会改变其下级
pub(crate) fn modified_element_affects_descendant_placement(modified: &ModifiedElement) -> bool {
    let attr_names = modified
        .added_attrs
        .keys()
        .chain(modified.deleted_attrs.keys())
        .chain(modified.modified_attrs.keys())
        .chain(modified.added_explicit_attrs.keys())
        .chain(modified.deleted_explicit_attrs.keys()).chain(modified.modified_explicit_attrs.keys());
    attr_names.into_iter().any(|name| {
        raw_dchc_code(name) == Some(3) || normalize_attribute_name(name) == "OWNER"
    })
}

/// 检查严格祖先 `ancestor` 在 `base → target` 这一窗中是否改变了下级节点的世界位姿（#323）。
pub(crate) fn ancestor_placement_changed(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    ancestor: RefNo,
) -> Result<bool, String> {
    let key = RefU64::from_two_nums(ancestor.word0, ancestor.word1);
    let before = read_ele_data(base, key).map_err(|e| format!("{e:#}"))?;
    let after = read_ele_data(target, key).map_err(|e| format!("{e:#}"))?;
    Ok(match (before, after) {
        (Some(before), Some(after)) => {
            if before.owner != after.owner {
                true
            } else {
                diff_ele_data(&before, &after)
                    .is_some_and(|modified| modified_element_affects_descendant_placement(&modified))
            }
        }
        // 一端读不到：保守按影响下级位姿记，不静默丢掉重载信号
        _ => true,
    })
}

/// 把「构件自己的版本」与「所属单元的版本」并成一条时间线（纯函数，两列的空值语义在这里定）。
fn merge_timeline(
    chain: &[(u32, Option<String>)],
    own: &HashMap<u32, UnitVersionImpact>,
    unit: &HashMap<u32, UnitVersionImpact>,
) -> (Vec<ElementVersion>, Vec<usize>) {
    let mut versions = Vec::new();
    let mut positions = Vec::new();
    for (position, (sesno, session_time)) in chain.iter().enumerate() {
        let element_impact = own.get(sesno).copied();
        let unit_impact = unit.get(sesno).copied();
        if element_impact.is_none() && unit_impact.is_none() {
            continue;
        }
        versions.push(ElementVersion {
            sesno: *sesno,
            session_time: session_time.clone(),
            element_impact,
            unit_impact,
        });
        positions.push(position);
    }
    (versions, positions)
}

fn compute_table(
    service: &E3dModelService,
    source_file: &Path,
    dbnum: u32,
    refno: RefNo,
) -> Result<ElementVersionTable, UnitVersionsError> {
    let started = Instant::now();
    let chain: Vec<(u32, Option<String>)> = session_chain(source_file)
        .map_err(|e| UnitVersionsError::new("SESSION_TIME_UNAVAILABLE", format!("{e:#}")))?
        .into_iter()
        .map(|stamp| (stamp.sesno, stamp.rfc3339()))
        .collect();
    let latest = chain.last().map(|(sesno, _)| *sesno).ok_or_else(|| {
        UnitVersionsError::new("SESSION_NOT_FOUND", format!("{} 的会话链是空的", source_file.display()))
    })?;
    let mut sets = SessionSets::open(service, dbnum)?;
    let mut warnings = Vec::new();
    let mut stats = ElementVersionStats { sessions: chain.len(),..ElementVersionStats::default() };
    let mut own: HashMap<u32, UnitVersionImpact> = HashMap::new();
    let mut noun: Option<String> = None;
    // 最后一个「它还在」的会话：owner 链上溯在那一会话上做（构件已被删也解得出单元根）
    let mut last_alive: Option<u32> = None;
    let mut previous: Option<u32> = None;

    for (sesno, _) in chain.iter() {
        let current = *sesno;
        if started.elapsed() > COMPUTE_BUDGET {
            return Err(UnitVersionsError::new(
                "COMPUTATION_TIMEOUT",
                format!(
                    "dbnum {dbnum} 构件 {}/{} 的版本表算到会话 {current} 已超过 {} s，放弃",
                    refno.word0,
                    refno.word1,
                    COMPUTE_BUDGET.as_secs()
                ),
            ));
        }
        match previous {
            // 链头：没有基会话，能问的只有「它在不在」——在就是它出现的那一版
            None => {
                let set = sets.at(current)?;
                let element = set.element(refno);
                let exists = element.exists().map_err(|e| {
                    UnitVersionsError::new("SESSION_NOT_FOUND", format!("查 {refno:?} 在会话 {current} 是否存在失败: {e}"))
                })?;
                if exists {
                    if noun.is_none() {
                        noun = Some(element.element_type().map_err(|e| {
                            UnitVersionsError::new("SESSION_NOT_FOUND", format!("读 {refno:?} 的类型失败: {e}"))
                        })?);
                    }
                    last_alive = Some(current);
                    own.insert(current, UnitVersionImpact::Delivery);
                }
            }
            Some(base) => {
                let diff_started = Instant::now();
                let window = e3d_model::increment::collect_window(source_file, base, current)
                    .map_err(|e| {
                        UnitVersionsError::new(
                            "INDEX_DIFF_FAILED",
                            format!("e3d-io 索引差分 {base}→{current} 失败（{}）：{e}", source_file.display()),
                        )
                    })?;
                stats.index_diff_ms += diff_started.elapsed().as_millis();
                if window.diff.changes.is_empty() {
                    previous = Some(current);
                    continue;
                }
                stats.windows_with_changes += 1;
                stats.candidates += window.diff.changes.len();
                for candidate in &window.diff.changes {
                    let hit = match candidate {
                        IndexCandidate::Inserted { refno: other, .. }
                        | IndexCandidate::Deleted { refno: other, .. }
                        | IndexCandidate::Modified { refno: other, .. } => *other == refno,
                    };
                    if !hit {
                        continue;
                    }
                    stats.self_hits += 1;
                    match candidate {
                        IndexCandidate::Inserted { .. } => {
                            let target = sets.at(current)?;
                            if noun.is_none() {
                                noun = Some(target.element(refno).element_type().map_err(|e| {
                                    UnitVersionsError::new("SESSION_NOT_FOUND", format!("读 {refno:?} 的类型失败: {e}"))
                                })?);
                            }
                            last_alive = Some(current);
                            own.insert(current, UnitVersionImpact::Delivery);
                        }
                        IndexCandidate::Deleted { .. } => {
                            own.insert(current, UnitVersionImpact::Tombstone);
                        }
                        IndexCandidate::Modified { .. } => {
                            let target = sets.at(current)?;
                            let base_set = sets.at(base)?;
                            if noun.is_none() {
                                noun = target.element(refno).element_type().ok();
                            }
                            last_alive = Some(current);
                            match modified_impact(&base_set, &target, refno, current) {
                                // 差分为空 = 原样重写换页，不是它的一版
                                Ok(None) => {}
                                Ok(Some(operation)) => {
                                    own.insert(current, impact_of(operation));
                                }
                                Err(reason) => {
                                    warnings.push(format!("会话 {current}：{reason}，按重生成记"));
                                    own.insert(current, UnitVersionImpact::Mesh);
                                }
                            }
                        }
                    }
                }
            }
        }
        previous = Some(current);
    }

    let Some(noun) = noun else {
        return Err(UnitVersionsError::new(
            "REFNO_NOT_FOUND",
            format!("dbnum {dbnum} 的整条会话链上都没有 {}/{}", refno.word0, refno.word1),
        ));
    };

    // 所属单元：在「它最后还活着」的那一会话上溯 owner 链
    let unit_types = configured_delivery_unit_types();
    let mut unit_root = None;
    let mut unit_noun = None;
    if let Some(alive) = last_alive.or(Some(latest)) {
        let set = sets.at(alive)?;
        match resolve_unit_root(&set, refno, &unit_types) {
            Ok(Some((root, root_noun))) => {
                unit_root = Some(root);
                unit_noun = Some(root_noun);
            }
            Ok(None) => warnings.push(format!(
                "{}/{} 的 owner 链上没有最小交付单元（类型集 {}），只给它自己那一列",
                refno.word0,
                refno.word1,
                unit_types.join(" / ")
            )),
            Err(reason) => warnings.push(format!("解所属单元失败：{reason}")),
        }
    }

    // 并排那一列：单元表自己有缓存，这里只管取全量（上限一次给满）
    let mut unit: HashMap<u32, UnitVersionImpact> = HashMap::new();
    if let Some(root) = unit_root {
        let unit_started = Instant::now();
        match unit_versions(dbnum, root, None, Some(MAX_LIMIT)) {
            Ok(report) => {
                if report.truncated {
                    warnings.push(format!(
                        "所属单元 {}/{} 的版本表被 {MAX_LIMIT} 条上限截断，并排那一列只覆盖前半段",
                        root.word0, root.word1
                    ));
                }
                stats.unit_versions = report.versions.len();
                for version in report.versions {
                    unit.insert(version.sesno, version.impact_kind);
                }
            }
            Err(error) => warnings.push(format!(
                "取所属单元 {}/{} 的版本表失败（{}），本次只给构件自己那一列：{}",
                root.word0, root.word1, error.code, error.message
            )),
        }
        stats.unit_table_ms = unit_started.elapsed().as_millis();
    }

    let (versions, chain_positions) = merge_timeline(&chain, &own, &unit);
    let chain_index = chain
        .iter()
        .enumerate()
        .map(|(position, (sesno, _))| (*sesno, position))
        .collect();
    stats.sets_built = sets.built;
    stats.set_build_ms = sets.build_time.as_millis();
    let total = warnings.len();
    if total > MAX_WARNINGS {
        warnings.truncate(MAX_WARNINGS);
        warnings.push(format!("…另有 {} 条告警未列出", total - MAX_WARNINGS));
    }

    Ok(ElementVersionTable {
        dbnum,
        refno,
        noun,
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

    #[test]
    fn uda_changes_remain_conservative_for_generation_but_mixed_edits_are_not_attribute_only() {
        use aios_core::{NamedAttrValue, RefU64Vec};
        let mut m = ModifiedElement {
            noun: "EQUI".into(),
            current_data: Default::default(),
            added_attrs: HashMap::new(),
            deleted_attrs: HashMap::new(),
            modified_attrs: HashMap::new(),
            added_explicit_attrs: HashMap::new(),
            deleted_explicit_attrs: HashMap::new(),
            modified_explicit_attrs: HashMap::new(),
            added_uda_attrs: HashMap::new(),
            deleted_uda_attrs: HashMap::new(),
            modified_uda_attrs: HashMap::new(),
            children_changed: None,
        };
        let text = NamedAttrValue::StringType("JS".into());
        assert!(!only_uda_fields(&m));
        m.added_uda_attrs.insert(42, text.clone());
        assert!(only_uda_fields(&m));
        let op = EleOperationData::new(RefU64::from_two_nums(24384, 1), 15, EleOperationDetail::Modified(m.clone()));
        assert_eq!(classify_operation_impact(&op), OperationImpact::Regen);
        m.added_uda_attrs.clear();
        m.deleted_uda_attrs.insert(42, text.clone());
        assert!(only_uda_fields(&m));
        m.deleted_uda_attrs.clear();
        m.modified_uda_attrs.insert(42, (text.clone(), NamedAttrValue::StringType("WT".into())));
        assert!(only_uda_fields(&m));
        m.added_explicit_attrs.insert("POS".into(), text.clone());
        assert!(!only_uda_fields(&m));
        m.added_explicit_attrs.clear();
        m.modified_attrs.insert("OWNER".into(), (text.clone(), text));
        assert!(!only_uda_fields(&m));
        m.modified_attrs.clear();
        m.children_changed = Some((RefU64Vec::default(), RefU64Vec::default()));
        assert!(!only_uda_fields(&m));
    }

    #[test]
    fn ancestor_placement_filter_propagates_pose_and_owner_but_ignores_metadata_and_siblings() {
        use crate::e3d_direct::ele_ops::EleData;
        use aios_core::{NamedAttrValue, RefU64Vec};
        let make_modified = |attrs: &[&str], children_changed: bool| {
            let mut modified_attrs = HashMap::new();
            for &name in attrs {
                modified_attrs.insert(
                    name.to_owned(),
                    (NamedAttrValue::StringType("old".into()), NamedAttrValue::StringType("new".into())),
                );
            }
            ModifiedElement {
                noun: "ZONE".to_owned(),
                current_data: EleData::default(),
                added_attrs: HashMap::new(),
                deleted_attrs: HashMap::new(),
                modified_attrs,
                added_explicit_attrs: HashMap::new(),
                deleted_explicit_attrs: HashMap::new(),
                modified_explicit_attrs: HashMap::new(),
                added_uda_attrs: HashMap::new(),
                deleted_uda_attrs: HashMap::new(),
                modified_uda_attrs: HashMap::new(),
                children_changed: children_changed
                    .then(|| (RefU64Vec::default(), RefU64Vec::default())),
            }
        };
        for attr in ["POS", "ORI", "BFORI", "OWNER", "att.POS"] {
            assert!(modified_element_affects_descendant_placement(&make_modified(&[attr], false)), "祖先改 {attr} 必须传播至下级节点");
        }
        assert!(!modified_element_affects_descendant_placement(&make_modified(&["DESC", "NAME", "CACHID"], false)));
        assert!(!modified_element_affects_descendant_placement(&make_modified(&[], true)));
    }

    fn chain() -> Vec<(u32, Option<String>)> {
        vec![(1, Some("t1".to_owned())), (5, Some("t5".to_owned())), (7, None), (9, Some("t9".to_owned())),]
    }

    #[test]
    fn merged_timeline_keeps_sessions_where_either_side_moved() {
        let own = HashMap::from([(1, UnitVersionImpact::Delivery), (9, UnitVersionImpact::Mesh),]);
        let unit = HashMap::from([(5, UnitVersionImpact::Mesh), (9, UnitVersionImpact::Mesh)]);
        let (versions, positions) = merge_timeline(&chain(), &own, &unit);
        assert_eq!(
            versions,
            vec![
                ElementVersion {
                    sesno: 1,
                    session_time: Some("t1".to_owned()),
                    element_impact: Some(UnitVersionImpact::Delivery),
                    unit_impact: None,
                },
                ElementVersion {
                    sesno: 5,
                    session_time: Some("t5".to_owned()),
                    element_impact: None,
                    unit_impact: Some(UnitVersionImpact::Mesh),
                },
                ElementVersion {
                    sesno: 9,
                    session_time: Some("t9".to_owned()),
                    element_impact: Some(UnitVersionImpact::Mesh),
                    unit_impact: Some(UnitVersionImpact::Mesh),
                },
            ]
        );
        assert_eq!(positions, vec![0, 1, 3]);
    }

    #[test]
    fn sessions_touching_nobody_are_not_versions() {
        let (versions, positions) = merge_timeline(&chain(), &HashMap::new(), &HashMap::new());
        assert!(versions.is_empty());
        assert!(positions.is_empty());
    }

    #[test]
    fn element_impact_uses_the_same_ruler_as_generation() {
        assert_eq!(impact_of(OperationImpact::Regen), UnitVersionImpact::Mesh);
        assert_eq!(impact_of(OperationImpact::TransformOnly), UnitVersionImpact::Placement);
        assert_eq!(impact_of(OperationImpact::Skip), UnitVersionImpact::Noop);
    }

    #[test]
    fn since_sesno_slices_by_chain_order_even_when_that_session_has_no_version() {
        let own = HashMap::from([(1, UnitVersionImpact::Delivery), (9, UnitVersionImpact::Mesh),]);
        let unit = HashMap::from([(5, UnitVersionImpact::Mesh)]);
        let chain = chain();
        let (versions, chain_positions) = merge_timeline(&chain, &own, &unit);
        let table = ElementVersionTable {
            dbnum: 8000,
            refno: RefNo::new(24384, 23262),
            noun: "FTUB".to_owned(),
            unit_root: Some(RefNo::new(24384, 23257)),
            unit_noun: Some("BRAN".to_owned()),
            file_latest_sesno: 9,
            versions,
            chain_positions,
            chain_index: chain
                .iter()
                .enumerate()
                .map(|(position, (sesno, _))| (*sesno, position))
                .collect(),
            warnings: Vec::new(),
            elapsed_ms: 0,
            stats: ElementVersionStats::default(),
        };
        let all = slice_table(&table, None, None, false).expect("full table");
        assert_eq!(all.refno, "24384/23262");
        assert_eq!(all.unit_root.as_deref(), Some("24384/23257"));
        assert_eq!(all.versions.len(), 3);
        assert!(!all.truncated);
        let tail = slice_table(&table, Some(7), None, false).expect("sliced table");
        assert_eq!(
            tail.versions.iter().map(|v| v.sesno).collect::<Vec<_>>(),
            vec![9]
        );
        let limited = slice_table(&table, None, Some(1), true).expect("limited table");
        assert!(limited.truncated);
        assert!(limited.cached);
        assert_eq!(limited.versions.len(), 1);
        let missing = slice_table(&table, Some(6), None, false).expect_err("6 不在链上");
        assert_eq!(missing.code, "SESSION_NOT_FOUND");
    }

    #[test]
    fn source_changed_mid_open_retries_and_succeeds_when_write_settles() {
        let secret_path = PathBuf::from("/srv/private/project/ams8000_0001");
        let mut attempts = 0usize;
        let delays = [Duration::ZERO, Duration::ZERO, Duration::ZERO];
        let result = open_with_retry_delays(8000, 1200, &delays, || {
            attempts += 1;
            if attempts < 3 {
                Err(e3d_io::DbElementError::Open {
                    file: secret_path.clone(),
                    detail: "source changed while opening frozen session".into(),
                })
            } else {
                Ok(42u32)
            }
        });
        assert_eq!(result.expect("第 3 次重试应收敛成功"), 42);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn persistent_source_changed_returns_503_code_without_leaking_server_path() {
        let secret_path = PathBuf::from("/srv/private/project/ams8000_0001");
        let mut attempts = 0usize;
        let delays = [Duration::ZERO, Duration::ZERO, Duration::ZERO];
        let err = open_with_retry_delays::<(), _>(8000, 1200, &delays, || {
            attempts += 1;
            Err(e3d_io::DbElementError::Open {
                file: secret_path.clone(),
                detail: "source changed while opening frozen session".into(),
            })
        })
        .expect_err("持续在写应返回可重试错误");
        assert_eq!(attempts, 4, "首试 + 3 次重试共 4 次");
        assert_eq!(err.code, "SOURCE_CHANGED");
        assert!(!err.message.contains("/srv/private"), "对外报错不得泄露服务端完整路径：{}", err.message);
    }

    #[test]
    fn missing_session_fails_immediately_as_session_not_found_without_leaking_path() {
        let secret_path = PathBuf::from("/srv/private/project/ams8000_0001");
        let mut attempts = 0usize;
        let delays = [Duration::ZERO, Duration::ZERO, Duration::ZERO];
        let err = open_with_retry_delays::<(), _>(8000, 9999, &delays, || {
            attempts += 1;
            Err(e3d_io::DbElementError::Open {
                file: secret_path.clone(),
                detail: "open at Some(9999): session 9999 not found".into(),
            })
        })
        .expect_err("真实缺会话应返回 SESSION_NOT_FOUND");
        assert_eq!(attempts, 1, "真实缺会话不得做无谓重试");
        assert_eq!(err.code, "SESSION_NOT_FOUND");
        assert!(!err.message.contains("/srv/private"), "对外报错不得泄露服务端完整路径：{}", err.message);
    }
}
