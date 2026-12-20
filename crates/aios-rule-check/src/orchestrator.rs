//! 统一异步规则校验编排器（GitHub #513：`POST /api/v1/rule-check/runs`）。
//! 将空间净距（`spatial`）、BRAN 拓扑（`bran`）、房间语义（`rooms`）、属性/命名/火灾分区（`attrs`）
//! 四大引擎收敛到一条可持久化、可追踪水位快照、可取消、可分页查询的异步任务流：
//! - 入参在边界严格校验（引擎白名单、规则 ID 存在性、SITE/ZONE scope refno）；
//! - 启动前冻结 `(dbnum, applied_sesno, model_sesno)` 双水位快照并拦截在途写库（`dbnum_write_state = writing`）；
//! - 后台任务持有 `watch::Receiver<bool>` 取消信号与 RAII 清理守卫，任一引擎间隙响应取消并落终态；
//! - 所有违规项按 PR #514 同口径 `v1:<24-hex>` 指纹持久化到 `rule_check_findings`。

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use aios_core::RefU64;
use chrono::Utc;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::host::DbSetProvider;

use super::delta::{
    CreateDeltaRunParams, ValidatedDeltaRunPlan, check_baseline_compatibility, compute_dirty_cone,
    diff_finding_fingerprints, max_monotone_spatial_radii_mm, merge_delta_findings, validate_delta_run_params,
};
use super::governance::RulePackRecord;
use super::readiness::{ReadinessAuditReport, ReadinessStatus, collect_readiness_audit_with_options};
use super::store::{
    CheckRunFinding, CheckRunRecord, CheckRunStatus, CheckRunSummary, DeltaRunStats, RuleCheckStore,
    normalize_attr_results, normalize_bran_results, normalize_room_results, normalize_spatial_results,
    summarize_findings,
};
use super::{
    ElementAttributes, MemoizedElementAttributes, RunOptions, SpatialSnapshot, attr_rules, bran_rules,
    load_spatial_snapshot_with_host, parse_scope_refnos, room_rules, rule_supports_dirty_cone_filter,
    run_with_snapshot_with_host, select_rules,
};
use crate::coverage::{RuleReport, overall};

pub const ENGINE_SPATIAL: &str = "spatial";
pub const ENGINE_BRAN: &str = "bran";
pub const ENGINE_ROOMS: &str = "rooms";
pub const ENGINE_ATTRS: &str = "attrs";

pub const ALL_ENGINES: &[&str] = &[ENGINE_SPATIAL, ENGINE_BRAN, ENGINE_ROOMS, ENGINE_ATTRS];

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

fn generate_run_id() -> String {
    let ts_ms = Utc::now().timestamp_millis().max(0) as u64;
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(ts_ms);
    hasher.write_u64(seq);
    let entropy = (hasher.finish() & 0xffff_ffff) as u32;
    format!("rc-{ts_ms:013}-{seq:06}-{entropy:08x}")
}

/// 启动统一规则校验任务的参数（已做边界解析前由 HTTP DTO 转换）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateRunParams {
    #[serde(default)]
    pub bran_refno: Option<String>,
    #[serde(default)]
    pub attr_refnos: Option<Vec<String>>,
    /// 指定运行的引擎子集；缺省运行全部 4 个引擎（`spatial`/`bran`/`rooms`/`attrs`）。
    #[serde(default)]
    pub engines: Option<Vec<String>>,
    /// 指定规则 ID 子集；缺省运行所选引擎下的全部内置规则。
    #[serde(default)]
    pub rules: Option<Vec<String>>,
    /// 可选 `SITE` / `ZONE` refno 列表，收窄评测范围。
    #[serde(default)]
    pub scope: Option<Vec<String>>,
    /// 空间净距是否启用真实网格外表面距复核。
    #[serde(default)]
    pub precise: bool,
    /// BRAN 显式点名规则是否继续遵守仪表管适用范围。
    #[serde(default)]
    pub respect_scope: bool,
    /// 就绪状态为 `degraded` 或局部 `uncheckable` 时是否允许降级执行（缺省 `true`）。
    #[serde(default = "default_allow_degraded")]
    pub allow_degraded: bool,
    /// 存在 `dbnum_write_state = writing` 时是否强制放行（缺省 `false`，默认 409 拦停）。
    #[serde(default)]
    pub allow_while_writing: bool,
}

fn default_allow_degraded() -> bool { true }

/// 规则校验任务运行上下文（由 web_service 注入项目身份与数据提供方）。
#[derive(Clone)]
pub struct RunExecutionContext {
    pub project: String,
    pub mdb: String,
    pub namespace: String,
    pub attrs: Arc<dyn ElementAttributes>,
    pub meshes_dir: PathBuf,
    pub durable: bool,
    pub mbd_service: Option<Arc<dyn DbSetProvider>>,
}

/// 创建任务时的边界校验与前置拦截错误。
#[derive(Debug)]
pub enum StartRunError {
    BadRequest(String),
    WritingInProgress { writing_dbnums: Vec<u32>, },
    PreconditionFailed { message: String, readiness: Box<ReadinessAuditReport>, },
    Internal(anyhow::Error),
}

/// 取消任务的显式结果。
#[derive(Debug)]
pub enum CancelRunOutcome {
    Cancelled(CheckRunRecord),
    AlreadyCancelled(CheckRunRecord),
    AlreadyTerminal(CheckRunRecord),
    NotFound,
}

/// 边界校验：规范化引擎清单、检查未知规则 ID 并解析 `scope` refnos。
#[derive(Debug, Clone)]
pub struct ValidatedRunPlan {
    pub bran_refno: Option<RefU64>,
    pub attr_refnos: Option<Vec<RefU64>>,
    pub engines: Vec<String>,
    pub rules_by_engine: BTreeMap<String, Option<Vec<String>>>,
    pub scope_raw: Option<Vec<String>>,
    pub scope_refnos: Option<Vec<RefU64>>,
    pub precise: bool,
    pub respect_scope: bool,
    pub allow_degraded: bool,
    pub allow_while_writing: bool,
}

