//! 数据批次的唯一消费者（ADR-011 §2/§6/§7/§8；rollout 第三节）。
//! 一个进程有且只有一个 worker（派发器），**无条件 spawn、不分 sync_live**：合流
//! ADR-011 2026-08-09 修订：`data_batch_workers > 1` 时派发器最多让 N 个批次在飞
//! ——那条并发只论证过稳态 DESI 暂存窗口。ADR-056 退役暂存后数据批次一律独占
//! （spec 035 D10-A），派发门的空间收敛仍经 [`DATA_COMMIT_SERIAL`] 一次一个；
//! 放开稳态 DESI 直写并发见 D10-B。
//! 执行体复用 [`AiosDBManager::execute_one_dbnum`]（rollout 第九节第 6 条）：

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use aios_core::options::DbOption;
use chrono::Local;
use futures::FutureExt;
use serde::Serialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::runtime_exec::batch_failure_log::REASON_FROM_UNITS;
use crate::runtime_exec::increment_host::{
    BatchIntent, DataPhase, DiscoveredBatch, FrozenBatch, IncrementHost, PhaseBlocker, TracePoint,
};
use crate::runtime_exec::manual_update::{
    BatchStatus, DataBatchResult, FileCandidate, ManualUpdateEvent, ManualUpdateProgress,
    ManualUpdateStatus, ModelUnitResult, UnitGenStatus, UnitKind, UnitTask,
    aggregate_manual_status, include_model_side_effect_failure, merge_unit_worklist,
};
use crate::model_domain::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::store_ops::task_registry::{TaskRegistry, TaskState, TaskStep};
use crate::runtime_exec::db_manager_host::AiosDBManager;
use crate::runtime_exec::task_end::commit_batch_end_on as commit_task_end_on;

use aios_increment::model_completion::{ModelExecution as ExecutionState, ModelPendingReason, ModelScope, ModelWork};

mod completion;
use completion::TaskCompletion;
mod runner;
pub use crate::runtime_exec::increment_host::{BatchFailurePeek, ParkCause};
pub use crate::runtime_exec::task_context::worker_liveness;
pub use runner::{DataBatchTaskResult, drain_queue_until_empty, ensure_batch_worker};
#[allow(unused_imports)]
pub(crate) use crate::runtime_exec::task_context::*;
#[allow(unused_imports)]
pub(crate) use crate::runtime_exec::increment_host::*;
#[allow(unused_imports)]
pub(crate) use runner::*;

pub(crate) async fn execute_frozen_batch(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    cand: FileCandidate,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
) -> DataBatchTaskResult {
    // ADR-073 D3: a leftover marker does not trigger sesno rollback. Convert
    // this already-frozen batch in place so the ordinary Reinitialize path
    // performs the wipe at the destructive-action boundary.
    let _task_in_flight = lock_dbnum_task(job.dbnum).await;
    let mut effective_job = job.clone();
    let prior_marker = match aios_increment::write_state::load_on(env.db, job.dbnum).await {
        Ok(marker) => marker,
        Err(error) => {
            let message = format!(
                "dbnum={} 写入标记读取失败，本批不执行：无法证明库里没有未完成写入: {error:#}",
                job.dbnum
            );
            log::error!("{message}");
            warnings.push(message);
            return failed_window_result(job, warnings, "写入标记读取失败：本批不写库");
        }
    };
    effective_job.verify_write_state(prior_marker.as_ref());
    if let Some(marker) = prior_marker.filter(|marker| marker.is_writing()) {
        let note = format!(
            "dbnum={} 上一次任务死在写库中途（intent={} {}→{}），本批转 Reinitialize 整库重建",
            job.dbnum, marker.intent.as_str(), marker.start_sesno, marker.end_sesno,
        );
        println!("{note}");
        warnings.push(note);
    }
    let job = &effective_job;

    // issue #16：收口硬前置缺失时，老形态是整个窗口（房间预载、目录闭包、模型
    if cand.db_type.eq_ignore_ascii_case("DESI") && job.intent != BatchIntent::ModelOnly {
        use crate::runtime_exec::increment_pipeline::{
            FinalizePreflight, desi_finalize_preflight_on,
        };
        match desi_finalize_preflight_on(env.db).await {
            FinalizePreflight::Ready => {}
            FinalizePreflight::Missing(reason) => {
                let message = format!(
                    "数据批次 dbnum={} DESI 收口预检未通过，本批不执行: {reason}",
                    job.dbnum
                );
                log::error!("{message}");
                eprintln!("{message}");
                warnings.push(message);
                return failed_window_result(
                    job,
                    warnings,
                    "DESI 收口预检未通过：收口依赖的 SurrealDB 函数缺失",
                );
            }
            FinalizePreflight::Unverified(reason) => {
                warnings.push(format!("DESI 收口预检未能核实（不阻断执行）: {reason}"));
            }
        }
    }

    // ADR-056：稳态增量只有一条路径——直写持久层（kv-mem 暂存窗口已退役）。冻结点的
    // 路由形状仍留一条追踪供 ops 工具按 `route` 字段对账，值只剩一个。
    mgr.increment.debug_trace(TracePoint::Freeze, job.dbnum, || {
        serde_json::json!({
            "stage": "route_shape",
            "task_id": job.task_id,
            "start_sesno": job.start_sesno,
            "frozen_end_sesno": cand.file_latest_sesno,
            "route": "direct",
        })
    });
    // 会话预算可能把本批截短，而 `cand` 随后被移进执行体：右端在这里留一份，
    let file_latest_sesno = cand.file_latest_sesno;

    // 普通任务在预检后开工。清库任务要等到持有两把写锁、圈定删除范围后才开工。
    let (write_intent, write_start_sesno) = write_marker_window(job);
    let verification = crate::increment_verification::freeze(
        env, job, cand.frozen.as_ref(), &mgr.increment,
    ).await;
    if verification.is_err() {
        warnings.push("RVM 校核策略或监控范围不可读，无法确认本批是否应核".into());
    }
    let scope = verification.as_ref().ok().and_then(|s| s.as_ref())
        .map(|_| std::sync::Mutex::new(Default::default()));
    let env = TaskEnv {
        verification_scope: scope.as_ref(),
        ..env
    };
    let preflight = if job.intent == BatchIntent::ModelOnly {
        None
    } else {
        match crate::runtime_exec::manual_update::ManualUpdateService::preflight_one_dbnum(
            env, &job.project, &cand, job.reinit_cause,
        ).await {
            Ok(checked) => Some(checked),
            Err(error) => {
                let message = format!("dbnum={} 冻结源或水位预检失败，未开工: {error:#}", job.dbnum);
                warnings.push(message.clone());
                if let Some(result) = handoff_before_write(env, &mgr.increment, job, &error, cand.frozen.clone(), warnings).await {
                    return result;
                }
                return failed_window_result(job, warnings, &message);
            }
        }
    };
    // Recheck under the per-library task lock before replacing the last
    // successful marker or retiring the tree. A failed probe takes the
    // regular path, including its existing data-support error handling.
    if plain_data_window(job)
        && let Some(checked) = &preflight
        && checked.already_covered_on(env).await.unwrap_or(false)
    {
        println!("[增量] dbnum={} 数据和模型已覆盖到 {file_latest_sesno}，保留原写入标记", job.dbnum);
        return DataBatchTaskResult {
            project: job.project.clone(),
            status: ManualUpdateStatus::UpToDate,
            batch: None,
            units: Vec::new(),
            warnings: std::mem::take(warnings),
            model_progress: Default::default(),
            model_verdict: None,
            model_caught_up_at: None,
            remainder_task_id: None,
            rvm_verification: None,
            model_execution: Default::default(),
            source_handoff: None,
            keep_marker: false,
            model_phase: ModelPhase::Skipped,
            room_recompute: None,
            room_generation_at_start: None,
            room_calculator: None,
            consumed_handoff_generation: None,
        };
    }
    registry.set_stage(&job.task_id, "write_marker");
    let reinitialized = if let Some(checked) = &preflight {
        let _data_write = mgr.increment.begin_data_write(job.dbnum);
        match crate::runtime_exec::manual_update::ManualUpdateService::begin_reinitialization(
            env, &cand, checked,
        ).await {
            Ok(Some(note)) => {
                println!("{note}");
                warnings.push(note);
                true
            }
            Ok(None) => false,
            Err(error) => {
                let message = format!("dbnum={} 重初始化清库未完成: {error:#}", job.dbnum);
                warnings.push(message.clone());
                return failed_window_result(job, warnings, &message);
            }
        }
    } else {
        false
    };
    let opened = if reinitialized {
        Ok(())
    } else if job.intent == BatchIntent::ApplyWindow {
        aios_increment::write_state::begin_window_on(
            env.db, job.dbnum, write_start_sesno, file_latest_sesno, &job.task_id,
        ).await
    } else {
        aios_increment::write_state::mark_writing_on(
            env.db, job.dbnum, write_start_sesno, file_latest_sesno, write_intent,
        ).await
    };
    if let Err(error) = opened {
        let message = format!(
            "dbnum={} 写入标记未落，本批不执行（没有标记就没有崩溃出路，ADR-072 W1）: {error:#}",
            job.dbnum
        );
        log::error!("{message}");
        warnings.push(message);
        return failed_window_result(job, warnings, "写入标记未落：本批不写库");
    }
    if job.intent == BatchIntent::ModelOnly
        && let Some(target) = crate::runtime_exec::model_refresh::test_hook_var("AIOS_TEST_INTERRUPT_MODEL_WRITE")
        && target == format!("{}/{}", job.dbnum, file_latest_sesno)
    {
        println!("[测试钩] dbnum={} model_only writing 已落库 end={file_latest_sesno}", job.dbnum);
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    // 执行体里初始化断库停下（不清库的出口）会让这个数多一，收尾据此不发那几笔（T308）。
    let link_lost_stops_before = crate::versioned_db::baseline_ingest::link_lost_stops(job.dbnum);
    let body_started = std::time::Instant::now();
    let mut result = if job.intent == BatchIntent::ModelOnly {
        execute_model_only_body(env, mgr, registry, job, cand, progress, warnings, Vec::new()).await
    } else {
        execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings, preflight.expect("数据批次已预检")).await
    };
    let body_ms = body_started.elapsed().as_millis();

    if result.source_handoff.is_some() || result.keep_marker {
        // Never close a restored or unconfirmed marker via the normal task tail.
        return result;
    }
    if reinitialized && result.batch.as_ref().is_none_or(|b| b.status != BatchStatus::Applied) {
        result.warnings.push("清库后基线未提交，跳过普通收尾，保留恢复标记".to_owned());
        return result;
    }
    let committed_end_sesno = if job.intent == BatchIntent::ModelOnly
        || (result.batch.is_none() && result.model_phase.awaits_durable(&job.db_type))
    {
        Some(file_latest_sesno)
    } else {
        result
            .batch
            .as_ref()
            .filter(|batch| batch.status == BatchStatus::Applied)
            .map(|batch| batch.end_sesno)
    };
    if let Some(committed_end_sesno) = committed_end_sesno
        && committed_end_sesno < file_latest_sesno
    {
        result.remainder_task_id = requeue_window_remainder(
            &mgr.increment,
            job,
            committed_end_sesno,
            file_latest_sesno,
        );
        if let Some(task_id) = &result.remainder_task_id {
            result.warnings.push(format!(
                "本批只应用到 sesno {committed_end_sesno}（文件最新 {file_latest_sesno}），余量由任务 {task_id} 继续"
            ));
        } else {
            if result.status != ManualUpdateStatus::Failed {
                result.status = ManualUpdateStatus::Partial;
            }
            result.warnings.push(format!(
                "本批只应用到 sesno {committed_end_sesno}（文件最新 {file_latest_sesno}），未确认余量入队，需要重扫"
            ));
        }
    }

    let initialization_closed_task = result.model_phase == ModelPhase::ClosedByInitialization;
    let stopped_on_link_loss = link_loss_stopped_batch(
        initialization_closed_task,
        link_lost_stops_before,
        crate::versioned_db::baseline_ingest::link_lost_stops(job.dbnum),
    );

    if result.model_phase.awaits_durable(&job.db_type) {
        result.check_model_plan();
    }
    if !result.model_execution.transfers.unresolved.is_empty() && result.model_phase.awaits_durable(&job.db_type) {
        result.status = status_after_link_lost_task_end(result.status);
        result.model_progress.model_execution = Some(ExecutionState::Incomplete);
        result.model_progress.model_pending_reason = Some(ModelPendingReason::RootFailure);
        result.warnings.push(format!("旧根 OWNER 无法核实，保留模型缺口: {:?}",
            result.model_execution.transfers.unresolved));
    }
    let round_complete = batch_round_complete(
        committed_end_sesno,
        file_latest_sesno,
        result.status,
        &result.units,
    ) && result.model_progress.complete();
    // 模型收尾（ADR-076 D2 / D5 / D6；增量路计划 D1–D3）：本任务单元清单里的根**全部拿到 durable
    // write-behind，栅栏立刻放行，两档走同一段代码。刷不进去有预算（[`DURABLE_FLUSH_BUDGET`]）：
    // Partial、水位不盖。任务只等，不替 worker 写（第二个写者在热库上实测撞冲突）。只有 DESI 才有模型可收。
    // 栅栏与「追平」解耦（2026-09-18 审核 P1）：模型半边只要跑过（DESI、非初始化编排），本任务就等自己
    // 没追平**。这一段从前整个躲在 `round_complete` 后面：截断窗口（预算拆窗，余量排回队列）照样跑了模型
    // 半边，却一根不等——write-behind 里判死的根没人记账、不进 chasing、不逐出投影；余量批以 committed_end
    let mut model_outcome: Option<aios_increment::task_end::TaskModelOutcome> = None;
    let mut room_cleanup = None;
    let mut end_time: Option<String> = None;
    let mut flush_note = String::new();
    let flush = if result.model_phase.awaits_durable(&job.db_type) {
        registry.set_stage(&job.task_id, "durable_pending");
        let flush_started = Instant::now();
        let flush = await_units_durable(registry, job, &result.units).await;
        // 已知失败仍交给弃根流程结算；只有声称全成却对不上身份的结果没有资格参与收尾。
        let verified = !flush.all_acked() || acknowledges_generated_roots(&result.units, &flush);
        if !flush.all_acked() {
            abandon_undurable_roots(job.dbnum, &flush, &mut result).await;
            result.model_progress.model_execution = Some(ExecutionState::Failed);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::NotDurable);
        } else if !verified {
            // 等待器只知道可解码的根，空失败表并不能证明它收到了全部生成回执。
            result.status = status_after_link_lost_task_end(result.status);
            result.model_progress.model_execution = Some(ExecutionState::Failed);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::NotDurable);
            result.warnings.push("模型刷盘 ACK 与生成根身份不符，保留模型缺口".into());
        }
        flush_note = format!(
            " 刷盘={}/{} 放弃={} 等待={}ms",
            flush.acked.len(),
            flush.acked.len() + flush.blocked.len() + flush.exhausted.len(),
            flush.blocked.len() + flush.exhausted.len(),
            flush_started.elapsed().as_millis()
        );
        verified.then_some(flush)
    } else {
        None
    };
    let retired = if flush.is_some() {
        retire_newly_abandoned_roots(mgr, &mut result).await
    } else {
        RetiredRoots::new()
    };
    if let Some(flush) = flush.as_ref().filter(|_| round_complete) {
        end_time = result
            .batch
            .as_ref()
            .and_then(|batch| batch.end_sesno_time.clone());
        // 整库房间重算（`RoomOnly`，d-819 / ADR-073 D13）：本窗碰了房间定义族 / 开工前对齐换了房间代号
        // → 用本库全部根的现有几何重写两张房间边。放在刷盘之后：本批根的模型行与边已在库里，此刻本库
        let room_recompute = result.room_recompute.clone()
            .filter(|_| !crate::room::pending::pending(job.dbnum));
        // 定向那一路复用本任务开工冻的那台计算器（H1，2026-09-19）；整库那一路照旧收尾新冻。
        let task_rooms = result.room_calculator.clone();
        let room_verdict = match room_recompute {
            Some(request) if flush.all_acked() => {
                registry.set_stage(&job.task_id, "rooms");
                let before = crate::room::reverse::pending(job.dbnum);
                let verdict = run_room_recompute(
                    env,
                    job,
                    &request,
                    task_rooms.as_ref(),
                    &mut result,
                    file_latest_sesno,
                )
                .await;
                room_cleanup = RoomCleanup::after_recompute(&verdict, &request.scope, before);
                Some(verdict)
            }
            _ => None,
        };
        // 两句分开问：算齐了没有 → 水位；覆盖整库了没有 → durable 侧对齐代号（D14）。投影只装本进程
        let rooms_ok = room_verdict
            .as_ref()
            .is_none_or(RoomRecomputeVerdict::rooms_ok);
        let recomputed_library_generation = room_verdict
            .as_ref()
            .and_then(RoomRecomputeVerdict::library_generation);
        // 库级目录落款（ADR-079）：只有目录级联排的 / 整库重排的 ModelOnly 有资格说，随收尾那一笔
        let evidence = &result.model_execution.catalogue;
        let observed = evidence.observations(result.units.iter()
            .filter(|u| u.status == UnitGenStatus::Generated)
            .map(|u| u.root_refno.as_str()));
        let catalogue_sessions = observed.as_ref()
            .and_then(|versions| task_catalogue_stamps(job, result.model_phase, &result.units, versions));
        let room_generation = if matches!(room_verdict, Some(RoomRecomputeVerdict::PartialCoverage)) {
            // 旧代号可能和常驻代号相同；沿用它会让下一轮看不到这次欠账。
            aios_increment::task_end::RoomGenerationStamp::Cleared
        } else {
            task_room_generation_stamp(
                result.model_phase,
                recomputed_library_generation,
                result.room_generation_at_start.as_deref(),
            )
        };
        let mut outcome = model_outcome_of(flush, catalogue_sessions, room_generation);
        if outcome.all_roots_ok && rooms_ok && observed.is_some()
            && let Err(error) = crate::runtime_exec::projection_removal::retire_transferred_roots(
                env.db, job.dbnum, &result.model_execution.transfers, &flush.acked,
            ).await
        {
            result.status = ManualUpdateStatus::Partial;
            result.model_progress.model_execution = Some(ExecutionState::Failed);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::NotDurable);
            result.warnings.push(format!("旧根身份退役失败，保留模型缺口: {error:#}"));
            outcome.all_roots_ok = false;
            outcome.catalogue_sessions = None;
            outcome.room_generation = aios_increment::task_end::RoomGenerationStamp::Untouched;
        }
        if observed.is_none() && outcome.all_roots_ok {
            result.warnings.push("模型实际目录输入不完整，保留模型缺口，不能按请求版本盖章".into());
            result.model_progress.model_execution = Some(ExecutionState::Failed);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::RootFailure);
            result.status = ManualUpdateStatus::Partial;
            outcome.all_roots_ok = false;
            outcome.catalogue_sessions = None;
            outcome.room_generation = aios_increment::task_end::RoomGenerationStamp::Untouched;
        }
        outcome.whole_library = result.model_phase == ModelPhase::WholeLibrary;
        if !outcome.whole_library {
            outcome.catalogue_observations = observed.unwrap_or_default();
        }
        if !rooms_ok {
            result.model_progress.model_execution = Some(ExecutionState::Failed);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::RoomFailure);
            result.status = status_after_link_lost_task_end(result.status);
            outcome.all_roots_ok = false;
            outcome.catalogue_sessions = None;
            outcome.room_generation =
                aios_increment::task_end::RoomGenerationStamp::Untouched;
        }
        model_outcome = Some(outcome);
    }

    // 单元回执的房间「后」（GitHub #71）在栅栏之后拍：本任务发出去的房间边——刷盘时重算的、随模型行落的——
    // 没等栅栏的任务（非 DESI / 初始化编排）单元清单里本来就没有 `rooms_before`，这里空转。
    if result.units.iter().any(|unit| unit.rooms_before.is_some()) {
        registry.set_stage(&job.task_id, "rooms_after");
    }
    if crate::room::pending::pending(job.dbnum) {
        for unit in &mut result.units {
            unit.rooms_before = None;
            unit.rooms_after = None;
        }
    } else {
        snapshot_rooms_after(env, &mut result.units).await;
    }

    // 设备派生量（`cal_equi` 的 world transform、`nearest_relate` 的最近楼板）跟房间「后」同一个理由放在
    // 栅栏之后：子件 aabb 随模型行由 write-behind 刷盘，`run_unit_worklist` 收尾那一刻库上还是旧值。按全部
    // `Failed`，不会混进来。没等栅栏（非 DESI / 初始化编排）不算：库里的模型行未必是这一版。
    if flush.is_some() && crate::options::incremental_cal_equip_enabled() {
        refresh_equip_derived(registry, job, &mut result).await;
    }

    // 收尾那一笔（ADR-076 D5；增量路计划 D4）：`model_sesno` + 写入标记 `finished`，
    // 一个写者、一笔事务。`applied_sesno` 不在这里——它由数据尾事务在模型阶段之前盖（ADR-056 D1 /
    // 队列里）、非 DESI、或模型没跑时 `model` 为 `None`，没全成时 `all_roots_ok: false`：这一笔只收
    // 标记、记根观测，水位那一格原地。ModelOnly 与 `mem` 档走的也是这一段。
    let link = crate::sul_db_link::LinkHandle::process();
    let (verification, mut check) = match verification {
        Ok(frozen) => {
            let receipt = frozen.as_ref().map(|f| f.receipt(job, committed_end_sesno));
            (frozen, receipt)
        }
        Err(site) => (None, Some(crate::increment_verification::Receipt::unknown(
            site, job.dbnum, committed_end_sesno,
        ))),
    };
    let mut verification_job = None;
    let completion = if stopped_on_link_loss {
        result.status = status_after_link_lost_task_end(result.status);
        if result.model_progress.model_scope.is_some() {
            result.model_progress.model_pending_reason = Some(ModelPendingReason::CommitUnconfirmed);
            result.model_progress.model_watermark_advanced = None;
        }
        registry.set_stage(&job.task_id, "task_end");
        let why = result
            .batch
            .as_ref()
            .and_then(|batch| batch.message.clone())
            .unwrap_or_else(|| format!("dbnum={} 初始化断库停下", job.dbnum));
        result.warnings.push(format!(
            "收尾那一笔不发，写入标记留 writing。{}。{why}",
            completion::RECOVERY_NOTE
        ));
        TaskCompletion::LinkLost
    } else if !initialization_closed_task {
        registry.set_stage(&job.task_id, "task_end");
        // ADR-092 D1：本任务的模型左端——窗口批取 `execute_one_dbnum` 随批次带回的计划
        // 基线（数据窗左端与 `model_sesno` 取小），ModelOnly 等无窗批回退到入队声明的
        let model_base_sesno = result
            .batch
            .as_ref()
            .and_then(|batch| batch.model_base_sesno)
            .or(job.model_start_sesno)
            .or_else(|| (job.intent != BatchIntent::ModelOnly && result.batch.is_none())
                .then_some(file_latest_sesno));
        let task_link = &link;
        let outbox = verification.and_then(|mut frozen| {
            if let Some(scope) = env.verification_scope {
                let mut scope = scope
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                frozen.include(std::mem::take(&mut *scope));
            }
            frozen.outbox(job, committed_end_sesno, &result)
        });
        if let (Some(receipt), Some(ticket)) = (&mut check, &outbox) {
            receipt.job_key = Some(ticket.job_key.clone());
        }
        let missed = std::sync::atomic::AtomicBool::new(false);
        let mut first = true;
        let finished = completion::finish(
            aios_increment::task_end::TaskEnd {
                dbnum: job.dbnum,
                target_sesno: file_latest_sesno,
                data: None,
                target_time: end_time,
                model: model_outcome,
                model_base_sesno,
            },
            &mut result.model_progress,
            &mut result.status,
            &mut result.warnings,
            |end, step| {
                // The marker-only fallback must never publish a verification ticket.
                let publish = outbox.as_ref().filter(|_| std::mem::take(&mut first));
                let missed = &missed;
                async move {
                    let message = format!("dbnum={} {step}", end.dbnum);
                    let mut ticket = publish;
                    loop {
                        let result = crate::sul_db_link::on_link(
                            task_link, &message, commit_task_end_on(env.db, &end, ticket),
                        ).await;
                        if ticket.is_none() || !result.as_ref().is_err_and(|e|
                            e.is::<aios_increment::task_end::VerificationWriteRolledBack>())
                        {
                            return result;
                        }
                        // Only a positively rolled-back ticket write can retry the full tail.
                        missed.store(true, std::sync::atomic::Ordering::Relaxed);
                        ticket = None;
                    }
                }
            },
        )
        .await;
        if missed.load(std::sync::atomic::Ordering::Relaxed) {
            let why = "校核登记已回滚，原任务单独收尾；请核对本批漏登";
            result.warnings.push(why.into());
            if let Some(receipt) = check.as_mut() {
                receipt.reason = Some(why.into());
            }
        } else if finished.committed() {
            verification_job = outbox;
        }
        finished
    } else {
        // 初始化已在双写道汇合处提交水位和标记（ADR-077）。
        TaskCompletion::Committed
    };

    if !initialization_closed_task {
        result.model_execution.stamped = completion == TaskCompletion::ModelStamped;
        if result.model_execution.stamped {
            for old in result.model_execution.transfers.moved.keys() {
                crate::model_domain::model_root_ledger::forget_root(job.dbnum, *old);
            }
        }
        if let Some(cleanup) = room_cleanup {
            cleanup.after_commit(job.dbnum, completion);
        }
    }

    if let Some(receipt) = check.filter(|_| !initialization_closed_task) {
        result.record_verification(receipt, completion.committed(), flush.as_ref().is_some_and(|f| f.all_acked()));
    }

    // 最终任务回执的双水位判决：水位读**镜像**（收尾那一笔落库后作废过那一格），根普查用
    if job.db_type.eq_ignore_ascii_case("DESI") && completion.can_read_verdict() {
        match crate::sul_db_link::on_link(
            &link,
            &format!("dbnum={} 双水位判决读", job.dbnum),
            crate::store_ops::dbnum_state::read_on(env.db, job.dbnum),
        )
        .await
        {
            Ok(Some(state)) => {
                let verdict = crate::runtime_exec::dbnum_consistency::task_verdict(
                    &state,
                    &result.units,
                    env.data_face,
                );
                if verdict.is_in_sync() && result.model_progress.model_pending_reason.is_some() {
                    result.model_verdict = Some("lagging".to_owned());
                    result.model_caught_up_at = None;
                } else {
                    result.model_verdict = Some(verdict.as_str().to_owned());
                    result.model_caught_up_at = verdict.caught_up_at().map(str::to_owned);
                }
            }
            Ok(None) => {}
            Err(error) => result.warnings.push(format!(
                "读取批次终态的双水位判决失败（不影响已提交数据）: {error:#}"
            )),
        }
    }

    let generated = result
        .units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .count();
    println!(
        "数据批次 阶段耗时 dbnum={} 交付单元={}（生成成功 {generated}）告警={}: 数据应用+模型生成={body_ms}ms{flush_note}",
        job.dbnum,
        result.units.len(),
        result.warnings.len()
    );
    for line in batch_warning_lines(job.dbnum, &result.warnings) {
        println!("{line}");
    }
    if let Some(ticket) = verification_job {
        crate::increment_verification::capture_committed(env.db.clone(), ticket, _task_in_flight);
    } else {
        drop(_task_in_flight);
    }
    if let Some(consumed_generation) = confirmed_handoff(&result, completion, flush.as_ref(), &retired)
        && let Err(error) = crate::model::cross_db_handoff::clear_pending_up_to_on(
            env.db,
            job.dbnum,
            consumed_generation,
        )
        .await
    {
        result.warnings.push(format!(
            "清理已完成的跨库交接记录失败 dbnum={} gen={consumed_generation}（下次对账幂等重试）: {error:#}",
            job.dbnum
        ));
    }
    if job.db_type.eq_ignore_ascii_case("DESI") {
        crate::room::recompute::trigger_immediate_debt_sweep();
    }
    result
}

