use super::*;
use super::super::*;


/// GitHub #167 行为测试 (d)：确认快道登记行身份护栏的 `stored.is_file()` 不再裸露在
/// async 路径中，并且运行时确实经 `remote_io_permits()` 远端 I/O 闸调度执行。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn fast_path_stored_is_file_runs_through_remote_io_gate() {
    struct WatchScopeClearGuard;
    impl Drop for WatchScopeClearGuard {
        fn drop(&mut self) {
            watch_scope::clear_for_tests();
        }
    }

    // 静态护栏：sweep_changed_files / sweep_changed_files_on 不得裸调 `stored.is_file()`。
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let fast_path = src
        .split_once(concat!("async fn ", "sweep_changed_files("))
        .expect("sweep_changed_files 未找到")
        .1
        .split_once(concat!("async fn ", "reinit_batch("))
        .expect("sweep_changed_files_on 之后应当是 reinit_batch")
        .0;
    assert!(
        !fast_path.contains("stored.is_file()"),
        "快道 async 路径不得直接裸调 stored.is_file(): {fast_path}"
    );
    assert!(
        fast_path.contains("remote_io(move || stored_probe.is_file()).await"),
        "快道身份护栏必须经 remote_io 远端 I/O 闸探测 stored 文件: {fast_path}"
    );

    // 行为验证：占满 remote_io_permits 信号量后，快道遇到 stored_differs==true 必须挂在闸前；
    // 归还许可后才在阻塞池完成探测并返回 Escalate（旧文件仍在盘上）。
    let _lease = watch_scope::test_guard();
    let _clear = WatchScopeClearGuard;
    watch_scope::set_dbnums_for_tests(vec![7831], watch_scope::Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("fast_path_remote_io_gate_stored_is_file")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let stored_old = write_synthetic_sweep_db(&ams_dir, "ams7831_0001", 7831, "DESI", 10, 256);
    let event_new = write_synthetic_sweep_db(&ams_dir, "ams7831_0002", 7831, "DESI", 11, 256);
    let old_size = std::fs::metadata(&stored_old).unwrap().len();
    let new_size = std::fs::metadata(&event_new).unwrap().len();

    db.query(format!(
        "CREATE dbnum_watermark:7831 SET dbnum = 7831, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7831_0001', file_path = '{}', file_size = {old_size}, \
         file_latest_sesno = 10, applied_sesno = 10, initialized = true, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&stored_old.display().to_string()),
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    crate::data_interface::project_paths::record_watch_dir_owners(
        &crate::data_interface::project_paths::WatchDirPlan {
            projects: vec![crate::data_interface::project_paths::ProjectWatchDirs {
                project: "AvevaMarineSample".into(),
                root: Some(tmp.path().join("AvevaMarineSample")),
                db_dirs: vec![ams_dir.clone()],
                problem: None,
            }],
        },
    );

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7831]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    let fetched = vec![super::super::FetchedChangedFile {
        path: event_new.clone(),
        file_size: new_size,
        modified_ms: None,
        info: super::super::try_parse_db_basic_info(&event_new),
        sesno: Some(Ok(11)),
    }];

    let permits = super::super::remote_io_permits();
    let capacity = std::env::var("AIOS_REMOTE_IO_PERMITS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(16)
        .max(1);
    let held = permits
        .acquire_many_owned(capacity as u32)
        .await
        .expect("acquire all remote_io permits");

    let fut = mgr.sweep_changed_files_on(
        &db,
        &scope,
        &verdicts,
        "test-167-remote-io-gate",
        1,
        fetched,
    );
    tokio::pin!(fut);

    let blocked = tokio::time::timeout(std::time::Duration::from_millis(40), &mut fut).await;
    assert!(
        blocked.is_err(),
        "占满 remote_io 闸时，stored.is_file() 探测必须等待许可而非在 async 线程直接执行"
    );

    drop(held);
    let verdict = fut.await.unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)),
        "释放 remote_io 许可后，旧登记文件仍在盘上应升格为整面重扫"
    );
}


#[test]
fn prefetch_changed_file_reuses_stamp_cached_basic_info_without_reopening_unchanged_files() {
    use std::cell::Cell;

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let path = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 3, 64);

    let parse_calls = Cell::new(0usize);
    let first = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("first fetch");
    assert_eq!(parse_calls.get(), 1);
    assert_eq!(first.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)), Some(("PADD", 7322)));

    // Second fetch with unchanged (size, modified): must hit stamp cache (0 header opens).
    let second = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("second fetch");
    assert_eq!(parse_calls.get(), 1, "warm cache hit must not re-open file");
    assert_eq!(second.info, first.info);

    // Replacing/growing the file invalidates the stamp cache and re-parses the header.
    let _updated = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 4, 256);
    let third = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("third fetch after size change");
    assert_eq!(parse_calls.get(), 2, "changed stamp must re-parse header");
    assert_eq!(third.info.as_ref().map(|i| i.db_no), Some(7322));

    // Cache reset on share remount forces fresh read.
    super::super::clear_candidate_basic_info_cache();
    let _fourth = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("fourth fetch after cache clear");
    assert_eq!(parse_calls.get(), 3);

    // Truncating to len == 0 must bypass AND purge stale cache entries.
    std::fs::write(&path, b"").expect("truncate to 0 bytes");
    let zeroed = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("zero-length file still yields FetchedChangedFile");
    assert_eq!(parse_calls.get(), 4);
    assert!(zeroed.info.is_none());
    assert!(!super::super::CANDIDATE_BASIC_INFO_CACHE.contains_key(
        &crate::data_interface::project_paths::path_key(&path)
    ));
}


#[tokio::test]
async fn resolve_changed_file_and_dir_sweep_never_skip_disk_open_for_in_scope_or_reconcile() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 10, 64);

    // Seed cache with stale info under the current (size, modified) stamp.
    let meta = std::fs::metadata(&desi_path).unwrap();
    let stale = super::super::DbBasicInfo {
        db_type: "PADD".into(),
        ses_pgno: 1,
        db_no: 9999,
    };
    super::super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));

    // Authoritative full-sweep fact collection must ignore the stale cache and parse DESI:7998 from disk.
    let facts = super::super::collect_dir_sweep_facts(std::slice::from_ref(&ams_dir), "test")
        .await
        .expect("目录枚举应当成功");
    assert_eq!(facts.len(), 1);
    assert_eq!(
        facts[0].candidates[0]
            .info
            .as_ref()
            .map(|i| (i.db_type.as_str(), i.db_no)),
        Some(("DESI", 7998))
    );

    // Fast-path in-scope refresh must ALSO open via ReadOnlyEngine/read_basic_and_latest_sesno
    // (ignoring stale cache even if SMB fs::metadata cached old stamp for 10s).
    super::super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));
    let refreshed = super::super::resolve_changed_file_header_and_sesno_with(
        &desi_path,
        meta.len(),
        crate::data_interface::cata_closure::metadata_modified_ms(&meta),
        |p| super::super::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
        super::super::try_parse_db_basic_info,
    );
    assert_eq!(
        refreshed.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)),
        Some(("DESI", 7998))
    );
    assert_eq!(refreshed.sesno.ok(), Some(10));

    // If the open fails AND the file is now unreadable (e.g. truncated while SMB fs::metadata
    // is stale), `info` becomes `None` and the stale cache entry is evicted.
    std::fs::write(&desi_path, b"corrupt").unwrap();
    let truncated = super::super::resolve_changed_file_header_and_sesno_with(
        &desi_path,
        meta.len(),
        crate::data_interface::cata_closure::metadata_modified_ms(&meta),
        |p| super::super::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
        super::super::try_parse_db_basic_info,
    );
    assert!(truncated.info.is_none());
    assert!(truncated.sesno.is_err());
    assert!(!super::super::CANDIDATE_BASIC_INFO_CACHE.contains_key(
        &crate::data_interface::project_paths::path_key(&desi_path)
    ));
}


#[test]
fn sys_meta_escalation_detail_names_transient_sesno_err_and_watermark_diffs() {
    use crate::data_interface::dbnum_state::DbnumState;

    let path = PathBuf::from(r"\\192.168.1.5\e3dproj\AvevaMarineSample\ams000\amscom");
    let state = DbnumState {
        dbnum: 8190,
        owner_project: "AvevaMarineSample".into(),
        db_type: "COMM".into(),
        file_path: path.display().to_string(),
        file_size: 3821568,
        file_latest_sesno: 1,
        applied_sesno: 1,
        initialized: true,
        ..Default::default()
    };

    let err_detail = super::super::sys_meta_escalation_detail(
        Some(&state),
        "AvevaMarineSample",
        &path,
        "COMM",
        3821568,
        Some(&Err("sharing violation".into())),
    );
    assert!(err_detail.contains("sesno_err=sharing violation"), "{err_detail}");

    let sesno_detail = super::super::sys_meta_escalation_detail(
        Some(&state),
        "AvevaMarineSample",
        &path,
        "COMM",
        3821568,
        Some(&Ok(2)),
    );
    assert!(sesno_detail.contains("sesno=applied:1/observed:1->file:2"), "{sesno_detail}");

    let missing_detail = super::super::sys_meta_escalation_detail(
        None,
        "AvevaMarineSample",
        &path,
        "COMM",
        3821568,
        Some(&Ok(1)),
    );
    assert_eq!(missing_detail, "watermark=missing");
}


#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn sweep_changed_files_on_updates_growing_comm_file_size_without_escalating() {
    use crate::data_interface::dbnum_state::DbnumState;

    struct WatchScopeClearGuard;
    impl Drop for WatchScopeClearGuard {
        fn drop(&mut self) {
            watch_scope::clear_for_tests();
        }
    }

    let _lease = watch_scope::test_guard();
    let _clear = WatchScopeClearGuard;
    watch_scope::set_dbnums_for_tests(vec![7998], watch_scope::Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("comm_append_no_escalate")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();

    let comm_initial = write_synthetic_sweep_db(&ams_dir, "amscom", 8190, "COMM", 1, 0);
    let initial_size = std::fs::metadata(&comm_initial).unwrap().len();
    let comm_grown = write_synthetic_sweep_db(&ams_dir, "amscom", 8190, "COMM", 1, 61440);
    let grown_size = std::fs::metadata(&comm_grown).unwrap().len();
    assert!(grown_size > initial_size);

    db.query(format!(
        "CREATE dbnum_watermark:8190 SET dbnum = 8190, owner_project = 'AvevaMarineSample', \
         db_type = 'COMM', file_name = 'amscom', file_path = '{}', file_size = {initial_size}, \
         file_latest_sesno = 1, applied_sesno = 1, initialized = true, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&comm_grown.display().to_string()),
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    crate::data_interface::project_paths::record_watch_dir_owners(
        &crate::data_interface::project_paths::WatchDirPlan {
            projects: vec![crate::data_interface::project_paths::ProjectWatchDirs {
                project: "AvevaMarineSample".into(),
                root: Some(tmp.path().join("AvevaMarineSample")),
                db_dirs: vec![ams_dir.clone()],
                problem: None,
            }],
        },
    );

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7998]);
    let verdicts = super::super::CachedExtractVerdicts::default();

    // SYST size growth must STILL return false from runtime-sys-append predicate.
    let syst_state = DbnumState {
        dbnum: 8191,
        owner_project: "AvevaMarineSample".into(),
        db_type: "SYST".into(),
        file_path: ams_dir.join("amssys").display().to_string(),
        file_size: 4096,
        file_latest_sesno: 169,
        applied_sesno: 169,
        ..Default::default()
    };
    assert!(!super::super::is_runtime_sys_append_without_sesno_change(
        &syst_state,
        "AvevaMarineSample",
        &ams_dir.join("amssys"),
        "SYST",
        8192,
        169,
    ));

    // Growing COMM with unchanged sesno=1 must NOT escalate and must update file_size in watermark.
    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-comm-append",
            1,
            vec![super::super::FetchedChangedFile {
                path: comm_grown.clone(),
                file_size: grown_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&comm_grown),
                sesno: Some(Ok(1)),
            }]
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Done),
        "appending runtime pages to amscom without sesno change must not escalate"
    );
    let state_after = DbnumState::read_on(&db, 8190).await.unwrap().unwrap();
    assert_eq!(state_after.file_size, grown_size);
    assert_eq!(state_after.applied_sesno, 1);

    // Shrinking COMM (e.g. file replaced/truncated) must STILL escalate.
    let verdict_shrink = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-comm-shrink",
            1,
            vec![super::super::FetchedChangedFile {
                path: comm_grown.clone(),
                file_size: initial_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&comm_grown),
                sesno: Some(Ok(1)),
            }]
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict_shrink, super::super::DirtySweepVerdict::Escalate(_)),
        "shrinking COMM file must still escalate"
    );

    // Advancing COMM sesno (1 -> 2) must STILL escalate.
    let verdict_sesno = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-comm-sesno-adv",
            1,
            vec![super::super::FetchedChangedFile {
                path: comm_grown.clone(),
                file_size: grown_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&comm_grown),
                sesno: Some(Ok(2)),
            }]
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict_sesno, super::super::DirtySweepVerdict::Escalate(_)),
        "COMM sesno advance must still escalate"
    );
}