pub fn validate_create_run_params(params: &CreateRunParams) -> Result<ValidatedRunPlan, String> {
    if params.rules.as_ref().is_some_and(Vec::is_empty) || params.engines.as_ref().is_some_and(Vec::is_empty) {
        return Err("规则或引擎显式选择不能为空".into());
    }
    let parse_one = |token: &str| -> Result<RefU64, String> {
        let ids = parse_scope_refnos(Some(token))?.unwrap_or_default();
        if ids.len() != 1 || token.trim().contains([',', ';', ' ']) {
            return Err(format!("构件编号无效: {token}"));
        }
        Ok(ids[0])
    };
    let bran_refno = params.bran_refno.as_deref().map(parse_one).transpose()?;
    let attr_refnos = params
        .attr_refnos
        .as_ref()
        .map(|ids| ids.iter().map(|id| parse_one(id)).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    if attr_refnos.as_ref().is_some_and(Vec::is_empty) || params.scope.as_ref().is_some_and(Vec::is_empty) {
        return Err("显式检查范围不能为空".into());
    }
    if let Some(scope) = &params.scope {
        for token in scope {
            parse_one(token)?;
        }
    }
    // 1. 引擎白名单
    let engines: Vec<String> = match &params.engines {
        Some(list) if !list.is_empty() => {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for raw in list {
                let norm = raw.trim().to_ascii_lowercase();
                if !ALL_ENGINES.contains(&norm.as_str()) {
                    return Err(format!("未知规则引擎 '{raw}'，允许值: {}", ALL_ENGINES.join(", ")));
                }
                if seen.insert(norm.clone()) {
                    out.push(norm);
                }
            }
            out
        }
        _ => ALL_ENGINES.iter().map(|s| (*s).to_string()).collect(),
    };

    // 2. scope refnos 校验
    let (scope_raw, scope_refnos) = match &params.scope {
        Some(tokens) if !tokens.is_empty() => {
            let joined = tokens.join(",");
            let parsed = parse_scope_refnos(Some(&joined))?;
            let raw_clean: Vec<String> = parsed
                .as_ref()
                .map(|v| v.iter().map(|r| r.to_pdms_str()).collect())
                .unwrap_or_default();
            (Some(raw_clean), parsed)
        }
        _ => (None, None),
    };

    // 3. 按引擎分发并校验 rules 白名单（去重、拦截纯空白列表，并裁剪掉无命中规则的引擎）
    let mut rules_by_engine: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut active_engines = engines;
    if let Some(requested) = params.rules.as_ref().filter(|v| !v.is_empty()) {
        let mut cleaned_rules = Vec::new();
        let mut seen_rules = HashSet::new();
        for raw in requested {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen_rules.insert(trimmed.to_string()) {
                cleaned_rules.push(trimmed.to_string());
            }
        }
        if cleaned_rules.is_empty() {
            return Err("rules 列表不能全为空白字符串".to_string());
        }
        let spatial_ids: HashSet<&str> = super::rules_catalog().into_iter().map(|r| r.id).collect();
        let bran_ids: HashSet<&str> = bran_rules::bran_rules_catalog()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let room_ids: HashSet<&str> = room_rules::room_rules_catalog()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let attr_ids: HashSet<&str> = attr_rules::attr_rules_catalog()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let mut bucket: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut unknown = Vec::new();
        for id in &cleaned_rules {
            let id_str = id.as_str();
            let mut matched = false;
            if active_engines.iter().any(|e| e == ENGINE_SPATIAL) && spatial_ids.contains(id_str) {
                bucket.entry(ENGINE_SPATIAL).or_default().push(id.clone());
                matched = true;
            }
            if active_engines.iter().any(|e| e == ENGINE_BRAN) && bran_ids.contains(id_str) {
                bucket.entry(ENGINE_BRAN).or_default().push(id.clone());
                matched = true;
            }
            if active_engines.iter().any(|e| e == ENGINE_ROOMS) && room_ids.contains(id_str) {
                bucket.entry(ENGINE_ROOMS).or_default().push(id.clone());
                matched = true;
            }
            if active_engines.iter().any(|e| e == ENGINE_ATTRS) && attr_ids.contains(id_str) {
                bucket.entry(ENGINE_ATTRS).or_default().push(id.clone());
                matched = true;
            }
            if !matched {
                unknown.push(id.clone());
            }
        }
        if !unknown.is_empty() {
            return Err(format!("所选引擎 {:?} 中不存在以下规则 id: {}", active_engines, unknown.join(", ")));
        }
        active_engines.retain(|engine| {
            bucket
                .get(engine.as_str())
                .is_some_and(|ids| !ids.is_empty())
        });
        for engine in &active_engines {
            let ids = bucket.remove(engine.as_str()).unwrap_or_default();
            rules_by_engine.insert(engine.clone(), Some(ids));
        }
    } else {
        for engine in &active_engines {
            rules_by_engine.insert(engine.clone(), None);
        }
    }

    if params
        .rules
        .as_ref()
        .is_some_and(|ids| ids.iter().any(|id| id.trim() == "hvac-006"))
        && attr_refnos
            .as_ref()
            .is_none_or(|ids| ids.iter().collect::<HashSet<_>>().len() < 2)
    {
        return Err("支吊架间距需要按顺序选择至少两个不同构件".into());
    }
    if bran_refno.is_some() && !active_engines.iter().any(|e| e == ENGINE_BRAN)
        || attr_refnos.is_some() && !active_engines.iter().any(|e| e == ENGINE_ATTRS)
    {
        return Err("指定范围没有对应的引擎".into());
    }
    if scope_refnos.is_some()
        && (active_engines.iter().any(|e| e == ENGINE_ROOMS)
            || (active_engines.iter().any(|e| e == ENGINE_ATTRS) && attr_refnos.is_none())
            || active_engines.iter().all(|e| e == ENGINE_ATTRS))
    {
        return Err("房间和属性规则不支持 SITE/ZONE 局部运行，请分别选择检查范围".into());
    }
    Ok(ValidatedRunPlan {
        bran_refno, attr_refnos,
        engines: active_engines,
        rules_by_engine,
        scope_raw,
        scope_refnos,
        precise: params.precise,
        respect_scope: params.respect_scope,
        allow_degraded: params.allow_degraded,
        allow_while_writing: params.allow_while_writing,
    })
}

/// 进程级异步规则校验任务管理器（追踪活跃任务的取消信号）。
pub struct CheckRunManager {
    active: DashMap<String, watch::Sender<bool>>,
    store: RuleCheckStore,
}

static GLOBAL_MANAGER: OnceLock<CheckRunManager> = OnceLock::new();

impl CheckRunManager {
    pub fn new() -> Self {
        Self { active: DashMap::new(), store: RuleCheckStore::global() }
    }

    pub fn global() -> &'static Self { GLOBAL_MANAGER.get_or_init(Self::new) }

    pub fn active_count(&self) -> usize { self.active.len() }

    pub fn is_active(&self, run_id: &str) -> bool { self.active.contains_key(run_id) }

    async fn prepare_queued_run(
        &self,
        plan: &ValidatedRunPlan,
        requested_rules: Option<Vec<String>>,
        ctx: &RunExecutionContext,
        mode_label: &str,
        persist: bool,
    ) -> Result<(CheckRunRecord, ReadinessAuditReport, RulePackRecord), StartRunError> {
        if persist && !ctx.durable {
            return Err(StartRunError::BadRequest(
                "正式校验需要持久化存储，请使用快速检查".into(),
            ));
        }
        if let Some(ref scopes) = plan.scope_refnos {
            let resolved = crate::resolve_site_zone_scope(scopes, ctx.attrs.as_ref());
            if resolved.applied.len() != scopes.len() {
                return Err(StartRunError::BadRequest("SITE/ZONE 检查范围无效，未执行校验".into()));
            }
            if let Some(branch) = plan.bran_refno {
                if !crate::in_site_zone_scope(branch, &resolved, ctx.attrs.as_ref()) {
                    return Err(StartRunError::BadRequest("选中管道不在检查范围内".into()));
                }
            }
        }
        let readiness = collect_readiness_audit_with_options(
            Some(Arc::clone(&ctx.attrs)),
            &ctx.meshes_dir,
            plan.allow_while_writing,
        )
        .await;
        let writing_dbnums: Vec<u32> = readiness
            .watermarks
            .iter()
            .filter(|w| w.is_writing())
            .map(|w| w.dbnum)
            .collect();
        if !writing_dbnums.is_empty() && !plan.allow_while_writing {
            return Err(StartRunError::WritingInProgress { writing_dbnums });
        }

        let worst_selected = plan
            .engines
            .iter()
            .filter_map(|e| readiness.engine_readiness.get(e).copied())
            .fold(ReadinessStatus::Passed, ReadinessStatus::worst);
        let all_uncheckable = plan.engines.iter().all(|e| {
            matches!(
                readiness.engine_readiness.get(e),
                Some(ReadinessStatus::Uncheckable | ReadinessStatus::Failed)
            )
        });
        if worst_selected == ReadinessStatus::Failed {
            return Err(StartRunError::PreconditionFailed {
                message: format!("数据就绪探针失败或存在水位不变量损坏，已拒绝启动{mode_label}"),
                readiness: Box::new(readiness),
            });
        }
        if !plan.allow_degraded && worst_selected != ReadinessStatus::Passed {
            return Err(StartRunError::PreconditionFailed {
                message: format!("所选引擎就绪状态为 {}，当前请求要求 allow_degraded=false", worst_selected.as_str()),
                readiness: Box::new(readiness),
            });
        }
        if all_uncheckable {
            return Err(StartRunError::PreconditionFailed {
                message: "所选引擎前置条件均未就绪（uncheckable），请先完成空间树装载或库初始化".to_string(),
                readiness: Box::new(readiness),
            });
        }

        let active_pack = self
            .store
            .get_active_rule_pack(&ctx.project)
            .await
            .map_err(StartRunError::Internal)?;
        let disabled = active_pack.disabled_rule_ids();
        if let Some(id) = requested_rules
            .as_ref()
            .and_then(|ids| ids.iter().find(|id| disabled.contains(id.trim())))
        {
            return Err(StartRunError::BadRequest(format!("项目规则包已禁用 {id}，请调整勾选")));
        }
        if plan.engines.iter().all(|e| {
            effective_engine_rule_ids(e, plan.rules_by_engine[e].clone(), &disabled).is_some_and(|v| v.is_empty())
        }) {
            return Err(StartRunError::BadRequest("当前没有启用的规则".into()));
        }
        let run_id = generate_run_id();
        let warnings = readiness.warnings.clone();
        let record = CheckRunRecord {
            bran_refno: plan.bran_refno.map(|v| v.to_pdms_str()),
            attr_refnos: plan.attr_refnos.as_ref().map(|ids| ids.iter().map(|v| v.to_pdms_str()).collect()),
            run_id,
            project: ctx.project.clone(),
            mdb: ctx.mdb.clone(),
            namespace: ctx.namespace.clone(),
            status: CheckRunStatus::Queued,
            durable: ctx.durable,
            engines: plan.engines.clone(),
            rules: requested_rules,
            scope: plan.scope_raw.clone(),
            precise: plan.precise,
            respect_scope: plan.respect_scope,
            readiness_status: worst_selected,
            watermarks: readiness.watermarks.clone(),
            summary: CheckRunSummary::default(),
            warnings,
            error: None,
            rule_pack_revision: active_pack.revision,
            rule_pack_checksum: Some(active_pack.checksum.clone()),
            parent_run_id: None,
            delta_stats: None,
            created_at: Utc::now().to_rfc3339(),
            started_at: None,
            finished_at: None,
            elapsed_ms: 0,
        };
        if persist {
            self.store.create_run(&record).await.map_err(StartRunError::Internal)?;
        }
        Ok((record, readiness, active_pack))
    }

    fn spawn_managed_run<F, Fut>(
        &'static self,
        panic_fallback_record: CheckRunRecord,
        panic_label: &'static str,
        build_task: F,
    ) where
        F: FnOnce(watch::Receiver<bool>) -> Fut,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let run_id = panic_fallback_record.run_id.clone();
        self.active.insert(run_id.clone(), cancel_tx);
        let task = build_task(cancel_rx);
        let store = self.store.clone();
        tokio::spawn(async move {
            let _guard = ActiveRunGuard { manager: self, run_id };
            let started = Instant::now();
            let handle = tokio::spawn(task);
            if let Err(join_err) = handle.await {
                let mut failed = panic_fallback_record;
                failed.status = CheckRunStatus::Failed;
                failed.error = Some(format!("{panic_label}: {join_err}"));
                failed.finished_at = Some(Utc::now().to_rfc3339());
                failed.elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                if let Err(derr) = store.delete_findings_for_run(&failed.run_id).await {
                    log::warn!("[rule_check.orchestrator] panic cleanup findings failed: {derr:#}");
                }
                if let Err(uerr) = store.update_run_if_active(&failed).await {
                    log::warn!("[rule_check.orchestrator] panic mark failed error: {uerr:#}");
                }
            }
        });
    }

    pub async fn quick_run(
        &self,
        params: CreateRunParams,
        ctx: RunExecutionContext,
    ) -> Result<QuickRunResponse, StartRunError> {
        let plan = validate_create_run_params(&params).map_err(StartRunError::BadRequest)?;
        let (record, readiness, pack) = self
            .prepare_queued_run(&plan, params.rules, &ctx, "快速检查", false)
            .await?;
        let (_tx, rx) = watch::channel(false);
        let pass = run_engines_pass(
            crate::host::host().as_ref(),
            &record.run_id,
            &plan,
            None,
            &ctx,
            &readiness,
            &pack,
            None,
            None,
            &rx,
            true,
        )
        .await;
        let mut warnings = record.warnings;
        warnings.extend(pass.warnings);
        let mut reasons = pass.degraded_reasons;
        if record.readiness_status != ReadinessStatus::Passed {
            reasons.push("readiness_degraded".into());
        }
        if pass.engines_succeeded == 0 {
            return Err(StartRunError::Internal(anyhow::anyhow!(
                "{}",
                pass.last_engine_error.unwrap_or_else(|| "没有引擎成功执行".into())
            )));
        }
        let summary = summarize_pass(&pass.findings, pass.reports, reasons, false);
        Ok(QuickRunResponse {
            rule_pack_revision: pack.revision,
            rule_pack_checksum: pack.checksum,
            readiness_status: record.readiness_status,
            warnings,
            summary,
            engines: pass.preview,
        })
    }

    /// 校验入参、检查写入状态与数据就绪度、持久化 `queued` 记录并异步启动后台评测。
    pub async fn start_run(
        &'static self,
        params: CreateRunParams,
        ctx: RunExecutionContext,
    ) -> Result<CheckRunRecord, StartRunError> {
        let plan = validate_create_run_params(&params).map_err(StartRunError::BadRequest)?;
        let (record, readiness, active_pack) = self
            .prepare_queued_run(&plan, params.rules, &ctx, "规则校验", true)
            .await?;
        let initial_record = record.clone();
        let store = self.store.clone();
        self.spawn_managed_run(record.clone(), "规则校验后台任务异常终止", |cancel_rx| {
            execute_run_task(
                store,
                initial_record,
                plan,
                ctx,
                readiness,
                active_pack,
                cancel_rx,
            )
        });
        Ok(record)
    }

    /// 校验增量重算入参、执行同口径就绪与写入门禁、落盘 `queued` 任务并在后台执行脏锥增量重算（必要时自动回退全量）。
    pub async fn start_delta_run(
        &'static self,
        params: CreateDeltaRunParams,
        ctx: RunExecutionContext,
    ) -> Result<CheckRunRecord, StartRunError> {
        let delta_plan = validate_delta_run_params(&params).map_err(StartRunError::BadRequest)?;
        let plan = delta_plan.run_plan.clone();
        let (record, readiness, active_pack) = self
            .prepare_queued_run(&plan, delta_plan.requested_rules.clone(), &ctx, "增量规则校验", true)
            .await?;
        let initial_record = record.clone();
        let store = self.store.clone();
        self.spawn_managed_run(record.clone(), "增量规则校验后台任务异常终止", |cancel_rx| {
            execute_delta_run_task(
                store,
                initial_record,
                delta_plan,
                ctx,
                readiness,
                active_pack,
                cancel_rx,
            )
        });
        Ok(record)
    }

    /// 取消运行中或排队中的任务（若已处于 `cancelled` 则幂等返回 `AlreadyCancelled`）。
    pub async fn cancel_run(&self, run_id: &str) -> anyhow::Result<CancelRunOutcome> {
        if let Some(tx) = self.active.get(run_id) {
            let _ = tx.send(true);
        }
        let Some(existing) = self.store.get_run(run_id).await? else {
            return Ok(CancelRunOutcome::NotFound);
        };
        if existing.status == CheckRunStatus::Cancelled {
            return Ok(CancelRunOutcome::AlreadyCancelled(existing));
        }
        if existing.status.is_terminal() {
            return Ok(CancelRunOutcome::AlreadyTerminal(existing));
        }
        let finished_at = Utc::now().to_rfc3339();
        let Some((updated, transitioned)) = self
            .store
            .mark_cancelled_if_active(run_id, &finished_at, "cancelled by API request")
            .await?
        else {
            return Ok(CancelRunOutcome::NotFound);
        };
        if transitioned {
            Ok(CancelRunOutcome::Cancelled(updated))
        } else if updated.status == CheckRunStatus::Cancelled {
            Ok(CancelRunOutcome::AlreadyCancelled(updated))
        } else {
            Ok(CancelRunOutcome::AlreadyTerminal(updated))
        }
    }
}

