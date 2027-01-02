//! 第 6–8 步：实时历史几何查询的编排（design §1.2 第 3–8 步）。
//! 一次请求的固定顺序（前一步失败不再做后一步，Requirement 6.16）：
//! 2. 源文件集指纹 → 结果缓存。命中不占并发名额；`If-None-Match` 含命中的 `geometryKey` 回
//! 4. `spawn_blocking` 跑 [`RealtimeCalculator::compute`]，permit 随闭包进阻塞线程，计算真停下
//! 5. 超时（`model_history_query_timeout_secs`）：置位 [`CancelToken`] 并回 `Timeout`；阻塞线程
//! 6. 只写 200 进缓存，再按 `If-None-Match` 决定 304 / 200（Requirement 6.17、7.2、7.7）。

mod batch;
pub use batch::{BatchOutcome, query_manifest_geometry, query_manifest_geometry_batch};

use std::sync::Arc;
use std::time::{Duration, Instant};

use e3d_io::refno::RefNo;
use serde_json::{Value, json};

use crate::model::service::E3dModelService;

use crate::history::cancel::{CancelToken, HistoryHooks};
use crate::history::historical_model::{
    HistoricalModelError, MAX_HISTORY_ELEMENTS, instance_json, source_service, tube_json,
};
use crate::history::realtime::absent::{AbsentKind, classify_absent};
use crate::history::realtime::cache::{ CachedHistoryResponse, RealtimeCacheKey, RealtimeResultCache, };
use crate::history::realtime::digest::{geometry_digest, source_set_fingerprint};
use crate::history::realtime::gate::{GateBusy, RealtimeGate};
use crate::history::realtime::validate::{
    RealtimeSelector, RequestError, ValidatedRequest, validate_request,
};
use crate::history::time_resolve::{ResolveError, VersionInstant, resolve_parsed_at_rows};
use crate::history::unit_versions::{UnitVersionsError, ensure_delivery_unit, unit_versions};

/// 一次实时历史几何请求（design §1.2 的 `RealtimeHistoryRequest`）。
#[derive(Debug, Clone)]
pub struct RealtimeHistoryRequest {
    /// handler 原样收下的查询参数，交给 [`validate_request`] 裁决。
    pub params: crate::history::realtime::validate::RealtimeQueryParams,
    /// 已去引号、去 `W/` 前缀的 `If-None-Match` 值。
    pub if_none_match: Vec<String>,
}

/// 编排的三种结局。
#[derive(Debug)]
pub enum RealtimeOutcome {
    /// 200：已序列化的体与头部。
    Body(Arc<CachedHistoryResponse>),
    /// 304：摘要相同，调用方复用已装入的那份几何。
    NotModified { sesno: u32, session_time: Option<String>, geometry_key: String, },
    /// 503：并发闸满，`retry_after_secs` 给 `Retry-After`。
    Busy(GateBusy),
}

/// 编排失败。HTTP 状态、错误码、`detail` 在这里定好，handler 只做搬运。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub detail: Option<Value>,
}

impl RealtimeError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), detail: None, }
    }

    fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    /// 请求被取消（客户端断开或超时）：handler 通常已经丢弃了 future，走到这里说明
    fn cancelled() -> Self { Self::new(504, "HISTORY_QUERY_TIMEOUT", "query cancelled before it finished") }

    fn timed_out(secs: u64) -> Self {
        Self::new(504, "HISTORY_QUERY_TIMEOUT", format!("query exceeded {secs} seconds"))
    }
}

impl From<RequestError> for RealtimeError {
    fn from(error: RequestError) -> Self {
        Self::new(error.status() as u16, error.code(), error.message().to_string())
        .with_detail(error.detail())
    }
}

impl From<UnitVersionsError> for RealtimeError {
    fn from(error: UnitVersionsError) -> Self {
        let status = match error.code {
            "INVALID_REFNO" | "INVALID_VERSION_PAIR" => 400,
            "REFNO_NOT_FOUND" | "SESSION_NOT_FOUND" => 404,
            "NOT_A_DELIVERY_UNIT_ROOT" => 422,
            "COMPUTATION_TIMEOUT" => 504,
            "SOURCE_NOT_FOUND" | "SESSION_TIME_UNAVAILABLE" | "SOURCE_CHANGED" => 503,
            _ => 500,
        };
        let mapped = Self::new(status, error.code, error.message);
        match error.detail {
            Some(detail) => mapped.with_detail(detail),
            None => mapped,
        }
    }
}

