//! 校审域 · 模型侧集成（`POST /api/review/aux-data`、`GET /api/review/collision-data`）。
//! 旧端 `src/web_api/review_integration.rs`（377 行）的对外形状**逐字保留**：
//! - 请求 / 响应结构体与 serde 重命名（`ObjectOneLoc` / `ObjectTowLoc` / `ObjectTow` 的拼写沿用旧端，
//!   前端 `reviewApi.ts::CollisionItem` 就是按这个拼写读的，计划 N4：不「顺手改好」）；
//! - `aux-data` 的 `UCode` / `UKey` 头校验：与环境变量 `AUX_DATA_UCODE`（缺省 `ZY`）/ `AUX_DATA_UKEY`
//! - 两端点成功一律 HTTP 200：`aux-data` 回 `{code:200,message:"ok",page,page_size,total,data:{collision,
//!   quality,otverification,rules}}`，`collision-data` 回 `{success:true,data,total}`；`page` / `page_size`
//! 旧端从 `aios_core::project_primary_db()` 直读 `collision_events` 表，查不到或查询失败时**静默回落到
//! `generate_mock_collisions` 造两条假碰撞**——那正是宪法 III 定义的静默失效。gen-model 的模型数据面是
//! e3d-direct / RocksDB（`QueryService` / direct store），既没有 `collision_events` 同形表，也没有任何写入

use std::collections::HashSet;

use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use chrono::Utc;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use aios_rule_check::store::{
    CheckRunFinding, CheckRunStatus, RuleCheckStore, StoredWitnessJson, normalize_refno_key,
};
use aios_rule_check::waiver::{
    BcfViewpointJson, UpsertWaiverInput, WaiverError, WaiverStatus, build_bcf_viewpoint,
    compute_finding_geom_hash, validate_fingerprint_v1,
};
use super::records::{
    build_confirmed_record_slot_key, build_confirmed_record_snapshot_hash,
    build_confirmed_record_stable_id,
};

// Routes

/// 模型侧集成路由（旧端 `create_review_integration_routes`）。
/// 不压 `review_auth_middleware`：旧端这两条就注册在 JWT 中间件之外——`aux-data` 自带 `UCode` / `UKey`
/// 头校验（面向 PMS / 模型中心的 S2S 口令），`collision-data` 匿名可读；移植不改鉴权面。
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/review/aux-data", post(get_aux_data))
        .route("/api/review/collision-data", get(get_collision_data))
}

// 契约类型（与旧端 review_integration.rs 逐字一致；`reason` 是唯一新增）

/// `POST /api/review/aux-data` 请求体（前端 `reviewApi.ts::AuxDataRequest`）。
/// `page` / `page_size` 按旧端收 `i32`（前端类型虽写 `number | string`，但旧端收到字符串就是 422，
/// 契约以现状为准）。
#[derive(Debug, Clone, Deserialize)]
pub struct AuxDataRequest {
    pub task_id: Option<String>,
    pub rule_run_id: Option<String>,
    pub history_run_id: Option<String>,
    pub project_id: String,
    pub model_refnos: Vec<String>,
    pub major: String,
    pub requester_id: String,
    pub page: i32,
    pub page_size: i32,
    pub form_id: String,
    pub new_search: Option<bool>,
}

/// `POST /api/review/aux-data` 响应（前端 `reviewApi.ts::AuxDataResponse`）。
#[derive(Debug, Serialize)]
pub struct AuxDataResponse {
    pub rules_total: usize,
    pub rule_source: RuleSource,
    pub code: i32,
    pub message: String,
    pub page: i32,
    pub page_size: i32,
    pub total: i32,
    pub data: AuxDataContent,
    /// 碰撞数据源不可用时的显式说明（A10）；有数据源时不出现，键集与旧端相同。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 四类辅助数据。旧端只实现了 `collision`，其余三类是空占位结构体（序列化为 `[]`），原样保留。
#[derive(Debug, Serialize, Default)]
pub struct AuxDataContent {
    pub collision: Vec<CollisionItem>,
    pub quality: Vec<QualityItem>,
    pub otverification: Vec<VerificationItem>,
    pub rules: Vec<RuleItem>,
}

/// 一条碰撞记录。键名（含 `ObjectTowLoc` / `ObjectTow` 的拼写）是前端写死的契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollisionItem {
    #[serde(rename = "ObjectOneLoc")]
    pub object_one_loc: String,
    #[serde(rename = "ObjectOne")]
    pub object_one: String,
    #[serde(rename = "ObjectTowLoc")]
    pub object_two_loc: String,
    #[serde(rename = "ObjectTow")]
    pub object_two: String,
    #[serde(rename = "ErrorMsg")]
    pub error_msg: String,
    #[serde(rename = "ObjectOneMajor")]
    pub object_one_major: String,
    #[serde(rename = "ObjectTwoMajor")]
    pub object_two_major: String,
    #[serde(rename = "CheckUsr")]
    pub check_usr: String,
    #[serde(rename = "CheckDate")]
    pub check_date: String,
    #[serde(rename = "UpUsr")]
    pub up_usr: String,
    #[serde(rename = "UpTime")]
    pub up_time: String,
    #[serde(rename = "ErrorStatus")]
    pub error_status: String,
}

/// 旧端占位（PMS 质量校验数据）；无字段，序列化为 `{}`，列表恒为空。
#[derive(Debug, Clone, Serialize)]
pub struct QualityItem {}

/// 旧端占位（PMS 二三维校验数据）。
#[derive(Debug, Clone, Serialize)]
pub struct VerificationItem {}

/// 规则校验违规项（PMS / 校审面板 `aux-data.data.rules`，GitHub #513 M2-4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleItem {
    #[serde(default)]
    pub effective_requirement: String,
    pub fingerprint: String,
    pub run_id: String,
    pub seq: i64,
    pub engine: String,
    pub rule_id: String,
    pub discipline: String,
    pub severity: String,
    pub source_refno: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_refno: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_mm: Option<f64>,
    pub detail: String,
    pub geom_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiver_status: Option<WaiverStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<StoredWitnessJson>,
}

/// 规则校验交接为三维校审提资单（`POST /api/v1/rule-check/findings/{run_id}/{seq}/create-review-issue`）响应体。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleReviewIssueHandoffResponse {
    pub task_id: String,
    pub form_id: String,
    pub record_id: String,
    pub run_id: String,
    pub seq: i64,
    pub fingerprint: String,
    pub geom_hash: String,
    pub viewpoint: BcfViewpointJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiver_status: Option<WaiverStatus>,
}

/// 创建三维校审工单的参数。
#[derive(Debug, Clone)]
pub struct CreateRuleReviewIssueParams {
    pub project_id: String,
    pub requester_id: String,
    pub requester_name: String,
    pub model_name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: String,
    pub create_waiver: bool,
    pub waiver_reason: Option<String>,
}