/// 只有本次任务成功撤掉旧模型的根才算结清。账本里的 Refused 只说明生成失败。
type RetiredRoots = std::collections::BTreeSet<(u32, aios_core::RefnoEnum)>;

/// 目标库按同一代折根，未决元素不阻止已知根执行，但不能发放清账资格。
fn take_handoff(
    pending: Option<(u64, crate::model::cross_db_handoff::FoldedRoots, Vec<u32>)>,
    work: &mut ModelWork,
) -> (Option<u64>, Option<crate::model::cross_db_handoff::FoldedRoots>) {
    let Some((generation, folded, _)) = pending else {
        return (None, None);
    };
    let consumed = if folded.unresolved.is_empty() && generation != 0 {
        Some(generation)
    } else {
        work.pending = Some(ModelPendingReason::HandoffPending);
        None
    };
    (consumed, Some(folded))
}

/// 失败根由失败账本处理；成功根必须与 ACK 逐一对应，不允许缺项、重复或错库。
fn acknowledges_generated_roots(
    units: &[ModelUnitResult],
    flush: &crate::model::write_behind::RootsFlushOutcome,
) -> bool {
    if !flush.all_acked() {
        return false;
    }
    let mut acked: std::collections::HashSet<_> = flush.acked.iter().copied().collect();
    acked.len() == flush.acked.len()
        && units.iter().filter(|unit| unit.status == UnitGenStatus::Generated).all(|unit| {
            crate::model::service::parse_refno(&unit.root_refno).is_ok_and(|root| {
                aios_e3d_record::refno_route::refno_dbnum_of(root) == Some(unit.dbnum)
                    && acked.remove(&root)
            })
        })
        && acked.is_empty()
}

/// 精确代号只表示接到这批工作，提交、刷盘、暂扣和退役仍须逐项核实。
fn confirmed_handoff(
    result: &DataBatchTaskResult,
    completion: TaskCompletion,
    flush: Option<&crate::model::write_behind::RootsFlushOutcome>,
    retired: &RetiredRoots,
) -> Option<u64> {
    let generation = result.consumed_handoff_generation?;
    if generation == 0 || !completion.can_clear_handoff()
        || !flush.is_some_and(|f| acknowledges_generated_roots(&result.units, f))
        || result.model_progress.model_deferred_roots.unwrap_or(0) != 0
        || !matches!(result.model_progress.model_pending_reason, None | Some(ModelPendingReason::RootFailure))
        || result.remainder_task_id.is_some()
        || result.source_handoff.is_some()
        || result.keep_marker
        || !result.model_execution.transfers.unresolved.is_empty()
        || !result.matches_plan()
    {
        return None;
    }
    let eligible = match result.status {
        ManualUpdateStatus::Success => completion == TaskCompletion::ModelStamped
            && result.model_progress.complete(),
        ManualUpdateStatus::Partial => !retired.is_empty()
            && result.model_progress.model_pending_reason == Some(ModelPendingReason::RootFailure),
        _ => false,
    };
    (eligible && handoff_units_settled_for_clear(
        result.status, result.batch.as_ref(), &result.units, retired,
    )).then_some(generation)
}

fn handoff_units_settled_for_clear(
    status: ManualUpdateStatus,
    batch: Option<&DataBatchResult>,
    units: &[ModelUnitResult],
    retired: &RetiredRoots,
) -> bool {
    if batch.is_some_and(|b| b.status != BatchStatus::Applied) {
        return false;
    }
    let mut failures = units.iter().filter(|unit| unit.status == UnitGenStatus::Failed).peekable();
    match status {
        ManualUpdateStatus::Success => failures.peek().is_none(),
        ManualUpdateStatus::Partial => failures.peek().is_some()
            && failures.all(|unit| {
                crate::model_domain::model_root_ledger::parse_root(&unit.root_refno)
                    .is_some_and(|root| retired.contains(&(unit.dbnum, root)))
            }),
        _ => false,
    }
}

/// 一个批次跟在汇总行后面上运行日志的告警原文条数上限；多的只报个数，全文在任务回执里。
pub(crate) const BATCH_WARNINGS_LOGGED: usize = 5;

/// 汇总行只有告警条数，原文本来只进任务回执；这几行把原文也打上运行日志。行首写明 `[WARN]`：
pub(crate) fn batch_warning_lines(dbnum: u32, warnings: &[String]) -> Vec<String> {
    let mut lines: Vec<String> = warnings
        .iter()
        .take(BATCH_WARNINGS_LOGGED)
        .map(|warning| format!("[WARN] 数据批次告警 dbnum={dbnum}: {warning}"))
        .collect();
    if warnings.len() > BATCH_WARNINGS_LOGGED {
        lines.push(format!(
            "[WARN] 数据批次告警 dbnum={dbnum}: 另有 {} 条，见任务回执",
            warnings.len() - BATCH_WARNINGS_LOGGED
        ));
    }
    lines
}

/// 本任务单元清单里生成成功的根，解成 `RefNo`。`Regen` 与 `Transform` 都经 `publish` 登记
/// write-behind，一并等；解不出来的 refno 不等——它也不可能被登记过。
pub(crate) fn generated_roots(units: &[ModelUnitResult]) -> Vec<e3d_io::refno::RefNo> {
    units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .filter_map(|unit| crate::model::service::parse_refno(&unit.root_refno).ok())
        .collect()
}

/// 等本任务的根拿到 durable ACK（增量路计划 D1）。每次醒来把「刷盘 n / N」打到任务登记表（D6）：
pub(crate) async fn await_units_durable(
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    units: &[ModelUnitResult],
) -> crate::model::write_behind::RootsFlushOutcome {
    let roots = generated_roots(units);
    let dbnum = job.dbnum;
    let task_id = job.task_id.as_str();
    crate::model::write_behind::await_roots_durable_with_progress(
        dbnum,
        &roots,
        DURABLE_FLUSH_BUDGET,
        |acked, total| {
            registry.set_dependency_progress(
                task_id,
                "durable_pending",
                Some(dbnum),
                None,
                total as u64,
                acked as u64,
                0,
                DEPENDENCY_STALL_TIMEOUT.as_secs() as i64,
            );
        },
    )
    .await
}

/// 单元回执的 `rooms_after`（计划 2026-10-24 W1）在栅栏之后补（GitHub #71）：只给开工前拍到 `rooms_before` 的根拍，
/// 「前」「后」同一把尺子（都是 `unit_room_snapshot` 读库），两格同生共死——「后」没拍到（读失败）就把「前」也摘掉，
/// 回执里两格缺席、前端不画。为什么不能在 `run_unit_worklist` 收尾时拍：刚体前移 / 单元级发布的房间边由 write-behind
/// 刷盘时重算落库（`[model-write-behind] … room_recomputed`），整根重算的边也随模型行在刷盘那一笔里落；收尾那一刻
/// 库上还是旧边——L2 回放链 `ams8000-equi-room-cross` 732 窗的回执把 R224 → R124 的跨房位移报成「房间没变」，
/// 734 窗的 `rooms_before` 才看到换房。
pub(crate) async fn snapshot_rooms_after(env: TaskEnv<'_>, units: &mut [ModelUnitResult]) {
    let roots: Vec<String> = units
        .iter()
        .filter(|unit| unit.rooms_before.is_some())
        .map(|unit| unit.root_refno.clone())
        .collect();
    if roots.is_empty() {
        return;
    }
    let started = Instant::now();
    // 门与「前」快照同一套判据（同一批任务必须用同一份形态）：空表 / 根数上限 / 房间归属开关 /
    let gated = crate::model_domain::unit_room_snapshot::gate_skips(
        &roots,
        crate::options::room_membership(),
        env.data_face,
    );
    let rooms_after = if gated {
        std::collections::HashMap::new()
    } else {
        match crate::model_domain::unit_room_snapshot::snapshot_on(env.db, &roots).await {
            Ok(map) => map,
            Err(error) => {
                log::warn!("单元房间快照读失败，回执里不带房间前后: {error:#}");
                std::collections::HashMap::new()
            }
        }
    };
    let mut missing = 0usize;
    for unit in units.iter_mut().filter(|unit| unit.rooms_before.is_some()) {
        unit.rooms_after = rooms_after.get(&unit.root_refno).cloned();
        if unit.rooms_after.is_none() {
            unit.rooms_before = None;
            missing += 1;
        }
    }
    println!(
        "[单元快照] 刷盘后 根={} 房间 {}ms（拍到 {} 根，缺 {missing}）",
        roots.len(),
        started.elapsed().as_millis(),
        rooms_after.len()
    );
}

/// 本任务成功的根 → 受影响设备的派生量重算。失败只进 `warnings`：派生量是可重建的缓存，不该让任务失败，
pub(crate) async fn refresh_equip_derived(
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    result: &mut DataBatchTaskResult,
) {
    use crate::spatial::cal_model::equip_model;

    let roots = result
        .units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .map(|unit| aios_core::RefnoEnum::from(unit.root_refno.as_str()))
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return;
    }
    registry.set_stage(&job.task_id, "equip_derived");
    let started = Instant::now();
    let budget = equip_derived_budget();
    delay_before_equip_derived(job.dbnum).await;
    let scope = equip_model::EquipRefreshScope {
        deadline: Some(started + budget),
        library_scale: equip_model::library_scale_refresh(
            result.model_phase == ModelPhase::WholeLibrary,
            roots.len(),
        ),
    };
    let dbnum = job.dbnum;
    let task_id = job.task_id.as_str();
    let refreshed = equip_model::update_cal_equip_for_roots_with(&roots, scope, |done, total| {
        registry.set_dependency_progress(
            task_id,
            "equip_derived",
            Some(dbnum),
            None,
            total as u64,
            done as u64,
            0,
            DEPENDENCY_STALL_TIMEOUT.as_secs() as i64,
        );
        beat();
    })
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let mut run = equip_model::EquipDerivedRun {
        dbnum,
        task_id: job.task_id.clone(),
        roots: roots.len(),
        library_scale: scope.library_scale,
        elapsed_ms,
        budget_secs: budget.as_secs(),
        deferred: 0,
        failed: 0,
        error: None,
        finished_at: Local::now().to_rfc3339(),
    };
    match refreshed {
        Ok(outcome) => {
            run.deferred = outcome.deferred;
            run.failed = outcome.failed;
            println!(
                "[设备派生量] 根={} 口径={} 重算 {} 台 / 重连 {} 台 / 挂楼板 {} / 阀门 {}（挂 {}）/ 楼板牵连 边 {} 空间 {}{} / 失败 {} / 到期未算 {}{} {elapsed_ms}ms",
                roots.len(),
                if scope.library_scale {
                    "整库"
                } else {
                    "逐根"
                },
                outcome.refreshed,
                outcome.relinked,
                outcome.floors_linked,
                outcome.valves_refreshed,
                outcome.valves_linked,
                outcome.via_floors,
                outcome.via_floor_space,
                if outcome.floor_space_skipped {
                    "（整库口径未做）"
                } else {
                    ""
                },
                outcome.failed,
                outcome.deferred,
                if outcome.floors_skipped {
                    "（空间树未就绪，楼板边未动）"
                } else {
                    ""
                },
            );
            if outcome.failed > 0 {
                result.warnings.push(format!(
                    "设备 / 阀门派生量有 {} 个重算失败（旧值保留，可由手动重算回补）",
                    outcome.failed
                ));
            }
            if outcome.deferred > 0 {
                result.warnings.push(format!(
                    "设备派生量重算到期（{} s）：还有 {} 个设备 / 阀门 / 楼板没算，旧值保留，可由手动 update_cal_equip 回补",
                    budget.as_secs(),
                    outcome.deferred
                ));
            }
        }
        Err(error) => {
            run.error = Some(format!("{error:#}"));
            result.warnings.push(format!(
                "设备派生量重算未完成（旧值保留，可由手动重算回补）: {error:#}"
            ));
        }
    }
    equip_model::note_equip_derived_run(run);
}

/// [`EQUIP_DERIVED_BUDGET`]；测试钩 `AIOS_TEST_EQUIP_DERIVED_BUDGET_MS="<ms>"` 可调小（生产保护同
pub(crate) fn equip_derived_budget() -> Duration {
    crate::runtime_exec::model_refresh::test_hook_var("AIOS_TEST_EQUIP_DERIVED_BUDGET_MS")
        .and_then(|millis| millis.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(crate::spatial::cal_model::equip_model::EQUIP_DERIVED_BUDGET)
}

/// 测试钩：`AIOS_TEST_DELAY_EQUIP_DERIVED="<dbnum>:<ms>"`（或 `"*:<ms>"`）——设备派生量这一段开头睡 `<ms>` 毫秒，
/// 计入期限。只拉长时间、不改判据：回放用它断言面板此刻报 `equip_derived` 而不是 `durable_pending`，配合
pub(crate) async fn delay_before_equip_derived(dbnum: u32) {
    let Some(spec) =
        crate::runtime_exec::model_refresh::test_hook_var("AIOS_TEST_DELAY_EQUIP_DERIVED")
    else {
        return;
    };
    let Some((which, millis)) = spec.rsplit_once(':') else {
        return;
    };
    let Ok(millis) = millis.trim().parse::<u64>() else {
        return;
    };
    let which = which.trim();
    if (which == "*" || which.parse::<u32>().ok() == Some(dbnum)) && millis > 0 {
        println!(
            "[测试钩] dbnum {dbnum} 设备派生量前按 AIOS_TEST_DELAY_EQUIP_DERIVED 等 {millis} ms"
        );
        tokio::time::sleep(Duration::from_millis(millis)).await;
    }
}

/// 增量路计划 D3：预算用尽 / 判死的根的处置，四件一起——从 write-behind 队列摘掉（不再原地无限重试）、
/// 逐出投影（durable 才是真值，投影里那份没落成的新几何不该继续对外，读路落回库里的旧行）、
/// `applied_sesno` 早已同步落库、模型行按根幂等、没 ACK 的根账本上不是 `Generated`——收标记不会掩盖
pub(crate) async fn abandon_undurable_roots(
    dbnum: u32,
    flush: &crate::model::write_behind::RootsFlushOutcome,
    result: &mut DataBatchTaskResult,
) {
    let verdicts = flush_verdicts(flush);
    let roots = verdicts
        .iter()
        .map(|(root, _, _)| *root)
        .collect::<Vec<_>>();
    crate::model::write_behind::abandon_roots(dbnum, &roots);
    let store = crate::model::memory_store::ModelMemoryStore::global();
    for root in &roots {
        store.drop_cached_root(*root);
    }
    for (root_refno, noun, error) in mark_units_undurable(&verdicts, &mut result.units) {
        mark_generation_failed(
            dbnum,
            &root_refno,
            &noun,
            // 刷盘判决只带根与错误，各根生成瞄准的窗右端没跟到这里（派生 / 级联根取规划项的窗，
            0,
            &error,
            FailureEvidence::Circumstance,
        );
    }
    result.status = ManualUpdateStatus::Partial;
    result.warnings.push(format!(
        "dbnum={dbnum} {} 根没能刷进持久库（判死 {} / 预算用尽 {}），已放弃并逐出投影，这一版 model_sesno 不盖：{}",
        roots.len(),
        flush.blocked.len(),
        flush.exhausted.len(),
        verdicts
            .iter()
            .map(|(root, kind, error)| format!("{root} [{kind}] {error}"))
            .collect::<Vec<_>>()
            .join("；")
    ));
}

/// 本任务里失败、记完账是「已放弃」的根（ISSUE-029 判死），把它还留在库里与投影里的旧模型撤掉。
async fn retire_newly_abandoned_roots(
    mgr: &AiosDBManager,
    result: &mut DataBatchTaskResult,
) -> RetiredRoots {
    let service = crate::runtime_exec::on_demand_model::OnDemandModelService::new(mgr);
    retire_refused_roots(&result.units, &mut result.warnings, |root| {
        service.delete_model_subtree(root)
    })
    .await
}

async fn retire_refused_roots<Fut>(
    units: &[ModelUnitResult],
    warnings: &mut Vec<String>,
    mut delete: impl FnMut(aios_core::RefnoEnum) -> Fut,
) -> RetiredRoots
where
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    use crate::model_domain::model_root_ledger as ledger;

    let mut abandoned = std::collections::BTreeMap::new();
    for unit in units.iter().filter(|unit| unit.status == UnitGenStatus::Failed) {
        let Some(root) = ledger::parse_root(&unit.root_refno) else {
            continue;
        };
        if let Some(entry) = ledger::entry(unit.dbnum, root).filter(|entry| entry.is_refused()) {
            abandoned.insert((unit.dbnum, root), entry);
        }
    }
    let mut retired = RetiredRoots::new();
    for ((dbnum, root), entry) in abandoned {
        match delete(root).await {
            Ok(()) => {
                warnings.push(format!(
                    "dbnum={dbnum} 生成根 {root} 同一错误连败 {} 次已判死：旧模型已撤掉，修好之前这根没有模型：{}",
                    entry.failure_streak,
                    entry.error().unwrap_or_default()
                ));
                ledger::restore(dbnum, root, entry);
                retired.insert((dbnum, root));
            }
            Err(error) => warnings.push(format!(
                "dbnum={dbnum} 生成根 {root} 已判死，但旧模型没撤掉，下次重试时再撤: {error:#}"
            )),
        }
    }
    retired
}