/// 库文件白名单。正反例全部取自 `D:/AVEVA/Projects/E3D3.1` 下真实躺着的文件
/// ——副本的头部与正本一字不差，只能靠名字分辨；认错的代价是 dbnum 1112 拿到
/// 五个候选、整个库被判「同号重复」而阻断。
#[test]
fn only_aveva_named_files_count_as_databases() {
    for name in [
        "ams1112_0001",
        "acp250705_0001", // 六位库号
        "TES1000_0001",   // TEST 项目整套是大写
        "ams3001",        // 无序号的老形态，登记表里是个正经 DESI
        "zdj7209",
        "TES001",
        "amssys", // SYST 库 8191：MDB / CURD 就存在它里面
        "amscom",
        "amsmis",
        "jeuglb", // Global Project 的全局管理库；dbnum 以文件头为准
        "TESsys",
        "TESglb",
    ] {
        assert!(is_pdms_db_file_name(name), "{name} 应当算库文件");
    }

    for name in [
        "ams1112_0001 copy",                             // 人手复制，带空格
        "ams1112_0001 copy 3",                           //
        "ams1112_0001_old",                              // 后缀不是四位数字
        "ams1112_0001-new",                              // 旧规则唯一挡得住的那种
        "ams1112_0001.zip",                              // 带扩展名
        "ams7997_0001.codex-before-d03-delete-20260727", // 日期后缀备份
        "amscom.codex-before-d03-relaunch-20260727",
        "TES1001_0001 - 副本",
        "ams000.7z",
        "DBOutput.txt",
        "_0001",       // 没有前缀
        "ab12_0001",   // 前缀不足三位字母
        "ams1112_001", // 序号不足四位
        "ams",         // 只有前缀
        "amssys2",     // sys/com/mis/glb 后面不许再挂东西
        "jeuglb2",
    ] {
        assert!(!is_pdms_db_file_name(name), "{name} 不该算库文件");
    }
}


#[tokio::test]
#[ignore = "manual live: copies one configured E3D header into a throwaway duplicate directory"]
async fn live_watch_directory_blocks_duplicate_dbnum_files() {
    let mut manager = AiosDBManager::init_form_config()
        .await
        .expect("init manager");
    let source = manager
        .watcher
        .watch_dirs
        .iter()
        .flat_map(|dir| {
            WalkDir::new(dir)
                .max_depth(1)
                .into_iter()
                .filter_map(Result::ok)
        })
        .find_map(|entry| {
            // 判重不过范围门，所以随便一个能读出头的候选文件都能当夹具源。
            let path = entry.file_type().is_file().then(|| entry.into_path())?;
            is_candidate_db_file(&path).then_some(())?;
            Some((path.clone(), try_parse_db_basic_info(&path)?))
        })
        .expect("configured watch dirs contain an E3D database");
    let mut source_file = fs::File::open(&source.0).expect("open source E3D header");
    let mut header = [0u8; 60];
    source_file
        .read_exact(&mut header)
        .expect("read source E3D header");
    let fixture =
        std::env::temp_dir().join(format!("aios-duplicate-dbnum-{}", std::process::id()));
    fs::create_dir_all(&fixture).expect("create duplicate directory");
    // 副本必须取合 AVEVA 形态的名字：候选门先过 `is_pdms_db_file_name` 白名单，
    // 叫 first/second 根本进不了判重（本用例曾因此腐化——写于白名单落地之前，
    // 判重集合恒为空。dbnum 来自文件头，两个不同序号映射到同一个库号）。
    fs::write(fixture.join("ams9990_0001"), header).expect("write first header");
    fs::write(fixture.join("ams9990_0002"), header).expect("write second header");
    manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));

    // 判重键是 (归属项目, dbnum)；夹具目录不在任何监控目录的归属登记里，
    // `owning_project` 按约定退回配置里的主项目名。
    assert_eq!(
        manager.duplicate_dbnums_across_watch_dirs(),
        HashSet::from([(manager.db_option.project_name.clone(), source.1.db_no)])
    );

    fs::remove_dir_all(&fixture).expect("remove duplicate directory");
}


#[tokio::test]
#[ignore = "manual live: copies one configured E3D header into a throwaway extract-tree directory"]
async fn live_watch_directory_collapses_master_and_extract() {
    let mut manager = AiosDBManager::init_form_config()
        .await
        .expect("init manager");
    let source = manager
        .watcher
        .watch_dirs
        .iter()
        .flat_map(|dir| {
            WalkDir::new(dir)
                .max_depth(1)
                .into_iter()
                .filter_map(Result::ok)
        })
        .find_map(|entry| {
            let path = entry.file_type().is_file().then(|| entry.into_path())?;
            is_candidate_db_file(&path).then_some(())?;
            Some((path.clone(), try_parse_db_basic_info(&path)?))
        })
        .expect("configured watch dirs contain an E3D database");
    let mut source_file = fs::File::open(&source.0).expect("open source E3D header");
    let mut header = [0u8; 60];
    source_file
        .read_exact(&mut header)
        .expect("read source E3D header");
    let fixture = std::env::temp_dir().join(format!(
        "aios-extract-tree-{}-{}",
        std::process::id(),
        source.1.db_no
    ));
    fs::create_dir_all(&fixture).expect("create extract-tree directory");
    let master_name = format!("ams{}", source.1.db_no);
    let leaf_name = format!("ams{}_0001", source.1.db_no);
    fs::write(fixture.join(&master_name), header).expect("write master header");
    fs::write(fixture.join(&leaf_name), header).expect("write leaf header");
    manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));

    assert!(
        manager.duplicate_dbnums_across_watch_dirs().is_empty(),
        "master + unique extract must not Duplicate-block"
    );
    let collapsed = crate::data_interface::extract_family::collapse_extract_families([
        (
            manager.db_option.project_name.clone(),
            source.1.db_no,
            fixture.join(&master_name),
        ),
        (
            manager.db_option.project_name.clone(),
            source.1.db_no,
            fixture.join(&leaf_name),
        ),
    ]);
    assert_eq!(collapsed.selected.len(), 1);
    assert_eq!(
        collapsed.selected[0]
            .leaf_path
            .file_name()
            .and_then(|n| n.to_str()),
        Some(leaf_name.as_str())
    );

    fs::remove_dir_all(&fixture).expect("remove extract-tree directory");
}


/// ADR-023 live：真正从启动重扫入口检出“水位已追平、pe 零行”的幽灵水位。
/// testbed 显式 `startup_autorun=false`，所以先断言首次导入窗口以 held 形态出现；再用
/// 同 dbnum 的人工触发放行并消费，证明启动发现与 worker 基线闭环接得上。
#[tokio::test]
#[ignore = "manual live: wipes and rebuilds AIOS_MANUAL_UPDATE_DBNUM (default 7998)"]
async fn live_startup_sweep_repairs_a_caught_up_ghost_watermark() {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::dbnum_has_any_pe_row;
    use crate::data_interface::task_registry::{TaskRegistry, TaskState};

    crate::test_support::init_test_db()
        .await
        .expect("connect surreal");
    // 本用例的前提是「启动自动执行关闭」——那样首次导入窗口才会以 held 形态出现。
    // 前提不满足就跳过，而不是把断言改成迁就当前配置：`queued` 与 `held` 是两种
    // 不同的启动行为，改断言等于让这条测试不再测它要测的东西。
    //
    // 要跑它：`AIOS_STARTUP_AUTORUN=off cargo test ... -- --ignored`（`DbOption.toml`
    // 里 `startup_autorun = true`，环境变量能双向压过配置）。
    if crate::options::startup_autorun() {
        eprintln!(
            "skip live_startup_sweep_repairs_a_caught_up_ghost_watermark: \
             startup_autorun 当前为开，本用例要的是关（AIOS_STARTUP_AUTORUN=off）"
        );
        return;
    }
    let project = crate::test_support::manual_update_project().await;
    let dbnum = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
        .map(|value| value.parse::<u32>().expect("dbnum must be u32"))
        .unwrap_or(7998);
    let mgr = Arc::new(
        AiosDBManager::init_form_config()
            .await
            .expect("init manager"),
    );
    if DbnumState::applied_sesno(dbnum)
        .await
        .expect("read applied")
        == 0
    {
        mgr.initialize_project_dbnum_baseline(&project, dbnum)
            .await
            .expect("establish baseline");
    }
    let file_latest = DbnumState::read(dbnum)
        .await
        .expect("read state")
        .expect("registered state")
        .file_latest_sesno;
    SUL_DB
        .query(format!(
            "DELETE pe WHERE dbnum = {dbnum}; \
             UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {file_latest}, \
             sesno = {file_latest}, confirmed_empty_baseline_sesno = NONE;"
        ))
        .await
        .expect("seed caught-up ghost")
        .check()
        .expect("valid fixture");

    mgr.sweep_watch_dirs("live-startup-ghost")
        .await
        .expect("startup sweep");
    let row = BatchScheduler::global()
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
        .expect("startup sweep must enqueue target");
    assert_eq!(row.intent, "apply_window");
    assert_eq!(row.state, "held", "testbed 明确关闭启动自动执行");

    let receipt = mgr
        .enqueue_manual_update(&project, None, Some(&[dbnum]))
        .await;
    assert!(receipt.blocked.is_empty(), "放行不得转成阻断");
    let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
    assert!(ran >= 1, "启动发现的重建批次必须被消费");
    let task = TaskRegistry::global()
        .get(&row.task_id)
        .expect("task exists");
    assert_eq!(
        task.state,
        TaskState::Succeeded,
        "task result: {:?}",
        task.result
    );
    assert_eq!(
        DbnumState::applied_sesno(dbnum)
            .await
            .expect("read applied"),
        file_latest
    );
    assert!(dbnum_has_any_pe_row(dbnum).await.expect("probe backing"));
}