fn finding_matches_refnos(finding: &CheckRunFinding, wanted: &HashSet<String>) -> bool {
    if wanted.is_empty() {
        return true;
    }
    if wanted.contains(&normalize_refno_key(&finding.source_refno)) {
        return true;
    }
    if let Some(tgt) = &finding.target_refno
        && wanted.contains(&normalize_refno_key(tgt))
    {
        return true;
    }
    finding
        .highlight_refnos
        .iter()
        .any(|r| wanted.contains(&normalize_refno_key(r)))
}

#[derive(Clone, Debug)]
pub struct RuleModelIdentity {
    pub project: String,
    pub mdb: String,
    pub namespace: String,
}

#[derive(Debug, Default, Serialize)]
pub struct RuleSource {
    pub status: String,
    pub run_id: Option<String>,
    pub rule_pack_revision: Option<u64>,
    pub verdict: Option<aios_rule_check::coverage::Verdict>,
    pub reason: Option<String>,
    pub newer_incomplete: bool,
    pub history: Vec<HistoryEntry>,
}

#[derive(Debug, Serialize)]
pub struct HistoryEntry {
    run_id: String,
    created_at: String,
    status: CheckRunStatus,
    rule_pack_revision: u64,
    scope_complete: bool,
    model_current: bool,
    pack_current: bool,
}

impl RuleSource {
    fn unavailable(reason: &str) -> Self {
        Self {
            status: "unavailable".into(),
            reason: Some(reason.into()),
            ..Self::default()
        }
    }
}

#[derive(Deserialize)]
struct TaskBinding {
    id: surrealdb::sql::Thing,
    rule_run_id: Option<String>,
    rule_seq: Option<i64>,
    rule_fingerprint: Option<String>,
    components: Option<Vec<crate::common::ReviewComponent>>,
}

async fn resolve_binding(db: &Surreal<Any>, request: &AuxDataRequest) -> anyhow::Result<Option<TaskBinding>> {
    let mut res = db.query(
        "SELECT VALUE form_id FROM review_forms WHERE form_id = $form AND project_id = $project AND deleted != true LIMIT 1;
         SELECT id, rule_run_id, rule_seq, rule_fingerprint, components FROM review_tasks WHERE form_id = $form AND deleted != true;
         SELECT VALUE model_refno FROM review_form_model WHERE form_id = $form;"
    ).bind(("project",request.project_id.clone())).bind(("form",request.form_id.clone())).await?.check()?;
    let forms: Vec<String> = res.take(0)?;
    let tasks: Vec<TaskBinding> = res.take(1)?;
    let refs: Vec<String> = res.take(2)?;
    if forms.is_empty() || request.model_refnos.is_empty() {
        return Ok(None);
    }
    let mut selected = tasks
        .into_iter()
        .filter(|task| request.task_id.as_ref().is_none_or(|id| task.id.id.to_raw() == *id));
    let Some(task) = selected.next() else { return Ok(None) };
    if selected.next().is_some() {
        return Ok(None);
    }
    let mut allowed: HashSet<_> = task
        .components
        .iter()
        .flatten()
        .map(|c| normalize_refno_key(&c.ref_no))
        .collect();
    if allowed.is_empty() {
        allowed.extend(refs.iter().map(|r| normalize_refno_key(r)));
    }
    if request
        .model_refnos
        .iter()
        .any(|id| id.trim().is_empty() || !allowed.contains(&normalize_refno_key(id)))
    {
        return Ok(None);
    }
    Ok(Some(task))
}

fn complete_scope(run: &aios_rule_check::store::CheckRunRecord) -> bool {
    let summary = &run.summary;
    run.reusable_coverage()
        && summary.automatic_scope
        && run.readiness_status == aios_rule_check::ReadinessStatus::Passed
        && aios_rule_check::orchestrator::ALL_ENGINES
            .iter()
            .all(|engine| run.engines.iter().any(|e| e == engine))
        && summary
            .rule_results
            .iter()
            .any(|row| row.assessment.coverage.checked > 0)
        && run.scope.is_none()
        && run.attr_refnos.is_none()
        && run.bran_refno.is_none()
        && run.rules.is_none()
}

async fn select_rule_run(
    store: &RuleCheckStore,
    identity: &RuleModelIdentity,
    task: &TaskBinding,
    request: &AuxDataRequest,
    watermarks: &[aios_rule_check::DbnumWatermarkSnapshot],
) -> anyhow::Result<RuleSource> {
    let mut result = RuleSource::default();
    // 绑定和历史只核对原始证据，当前规则包不可读时仍允许追溯。
    let pack = store.get_active_rule_pack(&identity.project).await.ok();
    let matches_pack = |run: &aios_rule_check::store::CheckRunRecord| {
        pack.as_ref().is_some_and(|p| {
            run.rule_pack_revision == p.revision && run.rule_pack_checksum.as_deref() == Some(p.checksum.as_str())
        })
    };
    if request.history_run_id.is_none()
        && task.rule_run_id.is_none()
        && (task.rule_seq.is_some() || task.rule_fingerprint.is_some())
    {
        return Ok(RuleSource::unavailable("原问题批次绑定缺失，请核实任务来源"));
    }
    let scope = (&*identity.project, &*identity.mdb, &*identity.namespace);
    let mut offset = 0;
    let mut automatic = None;
    loop {
        let page = store.list_scoped_runs(Some(scope), 50, offset).await?;
        if page.items.is_empty() {
            break;
        }
        offset += page.items.len();
        for run in page.items {
            if !run.durable || !matches!(run.status, CheckRunStatus::Completed | CheckRunStatus::Degraded) {
                continue;
            }
            let model_current = run.matches_watermarks(watermarks);
            let pack_current = matches_pack(&run);
            let scope_complete = complete_scope(&run);
            if result.history.len() < 20 {
                result.history.push(HistoryEntry {
                    run_id: run.run_id.clone(),
                    created_at: run.created_at.clone(),
                    status: run.status,
                    rule_pack_revision: run.rule_pack_revision,
                    scope_complete,
                    model_current,
                    pack_current,
                });
            }
            if automatic.is_none() {
                if scope_complete && model_current && pack_current {
                    automatic = Some(run);
                } else {
                    result.newer_incomplete = true;
                }
            }
        }
        if offset >= page.total
            || (result.history.len() >= 20
                && (automatic.is_some() || task.rule_run_id.is_some() || request.history_run_id.is_some()))
        {
            break;
        }
    }
    let (run, status) = if let Some(id) = request.history_run_id.as_ref() {
        (store.get_run(id).await?, "history")
    } else if let Some(id) = task.rule_run_id.as_ref() {
        (store.get_run(id).await?, "bound")
    } else if let Some(pinned) = request.rule_run_id.as_deref() {
        let selected = store
            .get_run(pinned)
            .await?
            .filter(|r| complete_scope(r) && r.matches_watermarks(watermarks) && matches_pack(r));
        (selected, "matched")
    } else {
        (automatic, "matched")
    };
    let Some(run) = run.filter(|r| {
        r.belongs_to(scope.0, scope.1, scope.2)
            && r.durable
            && matches!(r.status, CheckRunStatus::Completed | CheckRunStatus::Degraded)
    }) else {
        result.status = "unavailable".into();
        result.reason = Some(
            if status == "bound" {
                "原校验批次已失效，无法核验来源"
            } else {
                "暂无匹配的完整批次，请重新执行正式校验"
            }
            .into(),
        );
        return Ok(result);
    };
    if request.rule_run_id.as_ref().is_some_and(|id| *id != run.run_id) {
        result.status = "unavailable".into();
        result.reason = Some("校验批次已变化，请重新查询".into());
        return Ok(result);
    }
    if status == "bound" {
        let original = store
            .get_finding_by_seq(&run.run_id, task.rule_seq.unwrap_or(-1))
            .await?;
        let wanted = request.model_refnos.iter().map(|id| normalize_refno_key(id)).collect();
        if !original.is_some_and(|f| {
            f.kind == "violation"
                && Some(&f.fingerprint) == task.rule_fingerprint.as_ref()
                && finding_matches_refnos(&f, &wanted)
        }) {
            result.status = "unavailable".into();
            result.reason = Some("原问题序号或指纹不匹配，无法核验来源".into());
            return Ok(result);
        }
    }
    if status != "matched" {
        let mut notes = Vec::new();
        if !run.summary.current_geometry_coverage() {
            notes.push("历史覆盖未知，需重新校验");
        } else if !run.reusable_coverage() {
            notes.push("批次覆盖不完整或历史覆盖未知");
        }
        if !run.matches_watermarks(watermarks) {
            notes.push("模型版本不同或未知");
        }
        if !matches_pack(&run) {
            notes.push("规则包已变化或未知");
        }
        if !notes.is_empty() {
            result.reason = Some(notes.join("，"));
        }
    }
    result.status = status.into();
    result.run_id = Some(run.run_id);
    result.rule_pack_revision = Some(run.rule_pack_revision);
    if run.summary.details_complete && run.summary.current_geometry_coverage() {
        result.verdict = Some(run.summary.verdict);
    }
    Ok(result)
}