impl From<HistoricalModelError> for RealtimeError {
    fn from(error: HistoricalModelError) -> Self {
        let status = match error.code {
            "INVALID_SELECTOR" | "INVALID_REFNO" => 400,
            "SESSION_NOT_FOUND" | "REFNO_NOT_FOUND_AT_SESSION" => 404,
            "TIME_BEFORE_OLDEST_SESSION" | "NO_RESOLVABLE_SESSION" => 422,
            "GENERATION_LIMIT_EXCEEDED" => 413,
            "GENERATION_CANCELLED" => 504,
            "SESSION_TIME_UNAVAILABLE" | "SOURCE_NOT_FOUND" | "SOURCE_CHANGED" => 503,
            _ => 500,
        };
        Self::new(status, error.code, error.message)
    }
}

impl std::fmt::Display for RealtimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RealtimeError {}

/// 一次计算产出的几何行（未序列化）。
#[derive(Debug, Clone, Default)]
pub struct ComputedGeometry {
    /// `instances` 行，已按 `(source_refno, id)` 排序、按 `id` 去重留最后、`snapshot_key` 已删。
    pub instances: Vec<Value>,
    /// `tubes` 行，同上。
    pub tubes: Vec<Value>,
    pub visited: usize,
    pub generated: usize,
    pub failed: usize,
}

/// 实时几何的计算器。真实现包 [`E3dModelService::realtime_compute_source`] 与
/// [`project_historical_records`]；测试注入假实现（Requirement 6.6–6.8）。
/// 实现必须是可跨线程的：编排在 `spawn_blocking` 里调它。
pub trait RealtimeCalculator: Send + Sync {
    /// 同步阻塞：冷输入要扫索引、建 `DbSet`，求值要三角化。
    fn compute(
        &self,
        dbnum: u32,
        unit: e3d_io::refno::RefNo,
        sesno: u32,
        cancel: &CancelToken,
    ) -> Result<ComputedGeometry, RealtimeError>;
}

/// 生产实现：与 Legacy 快照路共用 `realtime_compute_source` + `project_historical_records`。
/// 网格写入不加锁：`ensure_mesh_file` 是内容寻址 + 同目录临时文件 + `hard_link` 原子发布，
pub struct ServiceCalculator;

impl RealtimeCalculator for ServiceCalculator {
    fn compute(
        &self,
        dbnum: u32,
        unit: e3d_io::refno::RefNo,
        sesno: u32,
        cancel: &CancelToken,
    ) -> Result<ComputedGeometry, RealtimeError> {
        let service = source_service()
            .map_err(|error| RealtimeError::new(503, "SOURCE_NOT_FOUND", format!("{error:#}")))?;
        Self::compute_with(&service, dbnum, unit, sesno, cancel)
    }
}

impl ServiceCalculator {
    fn compute_with(
        service: &E3dModelService,
        dbnum: u32,
        unit: RefNo,
        sesno: u32,
        cancel: &CancelToken,
    ) -> Result<ComputedGeometry, RealtimeError> {
        let hooks = HistoryHooks::new(cancel.clone(), MAX_HISTORY_ELEMENTS);
        let snapshot = match service.realtime_compute_source(
            dbnum,
            unit,
            sesno,
            crate::store_ops::geom_error::GeometryFailurePolicy::BestEffortFallback,
            &hooks,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => return Err(compute_error(error, dbnum, unit, sesno)),
        };

        Self::project(service, dbnum, sesno, snapshot, cancel)
    }

