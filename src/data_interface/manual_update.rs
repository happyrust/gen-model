//! Manual model update — read-only preview pipeline (spec §用户流程/§预览结构).
//!
//! Preview is strictly side-effect-free with respect to element data, models and
//! the applied watermark: it only opens E3D files, collects the pending delta via
//! the shared [`IncrementPipeline::collect_window`] (net window, ADR-031),
//! refreshes scan-observation fields through [`DbnumState::record_scan`], and
//! returns a DTO.
//!
//! Net-change merging (add→modify, multi-modify, modify→delete, add→delete) is a
//! pure state machine ([`fold_net_op`]) so every cross-session sequence is unit
//! testable without a database. Model-impact is decided by the single authority
//! [`classify_operation_impact`] — no second attribute list is maintained here.
//!
//! Minimal-delivery-unit resolution (spec §最小交付单元) is a pure walk over an
//! [`OwnershipSnapshot`]: the pre-update state is the ACTIVE Surreal PE/OWNER
//! graph (loaded from Surreal in bounded batches; the unexported `ssc.rs` / Arango
//! paths stay off), and the post-update state overlays the OWNER coverage graph
//! built from the pending window ops ([`build_owner_overlay`]) so adds, moves
//! and ancestors changing in the same window all resolve correctly. Deletions
//! resolve against the pre-update snapshot; moves join both the old and the new
//! delivery unit or normal-granularity significant owner
//! ([`build_unit_rollup`]). There is no whole-ZONE **regeneration** fallback;
//! only REGEN-class changes that cannot resolve any legal generation root are
//! counted in `no_generation`. Pure-pose changes (`POS`/`ORI`) — including on
//! ZONE/SITE containers — never enter the rollup at all: they ride the
//! `ModelWorkAction::Transform` cheap path (subtree world transforms + AABB +
//! spatial tree + room recalc), and the preview reports them as
//! `transform_targets` with the same partition the execute plan uses
//! (`model_update_plan::partition_operation_impacts`).
//!
//! 手动触发（[`AiosDBManager::enqueue_manual_update`]）只做「扫描 + 入队」，
//! 执行由数据批次 worker（`batch_worker`）从队列取走（ADR-011 合流）：worker
//! 在冻结点重扫、按 `dbnum` 复用 [`IncrementPipeline`]（水位只在其成功路径上
//! 推进），随后逐个生成受影响的交付单元。Data success + model failure
//! never rolls back data: 失败根记在任务回执上、该库的模型水位不盖（ADR-071 D3），
//! 下一次该库任务由镜像里的凭证缺口重新规划——没有 pending 表了（ADR-072 D5）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use dashmap::{DashMap, mapref::entry::Entry};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use walkdir::WalkDir;

use aios_core::pdms_types::RefU64;
use aios_core::{NamedAttrMap, NamedAttrValue, RefnoEnum, SUL_DB};
use surrealdb::sql::Thing;

use crate::data_interface::db_file_header::DbBasicInfo;

use crate::data_interface::batch_scheduler::{
    ManualEnqueueOptions, ManualEnqueueReceipt, ShadowedCandidate,
};
use crate::data_interface::batch_worker::TaskEnv;
use crate::data_interface::dbnum_state::{
    DbnumState, FileAnomaly, FileObservation, check_file_against_state, escape_surql_str,
};
use crate::data_interface::debug_scope;
use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail};
use crate::data_interface::helper::pe_thing_to_refno;
use crate::data_interface::increment_manager::{
    INGEST_MAX_DEPTH, ScanGate, duplicate_dbnums, in_scope_with, is_candidate_db_file,
};
use crate::data_interface::increment_pipeline::IncrementPipeline;
use crate::data_interface::model_impact::{
    AttributeEffect, OperationImpact, attribute_is_reference, classify_attribute_effect,
    classify_operation_impact, owner_change,
};
use crate::data_interface::model_type_scope;
use crate::data_interface::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
use crate::data_interface::node_generate_ingest::{
    NodeEnqueueLedger, NodeEnqueueOutcome, Reason as IngestReason,
};
use crate::data_interface::project_paths::resolve_project_root;
use crate::data_interface::rigid_motion::{TransformAnchorWire, TransformUnit};
use crate::data_interface::sesno_range::{COLD_START_DB_TYPES, SesnoRangeResolver};
use crate::data_interface::tidb_manager::AiosDBManager;
use crate::data_interface::update_scope::UpdateScope;
use crate::data_interface::watch_scope;



mod rollup;
mod types;
pub use rollup::{DeliveryUnitSummary, IncomingKind, NetChange, NetChangeDetail, NetOp, OwnerNode, OwnershipSnapshot, ResolvedUnit, ReverseIndexRebuildReport, ReverseRefEdges, SiteSummary, ZoneSummary, assemble_ref_reversal, build_owner_overlay, build_reverse_index_statements, build_site_rollup, build_unit_rollup, build_zone_rollup, collect_reverse_index_rows, extract_reverse_ref_edges, fold_net_op, merge_net_change_details, merge_net_change_details_with, merge_net_changes, propagate_deletes_to_descendants, rebuild_reverse_index, reference_cascade_targets, repair_reverse_index_for, resolve_change_unit, resolve_delivery_unit, under_xgeometry, xgeometry_gates};
pub use types::{BatchStatus, DataBatchResult, DbnumPreview, DbnumStatus, DbnumStatusReport, Exclusion, ManualUpdateEvent, ManualUpdatePreview, ManualUpdateProgress, ManualUpdateResult, ManualUpdateStatus, ModelUnitResult, RoomAlignmentColumns, SessionPreview, TransformTargetSummary, UnitGenStatus, UnitKind, UnitPublishHint, UnitTask, WriteStateColumns, aggregate_manual_status, collect_unit_tasks, merge_unit_worklist, sessions_merged_after};
#[allow(unused_imports)]
pub(crate) use rollup::*;
#[allow(unused_imports)]
pub(crate) use types::*;

/// Max owner-chain depth to walk when resolving delivery units. PDMS
/// hierarchies (WORLD/SITE/ZONE/…/leaf) are shallow; this only guards cycles.
pub(crate) const MAX_ANCESTOR_DEPTH: usize = 32;

/// Default minimal delivery-unit types (spec §最小交付单元). Projects may
/// replace the whole set via [`crate::options::DbOptionExt::delivery_unit_types`]
/// or extend it via [`crate::options::DbOptionExt::append_delivery_unit_types`].
pub const DEFAULT_DELIVERY_UNIT_TYPES: &[&str] =
    crate::data_interface::generation_root::DEFAULT_DELIVERY_UNIT_TYPES;

/// Resolve the effective delivery-unit type set: defaults ∪ appended, upper-cased
/// and de-duplicated.
pub fn resolve_delivery_unit_types(appended: &[String]) -> Vec<String> {
    crate::data_interface::generation_root::resolve_delivery_unit_types(appended)
}

/// Resolve delivery-unit types from the current runtime config.
pub fn configured_delivery_unit_types() -> Vec<String> {
    crate::data_interface::generation_root::configured_delivery_unit_types()
}

/// 从未解析过的库（没有水位、文件里却有会话）都要先补一次全量基线，**SYS meta 也算**。
///
/// 早先这里把 `SYST / DICT / COMM / MISC / GLB / GLOB` 排除在外，让它们改走
/// [`SesnoRangeResolver`] 的 cold start——水位缺失时从 0 起、用增量窗口把历史会话重放一遍。
/// 当时的理由是两条路用的不是同一个解析器：基线走 `parse_pdms_db`，而重放走 `pdms_io`，
/// 而 ADR-006 那个跨块引用列表（`CURD` / `DBLS`）的解析修复只落在前者。设计 MDB 的 `CURD`
/// 恰恰是这类属性，它决定模型树能不能解析到设计库——靠重放建起来的 SYS 元数据可能缺它。
///
/// **这条理由 2026-09-04 已经不成立**：基线换成 `e3d_collector::stream_baseline`、重放走
/// `collect_net_window`，两条路同一个收集器、同一份解码（退役收口方案 B8.2–B8.4）。行为
/// 保留——基线在目标会话上一次枚举完，重放要从 0 把整条会话链走一遍。
///
/// cold start 没有失效，只是让位：本函数在 `SesnoRangeResolver` 之前判，全新的 SYS 库走基线，
/// 而水位记录被删、数据还在的情形仍由 cold start 兜住。
///
/// `has_any_data` 是 ADR-021 补上的**数据支撑**维度：`applied_sesno > 0` 而库里连一行
/// pe 都没有时，水位在撒谎（历史来源是已退役的 Ref0 统计表播种回填了另一段历史的统计，
/// 2026-08-13 现场 7350 / 7353 / 7741 实测）——增量窗口只会从 `applied + 1` 往后接，
/// `1..applied` 永远缺失且无人发现，唯一正确的处置是按首次导入重建。
///
/// 本谓词是执行路由；ADR-023 只把它依赖的同一份数据支撑/空基线凭据扩到
/// `applied == file_latest` 的启动入队裁决。合法空库凭据与当前水位相等时仍然覆盖，
/// 不会在每轮对账重扫里重新解析。
pub(crate) fn has_data_backing(
    applied_sesno: i32,
    has_any_data: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> bool {
    has_any_data || confirmed_empty_baseline_sesno == Some(applied_sesno)
}

/// 「数据已是最新」的库上，人工执行仍是显式的重试指令（2026-11-12，用户定：`update/execute` 是通用的「再试一次」）。
///
/// 此前 `enqueue_manual_update_with` 只在「有窗口可跑」那条路上清失败账（`reset_batch_failure`），「已是最新」在它
/// 之前就早退了。可模型侧停下来的库——失败的根全部判死（`ParkCause::ModelOnly`）、整库重排到次数上限
/// （`ParkCause::WholeLibraryRetryLimit`）——数据恰恰多半已经追平：人点了执行，回执说「已是最新」，库还停着，
/// 解除只能靠整库重排、保存新会话或重启。
///
/// 清两样，都只是**重试资格**，不碰数据也不碰模型：
/// - 失败账上这个库的那一页连同整库重排的次数（`batch_worker::release_batch_failure`）：停跑立即解除，次数从头再数；
/// - 生成根账本上还在退避的根的等待（`model_root_ledger::clear_backoff`）：这就可以重算，连败数不动。不清的话，
///   放行后排的那条补算会把还在退避的根原样跳过、记一次失败，白白用掉一次机会。
///
/// 已放弃（判死）的根不动：账上停着的库，它们还落在补算窗口里，下一条任务照样重算；没停的库（水位已经盖过它们）
/// 不因为人点一次执行就翻回「还在赶」。
///
/// 两样都没有（绝大多数库）回 `None`，回执照旧只数 `up_to_date`。重排模型补算不在这里做：这时扫描还没完、本次的
/// 数据窗口也还没入队——调用方（`update/execute`）在入队之后调 [`requeue_released_model_catch_up`]。
pub(crate) fn release_model_retry(
    dbnum: u32,
) -> Option<crate::data_interface::batch_scheduler::ModelRetryReleased> {
    let failure = crate::data_interface::batch_worker::release_batch_failure(dbnum);
    let backoff_cleared_roots = crate::data_interface::model_root_ledger::clear_backoff(dbnum);
    if failure.is_none() && backoff_cleared_roots == 0 {
        return None;
    }
    Some(crate::data_interface::batch_scheduler::ModelRetryReleased {
        dbnum,
        cause: failure
            .and_then(|failure| failure.cause)
            .map(|cause| cause.as_str()),
        streak: failure.map_or(0, |failure| failure.streak),
        parked: failure.is_some_and(|failure| failure.parked),
        whole_library_failed_runs: failure.map_or(0, |failure| failure.whole_library_failed_runs),
        backoff_cleared_roots,
    })
}

/// 放行之后给人看的那一句（回执 `warnings`）：清了什么、模型补算排上了没有、没排是为什么。
/// `outcome` 是稳态补偿对这个库的去向（[`requeue_released_model_catch_up`]）。
pub(crate) fn model_retry_notice(
    released: &crate::data_interface::batch_scheduler::ModelRetryReleased,
    outcome: Option<&crate::data_interface::startup_reconcile::CatchUpOutcome>,
) -> String {
    use crate::data_interface::startup_reconcile::CatchUpOutcome;
    let dbnum = released.dbnum;
    let mut cleared = Vec::new();
    if let Some(cause) = released.cause {
        cleared.push(format!(
            "失败账（原因 {cause}，同右端连败 {} 次{}）",
            released.streak,
            if released.parked {
                "，自动重跑已停"
            } else {
                ""
            }
        ));
    }
    if released.whole_library_failed_runs > 0 {
        cleared.push(format!(
            "整库重排连败 {} 次的计数",
            released.whole_library_failed_runs
        ));
    }
    if released.backoff_cleared_roots > 0 {
        cleared.push(format!("{} 根失败根的退避", released.backoff_cleared_roots));
    }
    let next = match outcome {
        Some(CatchUpOutcome::Enqueued {
            task_id,
            model_sesno,
            applied_sesno,
        }) if *model_sesno <= 0 => format!(
            "模型补算已重新排队（task {task_id}：模型水位从没盖过，整库重排到会话 {applied_sesno}）"
        ),
        Some(CatchUpOutcome::Enqueued {
            task_id,
            model_sesno,
            applied_sesno,
        }) => format!("模型补算已重新排队（task {task_id}：会话 {model_sesno} → {applied_sesno}）"),
        // 没另排不等于没人管：最常见的是这个库已经有任务在排 / 在跑。所以只说事实和去哪儿看，整库重排只作为
        // 「要从头重算」时的那条路点名，不当成这一格的处方。
        Some(CatchUpOutcome::Skipped(reason)) => format!(
            "这次没有另排模型补算：{reason}（这个库的任务与水位看 /api/v1/tasks 与 /api/v1/health；\
             要把全库从头重算一遍用 POST /api/v1/dbnums/{dbnum}/model/rebuild）"
        ),
        None => "模型补算留给下一拍周期对账".to_owned(),
    };
    format!(
        "dbnum={dbnum}: 数据已是最新；人工执行是显式重试，已清：{}。{next}。\
         清的是重试资格不是病因——原因没修好，它会照原样再停一次",
        cleared.join("、")
    )
}

/// 人工执行放行了模型侧的重试之后（[`release_model_retry`]），把这些库的模型补算这就重排，并把去向写回回执。
///
/// 重排用的是稳态补偿自己那一拍（`startup_reconcile::reconcile_model_catch_up_for`）：同一枚水位判据、同一个入队
/// 形状、同样的节流闸，只看放行的这几个库——别的库照旧等周期对账。不重排的话，放行的库要等下一拍（默认 300 s）
/// 才动，人看到的还是「我点了执行它不动」。没有放行的库时什么都不做。
///
/// 必须在本次扫描入队之后调：稳态补偿看的是队列快照，这个库已经有任务在排 / 在跑时不该再叠一条。
pub async fn requeue_released_model_catch_up(
    receipt: &mut crate::data_interface::batch_scheduler::ManualEnqueueReceipt,
) {
    if receipt.model_retry_released.is_empty() {
        return;
    }
    let released: std::collections::BTreeSet<u32> = receipt
        .model_retry_released
        .iter()
        .map(|released| released.dbnum)
        .collect();
    let outcomes =
        crate::data_interface::startup_reconcile::reconcile_model_catch_up_for(Some(&released))
            .await;
    let notices: Vec<String> = receipt
        .model_retry_released
        .iter()
        .map(|released| model_retry_notice(released, outcomes.get(&released.dbnum)))
        .collect();
    receipt.warnings.extend(notices);
}

/// 谁发起的这次扫描入队。人工执行（部署面板的执行 / 重新解析）是显式的重试指令；节点来源（Spec 041：节点生成缺数据、
/// 人确认后带出所属库）不是：
/// - 不清失败账、不放模型侧的重试，失败账上已停自动重跑的库照旧跳过；
/// - 回退不改写成整库重建（不自动清库），记下就跳过；
/// - 逐库的「没排」记进账本，目标库或任何前置库排不了，就在开新的一轮之前整次早退、一行都不排。
pub(crate) enum EnqueueSource<'a> {
    Manual,
    Node(&'a mut NodeEnqueueLedger),
}

impl EnqueueSource<'_> {
    pub(crate) fn is_manual(&self) -> bool {
        matches!(self, Self::Manual)
    }

    pub(crate) fn refuse(&mut self, dbnum: u32, reason: IngestReason, detail: impl Into<String>) {
        if let Self::Node(ledger) = self {
            ledger.refuse(dbnum, reason, detail);
        }
    }

    /// 只对目标库算数（已是最新、配置为仅记录并跳过）。
    pub(crate) fn skip(&mut self, dbnum: u32, reason: IngestReason, detail: impl Into<String>) {
        if let Self::Node(ledger) = self {
            ledger.skip(dbnum, reason, detail);
        }
    }

    /// 整次排不了，记在目标库名下（工程目录、执行范围、扫描阶段的阻断）。
    pub(crate) fn refuse_all(&mut self, reason: IngestReason, detail: impl Into<String>) {
        if let Self::Node(ledger) = self {
            let target = ledger.target();
            ledger.refuse(target, reason, detail);
        }
    }

    /// 节点来源：失败账上已停自动重跑的库照旧跳过。跳过了返回 `true`。
    pub(crate) fn skips_parked(&mut self, dbnum: u32, file_latest_sesno: i32) -> bool {
        let Self::Node(ledger) = self else {
            return false;
        };
        match crate::data_interface::batch_worker::peek_batch_failure(dbnum, file_latest_sesno) {
            Some(failure) if failure.parked => {
                ledger.refuse_parked(dbnum, failure);
                true
            }
            _ => false,
        }
    }

    pub(crate) fn enqueues_nothing(
        &self,
        to_enqueue: &[crate::data_interface::batch_scheduler::DiscoveredBatch],
    ) -> bool {
        match self {
            Self::Manual => false,
            Self::Node(ledger) => {
                ledger.enqueues_nothing(to_enqueue.iter().map(|found| found.dbnum))
            }
        }
    }

    /// 节点来源：这次带出的库都排上之后（活动闸内、没有 `.await`），给目标库排着的行打标记——队列暂停时它与
    /// 它的前置库照样出队。人工执行不打。
    pub(crate) fn tag_target(
        &self,
        scheduler: &crate::data_interface::batch_scheduler::BatchScheduler,
        registry: &crate::data_interface::task_registry::TaskRegistry,
        receipt: &ManualEnqueueReceipt,
    ) {
        if let Self::Node(ledger) = self
            && let Some(origin) = ledger.origin_for(receipt)
        {
            scheduler.tag_node_origin(registry, ledger.target(), origin);
        }
    }
}

/// 冻结点「要不要清库」的三格裁决（ADR-021 §3 + 2026-09-10 重新计算契约 C2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReinitWipeDecision {
    /// 身份歧义（`TypeChanged` / `Duplicate` / `Missing`…）：不清库、Skipped 等人——
    /// 机器不替人挑文件，**人要求重新解析也不放宽**（ADR-021 §5）。
    Skip(String),
    /// 清库并按首次导入重新解析；带的是**触发源**那句（进阶段名与回执，两种措辞分开）。
    Wipe(String),
    /// 无异常、也没人要求清库：按普通窗口 / 基线走。
    Proceed,
}

/// 三格：① 有异常且是回退 → 清库（回退重建，照旧）；② 有异常但不是回退 → Skipped（照旧）；
/// ③ 无异常 → 人工要求过（`reinit_requested`）才清库，否则照常。人工请求**只在第 ③ 格说话**：
/// 它不能把身份歧义翻成清库，也不需要在回退那一格重复——那一格本来就清。
pub(crate) fn reinit_wipe_decision(
    reinit_requested: bool,
    block_reason: Option<String>,
    requires_reinit: bool,
) -> ReinitWipeDecision {
    match block_reason {
        Some(reason) if requires_reinit => {
            ReinitWipeDecision::Wipe(format!("检测到回退（{reason}）"))
        }
        Some(reason) => ReinitWipeDecision::Skip(reason),
        None if reinit_requested => ReinitWipeDecision::Wipe("人工重新解析".to_owned()),
        None => ReinitWipeDecision::Proceed,
    }
}

/// 水位记着的会话还在不在文件的会话链上（审核 N1）；不在就给出清库原因。
///
/// MERGE CHANGES 把一段会话并进后面的留存会话，被并掉的会话从链上消失。水位落在被并掉的会话上时，
/// 窗口只能从更早的留存会话算起，拿到的是那个会话与终点的净差分，而库里是水位那一刻的状态。
/// 两者之间已经入库、之后又被抵消的改动不在差分里，库会停在中间态，而且没有任何报错。
/// 文件侧分不出被并区间里有没有这种改动，所以一律整库重建，与回退同一条路。
///
/// 没有待应用的会话时不判：不开窗，水位在不在链上都不影响。模型水位只在落后于数据水位时才是
/// 模型计划的左端，所以也只在那时候看它。
pub(crate) fn merged_watermark_wipe_reason(
    chain_sesnos: &[u32],
    applied_sesno: i64,
    model_floor: Option<i64>,
    file_latest_sesno: i64,
) -> Option<String> {
    if applied_sesno <= 0 || file_latest_sesno <= applied_sesno {
        return None;
    }
    let retained = |sesno: i64| chain_sesnos.iter().any(|n| i64::from(*n) == sesno);
    if !retained(applied_sesno) {
        return Some(format!(
            "数据水位 {applied_sesno} 已被 MERGE CHANGES 并掉，不在文件会话链上"
        ));
    }
    match model_floor {
        Some(floor) if floor > 0 && floor < applied_sesno && !retained(floor) => Some(format!(
            "模型水位 {floor} 已被 MERGE CHANGES 并掉，不在文件会话链上"
        )),
        _ => None,
    }
}