async fn read_rule_page(
    store: &RuleCheckStore,
    run_id: &str,
    model_refnos: &[String],
    limit: i32,
    offset: i32,
    bound_seq: Option<i64>,
) -> anyhow::Result<(Vec<RuleItem>, usize)> {
    let wanted: HashSet<String> = model_refnos
        .iter()
        .map(|r| normalize_refno_key(r))
        .filter(|r| !r.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let Some(run) = store.get_run(run_id).await? else {
        anyhow::bail!("校验批次不存在")
    };
    let mut active = Vec::new();
    let mut total = 0;
    let mut cursor = 0;
    let now = Utc::now();
    loop {
        let (items, last) = if let Some(seq) = bound_seq {
            let finding = store
                .get_finding_by_seq(run_id, seq)
                .await?
                .ok_or_else(|| anyhow::anyhow!("绑定问题已失效"))?;
            (vec![finding], true)
        } else {
            let page = store
                .run_page(
                    &run,
                    &aios_rule_check::store::FindingFilter {
                        limit: 500,
                        offset: cursor,
                        ..Default::default()
                    },
                )
                .await?;
            anyhow::ensure!(!page.items.is_empty() || cursor >= page.total, "明细分页不完整");
            cursor += page.items.len();
            (page.items, cursor >= page.total)
        };
        let matched: Vec<_> = items
            .into_iter()
            .filter(|f| f.kind == "violation" && finding_matches_refnos(f, &wanted))
            .collect();
        let waivers = store.reconcile_waivers_for_findings(&matched, now, false).await?;
        for f in matched {
            let eval = waivers.get(&f.fingerprint);
            if eval.is_some_and(|e| e.suppressed) && bound_seq.is_none() {
                continue;
            }
            total += 1;
            if total <= offset.max(0) as usize || active.len() >= limit.clamp(0, 500) as usize {
                continue;
            }
            let geom_hash = compute_finding_geom_hash(&f);
            active.push(RuleItem {
                effective_requirement: f.effective_requirement,
                fingerprint: f.fingerprint,
                run_id: f.run_id,
                seq: f.seq,
                engine: f.engine,
                rule_id: f.rule_id,
                discipline: f.discipline,
                severity: f.severity,
                source_refno: f.source_refno,
                target_refno: f.target_refno,
                measured_mm: f.measured_mm,
                threshold_mm: f.threshold_mm,
                detail: f.detail,
                geom_hash,
                waiver_status: eval.map(|e| e.status),
                witness: f.witness,
            });
        }
        if last {
            break;
        }
    }
    Ok((active, total))
}

async fn query_for_review(
    db: &Surreal<Any>,
    identity: &RuleModelIdentity,
    request: &AuxDataRequest,
    offset: i32,
) -> anyhow::Result<(Vec<RuleItem>, usize, RuleSource)> {
    let Some(task) = resolve_binding(db, request).await? else {
        return Ok((
            Vec::new(),
            0,
            RuleSource::unavailable("无法核实项目、单据、任务或构件范围"),
        ));
    };
    let store = RuleCheckStore::new(db.clone());
    let watermarks = aios_rule_check::readiness::snapshot_dbnum_watermarks()
        .await
        .unwrap_or_default();
    let source = select_rule_run(&store, identity, &task, request, &watermarks).await?;
    let Some(id) = &source.run_id else {
        return Ok((Vec::new(), 0, source));
    };
    let seq = if source.status == "bound" { task.rule_seq } else { None };
    let (rows, total) = read_rule_page(&store, id, &request.model_refnos, request.page_size, offset, seq).await?;
    Ok((rows, total, source))
}

/// 将单条规则违规项转为三维校审任务（`review_forms` + `review_tasks` + `review_form_model` +
/// `review_records`），携带 BCF 风格 3D 视点，并按需创建/回链 Waiver 记录。
/// 与 `tasks.rs` / `records.rs` / `platform/review_form.rs` 逐字段对齐：
/// - `review_tasks.created_at` / `updated_at` 写 SurrealDB 原生 `time::now()`（供 `TaskRow` 反序列化）；
/// - 同步写入 `review_forms` 主单据行（`task_created: true, status: 'draft'`），避免审批流报 409；
/// - `review_records` 使用 `slot-<sha256>` 确定性槽位 ID 与 `confirmed_at = time::now()`、`slot_key`、
///   `snapshot_hash`、`record_revision = '1'`；
pub async fn create_review_issue_from_finding_on(
    db: &Surreal<Any>,
    finding: &CheckRunFinding,
    params: &CreateRuleReviewIssueParams,
) -> Result<RuleReviewIssueHandoffResponse, WaiverError> {
    let fp = validate_fingerprint_v1(&finding.fingerprint).map_err(WaiverError::BadRequest)?;
    if params.requester_id.trim().is_empty() {
        return Err(WaiverError::BadRequest("requester_id 不能为空".to_string()));
    }
    let geom_hash = compute_finding_geom_hash(finding);
    let viewpoint = build_bcf_viewpoint(finding);
    let task_id = format!("rc-issue-{}", uuid::Uuid::new_v4().simple());
    let form_id = format!("RC-{}", &task_id[9..21].to_uppercase());

    let title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("[{}] {} ({})", finding.rule_id, finding.discipline, finding.source_refno));
    let description = params
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{}\n\nfingerprint: {}\ngeom_hash: {}\nrun_id: {} seq: {}",
                finding.detail, fp, geom_hash, finding.run_id, finding.seq
            )
        });

    let mut refnos: Vec<String> = viewpoint.highlight_refnos.clone();
    if refnos.is_empty() {
        let fallback = finding.source_refno.trim();
        if !fallback.is_empty() {
            refnos.push(fallback.to_string());
        }
    }
    let components: Vec<serde_json::Value> = refnos
        .iter()
        .enumerate()
        .map(|(i, refno)| {
            serde_json::json!({
                "id": format!("cmp-{i}"),
                "name": refno,
                "refNo": refno,
                "type": finding.engine,
            })
        })
        .collect();

    let mut bindings=vec![serde_json::json!({"refno":finding.source_refno,"role":"anchor"})];
    let mut members=std::collections::BTreeSet::new();
    for id in std::iter::once(&finding.source_refno).chain(finding.target_refno.iter()).chain(refnos.iter()) {
        let key=id.trim().replace('/',"_");
        if !key.is_empty() && members.insert(key.clone()){
            bindings.push(serde_json::json!({"refno":key,"role":"member"}));
        }
    }
    let annotation_payload = serde_json::json!({
        "id": format!("ann-{fp}"),
        "kind": "rule_check_finding",
        "bindings":bindings,
        "refnos":members,
        "witness":finding.witness,
        "ruleId": finding.rule_id,
        "discipline": finding.discipline,
        "severity": finding.severity,
        "fingerprint": fp,
        "geomHash": geom_hash,
        "runId": finding.run_id,
        "seq": finding.seq,
        "detail": finding.detail,
        "viewpoint": viewpoint,
    });
    let annotations = vec![annotation_payload];
    let slot_key = build_confirmed_record_slot_key(&form_id, "sj", &params.requester_id);
    let record_id = build_confirmed_record_stable_id(&slot_key);
    let snapshot_hash = build_confirmed_record_snapshot_hash(
        "rule_check",
        &annotations,
        &[],
        &[],
        &[],
        &[],
        None,
        &finding.detail,
    );

    // 1. 同一事务写入 review_forms + review_tasks + review_form_model + review_records
    let sql = r#"
        BEGIN TRANSACTION;
        CREATE review_forms CONTENT {
            form_id: $form_id,
            project_id: $project_id,
            user_id: $requester_id,
            requester_id: $requester_id,
            role: 'sj',
            source: 'rule_check',
            status: 'draft',
            task_created: true,
            deleted: false,
            created_at: time::now(),
            updated_at: time::now(),
            deleted_at: NONE
        };
        CREATE type::thing('review_tasks', $task_id) SET
            id_str = $task_id,
            form_id = $form_id,
            title = $title,
            description = $description,
            model_name = $model_name,
            status = 'draft',
            priority = $priority,
            requester_id = $requester_id,
            requester_name = $requester_name,
            current_node = 'sj',
            components = $components,
            deleted = false,
            source = 'rule_check',
            rule_fingerprint = $fingerprint,
            rule_run_id = $run_id,
            rule_seq = $seq,
            created_at = time::now(),
            updated_at = time::now();
        FOR $model_refno IN $model_refnos {
            CREATE review_form_model SET
                form_id = $form_id,
                model_refno = $model_refno,
                created_at = time::now();
        };
        CREATE type::thing('review_records', $record_id) SET
            task_id = $task_id,
            form_id = $form_id,
            `type` = 'rule_check',
            annotations = $annotations,
            cloud_annotations = [],
            rect_annotations = [],
            obb_annotations = [],
            measurements = [],
            dimension_document_version = 0,
            note = $detail,
            operator_id = $requester_id,
            operator_name = $requester_name,
            current_node = 'sj',
            slot_key = $slot_key,
            snapshot_hash = $snapshot_hash,
            record_revision = '1',
            confirmed_at = time::now(),
            created_at = time::now(),
            updated_at = time::now();
        COMMIT TRANSACTION;
    "#;
    db.query(sql)
        .bind(("task_id", task_id.clone()))
        .bind(("form_id", form_id.clone()))
        .bind(("project_id", params.project_id.clone()))
        .bind(("record_id", record_id.clone()))
        .bind(("title", title))
        .bind(("description", description))
        .bind(("model_name", params.model_name.clone()))
        .bind(("priority", params.priority.clone()))
        .bind(("requester_id", params.requester_id.clone()))
        .bind(("requester_name", params.requester_name.clone()))
        .bind(("components", components))
        .bind(("model_refnos", refnos))
        .bind(("fingerprint", fp.clone()))
        .bind(("run_id", finding.run_id.clone()))
        .bind(("seq", finding.seq))
        .bind(("annotations", annotations))
        .bind(("detail", finding.detail.clone()))
        .bind(("slot_key", slot_key))
        .bind(("snapshot_hash", snapshot_hash))
        .await
        .map_err(|e| WaiverError::Internal(anyhow::Error::from(e)))?
        .check()
        .map_err(|e| WaiverError::Internal(anyhow::Error::from(e)))?;

    // 2. 按需创建或回链 Waiver 记录；失败时补偿清理第 1 步写下的校审记录以防孤儿单据
    let rc_store = RuleCheckStore::new(db.clone());
    let waiver_res = if params.create_waiver {
        let reason = params
            .waiver_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("handed off to review task {task_id}"));
        rc_store
            .upsert_waiver(UpsertWaiverInput {
                fingerprint: fp.clone(),
                rule_id: finding.rule_id.clone(),
                engine: finding.engine.clone(),
                geom_hash: geom_hash.clone(),
                reason,
                actor: params.requester_id.clone(),
                expires_at: None,
                review_task_id: Some(task_id.clone()),
            })
            .await
            .map(|w| Some(w.status))
    } else {
        rc_store
            .attach_review_task(&fp, &task_id, &params.requester_id)
            .await
            .map(|opt| opt.map(|w| w.status))
    };

    let waiver_status = match waiver_res {
        Ok(st) => st,
        Err(err) => {
            let _ = db
                .query(
                    "BEGIN TRANSACTION;\
                     DELETE type::thing('review_records', $record_id);\
                     DELETE review_form_model WHERE form_id = $form_id;\
                     DELETE type::thing('review_tasks', $task_id);\
                     DELETE review_forms WHERE form_id = $form_id;\
                     COMMIT TRANSACTION;",
                )
                .bind(("record_id", record_id))
                .bind(("form_id", form_id))
                .bind(("task_id", task_id))
                .await;
            return Err(err);
        }
    };

    Ok(RuleReviewIssueHandoffResponse {
        task_id,
        form_id,
        record_id,
        run_id: finding.run_id.clone(),
        seq: finding.seq,
        fingerprint: fp,
        geom_hash,
        viewpoint,
        waiver_status,
    })
}

