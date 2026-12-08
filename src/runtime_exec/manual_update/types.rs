use std::collections::{BTreeMap, HashMap, HashSet};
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

use aios_e3d_record::db_file_header::DbBasicInfo;

use crate::runtime_exec::increment_host::{
    IncrementHost, ManualEnqueueOptions, ManualEnqueueReceipt, ShadowedCandidate,
};
use crate::runtime_exec::task_context::TaskEnv;
use crate::store_ops::dbnum_state::{
    DbnumState, FileAnomaly, FileObservation, check_file_against_state, escape_surql_str,
};
use crate::e3d_direct::ele_ops::{EleOperationData, EleOperationDetail};
use crate::e3d_direct::primitives::pe_thing_to_refno;
use crate::runtime_exec::increment_manager::{
    INGEST_MAX_DEPTH, ScanGate, debug_scope_admits, duplicate_dbnums, in_scope_with,
    is_candidate_db_file, skip_reason, watch_scope_admits,
};
use crate::runtime_exec::increment_pipeline::IncrementPipeline;
use crate::model_domain::model_impact::{
    AttributeEffect, OperationImpact, attribute_is_reference, classify_attribute_effect,
    classify_operation_impact, owner_change,
};
use crate::model_domain::model_type_scope;
use crate::model_domain::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
use crate::runtime_exec::node_generate_ingest::{
    NodeEnqueueLedger, NodeEnqueueOutcome, Reason as IngestReason,
};
use crate::e3d_direct::project_paths::resolve_project_root;
use crate::model_domain::rigid_motion::{TransformAnchorWire, TransformUnit};
use crate::store_ops::sesno_range::{COLD_START_DB_TYPES, SesnoRangeResolver};
use crate::runtime_exec::db_manager_host::AiosDBManager;
use crate::e3d_direct::update_scope::UpdateScope;

use super::{DeliveryUnitSummary, SiteSummary, ZoneSummary, fill_batch_session_times};

pub use crate::runtime_exec::batch_types::{
    BatchStatus, DataBatchResult, ManualUpdateEvent, ManualUpdateProgress, ManualUpdateResult,
    ManualUpdateStatus, ModelUnitResult, UnitGenStatus, UnitKind, UnitPublishHint, UnitTask,
    aggregate_manual_status, collect_unit_tasks, merge_unit_worklist,
};
pub(crate) use crate::runtime_exec::batch_types::{
    GENERATION_ROOT_LOCK_CALLS, GENERATION_ROOT_LOCKS, emit, generation_root_lock,
    include_model_side_effect_failure, prune_generation_root_locks,
};
pub use aios_increment::discovery::sessions_merged_after;

// `ProjectExecGuard`（同项目手动执行互斥）随 ADR-011 §12 退役：合流之后执行

/// Generate ONE delivery unit through the existing generation path (same call
/// shape as `ModelRefreshPolicy::run_owner_regen`, but per unit root so每个
pub(crate) async fn generate_unit_model(
    mgr: &AiosDBManager,
    root_refno: &str,
) -> anyhow::Result<()> {
    generate_unit_model_with_rooms(mgr, root_refno, None).await
}

/// 同 [`generate_unit_model`]，但带上**本任务**开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，
/// B/T1）：批次任务里失败过的根逐根重试走这里，与同任务的批量重生成用同一台。没有任务语境给 `None`。
pub(crate) async fn generate_unit_model_with_rooms(
    mgr: &AiosDBManager,
    root_refno: &str,
    rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> anyhow::Result<()> {
    crate::runtime_exec::model_refresh::ModelRefreshPolicy::generate_roots_with_rooms(
        mgr,
        &[root_refno.to_string()],
        rooms,
    )
    .await
}

/// Raw per-session change counts (spec §预览结构: 会话层保留原始变化记录).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionPreview {
    pub sesno: u32,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
}

/// 一个纯位姿（`POS`/`ORI`）变更目标：执行阶段走 `transform` 便宜工作项
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransformTargetSummary {
    /// PDMS `a/b` 引用串。
    pub refno: String,
    pub noun: String,
    pub name: String,
    /// 粗层级容器（WORL/SITE/ZONE）：`true` 时执行阶段会刷新其**整棵子树**
    /// 的模型实例变换（容器自己没有生成根，但子树全部跟着动）。
    pub container: bool,
}