pub(crate) fn needs_initial_load(
    applied_sesno: i32,
    file_latest_sesno: i32,
    has_any_data: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> bool {
    file_latest_sesno > 0
        && (applied_sesno == 0
            || !has_data_backing(applied_sesno, has_any_data, confirmed_empty_baseline_sesno))
}

/// 数据支撑探针（ADR-021）：该 dbnum 在 `pe` 里是否存在**任何**一行。
///
/// 存在性而不是计数——`count()` 在百万行级的 `pe` 上要秒级（2026-08-13 实测 1–9 秒），
/// 而这里要回答的只是「有没有」。软删除的行也算「有」：存在性问的是行在不在，不问
/// `deleted` 取值（一个全被软删的库仍然有数据支撑，增量照常，墓碑归清理路径管）。
///
/// 读失败必须上浮，不许猜：吞成「没有数据」会把一个正常的大库整库重建，吞成
/// 「有数据」会让缺口继续静默——与 [`DbnumState::classify_scan`] 同一条纪律。
///
/// `pub(crate)`：worker 的冻结点开窗预判（`batch_worker::batch_reroutes_to_initial_load`）
/// 与执行体路由必须用同一个探针，否则「开不开暂存窗口」与「走不走基线」会各判各的。
pub(crate) async fn dbnum_has_any_pe_row(dbnum: u32) -> anyhow::Result<bool> {
    dbnum_has_any_pe_row_on(&SUL_DB, dbnum).await
}

/// 同 [`dbnum_has_any_pe_row`]，探的是 `db` 那个库。
pub(crate) async fn dbnum_has_any_pe_row_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
) -> anyhow::Result<bool> {
    let mut response = db
        .query(format!(
            "SELECT VALUE record::id(id) FROM pe WHERE dbnum = {dbnum} LIMIT 1;"
        ))
        .await
        .map_err(|e| anyhow::anyhow!("读取 dbnum={dbnum} 的数据支撑失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取 dbnum={dbnum} 的数据支撑语句失败: {e}"))?;
    let rows: Vec<serde_json::Value> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解析 dbnum={dbnum} 的数据支撑失败: {e}"))?;
    Ok(!rows.is_empty())
}


/// 当前 MDB 的一个元素库此刻的文件事实：成员绑定的那份文件，和它文件头上的最新会话号。
///
/// `/dbnums` 带身份的形态拿它盖掉登记表里「上次扫描看到的」那几格（[`AiosDBManager::dbnum_statuses`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveMemberFile {
    pub(crate) db_type: String,
    pub(crate) file_name: String,
    pub(crate) file_path: String,
    pub(crate) file_size: u64,
    pub(crate) file_latest_sesno: i32,
}

/// `/dbnums` 一个登记行报哪个 `(file_latest_sesno, file_size)`：**文件此刻的，不是登记表里上次扫描看到的**。
///
/// 1. 当前 MDB 的成员：成员绑定的那份文件此刻的头——引导形状、节点模型状态读的也是它；
/// 2. 不是成员的库（目录库、系统库、补充名单里的库）：这一趟刚扫到的那份（`scanned`，只在恰好扫到一份时给）；
/// 3. 都没有（被排除又不是成员、文件够不着）：才退回登记表里的观察值 `stored`。
pub(crate) fn reported_file_facts(
    live: Option<&LiveMemberFile>,
    scanned: Option<(i32, u64)>,
    stored: (i32, u64),
) -> (i32, u64) {
    match (live, scanned) {
        (Some(live), _) => (live.file_latest_sesno, live.file_size),
        (None, Some(scanned)) => scanned,
        (None, None) => stored,
    }
}

/// A candidate DB file discovered during the project scan.
///
/// `pub(crate)`：数据批次 worker 在冻结点重扫时也要构造它（rollout 第九节第 6 条，
/// worker 执行体复用 [`AiosDBManager::execute_one_dbnum`]）。
#[derive(Clone)]
pub(crate) struct FileCandidate {
    pub(crate) project: String,
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) db_type: String,
    pub(crate) db_num: u32,
    pub(crate) file_latest_sesno: i32,
    pub(crate) file_size: u64,
    pub(crate) file_modified_at: Option<String>,
    /// Worker freeze point. Manual/preview scans leave this empty and freeze at
    /// the shared collector entry instead.
    pub(crate) frozen: Option<crate::data_interface::frozen_source::FrozenSource>,
    /// Unsuffixed master next to a `_NNNN` leaf (ADR-028). Overlay reads only.
    pub(crate) extract_parent: Option<PathBuf>,
}

/// 对扫描所得的全部身份候选运行 watcher 的同一判重权威，并保留稳定路径清单。
/// scope 分流只决定执行资格，不能把范围外 CATA 从身份冲突全集里删掉。
/// 抽取家族先归并：主库 + 唯一叶子不算 Duplicate。
pub(crate) fn duplicate_candidate_groups(
    project: &str,
    by_dbnum: &IndexMap<u32, Vec<FileCandidate>>,
    out_of_scope_cata: &[FileCandidate],
) -> BTreeMap<u32, Vec<String>> {
    let candidates = by_dbnum.values().flatten().chain(out_of_scope_cata.iter());
    let duplicate_keys = duplicate_dbnums(
        candidates
            .clone()
            .map(|cand| (project.to_string(), cand.db_num, cand.path.clone())),
    );
    let mut groups = BTreeMap::<u32, Vec<String>>::new();
    for cand in candidates {
        if duplicate_keys.contains(&(project.to_string(), cand.db_num)) {
            groups
                .entry(cand.db_num)
                .or_default()
                .push(cand.path.display().to_string());
        }
    }
    for paths in groups.values_mut() {
        paths.sort();
        paths.dedup();
    }
    groups
}

pub(crate) fn collapse_scanned_file_candidates(
    project: &str,
    by_dbnum: IndexMap<u32, Vec<FileCandidate>>,
    out_of_scope_cata: &mut Vec<FileCandidate>,
) -> (
    IndexMap<u32, Vec<FileCandidate>>,
    BTreeMap<u32, Vec<String>>,
) {
    let in_scope: HashSet<PathBuf> = by_dbnum
        .values()
        .flatten()
        .map(|cand| cand.path.clone())
        .collect();
    let all: Vec<FileCandidate> = by_dbnum
        .into_iter()
        .flat_map(|(_, group)| group)
        .chain(out_of_scope_cata.iter().cloned())
        .collect();
    let collapsed = crate::data_interface::extract_family::collapse_extract_families(
        all.iter()
            .map(|cand| (cand.project.clone(), cand.db_num, cand.path.clone())),
    );
    let mut by_path: HashMap<PathBuf, FileCandidate> = all
        .into_iter()
        .map(|cand| (cand.path.clone(), cand))
        .collect();
    let duplicate_paths = duplicate_candidate_groups(
        project,
        &{
            let mut grouped: IndexMap<u32, Vec<FileCandidate>> = IndexMap::new();
            for cand in by_path.values() {
                grouped.entry(cand.db_num).or_default().push(cand.clone());
            }
            grouped
        },
        &[],
    );
    let shadowed: HashSet<PathBuf> = collapsed.shadowed_parents.iter().cloned().collect();
    let mut new_by_dbnum: IndexMap<u32, Vec<FileCandidate>> = IndexMap::new();
    for (&dbnum, paths) in &duplicate_paths {
        let mut group = Vec::new();
        for path in paths {
            if let Some(cand) = by_path
                .values()
                .find(|cand| cand.db_num == dbnum && cand.path.display().to_string() == *path)
            {
                group.push(cand.clone());
            }
        }
        if !group.is_empty() {
            new_by_dbnum.insert(dbnum, group);
        }
    }
    for sel in &collapsed.selected {
        if duplicate_paths.contains_key(&sel.dbnum) {
            continue;
        }
        let Some(mut cand) = by_path.remove(&sel.leaf_path) else {
            continue;
        };
        cand.extract_parent = sel.parent_path.clone();
        if in_scope.contains(&sel.leaf_path) {
            new_by_dbnum.entry(sel.dbnum).or_default().push(cand);
        } else if let Some(out) = out_of_scope_cata
            .iter_mut()
            .find(|cand| cand.path == sel.leaf_path)
        {
            out.extract_parent = sel.parent_path.clone();
        }
    }
    out_of_scope_cata.retain(|cand| {
        !shadowed.contains(&cand.path)
            && !duplicate_paths.contains_key(&cand.db_num)
            && new_by_dbnum
                .get(&cand.db_num)
                .is_none_or(|group| !group.iter().any(|existing| existing.path == cand.path))
    });
    (new_by_dbnum, duplicate_paths)
}

// `baseline_sync_options`（把 `included_db_files / manual_db_nums / replace_dbs / gen_*` 绑成一份
// 受限配置去调 legacy 全量同步壳）2026-09-07 随 `sync_total_async_threaded` 退役：基线入口
// `versioned_db::baseline_ingest::ingest_file` 直接吃文件路径与库身份，没有清单可绑。

// `realign_rolled_back_dbnum` / `realign_dbnum_checked`（缝合式对齐：只删高于文件
// 水位的残留 + INSERT IGNORE 补洞）随 ADR-021 退役：回退的默认处置改为 worker
// 执行体内的整库重建（`fast_delete::wipe_dbnum_for_reinit` + 现成基线路径），
// 不再依赖「幸存行与新文件同一段历史」的假设，单库对齐端点与 Python 绑定一并移除。

pub(crate) fn baseline_needs_full_parse(pe_count: usize, applied_sesno: i32) -> bool {
    pe_count == 0 || applied_sesno == 0
}

/// Rows written by an interrupted baseline have no committed watermark and
/// therefore cannot be mixed into the next `INSERT IGNORE` replay.  Keeping
/// them would make the completeness check fail forever when the old attempt
/// left a stale refno behind.
pub(crate) fn baseline_has_uncommitted_rows(pe_count: usize, applied_sesno: i32) -> bool {
    pe_count > 0 && applied_sesno == 0
}

pub(crate) fn baseline_parse_matches(
    pe_count: usize,
    root_count: usize,
    parsed_count: usize,
) -> bool {
    pe_count.checked_sub(root_count) == Some(parsed_count)
}

/// `Some(0)` plus no persisted rows beyond the explicitly counted WORL root is
/// a legitimate empty baseline. `None` still means no successful parse ran.
pub(crate) fn baseline_parse_confirmed_empty(
    parsed_count: Option<usize>,
    pe_count: usize,
    root_count: usize,
) -> bool {
    parsed_count == Some(0) && baseline_parse_matches(pe_count, root_count, 0)
}

#[derive(Deserialize)]
pub(crate) struct BaselineNodeRow {
    pub(crate) id: Thing,
    #[serde(default)]
    pub(crate) owner: Option<Thing>,
    pub(crate) noun: String,
    #[serde(default)]
    pub(crate) name: String,
}

pub(crate) fn file_modified_rfc3339(meta: &std::fs::Metadata) -> Option<String> {
    meta.modified().ok().map(|t| {
        let dt: chrono::DateTime<chrono::Utc> = t.into();
        dt.to_rfc3339()
    })
}

/// ADR-020 第 3 项与 ADR-025 的子集判定（纯函数）：`None` = 全范围；`Some` 时只
/// 约束 Design。Meta 与 Catalogue 都不是勾选对象：前者承载 MDB/CURD 范围，后者
/// 是 Design 解析的字典/元件库前置条件，因此手动触发也必须释放完整前置阶段。
pub(crate) fn subset_selects(
    selection: Option<&std::collections::BTreeSet<u32>>,
    db_type: &str,
    dbnum: u32,
) -> bool {
    let Some(selection) = selection else {
        return true;
    };
    if crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type)
        != crate::data_interface::initialization_phase::DataPhase::Design
    {
        return true;
    }
    selection.contains(&dbnum)
}

/// 一个会话在 E3D 里被写入的时刻（RFC3339，与 old-pdms-io `SessionPageData::get_dt`
/// 同一条解法，见 [`crate::data_interface::db_file_header::SessionStamp::local_time`]），
/// ADR-020 第 2 项。读第 0 页 + 一页会话页；读不到（会话号缺失、文件被截断等）→ `None`，
/// 界面按「从未应用」处理，不把一次 IO 失败升级成整行预览失败。
pub(crate) fn session_time_rfc3339(
    _project: &str,
    path: &std::path::Path,
    sesno: i32,
) -> Option<String> {
    if sesno <= 0 {
        return None;
    }
    crate::data_interface::db_file_header::session_at(path, sesno as u32)
        .ok()
        .and_then(|stamp| stamp.rfc3339())
}

