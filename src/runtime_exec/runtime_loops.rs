//! 常驻后台循环与直读靶向刷新：从 `bootstrap` 剥离三条匿名后台 `tokio::spawn`，明确生命周期与所有权。

use std::sync::Arc;
use std::time::{Duration, Instant};

use aios_core::SUL_DB;
use aios_core::options::DbOption;
use aios_e3d_record::db_generation::{TargetedRefresh, record_targeted_refresh};

use crate::e3d_direct::mdb_route_directory::{MdbRouteDirectory, RouteRefresh};
use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
use crate::model_domain::generation_root::refno_from_e3d;
use crate::runtime_exec::db_manager_host::AiosDBManager;

async fn targeted_model_refresh(manager: &Arc<AiosDBManager>, change: &RouteRefresh) {
    log::info!(
        "[route-poll] dbnum={} {} {}: sesno {}→{} generation {}→{} ({})",
        change.dbnum,
        change.db_type,
        change.kind,
        change.from.latest_sesno,
        change.to.latest_sesno,
        change.from.generation,
        change.to.generation,
        change.path.display()
    );
    let mut diagnostic = crate::process_diagnostics::Operation::begin(
        "increment.detected",
        format!(
            "dbnum={} kind={:?} from={:?} to={:?} path={}",
            change.dbnum,
            change.kind,
            change.from,
            change.to,
            change.path.display()
        ),
    );
    let delta_change = change.clone();
    let operation = diagnostic.id();
    match tokio::task::spawn_blocking(move || {
        crate::increment_diagnostics::report(&delta_change, operation)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => diagnostic.stage(
            "increment.delta.failed",
            format!("{error:#}；明细未知，不当成零变化；继续失效/模型处理"),
        ),
        Err(error) => diagnostic.stage(
            "increment.delta.failed",
            format!("任务异常: {error}；继续失效/模型处理"),
        ),
    }
    let mut refresh = TargetedRefresh {
        dbnum: change.dbnum,
        db_type: change.db_type.clone(),
        kind: change.kind,
        from: change.from,
        to: change.to,
        roots_seen: 0,
        roots_regenerated: 0,
        roots_retired: 0,
        receipts_invalidated: 0,
        outcome: "ok".to_string(),
        at_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default(),
    };
    diagnostic.stage(
        "increment.invalidate.begin",
        "refresh source view and cached handles",
    );
    let option = aios_core::get_db_option();
    if let Err(error) = crate::e3d_direct::mdb_read_store::invalidate_cached(
        &option.project_name,
        &option.mdb_name,
        change.dbnum,
    ) {
        refresh.outcome = format!("read_view_refresh_failed: {error:#}");
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }
    if !crate::fast_model::model_source::is_element_db(&change.db_type) {
        refresh.outcome = "catalogue_change_recorded_only".to_string();
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    let model_store = ModelMemoryStore::global();
    let roots: Vec<e3d_io::refno::RefNo> = model_store
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| {
            aios_e3d_record::refno_route::refno_dbnum_of(*root) == Some(change.dbnum)
        })
        .collect();
    refresh.roots_seen = roots.len();
    refresh.receipts_invalidated =
        model_store.invalidate_receipts_of_dbnum(ProjectionScope::Current, change.dbnum);
    log::info!(
        "[route-poll] dbnum={} invalidated {} publication receipt(s) of its own; {} published root(s) to re-check",
        change.dbnum,
        refresh.receipts_invalidated,
        refresh.roots_seen
    );
    if roots.is_empty() {
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    let requested: Vec<aios_core::RefU64> = roots
        .iter()
        .map(|root| refno_from_e3d(*root).refno())
        .collect();
    let path = change.path.clone();
    diagnostic.stage(
        "increment.presence.begin",
        format!(
            "roots={} invalidated={}",
            refresh.roots_seen, refresh.receipts_invalidated
        ),
    );
    let presence = match tokio::task::spawn_blocking(move || {
        aios_e3d_record::db_file_header::snapshot_presence(&path, &requested)
    })
    .await
    {
        Ok(Ok(presence)) => presence,
        Ok(Err(error)) => {
            log::error!(
                "[route-poll] dbnum={} 在新会话索引里核对已发布根失败，根保留、回执已作废，下一次 ensure 按新会话重比：{error:#}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_failed: {error:#}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
        Err(error) => {
            log::error!(
                "[route-poll] dbnum={} 核对任务异常结束：{error}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_task_failed: {error}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
    };
    let (live, retired): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| presence.contains(&refno_from_e3d(*root).refno()));

    diagnostic.stage(
        "increment.presence.done",
        format!("live={} retired={}", live.len(), retired.len()),
    );
    for root in retired {
        let requested = refno_from_e3d(root);
        diagnostic.stage("increment.delete.begin", format!("refno={requested}"));
        match crate::runtime_exec::on_demand_model::OnDemandModelService::new(manager)
            .delete_model_subtree(requested)
            .await
        {
            Ok(()) => {
                model_store.forget_retired_root(ProjectionScope::Current, root);
                refresh.roots_retired += 1;
                diagnostic.stage("increment.delete.done", format!("refno={requested}"));
                log::info!(
                    "[route-poll] dbnum={} retired deleted model root {requested} from the current projection",
                    change.dbnum
                );
            }
            Err(error) => {
                log::error!(
                    "[route-poll] dbnum={} failed to retire deleted model root {requested}: {error:#}",
                    change.dbnum
                );
                refresh.outcome = format!("retire_failed: {error:#}");
                diagnostic.stage(
                    "increment.delete.failed",
                    format!("refno={requested} error={error:#}"),
                );
            }
        }
    }
    if !live.is_empty() {
        let root_names = live
            .iter()
            .map(|root| format!("{}/{}", root.word0, root.word1))
            .collect::<Vec<_>>();
        diagnostic.stage("increment.generate.begin", format!("roots={root_names:?}"));
        match crate::runtime_exec::model_refresh::ModelRefreshPolicy::generate_roots_report(
            manager,
            &root_names,
            None,
        )
        .await
        {
            Ok(report) if report.failures.is_empty() => {
                refresh.roots_regenerated = report.completed.len();
                log::info!(
                    "[route-poll] dbnum={} republished {} model root(s) at sesno {}",
                    change.dbnum,
                    report.completed.len(),
                    change.to.latest_sesno
                );
            }
            Ok(report) => {
                refresh.roots_regenerated = report.completed.len();
                refresh.outcome = format!("{} root(s) pending retry", report.failures.len());
                log::error!(
                    "[route-poll] dbnum={} refresh left {} model root(s) pending retry",
                    change.dbnum,
                    report.failures.len()
                );
            }
            Err(error) => {
                refresh.outcome = format!("regenerate_failed: {error:#}");
                log::error!(
                    "[route-poll] dbnum={} model refresh failed; roots remain unpublished: {error:#}",
                    change.dbnum
                );
            }
        }
    }
    diagnostic.finish(&refresh.outcome);
    record_targeted_refresh(refresh);
}

/// 启动摄入路径的文件变更看门狗循环。
pub fn spawn_ingest_watcher_loop(mgr: Arc<AiosDBManager>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(error) = crate::runtime_exec::increment_manager::IncrementWatcher::new(&mgr)
            .async_watch()
            .await
        {
            log::error!("async_watch 退出，增量看门狗已停止: {error:?}");
            eprintln!("async_watch 退出，增量看门狗已停止: {error:?}");
        }
    })
}

/// 启动直读路径的 2 秒库头轮询与靶向刷新循环。
pub fn spawn_read_through_route_poller(
    manager: Arc<AiosDBManager>,
    directory: Arc<MdbRouteDirectory>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        crate::process_diagnostics::event(
            0,
            "increment.watch",
            "每 2 秒检测库文件/session；无变化每 30 秒输出心跳；变化立即处理",
        );
        let mut round = 0u64;
        loop {
            interval.tick().await;
            round = round.wrapping_add(1);
            let poll_started = Instant::now();
            let polled = {
                let directory = directory.clone();
                tokio::task::spawn_blocking(move || directory.poll_generations()).await
            };
            let changes = match polled {
                Ok(changes) => changes,
                Err(error) => {
                    crate::process_diagnostics::event(
                        0,
                        "increment.poll.failed",
                        &format!("round={round} error={error}；下一轮重试"),
                    );
                    log::error!("[route-poll] 轮询任务异常结束，下一拍重试：{error}");
                    continue;
                }
            };
            if round % 15 == 1 || !changes.is_empty() {
                crate::process_diagnostics::event(
                    0,
                    "increment.poll",
                    &format!(
                        "round={round} changed_dbnums={:?} elapsed_ms={}；仅检查文件/session，不遍历元素",
                        changes
                            .iter()
                            .map(|change| change.dbnum)
                            .collect::<Vec<_>>(),
                        poll_started.elapsed().as_millis()
                    ),
                );
            }
            for change in changes {
                targeted_model_refresh(&manager, &change).await;
            }
        }
    })
}

/// 启动直读镜像写入通道的后台连接与假脱机重放循环。
pub fn spawn_read_through_mirror_spool_replayer(db_option: DbOption) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if !crate::options::store_mode().is_durable() {
            return;
        }
        loop {
            match crate::bootstrap::ensure_store_connected(&db_option).await {
                Ok(()) => {
                    if let Err(error) =
                        crate::store_ops::embedded_surql::define_embedded_functions().await
                    {
                        log::error!("mirror schema installation failed: {error:#}");
                    }
                    match crate::e3d_direct::mirror_spool::MirrorSpool::for_process(
                        &db_option.surreal_ns,
                        &db_option.project_name,
                        &db_option.mdb_name,
                    ) {
                        Ok(spool) => loop {
                            match spool.replay(&SUL_DB).await {
                                Ok(count) if count > 0 => {
                                    log::info!("mirror ready; replayed {count} durable job(s)")
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    log::error!("mirror spool replay degraded: {error:#}")
                                }
                            }
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        },
                        Err(error) => log::error!("mirror spool open failed: {error:#}"),
                    }
                    break;
                }
                Err(error) => {
                    log::warn!("mirror connecting/degraded; core remains ready: {error:#}");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn runtime_loops_owns_all_three_background_loop_spawners() {
        let source = include_str!("runtime_loops.rs");
        for name in [
            "pub fn spawn_ingest_watcher_loop(",
            "pub fn spawn_read_through_route_poller(",
            "pub fn spawn_read_through_mirror_spool_replayer(",
        ] {
            assert!(source.contains(name), "missing loop spawner `{name}`");
        }
    }
}
