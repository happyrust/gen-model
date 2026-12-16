//! 房间整库重建（Spec 036）：预检占门、三路清单结算、OCC 重试清边与逐库重算闭环。

use aios_surreal_compat::TakeSerde;
use std::sync::Arc;

use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::model::memory_store::ModelMemoryStore;
use crate::room::anchor_sync;
use crate::room::load::RoomLoadPolicy;
use crate::room::reinit::{
    self as reinit, ClearCounts, RecordSettle, ReinitRun, ReinitStage,
};
use crate::room::resident::{self as resident, RebuildTicket, ResidentInputs};
use crate::room::recompute;
use crate::runtime_exec::increment_host::IncrementHost;
use crate::store_ops::dbnum_state;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebuildStartError {
    Unsupported(String),
    Updating(String),
}

/// 预检房间体制状态与重建锁，开立回执并在后台启动整库房间重建。
pub fn start_rooms_rebuild(increment: Arc<IncrementHost>) -> Result<(), RebuildStartError> {
    if ResidentInputs::configured().is_none() {
        return Err(RebuildStartError::Unsupported(
            "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）".into(),
        ));
    }
    if !crate::options::room_membership() {
        return Err(RebuildStartError::Unsupported(format!(
            "{}，没有可重建的参照模型",
            crate::options::room_membership_off_reason()
        )));
    }
    let Some(ticket) = resident::try_begin_rebuild() else {
        return Err(RebuildStartError::Updating(
            "房间参照模型正在装载、重新初始化或逐库重算中，等它翻篇再试".into(),
        ));
    };
    let receipt =
        reinit::ReinitRun::open(reinit::TRIGGER_ROOMS_REBUILD, reinit::ReinitStage::Clear);
    tokio::spawn(run_rooms_rebuild(ticket, receipt, increment));
    Ok(())
}

pub fn is_retryable_surreal_conflict_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("read or write conflict") || lower.contains("transaction can be retried")
}

pub fn is_retryable_surreal_conflict(error: &surrealdb::Error) -> bool {
    is_retryable_surreal_conflict_message(&error.to_string())
}