/// 全新库（范围内、从未解析：无水位行、无统计行、无 pe 行）的启动重扫路由随
/// `auto_initialize_new_dbnums` 二分，本用例两拍各钉一半：**显式关掉**——重扫
/// 发现它但不入队，留给 plant-ui 手动初始化（`/update/execute` 那条路不看这个
/// 开关）；**缺省或显式开启**——自动发现并走全量基线（`needs_initial_load` →
/// `initialize_dbnum_baseline`），全程不需要人工放行（ADR-023 §4 的生产缺省，
/// 2026-09-10 翻回缺省）。两拍都用 `AutoInitializeNewDbnumsOverride` 钉死，
/// 不靠缺省值——缺省翻面时这条用例不该跟着变。
///
/// 与上一条幽灵水位用例的分界：那条留着登记行（水位在撒谎，属**已初始化库的
/// 维护**，不受开关门控），这条**连登记行都没有**（`delete_dbnum_fast` 按
/// DropRow 把 pe / 派生 / 统计 / 水位行全删），对应「新库文件第一次进入监控
/// 目录」。testbed 配置 `startup_autorun=false`，
/// 这里显式上弦模拟生产缺省，因此断言重扫行是 queued 而不是 held。
///
/// watcher 换成只含目标库副本的一次性目录（与上面判重/抽取树用例同一手法）：
/// 全目录重扫会把沙箱里其它未解析库一并入队，多相位清单要靠生产 worker 的
/// 「相位切换后重扫」循环才能走完（ADR-025），`drain_queue_until_empty` 单独
/// 消化不了，本用例要钉的又只是这一个库的路由。基线解析按 `included_db_files`
/// 文件名在项目目录里定位，与发现路径无关，副本与正本同字节，解析结果一致。
/// 结尾用正本路径补一次扫描裁决，`PathMigrated` 自动迁移把登记路径还原。
#[tokio::test]
#[ignore = "manual live: wipes and rebuilds AIOS_MANUAL_UPDATE_DBNUM (default 7998) from scratch"]
async fn live_startup_sweep_baselines_a_never_parsed_db() {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::dbnum_has_any_pe_row;
    use crate::data_interface::task_registry::{TaskRegistry, TaskState};

    crate::test_support::init_test_db()
        .await
        .expect("connect surreal");
    let project = crate::test_support::manual_update_project().await;
    let dbnum = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
        .map(|value| value.parse::<u32>().expect("dbnum must be u32"))
        .unwrap_or(7998);
    let mut manager = AiosDBManager::init_form_config()
        .await
        .expect("init manager");

    // 目标正本与 file_latest 都从文件本体取：「从未解析」的库没有任何登记行
    // 可读，这正是本用例要模拟的前提。
    let real_path = manager
        .watch_dirs()
        .into_iter()
        .flat_map(|dir| {
            WalkDir::new(dir)
                .max_depth(INGEST_MAX_DEPTH)
                .into_iter()
                .filter_map(Result::ok)
        })
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| is_candidate_db_file(path))
        .find(|path| try_parse_db_basic_info(path).is_some_and(|info| info.db_no == dbnum))
        .expect("watch dirs contain the target dbnum file");
    let db_type = try_parse_db_basic_info(&real_path)
        .expect("read target header")
        .db_type;
    let file_name = real_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("target file name")
        .to_string();
    let file_latest =
        db_file_header::latest_sesno(&real_path).expect("read file latest sesno") as i32;
    assert!(file_latest > 0, "fixture db must contain sessions");

    let fixture =
        std::env::temp_dir().join(format!("aios-never-parsed-{}", std::process::id()));
    fs::create_dir_all(&fixture).expect("create fixture directory");
    fs::copy(&real_path, fixture.join(&file_name)).expect("copy target db file");
    manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
    let mgr = Arc::new(manager);

    crate::data_interface::fast_delete::delete_dbnum_fast(dbnum)
        .await
        .expect("wipe dbnum to a never-parsed state");
    assert!(
        DbnumState::read(dbnum).await.expect("read state").is_none(),
        "夹具必须回到「从未登记」：无水位行、无统计行"
    );

    // 模拟生产缺省 startup_autorun=true：重扫排出来的行不挂起，worker 直接消费。
    BatchScheduler::global().arm_auto_work();

    // 第一拍：auto_initialize_new_dbnums=false 时从未解析的库重扫**不入队**，
    // 等前端手动初始化。覆盖摁成 false 而不是依赖 testbed 配置，测试才不随
    // 现场 DbOption 漂移——缺省 2026-09-10 已翻成 true，这一拍靠的就是这个覆盖。
    {
        let _default_off = crate::options::AutoInitializeNewDbnumsOverride::set(false);
        mgr.sweep_watch_dirs("live-startup-never-parsed-default")
            .await
            .expect("default startup sweep");
        assert!(
            !BatchScheduler::global()
                .snapshot()
                .iter()
                .any(|row| row.dbnum == dbnum),
            "缺省不自动初始化新库：从未解析的 dbnum 必须留给前端手动初始化"
        );
    }

    // 第二拍：开关打开（serve --auto-initialize-new-dbnums 的形状）——重扫自动
    // 发现并走全量基线。
    let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
    mgr.sweep_watch_dirs("live-startup-never-parsed")
        .await
        .expect("startup sweep");
    let row = BatchScheduler::global()
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
        .expect("startup sweep must enqueue the never-parsed dbnum");
    assert_eq!(row.intent, "apply_window");
    assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
    assert_eq!(row.end_sesno, file_latest);
    assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

    let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
    assert!(ran >= 1, "从未解析的库必须被自动消费");
    let task = TaskRegistry::global()
        .get(&row.task_id)
        .expect("task exists");
    assert_eq!(
        task.state,
        TaskState::Succeeded,
        "task result: {:?}",
        task.result
    );
    let result_text = serde_json::to_string(&task.result).expect("serialize result");
    assert!(
        result_text.contains("首次按需初始化完成"),
        "必须走基线分支而不是增量窗口: {result_text}"
    );
    assert_eq!(
        DbnumState::applied_sesno(dbnum)
            .await
            .expect("read applied"),
        file_latest
    );
    assert!(dbnum_has_any_pe_row(dbnum).await.expect("probe backing"));

    // 还原登记路径：对正本补一次扫描裁决，PathMigrated 属良性搬家、自动迁移。
    // 不还原的话，登记行会指着即将删除的临时目录，下一轮全目录扫描判 Missing。
    let restore = mgr
        .scan_and_check_file(
            &project,
            &real_path,
            &file_name,
            &db_type,
            dbnum,
            file_latest,
        )
        .await;
    assert_eq!(restore.gate, ScanGate::Proceed, "正本回归不得阻断");
    assert_eq!(
        DbnumState::read(dbnum)
            .await
            .expect("read state")
            .expect("registered state")
            .file_path,
        real_path.display().to_string(),
        "登记路径必须还原到正本"
    );
    fs::remove_dir_all(&fixture).expect("remove fixture directory");
}


/// 存量库与新库在**同一轮启动重扫**里各走各的路由。
///
/// 场景就是现场那句「8000 早就解析过了，现在监控目录里多出来一个库」：存量
/// 库水位追平文件且 pe 有数据支撑，新库一行登记都没有。要的结果是——存量库
/// 一行都不排（`discover_batch` 的水位早退），新库走「发现从未解析过的文件」
/// → worker `needs_initial_load` → `initialize_dbnum_baseline`，而不是拿
/// `applied + 1` 去接一个根本不存在的增量窗口。本用例显式开启
/// `auto_initialize_new_dbnums`（关掉时新库整轮不入队，那一半归
/// [`live_startup_sweep_baselines_a_never_parsed_db`] 的第一拍钉）。
///
/// 与 [`live_startup_sweep_baselines_a_never_parsed_db`] 的分界：那条的目录里
/// 只有一个孤零零的新库，钉的是单库路由；这条钉的是**两条路由在同一份清单里
/// 不串味**——首次导入不许顺手把存量库重解析一遍，增量窗口也不许接管新库。
///
/// 库号可配：`AIOS_STARTUP_APPLIED_DBNUM`（默认 8000，存量）与
/// `AIOS_STARTUP_NEW_DBNUM`（默认 7998，81 KB / 12 会话，秒级）。按现场口径
/// 复现时把后者设成 7999（56 MB / 120 会话，基线以分钟计）。
#[tokio::test]
#[ignore = "manual live: wipes and rebuilds AIOS_STARTUP_NEW_DBNUM (default 7998)"]
async fn live_startup_sweep_routes_a_new_db_to_baseline_beside_an_applied_one() {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::dbnum_has_any_pe_row;
    use crate::data_interface::task_registry::{TaskRegistry, TaskState};

    crate::test_support::init_test_db()
        .await
        .expect("connect surreal");
    let project = crate::test_support::manual_update_project().await;
    let applied_dbnum = env_dbnum("AIOS_STARTUP_APPLIED_DBNUM", 8000);
    let new_dbnum = env_dbnum("AIOS_STARTUP_NEW_DBNUM", 7998);
    assert_ne!(applied_dbnum, new_dbnum, "存量库与新库必须是两个不同的库");

    let mut manager = AiosDBManager::init_form_config()
        .await
        .expect("init manager");
    let applied_file = locate_watched_db(&manager, &project, applied_dbnum);
    let new_file = locate_watched_db(&manager, &project, new_dbnum);

    // 存量库的基线要赶在换 watcher 之前建：`initialize_project_dbnum_baseline`
    // 扫的是项目目录与监控目录的交集，watcher 指到临时目录之后它一个候选都
    // 找不到。
    if DbnumState::applied_sesno(applied_dbnum)
        .await
        .expect("read applied")
        == 0
    {
        manager
            .initialize_project_dbnum_baseline(&project, applied_dbnum)
            .await
            .expect("establish the applied-side baseline");
    }
    let applied_before = DbnumState::applied_sesno(applied_dbnum)
        .await
        .expect("read applied");
    // 夹具前提写成断言而不是注释：存量库这一侧要的是「水位追平且有数据支撑」，
    // 那才是 `discover_batch` 早退的那一格。差一个会话就是普通增量、pe 零行
    // 就是幽灵水位，两种都会入队，本用例「一行都不排」也就无从断言。
    assert_eq!(
        applied_before, applied_file.file_latest_sesno,
        "夹具前提：dbnum={applied_dbnum} 要先追平文件（先跑一轮增量再来）"
    );
    assert!(
        dbnum_has_any_pe_row(applied_dbnum)
            .await
            .expect("probe applied backing"),
        "夹具前提：dbnum={applied_dbnum} 必须有数据支撑，否则它自己就是幽灵水位"
    );

    crate::data_interface::fast_delete::delete_dbnum_fast(new_dbnum)
        .await
        .expect("wipe the new dbnum to a never-parsed state");
    assert!(
        DbnumState::read(new_dbnum)
            .await
            .expect("read state")
            .is_none(),
        "夹具必须回到「从未登记」：无水位行、无统计行"
    );

    let fixture = isolated_watch_dir("startup-new-beside-applied", &[&applied_file, &new_file]);
    manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
    let mgr = Arc::new(manager);

    // 新库自动走基线是本用例的前提：显式开启 auto_initialize_new_dbnums。
    let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
    // 模拟生产缺省 startup_autorun=true：重扫排出来的行不挂起。
    BatchScheduler::global().arm_auto_work();
    mgr.sweep_watch_dirs("live-startup-new-beside-applied")
        .await
        .expect("startup sweep");

    assert!(
        queued_row(applied_dbnum).is_none(),
        "水位已追平的存量库不得入队：那是 discover_batch 的早退分支"
    );
    let row = queued_row(new_dbnum).expect("startup sweep must enqueue the never-parsed dbnum");
    assert_eq!(row.intent, "apply_window");
    assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
    assert_eq!(row.end_sesno, new_file.file_latest_sesno);
    assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

    let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
    assert!(ran >= 1, "新库必须被自动消费");
    let task = TaskRegistry::global()
        .get(&row.task_id)
        .expect("task exists");
    assert_eq!(
        task.state,
        TaskState::Succeeded,
        "task result: {:?}",
        task.result
    );
    let result_text = serde_json::to_string(&task.result).expect("serialize result");
    assert!(
        result_text.contains("首次按需初始化完成"),
        "必须走基线分支而不是增量窗口: {result_text}"
    );
    assert_eq!(
        DbnumState::applied_sesno(new_dbnum)
            .await
            .expect("read applied"),
        new_file.file_latest_sesno
    );
    assert!(
        dbnum_has_any_pe_row(new_dbnum)
            .await
            .expect("probe backing")
    );
    // 存量库全程一条批次都没跑，水位自然一格都不该走。
    assert_eq!(
        DbnumState::applied_sesno(applied_dbnum)
            .await
            .expect("read applied"),
        applied_before,
        "存量库的水位不许被新库那一轮带着走"
    );

    restore_registered_path(&mgr, &project, new_dbnum, &new_file).await;
    restore_registered_path(&mgr, &project, applied_dbnum, &applied_file).await;
    fs::remove_dir_all(&fixture).expect("remove fixture directory");
}