/// 会话号 → 写入时刻的一次性查表：一次开文件读整条会话链，之后逐号查询不再 IO。
/// 文件打不开 / 链读不出 → 空表，每一个号都答 `None`。
pub(crate) fn session_times_lookup(path: &std::path::Path) -> std::collections::HashMap<i32, Option<String>> {
    crate::data_interface::db_file_header::session_chain(path)
        .map(|chain| {
            chain
                .iter()
                .filter_map(|stamp| {
                    i32::try_from(stamp.sesno)
                        .ok()
                        .map(|sesno| (sesno, stamp.rfc3339()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 一个保存窗口两端的写入时刻，一次开文件读两页（plant-ui ADR-0019 Q3 的时间对）。
///
/// 与 [`session_time_rfc3339`] 同一把尺子。两端各自降级：任一端读不到就只是那一端
/// `None`，界面把整格留空——**绝不回落成 sesno，也绝不拿挂钟时刻顶替**。
pub(crate) fn window_times_rfc3339(
    _project: &str,
    path: &std::path::Path,
    start_sesno: i32,
    end_sesno: i32,
) -> (Option<String>, Option<String>) {
    let times = session_times_lookup(path);
    let read = |sesno: i32| {
        if sesno <= 0 {
            return None;
        }
        times.get(&sesno).cloned().flatten()
    };
    (read(start_sesno), read(end_sesno))
}

/// 一个数据批次露给人看的**全部**保存时刻，一次开文件读完（plant-ui ADR-0019 Q3 的
/// 窗口时间对 + Q5 的并入逐条）。
///
/// 号与时刻只能经这一个入口一起写：`merged_sesno_times` 是 `merged_sesnos` 的平行
/// 数组，分开赋值迟早漏掉一处，界面就会把 A 的时刻挂在 B 上。窗口两端也在这里一并
/// 覆盖——批次的两端在崩溃重放时会改，改了还留着上一次的时刻同样是错位。
///
/// 同一个会话号常常出现两次（末条并入往往就是右端），一次读、一处缓存：分两次读
/// 会在一次 IO 失败时让同一条保存出现两种说法。读不到就是 `None`（界面留空，绝不
/// 回落成 sesno）。
pub(crate) fn fill_batch_session_times(
    batch: &mut DataBatchResult,
    _project: &str,
    path: &std::path::Path,
    merged_sesnos: Vec<u32>,
) {
    let times = session_times_lookup(path);
    let read = |sesno: i32| -> Option<String> {
        if sesno <= 0 {
            return None;
        }
        times.get(&sesno).cloned().flatten()
    };

    batch.start_sesno_time = read(batch.start_sesno);
    batch.end_sesno_time = read(batch.end_sesno);
    batch.merged_sesno_times = merged_sesnos.iter().map(|&s| read(s as i32)).collect();
    batch.merged_sesnos = merged_sesnos;
    debug_assert!(
        batch.merged_times_aligned(),
        "并入名单与它的平行时刻数组必须严格对齐"
    );
}

/// [`AiosDBManager::initialize_project_sys_metadata`] 对一个 SYS 元数据库的回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysMetadataBaseline {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    /// `Some(元素数)` = 本次建了基线；`None` = 已有水位、跳过（增量归 watcher）。
    pub elements: Option<usize>,
}

/// SYS 元数据候选的执行顺序：SYS 五类（SYST / COMM / MISC / GLB / GLOB）先、DICT 后、其余类型不要；
/// 同一档内按 dbnum 升序，结果与扫描顺序无关。DICT 排在 SYS 之后是沿用 legacy 引导的两相顺序，
/// 排在 DESI 之前是硬依赖（`UdaKeyMap`）。
pub(crate) fn sys_metadata_candidates<'a>(
    candidates: impl IntoIterator<Item = &'a FileCandidate>,
) -> Vec<&'a FileCandidate> {
    let rank = |db_type: &str| -> Option<u8> {
        if db_type.eq_ignore_ascii_case("DICT") {
            Some(1)
        } else if COLD_START_DB_TYPES
            .iter()
            .any(|sys| sys.eq_ignore_ascii_case(db_type))
        {
            Some(0)
        } else {
            None
        }
    };
    let mut ordered: Vec<(u8, &FileCandidate)> = candidates
        .into_iter()
        .filter_map(|cand| rank(&cand.db_type).map(|rank| (rank, cand)))
        .collect();
    ordered.sort_by_key(|(rank, cand)| (*rank, cand.db_num));
    ordered.into_iter().map(|(_, cand)| cand).collect()
}

pub(crate) static CANDIDATE_HEADER_CACHE: Lazy<
    DashMap<PathBuf, (u64, Option<std::time::SystemTime>, Option<DbBasicInfo>)>,
> = Lazy::new(DashMap::new);

pub(crate) static CANDIDATE_SESNO_CACHE: Lazy<DashMap<PathBuf, (u64, Option<std::time::SystemTime>, u32)>> =
    Lazy::new(DashMap::new);

pub(crate) struct CandidateHeaderProbe {
    pub(crate) file_size: u64,
    pub(crate) stamp: Option<(u64, Option<std::time::SystemTime>)>,
    pub(crate) file_modified_at: Option<String>,
    pub(crate) info: Option<DbBasicInfo>,
    pub(crate) warning: Option<String>,
    pub(crate) cache_hit: bool,
}

pub(crate) fn read_candidate_header_cached(path: &std::path::Path) -> CandidateHeaderProbe {
    let metadata = path.metadata().ok();
    if metadata.as_ref().is_some_and(|meta| meta.len() < 60) {
        CANDIDATE_HEADER_CACHE.remove(path);
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: None,
            cache_hit: false,
        };
    }
    let stamp = metadata
        .as_ref()
        .map(|meta| (meta.len(), meta.modified().ok()));
    if let Some((len, modified)) = stamp
        && let Some(hit) = CANDIDATE_HEADER_CACHE.get(path)
        && hit.0 == len
        && hit.1 == modified
    {
        let file_modified_at = metadata.as_ref().and_then(file_modified_rfc3339);
        return match &hit.2 {
            Some(info) => CandidateHeaderProbe {
                file_size: len,
                stamp,
                file_modified_at,
                info: Some(info.clone()),
                warning: None,
                cache_hit: true,
            },
            None => CandidateHeaderProbe {
                file_size: 0,
                stamp: None,
                file_modified_at: None,
                info: None,
                warning: Some(format!(
                    "跳过头 60 字节不是 dabacon 描述符页的文件 {}",
                    path.display()
                )),
                cache_hit: true,
            },
        };
    }

    let mut header = [0u8; 60];
    let header_result = std::fs::File::open(path).and_then(|mut file| {
        file.read_exact(&mut header)?;
        Ok(())
    });
    if let Err(error) = header_result {
        CANDIDATE_HEADER_CACHE.remove(path);
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: Some(format!(
                "跳过无法读取数据库头的文件 {}: {error}",
                path.display()
            )),
            cache_hit: false,
        };
    }
    let Some(info) = DbBasicInfo::from_header_bytes(&header) else {
        if let Some((len, modified)) = stamp {
            CANDIDATE_HEADER_CACHE.insert(path.to_path_buf(), (len, modified, None));
        } else {
            CANDIDATE_HEADER_CACHE.remove(path);
        }
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: Some(format!(
                "跳过头 60 字节不是 dabacon 描述符页的文件 {}",
                path.display()
            )),
            cache_hit: false,
        };
    };
    let file_size = metadata.as_ref().map(|m| m.len()).unwrap_or_default();
    let file_modified_at = metadata.as_ref().and_then(file_modified_rfc3339);
    if let Some((len, modified)) = stamp {
        CANDIDATE_HEADER_CACHE.insert(path.to_path_buf(), (len, modified, Some(info.clone())));
    }
    CandidateHeaderProbe {
        file_size,
        stamp,
        file_modified_at,
        info: Some(info),
        warning: None,
        cache_hit: false,
    }
}

pub(crate) fn read_candidate_sesno_cached(
    path: &std::path::Path,
    hint_stamp: Option<(u64, Option<std::time::SystemTime>)>,
) -> Result<(u32, bool), String> {
    let stamp = hint_stamp.or_else(|| {
        path.metadata()
            .ok()
            .map(|meta| (meta.len(), meta.modified().ok()))
    });
    if let Some((len, modified)) = stamp
        && let Some(hit) = CANDIDATE_SESNO_CACHE.get(path)
        && hit.0 == len
        && hit.1 == modified
    {
        return Ok((hit.2, true));
    }
    let fresh_stamp = path
        .metadata()
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
        .or(stamp);
    let sesno = match crate::data_interface::db_file_header::latest_sesno(path) {
        Ok(sesno) => sesno,
        Err(error) => {
            CANDIDATE_SESNO_CACHE.remove(path);
            return Err(format!("{error}"));
        }
    };
    if let Some((len, modified)) = fresh_stamp {
        CANDIDATE_SESNO_CACHE.insert(path.to_path_buf(), (len, modified, sesno));
    } else {
        CANDIDATE_SESNO_CACHE.remove(path);
    }
    Ok((sesno, false))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartupRoomQueued {
    pub(crate) dbnum: u32,
    pub(crate) file_latest_sesno: i32,
    pub(crate) applied_data: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupRoomDbnumSkip {
    OutOfWatchScope,
    OutOfDebugScope,
    Parked { cause: String },
}

pub(crate) fn startup_room_dbnum_skip_with<W, D, P>(
    dbnum: u32,
    file_latest_sesno: i32,
    watch_admits: W,
    debug_admits: D,
    parked_cause: P,
) -> Option<StartupRoomDbnumSkip>
where
    W: FnOnce(u32) -> bool,
    D: FnOnce(u32) -> bool,
    P: FnOnce(u32, i32) -> Option<String>,
{
    if !watch_admits(dbnum) {
        return Some(StartupRoomDbnumSkip::OutOfWatchScope);
    }
    if !debug_admits(dbnum) {
        return Some(StartupRoomDbnumSkip::OutOfDebugScope);
    }
    if let Some(cause) = parked_cause(dbnum, file_latest_sesno) {
        return Some(StartupRoomDbnumSkip::Parked { cause });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupRoomDbnumAction {
    SkipUpToDate,
    ApplyWindow { applied_sesno: i32 },
    ModelOnly { model_start_sesno: i32 },
}

pub(crate) fn startup_room_dbnum_action(
    initialized: bool,
    applied_sesno: i32,
    model_sesno: i32,
    file_latest_sesno: i32,
    has_any_pe_row: bool,
    confirmed_empty_baseline_sesno: Option<i32>,
) -> StartupRoomDbnumAction {
    if file_latest_sesno <= 0 {
        return StartupRoomDbnumAction::SkipUpToDate;
    }
    if !initialized || applied_sesno < file_latest_sesno {
        return StartupRoomDbnumAction::ApplyWindow {
            applied_sesno: if initialized { applied_sesno.max(0) } else { 0 },
        };
    }
    if applied_sesno > 0
        && !has_any_pe_row
        && confirmed_empty_baseline_sesno != Some(applied_sesno)
    {
        return StartupRoomDbnumAction::ApplyWindow { applied_sesno: 0 };
    }
    if model_sesno < file_latest_sesno {
        return StartupRoomDbnumAction::ModelOnly {
            model_start_sesno: model_sesno.max(0),
        };
    }
    StartupRoomDbnumAction::SkipUpToDate
}

impl AiosDBManager {
    /// Idempotently establish the current-file baseline for one project dbnum.
    ///
    /// This is the non-UI entry point used by regression tooling. It shares the
    /// same scoped initializer as confirmed manual update execution.
    pub async fn initialize_project_dbnum_baseline(
        &self,
        project: &str,
        dbnum: u32,
    ) -> anyhow::Result<usize> {
        // 规格工具那条路不起 worker：基线的全量生成根不在这里生成，留给启动核对
        // （`startup_reconcile`）按凭证缺口排 ModelOnly 恢复任务。
        self.initialize_project_dbnum(
            project,
            dbnum,
            crate::data_interface::dbnum_initialize::ModelHalf::Skip,
        )
        .await
        .map(|outcome| outcome.elements)
    }

    /// [`Self::initialize_project_dbnum_baseline`] 带模型半边的形态（ADR-077）：`ModelHalf::Generate`
    /// 时属性面与整库模型在同一个初始化里双 lane 直写、收尾一笔盖两枚水位——`bin/initialize_ams_dbnums
    /// --with-model` 用它在真库上量 ADR-077 D3 那道门。
    pub async fn initialize_project_dbnum(
        &self,
        project: &str,
        dbnum: u32,
        model: crate::data_interface::dbnum_initialize::ModelHalf,
    ) -> anyhow::Result<crate::data_interface::dbnum_initialize::InitializationOutcome> {
        // Direct initializers do not run the automatic watcher's sweep. Install
        // the same full Catalogue/identity manifests first; watch_dbnums only
        // chooses DESI work and must not remove dependencies of that work.
        self.prepare_dependency_manifests_for_initialization()
            .await?;
        let project_dir = resolve_project_root(&self.db_option, project)
            .ok_or_else(|| anyhow::anyhow!("无法解析项目目录: {project}"))?;
        let mut warnings = Vec::new();
        let mut duplicate_paths = BTreeMap::new();
        // 按 dbnum 点名的入口不设范围门：调用方已经自己决定了要哪个库，
        // 再套一层 MDB 门只会把点名挡掉；`watch_dbnums` / `--debug-dbnum` 两道监听门
        // 同理不生效（`in_scope_with` 对 unrestricted 放行）。
        let mut scanned = self
            .scan_project_candidates(
                project,
                &project_dir,
                &UpdateScope::unrestricted(),
                &mut warnings,
                // 不设限的点名入口没有「范围外」一说，这份清单必然为空。
                &mut Vec::new(),
                &mut duplicate_paths,
            )
            .await;
        let candidates = scanned.shift_remove(&dbnum).ok_or_else(|| {
            // 门都不设了还找不到，只剩三种成因：目录里没这个文件、它属于别的项目
            // （跨项目过滤，数据域不是口味）、文件头读不出来（在 warnings 里）。把现场
            // 一起报出来，别让人又去翻配置名单。
            let mut seen = scanned.keys().copied().collect::<Vec<_>>();
            seen.sort_unstable();
            const LISTED: usize = 24;
            let listed = seen
                .iter()
                .take(LISTED)
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let more = seen.len().saturating_sub(LISTED);
            anyhow::anyhow!(
                "项目 {project} 未找到 dbnum={dbnum}：目录 {} 下扫到 {} 个库{}{}",
                project_dir.display(),
                seen.len(),
                if seen.is_empty() {
                    String::new()
                } else if more > 0 {
                    format!("（{listed} …还有 {more} 个）")
                } else {
                    format!("（{listed}）")
                },
                if warnings.is_empty() {
                    String::new()
                } else {
                    format!("；扫描告警：{}", warnings.join("；"))
                }
            )
        })?;
        if candidates.len() != 1 {
            anyhow::bail!(
                "项目 {project} 的 dbnum={dbnum} 候选文件数量为 {}",
                candidates.len()
            );
        }
        let cand = &candidates[0];
        self.initialize_dbnum_baseline(
            project,
            cand.db_num,
            &cand.file_name,
            &cand.path,
            cand.extract_parent.as_deref(),
            &cand.db_type,
            cand.file_latest_sesno,
            model,
        )
        .await
    }

    /// 把项目的 SYS 元数据库（SYST / COMM / MISC / GLB / GLOB 与 DICT）里**还没建立水位的**那些
    /// 建一次基线——顺序 SYS 五类 → DICT（`UdaKeyMap` 要 DICT 先落，DESI 的 `ATT_UDA` 才接得上）。
    ///
    /// SYS 元数据是初始化的一部分，不是一道单独的引导：服务启动的首轮重扫把它们当普通库入队首载
    /// （`initialization_phase` 的 meta 相），之后由 watcher 按会话增量追。规格工具
    /// （`bin/initialize_ams_dbnums`、l3 套件的空店引导、`Invoke-SiteDbnumParse.ps1`）不起服务、直接
    /// 点名建设计库基线，这里给它们**同一条路**——与首载走的是同一个 `initialize_dbnum_baseline`。
    /// 2026-09-07 起替代 `bin/sync_sys_only` / `database::bootstrap_sys_metadata`（那两样是 legacy
    /// 全量同步留下的最后一截壳）。
    ///
    /// 已经有水位的库**跳过**：它们的后续会话归 watcher 增量，不在这里追；这条路只负责「从没解析过」。
    pub async fn initialize_project_sys_metadata(
        &self,
        project: &str,
    ) -> anyhow::Result<Vec<SysMetadataBaseline>> {
        let project_dir = resolve_project_root(&self.db_option, project)
            .ok_or_else(|| anyhow::anyhow!("无法解析项目目录: {project}"))?;
        let mut warnings = Vec::new();
        let mut duplicate_paths = BTreeMap::new();
        let candidates = self
            .scan_project_candidates(
                project,
                &project_dir,
                &UpdateScope::unrestricted(),
                &mut warnings,
                &mut Vec::new(),
                &mut duplicate_paths,
            )
            .await;
        let mut outcomes = Vec::new();
        for cand in sys_metadata_candidates(candidates.values().flatten()) {
            let applied = DbnumState::applied_sesno(cand.db_num).await?;
            if applied > 0 {
                outcomes.push(SysMetadataBaseline {
                    dbnum: cand.db_num,
                    db_type: cand.db_type.clone(),
                    file_name: cand.file_name.clone(),
                    elements: None,
                });
                continue;
            }
            let elements = self
                .initialize_dbnum_baseline(
                    project,
                    cand.db_num,
                    &cand.file_name,
                    &cand.path,
                    cand.extract_parent.as_deref(),
                    &cand.db_type,
                    cand.file_latest_sesno,
                    crate::data_interface::dbnum_initialize::ModelHalf::Skip,
                )
                .await
                .map(|outcome| outcome.elements)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "SYS 元数据基线失败 {} dbnum={} ({}): {error:#}",
                        cand.file_name,
                        cand.db_num,
                        cand.db_type
                    )
                })?;
            outcomes.push(SysMetadataBaseline {
                dbnum: cand.db_num,
                db_type: cand.db_type.clone(),
                file_name: cand.file_name.clone(),
                elements: Some(elements),
            });
        }
        Ok(outcomes)
    }

    /// 给一个从未解析过的 dbnum 补一次全量基线，并把水位与生成工作原子收口。
    ///
    /// 只吃标量而不是 `FileCandidate`：自动 watcher 那侧手里没有候选结构，而两条路径
    /// 对「从未解析过」必须给出同一种处置（见 [`needs_initial_load`]），共用这一个入口
    /// 才不会各自长出一套。`file_path` 单独传是为了读那一页会话页——基线也要把
    /// 「已应用保存的写入时刻」存进水位表（plant-ui ADR-0019 Q6），否则一个刚建基线
    /// 就被换回旧文件的库，阻断卡上永远只有「应用时刻无记录」。
    ///
    /// 2026-09-14 起（ADR-077）这里只剩薄壳：身份门、半截基线清理、路由到
    /// [`dbnum_initialize::initialize`]（解析 ∥ 生成 ∥ 两条写入 lane → 核对 → 一笔收尾）。
    /// `model` 说要不要随初始化生成整库模型：dbnum 任务那条路 `Generate`；规格工具 / SYS meta
    /// 那条路 `Skip`（模型留给启动核对按凭证缺口排 ModelOnly）。
    pub(crate) async fn initialize_dbnum_baseline(
        &self,
        project: &str,
        dbnum: u32,
        file_name: &str,
        file_path: &std::path::Path,
        extract_parent: Option<&std::path::Path>,
        db_type: &str,
        file_latest_sesno: i32,
        model: crate::data_interface::dbnum_initialize::ModelHalf,
    ) -> anyhow::Result<crate::data_interface::dbnum_initialize::InitializationOutcome> {
        self.initialize_dbnum_baseline_in(
            TaskEnv::process(),
            project,
            dbnum,
            file_name,
            file_path,
            extract_parent,
            db_type,
            file_latest_sesno,
            model,
        )
        .await
    }

    /// 同 [`Self::initialize_dbnum_baseline`]：身份门、水位、计数、半截基线清理与幂等收口读写
    /// `env.db`，初始化收 `env.db` 与 `env.db_option`；初始化前清模型面
    /// （`clear_model_face_before_initial`）仍走本进程的库。
    ///
    /// 整段与库连接竞速（ADR-104 决定 3，[`bounded_by_link`]）：断开时丢下内层直接失败，写入标记仍是
    /// writing。读写库都在内层里，外壳不加别的。
    ///
    /// [`bounded_by_link`]: crate::data_interface::dbnum_initialize::bounded_by_link
    pub(crate) async fn initialize_dbnum_baseline_in(
        &self,
        env: TaskEnv<'_>,
        project: &str,
        dbnum: u32,
        file_name: &str,
        file_path: &std::path::Path,
        extract_parent: Option<&std::path::Path>,
        db_type: &str,
        file_latest_sesno: i32,
        model: crate::data_interface::dbnum_initialize::ModelHalf,
    ) -> anyhow::Result<crate::data_interface::dbnum_initialize::InitializationOutcome> {
        crate::data_interface::dbnum_initialize::bounded_by_link(
            &crate::sul_db_link::LinkHandle::process(),
            dbnum,
            self.initialize_dbnum_baseline_unbounded_in(
                env,
                project,
                dbnum,
                file_name,
                file_path,
                extract_parent,
                db_type,
                file_latest_sesno,
                model,
            ),
        )
        .await
    }

    /// [`Self::initialize_dbnum_baseline_in`] 的内层，只由外壳调：这里的读写库不认库连接，断开时靠外壳截断。
    pub(crate) async fn initialize_dbnum_baseline_unbounded_in(
        &self,
        env: TaskEnv<'_>,
        project: &str,
        dbnum: u32,
        file_name: &str,
        file_path: &std::path::Path,
        extract_parent: Option<&std::path::Path>,
        db_type: &str,
        file_latest_sesno: i32,
        model: crate::data_interface::dbnum_initialize::ModelHalf,
    ) -> anyhow::Result<crate::data_interface::dbnum_initialize::InitializationOutcome> {
        use crate::data_interface::dbnum_initialize::{
            InitializationOutcome, InitializationRequest, ModelHalf, baseline_counts_on,
            clear_model_face_before_initial, initialize,
        };

        // 基线也要留下文件身份（file_path / db_type / file_name / 观察值）：
        // `dbnum_watermark` 既是回退/迁移检测的登记基准，也是按需 CATA 闭包
        // 定位器的寻址依据（`cata_closure::load_dbnum_files_from_watermark`）。
        // 过去这条路径只靠 `advance_applied` 建水位，「只跑过基线、没有常驻
        // 服务重扫」的库（testbed 沙箱即是）设计库行永远缺身份，闭包连生成根
        // 都定位不到（2026-08-13）。身份裁决仍是基线的硬门：阻断异常不得借
        // 基线覆盖旧身份，回退必须经共享队列进入 worker 冻结点复核和清库。
        match self
            .scan_and_check_file_on(
                env.db,
                project,
                file_path,
                file_name,
                db_type,
                dbnum,
                file_latest_sesno,
            )
            .await
            .gate
        {
            ScanGate::Proceed => {}
            ScanGate::Blocked => {
                anyhow::bail!("dbnum={dbnum} 基线被身份异常阻断；未读取计数、未解析、未推进水位")
            }
            ScanGate::Reinit => anyhow::bail!(
                "dbnum={dbnum} 已裁决为回退重建；必须经共享数据批次进入 worker，禁止基线直接覆盖旧数据"
            ),
        }

        let applied_sesno = DbnumState::applied_sesno_on(env.db, dbnum).await?;
        let (mut count, root_count) = baseline_counts_on(env.db, dbnum).await?;
        if baseline_has_uncommitted_rows(count, applied_sesno) {
            // 半截基线只有一种清法（ADR-071 S5，d-300）：没有「预备中的初始化 run」可认领它。
            let wiped =
                crate::data_interface::fast_delete::wipe_dbnum_for_reinit_on(env.db, dbnum).await?;
            println!(
                "dbnum={dbnum} 清理未提交基线残留 PE={}，从水位 0 重新解析",
                wiped.pe_rows
            );
            count = 0;
        }
        // 与增量收口同一把尺子：水位落在 `file_latest_sesno` 上，就存那一条保存的写入时刻。
        let target_time = session_time_rfc3339(project, file_path, file_latest_sesno);
        if baseline_needs_full_parse(count, applied_sesno) {
            // `Initial` 直写只插不删：模型面还有本库的行就先清，清不干净不开工（T-D-6；只数 `pe` 看不见它们）。
            // `Skip` 不写模型面，不清。
            if model == ModelHalf::Generate {
                let cleared = clear_model_face_before_initial(dbnum).await?;
                if cleared > 0 {
                    println!(
                        "dbnum={dbnum} 初始化前清掉模型面残留 {cleared} 行（Initial 直写只插不删）"
                    );
                }
            }
            // 解析 ∥ 生成 ∥ 两条写入 lane → 核对 → 一笔收尾（applied + model + 写入标记）。
            // 失败先清库再 Err；核对不过 Err 不清库（下一轮按半截基线清）。
            return initialize(
                env.db,
                env.db_option,
                InitializationRequest {
                    project,
                    dbnum,
                    db_type,
                    file_path,
                    file_name,
                    extract_parent,
                    file_latest_sesno,
                    target_time,
                    model,
                },
            )
            .await;
        }
        // 已有行、水位也在——只有规格工具重复点名一个已建基线的库才走到这里：不重解析、不动模型，
        // 只把这一版的水位与空基线凭据再收口一次（单调 `math::max`，幂等）。
        crate::data_interface::increment_tail::finalize_baseline_on(
            env.db,
            dbnum,
            file_latest_sesno,
            target_time.as_deref(),
            false,
        )
        .await?;
        println!(
            "dbnum={dbnum} 已有基线（PE={count} WORL={root_count} applied_sesno={applied_sesno}），未重解析"
        );
        Ok(InitializationOutcome {
            elements: count,
            ..InitializationOutcome::default()
        })
    }

    /// Read-only preview of the current project's pending manual update.
    ///
    /// `sync_live = true` 时同样可用（ADR-011 §12：合流后手动与自动不再互斥）；
    /// 预览与数据批次并发时结果可能偏大——正在被应用的会话也会算进「待应用」，
    /// 界面按快照里的运行中批次数标注即可。扫描与执行共享完整 included-project
    /// manifest；从不写元素数据、模型或 `applied_sesno`，只刷新扫描观察字段。
    pub async fn preview_manual_update(
        &self,
        project: &str,
        mdb: Option<&str>,
    ) -> anyhow::Result<ManualUpdatePreview> {
        // 与 `enqueue_manual_update` 同一条纪律（D7 护栏三）：调试限定必须在人真会
        // 看的地方现身，而不是只躺在 stdout 里。**用它给 warnings 播种**而不是事后
        // push——播种之后就没有哪条路径能产出一份不带声明的预览了；早退路径返回的
        // 是 Err，调用方本来就收不到预览，不存在被蒙蔽的可能。
        let mut warnings = Vec::from_iter(debug_scope::mode_notice());
        warnings.extend(watch_scope::mode_notice());
        // 模型类型限定同批播种：预览里列出来的库会照常入队数据批次，但其中名单外
        // 类型的生成根不会被本进程生成——不在这份预览上说，人就会拿它当完整运行状态。
        warnings.extend(model_type_scope::mode_notice());
        let project_dir = resolve_project_root(&self.db_option, project)
            .ok_or_else(|| anyhow::anyhow!("无法解析项目目录: {project}"))?;
        if !project_dir.exists() {
            anyhow::bail!("项目目录不存在: {}", project_dir.display());
        }
        let scope = self.update_scope(mdb).await?;

        warnings.extend(scope.warning().map(str::to_owned));
        let (by_dbnum, shadowed, phase_blockers) = self
            .scan_initialization_candidates(project, &scope, &mut warnings)
            .await;
        warnings.extend(
            phase_blockers
                .iter()
                .map(|blocker| format!("{} 阶段阻断: {}", blocker.phase.as_str(), blocker.message)),
        );
        let observed_dbnums = by_dbnum.keys().copied().collect::<HashSet<_>>();

        let mut dbnums = Vec::new();
        match DbnumState::list_registered().await {
            Ok(states) => {
                let project_prefix = format!(
                    "{}\\",
                    project_dir
                        .to_string_lossy()
                        .replace('/', "\\")
                        .to_ascii_lowercase()
                        .trim_end_matches('\\')
                );
                for state in states {
                    let stored_path = state.file_path.replace('/', "\\").to_ascii_lowercase();
                    // 范围外的库没进扫描，「登记了却没扫到」对它不构成文件缺失。
                    if !self.in_scope(&scope, project, &state.db_type, state.dbnum) {
                        continue;
                    }
                    if !state.file_path.is_empty()
                        && stored_path.starts_with(&project_prefix)
                        && !observed_dbnums.contains(&state.dbnum)
                    {
                        dbnums.push(DbnumPreview {
                            dbnum: state.dbnum,
                            db_type: state.db_type,
                            file_name: state.file_name,
                            file_path: state.file_path.clone(),
                            applied_sesno: state.applied_sesno,
                            file_latest_sesno: state.file_latest_sesno,
                            anomaly: Some(FileAnomaly::Missing {
                                path: state.file_path,
                            }),
                            blocked: true,
                            ..Default::default()
                        });
                    }
                }
            }
            Err(error) => warnings.push(format!("读取已登记 DBNUM 文件失败: {error}")),
        }

        // MDB 声明了、当前项目目录里却没有文件的库。不列出来的话，范围表说 20 个、
        // MDB 说 29 个，这个差额界面回答不了；列一行「够不着」比让它们悄悄消失好。
        for dbnum in scope.declared_desi() {
            if observed_dbnums.contains(&dbnum) || dbnums.iter().any(|d| d.dbnum == dbnum) {
                continue;
            }
            dbnums.push(DbnumPreview {
                dbnum,
                db_type: "DESI".to_owned(),
                not_in_project: true,
                ..Default::default()
            });
        }

        for (db_num, candidates) in by_dbnum {
            // 同一 dbnum 多个文件：展示全部路径，阻断该 dbnum，不自动挑选。
            if candidates.len() > 1 {
                let paths = candidates
                    .iter()
                    .map(|c| c.path.display().to_string())
                    .collect::<Vec<_>>();
                let first = &candidates[0];
                dbnums.push(DbnumPreview {
                    dbnum: db_num,
                    db_type: first.db_type.clone(),
                    file_name: first.file_name.clone(),
                    file_path: first.path.display().to_string(),
                    anomaly: Some(FileAnomaly::Duplicate { paths }),
                    blocked: true,
                    ..Default::default()
                });
                continue;
            }

            let cand = &candidates[0];
            match self
                .preview_one_dbnum(&cand.project, cand, &mut warnings)
                .await
            {
                Ok(Some(preview)) => dbnums.push(preview),
                Ok(None) => {}
                Err(e) => warnings.push(format!("预览 dbnum={} 失败: {e}", db_num)),
            }
        }

        dbnums.sort_by_key(|d| d.dbnum);
        // 「够不着」的行不算待办：它们每次预览都在，算进去的话「已是最新」这个
        // 终态永远到不了，界面会一直催人去更新九个它压根碰不到的库。
        let pending_rows = dbnums.iter().filter(|d| !d.not_in_project).count();
        Ok(ManualUpdatePreview {
            project: project.to_string(),
            mdb: scope.mdb().to_owned(),
            up_to_date: pending_rows == 0,
            dbnums,
            shadowed,
            warnings,
        })
    }

    /// `GET /dbnums` 的富化视图：登记表 ∪ 项目扫描，带 `anomaly` / `blocked` /
    /// `excluded`（rollout 服务端第 8 项；QUEUE-FIELD-MAP §3「本期不执行」一格）。
    ///
    /// 阻断与排除的库压根不入队，队列面板里没有它们的行——而阻断恰恰是「这个库
    /// 的水位为什么一直不动」的唯一解释，自动同步常开时人可能从不点预览，一个库
    /// 能默默阻断好几周。判定与预览同源（`check_file_against_state` +
    /// [`FileAnomaly::blocks`]），只扫头部与最新会话号、不收集增量窗口，纯读。
    pub async fn dbnum_statuses(
        &self,
        project: &str,
        mdb: Option<&str>,
    ) -> anyhow::Result<DbnumStatusReport> {
        let mut report = DbnumStatusReport::default();
        let Some(project_dir) = resolve_project_root(&self.db_option, project) else {
            anyhow::bail!("无法解析项目目录: {project}");
        };
        let exists_dir = project_dir.clone();
        let project_exists =
            crate::data_interface::increment_manager::remote_io(move || exists_dir.exists()).await;
        if !project_exists {
            anyhow::bail!("项目目录不存在: {}", project_dir.display());
        }
        let scope = self.update_scope(mdb).await?;
        report.warnings.extend(scope.warning().map(str::to_owned));
        // 当前 MDB 里各元素库此刻的文件事实（2026-11-11）。登记表里的 `file_latest_sesno` / `file_size` 是
        // 「上次扫描看到的」：被监听名单排除的库不再被扫，那两格就停在排除之前——现场 1112 / 7999 / 7333
        // 登记的是 739 / 219 / 1724，文件已经到 748 / 236 / 1732，于是本形态与引导形状对同一个库报两个数。
        // 下面逐行改报文件头上此刻的数，与引导形状、节点模型状态同一个出处。
        let live_files = self.live_member_files(&scope, &mut report.warnings).await;

        let mut duplicate_paths = BTreeMap::new();
        let by_dbnum = self
            .scan_project_candidates(
                project,
                &project_dir,
                &scope,
                &mut report.warnings,
                // 状态报告保持只读：范围外 CATA 不在这里落库（预览/入队两条路径会做）。
                &mut Vec::new(),
                &mut duplicate_paths,
            )
            .await;
        let registered = DbnumState::list_registered().await?;
        let registered_dbnums: HashSet<u32> = registered.iter().map(|s| s.dbnum).collect();
        // durable 侧的房间就绪承诺（ADR-073 D14）与盖章之后按另一代写过根的那一格（F3 落库）：与两枚水位同一行读回，
        // 逐行贴在下面。
        let room_generations: HashMap<u32, (Option<String>, Vec<String>)> = registered
            .iter()
            .map(|state| {
                (
                    state.dbnum,
                    (
                        state.model_room_generation.clone(),
                        state.model_room_stray_generations.clone(),
                    ),
                )
            })
            .collect();
        let project_prefix = format!(
            "{}\\",
            project_dir
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase()
                .trim_end_matches('\\')
        );

        for state in registered {
            let live = live_files.get(&state.dbnum);
            // 登记行可以没有文件身份：只被房间盖章一类的写入碰过、从没被扫描登记过的库（现场 9 个，都是
            // 监听名单之外的 MDB 成员）。成员绑定里有它的文件，身份就取自那里——否则这一行类型是空的，
            // 既报不出文件，也会因为「类型不对」被说成另一种排除。
            let from_member =
                live.filter(|_| state.db_type.is_empty() && state.file_path.is_empty());
            let db_type = match from_member {
                Some(live) => live.db_type.clone(),
                None => state.db_type.clone(),
            };
            let exclusion = self.exclusion(&scope, project, &db_type, state.dbnum);
            let excluded = exclusion.is_some();
            let stored_path = state.file_path.replace('/', "\\").to_ascii_lowercase();
            let in_this_project =
                !state.file_path.is_empty() && stored_path.starts_with(&project_prefix);

            let anomaly = if let Some(candidates) = by_dbnum.get(&state.dbnum) {
                if candidates.len() > 1 {
                    Some(FileAnomaly::Duplicate {
                        paths: candidates
                            .iter()
                            .map(|c| c.path.display().to_string())
                            .collect(),
                    })
                } else {
                    let cand = &candidates[0];
                    check_file_against_state(
                        Some(&state.db_type)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.as_str()),
                        Some(&state.file_path)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.as_str()),
                        state.applied_sesno,
                        &cand.db_type,
                        &cand.path.display().to_string(),
                        cand.file_latest_sesno,
                    )
                }
            } else if in_this_project && !excluded {
                // 排除的库不参与扫描，「登记了却没扫到」对它不构成 Missing。
                Some(FileAnomaly::Missing {
                    path: state.file_path.clone(),
                })
            } else {
                None
            };
            let blocked = anomaly.as_ref().is_some_and(FileAnomaly::blocks);
            // 文件最新会话号与大小报此刻的，不报登记表里上次扫描看到的（[`reported_file_facts`]）。
            let scanned = by_dbnum
                .get(&state.dbnum)
                .filter(|candidates| candidates.len() == 1)
                .map(|candidates| (candidates[0].file_latest_sesno, candidates[0].file_size));
            let (file_latest_sesno, file_size) =
                reported_file_facts(live, scanned, (state.file_latest_sesno, state.file_size));
            let (file_name, file_path) = match from_member {
                Some(live) => (live.file_name.clone(), live.file_path.clone()),
                None => (state.file_name, state.file_path),
            };
            let (excluded_reason, excluded_detail) = match exclusion {
                Some(exclusion) => (Some(exclusion.reason), Some(exclusion.detail)),
                None => (None, None),
            };
            report.dbnums.push(DbnumStatus {
                dbnum: state.dbnum,
                db_type,
                file_name,
                file_path,
                file_size,
                file_latest_sesno,
                applied_sesno: state.applied_sesno,
                initialized: state.initialized,
                anomaly,
                blocked,
                excluded,
                excluded_reason,
                excluded_detail,
                not_in_project: false,
                model: None,
                write_state: None,
                room_alignment: None,
            });
        }

        // 扫到了、但从未登记过的库（从未解析）：水位 0，同样要有一行。
        for (dbnum, candidates) in &by_dbnum {
            if registered_dbnums.contains(dbnum) {
                continue;
            }
            let first = &candidates[0];
            let anomaly = (candidates.len() > 1).then(|| FileAnomaly::Duplicate {
                paths: candidates
                    .iter()
                    .map(|c| c.path.display().to_string())
                    .collect(),
            });
            let blocked = anomaly.as_ref().is_some_and(FileAnomaly::blocks);
            report.dbnums.push(DbnumStatus {
                dbnum: *dbnum,
                db_type: first.db_type.clone(),
                file_name: first.file_name.clone(),
                file_path: first.path.display().to_string(),
                file_size: first.file_size,
                file_latest_sesno: first.file_latest_sesno,
                applied_sesno: 0,
                initialized: false,
                anomaly,
                blocked,
                excluded: false,
                excluded_reason: None,
                excluded_detail: None,
                not_in_project: false,
                model: None,
                write_state: None,
                room_alignment: None,
            });
        }

        // MDB 声明了、既没登记过也没扫到的库。与预览那边同一个循环——少了这一段，
        // 队列面板只有「阻断」与「排除」两档，够不着的库要么整个不出现，要么被讲成
        // 「不在 MDB 声明的名单里」，而那正好是相反的意思。
        for dbnum in scope.declared_desi() {
            if registered_dbnums.contains(&dbnum) || by_dbnum.contains_key(&dbnum) {
                continue;
            }
            // 成员绑定里有它的文件、这一趟却没扫到，而且范围判定把它挡在外面：它是被监听 / 调试限定挡在扫描
            // 之外的，不是「项目目录里没有这个文件」。照引导形状给出身份与文件最新会话号，标成排除并说明原因
            // ——说成「够不着」就和引导形状讲反了。范围内却没扫到的仍按「够不着」报，那一档的含义不变。
            if let Some(live) = live_files.get(&dbnum)
                && let Some(exclusion) = self.exclusion(&scope, project, &live.db_type, dbnum)
            {
                report.dbnums.push(DbnumStatus {
                    dbnum,
                    db_type: live.db_type.clone(),
                    file_name: live.file_name.clone(),
                    file_path: live.file_path.clone(),
                    file_size: live.file_size,
                    file_latest_sesno: live.file_latest_sesno,
                    excluded: true,
                    excluded_reason: Some(exclusion.reason),
                    excluded_detail: Some(exclusion.detail),
                    ..Default::default()
                });
                continue;
            }
            report.dbnums.push(DbnumStatus {
                dbnum,
                db_type: "DESI".to_owned(),
                not_in_project: true,
                ..Default::default()
            });
        }

        // 一次批量读取两枚水位与实时根普查，逐行只消费统一判决（ADR-060 D9/M8）。
        let dbnums = report
            .dbnums
            .iter()
            .filter(|row| row.db_type.eq_ignore_ascii_case("DESI"))
            .map(|row| row.dbnum)
            .collect();
        match crate::data_interface::dbnum_consistency::observations_for_all(&SUL_DB, &dbnums).await
        {
            Ok(observations) => {
                for row in &mut report.dbnums {
                    if row.db_type.eq_ignore_ascii_case("DESI") {
                        if let Some(observation) = observations.get(&row.dbnum) {
                            row.applied_sesno = observation.applied_sesno;
                            row.initialized = observation.initialized;
                            row.model = Some(observation.verdict.columns());
                        }
                    }
                }
            }
            Err(error) => report.warnings.push(format!(
                "读不到库一致性判决（双水位读取失败），本次不报模型状态\
                 ——这是取数失败，不是 not_judged: {error:#}"
            )),
        }

        // durable 侧房间就绪承诺逐行贴上（ADR-073 D14）：库上那一格、此刻常驻这一代、以及
        // 「`e3d.room.lookup` 的第 2 层此刻成不成立」。最后那一句走 `query_service` 那一处判据，
        // 不在这里另写一遍——各写一遍就会出现面板说「对齐了」而同一个库的查询回 `not_computed`。
        let resident_room_generation = crate::query_service::resident_room_generation();
        for row in &mut report.dbnums {
            if !row.db_type.eq_ignore_ascii_case("DESI") {
                continue;
            }
            let (generation, stray_generations) = room_generations
                .get(&row.dbnum)
                .cloned()
                .unwrap_or_default();
            row.room_alignment = Some(RoomAlignmentColumns {
                current: crate::query_service::library_room_alignment_is_current(
                    generation.as_deref(),
                ),
                generation,
                resident_generation: resident_room_generation.clone(),
                stray_generations,
            });
        }

        // 写入标记一趟整表读回（计划 §4.5 白名单里的 `dbnum_write_state` 控制面读），逐行贴上
        // （ADR-072 D1，spec §4.7）。读不到只记 warning、整格留空——这一格缺失客户端本来就要认，
        // 不该因为它让整份状态报告失败。
        match crate::data_interface::write_state::load_all().await {
            Ok(states) => {
                let by_dbnum: HashMap<u32, WriteStateColumns> = states
                    .into_iter()
                    .map(|state| (state.dbnum, WriteStateColumns::from(state)))
                    .collect();
                for row in &mut report.dbnums {
                    row.write_state = by_dbnum.get(&row.dbnum).cloned();
                }
            }
            Err(error) => report.warnings.push(format!(
                "读不到写入标记（dbnum_write_state），本次 /dbnums 不报 write_state: {error:#}"
            )),
        }

        report.dbnums.sort_by_key(|d| d.dbnum);
        Ok(report)
    }

    /// 这个库进不进本期执行范围：**当前 MDB 声明的 DESI**，别的一概不进。
    ///
    /// 判据全在 [`in_scope_with`]，那里也记着为什么手写名单不再参与。
    ///
    /// **三处判定必须走同一个谓词**——扫描进不进候选、「登记了却没扫到」算不算
    /// 文件缺失、`GET /dbnums` 那行的 `excluded`。过去缺失判定漏了这一道，
    /// 于是范围一收窄，范围外每个登记过的库都变成一行假的「文件缺失·已阻断」。
    ///
    /// `pub(crate)`：自动 watcher 的启动重扫与文件事件也走它（`increment_manager`）。
    /// 两条触发路径喂的是同一个队列、同一个 worker，入队口径只能有一份。
    ///
    /// `project` 是这个库**所属的项目**（文件所在目录决定），不是配置里的主项目名：
    /// 判据要靠它分辨别的项目的运行态系统库（三个项目的 sys 库都是 dbnum 8191）。
    pub(crate) fn in_scope(
        &self,
        scope: &UpdateScope,
        project: &str,
        db_type: &str,
        dbnum: u32,
    ) -> bool {
        in_scope_with(&self.db_option, scope, project, db_type, dbnum)
    }

    /// 这个库为什么不进本期执行范围；进范围的回 `None`。
    ///
    /// 进不进仍只由 [`Self::in_scope`] 一个谓词定，这里只在它判了「不进」之后补上原因
    /// （[`exclusion_of`]）。`/dbnums` 的两种形态都从这里取 `excluded` 与原因（2026-11-11）：
    /// 带身份的那种在 [`Self::dbnum_statuses`] 里逐行取，引导形状在 handler 里对骨架的每个库取。
    pub fn exclusion(
        &self,
        scope: &UpdateScope,
        project: &str,
        db_type: &str,
        dbnum: u32,
    ) -> Option<Exclusion> {
        (!self.in_scope(scope, project, db_type, dbnum))
            .then(|| exclusion_of(scope, db_type, dbnum))
    }

    /// 当前 MDB 各元素库此刻的文件事实，按库号。
    ///
    /// 文件取进程里登记的成员绑定（`current_mdb_sources`），最新会话号读文件头
    /// （`model_source::latest_source_version_of_file`，按文件长度 + 修改时刻记忆，文件没动就不重读）
    /// ——节点模型状态用的是同一个函数，引导形状读的是同一份文件的同一个头，所以三处是同一个数。
    ///
    /// 只在 `scope` 就是配置的那个 MDB 时才答：别的 MDB 的成员绑定不在进程里，拿这一份去答就是张冠李戴。
    /// 读不到不是错：告警记一笔，这一趟那些行照旧报登记表里的观察值。
    pub(crate) async fn live_member_files(
        &self,
        scope: &UpdateScope,
        warnings: &mut Vec<String>,
    ) -> HashMap<u32, LiveMemberFile> {
        let configured = self.db_option.mdb_name.trim();
        if configured.is_empty()
            || scope.mdb() != aios_core::helper::to_e3d_name(configured).as_ref()
        {
            return HashMap::new();
        }
        let pins = match tokio::task::spawn_blocking(
            crate::fast_model::e3d_model_service::current_mdb_sources,
        )
        .await
        {
            Ok(Ok((pins, _))) => pins,
            Ok(Err(error)) => {
                warnings.push(format!(
                    "读不到当前 MDB 的成员文件清单，本次 file_latest_sesno 报的是登记表里上次扫描的观察值: {error:#}"
                ));
                return HashMap::new();
            }
            Err(error) => {
                warnings.push(format!(
                    "读取当前 MDB 的成员文件清单任务异常，本次 file_latest_sesno 报的是登记表里上次扫描的观察值: {error}"
                ));
                return HashMap::new();
            }
        };
        let handles = pins
            .into_iter()
            .filter(|pin| crate::data_interface::model_source::is_element_db(&pin.db_type))
            .filter_map(|pin| u32::try_from(pin.dbnum).ok().map(|dbnum| (dbnum, pin)))
            .map(|(dbnum, pin)| {
                crate::data_interface::increment_manager::remote_io(move || {
                    let version =
                        crate::data_interface::model_source::latest_source_version_of_file(
                            dbnum,
                            &pin.db_type,
                            &pin.file,
                        );
                    let file_size = if version.is_ok() {
                        std::fs::metadata(&pin.file)
                            .map(|metadata| metadata.len())
                            .unwrap_or_default()
                    } else {
                        0
                    };
                    (dbnum, pin, version, file_size)
                })
            })
            .collect::<Vec<_>>();
        let results = futures::future::join_all(handles).await;
        let mut files = HashMap::new();
        for (dbnum, pin, version, file_size) in results {
            match version {
                Ok(version) => {
                    files.insert(
                        dbnum,
                        LiveMemberFile {
                            db_type: pin.db_type.to_ascii_uppercase(),
                            file_name: pin
                                .file
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or_default()
                                .to_owned(),
                            file_path: pin.file.display().to_string(),
                            file_size,
                            file_latest_sesno: i32::try_from(version.sesno).unwrap_or(i32::MAX),
                        },
                    );
                }
                Err(error) => warnings.push(format!(
                    "dbnum={dbnum}: 读不到库文件的最新会话，file_latest_sesno 报的是登记表里上次扫描的观察值: {error:#}"
                )),
            }
        }
        files
    }

    /// 本期执行范围。
    ///
    /// **`None`（请求压根没带 mdb）才回落到配置**，那是旧客户端的兼容路径。
    /// `Some("")` 一律报错：带了这个字段却是空的，说明发起方自己也不知道当前是
    /// 哪个 MDB（界面还没连上库就发了请求），此时回落到服务端配置正好制造出这次
    /// 改动要消灭的东西——界面显示一个 MDB 的范围、服务端跑另一个，还不出声。
    pub async fn update_scope(&self, mdb: Option<&str>) -> anyhow::Result<UpdateScope> {
        let mdb = match mdb.map(str::trim) {
            Some("") => anyhow::bail!(
                "请求带了空的 mdb：发起方尚未确定当前 MDB。\
                 本期执行范围由 MDB 定，宁可这次不跑，也不能悄悄回落到服务端配置里的另一个 MDB"
            ),
            Some(mdb) => mdb,
            None => self.configured_mdb()?,
        };
        UpdateScope::resolve(mdb).await
    }

    /// 配置里的 MDB 名。空值要在这里就喊出来：让它落到 `resolve` 只会得到
    /// 「库里没有名为 / 的 MDB」这种查不出所以然的报错，而自动 watcher 也走这条路
    /// ——范围解不出来它一个库都不入队，届时没人猜得到问题出在一行没填的配置上。
    pub(crate) fn configured_mdb(&self) -> anyhow::Result<&str> {
        match self.db_option.mdb_name.trim() {
            "" => anyhow::bail!(
                "DbOption 里的 mdb_name 是空的，本期执行范围无从谈起。\
                 它决定哪些设计库参与更新（手动与自动两条路径都读它），请先填上"
            ),
            mdb => Ok(mdb),
        }
    }

    /// Build one complete manual/preview initialization manifest across every
    /// included project, then resolve DICT/CATA naked-dbnum ownership before
    /// any caller writes observations or enqueues rows.
    pub(crate) async fn scan_initialization_candidates(
        &self,
        requested_project: &str,
        scope: &UpdateScope,
        warnings: &mut Vec<String>,
    ) -> (
        IndexMap<u32, Vec<FileCandidate>>,
        Vec<ShadowedCandidate>,
        Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
    ) {
        // 候选项目 = MDB 闭包（ADR-078），不再是人手勾的 `included_projects`。
        let mut projects = crate::data_interface::project_paths::project_names(&self.db_option);
        if !projects
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(requested_project))
        {
            projects.insert(0, requested_project.to_string());
        }
        let project_scans =
            futures::future::join_all(projects.into_iter().map(|candidate_project| async move {
                let mut local_warnings = Vec::new();
                let mut local_blockers = Vec::new();
                let Some(candidate_dir) = resolve_project_root(&self.db_option, &candidate_project)
                else {
                    let message = format!(
                        "无法解析闭包项目目录（不在 MDB 闭包里或未定位）: {candidate_project}"
                    );
                    local_warnings.push(message.clone());
                    local_blockers.push(
                        crate::data_interface::initialization_phase::PhaseBlocker::new(
                            crate::data_interface::initialization_phase::DataPhase::Meta,
                            message,
                        )
                        .with_project(candidate_project),
                    );
                    return (local_warnings, local_blockers, IndexMap::new());
                };
                let check_dir = candidate_dir.clone();
                let dir_exists =
                    crate::data_interface::increment_manager::remote_io(move || check_dir.exists())
                        .await;
                if !dir_exists {
                    let message = format!("闭包项目目录不存在: {}", candidate_dir.display());
                    local_warnings.push(message.clone());
                    local_blockers.push(
                        crate::data_interface::initialization_phase::PhaseBlocker::new(
                            crate::data_interface::initialization_phase::DataPhase::Meta,
                            message,
                        )
                        .with_project(candidate_project),
                    );
                    return (local_warnings, local_blockers, IndexMap::new());
                }
                let mut ignored_out_of_scope = Vec::new();
                let mut project_duplicates = BTreeMap::new();
                let scanned = self
                    .scan_project_candidates(
                        &candidate_project,
                        &candidate_dir,
                        scope,
                        &mut local_warnings,
                        &mut ignored_out_of_scope,
                        &mut project_duplicates,
                    )
                    .await;
                (local_warnings, local_blockers, scanned)
            }))
            .await;

        let mut by_dbnum: IndexMap<u32, Vec<FileCandidate>> = IndexMap::new();
        let mut blockers = Vec::new();
        for (local_warnings, local_blockers, scanned) in project_scans {
            warnings.extend(local_warnings);
            blockers.extend(local_blockers);
            for (dbnum, candidates) in scanned {
                by_dbnum.entry(dbnum).or_default().extend(candidates);
            }
        }

        let mut shadowed = Vec::new();
        for (db_type, phase) in [
            (
                "DICT",
                crate::data_interface::initialization_phase::DataPhase::Meta,
            ),
            (
                "CATA",
                crate::data_interface::initialization_phase::DataPhase::Catalogue,
            ),
        ] {
            let candidates = by_dbnum
                .values()
                .flatten()
                .filter(|candidate| candidate.db_type.eq_ignore_ascii_case(db_type))
                .map(
                    |candidate| crate::data_interface::initialization_phase::CatalogueCandidate {
                        project: candidate.project.clone(),
                        dbnum: candidate.db_num,
                        path: candidate.path.clone(),
                    },
                )
                .collect::<Vec<_>>();
            let selection =
                crate::data_interface::initialization_phase::select_catalogue_candidates(
                    candidates,
                    &crate::data_interface::project_paths::project_names(&self.db_option),
                    &crate::options::catalogue_project_priority(),
                );
            let selection_blocked = !selection.blockers.is_empty();
            let winners = if selection_blocked {
                HashSet::new()
            } else {
                selection
                    .selected
                    .iter()
                    .map(|candidate| candidate.path.clone())
                    .collect::<HashSet<_>>()
            };
            for candidate in selection.shadowed {
                let selected_project = selection
                    .selected
                    .iter()
                    .find(|selected| selected.dbnum == candidate.dbnum)
                    .map(|selected| selected.project.clone())
                    .unwrap_or_default();
                shadowed.push(ShadowedCandidate {
                    project: candidate.project,
                    dbnum: candidate.dbnum,
                    file_path: candidate.path.display().to_string(),
                    selected_project,
                });
            }
            blockers.extend(
                selection
                    .blockers
                    .into_iter()
                    .map(|blocker| blocker.into_phase(phase)),
            );
            by_dbnum.retain(|_, candidates| {
                candidates.retain(|candidate| {
                    !candidate.db_type.eq_ignore_ascii_case(db_type)
                        || winners.contains(&candidate.path)
                });
                !candidates.is_empty()
            });
        }
        (by_dbnum, shadowed, blockers)
    }

    /// Pass 1: walk this project's ingestible DB directories and group candidate
    /// DB files by `dbnum`.
    ///
    /// 目录集合与深度取自 [`AiosDBManager::ingestible_dirs`]，与自动 watcher 同一份。
    /// 这里过去是 `WalkDir::new(project_dir)` 递归整个项目目录，于是手动执行能把
    /// 监听不到的子目录里的库排进同一个队列——正好制造出自动路径专门在防的 B4：
    /// 那份数据落了库、此后再也不会更新，看起来却一直很新鲜。
    ///
    /// `scope` 是第二道门，跟在类型白名单与 `manual_db_nums` 之后：前者管「这类
    /// 文件认不认」，它管「这个库在不在本期执行范围里」。
    ///
    /// `out_of_scope_cata`：范围外的 CATA 文件（永远不进执行范围，见 update_scope
    /// 决策 A），**不**成为预览/入队候选，但要交还给异步调用方做观察落库——
    /// 按需 CATA 闭包的定位器从 `dbnum_watermark` 读目录文件身份
    /// （`cata_closure::load_dbnum_files_from_watermark` 的契约）。全新库上手动
    /// 引导（SYS meta 第一遍）往往是唯一跑过的扫描，这里不交出观察记录，
    /// 按需 CATA 就永远解不出依赖（parsed=0），BRAN/HANG 的目录几何生成不出来。
    pub(crate) async fn scan_project_candidates(
        &self,
        project: &str,
        project_dir: &std::path::Path,
        scope: &UpdateScope,
        warnings: &mut Vec<String>,
        out_of_scope_cata: &mut Vec<FileCandidate>,
        duplicate_paths: &mut BTreeMap<u32, Vec<String>>,
    ) -> IndexMap<u32, Vec<FileCandidate>> {
        let mut by_dbnum: IndexMap<u32, Vec<FileCandidate>> = IndexMap::new();

        let dirs = self.ingestible_dirs(project_dir);
        if dirs.is_empty() {
            warnings.push(format!(
                "{} 下没有可摄入的库目录：监控目录里没有一个落在该项目下，本次没有候选文件。\
                 增量看门狗监控的就是这份目录，它空着的话自动更新同样不会发生",
                project_dir.display()
            ));
            return by_dbnum;
        }

        // 目录枚举挪到 blocking 池（跳过目录与非候选库文件名后再并发读头）。
        let (walk_warnings, candidate_entries) = match tokio::task::spawn_blocking(move || {
            let mut walk_warnings = Vec::new();
            let mut entries = Vec::new();
            for entry in dirs
                .iter()
                .flat_map(|dir| WalkDir::new(dir).max_depth(INGEST_MAX_DEPTH))
            {
                let dir_entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        walk_warnings.push(format!("遍历目录失败: {e}"));
                        continue;
                    }
                };
                let file_type = dir_entry.file_type();
                let path = dir_entry.path();
                if file_type.is_dir() || (file_type.is_symlink() && path.is_dir()) {
                    continue;
                }
                if !is_candidate_db_file(path) {
                    continue;
                }
                let Some(file_name) = path.file_name().and_then(|s| s.to_str()).map(str::to_owned)
                else {
                    continue;
                };
                entries.push((path.to_path_buf(), file_name));
            }
            (walk_warnings, entries)
        })
        .await
        {
            Ok(res) => res,
            Err(error) => {
                warnings.push(format!("目录枚举线程异常退出: {error}"));
                return by_dbnum;
            }
        };
        warnings.extend(walk_warnings);

        // 第一趟并发（remote_io）：metadata + 60 字节基础头；仅对范围内或 CATA 文件再读最新会话号。
        let header_handles = candidate_entries
            .into_iter()
            .map(|(path, file_name)| {
                crate::data_interface::increment_manager::remote_io(move || {
                    let probe = read_candidate_header_cached(&path);
                    (
                        path,
                        file_name,
                        probe.file_size,
                        probe.stamp,
                        probe.file_modified_at,
                        probe.info,
                        probe.warning,
                    )
                })
            })
            .collect::<Vec<_>>();
        let header_results = futures::future::join_all(header_handles).await;

        struct ScannedHeaderEntry {
            path: PathBuf,
            file_name: String,
            file_size: u64,
            stamp: Option<(u64, Option<std::time::SystemTime>)>,
            file_modified_at: Option<String>,
            db_type: String,
            db_no: u32,
            in_scope: bool,
        }

        let mut need_sesno = Vec::new();
        for (path, file_name, file_size, stamp, file_modified_at, info, warn) in header_results {
            if let Some(w) = warn {
                warnings.push(w);
                continue;
            }
            let Some(DbBasicInfo { db_type, db_no, .. }) = info else {
                continue;
            };
            let in_scope = self.in_scope(scope, project, &db_type, db_no);
            if !in_scope && !db_type.eq_ignore_ascii_case("CATA") {
                continue;
            }
            need_sesno.push(ScannedHeaderEntry {
                path,
                file_name,
                file_size,
                stamp,
                file_modified_at,
                db_type,
                db_no,
                in_scope,
            });
        }

        // 第二趟并发（remote_io）：只为入围库与范围外 CATA 读最新会话号。
        let sesno_handles = need_sesno
            .into_iter()
            .map(|entry| {
                crate::data_interface::increment_manager::remote_io(move || {
                    let sesno = read_candidate_sesno_cached(&entry.path, entry.stamp)
                        .map(|(sesno, _)| sesno);
                    (entry, sesno)
                })
            })
            .collect::<Vec<_>>();
        let sesno_results = futures::future::join_all(sesno_handles).await;

        for (entry, sesno_res) in sesno_results {
            if !entry.in_scope {
                // 范围外 CATA：先收齐全部候选，扫描完成后再复用 watcher 的同项目
                // duplicate_dbnums 权威判定。不能在这里首见取一，否则第二份同号
                // 文件会被静默抹掉，手动路径反而登记任意一份。
                match sesno_res {
                    Ok(sesno) => out_of_scope_cata.push(FileCandidate {
                        project: project.to_string(),
                        path: entry.path,
                        file_name: entry.file_name,
                        db_type: entry.db_type,
                        db_num: entry.db_no,
                        file_latest_sesno: sesno as i32,
                        file_size: entry.file_size,
                        file_modified_at: entry.file_modified_at,
                        frozen: None,
                        extract_parent: None,
                    }),
                    Err(error) => warnings.push(format!(
                        "跳过无法读取最新会话的目录库文件 {}: {error}",
                        entry.path.display()
                    )),
                }
                continue;
            }

            let file_latest_sesno = match sesno_res {
                Ok(sesno) => sesno as i32,
                Err(error) => {
                    warnings.push(format!(
                        "跳过无法读取最新会话的数据库文件 {}: {error}",
                        entry.path.display()
                    ));
                    continue;
                }
            };

            by_dbnum
                .entry(entry.db_no)
                .or_default()
                .push(FileCandidate {
                    project: project.to_string(),
                    path: entry.path,
                    file_name: entry.file_name,
                    db_type: entry.db_type,
                    db_num: entry.db_no,
                    file_latest_sesno,
                    file_size: entry.file_size,
                    file_modified_at: entry.file_modified_at,
                    frozen: None,
                    extract_parent: None,
                });
        }

        let (collapsed, collapsed_dups) =
            collapse_scanned_file_candidates(project, by_dbnum, out_of_scope_cata);
        by_dbnum = collapsed;
        *duplicate_paths = collapsed_dups;
        // 跨 scope 冲突也要进入既有的候选数量阻断：只在已有执行候选时补入范围外
        // CATA；纯范围外组仍只由 record_out_of_scope_cata 发 warning、零登记。
        for (&dbnum, paths) in duplicate_paths.iter() {
            let Some(candidates) = by_dbnum.get_mut(&dbnum) else {
                continue;
            };
            for cand in out_of_scope_cata.iter().filter(|cand| {
                cand.db_num == dbnum && paths.contains(&cand.path.display().to_string())
            }) {
                if !candidates.iter().any(|existing| existing.path == cand.path) {
                    candidates.push(cand.clone());
                }
            }
        }

        by_dbnum
    }

    /// 范围外 CATA 的观察落库（`scan_project_candidates` 的 `out_of_scope_cata`
    /// 出参）。先复用 watcher 的 [`duplicate_dbnums`] 权威判定；同号多文件整组
    /// 阻断且任何一份都不触及 observation，唯一候选才进入统一扫描裁决。
    ///
    /// `db` 是这次数据任务的库：旧 locator 的作废只作用于那个库的进程内缓存。
    pub(crate) async fn record_out_of_scope_cata(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        project: &str,
        files: &[FileCandidate],
        duplicate_paths: &BTreeMap<u32, Vec<String>>,
        warnings: &mut Vec<String>,
    ) {
        let mut reported = HashSet::new();
        for cand in files {
            if let Some(paths) = duplicate_paths.get(&cand.db_num) {
                if reported.insert(cand.db_num) {
                    if let Err(error) =
                        DbnumState::block_duplicate_file_identity(cand.db_num, project).await
                    {
                        warnings.push(format!(
                            "dbnum={}: 范围外 CATA 重复身份阻断落库失败: {error:#}",
                            cand.db_num
                        ));
                    }
                    crate::data_interface::cata_closure::invalidate_project_locator_on(db, project)
                        .await;
                    warnings.push(format!(
                        "dbnum={}: 范围外 CATA 同号多文件，整组阻断且未登记任何观察值: {}",
                        cand.db_num,
                        paths.join(", ")
                    ));
                }
                continue;
            }

            match self
                .scan_and_check_file(
                    project,
                    &cand.path,
                    &cand.file_name,
                    &cand.db_type,
                    cand.db_num,
                    cand.file_latest_sesno,
                )
                .await
                .gate
            {
                ScanGate::Proceed => {}
                ScanGate::Blocked => warnings.push(format!(
                    "dbnum={}: 范围外 CATA 身份异常，观察登记已阻断: {}",
                    cand.db_num,
                    cand.path.display()
                )),
                ScanGate::Reinit => warnings.push(format!(
                    "dbnum={}: 范围外 CATA 已裁决为回退重建，未从手动旁路执行: {}",
                    cand.db_num,
                    cand.path.display()
                )),
            }
        }
    }

    /// Pass 2: build a preview for a single (unique) candidate file.
    ///
    /// Returns `None` when the `dbnum` is fully up to date with no anomaly.
    /// Non-fatal issues (e.g. 无法解析交付单元) append to `warnings`.
    pub(crate) async fn preview_one_dbnum(
        &self,
        project: &str,
        cand: &FileCandidate,
        warnings: &mut Vec<String>,
    ) -> anyhow::Result<Option<DbnumPreview>> {
        // 裁决在落库之前，且落库口径由裁决决定（`DbnumState::record_observation`）。
        // 这里过去无条件 `record_scan`，而它按 dbnum 覆盖 `db_type` / `file_path`
        // ——正是判据本身。于是点一次预览就把 `TypeChanged` 的证据抹掉了，连自动
        // 路径下一轮也再检不出同一个异常。
        let obs = FileObservation {
            dbnum: cand.db_num,
            project: project.to_string(),
            db_type: cand.db_type.clone(),
            file_name: cand.file_name.clone(),
            file_path: cand.path.display().to_string(),
            file_size: cand.file_size,
            file_latest_sesno: cand.file_latest_sesno,
            file_modified_at: cand.file_modified_at.clone(),
        };
        let verdict = DbnumState::classify_scan(&obs).await?;
        let applied = verdict.applied_sesno();
        // 预览唯一的写操作，且永不推进 applied_sesno。
        if let Err(e) = DbnumState::record_observation(&obs, &verdict).await {
            return Err(anyhow::anyhow!("记录扫描观察失败: {e}"));
        }

        // 回退不再阻断（ADR-021）：预览与执行体同一份路由——回退行显示为「将
        // 整库重建」（initialization_required = true），anomaly 照带（判据两端与
        // 保存时刻是运维分辨「重建」与「普通新库」的证据）。其余阻断类异常照旧
        // blocked。
        let reinit = verdict
            .anomaly
            .as_ref()
            .is_some_and(FileAnomaly::requires_reinit);
        let blocked = verdict.blocked() && !reinit;
        // 数据支撑（ADR-021）：只在「真有增量窗口要跑」时才付这一次存在性查询，
        // 判定口径与执行体完全一致（见 `execute_one_dbnum`），预览说增量、执行做
        // 基线的错位在这里堵死。
        let has_any_data =
            if applied > 0 && cand.file_latest_sesno >= applied && verdict.anomaly.is_none() {
                dbnum_has_any_pe_row(cand.db_num).await?
            } else {
                true
            };
        let confirmed_empty_baseline_sesno = verdict.confirmed_empty_baseline_sesno();

        let mut preview = DbnumPreview {
            dbnum: cand.db_num,
            db_type: cand.db_type.clone(),
            file_name: cand.file_name.clone(),
            file_path: cand.path.display().to_string(),
            applied_sesno: applied,
            file_latest_sesno: cand.file_latest_sesno,
            anomaly: verdict.anomaly,
            blocked,
            initialization_required: reinit
                || needs_initial_load(
                    applied,
                    cand.file_latest_sesno,
                    has_any_data,
                    confirmed_empty_baseline_sesno,
                ),
            ..Default::default()
        };

        if !blocked && !preview.initialization_required && cand.file_latest_sesno > applied {
            match SesnoRangeResolver::new()
                .resolve(
                    &cand.path,
                    project,
                    cand.db_num,
                    cand.file_latest_sesno,
                    false,
                    &cand.db_type,
                    // 预览必须显示整段待应用窗口：执行侧的会话预算是策略，不是事实。
                    None,
                )
                .await?
            {
                Some(plan) => {
                    // ADR-020 第 2 项：两个时间都是「那个会话在 E3D 里被写入的时刻」。
                    // 文件最新会话的时间在解析头里现成就有（零额外 IO）；已应用会话的
                    // 时间读一页会话页。
                    preview.file_latest_sesno_time = plan.basic_info.latest_session.rfc3339();
                    preview.applied_sesno_time = session_time_rfc3339(project, &cand.path, applied);
                    // plant-ui ADR-0019 Q3：确认页的保存窗口取窗口自身两端，左端是
                    // 第一条待应用保存——取 `plan.range` 的左端而不是 `applied + 1`，
                    // 解析器定下的窗口才是执行真正会走的那个。同样读一页会话页。
                    preview.first_pending_sesno_time =
                        session_time_rfc3339(project, &cand.path, *plan.range.start());
                    let pending_range = plan.range;
                    let collected =
                        IncrementPipeline::collect_window(&cand.path, pending_range.clone())?;
                    warnings.extend(collected.warnings.iter().cloned());
                    let range_eles = &collected.range_eles;
                    let details =
                        fill_change_summary(&mut preview, range_eles, &collected.session_sesnos);
                    // Delivery units are a model-delivery concept: only DESI dbs
                    // generate models (spec §数据库类型 — CATA/SYST/… 参与数据更新
                    // 但不触发模型生成), so only DESI gets a rollup.
                    if cand.db_type == "DESI" && !details.is_empty() {
                        // 预览与执行同一份规划器（单一事实源）：交付单元、位姿目标与 rollup 都取
                        // 窗口规划器的产物。legacy「预览自己复刻 PE 分区序列」那条路随 S4 / Q5
                        // 退役（2026-09-08）——数据面只有 e3d-io 一条读路由，没有可选的东西。
                        let base_sesno = pending_range.start().saturating_sub(1) as u32;
                        // MERGE CHANGES（INC-T04）：左端可能是被并掉、链上不再留存的会话。这样的库
                        // 执行时会判整库重建（`merged_watermark_wipe_reason`，审核 N1），不走增量窗口。
                        // 预览不落库，照旧滑到最近的留存会话给一份近似的变化清单，并把这件事说出来。
                        let chain =
                            crate::data_interface::db_file_header::session_chain(&cand.path);
                        match &chain {
                            Ok(chain) => {
                                let sesnos: Vec<u32> =
                                    chain.iter().map(|stamp| stamp.sesno).collect();
                                if let Some(reason) = merged_watermark_wipe_reason(
                                    &sesnos,
                                    i64::from(applied),
                                    None,
                                    i64::from(cand.file_latest_sesno),
                                ) {
                                    warnings.push(format!(
                                        "dbnum={}: {reason}，执行时会整库清空重建；\
                                         下面的变化清单从最近的留存会话算起，仅供参考",
                                        cand.db_num
                                    ));
                                }
                            }
                            Err(error) => warnings.push(format!(
                                "dbnum={}: 读会话链失败，预览按原左端开窗: {error:#}",
                                cand.db_num
                            )),
                        }
                        let base_sesno = chain
                            .ok()
                            .and_then(|chain| {
                                crate::data_interface::e3d_collector::retained_sesno_at_or_before(
                                    &chain, base_sesno,
                                )
                            })
                            .unwrap_or(base_sesno);
                        let target_sesno = *pending_range.end() as u32;
                        let model_plan = crate::data_interface::window_root_plan::
                            build_effective_model_update_plan(
                                cand.db_num,
                                &cand.db_type,
                                base_sesno,
                                target_sesno,
                                range_eles,
                            )
                            .await?;
                        let transform_refnos = model_plan
                            .work_items
                            .iter()
                            .filter(|item| item.action == ModelWorkAction::Transform)
                            .filter_map(|item| item.target_refno.parse::<RefU64>().ok())
                            .map(RefnoEnum::from)
                            .collect::<HashSet<_>>();
                        preview.units = model_plan.units;
                        preview.transform_targets =
                            build_transform_target_summaries(&transform_refnos).await;
                        let (zones, sites) =
                            resolve_report_rollups(range_eles, &details, &preview.units).await?;
                        preview.zones = zones;
                        preview.sites = sites;
                        warnings.extend(model_plan.warnings);
                        // 交付删除记录只计数（plan 2026-09-22 T4）：与执行体同一条渲染路；
                        // 数不出来不拖垮预览主体，落 warning、格子留 0。
                        match IncrementPipeline::count_datacenter_delete_records(
                            range_eles,
                            &cand.db_type,
                            cand.db_num,
                        )
                        .await
                        {
                            Ok(rows) => preview.datacenter_delete_rows = rows,
                            Err(error) => warnings.push(format!(
                                "统计 dbnum={} 交付删除记录失败（不影响预览主体）: {error:#}",
                                cand.db_num
                            )),
                        }
                    }
                }
                None => {}
            }
        }

        if preview.sessions.is_empty()
            && preview.anomaly.is_none()
            && !preview.initialization_required
        {
            return Ok(None);
        }
        if cand.db_type.eq_ignore_ascii_case("DESI") {
            match crate::data_interface::dbnum_consistency::verdict_for(&SUL_DB, cand.db_num).await
            {
                Ok(verdict) => {
                    preview.model_verdict = Some(verdict.as_str().to_owned());
                    preview.model_caught_up_at = verdict.caught_up_at().map(str::to_owned);
                }
                Err(error) => warnings.push(format!(
                    "读取 dbnum={} 预览双水位判决失败（不影响预览主体）: {error:#}",
                    cand.db_num
                )),
            }
        }
        Ok(Some(preview))
    }

    /// 手动触发 = 扫描 + 入队（ADR-011 §2/§6/§12；rollout 第九节第 6/7 条）。
    ///
    /// 旧的 `execute_manual_update`（扫描 → 逐库应用 → 单元生成 → 房间）随合流
    /// 拆成两半：这里只做「发现」，执行由数据批次 worker 从队列里取走
    /// （[`crate::data_interface::batch_worker`]，与自动路径同一个消费者、同一份
    /// 冻结语义）。手动触发不插队：对已在队里的库只是并入会话（ADR-011 §6），
    /// 它剩下的唯一新意义是「别等下一个 30s 轮询，现在就扫一遍」。
    ///
    /// `selected_dbnums`（ADR-020 第 3 项）是**范围内的子集选择**：`None` = 全范围，
    /// 行为与没有这个参数时完全一致；`Some` 时未勾选的常规库不入队、水位不动
    /// （回执 `unselected`），不在当前 MDB 声明名单里的请求直接拒（回执 `warnings`，
    /// 不给绕过 ADR-0013 统一范围门的第二条路）。SYS meta（SYST/DICT/COMM/MISC/GLB/GLOB）
    /// 不是可勾选对象，永远随批——S2-H「会一并处理」段。
    ///
    /// Never returns `Err`: precondition and per-dbnum problems land in the
    /// receipt so the frontend has one shape to render.
    pub async fn enqueue_manual_update(
        &self,
        project: &str,
        mdb: Option<&str>,
        selected_dbnums: Option<&[u32]>,
    ) -> ManualEnqueueReceipt {
        self.enqueue_manual_update_with(
            project,
            mdb,
            selected_dbnums,
            ManualEnqueueOptions::default(),
        )
        .await
    }

    /// [`Self::enqueue_manual_update`] 带选项的形态。`reinitialize`（人工重新解析，
    /// 2026-09-10 重新计算契约 C2 / C3）只许与显式 `selected_dbnums` 同用：名单里的每个库按
    /// 首次导入形状（`intent = Reinitialize`、`applied = 0`、窗口 `1..=file_latest`）入队并带
    /// `reinit_requested = true`；「文件没有新保存」不再早退——人要清库，追平与否无关。
    /// 身份歧义异常照旧阻断（ADR-021 §5 不因人要求放宽）；清库仍只在 worker 冻结点做。
    pub async fn enqueue_manual_update_with(
        &self,
        project: &str,
        mdb: Option<&str>,
        selected_dbnums: Option<&[u32]>,
        options: ManualEnqueueOptions,
    ) -> ManualEnqueueReceipt {
        self.enqueue_from_scan(project, mdb, selected_dbnums, options, EnqueueSource::Manual)
            .await
    }

    /// 节点生成缺数据、人确认后带出所属库（Spec 041，`POST /api/v1/node/data-ingest`）。与人工执行同一份扫描与
    /// 入队，只点名这一个库，前置库按子集规则一起带出；来源不同的几处见 [`EnqueueSource`]。调用方只在只读检查
    /// 走到 `would_enqueue` 时才来，也不做人工执行之后那几件事（模型补算重排、目录与生成器对账）。
    pub async fn enqueue_node_generation_ingest(
        &self,
        project: &str,
        mdb: &str,
        dbnum: u32,
        origin: crate::data_interface::batch_scheduler::NodeOrigin,
    ) -> NodeEnqueueOutcome {
        let mut ledger = NodeEnqueueLedger::new(dbnum).with_origin(origin);
        let receipt = self
            .enqueue_from_scan(
                project,
                Some(mdb),
                Some(std::slice::from_ref(&dbnum)),
                ManualEnqueueOptions::default(),
                EnqueueSource::Node(&mut ledger),
            )
            .await;
        ledger.into_outcome(&receipt)
    }

    /// 扫描工程目录、逐库裁决、在活动闸里开 epoch 入队。人工执行与节点来源共用，差别只在 `source` 分叉的几处。
    pub(crate) async fn enqueue_from_scan(
        &self,
        project: &str,
        mdb: Option<&str>,
        selected_dbnums: Option<&[u32]>,
        options: ManualEnqueueOptions,
        mut source: EnqueueSource<'_>,
    ) -> ManualEnqueueReceipt {
        use crate::data_interface::batch_queue::{BatchIntent, Enqueued};
        use crate::data_interface::batch_scheduler::{
            BatchScheduler, BlockedDbnum, DiscoveredBatch,
        };
        use crate::data_interface::task_registry::TaskRegistry;

        let mut receipt = ManualEnqueueReceipt {
            project: project.to_string(),
            namespace: self.db_option.surreal_ns.clone(),
            ..Default::default()
        };
        // 调试限定要在回执里现身（D7 护栏三）。只有 `println!` 而调用方回执里看不见
        // 的报告，视同没有报告——issue #10 死在的正是这一条。放在最前面，任何一条
        // 早退分支都带得走它。
        receipt.warnings.extend(debug_scope::mode_notice());
        // 监听限定同理，而且更要紧：它可以是配置里躺了一个月的名单，人手上没有
        // 「我刚敲了什么参数」这条线索可循。
        receipt.warnings.extend(watch_scope::mode_notice());
        // 模型类型限定同理：执行回执说「已入队」时，名单外类型的生成根其实只会入队
        // 不生成，这一句必须跟着回执走到前端。
        receipt.warnings.extend(model_type_scope::mode_notice());
        // 人工重新解析必须点名：全范围清库重建没有人会真的想要，而且回执上也说不清
        // 是哪些库被清了。名单缺席就整次拒，一个库都不排。
        if options.reinitialize && selected_dbnums.is_none() {
            receipt.warnings.push(
                "重新解析必须显式给出 dbnums 名单（整库清空重建不接受全范围），未入队任何批次"
                    .to_owned(),
            );
            return receipt;
        }
        let Some(project_dir) = resolve_project_root(&self.db_option, project) else {
            let warning = format!("无法解析项目目录: {project}");
            source.refuse_all(IngestReason::NoCandidateFile, &warning);
            receipt.warnings.push(warning);
            return receipt;
        };
        if !project_dir.exists() {
            let warning = format!("项目目录不存在: {}", project_dir.display());
            source.refuse_all(IngestReason::NoCandidateFile, &warning);
            receipt.warnings.push(warning);
            return receipt;
        }

        // 范围解不出来就一个库都不入队。这里宁可空手回执带一条告警，也不能退回
        // 「扫全项目」——那等于人点一次更新就把 287 个库全排进队。
        let scope = match self.update_scope(mdb).await {
            Ok(scope) => scope,
            Err(error) => {
                source.refuse_all(IngestReason::ScopeUnresolved, format!("{error:#}"));
                receipt
                    .warnings
                    .push(format!("无法确定本期执行范围，未入队任何批次: {error:#}"));
                return receipt;
            }
        };
        receipt.warnings.extend(scope.warning().map(str::to_owned));
        // 回执报出真正用了哪个 MDB：预览与执行是两次独立解析，中间 MDB 可能被改过，
        // 不报的话人只能假定它跟预览那次一样。
        receipt.mdb = scope.mdb().to_owned();

        let (by_dbnum, shadowed, manifest_blockers) = self
            .scan_initialization_candidates(project, &scope, &mut receipt.warnings)
            .await;
        receipt.shadowed = shadowed;
        receipt.warnings.extend(
            manifest_blockers
                .iter()
                .map(|blocker| format!("{} 阶段阻断: {}", blocker.phase.as_str(), blocker.message)),
        );
        for blocker in &manifest_blockers {
            source.refuse_all(
                IngestReason::PrerequisiteBlocked,
                format!("{} 阶段阻断: {}", blocker.phase.as_str(), blocker.message),
            );
        }
        receipt.scanned = by_dbnum.len();
        let block_file_identity_conflicts = crate::options::block_file_identity_conflicts();

        // ADR-020 第 3 项：子集选择先过统一范围门。范围外的请求当场拒（警告 +
        // 不入队），范围内但项目目录里没有文件的请求也要说出来——静默吞掉的话，
        // 人对着预览勾了库、回执里却什么都没有，没人猜得到差在哪。
        let selection: Option<std::collections::BTreeSet<u32>> =
            selected_dbnums.map(|dbnums| dbnums.iter().copied().collect());
        if let Some(selection) = &selection {
            for &dbnum in selection {
                if !scope.admits("DESI", dbnum) {
                    source.refuse(
                        dbnum,
                        IngestReason::OutOfScope,
                        exclusion_of(&scope, "DESI", dbnum).detail,
                    );
                    receipt.warnings.push(format!(
                        "dbnum={dbnum}: 不在当前 MDB 声明的执行范围内，已拒绝\
                         （ADR-020：勾选是范围内的子集选择，不是第二条范围门）"
                    ));
                } else if !by_dbnum.contains_key(&dbnum) {
                    // 扫描只收进范围的文件：被监听 / 调试限定划掉的库也落到这里，那不是「没有文件」。
                    match self.exclusion(&scope, project, "DESI", dbnum) {
                        Some(exclusion) => {
                            source.refuse(dbnum, IngestReason::OutOfScope, exclusion.detail)
                        }
                        None => source.refuse(dbnum, IngestReason::NoCandidateFile, ""),
                    }
                    receipt.warnings.push(format!(
                        "dbnum={dbnum}: 在执行范围内，但本次扫描没有找到它的候选文件，\
                         没有可入队的批次"
                    ));
                }
            }
        }

        let scheduler = BatchScheduler::global();
        let registry = TaskRegistry::global();
        let coordinator =
            crate::data_interface::initialization_phase::InitializationCoordinator::global();
        // epoch **不在这里开**。下面这一圈逐库裁决要读水位、落观察（`.await`），几百毫秒到
        // 几秒；此前 `begin_discovery()` 开在圈前、行边裁决边入队、圈后才 `install_manifest`，
        // 启动重扫（increment_manager，在活动闸内一口气开新 epoch + 装清单）只要插在中间，
        // 这里已经排出去的行就全盖着过期章，随后的 `install_manifest` 又因 epoch 对不上被
        // 协调器整轮拒收——14 条行从此 blocked_by_phase，等 300 s 周期重扫（2026-09-14
        // ams7997 实测）。现在圈里只裁决、只收集，开 epoch / 装清单 / 入队三件事挪到圈后
        // 同一把活动闸里一口气做完，与 increment_manager 同一形状。
        let mut to_enqueue: Vec<DiscoveredBatch> = Vec::new();
        // 「仅记录并跳过」的库要从阶段总数里摘掉——watcher 路径靠 `manifest_totals.retain`
        // 做同一件事（increment_manager），这里不摘的话 /health 的阶段 total 会为一个
        // 永远不会来的批次虚高一格。同号多文件在收集时按 `len() == 1` 过滤，身份异常
        // 要到逐库裁决时才知道，先记进这个集合、收集总数时再排除。
        let mut manifest_lenient_excluded: std::collections::BTreeSet<u32> =
            std::collections::BTreeSet::new();
        let mut manifest_phases = Vec::new();
        let mut phase_blockers = manifest_blockers;

        let mut dbnums: Vec<u32> = by_dbnum.keys().copied().collect();
        dbnums.sort_unstable();
        for dbnum in dbnums {
            let candidates = &by_dbnum[&dbnum];
            // ADR-020：未勾选的库不扫描、不入队、水位不动——连观察落库与同号多文件
            // 阻断都不做（那些是「参与本次执行」才有的动作，预览里已经报过一轮）。
            if !subset_selects(selection.as_ref(), &candidates[0].db_type, dbnum) {
                receipt.unselected.push(dbnum);
                continue;
            }
            // 阻断与排除的库压根不入队（ADR-011 结果段）：同号多文件先挡。
            //
            // 必须先于下面的观察落库（2026-07-26 审计 B3）：`Duplicate` 是扫描器
            // 聚合出来的，单条观察判不出它，而落库会按 dbnum 覆盖文件身份——先落库
            // 就等于在两个候选之间随便挑一个当登记基准。
            if candidates.len() > 1 {
                let reason = FileAnomaly::Duplicate {
                    paths: candidates
                        .iter()
                        .map(|c| c.path.display().to_string())
                        .collect(),
                }
                .block_reason()
                .expect("同号多文件是阻断类异常");
                if block_file_identity_conflicts {
                    source.refuse(dbnum, IngestReason::DuplicateFiles, &reason);
                    receipt.blocked.push(BlockedDbnum { dbnum, reason });
                    phase_blockers.push(
                        crate::data_interface::initialization_phase::PhaseBlocker::new(
                            crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                &candidates[0].db_type,
                            ),
                            format!("dbnum={dbnum} 同号多文件"),
                        )
                        .with_dbnum(dbnum)
                        .with_project(candidates[0].project.clone()),
                    );
                } else {
                    receipt.warnings.push(format!(
                        "dbnum={dbnum}: {reason}；当前配置为仅记录并跳过，不阻断其余库初始化"
                    ));
                    source.skip(dbnum, IngestReason::DuplicateFiles, reason);
                }
                continue;
            }
            let cand = &candidates[0];

            // 阻断裁决与自动路径、预览同源。这里过去只挡回退，于是「同号文件被换成
            // 另一类型的库」照常入队：8000 登记为 DESI、现场换成 SYST，而
            // `UpdateScope::admits` 对 SYS meta 无条件放行，worker 就会拿 DESI 的水位
            // 去跑另一个库的会话，把 8000 的 applied_sesno 推到别人的会话号上。
            let obs = FileObservation {
                dbnum,
                project: cand.project.clone(),
                db_type: cand.db_type.clone(),
                file_name: cand.file_name.clone(),
                file_path: cand.path.display().to_string(),
                file_size: cand.file_size,
                file_latest_sesno: cand.file_latest_sesno,
                file_modified_at: cand.file_modified_at.clone(),
            };
            let verdict = match DbnumState::classify_scan(&obs).await {
                Ok(verdict) => verdict,
                Err(error) => {
                    receipt
                        .warnings
                        .push(format!("dbnum={dbnum}: 读取水位失败，本次跳过: {error:#}"));
                    source.refuse(
                        dbnum,
                        IngestReason::WatermarkUnreadable,
                        format!("读取水位失败: {error:#}"),
                    );
                    phase_blockers.push(
                        crate::data_interface::initialization_phase::PhaseBlocker::new(
                            crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                &cand.db_type,
                            ),
                            format!("dbnum={dbnum} 读取水位失败: {error:#}"),
                        )
                        .with_dbnum(dbnum)
                        .with_project(cand.project.clone()),
                    );
                    continue;
                }
            };
            // `merged_sesnos` 的基线在 record_observation 覆盖它之前冻结，随队列行
            // 传给 worker（spec §确认与合并）。执行侧到冻结点再读观察值时，这里的
            // 落库早已把 file_latest_sesno 推到窗口右端，并入名单就恒空了。
            let previous_observed_sesno = verdict.previous_file_latest_sesno();
            if let Err(error) = DbnumState::record_observation(&obs, &verdict).await {
                receipt
                    .warnings
                    .push(format!("dbnum={dbnum}: 记录扫描观察失败: {error:#}"));
                source.refuse(
                    dbnum,
                    IngestReason::WatermarkUnreadable,
                    format!("记录扫描观察失败: {error:#}"),
                );
                phase_blockers.push(
                    crate::data_interface::initialization_phase::PhaseBlocker::new(
                        crate::data_interface::initialization_phase::DataPhase::of_db_type(
                            &cand.db_type,
                        ),
                        format!("dbnum={dbnum} 记录扫描观察失败: {error:#}"),
                    )
                    .with_dbnum(dbnum)
                    .with_project(cand.project.clone()),
                );
                continue;
            }
            let mut applied = verdict.applied_sesno();
            let mut intent = BatchIntent::ApplyWindow;
            // 人工重新解析（契约 C2 / C3）：只对名单里的库、只在没有异常时改写意图——
            // 有异常的走下面那段既有裁决（回退本来就转重建；身份歧义照旧阻断，人要求也不放宽）。
            // 清库仍归 worker 冻结点，这里同样**不删任何数据**。
            let reinit_requested =
                options.reinitialize && selection.as_ref().is_some_and(|s| s.contains(&dbnum));
            if reinit_requested && verdict.block_reason().is_none() {
                receipt.warnings.push(format!(
                    "dbnum={dbnum}: 人工重新解析，已按整库重建入队：worker 执行时将清空该库数据并按首次导入重新解析当前文件"
                ));
                applied = 0;
                intent = BatchIntent::Reinitialize;
            }
            if let Some(reason) = verdict.block_reason() {
                // 回退默认整库重建（ADR-021）：不阻断，按首次导入形状（applied=0，
                // 窗口 1..file_latest）入队；清库归 worker 执行体（冻结点复核仍判
                // 回退才动手），这里**不删任何数据**——入队与执行之间隔着队列暂停
                // 与 startup_autorun 挂起，破坏性动作必须留在那道闸门之内。
                // 其余异常照旧阻断（身份歧义不许机器替人挑文件）。
                if !verdict
                    .anomaly
                    .as_ref()
                    .is_some_and(FileAnomaly::requires_reinit)
                {
                    if block_file_identity_conflicts {
                        source.refuse(dbnum, IngestReason::FileIdentityBlocked, &reason);
                        receipt.blocked.push(BlockedDbnum { dbnum, reason });
                        phase_blockers.push(
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                    &cand.db_type,
                                ),
                                format!("dbnum={dbnum} 身份异常阻断"),
                            )
                            .with_dbnum(dbnum)
                            .with_project(cand.project.clone()),
                        );
                    } else {
                        receipt.warnings.push(format!(
                            "dbnum={dbnum}: {reason}；当前配置为仅记录并跳过，不阻断其余库初始化"
                        ));
                        manifest_lenient_excluded.insert(dbnum);
                        source.skip(dbnum, IngestReason::FileIdentityBlocked, reason);
                    }
                    continue;
                }
                if !source.is_manual() {
                    source.refuse(
                        dbnum,
                        IngestReason::FileRolledBack,
                        format!(
                            "文件最新会话 {} < 库内数据版本 {applied}",
                            cand.file_latest_sesno
                        ),
                    );
                    continue;
                }
                receipt.warnings.push(format!(
                    "dbnum={dbnum}: 检测到文件回退（file_latest_sesno={} < applied_sesno={applied}），\
                     已按整库重建入队：worker 执行时将清空该库数据并按首次导入重新解析当前文件",
                    cand.file_latest_sesno
                ));
                applied = 0;
                intent = BatchIntent::Reinitialize;
            }
            if intent == BatchIntent::ApplyWindow && cand.file_latest_sesno == applied {
                if applied == 0 {
                    receipt.up_to_date += 1;
                    source.skip(dbnum, IngestReason::UpToDateRowsMissing, "文件与库内数据版本都是 0");
                    continue;
                }
                match dbnum_has_any_pe_row(dbnum).await {
                    Ok(has_any_data)
                        if has_data_backing(
                            applied,
                            has_any_data,
                            verdict.confirmed_empty_baseline_sesno(),
                        ) =>
                    {
                        receipt.up_to_date += 1;
                        // 人工执行是显式的重试指令，「已是最新」也不例外（2026-11-12）：模型侧停下来的库
                        // 数据多半正是追平的，此前在这里早退、清不到账，人点了执行它照样不动。清的只是重试资格
                        // （失败账、整库重排的次数、失败根的退避），见 `release_model_retry`；模型补算的重排在
                        // 入队之后由调用方做。没有这种账的库回 `None`，回执照旧。
                        if source.is_manual() {
                            receipt
                                .model_retry_released
                                .extend(release_model_retry(dbnum));
                        }
                        source.skip(
                            dbnum,
                            IngestReason::UpToDateRowsMissing,
                            format!("数据版本 {applied}"),
                        );
                        continue;
                    }
                    Ok(_) => {
                        receipt.warnings.push(format!(
                            "dbnum={dbnum}: 应用水位已追平文件但没有数据支撑，已按首次导入入队"
                        ));
                        applied = 0;
                    }
                    Err(error) => {
                        receipt.warnings.push(format!(
                            "dbnum={dbnum}: 读取数据支撑失败，本次未入队: {error:#}"
                        ));
                        source.refuse(
                            dbnum,
                            IngestReason::WatermarkUnreadable,
                            format!("读取数据支撑失败: {error:#}"),
                        );
                        continue;
                    }
                }
            }
            if source.skips_parked(dbnum, cand.file_latest_sesno) {
                continue;
            }
            // 从未解析（applied=0）与增量窗口在这里不分家：worker 执行体里的
            // `needs_initial_load` 会把基线接管过去，两条路径同口径。
            let (first_pending_sesno_time, file_latest_sesno_time) = window_times_rfc3339(
                &cand.project,
                &cand.path,
                if intent == BatchIntent::Reinitialize && cand.file_latest_sesno == 0 {
                    0
                } else {
                    applied + 1
                },
                cand.file_latest_sesno,
            );
            // 人工执行是显式的重试指令：清掉该库的连败账（batch_worker 的
            // `BatchFailureLedger`），连败到上限被 park 的库立即恢复重试资格——
            // 否则回执说「已入队」，跑完失败后重扫又把它按回 park，人只会看到
            // 「我点了执行它还是不动」。
            if source.is_manual() {
                crate::data_interface::batch_worker::reset_batch_failure(dbnum);
            }
            to_enqueue.push(DiscoveredBatch {
                project: cand.project.clone(),
                dbnum,
                db_type: cand.db_type.clone(),
                phase: crate::data_interface::initialization_phase::DataPhase::of_db_type(
                    &cand.db_type,
                ),
                // 圈后开了 epoch 再盖章。
                epoch_id: 0,
                intent,
                model_start_sesno: (intent
                    == crate::data_interface::batch_queue::BatchIntent::Reinitialize)
                    .then_some(0),
                path: cand.path.clone(),
                file_name: cand.file_name.clone(),
                applied_sesno: applied,
                file_latest_sesno: cand.file_latest_sesno,
                reinit_requested,
                previous_observed_sesno,
                first_pending_sesno_time,
                file_latest_sesno_time,
                regen_roots: Vec::new(),
                catalogue_stamps: std::collections::BTreeMap::new(),
            });
            manifest_phases.push(
                crate::data_interface::initialization_phase::DataPhase::of_db_type(&cand.db_type),
            );
        }
        if source.enqueues_nothing(&to_enqueue) {
            return receipt;
        }
        let manifest_totals = by_dbnum
            .iter()
            .filter(|(dbnum, candidates)| {
                (block_file_identity_conflicts || candidates.len() == 1)
                    && !manifest_lenient_excluded.contains(dbnum)
            })
            .flat_map(|(_, candidates)| candidates)
            .map(|candidate| {
                crate::data_interface::initialization_phase::DataPhase::of_db_type(
                    &candidate.db_type,
                )
            })
            .collect::<Vec<_>>();
        let shadowed = receipt
            .shadowed
            .iter()
            .map(|item| {
                format!(
                    "{}:{}:{}->{}",
                    item.dbnum, item.project, item.file_path, item.selected_project
                )
            })
            .collect::<Vec<_>>();
        {
            // 开 epoch → 装清单 → 入队 → 收养，一把活动闸、没有 `.await`：与启动 / 周期重扫
            // 互斥，两边谁也插不进对方中间；先装清单再入队与 increment_manager 同序。
            let _activation = crate::data_interface::batch_scheduler::epoch_activation_guard();
            let epoch_id = coordinator.begin_discovery();
            coordinator.install_manifest(epoch_id, manifest_phases, false, phase_blockers);
            coordinator.set_phase_totals(epoch_id, manifest_totals);
            coordinator.set_shadowed(epoch_id, shadowed);
            for mut found in to_enqueue {
                found.epoch_id = epoch_id;
                let dbnum = found.dbnum;
                // 人按下的执行永不挂起：回执刚告诉他「已入队」，行却不动，是
                // 最难自查的一种失望。它同时放行这个 dbnum 启动时挂起的积压。
                let outcome = scheduler.enqueue(registry, &found, false);
                // `previous_observed_sesno` 是 `merged_sesnos` 的基线，入队时冻结、随
                // 队列行传给 worker，此后只活在内存里。2026-08-17 的九场景全红就是栽在
                // 看不见它（计划 §2 现场 A）。
                debug_scope::trace(debug_scope::TracePoint::Enqueue, dbnum, || {
                    serde_json::json!({
                        "intent": format!("{:?}", found.intent),
                        "applied_sesno": found.applied_sesno,
                        "file_latest_sesno": found.file_latest_sesno,
                        "previous_observed_sesno": found.previous_observed_sesno,
                        "epoch_id": epoch_id,
                        "outcome": format!("{:?}", outcome.outcome),
                    })
                });
                match outcome.outcome {
                    Enqueued::New | Enqueued::BehindRunning => receipt.enqueued.push(outcome.info),
                    Enqueued::Merged => receipt.merged.push(outcome.info),
                    Enqueued::AlreadyCovered => receipt.already_covered.push(dbnum),
                }
            }
            source.tag_target(scheduler, registry, &receipt);
            // 启动 / 周期重扫排下、本次没勾到的行：盖成本轮 epoch，别让它们等下一次重扫。
            crate::data_interface::batch_scheduler::adopt_stale_rows_into(
                "update-execute",
                epoch_id,
            );
        }
        // 派发门因库连接关着时，这次排上的行不会马上动（Spec 043 FR-022）：回执说清在等什么。节点来源的
        // 这句在它自己的回执里，不重复。
        if source.is_manual()
            && !(receipt.enqueued.is_empty()
                && receipt.merged.is_empty()
                && receipt.already_covered.is_empty())
            && let Some(wait) = scheduler.link_wait()
        {
            receipt.warnings.push(wait.to_string());
        }
        scheduler.wake();
        receipt
    }

    /// 配置了房间时，将当前常驻房间模型识别出的含房设计库（`room_dbnums`）纳入启动必做队列，
    /// 使其 `pe`、全量属性及三维模型（`inst_relate`/`inst_info`/`inst_geo`）完整落库，即使关闭
    /// `auto_initialize_new_dbnums` / `startup_autorun` 或队列处于暂停状态也照样执行；
    /// 仍遵守进程监听限定（`watch_scope`）、调试限定（`debug_scope`）与批次停跑账本（`batch_failure_parked`）。
    pub(crate) async fn enqueue_startup_room_dbnums(
        &self,
        model: &crate::fast_model::room_resident::ResidentRoomModel,
        only_dbnums: Option<&std::collections::BTreeSet<u32>>,
    ) -> anyhow::Result<Vec<StartupRoomQueued>> {
        use anyhow::Context as _;
        use crate::data_interface::batch_queue::{BatchIntent, Enqueued};
        use crate::data_interface::batch_scheduler::{BatchScheduler, DiscoveredBatch};
        use crate::data_interface::batch_worker::batch_failure_parked;
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::frozen_source::FrozenSource;
        use crate::data_interface::initialization_phase::{DataPhase, InitializationCoordinator};
        use crate::data_interface::task_registry::TaskRegistry;

        let room_dbnums = model.room_dbnums();
        if room_dbnums.is_empty() {
            return Ok(Vec::new());
        }

        let mut sources_by_dbnum: HashMap<u32, FrozenSource> = HashMap::new();
        for token in &model.source_tokens {
            if let Ok(source) = FrozenSource::from_commit_token_json(token) {
                sources_by_dbnum.insert(source.dbnum() as u32, source);
            }
        }

        let mut targets: Vec<StartupRoomQueued> = Vec::new();
        let mut to_enqueue: Vec<DiscoveredBatch> = Vec::new();

        for dbnum in room_dbnums {
            if only_dbnums.is_some_and(|filter| !filter.contains(&dbnum)) {
                continue;
            }
            if !watch_scope::admits(dbnum) {
                println!(
                    "[房间库初始化] dbnum={dbnum} 不在 watch_dbnums 监听范围内，跳过自动入库"
                );
                continue;
            }
            if !debug_scope::admits(dbnum) {
                println!(
                    "[房间库初始化] dbnum={dbnum} 不在 --debug-dbnum 调试限定范围内，跳过自动入库"
                );
                continue;
            }
            let Some(source) = sources_by_dbnum.get(&dbnum) else {
                log::warn!(
                    "[房间库初始化] dbnum={dbnum} 定义了房间但常驻模型来源令牌缺席，跳过自动入库"
                );
                continue;
            };
            let path = PathBuf::from(crate::fast_model::e3d_model_service::plain_file_path(
                source.path(),
            ));
            let live_latest = tokio::task::spawn_blocking(move || {
                crate::data_interface::model_source::latest_source_version(dbnum)
                    .ok()
                    .map(|target| target.sesno as i32)
                    .unwrap_or(0)
            })
            .await
            .unwrap_or(0);
            let file_latest_sesno = live_latest.max(source.target_sesno() as i32);

            if let Some(skip) = startup_room_dbnum_skip_with(
                dbnum,
                file_latest_sesno,
                watch_scope::admits,
                debug_scope::admits,
                |id, end| batch_failure_parked(id, end).map(|verdict| verdict.cause.as_str().to_owned()),
            ) {
                if let StartupRoomDbnumSkip::Parked { cause } = skip {
                    println!(
                        "[房间库初始化] dbnum={dbnum} 已停跑（{cause}，右端={file_latest_sesno}），启动期不自动重跑"
                    );
                }
                continue;
            }

            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let project = self.owning_project(&path);
            let db_type = if source.db_type().is_empty() {
                "DESI".to_owned()
            } else {
                source.db_type().to_owned()
            };

            let state = DbnumState::read(dbnum)
                .await
                .with_context(|| format!("dbnum={dbnum} 读取应用水位失败"))?;
            let initialized = state.as_ref().is_some_and(|s| s.initialized);
            let applied = state.as_ref().map(|s| s.applied_sesno).unwrap_or(0);
            let model_sesno = state.as_ref().map(|s| s.model_sesno).unwrap_or(0);
            let confirmed_empty = state
                .as_ref()
                .and_then(|s| s.confirmed_empty_baseline_sesno);
            let previous_observed_sesno = state
                .as_ref()
                .map(|s| s.file_latest_sesno)
                .unwrap_or(0);

            let has_any_pe_row =
                if initialized && applied >= file_latest_sesno && applied > 0 {
                    dbnum_has_any_pe_row(dbnum)
                        .await
                        .with_context(|| format!("dbnum={dbnum} 读取数据支撑失败"))?
                } else {
                    true
                };

            let action = startup_room_dbnum_action(
                initialized,
                applied,
                model_sesno,
                file_latest_sesno,
                has_any_pe_row,
                confirmed_empty,
            );

            match action {
                StartupRoomDbnumAction::SkipUpToDate => continue,
                StartupRoomDbnumAction::ApplyWindow { applied_sesno } => {
                    targets.push(StartupRoomQueued {
                        dbnum,
                        file_latest_sesno,
                        applied_data: true,
                    });
                    let (first_pending_sesno_time, file_latest_sesno_time) =
                        window_times_rfc3339(
                            &project,
                            &path,
                            applied_sesno + 1,
                            file_latest_sesno,
                        );
                    to_enqueue.push(DiscoveredBatch {
                        project,
                        dbnum,
                        db_type,
                        phase: DataPhase::Design,
                        epoch_id: 0,
                        intent: BatchIntent::ApplyWindow,
                        model_start_sesno: None,
                        path,
                        file_name,
                        applied_sesno,
                        file_latest_sesno,
                        previous_observed_sesno,
                        first_pending_sesno_time,
                        file_latest_sesno_time,
                        reinit_requested: false,
                        regen_roots: Vec::new(),
                        catalogue_stamps: BTreeMap::new(),
                    });
                }
                StartupRoomDbnumAction::ModelOnly { model_start_sesno } => {
                    targets.push(StartupRoomQueued {
                        dbnum,
                        file_latest_sesno,
                        applied_data: false,
                    });
                    let (first_pending_sesno_time, file_latest_sesno_time) =
                        window_times_rfc3339(
                            &project,
                            &path,
                            model_start_sesno + 1,
                            file_latest_sesno,
                        );
                    to_enqueue.push(DiscoveredBatch {
                        project,
                        dbnum,
                        db_type,
                        phase: DataPhase::Design,
                        epoch_id: 0,
                        intent: BatchIntent::ModelOnly,
                        model_start_sesno: Some(model_start_sesno),
                        path,
                        file_name,
                        applied_sesno: applied,
                        file_latest_sesno,
                        previous_observed_sesno,
                        first_pending_sesno_time,
                        file_latest_sesno_time,
                        reinit_requested: false,
                        regen_roots: Vec::new(),
                        catalogue_stamps: BTreeMap::new(),
                    });
                }
            }
        }

        if to_enqueue.is_empty() {
            return Ok(targets);
        }

        let scheduler = BatchScheduler::global();
        let registry = TaskRegistry::global();
        let coordinator = InitializationCoordinator::global();
        {
            let _activation = crate::data_interface::batch_scheduler::epoch_activation_guard();
            let active_rows = scheduler.snapshot();
            let has_running = active_rows.iter().any(|row| row.state == "running");
            if has_running {
                let active_epoch = coordinator.snapshot().epoch_id;
                let mut adopted = Vec::new();
                for mut found in to_enqueue {
                    found.epoch_id = active_epoch;
                    let outcome = scheduler.enqueue(registry, &found, false);
                    let _ = scheduler.mark_startup_room(found.dbnum);
                    if matches!(outcome.outcome, Enqueued::New | Enqueued::BehindRunning) {
                        adopted.push((found.phase, false));
                    }
                    println!(
                        "[startup-room] 含房设计库 dbnum={} 入队（并入活动 epoch={active_epoch}）：sesno {}..={}（task {}）",
                        found.dbnum,
                        outcome.info.start_sesno,
                        outcome.info.end_sesno,
                        outcome.info.task_id
                    );
                }
                let _ = coordinator.adopt_rows(active_epoch, adopted);
                coordinator.arm();
            } else {
                let epoch_id = coordinator.begin_discovery();
                let manifest_phases: Vec<DataPhase> =
                    to_enqueue.iter().map(|found| found.phase).collect();
                coordinator.install_manifest(epoch_id, manifest_phases, false, Vec::new());
                for mut found in to_enqueue {
                    found.epoch_id = epoch_id;
                    let outcome = scheduler.enqueue(registry, &found, false);
                    let _ = scheduler.mark_startup_room(found.dbnum);
                    println!(
                        "[startup-room] 含房设计库 dbnum={} 入队（epoch={epoch_id}）：sesno {}..={}（task {}）",
                        found.dbnum,
                        outcome.info.start_sesno,
                        outcome.info.end_sesno,
                        outcome.info.task_id
                    );
                }
                crate::data_interface::batch_scheduler::adopt_stale_rows_into(
                    "startup-room",
                    epoch_id,
                );
                coordinator.arm();
            }
        }
        scheduler.wake();
        Ok(targets)
    }

    /// Execute the data batch of ONE `dbnum` and derive its delivery units.
    ///
    /// Returns `(batch, unit_tasks)`; `batch` is `None` when the `dbnum` is
    /// fully up to date. The pre-update ownership snapshot loads BEFORE the
    /// data persists (spec: 执行数据更新前必须保存旧归属 — deletes and moves
    /// must still see the old owners).
    ///
    /// `pub(crate)`：这是数据批次 worker 的执行体（rollout 第九节第 6 条）——
    /// 手动与自动两条触发路径合流后，执行只发生在 `batch_worker` 的消费循环里。
    ///
    /// `previous_observed_sesno` 是入队时冻结、随 `FrozenBatch` 传进来的
    /// `merged_sesnos` 基线（spec §确认与合并：相对预览新增合并的会话）。
    /// **不得**在这里用执行时裁决的 `previous_file_latest_sesno()` 顶替——
    /// 入队扫描早已把观察值推到本窗口右端，再现读只会得到「基线 = 右端」，
    /// 并入名单恒空（2026-08-16 pipeline-f5 现场，回归测试钉着）。
    /// `session_budget`：本批最多应用多少个真实会话（ADR-017 拆窗第一层，
    /// `None` = 不收窄）。余量留给下一批——水位本来就支持部分推进。
    /// 一个执行子阶段：控制台一行 + 任务登记表一格，两者同源。
    ///
    /// 控制台那一串是现场唯一按顺序讲完「走到了哪一步」的东西；登记表那一格是
    /// `/tasks` 上唯一说得出「死在哪一步」的字段——`TaskRegistry::finish` 从不清
    /// `current_stage`，失败任务把最后一个阶段一直带到终态，面板照着它画。
    ///
    /// 两边必须一起写。只印不记，异机排查就只剩一张截图（2026-08-27 的 SYST 8191
    /// 正是这个形状：屏幕上阶段行齐全，回执里却看不出死在哪一步）；只记不印，本机
    /// 就没了顺序。而登记表这一格在批次上下文之外是空转，所以 `println!` 不能省。
    pub(crate) fn stage(dbnum: u32, stage: &str, line: &str) {
        crate::data_interface::batch_worker::set_active_task_stage_quiet(stage);
        println!("dbnum={dbnum} 执行阶段: {line}");
    }

    pub(crate) async fn execute_one_dbnum(
        &self,
        env: TaskEnv<'_>,
        project: &str,
        cand: &FileCandidate,
        previous_observed_sesno: i32,
        session_budget: Option<usize>,
        reinit_requested: bool,
        progress: &Option<ManualUpdateProgress>,
        warnings: &mut Vec<String>,
        side_actions: &mut Vec<ModelWorkItem>,
        initialization: &mut Option<crate::data_interface::dbnum_initialize::InitializationOutcome>,
    ) -> (Option<DataBatchResult>, Vec<UnitTask>) {
        let dbnum = cand.db_num;
        let obs = FileObservation {
            dbnum,
            project: project.to_string(),
            db_type: cand.db_type.clone(),
            file_name: cand.file_name.clone(),
            file_path: cand.path.display().to_string(),
            file_size: cand.file_size,
            file_latest_sesno: cand.file_latest_sesno,
            file_modified_at: cand.file_modified_at.clone(),
        };
        let skipped = |message: String| -> (Option<DataBatchResult>, Vec<UnitTask>) {
            (
                Some(DataBatchResult {
                    dbnum,
                    db_type: cand.db_type.clone(),
                    file_path: cand.path.display().to_string(),
                    start_sesno: 0,
                    end_sesno: 0,
                    start_sesno_time: None,
                    end_sesno_time: None,
                    status: BatchStatus::Skipped,
                    message: Some(message),
                    merged_sesnos: Vec::new(),
                    merged_sesno_times: Vec::new(),
                    changed_elements: 0,
                    added_elements: 0,
                    modified_elements: 0,
                    deleted_elements: 0,
                    credential_advance: None,
                    model_base_sesno: None,
                }),
                Vec::new(),
            )
        };

        // 执行侧的复核：入队与执行之间隔着一整个队列，期间文件可能被换掉。判据与
        // 入队、预览、自动路径同源，且阻断时不覆盖登记身份——否则这一次执行就把
        // 异常证据抹了，下一轮谁都拦不住它。
        //
        // 读**失败**必须计为 Failed 而不是 Skipped（2026-08-06 审计）：Skipped 在
        // 聚合里等于「无可执行工作」→ 任务终态 succeeded/up_to_date，一次持久层
        // 故障就把没应用的窗口伪装成已完成——水位不动、无人重试、面板全绿。
        // Skipped 只留给判得出结论的主动裁决（阻断异常、排除）。
        Self::stage(dbnum, "identity_check", "复核文件身份与水位");
        let verdict = match DbnumState::classify_scan_on(env.db, &obs).await {
            Ok(verdict) => verdict,
            Err(error) => {
                return (
                    Some(DataBatchResult {
                        dbnum,
                        db_type: cand.db_type.clone(),
                        file_path: cand.path.display().to_string(),
                        start_sesno: 0,
                        end_sesno: 0,
                        start_sesno_time: None,
                        end_sesno_time: None,
                        status: BatchStatus::Failed,
                        message: Some(format!("读取 DBNUM 状态失败，本批次未执行: {error:#}")),
                        merged_sesnos: Vec::new(),
                        merged_sesno_times: Vec::new(),
                        changed_elements: 0,
                        added_elements: 0,
                        modified_elements: 0,
                        deleted_elements: 0,
                        credential_advance: None,
                        model_base_sesno: None,
                    }),
                    Vec::new(),
                );
            }
        };
        println!("dbnum={dbnum} 阶段完成: 文件身份复核");
        if let Err(e) = DbnumState::record_observation_on(env.db, &obs, &verdict).await {
            warnings.push(format!("dbnum={dbnum}: 记录扫描观察失败: {e}"));
        }
        let mut applied = verdict.applied_sesno();
        // 这一窗的模型左端（ADR-058 D4 修订 / ADR-079）：模型水位落后于数据水位时，
        // 模型规划必须从 `model_sesno` 起算。判据与发现行、启动核对同一处
        // （`startup_reconcile::startup_model_recovery_plan`），不另立一套。
        // 下面 `apply_map` 把它交给 `apply_with_precollected`，由 `apply_one` 与数据窗
        // 左端取 min。见 `docs/specs/incr-gen-audit-aux/t-a-7-steady-state-model-gap.md`。
        let model_floor = crate::data_interface::startup_reconcile::startup_model_recovery_plan(
            applied,
            verdict
                .prior
                .as_ref()
                .map(|state| state.model_sesno)
                .unwrap_or(0),
        )
        .map(|recovery| recovery.model_start_sesno);
        let mut reinitialized = false;
        // 回退默认整库重建（ADR-021）：执行侧以冻结点的**新鲜裁决**为准（入队
        // 与执行之间文件可能被换掉，这里是最后一道复核），仍判回退才允许破坏
        // 性的清库；复核不判回退时绝不动手。清库成功后 applied=0，恰好落进
        // 下面现成的 needs_initial_load 分支——基线在同一个批次槽位里完成，
        // 与其它批次保持串行。其余异常照旧 Skipped 等人（身份歧义不许机器替
        // 人挑文件）；清库失败计 Failed 而不是 Skipped——半途而废的破坏性动作
        // 不是「主动裁决」，好在水位清零排在清库的最后一个阶段，失败时水位未
        // 动、下一轮仍判回退、清库幂等重放。
        //
        // 2026-09-10 重新计算契约 C2：清库规则多认一种触发源——**人工重新解析**
        // （`reinit_requested`，随 `Reinitialize` 行从入队一路带到这里）且冻结点复核
        // **没有任何异常**时也清库。身份歧义照旧 Skipped，人要求也不放宽；三格判定
        // 收在纯函数 [`reinit_wipe_decision`] 里，测试钉着。
        // 冻结点读到的会话链，只在走增量窗口那一格读。下面回执里的模型左端要落到它上面。
        let mut chain_sesnos: Option<Vec<u32>> = None;
        let wipe_reason = match reinit_wipe_decision(
            reinit_requested,
            verdict.block_reason(),
            verdict
                .anomaly
                .as_ref()
                .is_some_and(FileAnomaly::requires_reinit),
        ) {
            ReinitWipeDecision::Skip(reason) => return skipped(reason),
            ReinitWipeDecision::Wipe(reason) => Some(reason),
            // 没有异常、也没人要求重新解析：再看水位会话还在不在链上（审核 N1）。
            // 读不出会话链就不判，后面开窗读的是同一份链，自己会报错。
            ReinitWipeDecision::Proceed => {
                let chain_path = cand.path.clone();
                let chain = crate::data_interface::increment_manager::remote_io(move || {
                    crate::data_interface::db_file_header::session_chain(&chain_path)
                })
                .await;
                chain_sesnos = chain
                    .ok()
                    .map(|chain| chain.iter().map(|stamp| stamp.sesno).collect());
                chain_sesnos.as_deref().and_then(|sesnos| {
                    merged_watermark_wipe_reason(
                        sesnos,
                        i64::from(applied),
                        model_floor.map(i64::from),
                        i64::from(cand.file_latest_sesno),
                    )
                })
            }
        };
        if let Some(reason) = wipe_reason {
            Self::stage(
                dbnum,
                "wipe_reinit",
                &format!("{reason}，按 ADR-021 整库清空重建"),
            );
            let purge_geometry =
                crate::data_interface::storage_upgrade::purges_geometry_on(env.db, dbnum).await;
            let wiped = if purge_geometry {
                crate::data_interface::fast_delete::wipe_dbnum_for_upgrade_on(env.db, dbnum).await
            } else {
                crate::data_interface::fast_delete::wipe_dbnum_for_reinit_on(env.db, dbnum).await
            };
            match wiped {
                Ok(report) => {
                    let note = format!(
                        "dbnum={dbnum} {reason}：已整库清空 {} 行 PE（含派生行、统计与队列残留，\
                         {}ms），水位已清零，按首次导入重新解析当前文件",
                        report.pe_rows, report.elapsed_ms
                    );
                    println!("{note}");
                    warnings.push(note);
                    applied = 0;
                    reinitialized = true;
                }
                Err(error) => {
                    return (
                        Some(DataBatchResult {
                            dbnum,
                            db_type: cand.db_type.clone(),
                            file_path: cand.path.display().to_string(),
                            start_sesno: 0,
                            end_sesno: 0,
                            start_sesno_time: None,
                            end_sesno_time: None,
                            status: BatchStatus::Failed,
                            message: Some(if purge_geometry {
                                format!("{reason}；升级清库失败: {error:#}")
                            } else {
                                format!(
                                    "{reason}；整库清空失败（水位未动，下一轮幂等重放）: {error:#}"
                                )
                            }),
                            merged_sesnos: Vec::new(),
                            merged_sesno_times: Vec::new(),
                            changed_elements: 0,
                            added_elements: 0,
                            modified_elements: 0,
                            deleted_elements: 0,
                            credential_advance: None,
                            model_base_sesno: None,
                        }),
                        Vec::new(),
                    );
                }
            }
        }
        // 回退到一份没有任何会话的文件仍然需要完成清库，但清完没有基线或增量可收集。
        // `0..=0` 是控制窗口，不是假造会话；以 Applied 收口让队列有明确出口，水位由
        // wipe 的事务保持为 0。
        if reinitialized && cand.file_latest_sesno == 0 {
            return (
                Some(DataBatchResult {
                    dbnum,
                    db_type: cand.db_type.clone(),
                    file_path: cand.path.display().to_string(),
                    start_sesno: 0,
                    end_sesno: 0,
                    start_sesno_time: None,
                    end_sesno_time: None,
                    status: BatchStatus::Applied,
                    message: Some(
                        "回退重建完成：当前文件没有会话，旧数据已清空，水位保持 0".to_string(),
                    ),
                    merged_sesnos: Vec::new(),
                    merged_sesno_times: Vec::new(),
                    changed_elements: 0,
                    added_elements: 0,
                    modified_elements: 0,
                    deleted_elements: 0,
                    credential_advance: None,
                    model_base_sesno: None,
                }),
                Vec::new(),
            );
        }

        // ADR-021 数据支撑：水位说应用过而库里一行都没有，增量窗口只会把
        // `1..applied` 永远漏掉——按首次导入重建。只在「真有增量窗口要跑」时
        // 才付这一次存在性查询；读失败必须 Failed，不许猜（吞成「没有」会整库
        // 重建一个正常大库，吞成「有」会让缺口继续静默）。
        let has_any_data = if applied > 0 && cand.file_latest_sesno >= applied {
            match dbnum_has_any_pe_row_on(env.db, dbnum).await {
                Ok(has_any_data) => has_any_data,
                Err(error) => {
                    return (
                        Some(DataBatchResult {
                            dbnum,
                            db_type: cand.db_type.clone(),
                            file_path: cand.path.display().to_string(),
                            start_sesno: 0,
                            end_sesno: 0,
                            start_sesno_time: None,
                            end_sesno_time: None,
                            status: BatchStatus::Failed,
                            message: Some(format!("读取数据支撑失败，本批次未执行: {error:#}")),
                            merged_sesnos: Vec::new(),
                            merged_sesno_times: Vec::new(),
                            changed_elements: 0,
                            added_elements: 0,
                            modified_elements: 0,
                            deleted_elements: 0,
                            credential_advance: None,
                            model_base_sesno: None,
                        }),
                        Vec::new(),
                    );
                }
            }
        } else {
            true
        };
        if applied > 0 && !has_any_data {
            let note = format!(
                "dbnum={dbnum} 水位与数据不一致（applied_sesno={applied} 而库里没有任何 pe 行，\
                 典型来源是统计播种回填了另一段历史），已按首次导入重建"
            );
            println!("{note}");
            warnings.push(note);
        }

        let initial_load = needs_initial_load(
            applied,
            cand.file_latest_sesno,
            has_any_data,
            verdict.confirmed_empty_baseline_sesno(),
        );
        // 冻结点复核之后、动手之前的那一刻：走基线还是走增量窗口，以及这个判断
        // 依赖的三个输入。2026-08-17 的 7998 `applied=0` 就是栽在看不见它
        //（计划 §2 现场 B）。
        debug_scope::trace(debug_scope::TracePoint::Route, dbnum, || {
            serde_json::json!({
                "applied_sesno": applied,
                "file_latest_sesno": cand.file_latest_sesno,
                "has_any_pe_row": has_any_data,
                "confirmed_empty_baseline_sesno": verdict.confirmed_empty_baseline_sesno(),
                "reinitialized_by_rollback": reinitialized,
                "route": if initial_load { "initial_load" } else { "increment_window" },
            })
        });
        if initial_load {
            Self::stage(
                dbnum,
                "initial_load",
                "首次按需初始化（全量基线 + 整库模型，双 lane 直写）",
            );
            // ADR-077：属性面与模型面在 `dbnum_initialize` 里并发直写、收尾一笔盖两枚水位并收写入标记。
            // 模型单元的回执与「任务已收尾」经 `initialization` 交回 batch body，本函数不再回传 UnitTask。
            return match self
                .initialize_dbnum_baseline_in(
                    env,
                    project,
                    dbnum,
                    &cand.file_name,
                    &cand.path,
                    cand.extract_parent.as_deref(),
                    &cand.db_type,
                    cand.file_latest_sesno,
                    crate::data_interface::dbnum_initialize::ModelHalf::Generate,
                )
                .await
            {
                Ok(outcome) => {
                    let count = outcome.elements;
                    let generated = outcome
                        .units
                        .iter()
                        .filter(|unit| unit.status == UnitGenStatus::Generated)
                        .count();
                    let failed = outcome.units.len() - generated;
                    let message = match &outcome.model {
                        Some(_) => format!(
                            "首次按需初始化完成：解析 {count} 个元素、整库模型 {generated} 根已直写（失败 {failed}），水位与写入标记一笔收口"
                        ),
                        None => format!(
                            "首次按需初始化完成：解析 {count} 个元素、建立增量水位（本库无模型半边）"
                        ),
                    };
                    warnings.extend(outcome.warnings.iter().cloned());
                    *initialization = Some(outcome);
                    (
                        Some(DataBatchResult {
                            dbnum,
                            db_type: cand.db_type.clone(),
                            file_path: cand.path.display().to_string(),
                            start_sesno: 0,
                            end_sesno: cand.file_latest_sesno,
                            // 首次初始化没有保存窗口（左端为 0），两端都不摆：只有右端
                            // 的一格时刻更像半个窗口，比留空更容易被误读。
                            start_sesno_time: None,
                            end_sesno_time: None,
                            status: BatchStatus::Applied,
                            message: Some(message),
                            merged_sesnos: Vec::new(),
                            merged_sesno_times: Vec::new(),
                            changed_elements: count,
                            added_elements: 0,
                            modified_elements: 0,
                            deleted_elements: 0,
                            credential_advance: None,
                            model_base_sesno: None,
                        }),
                        Vec::new(),
                    )
                }
                Err(error) => (
                    Some(DataBatchResult {
                        dbnum,
                        db_type: cand.db_type.clone(),
                        file_path: cand.path.display().to_string(),
                        start_sesno: 0,
                        end_sesno: cand.file_latest_sesno,
                        start_sesno_time: None,
                        end_sesno_time: None,
                        status: BatchStatus::Failed,
                        message: Some(format!("首次按需初始化失败: {error:#}")),
                        merged_sesnos: Vec::new(),
                        merged_sesno_times: Vec::new(),
                        changed_elements: 0,
                        added_elements: 0,
                        modified_elements: 0,
                        deleted_elements: 0,
                        credential_advance: None,
                        model_base_sesno: None,
                    }),
                    Vec::new(),
                ),
            };
        }

        // Resolve and FIX this batch's window now (sessions arriving during
        // execution stay out of the range and wait for the next run).
        Self::stage(dbnum, "resolve_window", "解析固定会话窗口");
        let plan = match SesnoRangeResolver::new()
            .resolve(
                &cand.path,
                project,
                dbnum,
                cand.file_latest_sesno,
                false,
                &cand.db_type,
                session_budget,
            )
            .await
        {
            Ok(Some(plan)) => plan,
            Ok(None) => return (None, Vec::new()),
            Err(e) => {
                return (
                    Some(DataBatchResult {
                        dbnum,
                        db_type: cand.db_type.clone(),
                        file_path: cand.path.display().to_string(),
                        start_sesno: 0,
                        end_sesno: 0,
                        start_sesno_time: None,
                        end_sesno_time: None,
                        status: BatchStatus::Failed,
                        message: Some(format!("解析增量范围失败: {e}")),
                        merged_sesnos: Vec::new(),
                        merged_sesno_times: Vec::new(),
                        changed_elements: 0,
                        added_elements: 0,
                        modified_elements: 0,
                        deleted_elements: 0,
                        credential_advance: None,
                        model_base_sesno: None,
                    }),
                    Vec::new(),
                );
            }
        };

        let start_sesno = *plan.range.start();
        let end_sesno = *plan.range.end();
        // 截断必须说出来：否则面板上是一个「成功但水位没追平」的批次，分不清
        // 它是按预算收窄了还是漏了一段。
        if end_sesno < cand.file_latest_sesno {
            warnings.push(format!(
                "dbnum={dbnum}: 本批按会话预算只应用到 sesno {end_sesno}（文件最新 {}），\
                 余量由下一批继续",
                cand.file_latest_sesno
            ));
        }
        emit(
            progress,
            ManualUpdateEvent::DataBatchStarted {
                dbnum,
                start_sesno,
                end_sesno,
            },
        );

        // Collect the window ONCE and hand it to the pipeline so the file is not
        // parsed twice; snapshot the OLD ownership graph BEFORE anything persists.
        //
        // 两端时刻在这里就读，是为了让**收集失败**那条早退路径上的终态行也有窗口
        // 时间对可显示——那一行报的窗口是真的，只是没跑成。并入名单要等收集完才
        // 知道，那一步会把这两格连同并入时刻一起重算（`fill_batch_session_times`）。
        let (start_sesno_time, end_sesno_time) =
            window_times_rfc3339(project, &cand.path, start_sesno, end_sesno);
        let mut batch = DataBatchResult {
            dbnum,
            db_type: cand.db_type.clone(),
            file_path: cand.path.display().to_string(),
            start_sesno,
            end_sesno,
            start_sesno_time,
            end_sesno_time,
            status: BatchStatus::Failed,
            message: None,
            merged_sesnos: Vec::new(),
            merged_sesno_times: Vec::new(),
            changed_elements: 0,
            added_elements: 0,
            modified_elements: 0,
            deleted_elements: 0,
            credential_advance: None,
            // 这一窗的模型左端随批次带下去（ADR-092 D1），收尾的连续性闸靠它判该不该盖。它与
            // `apply_one` 开窗用的基锚是同一个值：两处都过 `model_plan_base_on_chain`（审核 N5）。
            // 要取落到会话链上之后的值：窗口左端之前隔着被 MERGE CHANGES 并掉的一段时，算术上的
            // `start - 1` 不在链上，实际基锚是水位所在的留存会话，拿算术值去比会白白拒盖。
            // 链没读到、或落后的模型水位不在链上（`apply_one` 会报错停下）时退回算术值。
            model_base_sesno: Some(
                chain_sesnos
                    .as_deref()
                    .and_then(|chain| {
                        crate::data_interface::increment_pipeline::model_plan_base_on_chain(
                            chain,
                            *plan.range.start(),
                            model_floor,
                        )
                        .ok()
                    })
                    .unwrap_or_else(|| {
                        crate::data_interface::increment_pipeline::model_plan_base_sesno(
                            *plan.range.start(),
                            model_floor,
                        )
                    }) as i32,
            ),
        };

        Self::stage(
            dbnum,
            "collect_window",
            &format!("收集增量 {start_sesno}..={end_sesno}"),
        );
        let collected = match IncrementPipeline::collect_window_for_candidate(
            &cand.path,
            plan.range.clone(),
            cand.frozen.as_ref(),
        ) {
            Ok(collected) => collected,
            Err(e) => {
                batch.message = Some(format!("读取增量数据失败: {e}"));
                emit(
                    progress,
                    ManualUpdateEvent::DataBatchFinished {
                        dbnum,
                        success: false,
                        message: batch.message.clone(),
                    },
                );
                return (Some(batch), Vec::new());
            }
        };

        fill_batch_session_times(
            &mut batch,
            project,
            &cand.path,
            sessions_merged_after(&collected.session_sesnos, previous_observed_sesno),
        );
        batch.set_change_counts(&collected.range_eles);
        println!(
            "增量变更统计 dbnum={dbnum} 保存时间={} sesno {}..={}：新增={} 修改={} 删除={} 合计={}",
            batch.end_sesno_time.as_deref().unwrap_or("未解析"),
            batch.start_sesno,
            batch.end_sesno,
            batch.added_elements,
            batch.modified_elements,
            batch.deleted_elements,
            batch.changed_elements,
        );
        // 并入名单是怎么算出来的：会话页清单减去入队时冻结的基线。名单空了到底是
        // 「窗口里本来就没有更新的会话」还是「基线被推到了右端」，只有两个输入
        // 摆在一起才分得出（计划 §2 现场 A）。
        debug_scope::trace(debug_scope::TracePoint::Collect, dbnum, || {
            serde_json::json!({
                "window": [batch.start_sesno, batch.end_sesno],
                "session_sesnos": collected.session_sesnos,
                "previous_observed_sesno": previous_observed_sesno,
                "merged_sesnos": batch.merged_sesnos,
                "changed_elements": batch.changed_elements,
            })
        });

        // Apply through the shared pipeline: persist + datacenter side meta +
        // watermark advance on ITS success path only (per-file isolation).
        //
        // The pipeline resolves the delivery-unit rollup itself, before it
        // persists anything, and hands it back on `model_plan`. Resolving a
        // second one here would not just cost another reverse-index closure and
        // owner-graph load — it took the RAW net changes, where `model_affecting`
        // is true for a transform-only edit too, so a pure POS/ORI move would
        // regenerate the whole unit that the pipeline's plan updates with a
        // single `Transform`. Two answers to "which roots regenerate" is one too
        // many; the plan is the one that also survives a crash.
        let mut apply_map = IndexMap::new();
        apply_map.insert(
            cand.path.clone(),
            (
                plan.basic_info.clone(),
                plan.range.clone(),
                cand.db_type.clone(),
                model_floor,
            ),
        );
        let mut precollected = IndexMap::new();
        precollected.insert(cand.path.clone(), (plan.range.clone(), collected));
        Self::stage(dbnum, "stage_apply", "增量收集完成，开始暂存应用");
        let incr = IncrementPipeline::new()
            .apply_with_precollected_in(env, apply_map, precollected)
            .await;
        println!("dbnum={dbnum} 阶段完成: 暂存应用返回");
        warnings.extend(incr.warnings.iter().map(|w| format!("dbnum={dbnum}: {w}")));

        let mut units = Vec::new();
        if let Some(err) = incr.errors.first() {
            batch.status = BatchStatus::Failed;
            batch.message = Some(err.error.clone());
        } else {
            batch.status = BatchStatus::Applied;
            // A crash replay may deliberately apply the older durable attempt
            // even though the execution-time file rescan has already observed
            // a newer right edge. Report the range that actually succeeded;
            // the next queue pass will pick up the remaining sessions.
            if let Some(success) = incr.successes.first() {
                let merged =
                    sessions_merged_after(&success.session_sesnos, previous_observed_sesno);
                // 报的窗口一旦不是收集时那个，时刻必须跟着重读：重放把窗口挪回
                // 更早的一段，留着原来那对时刻等于把另一段保存的时刻贴在这一行上。
                // 没挪动就不再开一次文件——号和名单都没变，时刻自然也没变。
                if success.start_sesno != batch.start_sesno
                    || success.end_sesno != batch.end_sesno
                    || merged != batch.merged_sesnos
                {
                    batch.start_sesno = success.start_sesno;
                    batch.end_sesno = success.end_sesno;
                    fill_batch_session_times(&mut batch, project, &cand.path, merged);
                }
                batch.set_change_counts(&success.range_eles);
                // 凭证前移的账只在成功路径上有（ADR-079：逐根凭证行退役，只剩这一格
                // 回执）。规划器没给名单也没退化原因时是 `None`，回执上整格不出现。
                batch.credential_advance = success.credential_advance.clone();
            }
            // MySQL 可选同步（`feature = "sql"`）2026-09-07 随整条 feature 退役：镜像表
            // 与它的连接池早就编不过，而这里是它在生产路上的唯一挂点。
            // Only DESI batches carry a unit rollup (CATA / SYS meta: data only),
            // so this is empty for the others without a type check.
            if let Some(success) = incr.successes.first() {
                units = collect_unit_tasks(
                    &success.model_plan.units,
                    &success.model_plan.transform_units,
                    dbnum,
                    success.end_sesno,
                    success.model_plan.unit_publish_base_sesno,
                    &success.model_plan.unit_publish_no_model_only_roots,
                    &success.model_plan.unit_publish_cascade_target_roots,
                );
                // 计划里 `RegenRoot` 之外的工作项（删除清理 / 位姿 / 级联 / 根生成后补刷 AABB）
                // 随返回值交给任务就地执行（ADR-072 D5）——尾事务不再把它们写成 pending 行。
                // 房间重算项不在内：房间随任务整库算。
                side_actions.extend(
                    success
                        .model_plan
                        .work_items
                        .iter()
                        .filter(|item| {
                            item.action != ModelWorkAction::RegenRoot
                                && !item.action.is_room_recalc()
                        })
                        .cloned(),
                );
                // 跨库交接（GitHub #34 前置 2 / #35）：级联命中、却落在别的设计库里的元素交给那个库的任务——
                // 本窗已经落地才交（规划器与预览不交），在那个库的文件最新会话上折根、排一条只带名单的
                // `ModelOnly`；每个对端库一行进本窗回执。
                warnings.extend(
                    crate::data_interface::cross_db_handoff::hand_off(
                        dbnum,
                        &success.model_plan.cross_db_elements,
                    )
                    .await,
                );
            }
        }

        debug_scope::trace(debug_scope::TracePoint::Terminal, dbnum, || {
            serde_json::json!({
                "status": format!("{:?}", batch.status),
                "window": [batch.start_sesno, batch.end_sesno],
                "applied_sesno_before": applied,
                "merged_sesnos": batch.merged_sesnos,
                "changed_elements": batch.changed_elements,
                "unit_tasks": units.len(),
                "message": batch.message.clone(),
                "warnings": &*warnings,
            })
        });
        emit(
            progress,
            ManualUpdateEvent::DataBatchFinished {
                dbnum,
                success: batch.status == BatchStatus::Applied,
                message: batch.message.clone(),
            },
        );
        (Some(batch), units)
    }
}