/// 收尾段整库房间重算（[`run_room_only_recompute`]）的结论：两句话分开答——「算齐了没有」管
/// `model_sesno`，「覆盖整库了没有」管 durable 侧的对齐代号那一格（ADR-073 D14）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoomRecomputeVerdict {
    /// 本库 `DbSet@T` 的每一根都算齐了——投影里的按投影几何、不在投影里的按库上读回的几何（U1 第二半）：
    /// 水位可盖，`model_room_generation` 可盖成**这一代**——载荷就是重算那台计算器的 `resident_generation()`，
    WholeLibrary(String),
    /// 定向（反向传播，ADR-073 D13 反查，2026-09-17）：这一次换代的面板变化就是本库的全部欠账
    /// （`room::recompute::scope_for_task`），反查命中的每一根都算齐了、面板级处置也写了——库上每条边都与这一代
    Targeted(String),
    /// 算齐了、但说不了「整库」：`DbSet@T` 的根清单枚举不出来（覆盖面未知，只算了投影里的根——不在投影里的
    /// 说话，正是 D14 要挡的事。电平型触发（`room::recompute::library_alignment_owed`）按库上的事实在下一个
    PartialCoverage,
    /// 开关关着：没有房间可算，如实记一句；那一格由收尾的 `Cleared` 处置。
    Disabled,
    /// 算不齐（有根算不出 / 冻不出计算器 / 写库失败）：任务 `Partial`、`model_sesno` 不盖、那一格不动。
    Failed,
}

impl RoomRecomputeVerdict {
    /// 这一版 `model_sesno` 能不能盖（房间那一半没拖后腿）。
    pub(crate) fn rooms_ok(&self) -> bool {
        !matches!(self, Self::Failed)
    }

    /// 本任务说得了「这个库的房间边整库对齐到这一代」——是哪一代（重算那台计算器的代号）；说不了 = `None`。
    pub(crate) fn library_generation(&self) -> Option<&str> {
        match self {
            Self::WholeLibrary(generation) | Self::Targeted(generation) => Some(generation),
            Self::PartialCoverage | Self::Disabled | Self::Failed => None,
        }
    }
}

use crate::room::recompute::{
    room_recompute_uncovered, split_stuck_by_ancestry, split_unresolved_by_existence,
};

/// 本库全部生成根（e3d-io `RefNo`）：覆盖面自证的对照物，也是回读库上几何的靶子
/// （不在投影里的根从这里点名）。`window_root_plan::library_target_roots` 的文件侧
pub(crate) async fn library_generation_roots(
    dbnum: u32,
    target_sesno: i32,
) -> anyhow::Result<Vec<e3d_io::refno::RefNo>> {
    crate::model::window_root_plan::library_target_roots(dbnum, target_sesno.max(0) as u32)
        .await
}

/// 整库房间边重算（`RoomOnly`，d-819 / ADR-073 D13）的执行体那一步：冻一台计算器，先枚举本库 `DbSet@T`
/// **不在投影里**的根按库上读回的几何（U1 第二半）重算归属、重写两张边（[`recompute_dbnum_room_edges`]），
/// （`Ok(None)`）= 没有房间可算，如实记一句；计算器冻不出（`Blocked`）= 本库这一版的房间算不了，`Failed`。
/// [`recompute_dbnum_room_edges`]: crate::model::db_adapter::recompute_dbnum_room_edges
pub(crate) async fn run_room_only_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    reason: &str,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> RoomRecomputeVerdict {
    use crate::room::edge_recompute::{
        RootScope, frozen_room_calculator, recompute_dbnum_room_edges,
    };
    let dbnum = job.dbnum;
    let rooms = match frozen_room_calculator() {
        Ok(Some(rooms)) => rooms,
        Ok(None) => {
            result.warnings.push(format!(
                "dbnum={dbnum} 整库房间重算跳过：{}（触发：{reason}）",
                crate::options::room_membership_off_reason()
            ));
            return RoomRecomputeVerdict::Disabled;
        }
        Err(error) => {
            result.status = ManualUpdateStatus::Partial;
            result.warnings.push(format!(
                "dbnum={dbnum} 整库房间重算冻不出计算器（触发：{reason}），这一版 model_sesno 不盖: {error:#}"
            ));
            return RoomRecomputeVerdict::Failed;
        }
    };
    let store = crate::model::memory_store::ModelMemoryStore::global();
    let expected = match library_generation_roots(dbnum, target_sesno).await {
        Ok(roots) => roots,
        Err(error) => {
            result.warnings.push(format!(
                "dbnum={dbnum} 整库房间覆盖未知，保留旧边和补算义务: {error:#}"
            ));
            return RoomRecomputeVerdict::PartialCoverage;
        }
    };
    if expected.is_empty() {
        let projected = store.roots(crate::model::memory_store::ProjectionScope::Current)
            .iter().any(|root| root.dbno() == dbnum);
        let coverage = crate::room::recompute::confirm_empty_library_on(env.db, dbnum, projected).await;
        if let Err(error) = coverage {
            result.warnings.push(format!("dbnum={dbnum} 整库房间覆盖未知：{error:#}"));
            return RoomRecomputeVerdict::PartialCoverage;
        }
    }
    let expected = Some(expected);
    match recompute_dbnum_room_edges(
        env.persist,
        store,
        dbnum,
        &rooms,
        expected.as_deref(),
        RootScope::All,
    )
    .await
    {
        Ok(report) => {
            println!(
                "dbnum={dbnum} 整库房间重算完成（触发：{reason}）：根 {}/{} 重算（投影里 {}、回读库 {}：读回几何 {} 条、{}ms）、成员边 {}、事务 {}（最大 {} B）、ACK 对齐 {}、算不出 {}，耗时 {}ms",
                report.recomputed,
                report.roots,
                report.projected_roots,
                report.durable_roots,
                report.durable_records,
                report.durable_read_ms,
                report.room_edges,
                report.commits,
                report.max_transaction_bytes,
                report.acks_refreshed,
                report.failed.len(),
                report.elapsed_ms
            );
            if report.failed.is_empty() {
                // 覆盖面自证：回执里覆盖到的根（投影里的 + 回读库的）对着 `DbSet@T` 的根清单数一遍。
                return match room_recompute_uncovered(expected.as_deref(), &report.covered_roots) {
                    Some(uncovered) if uncovered.is_empty() => {
                        RoomRecomputeVerdict::WholeLibrary(rooms.resident_generation().to_string())
                    }
                    Some(uncovered) => {
                        result.warnings.push(format!(
                            "dbnum={dbnum} 整库房间重算覆盖到 {} 根，本库 DbSet@{target_sesno} 还有 {} 根没覆盖到，durable 侧「整库对齐」不盖、下一个任务再算一次。例如 {}",
                            report.covered_roots.len(),
                            uncovered.len(),
                            uncovered
                                .iter()
                                .take(5)
                                .map(e3d_io::refno::RefNo::to_string)
                                .collect::<Vec<_>>()
                                .join("、")
                        ));
                        RoomRecomputeVerdict::PartialCoverage
                    }
                    None => RoomRecomputeVerdict::PartialCoverage,
                };
            }
            settle_room_recompute_failures(dbnum, "整库", &report.failed, result)
        }
        Err(error) => {
            result.status = ManualUpdateStatus::Partial;
            result.warnings.push(format!(
                "dbnum={dbnum} 整库房间重算写库 / 回读库失败（触发：{reason}；已提交的事务照样有效、下一次触发重来），这一版 model_sesno 不盖: {error:#}"
            ));
            RoomRecomputeVerdict::Failed
        }
    }
}

/// 房间重算里算不出归属的根按 D2 记失败：账本 `failed`（下一窗重排）、单元清单补一条 `Failed` 让回执看得见、
pub(crate) fn settle_room_recompute_failures(
    dbnum: u32,
    label: &str,
    failed: &[(e3d_io::refno::RefNo, String)],
    result: &mut DataBatchTaskResult,
) -> RoomRecomputeVerdict {
    for (root, error) in failed {
        let root_refno =
            crate::model_domain::generation_root::refno_from_e3d(*root).to_pdms_str();
        // 房间重算只报根与原因，这一窗的右端没传到这里，拿不到就记 0。
        mark_generation_failed(
            dbnum,
            &root_refno,
            "",
            0,
            error,
            FailureEvidence::Circumstance,
        );
        result.units.push(ModelUnitResult {
            dbnum,
            root_refno,
            noun: String::new(),
            status: UnitGenStatus::Failed,
            attempts: 1,
            message: Some(error.clone()),
            old_owner: None,
            new_owner: None,
            kind: UnitKind::Regen,
            transform_fallback_reason: None,
            unit_fallback_reason: None,
            rooms_before: None,
            rooms_after: None,
            geometry_before: None,
            geometry_after: None,
            geometry_diff: None,
        });
    }
    result.status = ManualUpdateStatus::Partial;
    result.warnings.push(format!(
        "dbnum={dbnum} {label}房间重算有 {} 根算不出归属（边原样留着，下一窗重排），这一版 model_sesno 不盖：{}",
        failed.len(),
        failed
            .iter()
            .take(5)
            .map(|(root, error)| format!("{root} {error}"))
            .collect::<Vec<_>>()
            .join("；")
    ));
    RoomRecomputeVerdict::Failed
}

/// 收尾段房间重算的分派（ADR-073 D13，2026-09-17）：请求说定向就先走反向传播（[`run_targeted_room_recompute`]），
/// 它说「定不了」（树不就绪 / 根清单枚举不出来 / 有命中却折不出根的元素 / 本任务没冻出计算器 / 计算器不是准入链
/// 终点那一代）就退整库（[`run_room_only_recompute`]）；请求说整库直接整库。退整库是**多算**不是漏算：整库那一路
/// `task_rooms` 是本任务开工冻的那台计算器（`DataBatchTaskResult::room_calculator`，H1 2026-09-19）：定向那一路
pub(crate) async fn run_room_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    request: &crate::room::recompute::RoomRecomputeRequest,
    task_rooms: Option<&std::sync::Arc<crate::room::model::MemoryRoomCalculator>>,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> RoomRecomputeVerdict {
    use crate::room::recompute::RoomRecomputeScope;
    let verdict = match &request.scope {
        RoomRecomputeScope::WholeLibrary => {
            run_room_only_recompute(env, job, &request.reason, result, target_sesno).await
        }
        RoomRecomputeScope::Targeted {
            swaps,
            parked,
            stale_roots,
            ..
        } => {
            let targeted = match task_rooms {
                Some(rooms) => {
                    run_targeted_room_recompute(
                        env,
                        job,
                        &request.reason,
                        swaps,
                        parked,
                        stale_roots,
                        request.scope.targeted_generation(),
                        rooms,
                        result,
                        target_sesno,
                    )
                    .await
                }
                None => {
                    result.warnings.push(format!(
                        "dbnum={} 定向房间重算没有本任务开工冻的计算器（开关关 / 冻不出 / 模型半边没跑），定不了，退整库",
                        job.dbnum
                    ));
                    None
                }
            };
            match targeted {
                Some(verdict) => verdict,
                None => {
                    let reason = format!("{}；定向反查定不了，退整库", request.reason);
                    run_room_only_recompute(env, job, &reason, result, target_sesno).await
                }
            }
        }
    };
    verdict
}

/// 房间边写成功不等于任务已经提交。只消费本轮确认的停放快照。
struct RoomCleanup {
    generation: String,
    parked: Vec<crate::room::reverse::RoomRoots>,
}

impl RoomCleanup {
    fn after_recompute(
        verdict: &RoomRecomputeVerdict,
        scope: &crate::room::recompute::RoomRecomputeScope,
        before: Vec<crate::room::reverse::RoomRoots>,
    ) -> Option<Self> {
        use crate::room::recompute::RoomRecomputeScope;
        match (verdict, scope) {
            (RoomRecomputeVerdict::WholeLibrary(generation), _) => {
                Some(Self { generation: generation.clone(), parked: before })
            }
            (RoomRecomputeVerdict::Targeted(generation), RoomRecomputeScope::Targeted { parked, .. }) => {
                Some(Self { generation: generation.clone(), parked: parked.clone() })
            }
            _ => None,
        }
    }

    fn after_commit(self, dbnum: u32, completion: TaskCompletion) {
        let current = crate::room::resident::resident_room_generation();
        if self.confirmed(completion, current.as_deref(), crate::room::pending::pending(dbnum)) {
            crate::room::reverse::clear_consumed(dbnum, &self.parked);
        }
    }

    fn confirmed(&self, completion: TaskCompletion, current: Option<&str>, pending: bool) -> bool {
        completion == TaskCompletion::ModelStamped && !pending && current == Some(self.generation.as_str())
    }
}

/// 定向房间重算（反向传播，ADR-073 D13 反查，2026-09-17）：准入链上每一段换代的面板变化 → 各反查一次命中的根
/// （`room::reverse::affected_roots`；段来自换代段账本，本任务自己那一次重建的、别处重建时记的都算，M1 2026-09-19），
/// 加上别的库停放给本库的元素折成的根（`room::reverse::fold_parked`，U3 b 档），再加上准入时点名的、投影里 ACK 房间代号不在
/// 链上的根（`stale_roots`，F3 2026-09-19：库上盖章之后中间那一代生成的，链说不了它那一代与链的差；库上已与常驻同代时链长 0、
/// （`RootScope::Targeted`：各段的面板级语句按链序拼、末尾补要反查的面板自己的 `room_panel_relate`（F2），整串作
/// 写过，面板级语句天然跨库）。回 `None` = 这一路定不了、调用方退整库：树不就绪、`DbSet@T` 的根清单枚举不出来
/// （`room::reverse::park_foreign_hits`）——按段停，别的库从它库上那一代起才接得上；由那个库的下一个任务消费；
/// （`run_room_recompute`），按结论。
/// **计算器是本任务开工冻的那台**（`rooms`，一任务一台；H1 2026-09-19），不在收尾新冻：scope 是按它的代号定的
/// （`RoomRecomputeScope::targeted_generation`）——与它的代号不等就不是同一段欠账（对齐、冻、读数之间被 `/model/ensure`
/// 各段都反查过、没命中就是边没变——与库上那一格说的是同一句话，`model::db_adapter::align_room_acks_along_chain` 把它们的代号
pub(crate) async fn run_targeted_room_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    reason: &str,
    swaps: &[crate::room::recompute::PanelSwap],
    parked: &[crate::room::reverse::RoomRoots],
    stale_roots: &[e3d_io::refno::RefNo],
    expected_generation: Option<&str>,
    rooms: &std::sync::Arc<crate::room::model::MemoryRoomCalculator>,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> Option<RoomRecomputeVerdict> {
    use crate::room::recompute::{
        TargetedRecomputeOutcome, recompute_targeted_for_library,
    };
    let dbnum = job.dbnum;
    match recompute_targeted_for_library(
        env.persist,
        dbnum,
        target_sesno.max(0) as u32,
        reason,
        swaps,
        parked,
        stale_roots,
        expected_generation,
        rooms,
    )
    .await
    {
        TargetedRecomputeOutcome::Succeeded { generation, .. } => {
            Some(RoomRecomputeVerdict::Targeted(generation))
        }
        TargetedRecomputeOutcome::FallbackToWholeLibrary { warning } => {
            result.warnings.push(warning);
            None
        }
        TargetedRecomputeOutcome::Failed {
            warnings,
            failed_roots,
        } => {
            result.warnings.extend(warnings);
            if !failed_roots.is_empty() {
                Some(settle_room_recompute_failures(
                    dbnum,
                    "定向",
                    &failed_roots,
                    result,
                ))
            } else {
                result.status = ManualUpdateStatus::Partial;
                Some(RoomRecomputeVerdict::Failed)
            }
        }
    }
}

/// 把栅栏的判决摊平成 `(根, blocked | exhausted, 原因)`。
pub(crate) fn flush_verdicts(
    flush: &crate::model::write_behind::RootsFlushOutcome,
) -> Vec<(e3d_io::refno::RefNo, &'static str, String)> {
    flush
        .blocked
        .iter()
        .map(|(root, error)| (*root, "blocked", error.clone()))
        .chain(
            flush
                .exhausted
                .iter()
                .map(|(root, error)| (*root, "exhausted", error.clone())),
        )
        .collect()
}