/// Preview for one `dbnum` batch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbnumPreview {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    /// Authoritative applied watermark (unchanged by preview).
    pub applied_sesno: i32,
    /// Observed latest sesno in the file.
    pub file_latest_sesno: i32,
    /// `applied_sesno` 那个会话在 **E3D 里被写入的时刻**（RFC3339，会话页自带的
    /// 年/月/时/秒），不是我们应用它的挂钟时刻（ADR-020 第 2 项）。从未应用
    /// （`applied_sesno == 0`）或会话页读不到（文件被截断等）→ `None`，界面文案
    #[serde(default)]
    pub applied_sesno_time: Option<String>,
    /// `file_latest_sesno` 那个会话在 E3D 里被写入的时刻（RFC3339）。与
    /// `applied_sesno_time` 同一把尺子，相减直接回答「文件里还有多大时间跨度的
    #[serde(default)]
    pub file_latest_sesno_time: Option<String>,
    /// **第一条待应用保存**（窗口左端，`applied_sesno + 1`）的写入时刻（RFC3339）。
    /// 与 `applied_sesno_time` 不是同一个时刻，别混：那个是「上次应用的是哪一条」，
    /// 这个是「这批要应用的第一条」，两者之间的空档正是上次应用之后隔了多久才又存盘。
    /// 界面的保存窗口时间对取的是**窗口自身两端**（plant-ui ADR-0019 Q3），左端就是它。
    /// 阻断 / 需初始化 / 无待应用窗口时为 `None`。
    #[serde(default)]
    pub first_pending_sesno_time: Option<String>,
    /// Raw per-session counts across the pending window.
    pub sessions: Vec<SessionPreview>,
    /// Net add/modify/delete counts after merging the whole window.
    pub net_added: u32,
    pub net_modified: u32,
    pub net_deleted: u32,
    /// Net changes that will trigger model (re)generation.
    pub model_affecting: u32,
    /// Deduped delivery-unit rollup across the whole pending window
    pub units: Vec<DeliveryUnitSummary>,
    /// Net changes grouped by nearest ZONE. This is reporting-only and never
    /// changes the `dbnum + sesno` execution boundary.
    #[serde(default)]
    pub zones: Vec<ZoneSummary>,
    /// Net changes grouped by nearest SITE（ADR-020 第 1 项，S2-G 预览树的顶层
    /// 同样只是报告口径，永不改变 `dbnum + sesno` 执行边界。
    #[serde(default)]
    pub sites: Vec<SiteSummary>,
    /// 纯位姿变更目标（执行口径，见 [`TransformTargetSummary`]）。与
    #[serde(default)]
    pub transform_targets: Vec<TransformTargetSummary>,
    /// **Regen-class** model-affecting changes that could not resolve to any
    /// minimal delivery unit (no BRAN/HANG/… ancestor) and have no reverse
    /// (`transform_targets`) even on ZONE/SITE containers.
    pub no_generation: u32,
    /// 这一窗会落几条**交付删除记录**（`datacenter_delete`，plan 2026-09-22 T4）：交付单元自身
    /// 被删或改位号各一条、按 `[refno, 老位号]` 去重，与执行体同一条渲染路数出来的。只是报告
    /// 口径——不改任何判定、不进 `dbnum + sesno` 执行边界；非 DESI 恒为 0。
    #[serde(default)]
    pub datacenter_delete_rows: usize,
    /// File-identity anomaly, if any (rollback/duplicate/etc.).
    pub anomaly: Option<FileAnomaly>,
    /// When `true` this `dbnum` is blocked (e.g. rollback/duplicate) and no data
    /// batch will be applied for it.
    pub blocked: bool,
    /// Confirmed execution rebuilds this file from scratch (first-import
    /// baseline). Three shapes land here (ADR-021): a file never imported, a
    /// wipes the dbnum before re-parsing), and a lying watermark
    /// (`applied_sesno > 0` with zero persisted rows).
    #[serde(default)]
    pub initialization_required: bool,
    /// 当前 MDB 声明了这个库，但当前项目目录里没有它的文件。
    /// 文件多半在别的项目目录里——AvevaMarineSample 的 MDB `/ALL` 声明的 29 个
    /// DESI 里有 9 个是 AvevaCatalogue 的模板与标准库（`acp7009_0001` 那一批），
    #[serde(default)]
    pub not_in_project: bool,
    /// 预览时刻的统一双水位判决；它描述现状，不预言确认执行后的结果。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_verdict: Option<String>,
    /// 预览时已经一致时的追平挂钟时刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_caught_up_at: Option<String>,
}