/// MDB 才是增量范围的定义：库文件一直躺在监控目录里，声明与否决定它跑不跑。
///
/// 两拍：
/// 1. 从登记的 **MDB 声明**里摘掉这个库 → 重扫一行都不排，而且**连观察值都
///    不写**（范围门排在 `record_observation` 之前，那条断言正是它的证据）。
/// 2. 装回原声明、按 SYST 刷新的口径重做成员绑定 →
///    [`AiosDBManager::resweep_for_scope_change`]（SYST 落库后那条 `scope-refresh`
///    重扫）把它发现出来，照样走首次导入基线（全程显式开着
///    `auto_initialize_new_dbnums`——关掉时刚进范围的新库同样等前端手动初始化，
///    本用例钉的是范围门，不是初始化准入门）。
///
/// 第二拍复刻的是生产里「有人往 MDB 里加一个库」的形状（ADR-085 D2）：那些**刚刚进入范围**
/// 的设计库自己没有任何文件变更事件，不重扫就得等下次重启才会被发现。
///
/// 夹具只动进程内的声明缓存与登记表：09-09 起配置 MDB 的范围不看库侧 `MDB` 表，改库侧 CURD
/// 驱动不了它（此前的写法就是那么做的，从那天起这条用例测的已经不是生产路径）。SYS 文件本身
/// 不动，所以第二拍不走 `reload_declaration_and_rebind`（它会从盘上读回同一份），而是直接装回
/// 原声明再 `rebind`——两者对范围的效果相同。用完无论红绿都装回原样。库号与上一条用例同源。
#[tokio::test]
#[ignore = "manual live: needs SurrealDB + the configured MDB's SYS files; rebuilds AIOS_STARTUP_NEW_DBNUM (default 7998)"]
async fn live_scope_refresh_baselines_a_db_the_mdb_just_declared() {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::dbnum_has_any_pe_row;
    use crate::data_interface::mdb_closure;
    use crate::data_interface::mdb_membership::{self, RebindReason};
    use crate::data_interface::task_registry::{TaskRegistry, TaskState};

    crate::test_support::init_test_db()
        .await
        .expect("connect surreal");
    let project = crate::test_support::manual_update_project().await;
    let applied_dbnum = env_dbnum("AIOS_STARTUP_APPLIED_DBNUM", 8000);
    let new_dbnum = env_dbnum("AIOS_STARTUP_NEW_DBNUM", 7998);
    assert_ne!(applied_dbnum, new_dbnum, "存量库与新库必须是两个不同的库");

    let mut manager = AiosDBManager::init_form_config()
        .await
        .expect("init manager");
    let project_name = manager.db_option.project_name.clone();
    let mdb_name = manager.db_option.mdb_name.clone();
    // 与启动时 `init_mdb` 同一条路：从 SYS 读声明、绑定、登记。之后两拍都拿这份原声明做底。
    mdb_membership::rebind(
        &manager.db_option,
        &project_name,
        &mdb_name,
        RebindReason::Startup,
    )
    .expect("bind the configured MDB from its SYS file");
    let original = mdb_closure::cached_declaration(&project_name, &mdb_name)
        .expect("the declaration is cached once bound");
    let applied_file = locate_watched_db(&manager, &project, applied_dbnum);
    let new_file = locate_watched_db(&manager, &project, new_dbnum);

    crate::data_interface::fast_delete::delete_dbnum_fast(new_dbnum)
        .await
        .expect("wipe the new dbnum to a never-parsed state");

    let fixture = isolated_watch_dir("scope-refresh-new-db", &[&applied_file, &new_file]);
    manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
    let mgr = Arc::new(manager);
    // 本用例钉的是 MDB 范围门；初始化准入门显式敞开，别让两道门叠在一起。
    let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
    BatchScheduler::global().arm_auto_work();

    // 摘除态是一个必须还原的现场：主体的断言包在隔离壳里，无论红绿都先把
    // 声明与登记表装回原样，再把失败原样抛出去。
    let outcome = crate::data_interface::batch_worker::isolate_panic(async {
        let mut undeclared = (*original).clone();
        let before = undeclared.databases.len();
        undeclared
            .databases
            .retain(|database| database.dbnum != new_dbnum);
        assert_eq!(
            before - undeclared.databases.len(),
            1,
            "夹具前提：dbnum={new_dbnum} 本来就该在 MDB {mdb_name} 的声明里，且只有一项"
        );
        mdb_closure::install_declaration(undeclared);
        mdb_membership::rebind(
            &mgr.db_option,
            &project_name,
            &mdb_name,
            RebindReason::SystRefresh,
        )
        .expect("rebind without the target dbnum");

        mgr.sweep_watch_dirs("live-scope-refresh-undeclared")
            .await
            .expect("sweep while undeclared");
        assert!(
            queued_row(new_dbnum).is_none(),
            "MDB 没声明它，重扫不得入队"
        );
        assert!(
            DbnumState::read(new_dbnum)
                .await
                .expect("read state")
                .is_none(),
            "范围外的库连观察值都不许写：范围门排在 record_observation 之前"
        );

        // 第二拍：MDB 声明它（SYST 落库后的刷新口径：换声明 → 重做绑定 → scope-refresh 重扫）。
        mdb_closure::install_declaration((*original).clone());
        let rebound = mdb_membership::rebind(
            &mgr.db_option,
            &project_name,
            &mdb_name,
            RebindReason::SystRefresh,
        )
        .expect("rebind with the target dbnum");
        assert!(
            rebound
                .element_databases()
                .any(|database| database.dbnum == new_dbnum),
            "装回的声明必须重新含有 dbnum={new_dbnum}"
        );

        mgr.resweep_for_scope_change()
            .await
            .expect("scope-refresh sweep");
        let row = queued_row(new_dbnum).expect("MDB 声明之后必须被 scope-refresh 发现");
        assert_eq!(row.intent, "apply_window");
        assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
        assert_eq!(row.end_sesno, new_file.file_latest_sesno);
        assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

        let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
        assert!(ran >= 1, "刚进范围的库必须被自动消费");
        let task = TaskRegistry::global()
            .get(&row.task_id)
            .expect("task exists");
        assert_eq!(
            task.state,
            TaskState::Succeeded,
            "task result: {:?}",
            task.result
        );
        let result_text = serde_json::to_string(&task.result).expect("serialize result");
        assert!(
            result_text.contains("首次按需初始化完成"),
            "刚进范围的库同样走基线，不是增量窗口: {result_text}"
        );
        assert_eq!(
            DbnumState::applied_sesno(new_dbnum)
                .await
                .expect("read applied"),
            new_file.file_latest_sesno
        );
        assert!(
            dbnum_has_any_pe_row(new_dbnum)
                .await
                .expect("probe backing")
        );

        restore_registered_path(&mgr, &project, new_dbnum, &new_file).await;
        restore_registered_path(&mgr, &project, applied_dbnum, &applied_file).await;
    })
    .await;

    mdb_closure::install_declaration((*original).clone());
    if let Err(error) = mdb_membership::rebind(
        &mgr.db_option,
        &project_name,
        &mdb_name,
        RebindReason::SystRefresh,
    ) {
        eprintln!("还原 MDB {mdb_name} 的成员绑定失败（进程内状态，重启即恢复）: {error:#}");
    }
    let _ = fs::remove_dir_all(&fixture);
    if let Err(reason) = outcome {
        panic!("{reason}");
    }
}


/// 黑名单那一道门。直接调被生产路径用的那个函数——这里过去是一份手抄的副本，
/// 抄件永远绿着，改坏真函数也发现不了。
#[test]
fn test_should_exclude_file() {
    // 测试应该被排除的文件扩展名
    assert!(should_exclude_file(Path::new("test.com")));
    assert!(should_exclude_file(Path::new("program.exe")));
    assert!(should_exclude_file(Path::new("library.dll")));
    assert!(should_exclude_file(Path::new("system.sys")));
    assert!(should_exclude_file(Path::new("temp.tmp")));
    assert!(should_exclude_file(Path::new("backup.bak")));
    assert!(should_exclude_file(Path::new("ams7334_0001.incoming")));
    assert!(should_exclude_file(Path::new("ams7334_0001.bak.s12")));
    assert!(should_exclude_file(Path::new("ams7334_0001.bak.1700000000")));
    assert!(should_exclude_file(Path::new("debug.log")));
    assert!(should_exclude_file(Path::new("cache.cache")));

    // 测试应该被排除的系统文件
    assert!(should_exclude_file(Path::new("thumbs.db")));
    assert!(should_exclude_file(Path::new("desktop.ini")));
    assert!(should_exclude_file(Path::new(".ds_store")));
    assert!(should_exclude_file(Path::new("~$document.docx")));

    // 测试隐藏文件
    assert!(should_exclude_file(Path::new(".hidden")));
    assert!(should_exclude_file(Path::new(".gitignore")));

    // 测试不应该被排除的文件
    assert!(!should_exclude_file(Path::new("data.db")));
    assert!(!should_exclude_file(Path::new("config.txt")));
    assert!(!should_exclude_file(Path::new("ams7334_0001")));
    assert!(!should_exclude_file(Path::new("zdj7015_0001")));
    assert!(!should_exclude_file(Path::new("document.pdf")));

    // 测试大小写不敏感
    assert!(should_exclude_file(Path::new("TEST.COM")));
    assert!(should_exclude_file(Path::new("Program.EXE")));
    assert!(should_exclude_file(Path::new("THUMBS.DB")));

    // 黑名单**挡不住**人手副本与带日期后缀的备份——它们没有扩展名、或者
    // 扩展名压根不在清单里。这就是白名单必须存在、且三条自动路径都得过它的
    // 全部理由（见 `is_candidate_db_file`）。
    assert!(!should_exclude_file(Path::new("ams1112_0001 copy")));
    assert!(!should_exclude_file(Path::new(
        "ams7997_0001.codex-before-d03-delete-20260727"
    )));
}


/// 候选库文件 = 黑名单 ∩ 白名单。这是三条自动路径与手动扫描共用的那道门，
/// 也是「一个人手副本冻住整个库」这条事故链的唯一出口。
///
/// 反例里那几个副本形态全部来自 `D:/AVEVA/Projects/E3D3.1` 下真实躺着的文件：
/// 它们没有扩展名、头部与正本一字不差，黑名单一个都挡不住，所以这条测试
/// 必须由白名单来兜。
#[test]
fn only_real_database_files_are_candidates() {
    for name in [
        "ams1112_0001",
        "acp250705_0001",
        "TES1000_0001",
        "ams3001",
        "zdj7209",
        // sys / com / mis / glb 项目元数据库。注意 `amscom` 与黑名单里的 `com`
        // 扩展名同名却毫不相干——它没有扩展名，误伤它等于丢掉 SYST 8191
        // 之外的整套项目库。
        "amssys",
        "amscom",
        "amsmis",
        "jeuglb",
        "TESsys",
        "TESglb",
    ] {
        assert!(
            is_candidate_db_file(Path::new(name)),
            "{name} 应当算候选库文件"
        );
    }

    for name in [
        // 人手复制的副本——黑名单挡不住，只有白名单能拦。
        "ams1112_0001 copy",
        "ams1112_0001 copy 3",
        "ams1112_0001_old",
        "TES1001_0001 - 副本",
        "ams7997_0001.codex-before-d03-delete-20260727",
        "amscom.codex-before-d03-relaunch-20260727",
        // 黑名单本来就该挡住的。
        "debug.log",
        "thumbs.db",
        ".gitignore",
        "ams000.7z",
        // 压根不是库文件。
        "DBOutput.txt",
        "_0001",
        "ab12_0001",
    ] {
        assert!(
            !is_candidate_db_file(Path::new(name)),
            "{name} 不该算候选库文件"
        );
    }
}


/// 两个实际扫描器必须过同一道候选门，且都在读文件头之前过。事件路径只做
/// 廉价候选过滤，然后委托共享完整扫描，不再自行读取文件头。
///
/// 漏掉任何一处的代价不是「多解析几个杂项文件」：`duplicate_dbnums_across_watch_dirs`
/// 漏掉，一个 `ams1112_0001 copy` 就让 dbnum 1112 拿到两个候选、被判同号重复而
/// **整库停更**；而手动预览（它过了白名单）看到的是唯一候选、报告一切正常。
///
/// 这三道门嵌在依赖实库的大函数里，没法用纯函数钉住，所以直接钉源码。
/// marker 用 `concat!` 拼接，避免本测试自己的字符串字面量先于真函数被命中。
#[test]
fn every_scanner_gates_on_the_shared_candidate_predicate() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    for (name, marker) in [
        // sweep_dirs 的枚举+读头挪进了 `collect_dir_sweep_facts`（blocking 池），
        // 门→头的次序钉在那里。
        (
            "collect_dir_sweep_facts",
            concat!("async fn ", "collect_dir_sweep_facts("),
        ),
        (
            "sweep_changed_files",
            concat!("async fn ", "sweep_changed_files("),
        ),
        (
            "duplicate_dbnums_across_watch_dirs",
            concat!("fn ", "duplicate_dbnums_across_watch_dirs("),
        ),
    ] {
        let body = src
            .split_once(marker)
            .unwrap_or_else(|| panic!("{name} 未找到"))
            .1;
        let gate_at = body
            .find("is_candidate_db_file(")
            .unwrap_or_else(|| panic!("{name}: 缺少候选库文件门控"));
        let header_at = body
            .find("try_parse_db_basic_info(")
            .unwrap_or_else(|| panic!("{name}: 缺少 try_parse_db_basic_info 调用"));
        assert!(
            gate_at < header_at,
            "{name}: 候选门控必须先于读文件头，否则人手复制的副本会被当成同一个 \
             dbnum 的第二个候选，把整个库判成「同号重复」而阻断"
        );
    }

    let watch = src
        .split_once(concat!("pub async fn ", "async_watch("))
        .expect("async_watch 未找到")
        .1;
    assert!(watch.contains("is_candidate_db_file("));
    assert!(watch.contains("self.sweep_watch_dirs(\"watch\").await"));
    assert!(
        !watch.contains("scan_db_headers(&filtered_paths)"),
        "watcher 事件不得重新长出一条局部清单消费路径"
    );
}