/// 放弃的根对应的单元记 `Failed`、`message` 以 `durable flush:` 开头（回执逐根点名）。返回要记进
/// 账本的 `(root_refno, noun, error)`。单元清单是任务手里的事实，不回问库。
pub(crate) fn mark_units_undurable(
    verdicts: &[(e3d_io::refno::RefNo, &'static str, String)],
    units: &mut [ModelUnitResult],
) -> Vec<(String, String, String)> {
    let mut failed = Vec::new();
    for unit in units.iter_mut() {
        if unit.status != UnitGenStatus::Generated {
            continue;
        }
        let Ok(root) = crate::model::service::parse_refno(&unit.root_refno) else {
            continue;
        };
        let Some((_, kind, error)) = verdicts.iter().find(|(candidate, _, _)| *candidate == root)
        else {
            continue;
        };
        let message = format!("durable flush: [{kind}] {error}");
        unit.status = UnitGenStatus::Failed;
        unit.message = Some(message.clone());
        failed.push((unit.root_refno.clone(), unit.noun.clone(), message));
    }
    failed
}

/// 收尾那一笔的模型半边：一根都没放弃才盖 `model_sesno`；`dead_roots` 只数判死的（确定性失败），
pub(crate) fn model_outcome_of(
    flush: &crate::model::write_behind::RootsFlushOutcome,
    catalogue_sessions: Option<std::collections::BTreeMap<u32, u32>>,
    room_generation: aios_increment::task_end::RoomGenerationStamp,
) -> aios_increment::task_end::TaskModelOutcome {
    use aios_increment::task_end::RoomGenerationStamp;
    let all_roots_ok = flush.all_acked();
    aios_increment::task_end::TaskModelOutcome {
        whole_library: false,
        catalogue_observations: Default::default(),
        all_roots_ok,
        dead_roots: flush.blocked.len(),
        catalogue_sessions: catalogue_sessions.filter(|_| all_roots_ok),
        room_generation: if all_roots_ok {
            room_generation
        } else {
            RoomGenerationStamp::Untouched
        },
    }
}

/// 本任务对 durable 侧房间就绪承诺 `dbnum_watermark.model_room_generation` 的处置（ADR-073 D14）。
/// 与库级目录落款（[`task_catalogue_stamps`]）同一条纪律：只有能替**整库**说话的任务才盖。
/// lane 都会并发调开工前对齐，一个 DESI 前进 + 用户同时点「显示模型」就会在任务中途换代——收尾若拿此刻的
/// [`required_room_generation`] 盖，盖上的可能是一个边不是它算的代号，正是 D14 要挡的「拿上一代的边冒充
/// - 整库重排的 ModelOnly 拿**开工对齐后记下的代号**（[`DataBatchTaskResult::room_generation_at_start`]），
///   收尾与此刻的 [`required_room_generation`] 比：相等 = 每次刷盘冻的都是这一代，盖它；不等 = 中途换过代、
/// 开关关着（此刻取到 `None`）两路都 `Cleared`。
/// [`required_room_generation`]: crate::model::db_adapter::required_room_generation
pub(crate) fn task_room_generation_stamp(
    phase: ModelPhase,
    recomputed_library_generation: Option<&str>,
    room_generation_at_start: Option<&str>,
) -> aios_increment::task_end::RoomGenerationStamp {
    let claim = match recomputed_library_generation {
        Some(generation) => LibraryRoomClaim::Recomputed(generation),
        None if phase == ModelPhase::WholeLibrary => LibraryRoomClaim::Rebuilt {
            started_at: room_generation_at_start,
        },
        None => LibraryRoomClaim::None,
    };
    room_generation_stamp_of(
        crate::room::edge_recompute::required_room_generation(),
        claim,
    )
}

/// 本任务凭什么替整库说「房间边对齐到这一代」（[`task_room_generation_stamp`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibraryRoomClaim<'a> {
    /// 普通增量窗口：说不了。
    None,
    /// 本任务的整库房间重算覆盖到了 `DbSet@T` 的每一根，边全是这一代（重算那台计算器）算的。
    Recomputed(&'a str),
    /// 整库重排的 ModelOnly：每一根都在本任务算了；`started_at` 是开工对齐后记下的代号（取不到 = `None`）。
    Rebuilt { started_at: Option<&'a str> },
}

/// 判据的纯函数形态，逐格钉住（[`task_room_generation_stamp`]）。`now` 是收尾此刻的
/// `required_room_generation()`：`Ok(None)` = 开关关着。
pub(crate) fn room_generation_stamp_of(
    now: anyhow::Result<Option<String>>,
    claim: LibraryRoomClaim<'_>,
) -> aios_increment::task_end::RoomGenerationStamp {
    use aios_increment::task_end::RoomGenerationStamp;
    match (now, claim) {
        // 开关关着：这一版水位只承诺几何，库上那一格随之清空。
        (Ok(None), _) => RoomGenerationStamp::Cleared,
        (_, LibraryRoomClaim::None) => RoomGenerationStamp::Untouched,
        // 重算那台计算器的代号：边是它算的，此刻常驻是哪一代（甚至取不取得到）无关。
        (_, LibraryRoomClaim::Recomputed(generation)) => {
            RoomGenerationStamp::Aligned(generation.to_owned())
        }
        // 整库重排：开工那一代与此刻相同才说得了「每一根都是这一代算的」。
        (
            Ok(Some(now)),
            LibraryRoomClaim::Rebuilt {
                started_at: Some(started_at),
            },
        ) if now == started_at => RoomGenerationStamp::Aligned(now),
        (Ok(Some(_)) | Err(_), LibraryRoomClaim::Rebuilt { .. }) => RoomGenerationStamp::Untouched,
    }
}

/// 本任务成了要盖的库级目录落款（ADR-079：随 `gen_root` 退役，逐根的 `published_model_target.catalogue`
/// 收成每库一份，写在水位行上）。两种任务有资格说「这个库的整份模型与该目录到这一版一致」：
///   `CATA dbnum → 会话`——**不**从回执反推，免得把同期也前移了、却还没核对过的另一个目录库一并盖掉；
/// - 整库重排的 ModelOnly（起点模型水位为 0 / 缺席：启动核对「从没追平过」、`/model/rebuild`）：
///   以任务携带的实际目录输入为准，同一目录库取**最旧**（与初始化 `dbnum_initialize` 同一口径）。
/// 普通增量窗口只重算被触到的根，说不了这句，给 `None`；初始化的落款由双 lane 编排自己盖。
pub(crate) fn task_catalogue_stamps(
    job: &FrozenBatch,
    phase: ModelPhase,
    units: &[ModelUnitResult],
    observed: &std::collections::BTreeMap<u32, u32>,
) -> Option<std::collections::BTreeMap<u32, u32>> {
    let explicit_stamps = if !job.catalogue_stamps.is_empty() {
        let explicit_roots_generated = job.regen_roots.iter().all(|root| {
            units.iter().any(|unit| {
                unit.root_refno == root.refno && unit.status == UnitGenStatus::Generated
            })
        });
        if !explicit_roots_generated {
            return None;
        }
        Some(&job.catalogue_stamps)
    } else {
        None
    };
    if phase != ModelPhase::WholeLibrary {
        return explicit_stamps.map(|requests| {
            requests.iter().map(|(&db, &session)| {
                (db, observed.get(&db).map_or(session, |&seen| seen.min(session)))
            }).collect()
        });
    }
    let mut stamps = observed.clone();
    if let Some(explicit) = explicit_stamps {
        // 实际使用的目录若比级联目标旧，不能凭请求把整库落款抬到尚未生成的版本。
        for (&dbnum, &session) in explicit {
            stamps
                .entry(dbnum)
                .and_modify(|old| *old = (*old).min(session))
                .or_insert(session);
        }
    }
    Some(stamps)
}

fn task_scope(job: &FrozenBatch) -> ModelScope {
    if job.requests_full_model() {
        ModelScope::WholeLibrary
    } else if job.intent == BatchIntent::ModelOnly
        && !job.regen_roots.is_empty()
        && job.catalogue_stamps.is_empty()
        && job.model_start_sesno == Some(job.end_sesno)
    {
        ModelScope::ExplicitRoots
    } else {
        ModelScope::Window
    }
}

fn limit_model_work<T>(
    items: &mut Vec<T>,
    work: &mut ModelWork,
    noun: impl Fn(&T) -> Option<&str>,
) {
    use crate::model_domain::model_type_scope;
    let allowed = model_type_scope::nouns();
    if allowed.is_empty() {
        return;
    }
    let before = items.len();
    items
        .retain(|item| noun(item).is_none_or(|name| !name.trim().is_empty() && model_type_scope::admits_with(&allowed, name)));
    work.deferred += before - items.len();
}

fn summarize_work(
    mut work: ModelWork,
    scope: ModelScope,
    units: &[ModelUnitResult],
    warnings: &mut Vec<String>,
) -> aios_increment::model_completion::ModelProgress {
    work.generated = units
        .iter()
        .filter(|u| u.status == UnitGenStatus::Generated)
        .count();
    work.failed |= units.iter().any(|u| u.status != UnitGenStatus::Generated);
    if work.deferred > 0 {
        warnings.push(format!(
            "model_incremental_types 暂扣 {} 个根，模型水位未推进，名单放开后补算",
            work.deferred
        ));
    }
    work.evaluate(scope, true, true)
}

fn model_replay_after_window(
    job: &FrozenBatch,
    batch: Option<&DataBatchResult>,
    already_applied: bool,
    initialized: bool,
    enabled: bool,
    target: i32,
) -> Option<i32> {
    if job.intent == BatchIntent::ModelOnly || initialized || !enabled || target <= 0
        || !job.db_type.eq_ignore_ascii_case("DESI")
    {
        return None;
    }
    match batch {
        Some(data) if data.status == BatchStatus::Applied && data.end_sesno == target => {
            // 0 明确要求整库。请求的正起点已被合并时，窄窗无法证明覆盖，也要补整库。
            job.model_start_sesno.and_then(|floor| {
                (floor <= 0 || data.model_base_sesno.is_none_or(|actual| actual > floor))
                    .then_some(0)
            })
        }
        None if already_applied => job.model_request().map(|request| request.start_sesno),
        _ => None,
    }
}

/// 保留数据窗口的删除、级联和后置动作。全库清单在 T 端仍在的根不能被旧删除动作抹掉。
fn model_replay_work(
    work_items: Vec<ModelWorkItem>,
    window_actions: Vec<ModelWorkItem>,
) -> (Vec<ModelWorkItem>, Vec<ModelWorkItem>) {
    let (roots, mut actions): (Vec<_>, Vec<_>) = work_items
        .into_iter()
        .partition(|item| item.action == ModelWorkAction::RegenRoot);
    if !window_actions.is_empty() {
        let live: std::collections::BTreeSet<_> = roots.iter()
            .map(|item| (item.dbnum, item.target_refno.as_str())).collect();
        actions.extend(window_actions.into_iter().filter(|item| {
            !matches!(item.action, ModelWorkAction::DeleteCleanup | ModelWorkAction::Transform)
                || !live.contains(&(item.dbnum, item.target_refno.as_str()))
        }));
        crate::model::window_root_plan::normalize_recovery_items(&mut actions);
    }
    (roots, actions)
}

pub(crate) async fn execute_model_only_body(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    cand: FileCandidate,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
    window_actions: Vec<ModelWorkItem>,
) -> DataBatchTaskResult {
    // 没有「保留的初始化 run」可接管了（ADR-071 S5，d-300）：ModelOnly 任务一律按镜像里的
    let target = crate::model::source::SourceVersion {
        dbnum: job.dbnum,
        db_type: job.db_type.clone(),
        file: cand.path.clone(),
        sesno: cand.file_latest_sesno.max(0) as u32,
        session_time: crate::runtime_exec::manual_update::session_time_rfc3339(
            &job.project,
            &cand.path,
            cand.file_latest_sesno,
        ),
    };
    let floor = if job.requests_full_model() {
        None
    } else {
        Some(job.model_start_sesno.unwrap_or(cand.file_latest_sesno))
    };
    // 规划器把这一窗的工作项**直接交回**（ADR-072 D5：任务计划在内存，不再写 pending 行
    let planned = match crate::model::window_root_plan::reconcile_startup_window(
        job.dbnum,
        &job.db_type,
        floor,
        &target,
    )
    .await
    {
        Ok(planned) => {
            // 开窗退化（水位会话被并掉等）不能只活在内存 report 里：进任务 warnings，
            if let Some(reason) = &planned.degraded {
                warnings.push(format!("模型恢复开窗退化: {reason}"));
            }
            planned
        }
        Err(error) => {
            warnings.push(format!("模型恢复规划失败: {error:#}"));
            return DataBatchTaskResult {
                project: job.project.clone(),
                status: ManualUpdateStatus::Failed,
                batch: None,
                units: Vec::new(),
                warnings: std::mem::take(warnings),
                model_progress: Default::default(),
                model_verdict: None,
                model_caught_up_at: None,
                remainder_task_id: None,
                source_handoff: None,
                keep_marker: false,
                model_phase: ModelPhase::Skipped,
                rvm_verification: None,
                model_execution: ModelExecution::default(),
                room_recompute: None,
                room_generation_at_start: None,
                room_calculator: None,
                consumed_handoff_generation: None,
            };
        }
    };
    if let Some(scope) = env.verification_scope {
        scope
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_work(&planned.work_items, &planned.cross_db_elements);
    }
    let handoff = crate::model::cross_db_handoff::hand_off(
        env.db, &mgr.increment, job.dbnum, &planned.cross_db_elements,
    ).await;
    warnings.extend(handoff.warnings);
    let mut work = ModelWork {
        executed: true,
        pending: handoff.persist_failed.then_some(ModelPendingReason::HandoffPending),
        ..Default::default()
    };

    // 模型半边开工前把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）——ModelOnly 也是 dbnum 任务的
    // 模型半边：启动追平（`model_sesno → 文件最新`）与 `model/rebuild` 都走这里，停机期间新增 / 搬走的
    // 同一条纪律；回执留着，换了房间代号是整库房间重算（`RoomOnly`，D13）的第二条触发。
    let room_reference =
        crate::room::edge_recompute::refresh_reference_at(job.dbnum,cand.file_latest_sesno).await;
    // 一任务一台（B/T1）：对齐之后紧接着冻这一任务的房间计算器，批量重生成与逐根重试都用它；冻不出
    // 时单元工作单入口按 D2 把每根记失败。flush 侧 `frozen_room_calculator()` 只剩「没带边的根」的兜底。
    let rooms = crate::room::edge_recompute::TaskRoomCalculator::freeze();
    // 对齐之后记一次代号：整库重排（起点 0）收尾盖 `model_room_generation` 时与此刻比——不等 = 任务中途
    // 换过代，各批根的边不是同一代算的，那一格不盖（审核 P2-3，`task_room_generation_stamp`）。
    let room_generation_at_start = crate::room::edge_recompute::required_room_generation()
        .ok()
        .flatten();
    // 第三条触发（电平型）：库上 durable 侧的整库对齐代号与本任务冻的计算器代号不等 = 欠一次整库重算；
    // 同一份读数也给定向准入（库上是不是上一代，`room::recompute::scope_for_task`）。常驻代号取冻好的那台
    // （H1，2026-09-19）：准入链的终点与收尾定向重算用的计算器必须是同一台，不再另读一次生命周期。
    let admission =
        crate::room::recompute::TaskRoomAdmission::prepare(job.dbnum, &rooms).await;

    registry.set_stage(&job.task_id, "pre_generation");
    let mut failed = false;
    let (regen_items, mut side_actions) = model_replay_work(planned.work_items, window_actions);
    limit_model_work(&mut side_actions, &mut work, |item| {
        (item.action == ModelWorkAction::DeleteCleanup).then_some(item.noun.as_str())
    });
    let (derived_units, side_failures) = run_model_side_actions(env, mgr, &side_actions).await;
    if !side_failures.is_empty() {
        warnings.push(format!(
            "模型恢复前置动作失败: {}",
            side_failures.join("; ")
        ));
        failed = true;
    }

    registry.set_stage(&job.task_id, "generation");
    let mut consumed_handoff_generation = None;
    let mut model_execution = ModelExecution { transfers: planned.transfers, ..Default::default() };
    let (units, settlement_failed) = if failed {
        registry.set_unit_totals(&job.task_id, 0);
        (Vec::new(), true)
    } else {
        let pending_handoff = if job.db_type.eq_ignore_ascii_case("DESI") {
            match crate::model::cross_db_handoff::load_and_fold_pending_on(
                env.db,
                job.dbnum,
                target.sesno,
            )
            .await
            {
                Ok(pending) => Ok(pending),
                Err(error) => {
                    warnings.push(format!("读取/折叠持久化跨库交接失败: {error:#}"));
                    Err(())
                }
            }
        } else {
            Ok(None)
        };
        match pending_handoff {
            Err(()) => {
                registry.set_unit_totals(&job.task_id, 0);
                (Vec::new(), true)
            }
            Ok(pending) => {
                let (generation, folded) = take_handoff(pending, &mut work);
                consumed_handoff_generation = generation;
                let mut worklist = task_worklist(
                    job,
                    target.sesno as i32,
                    regen_items.iter().map(unit_task_from_regen_item).collect(),
                    derived_units,
                    &side_actions,
                    folded,
                    warnings,
                );
                limit_model_work(&mut worklist, &mut work, |unit| Some(unit.noun.as_str()));
                work.planned = worklist.len();
                model_execution.planned = Some(crate::runtime_exec::batch_types::FrozenModelRoots::new(
                    worklist.iter().map(|u| (u.dbnum, u.root_refno.clone())),
                ));
                run_unit_worklist(
                    &mut model_execution.catalogue,
                    env,
                    mgr,
                    registry,
                    &job.task_id,
                    worklist,
                    progress,
                    warnings,
                    &rooms,
                )
                .await
            }
        }
    };
    failed |= settlement_failed;

    registry.set_stage(&job.task_id, "post_generation_aabb");
    if !failed && let Err(error) = refresh_post_regen_aabbs_for(&side_actions).await {
        warnings.push(format!("模型恢复后置 AABB 失败: {error:#}"));
        failed = true;
    }

    // 整库房间重算的接力（`RoomOnly`，d-819 / ADR-073 D13）：启动追平窗口的规划器与稳态窗口共用
    // `build_model_update_plan_from_window`，本窗碰了房间定义族时 `RoomOnly` 工作项就在 `side_actions`
    // 里（`run_model_side_actions` 不认它，只是带过）；开工前对齐换了房间代号是第二条触发。此前这里
    // 硬编码 `None`，停机期间的 PANE 改动经启动追平进来就被静默吃掉。真跑在执行体收尾段（刷盘之后）。
    // 整库重排已经计算每根的房间边，收尾只需核对开工代号。
    work.failed = failed || model_execution.planned.is_none();
    let model_progress = summarize_work(work, task_scope(job), &units, warnings);
    failed |= !model_progress.complete();
    let room_recompute = if failed || job.requests_full_model() {
        None
    } else {
        admission.into_request(&side_actions, Some(&room_reference))
    };

    DataBatchTaskResult {
        project: job.project.clone(),
        status: if failed {
            ManualUpdateStatus::Partial
        } else {
            ManualUpdateStatus::Success
        },
        batch: None,
        units,
        warnings: std::mem::take(warnings),
        model_progress,
        model_verdict: None,
        model_caught_up_at: None,
        remainder_task_id: None,
        rvm_verification: None,
        model_execution,
        source_handoff: None,
        keep_marker: false,
        model_phase: if job.requests_full_model() {
            ModelPhase::WholeLibrary
        } else {
            ModelPhase::Executed
        },
        room_recompute,
        room_generation_at_start,
        // 收尾的定向房间重算复用这一台（H1）。
        room_calculator: rooms.frozen().cloned(),
        consumed_handoff_generation,
    }
}

/// 明确要求重算的根（目录、反向级联、跨库交接）覆盖局部发布和刚体前移。
/// 删除动作按库和根裁决，不能由失败重试或过期名单重新加回。
fn task_worklist(
    job: &FrozenBatch,
    target: i32,
    mut planned: Vec<UnitTask>,
    mut forced: Vec<UnitTask>,
    actions: &[ModelWorkItem],
    pending: Option<crate::model::cross_db_handoff::FoldedRoots>,
    warnings: &mut Vec<String>,
) -> Vec<UnitTask> {
    let folded = pending.unwrap_or_default();
    if !folded.unresolved.is_empty() {
        warnings.push(format!(
            "持久化跨库交接有 {} 个元素在会话 {} 下找不到生成根: {:?}",
            folded.unresolved.len(), target, folded.unresolved
        ));
    }
    // 指定根和目录落款属于冻结右端。中间段只处理本段实际变更及持久交接，
    // 不能提前消费一次性请求，也不能让余量丢失尚未交付的根。
    let explicit = if target < job.end_sesno {
        &[]
    } else {
        job.regen_roots.as_slice()
    };
    forced.extend(explicit.iter().chain(&folded.roots).map(|root| UnitTask {
        dbnum: job.dbnum,
        root_refno: root.refno.clone(),
        noun: root.noun.clone(),
        source_end_sesno: target,
        attempts: 0,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    }));
    let deleted: std::collections::BTreeSet<_> = actions.iter()
        .filter(|item| item.action == ModelWorkAction::DeleteCleanup)
        .map(|item| (item.dbnum, item.target_refno.as_str())).collect();
    let full: std::collections::BTreeSet<_> = forced.iter()
        .map(|unit| (unit.dbnum, unit.root_refno.as_str())).collect();
    // 每个合并来源都必须撤销提示，否则普通合并保留的非空值会再次胜出。
    for unit in &mut planned {
        if full.contains(&(unit.dbnum, unit.root_refno.as_str())) {
            unit.transform = None;
            unit.unit_publish = None;
        }
    }
    // 整库清单来自 DbSet@T，已包含所有还活着的强制根。
    // 不把 T 端已消失且从未落库的旧名单补回来。
    if !job.requests_full_model() {
        planned.extend(forced);
    }
    planned.retain(|unit| !deleted.contains(&(unit.dbnum, unit.root_refno.as_str())));
    merge_unit_worklist(planned)
}

/// 规划器排出来的一条 `RegenRoot` 工作项 → 本任务的一个交付单元（整根重算，无刚体前移 /
pub(crate) fn unit_task_from_regen_item(item: &ModelWorkItem) -> UnitTask {
    UnitTask {
        dbnum: item.dbnum,
        root_refno: item.target_refno.clone(),
        noun: item.noun.clone(),
        source_end_sesno: item.source_end_sesno,
        attempts: 0,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    }
}

/// 反向级联展开出来的根 → 交付单元。来源库未解析时 `dbnum` 是 0（见
/// `manual_update::expand_live_reverse_cascade`），生成时点取本任务的目标会话。
pub(crate) fn unit_task_from_derived_root(
    root: crate::model_domain::generation_root::GenerationRoot,
    dbnum: u32,
    source_end_sesno: i32,
) -> UnitTask {
    UnitTask {
        dbnum,
        root_refno: root.root.to_pdms_str(),
        noun: root.noun,
        source_end_sesno,
        attempts: 0,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    }
}

/// 计划里 `RegenRoot` 之外的那几类工作项，在规划出来的这一刻**就地**执行（ADR-072 D5：
/// - `RoomRecalc*`：房间随任务整库算（`room_task::finish_task_rooms`），逐目标的重算行没有了。
pub(crate) async fn run_model_side_actions(
    env: TaskEnv<'_>,
    mgr: &AiosDBManager,
    items: &[ModelWorkItem],
) -> (Vec<UnitTask>, Vec<String>) {
    use std::str::FromStr;
    let mut derived = Vec::new();
    let mut failures = Vec::new();
    let mut ordered: Vec<&ModelWorkItem> = items
        .iter()
        .filter(|item| {
            matches!(
                item.action,
                ModelWorkAction::DeleteCleanup
                    | ModelWorkAction::Transform
                    | ModelWorkAction::CascadeExpand
            )
        })
        .collect();
    // 删除先于位姿与级联：被删子树的根不该再被级联捡回来。
    ordered.sort_by_key(|item| match item.action {
        ModelWorkAction::DeleteCleanup => 0,
        ModelWorkAction::Transform => 1,
        _ => 2,
    });
    for item in ordered {
        let refno = match aios_core::RefU64::from_str(&item.target_refno) {
            Ok(refno) => aios_core::RefnoEnum::from(refno),
            Err(_) => {
                failures.push(format!(
                    "{} {}: invalid refno",
                    item.action.as_str(),
                    item.target_refno
                ));
                continue;
            }
        };
        let outcome: anyhow::Result<()> = match item.action {
            ModelWorkAction::DeleteCleanup => {
                // 两面都退：读透形态下 Plant UI 的权威投影在 ModelMemoryStore，只删 Surreal
                let outcome = crate::runtime_exec::on_demand_model::OnDemandModelService::new(mgr)
                    .delete_model_subtree(refno)
                    .await;
                if outcome.is_ok() {
                    // 这根不再是根 / 已被删：账本里那一条一起摘掉（ADR-079），别让它以「还欠着」
                    crate::model_domain::model_root_ledger::forget_root(item.dbnum, refno);
                }
                outcome
            }
            ModelWorkAction::Transform => {
                crate::runtime_exec::increment_manager::IncrementWatcher::new(mgr)
                    .update_world_transforms(&std::collections::HashSet::from([refno]))
                    .await
            }
            ModelWorkAction::CascadeExpand => {
                match crate::runtime_exec::manual_update::expand_live_reverse_cascade(env, refno)
                    .await
                {
                    Ok(roots) => {
                        derived.extend(roots.into_iter().map(|root| {
                            unit_task_from_derived_root(root, item.dbnum, item.source_end_sesno)
                        }));
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            _ => Ok(()),
        };
        if let Err(error) = outcome {
            failures.push(format!(
                "{} {}: {error:#}",
                item.action.as_str(),
                item.target_refno
            ));
        }
    }
    (derived, failures)
}

/// 把生成失败记进进程内的生成根账本（ADR-079：`gen_root` 表退役，失败根不再往库里写痕）。
/// 这是 pending 表退役（ADR-072 D5）后「这根还欠着」唯一的记录，只活在本进程里：
/// - 一致性判决（`dbnum_consistency`）把它数进「还在赶」，库的灯不绿；
/// `model_sesno`；其余（[`FailureEvidence::Circumstance`]）只记失败、连败清零，判不死。
pub(crate) fn mark_generation_failed(
    dbnum: u32,
    root_refno: &str,
    noun: &str,
    source_end_sesno: i32,
    error: &str,
    evidence: FailureEvidence,
) {
    use crate::model_domain::model_root_ledger as ledger;
    let Some(root) = ledger::parse_root(root_refno) else {
        log::warn!("生成失败的根 `{root_refno}` 不是 a/b refno，账本不记 dbnum={dbnum}");
        return;
    };
    match evidence {
        FailureEvidence::RootFault => {
            ledger::record_failed(dbnum, root, noun, source_end_sesno, error);
        }
        FailureEvidence::Circumstance => {
            ledger::record_transient_failure(dbnum, root, noun, source_end_sesno, error)
        }
    }
}

/// 把工作单里还在退避的根挑出来（GitHub #72，判据在 `model_root_ledger::deferral`）：退避期没过、本单元的
pub(crate) fn split_backing_off_units(
    worklist: Vec<crate::runtime_exec::manual_update::UnitTask>,
    now: Instant,
) -> (
    Vec<(
        crate::runtime_exec::manual_update::UnitTask,
        crate::model_domain::model_root_ledger::Deferral,
    )>,
    Vec<crate::runtime_exec::manual_update::UnitTask>,
) {
    use crate::model_domain::model_root_ledger as ledger;
    let backoff_disabled =
        crate::runtime_exec::model_refresh::test_hook_var("AIOS_TEST_MODEL_ROOT_BACKOFF_SECS")
            .is_some_and(|secs| secs.trim() == "0");
    if backoff_disabled {
        return (Vec::new(), worklist);
    }
    let mut deferred = Vec::new();
    let mut due = Vec::with_capacity(worklist.len());
    for task in worklist {
        let deferral = ledger::parse_root(&task.root_refno)
            .and_then(|root| ledger::deferral(task.dbnum, root, task.source_end_sesno, now));
        match deferral {
            Some(deferral) => deferred.push((task, deferral)),
            None => due.push(task),
        }
    }
    (deferred, due)
}

/// 退避中的单元回执上那句话：还剩几秒、连败几次、上次为什么失败。
pub(crate) fn backoff_message(deferral: &crate::model_domain::model_root_ledger::Deferral) -> String {
    format!(
        "model root backing off: retry in {}s after {} consecutive failure(s); last error: {}",
        deferral.remaining.as_secs(),
        deferral.consecutive_failures,
        deferral.error.chars().take(300).collect::<String>()
    )
}

/// 一次生成失败是不是「这根自己坏了」的证据：ISSUE-029 的判死只数前一种。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureEvidence {
    /// 生成器对这根报的错，且不在可重试那几类里（`on_demand_model::root_failure_is_retryable`）。
    RootFault,
    /// 刷盘预算用尽或写后台拒收、房间算不出或计算器冻不出、整批生成报错、可重试的那几类：
    Circumstance,
}

impl FailureEvidence {
    pub(crate) fn of(
        increment: &crate::runtime_exec::increment_host::IncrementHost,
        error: &anyhow::Error,
    ) -> Self {
        if crate::runtime_exec::increment_host::root_failure_is_retryable(increment, error) {
            Self::Circumstance
        } else {
            Self::RootFault
        }
    }
}

/// 根生成成功后，把被改判的原始位姿目标送回统一 AABB 变更链（`PostRegenAabb`，
pub(crate) async fn refresh_post_regen_aabbs_for(items: &[ModelWorkItem]) -> anyhow::Result<usize> {
    use std::str::FromStr;
    let refnos: Vec<aios_core::RefnoEnum> = items
        .iter()
        .filter(|item| item.action == ModelWorkAction::PostRegenAabb)
        .filter_map(|item| aios_core::RefU64::from_str(&item.target_refno).ok())
        .map(aios_core::RefnoEnum::from)
        .collect();
    crate::spatial::aabb_refresh::refresh_post_regen_aabbs(&refnos).await
}

/// 这一轮跑完了：把冻结右端追平、数据事务成功、交付单元全部生成——三件事同时成立，
/// 在承诺「未触根到 T 仍有效」。这里加一句 `!units.is_empty()` 就会把「这一窗省掉了 N 根重
/// [`crate::model::write_behind::RootsFlushOutcome::all_acked`]，整条链钉在
/// `tests::a_window_with_no_model_work_still_stamps_the_model_watermark`。
pub(crate) fn batch_round_complete(
    committed_end_sesno: Option<i32>,
    file_latest_sesno: i32,
    status: ManualUpdateStatus,
    units: &[ModelUnitResult],
) -> bool {
    committed_end_sesno == Some(file_latest_sesno)
        && status == ManualUpdateStatus::Success
        && units
            .iter()
            .all(|unit| unit.status == UnitGenStatus::Generated)
}

/// 这一批是不是断库停下的（T308）：执行体前后各读一次不清库出口的计数（[`link_lost_stops`]），多了就是。
/// [`link_lost_stops`]: crate::versioned_db::baseline_ingest::link_lost_stops
pub(crate) fn link_loss_stopped_batch(
    initialization_closed_task: bool,
    stops_before: u64,
    stops_after: u64,
) -> bool {
    !initialization_closed_task && stops_after > stops_before
}

/// 收尾那一笔（或兜底那一笔）断库没发出去时的任务状态：已经失败的仍是失败（停库的任务要报 failed），
pub(crate) fn status_after_link_lost_task_end(status: ManualUpdateStatus) -> ManualUpdateStatus {
    match status {
        ManualUpdateStatus::Failed => ManualUpdateStatus::Failed,
        _ => ManualUpdateStatus::Partial,
    }
}

/// 截断窗口的余量批次（ADR-017 拆窗）。
/// `previous_observed_sesno` 都沿用本批冻结的那份，水位表与并入基线不受截断影响。
pub(crate) fn window_remainder_batch(
    job: &FrozenBatch,
    committed_end_sesno: i32,
    file_latest_sesno: i32,
) -> DiscoveredBatch {
    DiscoveredBatch {
        project: job.project.clone(),
        dbnum: job.dbnum,
        db_type: job.db_type.clone(),
        phase: job.phase,
        epoch_id: job.epoch_id,
        // 本次重建意图已在首段冻结时裁决。只续跑未提交的数据，不重开清库。
        // 写入前让出也只来自 ApplyWindow，未执行的模型请求仍要随行。
        intent: BatchIntent::ApplyWindow,
        model_start_sesno: job.model_start_sesno,
        path: job.path.clone(),
        file_name: job.file_name.clone(),
        applied_sesno: committed_end_sesno,
        file_latest_sesno,
        previous_observed_sesno: job.previous_observed_sesno,
        first_pending_sesno_time: None,
        file_latest_sesno_time: None,
        reinit_requested: false,
        regen_roots: job.regen_roots.clone(),
        catalogue_stamps: job.catalogue_stamps.clone(),
    }
}

/// 立即把余量排到独立的后继行，不能把当前运行行的覆盖回执当成受理成功。
pub(crate) fn requeue_window_remainder(
    increment: &IncrementHost,
    job: &FrozenBatch,
    committed_end_sesno: i32,
    file_latest_sesno: i32,
) -> Option<String> {
    let found = window_remainder_batch(job, committed_end_sesno, file_latest_sesno);
    let outcome = increment.enqueue_remainder(&job.task_id, &found);
    if outcome.info.position == 0
        || outcome.info.task_id.is_empty()
        || outcome.info.task_id == job.task_id
        || outcome.info.start_sesno > committed_end_sesno.saturating_add(1)
        || outcome.info.end_sesno < file_latest_sesno
    {
        return None;
    }
    super::increment_host::rebuild::task_ended(job.dbnum, &job.task_id, Some(&outcome.info.task_id));
    increment.inherit_node_origin(job.dbnum);
    println!(
        "dbnum={} 截断窗口余量已排队：sesno {}..={}（task {}）",
        job.dbnum, outcome.info.start_sesno, outcome.info.end_sesno, outcome.info.task_id
    );
    Some(outcome.info.task_id)
}

pub(crate) fn failed_window_result(
    job: &FrozenBatch,
    warnings: &mut Vec<String>,
    message: &str,
) -> DataBatchTaskResult {
    // 这条路径上窗口是确定的（预检 / 建窗 / 预载失败，都发生在执行之前），
    let (start_sesno_time, end_sesno_time) =
        crate::runtime_exec::manual_update::window_times_rfc3339(
            &job.project,
            &job.path,
            job.start_sesno,
            job.end_sesno,
        );
    DataBatchTaskResult {
        project: job.project.clone(),
        status: ManualUpdateStatus::Failed,
        batch: Some(DataBatchResult {
            dbnum: job.dbnum,
            db_type: job.db_type.clone(),
            file_path: job.path.display().to_string(),
            start_sesno: job.start_sesno,
            end_sesno: job.end_sesno,
            start_sesno_time,
            end_sesno_time,
            status: BatchStatus::Failed,
            message: Some(message.into()),
            merged_sesnos: Vec::new(),
            merged_sesno_times: Vec::new(),
            changed_elements: 0,
            added_elements: 0,
            modified_elements: 0,
            deleted_elements: 0,
            credential_advance: None,
            model_base_sesno: None,
        }),
        units: Vec::new(),
        warnings: std::mem::take(warnings),
        model_progress: Default::default(),
        model_verdict: None,
        model_caught_up_at: None,
        remainder_task_id: None,
        source_handoff: None,
        keep_marker: false,
        model_phase: ModelPhase::Skipped,
        rvm_verification: None,
        model_execution: ModelExecution::default(),
        room_recompute: None,
        room_generation_at_start: None,
        room_calculator: None,
        consumed_handoff_generation: None,
    }
}

fn initialization_covers_model(
    init: &crate::runtime_exec::dbnum_initialize::InitializationOutcome,
) -> bool {
    init.model_stamped && init.model.as_ref().is_some_and(|outcome| outcome.all_roots_ok)
        && init.units.iter().all(|unit| unit.status == UnitGenStatus::Generated)
}

/// 初始化收尾：任务行的总数 / 完成 / 失败按逐根回执清单对齐。只能对齐、不能逐个加一：初始化跑的时候
/// 采样器已经把完成数抄进了任务行（`ingest_progress`），再加就是两遍。
pub(crate) fn align_initialization_units(registry: &TaskRegistry, task_id: &str, units: &[ModelUnitResult]) {
    let failed = units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Failed)
        .count();
    registry.set_unit_totals(task_id, units.len() as u32);
    registry.set_units_done(task_id, units.len() as u32);
    if failed > 0 {
        registry.set_units_failed(task_id, failed as u32);
    }
}

fn plain_data_window(job: &FrozenBatch) -> bool {
    job.intent == BatchIntent::ApplyWindow
        && job.db_type.eq_ignore_ascii_case("DESI")
        && job.reinit_cause.is_none()
        && !job.has_model_request()
        && job.regen_roots.is_empty()
        && job.catalogue_stamps.is_empty()
}

fn handoff_result(
    increment: &IncrementHost,
    job: &FrozenBatch,
    applied: i32,
    end: i32,
    result: &mut DataBatchTaskResult,
) {
    if end <= job.end_sesno || applied >= end { return; }
    if let Some(id) = requeue_window_remainder(increment, job, applied, end) {
        result.source_handoff = Some(increment.snapshot().into_iter()
            .find(|row| row.task_id==id).map_or(end,|row|row.end_sesno));
        result.remainder_task_id = Some(id);
        if let Some(batch) = result.batch.as_mut() {
            batch.status = BatchStatus::Skipped;
        }
    }
}

// No marker has been opened on either preflight path. The enqueue-time
// start may already be stale; take the authoritative watermark again.
async fn handoff_before_write(
    env: TaskEnv<'_>,
    increment: &IncrementHost,
    job: &FrozenBatch,
    error: &anyhow::Error,
    source: Option<aios_e3d_record::frozen_source::FrozenSource>,
    warnings: &mut Vec<String>,
) -> Option<DataBatchTaskResult> {
    use aios_e3d_record::frozen_source::FrozenSourceFault;
    if job.intent != BatchIntent::ApplyWindow || error.downcast_ref::<FrozenSourceFault>() != Some(&FrozenSourceFault::Advanced) {
        return None;
    }
    let source = source?;
    if !source.matches_path(&job.path) || source.dbnum() as u32 != job.dbnum
        || source.db_type() != job.db_type {return None;}
    let end = verified_follow_up(source).await.ok()?;
    let applied = crate::store_ops::dbnum_state::applied_sesno_on(env.db, job.dbnum).await.ok()?;
    let mut result = failed_window_result(job, warnings, "新保存已取代旧快照，未开工");
    handoff_result(increment,job,applied,end,&mut result);
    Some(result)
}

async fn verified_follow_up(
    frozen: aios_e3d_record::frozen_source::FrozenSource,
) -> anyhow::Result<i32> {
    let mut attempts = 0;
    loop {
        let snapshot = frozen.clone();
        let result = crate::e3d_direct::primitives::remote_io(move || snapshot.verified_successor()).await;
        match result {
            Ok(next) => return Ok(i32::try_from(next.target_sesno())?),
            Err(e) if attempts < 3 && (e.is::<std::io::Error>() ||
                e.downcast_ref::<aios_e3d_record::frozen_source::FrozenSourceFault>()
                  == Some(&aios_e3d_record::frozen_source::FrozenSourceFault::Unreadable)) => {
                tokio::time::sleep(Duration::from_millis(100 << attempts)).await;
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) async fn execute_frozen_batch_body(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    cand: FileCandidate,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
    preflight: crate::runtime_exec::manual_update::DbnumPreflight,
) -> DataBatchTaskResult {
    let crate::runtime_exec::manual_update::DbnumExecOutcome {
        advanced_from,
        already_applied,
        handoff_persist_failed,
        transfers,
        mut batch,
        unit_tasks: new_units,
        warnings: exec_warnings,
        mut side_actions,
        mut initialization,
    } = {
        let _data_write = mgr.increment.begin_data_write(job.dbnum);
        crate::runtime_exec::manual_update::ManualUpdateService::new(mgr)
            .execute_one_dbnum(crate::runtime_exec::manual_update::DbnumExecRequest {
            env,
            project: &job.project,
            cand: &cand,
            model_start_sesno: job.model_start_sesno,
            previous_observed_sesno: job.previous_observed_sesno,
            session_budget: effective_window_session_budget(job.dbnum, job.epoch_id),
            preflight,
            progress,
        })
        .await
    };
    warnings.extend(exec_warnings);
    if let Some(applied) = advanced_from
        && job.intent == BatchIntent::ApplyWindow
        && let Some(source) = cand.frozen.as_ref()
    {
        let mut result = failed_window_result(job, warnings, "冻结窗口未写入，等待重新发现");
        result.batch = batch;
        if let Some(reason) = result.batch.as_ref().and_then(|b| b.message.clone()) {
            result.warnings.push(reason);
        }
        let next = verified_follow_up(source.clone()).await;
        result.keep_marker = true;
        if let Err(err) = aios_increment::write_state::restore_window_on(
            env.db, job.dbnum, applied, &job.task_id,
        ).await {
            result.warnings.push(format!("无法确认撤销预备标记，保留恢复义务: {err:#}"));
            return result;
        }
        match next {
            Ok(end) => handoff_result(&mgr.increment, job, applied, end, &mut result),
            Err(err) => result.warnings.push(format!("后继文件复核失败: {err:#}")),
        }
        return result;
    }
    let applied = batch
        .as_ref()
        .is_some_and(|b| b.status == BatchStatus::Applied);
    // 元素级变化清单（计划 2026-10-24 W3）：窗口规划器按 `(dbnum, S, T)` 寄存的那份，窗口落地了才挂到本任务上。
    if let Some(batch) = batch
        .as_ref()
        .filter(|batch| batch.status == BatchStatus::Applied)
    {
        crate::model::task_change_list::attach_to_task(
            &job.task_id,
            job.dbnum,
            batch.start_sesno,
            batch.end_sesno,
            |total| registry.set_changes_total(&job.task_id, total),
        );
    }
    let model_incremental = crate::options::model_incremental();
    // ADR-065：发现轮次只决定先后，模型工作仍在本库任务内完成。
    if let Some(floor) = model_replay_after_window(
        job,
        batch.as_ref(),
        already_applied,
        initialization.is_some(),
        model_incremental,
        cand.file_latest_sesno,
    ) {
        // 只有到达冻结右端后才转交给模型规划器。增量窗口的快速发布提示不能代替整根生成。
        let model_job = FrozenBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(floor),
            ..job.clone()
        };
        let mut result = execute_model_only_body(
            env, mgr, registry, &model_job, cand, progress, warnings, side_actions,
        )
        .await;
        if let Some(data) = &mut batch {
            data.credential_advance = None;
            data.model_base_sesno = Some(floor);
            if result.status == ManualUpdateStatus::Failed {
                result.status = ManualUpdateStatus::Partial;
            }
        }
        if handoff_persist_failed {
            result.status = status_after_link_lost_task_end(result.status);
            result.model_progress.model_pending_reason = Some(ModelPendingReason::HandoffPending);
            result.model_progress.model_execution = Some(ExecutionState::Incomplete);
        }
        result.model_execution.transfers.merge(transfers);
        result.batch = batch;
        return result;
    }
    let truncated_rebuild = job.requests_full_model()
        && batch.as_ref().is_some_and(|data| data.end_sesno < cand.file_latest_sesno);
    let defer_model_phase = model_phase_is_deferred(model_incremental, applied) || truncated_rebuild;
    // 房间半边（开工前对齐常驻房间参照、冻本任务的房间计算器、查 durable 对齐欠账）只有模型半边用得着。
    // （`sys_meta_changes_never_create_model_work`），却按阶段序排在同一次 SAVEWORK 连带的设计库窗口前头：
    // 顺序与代价都不变。目录批次（CATA）可能带目录级联的根名单，照旧走模型半边。
    use crate::room::{edge_recompute::TaskRoomCalculator, recompute::TaskRoomAdmission};
    // ADR-073 D12/D13：对齐、冻结、采集一起过门，跳过时仍按原顺序报告任务阶段。
    registry.set_stage(&job.task_id, "room_reference");
    let (room_reference, rooms, admission) = run_room_half(defer_model_phase, &job.db_type, async {
        let refresh = crate::room::edge_recompute::refresh_reference_at(job.dbnum,cand.file_latest_sesno).await;
        registry.set_stage(&job.task_id, "room_calculator");
        let rooms = TaskRoomCalculator::freeze();
        registry.set_stage(&job.task_id, "room_alignment");
        let admission = TaskRoomAdmission::prepare(job.dbnum, &rooms).await;
        (Some(refresh), rooms, admission)
    })
    .await
    .unwrap_or_else(|| {
        registry.set_stage(&job.task_id, "room_calculator");
        registry.set_stage(&job.task_id, "room_alignment");
        (None, TaskRoomCalculator::Disabled, TaskRoomAdmission::disabled())
    });

    // SYST 数据落库后：MDB / CURD 就在这个库里，本期执行范围可能刚被它撑宽。先重读 SYS 里的
    // MDB 声明、按新声明重做成员绑定（ADR-085 D2：读成功才换，失败留旧并写进本批回执），再让
    // 空闲轮重扫——刚进范围的库没有自己的文件事件。顺序不能反：重扫要看到新声明。
    if applied && job.db_type == "SYST" {
        registry.set_stage(&job.task_id, "mdb_reload");
        let option = env.db_option;
        let reloaded = tokio::task::spawn_blocking(move || {
            crate::e3d_direct::mdb_membership::reload_declaration_and_rebind(
                option,
                &option.project_name,
                &option.mdb_name,
            )
        })
        .await;
        let failure = match reloaded {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(join_error) => Some(format!("重读线程异常退出: {join_error}")),
        };
        if let Some(reason) = failure {
            let message = format!(
                "SYST 已落库，但重读 MDB {} 的声明失败，本期执行范围沿用旧声明\
                 （下一次 SYST 落库或重启时重试）: {reason}",
                option.mdb_name
            );
            log::warn!("{message}");
            eprintln!("{message}");
            warnings.push(message);
        }
        SCOPE_DIRTY.store(true, Ordering::SeqCst);
    }

    // 直写路径（ADR-056 P1 之后唯一路径）：数据与水位已在 `execute_one_dbnum` →
    // `apply_one` 的尾事务里收口。本窗的模型计划**随返回值交回**（ADR-072 D5：计划在内存，
    // 不写 pending 行再由本任务领回来），领取和生成都属于当前 dbnum Task。
    let mut work = ModelWork {
        executed: !defer_model_phase,
        pending: if handoff_persist_failed {
            Some(ModelPendingReason::HandoffPending)
        } else if !applied {
            Some(ModelPendingReason::DataNotApplied)
        } else if !model_incremental {
            Some(ModelPendingReason::Disabled)
        } else if batch.as_ref().is_some_and(|b| b.end_sesno < cand.file_latest_sesno) {
            Some(ModelPendingReason::WindowRemainder)
        } else {
            None
        },
        ..Default::default()
    };
    let mut non_regen_failed = false;
    let mut side_effect_failed = false;

    // 位姿 / 删除 / 级联先行——级联展开出来的根随后一起并进本批的单元工作单
    registry.set_stage(&job.task_id, "side_actions");
    let mut derived_units = Vec::new();
    if !defer_model_phase {
        limit_model_work(&mut side_actions, &mut work, |item| {
            (item.action == ModelWorkAction::DeleteCleanup).then_some(item.noun.as_str())
        });
        let (derived, failures) = run_model_side_actions(env, mgr, &side_actions).await;
        derived_units = derived;
        if !failures.is_empty() {
            warnings.push(format!(
                "执行位姿/删除/级联模型任务失败: {}",
                failures.join("; ")
            ));
            side_effect_failed = true;
            non_regen_failed = true;
        }
    }

    // 本批新单元 + 明确要重算的根 + 级联展开出来的根并成一张工作单（同根只留最新一条）。
    registry.set_stage(&job.task_id, "units");
    let mut consumed_handoff_generation = None;
    let mut model_execution = ModelExecution { transfers, ..Default::default() };
    let (mut units, mut settlement_failed) = if defer_model_phase {
        registry.set_unit_totals(&job.task_id, 0);
        // 这句过去无条件打，失败批次照样宣告「已收口」——2026-08-18 现场
        // 只能绕到 `/api/v1/tasks/<id>` 回执里才拿到真错。让位不等于成功，
        if applied && truncated_rebuild {
            warnings.push("整库模型重算随余量排回，提交到目标会话后再执行".to_owned());
        } else if applied && !model_incremental {
            println!(
                "dbnum={} 数据应用完成，水位已推进；model_incremental=false，本窗模型工作不执行，模型阶段开启后由恢复任务按凭证缺口重排",
                job.dbnum
            );
        } else {
            println!(
                "dbnum={} 数据批次未收口（水位未推进），模型工作不领取；原因见下方「[增量] 失败原因」行",
                job.dbnum
            );
        }
        (Vec::new(), false)
    } else if initialization.is_some() {
        // 基线执行器已经生成整个目标库，包括合并的指定根。
        (Vec::new(), false)
    } else if batch_regen_is_allowed(non_regen_failed) {
        let handoff_sesno = batch
            .as_ref()
            .map(|batch| batch.end_sesno)
            .unwrap_or(job.end_sesno);
        let pending_handoff = if initialization.is_none() && job.db_type.eq_ignore_ascii_case("DESI")
        {
            match crate::model::cross_db_handoff::load_and_fold_pending_on(
                env.db,
                job.dbnum,
                handoff_sesno.max(0) as u32,
            )
            .await
            {
                Ok(pending) => Ok(pending),
                Err(error) => {
                    warnings.push(format!("读取/折叠持久化跨库交接失败: {error:#}"));
                    Err(())
                }
            }
        } else {
            Ok(None)
        };
        match pending_handoff {
            Err(()) => {
                side_effect_failed = true;
                registry.set_unit_totals(&job.task_id, 0);
                (Vec::new(), true)
            }
            Ok(pending) => {
                let (generation, folded) = take_handoff(pending, &mut work);
                consumed_handoff_generation = generation;
                let mut worklist = task_worklist(
                    job,
                    handoff_sesno,
                    new_units,
                    derived_units,
                    &side_actions,
                    folded,
                    warnings,
                );
                limit_model_work(&mut worklist, &mut work, |unit| Some(unit.noun.as_str()));
                work.planned = worklist.len();
                model_execution.planned = Some(crate::runtime_exec::batch_types::FrozenModelRoots::new(
                    worklist.iter().map(|u| (u.dbnum, u.root_refno.clone())),
                ));
                run_unit_worklist(
                    &mut model_execution.catalogue,
                    env,
                    mgr,
                    registry,
                    &job.task_id,
                    worklist,
                    progress,
                    warnings,
                    &rooms,
                )
                .await
            }
        }
    } else {
        registry.set_unit_totals(&job.task_id, 0);
        (Vec::new(), true)
    };
    // 初始化的模型单元已经在编排里直写完成：逐根回执并进本任务的单元清单（面板 / 判决 / 聚合状态
    let initialization_closed_task = initialization.is_some();
    let init_progress = initialization.as_ref().map(|init| init.model_progress.clone());
    if let Some(init) = initialization.take() {
        model_execution.stamped = initialization_covers_model(&init);
        model_execution.planned = init.planned_roots;
        if (job.has_model_request() || init.model.is_some()) && !model_execution.stamped {
            warnings.push("整库初始化未能确认模型全部完成并盖上水位，保留补算缺口".to_owned());
            settlement_failed = true;
        }
        align_initialization_units(registry, &job.task_id, &init.units);
        units.extend(init.units);
    }

    // A pose target inside BRAN/HANG is deliberately removed from the cheap Transform
    // worklist and promoted to root regeneration.  Some root generators replace the
    // member's inst_relate/AABB directly but omit that original member from their final
    if !defer_model_phase
        && !settlement_failed
        && units
            .iter()
            .all(|unit| unit.status == UnitGenStatus::Generated)
        && let Err(error) = refresh_post_regen_aabbs_for(&side_actions).await
    {
        warnings.push(format!(
            "根生成后补刷原始位姿目标 AABB 失败（本批拒绝成功）: {error:#}"
        ));
        settlement_failed = true;
    }
    side_effect_failed |= settlement_failed;

    // 整库房间重算的接力（`RoomOnly`，d-819 / ADR-073 D13）：规划器排了 `RoomOnly` 工作项（本窗碰了
    // 房间定义族），或开工前对齐换了房间代号。真跑在执行体收尾段——本批根刷盘之后（那时本库没有
    work.failed = side_effect_failed || (work.executed && model_execution.planned.is_none());
    let model_progress = if !job.db_type.eq_ignore_ascii_case("DESI") {
        Default::default()
    } else if let Some(progress) = init_progress {
        progress
    } else {
        summarize_work(work, task_scope(job), &units, warnings)
    };
    side_effect_failed |= handoff_persist_failed
        || (matches!(model_progress.model_execution, Some(ExecutionState::Failed | ExecutionState::Incomplete))
            && model_progress.model_pending_reason != Some(ModelPendingReason::WindowRemainder));
    let room_recompute = if defer_model_phase || side_effect_failed {
        None
    } else {
        admission.into_request(&side_actions, room_reference.as_ref())
    };

    let batch_slice: Vec<DataBatchResult> = batch.clone().into_iter().collect();
    let status = include_model_side_effect_failure(
        aggregate_manual_status(&batch_slice, &units),
        side_effect_failed,
    );
    DataBatchTaskResult {
        project: job.project.clone(),
        status,
        batch,
        units,
        warnings: std::mem::take(warnings),
        model_progress,
        model_verdict: None,
        model_caught_up_at: None,
        remainder_task_id: None,
        source_handoff: None,
        keep_marker: false,
        model_phase: ModelPhase::for_window(initialization_closed_task, defer_model_phase),
        rvm_verification: None,
        model_execution,
        room_recompute,
        // 整库请求已由模型执行体接管。
        room_generation_at_start: None,
        // 收尾的定向房间重算复用这一台（H1）。
        room_calculator: rooms.frozen().cloned(),
        consumed_handoff_generation,
    }
}

pub(crate) fn batch_regen_is_allowed(non_regen_failed: bool) -> bool {
    !non_regen_failed
}

pub(crate) fn model_phase_is_deferred(model_incremental: bool, data_applied: bool) -> bool {
    !model_incremental || !data_applied
}

async fn run_room_half<T>(
    defer_model_phase: bool,
    db_type: &str,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    if room_half_applies(defer_model_phase, db_type) {
        Some(work.await)
    } else {
        None
    }
}

/// 本任务要不要在开工前对齐房间参照、冻房间计算器、查 durable 对齐欠账（GitHub #69）：
/// 同一次 SAVEWORK 的设计库窗口前头，对齐就是替设计库付那次重建。
pub(crate) fn room_half_applies(defer_model_phase: bool, db_type: &str) -> bool {
    !defer_model_phase
        && DataPhase::of_db_type(db_type) != DataPhase::Meta
}

/// 还没失败过的可解析根才并进批量重生成（ADR-012）；失败过的逐根跑，让它的错误自己说出口。
pub(crate) fn unit_joins_regen_batch(task: &UnitTask) -> bool {
    crate::model::window_root_plan::root_joins_regen_batch(task.attempts, &task.root_refno)
}

pub(crate) async fn run_single_unit(
    catalogue: &mut crate::model::types::CatalogueEvidence,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    task_id: &str,
    task: crate::runtime_exec::manual_update::UnitTask,
    progress: &Option<ManualUpdateProgress>,
    emit_started: bool,
    rooms: Option<Arc<crate::room::model::MemoryRoomCalculator>>,
) -> ModelUnitResult {
    use crate::runtime_exec::manual_update::{
        emit, generate_unit_model_with_rooms, generation_root_lock,
    };

    if emit_started {
        emit(
            progress,
            ManualUpdateEvent::ModelUnitStarted {
                dbnum: task.dbnum,
                root_refno: task.root_refno.clone(),
                noun: task.noun.clone(),
            },
        );
    }

    let unit_started = std::time::Instant::now();
    let outcome = {
        let lock = generation_root_lock(&task.root_refno);
        let _guard = lock.lock().await;
        generate_unit_model_with_rooms(mgr, &task.root_refno, rooms).await
    };
    let outcome = outcome.map(|observed| catalogue.extend(observed));
    let generation_error = outcome.as_ref().err().map(|error| format!("{error:#}"));
    // 生成结果直接进回执，失败另记根账本。
    if let (Err(cause), Some(error)) = (&outcome, generation_error.as_deref()) {
        mark_generation_failed(
            task.dbnum,
            &task.root_refno,
            &task.noun,
            task.source_end_sesno,
            error,
            FailureEvidence::of(&mgr.increment, cause),
        );
    }
    let (status, attempts, message) = match outcome {
        Ok(()) => (UnitGenStatus::Generated, task.attempts, None),
        Err(_) => (UnitGenStatus::Failed, task.attempts + 1, generation_error),
    };
    let unit_ms = unit_started.elapsed().as_millis();
    match &message {
        None => println!(
            "  交付单元生成成功 dbnum={} root={} noun={} 尝试={attempts}（耗时 {unit_ms}ms）",
            task.dbnum, task.root_refno, task.noun
        ),
        Some(reason) => println!(
            "  交付单元生成失败 dbnum={} root={} noun={} 尝试={attempts}（耗时 {unit_ms}ms）: {reason}",
            task.dbnum, task.root_refno, task.noun
        ),
    }
    emit(
        progress,
        ManualUpdateEvent::ModelUnitFinished {
            dbnum: task.dbnum,
            root_refno: task.root_refno.clone(),
            success: status == UnitGenStatus::Generated,
            message: message.clone(),
        },
    );
    registry.bump_units_done(task_id);
    ModelUnitResult {
        dbnum: task.dbnum,
        root_refno: task.root_refno,
        noun: task.noun,
        status,
        attempts,
        message,
        old_owner: task.old_owner,
        new_owner: task.new_owner,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    }
}

/// 两条便宜路（刚体前移 ADR-066 B6、单元级发布 ADR-080 D9）完成的根**就地**落库（× ADR-072 D4）：
/// `persist_roots_batched` 合块写进库、空间树随之就地收敛。SUL_DB 落在这里（batch_worker）而不是
pub(crate) async fn persist_republished_roots(
    env: TaskEnv<'_>,
    dbnum: u32,
    roots: &[String],
    rooms: Option<&crate::room::model::MemoryRoomCalculator>,
) -> anyhow::Result<std::collections::HashMap<String, String>> {
    use crate::model::db_adapter::persist_roots_batched;
    let refnos = roots
        .iter()
        .map(|root| crate::model::service::parse_refno(root))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if env.store_mode.is_durable() {
        // Completed roots already crossed the ModelWriteBehind::publish seam,
        // any unacknowledged landed root is tracked by write-behind before the
        crate::model::write_behind::reconcile_replayed_roots(&refnos)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        return Ok(std::collections::HashMap::new());
    }
    let batched = persist_roots_batched(
        env.persist,
        crate::model::memory_store::ModelMemoryStore::global(),
        dbnum,
        &refnos,
        rooms,
    )
    .await?;
    Ok(batched
        .failed
        .into_iter()
        .map(|(root, reason)| (root.to_string(), reason))
        .collect())
}

/// 快速发布的落库失败可由整根重算补齐。无论整组报错还是逐根报错，
/// 这里仅产生回退原因，最终状态由重算回执和后续刷盘确认决定。
fn republish_failures(
    dbnum: u32,
    operation: &str,
    roots: Vec<String>,
    persisted: anyhow::Result<std::collections::HashMap<String, String>>,
    warnings: &mut Vec<String>,
) -> std::collections::HashMap<String, String> {
    persisted.unwrap_or_else(|error| {
        warnings.push(format!(
            "dbnum={dbnum} {operation}根落库报错，本组 {} 个单元回退整根重算: {error:#}",
            roots.len()
        ));
        let reason = format!("persist error: {error:#}");
        roots.into_iter().map(|root| (root, reason.clone())).collect()
    })
}

fn retry_by_regeneration(
    mut task: UnitTask,
    reason: String,
    fallback: &mut std::collections::HashMap<String, String>,
) -> UnitTask {
    fallback.insert(task.root_refno.clone(), reason);
    // 已修改过的投影不能再套用另一种局部发布提示。
    task.transform = None;
    task.unit_publish = None;
    task
}

/// 刚体前移分流（ADR-066 B6）：把 `task.transform.is_some()` 的单元交给便宜路执行体
pub(crate) async fn run_rigid_motion_units(
    catalogue: &mut crate::model::types::CatalogueEvidence,
    env: TaskEnv<'_>,
    transform_tasks: Vec<crate::runtime_exec::manual_update::UnitTask>,
    registry: &'static TaskRegistry,
    task_id: &str,
    progress: &Option<ManualUpdateProgress>,
    fallback_reason: &mut std::collections::HashMap<String, String>,
    warnings: &mut Vec<String>,
    task_rooms: &Option<Arc<crate::room::model::MemoryRoomCalculator>>,
) -> (Vec<ModelUnitResult>, Vec<UnitTask>) {
    use crate::runtime_exec::manual_update::emit;
    let mut results = Vec::new();
    let mut requeue = Vec::new();

    let service = match crate::model::service::E3dModelService::from_current().await
    {
        Ok(service) => service,
        Err(error) => {
            warnings.push(format!(
                "刚体前移取服务失败，{} 个单元全部回退整根重算: {error:#}",
                transform_tasks.len()
            ));
            for mut task in transform_tasks {
                fallback_reason.insert(
                    task.root_refno.clone(),
                    format!("rigid-motion service unavailable: {error:#}"),
                );
                task.transform = None;
                requeue.push(task);
            }
            return (results, requeue);
        }
    };

    // 执行体一次只吃一个 target_sesno：按 (dbnum, 会话) 分组（一窗通常同一个）。
    let mut by_window: std::collections::BTreeMap<
        (u32, i32),
        Vec<crate::runtime_exec::manual_update::UnitTask>,
    > = std::collections::BTreeMap::new();
    for task in transform_tasks {
        by_window
            .entry((task.dbnum, task.source_end_sesno))
            .or_default()
            .push(task);
    }

    for ((dbnum, sesno), group) in by_window {
        // 便宜路只支持「投影记录左乘 Δ 后按 regen 同款合块落库」这一种发布模式。读透+durable
        let supported = (!env.data_face.is_read_through() || !env.store_mode.is_durable())
            && !crate::model_domain::model_read_route::memory_only_for(dbnum);
        if !supported {
            for mut task in group {
                fallback_reason.insert(
                    task.root_refno.clone(),
                    "unsupported publish mode for rigid motion (falls back to regen)".into(),
                );
                task.transform = None;
                requeue.push(task);
            }
            continue;
        }
        let units: Vec<crate::model::service::RigidMotionUnit> = group
            .iter()
            .map(|task| {
                // 提示整条带过来：锚点 + 算 Δ 的窗口基线 S（重放闸对回执用，S4b 审核 P0）。
                let (source_start_sesno, anchors) = task
                    .transform
                    .as_ref()
                    .map(|hint| (hint.source_start_sesno, hint.anchors()))
                    .unwrap_or_default();
                crate::model::service::RigidMotionUnit {
                    root_refno: task.root_refno.clone(),
                    source_start_sesno,
                    anchors,
                }
            })
            .collect();
        let (completed, replayed, mut fallbacks): (
            std::collections::HashSet<String>,
            std::collections::HashSet<String>,
            std::collections::HashMap<String, String>,
        ) = match service
            .republish_roots_by_rigid_motion(dbnum, sesno as u32, &units)
            .await
        {
            Ok(report) => {
                catalogue.extend(report.catalogue);
                (
                report.completed.into_iter().collect(),
                report.replayed.into_iter().collect(),
                report.fallbacks.into_iter().collect(),
            )
            }
            Err(error) => {
                warnings.push(format!(
                    "dbnum={dbnum} 刚体前移执行体报错，本组 {} 个单元全部回退: {error:#}",
                    group.len()
                ));
                (
                    std::collections::HashSet::new(),
                    std::collections::HashSet::new(),
                    group
                        .iter()
                        .map(|task| {
                            (
                                task.root_refno.clone(),
                                format!("executor error: {error:#}"),
                            )
                        })
                        .collect(),
                )
            }
        };
        // 走成的与重放的根一起合块落库（重放的投影一字未动，落库幂等；不落的话这根就漏出
        let landed_roots: Vec<String> = group
            .iter()
            .map(|task| task.root_refno.clone())
            .filter(|root| completed.contains(root) || replayed.contains(root))
            .collect();
        let persisted =
            persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref()).await;
        let mut persist_failures =
            republish_failures(dbnum, "刚体前移", landed_roots, persisted, warnings);
        for mut task in group {
            // 重放（回执已在 T）的根按完成计：投影一字未动，但落库 / 回执照做。
            let replay = replayed.contains(&task.root_refno);
            if completed.contains(&task.root_refno) || replay {
                if !catalogue.contains(&task.root_refno) {
                    requeue.push(retry_by_regeneration(
                        task, "missing generation target".into(), fallback_reason,
                    ));
                    continue;
                }
                if let Some(error) = persist_failures.remove(&task.root_refno) {
                    requeue.push(retry_by_regeneration(
                        task,
                        format!("persist transformed root: {error}"),
                        fallback_reason,
                    ));
                    continue;
                }
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitStarted {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        noun: task.noun.clone(),
                    },
                );
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitFinished {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        success: true,
                        message: None,
                    },
                );
                registry.bump_units_done(task_id);
                results.push(ModelUnitResult {
                    dbnum: task.dbnum,
                    root_refno: task.root_refno.clone(),
                    noun: task.noun.clone(),
                    status: UnitGenStatus::Generated,
                    attempts: task.attempts,
                    message: replay.then(|| {
                        "already republished at the target session (window replay); Δ was not \
                         re-applied"
                            .to_string()
                    }),
                    old_owner: task.old_owner.clone(),
                    new_owner: task.new_owner.clone(),
                    kind: UnitKind::Transform,
                    transform_fallback_reason: None,
                    unit_fallback_reason: None,
                    rooms_before: None,
                    rooms_after: None,
                    geometry_before: None,
                    geometry_after: None,
                    geometry_diff: None,
                });
            } else {
                let reason = fallbacks
                    .remove(&task.root_refno)
                    .unwrap_or_else(|| "executor did not report this root".to_string());
                fallback_reason.insert(task.root_refno.clone(), reason);
                task.transform = None;
                requeue.push(task);
            }
        }
    }
    (results, requeue)
}

/// 单元级发布分流（ADR-080 D9）：把 `task.unit_publish.is_some()` 的单元交给单元级执行体
pub(crate) async fn run_unit_publish_units(
    catalogue: &mut crate::model::types::CatalogueEvidence,
    env: TaskEnv<'_>,
    unit_tasks: Vec<crate::runtime_exec::manual_update::UnitTask>,
    registry: &'static TaskRegistry,
    task_id: &str,
    progress: &Option<ManualUpdateProgress>,
    fallback_reason: &mut std::collections::HashMap<String, String>,
    warnings: &mut Vec<String>,
    task_rooms: &Option<Arc<crate::room::model::MemoryRoomCalculator>>,
) -> (Vec<ModelUnitResult>, Vec<UnitTask>) {
    use crate::runtime_exec::manual_update::emit;
    let mut results = Vec::new();
    let mut requeue = Vec::new();

    let service = match crate::model::service::E3dModelService::from_current().await
    {
        Ok(service) => service,
        Err(error) => {
            warnings.push(format!(
                "单元级发布取服务失败，{} 个单元全部回退整根重算: {error:#}",
                unit_tasks.len()
            ));
            for mut task in unit_tasks {
                fallback_reason.insert(
                    task.root_refno.clone(),
                    format!("unit-level publish service unavailable: {error:#}"),
                );
                task.unit_publish = None;
                requeue.push(task);
            }
            return (results, requeue);
        }
    };

    // 执行体一窗算一份计划：按 (dbnum, 基线 S, 目标 T) 分组（一批通常就是一窗）。
    let mut by_window: std::collections::BTreeMap<
        (u32, u32, i32),
        Vec<crate::runtime_exec::manual_update::UnitTask>,
    > = std::collections::BTreeMap::new();
    for task in unit_tasks {
        let base = task
            .unit_publish
            .map(|hint| hint.source_start_sesno)
            .unwrap_or_default();
        by_window
            .entry((task.dbnum, base, task.source_end_sesno))
            .or_default()
            .push(task);
    }

    for ((dbnum, base_sesno, sesno), group) in by_window {
        // 与刚体路同一条准入：便宜路只支持「改内存投影后按 regen 同款合块落库」这一种发布模式。
        let supported = (!env.data_face.is_read_through() || !env.store_mode.is_durable())
            && !crate::model_domain::model_read_route::memory_only_for(dbnum);
        if !supported {
            for mut task in group {
                fallback_reason.insert(
                    task.root_refno.clone(),
                    "unsupported publish mode for unit-level publish (falls back to regen)".into(),
                );
                task.unit_publish = None;
                requeue.push(task);
            }
            continue;
        }
        let units: Vec<crate::model::service::UnitPublishUnit> = group
            .iter()
            .map(
                |task| crate::model::service::UnitPublishUnit {
                    root_refno: task.root_refno.clone(),
                    source_start_sesno: base_sesno,
                    // D10：规划器点名「只被 no_model 候选碰到」的根，空子计划许只推回执。
                    no_model_only: task.unit_publish.is_some_and(|hint| hint.no_model_only),
                },
            )
            .collect();
        let started = std::time::Instant::now();
        let (completed, replayed, mut fallbacks, receipt_only): (
            std::collections::HashSet<String>,
            std::collections::HashSet<String>,
            std::collections::HashMap<String, String>,
            std::collections::HashSet<String>,
        ) = match service
            .republish_roots_by_unit_delta_from_window(dbnum, base_sesno, sesno as u32, &units)
            .await
        {
            Ok(report) => {
                catalogue.extend(report.catalogue);
                (
                report.completed.into_iter().collect(),
                report.replayed.into_iter().collect(),
                report.fallbacks.into_iter().collect(),
                report.receipt_only.into_iter().collect(),
            )
            }
            Err(error) => {
                warnings.push(format!(
                    "dbnum={dbnum} 单元级发布执行体报错，本组 {} 个单元全部回退: {error:#}",
                    group.len()
                ));
                (
                    std::collections::HashSet::new(),
                    std::collections::HashSet::new(),
                    group
                        .iter()
                        .map(|task| {
                            (
                                task.root_refno.clone(),
                                format!("executor error: {error:#}"),
                            )
                        })
                        .collect(),
                    std::collections::HashSet::new(),
                )
            }
        };
        println!(
            "  单元级发布 dbnum={dbnum} 窗口 {base_sesno}→{sesno}：{} 根走成（其中 {} 根只推回执）/ {} 根重放 / {} 根回退整根重算（耗时 {}ms）",
            completed.len(),
            receipt_only.len(),
            replayed.len(),
            fallbacks.len(),
            started.elapsed().as_millis()
        );
        // 走成的与重放的根一起合块落库（重放的投影一字未动，落库幂等；不落的话这根就漏出
        let landed_roots: Vec<String> = group
            .iter()
            .map(|task| task.root_refno.clone())
            .filter(|root| completed.contains(root) || replayed.contains(root))
            .collect();
        let persisted =
            persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref()).await;
        let mut persist_failures =
            republish_failures(dbnum, "单元级发布", landed_roots, persisted, warnings);
        for mut task in group {
            let replay = replayed.contains(&task.root_refno);
            if completed.contains(&task.root_refno) || replay {
                if !catalogue.contains(&task.root_refno) {
                    requeue.push(retry_by_regeneration(
                        task, "missing generation target".into(), fallback_reason,
                    ));
                    continue;
                }
                if let Some(error) = persist_failures.remove(&task.root_refno) {
                    requeue.push(retry_by_regeneration(
                        task,
                        format!("persist unit-published root: {error}"),
                        fallback_reason,
                    ));
                    continue;
                }
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitStarted {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        noun: task.noun.clone(),
                    },
                );
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitFinished {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        success: true,
                        message: None,
                    },
                );
                registry.bump_units_done(task_id);
                let message = if replay {
                    Some(
                        "already republished at the target session (window replay); the partial \
                         manifest was not re-applied"
                            .to_string(),
                    )
                } else if receipt_only.contains(&task.root_refno) {
                    // D10：只被 no_model 候选碰到的根——一件几何都没重建，只把回执推到 T。
                    Some(
                        "touched only by no_model candidates; no unit under this root changed, \
                         receipt advanced to the target session without rebuilding geometry (D10)"
                            .to_string(),
                    )
                } else {
                    None
                };
                results.push(ModelUnitResult {
                    dbnum: task.dbnum,
                    root_refno: task.root_refno.clone(),
                    noun: task.noun.clone(),
                    status: UnitGenStatus::Generated,
                    attempts: task.attempts,
                    message,
                    old_owner: task.old_owner.clone(),
                    new_owner: task.new_owner.clone(),
                    kind: UnitKind::Unit,
                    transform_fallback_reason: None,
                    unit_fallback_reason: None,
                    rooms_before: None,
                    rooms_after: None,
                    geometry_before: None,
                    geometry_after: None,
                    geometry_diff: None,
                });
            } else {
                let reason = fallbacks
                    .remove(&task.root_refno)
                    .unwrap_or_else(|| "executor did not report this root".to_string());
                fallback_reason.insert(task.root_refno.clone(), reason);
                task.unit_publish = None;
                requeue.push(task);
            }
        }
    }
    (results, requeue)
}

