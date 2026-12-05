//! 数据批次的唯一消费者（ADR-011 §2/§6/§7/§8；rollout 第三节）。
//!
//! 一个进程有且只有一个 worker（派发器），**无条件 spawn、不分 sync_live**：合流
//! 之后手动模式的执行同样走队列，worker 若只活在自动分支，手动模式的队列就没有
//! 消费者。出队即冻结（区间定死）；队列跑空时先消化积压（副作用补偿 + 模型待
//! 重试），再收一轮房间（ADR-010 §7 / ADR-011 §8——房间依赖「几何与 AABB 都已
//! 落定」，不跟在每个批次后面）。
//!
//! ADR-011 2026-08-09 修订：`data_batch_workers > 1` 时派发器最多让 N 个批次在飞
//! ——那条并发只论证过稳态 DESI 暂存窗口。ADR-056 退役暂存后数据批次一律独占
//! （spec 035 D10-A），派发门的空间收敛仍经 [`DATA_COMMIT_SERIAL`] 一次一个；
//! 放开稳态 DESI 直写并发见 D10-B。
//!
//! 执行体复用 [`AiosDBManager::execute_one_dbnum`]（rollout 第九节第 6 条）：
//! 它自带回退阻断、基线补全、窗口冻结与崩溃重放，两条触发路径共用同一份语义。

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

use crate::data_interface::batch_scheduler::{BatchScheduler, DispatchOutcome, FrozenBatch};
use crate::data_interface::manual_update::{
    BatchStatus, DataBatchResult, FileCandidate, ManualUpdateEvent, ManualUpdateProgress,
    ManualUpdateStatus, ModelUnitResult, UnitGenStatus, UnitKind, UnitTask,
    aggregate_manual_status, include_model_side_effect_failure, merge_unit_worklist,
};
use crate::data_interface::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::data_interface::task_registry::{TaskRegistry, TaskState, TaskStep};
use crate::data_interface::tidb_manager::AiosDBManager;



