use aios_database::store_ops::dbnum_state::{self, FileAnomaly};
use aios_database::runtime_exec::db_manager_host::AiosDBManager;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    aios_probes::run_with_store(run())
}

async fn run() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let project = args
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("usage: manual_scan_probe <project> [sessions]"))?;

    aios_database::attach_store_connected().await?;
    let mut option = aios_core::get_db_option().clone();
    option.project_name = project.clone();
    if args.get(1).is_some_and(|value| value == "sessions") {
        let project_dir =
            aios_database::e3d_direct::project_paths::resolve_project_root(&option, &project)
                .ok_or_else(|| anyhow::anyhow!("project path missing: {project}"))?;
        for state in dbnum_state::list_registered()
            .await?
            .into_iter()
            .filter(|state| state.db_type == "DESI")
        {
            // 文件最新会话之前最近的一次保存（old `get_nearest_less_sesno` 的替身）。
            let _ = &project_dir;
            let previous = aios_e3d_record::db_file_header::session_chain(
                PathBuf::from(&state.file_path),
            )
            .ok()
            .and_then(|chain| {
                chain
                    .iter()
                    .filter_map(|stamp| i32::try_from(stamp.sesno).ok())
                    .filter(|sesno| *sesno < state.file_latest_sesno)
                    .max()
            });
            println!(
                "SESSION|{}|{}|{}|{:?}|{}",
                state.dbnum, state.file_name, state.file_latest_sesno, previous, state.file_size,
            );
        }
        return Ok(());
    }

    anyhow::ensure!(args.len() == 1, "usage: manual_scan_probe <project> [sessions]");
    option.manual_db_nums = None;
    option.included_db_files = None;
    let manager = AiosDBManager::init(&option).await?;

    let preview = aios_database::runtime_exec::manual_update::ManualUpdateService::new(&manager)
        .preview_manual_update(&project, None)
        .await?;
    for db in preview.dbnums {
        println!(
            "PROBE|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            db.dbnum,
            db.db_type,
            db.applied_sesno,
            db.file_latest_sesno,
            db.sessions.len(),
            db.net_added,
            db.net_modified,
            db.net_deleted,
            db.initialization_required,
            db.blocked,
            db.not_in_project,
            match &db.anomaly {
                None => "-",
                Some(FileAnomaly::Rollback { .. }) => "rollback",
                Some(FileAnomaly::PathMigrated { .. }) => "path_migrated",
                Some(FileAnomaly::TypeChanged { .. }) => "type_changed",
                Some(FileAnomaly::Duplicate { .. }) => "duplicate",
                Some(FileAnomaly::Missing { .. }) => "missing",
                Some(FileAnomaly::ForeignProject { .. }) => "foreign_project",
                Some(FileAnomaly::NameChanged { .. }) => "name_changed",
            },
        );
    }
    for warning in preview.warnings {
        println!("PROBE-WARN|{warning}");
    }
    Ok(())
}