/// Fresh roots share one generator pass; retries remain isolated.
/// 不再拿数据窗口的 `(start, end)` 走 e3d-model 的单元级 `apply_window`。
/// `rooms` 是本任务开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，B/T1）：批量重生成与逐根重试
/// `room calculator unavailable for this task`，与这里同一句）。
pub(crate) async fn run_unit_worklist(
    catalogue: &mut crate::model::types::CatalogueEvidence,
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    task_id: &str,
    worklist: Vec<crate::runtime_exec::manual_update::UnitTask>,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
    rooms: &crate::room::edge_recompute::TaskRoomCalculator,
) -> (Vec<ModelUnitResult>, bool) {
    use crate::runtime_exec::manual_update::{emit, generation_root_lock};

    let planned = worklist.len();
    registry.set_unit_totals(task_id, planned as u32);
    let started = std::time::Instant::now();
    let dbnum = worklist.first().map(|task| task.dbnum);
    let mut results = Vec::with_capacity(worklist.len());

    if let Some(reason) = rooms.unavailable()
        && !worklist.is_empty()
    {
        if let Some(dbnum) = dbnum {
            println!(
                "模型生成跳过 dbnum={dbnum} 交付单元={}：本任务冻不出房间计算器，每根按「房间算不出来」记失败（ADR-073 D2）: {reason}",
                worklist.len()
            );
        }
        for task in worklist {
            mark_generation_failed(
                task.dbnum,
                &task.root_refno,
                &task.noun,
                task.source_end_sesno,
                reason,
                FailureEvidence::Circumstance,
            );
            emit(
                progress,
                ManualUpdateEvent::ModelUnitFinished {
                    dbnum: task.dbnum,
                    root_refno: task.root_refno.clone(),
                    success: false,
                    message: Some(reason.to_string()),
                },
            );
            registry.bump_units_done(task_id);
            results.push(ModelUnitResult {
                dbnum: task.dbnum,
                root_refno: task.root_refno,
                noun: task.noun,
                status: UnitGenStatus::Failed,
                attempts: task.attempts + 1,
                message: Some(reason.to_string()),
                old_owner: task.old_owner,
                new_owner: task.new_owner,
                kind: UnitKind::Regen,
                transform_fallback_reason: None,
                unit_fallback_reason: None,
                rooms_before: None,
                rooms_after: None,
                geometry_before: None,
                geometry_after: None,
                geometry_diff: None,
            });
        }
        results.sort_by(|left, right| {
            (left.dbnum, left.root_refno.as_str()).cmp(&(right.dbnum, right.root_refno.as_str()))
        });
        return (results, true);
    }

    // 退避中的根（GitHub #72 / ADR-090 D1）：上次失败后的退避期没过、源也没前移，这一轮不重算。单元记失败，
    let (deferred, worklist) = split_backing_off_units(worklist, Instant::now());
    if let (Some(dbnum), Some((_, soonest))) = (
        dbnum,
        deferred
            .iter()
            .min_by_key(|(_, deferral)| deferral.remaining),
    ) {
        println!(
            "模型根退避 dbnum={dbnum} 本轮不重算 {} 根（最快 {}s 后到期；失败根逐次翻倍退避，30 s 起、10 min 封顶）",
            deferred.len(),
            soonest.remaining.as_secs()
        );
    }
    for (task, deferral) in deferred {
        let message = backoff_message(&deferral);
        emit(
            progress,
            ManualUpdateEvent::ModelUnitFinished {
                dbnum: task.dbnum,
                root_refno: task.root_refno.clone(),
                success: false,
                message: Some(message.clone()),
            },
        );
        registry.bump_units_done(task_id);
        results.push(ModelUnitResult {
            dbnum: task.dbnum,
            root_refno: task.root_refno,
            noun: task.noun,
            status: UnitGenStatus::Failed,
            attempts: task.attempts,
            message: Some(message),
            old_owner: task.old_owner,
            new_owner: task.new_owner,
            kind: UnitKind::Regen,
            transform_fallback_reason: None,
            unit_fallback_reason: None,
            rooms_before: None,
            rooms_after: None,
            geometry_before: None,
            geometry_after: None,
            geometry_diff: None,
        });
    }
    let task_rooms = rooms.frozen().cloned();

    // 房间归属的「前」在这里拍：下面三条路（刚体 / 单元级 / 整根）都会在落库事务里先删边再插边，
    let snapshot_roots: Vec<String> = worklist
        .iter()
        .map(|task| task.root_refno.clone())
        .collect();
    let snapshot_started = Instant::now();
    // 门（空表 / 根数上限 / 房间归属开关 / 读透形态）是 `unit_room_snapshot::gate_skips` 的判据，
    // 与「后」快照同一套；走 `_on` 版不再经过包装层，判定由这里显式调。
    let snapshot_gated = crate::room::pending::any_pending()
        || crate::model_domain::unit_room_snapshot::gate_skips(
        &snapshot_roots,
        crate::options::room_membership(),
        env.data_face,
    );
    let rooms_before = if snapshot_gated {
        std::collections::HashMap::new()
    } else {
        match crate::model_domain::unit_room_snapshot::snapshot_on(env.db, &snapshot_roots).await
        {
            Ok(map) => map,
            Err(error) => {
                log::warn!("单元房间快照读失败，回执里不带房间前后: {error:#}");
                std::collections::HashMap::new()
            }
        }
    };
    let rooms_before_ms = snapshot_started.elapsed().as_millis();
    // 几何的「前」同一处拍（计划 2026-10-24 W4）：整根重算先删行再写行，过了这一行就问不到了。
    let geometry_gated =
        crate::model::unit_geometry_snapshot::gate_skips(&snapshot_roots, env.data_face);
    let geometry_before = if geometry_gated {
        std::collections::HashMap::new()
    } else {
        crate::model::unit_geometry_snapshot::snapshot_on(env.db, &snapshot_roots).await
    };
    // 两次快照的账要自己出声（#66：第一版按构件扫 `room_relate` 整表，60 根一窗前后共 29 分钟藏在「数据应用+模型生成」里）。
    println!(
        "[单元快照] 开工前 根={} 房间 {}ms（拍到 {} 根） 几何 {}ms（拍到 {} 根）",
        snapshot_roots.len(),
        rooms_before_ms,
        rooms_before.len(),
        snapshot_started.elapsed().as_millis() - rooms_before_ms,
        geometry_before.len()
    );

    // 刚体前移分流（ADR-066 B6）：先把「只动摆放」的单元交给便宜路执行体。走成的记 Transform 回执；
    let (transform_tasks, mut worklist): (Vec<_>, Vec<_>) = worklist
        .into_iter()
        .partition(|task| task.transform.is_some());
    let mut fallback_reason: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    if !transform_tasks.is_empty() {
        let (mut transform_results, requeue) = run_rigid_motion_units(
            catalogue,
            env,
            transform_tasks,
            registry,
            task_id,
            progress,
            &mut fallback_reason,
            warnings,
            &task_rooms,
        )
        .await;
        worklist.extend(requeue);
        results.append(&mut transform_results);
    }

    // 单元级发布分流（ADR-080 D9）：排在刚体路**之后**、整根重算**之前**（实施约束 7：transform 优先、
    let (unit_tasks, mut worklist): (Vec<_>, Vec<_>) = worklist
        .into_iter()
        .partition(|task| task.unit_publish.is_some());
    let mut unit_fallback_reason: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    if !unit_tasks.is_empty() {
        let (mut unit_results, requeue) = run_unit_publish_units(
            catalogue,
            env,
            unit_tasks,
            registry,
            task_id,
            progress,
            &mut unit_fallback_reason,
            warnings,
            &task_rooms,
        )
        .await;
        worklist.extend(requeue);
        results.append(&mut unit_results);
    }

    let (batchable, singles): (Vec<_>, Vec<_>) =
        worklist.into_iter().partition(unit_joins_regen_batch);
    if let Some(dbnum) = dbnum {
        println!(
            "模型生成开始 dbnum={dbnum} 交付单元={}（批量重生成 {} / 逐根 {}）",
            batchable.len() + singles.len(),
            batchable.len(),
            singles.len()
        );
    }

    // 只在会积满写批次的大工作单上跟踪。让出所有生成锁后才等写后台。
    let mut pressure = crate::model::write_behind::GenerationPressure::default();
    let pace = env.store_mode.is_durable()
        && batchable.len() + singles.len() >= crate::model::write_behind::GENERATION_BACKLOG;
    if !batchable.is_empty() {
        // 与 durable drain 使用同一个 execution-group 上限。初始化可能一次规划数万根；
        let group_size = crate::options::model_regen_execution_group().max(1);
        let mut batchable = batchable.into_iter();
        loop {
            let group = batchable.by_ref().take(group_size).collect::<Vec<_>>();
            if group.is_empty() {
                break;
            }
            for task in &group {
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitStarted {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        noun: task.noun.clone(),
                    },
                );
            }
            let roots = group
                .iter()
                .map(|task| task.root_refno.clone())
                .collect::<Vec<_>>();
            let mut lock_roots = roots.clone();
            lock_roots.sort_unstable();
            lock_roots.dedup();
            // 排序去重是防死锁纪律：多个持有者必须按同一顺序（refno 字典序）获取。
            let locks = lock_roots
                .iter()
                .map(|root| generation_root_lock(root))
                .collect::<Vec<_>>();
            let mut guards = Vec::with_capacity(locks.len());
            for lock in &locks {
                guards.push(lock.lock().await);
            }
            let batch_started = std::time::Instant::now();
            let report =
                crate::runtime_exec::model_refresh::ModelRefreshPolicy::generate_roots_report(
                    mgr,
                    &roots,
                    task_rooms.clone(),
                )
                .await;
            let whole_batch_failed = report.is_err();
            let (completed, mut failures) = match report {
                Ok(report) => (
                    {
                        catalogue.extend(report.catalogue);
                        // 生成成功也可能少了几根管：两道门（共轴 / 通径）判不画的槽位不是失败，
                        if let Some(line) = report.tubes_not_drawn.as_deref() {
                            warnings.push(match dbnum {
                                Some(dbnum) => format!("dbnum={dbnum}: {line}"),
                                None => line.to_string(),
                            });
                        }
                        report
                            .completed
                            .into_iter()
                            .collect::<std::collections::HashSet<_>>()
                    },
                    report
                        .failures
                        .into_iter()
                        .map(|failure| (failure.root, failure.error))
                        .collect::<std::collections::HashMap<_, _>>(),
                ),
                Err(error) => (
                    std::collections::HashSet::new(),
                    roots
                        .iter()
                        .cloned()
                        .map(|root| (root, format!("{error:#}")))
                        .collect(),
                ),
            };
            println!(
                "  分组重生成 {} 个根完成（成功 {} / 失败 {}，耗时 {}ms）：{}",
                roots.len(),
                completed.len(),
                failures.len(),
                batch_started.elapsed().as_millis(),
                render_roots(&roots)
            );

            // 没有 pending 行要收口了（ADR-072 D5）：成败直接进本任务的单元清单，失败根的
            let group_start = results.len();
            for task in group {
                let reported = failures.remove(&task.root_refno);
                let evidence = if reported.is_some() && !whole_batch_failed {
                    FailureEvidence::RootFault
                } else {
                    FailureEvidence::Circumstance
                };
                let message = reported.or_else(|| {
                    (!completed.contains(&task.root_refno))
                        .then(|| "生成器未返回该根的成功或失败结果".to_string())
                });
                let success = message.is_none();
                if let Some(error) = message.as_deref() {
                    mark_generation_failed(
                        task.dbnum,
                        &task.root_refno,
                        &task.noun,
                        task.source_end_sesno,
                        error,
                        evidence,
                    );
                }
                emit(
                    progress,
                    ManualUpdateEvent::ModelUnitFinished {
                        dbnum: task.dbnum,
                        root_refno: task.root_refno.clone(),
                        success,
                        message: message.clone(),
                    },
                );
                registry.bump_units_done(task_id);
                results.push(ModelUnitResult {
                    dbnum: task.dbnum,
                    root_refno: task.root_refno,
                    noun: task.noun,
                    status: if success {
                        UnitGenStatus::Generated
                    } else {
                        UnitGenStatus::Failed
                    },
                    attempts: task.attempts + u32::from(!success),
                    message,
                    old_owner: task.old_owner,
                    new_owner: task.new_owner,
                    kind: UnitKind::Regen,
                    transform_fallback_reason: None,
                    unit_fallback_reason: None,
                    rooms_before: None,
                    rooms_after: None,
                    geometry_before: None,
                    geometry_after: None,
                    geometry_diff: None,
                });
            }
            drop(guards);
            drop(locks);
            if pace && (!batchable.as_slice().is_empty() || !singles.is_empty()) {
                pressure
                    .after_group(generated_roots(&results[group_start..]))
                    .await;
            }
        }
    }

    let mut singles = singles.into_iter();
    while let Some(task) = singles.next() {
        let result = run_single_unit(
            catalogue,
            mgr,
            registry,
            task_id,
            task,
            progress,
            true,
            task_rooms.clone(),
        )
        .await;
        if pace && !singles.as_slice().is_empty() {
            pressure
                .after_group(generated_roots(std::slice::from_ref(&result)))
                .await;
        }
        results.push(result);
    }
    if !pressure.waited.is_zero() {
        println!(
            "模型生成节流 任务={task_id} 等待写库={}ms",
            pressure.waited.as_millis()
        );
    }
    // 回退单元的回执上填「原本判成 transform、执行期回退整根重算」的原因（B6）——完成的 Transform
    if !fallback_reason.is_empty() {
        for result in &mut results {
            if let Some(reason) = fallback_reason.get(&result.root_refno) {
                result.transform_fallback_reason = Some(reason.clone());
            }
        }
    }
    // 同款：带着单元级发布提示、执行期回退整根重算的单元记下原因（ADR-080 D8：回退不静默）——
    if !unit_fallback_reason.is_empty() {
        for result in &mut results {
            if let Some(reason) = unit_fallback_reason.get(&result.root_refno) {
                result.unit_fallback_reason = Some(reason.clone());
            }
        }
    }
    // 房间的「前」搬上回执；「后」**不在这里拍**（GitHub #71）：刚体前移 / 单元级发布的房间边由 write-behind
    // 刷盘时重算落库（`[model-write-behind] … room_recomputed`），整根重算的边也随模型行在刷盘那一笔里落——
    // 此刻库上还是旧边，拍到的「后」等于「前」，跨房位移在回执上成了「房间没变」。「后」由
    // [`snapshot_rooms_after`] 在任务等到 durable ACK、房间重算跑完之后补（`execute_frozen_batch`）；
    if !rooms_before.is_empty() {
        for result in &mut results {
            result.rooms_before = rooms_before.get(&result.root_refno).cloned();
        }
    }
    // 几何的「后」照旧在这里拍：`unit_geometry_snapshot` 先问投影，投影里就是这进程刚算好的「后」。
    let after_started = Instant::now();
    if !geometry_before.is_empty() {
        let geometry_after =
            crate::model::unit_geometry_snapshot::snapshot_on(env.db, &snapshot_roots)
                .await;
        for result in &mut results {
            let before = geometry_before.get(&result.root_refno);
            let after = geometry_after.get(&result.root_refno);
            result.geometry_before = before.map(|g| g.summary.clone());
            result.geometry_after = after.map(|g| g.summary.clone());
            result.geometry_diff = match (before, after) {
                (Some(before), Some(after)) => Some(
                    crate::model::unit_geometry_snapshot::diff(before, after),
                ),
                _ => None,
            };
        }
    }
    if !geometry_before.is_empty() {
        println!(
            "[单元快照] 收尾后 根={} 几何 {}ms（房间的「后」等刷盘之后再拍）",
            snapshot_roots.len(),
            after_started.elapsed().as_millis()
        );
    }
    results.sort_by(|left, right| {
        (left.dbnum, left.root_refno.as_str()).cmp(&(right.dbnum, right.root_refno.as_str()))
    });
    if let Some(dbnum) = dbnum {
        let generated = results
            .iter()
            .filter(|unit| unit.status == UnitGenStatus::Generated)
            .count();
        println!(
            "模型生成完成 dbnum={dbnum} 成功={generated} 失败={}（耗时 {}ms）",
            results.len() - generated,
            started.elapsed().as_millis()
        );
    }
    let failed = worklist_failed(planned, &results);
    (results, failed)
}