    pub(crate) fn compute_frozen(
        service:&E3dModelService, set:&Arc<e3d_io::db_element::DbSet>,
        index:&crate::model::source_inputs::SourceIndex, dbnum:u32, unit:RefNo,
        sesno:u32,cancel:&CancelToken,
    )->Result<ComputedGeometry,RealtimeError>{
        if !index.owners.contains_key(&(unit.word0,unit.word1)) {
            return Err(RealtimeError::new(404,"REFNO_NOT_FOUND","指定保存中不存在该单元"));
        }
        let hooks=HistoryHooks::new(cancel.clone(),MAX_HISTORY_ELEMENTS);
        let mut cache=e3d_model::catalogue::CatalogueMeshCache::default();
        let snapshot=crate::model::service::generate_snapshot_from_set_with_hooks(set,index,unit,&mut cache,&hooks)
            .map_err(|e| compute_error(e,dbnum,unit,sesno))?;
        Self::project(service,dbnum,sesno,snapshot,cancel)
    }

    fn project(service:&E3dModelService,dbnum:u32,sesno:u32,snapshot:crate::model::service::GeneratedSnapshot,
        cancel:&CancelToken)->Result<ComputedGeometry,RealtimeError>{
        let projection = crate::model::service::project_historical_records(
            dbnum,
            sesno,
            snapshot.elements,
            &snapshot.owners,
            &service.mesh_dir,
            Some(cancel.flag()),
        );
        let projection = match projection {
            Ok(projection) => projection,
            Err(error) => {
                if error
                    .downcast_ref::<crate::model::service::HistoricalProjectionCancelled>()
                    .is_some()
                {
                    return Err(RealtimeError::cancelled());
                }
                return Err(RealtimeError::new(500, "GEOMETRY_GENERATION_FAILED", format!("{error:#}")));
            }
        };

        // 去重（同一 `record_id` 后写覆盖先写，与投影存储的语义一致）→ 按 (source_refno, id) 排序
        // → 序列化并删 `snapshot_key`。
        let mut instances: Vec<Value> = Vec::new();
        let mut tubes: Vec<Value> = Vec::new();
        for record in projection.records() {
            let is_tube = record.tube.is_some();
            let mut row = if is_tube {
                tube_json(record, "")
            } else {
                instance_json(record, "")
            };
            if let Value::Object(map) = &mut row {
                map.remove("snapshot_key");
            }
            if is_tube {
                tubes.push(row);
            } else {
                instances.push(row);
            }
        }
        sort_and_dedup(&mut instances);
        sort_and_dedup(&mut tubes);
        Ok(ComputedGeometry {
            instances,
            tubes,
            visited: snapshot.report.visited,
            generated: snapshot.report.generated,
            failed: snapshot.report.failed.len(),
        })
    }
}

fn compute_error(
    error: crate::model::service::RealtimeComputeError,
    dbnum: u32,
    unit: e3d_io::refno::RefNo,
    sesno: u32,
) -> RealtimeError {
    use crate::model::service::RealtimeComputeError;
    use crate::model::source_inputs::SnapshotSourceError;
    match error {
        RealtimeComputeError::Stopped { stop, .. } => match stop {
            e3d_model::pipeline::Stop::Cancelled => RealtimeError::cancelled(),
            e3d_model::pipeline::Stop::LimitExceeded => RealtimeError::new(
                413,
                "GENERATION_LIMIT_EXCEEDED",
                format!("subtree exceeds {MAX_HISTORY_ELEMENTS} elements"),
            ),
        },
        RealtimeComputeError::Failed(error) => {
            if matches!(
                error.downcast_ref::<SnapshotSourceError>(),
                Some(SnapshotSourceError::RootNotInSession { .. })
            ) {
                absent_error(dbnum, unit, sesno)
            } else {
                RealtimeError::new(500, "GEOMETRY_GENERATION_FAILED", format!("{error:#}"))
            }
        }
    }
}

/// 根不在该会话索引时，取单元「仅自身」版本表判原因（Requirement 6.5）。
fn absent_error(dbnum: u32, unit: e3d_io::refno::RefNo, sesno: u32) -> RealtimeError {
    let rows = match unit_version_rows(dbnum, unit) {
        Ok(rows) => rows,
        Err(error) => return error,
    };
    let kind = classify_absent(&rows.rows, sesno);
    let mapped = RealtimeError::new(kind.status() as u16, kind.code(), kind.message(sesno));
    match kind.reason() {
        Some(reason) => mapped.with_detail(json!({ "reason": reason.as_str() })),
        None => mapped,
    }
}