/// Full read-only preview of a project's pending manual update.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManualUpdatePreview {
    pub project: String,
    /// 本期执行范围是照哪个 MDB 解的（带前导 `/`）。范围既然由 MDB 定，界面就得
    /// 说得出自己看的是哪个 MDB 的范围——服务端与客户端各有一份 `mdb_name` 配置，
    #[serde(default)]
    pub mdb: String,
    pub dbnums: Vec<DbnumPreview>,
    /// Cross-project DICT/CATA candidates hidden by explicit project priority.
    #[serde(default)]
    pub shadowed: Vec<ShadowedCandidate>,
    /// Non-fatal per-file scan issues (unreadable header, collect error, …).
    pub warnings: Vec<String>,
    /// `true` when there is nothing pending to show (no sessions, no anomalies).
    /// 「待重试的模型单元」那一格随 pending 表退了（ADR-072 D5）：模型欠账由 `/dbnums`
    pub up_to_date: bool,
}

/// `GET /dbnums` 的一行：登记状态 + 文件异常 + 阻断/排除/够不着标志。
#[derive(Debug, Clone, Default, Serialize)]
pub struct DbnumStatus {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub file_latest_sesno: i32,
    pub applied_sesno: i32,
    pub initialized: bool,
    /// 五种文件异常之一（会话号回退 / 路径迁移 / 类型变化 / 同号重复 / 文件缺失）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anomaly: Option<FileAnomaly>,
    /// 阻断：不入队、不应用，水位不动。五种异常里只有路径迁移不阻断。
    pub blocked: bool,
    /// 排除在本期执行范围之外：类型不对，或者不在当前 MDB 声明的 DESI 名单里
    /// （ADR-0013 之后范围由 MDB 定）。与阻断不是一回事，界面上不许合成一行
    pub excluded: bool,
    /// 为什么被排除（[`Exclusion::reason`] 的代号）；没被排除时是 `null`。`/dbnums` 两种形态
    /// 同一个谓词、同一套代号（2026-11-11）。
    pub excluded_reason: Option<&'static str>,
    /// 同一件事说给人听的那一句（与跳过日志、回执 `warnings` 里的是同一句）。
    pub excluded_detail: Option<String>,
    /// 当前 MDB **声明了**这个库，但当前项目目录里没有它的文件。
    /// 「不在当前 MDB 声明的名单里」。判定与 `DbnumPreview.not_in_project` 同源：
    /// 在 MDB 声明的 DESI 名单里、既没登记过也没扫到。不阻断也不执行。
    #[serde(default)]
    pub not_in_project: bool,
    /// 数据水位与模型水位的统一判决。整体缺席 = 本次取数失败，见 `warnings`。
    #[serde(flatten)]
    pub model: Option<crate::runtime_exec::dbnum_consistency::VerdictColumns>,
    /// 写入标记（ADR-072 D1，spec §4.7）：这个库有没有一次没写完的任务。它不回答「欠什么」
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_state: Option<WriteStateColumns>,
    /// durable 侧的房间就绪承诺（ADR-073 D14，spec §4.7）：这个库的房间边整库对齐到哪一代。
    /// 它是「`e3d.room.lookup` 为什么对这个库回 `not_computed`」的唯一出处——库上没盖过那一格、
    /// 整格缺失 = 非 DESI 行，或读不到水位行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_alignment: Option<RoomAlignmentColumns>,
}