fn worklist_failed(planned: usize, results: &[ModelUnitResult]) -> bool {
    results.len() != planned || results.iter().any(|unit| unit.status != UnitGenStatus::Generated)
}

/// 一次增量批次的完成行（issue #12）。
/// 完成行此前只报 dbnum / task / 状态，整条链路只有各阶段的耗时毫秒、没有一个
/// 墙钟时刻：在 E3D 里 SAVEWORK 的人对着控制台，分不清眼前这批日志是不是自己
pub(crate) fn render_batch_finished_line<Tz: chrono::TimeZone>(
    dbnum: u32,
    task_id: &str,
    state: &str,
    (start_sesno, end_sesno): (i32, i32),
    save_time: Option<&str>,
    (added, modified, deleted): (usize, usize, usize),
    total_ms: u128,
    finished_at: chrono::DateTime<Tz>,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!(
        "[增量] 执行完毕 task={task_id} dbnum={dbnum} 状态={state} 保存时间={} \
         会话区间={start_sesno}..={end_sesno} 新增={added} 修改={modified} 删除={deleted} \
         合计={} 总耗时={total_ms}ms 完成时间={}",
        save_time.unwrap_or("未解析"),
        added + modified + deleted,
        finished_at.format("%Y-%m-%d %H:%M:%S")
    )
}