mod task_context;
mod failure_ledger;
mod runner;
pub use failure_ledger::{BatchFailurePeek, ParkCause, batch_failure_snapshot, idle_round_panic_snapshot, whole_library_retry_snapshot};
pub use runner::{DataBatchTaskResult, drain_queue_until_empty, ensure_batch_worker, worker_liveness};
#[allow(unused_imports)]
pub(crate) use task_context::*;
#[allow(unused_imports)]
pub(crate) use failure_ledger::*;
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
    let mut effective_job = job.clone();
    match crate::data_interface::write_state::load_on(env.db, job.dbnum).await {
        Ok(Some(marker)) if marker.is_writing() => {
            effective_job.intent =
                crate::data_interface::write_state::recovery_batch_intent(marker.intent);
            effective_job.reinit_requested = false;
            effective_job.model_start_sesno = None;
            let note = format!(
                "dbnum={} 上一次任务死在写库中途（intent={} {}→{}），本批转 Reinitialize 整库重建",
                job.dbnum,
                marker.intent.as_str(),
                marker.start_sesno,
                marker.end_sesno,
            );
            println!("{note}");
            warnings.push(note);
        }
        Ok(_) => {}
        Err(error) => {
            let message = format!(
                "dbnum={} 写入标记读取失败，本批不执行：无法证明库里没有未完成写入: {error:#}",
                job.dbnum
            );
            log::error!("{message}");
            warnings.push(message);
            return failed_window_result(job, warnings, "写入标记读取失败：本批不写库");
        }
    }
    let job = &effective_job;

    // issue #16：收口硬前置缺失时，老形态是整个窗口（房间预载、目录闭包、模型
    // 重生成）白跑完才一头扎进写回的无限重试——控制台无声、水位不动、重启重放
    // 同一区间。确定性缺失在开窗之前拦下，换成一条带修法的失败终态；探针连不上
    // 不定罪，写回路径的重试兜真正的持久层故障。直写回退路径共用同一收口渲染，
    // 一并受此预检保护。
    if cand.db_type.eq_ignore_ascii_case("DESI")
        && job.intent != crate::data_interface::batch_queue::BatchIntent::ModelOnly
    {
        use crate::data_interface::increment_pipeline::{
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
    crate::data_interface::debug_scope::trace(
        crate::data_interface::debug_scope::TracePoint::Freeze,
        job.dbnum,
        || {
            serde_json::json!({
                "stage": "route_shape",
                "task_id": job.task_id,
                "start_sesno": job.start_sesno,
                "frozen_end_sesno": cand.file_latest_sesno,
                "route": "direct",
            })
        },
    );
    // 会话预算可能把本批截短，而 `cand` 随后被移进执行体：右端在这里留一份，
    // 提交后靠它判断「这一段追平了没有」。
    let file_latest_sesno = cand.file_latest_sesno;

    // ── 开工写点（ADR-072 D1，计划 §4.2-1）：冻结点之后、第一笔写库之前 ──────────────
    //
    // 同库串行，所以此刻执行的是上面已完成恢复裁决后的 effective_job：残留 `writing`
    // 一律改成 Reinitialize，并由普通整库重建路径在破坏性边界清库。这里覆盖成本次标记，
    // 随后的任何写入仍受 W1 保护。
    let (write_intent, write_start_sesno) = write_marker_window(job);
    // 持到函数返回：写入标记、执行体、durable 栅栏、收尾那一笔都要在它里面。
    let _task_in_flight = lock_dbnum_task(job.dbnum).await;
    registry.set_stage(&job.task_id, "write_marker");
    if let Err(error) = crate::data_interface::write_state::mark_writing_on(
        env.db,
        job.dbnum,
        write_start_sesno,
        file_latest_sesno,
        write_intent,
    )
    .await
    {
        let message = format!(
            "dbnum={} 写入标记未落，本批不执行（没有标记就没有崩溃出路，ADR-072 W1）: {error:#}",
            job.dbnum
        );
        log::error!("{message}");
        warnings.push(message);
        return failed_window_result(job, warnings, "写入标记未落：本批不写库");
    }
    let frozen_source_token = cand
        .frozen
        .as_ref()
        .and_then(|source| source.commit_token_json().ok());
    // 执行体里初始化断库停下（不清库的出口）会让这个数多一，收尾据此不发那几笔（T308）。
    let link_lost_stops_before = crate::versioned_db::baseline_ingest::link_lost_stops(job.dbnum);
    let body_started = std::time::Instant::now();
    // 房间段要的源身份：本任务冻住的那份文件世代（`cand` 随后被移进执行体，这里留一份）。
    // 整库完成收据那一路随 publish / model_complete 一起退了（ADR-072 D4）：
    // 「这一版的根全 OK」由任务手里的单元清单回答，不回问库。
    let frozen_source = cand.frozen.clone();
    let mut result = if job.intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly {
        execute_model_only_body(env, mgr, registry, job, cand, progress, warnings).await
    } else {
        execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings).await
    };
    let body_ms = body_started.elapsed().as_millis();

    // 预算式定窗的余量（`AIOS_INCREMENT_WINDOW_MAX_SESSIONS`）：水位已经推进到截断点时
    // 立刻把剩下的区间排回队列，不等下一轮 IDLE_WAKE 重扫——一段积压会被拖成分钟级
    // 的等待链。只看数据批次的终态，与模型生成成败无关（ADR-056 N4）。
    let committed_end_sesno =
        if job.intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly {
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
        requeue_window_remainder(
            registry,
            job,
            committed_end_sesno,
            file_latest_sesno,
            frozen_source_token,
        );
        result.warnings.push(format!(
            "本批只应用到 sesno {committed_end_sesno}（文件最新 {file_latest_sesno}），余量已排回队列继续"
        ));
    }

    // 初始化双 lane 编排（ADR-077 D7）已经在自己那一笔里写了两枚水位与写入标记：
    // 这里的收尾（栅栏、收尾一笔、标记兜底）全部跳过，别在收过的标记后面再写库。
    let initialization_closed_task = result.initialization_closed_task;
    // 断库停下的批次（ADR-104 决定 3，T308）：初始化走了不清库的出口，写入标记要留 writing、库回来以后
    // 整库重来。收尾一笔与标记兜底都不发，库此刻已经回来也不发：发了就把标记收成 finished，重启时启动
    // 回退看不到这个库（043g / 043m 实测）。
    let stopped_on_link_loss = link_loss_stopped_batch(
        initialization_closed_task,
        link_lost_stops_before,
        crate::versioned_db::baseline_ingest::link_lost_stops(job.dbnum),
    );

    let work_round_complete =
        if job.intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly {
            result.status == ManualUpdateStatus::Success
                && result
                    .units
                    .iter()
                    .all(|unit| unit.status == UnitGenStatus::Generated)
        } else {
            batch_round_complete(
                committed_end_sesno,
                file_latest_sesno,
                result.status,
                &result.units,
            )
        };
    let round_complete = work_round_complete;
    // 写入标记收没收（ADR-072 W1「有 writing 必有出路」）。下面收尾那一笔落地就是它收的；
    // 落不下去（收尾事务本身失败）由函数末尾那一笔兜底。
    // 初始化双 lane 编排自己那一笔已经收了（ADR-077 D7）。
    let mut write_marker_closed = initialization_closed_task;
    // 有意留 writing（断库停下，或收尾那一笔断库没发出去）：兜底那一笔也不发。
    let mut marker_left_writing = stopped_on_link_loss;

    // 模型收尾（ADR-076 D2 / D5 / D6；增量路计划 D1–D3）：本任务单元清单里的根**全部拿到 durable
    // ACK**，`model_sesno` 才随写入标记 `finished` 在同一笔里盖上——任务说完了，库里就有。
    // 栅栏按根不按库：同库别的根（`/model/ensure` 按需生成的）不是本任务的账；非持久档的根从不登记
    // write-behind，栅栏立刻放行，两档走同一段代码。刷不进去有预算（[`DURABLE_FLUSH_BUDGET`]）：
    // Retryable 用尽 / 判死 → 放弃那些根、逐出投影、单元记 Failed、账本记失败（ADR-079），任务
    // Partial、水位不盖。任务只等，不替 worker 写（第二个写者在热库上实测撞冲突）。只有 DESI 才有模型可收。
    //
    // 栅栏与「追平」解耦（2026-09-18 审核 P1）：模型半边只要跑过（DESI、非初始化编排），本任务就等自己
    // 单元清单里的根拿到 durable ACK，判死 / 用尽的照样放弃、逐出投影、记账、Partial——**不问这一窗追平
    // 没追平**。这一段从前整个躲在 `round_complete` 后面：截断窗口（预算拆窗，余量排回队列）照样跑了模型
    // 半边，却一根不等——write-behind 里判死的根没人记账、不进 chasing、不逐出投影；余量批以 committed_end
    // 为 S、只等自己那批根，追平就盖 `model_sesno = T`，durable 侧那几根旧行从此静默陈旧，投影遮到重启为止。
    // 盖水位（连同房间重算、目录落款）仍只在追平那一窗：那是「这一版全好了」的承诺，截断窗说不了。
    let mut model_outcome: Option<crate::data_interface::task_end::TaskModelOutcome> = None;
    let mut end_time: Option<String> = None;
    let mut flush_note = String::new();
    let flush = if model_half_awaits_durable(initialization_closed_task, &job.db_type) {
        registry.set_stage(&job.task_id, "durable_pending");
        let flush_started = Instant::now();
        let flush = await_units_durable(registry, job, &result.units).await;
        if !flush.all_acked() {
            abandon_undurable_roots(job.dbnum, &flush, &mut result).await;
        }
        flush_note = format!(
            " 刷盘={}/{} 放弃={} 等待={}ms",
            flush.acked.len(),
            flush.acked.len() + flush.blocked.len() + flush.exhausted.len(),
            flush.blocked.len() + flush.exhausted.len(),
            flush_started.elapsed().as_millis()
        );
        Some(flush)
    } else {
        None
    };
    if model_half_awaits_durable(initialization_closed_task, &job.db_type) {
        retire_newly_abandoned_roots(mgr, &mut result).await;
    }
    if let Some(flush) = flush.as_ref().filter(|_| round_complete) {
        end_time = result
            .batch
            .as_ref()
            .and_then(|batch| batch.end_sesno_time.clone());
        // 整库房间重算（`RoomOnly`，d-819 / ADR-073 D13）：本窗碰了房间定义族 / 开工前对齐换了房间代号
        // → 用本库全部根的现有几何重写两张房间边。放在刷盘之后：本批根的模型行与边已在库里，此刻本库
        // 没有第二个写者；放在收尾之前：算不出的根按 D2 记失败、`model_sesno` 不盖。刷盘没齐就不跑
        // ——那一批根已经判死，水位本来就不盖。
        let room_recompute = result.room_recompute.clone();
        // 定向那一路复用本任务开工冻的那台计算器（H1，2026-09-19）；整库那一路照旧收尾新冻。
        let task_rooms = result.room_calculator.clone();
        let room_verdict = match room_recompute {
            Some(request) if flush.all_acked() => {
                registry.set_stage(&job.task_id, "rooms");
                Some(
                    run_room_recompute(
                        env,
                        job,
                        &request,
                        task_rooms.as_ref(),
                        &mut result,
                        file_latest_sesno,
                    )
                    .await,
                )
            }
            _ => None,
        };
        // 两句分开问：算齐了没有 → 水位；覆盖整库了没有 → durable 侧对齐代号（D14）。投影只装本进程
        // 生成过的根，覆盖不全时那一格不盖，电平型触发让下一个任务再点一次。
        let rooms_ok = room_verdict
            .as_ref()
            .is_none_or(RoomRecomputeVerdict::rooms_ok);
        let recomputed_library_generation = room_verdict
            .as_ref()
            .and_then(RoomRecomputeVerdict::library_generation);
        // 库级目录落款（ADR-079）：只有目录级联排的 / 整库重排的 ModelOnly 有资格说，随收尾那一笔
        // 与 `model_sesno` 同盖；单元清单是任务手里的事实，不回问库。
        let catalogue_sessions = task_catalogue_stamps(job, &result.units);
        let room_generation = task_room_generation_stamp(
            job,
            recomputed_library_generation,
            result.room_generation_at_start.as_deref(),
        );
        let mut outcome = model_outcome_of(flush, catalogue_sessions, room_generation);
        if !rooms_ok {
            outcome.all_roots_ok = false;
            outcome.catalogue_sessions = None;
            outcome.room_generation =
                crate::data_interface::task_end::RoomGenerationStamp::Untouched;
        }
        model_outcome = Some(outcome);
    }

    // 单元回执的房间「后」（GitHub #71）在栅栏之后拍：本任务发出去的房间边——刷盘时重算的、随模型行落的——
    // 此刻都已在库里，定向 / 整库房间重算也已跑完；`run_unit_worklist` 收尾那一刻拍到的只会是旧边。
    // 没等栅栏的任务（非 DESI / 初始化编排）单元清单里本来就没有 `rooms_before`，这里空转。
    // 栅栏之后的每一段都换自己的阶段名（GitHub #88）：沿用 `durable_pending` 时，面板上的「刷盘 n/N」停在
    // 已经满格的那一刻，看着像栅栏卡死。
    if result.units.iter().any(|unit| unit.rooms_before.is_some()) {
        registry.set_stage(&job.task_id, "rooms_after");
    }
    snapshot_rooms_after(env, &mut result.units).await;

    // 设备派生量（`cal_equi` 的 world transform、`nearest_relate` 的最近楼板）跟房间「后」同一个理由放在
    // 栅栏之后：子件 aabb 随模型行由 write-behind 刷盘，`run_unit_worklist` 收尾那一刻库上还是旧值。按全部
    // `Generated` 单元算——刚体前移、单元级发布也会挪设备，不只整根重算那一路；刷盘被放弃的根此刻已改记
    // `Failed`，不会混进来。没等栅栏（非 DESI / 初始化编排）不算：库里的模型行未必是这一版。
    if flush.is_some() && crate::options::incremental_cal_equip_enabled() {
        refresh_equip_derived(registry, job, &mut result).await;
    }

    // 收尾那一笔（ADR-076 D5；增量路计划 D4）：`model_sesno` + 写入标记 `finished`，
    // 一个写者、一笔事务。`applied_sesno` 不在这里——它由数据尾事务在模型阶段之前盖（ADR-056 D1 /
    // ADR-025 §7），`requeue_window_remainder` 与凭证前移都读它。这一窗没追平（截断窗口，余量还在
    // 队列里）、非 DESI、或模型没跑时 `model` 为 `None`，没全成时 `all_roots_ok: false`：这一笔只收
    // 标记、记根观测，水位那一格原地。ModelOnly 与 `mem` 档走的也是这一段。
    //
    // 这几笔（收尾一笔、标记兜底、双水位判决读）都和「断开」竞速，断着就不发（T308）。
    let link = crate::sul_db_link::LinkHandle::process();
    if stopped_on_link_loss {
        registry.set_stage(&job.task_id, "task_end");
        let why = result
            .batch
            .as_ref()
            .and_then(|batch| batch.message.clone())
            .unwrap_or_else(|| format!("dbnum={} 初始化断库停下", job.dbnum));
        result
            .warnings
            .push(format!("收尾那一笔不发，写入标记留 writing：{why}"));
    } else if !initialization_closed_task {
        registry.set_stage(&job.task_id, "task_end");
        // ADR-092 D1：本任务的模型左端——窗口批取 `execute_one_dbnum` 随批次带回的计划
        // 基线（数据窗左端与 `model_sesno` 取小），ModelOnly 等无窗批回退到入队声明的
        // `model_start_sesno`；都没带时按 0（闸恒真，旧路径逐位不变）。
        let model_base_sesno = result
            .batch
            .as_ref()
            .and_then(|batch| batch.model_base_sesno)
            .or(job.model_start_sesno);
        match crate::sul_db_link::on_link(
            &link,
            &format!("dbnum={} 收尾那一笔", job.dbnum),
            crate::data_interface::task_end::commit_task_end_on(
                env.db,
                &crate::data_interface::task_end::TaskEnd {
                    dbnum: job.dbnum,
                    target_sesno: file_latest_sesno,
                    data: None,
                    target_time: end_time,
                    model: model_outcome,
                    model_base_sesno,
                },
            ),
        )
        .await
        {
            Ok(receipt) => {
                write_marker_closed = true;
                if receipt.blocked_by_data {
                    result.warnings.push(format!(
                        "模型水位被数据水位闸挡下（applied_sesno < {file_latest_sesno}），这一版 model_sesno 未盖 dbnum={}",
                        job.dbnum
                    ));
                }
                // ADR-092 D3：模型左端越过库上模型水位时拒绝盖章——数据水位照盖，
                // 任务判 Partial，欠账靠启动核对 / 稳态补偿（WP-E）补上，不许跳盖。
                if receipt.model_watermark_discontinuous {
                    result.status = ManualUpdateStatus::Partial;
                    result.warnings.push(format!(
                        "model_watermark_discontinuous：任务模型左端 {model_base_sesno:?} \
                         越过库上 model_sesno={:?}，模型水位与落款未盖 dbnum={}",
                        receipt.model_sesno, job.dbnum
                    ));
                }
            }
            Err(error) if crate::sul_db_link::is_link_lost(&error) => {
                marker_left_writing = true;
                result.status = status_after_link_lost_task_end(result.status);
                result.warnings.push(format!(
                    "任务收尾那一笔没发出去，写入标记留 writing（下一次开工整库重来） dbnum={}: {error:#}",
                    job.dbnum
                ));
            }
            Err(error) => {
                result.status = ManualUpdateStatus::Partial;
                result.warnings.push(format!(
                    "任务收尾那一笔未落（模型水位随之未盖） dbnum={}: {error:#}",
                    job.dbnum
                ));
            }
        }
    }

    // ── 写入标记的兜底收口（ADR-072 W1）────────────────────────────────────────────
    //
    // 走到这里本任务就不会再写库了，无论它成、败还是 Partial：`finished` 说的是「本任务的
    // 写库结束了」，欠什么由两水位回答。不收的话，一个**没崩**、只是模型失败的任务会在
    // 库里留下 `writing`，下一次启动把一个数据完全一致的库整个退回 S 重跑。
    //
    // 上面收尾那一笔盖上了就不再来一次；它是唯一带水位的那一笔，这里这一笔只收标记
    // （`model` 为 None → 水位那一句只前进 `state_revision`）。
    //
    // 标记有意留 writing 的不收（T308）：这一批断库停下，或收尾那一笔断库没发出去——库回来以后整库
    // 重来（ADR-104 决定 3），收成 finished 反倒让重启时的启动回退看不到这个库。
    if !write_marker_closed
        && !marker_left_writing
        && let Err(error) = crate::sul_db_link::on_link(
            &link,
            &format!("dbnum={} 写入标记兜底", job.dbnum),
            crate::data_interface::task_end::commit_task_end_on(
                env.db,
                &crate::data_interface::task_end::TaskEnd {
                    dbnum: job.dbnum,
                    target_sesno: file_latest_sesno,
                    data: None,
                    target_time: None,
                    model: None,
                    model_base_sesno: None,
                },
            ),
        )
        .await
    {
        result.status = if crate::sul_db_link::is_link_lost(&error) {
            status_after_link_lost_task_end(result.status)
        } else {
            ManualUpdateStatus::Partial
        };
        result.warnings.push(format!(
            "写入标记未收口 dbnum={}（下一次启动会把这个库退回水位 {write_start_sesno} 重跑）: {error:#}",
            job.dbnum
        ));
    }

    // 最终任务回执的双水位判决：水位读**镜像**（收尾那一笔落库后作废过那一格），根普查用
    // 本任务的单元清单——任务不回问库自己刚写的东西（ADR-071 D1；`verdict_for` 的整表普查
    // 随 ADR-072 出了任务）。它只是观测：读失败不改变批次成败。标记有意留 writing 的不读：这个库要整库重来。
    if job.db_type.eq_ignore_ascii_case("DESI") && !marker_left_writing {
        match crate::sul_db_link::on_link(
            &link,
            &format!("dbnum={} 双水位判决读", job.dbnum),
            crate::data_interface::dbnum_state::DbnumState::read_on(env.db, job.dbnum),
        )
        .await
        {
            Ok(Some(state)) => {
                let verdict = crate::data_interface::dbnum_consistency::task_verdict(
                    &state,
                    &result.units,
                    env.data_face,
                );
                result.model_verdict = Some(verdict.as_str().to_owned());
                result.model_caught_up_at = verdict.caught_up_at().map(str::to_owned);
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
    drop(_task_in_flight);
    if job.db_type.eq_ignore_ascii_case("DESI") {
        crate::data_interface::room_recompute::trigger_immediate_debt_sweep();
    }
    result
}

/// 一个批次跟在汇总行后面上运行日志的告警原文条数上限；多的只报个数，全文在任务回执里。
pub(crate) const BATCH_WARNINGS_LOGGED: usize = 5;

/// 汇总行只有告警条数，原文本来只进任务回执；这几行把原文也打上运行日志。行首写明 `[WARN]`：
/// 面板按行首级别归类，原文里带「失败」也还是警告。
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

/// ADR-076 增量路计划 D2：任务等本批根刷盘的预算。每根 [`MAX_ATTEMPTS`] 次，与数据批次的
/// [`DATA_BATCH_PARK_AFTER`] 分开：退避 1+2+4+8+16 = 31 s 加五次写的时间，盖得住 RocksDB 的瞬时冲突风暴，再多就是库不健康，
/// 等下去只是把这个库的槽位占着；加一道任务级 10 min 期限当护栏——worker 卡死时别让任务永远挂在
/// `durable_pending`。两个都是常量，不进 `DbOption`（仓里「都是常量不做配置」的纪律）。
pub(crate) const DURABLE_FLUSH_BUDGET: crate::fast_model::model_write_behind::FlushBudget =
    crate::fast_model::model_write_behind::FlushBudget {
        max_attempts_per_root: MAX_ATTEMPTS,
        deadline: Duration::from_secs(10 * 60),
    };

/// 本任务单元清单里生成成功的根，解成 `RefNo`。`Regen` 与 `Transform` 都经 `publish` 登记
/// write-behind，一并等；解不出来的 refno 不等——它也不可能被登记过。
pub(crate) fn generated_roots(units: &[ModelUnitResult]) -> Vec<e3d_io::refno::RefNo> {
    units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .filter_map(|unit| crate::fast_model::e3d_model_service::parse_refno(&unit.root_refno).ok())
        .collect()
}

/// 等本任务的根拿到 durable ACK（增量路计划 D1）。每次醒来把「刷盘 n / N」打到任务登记表（D6）：
/// 复用依赖进度那几格（`dependency_refnos_total / parsed`），不另开面板字段；喊一次进度就是一次
/// 实质进展，`stall_deadline` 随之重新起算——worker 真卡住了，面板上这一档会先红。
pub(crate) async fn await_units_durable(
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    units: &[ModelUnitResult],
) -> crate::fast_model::model_write_behind::RootsFlushOutcome {
    let roots = generated_roots(units);
    let dbnum = job.dbnum;
    let task_id = job.task_id.as_str();
    crate::fast_model::model_write_behind::await_roots_durable_with_progress(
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
    // 读透形态。读失败回空表、不拦批次，与判定的口径一致。
    let gated = crate::data_interface::unit_room_snapshot::gate_skips(
        &roots,
        crate::options::room_membership(),
        env.data_face,
    );
    let rooms_after = if gated {
        std::collections::HashMap::new()
    } else {
        match crate::data_interface::unit_room_snapshot::snapshot_on(env.db, &roots).await {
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
/// 与启动段的降级姿态一致。
///
/// 有自己的阶段名 `equip_derived`、进度（复用依赖进度那几格）与期限（[`EQUIP_DERIVED_BUDGET`]，GitHub #88）：
/// 到期没算到的旧值保留、记进告警与 `/health.equip_derived`，任务状态与水位不受影响。整库 ModelOnly 或根数到
/// 门槛时按整库口径算（不做楼板柱子空间反查）。
///
/// [`EQUIP_DERIVED_BUDGET`]: crate::fast_model::cal_model::equip_model::EQUIP_DERIVED_BUDGET
pub(crate) async fn refresh_equip_derived(
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    result: &mut DataBatchTaskResult,
) {
    use crate::fast_model::cal_model::equip_model;

    let roots = result
        .units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .map(|unit| crate::RefnoEnum::from(unit.root_refno.as_str()))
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
            whole_library_model_only(job),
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
/// `model_refresh::test_hook_var`），让回放能在秒级复现「到期截断」。
///
/// [`EQUIP_DERIVED_BUDGET`]: crate::fast_model::cal_model::equip_model::EQUIP_DERIVED_BUDGET
pub(crate) fn equip_derived_budget() -> Duration {
    crate::data_interface::model_refresh::test_hook_var("AIOS_TEST_EQUIP_DERIVED_BUDGET_MS")
        .and_then(|millis| millis.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(crate::fast_model::cal_model::equip_model::EQUIP_DERIVED_BUDGET)
}

/// 测试钩：`AIOS_TEST_DELAY_EQUIP_DERIVED="<dbnum>:<ms>"`（或 `"*:<ms>"`）——设备派生量这一段开头睡 `<ms>` 毫秒，
/// 计入期限。只拉长时间、不改判据：回放用它断言面板此刻报 `equip_derived` 而不是 `durable_pending`，配合
/// `AIOS_TEST_EQUIP_DERIVED_BUDGET_MS` 断言到期截断。生产保护同 `model_refresh::test_hook_var`。
pub(crate) async fn delay_before_equip_derived(dbnum: u32) {
    let Some(spec) =
        crate::data_interface::model_refresh::test_hook_var("AIOS_TEST_DELAY_EQUIP_DERIVED")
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
/// 单元记 `Failed`、进程内账本记失败（ADR-079：下一窗把它并进 regen；`model_sesno` 不盖，重启后按
/// 水位缺口重排，ADR-076 D8）；任务 `Partial`。收尾那一笔照样落、写入标记照收（§8 Q1）：数据行与
/// `applied_sesno` 早已同步落库、模型行按根幂等、没 ACK 的根账本上不是 `Generated`——收标记不会掩盖
/// 任何「没写完」。
pub(crate) async fn abandon_undurable_roots(
    dbnum: u32,
    flush: &crate::fast_model::model_write_behind::RootsFlushOutcome,
    result: &mut DataBatchTaskResult,
) {
    let verdicts = flush_verdicts(flush);
    let roots = verdicts
        .iter()
        .map(|(root, _, _)| *root)
        .collect::<Vec<_>>();
    crate::fast_model::model_write_behind::abandon_roots(dbnum, &roots);
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    for root in &roots {
        store.drop_cached_root(*root);
    }
    for (root_refno, noun, error) in mark_units_undurable(&verdicts, &mut result.units) {
        mark_generation_failed(
            dbnum,
            &root_refno,
            &noun,
            // 刷盘判决只带根与错误，各根生成瞄准的窗右端没跟到这里（派生 / 级联根取规划项的窗，
            // 不一定是数据窗右端），拿不到就记 0。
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
/// 判死的根不再拦后面窗口的 `model_sesno`；留着它，重启后账本清空，水位就拿这份数据变化之前的几何
/// 冒充最新。撤法与「清理模型」同一条（`delete_model_subtree`，按这根的子树撤库行与投影、顺手摘账本），
/// 摘掉的这一条再原样记回去：本进程里它仍是「已放弃」。已经撤过的根只在数据又变、重算又败时才会
/// 再进单元清单，那时再撤一遍是空删；撤不掉（根锁被按需生成占着之类）只留告警。
pub(crate) async fn retire_newly_abandoned_roots(mgr: &AiosDBManager, result: &mut DataBatchTaskResult) {
    use crate::data_interface::model_root_ledger as ledger;
    let mut abandoned: Vec<(u32, aios_core::RefnoEnum, ledger::RootEntry)> = Vec::new();
    for unit in result
        .units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Failed)
    {
        let Some(root) = ledger::parse_root(&unit.root_refno) else {
            continue;
        };
        let Some(entry) = ledger::entry(unit.dbnum, root).filter(|entry| entry.is_refused()) else {
            continue;
        };
        if !abandoned
            .iter()
            .any(|(dbnum, seen, _)| *dbnum == unit.dbnum && *seen == root)
        {
            abandoned.push((unit.dbnum, root, entry));
        }
    }
    for (dbnum, root, entry) in abandoned {
        match mgr.delete_model_subtree(root).await {
            Ok(()) => {
                result.warnings.push(format!(
                    "dbnum={dbnum} 生成根 {root} 同一错误连败 {} 次已判死：旧模型已撤掉，修好之前这根没有模型：{}",
                    entry.failure_streak,
                    entry.error().unwrap_or_default()
                ));
                ledger::restore(dbnum, root, entry);
            }
            Err(error) => result.warnings.push(format!(
                "dbnum={dbnum} 生成根 {root} 已判死，但旧模型没撤掉（它下次再败时重撤，也可手动「清理模型」）: {error:#}"
            )),
        }
    }
}

/// 收尾段整库房间重算（[`run_room_only_recompute`]）的结论：两句话分开答——「算齐了没有」管
/// `model_sesno`，「覆盖整库了没有」管 durable 侧的对齐代号那一格（ADR-073 D14）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoomRecomputeVerdict {
    /// 本库 `DbSet@T` 的每一根都算齐了——投影里的按投影几何、不在投影里的按库上读回的几何（U1 第二半）：
    /// 水位可盖，`model_room_generation` 可盖成**这一代**——载荷就是重算那台计算器的 `resident_generation()`，
    /// 边是它算的、投影里的根 ACK 也对齐到它；收尾不再回问此刻的常驻（任务中途换了代也不拿新代号冒充，
    /// 审核 P2-3）。
    WholeLibrary(String),
    /// 定向（反向传播，ADR-073 D13 反查，2026-09-17）：这一次换代的面板变化就是本库的全部欠账
    /// （`room_recompute::scope_for_task`），反查命中的每一根都算齐了、面板级处置也写了——库上每条边都与这一代
    /// 一致，与 `WholeLibrary` 同样盖得上「整库对齐到这一代」（载荷同样是重算那台计算器的代号——定向那台就是
    /// 本任务开工冻的、准入链终点那一代，H1 2026-09-19）。不盖的话下一个任务的电平型触发看到库上代号 ≠ 常驻代号，
    /// 照样整库扫一遍——定向就白做了。空段定向（F3：库上已与常驻同代，点名的只是投影里 ACK 代号不等的根）盖的是同一个
    /// 代号——那一格不变，变的是那几根的 ACK。
    Targeted(String),
    /// 算齐了、但说不了「整库」：`DbSet@T` 的根清单枚举不出来（覆盖面未知，只算了投影里的根——不在投影里的
    /// 根要靶着清单回读库），或点名了却没覆盖到（回读那条路按清单逐根走，这一种本不该出现）。触到的根边已
    /// 更新、水位照盖（本任务的根都成了）；durable 侧「整库对齐到这一代」**不**盖——那一格替的是没算过的根
    /// 说话，正是 D14 要挡的事。电平型触发（`room_recompute::library_alignment_owed`）按库上的事实在下一个
    /// 任务再点一次（枚举失败多是暂时的）。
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

use crate::data_interface::room_recompute::{
    room_recompute_uncovered, split_stuck_by_ancestry, split_unresolved_by_existence,
};

/// 本库全部生成根（e3d-io `RefNo`）：覆盖面自证的对照物，也是回读库上几何的靶子
/// （不在投影里的根从这里点名）。`window_root_plan::library_target_roots` 的文件侧
/// `DbSet@T` ∪ 持久层 `pe` 并集（issue #56）——部署包不带工程文件的纯数据节点上
/// 文件侧枚举必败，持久清单是唯一拿得到的同口径根集。
pub(crate) async fn library_generation_roots(
    dbnum: u32,
    target_sesno: i32,
) -> anyhow::Result<Vec<e3d_io::refno::RefNo>> {
    crate::data_interface::window_root_plan::library_target_roots(dbnum, target_sesno.max(0) as u32)
        .await
}

/// 整库房间边重算（`RoomOnly`，d-819 / ADR-073 D13）的执行体那一步：冻一台计算器，先枚举本库 `DbSet@T`
/// 的根清单（`window_root_plan::enumerate_target_roots`），再对投影里有回执的根按投影里的几何、对清单里
/// **不在投影里**的根按库上读回的几何（U1 第二半）重算归属、重写两张边（[`recompute_dbnum_room_edges`]），
/// 最后拿回执里覆盖到的根对一遍清单。
///
/// 结论见 [`RoomRecomputeVerdict`]：算不出的根按 D2 记失败（账本 `failed`，下一窗重排；单元清单补一条
/// `Failed` 让回执看得见）、任务 `Partial`、水位不盖；整批提交失败 / 回读库失败同样 `Failed`。开关关着
/// （`Ok(None)`）= 没有房间可算，如实记一句；计算器冻不出（`Blocked`）= 本库这一版的房间算不了，`Failed`。
/// 算齐了还要看覆盖面：根清单枚举不出来（只算了投影里的根、覆盖面未知）就是 `PartialCoverage`，durable 侧
/// 对齐代号不盖；清单齐了、每一根都覆盖到 = `WholeLibrary`。
///
/// [`recompute_dbnum_room_edges`]: crate::fast_model::model_db_adapter::recompute_dbnum_room_edges
pub(crate) async fn run_room_only_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    reason: &str,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> RoomRecomputeVerdict {
    use crate::fast_model::model_db_adapter::{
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
    // 覆盖面的对照物先取：投影只装本进程生成过的根（初始化的模型行不进投影，落盘形态冷重启后是空的），
    // 清单里不在投影里的根靶着它回读库上几何。枚举不出来 = 覆盖面未知，只算投影那一半、结论不盖。
    let expected = match library_generation_roots(dbnum, target_sesno).await {
        Ok(roots) => Some(roots),
        Err(error) => {
            result.warnings.push(format!(
                "dbnum={dbnum} 整库房间重算枚举不出 DbSet@{target_sesno} 的根清单：只算投影里的根、不在投影里的根这一轮补不上，覆盖面未知、durable 侧对齐代号不盖: {error:#}"
            ));
            None
        }
    };
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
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
                // 清单本身枚举不出来 → 说不出就不盖；点名了却没覆盖到本不该出现（回读按清单逐根走），
                // 出现了也如实不盖，下一个任务由电平型触发再来一次。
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
/// 任务 `Partial`、水位不盖。整库与定向两路同一处置。
pub(crate) fn settle_room_recompute_failures(
    dbnum: u32,
    label: &str,
    failed: &[(e3d_io::refno::RefNo, String)],
    result: &mut DataBatchTaskResult,
) -> RoomRecomputeVerdict {
    for (root, error) in failed {
        let root_refno =
            crate::data_interface::generation_root::refno_from_e3d(*root).to_pdms_str();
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
/// 本就覆盖定向要算的每一根。
///
/// `task_rooms` 是本任务开工冻的那台计算器（`DataBatchTaskResult::room_calculator`，H1 2026-09-19）：定向那一路
/// 用它算、盖它的代号——准入链的终点就是它；整库那一路不用它，照旧收尾新冻此刻这一代。
pub(crate) async fn run_room_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    request: &crate::data_interface::room_recompute::RoomRecomputeRequest,
    task_rooms: Option<&std::sync::Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> RoomRecomputeVerdict {
    use crate::data_interface::room_recompute::RoomRecomputeScope;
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
    // 停放槽（U3 b 档）：本库算齐、说得了「整库对齐到这一代」才动槽；`Failed` / `PartialCoverage` / `Disabled` 留着
    // ——③ 兜底整库成功那一次再清。定向清的只是**消费过的那几段**（开工时快照进准入链的那些，审核 L3，2026-09-19）：
    // 任务跑着的时候别的库停进来的不在快照里、没折过根，留给下一个任务接；整库覆盖一切，整槽清。
    match (&verdict, &request.scope) {
        (RoomRecomputeVerdict::Targeted(_), RoomRecomputeScope::Targeted { parked, .. }) => {
            let (consumed, left) =
                crate::data_interface::room_reverse::clear_consumed(job.dbnum, parked);
            if consumed > 0 || left > 0 {
                println!(
                    "dbnum={} 定向房间重算成功，槽里消费过的 {consumed} 段停放物清掉，任务期间新停进来的 {left} 段留给下一个任务",
                    job.dbnum
                );
            }
        }
        (RoomRecomputeVerdict::WholeLibrary(_) | RoomRecomputeVerdict::Targeted(_), _) => {
            let cleared = crate::data_interface::room_reverse::clear(job.dbnum);
            if cleared > 0 {
                println!(
                    "dbnum={} 整库房间重算成功，槽里 {cleared} 段停放物已被覆盖，清掉",
                    job.dbnum
                );
            }
        }
        _ => {}
    }
    verdict
}

/// 定向房间重算（反向传播，ADR-073 D13 反查，2026-09-17）：准入链上每一段换代的面板变化 → 各反查一次命中的根
/// （`room_reverse::affected_roots`；段来自换代段账本，本任务自己那一次重建的、别处重建时记的都算，M1 2026-09-19），
/// 加上别的库停放给本库的元素折成的根（`room_reverse::fold_parked`，U3 b 档），再加上准入时点名的、投影里 ACK 房间代号不在
/// 链上的根（`stale_roots`，F3 2026-09-19：库上盖章之后中间那一代生成的，链说不了它那一代与链的差；库上已与常驻同代时链长 0、
/// 只有这一路——空段定向）→ 只重算它们 + 面板级处置
/// （`RootScope::Targeted`：各段的面板级语句按链序拼、末尾补要反查的面板自己的 `room_panel_relate`（F2），整串作
/// **最后一笔**的 epilogue（F1）——改号是逐段接力的，A→B 再 B→C；停放那一路没有面板级语句——停放方的任务已按面板
/// 写过，面板级语句天然跨库）。回 `None` = 这一路定不了、调用方退整库：树不就绪、`DbSet@T` 的根清单枚举不出来
/// （折不出根）、有命中 / 停放的元素**还在 `DbSet@T` 上**却折不出根（反查不完整；已不在 T 上的是本窗删掉的残留，
/// 忽略——审核 M2）、覆盖面对不上。回 `Some`：`Targeted(代号)` = 命中根全算齐、盖得上；算不出的根 / 反查失败 /
/// 写库失败 = `Failed`（与整库同一处置：不盖、③ 再武装；M1 之后账本里那一段还在，下一个任务沿账本**重走同一段**、
/// 仍是定向——所以面板级的删要在最后一笔、停放要在反查完成就做，中途失败才不丢证据，F1 2026-09-19）。
///
/// 反查完成、折不出根的分类过关之后，每一段反查里别的库的命中连同**那一段**换代（`from → to`）就停进那个库的槽
/// （`room_reverse::park_foreign_hits`）——按段停，别的库从它库上那一代起才接得上；由那个库的下一个任务消费；
/// 本库之后算齐没算齐、退不退整库都不改变别的库欠什么（此前等结论定为 `Targeted` 才停，`Failed` 就把证据与停放一起
/// 丢了）。树不就绪 / 反查读库失败 / 有还在 T 上却折不出根的 → 反查说不了完整，不停放。本库槽的清空在调用方
/// （`run_room_recompute`），按结论。
///
/// **计算器是本任务开工冻的那台**（`rooms`，一任务一台；H1 2026-09-19），不在收尾新冻：scope 是按它的代号定的
/// （`durable_alignment` 收的就是它），链上各段的边都得是它这一代算的。`expected_generation` 是准入链的终点
/// （`RoomRecomputeScope::targeted_generation`）——与它的代号不等就不是同一段欠账（对齐、冻、读数之间被 `/model/ensure`
/// 换了代），定不了、退整库；此前这里新冻「此刻这一代」，中途 g2 → g3 时按 g3 算只有 g1 → g2 命中的根、盖 g3，
/// g2 → g3 动的面板命中的根从此永久陈旧、③ 哑掉。
///
/// **盖章那一刻把链上的 ACK 一并对齐**（F3）：投影里 ACK 房间代号在链上任一代、又没被命中的根，它那一代到链尾之间面板动了什么
/// 各段都反查过、没命中就是边没变——与库上那一格说的是同一句话，`model_db_adapter::align_room_acks_along_chain` 把它们的代号
/// 对齐到链尾。此后本库「ACK ≠ 库上代号」只剩一种含义：盖章之后另一代写的；下一个任务凭它点名、读侧凭它一票否决。
pub(crate) async fn run_targeted_room_recompute(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    reason: &str,
    swaps: &[crate::data_interface::room_recompute::PanelSwap],
    parked: &[crate::data_interface::room_reverse::RoomRoots],
    stale_roots: &[e3d_io::refno::RefNo],
    expected_generation: Option<&str>,
    rooms: &std::sync::Arc<crate::fast_model::room_model::MemoryRoomCalculator>,
    result: &mut DataBatchTaskResult,
    target_sesno: i32,
) -> Option<RoomRecomputeVerdict> {
    use crate::data_interface::room_recompute::{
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
    flush: &crate::fast_model::model_write_behind::RootsFlushOutcome,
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
        let Ok(root) = crate::fast_model::e3d_model_service::parse_refno(&unit.root_refno) else {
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
/// 预算用尽的不算死——库健康了下一次任务还会再试。`catalogue_sessions` 是本任务有资格盖的库级
/// 目录落款（[`task_catalogue_stamps`]），一根没成就不盖（`task_end` 那边也守着 `all_roots_ok`）。
pub(crate) fn model_outcome_of(
    flush: &crate::fast_model::model_write_behind::RootsFlushOutcome,
    catalogue_sessions: Option<std::collections::BTreeMap<u32, u32>>,
    room_generation: crate::data_interface::task_end::RoomGenerationStamp,
) -> crate::data_interface::task_end::TaskModelOutcome {
    use crate::data_interface::task_end::RoomGenerationStamp;
    let all_roots_ok = flush.all_acked();
    crate::data_interface::task_end::TaskModelOutcome {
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
///
/// 与库级目录落款（[`task_catalogue_stamps`]）同一条纪律：只有能替**整库**说话的任务才盖。
/// 两种任务说得了「这个库的房间边整库对齐到这一代」：
///
/// - 本任务跑过整库房间重算（D13 的 `RoomOnly`：本库全部有回执的根按现有几何重写了两张边）；
/// - 整库重排的 ModelOnly（起点模型水位为 0 / 缺席）：`DbSet@T` 上的每一个根都在本任务重算了，
///   它们的边都是这一代算的——与目录落款那一半同一个论证。
///
/// 普通增量窗口只重算被触到的根，面板那一侧没动过的根的边仍是上一代算的，说不了这句 → `Untouched`。
/// 房间开关关着 → `Cleared`：这一版 `model_sesno` 只承诺几何（ADR-073 2026-09-11 修订），
/// durable 侧的房间就绪承诺随之清空，免得关掉开关跑过一轮之后那一格还替旧边说话。
///
/// **盖的是边真正用的那一代**（审核 P2-3，2026-09-17）：批次 worker 单消费者，但 `/model/ensure` 与初始化
/// lane 都会并发调开工前对齐，一个 DESI 前进 + 用户同时点「显示模型」就会在任务中途换代——收尾若拿此刻的
/// [`required_room_generation`] 盖，盖上的可能是一个边不是它算的代号，正是 D14 要挡的「拿上一代的边冒充
/// 这一版」；而电平型触发（D13 ③）读的就是这一格，盖错了它就哑了。所以：
///
/// - 整库房间重算那一路拿**重算那台计算器的代号**（`RoomRecomputeVerdict::WholeLibrary` 的载荷）：边是它
///   算的、ACK 已对齐到它，此刻常驻是哪一代无关；
/// - 整库重排的 ModelOnly 拿**开工对齐后记下的代号**（[`DataBatchTaskResult::room_generation_at_start`]），
///   收尾与此刻的 [`required_room_generation`] 比：相等 = 每次刷盘冻的都是这一代，盖它；不等 = 中途换过代、
///   各批根的边不是同一代算的，`Untouched`，下一个任务由 ③ 补一次整库重算。开工没记下（取不到）也不盖。
///
/// 开关关着（此刻取到 `None`）两路都 `Cleared`。
///
/// [`required_room_generation`]: crate::fast_model::model_db_adapter::required_room_generation
pub(crate) fn task_room_generation_stamp(
    job: &FrozenBatch,
    recomputed_library_generation: Option<&str>,
    room_generation_at_start: Option<&str>,
) -> crate::data_interface::task_end::RoomGenerationStamp {
    let claim = match recomputed_library_generation {
        Some(generation) => LibraryRoomClaim::Recomputed(generation),
        None if whole_library_model_only(job) => LibraryRoomClaim::Rebuilt {
            started_at: room_generation_at_start,
        },
        None => LibraryRoomClaim::None,
    };
    room_generation_stamp_of(
        crate::fast_model::model_db_adapter::required_room_generation(),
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
) -> crate::data_interface::task_end::RoomGenerationStamp {
    use crate::data_interface::task_end::RoomGenerationStamp;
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

/// 「整库重排的 ModelOnly」：起点模型水位为 0 / 缺席，`DbSet@T` 上的每一个根都在本任务重算。
/// 库级目录落款（ADR-079）与 durable 侧房间就绪承诺（ADR-073 D14）共用这一句资格判定。
pub(crate) fn whole_library_model_only(job: &FrozenBatch) -> bool {
    job.intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly
        && job.model_start_sesno.is_none_or(|floor| floor <= 0)
}

/// 本任务成了要盖的库级目录落款（ADR-079：随 `gen_root` 退役，逐根的 `published_model_target.catalogue`
/// 收成每库一份，写在水位行上）。两种任务有资格说「这个库的整份模型与该目录到这一版一致」：
///
/// - 带着落款入队的任务（目录级联排的 ModelOnly，[`FrozenBatch::catalogue_stamps`]；并进一条排队中的
///   ApplyWindow 时名单与落款一起随行）：随行名单上的根全部在本任务重算成了，落款就是入队时定的那几个
///   `CATA dbnum → 会话`——**不**从回执反推，免得把同期也前移了、却还没核对过的另一个目录库一并盖掉；
///   名单上有一根没在本任务生成成功（模型工作被跳过、失败），这句就说不了；
/// - 整库重排的 ModelOnly（起点模型水位为 0 / 缺席：启动核对「从没追平过」、`/model/rebuild`）：
///   `DbSet@T` 上的每一个根都重算了，它们照的目录版本就是整个库的目录版本——从生成成功的根的投影
///   回执取 `ModelTarget.catalogue`，同一目录库取**最旧**（与初始化 `dbnum_initialize` 同一口径）。
///
/// 普通增量窗口只重算被触到的根，说不了这句，给 `None`；初始化的落款由双 lane 编排自己盖。
pub(crate) fn task_catalogue_stamps(
    job: &FrozenBatch,
    units: &[ModelUnitResult],
) -> Option<std::collections::BTreeMap<u32, u32>> {
    if !job.catalogue_stamps.is_empty() {
        let explicit_roots_generated = job.regen_roots.iter().all(|root| {
            units.iter().any(|unit| {
                unit.root_refno == root.refno && unit.status == UnitGenStatus::Generated
            })
        });
        return explicit_roots_generated.then(|| job.catalogue_stamps.clone());
    }
    if !whole_library_model_only(job) {
        return None;
    }
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let mut stamps = std::collections::BTreeMap::new();
    for root in generated_roots(units) {
        let Some(target) = store
            .receipt(
                crate::fast_model::model_memory_store::ProjectionScope::Current,
                root,
            )
            .and_then(|receipt| receipt.model_target)
        else {
            continue;
        };
        for (dbnum, session) in target.catalogue_sessions() {
            stamps
                .entry(dbnum)
                .and_modify(|kept: &mut u32| *kept = (*kept).min(session))
                .or_insert(session);
        }
    }
    Some(stamps)
}

pub(crate) async fn execute_model_only_body(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    cand: FileCandidate,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
) -> DataBatchTaskResult {
    // 没有「保留的初始化 run」可接管了（ADR-071 S5，d-300）：ModelOnly 任务一律按镜像里的
    // 凭证下限重新规划、自己生成、自己合块落库，不等任何 ACK。
    let target = crate::data_interface::model_source::SourceVersion {
        dbnum: job.dbnum,
        db_type: job.db_type.clone(),
        file: cand.path.clone(),
        sesno: cand.file_latest_sesno.max(0) as u32,
        session_time: crate::data_interface::manual_update::session_time_rfc3339(
            &job.project,
            &cand.path,
            cand.file_latest_sesno,
        ),
    };
    let floor = job.model_start_sesno.filter(|value| *value > 0);
    // 规划器把这一窗的工作项**直接交回**（ADR-072 D5：任务计划在内存，不再写 pending 行
    // 再由本任务领回来）。
    let planned = match crate::data_interface::window_root_plan::reconcile_startup_window(
        job.dbnum,
        &job.db_type,
        floor,
        &target,
    )
    .await
    {
        Ok(planned) => {
            // 开窗退化（水位会话被并掉等）不能只活在内存 report 里：进任务 warnings，
            // 回执与任务历史都留得到（ADR-056 约束 5）。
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
                model_verdict: None,
                model_caught_up_at: None,
                initialization_closed_task: false,
                room_recompute: None,
                room_generation_at_start: None,
                room_calculator: None,
            };
        }
    };

    // 模型半边开工前把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）——ModelOnly 也是 dbnum 任务的
    // 模型半边：启动追平（`model_sesno → 文件最新`）与 `model/rebuild` 都走这里，停机期间新增 / 搬走的
    // 面板得先进常驻，下面冻的每一台计算器才算得到它们。与 `execute_frozen_batch_body` 同一处入口、
    // 同一条纪律；回执留着，换了房间代号是整库房间重算（`RoomOnly`，D13）的第二条触发。
    let room_reference =
        crate::fast_model::model_db_adapter::refresh_room_reference_before_task(job.dbnum).await;
    // 一任务一台（B/T1）：对齐之后紧接着冻这一任务的房间计算器，批量重生成与逐根重试都用它；冻不出
    // 时单元工作单入口按 D2 把每根记失败。flush 侧 `frozen_room_calculator()` 只剩「没带边的根」的兜底。
    let rooms = crate::fast_model::model_db_adapter::TaskRoomCalculator::freeze();
    // 对齐之后记一次代号：整库重排（起点 0）收尾盖 `model_room_generation` 时与此刻比——不等 = 任务中途
    // 换过代，各批根的边不是同一代算的，那一格不盖（审核 P2-3，`task_room_generation_stamp`）。
    let room_generation_at_start = crate::fast_model::model_db_adapter::required_room_generation()
        .ok()
        .flatten();
    // 第三条触发（电平型）：库上 durable 侧的整库对齐代号与本任务冻的计算器代号不等 = 欠一次整库重算；
    // 同一份读数也给定向准入（库上是不是上一代，`room_recompute::scope_for_task`）。常驻代号取冻好的那台
    // （H1，2026-09-19）：准入链的终点与收尾定向重算用的计算器必须是同一台，不再另读一次生命周期。
    let alignment =
        crate::data_interface::room_recompute::durable_alignment(job.dbnum, rooms.generation())
            .await;
    // 停放链（U3 b 档）：别的库定向重算时停放给本库的根级工作项，库上欠着才取来接准入链。
    let parked =
        crate::data_interface::room_recompute::parked_for_task(job.dbnum, alignment.as_ref());
    // 换代段账本（M1）：本进程每一次常驻重建记下的 `from → to → 面板变化`，库上欠着才取来接准入链。
    let swaps = crate::data_interface::room_recompute::swaps_for_task(alignment.as_ref());
    // 投影里本库每一根 ACK 的房间代号（F3）：库上已与常驻同代时，代号不等的根就是欠账本身（盖章之后中间那一代
    // `/model/ensure` 生成的），点名走空段定向；链接得通时，代号不在链上的根一并点名。
    let acked =
        crate::data_interface::room_recompute::acked_roots_for_task(job.dbnum, alignment.as_ref());

    registry.set_stage(&job.task_id, "pre_generation");
    let mut failed = false;
    let (regen_items, side_actions): (Vec<_>, Vec<_>) = planned
        .work_items
        .into_iter()
        .partition(|item| item.action == ModelWorkAction::RegenRoot);
    let (derived_units, side_failures) = run_model_side_actions(env, mgr, &side_actions).await;
    if !side_failures.is_empty() {
        warnings.push(format!(
            "模型恢复前置动作失败: {}",
            side_failures.join("; ")
        ));
        failed = true;
    }

    registry.set_stage(&job.task_id, "generation");
    let (units, settlement_failed) = if failed {
        registry.set_unit_totals(&job.task_id, 0);
        (Vec::new(), true)
    } else {
        // 明确要重算的根（目录级联反查命中的名单，ADR-071 S4）随任务本身进来，与规划器
        // 排出来的根、级联展开出来的根并成一张工作单。
        let mut worklist = explicit_regen_units(job, target.sesno as i32);
        worklist.extend(regen_items.iter().map(unit_task_from_regen_item));
        worklist.extend(derived_units);
        let worklist = merge_unit_worklist(worklist);
        run_unit_worklist(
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
    };
    failed |= settlement_failed
        || units
            .iter()
            .any(|unit| unit.status != UnitGenStatus::Generated);

    registry.set_stage(&job.task_id, "post_generation_aabb");
    if !failed && let Err(error) = refresh_post_regen_aabbs_for(&side_actions).await {
        warnings.push(format!("模型恢复后置 AABB 失败: {error:#}"));
        failed = true;
    }

    // 整库房间重算的接力（`RoomOnly`，d-819 / ADR-073 D13）：启动追平窗口的规划器与稳态窗口共用
    // `build_model_update_plan_from_window`，本窗碰了房间定义族时 `RoomOnly` 工作项就在 `side_actions`
    // 里（`run_model_side_actions` 不认它，只是带过）；开工前对齐换了房间代号是第二条触发。此前这里
    // 硬编码 `None`，停机期间的 PANE 改动经启动追平进来就被静默吃掉。真跑在执行体收尾段（刷盘之后）。
    // 模型半边没收口就不跑。整库重排（起点 0）例外：`DbSet@T` 上每一个根都刚用对齐后的计算器算过，
    // 再来一遍是 O(本库) 的空转，且 durable 侧的对齐承诺已由 `whole_library_model_only` 那一句盖上。
    let room_recompute = if failed || whole_library_model_only(job) {
        None
    } else {
        crate::data_interface::room_recompute::request_for_task(
            &side_actions,
            Some(&room_reference),
            alignment.as_ref(),
            &swaps,
            &parked,
            &acked,
        )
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
        model_verdict: None,
        model_caught_up_at: None,
        initialization_closed_task: false,
        room_recompute,
        room_generation_at_start,
        // 收尾的定向房间重算复用这一台（H1）。
        room_calculator: rooms.frozen().cloned(),
    }
}

/// 任务随身带来的**明确根名单**（[`FrozenBatch::regen_roots`]，目录级联反查命中的根）→ 工作单。
/// 生成时点取任务的目标会话（ADR-054：文件最新）；它们是本任务的新单元（`attempts = 0`、无队列
/// revision），与规划器的待重试按 `(dbnum, root)` 去重合并。
pub(crate) fn explicit_regen_units(
    job: &FrozenBatch,
    source_end_sesno: i32,
) -> Vec<crate::data_interface::manual_update::UnitTask> {
    job.regen_roots
        .iter()
        .map(|root| crate::data_interface::manual_update::UnitTask {
            dbnum: job.dbnum,
            root_refno: root.refno.clone(),
            noun: root.noun.clone(),
            source_end_sesno,
            attempts: 0,
            old_owner: None,
            new_owner: None,
            transform: None,
            unit_publish: None,
        })
        .collect()
}

/// 规划器排出来的一条 `RegenRoot` 工作项 → 本任务的一个交付单元（整根重算，无刚体前移 /
/// 单元级发布提示——这些根的回执不在本窗的 S 上，局部清单对不上）。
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
    root: crate::data_interface::generation_root::GenerationRoot,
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
/// 延迟动作不再写进 pending 行等 drain / publish 领）。
///
/// - `DeleteCleanup`：删掉子树的模型行与投影（先于生成，删掉的根不许再进工作单）；
/// - `Transform`：整棵子树刷世界变换 + 盒 + 空间树；
/// - `CascadeExpand`：目录件变了 → 引用它的根并进本任务的工作单（返回值那一半）；
/// - `PostRegenAabb`：**不在这里**——它要排在根生成之后（[`refresh_post_regen_aabbs_for`]）；
/// - `RoomRecalc*`：房间随任务整库算（`room_task::finish_task_rooms`），逐目标的重算行没有了。
///
/// 返回 `(级联展开出来的交付单元, 失败原因)`。一条失败不拦别的条——都是幂等动作，
/// 调用方按「有没有失败」决定本批的模型生成让不让位。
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
                // 那份会让 `/model/records` 继续供一棵幽灵子树直到重启。
                let outcome = mgr.delete_model_subtree(refno).await;
                if outcome.is_ok() {
                    // 这根不再是根 / 已被删：账本里那一条一起摘掉（ADR-079），别让它以「还欠着」
                    // 的身份被下一窗当成 regen 候选。
                    crate::data_interface::model_root_ledger::forget_root(item.dbnum, refno);
                }
                outcome
            }
            ModelWorkAction::Transform => {
                mgr.update_world_transforms(&std::collections::HashSet::from([refno]))
                    .await
            }
            ModelWorkAction::CascadeExpand => {
                match crate::data_interface::manual_update::expand_live_reverse_cascade(env, refno)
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
///
/// 这是 pending 表退役（ADR-072 D5）后「这根还欠着」唯一的记录，只活在本进程里：
///
/// - 下一窗的规划器（`carry_unsettled_generation`）把它并进 regen、从前移与懒生成名单里摘掉；
/// - 一致性判决（`dbnum_consistency`）把它数进「还在赶」，库的灯不绿；
/// - `model_sesno` 不盖（`task_end` 守着 `all_roots_ok`）就是它在库里的全部说法。
///
/// `evidence` 决定这次失败算不算 ISSUE-029 的连败：这根自己的生成报错同一句连败
/// `model_root_ledger::DEAD_ROOT_STREAK` 次判死转「已放弃」——不再并进 regen、不再拦后面窗口的
/// `model_sesno`；其余（[`FailureEvidence::Circumstance`]）只记失败、连败清零，判不死。
///
/// 进程终止账本就消失：重启后 `model_sesno` 若没盖到 T，启动核对排的 `model_sesno → T` 那一窗本来就
/// 把这根重排（它在差分里）。已放弃的根会被后面窗口的 `model_sesno` 盖过去，所以判死那一窗就撤掉它的
/// 旧模型（[`retire_newly_abandoned_roots`]），重启后水位担保的是「没有模型」。解析不出来的 refno 只记日志。
///
/// `source_end_sesno` 记这次生成瞄准的窗右端（「够新」据它判）；调用点拿不到时传 0。
pub(crate) fn mark_generation_failed(
    dbnum: u32,
    root_refno: &str,
    noun: &str,
    source_end_sesno: i32,
    error: &str,
    evidence: FailureEvidence,
) {
    use crate::data_interface::model_root_ledger as ledger;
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
/// 源也不比失败那一版新。解析不出 refno 的单元照常生成。测试钩 `AIOS_TEST_MODEL_ROOT_BACKOFF_SECS=0`
/// 关掉退避（生产保护同 `model_refresh::test_hook_var`），给要立刻重试的回放用。
pub(crate) fn split_backing_off_units(
    worklist: Vec<crate::data_interface::manual_update::UnitTask>,
    now: Instant,
) -> (
    Vec<(
        crate::data_interface::manual_update::UnitTask,
        crate::data_interface::model_root_ledger::Deferral,
    )>,
    Vec<crate::data_interface::manual_update::UnitTask>,
) {
    use crate::data_interface::model_root_ledger as ledger;
    let backoff_disabled =
        crate::data_interface::model_refresh::test_hook_var("AIOS_TEST_MODEL_ROOT_BACKOFF_SECS")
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
pub(crate) fn backoff_message(deferral: &crate::data_interface::model_root_ledger::Deferral) -> String {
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
    /// 与这根的数据无关，重排照旧，不攒连败。
    Circumstance,
}

impl FailureEvidence {
    pub(crate) fn of(error: &anyhow::Error) -> Self {
        if crate::data_interface::on_demand_model::root_failure_is_retryable(error) {
            Self::Circumstance
        } else {
            Self::RootFault
        }
    }
}

/// 根生成成功后，把被改判的原始位姿目标送回统一 AABB 变更链（`PostRegenAabb`，
/// 原第二条异步账里的 `refresh_post_regen_aabbs`，现住 `aabb_refresh`）。返回刷了几个目标。
pub(crate) async fn refresh_post_regen_aabbs_for(items: &[ModelWorkItem]) -> anyhow::Result<usize> {
    use std::str::FromStr;
    let refnos: Vec<aios_core::RefnoEnum> = items
        .iter()
        .filter(|item| item.action == ModelWorkAction::PostRegenAabb)
        .filter_map(|item| aios_core::RefU64::from_str(&item.target_refno).ok())
        .map(aios_core::RefnoEnum::from)
        .collect();
    crate::fast_model::aabb_refresh::refresh_post_regen_aabbs(&refnos).await
}

/// 这一轮跑完了：把冻结右端追平、数据事务成功、交付单元全部生成——三件事同时成立，
/// 才盖模型水位（ADR-072 D4；文件轮次的完成屏障退了，判据只剩这一份）。
///
/// 第三件在 `units` 为空时**故意**成立：选根全落在 `advance` / `lazy` 的窗口一根都不重生成，
/// 它照样是一轮完整的追平，`model_sesno` 该盖到 T——ADR-079 之后的凭证前移就只剩这一枚水位
/// 在承诺「未触根到 T 仍有效」。这里加一句 `!units.is_empty()` 就会把「这一窗省掉了 N 根重
/// 生成」悄悄变成「这一窗不算数」，两枚水位从此一直分叉。同款空集真在
/// [`crate::fast_model::model_write_behind::RootsFlushOutcome::all_acked`]，整条链钉在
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

/// 本任务要不要等自己那批根的 durable ACK（2026-09-18 审核 P1）：模型半边只要可能跑过就等——
/// DESI 库、且收尾没被初始化双 lane 编排接管。**不问追平**（[`batch_round_complete`]）：追平决定的是
/// 盖不盖 `model_sesno`，栅栏决定的是「本任务发出去的几何到底落了没有」，两件事分开问。截断窗口
/// （余量排回队列）与 Partial 任务照样等：判死 / 用尽的根在这里被放弃、逐出投影、记进账本，余量批
/// 才有得接（`carry_unsettled_generation`）；不等，它们就以「已发布」的身份留在 `roots_S` 里。
/// 单元清单为空时等的是空集，立刻放行，零成本。
pub(crate) fn model_half_awaits_durable(initialization_closed_task: bool, db_type: &str) -> bool {
    !initialization_closed_task && db_type.eq_ignore_ascii_case("DESI")
}

/// 这一批是不是断库停下的（T308）：执行体前后各读一次不清库出口的计数（[`link_lost_stops`]），多了就是。
/// 初始化编排自己收过任务的不算——它那一笔已经写了标记，这里本来就不收尾。
///
/// [`link_lost_stops`]: crate::versioned_db::baseline_ingest::link_lost_stops
pub(crate) fn link_loss_stopped_batch(
    initialization_closed_task: bool,
    stops_before: u64,
    stops_after: u64,
) -> bool {
    !initialization_closed_task && stops_after > stops_before
}

/// 收尾那一笔（或兜底那一笔）断库没发出去时的任务状态：已经失败的仍是失败（停库的任务要报 failed），
/// 别的照旧降为 Partial。
pub(crate) fn status_after_link_lost_task_end(status: ManualUpdateStatus) -> ManualUpdateStatus {
    match status {
        ManualUpdateStatus::Failed => ManualUpdateStatus::Failed,
        _ => ManualUpdateStatus::Partial,
    }
}

/// 截断窗口的余量批次（ADR-017 拆窗）。
///
/// 身份字段全部取自冻结批次，左端取刚提交的水位——右端由执行侧按预算再算一次，
/// 这里给的是「还剩到哪」。余量**不是一次新的观察**：`file_latest_sesno` 与
/// `previous_observed_sesno` 都沿用本批冻结的那份，水位表与并入基线不受截断影响。
pub(crate) fn window_remainder_batch(
    job: &FrozenBatch,
    committed_end_sesno: i32,
    file_latest_sesno: i32,
) -> crate::data_interface::batch_scheduler::DiscoveredBatch {
    crate::data_interface::batch_scheduler::DiscoveredBatch {
        project: job.project.clone(),
        dbnum: job.dbnum,
        db_type: job.db_type.clone(),
        phase: job.phase,
        epoch_id: job.epoch_id,
        intent: job.intent,
        model_start_sesno: job.model_start_sesno,
        path: job.path.clone(),
        file_name: job.file_name.clone(),
        applied_sesno: committed_end_sesno,
        file_latest_sesno,
        previous_observed_sesno: job.previous_observed_sesno,
        first_pending_sesno_time: None,
        file_latest_sesno_time: None,
        // 余量是同一条重建的续跑：人说过要清库的话跟着走（清库本身在首段已经做完，
        // 续跑的冻结点若仍判无异常也不会再清——applied 已非 0，走的是增量分支）。
        reinit_requested: job.reinit_requested,
        regen_roots: job.regen_roots.clone(),
        catalogue_stamps: job.catalogue_stamps.clone(),
    }
}

/// 截断窗口的余量排回队列（ADR-017 拆窗）。不指望下一轮重扫——那要等一个
/// IDLE_WAKE，一段积压会被拖成分钟级的等待链。`hold = false`：本 dbnum 正在被
/// 消化，续跑不该被挂起。
pub(crate) fn requeue_window_remainder(
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    committed_end_sesno: i32,
    file_latest_sesno: i32,
    frozen_source_token: Option<String>,
) {
    let found = window_remainder_batch(job, committed_end_sesno, file_latest_sesno);
    let outcome = BatchScheduler::global().enqueue(registry, &found, false);
    if let Some(token) = frozen_source_token {
        BatchScheduler::global().record_frozen_source(job.dbnum, false, token);
    }
    // 节点带出的批次（Spec 041）：余量是同一次的续跑，队列暂停时也得接着跑完。
    BatchScheduler::global().inherit_node_origin(registry, job.dbnum);
    println!(
        "dbnum={} 截断窗口余量已排队：sesno {}..={}（task {}）",
        job.dbnum, outcome.info.start_sesno, outcome.info.end_sesno, outcome.info.task_id
    );
}

pub(crate) fn failed_window_result(
    job: &FrozenBatch,
    warnings: &mut Vec<String>,
    message: &str,
) -> DataBatchTaskResult {
    // 这条路径上窗口是确定的（预检 / 建窗 / 预载失败，都发生在执行之前），
    // 终态行照样该显示保存窗口——读两页会话页，读不到就让那一格空着。
    let (start_sesno_time, end_sesno_time) =
        crate::data_interface::manual_update::window_times_rfc3339(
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
        model_verdict: None,
        model_caught_up_at: None,
        initialization_closed_task: false,
        room_recompute: None,
        room_generation_at_start: None,
        room_calculator: None,
    }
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

pub(crate) async fn execute_frozen_batch_body(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: &FrozenBatch,
    cand: FileCandidate,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
) -> DataBatchTaskResult {
    let mut side_actions: Vec<ModelWorkItem> = Vec::new();
    // 初始化双 lane 编排（ADR-077）的回执：模型已在 `execute_one_dbnum` 里随属性面一起直写，
    // 收尾一笔已盖两枚水位、收了写入标记。`Some` 时本函数把它的逐根回执并进 `units`，
    // 收尾段（`execute_frozen_batch`）按 `initialization_closed_task` 跳过自己那一笔。
    let mut initialization: Option<crate::data_interface::dbnum_initialize::InitializationOutcome> =
        None;
    let (batch, mut new_units) = {
        let _data_write = crate::data_interface::batch_scheduler::BatchScheduler::global()
            .begin_data_write(job.dbnum);
        mgr.execute_one_dbnum(
            env,
            &job.project,
            &cand,
            job.previous_observed_sesno,
            effective_window_session_budget(job.dbnum, job.epoch_id),
            job.reinit_requested
                || job.intent == crate::data_interface::batch_queue::BatchIntent::Reinitialize,
            progress,
            warnings,
            &mut side_actions,
            &mut initialization,
        )
        .await
    };
    let applied = batch
        .as_ref()
        .is_some_and(|b| b.status == BatchStatus::Applied);
    // 元素级变化清单（计划 2026-10-24 W3）：窗口规划器按 `(dbnum, S, T)` 寄存的那份，窗口落地了才挂到本任务上。
    if let Some(batch) = batch
        .as_ref()
        .filter(|batch| batch.status == BatchStatus::Applied)
    {
        crate::data_interface::task_change_list::attach_to_task(
            registry,
            &job.task_id,
            job.dbnum,
            batch.start_sesno,
            batch.end_sesno,
        );
    }
    let model_incremental = crate::options::model_incremental();
    // ADR-065: discovery epochs only order scheduling. Once this dbnum task has
    // committed its data window, its model work runs here before the task releases
    // the dbnum slot. Reinitialization follows the same rule; the scheduler already
    // makes that intent exclusive.
    let defer_model_phase = model_phase_is_deferred(model_incremental, applied);
    // 房间半边（开工前对齐常驻房间参照、冻本任务的房间计算器、查 durable 对齐欠账）只有模型半边用得着。
    // Meta 批次（SYST / DICT / COMM / MISC / GLB / GLOB，`DataPhase::of_db_type`）没有模型工作
    // （`sys_meta_changes_never_create_model_work`），却按阶段序排在同一次 SAVEWORK 连带的设计库窗口前头：
    // 设计库文件刚前进、composite 变了，第一个开工的任务就替大家付那次常驻房间模型重建——8023 实测 SYST 批次
    // 11 s 里 10.4 s 是这一笔（GitHub #69）。这里不对齐、不冻、不查账；设计库自己的任务开工时照样对齐，重建的
    // 顺序与代价都不变。目录批次（CATA）可能带目录级联的根名单，照旧走模型半边。
    let room_half = room_half_applies(defer_model_phase, &job.db_type);

    // 模型半边开工前把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）：本窗的几何按这一版文件算，
    // 房间归属的候选面板也得是这一版的。composite 没变一次探针、零重建；变了才按文件重建；重建失败
    // 留旧代继续算、缺口进 /health。冻计算器的那几处（位姿便宜路、单元工作单 → write-behind）都在它后面。
    // 回执留着：换了房间代号是整库房间重算（`RoomOnly`，D13）的第二条触发。
    registry.set_stage(&job.task_id, "room_reference");
    let room_reference = if room_half {
        Some(
            crate::fast_model::model_db_adapter::refresh_room_reference_before_task(job.dbnum)
                .await,
        )
    } else {
        None
    };
    // 一任务一台（B/T1）：对齐之后紧接着冻这一任务的房间计算器，本窗的批量重生成与逐根重试都用它；
    // 模型半边不跑（`defer_model_phase`）时不冻——冻了也没人用。冻不出时单元工作单入口按 D2 把每根记失败。
    registry.set_stage(&job.task_id, "room_calculator");
    let rooms = if room_half {
        crate::fast_model::model_db_adapter::TaskRoomCalculator::freeze()
    } else {
        crate::fast_model::model_db_adapter::TaskRoomCalculator::Disabled
    };
    // 第三条触发（电平型，2026-09-17）：库上 durable 侧的整库对齐代号与本任务冻的计算器代号不等
    // = 这个库欠一次整库重算。前两条触发的原因只活在本任务里，拆窗 / 单元失败 / 刷盘没齐都会把它丢掉；
    // 这一条按库上的事实判，直到某个任务把 `Aligned` 盖上才安静——整库重算对不在投影里的根回读库上几何
    // （U1 第二半），落盘形态下也盖得上，所以它在每个库上只多跑一次就安静。常驻代号取冻好的那台（H1，
    // 2026-09-19）：准入链的终点与收尾定向重算用的计算器必须是同一台，不再另读一次生命周期。
    registry.set_stage(&job.task_id, "room_alignment");
    let alignment = if room_half {
        crate::data_interface::room_recompute::durable_alignment(job.dbnum, rooms.generation())
            .await
    } else {
        None
    };
    // 停放链（U3 b 档）：别的库定向重算时停放给本库的根级工作项，库上欠着才取来接准入链（`alignment` 为 `None` 时不动槽）。
    let parked =
        crate::data_interface::room_recompute::parked_for_task(job.dbnum, alignment.as_ref());
    // 换代段账本（M1）：本进程每一次常驻重建记下的 `from → to → 面板变化`，库上欠着才取来接准入链。
    let swaps = crate::data_interface::room_recompute::swaps_for_task(alignment.as_ref());
    // 投影里本库每一根 ACK 的房间代号（F3）：库上已与常驻同代时，代号不等的根就是欠账本身（盖章之后中间那一代
    // `/model/ensure` 生成的），点名走空段定向；链接得通时，代号不在链上的根一并点名。
    let acked =
        crate::data_interface::room_recompute::acked_roots_for_task(job.dbnum, alignment.as_ref());

    // SYST 数据落库后：MDB / CURD 就在这个库里，本期执行范围可能刚被它撑宽。先重读 SYS 里的
    // MDB 声明、按新声明重做成员绑定（ADR-085 D2：读成功才换，失败留旧并写进本批回执），再让
    // 空闲轮重扫——刚进范围的库没有自己的文件事件。顺序不能反：重扫要看到新声明。
    // 2026-09-15 ~ 09-29 这里作废的是一份早就没人读的范围缓存，MDB 里新加的库要重启才进得了范围。
    // TEAM 等派生表的同步（`team_data::sync_team_data`）已于 2026-09-07 随 feature = "sql" 退役，
    // 原先排进补偿队列的 SYST 派生作业是空转，随非空间补偿队列一起删掉（ADR-071 D9，d-300）。
    if applied && job.db_type == "SYST" {
        registry.set_stage(&job.task_id, "mdb_reload");
        let option = env.db_option;
        let reloaded = tokio::task::spawn_blocking(move || {
            crate::data_interface::mdb_membership::reload_declaration_and_rebind(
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
    let mut non_regen_failed = false;
    let mut side_effect_failed = false;

    // 位姿 / 删除 / 级联先行——级联展开出来的根随后一起并进本批的单元工作单
    // （与旧手动路径的顺序一致）。这些动作全是本库的：有失败就拦下本批的生成。
    registry.set_stage(&job.task_id, "side_actions");
    let mut derived_units = Vec::new();
    if !defer_model_phase {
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
    let (mut units, mut settlement_failed) = if defer_model_phase {
        registry.set_unit_totals(&job.task_id, 0);
        // 这句过去无条件打，失败批次照样宣告「已收口」——2026-08-18 现场
        // ams7351 数据批次 failed，日志里却先说收口、下一行才说失败记账，排查
        // 只能绕到 `/api/v1/tasks/<id>` 回执里才拿到真错。让位不等于成功，
        // 没推上水位的批次必须在同一行说清楚。
        //
        // `applied` 在直写路径上就是「`finalize_attempt` 尾事务已提交」。模型阶段关着时
        // 这一窗的模型计划**不落库**（没有 pending 行了）：下一次该库任务由镜像里的凭证
        // 缺口重新规划（ModelOnly 恢复任务），这里如实说。
        if applied && !model_incremental {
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
    } else if batch_regen_is_allowed(non_regen_failed) {
        // 明确要重算的根（目录级联并进这条 ApplyWindow 时带来的名单）也进本任务的工作单。
        new_units.extend(explicit_regen_units(
            job,
            batch
                .as_ref()
                .map(|batch| batch.end_sesno)
                .unwrap_or(job.end_sesno),
        ));
        new_units.extend(derived_units);
        let worklist = merge_unit_worklist(new_units);
        run_unit_worklist(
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
    } else {
        registry.set_unit_totals(&job.task_id, 0);
        (Vec::new(), true)
    };
    // 初始化的模型单元已经在编排里直写完成：逐根回执并进本任务的单元清单（面板 / 判决 / 聚合状态
    // 都从这份清单读），三个数按它对齐。
    let initialization_closed_task = initialization.is_some();
    if let Some(init) = initialization.take() {
        align_initialization_units(registry, &job.task_id, &init.units);
        units.extend(init.units);
    }

    // A pose target inside BRAN/HANG is deliberately removed from the cheap Transform
    // worklist and promoted to root regeneration.  Some root generators replace the
    // member's inst_relate/AABB directly but omit that original member from their final
    // AABB refresh set.  Re-run only those preserved targets through the canonical path
    // (the plan's `PostRegenAabb` items): no-geometry nouns are naturally skipped,
    // while real changes feed the spatial refresh in place.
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
    // 第二个写者），这里只把「要不要、为什么」交出去。模型半边没跑 / 本批没收口就不跑。
    let room_recompute = if defer_model_phase || settlement_failed {
        None
    } else {
        crate::data_interface::room_recompute::request_for_task(
            &side_actions,
            room_reference.as_ref(),
            alignment.as_ref(),
            &swaps,
            &parked,
            &acked,
        )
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
        model_verdict: None,
        model_caught_up_at: None,
        initialization_closed_task,
        room_recompute,
        // 批次执行体没有整库重排那一路（`whole_library_model_only` 只认 ModelOnly），不用记。
        room_generation_at_start: None,
        // 收尾的定向房间重算复用这一台（H1）。
        room_calculator: rooms.frozen().cloned(),
    }
}

pub(crate) fn batch_regen_is_allowed(non_regen_failed: bool) -> bool {
    !non_regen_failed
}

pub(crate) fn model_phase_is_deferred(model_incremental: bool, data_applied: bool) -> bool {
    !model_incremental || !data_applied
}

/// 本任务要不要在开工前对齐房间参照、冻房间计算器、查 durable 对齐欠账（GitHub #69）：
/// 模型半边会跑（没让位）、且不是 Meta 批次。Meta 库没有模型工作，对齐了也没人用；而它们排在
/// 同一次 SAVEWORK 的设计库窗口前头，对齐就是替设计库付那次重建。
pub(crate) fn room_half_applies(defer_model_phase: bool, db_type: &str) -> bool {
    !defer_model_phase
        && crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type)
            != crate::data_interface::initialization_phase::DataPhase::Meta
}

/// 还没失败过的可解析根才并进批量重生成（ADR-012）；失败过的逐根跑，让它的错误自己说出口。
pub(crate) fn unit_joins_regen_batch(task: &UnitTask) -> bool {
    crate::data_interface::window_root_plan::root_joins_regen_batch(task.attempts, &task.root_refno)
}

pub(crate) async fn run_single_unit(
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    task_id: &str,
    task: crate::data_interface::manual_update::UnitTask,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
    emit_started: bool,
    rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> (ModelUnitResult, bool) {
    use crate::data_interface::manual_update::{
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
    let generation_error = outcome.as_ref().err().map(|error| format!("{error:#}"));
    // 没有 pending 行要收口了（ADR-072 D5）：单元清单就是真值，成败直接进回执；失败另写到
    // 根凭证上（`status = 'failed'`），让下一窗与启动核对看见这根还欠着。
    let settlement_failed = false;
    let _ = warnings;
    if let (Err(cause), Some(error)) = (&outcome, generation_error.as_deref()) {
        mark_generation_failed(
            task.dbnum,
            &task.root_refno,
            &task.noun,
            task.source_end_sesno,
            error,
            FailureEvidence::of(cause),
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
    (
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
        },
        settlement_failed,
    )
}

/// 两条便宜路（刚体前移 ADR-066 B6、单元级发布 ADR-080 D9）完成的根**就地**落库（× ADR-072 D4）：
/// 投影记录已被执行体改好（左乘 `Δ`，或按 `Partial` 清单换了那几件），这里按 regen 同一条路
/// `persist_roots_batched` 合块写进库、空间树随之就地收敛。SUL_DB 落在这里（batch_worker）而不是
/// 生成服务——`the_generation_service_never_reaches_for_a_database` 那条钉守着生成入口不碰库。
/// 「登记进文件轮次、publish 阶段统一刷 durable」那一路随 publish 退了。
///
/// 房间归属与 regen 同一条路（ADR-073 D1 硬约束④ / B/T1 一任务一台）：动过的根按新投影重算它的
/// 房间边，随模型行同一笔事务落下；计算器由 [`run_unit_worklist`] 在任务入口冻一次传进来共用，
/// 这里不再自己冻。
///
/// `Partial` 之后整根落盘（ADR-080 D7：第一版不跟着切）：`persist_root_impl` 从 `records_of_root`
/// 取全量记录，没动的记录停在旧会话上、回执在 T——D3 把对账放宽成 `<=` 接的就是这个形状（A5）。
///
/// 返回没落进去的根与原因（房间算不出来的根写前剔出、一组任一块写失败整组算失败，
/// 见 [`persist_roots_batched`]）。
///
/// [`persist_roots_batched`]: crate::fast_model::model_db_adapter::persist_roots_batched
pub(crate) async fn persist_republished_roots(
    env: TaskEnv<'_>,
    dbnum: u32,
    roots: &[String],
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<std::collections::HashMap<String, String>> {
    use crate::fast_model::model_db_adapter::persist_roots_batched;
    let refnos = roots
        .iter()
        .map(|root| crate::fast_model::e3d_model_service::parse_refno(root))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if env.store_mode.is_durable() {
        // Completed roots already crossed the ModelWriteBehind::publish seam,
        // while replayed roots skipped publish at the idempotence gate; ensure
        // any unacknowledged landed root is tracked by write-behind before the
        // task's durable barrier awaits it.
        crate::fast_model::model_write_behind::reconcile_replayed_roots(&refnos)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        return Ok(std::collections::HashMap::new());
    }
    let batched = persist_roots_batched(
        env.persist,
        crate::fast_model::model_memory_store::ModelMemoryStore::global(),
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

/// 刚体前移分流（ADR-066 B6）：把 `task.transform.is_some()` 的单元交给便宜路执行体
/// ([`E3dModelService::republish_roots_by_rigid_motion`])，按它的清单分成三摞——走成的与「回执已在 T」
/// 的重放（幂等闸跳过、投影未动）都记 Transform 完成回执（顺带落库、报进度、计一次 done），
/// 走不成的记下回退原因、清掉 transform 提示交回整根重算。返回 `(完成回执, 待重排的 regen 单元,
/// 是否有落库失败)`。执行体本身保守：任一前置不满足就把那根放进回退，所以这里不再判断、
/// 只按它的分派落结果。
pub(crate) async fn run_rigid_motion_units(
    env: TaskEnv<'_>,
    transform_tasks: Vec<crate::data_interface::manual_update::UnitTask>,
    registry: &'static TaskRegistry,
    task_id: &str,
    progress: &Option<ManualUpdateProgress>,
    fallback_reason: &mut std::collections::HashMap<String, String>,
    warnings: &mut Vec<String>,
    task_rooms: &Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> (
    Vec<ModelUnitResult>,
    Vec<crate::data_interface::manual_update::UnitTask>,
    bool,
) {
    use crate::data_interface::manual_update::emit;
    let mut results = Vec::new();
    let mut requeue = Vec::new();
    let mut settlement_failed = false;

    let service = match crate::fast_model::e3d_model_service::E3dModelService::from_current().await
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
            return (results, requeue, settlement_failed);
        }
    };

    // 执行体一次只吃一个 target_sesno：按 (dbnum, 会话) 分组（一窗通常同一个）。
    let mut by_window: std::collections::BTreeMap<
        (u32, i32),
        Vec<crate::data_interface::manual_update::UnitTask>,
    > = std::collections::BTreeMap::new();
    for task in transform_tasks {
        by_window
            .entry((task.dbnum, task.source_end_sesno))
            .or_default()
            .push(task);
    }

    for ((dbnum, sesno), group) in by_window {
        // 便宜路只支持「投影记录左乘 Δ 后按 regen 同款合块落库」这一种发布模式。读透+durable
        // 直落 / 内存库一律回退整根重算（回退永远正确）。
        let supported = (!env.data_face.is_read_through() || !env.store_mode.is_durable())
            && !crate::data_interface::model_read_route::memory_only_for(dbnum);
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
        let units: Vec<crate::fast_model::e3d_model_service::RigidMotionUnit> = group
            .iter()
            .map(|task| {
                // 提示整条带过来：锚点 + 算 Δ 的窗口基线 S（重放闸对回执用，S4b 审核 P0）。
                let (source_start_sesno, anchors) = task
                    .transform
                    .as_ref()
                    .map(|hint| (hint.source_start_sesno, hint.anchors()))
                    .unwrap_or_default();
                crate::fast_model::e3d_model_service::RigidMotionUnit {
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
            Ok(report) => (
                report.completed.into_iter().collect(),
                report.replayed.into_iter().collect(),
                report.fallbacks.into_iter().collect(),
            ),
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
        // 本轮清单）。落库失败 → 退回整根重算（regen 会覆盖投影）。
        let landed_roots: Vec<String> = group
            .iter()
            .map(|task| task.root_refno.clone())
            .filter(|root| completed.contains(root) || replayed.contains(root))
            .collect();
        let mut persist_failures =
            match persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref()).await
            {
                Ok(failures) => failures,
                Err(error) => {
                    warnings.push(format!(
                        "dbnum={dbnum} 刚体前移根落库报错，本组 {} 个单元回退整根重算: {error:#}",
                        landed_roots.len()
                    ));
                    settlement_failed = true;
                    landed_roots
                        .iter()
                        .map(|root| (root.clone(), format!("persist error: {error:#}")))
                        .collect()
                }
            };
        for mut task in group {
            // 重放（回执已在 T）的根按完成计：投影一字未动，但落库 / 回执照做。
            let replay = replayed.contains(&task.root_refno);
            if completed.contains(&task.root_refno) || replay {
                if let Some(error) = persist_failures.remove(&task.root_refno) {
                    fallback_reason.insert(
                        task.root_refno.clone(),
                        format!("persist transformed root: {error}"),
                    );
                    task.transform = None;
                    requeue.push(task);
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
    (results, requeue, settlement_failed)
}

/// 单元级发布分流（ADR-080 D9）：把 `task.unit_publish.is_some()` 的单元交给单元级执行体
/// ([`E3dModelService::republish_roots_by_unit_delta_from_window`])——一窗 `plan_update(S→T)` 算一次，
/// 逐根切子计划、只重建点名的那几件、以 `Partial` 提交叠在根回执之下发布。按执行体的清单分成三摞，
/// 与刚体路同款：走成的与「回执已在 T」的重放都记 `Unit` 完成回执（顺带落库、报进度、计一次 done），
/// 走不成的记下回退原因、清掉提示交回整根重算。返回 `(完成回执, 待重排的 regen 单元, 是否有落库失败)`。
///
/// 执行体本身保守（闸 / 完整性前置 / 管段门 / 生产方任一条不成就回退，D8），这里不再判断、只按它的
/// 分派落结果。同一根的 transform 提示已在这之前被刚体路消费或清掉（实施约束 7：transform 优先、
/// unit 兜底），所以到这里的单元只剩「单元级还是整根」一个问题。
pub(crate) async fn run_unit_publish_units(
    env: TaskEnv<'_>,
    unit_tasks: Vec<crate::data_interface::manual_update::UnitTask>,
    registry: &'static TaskRegistry,
    task_id: &str,
    progress: &Option<ManualUpdateProgress>,
    fallback_reason: &mut std::collections::HashMap<String, String>,
    warnings: &mut Vec<String>,
    task_rooms: &Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> (
    Vec<ModelUnitResult>,
    Vec<crate::data_interface::manual_update::UnitTask>,
    bool,
) {
    use crate::data_interface::manual_update::emit;
    let mut results = Vec::new();
    let mut requeue = Vec::new();
    let mut settlement_failed = false;

    let service = match crate::fast_model::e3d_model_service::E3dModelService::from_current().await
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
            return (results, requeue, settlement_failed);
        }
    };

    // 执行体一窗算一份计划：按 (dbnum, 基线 S, 目标 T) 分组（一批通常就是一窗）。
    let mut by_window: std::collections::BTreeMap<
        (u32, u32, i32),
        Vec<crate::data_interface::manual_update::UnitTask>,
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
        // 读透+durable 直落 / 内存库一律回退整根重算（回退永远正确）。
        let supported = (!env.data_face.is_read_through() || !env.store_mode.is_durable())
            && !crate::data_interface::model_read_route::memory_only_for(dbnum);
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
        let units: Vec<crate::fast_model::e3d_model_service::UnitPublishUnit> = group
            .iter()
            .map(
                |task| crate::fast_model::e3d_model_service::UnitPublishUnit {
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
            Ok(report) => (
                report.completed.into_iter().collect(),
                report.replayed.into_iter().collect(),
                report.fallbacks.into_iter().collect(),
                report.receipt_only.into_iter().collect(),
            ),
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
        // 本轮清单）。落库失败 → 退回整根重算（regen 会覆盖投影）。
        let landed_roots: Vec<String> = group
            .iter()
            .map(|task| task.root_refno.clone())
            .filter(|root| completed.contains(root) || replayed.contains(root))
            .collect();
        let mut persist_failures =
            match persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref()).await
            {
                Ok(failures) => failures,
                Err(error) => {
                    warnings.push(format!(
                        "dbnum={dbnum} 单元级发布根落库报错，本组 {} 个单元回退整根重算: {error:#}",
                        landed_roots.len()
                    ));
                    settlement_failed = true;
                    landed_roots
                        .iter()
                        .map(|root| (root.clone(), format!("persist error: {error:#}")))
                        .collect()
                }
            };
        for mut task in group {
            let replay = replayed.contains(&task.root_refno);
            if completed.contains(&task.root_refno) || replay {
                if let Some(error) = persist_failures.remove(&task.root_refno) {
                    fallback_reason.insert(
                        task.root_refno.clone(),
                        format!("persist unit-published root: {error}"),
                    );
                    task.unit_publish = None;
                    requeue.push(task);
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
    (results, requeue, settlement_failed)
}

/// Fresh roots share one generator pass; retries remain isolated.
///
/// 生成一律是根级 `generate_roots`（ADR-056 D3）：模型侧从文件最新会话读（ADR-054），
/// 不再拿数据窗口的 `(start, end)` 走 e3d-model 的单元级 `apply_window`。
/// `rooms` 是本任务开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，B/T1）：批量重生成与逐根重试
/// 都把它传给生成；冻不出（`Unavailable`）时 D2「房间失败 = 该根失败」在这里就判——全部单元记 Failed、
/// 账本记同一句原因，不白跑几何等到 flush 才判死（此前 flush 冻不出计算器时每根记
/// `room calculator unavailable for this task`，与这里同一句）。
pub(crate) async fn run_unit_worklist(
    env: TaskEnv<'_>,
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    task_id: &str,
    worklist: Vec<crate::data_interface::manual_update::UnitTask>,
    progress: &Option<ManualUpdateProgress>,
    warnings: &mut Vec<String>,
    rooms: &crate::fast_model::model_db_adapter::TaskRoomCalculator,
) -> (Vec<ModelUnitResult>, bool) {
    use crate::data_interface::manual_update::{emit, generation_root_lock};

    registry.set_unit_totals(task_id, worklist.len() as u32);
    let started = std::time::Instant::now();
    let dbnum = worklist.first().map(|task| task.dbnum);
    let mut results = Vec::with_capacity(worklist.len());
    let mut settlement_failed = false;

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
    // 这一窗就不会被判追平、水位照旧不盖；账本那一条原样留着——不算又一次失败，不把退避再往后推。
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
    // 过了这一行就问不到「之前在哪」了（计划 2026-10-24 W1）。不拍的场合回空表，回执那两格缺席。
    let snapshot_roots: Vec<String> = worklist
        .iter()
        .map(|task| task.root_refno.clone())
        .collect();
    let snapshot_started = Instant::now();
    // 门（空表 / 根数上限 / 房间归属开关 / 读透形态）是 `unit_room_snapshot::gate_skips` 的判据，
    // 与「后」快照同一套；走 `_on` 版不再经过包装层，判定由这里显式调。
    let snapshot_gated = crate::data_interface::unit_room_snapshot::gate_skips(
        &snapshot_roots,
        crate::options::room_membership(),
        env.data_face,
    );
    let rooms_before = if snapshot_gated {
        std::collections::HashMap::new()
    } else {
        match crate::data_interface::unit_room_snapshot::snapshot_on(env.db, &snapshot_roots).await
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
        crate::data_interface::unit_geometry_snapshot::gate_skips(&snapshot_roots, env.data_face);
    let geometry_before = if geometry_gated {
        std::collections::HashMap::new()
    } else {
        crate::data_interface::unit_geometry_snapshot::snapshot_on(env.db, &snapshot_roots).await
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
    // 走不成的连同回退原因改排整根重算，与其余单元一起走下面的老路。开关关时没有 transform 单元。
    let (transform_tasks, mut worklist): (Vec<_>, Vec<_>) = worklist
        .into_iter()
        .partition(|task| task.transform.is_some());
    let mut fallback_reason: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    if !transform_tasks.is_empty() {
        let (mut transform_results, requeue, transform_settlement_failed) = run_rigid_motion_units(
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
        settlement_failed |= transform_settlement_failed;
        worklist.extend(requeue);
        results.append(&mut transform_results);
    }

    // 单元级发布分流（ADR-080 D9）：排在刚体路**之后**、整根重算**之前**（实施约束 7：transform 优先、
    // unit 兜底）——刚体路回退下来的单元若带着本窗的基线提示，也在这里再试一次局部清单。走成的记
    // Unit 回执；走不成的连同回退原因改排整根重算。开关关时计划上没有基线，没有单元带提示。
    let (unit_tasks, mut worklist): (Vec<_>, Vec<_>) = worklist
        .into_iter()
        .partition(|task| task.unit_publish.is_some());
    let mut unit_fallback_reason: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    if !unit_tasks.is_empty() {
        let (mut unit_results, requeue, unit_settlement_failed) = run_unit_publish_units(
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
        settlement_failed |= unit_settlement_failed;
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

    if !batchable.is_empty() {
        // 与 durable drain 使用同一个 execution-group 上限。初始化可能一次规划数万根；
        // 把整份 worklist 交给 generate_roots_report 会让 visited_by_root、根锁和发布回执
        // 一直存活到最后一根，SurrealDB 侧也会同时承受数万个逐根发布事务。按小组生成并
        // 收口后立即释放这组的文件快照、投影报告和锁，崩溃恢复则只会捡尚未收口的组。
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
                crate::data_interface::model_refresh::ModelRefreshPolicy::generate_roots_report(
                    mgr,
                    &roots,
                    task_rooms.clone(),
                )
                .await;
            let whole_batch_failed = report.is_err();
            let (completed, mut failures) = match report {
                Ok(report) => (
                    {
                        // 生成成功也可能少了几根管：两道门（共轴 / 通径）判不画的槽位不是失败，
                        // E3D 在同一份数据上同样不画，所以它进不了 `failures`。但「模型比设计
                        // 少一节管」必须在回执上留得下痕迹，否则查的人只有一句 failed=0。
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
            // 错误逐根记在回执上，并写到根凭证上（`status = 'failed'`）让下一窗与启动核对看见。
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
                if !success {
                    settlement_failed = true;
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
        }
    }

    for task in singles {
        let (result, failed) = run_single_unit(
            mgr,
            registry,
            task_id,
            task,
            progress,
            warnings,
            true,
            task_rooms.clone(),
        )
        .await;
        settlement_failed |= failed;
        results.push(result);
    }
    // 回退单元的回执上填「原本判成 transform、执行期回退整根重算」的原因（B6）——完成的 Transform
    // 单元不在这张表里，不受影响。
    if !fallback_reason.is_empty() {
        for result in &mut results {
            if let Some(reason) = fallback_reason.get(&result.root_refno) {
                result.transform_fallback_reason = Some(reason.clone());
            }
        }
    }
    // 同款：带着单元级发布提示、执行期回退整根重算的单元记下原因（ADR-080 D8：回退不静默）——
    // 走成的 Unit 单元不在这张表里。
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
    // 没拍「前」的根那里也不拍，两格同生共死。
    if !rooms_before.is_empty() {
        for result in &mut results {
            result.rooms_before = rooms_before.get(&result.root_refno).cloned();
        }
    }
    // 几何的「后」照旧在这里拍：`unit_geometry_snapshot` 先问投影，投影里就是这进程刚算好的「后」。
    // 门不必重判：能走到这里说明「前」拍到了，同一个 `snapshot_roots` 已经过门。
    let after_started = Instant::now();
    if !geometry_before.is_empty() {
        let geometry_after =
            crate::data_interface::unit_geometry_snapshot::snapshot_on(env.db, &snapshot_roots)
                .await;
        for result in &mut results {
            let before = geometry_before.get(&result.root_refno);
            let after = geometry_after.get(&result.root_refno);
            result.geometry_before = before.map(|g| g.summary.clone());
            result.geometry_after = after.map(|g| g.summary.clone());
            result.geometry_diff = match (before, after) {
                (Some(before), Some(after)) => Some(
                    crate::data_interface::unit_geometry_snapshot::diff(before, after),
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
    (results, settlement_failed)
}

/// 一次增量批次的完成行（issue #12）。
///
/// 完成行此前只报 dbnum / task / 状态，整条链路只有各阶段的耗时毫秒、没有一个
/// 墙钟时刻：在 E3D 里 SAVEWORK 的人对着控制台，分不清眼前这批日志是不是自己
/// 刚才那次保存触发的。sesno 窗口回答「检测到的是哪次增量」，墙钟完成时间回答
/// 「本次保存有没有被处理」——两样都要在完成行里自己说全，不能指望人往回翻
/// 滚屏找开始行。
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
/// 这里只负责排成一行。空账（任务没报过阶段）也要出声，否则「没打」和「没走到」分不开。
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
///
/// 完成行只报 `状态=failed`；真话在 `result.batch.message` 里，而那句话此前**只**
/// 进任务回执，控制台上唯一的提示是「失败原因见本批回执」——把人指向一个当时未
/// 必拿得到的地方。回执要 HTTP：现场可能没开 `http_api`、端口不通、或者人根本不
/// 在那台机器前面。2026-08-27 的 SYST 8191 就是这个形状：屏幕上一整屏阶段日志把
/// 「死在收集增量这一步」说得清清楚楚，却唯独缺了「为什么」，而收集口有十几个各
/// 自具名的硬失败出口，光靠阶段行分不出是哪一个。
///
/// 四条纪律：
/// - `batch` 缺席（冻结重扫就失败、批次压根没建起来）时回落到 warnings，不许空手
///   而归；并且**报出这一句是从哪儿来的**——几个来源的权威性不一样。
/// - `batch` 缺席而单元清单里有没生成成的根（只跑模型的任务就是这个形状）时，原因是
///   那几个根和它们的错误原话（[`failed_roots_summary`]，GitHub #154），排在 warnings 前面。
/// - warnings 截断并报剩余条数：净窗口的口径标注一条就一百多字，整串打出来会把
///   上方的阶段行冲掉，而阶段行正是判断死在哪一步的依据。
/// - 只在非成功终态调用，成功批次一行都不加。
pub(crate) fn render_failure_reason_lines(
    dbnum: u32,
    task_id: &str,
    batch_message: Option<&str>,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> Vec<String> {
    const SHOWN: usize = 3;
    let head = format!("[增量] 失败原因 task={task_id} dbnum={dbnum}");
    let (reason, from) = failure_reason(batch_message, units, warnings);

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
///
/// 控制台行与落盘记录必须念同一句：两处各自挑一次来源，就会出现「屏幕上说 A、
/// 文件里说 B」，而这两句的权威性本来就不一样——`batch.message` 是收集/写回口
/// 自己抛的原话，`warnings.last()` 在硬失败路径上很可能只是一条口径标注。
///
/// 来源依次是：数据批次自己的原话；没生成成的根（[`failed_roots_summary`]）；告警的最后一条。
/// 第二个来源是 GitHub #154 补的：只跑模型的任务没有数据批次，根失败、还在按退避重试时告警里也没有
/// 这件事（判死那一次才写）。此前这种失败的原因取到的是告警里不相干的最后一条——现场是别的根的「未产管」
/// 标注——告警是空的时候落到最后那句兜底话上，一次原因明明白白的失败被说成了引擎缺陷。兜底话只留给三样
/// 都没有的时候。
pub(crate) fn failure_reason(
    batch_message: Option<&str>,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> (String, &'static str) {
    if let Some(message) = batch_message {
        return (message.to_string(), "result.batch.message");
    }
    if let Some(roots) = failed_roots_summary(units) {
        return (roots, "result.units（没生成成的根）");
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
///
/// 只跑模型的任务，「为什么败」只在单元清单里：没有数据批次的消息，根失败、还在按退避重试时告警里也没有
/// 这件事（判死那一次才写）——告警里有的是别的根的生成标注。不从这里取，停下来的那句话与控制台那一行说的
/// 就是告警里不相干的最后一条，告警是空的时候是兜底话、是「引擎缺陷」。
///
/// 错误原话取单元自己的 `message`——生成器报的错、`durable flush: …`、退避中没重算的那句（带着上次的错）——
/// 换行压成空格（控制台那一行不许被撑成几行），截到 [`FAILED_ROOT_ERROR_CHARS`] 字、截过的补一个「…」。
/// 与上一根同一句的写「同上」：冻不出房间计算器那种失败，每一根都是同一句话。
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
///
/// 只跑模型的任务（`ModelOnly`）先说没生成成的根（[`failed_roots_summary`]，GitHub #154）：这种任务停下来
/// 只有两种原因——失败的根都已判死、整库重排到次数上限——都是根的事，而告警的最后一条说的不一定是根
/// （判死的根各有一条告警，但别的根的生成标注、收尾那一笔与双水位判决的告警都可以排在它们后面；还在按退避
/// 重试的根一条都没有）。一根失败的都没有（败在规划、收尾那一笔）才取告警的最后一条。
///
/// 带数据窗口的任务不看单元清单，照旧取告警的最后一条：它记进失败账是因为数据窗口没收口，口径不变。
/// 两样都没有用兜底话。权威的那句原话与它的出处在同一个任务的 `batch_failure` 落盘记录里
/// （[`failure_reason`]）。
pub(crate) fn ledger_failure_sentence(
    dbnum: u32,
    intent: crate::data_interface::batch_queue::BatchIntent,
    units: &[ModelUnitResult],
    warnings: &[String],
) -> String {
    let roots = (intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly)
        .then(|| failed_roots_summary(units))
        .flatten();
    roots
        .or_else(|| warnings.last().cloned())
        .unwrap_or_else(|| format!("dbnum={dbnum} 数据批次未完整收口"))
}

/// 生成根列表的日志渲染：多到刷屏时只留前若干个。
///
/// 一次批量重生成可以带上百个根，整串打出来会把它前后的阶段行冲掉——而排查时
/// 真正要的是「哪一批、多少个、长什么样」。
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
/// 初始化换阶段之后状态是「等重扫」，不重扫下一阶段的行就过不了阶段闸。
pub(crate) async fn rescan_for_phase_or_scope(mgr: &Arc<AiosDBManager>) {
    // 范围可能刚变宽（见 [`SCOPE_DIRTY`]）：先把新进范围的库找出来入队，它们没有
    // 自己的文件事件，错过这一轮就要等下次重启。入队会唤醒本 worker，下一圈就消费。
    let phase_rescan =
        crate::data_interface::initialization_phase::InitializationCoordinator::global()
            .take_rescan_requested();
    if phase_rescan || SCOPE_DIRTY.swap(false, Ordering::SeqCst) {
        let resweep_started = Instant::now();
        let resweep = mgr.resweep_for_scope_change().await;
        // 这一轮的耗时单独报（GitHub #69）：`sweep_log` 只在结论变了才连耗时一起打整块，稳态下范围刷新
        // 重扫花了多久就没了下落——而它排在 SYST 批次之后、下一条设计库批次之前，是同队列等待的一部分。
        println!(
            "[scope-refresh] 范围刷新重扫耗时 {}ms（phase_rescan={phase_rescan}）",
            resweep_started.elapsed().as_millis()
        );
        if let Err(error) = resweep {
            let message = format!("阶段/范围刷新后重扫监控目录失败: {error:#}");
            println!("{message}");
            let snapshot =
                crate::data_interface::initialization_phase::InitializationCoordinator::global()
                    .snapshot();
            if let Some(phase) = snapshot.current_phase.and_then(|phase| match phase {
                "meta" => Some(crate::data_interface::initialization_phase::DataPhase::Meta),
                "catalogue" => {
                    Some(crate::data_interface::initialization_phase::DataPhase::Catalogue)
                }
                "design" => Some(crate::data_interface::initialization_phase::DataPhase::Design),
                _ => None,
            }) {
                // 整轮重扫失败，没有哪个库是肇事者：dbnum 留空是实话。
                crate::data_interface::initialization_phase::InitializationCoordinator::global()
                    .mark_failed(
                        snapshot.epoch_id,
                        crate::data_interface::initialization_phase::PhaseBlocker::new(
                            phase, message,
                        ),
                    );
            }
        }
    }
}

/// 队列跑空后的收尾轮：范围重扫、认领迟到的批次、启动补房间段、空间树落盘、模型门（ADR-011 §8）。
///
/// 积压补偿 / 模型 pending 消化 / 文件轮次补发布这几段随第二条异步账退了（ADR-072 D5）：
/// 模型与房间工作都随各自的 dbnum 任务同步做完，这里没有「积压」可消化。
pub(crate) async fn idle_round(mgr: &Arc<AiosDBManager>, _registry: &'static TaskRegistry) {
    let initialization =
        crate::data_interface::initialization_phase::InitializationCoordinator::global();
    rescan_for_phase_or_scope(mgr).await;

    // 第二条异步账（模型 pending 积压 / 死信 / 文件轮次补发布 / 空间 pending）随 ADR-072 D5
    // 退了：模型与房间工作都随各自的 dbnum 任务同步做完，空闲轮没有「积压」可消化。
    if !crate::options::model_incremental() {
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| {
            println!(
                "模型增量阶段已关闭（DbOption.toml 的 model_incremental / 环境变量 {}）：数据批次照常提交，模型工作等阶段开启后由恢复任务按凭证缺口重排",
                crate::options::MODEL_INCREMENTAL_ENV
            );
        });
    }
    // 模型类型限定（`model_incremental_types`）：同款只说一次。名单外类型的根本进程不生成
    // ——不说这一句，空闲轮日志看起来就是「一切追平」。
    if crate::options::model_incremental() && initialization.model_generation_allowed() {
        if let Some(notice) = crate::data_interface::model_type_scope::mode_notice() {
            static ANNOUNCED: std::sync::Once = std::sync::Once::new();
            ANNOUNCED.call_once(|| println!("*** {notice}"));
        }
    }
    // 最后一页执行期间可能已有新批次入队。这里直接认领并跑掉。
    let claimed_batches = drain_queue_until_empty(mgr).await;
    let data_outcome = idle_outcome(false, false, false, claimed_batches);
    // 空间树在 `persist_roots_batched` 落完那一刻就地收敛，没有 pending 的空间意图行可等。
    let spatial_pending = false;
    let outcome = data_outcome;

    // 空间树增量变更落盘（ADR-010 落盘时机，2026-07-28 已决）：TransformOnly 的
    // AABB 刷新与删除清理只动内存树，这里每轮最多写一次项目树文件。不落盘的话，
    // 重启读回旧文件 + 启动全量房间重建，会把增量已收敛的房间边改写回搬家前的
    // 状态。这条闭环现在只负责「省掉一次重建」而不再背正确性：直写路径的变更也
    // 随事务 bump 了 epoch（2026-08-12 增补），落盘前崩溃时启动判据会认出指纹
    // 失配并从库指针重建。失败保留脏标记，下一空闲轮重试。
    let aabb_persisted = match crate::fast_model::aabb_tree::persist_aabb_tree_if_dirty().await {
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
    } else if crate::data_interface::watch_scope::active() {
        let mut current = true;
        for dbnum in crate::data_interface::watch_scope::dbnums() {
            match crate::data_interface::model_coverage::model_coverage_current(dbnum).await {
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
        && initialization.data_ready()
        && initialization.mark_model_ready();
    // D-7：全新空库从零初始化完成时自动写架构版本记录（只写一次；老库不碰）。
    if model_became_ready {
        let _ = crate::data_interface::storage_upgrade::write_version_if_fresh_database().await;
    }
    // 升级完成判定：全部请求库落终态才写 `storage_version:current`。没有升级记录时
    // `ensure_loaded` 只读一次库，空闲轮不会反复付这次往返。
    let _ = crate::data_interface::storage_upgrade::reconcile_progress().await;
    let outcome = if model_became_ready && outcome == IdleOutcome::Settled {
        IdleOutcome::MoreWork
    } else {
        outcome
    };

    // 下一圈主循环先取新数据批次；没有新批次时再消化下一页 durable 积压。
    // 模型门首次打开也折成 MoreWork，以便下一圈立即执行房间阶段。
    //
    // 失败时**不**唤醒：`notify_one` 在无等待者时会存下一个 permit，主循环的
    // `wait_for_work(IDLE_WAKE)` 于是立刻返回。持续性故障（SurrealDB 不可达之类）
    // 下这会退化成只受查询延迟限制的热循环，每圈还打一行同样的错。这条路的退避
    // 就是 `IDLE_WAKE` 那 30 秒。
    if wakes_immediately(outcome) {
        BatchScheduler::global().wake();
    }

    // inst_relate 平表副本清扫（P4 写时物化）：生成/刷新过才扫（脏位门控），
    // 唯一现场求值的 insts 子查询收口在持久层非 journal 路径。窗口写回在
    // 本函数更早的 drain 里完成，此刻持久层已有新行。失败保留脏位下轮重试；
    // 读侧对 NONE 行有 slim 兜底，清扫只买读速不背正确性。
    match crate::fast_model::pdms_inst::sweep_inst_relate_flat_if_dirty().await {
        Ok(0) => {}
        Ok(swept) => println!("inst_relate 平表副本清扫：补 {swept} 行"),
        Err(error) => {
            println!("inst_relate 平表副本清扫失败（保留脏位，下一轮重试）: {error:#}")
        }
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
///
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

/// 冻结点重扫候选文件：路径 / 类型不变（F6 已在入队前把关），会话号与大小取现值。
pub(crate) async fn refresh_candidate(job: &FrozenBatch) -> anyhow::Result<FileCandidate> {
    // 冻结源只有一个来源——队列行自己带的令牌（`record_frozen_source`）。文件轮次那一行的
    // 兜底（`recover_collecting_file_round`）随 publish 阶段退了（ADR-072 D4）：没有令牌就按
    // 当前文件重新冻结。
    let frozen = match job.frozen_source_token.as_deref() {
        Some(token) => {
            crate::data_interface::frozen_source::FrozenSource::from_commit_token_json(token)
                .and_then(|source| source.reopen_verified())
                .map_err(|e| {
                    anyhow::anyhow!(
                        "复核文件轮次冻结源失败 {}，拒绝把新保存并入本轮: {e:#}",
                        job.path.display()
                    )
                })?
        }
        None => {
            crate::data_interface::frozen_source::FrozenSource::capture(&job.path).map_err(|e| {
                anyhow::anyhow!("打开冻结点 dabacon 冻结源失败 {}: {e}", job.path.display())
            })?
        }
    };
    let file_latest_sesno = frozen.target_sesno() as i32;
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
        extract_parent: crate::data_interface::extract_family::parent_path_of(&job.path)
            .filter(|path| path.is_file()),
    })
}

/// Replace only a previously frozen round. A first capture failure has no
/// trustworthy successor yet and is retried normally. Once the old token can
/// no longer reopen but a new stable file generation can be captured, the old
/// candidate is retired and a full-file reinitialization is queued behind the
/// currently failing task.
pub(crate) async fn schedule_frozen_source_replacement(
    registry: &'static TaskRegistry,
    scheduler: &'static BatchScheduler,
    job: &FrozenBatch,
    cause: &anyhow::Error,
) -> anyhow::Result<Option<String>> {
    if job.frozen_source_token.is_none() {
        return Ok(None);
    }
    let replacement = crate::data_interface::frozen_source::FrozenSource::capture(&job.path)
        .map_err(|error| {
            anyhow::anyhow!(
                "旧冻结源不可读后，当前文件也尚未形成可冻结的新世代 {}: {error:#}",
                job.path.display()
            )
        })?;
    anyhow::ensure!(
        replacement.dbnum() as u32 == job.dbnum
            && replacement.db_type().eq_ignore_ascii_case(&job.db_type),
        "替代文件身份不匹配：任务 dbnum/type={}/{}, 当前={}/{}",
        job.dbnum,
        job.db_type,
        replacement.dbnum(),
        replacement.db_type()
    );
    let replacement_end = replacement.target_sesno() as i32;
    println!(
        "dbnum={} 旧冻结源不可读（{cause:#}），当前文件已形成新世代 sesno={replacement_end}，改排完整重建",
        job.dbnum
    );

    let first = if replacement_end == 0 { 0 } else { 1 };
    let (first_pending_sesno_time, file_latest_sesno_time) =
        crate::data_interface::manual_update::window_times_rfc3339(
            &job.project,
            &job.path,
            first,
            replacement_end,
        );
    let found = crate::data_interface::batch_scheduler::DiscoveredBatch {
        project: job.project.clone(),
        dbnum: job.dbnum,
        db_type: replacement.db_type().to_string(),
        phase: job.phase,
        epoch_id: job.epoch_id,
        intent: crate::data_interface::batch_queue::BatchIntent::Reinitialize,
        model_start_sesno: Some(0),
        path: job.path.clone(),
        file_name: job.file_name.clone(),
        applied_sesno: 0,
        file_latest_sesno: replacement_end,
        previous_observed_sesno: 0,
        first_pending_sesno_time,
        file_latest_sesno_time,
        // 文件被替换：这是检出的重建，不是人点的。
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };
    let outcome = scheduler.enqueue(registry, &found, false);
    scheduler.record_frozen_source(job.dbnum, false, replacement.commit_token_json()?);
    Ok(Some(format!(
        "旧文件轮次已标记为被替代；完整重建 dbnum={} sesno={} 已排队（task {}）",
        job.dbnum, replacement_end, outcome.info.task_id
    )))
}


#[cfg(test)]
mod tests;