/// 子集观察轮的默认值必须比全集对账轮密，两者调反不会有任何东西报错。
///
/// 它们是两种东西：poll 是响应路径（决定发现延迟，只为变了的那几个 path 发
/// 事件），对账是兜底路径（每轮为**每一个**候选库重读文件头、重查水位）。
/// 把对账调得比 poll 还密，等于让最贵的那一轮变成主路径，而 poll 那一层再快
/// 也没人受益——编译器和现有用例对此全都沉默，只能在这里钉一句。
///
/// 它只管默认值：运行期的 `AIOS_WATCH_POLL_SECS=600` +
/// `AIOS_WATCH_RECONCILE_SECS=300` 照样合法，这条断言证明不了任何现场安全性。
#[test]
fn the_default_subset_poll_stays_denser_than_the_default_full_reconcile() {
    assert!(
        DEFAULT_WATCH_POLL_SECS < DEFAULT_WATCH_RECONCILE_SECS,
        "子集轮询 {DEFAULT_WATCH_POLL_SECS}s 不得慢于全集对账 \
         {DEFAULT_WATCH_RECONCILE_SECS}s"
    );
}


/// ADR-085 D3：重挂轮补上目录后，**先**重做成员绑定、**再**补扫。反过来的话，补扫这一轮与
/// 之后的房间参照、生成来源清单看到的仍是启动时那份「这个库缺件」的绑定，直到下一次重启。
/// 取范围不再顺带重绑（D1）之后，这里是共享盘晚上线时唯一能把缺件补回来的地方。
#[test]
fn a_remount_rebinds_members_before_the_catch_up_sweep() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("async fn ", "remount_watch_dirs("))
        .expect("remount_watch_dirs 还在")
        .1;
    let rebind = body
        .find(concat!("RebindReason::", "Remount"))
        .expect("补上目录后必须重做成员绑定（ADR-085 D3）");
    let sweep = body
        .find(concat!("\"share", "-remount\""))
        .expect("补扫还在");
    assert!(rebind < sweep, "先重做绑定、再补扫");
}


/// 健康闸必须在重解析之前（ADR-085 D3 追记）：`plan_watch_dirs` 每被调一次就把全部
/// 搜索根真扫一遍（远程 IO），闸的意义就是全健康时整轮跳过。闸若排在解析后面、
/// 或没有早退出口，远程现场就是「每 `AIOS_WATCH_REMOUNT_SECS` 秒押着事件循环扫一遍根」。
#[test]
fn a_remount_tick_gates_the_replan_behind_plan_health() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("async fn ", "remount_watch_dirs("))
        .expect("remount_watch_dirs 还在")
        .1;
    let health = body.find("refresh_health").expect("健康复查还在");
    let gate = body.find("has_watch_gaps").expect("健康闸还在");
    // 钉调用形态而不是裸名——函数顶部的 use 导入行也带 `plan_watch_dirs`。
    let replan = body
        .find("plan_watch_dirs(&db_option)")
        .expect("重解析还在");
    assert!(
        health < gate && gate < replan,
        "必须先做免费的健康复查、再过健康闸，有缺口才重解析搜索根"
    );
    assert!(
        body[gate..replan].contains("return"),
        "健康闸要有早退出口：全健康的一拍在重解析之前就该返回"
    );
}


/// 闭包缓存不只重挂轮在刷：启动时主项目没定位到、后来被别的路径解析好时，缓存已经
/// 没有缺口，监控清单却还是启动那份（2026-11-19 现场：同名项目两份，删掉一份后要重启
/// 后端才能入队）。健康闸早退之前必须拿缓存里的目录对一遍清单，有缺的才放去重解析。
#[test]
fn a_healthy_plan_still_lets_unlisted_dirs_through_the_gate() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("async fn ", "remount_watch_dirs("))
        .expect("remount_watch_dirs 还在")
        .1;
    let gate = body.find("has_watch_gaps").expect("健康闸还在");
    let compare = body
        .find(concat!("dirs_not_in_", "watch_list("))
        .expect("早退前要拿闭包的目录对一遍监控清单");
    let replan = body
        .find("plan_watch_dirs(&db_option)")
        .expect("重解析还在");
    assert!(
        gate < compare && compare < replan,
        "对清单要在健康闸里、重解析之前"
    );
    assert!(
        body[compare..replan].contains("return"),
        "清单已经覆盖闭包时照旧早退，不重扫搜索根"
    );
}


/// 闸的核心语义：一串 burst 合成一轮，但**闸内到达的变化一次都不能被吞掉**。
///
/// 限频最容易写成「刚扫完 N 秒内直接 continue」，那就把「上一轮重扫之后才发生
/// 的新保存」也一起丢了，只能等下一拍周期对账（默认 300s）才被捡回来。所以脏
/// 位只准被真正跑出去的那一轮清掉，不准被限频清掉。
#[test]
fn a_watch_burst_collapses_into_one_sweep_without_losing_the_last_change() {
    let gap = std::time::Duration::from_secs(5);
    let t0 = Instant::now();
    let mut gate = WatchSweepGate::default();

    // 首事件立刻开闸。
    gate.mark_dirty();
    assert!(gate.take_due(t0, gap));

    // 刚扫完 1 秒又来变化：这一轮不许跑，但脏位必须留着。
    gate.mark_dirty();
    assert!(!gate.take_due(t0 + std::time::Duration::from_secs(1), gap));
    // burst 里再来几条，仍然只欠一轮。
    gate.mark_dirty();
    gate.mark_dirty();
    assert!(!gate.take_due(t0 + std::time::Duration::from_secs(4), gap));

    // 闸一开，补上恰好一轮，不多不少。
    assert!(gate.take_due(t0 + gap, gap));
    assert!(!gate.take_due(t0 + gap, gap));
}


/// 欠着一轮时必须能算出「还要等多久」。
///
/// 少了这一步，最后那次变化会一直挂在脏位上，直到下一条文件事件或下一拍对账
/// 才被顺带扫走——限频就把发现延迟变成了无界的。
#[test]
fn a_pending_watch_sweep_always_reports_when_it_becomes_due() {
    let gap = std::time::Duration::from_secs(5);
    let t0 = Instant::now();
    let mut gate = WatchSweepGate::default();

    assert_eq!(gate.wait_until_due(t0, gap), None, "不欠账就不该排唤醒");

    gate.mark_dirty();
    assert_eq!(
        gate.wait_until_due(t0, gap),
        Some(std::time::Duration::ZERO),
        "首事件不必等"
    );
    assert!(gate.take_due(t0, gap));

    gate.mark_dirty();
    assert_eq!(
        gate.wait_until_due(t0 + std::time::Duration::from_secs(2), gap),
        Some(std::time::Duration::from_secs(3))
    );
    assert_eq!(
        gate.wait_until_due(t0 + std::time::Duration::from_secs(9), gap),
        Some(std::time::Duration::ZERO),
        "已经过期的欠账要立刻可跑"
    );
}


/// PollWatcher 的回调里一次等待都不许有。
///
/// notify 8.0.0 的 poll 线程是**同时持着 `watches` 与 `data_builder` 两把互斥锁**
/// 同步调用回调的（整轮 rescan 都在锁内），而重挂分支走的
/// `MountState::mount` → `PollWatcher::watch()` 要的正是这两把锁。回调里只要有
/// 一次等待（历史写法是往容量 1 的 futures channel 上阻塞发送），就凑齐了
/// 「poll 线程等消费者、消费者等锁、锁在 poll 线程手里」的死锁三角，看门狗静默
/// 死亡且不会自愈。这条只能钉源码：复现它要真的把共享盘挂掉。
#[test]
fn the_poll_watcher_callback_never_waits_on_the_event_loop() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let callback = src
        .split_once(concat!("pub async fn ", "async_watch("))
        .expect("async_watch 未找到")
        .1
        .split_once(concat!("PollWatcher::", "new("))
        .expect("async_watch 必须自己建 PollWatcher")
        .1
        .split_once("Config::default()")
        .expect("PollWatcher::new 之后应当是 Config")
        .0;
    assert!(
        !callback.contains(concat!("block_", "on(")),
        "PollWatcher 回调不得阻塞：它在 notify 的锁内同步执行，等待会与重挂分支的 \
         PollWatcher::watch() 形成死锁"
    );
    assert!(
        callback.contains(concat!("try_", "send(())")),
        "回调只能非阻塞置位；容量满就丢那一位脏，变化本身由脏位与水位兜底"
    );
}


/// poll 线程的死活必须被主动探，不能靠「信号流关闭」推断。
///
/// 发送端活在回调里、回调活在 `watcher` 的 `data_builder` 里，只要 `watcher`
/// 对象还在栈上，poll 线程死透了发送端也不会被丢弃——那个 `None` 分支于是永远
/// 等不到，看门狗的事件路径死了没有任何人会知道。而 notify 8.0.0 连
/// `thread::spawn` 的返回值都 `let _ =` 丢掉，起不来与 panic 掉一样没有声音。
///
/// `PollWatcher::poll()` 往控制 channel 发一次，Receiver 正是被那条线程拿着的，
/// 线程没了 send 就失败——这是从外面唯一能拿到的真实证据。
#[test]
fn the_poll_thread_death_is_probed_not_inferred() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let watch = src
        .split_once(concat!("pub async fn ", "async_watch("))
        .expect("async_watch 未找到")
        .1;
    assert!(
        watch.contains(concat!("watcher.", "poll()")),
        "对账那一拍必须主动探一次 PollWatcher 的轮询线程还在不在"
    );
}


#[test]
fn watch_scope_excludes_unwatched_design_before_extract_duplicate_blocking() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let sweep = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs exists")
        .1;
    let scope_gate = sweep
        .find("let in_scope = self.in_scope")
        .expect("scope gate exists");
    let extract_duplicate_gate = sweep
        .find("if extract_dupes.contains")
        .expect("extract duplicate gate exists");
    assert!(
        scope_gate < extract_duplicate_gate,
        "watch-scope 外的 DESI 抽取副本不得阻断被监听的 8000"
    );
}


/// 同号多文件的 blocker 记在**它自己**那个阶段上。
///
/// 这里过去把 `blocked_dupes` 一律记成 `DataPhase::Design`：一个 CATA 或 DICT
/// 的同号冲突会把 design 阶段拽成 blocked，而 design 侧可能一个问题都没有——
/// 阶段就绪判定从此说谎，排查的人照着 design 找一整晚。db_type 在循环里本来
/// 就有，判据与同一段里 `manifest_totals` 那行完全一致。
#[test]
fn a_duplicate_dbnum_blocker_is_recorded_on_its_own_phase() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let sweep = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs exists")
        .1;
    let blockers = sweep
        .split_once("if !blocked_dupes.is_empty()")
        .expect("同号多文件的 blocker 出口")
        .1;
    let extend = blockers
        .split_once("params.retain(")
        .expect("blocker 出口之后就是 params 过滤")
        .0;
    assert!(
        !extend.contains("DataPhase::Design"),
        "不许把所有同号冲突硬编码成 Design：{extend}"
    );
    let mut insertions = 0usize;
    for (at, _) in sweep.match_indices("blocked_dupes.insert(") {
        insertions += 1;
        let tail = &sweep[at..sweep.len().min(at + 240)];
        assert!(
            tail.contains("DataPhase::of_db_type("),
            "每一处入账都要带上这条冲突自己的阶段: {tail}"
        );
    }
    assert!(insertions >= 3, "三个阻断分支都得记到 blocked_dupes 里");
}