/// 一张单元的「仅自身」版本表（链序）与根 noun。
struct UnitVersionRows {
    rows: Vec<crate::history::unit_versions::UnitVersion>,
    noun: String,
}

/// 取全表：`unit_versions` 一次最多 5000 行，截断时按 `since_sesno` 翻页续取。
fn unit_version_rows(dbnum: u32, unit: e3d_io::refno::RefNo) -> Result<UnitVersionRows, RealtimeError> {
    const PAGE: usize = 5000;
    let mut all = Vec::new();
    let mut since: Option<u32> = None;
    let mut noun: Option<String> = None;
    loop {
        let report = unit_versions(dbnum, unit, since, Some(PAGE))?;
        if noun.is_none() {
            noun = Some(report.unit_noun.clone());
        }
        let last = report.versions.last().map(|row| row.sesno);
        let truncated = report.truncated;
        all.extend(report.versions);
        match (truncated, last) {
            (true, Some(sesno)) => since = Some(sesno),
            _ => break,
        }
    }
    Ok(UnitVersionRows {
        rows: all,
        noun: noun.unwrap_or_default(),
    })
}

/// 按 `(source_refno, id)` 排序，同 `id` 只留**最后**一条（与投影存储「后写覆盖先写」的语义一致）。
/// `Vec::dedup_by` 留的是先出现的那条，所以从后往前扫一遍记已见 id 再翻转回来：排序是稳定的，
fn sort_and_dedup(rows: &mut Vec<Value>) {
    let key_of = |row: &Value| {
        (
            row.get("source_refno")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            row.get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        )
    };
    rows.sort_by(|left, right| key_of(left).cmp(&key_of(right)));

    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    let mut kept: Vec<Value> = Vec::with_capacity(rows.len());
    for row in rows.drain(..).rev() {
        let id = key_of(&row).1;
        if seen.insert(id) {
            kept.push(row);
        }
    }
    kept.reverse();
    *rows = kept;
}

/// 编排状态：闸、结果缓存、超时与计算器。
pub struct RealtimeHistoryState {
    gate: RealtimeGate,
    cache: Arc<RealtimeResultCache>,
    timeout: Duration,
    calculator: Arc<dyn RealtimeCalculator>,
}

impl RealtimeHistoryState {
    pub fn new(
        gate: RealtimeGate,
        cache: Arc<RealtimeResultCache>,
        timeout: Duration,
        calculator: Arc<dyn RealtimeCalculator>,
    ) -> Self {
        Self { gate, cache, timeout, calculator, }
    }

    /// 进程内共享的那一份（路由与 `/health` 共用同一道闸、同一张缓存）。
    pub fn global() -> &'static RealtimeHistoryState {
        static STATE: std::sync::OnceLock<RealtimeHistoryState> = std::sync::OnceLock::new();
        STATE.get_or_init(|| {
            RealtimeHistoryState::new(
                RealtimeGate::global().clone(),
                Arc::new(RealtimeResultCache::with_configured_capacity()),
                Duration::from_secs(crate::options::model_history_query_timeout_secs() as u64),
                Arc::new(ServiceCalculator),
            )
        })
    }

    pub fn gate(&self) -> &RealtimeGate { &self.gate }

    pub fn cache(&self) -> &RealtimeResultCache { &self.cache }

    pub fn timeout_secs(&self) -> u64 { self.timeout.as_secs() }
}

/// 入口：`GET /api/v1/model/history/geometry` 的编排。
pub async fn query_realtime(
    req: RealtimeHistoryRequest,
    cancel: CancelToken,
) -> Result<RealtimeOutcome, RealtimeError> {
    query_realtime_with(RealtimeHistoryState::global(), req, cancel).await
}