/// 完成行后面那行分步账（GitHub #69）：`steps` 是登记表按阶段切换结算出来的（[`TaskStep`]），
pub(crate) fn render_batch_steps_line(dbnum: u32, task_id: &str, steps: &[TaskStep], dropped: u64) -> String {
    let mut line = format!("[增量] 分步耗时 task={task_id} dbnum={dbnum}");
    if dropped > 0 {
        line.push_str(&format!(" 前{dropped}步被挤掉"));
    }
    if steps.is_empty() {
        line.push_str(" 无阶段记录");
    }
    for step in steps {
        line.push(' ');
        line.push_str(&step.name);
        line.push('=');
        line.push_str(&step.ms.to_string());
        line.push_str("ms");
        if !step.ok {
            line.push_str("(未走完)");
        }
    }
    line
}

/// 失败批次的原因行。
/// 完成行只报 `状态=failed`；原因在 `result.batch.message` 或单元清单里，而那句话此前**只**
/// 进任务回执，控制台上唯一的提示是「失败原因见本批回执」——把人指向一个当时未
/// 在那台机器前面。2026-08-27 的 SYST 8191 就是这个形状：屏幕上一整屏阶段日志把
/// - warnings 截断并报剩余条数：净窗口的口径标注一条就一百多字，整串打出来会把
pub(crate) fn render_failure_reason_lines(
    dbnum: u32,
    task_id: &str,
    batch: Option<&DataBatchResult>,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> Vec<String> {
    const SHOWN: usize = 3;
    let head = format!("[增量] 失败原因 task={task_id} dbnum={dbnum}");
    let (reason, from) = failure_reason(batch, units, warnings);

    let mut out = vec![format!("{head} 来源={from} {reason}")];
    for warning in warnings.iter().take(SHOWN) {
        out.push(format!("{head} 伴随告警 {warning}"));
    }
    if let Some(rest) = warnings.len().checked_sub(SHOWN).filter(|rest| *rest > 0) {
        out.push(format!(
            "{head} 伴随告警 …另有 {rest} 条，见 /api/v1/tasks/{task_id}"
        ));
    }
    out
}

/// 这一批失败的那句原话，以及它是从哪儿来的。
/// 自己抛的原话，`warnings.last()` 在硬失败路径上很可能只是一条口径标注。
/// 标注——告警是空的时候落到最后那句兜底话上，一次原因明明白白的失败被说成了引擎缺陷。兜底话只留给三样
pub(crate) fn failure_reason(
    batch: Option<&DataBatchResult>,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> (String, &'static str) {
    let message = batch.and_then(|batch| batch.message.as_deref());
    let roots = failed_roots_summary(units);
    // 已应用的批次里 `message` 是回执不是原因：回执只说失败了几根，是哪几根、各报什么错只在
    // 单元清单里（GitHub #154）。让回执抢走这一句，失败账、`/health` 与面板就只剩一个数字。
    if batch.is_some_and(|batch| batch.status == BatchStatus::Applied)
        && let Some(roots) = &roots
    {
        // 回执拼在后面而不是丢掉：它带着窗口与水位口径，翻记录的人只有这一句可看。
        return match message {
            Some(receipt) => (format!("{roots}（{receipt}）"), REASON_FROM_UNITS),
            None => (roots.clone(), REASON_FROM_UNITS),
        };
    }
    if let Some(message) = message {
        return (message.to_string(), "result.batch.message");
    }
    if let Some(roots) = roots {
        return (roots, REASON_FROM_UNITS);
    }
    match warnings.last() {
        Some(warning) => (
            warning.clone(),
            "warnings.last()（本批没有 batch，多半是冻结重扫阶段就失败了）",
        ),
        None => (
            "本批既无回执消息、也没有没生成成的根、也无告警——这是引擎缺陷，请带走 logs/ 整个目录"
                .to_string(),
            "无",
        ),
    }
}

/// [`failed_roots_summary`] 里点名几根；多的只报个数。
pub(crate) const FAILED_ROOTS_SHOWN: usize = 3;
/// [`failed_roots_summary`] 里每根的错误原话最多留几个字；全文在任务回执的单元清单里。
pub(crate) const FAILED_ROOT_ERROR_CHARS: usize = 200;

/// 没生成成的根的一句话摘要（GitHub #154）：一共几根，前 [`FAILED_ROOTS_SHOWN`] 根各是谁（根、noun）、
/// 各自的错误原话；一根失败的都没有回 `None`。
/// 就是告警里不相干的最后一条，告警是空的时候是兜底话、是「引擎缺陷」。
/// 错误原话取单元自己的 `message`——生成器报的错、`durable flush: …`、退避中没重算的那句（带着上次的错）——
pub(crate) fn failed_roots_summary(units: &[ModelUnitResult]) -> Option<String> {
    let failed = units
        .iter()
        .filter(|unit| unit.status != UnitGenStatus::Generated);
    let total = failed.clone().count();
    if total == 0 {
        return None;
    }
    let mut previous: Option<&str> = None;
    let mut named = Vec::with_capacity(FAILED_ROOTS_SHOWN);
    for unit in failed.take(FAILED_ROOTS_SHOWN) {
        let error = unit
            .message
            .as_deref()
            .map(str::trim)
            .filter(|message| !message.is_empty());
        let said = match error {
            None => "没有留下错误信息".to_string(),
            Some(error) if previous == Some(error) => "同上".to_string(),
            Some(error) => {
                let one_line = error.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut clipped = one_line
                    .chars()
                    .take(FAILED_ROOT_ERROR_CHARS)
                    .collect::<String>();
                if one_line.chars().nth(FAILED_ROOT_ERROR_CHARS).is_some() {
                    clipped.push('…');
                }
                clipped
            }
        };
        previous = error;
        let noun = unit.noun.trim();
        named.push(if noun.is_empty() {
            format!("{}：{said}", unit.root_refno)
        } else {
            format!("{}（{noun}）：{said}", unit.root_refno)
        });
    }
    let mut summary = format!("{total} 根没生成成：{}", named.join("；"));
    if total > FAILED_ROOTS_SHOWN {
        summary.push_str(&format!("；另有 {} 根", total - FAILED_ROOTS_SHOWN));
    }
    Some(summary)
}

/// 失败账上记的那句「这一次败在哪」：`/health.batch_failures.<dbnum>.reason`、阶段阻断、整库重排次数账
/// （`/health.whole_library_retries.<dbnum>.reason`）用它，到上限停下时它接在 [`whole_library_cap_message`]
/// 的「最近一次」后面。
/// 带数据窗口的任务不看单元清单，照旧取告警的最后一条：它记进失败账是因为数据窗口没收口，口径不变。
pub(crate) fn ledger_failure_sentence(
    dbnum: u32,
    intent: BatchIntent,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> String {
    let roots = (intent == BatchIntent::ModelOnly)
        .then(|| failed_roots_summary(units))
        .flatten();
    roots
        .or_else(|| warnings.last().cloned())
        .unwrap_or_else(|| format!("dbnum={dbnum} 数据批次未完整收口"))
}

/// 生成根列表的日志渲染：多到刷屏时只留前若干个。
pub(crate) fn render_roots(roots: &[String]) -> String {
    const SHOWN: usize = 8;
    let head = roots
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match roots.len().checked_sub(SHOWN) {
        Some(rest) if rest > 0 => format!("{head} …另有 {rest} 个"),
        _ => head,
    }
}

/// 阶段 / 范围刷新重扫：空闲轮的第一步；队列暂停而有节点带出的行在等时（Spec 041），主循环也调它——
pub(crate) async fn rescan_for_phase_or_scope(mgr: &Arc<AiosDBManager>) {
    let phase_rescan = mgr.increment.take_rescan_requested();
    if phase_rescan || SCOPE_DIRTY.swap(false, Ordering::SeqCst) {
        let resweep_started = Instant::now();
        let resweep = crate::runtime_exec::increment_manager::IncrementWatcher::new(mgr)
            .resweep_for_scope_change()
            .await;
        println!(
            "[scope-refresh] 范围刷新重扫耗时 {}ms（phase_rescan={phase_rescan}）",
            resweep_started.elapsed().as_millis()
        );
        if let Err(error) = resweep {
            let message = format!("阶段/范围刷新后重扫监控目录失败: {error:#}");
            println!("{message}");
            let snapshot = mgr.increment.initialization_snapshot();
            if let Some(phase) = snapshot.current_phase.and_then(|phase| match phase {
                "meta" => Some(DataPhase::Meta),
                "catalogue" => Some(DataPhase::Catalogue),
                "design" => Some(DataPhase::Design),
                _ => None,
            }) {
                mgr.increment
                    .mark_phase_failed(snapshot.epoch_id, PhaseBlocker::new(phase, message));
            }
        }
    }
}

pub(crate) async fn idle_round(mgr: &Arc<AiosDBManager>, _registry: &'static TaskRegistry) {
    rescan_for_phase_or_scope(mgr).await;
    crate::runtime_exec::model_rebuild::recover(&mgr.increment).await;

    if !crate::options::model_incremental() {
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| {
            println!(
                "模型增量阶段已关闭（DbOption.toml 的 model_incremental / 环境变量 {}）：数据批次照常提交，模型工作等阶段开启后由恢复任务按凭证缺口重排",
                crate::options::MODEL_INCREMENTAL_ENV
            );
        });
    }
    if crate::options::model_incremental() && mgr.increment.model_generation_allowed() {
        if let Some(notice) = crate::model_domain::model_type_scope::mode_notice() {
            static ANNOUNCED: std::sync::Once = std::sync::Once::new();
            ANNOUNCED.call_once(|| println!("*** {notice}"));
        }
    }
    // 最后一页执行期间可能已有新批次入队。这里直接认领并跑掉。
    let drained = runner::drain_ready_batches(mgr).await;
    // 不能把被拦下的余量当作已收敛。恢复通知由主循环消费。
    if drained.pressure_blocked || !crate::memory_accounting::may_dispatch() {
        return;
    }
    let data_outcome = idle_outcome(false, false, false, drained.ran);
    // 空间树在 `persist_roots_batched` 落完那一刻就地收敛，没有 pending 的空间意图行可等。
    let spatial_pending = false;
    let outcome = data_outcome;

    // 空间树增量变更落盘（ADR-010 落盘时机，2026-07-28 已决）：TransformOnly 的
    let aabb_persisted = match crate::spatial::aabb_tree::persist_aabb_tree_if_dirty().await {
        Ok(true) => {
            println!("空间树增量变更已写回项目树文件");
            true
        }
        Ok(false) => true,
        Err(error) => {
            println!("空间树落盘失败（保留脏标记，下一轮重试）: {error:#}");
            false
        }
    };
    let model_coverage_current = if data_outcome != IdleOutcome::Settled {
        false
    } else if mgr.increment.watch_active() {
        let mut current = true;
        for dbnum in mgr.increment.watch_dbnums() {
            match crate::model::coverage::model_coverage_current(dbnum).await {
                Ok(true) => {}
                Ok(false) => current = false,
                Err(error) => {
                    println!("模型完整性凭证检查失败 dbnum={dbnum}: {error:#}");
                    current = false;
                }
            }
        }
        current
    } else {
        true
    };
    let model_became_ready = crate::options::model_incremental()
        && data_outcome == IdleOutcome::Settled
        && !spatial_pending
        && aabb_persisted
        && model_coverage_current
        && mgr.increment.data_ready()
        && mgr.increment.mark_model_ready();
    let outcome = if model_became_ready && outcome == IdleOutcome::Settled {
        IdleOutcome::MoreWork
    } else {
        outcome
    };

    // 下一圈主循环先取新数据批次；没有新批次时再消化下一页 durable 积压。
    // `wait_for_work(IDLE_WAKE)` 于是立刻返回。持续性故障（SurrealDB 不可达之类）
    if wakes_immediately(outcome) {
        mgr.increment.wake();
    }
}

/// 一个空闲轮消化完这一页之后的处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleOutcome {
    /// 这一页干净、表里也没剩货：可以收房间轮了。
    Settled,
    /// 还有下一页，或者消化期间又来了批次：立刻回主循环再来一轮。
    MoreWork,
    /// 这一轮没有错，但前置资源正忙：不越过阶段，也不立即热循环。
    Backoff,
    /// 这一轮出错了：不收房间轮，也不唤醒，交给 `IDLE_WAKE` 退避。
    Failed,
}

pub(crate) fn idle_outcome(
    failed: bool,
    backoff: bool,
    has_backlog: bool,
    claimed_batches: usize,
) -> IdleOutcome {
    if failed {
        IdleOutcome::Failed
    } else if backoff {
        IdleOutcome::Backoff
    } else if has_backlog || claimed_batches > 0 {
        IdleOutcome::MoreWork
    } else {
        IdleOutcome::Settled
    }
}

/// 只有「确实还有活要干」才立刻回来。失败必须退避，见 [`idle_round`] 的说明。
pub(crate) fn wakes_immediately(outcome: IdleOutcome) -> bool {
    outcome == IdleOutcome::MoreWork
}

/// 把领域进度事件接到任务注册表（计数）与 WS 广播（`http_api` 门内）。
pub(crate) fn progress_sink(registry: &'static TaskRegistry, task_id: &str) -> Option<ManualUpdateProgress> {
    let tid = task_id.to_string();
    Some(Arc::new(move |event: ManualUpdateEvent| {
        registry.bump_events(&tid);
        let payload = serde_json::to_value(&event).unwrap_or_default();
        crate::events::publish(
            crate::events::Topic::Tasks,
            "task_progress",
            Some(tid.clone()),
            payload,
        );
    }))
}

fn check_frozen_identity(job: &FrozenBatch, dbnum: u32, db_type: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        dbnum == job.dbnum && db_type.eq_ignore_ascii_case(&job.db_type),
        "冻结文件身份不匹配：任务 dbnum/type={}/{}, 当前={dbnum}/{db_type}",
        job.dbnum, job.db_type
    );
    Ok(())
}