impl Default for CheckRunManager {
    fn default() -> Self { Self::new() }
}

struct ActiveRunGuard {
    manager: &'static CheckRunManager,
    run_id: String,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.manager.active.remove(&self.run_id);
    }
}

pub fn store_is_durable() -> bool {
    store_is_durable_with_host(crate::host::host().as_ref())
}

pub fn store_is_durable_with_host(host: &dyn crate::host::RuleCheckHost) -> bool {
    host.is_durable_store()
}

fn is_cancelled(rx: &watch::Receiver<bool>) -> bool { *rx.borrow() }

async fn execute_run_task(
    store: RuleCheckStore,
    mut record: CheckRunRecord,
    plan: ValidatedRunPlan,
    ctx: RunExecutionContext,
    readiness: ReadinessAuditReport,
    active_pack: RulePackRecord,
    cancel_rx: watch::Receiver<bool>,
) {
    let disabled_ids = active_pack.disabled_rule_ids();
    if !disabled_ids.is_empty() {
        record.warnings.push(format!(
            "项目规则包 rev={} 已禁用 {} 条规则",
            active_pack.revision,
            disabled_ids.len()
        ));
    }

    let started = Instant::now();
    record.status = CheckRunStatus::Running;
    record.started_at = Some(Utc::now().to_rfc3339());
    match store.update_run_if_active(&record).await {
        Ok(true) => {}
        Ok(false) => return, // 已被并发取消
        Err(err) => log::warn!("[rule_check.orchestrator] mark running failed: {err:#}"),
    }

    let mut base_degraded_reasons: Vec<String> = Vec::new();
    if record.readiness_status != ReadinessStatus::Passed {
        base_degraded_reasons.push(format!("preflight_readiness={}", record.readiness_status.as_str()));
    }

    let host = crate::host::host().as_ref();
    let pass = run_engines_pass(
        host,
        &record.run_id,
        &plan,
        None,
        &ctx,
        &readiness,
        &active_pack,
        None,
        None,
        &cancel_rx, false,
    )
    .await;
    if pass.cancelled {
        record.warnings.extend(pass.warnings);
        base_degraded_reasons.extend(pass.degraded_reasons);
        finalize_cancelled(&store, &mut record, started, pass.rules_run, base_degraded_reasons).await;
        return;
    }

    record.warnings.extend(pass.warnings);
    base_degraded_reasons.extend(pass.degraded_reasons);
    finalize_and_persist_findings(
        &store,
        record,
        pass.findings,
        pass.reports,
        pass.rules_run,
        pass.engines_attempted,
        pass.engines_succeeded,
        pass.engines_failed,
        pass.last_engine_error,
        base_degraded_reasons,
        started,
    )
    .await;
}