/// 身份冲突的宽严策略必须同时覆盖 watcher 和人工执行；只改一条路径会让预览、
/// 人工回执与启动 `/health` 对同一份文件给出相反结论。
#[test]
fn file_identity_conflict_policy_is_shared_by_watcher_and_manual_paths() {
    let watcher = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let manual = include_str!("../../manual_update.rs");
    assert!(
        watcher.contains("crate::options::block_file_identity_conflicts()"),
        "watcher 必须读取统一配置"
    );
    assert!(
        watcher.contains("仅记录并跳过，不阻断其余库初始化"),
        "watcher 默认路径必须留可见记录"
    );
    assert!(
        manual.contains("crate::options::block_file_identity_conflicts()"),
        "人工执行必须读取统一配置"
    );
    assert!(
        manual.contains("当前配置为仅记录并跳过，不阻断其余库初始化"),
        "人工回执必须带出默认处置"
    );
    // 宽严档不只是「阻不阻断」，还包括阶段总数的账：仅记录跳过的库不会有批次，
    // 计进 total 就是给 /health 留一格永远走不完的进度。两条路径各有各的摘法，
    // 但都必须摘。
    assert!(
        watcher.contains("manifest_totals.retain"),
        "watcher 路径必须把仅记录跳过的库从阶段总数里摘掉"
    );
    assert!(
        manual.contains("manifest_lenient_excluded.insert(dbnum)")
            && manual.contains("!manifest_lenient_excluded.contains(dbnum)"),
        "人工路径必须把仅记录跳过的库从阶段总数里摘掉（与 watcher 的 retain 对齐）"
    );
}


/// 阻断裁决只能有一个权威，自动路径不许自己再列一份异常清单。
///
/// 这里过去是 `match` 只列 `Rollback` / `PathMigrated`，其余走 `_ => true` 放行，
/// 于是 `TypeChanged` 在自动路径上被静默放过，而手动预览把它标成阻断。
#[test]
fn the_auto_path_blocks_by_the_shared_anomaly_verdict() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on("))
        .expect("scan_and_check_file 未找到")
        .1;
    // 用「下一个函数定义」而不是缩进花括号来收边：这个文件是 CRLF 的，
    // 按 "\n    }\n" 找永远找不到。
    let body = body
        .split_once(concat!("pub async fn ", "init_watcher("))
        .expect("scan_and_check_file 之后应当是 init_watcher")
        .0;

    assert!(
        body.contains("classify_scan_on(") && body.contains("record_observation_on("),
        "分类与落库都必须走共用裁决，自动路径不得自己拼 check_file_against_state"
    );
    assert!(
        !body.contains("_ => true"),
        "不许有放行式兜底：新增一种异常时必须显式决定它阻不阻断"
    );

    let classify_at = body.find("classify_scan_on(").expect("已在上面断言过存在");
    let record_at = body
        .find("record_observation_on(")
        .expect("已在上面断言过存在");
    assert!(
        classify_at < record_at,
        "必须先裁决再落库：落库会按 dbnum 覆盖 db_type/file_path，\
         而它们正是 check_file_against_state 的判据"
    );
}


/// 读不出最新会话号的文件必须跳过本轮，不得吞成 sesno=0（2026-08-13 审计 P1）。
///
/// 0 会对 applied > 0 的库伪造「文件回退」：把假观察值（file_latest_sesno=0）
/// 写进登记行，控制台还播报一次实际不会发生的整库重建（reinit 形状 1..=0
/// 过不了入队的 covers 守卫）。可见性各归各的通道：手动路径 warn 进回执、
/// sweep 记阶段 blocker（2026-08-17 审核 P1，钉在 `sweep_skip_blocker_pins`），
/// 两边都不许吞成 0。嵌在依赖实库的大函数里，钉源码（marker 用 `concat!`
/// 拼接，避免本测试自己的字面量先被命中）。
#[test]
fn a_failed_sesno_read_is_skipped_not_zeroed_on_the_sweep_path() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后是 reinit_batch")
        .0;
    let read_at = body
        .find("let file_latest_sesno = match prefetched_or_live_sesno(")
        .expect("sweep_dirs 必须读文件最新会话号");
    let rest = &body[read_at..];
    // 窗口取到这条 match 语句收口为止。此前按字节数切（1200）：Err 分支先加了 blocker 登记、又加了必备数据
    // 报账（ADR-110），`continue` 被挤到窗口外面——钉的是「这条语句里读失败就跳过」，不是它有多长。
    let window = rest
        .split_once("\n                };")
        .expect("读最新会话号的 match 语句以 16 格缩进的 `};` 收口")
        .0;
    assert!(
        !window.contains("unwrap_or_default"),
        "读失败不得吞成 0（伪造回退 + 假观察值）: {window}"
    );
    assert!(
        window.contains("continue"),
        "读失败必须跳过本轮该文件: {window}"
    );
}


/// 回退播报不许声称一次可能不会发生的入队（2026-08-13 审计 P1 附带项）。
///
/// reinit 形状（1..=file_latest）仍要过 `batch_queue::enqueue` 的 covers 守卫
/// 与合并判定，实际落点由入队日志（`enqueue_discovered` 的 outcome 行）报告。
/// 这句话曾写死「已按整库重建入队」，在空文件（file_latest=0）等边界下与
/// 事实不符——日志说了一件没有发生的事。
#[test]
fn the_rollback_line_reports_disposition_not_a_presumed_enqueue() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on("))
        .expect("scan_and_check_file 未找到")
        .1
        .split_once(concat!("pub async fn ", "init_watcher("))
        .expect("scan_and_check_file 之后应当是 init_watcher")
        .0;
    assert!(
        !body.contains(concat!("已按整库重建", "入队")),
        "播报不得预设入队结果，实际落点归入队日志"
    );
    assert!(
        body.contains("转整库重建"),
        "回退处置（转整库重建）必须仍然喊出来"
    );
}


/// `scan_and_check_file_on` 的裁决与落库都走给它的库：空库首见即放行，观察值登记在那个库里。
#[tokio::test]
async fn the_scan_verdict_and_observation_use_the_given_database() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment").use_db("scan_on").await.unwrap();
    let mgr = super::super::offline_manager_for_tests();

    let check = mgr
        .scan_and_check_file_on(
            &db,
            "AMS",
            std::path::Path::new("ams7997"),
            "ams7997",
            "DESI",
            7997,
            12,
        )
        .await;

    assert_eq!(check.gate, super::super::ScanGate::Proceed);
    assert_eq!(check.previous_observed_sesno, 0);
    let state = crate::data_interface::dbnum_state::DbnumState::read_on(&db, 7997)
        .await
        .unwrap()
        .expect("首见的观察值必须登记在给定的库里");
    assert_eq!(
        (state.owner_project.as_str(), state.file_latest_sesno),
        ("AMS", 12)
    );
}


/// ADR-023：水位已追平时不能在数值早退处漏掉幽灵水位。自动重扫必须先读
/// 数据支撑，以共享空基线凭据裁决，并把异常形状提升为首次导入窗口；只有
/// Rollback 才使用 Reinitialize 控制意图。
#[test]
fn a_caught_up_ghost_watermark_becomes_an_initial_load_apply_window() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("async fn ", "discover_batch("))
        .expect("discover_batch 未找到")
        .1
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("discover_batch 之后应当是 enqueue_discovered")
        .0;
    let read = body
        .find("DbnumState::read(")
        .expect("必须读取完整水位状态");
    let backing = body
        .find("dbnum_has_any_pe_row(")
        .expect("追平候选必须检查数据支撑");
    let credential = body
        .find("has_data_backing(")
        .expect("必须咨询共享空基线凭据");
    let promote = body
        .find("queued_applied = 0")
        .expect("幽灵水位必须提升为首次导入形状");
    let intent = body
        .find("BatchIntent::ApplyWindow")
        .expect("幽灵水位按首次导入窗口入队");
    assert!(
        read < backing && backing < credential && credential < promote && promote < intent,
        "启动发现顺序必须是状态→数据支撑→凭据→首次导入形状→普通窗口意图: {body}"
    );
}


#[test]
fn watermark_or_data_backing_read_failure_becomes_a_phase_blocker() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let sweep = source
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后应当是 reinit_batch")
        .0;
    assert!(
        sweep.contains(concat!("Err(error) => phase_blockers", ".push(")),
        "窗口判断失败必须进入阶段 blocker: {sweep}"
    );
    // 每一条阻断都得说得出是哪个库：只报「meta 相被挡着」的话，被卡在屏障
    // 后面的那条任务还得自己回水位表里挨个找肇事者（ISSUE-025 §三）。
    // 每一处的取值范围到下一次提到 `phase_blockers` 为止——固定字符窗会随
    // 缩进和格式化漂移，长的那条 push 一换行就假红。
    let pushes = sweep
        .match_indices(concat!("phase_blockers", ".push("))
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    assert!(pushes.len() >= 4, "重扫里的阻断出口不该少于四处");
    for at in pushes {
        let rest = &sweep[at + 1..];
        let end = rest
            .find("phase_blockers")
            .map_or(sweep.len(), |next| at + 1 + next);
        let region = &sweep[at..end];
        assert!(
            region.contains(".with_dbnum(")
                || region.contains(".scoped_to(")
                || (region.contains("SYS 文件解析失败:") && region.contains(".with_project(")),
            "阶段 blocker 必须带 dbnum；SYS 头损坏、库号未知时必须带 project: {region}"
        );
    }

    let discover = source
        .split_once(concat!("async fn ", "discover_batch("))
        .expect("discover_batch 未找到")
        .1
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("discover_batch 之后应当是 enqueue_discovered")
        .0;
    assert!(discover.contains("DbnumState::read(db_num)"));
    assert!(discover.contains("dbnum_has_any_pe_row(db_num)"));
    assert!(
        discover.matches(".with_context(").count() >= 2,
        "两项权威读取都必须上浮，不能 return None: {discover}"
    );
}


/// T-O-2（2026-10-27）：有行在跑时，发现轮不许再整轮早退。`enqueue_discovered` 的 running 闸
/// 只保留「不换 epoch、不换 CATA 清单」这两件事，本轮发现的行必须在闸内就入队并记进活动 epoch
/// 的账（`coordinator.adopt_rows`），否则一个库在跑，其它库的保存要等到它终态后的下一次重扫。
/// 取值范围到 CATA 清单激活为止：那一句紧跟在 `if` 块之后，是闸外第一件事。
#[test]
fn a_running_row_no_longer_freezes_discovery_for_the_other_databases() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("enqueue_discovered 未找到")
        .1
        .split_once(concat!("fn ", "sweep_holds_rows("))
        .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
        .0;
    let gate = body
        .find("running_queue_row(&active_rows)")
        .expect("running 闸还在");
    let manifest = body
        .find(concat!("install_dependency_", "manifest("))
        .expect("CATA 依赖清单仍在闸后激活");
    let begin = body
        .find(".begin_discovery()")
        .expect("重扫仍要开自己的 epoch");
    assert!(
        gate < manifest && manifest < begin,
        "顺序必须是 running 闸 → CATA 清单 → 开 epoch: {body}"
    );
    let branch = &body[gate..manifest];
    let enqueue = branch
        .find("scheduler.enqueue(registry, &found, hold)")
        .expect("running 时本轮发现的行必须照样入队，不许整轮早退");
    let adopt = branch
        .find("coordinator.adopt_rows(active_epoch, adopted)")
        .expect("并入活动 epoch 的行必须记进协调器的账");
    assert!(enqueue < adopt, "先入队、后记账: {branch}");
    assert!(
        !branch.contains(".begin_discovery()"),
        "running 时不换 epoch：运行中任务的 job.epoch_id 与当前 epoch 不等时 mark_failed 会被静默忽略: {branch}"
    );
    assert!(
        !branch.contains(".await"),
        "活动闸内不得有 .await: {branch}"
    );
    // 原来的形状是「打一行日志就 return」：闸后的第一个 return 必须排在入队与记账之后。
    let first_return = branch.find("return;").expect("分支末尾仍以 return 收口");
    assert!(
        adopt < first_return,
        "闸后的第一个 return 必须在入队与记账之后，不能再整轮早退: {branch}"
    );
}