/// Populate per-session counts + net change summary onto a [`DbnumPreview`].
///
/// Returns the merged net-change details for reuse by the delivery-unit rollup
/// so the preview never merges the window twice.
/// 把执行分区里的纯位姿目标补上 noun/name（预览展示用）。
///
/// 位姿目标一定是**已存在元素的 Modified**（Add/Delete 在分类里恒为 Regen 类），
/// 所以直接查当前库；查不到时保留空 noun/name，不让展示细节阻断预览。
/// 结果按 refno 串排序，保证响应稳定可对拍。
pub(crate) async fn build_transform_target_summaries(
    transform_refnos: &std::collections::HashSet<RefnoEnum>,
) -> Vec<TransformTargetSummary> {
    let mut sorted: Vec<RefnoEnum> = transform_refnos.iter().copied().collect();
    sorted.sort_by_key(|refno| refno.to_pdms_str());

    let mut out = Vec::with_capacity(sorted.len());
    for refno in sorted {
        let (noun, name) = match aios_core::get_pe(refno).await {
            Ok(Some(pe)) => (pe.noun.trim().to_ascii_uppercase(), pe.name),
            _ => (String::new(), String::new()),
        };
        let container = crate::data_interface::generation_root::is_coarse_hierarchy_noun(&noun);
        out.push(TransformTargetSummary {
            refno: refno.to_pdms_str(),
            noun,
            name,
            container,
        });
    }
    out
}