#[derive(Debug, Serialize, Default)]
pub struct EngineResponses {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spatial: Option<crate::RuleCheckResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bran: Option<bran_rules::BranRunAllResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rooms: Option<room_rules::RoomRuleCheckResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attrs: Option<attr_rules::AttrRuleCheckResponse>,
}

#[derive(Debug, Serialize)]
pub struct QuickRunResponse {
    pub rule_pack_revision: u64,
    pub rule_pack_checksum: String,
    pub readiness_status: ReadinessStatus,
    pub warnings: Vec<String>,
    pub summary: CheckRunSummary,
    #[serde(flatten)]
    pub engines: EngineResponses,
}

fn summarize_pass(
    findings: &[CheckRunFinding],
    rows: Vec<RuleReport>,
    reasons: Vec<String>,
    formal: bool,
) -> CheckRunSummary {
    let mut summary = summarize_findings(findings, rows.len(), reasons);
    summary.geometry_coverage_version = crate::store::GEOMETRY_COVERAGE_VERSION;
    summary.verdict = overall(&rows, !summary.degraded_reasons.is_empty());
    summary.details_complete = !rows.is_empty()
        && rows.iter().all(|r| !r.truncated)
        && rows.iter().map(|r| r.violation_total).sum::<usize>() == summary.total_findings
        && rows.iter().map(|r| r.assessment.coverage.pending).sum::<usize>() == summary.pending_count;
    if !formal {
        summary.total_findings = rows.iter().map(|r| r.violation_total).sum();
        summary.pending_count = rows.iter().map(|r| r.assessment.coverage.pending).sum();
        summary.by_severity.clear();
        for row in &rows {
            for (severity, count) in &row.assessment.severity_counts {
                *summary.by_severity.entry(severity.clone()).or_default() += count;
            }
            let omitted = row.violation_total.saturating_sub(row.assessment.retained_count);
            if omitted > 0 {
                *summary.by_engine.entry(row.engine.clone()).or_default() += omitted;
                *summary.by_rule.entry(row.rule_id.clone()).or_default() += omitted;
                *summary.by_discipline.entry(row.discipline.clone()).or_default() += omitted;
            }
        }
    }
    summary.rule_results = rows;
    summary
}

struct EnginePassOutcome {
    reports: Vec<RuleReport>,
    preview: EngineResponses,
    cancelled: bool,
    findings: Vec<CheckRunFinding>,
    warnings: Vec<String>,
    degraded_reasons: Vec<String>,
    rules_run: usize,
    engines_attempted: usize,
    engines_succeeded: usize,
    engines_failed: usize,
    last_engine_error: Option<String>,
    spatial_truncated: bool,
}

#[allow(clippy::too_many_arguments)]
async fn run_engines_pass(
    host: &dyn crate::host::RuleCheckHost,
    run_id: &str,
    plan: &ValidatedRunPlan,
    engine_subset: Option<&[String]>,
    ctx: &RunExecutionContext,
    readiness: &ReadinessAuditReport,
    pack: &RulePackRecord,
    spatial_source_filter: Option<Arc<HashSet<RefU64>>>,
    preloaded_spatial: Option<(Arc<SpatialSnapshot>, Arc<dyn ElementAttributes>)>,
    cancel_rx: &watch::Receiver<bool>,
    preview: bool,
) -> EnginePassOutcome {
    let limit = if preview {
        crate::MAX_VIOLATIONS_PER_RULE
    } else {
        usize::MAX
    };
    let disabled_ids = &pack.disabled_rule_ids();
    let spatial_threshold_overrides = pack.spatial_threshold_overrides();
    let mut out = EnginePassOutcome {
        reports: Vec::new(),
        preview: EngineResponses::default(),
        cancelled: false,
        findings: Vec::new(),
        warnings: Vec::new(),
        degraded_reasons: Vec::new(),
        rules_run: 0,
        engines_attempted: 0,
        engines_succeeded: 0,
        engines_failed: 0,
        last_engine_error: None,
        spatial_truncated: false,
    };
    let mut next_seq: i64 = 0;
    let engines_to_run: &[String] = engine_subset.unwrap_or(&plan.engines);

    // 在各引擎归一化之前固定规则级覆盖和分级。无检出规则同样写入摘要。
    macro_rules! collect_rows {
        ($engine:expr, $response:expr, $precise:expr) => {
            if $response.results.is_empty() {
                out.degraded_reasons.push(format!("{}: no_results", $engine));
            }
            for row in &mut $response.results {
                let severity = pack.overrides.get(row.id).and_then(|o| o.severity).map(|s| s.as_str());
                row.assessment.apply_severity(severity, row.violation_total);
                if row.assessment.coverage.incomplete() {
                    out.degraded_reasons.push(format!("{}: {}", row.id, row.assessment.reason_codes.join(",")));
                }
                out.reports.push(RuleReport {
                    engine: $engine.into(),
                    rule_id: row.id.into(),
                    title: row.title.into(),
                    discipline: row.discipline.into(),
                    violation_total: row.violation_total,
                    truncated: row.truncated,
                    precise: ($precise)(&*row),
                    assessment: row.assessment.clone(),
                });
            }
        };
    }
    for engine in engines_to_run {
        if is_cancelled(cancel_rx) {
            out.cancelled = true;
            return out;
        }
        let engine_ids = effective_engine_rule_ids(
            engine,
            plan.rules_by_engine.get(engine).cloned().flatten(),
            disabled_ids,
        );
        if matches!(engine_ids.as_ref(), Some(v) if v.is_empty()) {
            continue;
        }
        if matches!(
            readiness.engine_readiness.get(engine),
            Some(ReadinessStatus::Uncheckable)
        ) {
            let reason = format!("engine {engine} skipped: readiness=uncheckable");
            out.warnings.push(reason.clone());
            out.degraded_reasons.push(reason);
            continue;
        }
        out.engines_attempted += 1;
        match engine.as_str() {
            ENGINE_SPATIAL => {
                let options = RunOptions {
                    keep_all_findings: !preview,
                    precise: plan.precise,
                    scope: plan.scope_refnos.clone(),
                    threshold_overrides: spatial_threshold_overrides.clone(),
                    source_filter: spatial_source_filter.clone(),
                };
                let mut resp = if let Some((ref snapshot, ref memo_attrs)) = preloaded_spatial {
                    let (rules, unknown) = select_rules(engine_ids.as_deref());
                    let init_warns: Vec<String> = unknown
                        .iter()
                        .map(|id| format!("未知规则 id: {id}"))
                        .collect();
                    run_with_snapshot_with_host(host, rules, init_warns, Arc::clone(snapshot), Arc::clone(memo_attrs), options)
                    .await
                } else {
                    super::run_with_host(host, engine_ids, Arc::clone(&ctx.attrs), options).await
                };
                out.engines_succeeded += 1;
                out.rules_run += resp.rules_run;
                if let Some(status) = resp.precise_status
                    && status != "full"
                {
                    out.degraded_reasons.push(format!("spatial precise_status={status}"));
                }
                if resp.results.iter().any(|r| r.truncated) {
                    out.spatial_truncated = true;
                    out.degraded_reasons.push("spatial findings truncated at per-rule cap".to_string());
                }
                out.warnings.extend(resp.warnings.iter().cloned());
                collect_rows!(ENGINE_SPATIAL, resp, |r: &crate::RuleResultJson| r.precise.clone());
                out.findings.extend(normalize_spatial_results(run_id, &resp.results, &mut next_seq));
                if preview { out.preview.spatial = Some(resp); }
            }
            ENGINE_BRAN => {
                let bran_implicitly_all = plan.rules_by_engine.get(ENGINE_BRAN).is_none_or(Option::is_none);
                let effective_respect_scope = plan.respect_scope || bran_implicitly_all;
                match run_bran_engine(
                    host,
                    engine_ids,
                    plan.scope_refnos.clone(),
                    plan.bran_refno,
                    limit,
                    effective_respect_scope,
                    Arc::clone(&ctx.attrs),
                    ctx.mbd_service.clone(),
                    cancel_rx,
                )
                .await
                {
                    Ok(Some(mut resp)) => {
                        out.engines_succeeded += 1;
                        out.rules_run += resp.rules_run;
                        if resp.brans_failed > 0 {
                            out.degraded_reasons.push(format!("bran brans_failed={}", resp.brans_failed));
                        }
                        if resp.brans_missing_db > 0 {
                            out.degraded_reasons.push(format!("bran brans_missing_db={}", resp.brans_missing_db));
                        }
                        if resp.results.iter().any(|r| r.truncated) {
                            out.degraded_reasons.push("bran findings truncated at per-rule cap".to_string());
                        }
                        out.warnings.extend(resp.warnings.iter().cloned());
                        collect_rows!(ENGINE_BRAN, resp, |_| None);
                        out.findings.extend(normalize_bran_results(run_id, &resp.results, &mut next_seq));
                        if preview {
                            out.preview.bran = Some(resp);
                        }
                    }
                    Ok(None) => {
                        out.cancelled = true;
                        return out;
                    }
                    Err(err) => {
                        out.engines_failed += 1;
                        let msg = format!("bran engine failed: {err:#}");
                        out.last_engine_error = Some(msg.clone());
                        out.warnings.push(msg.clone());
                        out.degraded_reasons.push(msg);
                    }
                }
            }
            ENGINE_ROOMS => {
                match room_rules::run_with_host_limited(host, engine_ids, Arc::clone(&ctx.attrs), limit).await {
                    Ok(mut resp) => {
                        out.engines_succeeded += 1;
                        out.rules_run += resp.rules_run;
                        if resp.results.iter().any(|r| r.truncated) {
                            out.degraded_reasons.push("rooms findings truncated at per-rule cap".to_string());
                        }
                        out.warnings.extend(resp.warnings.iter().cloned());
                        collect_rows!(ENGINE_ROOMS, resp, |_| None);
                        out.findings.extend(normalize_room_results(run_id, &resp.results, &mut next_seq));
                        if preview {
                            out.preview.rooms = Some(resp);
                        }
                    }
                    Err(err) => {
                        out.engines_failed += 1;
                        let msg = format!("rooms engine failed: {err:#}");
                        out.last_engine_error = Some(msg.clone());
                        out.warnings.push(msg.clone());
                        out.degraded_reasons.push(msg);
                    }
                }
            }
            ENGINE_ATTRS => {
                let mut resp = attr_rules::run_with_host_limited(host, engine_ids, plan.attr_refnos.clone(), Arc::clone(&ctx.attrs), limit).await;
                out.engines_succeeded += 1;
                out.rules_run += resp.rules_run;
                if resp.results.iter().any(|r| r.truncated) {
                    out.degraded_reasons.push("attrs findings truncated at per-rule cap".to_string());
                }
                out.warnings.extend(resp.warnings.iter().cloned());
                collect_rows!(ENGINE_ATTRS, resp, |_| None);
                out.findings.extend(normalize_attr_results(run_id, &resp.results, &mut next_seq));
                if preview { out.preview.attrs = Some(resp); }
            }
            _ => {}
        }
    }

    if is_cancelled(cancel_rx) {
        out.cancelled = true;
    }
    for finding in &mut out.findings {
        if finding.kind == "violation" {
            if let Some(severity) = pack.overrides.get(&finding.rule_id).and_then(|ov| ov.severity) {
                finding.severity = severity.as_str().into();
            }
        }
    }
    out
}