/// ADR-110：启动的「必备数据」那一步出结论之前，重扫排出来的 Meta 行要标成「启动必做」。两条入队路（有行在跑时
/// 并入活动 epoch、正常装清单）都在入队之后紧跟着标；入队本身仍按 `hold` 走，不借「真实触发」那条路——那会给
/// 整个进程上弦，把 `startup_autorun = false` 要挡住的设计库积压一起放开。记账时带标记的行不算挂起；有行标上
/// 了就把清单拨到运行（整份挂起的清单过不了阶段闸）。行为那一半钉在 `batch_queue` / `batch_scheduler` /
/// `initialization_phase` 的用例里，这里钉接线。
/// 启动时按房间配置排上的含房设计库还在队里时（`is_queued_startup_room`），它的行同样算带标记、记账时不算
/// 挂起；队里有这样的库（`has_queued_startup_room`）也把清单拨到运行。
#[test]
fn meta_rows_swept_before_the_startup_verdict_are_marked_startup_essential() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("enqueue_discovered 未找到")
        .1
        .split_once(concat!("fn ", "sweep_holds_rows("))
        .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
        .0;
    assert!(
        body.contains("essential_data::startup_pending()"),
        "只在启动那一步出结论之前标: {body}"
    );
    assert!(
        body.contains("essential_data::is_startup_must(startup_pending, found.phase)"),
        "只认 Meta 相的行: {body}"
    );
    let enqueue = "scheduler.enqueue(registry, &found, hold)";
    let mark = "scheduler.mark_startup_essential(found.dbnum)";
    assert_eq!(body.matches(enqueue).count(), 2, "两条入队路");
    assert_eq!(body.matches(mark).count(), 2, "两条入队路各标一次");
    let mut rest = body;
    for _ in 0..2 {
        let after = &rest[rest.find(enqueue).expect("入队")..];
        let marked = after.find(mark).expect("入队之后要标");
        assert!(
            !after[..marked].contains("let verb"),
            "标记紧跟在入队之后，中间不隔别的事: {}",
            &after[..marked]
        );
        rest = &after[enqueue.len()..];
    }
    assert!(
        !body.contains("scheduler.enqueue(registry, &found, false)"),
        "不借真实触发那条路入队：那会给整个进程上弦: {body}"
    );
    assert_eq!(
        body.matches("adopted.push((found.phase, hold && !(must || room_must)));").count(),
        2,
        "记账时带标记的行不算挂起"
    );
    assert_eq!(
        body.matches("if startup_marked || scheduler.has_queued_startup_room() {").count(),
        2,
        "两条路都在有行标上或队里有启动房间库时把清单拨到运行"
    );
    assert_eq!(body.matches("coordinator.arm();").count(), 2);
}


/// 2026-10-28 park 双入队：扫描循环里的 park 判定与 `enqueue_discovered` 的真正入队之间有一段窗口，另一条
/// 发现路排的同右端批次在这段窗口里失败、账本刚写 `streak=1`，本轮算好的 `params` 若照常入队就是同右端
/// 第二次尝试（两次失败相隔 545 ms，`DATA_BATCH_PARK_AFTER = 1` 失守）。所以仍持活动闸、running 闸之前
/// 再判一次 `batch_failure_parked`，命中的行剔出 `params`、记一条 blocker：两条 drain（running 分支与正常路）
/// 都在闸后，闸前这一处同时盖住两条路，而 HEAD 的 running 分支整轮早退、没有 drain，这一处对 HEAD 与工作树
/// 都成立；正常路的 blocker 随 `install_manifest` 进本轮清单。helper `park_blocker_before_enqueue` 用 HEAD
/// 已有的 `with_dbnum` 带库号（不依赖未提交的 `scoped_to`，blocker 挡整相而非只挡本库，好让本修复能独立落到
/// HEAD f7ee75b6）、首次命中落盘。
#[test]
fn a_batch_parked_between_the_scan_and_the_enqueue_is_not_enqueued_a_second_time() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("enqueue_discovered 未找到")
        .1
        .split_once(concat!("fn ", "sweep_holds_rows("))
        .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
        .0;
    let guard = body.find("epoch_activation_guard();").expect("活动闸还在");
    let recheck = body
        .find("batch_failure_parked(")
        .expect("入队前要复判 park");
    let gate = body
        .find("running_queue_row(&active_rows)")
        .expect("running 闸还在");
    assert!(
        guard < recheck && recheck < gate,
        "复判要在活动闸内、running 闸之前，才能同时盖住闸后的两条 drain: {body}"
    );
    assert_eq!(
        body.matches("batch_failure_parked(").count(),
        1,
        "复判只许有闸前这一处，闸后两条 drain 里不得再留旧复判: {body}"
    );
    // 闸前那段复判：命中记 blocker、剔出 params（不入队）。
    assert!(
        body[recheck..gate].contains("park_blocker_before_enqueue("),
        "命中 park 的行要记 blocker: {}",
        &body[recheck..gate]
    );

    // running 分支：闸后第一处入队，必须排在复判之后。
    let first_enqueue = body
        .find("scheduler.enqueue(registry, &found, hold)")
        .expect("running 分支仍要入队");
    assert!(
        recheck < first_enqueue,
        "running 分支的入队必须在复判之后: {body}"
    );

    // 正常路：复判 → 装清单 → 入队，命中的 blocker 才进得了清单。
    //
    // 2026-11-15（GitHub #167）：装清单这一句不再是无条件的——快道路径改为并入
    // 活动 epoch（`merge_blockers` / `adopt_rows`），整面重扫才整份替换。两条路都
    // 必须在入队之前把本轮阻断记进协调器，否则命中的 park blocker 无处可去。
    let install = body
        .find("coordinator.install_manifest(epoch_id, phases, hold, phase_blockers);")
        .expect("装清单");
    let normal_enqueue = install
        + body[install..]
            .find("scheduler.enqueue(registry, &found, hold)")
            .expect("正常路入队");
    assert!(
        recheck < install && install < normal_enqueue,
        "正常路：复判要在装清单之前，命中的 blocker 才进得了清单: {body}"
    );

    // 闸前复判用的 helper：库号用 HEAD 已有的 with_dbnum 带（不依赖未提交的 scoped_to，blocker 挡整相而非
    // 只挡本库，好让本修复能独立落到 HEAD f7ee75b6），首次命中落盘，与扫描循环同口径。
    let helper = source
        .split_once(concat!("fn ", "park_blocker_before_enqueue("))
        .expect("park 复判 helper 在")
        .1
        .split_once("\n}\n")
        .expect("helper 以 } 收口")
        .0;
    assert!(
        helper.contains(".with_dbnum(found.dbnum)") && !helper.contains(".scoped_to("),
        "park blocker 要用 HEAD 已有的 with_dbnum 带库号，不得依赖未提交的 scoped_to: {helper}"
    );
    assert!(
        helper.contains("record_park(") && helper.contains("first_notice"),
        "首次命中要落盘 park 记录，与扫描循环同口径: {helper}"
    );
}


/// ADR-110：必备数据库的数据批次失败之后、退避到期之前，哪一轮发现都不重排它。判的位置与 park 复判相同（活动闸内、
/// running 闸之前，唯一的入队入口），命中的行剔出 `params`、记一条只挡本库的阻断——阻断的话里不带「还有几秒」：
/// 快道把阻断并入活动 epoch 时按原话去重，带秒数就每轮多一条。
#[test]
fn a_meta_batch_in_backoff_is_not_enqueued_until_its_retry_is_due() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = source
        .split_once(concat!("fn ", "enqueue_discovered("))
        .expect("enqueue_discovered 未找到")
        .1
        .split_once(concat!("fn ", "sweep_holds_rows("))
        .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
        .0;
    let query = concat!("batch_failure_", "backoff(");
    let park = body.find("batch_failure_parked(").expect("park 复判");
    let backoff = body.find(query).expect("入队前要复判退避");
    let gate = body
        .find("running_queue_row(&active_rows)")
        .expect("running 闸还在");
    assert!(
        park < backoff && backoff < gate,
        "退避复判排在 park 复判之后、running 闸之前: {body}"
    );
    assert_eq!(body.matches(query).count(), 1, "只判闸前这一处");
    assert!(
        body[backoff..gate].contains("backoff_blocker_before_enqueue("),
        "命中的行要记阻断: {}",
        &body[backoff..gate]
    );

    let helper = source
        .split_once(concat!("fn ", "backoff_blocker_before_enqueue("))
        .expect("退避复判 helper 在")
        .1
        .split_once("\n}\n")
        .expect("helper 以 } 收口")
        .0;
    assert!(
        helper.contains(".scoped_to(found.dbnum)"),
        "只挡本库，同相的兄弟库照常出队: {helper}"
    );
    let blocker = helper
        .split_once("PhaseBlocker::new(")
        .expect("阻断")
        .1;
    assert!(
        !blocker.contains("left"),
        "阻断的话里不带还有几秒（按原话去重）: {blocker}"
    );

    // 退避到期以后重试的那一行：整面重扫装新清单时旧阻断整份替换；有行在跑、不换清单的那条并入路上，要在记账
    // 之后摘掉它上一次失败留下的、只挡它自己的阻断（只管 Meta 相的行）。
    let running_arm = body[gate..]
        .split_once("return;")
        .expect("running 分支以 return 收口")
        .0;
    let adopt = running_arm
        .find("coordinator.adopt_rows(active_epoch, adopted);")
        .expect("并入路记账");
    let lift = running_arm
        .find("coordinator.lift_scoped_blockers(active_epoch, dbnum);")
        .expect("重新排上的必备数据库要摘掉自己的旧阻断");
    assert!(adopt < lift, "先记账、后摘阻断：屏障由这一行接着撑: {running_arm}");
    assert!(
        running_arm.contains("if found.phase == crate::data_interface::initialization_phase::DataPhase::Meta {"),
        "只管必备数据库的行: {running_arm}"
    );
}


#[test]
fn native_events_env_flag_defaults_off_unless_explicitly_enabled() {
    assert!(!super::super::parse_native_events_flag(None));
    assert!(!super::super::parse_native_events_flag(Some("")));
    assert!(!super::super::parse_native_events_flag(Some("   ")));
    assert!(!super::super::parse_native_events_flag(Some("unrecognized")));
    // 与 `options::parse_bool_flag` 同一口径：enabled/disabled 不是真值。
    assert!(!super::super::parse_native_events_flag(Some("enabled")));
    assert!(!super::super::parse_native_events_flag(Some("disabled")));

    for enabled in ["1", "true", "TRUE", "on", "yes", " Yes "] {
        assert!(
            super::super::parse_native_events_flag(Some(enabled)),
            "{enabled} 应当开启原生事件监控"
        );
    }
    for disabled in ["0", "false", "FALSE", "off", "no", " Off "] {
        assert!(
            !super::super::parse_native_events_flag(Some(disabled)),
            "{disabled} 应当关闭原生事件监控"
        );
    }
}


#[test]
fn settle_ms_and_header_probe_secs_parse_with_safe_defaults_and_bounds() {
    assert_eq!(
        super::super::parse_watch_settle_ms(None),
        super::super::DEFAULT_WATCH_SETTLE_MS
    );
    assert_eq!(
        super::super::parse_watch_settle_ms(Some("bad")),
        super::super::DEFAULT_WATCH_SETTLE_MS
    );
    assert_eq!(super::super::parse_watch_settle_ms(Some("0")), 0);
    assert_eq!(super::super::parse_watch_settle_ms(Some(" 450 ")), 450);
    assert_eq!(
        super::super::parse_watch_settle_ms(Some("99999")),
        super::super::MAX_WATCH_SETTLE_MS
    );

    assert_eq!(super::super::parse_header_probe_secs(None, false, false), 0);
    assert_eq!(super::super::parse_header_probe_secs(None, false, true), 0);
    assert_eq!(super::super::parse_header_probe_secs(None, true, false), 0);
    assert_eq!(
        super::super::parse_header_probe_secs(None, true, true),
        super::super::DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
    );
    assert_eq!(super::super::parse_header_probe_secs(Some("0"), true, true), 0);
    assert_eq!(super::super::parse_header_probe_secs(Some("7"), false, false), 7);
}


#[test]
fn the_native_watcher_callback_is_also_non_blocking() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("fn ", "handle_native_watch_event("))
        .expect("handle_native_watch_event 必须存在")
        .1
        .split_once(concat!("fn ", "build_native_watcher("))
        .expect("handle_native_watch_event 之后是 build_native_watcher")
        .0;
    assert!(
        !body.contains(concat!("block_", "on(")),
        "原生 watcher 回调不得阻塞"
    );
    assert!(
        body.contains(concat!("try_", "send(())")),
        "原生 watcher 回调只能非阻塞 try_send(())"
    );
    assert!(
        body.contains("is_candidate_db_file("),
        "原生 watcher 回调必须共用候选库文件门控"
    );
}