/// 在单笔事务内清空三张房间关系表并作废各库房间对齐水位，遇可重试 OCC 冲突自动退避重试。
pub async fn clear_room_rebuild_edges_on(
    db: &Surreal<Any>,
    running_receipt: &str,
) -> Result<ClearCounts, surrealdb::Error> {
    const RETRY_DELAYS_MS: [u64; 4] = [50, 100, 200, 400];
    let sql = format!(
        "BEGIN TRANSACTION; \
         LET $room_relate = (SELECT count() FROM room_relate GROUP ALL)[0].count ?? 0; \
         LET $room_panel_relate = (SELECT count() FROM room_panel_relate GROUP ALL)[0].count ?? 0; \
         LET $room_panel_anchor = (SELECT count() FROM room_panel_anchor GROUP ALL)[0].count ?? 0; \
         LET $alignment_rows = (SELECT count() FROM dbnum_watermark WHERE model_room_generation != NONE GROUP ALL)[0].count ?? 0; \
         DELETE room_relate; DELETE room_panel_relate; DELETE room_panel_anchor; \
         UPDATE dbnum_watermark SET model_room_generation = NONE, model_room_stray_generations = []; \
         UPSERT room_build:main SET room_update_record = NONE, room_updated_at = NONE, resident_reference = NONE, {receipt}; \
         {bump} \
         RETURN {{ room_relate: $room_relate, room_panel_relate: $room_panel_relate, room_panel_anchor: $room_panel_anchor, alignment_rows: $alignment_rows }}; \
         COMMIT TRANSACTION;",
        receipt = reinit::receipt_assignment(running_receipt),
        bump = crate::spatial::member_epoch::render_room_member_epoch_bump(),
    );
    let mut response = {
        let mut attempt = 0usize;
        loop {
            match db.query(&sql).await.and_then(|resp| resp.check()) {
                Ok(resp) => break resp,
                Err(error)
                    if is_retryable_surreal_conflict(&error)
                        && attempt < RETRY_DELAYS_MS.len() =>
                {
                    let delay_ms = RETRY_DELAYS_MS[attempt];
                    attempt += 1;
                    eprintln!(
                        "[房间重建] 清边事务遇可重试写冲突（第 {attempt}/{} 次重试，等待 {delay_ms}ms）: {error}",
                        RETRY_DELAYS_MS.len()
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                Err(error) => return Err(error),
            }
        }
    };
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        anchor_sync::invalidate_synced_generation();
    }
    // 4.x 的 COMMIT 也占一个结果位置，计数来自紧邻它的 RETURN。
    let counted = response.num_statements().saturating_sub(2);
    let counts = response
        .take_serde::<Option<ClearCounts>>(counted)
        .unwrap_or_else(|error| {
            eprintln!("[房间重建] 清理已提交，但清理前的行数取不出来（回执里这几格留空）: {error}");
            None
        })
        .unwrap_or_default();
    Ok(counts)
}

/// 「重新初始化房间模型」的后台本体（Spec 036 plan §1，S0–S10）。
pub async fn run_rooms_rebuild(
    mut ticket: RebuildTicket,
    mut receipt: ReinitRun<'static>,
    increment: Arc<IncrementHost>,
) {
    let refresh_guard = resident::hold_refresh_lock().await;
    ticket.reassert_loading();
    recompute::wait_for_debt_sweep_idle().await;

    let reads = reinit::SourceReads {
        registered: dbnum_state::list_registered()
            .await
            .map(|states| {
                states
                    .iter()
                    .map(|state| (state.dbnum, state.db_type.clone()))
                    .collect::<Vec<_>>()
            })
            .map_err(|error| format!("{error:#}")),
        model_rows: recompute::dbnums_with_model_rows()
            .await
            .map_err(|error| format!("{error:#}")),
        previous_record: resident::read_room_update_record_on(&aios_core::SUL_DB)
            .await
            .map(|record| {
                record
                    .map(|record| record.room_dbnum_sesnos.keys().copied().collect::<Vec<_>>())
                    .unwrap_or_default()
            })
            .map_err(|error| format!("{error:#}")),
    };
    let sources = match reads.settle() {
        Ok(sources) => sources,
        Err(unreadable) => {
            for (route, error) in &unreadable.routes {
                eprintln!(
                    "[房间重建] 重算清单的来源「{}」读不出来，什么都没清就中止（旧房间数据与旧模型原样）: {error}",
                    route.label()
                );
            }
            receipt.note_sources_unreadable(&unreadable);
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    };
    receipt.note_sources_settled(&sources.model_rows);

    match reinit::clear_room_input_cache().await {
        Ok(files) => receipt.note_cache_cleared(files),
        Err(error) => {
            eprintln!(
                "[房间重建] 盘上的房间输入缓存没清完，库没动就中止（旧房间数据与旧模型原样）: {error}"
            );
            receipt.note_cache_clear_failed(&error);
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    }

    let marker = receipt.clear_marker();
    let cleared = match clear_room_rebuild_edges_on(&aios_core::SUL_DB, &marker).await {
        Ok(counts) => counts,
        Err(error) => {
            eprintln!("[房间重建] 库内清理没提交（事务回滚，旧房间数据与旧模型原样）: {error:#}");
            receipt.note_clear_failed(format!("{error:#}"));
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    };
    receipt.note_cleared(cleared);

    dbnum_state::invalidate_mirror();
    ModelMemoryStore::global().clear_stamped_room_generations();
    let invalidated = reinit::invalidate_in_process();
    println!(
        "[房间重建] 清理已提交，进程内作废：分组缓存 {} 代、房间模型 {} 代、面板网格 {} 块、换代段 {} 段、停放链 {} 条",
        invalidated.group_generations,
        invalidated.rooms.models,
        invalidated.rooms.meshes,
        invalidated.rooms.swap_segments,
        invalidated.parked_reverse
    );
    if increment.startup_rooms_pending() {
        increment.begin_startup_rooms();
    }

    resident::mark_loading("source-snapshot");
    receipt.enter(ReinitStage::SourceSnapshot);
    let generate_started = std::time::Instant::now();
    let outcome = match resident::rebuild_resident_model(RoomLoadPolicy::Regenerate).await {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!(
                "[房间重建] 房间模型重新生成失败（库里的房间数据已清，生成按 blocked 拒；修好后再触发一次）: {error:#}"
            );
            let error = reinit::generate_failure(error);
            receipt.note_generate_failed(reinit::generating_stage_now(), format!("{error:#}"));
            resident::record_startup_init(Err(&error)).await;
            increment.fail_startup_rooms("blocked", format!("{error:#}"));
            receipt.finish().await;
            return;
        }
    };
    receipt.note_generated(
        &outcome.model,
        generate_started.elapsed().as_millis() as u64,
    );

    match anchor_sync::sync_room_anchors_reporting(&outcome.model).await {
        Ok(stats) => receipt.note_anchors(stats.rooms, stats.panels),
        Err(error) => {
            eprintln!("[房间重建] 面板锚点（room_panel_anchor）没回填上: {error:#}");
            receipt.note_anchor_failure(format!("{error:#}"));
        }
    }

    let resident_room_dbnums = outcome.model.room_dbnums();
    let dbnums: Vec<u32> = recompute::room_rebuild_targets(
        &outcome.expected_dbnums(),
        &resident_room_dbnums,
        &sources.registered,
        &sources.model_rows,
        &sources.previous_record,
    )
    .into_iter()
    .collect();
    println!(
        "[房间重建] 目标库 {} 个（MDB 声明 {}、常驻含房 {}、注册水位 {}、模型行 {}、上轮记录 {}，五路并集去重后 {}）",
        dbnums.len(),
        outcome.expected_dbnums().len(),
        resident_room_dbnums.len(),
        sources.registered.len(),
        sources.model_rows.len(),
        sources.previous_record.len(),
        dbnums.len()
    );
    let _flight = resident::start_edge_recompute(dbnums.len());
    receipt.begin_recompute(dbnums.len());
    resident::record_startup_init(Ok(&outcome)).await;
    increment.settle_startup_rooms();
    if crate::options::data_face().is_read_through() {
        let _ = increment.open_model_phase();
        let _ = increment.mark_model_ready();
    } else {
        increment.wake();
    }
    drop(refresh_guard);

    let mut all_ok = true;
    for dbnum in &dbnums {
        let library = recompute::recompute_dbnum_room_edges_reporting(
            *dbnum,
            reinit::TRIGGER_ROOMS_REBUILD,
        )
        .await;
        if !library.stamped {
            all_ok = false;
        }
        receipt.note_library(library);
        resident::note_recompute_dbnum_done();
    }
    if all_ok {
        if crate::room::recompute::refresh_room_update_record_with_model(
            &outcome.model,
            &std::collections::BTreeSet::new(),
            None,
        )
        .await
        {
            receipt.note_record(RecordSettle::Written);
            println!("[房间重建] 收尾：{} 个库的整库房间边重算完成", dbnums.len());
        } else {
            receipt.note_record(RecordSettle::WriteFailed);
            eprintln!(
                "[房间重建] 收尾：{} 个库的整库房间边已重算，但更新记录没写进库，room_updated_at 不推进，下次启动继续补检",
                dbnums.len()
            );
        }
    } else {
        receipt.note_record(RecordSettle::NotAttempted);
        eprintln!(
            "[房间重建] 收尾：{} 个库里有未完成项（见上面逐库日志），未全部重算完成，room_updated_at 不推进",
            dbnums.len()
        );
    }
    receipt.finish().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_surreal_conflict_classifier_matches_occ_conflicts() {
        assert!(is_retryable_surreal_conflict_message(
            "Failed to commit transaction due to a read or write conflict. This transaction can be retried"
        ));
        assert!(is_retryable_surreal_conflict_message(
            "There was a problem with the database: Read or Write Conflict"
        ));
        assert!(!is_retryable_surreal_conflict_message("Parse error"));
    }

    #[tokio::test]
    async fn clear_room_rebuild_edges_resets_tables_and_watermarks_atomically() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem db boots");
        db.use_ns("room_rebuild_unit")
            .use_db("clear_edges")
            .await
            .expect("use db");
        crate::runtime_exec::table_parity::init_schema_on(&db)
            .await
            .expect("init schema");
        db.query(
            "CREATE pe:r1; CREATE pe:p1; CREATE pe:m1; \
             RELATE pe:r1->room_relate:⟨1⟩->pe:m1; \
             RELATE pe:r1->room_panel_relate:⟨1⟩->pe:p1; \
             UPSERT dbnum_watermark:7000 SET dbnum = 7000, model_room_generation = 'g1'; \
             UPSERT room_build:main SET room_updated_at = '2026-10-16T10:00:00+08:00', resident_reference = { generation: 'g1' };",
        )
        .await
        .expect("seed query")
        .check()
        .expect("seed check");

        let counts = clear_room_rebuild_edges_on(&db, r#"{"state":"running"}"#)
            .await
            .expect("clear edges succeeds");
        assert_eq!(counts.room_relate, Some(1));
        assert_eq!(counts.room_panel_relate, Some(1));
        assert_eq!(counts.room_panel_anchor, Some(0));
        assert_eq!(counts.alignment_rows, Some(1));
    }
}