async fn finalize_and_persist_findings(
    store: &RuleCheckStore,
    mut record: CheckRunRecord,
    mut findings: Vec<CheckRunFinding>,
    reports: Vec<RuleReport>,
    rules_run: usize,
    engines_attempted: usize,
    engines_succeeded: usize,
    engines_failed: usize,
    last_engine_error: Option<String>,
    degraded_reasons: Vec<String>,
    started: Instant,
) {
    findings.sort_by(|a, b| {
        (&a.engine, &a.rule_id, &a.kind, &a.fingerprint).cmp(&(&b.engine, &b.rule_id, &b.kind, &b.fingerprint))
    });
    for (i, row) in findings.iter_mut().enumerate() {
        row.seq = i as i64;
    }
    if engines_attempted > 0 && engines_succeeded == 0 && engines_failed > 0 {
        record.status = CheckRunStatus::Failed;
        record.summary = CheckRunSummary { rules_run, degraded_reasons,..Default::default() };
        record.error = last_engine_error.or_else(|| Some("所有规则引擎执行失败".to_string()));
        record.finished_at = Some(Utc::now().to_rfc3339());
        record.elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if let Err(uerr) = store.update_run_if_active(&record).await {
            log::warn!("[rule_check.orchestrator] mark all-failed update error: {uerr:#}");
        }
        return;
    }

    let mut summary = summarize_pass(&findings, reports, degraded_reasons.clone(), true);
    summary.automatic_scope = record.engines.len() == ALL_ENGINES.len()
        && record.rules.is_none()
        && record.scope.is_none()
        && record.attr_refnos.is_none()
        && record.bran_refno.is_none();
    if let Some(stats) = record.delta_stats.as_mut() {
        stats.verify_comparison(&summary);
        if !stats.comparable {
            record.warnings.push("基线不可用或本次覆盖不完整，增量变化不可比较".into());
        }
    }
    let persistence_started = Instant::now();
    let write = async {
        anyhow::ensure!(summary.details_complete, "明细数量不完整，拒绝发布");
        store.insert_findings_batch(&findings).await?;
        anyhow::ensure!(
            store.count_findings(&record.run_id).await? == findings.len(),
            "写入数量与校验结果不一致"
        );
        summary.indexed_findings = true;
        summary.persistence_ms = persistence_started.elapsed().as_millis() as u64;
        anyhow::Ok(())
    }
    .await;
    if let Err(err) = write {
        if let Err(derr) = store.delete_findings_for_run(&record.run_id).await {
            log::warn!("[rule_check.orchestrator] cleanup partial findings after insert error failed: {derr:#}");
        }
        record.status = CheckRunStatus::Failed;
        record.error = Some(format!("写入 rule_check_findings 失败: {err:#}"));
        record.finished_at = Some(Utc::now().to_rfc3339());
        record.elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if let Err(uerr) = store.update_run_if_active(&record).await {
            log::warn!("[rule_check.orchestrator] mark failed update error: {uerr:#}");
        }
        return;
    }

    let final_status = if summary.coverage_complete() {
        CheckRunStatus::Completed
    } else {
        CheckRunStatus::Degraded
    };
    record.summary = summary;
    record.status = final_status;
    record.finished_at = Some(Utc::now().to_rfc3339());
    record.elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    match store.update_run_if_active(&record).await {
        Ok(true) => {
            if record.reusable_coverage() && record.summary.automatic_scope && !record.watermarks.is_empty()
                && crate::readiness::snapshot_dbnum_watermarks().await.is_ok_and(|w| record.matches_watermarks(&w))
                && store.get_active_rule_pack(&record.project).await.is_ok_and(|pack| record.rule_pack_revision == pack.revision && record.rule_pack_checksum.as_deref() == Some(pack.checksum.as_str()))
            {
                if let Err(err) = store.reconcile_waivers_for_findings(&findings, Utc::now(), true).await {
                    log::warn!("规则豁免状态更新失败: {err:#}");
                }
            }
        }
        Ok(false) => {
            if let Err(derr) = store.delete_findings_for_run(&record.run_id).await {
                log::warn!("[rule_check.orchestrator] cleanup findings after concurrent cancel failed: {derr:#}");
            }
        }
        Err(err) => {
            log::warn!("[rule_check.orchestrator] final update failed, retrying cleanup: {err:#}");
            let _ = store.delete_findings_for_run(&record.run_id).await;
            record.status = CheckRunStatus::Failed;
            record.summary = CheckRunSummary::default();
            record.error = Some(format!("终态落库失败: {err:#}"));
            let _ = store.update_run_if_active(&record).await;
        }
    }
}