/// `GET /api/review/collision-data` 查询串（前端 `reviewApi.ts::CollisionQueryParams`）。
#[derive(Debug, Deserialize)]
pub struct CollisionQueryParams {
    pub project_id: Option<String>,
    pub refno: Option<String>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
}

/// `GET /api/review/collision-data` 响应（前端 `reviewApi.ts::CollisionDataResponse`）。
#[derive(Debug, Serialize)]
pub struct CollisionDataResponse {
    pub success: bool,
    pub data: Vec<CollisionItem>,
    pub total: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// 碰撞数据源不可用时的显式说明（A10）；有数据源时不出现，键集与旧端相同。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// 碰撞数据源接缝

/// 碰撞数据源不可用时写进 `reason` 的固定说明。
/// 以稳定 token `collision_source_unavailable` 开头，便于脚本判别；后面是给人看的原因与出处。
pub const COLLISION_SOURCE_UNAVAILABLE_REASON: &str = "collision_source_unavailable: gen-model 的模型数据面（e3d-direct/RocksDB）没有 collision_events 同形表，也没有碰撞事件生产者；碰撞数据源待接（docs/plans/2026-09-12-review-backend-port-plan.md Q4；docs/adr/ADR-075-review-data-persistence.md §未决）。本响应是显式空集，不是「查到了零条」。";

/// 「碰撞数据从哪来」的接缝。
/// 接入真实数据源时在这里加一个变体（持有 `QueryService` / direct store 句柄或 PMS 代理客户端），
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollisionSource {
    /// 没有可用的碰撞数据源。`reason` 原样进响应。
    Unavailable { reason: &'static str },
}

/// 一次碰撞查询的结果：要么有数据源并给出行，要么没有数据源并给出原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollisionQueryOutcome {
    Rows(Vec<CollisionItem>),
    Unavailable { reason: &'static str },
}

impl CollisionSource {
    /// 按 refno 集合查碰撞（`aux-data`：`model_refnos`；`collision-data`：`refno` 单值或不限）。
    pub fn query(&self, refnos: &[String], limit: i32, offset: i32) -> CollisionQueryOutcome {
        match self {
            CollisionSource::Unavailable { reason } => {
                info!(
                    "[REVIEW.integration] collision source unavailable; refnos={} limit={} offset={}",
                    refnos.len(),
                    limit,
                    offset
                );
                CollisionQueryOutcome::Unavailable { reason }
            }
        }
    }
}

/// 当前进程的碰撞数据源。
/// 今天恒为 [`CollisionSource::Unavailable`]：gen-model 没有 `collision_events` 的来源（见模块文档）。
/// 接入时把 `AppState.queries` 穿进来、按 `DbOptionExt` 配置挑实现，调用方不改。
pub fn collision_source() -> CollisionSource {
    CollisionSource::Unavailable {
        reason: COLLISION_SOURCE_UNAVAILABLE_REASON,
    }
}

// 鉴权（旧端 `expected_aux_auth`）

/// `aux-data` 的期望口令：环境变量 `AUX_DATA_UCODE`（缺省 `ZY`）/ `AUX_DATA_UKEY`（缺省空串）。
/// 前端 `AUX_DATA_DEFAULT_AUTH.uKey` 是一枚非空 token，所以服务端不设 `AUX_DATA_UKEY` 时前端默认口令
fn expected_aux_auth() -> (String, String) {
    let u_code = std::env::var("AUX_DATA_UCODE").unwrap_or_else(|_| "ZY".to_string());
    let u_key = std::env::var("AUX_DATA_UKEY").unwrap_or_default();
    (u_code, u_key)
}

/// 校验 `UCode` / `UKey` 头（HTTP 头名不区分大小写）。缺头与不匹配都是 401，与旧端相同。
fn check_aux_auth(headers: &HeaderMap) -> Result<(), StatusCode> {
    let u_code = headers.get("UCode").and_then(|v| v.to_str().ok());
    let u_key = headers.get("UKey").and_then(|v| v.to_str().ok());
    let (expected_ucode, expected_ukey) = expected_aux_auth();

    if u_code.is_none() || u_key.is_none() {
        warn!("[REVIEW.integration] aux-data request missing UCode/UKey headers");
        return Err(StatusCode::UNAUTHORIZED);
    }
    if u_code != Some(expected_ucode.as_str()) || u_key != Some(expected_ukey.as_str()) {
        warn!("[REVIEW.integration] aux-data request with invalid UCode/UKey headers");
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

// Handlers

/// `POST /api/review/aux-data` —— 外部模型中心 / PMS 查询辅助校审数据（碰撞 / 质量 / 二三维 / 规则）。
async fn get_aux_data(
    identity: Option<axum::Extension<RuleModelIdentity>>,
    headers: HeaderMap,
    Json(request): Json<AuxDataRequest>,
) -> Result<Json<AuxDataResponse>, StatusCode> {
    check_aux_auth(&headers)?;

    info!(
        "[REVIEW.integration] aux-data project_id={} form_id={} major={} requester_id={} refnos={} page={} page_size={} new_search={:?}",
        request.project_id,
        request.form_id,
        request.major,
        request.requester_id,
        request.model_refnos.len(),
        request.page,
        request.page_size,
        request.new_search
    );

    let offset = (request.page.max(1) - 1).saturating_mul(request.page_size.max(0));
    let (collision, reason) = match collision_source().query(
        &request.model_refnos,
        request.page_size,
        offset,
    ) {
        CollisionQueryOutcome::Rows(rows) => (rows, None),
        CollisionQueryOutcome::Unavailable { reason } => (Vec::new(), Some(reason.to_string())),
    };
    let lookup = async {
        let identity = identity
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("model identity unavailable"))?;
        let db = crate::db::ReviewStore::current().db().await?;
        query_for_review(&db, &identity.0, &request, offset).await
    }
    .await;
    let (rules, rules_total, rule_source) = lookup.unwrap_or_else(|error| {
        warn!("[REVIEW.integration] rule query failed: {error:#}");
        (Vec::new(), 0, RuleSource::unavailable("规则查询失败，请稍后重试"))
    });
    let total = (collision.len() + rules_total) as i32;

    Ok(Json(AuxDataResponse {
        rules_total, rule_source,
        code: 200,
        message: "ok".to_string(),
        page: request.page,
        page_size: request.page_size,
        total,
        data: AuxDataContent {
            collision,
            rules,
            ..Default::default()
        },
        reason,
    }))
}

/// `GET /api/review/collision-data` —— 按 refno 查碰撞记录（匿名，前端「碰撞数据查询」面板）。
async fn get_collision_data(Query(params): Query<CollisionQueryParams>) -> impl IntoResponse {
    let limit = params.limit.unwrap_or(100);
    let offset = params.offset.unwrap_or(0);
    info!(
        "[REVIEW.integration] collision-data project_id={:?} refno={:?} limit={} offset={}",
        params.project_id, params.refno, limit, offset
    );

    let refnos: Vec<String> = params.refno.iter().cloned().collect();
    let (data, reason) = match collision_source().query(&refnos, limit, offset) {
        CollisionQueryOutcome::Rows(rows) => (rows, None),
        CollisionQueryOutcome::Unavailable { reason } => (Vec::new(), Some(reason.to_string())),
    };
    let total = data.len() as i32;

    (
        StatusCode::OK,
        Json(CollisionDataResponse {
            success: true,
            data,
            total,
            error_message: None,
            reason,
        }),
    )
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::Request};
    use tower::ServiceExt;

    fn sorted_keys(value: &serde_json::Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("payload must be a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    fn app() -> Router<()> {
        routes::<()>()
    }

    fn sample_request_body() -> String {
        serde_json::json!({
            "project_id": "2410",
            "model_refnos": ["24381_1001"],
            "major": "pipe",
            "requester_id": "user-001",
            "page": 1,
            "page_size": 20,
            "form_id": "FORM-123"
        })
        .to_string()
    }

    async fn json_body(response: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json body")
    }

    #[tokio::test]
    async fn aux_data_rejects_incorrect_auth_headers() {
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/review/aux-data")
                    .header("content-type", "application/json")
                    .header("UCode", "WRONG").header("UKey", "WRONG").body(Body::from(sample_request_body())).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    /// 缺头与错头同为 401（旧端两条 `return Err(UNAUTHORIZED)` 分支的第一条）。
    #[tokio::test]
    async fn aux_data_rejects_missing_auth_headers() {
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/review/aux-data")
                    .header("content-type", "application/json")
                    .body(Body::from(sample_request_body())).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    /// 是显式空集 + `reason`，不是 mock 的两条假碰撞；`page` / `page_size` 回显；键集比旧端只多 `reason`。
    #[tokio::test]
    async fn aux_data_accepts_matching_auth_headers_and_answers_explicit_empty_set_with_reason() {
        let (u_code, u_key) = expected_aux_auth();
        let response = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/review/aux-data")
                    .header("content-type", "application/json")
                    .header("ucode", u_code).header("ukey", u_key).body(Body::from(sample_request_body())).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload = json_body(response).await;
        assert_eq!(
            sorted_keys(&payload),
            [
                "code",
                "data",
                "message",
                "page",
                "page_size",
                "reason",
                "rule_source",
                "rules_total",
                "total"
            ]
        );
        assert_eq!(payload["code"], 200);
        assert_eq!(payload["message"], "ok");
        assert_eq!(payload["page"], 1);
        assert_eq!(payload["page_size"], 20);
        assert_eq!(payload["total"], 0);
        assert_eq!(
            sorted_keys(&payload["data"]),
            ["collision", "otverification", "quality", "rules"]
        );
        for bucket in ["collision", "quality", "otverification", "rules"] {
            assert_eq!(payload["data"][bucket], serde_json::json!([]), "{bucket}");
        }
        let reason = payload["reason"].as_str().expect("reason is a string");
        assert!(
            reason.starts_with("collision_source_unavailable"),
            "reason must start with the stable token: {reason}"
        );
        assert_eq!(reason, COLLISION_SOURCE_UNAVAILABLE_REASON);
    }

    /// 键集比旧端只多 `reason`（`error_message` 为 None 时旧端也不序列化）。
    #[tokio::test]
    async fn collision_data_answers_explicit_empty_set_with_reason() {
        let response = app()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/review/collision-data?refno=24381_145018&limit=100&offset=0")
                    .body(Body::empty()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload = json_body(response).await;
        assert_eq!(
            sorted_keys(&payload),
            ["data", "reason", "success", "total"]
        );
        assert_eq!(payload["success"], true);
        assert_eq!(payload["data"], serde_json::json!([]));
        assert_eq!(payload["total"], 0);
        assert_eq!(payload["reason"], COLLISION_SOURCE_UNAVAILABLE_REASON);
    }

    #[tokio::test]
    async fn collision_data_accepts_empty_query_and_rejects_malformed_numbers() {
        let ok = app()
            .oneshot(
                Request::builder()
                    .uri("/api/review/collision-data")
                    .body(Body::empty()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let bad = app()
            .oneshot(
                Request::builder()
                    .uri("/api/review/collision-data?limit=abc")
                    .body(Body::empty()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }

    /// 有数据源时的形状就是旧端的形状：`reason` 不出现，`CollisionItem` 的 12 个键名（含 `ObjectTow*` 拼写）
    #[test]
    fn legacy_shapes_are_preserved_when_a_source_exists() {
        let item = CollisionItem {
            object_one_loc: "/PIPE-001".into(),
            object_one: "24381_145018".into(),
            object_two_loc: "/STRU-002".into(),
            object_two: "24381_145020".into(),
            error_msg: "硬碰撞".into(),
            object_one_major: "管道".into(),
            object_two_major: "结构".into(),
            check_usr: "system".into(),
            check_date: "2026-09-13".into(),
            up_usr: String::new(),
            up_time: String::new(),
            error_status: "pending".into(),
        };
        let item_json = serde_json::to_value(&item).expect("serialize");
        assert_eq!(
            sorted_keys(&item_json),
            [
                "CheckDate",
                "CheckUsr",
                "ErrorMsg",
                "ErrorStatus",
                "ObjectOne",
                "ObjectOneLoc",
                "ObjectOneMajor",
                "ObjectTow",
                "ObjectTowLoc",
                "ObjectTwoMajor",
                "UpTime",
                "UpUsr",
            ]
        );
        let aux = serde_json::to_value(AuxDataResponse {
            rules_total: 0, rule_source: RuleSource::default(),
            code: 200,
            message: "ok".into(),
            page: 1,
            page_size: 20,
            total: 1,
            data: AuxDataContent { collision: vec![item.clone()],..Default::default() },
            reason: None,
        })
        .expect("serialize");
        assert_eq!(
            sorted_keys(&aux),
            ["code", "data", "message", "page", "page_size", "rule_source", "rules_total", "total"]
        );
        let collision = serde_json::to_value(CollisionDataResponse {
            success: true,
            data: vec![item],
            total: 1,
            error_message: None,
            reason: None,
        })
        .expect("serialize");
        assert_eq!(sorted_keys(&collision), ["data", "success", "total"]);
    }

    #[test]
    fn collision_source_is_unavailable_today_and_reports_the_fixed_reason() {
        let source = collision_source();
        assert_eq!(
            source,
            CollisionSource::Unavailable { reason: COLLISION_SOURCE_UNAVAILABLE_REASON }
        );
        assert_eq!(
            source.query(&["24381_1001".to_string()], 100, 0),
            CollisionQueryOutcome::Unavailable { reason: COLLISION_SOURCE_UNAVAILABLE_REASON }
        );
        assert!(COLLISION_SOURCE_UNAVAILABLE_REASON.starts_with("collision_source_unavailable:"));
    }

    /// 那两条方法·路径，少一条前端静默 404、多一条是契约外扩面。`common.rs` 的总护栏明确把这两条
    #[test]
    fn integration_routes_are_registered_verbatim() {
        let source = include_str!("integration.rs");
        let body = source
            .split_once("pub fn routes<S>() -> Router<S>")
            .expect("routes must exist")
            .1
            .split_once("\n}")
            .expect("routes body must close").0;
        let registrations: Vec<&str> = body
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with(".route("))
            .collect();
        assert_eq!(
            registrations,
            [
                ".route(\"/api/review/aux-data\", post(get_aux_data))",
                ".route(\"/api/review/collision-data\", get(get_collision_data))",
            ],
            "{body}"
        );
    }

    #[tokio::test]
    async fn query_rule_items_and_create_review_issue_work_end_to_end_on_mem_surreal() {
        use aios_rule_check::ReadinessStatus;
        use aios_rule_check::store::{CheckRunRecord, CheckRunStatus, CheckRunSummary, RuleCheckStore};
        use aios_rule_check::waiver::{TransitionWaiverInput, WaiverAction};
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem surreal");
        db.use_ns("review_rule_handoff_test")
            .use_db("e2e")
            .await
            .unwrap();
        let rc_store = RuleCheckStore::new(db.clone());
        rc_store.apply_schema().await.unwrap();
        db.query(super::super::schema::REVIEW_SCHEMA_SURQL)
            .await
            .unwrap()
            .check()
            .unwrap();
        let run = CheckRunRecord {
            bran_refno: None, attr_refnos: None,
            run_id: "rc-handoff-1".to_string(),
            project: "AMS".to_string(),
            mdb: "/ALL".to_string(),
            namespace: "1516".to_string(),
            status: CheckRunStatus::Completed,
            durable: true,
            engines: vec!["spatial".to_string()],
            rules: None,
            scope: None,
            precise: true,
            respect_scope: false,
            readiness_status: ReadinessStatus::Passed,
            watermarks: Vec::new(),
            summary: CheckRunSummary::default(),
            warnings: Vec::new(),
            error: None,
            rule_pack_revision: 0,
            rule_pack_checksum: None,
            parent_run_id: None,
            delta_stats: None,
            created_at: "2026-12-04T09:00:00Z".to_string(),
            started_at: Some("2026-12-04T09:00:01Z".to_string()),
            finished_at: Some("2026-12-04T09:00:02Z".to_string()),
            elapsed_ms: 1000,
        };
        rc_store.create_run(&run).await.unwrap();

        let finding = CheckRunFinding {
            evidence: None,
            exact_surface_mm: None, highlight_color: None, copy_named: false, margin_mm: None,
            kind: "violation".into(), effective_requirement: String::new(), reason: None,
            run_id: "rc-handoff-1".to_string(),
            seq: 0,
            engine: "spatial".to_string(),
            rule_id: "layout-001".to_string(),
            issue: 178,
            discipline: "布置".to_string(),
            severity: "error".to_string(),
            fingerprint: "v1:abcdef0123456789abcdef01".to_string(),
            source_refno: "7997/100".to_string(),
            target_refno: Some("7997/200".to_string()),
            room_num: None,
            branch_refno: None,
            highlight_refnos: vec!["7997_100".to_string(), "7997_200".to_string()],
            measured_mm: Some(30.0),
            threshold_mm: Some(100.0),
            accuracy: "exact-surface".to_string(),
            detail: "pipe 30mm to wall".to_string(),
            witness: Some(StoredWitnessJson {
                source_point: [100.0, 200.0, 300.0],
                target_point: [130.0, 200.0, 300.0],
                intersects: false,
                method: "mesh_surface".to_string(),
            }),
        };
        rc_store
            .insert_findings_batch(&[finding.clone()])
            .await
            .unwrap();

        // 1. aux-data 规则查询命中 refno=7997_100，并校验分页 total 与 limit=0 口径
        let (items, total_active) = read_rule_page(&rc_store, &run.run_id, &["7997_100".to_string()], 20, 0, None)
            .await
            .unwrap();
        assert_eq!(total_active, 1);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].fingerprint, finding.fingerprint);
        assert!(items[0].witness.is_some());

        let (zero_items, zero_total) = read_rule_page(&rc_store, &run.run_id, &["7997_100".to_string()], 0, 0, None)
            .await
            .unwrap();
        assert!(zero_items.is_empty());
        assert_eq!(zero_total, 1);

        // 2. 交接生成三维校审提资单 + review_forms 主单 + BCF 视点 + 槽位批注 + UnderReview 豁免
        let handoff = create_review_issue_from_finding_on(
            &db,
            &finding,
            &CreateRuleReviewIssueParams {
                project_id: "2410".to_string(),
                requester_id: "u-001".to_string(),
                requester_name: "Designer".to_string(),
                model_name: "AMS".to_string(),
                title: None,
                description: None,
                priority: "high".to_string(),
                create_waiver: true,
                waiver_reason: Some("space constrained".to_string()),
            },
        )
        .await
        .unwrap();
        assert!(handoff.task_id.starts_with("rc-issue-"));
        assert!(handoff.record_id.starts_with("slot-"));
        assert_eq!(handoff.waiver_status, Some(WaiverStatus::UnderReview));
        assert!(handoff.viewpoint.witness_line.is_some());
        let request = AuxDataRequest {
            project_id: "2410".into(),
            form_id: handoff.form_id.clone(),
            task_id: Some(handoff.task_id.clone()),
            rule_run_id: None,
            history_run_id: None,
            model_refnos: vec!["7997_100".into()],
            major: "BZ".into(),
            requester_id: "u-001".into(),
            page: 1,
            page_size: 100,
            new_search: None,
        };
        let binding = resolve_binding(&db, &request)
            .await
            .unwrap()
            .expect("bound review task");
        let identity = RuleModelIdentity {
            project: run.project.clone(),
            mdb: run.mdb.clone(),
            namespace: run.namespace.clone(),
        };
        let latest = CheckRunRecord {
            run_id: "rc-unrelated".into(),
            status: CheckRunStatus::Degraded,
            created_at: "2026-12-04T09:00:06Z".into(),
            ..run.clone()
        };
        rc_store.create_run(&latest).await.unwrap();
        let selected = select_rule_run(&rc_store, &identity, &binding, &request, &[])
            .await
            .unwrap();
        assert_eq!(selected.status, "bound");
        assert_eq!(selected.run_id.as_deref(), Some(run.run_id.as_str()));
        let mut unbound = binding;
        unbound.rule_fingerprint = Some("wrong".into());
        assert_eq!(
            select_rule_run(&rc_store, &identity, &unbound, &request, &[])
                .await
                .unwrap()
                .status,
            "unavailable"
        );
        unbound.rule_run_id = None;
        unbound.rule_seq = None;
        unbound.rule_fingerprint = None;
        let mut full = run.clone();
        full.run_id = "rc-full".into();
        full.rule_pack_checksum = Some(aios_rule_check::governance::RulePackRecord::builtin_default("AMS").checksum);
        full.engines = aios_rule_check::orchestrator::ALL_ENGINES
            .iter()
            .map(|s| s.to_string())
            .collect();
        full.summary.automatic_scope = true;
        full.summary.rules_run = 1;
        full.summary.details_complete = true;
        full.summary.rule_results.push(aios_rule_check::coverage::RuleReport {
            assessment: aios_rule_check::coverage::Assessment::new(
                aios_rule_check::coverage::Coverage::checked("source", 1),
                "≥100 mm",
                0,
                0,
            ),
            ..Default::default()
        });
        full.watermarks = vec![aios_rule_check::DbnumWatermarkSnapshot {
            dbnum: 7997,
            owner_project: "AMS".into(),
            db_type: "DESI".into(),
            initialized: true,
            applied_sesno: 12,
            model_sesno: 12,
            file_latest_sesno: 12,
            write_status: None,
        }];
        assert!(!complete_scope(&full));
        let mut legacy = full.clone();
        legacy.run_id = "rc-old-coverage".into();
        rc_store.create_run(&legacy).await.unwrap();
        let mut legacy_request = request.clone();
        legacy_request.rule_run_id = Some(legacy.run_id.clone());
        let pinned = select_rule_run(&rc_store, &identity, &unbound, &legacy_request, &full.watermarks).await.unwrap();
        assert_eq!(pinned.status, "unavailable");
        legacy_request.history_run_id = Some(legacy.run_id.clone());
        let history = select_rule_run(&rc_store, &identity, &unbound, &legacy_request, &full.watermarks).await.unwrap();
        assert_eq!(history.status, "history");
        assert!(history.reason.unwrap().contains("历史覆盖未知"));
        assert!(history.verdict.is_none());
        full.summary.geometry_coverage_version = aios_rule_check::store::GEOMETRY_COVERAGE_VERSION;
        rc_store.create_run(&full).await.unwrap();
        let mut local = full.clone();
        local.engines = vec!["spatial".into()];
        assert!(!complete_scope(&local));
        local = full.clone();
        local.summary.rule_results[0].assessment.coverage.pending = 1;
        assert!(!complete_scope(&local));
        let current = select_rule_run(&rc_store, &identity, &unbound, &request, &full.watermarks)
            .await
            .unwrap();
        assert_eq!(current.run_id.as_deref(), Some("rc-full"));
        assert!(current.newer_incomplete);
        assert_eq!(
            select_rule_run(&rc_store, &identity, &unbound, &request, &[])
                .await
                .unwrap()
                .status,
            "unavailable"
        );
        rc_store
            .create_run(&CheckRunRecord {
                run_id: "rc-newer".into(),
                created_at: "2026-12-05T09:00:06Z".into(),
                ..full.clone()
            })
            .await
            .unwrap();
        let mut wrong = request;
        wrong.rule_run_id = Some("rc-full".into());
        assert_eq!(
            select_rule_run(&rc_store, &identity, &unbound, &wrong, &full.watermarks)
                .await
                .unwrap()
                .run_id
                .as_deref(),
            Some("rc-full")
        );
        wrong.rule_run_id = Some("rc-unrelated".into());
        assert_eq!(
            select_rule_run(&rc_store, &identity, &unbound, &wrong, &full.watermarks)
                .await
                .unwrap()
                .status,
            "unavailable"
        );
        wrong.project_id = "other".into();
        assert!(resolve_binding(&db, &wrong).await.unwrap().is_none());
        wrong.project_id = "2410".into();
        wrong.model_refnos = vec!["1/999".into()];
        assert!(resolve_binding(&db, &wrong).await.unwrap().is_none());

        // P0-1 & P0-2 & P1-6 实跑防回归：以生产 TaskRow / ReviewRecordRow 反序列化，并核验 review_forms 主单
        let mut task_resp = db
            .query("SELECT * FROM review_tasks WHERE form_id = $fid;")
            .bind(("fid", handoff.form_id.clone()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let task_rows: Vec<super::super::common::TaskRow> = task_resp.take(0).unwrap();
        assert_eq!(task_rows.len(), 1);
        assert!(task_rows[0].created_at.is_some());
        assert!(task_rows[0].updated_at.is_some());

        let mut rec_resp = db
            .query("SELECT * FROM review_records WHERE task_id = $tid;")
            .bind(("tid", handoff.task_id.clone()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let rec_rows: Vec<super::super::records::ReviewRecordRow> = rec_resp.take(0).unwrap();
        assert_eq!(rec_rows.len(), 1);
        assert!(rec_rows[0].confirmed_at.is_some());
        assert_eq!(rec_rows[0].record_revision.as_deref(), Some("1"));
        assert!(rec_rows[0].slot_key.is_some());
        assert!(rec_rows[0].snapshot_hash.is_some());

        let mut form_resp = db
            .query("SELECT form_id, status, task_created FROM review_forms WHERE form_id = $fid;")
            .bind(("fid", handoff.form_id.clone()))
            .await
            .unwrap()
            .check()
            .unwrap();
        let form_rows: Vec<serde_json::Value> = form_resp.take(0).unwrap();
        assert_eq!(form_rows.len(), 1);
        assert_eq!(form_rows[0]["status"], "draft");
        assert_eq!(form_rows[0]["task_created"], true);
        let waiver = rc_store
            .get_waiver(&finding.fingerprint)
            .await
            .unwrap().unwrap();
        assert_eq!(waiver.review_task_id.as_deref(), Some(handoff.task_id.as_str()));

        rc_store
            .transition_waiver(
                &finding.fingerprint,
                TransitionWaiverInput {
                    action: WaiverAction::Approve,
                    actor: "lead-001".to_string(),
                    note: Some("accepted".to_string()),
                    new_geom_hash: None,
                    expires_at: None,
                },
            )
            .await
            .unwrap();
        let (after_accept, after_total) =
            read_rule_page(&rc_store, &run.run_id, &["7997_100".to_string()], 20, 0, None)
                .await
                .unwrap();
        assert!(
            after_accept.is_empty() && after_total == 0,
            "accepted waiver with matching geom_hash must suppress rule item"
        );
    }
}