/// `/dbnums` 每行 `room_alignment` 格的形状（spec §4.7；ADR-073 D14）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomAlignmentColumns {
    /// 库上那一格（`dbnum_watermark.model_room_generation`）。`null` = 从没整库对齐过
    /// （旧行、关着开关生成的、或一路只有普通增量窗口——它们按 D14 不盖这一格）。
    pub generation: Option<String>,
    /// 此刻本进程常驻房间模型这一代。`null` = 房间体制此刻说不出代号（开关关着 / 还在装 / `Blocked`）。
    pub resident_generation: Option<String>,
    /// 两者同一代且形态落盘——为真时 `e3d.room.lookup` 对这个库的根答得出 `ready_*`，
    /// 哪怕进程内一条 ACK 都没有。判据与那一层共用一处（`query_service`）。
    pub current: bool,
    /// 库上那一格盖章之后本库有根按哪几代写过边（`dbnum_watermark.model_room_stray_generations`，ADR-073 F3 落库）：
    /// 非空 = 下一个任务欠一次房间重算（点名 / 整库），盖章即清。空时不出这一格——形状对既有读者不变。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stray_generations: Vec<String>,
}

/// `/dbnums` 每行 `write_state` 格的形状（spec §4.7 的字段表）。`dbnum` 是行主键、不重复出；
/// 库里的 `updated_at` 是写入时刻的运维痕迹，不进契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteStateColumns {
    /// `writing` | `finished`。
    pub status: String,
    /// 本次任务的起点 S：崩溃后回退删 `sesno > S` 的痕迹、三水位退回它。
    pub start_sesno: i32,
    /// 目标 T：回退之后按 S→T 重排。
    pub end_sesno: i32,
    /// `initialize` | `apply_window` | `model_only` | `room_only` | `reinitialize`。
    pub intent: &'static str,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl From<aios_increment::write_state::WriteState> for WriteStateColumns {
    fn from(state: aios_increment::write_state::WriteState) -> Self {
        Self {
            status: state.status,
            start_sesno: state.start_sesno,
            end_sesno: state.end_sesno,
            intent: state.intent.as_str(),
            started_at: state.started_at,
            finished_at: state.finished_at,
        }
    }
}

/// [`AiosDBManager::dbnum_statuses`] 的整体结果。
#[derive(Debug, Clone, Default, Serialize)]
pub struct DbnumStatusReport {
    pub dbnums: Vec<DbnumStatus>,
    pub warnings: Vec<String>,
}

/// 一个库被排除在本期执行范围之外的原因（`/dbnums` 的 `excluded_reason` / `excluded_detail`，spec §4.7）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    /// 代号，五选一：
    /// - `watch_dbnums`：监听名单（`DbOption.toml` 的 `watch_dbnums` / `serve --watch-dbnum`）没点它；
    /// - `debug_dbnum`：`--debug-dbnum` 调试限定没点它；
    /// - `not_declared_by_mdb`：当前 MDB 没声明这个设计库，`extra_element_dbnums` 补充名单里也没有；
    /// - `db_type_not_ingested`：这种库类型不参与增量摄入（登记行没有类型也落在这一档）；
    /// - `foreign_project`：别的项目的库（库号只在项目内唯一，本库按库号做键）。
    pub reason: &'static str,
    /// 说给人听的那一句：与跳过日志同一个出处（[`skip_reason`]），名单与它的来源都在里面。
    pub detail: String,
}

/// 已知 [`in_scope_with`] 判了「不进」，说出是哪一道门。
pub(crate) fn exclusion_of(
    increment: &IncrementHost,
    scope: &UpdateScope,
    db_type: &str,
    dbnum: u32,
) -> Exclusion {
    // 监听 / 调试限定只收窄 watcher 自己扫出来的活，对按库号点名的不设限范围不生效（同 `in_scope_with`）。
    let gated = !scope.is_unrestricted();
    let reason = if gated && !watch_scope_admits(increment, db_type, dbnum) {
        "watch_dbnums"
    } else if gated && !debug_scope_admits(increment, db_type, dbnum) {
        "debug_dbnum"
    } else if scope.admits(db_type, dbnum) {
        "foreign_project"
    } else if matches!(db_type, "DESI" | "ISOD") {
        "not_declared_by_mdb"
    } else {
        "db_type_not_ingested"
    };
    let detail = if reason == "foreign_project" {
        format!(
            "别的项目的库，不进本库的数据域: 类型={db_type}, 编号={dbnum}\
             （库号只在项目内唯一，本库的状态层按库号做键）"
        )
    } else {
        skip_reason(increment, scope, db_type, dbnum)
    };
    Exclusion { reason, detail }
}