/// [`query_realtime`] 的可注入版本（测试用同一段编排，只换状态）。
pub async fn query_realtime_with(
    state: &RealtimeHistoryState,
    req: RealtimeHistoryRequest,
    cancel: CancelToken,
) -> Result<RealtimeOutcome, RealtimeError> {
    let validated: ValidatedRequest = validate_request(&req.params)?;
    let dbnum = validated.dbnum;
    let unit = validated.unit;
    let table = unit_version_rows(dbnum, unit)?;
    ensure_delivery_unit(&table.noun, &configured_unit_types(), unit)?;
    let (sesno, session_time) = resolve_session(&table, &validated.selector)?;

    let service = source_service()
        .map_err(|error| RealtimeError::new(503, "SOURCE_NOT_FOUND", format!("{error:#}")))?;
    let source_file = service.source_file(dbnum)
        .map_err(|error| RealtimeError::new(503, "SOURCE_NOT_FOUND", format!("{error:#}")))?;
    let fingerprint = source_set_fingerprint(source_file)
        .map_err(|error| RealtimeError::new(503, "SOURCE_NOT_FOUND", format!("{error:#}")))?;
    let key = RealtimeCacheKey { dbnum, unit: (unit.word0, unit.word1), sesno, fingerprint };
    if let Some(cached) = state.cache.get(&key) {
        return Ok(conditional_response(cached, &req.if_none_match));
    }

    // 第 5 步：并发闸。
    let permit = match state.gate.try_acquire() {
        Ok(permit) => permit,
        Err(busy) => return Ok(RealtimeOutcome::Busy(busy)),
    };
    state.cache.record_miss();

    // 第 6、7 步：阻塞计算 + 超时。
    let calculator = Arc::clone(&state.calculator);
    let worker_cancel = cancel.clone();
    let started = Instant::now();
    let computed = run_blocking(state.timeout, &cancel, move || {
        let _permit = permit;
        calculator.compute(dbnum, unit, sesno, &worker_cancel)
    }).await?;
    let cached = encode_geometry(&key, session_time, computed, started)?;
    state.cache.insert(key, 200, Arc::clone(&cached));
    Ok(conditional_response(cached, &req.if_none_match))
}

/// Pinned sparse history uses the same clock and evaluator as the full export.
pub async fn query_frozen(
    selected: ValidatedRequest, revision:String, primary:u32, anchor:Option<u32>, cancel:CancelToken,
)->Result<RealtimeOutcome,RealtimeError>{
    let state=RealtimeHistoryState::global();
    let worker=cancel.clone();
    run_blocking(state.timeout,&cancel,move ||{
        use crate::history::{archive_capture::HistorySourceSnapshot,history_manifest::{check_geometry_revision,validate_units}};
        let incomplete=|e:anyhow::Error|RealtimeError::new(503,"HISTORY_INCOMPLETE",format!("{e:#}"));
        let svc=source_service().map_err(incomplete)?;
        let n=selected.dbnum;
        let unit=selected.unit;
        let at=match selected.selector {
            RealtimeSelector::Sesno(v)=>v,
            other=>resolve_session(&unit_version_rows(n,unit)?,&other)?.0,
        };
        validate_units(&svc,n,&[unit],at,&revision)?;
        let primary_at=if n==primary {
            if anchor.is_some_and(|v|v!=at){return Err(RealtimeError::new(409,"SOURCE_CHANGED","主库保存号不符"));}
            at
        }else{anchor.ok_or_else(||RealtimeError::new(503,"HISTORY_INCOMPLETE","跨库历史几何缺少主库保存号"))?};
        let _slot=match state.gate.try_acquire(){Ok(p)=>p,Err(b)=>return Ok(RealtimeOutcome::Busy(b))};
        let mut view=HistorySourceSnapshot::new(&svc,primary,primary_at).map_err(incomplete)?;
        let item=view.compute(&svc,n,at,unit,&worker).map_err(incomplete)?;
        view.proof().map_err(incomplete)?;
        check_geometry_revision(&svc,n,&revision)?;
        Ok(RealtimeOutcome::Body(item))
    }).await
}