async fn execute_delta_run_task(
    store: RuleCheckStore,
    mut record: CheckRunRecord,
    delta_plan: ValidatedDeltaRunPlan,
    ctx: RunExecutionContext,
    readiness: ReadinessAuditReport,
    active_pack: RulePackRecord,
    cancel_rx: watch::Receiver<bool>,
) {
    let plan = &delta_plan.run_plan;
    let disabled_ids = active_pack.disabled_rule_ids();
    let spatial_threshold_overrides = active_pack.spatial_threshold_overrides();
    if !disabled_ids.is_empty() {
        record.warnings.push(format!(
            "项目规则包 rev={} 已禁用 {} 条规则",
            active_pack.revision,
            disabled_ids.len()
        ));
    }

    let started = Instant::now();
    record.status = CheckRunStatus::Running;
    record.started_at = Some(Utc::now().to_rfc3339());
    match store.update_run_if_active(&record).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(err) => log::warn!("[rule_check.orchestrator] delta mark running failed: {err:#}"),
    }

    let mut base_degraded_reasons: Vec<String> = Vec::new();
    if record.readiness_status != ReadinessStatus::Passed {
        base_degraded_reasons.push(format!("preflight_readiness={}", record.readiness_status.as_str()));
    }

    // 1. 解析基线 CheckRun（严守 `(project, mdb, namespace)` 三元组身份隔离）
    if is_cancelled(&cancel_rx) {
        finalize_cancelled(&store, &mut record, started, 0, base_degraded_reasons).await;
        return;
    }
    let mut fallback_reason: Option<String> = None;
    let resolved_baseline = match &delta_plan.baseline_run_id {
        Some(id) => match store.get_run(id).await {
            Ok(Some(run)) => Some(run),
            Ok(None) => {
                fallback_reason = Some(format!("baseline_not_found:{id}"));
                None
            }
            Err(err) => {
                fallback_reason = Some(format!("baseline_load_error:{err}"));
                None
            }
        },
        None => match store
            .latest_completed_run_for_identity(&ctx.project, &ctx.mdb, &ctx.namespace)
            .await
        {
            Ok(Some(run)) => Some(run),
            Ok(None) => {
                fallback_reason = Some("no_completed_baseline".to_string());
                None
            }
            Err(err) => {
                fallback_reason = Some(format!("baseline_load_error:{err}"));
                None
            }
        },
    };

    if is_cancelled(&cancel_rx) {
        finalize_cancelled(&store, &mut record, started, 0, base_degraded_reasons).await;
        return;
    }

    // 仅当基线通过完整身份与参数兼容性校验后，才写入 `parent_run_id` 并拉取其违规列表（杜绝跨项目/跨 MDB 泄露）
    let mut baseline_findings: Vec<CheckRunFinding> = Vec::new();
    let mut has_compatible_baseline = false;
    if let Some(ref base) = resolved_baseline
        && fallback_reason.is_none()
    {
        match check_baseline_compatibility(
            base,
            &ctx.project,
            &ctx.mdb,
            &ctx.namespace,
            plan,
            delta_plan.requested_rules.as_deref(),
            &active_pack,
        ) {
            Ok(()) => {
                record.parent_run_id = Some(base.run_id.clone());
                match store.list_all_findings_for_run(&base.run_id).await {
                    Ok(rows) if rows.len() != base.summary.total_findings + base.summary.pending_count
                        || rows.iter().enumerate().any(|(i, row)| row.seq != i as i64 || row.run_id != base.run_id) => {
                        record.parent_run_id = None;
                        fallback_reason = Some("baseline_findings_incomplete".into());
                    }
                    Ok(rows) => {
                        baseline_findings = rows;
                        has_compatible_baseline = true;
                    }
                    Err(err) => {
                        record.parent_run_id = None;
                        fallback_reason = Some(format!("baseline_findings_load_error:{err}"));
                    }
                }
            }
            Err(reason) => {
                fallback_reason = Some(reason);
            }
        }
    }

    if is_cancelled(&cancel_rx) {
        finalize_cancelled(&store, &mut record, started, 0, base_degraded_reasons).await;
        return;
    }

    let mut stats = DeltaRunStats {
        comparable: false,
        baseline_run_id: record.parent_run_id.clone(),
        changed_count: delta_plan.changed_refnos.len(),
        seed_count: 0,
        dirty_cone_count: 0,
        total_spatial_items: 0,
        dirty_ratio: 0.0,
        max_search_radius_mm: 0.0,
        fallback_full: false,
        fallback_reason: None,
        added: 0,
        resolved: 0,
        unchanged: 0,
    };

    // 2. 当基线兼容且包含就绪的 spatial 引擎时，单次装载空间快照并执行脏锥增量重算；
    //    先仅执行 spatial 增量并核对截断/上限，通过后再执行非空间引擎，避免回退时重跑 BRAN/rooms/attrs。
    let spatial_selected = plan.engines.iter().any(|e| e == ENGINE_SPATIAL)
        && !matches!(readiness.engine_readiness.get(ENGINE_SPATIAL), Some(ReadinessStatus::Uncheckable));
    // 精算候选限额是全局的，局部执行无法恢复未变部分的候选证据和限额分配。
    if fallback_reason.is_none() && plan.precise {
        fallback_reason = Some("precise_requires_complete_candidates".into());
    }
    if fallback_reason.is_none() && !spatial_selected {
        fallback_reason = Some("non_spatial_engines_full_eval".to_string());
    }

    let host = crate::host::host().as_ref();
    let mut reusable_spatial_snapshot: Option<(Arc<SpatialSnapshot>, Arc<dyn ElementAttributes>)> = None;

    if fallback_reason.is_none() {
        let spatial_ids = effective_engine_rule_ids(
            ENGINE_SPATIAL,
            plan.rules_by_engine.get(ENGINE_SPATIAL).cloned().flatten(),
            &disabled_ids,
        );
        if matches!(spatial_ids.as_ref(), Some(v) if v.is_empty()) {
            fallback_reason = Some("no_active_spatial_rules".to_string());
        } else {
            let (selected_rules, _) = select_rules(spatial_ids.as_deref());
            let monotone_ids: HashSet<String> = selected_rules
                .iter()
                .filter(|r| rule_supports_dirty_cone_filter(r))
                .map(|r| r.id.to_string())
                .collect();
            let non_monotone_ids: HashSet<String> = selected_rules
                .iter()
                .filter(|r| !rule_supports_dirty_cone_filter(r))
                .map(|r| r.id.to_string())
                .collect();
            if monotone_ids.is_empty() {
                fallback_reason = Some("no_monotone_spatial_rules".to_string());
            } else {
                let (base_radii, uses_insulation) =
                    max_monotone_spatial_radii_mm(&selected_rules, &spatial_threshold_overrides);
                stats.max_search_radius_mm = base_radii.max_axis_mm();
                let memo_attrs: Arc<dyn ElementAttributes> =
                    Arc::new(MemoizedElementAttributes::new(Arc::clone(&ctx.attrs)));
                let snapshot = load_spatial_snapshot_with_host(host, &selected_rules, Arc::clone(&memo_attrs), true).await;
                if is_cancelled(&cancel_rx) {
                    finalize_cancelled(&store, &mut record, started, 0, base_degraded_reasons).await;
                    return;
                }
                if !snapshot.ready {
                    fallback_reason = Some("spatial_tree_not_ready".to_string());
                } else if !snapshot.opening_gaps.is_empty() {
                    // Do not treat missing geometry as a resolved finding or reuse a local cone.
                    reusable_spatial_snapshot = Some((snapshot, memo_attrs));
                    fallback_reason = Some("opening_coverage_incomplete".to_string());
                } else if snapshot.tube_read_failed {
                    fallback_reason = Some("tube_index_read_failed".to_string());
                } else {
                    reusable_spatial_snapshot =
                        Some((Arc::clone(&snapshot), Arc::clone(&memo_attrs)));
                    let snap_for_cone = Arc::clone(&snapshot);
                    let attrs_for_cone = Arc::clone(&memo_attrs);
                    let base_clone = baseline_findings.clone();
                    let mono_clone = monotone_ids.clone();
                    let changed_clone = delta_plan.changed_refnos.clone();
                    let max_ratio = delta_plan.max_dirty_ratio;
                    let cone_res = tokio::task::spawn_blocking(move || {
                        compute_dirty_cone(
                            &snap_for_cone.entries,
                            &snap_for_cone.tubes,
                            &snap_for_cone.equipment,
                            attrs_for_cone.as_ref(),
                            &base_clone,
                            &mono_clone,
                            &changed_clone,
                            base_radii,
                            uses_insulation,
                            max_ratio,
                        )
                    })
                    .await;
                    if is_cancelled(&cancel_rx) {
                        finalize_cancelled(&store, &mut record, started, 0, base_degraded_reasons).await;
                        return;
                    }
                    match cone_res {
                        Err(join_err) => {
                            fallback_reason = Some(format!("dirty_cone_task_failed:{join_err}"));
                        }
                        Ok(cone) => {
                            stats.seed_count = cone.seeds.len();
                            stats.dirty_cone_count = cone.dirty_cone.len();
                            stats.total_spatial_items = cone.total_spatial_items;
                            stats.dirty_ratio = cone.dirty_ratio;
                            stats.max_search_radius_mm = cone.max_search_radius_mm;
                            if cone.has_unresolvable_deletion {
                                fallback_reason = Some("unresolvable_deleted_refno".to_string());
                            } else if cone.exceeds_threshold {
                                fallback_reason = Some("dirty_ratio_exceeded".to_string());
                            } else {
                                // 先仅跑 spatial 脏锥（复用已冻结的同一快照，零 TOCTOU、零重复读树）
                                let spatial_only = vec![ENGINE_SPATIAL.to_string()];
                                let spatial_pass = run_engines_pass(
                                    host,
                                    &record.run_id,
                                    plan,
                                    Some(&spatial_only),
                                    &ctx,
                                    &readiness,
                                    &active_pack,
                                    Some(Arc::new(cone.dirty_cone.clone())),
                                    reusable_spatial_snapshot.clone(),
                                    &cancel_rx, false,
                                )
                                .await;
                                if spatial_pass.cancelled {
                                    record.warnings.extend(spatial_pass.warnings);
                                    let mut reasons = base_degraded_reasons;
                                    reasons.extend(spatial_pass.degraded_reasons);
                                    finalize_cancelled(&store, &mut record, started, spatial_pass.rules_run, reasons).await;
                                    return;
                                }
                                if spatial_pass.spatial_truncated {
                                    fallback_reason = Some("delta_spatial_truncated".to_string());
                                } else {
                                    // 正式任务保留全部明细，增量合并不受预览行数限制。
                                    let non_spatial_engines: Vec<String> = plan
                                        .engines
                                        .iter()
                                        .filter(|e| e.as_str() != ENGINE_SPATIAL)
                                        .cloned().collect();
                                    let full_replaced_engines: HashSet<String> =
                                        non_spatial_engines.iter().cloned().collect();
                                    {
                                        let mut reports = spatial_pass.reports;
                                        let mut fresh_all = spatial_pass.findings;
                                        let mut warnings_all = spatial_pass.warnings;
                                        let mut degraded_all = base_degraded_reasons;
                                        degraded_all.extend(spatial_pass.degraded_reasons);
                                        let mut rules_run = spatial_pass.rules_run;
                                        let mut attempted = spatial_pass.engines_attempted;
                                        let mut succeeded = spatial_pass.engines_succeeded;
                                        let mut failed = spatial_pass.engines_failed;
                                        let mut last_err = spatial_pass.last_engine_error;
                                        if !non_spatial_engines.is_empty() {
                                            let non_spatial_pass = run_engines_pass(
                                                host,
                                                &record.run_id,
                                                plan,
                                                Some(&non_spatial_engines),
                                                &ctx,
                                                &readiness,
                                                &active_pack,
                                                None,
                                                None,
                                                &cancel_rx, false,
                                            )
                                            .await;
                                            warnings_all.extend(non_spatial_pass.warnings);
                                            degraded_all.extend(non_spatial_pass.degraded_reasons);
                                            rules_run += non_spatial_pass.rules_run;
                                            if non_spatial_pass.cancelled {
                                                record.warnings.extend(warnings_all);
                                                finalize_cancelled(&store, &mut record, started, rules_run, degraded_all)
                                                .await;
                                                return;
                                            }
                                            reports.extend(non_spatial_pass.reports);
                                            fresh_all.extend(non_spatial_pass.findings);
                                            attempted += non_spatial_pass.engines_attempted;
                                            succeeded += non_spatial_pass.engines_succeeded;
                                            failed += non_spatial_pass.engines_failed;
                                            if non_spatial_pass.last_engine_error.is_some() {
                                                last_err = non_spatial_pass.last_engine_error;
                                            }
                                        }
                                        let final_merge = merge_delta_findings(
                                            &record.run_id,
                                            &baseline_findings,
                                            &fresh_all,
                                            &cone.dirty_cone,
                                            &monotone_ids,
                                            &non_monotone_ids,
                                            &full_replaced_engines,
                                        );
                                        for row in &mut reports {
                                            if row.engine == ENGINE_SPATIAL {
                                                let count = final_merge.findings.iter().filter(|f| f.rule_id == row.rule_id && f.kind == "violation").count();
                                                row.violation_total = count;
                                                row.assessment.retained_count = count;
                                                let severity = row.assessment.severity.clone();
                                                row.assessment.severity_counts.clear();
                                                row.assessment.apply_severity(severity.as_deref(), count);
                                                row.assessment.refresh(count);
                                            }
                                        }
                                        stats.added = final_merge.added;
                                        stats.resolved = final_merge.resolved;
                                        stats.unchanged = final_merge.unchanged;
                                        record.delta_stats = Some(stats);
                                        record.warnings.extend(warnings_all);
                                        finalize_and_persist_findings(
                                            &store,
                                            record,
                                            final_merge.findings,
                                            reports,
                                            rules_run,
                                            attempted,
                                            succeeded,
                                            failed,
                                            last_err,
                                            degraded_all,
                                            started,
                                        )
                                        .await;
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. 回退全量重算（若空间快照已装载则直接复用同一快照；非空间引擎仅执行一次）
    let reason = fallback_reason.unwrap_or_else(|| "fallback_full".to_string());
    record.warnings.push(format!(
        "增量重算已自动回退全量执行（原因: {reason}）"
    ));
    let pass = run_engines_pass(
        host,
        &record.run_id,
        plan,
        None,
        &ctx,
        &readiness,
        &active_pack,
        None,
        reusable_spatial_snapshot,
        &cancel_rx, false,
    )
    .await;
    if pass.cancelled {
        record.warnings.extend(pass.warnings);
        let mut reasons = base_degraded_reasons;
        reasons.extend(pass.degraded_reasons);
        finalize_cancelled(&store, &mut record, started, pass.rules_run, reasons).await;
        return;
    }

    let (added, resolved, unchanged) = if has_compatible_baseline {
        diff_finding_fingerprints(&baseline_findings, &pass.findings)
    } else {
        (pass.findings.len(), 0, 0)
    };
    stats.fallback_full = true;
    stats.fallback_reason = Some(reason);
    stats.added = added;
    stats.resolved = resolved;
    stats.unchanged = unchanged;
    record.delta_stats = Some(stats);
    record.warnings.extend(pass.warnings);
    let mut reasons = base_degraded_reasons;
    reasons.extend(pass.degraded_reasons);
    finalize_and_persist_findings(
        &store,
        record,
        pass.findings,
        pass.reports,
        pass.rules_run,
        pass.engines_attempted,
        pass.engines_succeeded,
        pass.engines_failed,
        pass.last_engine_error,
        reasons,
        started,
    )
    .await;
}

fn effective_engine_rule_ids(
    engine: &str,
    requested: Option<Vec<String>>,
    disabled: &HashSet<String>,
) -> Option<Vec<String>> {
    if disabled.is_empty() {
        return requested;
    }
    match requested {
        Some(ids) => Some(
            ids.into_iter()
                .filter(|id| !disabled.contains(id))
                .collect(),
        ),
        None => {
            let catalog_ids: Vec<String> = match engine {
                ENGINE_SPATIAL => super::rules_catalog()
                    .into_iter()
                    .map(|r| r.id.to_string())
                    .collect(),
                ENGINE_BRAN => bran_rules::bran_rules_catalog()
                    .into_iter()
                    .map(|r| r.id.to_string())
                    .collect(),
                ENGINE_ROOMS => room_rules::room_rules_catalog()
                    .into_iter()
                    .map(|r| r.id.to_string())
                    .collect(),
                ENGINE_ATTRS => attr_rules::attr_rules_catalog()
                    .into_iter()
                    .map(|r| r.id.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            // 仅当禁用集实际命中本引擎目录时才物化为 Some(...)，否则保持 None
            if !catalog_ids.iter().any(|id| disabled.contains(id)) {
                return None;
            }
            Some(
                catalog_ids
                    .into_iter()
                    .filter(|id| !disabled.contains(id))
                    .collect(),
            )
        }
    }
}

async fn finalize_cancelled(
    store: &RuleCheckStore,
    record: &mut CheckRunRecord,
    started: Instant,
    rules_run: usize,
    degraded_reasons: Vec<String>,
) {
    // 取消路径不写 rule_check_findings，因此 summary.total_findings 必须归零以与查询口径一致。
    record.summary = CheckRunSummary { rules_run, degraded_reasons,..Default::default() };
    record.status = CheckRunStatus::Cancelled;
    record.error = Some("cancelled while executing".to_string());
    record.finished_at = Some(Utc::now().to_rfc3339());
    record.elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    if let Err(err) = store.update_run_if_active(record).await {
        log::warn!("[rule_check.orchestrator] finalize cancelled failed: {err:#}");
    }
}

async fn run_bran_engine(
    host: &dyn crate::host::RuleCheckHost,
    ids: Option<Vec<String>>,
    requested_scope: Option<Vec<RefU64>>,
    single_branch: Option<RefU64>,
    limit: usize,
    respect_scope: bool,
    attrs: Arc<dyn ElementAttributes>,
    mbd_service: Option<Arc<dyn DbSetProvider>>,
    cancel_rx: &watch::Receiver<bool>,
) -> anyhow::Result<Option<bran_rules::BranRunAllResponse>> {
    let branch_refnos = match single_branch {
        Some(branch) => vec![branch],
        None => host.read_tube_index().await?.keys().copied().collect(),
    };
    bran_rules::run_bran_batch_with_host_limited(
        host,
        bran_rules::BranBatchRequest {
            branch_refnos,
            ids,
            requested_scope,
            respect_scope,
            attrs: Some(attrs),
            db_set_provider: mbd_service,
            cancel_rx: Some(cancel_rx),
            include_skip_warnings: true,
        },
        limit,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_create_run_params_defaults_to_all_four_engines() {
        let plan = validate_create_run_params(&CreateRunParams::default()).unwrap();
        assert_eq!(plan.engines, vec!["spatial", "bran", "rooms", "attrs"].into_iter().map(String::from).collect::<Vec<_>>());
        assert!(plan.scope_refnos.is_none());
    }

    #[test]
    fn validate_create_run_params_rejects_unknown_engine_and_unknown_rule() {
        let bad_engine = validate_create_run_params(&CreateRunParams {
            engines: Some(vec!["spatial".to_string(), "bogus".to_string()]),
            ..Default::default()
        });
        assert!(bad_engine.is_err());
        let bad_rule = validate_create_run_params(&CreateRunParams {
            engines: Some(vec!["spatial".to_string()]),
            rules: Some(vec!["does-not-exist".to_string()]),
            ..Default::default()
        });
        assert!(bad_rule.is_err());
    }

    #[test]
    fn validate_create_run_params_routes_rules_to_matching_engines() {
        let plan = validate_create_run_params(&CreateRunParams {
            engines: Some(vec!["spatial".to_string(), "bran".to_string()]),
            rules: Some(vec!["layout-001".to_string(), "hyd-007".to_string()]),
            scope: Some(vec!["7997/10".to_string()]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(plan.rules_by_engine.get("spatial"), Some(&Some(vec!["layout-001".to_string()])));
        assert_eq!(plan.rules_by_engine.get("bran"), Some(&Some(vec!["hyd-007".to_string()])));
        assert_eq!(plan.scope_refnos.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn explicit_empty_and_unsupported_scopes_never_expand() {
        for request in [
            serde_json::json!({"engines":[]}),
            serde_json::json!({"rules":[]}),
            serde_json::json!({"scope":[]}),
            serde_json::json!({"rules":["hvac-006"]}),
            serde_json::json!({"engines":["rooms"], "scope":["7997/10"]}),
            serde_json::json!({"engines":["attrs","spatial"], "scope":["7997/10"]}),
            serde_json::json!({"rules":["hvac-006"],"attr_refnos":["1/1","1_1"]}),
            serde_json::json!({"engines":["spatial"], "bran_refno":"1/1"}),
        ] {
            let params = serde_json::from_value(request.clone()).unwrap();
            assert!(validate_create_run_params(&params).is_err(), "{request}");
        }
        let plan = validate_create_run_params(
            &serde_json::from_value(serde_json::json!({
                "rules":["hvac-006"], "attr_refnos":["24381/3","24381/1","24381/3"]
            }))
            .unwrap(),
        )
        .unwrap();
        let refs = plan.attr_refnos.unwrap();
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0], refs[2]);
        assert_ne!(refs[0], refs[1]);
    }

    #[test]
    fn batch_requires_positive_evidence_but_manual_does_not_block_automatic() {
        use crate::coverage::{Assessment, Coverage, Verdict};
        let row = |checked, missing, violations| {
            let mut c = Coverage::checked("bran", checked);
            c.miss("missing_db", missing);
            RuleReport {
                assessment: Assessment::new(c, "", violations, violations),
                violation_total: violations,
                ..Default::default()
            }
        };
        let mut manual = row(0, 0, 0);
        manual.assessment.verdict = Verdict::ManualRequired;
        assert_eq!(overall(&[row(10, 2, 0)], false), Verdict::Partial);
        assert_eq!(overall(&[row(0, 1, 0)], false), Verdict::Uncheckable);
        assert_eq!(overall(&[row(10, 2, 1)], true), Verdict::Violated);
        assert_eq!(overall(&[row(10, 0, 0)], true), Verdict::Partial);
        assert_eq!(overall(&[row(0, 0, 0)], false), Verdict::NotApplicable);
        assert_eq!(overall(&[manual.clone()], false), Verdict::ManualRequired);
        assert_eq!(overall(&[row(10, 0, 0), manual], false), Verdict::Passed);
        assert_ne!(overall(&[], false), Verdict::Passed);
    }

    #[test]
    fn preview_severities_include_omitted_rows_and_respect_overrides() {
        use crate::coverage::{Assessment, Coverage};
        let mut row = RuleReport {
            rule_id: "layout-001".into(),
            engine: "spatial".into(),
            violation_total: 501,
            truncated: true,
            assessment: Assessment::new(Coverage::checked("source", 501), "test", 501, 500),
            ..Default::default()
        };
        row.assessment.apply_severity(Some("warning"), 501);
        let summary = summarize_pass(&[], vec![row], Vec::new(), false);
        assert_eq!(summary.by_severity["warning"], 501);
        assert!(!summary.details_complete);
    }

    #[test]
    fn generate_run_id_is_monotonic_and_unique() {
        let a = generate_run_id();
        let b = generate_run_id();
        assert!(a.starts_with("rc-"));
        assert!(b.starts_with("rc-"));
        assert_ne!(a, b);
    }

    #[test]
    fn validate_create_run_params_rejects_blank_rules_and_prunes_unused_engines() {
        let blank = validate_create_run_params(&CreateRunParams {
            rules: Some(vec!["".to_string(), "   ".to_string()]),
            ..Default::default()
        });
        assert!(blank.is_err());

        // 仅点名 BRAN 规则并带重复项时，应去重且裁剪掉未命中的 spatial/rooms/attrs 引擎
        let plan = validate_create_run_params(&CreateRunParams {
            rules: Some(vec!["hyd-007".to_string(), " hyd-007 ".to_string()]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(plan.engines, vec!["bran".to_string()]);
        assert_eq!(plan.rules_by_engine.get("bran"), Some(&Some(vec!["hyd-007".to_string()])));
    }

    #[test]
    fn effective_engine_rule_ids_keeps_none_for_unaffected_engines() {
        let mut disabled = HashSet::new();
        disabled.insert("layout-001".to_string());
        // 禁用 spatial 规则不得将 bran 的 None 物化为 Some(...)
        assert!(effective_engine_rule_ids(ENGINE_BRAN, None, &disabled).is_none());
        let spatial = effective_engine_rule_ids(ENGINE_SPATIAL, None, &disabled).unwrap();
        assert!(!spatial.iter().any(|id| id == "layout-001"));
    }
}