#[tokio::test]
async fn build_native_watcher_filters_non_candidates_and_fires_on_candidate_write() {
    use notify::{RecursiveMode, Watcher};
    use std::sync::Arc;
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("create tempdir");
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = Arc::new(std::sync::Mutex::new(super::super::WatchPendingNotes::default()));
    let mut nw = super::super::build_native_watcher(signal_tx, Arc::clone(&notes))
        .expect("create native watcher");
    nw.watch(temp.path(), RecursiveMode::NonRecursive)
        .expect("watch tempdir");

    // 非候选文件（黑名单扩展名 & 人手副本）应当被回调过滤掉。
    std::fs::write(temp.path().join("debug.log"), b"ignored").expect("write log");
    std::fs::write(temp.path().join("ams8000_0001 copy"), b"ignored copy")
        .expect("write manual copy");
    tokio::time::sleep(Duration::from_millis(200)).await;
    {
        let pending = notes.lock().unwrap();
        assert!(
            pending.paths.is_empty(),
            "非候选文件不应进入待处理路径: {:?}",
            pending.paths
        );
    }
    assert!(
        signal_rx.try_recv().is_err(),
        "非候选文件不应触发 signal_rx 唤醒"
    );

    // 写入真正的候选库文件应当在亚秒/短窗口内唤醒 signal_rx 并记录路径。
    let candidate = temp.path().join("ams8000_0001");
    std::fs::write(&candidate, b"candidate-payload").expect("write candidate");

    let recv = tokio::time::timeout(Duration::from_secs(5), signal_rx.recv())
        .await
        .expect("timed out waiting for native watcher event");
    assert_eq!(recv, Some(()));
    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert!(
        drained
            .paths
            .iter()
            .any(|p| p.file_name() == Some(std::ffi::OsStr::new("ams8000_0001"))),
        "原生事件应当捕获候选文件 ams8000_0001: {:?}",
        drained.paths
    );
}


#[test]
fn handle_native_watch_event_ignores_watched_directory_self_events() {
    use notify::{
        Event, EventKind,
        event::{MetadataKind, ModifyKind},
    };
    use std::sync::RwLock;

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    let db_file = ams_dir.join("ams7998_0001");
    let watched_keys = RwLock::new(super::super::watched_dir_key_set(std::slice::from_ref(&ams_dir)));

    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = std::sync::Mutex::new(super::super::WatchPendingNotes::default());

    // Event containing ONLY the watched directory `ams000` must not enqueue or signal.
    let dir_only_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
        .add_path(ams_dir.clone());
    super::super::handle_native_watch_event(
        Ok(dir_only_event),
        &notes,
        &signal_tx,
        Some(&watched_keys),
    );
    assert!(notes.lock().unwrap().paths.is_empty());
    assert!(signal_rx.try_recv().is_err());

    // Event containing both `ams000` and `ams7998_0001` must keep only `ams7998_0001`.
    let mixed_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
        .add_path(ams_dir)
        .add_path(db_file.clone());
    super::super::handle_native_watch_event(
        Ok(mixed_event),
        &notes,
        &signal_tx,
        Some(&watched_keys),
    );
    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert_eq!(drained.paths, BTreeSet::from([db_file]));
}


/// 落盘窗口里的库文件先不入队。路径用 verbatim 前缀加大写，和监视器给出的原路径不是同一种写法。
#[cfg(feature = "collab_relay")]
#[test]
fn native_watch_skips_a_file_while_its_landing_window_is_open() {
    use notify::{
        Event, EventKind,
        event::{MetadataKind, ModifyKind},
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("ams8000_0001");
    let raw = file.to_string_lossy().replace('/', "\\");
    let begun = PathBuf::from(format!(r"\\?\{}", raw.to_ascii_uppercase()));
    let guard = crate::relay::landing::WindowGuard::open(&begun);
    assert!(crate::relay::landing::is_active(&file));

    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = std::sync::Mutex::new(super::super::WatchPendingNotes::default());
    let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
        .add_path(file.clone());
    super::super::handle_native_watch_event(Ok(event), &notes, &signal_tx, None);
    assert!(notes.lock().unwrap().paths.is_empty(), "落盘窗口内不入队");
    assert!(signal_rx.try_recv().is_err());

    drop(guard);
    assert!(!crate::relay::landing::is_active(&file));
    let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
        .add_path(file.clone());
    super::super::handle_native_watch_event(Ok(event), &notes, &signal_tx, None);
    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert_eq!(drained.paths, std::collections::BTreeSet::from([file]));
}


#[test]
fn drain_watch_signals_and_notes_preserves_subsequent_notifications() {
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = std::sync::Mutex::new(super::super::WatchPendingNotes::default());

    let first = PathBuf::from("ams8000_0001");
    {
        let mut guard = notes.lock().unwrap();
        guard.note_paths(std::iter::once(&first));
    }
    let _ = signal_tx.try_send(());

    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert!(drained.paths.contains(&first));
    assert!(
        signal_rx.try_recv().is_err(),
        "drain 必须同时排空已有 signal_rx token"
    );

    // drain 之后到来的新事件必须重新置位 signal_rx，不被上一轮吞掉。
    let second = PathBuf::from("ams8001_0001");
    {
        let mut guard = notes.lock().unwrap();
        guard.note_paths(std::iter::once(&second));
    }
    assert!(signal_tx.try_send(()).is_ok());
    assert_eq!(signal_rx.try_recv(), Ok(()));
    let next = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert!(next.paths.contains(&second));
}


#[test]
fn header_probe_target_selection_filters_by_poll_dirs_scope_and_cap() {
    let _lease = crate::data_interface::watch_scope::test_guard();
    crate::data_interface::watch_scope::set_dbnums_for_tests(
        vec![8000],
        crate::data_interface::watch_scope::Origin::Config,
    );

    let hot_dir = PathBuf::from("/share/ams000");
    let cold_dir = PathBuf::from("/share/acp000");
    let mut candidates = BTreeMap::new();
    candidates.insert(
        hot_dir.join("ams8000_0001"),
        super::super::CachedProbeCandidate {
            db_type: "DESI".to_string(),
            db_no: 8000,
            in_scope: true,
            sesno: Some(10),
            rev: 1,
        },
    );
    candidates.insert(
        hot_dir.join("amssys"),
        super::super::CachedProbeCandidate {
            db_type: "SYST".to_string(),
            db_no: 8191,
            in_scope: true,
            sesno: Some(5),
            rev: 1,
        },
    );
    // 不在 watch_dbnums=8000 内，不应入选。
    candidates.insert(
        hot_dir.join("ams7997_0001"),
        super::super::CachedProbeCandidate {
            db_type: "DESI".to_string(),
            db_no: 7997,
            in_scope: false,
            sesno: Some(3),
            rev: 1,
        },
    );
    // 不在 poll_dirs 内，不应入选。
    candidates.insert(
        cold_dir.join("acp8000_0001"),
        super::super::CachedProbeCandidate {
            db_type: "DESI".to_string(),
            db_no: 8000,
            in_scope: true,
            sesno: Some(2),
            rev: 1,
        },
    );

    let picked = super::super::select_header_probe_targets(
        &candidates,
        &[hot_dir.clone()],
        super::super::MAX_HEADER_PROBE_PATHS,
    );
    let picked_paths: Vec<PathBuf> = picked.into_iter().map(|(p, _, _)| p).collect();
    assert_eq!(
        picked_paths,
        vec![hot_dir.join("ams8000_0001"), hot_dir.join("amssys")]
    );
    assert!(super::super::watch_scope_admits("DESI", 8000));

    // 超过 cap 时按 Tier（DESI/ISOD 优先）与容量截断。
    for i in 0..40u32 {
        let dbnum = 9000 + i;
        candidates.insert(
            hot_dir.join(format!("ams{dbnum}_0001")),
            super::super::CachedProbeCandidate {
                db_type: "DESI".to_string(),
                db_no: dbnum,
                in_scope: true,
                sesno: Some(1),
                rev: 1,
            },
        );
    }
    crate::data_interface::watch_scope::set_dbnums_for_tests(
        Vec::new(),
        crate::data_interface::watch_scope::Origin::Config,
    );
    let capped = super::super::select_header_probe_targets(
        &candidates,
        &[hot_dir],
        super::super::MAX_HEADER_PROBE_PATHS,
    );
    assert_eq!(capped.len(), super::super::MAX_HEADER_PROBE_PATHS);

    crate::data_interface::watch_scope::clear_for_tests();
}


#[tokio::test]
async fn header_probe_detects_changed_sesno_without_directory_rescan() {
    fn word0(dbno: u32, extent: u32) -> u32 {
        (dbno & 0x1FFF) | ((extent & 0x1FFF) << 13) | ((dbno & 0x3E000) << 13)
    }
    fn put_be(page: &mut [u8], offset: usize, value: u32) {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    fn synthetic_db(dbnum: u32, sesno: u32) -> Vec<u8> {
        const WORDS: u32 = 64;
        const PAGE_BYTES: usize = WORDS as usize * 4;
        let w0 = word0(dbnum, 1);
        let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
        put_be(&mut pages[0], 0x04, 2);
        put_be(&mut pages[0], 0x08, dbnum);
        put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash("DESI"));
        put_be(&mut pages[0], 0x28, 1);
        put_be(&mut pages[0], 0x2C, 1);
        put_be(&mut pages[0], 0x30, 1);
        put_be(&mut pages[0], 0x34, WORDS);
        put_be(&mut pages[0], 0x38, w0);
        put_be(&mut pages[1], 0x00, 3);
        put_be(&mut pages[1], 0x04, u32::MAX);
        put_be(&mut pages[1], 0x0C, sesno);
        put_be(&mut pages[1], 0x1C, 2);
        put_be(&mut pages[1], 0x20, 1);
        put_be(&mut pages[2], 0x00, 5);
        put_be(&mut pages[3], 0x00, 7);
        pages.concat()
    }

    let temp = tempfile::tempdir().expect("create tempdir");
    let db_path = temp.path().join("ams8000_0001");
    std::fs::write(&db_path, synthetic_db(8000, 10)).expect("write sesno 10");

    let mut state = super::super::HeaderProbeState::default();
    // 首次探测仅记录基线，不误报变更。
    let results1: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()])
        .await
        .into_iter()
        .collect();
    assert!(state.apply_probe_results(results1).is_empty());

    // 同长度原地推进 sesno（10 -> 11），不重扫目录即应检出。
    std::fs::write(&db_path, synthetic_db(8000, 11)).expect("write sesno 11");
    let results2: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()])
        .await
        .into_iter()
        .collect();
    assert_eq!(state.apply_probe_results(results2), vec![db_path.clone()]);

    // 会话号未变不再重复触发。
    let results3: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()])
        .await
        .into_iter()
        .collect();
    assert!(state.apply_probe_results(results3).is_empty());

    // sweep 已观测到新版本并刷新缓存 rev 时，sync_from_cached 同步基线不重报。
    std::fs::write(&db_path, synthetic_db(8000, 12)).expect("write sesno 12");
    state.sync_from_cached(&db_path, 12, 5);
    let results4: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()])
        .await
        .into_iter()
        .collect();
    assert!(state.apply_probe_results(results4).is_empty());
}


#[tokio::test]
async fn sync_native_watch_dirs_recovers_after_directory_drop_and_return() {
    use std::sync::Arc;
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("create tempdir");
    let watched = temp.path().join("Proj").join("ams000");
    std::fs::create_dir_all(&watched).expect("create watched dir");

    let mgr = super::super::offline_manager_for_tests();
    let dirs = vec![watched.clone()];

    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = Arc::new(std::sync::Mutex::new(super::super::WatchPendingNotes::default()));
    let mut nw = super::super::build_native_watcher(signal_tx, Arc::clone(&notes))
        .expect("create native watcher");
    let mut native_mounted = super::super::MountState::new();
    assert!(native_mounted.mount(&mut nw, &dirs).is_empty());
    assert!(native_mounted.contains(&watched));

    // 模拟共享盘掉线：目录消失后 sync 应将其摘除降级并释放句柄。
    std::fs::remove_dir_all(&watched).expect("drop watched dir");
    mgr.sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
    assert!(!native_mounted.contains(&watched));

    // 模拟共享盘恢复：目录重建后 sync 应自动 unwatch_lost + 重挂并恢复事件捕获。
    std::fs::create_dir_all(&watched).expect("recreate watched dir");
    mgr.sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
    assert!(native_mounted.contains(&watched));

    std::fs::write(watched.join("ams8000_0001"), b"recovered-payload")
        .expect("write after remount");
    // 目录重建自己也会打一条事件（路径是 ams000）。等到库文件那条，不要被前面的事件截走。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut saw_file = false;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let recv = tokio::time::timeout(remaining, signal_rx.recv()).await;
        let Ok(Some(())) = recv else { break };
        let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
        seen.extend(drained.paths.iter().cloned());
        if seen.iter().any(|p| p.file_name() == Some(std::ffi::OsStr::new("ams8000_0001"))) {
            saw_file = true;
            break;
        }
    }
    assert!(
        saw_file,
        "重挂后的 RecommendedWatcher 应恢复捕获候选库文件: {seen:?}"
    );
}