async fn run_blocking<T: Send + 'static>(
    timeout: Duration,
    cancel: &CancelToken,
    task: impl FnOnce() -> Result<T, RealtimeError> + Send + 'static,
) -> Result<T, RealtimeError> {
    if cancel.is_cancelled() {
        return Err(RealtimeError::cancelled());
    }
    let handle = tokio::task::spawn_blocking(task);
    let joined = match tokio::time::timeout(timeout, handle).await {
        Ok(joined) => joined,
        Err(_) => {
            // 超时：置位取消，阻塞线程在下一个检查点退出并释放名额。
            cancel.cancel();
            return Err(RealtimeError::timed_out(timeout.as_secs()));
        }
    };
    let computed = joined.map_err(|error| {
        RealtimeError::new(500, "internal", format!("实时历史计算线程异常退出: {error}"))
    })??;
    if cancel.is_cancelled() {
        return Err(RealtimeError::cancelled());
    }

    Ok(computed)
}

fn conditional_response(cached: Arc<CachedHistoryResponse>, tags: &[String]) -> RealtimeOutcome {
    if matches_key(tags, &cached.geometry_key) {
        RealtimeOutcome::NotModified {
            sesno: cached.sesno,
            session_time: cached.session_time.clone(),
            geometry_key: cached.geometry_key.clone(),
        }
    } else {
        RealtimeOutcome::Body(cached)
    }
}

pub(crate) fn encode_geometry(
    key: &RealtimeCacheKey,
    session_time: Option<String>,
    computed: ComputedGeometry,
    started: Instant,
) -> Result<Arc<CachedHistoryResponse>, RealtimeError> {
    let geometry_key = geometry_digest(&computed.instances, &computed.tubes);
    let body = serde_json::to_vec(&json!({
        "dbnum": key.dbnum,
        "unit_refno": format!("{}_{}", key.unit.0, key.unit.1),
        "sesno": key.sesno,
        "session_time": session_time,
        "geometryKey": geometry_key,
        "instances": computed.instances,
        "tubes": computed.tubes,
        "stats": {
            "visited": computed.visited,
            "generated": computed.generated,
            "failed": computed.failed,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        },
    }))
    .map_err(|error| RealtimeError::new(500, "internal", format!("响应序列化失败: {error}")))?;
    Ok(Arc::new(CachedHistoryResponse::new(key.sesno, session_time, geometry_key, body)))
}

fn configured_unit_types() -> Vec<String> { crate::model_domain::generation_root::configured_delivery_unit_types() }

/// `If-None-Match` 是否命中这个 `geometryKey`（已去引号、去 `W/`）。
/// `pub(crate)`：handler 层用它做 `If-None-Match` 一致性的属性测试（Property 38）。
pub fn matches_key(candidates: &[String], geometry_key: &str) -> bool {
    candidates
        .iter()
        .any(|candidate| candidate == geometry_key || candidate == "*")
}

/// 第 3 步：把选择器解析成 `(sesno, session_time)`。
fn resolve_session(
    table: &UnitVersionRows,
    selector: &RealtimeSelector,
) -> Result<(u32, Option<String>), RealtimeError> {
    match selector {
        RealtimeSelector::Sesno(sesno) => {
            let row = table
                .rows
                .iter()
                .find(|row| row.sesno == *sesno)
                .ok_or_else(|| {
                    RealtimeError::new(404, "SESSION_NOT_FOUND", format!("会话 {sesno} 不在该单元的版本表上"))
                })?;
            Ok((row.sesno, row.session_time.clone()))
        }
        RealtimeSelector::At(parsed) => {
            let rows: Vec<VersionInstant> = table
                .rows
                .iter()
                .map(|row| VersionInstant {
                    sesno: row.sesno,
                    session_time: row.session_time.clone(),
                })
                .collect();
            match resolve_parsed_at_rows(&rows, *parsed) {
                Ok((sesno, time)) => Ok((sesno, Some(time))),
                Err(error) => Err(RealtimeError::new(
                    resolve_error_status(error),
                    resolve_error_code(error),
                    resolve_error_message(error),
                )),
            }
        }
    }
}

/// 时间点解析失败在 HTTP 上的状态码（Requirement 8.3、8.6、8.10）。
pub fn resolve_error_status(error: ResolveError) -> u16 {
    match error {
        ResolveError::InvalidFormat => 400,
        ResolveError::BeforeOldest | ResolveError::NoResolvable => 422,
    }
}