pub(crate) fn fill_change_summary(
    preview: &mut DbnumPreview,
    range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
    session_sesnos: &[u32],
) -> Vec<NetChangeDetail> {
    let mut sessions = session_sesnos
        .iter()
        .copied()
        .map(|sesno| {
            (
                sesno,
                SessionPreview {
                    sesno,
                    ..Default::default()
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    for (&sesno, ops) in range_eles {
        let session = sessions.entry(sesno).or_insert_with(|| SessionPreview {
            sesno,
            ..Default::default()
        });
        for op in ops {
            match &op.detail {
                EleOperationDetail::Add(_) => session.added += 1,
                EleOperationDetail::Modified(_) => session.modified += 1,
                EleOperationDetail::Deleted => session.deleted += 1,
                EleOperationDetail::None => {}
            }
        }
    }
    preview.sessions.extend(sessions.into_values());

    let details = merge_net_change_details(range_eles);
    for change in &details {
        match change.net {
            NetOp::Added => preview.net_added += 1,
            NetOp::Modified => preview.net_modified += 1,
            NetOp::Deleted => preview.net_deleted += 1,
            NetOp::Cancelled => {}
        }
        if change.model_affecting {
            preview.model_affecting += 1;
        }
    }
    details
}


#[cfg(test)]
mod tests;