/// 在登记写入标记之前核对实际打开的文件，防止入队后同路径换库。
pub(crate) async fn refresh_candidate(job: &FrozenBatch) -> anyhow::Result<FileCandidate> {
    // 冻结源只有一个来源——队列行自己带的令牌（`record_frozen_source`）。文件轮次那一行的
    // 兜底（`recover_collecting_file_round`）随 publish 阶段退了（ADR-072 D4）：没有令牌就按
    let frozen = match job.frozen_source_token.as_deref() {
        Some(token) => {
            aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)
                .and_then(|source| source.reopen_verified())
                .map_err(|e| e.context(format!(
                    "复核文件轮次冻结源失败 {}，拒绝把新保存并入本轮",
                    job.path.display()
                )))?
        }
        None => {
            aios_e3d_record::frozen_source::FrozenSource::capture(&job.path).map_err(|e| {
                anyhow::anyhow!("打开冻结点 dabacon 冻结源失败 {}: {e}", job.path.display())
            })?
        }
    };
    check_frozen_identity(job, frozen.dbnum() as u32, frozen.db_type())?;
    // 同库新 SAVEWORK 留给数据窗。模型补算的令牌和候选必须指向同一目标，
    // 即使随后因遗留 writing 转成中断恢复也不能借用更晚的会话。
    let frozen = if job.intent == BatchIntent::ModelOnly
        && i32::try_from(frozen.target_sesno())? != job.end_sesno
    {
        frozen.reopen_verified_at(u32::try_from(job.end_sesno)?)?
    } else {
        frozen
    };
    let file_latest_sesno = i32::try_from(frozen.target_sesno())?;
    let file_name = job
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&job.file_name)
        .to_string();
    Ok(FileCandidate {
        project: job.project.clone(),
        path: job.path.clone(),
        file_name,
        db_type: frozen.db_type().to_owned(),
        db_num: frozen.dbnum() as u32,
        file_latest_sesno,
        file_size: frozen.opened_len(),
        file_modified_at: None,
        frozen: Some(frozen),
        extract_parent: crate::e3d_direct::extract_family::parent_path_of(&job.path)
            .filter(|path| path.is_file()),
    })
}

/// 仅同库、同类型、不同文件身份且已能重新冻结时才接替。接替任务在旧任务结束后派发。
pub(crate) async fn schedule_frozen_source_replacement(
    increment: &IncrementHost,
    job: &FrozenBatch,
    cause: &anyhow::Error,
) -> anyhow::Result<Option<(String, String)>> {
    use aios_e3d_record::frozen_source::FrozenSourceFault;
    if super::increment_host::rebuild::is_active(job.dbnum)
        || !matches!(cause.downcast_ref::<FrozenSourceFault>(),
            Some(FrozenSourceFault::Rollback | FrozenSourceFault::Replaced | FrozenSourceFault::MissingTarget))
    {
        return Ok(None);
    }
    let Some(token) = job.frozen_source_token.as_deref() else {
        return Ok(None);
    };
    let previous = aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)?;
    check_frozen_identity(job, previous.dbnum() as u32, previous.db_type())?;
    if !previous.matches_path(&job.path) {
        anyhow::bail!("冻结令牌路径不属于本任务");
    }
    let replacement = aios_e3d_record::frozen_source::FrozenSource::capture(&job.path)
        .map_err(|error| {
            anyhow::anyhow!(
                "旧冻结源不可读后，当前文件也尚未形成可冻结的新世代 {}: {error:#}",
                job.path.display()
            )
        })?;
    check_frozen_identity(job, replacement.dbnum() as u32, replacement.db_type())?;
    if previous.verify_path_identity().is_ok() {
        return Ok(None);
    }
    replacement.reopen_verified()?;
    let replacement_end = replacement.target_sesno() as i32;
    println!(
        "dbnum={} 旧冻结源不可读（{cause:#}），当前文件已形成新世代 sesno={replacement_end}，改排完整重建",
        job.dbnum
    );

    let first = if replacement_end == 0 { 0 } else { 1 };
    let (first_pending_sesno_time, file_latest_sesno_time) =
        crate::runtime_exec::manual_update::window_times_rfc3339(
            &job.project,
            &job.path,
            first,
            replacement_end,
        );
    let found = DiscoveredBatch {
        project: job.project.clone(),
        dbnum: job.dbnum,
        db_type: replacement.db_type().to_string(),
        phase: job.phase,
        epoch_id: job.epoch_id,
        intent: BatchIntent::Reinitialize,
        model_start_sesno: job.model_start_sesno,
        path: job.path.clone(),
        file_name: job.file_name.clone(),
        applied_sesno: 0,
        file_latest_sesno: replacement_end,
        previous_observed_sesno: 0,
        first_pending_sesno_time,
        file_latest_sesno_time,
        reinit_requested: false,
        regen_roots: job.regen_roots.clone(),
        catalogue_stamps: job.catalogue_stamps.clone(),
    };
    let outcome = increment.enqueue_replacement(&found, replacement.commit_token_json()?);
    let successor = outcome.info.task_id;
    anyhow::ensure!(!successor.is_empty() && successor != job.task_id, "冻结源替代没有独立承接任务");
    super::increment_host::rebuild::task_ended(job.dbnum, &job.task_id, Some(&successor));
    let message = format!(
        "旧文件轮次已标记为被替代；完整重建 dbnum={} sesno={} 已排队（task {successor}）",
        job.dbnum, replacement_end,
    );
    Ok(Some((successor, message)))
}

#[cfg(test)]
mod tests;