/// 时间点解析失败的错误码。
pub fn resolve_error_code(error: ResolveError) -> &'static str {
    match error {
        ResolveError::InvalidFormat => "INVALID_SELECTOR",
        ResolveError::BeforeOldest => "TIME_BEFORE_OLDEST_SESSION",
        ResolveError::NoResolvable => "NO_RESOLVABLE_SESSION",
    }
}

fn resolve_error_message(error: ResolveError) -> &'static str {
    match error {
        ResolveError::InvalidFormat => "time 不符合 YYYY-MM-DD[T| ]HH:mm[:ss[.fff]][Z|±HH:MM]",
        ResolveError::BeforeOldest => "时间点早于该单元全部带时间的会话",
        ResolveError::NoResolvable => "该单元的版本表里没有任何带 Session_Time 的行",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::history::realtime::validate::RealtimeQueryParams;

    struct FakeCalculator {
        calls: AtomicUsize,
        rows: Mutex<Vec<(u32, usize)>>,
        fail: Mutex<Option<RealtimeError>>,
    }

    impl FakeCalculator {
        fn new() -> Arc<Self> {
            Arc::new(Self { calls: AtomicUsize::new(0), rows: Mutex::new(Vec::new()), fail: Mutex::new(None), })
        }
    }

    impl RealtimeCalculator for FakeCalculator {
        fn compute(
            &self,
            _dbnum: u32,
            _unit: e3d_io::refno::RefNo,
            sesno: u32,
            cancel: &CancelToken,
        ) -> Result<ComputedGeometry, RealtimeError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(error) = self.fail.lock().unwrap().clone() {
                return Err(error);
            }
            if cancel.is_cancelled() {
                return Err(RealtimeError::cancelled());
            }
            Ok(ComputedGeometry {
                instances: vec![json!({ "id": format!("i-{sesno}"), "source_refno": "1_2" })],
                tubes: Vec::new(),
                visited: 3,
                generated: 1,
                failed: 0,
            })
        }
    }

    #[test]
    fn dedup_keeps_the_last_row_for_the_same_id() {
        let mut rows = vec![
            json!({ "id": "b", "source_refno": "1_2" }),
            json!({ "id": "a", "source_refno": "1_2" }),
            json!({ "id": "a", "source_refno": "1_2", "marker": "last" }),
        ];
        sort_and_dedup(&mut rows);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "a");
        assert_eq!(rows[0]["marker"], "last");
        assert_eq!(rows[1]["id"], "b");
    }

    #[test]
    fn if_none_match_accepts_exact_key_and_star() {
        assert!(matches_key(&["g:abc".into()], "g:abc"));
        assert!(matches_key(&["*".into()], "g:abc"));
        assert!(!matches_key(&["g:abd".into()], "g:abc"));
        assert!(!matches_key(&[], "g:abc"));
    }

    #[test]
    fn validation_errors_carry_status_code_and_detail() {
        let params = RealtimeQueryParams {
            dbnum: Some("8000".into()),
            unit_refno: Some("24384_23257".into()),
            sesno: Some("1".into()),
            time: Some("2026-01-01T00:00".into()),
        };
        let error: RealtimeError = validate_request(&params).unwrap_err().into();
        assert_eq!(error.status, 400);
        assert_eq!(error.code, "INVALID_SELECTOR");
        assert_eq!(error.detail, Some(json!({ "params": ["sesno", "time"] })));
    }

    #[test]
    fn absent_kind_maps_to_status_and_reason_detail() {
        use crate::history::unit_versions::{UnitVersion, UnitVersionImpact};
        let rows = vec![UnitVersion { sesno: 10, session_time: None, impact_kind: UnitVersionImpact::Tombstone, }];
        let kind = classify_absent(&rows, 20);
        assert_eq!(kind.status(), 404);
        assert_eq!(kind.reason().map(|reason| reason.as_str()), Some("deleted"));
    }

    #[test]
    fn health_section_reports_cache_gate_and_input_cache() {
        let state = RealtimeHistoryState::global();
        let stats = state.cache().stats();
        assert_eq!(stats.capacity, crate::options::model_history_realtime_cache());
        assert_eq!(state.gate().limit(), crate::options::model_history_realtime_concurrency());
        assert_eq!(state.timeout_secs(), crate::options::model_history_query_timeout_secs() as u64);
        assert!(state.gate().in_flight() <= state.gate().limit());
    }

    #[test]
    fn fake_calculator_counts_calls() {
        let fake = FakeCalculator::new();
        let cancel = CancelToken::new();
        let computed = fake.compute(8000, e3d_io::refno::RefNo::new(1, 2), 7, &cancel).expect("computed");
        assert_eq!(computed.visited, 3);
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unit_versions_errors_map_to_the_documented_status_codes() {
        let cases = [
            ("INVALID_REFNO", 400),
            ("INVALID_VERSION_PAIR", 400),
            ("REFNO_NOT_FOUND", 404),
            ("NOT_A_DELIVERY_UNIT_ROOT", 422),
            ("COMPUTATION_TIMEOUT", 504),
            ("SOURCE_NOT_FOUND", 503),
            ("SESSION_TIME_UNAVAILABLE", 503),
            ("SOURCE_CHANGED", 503),
            ("SOMETHING_NEW", 500),
        ];
        for (code, want) in cases {
            let error = UnitVersionsError { code, message: format!("{code} 的说明"), detail: None, };
            let mapped: RealtimeError = error.into();
            assert_eq!(mapped.status, want, "{code}");
            assert_eq!(mapped.code, code);
        }
    }

    #[test]
    fn historical_model_errors_map_to_the_documented_status_codes() {
        let cases = [
            ("INVALID_SELECTOR", 400),
            ("INVALID_REFNO", 400),
            ("SESSION_NOT_FOUND", 404),
            ("REFNO_NOT_FOUND_AT_SESSION", 404),
            ("TIME_BEFORE_OLDEST_SESSION", 422),
            ("NO_RESOLVABLE_SESSION", 422),
            ("GENERATION_LIMIT_EXCEEDED", 413),
            ("GENERATION_CANCELLED", 504),
            ("SESSION_TIME_UNAVAILABLE", 503),
            ("SOURCE_NOT_FOUND", 503),
            ("SOURCE_CHANGED", 503),
            ("internal", 500),
        ];
        for (code, want) in cases {
            let error = HistoricalModelError::new(code, format!("{code} 的说明"));
            let mapped: RealtimeError = error.into();
            assert_eq!(mapped.status, want, "{code}");
            assert_eq!(mapped.code, code);
        }
    }

    #[test]
    fn resolve_errors_share_one_mapping_for_both_routes() {
        for (error, status, code) in [
            (ResolveError::InvalidFormat, 400u16, "INVALID_SELECTOR"),
            (ResolveError::BeforeOldest, 422, "TIME_BEFORE_OLDEST_SESSION"),
            (ResolveError::NoResolvable, 422, "NO_RESOLVABLE_SESSION"),
        ] {
            assert_eq!(resolve_error_status(error), status, "{error:?}");
            assert_eq!(resolve_error_code(error), code, "{error:?}");
        }
    }

    #[test]
    fn busy_outcome_carries_the_gate_numbers() {
        let gate = RealtimeGate::new(1);
        let _permit = gate.try_acquire().expect("permit");
        let busy = gate.try_acquire().expect_err("full");
        assert_eq!(busy.in_flight, 1);
        assert_eq!(busy.limit, 1);
        assert!((1..=5).contains(&busy.retry_after_secs));
        assert_eq!(busy.retry_after_secs, crate::history::realtime::retry_after_secs(busy.in_flight, busy.limit));
    }

    #[test]
    fn timeout_and_cancel_share_the_504_code() {
        let timed_out = RealtimeError::timed_out(1);
        assert_eq!((timed_out.status, timed_out.code), (504, "HISTORY_QUERY_TIMEOUT"));
        let cancelled = RealtimeError::cancelled();
        assert_eq!((cancelled.status, cancelled.code), (504, "HISTORY_QUERY_TIMEOUT"));
    }
}
