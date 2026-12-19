use super::*;
use super::super::*;

#[cfg(test)]
fn pin_slice<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    src.split_once(start).unwrap_or_else(|| panic!("missing start `{start}`")).1
        .split_once(end).unwrap_or_else(|| panic!("missing end `{end}`")).0
}

#[cfg(test)]
fn assert_absent_all(body: &str, needles: &[&str]) {
    for n in needles { assert!(!body.contains(n), "unexpected `{n}` in:\n{body}"); }
}

/// GitHub #167 行为测试 (d)：确认快道登记行身份护栏的 `stored.is_file()` 不再裸露在
#[tokio::test]
async fn fast_path_stored_is_file_runs_through_remote_io_gate() {
    use crate::runtime_exec::increment_host::Origin;

    // 静态护栏：sweep_changed_files / sweep_changed_files_on 不得裸调 `stored.is_file()`。
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let fast_path = pin_slice(&src, concat!("async fn ", "sweep_changed_files("), concat!("async fn ", "reinit_batch("));
    assert!(!fast_path.contains("stored.is_file()"), "快道 async 路径不得直接裸调 stored.is_file(): {fast_path}");
    assert!(
        fast_path.contains("remote_io(move || stored_probe.is_file()).await"),
        "快道身份护栏必须经 remote_io 远端 I/O 闸探测 stored 文件: {fast_path}"
    );
    let mut mgr = super::super::offline_manager_for_tests();
    mgr.increment.set_watch_policy(vec![7831], Origin::Config);
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment").use_db("fast_path_remote_io_gate_stored_is_file").await.unwrap();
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
        crate::store_ops::dbnum_state::escape_surql_str(&stored_old.display().to_string()),
    ))
    .await.unwrap().check().unwrap();
    crate::e3d_direct::project_paths::record_watch_dir_owners(
        &crate::e3d_direct::project_paths::WatchDirPlan {
            projects: vec![crate::e3d_direct::project_paths::ProjectWatchDirs {
                project: "AvevaMarineSample".into(),
                root: Some(tmp.path().join("AvevaMarineSample")),
                db_dirs: vec![ams_dir.clone()],
                problem: None,
            }],
        },
    );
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
        .unwrap_or(16).max(1);
    let held = permits.acquire_many_owned(capacity as u32).await.expect("acquire all remote_io permits");
    let watcher = super::super::IncrementWatcher::new(&mgr);
    let fut = watcher.sweep_changed_files_on(&db, &scope, &verdicts, "test-167-remote-io-gate", 1, fetched);
    tokio::pin!(fut);
    let blocked = tokio::time::timeout(std::time::Duration::from_millis(40), &mut fut).await;
    assert!(blocked.is_err(), "占满 remote_io 闸时，stored.is_file() 探测必须等待许可而非在 async 线程直接执行");
    drop(held);
    let verdict = fut.await.unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)), "释放 remote_io 许可后，旧登记文件仍在盘上应升格为整面重扫");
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
    let second = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("second fetch");
    assert_eq!(parse_calls.get(), 1, "warm cache hit must not re-open file");
    assert_eq!(second.info, first.info);
    let _updated = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 4, 256);
    let third = super::super::prefetch_changed_file_with(path.clone(), |p| {
        parse_calls.set(parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    })
    .expect("third fetch after size change");
    assert_eq!(parse_calls.get(), 2, "changed stamp must re-parse header");
    assert_eq!(third.info.as_ref().map(|i| i.db_no), Some(7322));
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
    assert!(!crate::runtime_exec::candidate_probe::has_cached_header(&path));
}

#[tokio::test]
async fn resolve_changed_file_and_dir_sweep_never_skip_disk_open_for_in_scope_or_reconcile() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 10, 64);

    // Seed cache with stale info under the current (size, modified) stamp.
    let meta = std::fs::metadata(&desi_path).unwrap();
    let stale = super::super::DbBasicInfo { db_type: "PADD".into(), ses_pgno: 1, db_no: 9999, };
    super::super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));

    // Authoritative full-sweep fact collection must ignore the stale cache and parse DESI:7998 from disk.
    let facts = super::super::collect_dir_sweep_facts(std::slice::from_ref(&ams_dir), "test").await.expect("目录枚举应当成功");
    assert_eq!(facts.len(), 1);
    assert_eq!(
        facts[0].candidates[0]
            .info
            .as_ref()
            .map(|i| (i.db_type.as_str(), i.db_no)),
        Some(("DESI", 7998))
    );

    // (ignoring stale cache even if SMB fs::metadata cached old stamp for 10s).
    super::super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));
    let refreshed = super::super::resolve_changed_file_header_and_sesno_with(
        &desi_path,
        meta.len(),
        crate::model_domain::cata_closure::metadata_modified_ms(&meta),
        |p| aios_e3d_record::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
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
        crate::model_domain::cata_closure::metadata_modified_ms(&meta),
        |p| aios_e3d_record::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
        super::super::try_parse_db_basic_info,
    );
    assert!(truncated.info.is_none());
    assert!(truncated.sesno.is_err());
    assert!(!crate::runtime_exec::candidate_probe::has_cached_header(&desi_path));
}

#[test]
fn sys_meta_escalation_detail_names_transient_sesno_err_and_watermark_diffs() {
    use crate::store_ops::dbnum_state::DbnumState;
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

#[tokio::test]
async fn sweep_changed_files_on_updates_growing_comm_file_size_without_escalating() {
    use crate::store_ops::dbnum_state::{self, DbnumState};
    use crate::runtime_exec::increment_host::Origin;

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.increment.set_watch_policy(vec![7998], Origin::Config);
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment").use_db("comm_append_no_escalate").await.unwrap();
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
        crate::store_ops::dbnum_state::escape_surql_str(&comm_grown.display().to_string()),
    ))
    .await.unwrap().check().unwrap();
    crate::e3d_direct::project_paths::record_watch_dir_owners(
        &crate::e3d_direct::project_paths::WatchDirPlan {
            projects: vec![crate::e3d_direct::project_paths::ProjectWatchDirs {
                project: "AvevaMarineSample".into(),
                root: Some(tmp.path().join("AvevaMarineSample")),
                db_dirs: vec![ams_dir.clone()],
                problem: None,
            }],
        },
    );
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
    let verdict = super::super::IncrementWatcher::new(&mgr)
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
        .await.unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Done),
        "appending runtime pages to amscom without sesno change must not escalate"
    );
    let state_after = dbnum_state::read_on(&db, 8190).await.unwrap().unwrap();
    assert_eq!(state_after.file_size, grown_size);
    assert_eq!(state_after.applied_sesno, 1);
    let verdict_shrink = super::super::IncrementWatcher::new(&mgr)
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
        .await.unwrap();
    assert!(
        matches!(verdict_shrink, super::super::DirtySweepVerdict::Escalate(_)),
        "shrinking COMM file must still escalate"
    );
    let verdict_sesno = super::super::IncrementWatcher::new(&mgr)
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
        .await.unwrap();
    assert!(matches!(verdict_sesno, super::super::DirtySweepVerdict::Escalate(_)), "COMM sesno advance must still escalate");
}

/// ——副本的头部与正本一字不差，只能靠名字分辨；认错的代价是 dbnum 1112 拿到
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

#[test]
fn test_should_exclude_file() {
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
    assert!(should_exclude_file(Path::new("thumbs.db")));
    assert!(should_exclude_file(Path::new("desktop.ini")));
    assert!(should_exclude_file(Path::new(".ds_store")));
    assert!(should_exclude_file(Path::new("~$document.docx")));
    assert!(should_exclude_file(Path::new(".hidden")));
    assert!(should_exclude_file(Path::new(".gitignore")));
    assert!(!should_exclude_file(Path::new("data.db")));
    assert!(!should_exclude_file(Path::new("config.txt")));
    assert!(!should_exclude_file(Path::new("ams7334_0001")));
    assert!(!should_exclude_file(Path::new("zdj7015_0001")));
    assert!(!should_exclude_file(Path::new("document.pdf")));
    assert!(should_exclude_file(Path::new("TEST.COM")));
    assert!(should_exclude_file(Path::new("Program.EXE")));
    assert!(should_exclude_file(Path::new("THUMBS.DB")));
    assert!(!should_exclude_file(Path::new("ams1112_0001 copy")));
    assert!(!should_exclude_file(Path::new("ams7997_0001.codex-before-d03-delete-20260727")));
}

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
        "amssys",
        "amscom",
        "amsmis",
        "jeuglb",
        "TESsys",
        "TESglb",
    ] {
        assert!(is_candidate_db_file(Path::new(name)), "{name} 应当算候选库文件");
    }

    for name in [
        "ams1112_0001 copy",
        "ams1112_0001 copy 3",
        "ams1112_0001_old",
        "TES1001_0001 - 副本",
        "ams7997_0001.codex-before-d03-delete-20260727",
        "amscom.codex-before-d03-relaunch-20260727",
        "debug.log",
        "thumbs.db",
        ".gitignore",
        "ams000.7z",
        "DBOutput.txt",
        "_0001",
        "ab12_0001",
    ] {
        assert!(!is_candidate_db_file(Path::new(name)), "{name} 不该算候选库文件");
    }
}

/// 漏掉任何一处的代价不是「多解析几个杂项文件」：`duplicate_dbnums_across_watch_dirs`
/// 漏掉，一个 `ams1112_0001 copy` 就让 dbnum 1112 拿到两个候选、被判同号重复而
#[test]
fn every_scanner_gates_on_the_shared_candidate_predicate() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    for (name, marker) in [
        // sweep_dirs 的枚举+读头挪进了 `collect_dir_sweep_facts`（blocking 池），
        ("collect_dir_sweep_facts", concat!("async fn ", "collect_dir_sweep_facts(")),
        ("sweep_changed_files", concat!("async fn ", "sweep_changed_files(")),
        ("duplicate_dbnums_across_watch_dirs", concat!("fn ", "duplicate_dbnums_across_watch_dirs(")),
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

    let watch = src.split_once(concat!("pub async fn ", "async_watch(")).expect("async_watch 未找到").1;
    assert!(watch.contains("is_candidate_db_file("));
    assert!(watch.contains("self.sweep_watch_dirs(\"watch\").await"));
    assert!(!watch.contains("scan_db_headers(&filtered_paths)"), "watcher 事件不得重新长出一条局部清单消费路径");
}

#[test]
fn the_default_subset_poll_stays_denser_than_the_default_full_reconcile() {
    assert!(
        DEFAULT_WATCH_POLL_SECS < DEFAULT_WATCH_RECONCILE_SECS,
        "子集轮询 {DEFAULT_WATCH_POLL_SECS}s 不得慢于全集对账 \
         {DEFAULT_WATCH_RECONCILE_SECS}s"
    );
}

/// ADR-085 D3：重挂轮补上目录后，**先**重做成员绑定、**再**补扫。反过来的话，补扫这一轮与
#[test]
fn a_remount_rebinds_members_before_the_catch_up_sweep() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = source.split_once(concat!("async fn ", "remount_watch_dirs(")).expect("remount_watch_dirs 还在").1;
    let rebind = body.find(concat!("RebindReason::", "Remount")).expect("补上目录后必须重做成员绑定（ADR-085 D3）");
    let sweep = body
        .find(concat!("\"share", "-remount\""))
        .expect("补扫还在");
    assert!(rebind < sweep, "先重做绑定、再补扫");
}

/// 健康闸必须在重解析之前（ADR-085 D3 追记）：`plan_watch_dirs` 每被调一次就把全部
#[test]
fn a_remount_tick_gates_the_replan_behind_plan_health() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = source.split_once(concat!("async fn ", "remount_watch_dirs(")).expect("remount_watch_dirs 还在").1;
    let health = body.find("refresh_health").expect("健康复查还在");
    let gate = body.find("has_watch_gaps").expect("健康闸还在");
    let replan = body.find("plan_watch_dirs(&db_option)").expect("重解析还在");
    assert!(health < gate && gate < replan, "必须先做免费的健康复查、再过健康闸，有缺口才重解析搜索根");
    assert!(body[gate..replan].contains("return"), "健康闸要有早退出口：全健康的一拍在重解析之前就该返回");
}

#[test]
fn a_healthy_plan_still_lets_unlisted_dirs_through_the_gate() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = source.split_once(concat!("async fn ", "remount_watch_dirs(")).expect("remount_watch_dirs 还在").1;
    let gate = body.find("has_watch_gaps").expect("健康闸还在");
    let compare = body.find(concat!("dirs_not_in_", "watch_list(")).expect("早退前要拿闭包的目录对一遍监控清单");
    let replan = body.find("plan_watch_dirs(&db_option)").expect("重解析还在");
    assert!(gate < compare && compare < replan, "对清单要在健康闸里、重解析之前");
    assert!(body[compare..replan].contains("return"), "清单已经覆盖闭包时照旧早退，不重扫搜索根");
}

/// 限频最容易写成「刚扫完 N 秒内直接 continue」，那就把「上一轮重扫之后才发生
#[test]
fn a_watch_burst_collapses_into_one_sweep_without_losing_the_last_change() {
    let gap = std::time::Duration::from_secs(5);
    let t0 = Instant::now();
    let mut gate = WatchSweepGate::default();
    gate.mark_dirty();
    assert!(gate.take_due(t0, gap));
    gate.mark_dirty();
    assert!(!gate.take_due(t0 + std::time::Duration::from_secs(1), gap));
    gate.mark_dirty();
    gate.mark_dirty();
    assert!(!gate.take_due(t0 + std::time::Duration::from_secs(4), gap));
    assert!(gate.take_due(t0 + gap, gap));
    assert!(!gate.take_due(t0 + gap, gap));
}

#[test]
fn a_pending_watch_sweep_always_reports_when_it_becomes_due() {
    let gap = std::time::Duration::from_secs(5);
    let t0 = Instant::now();
    let mut gate = WatchSweepGate::default();
    assert_eq!(gate.wait_until_due(t0, gap), None, "不欠账就不该排唤醒");
    gate.mark_dirty();
    assert_eq!(gate.wait_until_due(t0, gap), Some(std::time::Duration::ZERO), "首事件不必等");
    assert!(gate.take_due(t0, gap));
    gate.mark_dirty();
    assert_eq!(gate.wait_until_due(t0 + std::time::Duration::from_secs(2), gap), Some(std::time::Duration::from_secs(3)));
    assert_eq!(
        gate.wait_until_due(t0 + std::time::Duration::from_secs(9), gap),
        Some(std::time::Duration::ZERO),
        "已经过期的欠账要立刻可跑"
    );
}

#[test]
fn both_watchers_use_the_non_blocking_callback() {
    let watch = include_str!("../../increment_manager.rs");
    let poll = pin_slice(watch, concat!("PollWatcher::", "new("), "Config::default()");
    let native = include_str!("../watch_helpers.rs")
        .split_once("RecommendedWatcher::new(").unwrap().1;
    for callback in [poll, native.split_once("Config::default()").unwrap().0] {
        assert!(callback.contains("handle_watch_event("));
        assert!(!callback.contains("block_on("));
    }
}

/// 对象还在栈上，poll 线程死透了发送端也不会被丢弃——那个 `None` 分支于是永远
#[test]
fn the_poll_thread_death_is_probed_not_inferred() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let watch = src.split_once(concat!("pub async fn ", "async_watch(")).expect("async_watch 未找到").1;
    assert!(watch.contains(concat!("watcher.", "poll()")), "对账那一拍必须主动探一次 PollWatcher 的轮询线程还在不在");
}

#[test]
fn watch_scope_excludes_unwatched_design_before_extract_duplicate_blocking() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let sweep = src.split_once(concat!("async fn ", "sweep_dirs(")).expect("sweep_dirs exists").1;
    let scope_gate = sweep.find("let in_scope = self.in_scope").expect("scope gate exists");
    let extract_duplicate_gate = sweep.find("if extract_dupes.contains").expect("extract duplicate gate exists");
    assert!(scope_gate < extract_duplicate_gate, "watch-scope 外的 DESI 抽取副本不得阻断被监听的 8000");
}

/// 同号多文件的 blocker 记在**它自己**那个阶段上。
/// 这里过去把 `blocked_dupes` 一律记成 `DataPhase::Design`：一个 CATA 或 DICT
/// 的同号冲突会把 design 阶段拽成 blocked，而 design 侧可能一个问题都没有——
#[test]
fn a_duplicate_dbnum_blocker_is_recorded_on_its_own_phase() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let sweep = src.split_once(concat!("async fn ", "sweep_dirs(")).expect("sweep_dirs exists").1;
    let blockers = sweep.split_once("if !blocked_dupes.is_empty()").expect("同号多文件的 blocker 出口").1;
    let extend = blockers.split_once("params.retain(").expect("blocker 出口之后就是 params 过滤").0;
    assert!(!extend.contains("DataPhase::Design"), "不许把所有同号冲突硬编码成 Design：{extend}");
    let mut insertions = 0usize;
    for (at, _) in sweep.match_indices("blocked_dupes.insert(") {
        insertions += 1;
        let tail = &sweep[at..sweep.len().min(at + 240)];
        assert!(tail.contains("DataPhase::of_db_type("), "每一处入账都要带上这条冲突自己的阶段: {tail}");
    }
    assert!(insertions >= 3, "三个阻断分支都得记到 blocked_dupes 里");
}

#[test]
fn file_identity_conflict_policy_is_shared_by_watcher_and_manual_paths() {
    let watcher = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let manual = include_str!("../../manual_update.rs");
    assert!(watcher.contains("crate::options::block_file_identity_conflicts()"), "watcher 必须读取统一配置");
    assert!(watcher.contains("仅记录并跳过，不阻断其余库初始化"), "watcher 默认路径必须留可见记录");
    assert!(manual.contains("crate::options::block_file_identity_conflicts()"), "人工执行必须读取统一配置");
    assert!(manual.contains("当前配置为仅记录并跳过，不阻断其余库初始化"), "人工回执必须带出默认处置");
    assert!(watcher.contains("manifest_totals.retain"), "watcher 路径必须把仅记录跳过的库从阶段总数里摘掉");
    assert!(
        manual.contains("manifest_lenient_excluded.insert(dbnum)")
            && manual.contains("!manifest_lenient_excluded.contains(dbnum)"),
        "人工路径必须把仅记录跳过的库从阶段总数里摘掉（与 watcher 的 retain 对齐）"
    );
}

/// 这里过去是 `match` 只列 `Rollback` / `PathMigrated`，其余走 `_ => true` 放行，
#[test]
fn the_auto_path_blocks_by_the_shared_anomaly_verdict() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = src.split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on(")).expect("scan_and_check_file 未找到").1;
    // 按 "\n    }\n" 找永远找不到。
    let body = body.split_once(concat!("pub async fn ", "init_watcher(")).expect("scan_and_check_file 之后应当是 init_watcher").0;
    assert!(
        body.contains("classify_scan_on(") && body.contains("record_observation_on("),
        "分类与落库都必须走共用裁决，自动路径不得自己拼 check_file_against_state"
    );
    assert!(!body.contains("_ => true"), "不许有放行式兜底：新增一种异常时必须显式决定它阻不阻断");
    let classify_at = body.find("classify_scan_on(").expect("已在上面断言过存在");
    let record_at = body.find("record_observation_on(").expect("已在上面断言过存在");
    assert!(
        classify_at < record_at,
        "必须先裁决再落库：落库会按 dbnum 覆盖 db_type/file_path，\
         而它们正是 check_file_against_state 的判据"
    );
}

/// 读不出最新会话号的文件必须跳过本轮，不得吞成 sesno=0（2026-08-13 审计 P1）。
/// 写进登记行，控制台还播报一次实际不会发生的整库重建（reinit 形状 1..=0
/// sweep 记阶段 blocker（2026-08-17 审核 P1，钉在 `sweep_skip_blocker_pins`），
#[test]
fn a_failed_sesno_read_is_skipped_not_zeroed_on_the_sweep_path() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&src, concat!("async fn ", "sweep_dirs("), concat!("fn ", "reinit_batch("));
    let read_at = body.find("let file_latest_sesno = match prefetched_or_live_sesno(").expect("sweep_dirs 必须读文件最新会话号");
    let rest = &body[read_at..];
    // 窗口取到这条 match 语句收口为止。此前按字节数切（1200）：Err 分支先加了 blocker 登记、又加了必备数据
    // 报账（ADR-110），`continue` 被挤到窗口外面——钉的是「这条语句里读失败就跳过」，不是它有多长。
    let window = rest
        .split_once("\n                };")
        .expect("读最新会话号的 match 语句以 16 格缩进的 `};` 收口").0;
    assert!(!window.contains("unwrap_or_default"), "读失败不得吞成 0（伪造回退 + 假观察值）: {window}");
    assert!(window.contains("continue"), "读失败必须跳过本轮该文件: {window}");
}

/// reinit 形状（1..=file_latest）仍要过 `batch_queue::enqueue` 的 covers 守卫
#[test]
fn the_rollback_line_reports_disposition_not_a_presumed_enqueue() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = src
        .split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on("))
        .expect("scan_and_check_file 未找到")
        .1.split_once(concat!("pub async fn ", "init_watcher(")).expect("scan_and_check_file 之后应当是 init_watcher").0;
    assert!(!body.contains(concat!("已按整库重建", "入队")), "播报不得预设入队结果，实际落点归入队日志");
    assert!(body.contains("转整库重建"), "回退处置（转整库重建）必须仍然喊出来");
}

#[tokio::test]
async fn the_scan_verdict_and_observation_use_the_given_database() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment").use_db("scan_on").await.unwrap();
    let mgr = super::super::offline_manager_for_tests();
    let check = super::super::IncrementWatcher::new(&mgr)
        .scan_and_check_file_on(&db, "AMS", std::path::Path::new("ams7997"), "ams7997", "DESI", 7997, 12)
        .await;
    assert_eq!(check.gate, super::super::ScanGate::Proceed);
    assert_eq!(check.previous_observed_sesno, 0);
    let state = crate::store_ops::dbnum_state::read_on(&db, 7997).await.unwrap().expect("首见的观察值必须登记在给定的库里");
    assert_eq!((state.owner_project.as_str(), state.file_latest_sesno), ("AMS", 12));
}

/// 数据支撑，以共享空基线凭据裁决，并把异常形状提升为首次导入窗口；只有
/// Rollback 才使用 Reinitialize 控制意图。
#[test]
fn a_caught_up_ghost_watermark_becomes_an_initial_load_apply_window() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&source, concat!("async fn ", "discover_batch("), concat!("fn ", "enqueue_discovered("));
    let read = body.find("dbnum_state::read(").expect("必须读取完整水位状态");
    let backing = body.find("dbnum_has_any_pe_row(").expect("追平候选必须检查数据支撑");
    let credential = body.find("has_data_backing(").expect("必须咨询共享空基线凭据");
    let promote = body.find("queued_applied = 0").expect("幽灵水位必须提升为首次导入形状");
    let intent = body.find("BatchIntent::ApplyWindow").expect("幽灵水位按首次导入窗口入队");
    assert!(
        read < backing && backing < credential && credential < promote && promote < intent,
        "启动发现顺序必须是状态→数据支撑→凭据→首次导入形状→普通窗口意图: {body}"
    );
}

#[test]
fn watermark_or_data_backing_read_failure_becomes_a_phase_blocker() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let sweep = pin_slice(&source, concat!("async fn ", "sweep_dirs("), concat!("fn ", "reinit_batch("));
    assert!(sweep.contains(concat!("Err(error) => phase_blockers", ".push(")), "窗口判断失败必须进入阶段 blocker: {sweep}");
    // 每一处的取值范围到下一次提到 `phase_blockers` 为止——固定字符窗会随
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
                || region.contains("parked_dbnum_blocker(phase, db_no, &project, parked.streak)")
                || (region.contains("SYS 文件解析失败:") && region.contains(".with_project(")),
            "阶段 blocker 必须带 dbnum；SYS 头损坏、库号未知时必须带 project: {region}"
        );
    }

    let discover = pin_slice(&source, concat!("async fn ", "discover_batch("), concat!("fn ", "enqueue_discovered("));
    assert!(discover.contains("dbnum_state::read(db_num)"));
    assert!(discover.contains("dbnum_has_any_pe_row(db_num)"));
    assert!(discover.matches(".with_context(").count() >= 2, "两项权威读取都必须上浮，不能 return None: {discover}");
}

/// 只保留「不换 epoch、不换 CATA 清单」这两件事，本轮发现的行必须在闸内就入队并记进活动 epoch
/// 取值范围到 CATA 清单激活为止：那一句紧跟在 `if` 块之后，是闸外第一件事。
#[test]
fn a_running_row_no_longer_freezes_discovery_for_the_other_databases() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&source, concat!("fn ", "enqueue_discovered("), concat!("fn ", "sweep_holds_rows("));
    let gate = body.find("running_queue_row(&active_rows)").expect("running 闸还在");
    let manifest = body
        .find("manifest_update.install()")
        .expect("CATA 依赖清单仍在闸后激活");
    let begin = body.find(".begin_discovery()").expect("重扫仍要开自己的 epoch");
    assert!(gate < manifest && manifest < begin, "顺序必须是 running 闸 → CATA 清单 → 开 epoch: {body}");
    let branch = &body[gate..manifest];
    let enqueue = branch.find("self.increment.enqueue(&found, hold)").expect("running 时本轮发现的行必须照样入队，不许整轮早退");
    let adopt = branch.find("self.increment.adopt_rows(active_epoch, adopted)").expect("并入活动 epoch 的行必须记进协调器的账");
    assert!(enqueue < adopt, "先入队、后记账: {branch}");
    assert_absent_all(branch, &[".begin_discovery()", ".await"]);
    // 原来的形状是「打一行日志就 return」：闸后的第一个 return 必须排在入队与记账之后。
    let first_return = branch.find("return;").expect("分支末尾仍以 return 收口");
    assert!(adopt < first_return, "闸后的第一个 return 必须在入队与记账之后，不能再整轮早退: {branch}");
}

/// 整个进程上弦，把 `startup_autorun = false` 要挡住的设计库积压一起放开。记账时带标记的行不算挂起；有行标上
/// 了就把清单拨到运行（整份挂起的清单过不了阶段闸）。行为那一半钉在 `batch_queue` / `batch_scheduler` /
/// `initialization_phase` 的用例里，这里钉接线。
/// 启动时按房间配置排上的含房设计库还在队里时（`is_queued_startup_room`），它的行同样算带标记、记账时不算
/// 挂起；队里有这样的库（`has_queued_startup_room`）也把清单拨到运行。
#[test]
fn meta_rows_swept_before_the_startup_verdict_are_marked_startup_essential() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&source, concat!("fn ", "enqueue_discovered("), concat!("fn ", "sweep_holds_rows("));
    assert!(body.contains("self.increment.essential_startup_pending()"), "只在启动那一步出结论之前标: {body}");
    assert!(body.contains("aios_increment::essential::is_startup_must(startup_pending, found.phase)"), "只认 Meta 相的行: {body}");
    let enqueue = "self.increment.enqueue(&found, hold)";
    let mark = "self.increment.mark_startup_essential(found.dbnum)";
    assert_eq!(body.matches(enqueue).count(), 2, "两条入队路");
    assert_eq!(body.matches(mark).count(), 2, "两条入队路各标一次");
    let mut rest = body;
    for _ in 0..2 {
        let after = &rest[rest.find(enqueue).expect("入队")..];
        let marked = after.find(mark).expect("入队之后要标");
        assert!(!after[..marked].contains("let verb"), "标记紧跟在入队之后，中间不隔别的事: {}", &after[..marked]);
        rest = &after[enqueue.len()..];
    }
    assert!(!body.contains("self.increment.enqueue(&found, false)"), "不借真实触发那条路入队：那会给整个进程上弦: {body}");
    assert_eq!(body.matches("IncrementHost::adoption_for(&found, &outcome, hold && !(must || room_must))").count(), 2, "记账时带标记的行不算挂起");
    assert_eq!(
        body.matches("if startup_marked || self.increment.has_queued_startup_room() {").count(),
        2,
        "两条路都在有行标上或队里有启动房间库时把清单拨到运行"
    );
    assert_eq!(body.matches("self.increment.arm_phase();").count(), 2);
}

/// 再判一次 `batch_failure_parked`，命中的行剔出 `params`、记一条 blocker：两条 drain（running 分支与正常路）
/// 都成立；正常路的 blocker 随 `install_manifest` 进本轮清单。helper `park_blocker_before_enqueue` 由下面的行为测试覆盖。
#[test]
fn a_batch_parked_between_the_scan_and_the_enqueue_is_not_enqueued_a_second_time() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&source, concat!("fn ", "enqueue_discovered("), concat!("fn ", "sweep_holds_rows("));
    let guard = body.find("epoch_activation_guard();").expect("活动闸还在");
    let recheck = body.find("batch_failure_parked(").expect("入队前要复判 park");
    let gate = body.find("running_queue_row(&active_rows)").expect("running 闸还在");
    assert!(guard < recheck && recheck < gate, "复判要在活动闸内、running 闸之前，才能同时盖住闸后的两条 drain: {body}");
    assert_eq!(body.matches("batch_failure_parked(").count(), 1, "复判只许有闸前这一处，闸后两条 drain 里不得再留旧复判: {body}");
    // 闸前那段复判：命中记 blocker、剔出 params（不入队）。
    assert!(body[recheck..gate].contains("park_blocker_before_enqueue("), "命中 park 的行要记 blocker: {}", &body[recheck..gate]);
    let first_enqueue = body.find("self.increment.enqueue(&found, hold)").expect("running 分支仍要入队");
    assert!(recheck < first_enqueue, "running 分支的入队必须在复判之后: {body}");

    // 正常路：复判 → 装清单 → 入队，命中的 blocker 才进得了清单。
    // 活动 epoch（`merge_blockers` / `adopt_rows`），整面重扫才整份替换。两条路都
    // 必须在入队之前把本轮阻断记进协调器，否则命中的 park blocker 无处可去。
    let install = body.find(".install_manifest(epoch_id, phases, hold, phase_blockers);").expect("装清单");
    let normal_enqueue = install
        + body[install..].find("self.increment.enqueue(&found, hold)").expect("正常路入队");
    assert!(recheck < install && install < normal_enqueue, "正常路：复判要在装清单之前，命中的 blocker 才进得了清单: {body}");

    use aios_increment::{phase::PhaseCoordinator, DataPhase::Design};
    for merge in [false, true] {
        let mut phase = PhaseCoordinator::default();
        let epoch = phase.begin_discovery();
        let found = aios_increment::DiscoveredBatch {
            dbnum: 8000, project: "AMS".into(), phase: Design, db_type: "DESI".into(),
            intent: aios_increment::BatchIntent::ApplyWindow, epoch_id: epoch,
            applied_sesno: 725, file_latest_sesno: 727, previous_observed_sesno: 725,
            path: "ams8000_0001".into(), file_name: "ams8000_0001".into(),
            model_start_sesno: None, first_pending_sesno_time: None, file_latest_sesno_time: None,
            reinit_requested: false, regen_roots: vec![], catalogue_stamps: Default::default(),
        };
        let parked = aios_increment::ParkedVerdict {
            streak: 3, park_after: 3, cause: aios_increment::ParkCause::DataBatch,
            first_notice: false, end_sesno: 727, last_reason: "test".into(),
            first_at: String::new(), last_at: String::new(),
        };
        let blocker = super::super::park_blocker_before_enqueue("test", &found, &parked);
        assert_eq!(blocker.project.as_deref(), Some("AMS"));
        if merge {
            phase.install_manifest(epoch, [Design], false, []);
            phase.merge_blockers(epoch, [blocker]);
        } else {
            phase.install_manifest(epoch, [Design], false, [blocker]);
        }
        assert!(!phase.allows_dbnum(Design, epoch, Some(8000)));
        assert!(phase.allows_dbnum(Design, epoch, Some(7997)));
        assert_eq!(phase.lift_scoped_blockers(epoch, 7997), 0);
        assert_eq!(phase.lift_scoped_blockers(epoch, 8000), 1);
        assert!(phase.allows_dbnum(Design, epoch, Some(8000)));
    }
}

#[test]
fn a_meta_batch_in_backoff_is_not_enqueued_until_its_retry_is_due() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&source, concat!("fn ", "enqueue_discovered("), concat!("fn ", "sweep_holds_rows("));
    let query = concat!("batch_failure_", "backoff(");
    let park = body.find("batch_failure_parked(").expect("park 复判");
    let backoff = body.find(query).expect("入队前要复判退避");
    let gate = body.find("running_queue_row(&active_rows)").expect("running 闸还在");
    assert!(park < backoff && backoff < gate, "退避复判排在 park 复判之后、running 闸之前: {body}");
    assert_eq!(body.matches(query).count(), 1, "只判闸前这一处");
    assert!(body[backoff..gate].contains("backoff_blocker_before_enqueue("), "命中的行要记阻断: {}", &body[backoff..gate]);
    let helper = pin_slice(&source, concat!("fn ", "backoff_blocker_before_enqueue("), "\n}\n");
    assert!(helper.contains(".scoped_to(found.dbnum)"), "只挡本库，同相的兄弟库照常出队: {helper}");
    let blocker = helper.split_once("PhaseBlocker::new(").expect("阻断").1;
    assert!(!blocker.contains("left"), "阻断的话里不带还有几秒（按原话去重）: {blocker}");
    let running_arm = body[gate..].split_once("return;").expect("running 分支以 return 收口").0;
    let adopt = running_arm.find("self.increment.adopt_rows(active_epoch, adopted);").expect("并入路记账");
    let lift = running_arm.find("self.increment.lift_scoped_blockers(active_epoch, dbnum);").expect("running 分支重新排上的库要摘掉自己的旧阻断");
    assert!(adopt < lift, "先记账、后摘阻断：屏障由这一行接着撑: {running_arm}");

    let merge_arm = &body[gate..];
    let merge_adopt = merge_arm
        .find("self.increment.adopt_rows(epoch_id, adopted);")
        .expect("快道并入路记账");
    let merge_lift = merge_arm[merge_adopt..]
        .find("self.increment.lift_scoped_blockers(epoch_id, dbnum);");
    assert!(
        merge_lift.is_some(),
        "快道并入路记账之后必须摘掉重排库的旧 scoped 阻断: {}",
        &merge_arm[merge_adopt..]
    );
}

#[tokio::test]
async fn fast_path_re_enqueue_lifts_own_scoped_blocker_without_touching_other_dbnums() {
    use crate::runtime_exec::increment_host::{
        AppliedWatermark, DataPhase, Origin, PhaseBlocker,
    };

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.increment.set_watch_policy(vec![997_801], Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("fast_path_lift_scoped_blocker")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let desi_path =
        write_synthetic_sweep_db(&ams_dir, "ams997801_0001", 997_801, "DESI", 2, 256);
    let desi_size = std::fs::metadata(&desi_path).unwrap().len();
    db.query(format!(
        "CREATE dbnum_watermark:997801 SET dbnum = 997801, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams997801_0001', file_path = '{}', file_size = {desi_size}, \
         file_latest_sesno = 1, applied_sesno = 1, initialized = true, \
         confirmed_empty_baseline_sesno = 1, state_revision = 1;",
        crate::store_ops::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    let mut cleanup_state = crate::store_ops::dbnum_state::read_on(&db, 997_801)
        .await
        .unwrap()
        .expect("997801 watermark row seeded");
    cleanup_state.applied_sesno = 2;

    crate::e3d_direct::project_paths::record_watch_dir_owners(
        &crate::e3d_direct::project_paths::WatchDirPlan {
            projects: vec![crate::e3d_direct::project_paths::ProjectWatchDirs {
                project: "AvevaMarineSample".into(),
                root: Some(tmp.path().join("AvevaMarineSample")),
                db_dirs: vec![ams_dir.clone()],
                problem: None,
            }],
        },
    );

    let epoch = mgr.increment.begin_discovery();
    mgr.increment.install_manifest(
        epoch,
        [DataPhase::Design, DataPhase::Design],
        false,
        [],
    );
    mgr.increment.mark_phase_failed(
        epoch,
        PhaseBlocker::new(DataPhase::Design, "dbnum=997801 failed 727").scoped_to(997_801),
    );
    mgr.increment.mark_phase_failed(
        epoch,
        PhaseBlocker::new(DataPhase::Design, "dbnum=997802 failed").scoped_to(997_802),
    );
    assert!(!mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_801)));
    assert!(!mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_802)));

    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[997_801]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    let verdict = super::super::IncrementWatcher::new(&mgr)
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-fast-path-lift",
            1,
            vec![super::super::FetchedChangedFile {
                path: desi_path.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&desi_path),
                sesno: Some(Ok(2)),
            }],
        )
        .await
        .unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Done));
    assert_eq!(mgr.increment.initialization_snapshot().epoch_id, epoch);
    assert!(
        mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_801)),
        "快道重排 997801 后必须摘掉其旧 scoped blocker，否则会假阻塞至 300s 重扫"
    );
    assert!(
        !mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_802)),
        "其他 dbnum 的 scoped blocker 不得被连带摘除"
    );

    mgr.increment.mark_phase_failed(
        epoch,
        PhaseBlocker::new(
            DataPhase::Design,
            "dbnum=997801 stale scoped before already-covered",
        )
        .scoped_to(997_801),
    );
    assert!(!mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_801)));

    let queued_task_before = mgr
        .increment
        .snapshot()
        .into_iter()
        .find(|b| b.dbnum == 997_801)
        .map(|b| b.task_id)
        .expect("997801 必须仍在队列中");
    let design_total_before = mgr
        .increment
        .initialization_snapshot()
        .phases
        .get("design")
        .map(|p| p.total);

    let verdict_covered = super::super::IncrementWatcher::new(&mgr)
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-fast-path-lift-already-covered",
            1,
            vec![super::super::FetchedChangedFile {
                path: desi_path.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&desi_path),
                sesno: Some(Ok(2)),
            }],
        )
        .await
        .unwrap();
    assert!(matches!(verdict_covered, super::super::DirtySweepVerdict::Done));
    assert_eq!(mgr.increment.initialization_snapshot().epoch_id, epoch);
    assert_eq!(
        mgr.increment
            .snapshot()
            .into_iter()
            .find(|b| b.dbnum == 997_801)
            .map(|b| b.task_id),
        Some(queued_task_before),
        "AlreadyCovered 分支必须复用既有队列行 task_id"
    );
    assert_eq!(
        mgr.increment
            .initialization_snapshot()
            .phases
            .get("design")
            .map(|p| p.total),
        design_total_before,
        "已在活动 epoch 中的 AlreadyCovered 行不得重复记入 phases.total"
    );
    assert!(
        mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_801)),
        "AlreadyCovered 分支同样必须摘掉该库残留的 scoped blocker"
    );
    assert!(
        !mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_802)),
        "AlreadyCovered 分支不得误摘其他 dbnum 的 scoped blocker"
    );

    if let Some(batch) = mgr
        .increment
        .snapshot()
        .into_iter()
        .find(|b| b.dbnum == cleanup_state.dbnum)
    {
        let watermark = AppliedWatermark {
            dbnum: cleanup_state.dbnum,
            initialized: cleanup_state.initialized,
            owner_project: cleanup_state.owner_project,
            db_type: cleanup_state.db_type,
            file_path: cleanup_state.file_path,
            applied_sesno: cleanup_state.applied_sesno,
        };
        let _ = mgr.increment.retire_covered_window(&batch.task_id, &watermark);
    }
    assert!(
        mgr.increment
            .snapshot()
            .iter()
            .all(|b| b.dbnum != 997_801),
        "测试收尾必须清掉队列里的新建 997801 批次"
    );
}

#[tokio::test]
async fn already_covered_over_epoch_zero_queued_row_adopts_into_active_epoch_before_lifting_scoped_blocker() {
    use crate::store_ops::dbnum_state::DbnumState;
    use crate::runtime_exec::increment_host::{
        BatchIntent, DataPhase, DiscoveredBatch, Origin, PhaseBlocker,
    };

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.increment.set_watch_policy(vec![997_803], Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("adopt_epoch_zero_queued_row")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let desi_path =
        write_synthetic_sweep_db(&ams_dir, "ams997803_0001", 997_803, "DESI", 2, 256);
    let desi_size = std::fs::metadata(&desi_path).unwrap().len();
    db.query(format!(
        "CREATE dbnum_watermark:997803 SET dbnum = 997803, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams997803_0001', file_path = '{}', file_size = {desi_size}, \
         file_latest_sesno = 1, applied_sesno = 1, initialized = true, \
         confirmed_empty_baseline_sesno = 1, state_revision = 1;",
        crate::store_ops::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    let epoch = mgr.increment.begin_discovery();
    mgr.increment.install_manifest(epoch, [DataPhase::Design], false, []);
    mgr.increment.mark_phase_failed(
        epoch,
        PhaseBlocker::new(DataPhase::Design, "dbnum=997803 failed earlier").scoped_to(997_803),
    );
    mgr.increment.reconcile_pending(epoch, []);

    // 后台ModelOnly 以 epoch_id=0 排队（reconcile_pending 后清单上暂无挂账行，仅剩 997803 的 scoped blocker）。
    mgr.increment.enqueue(
        &DiscoveredBatch {
            project: "AvevaMarineSample".into(),
            dbnum: 997_803,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(1),
            path: desi_path.clone(),
            file_name: "ams997803_0001".into(),
            applied_sesno: 1,
            file_latest_sesno: 2,
            previous_observed_sesno: 1,
            first_pending_sesno_time: None,
            file_latest_sesno_time: None,
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: BTreeMap::new(),
        },
        false,
    );
    assert!(!mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_803)));

    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[997_803]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    let verdict = super::super::IncrementWatcher::new(&mgr)
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-adopt-epoch0-row",
            1,
            vec![super::super::FetchedChangedFile {
                path: desi_path.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&desi_path),
                sesno: Some(Ok(2)),
            }],
        )
        .await
        .unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Done));
    let snap = mgr.increment.initialization_snapshot();
    assert_eq!(snap.epoch_id, epoch);
    assert!(
        !snap.data_ready,
        "将 epoch=0 的排队行迁入活动 epoch 后，摘除阻断前必须先记 pending，不得假绿 data_ready: {snap:?}"
    );
    assert!(
        snap.phases.get("design").is_some_and(|p| p.pending >= 1),
        "迁入的活动行必须计入 design.pending: {:?}",
        snap.phases
    );
    assert!(
        mgr.increment.allows_dbnum(DataPhase::Design, epoch, Some(997_803)),
        "记账后应摘除 997803 自己的 scoped blocker 使该行可出队"
    );
}

#[test]
fn native_events_explicit_bool_parser_stays_fail_closed() {
    assert!(!super::super::parse_native_events_flag(None));
    assert!(!super::super::parse_native_events_flag(Some("")));
    assert!(!super::super::parse_native_events_flag(Some("   ")));
    assert!(!super::super::parse_native_events_flag(Some("unrecognized")));
    assert!(!super::super::parse_native_events_flag(Some("enabled")));
    assert!(!super::super::parse_native_events_flag(Some("disabled")));
    for enabled in ["1", "true", "TRUE", "on", "yes", " Yes "] {
        assert!(super::super::parse_native_events_flag(Some(enabled)), "{enabled} 应当开启原生事件监控");
    }
    for disabled in ["0", "false", "FALSE", "off", "no", " Off "] {
        assert!(!super::super::parse_native_events_flag(Some(disabled)), "{disabled} 应当关闭原生事件监控");
    }
}

#[test]
fn settle_ms_and_header_probe_secs_parse_with_safe_defaults_and_bounds() {
    assert_eq!(super::super::parse_watch_settle_ms(None), super::super::DEFAULT_WATCH_SETTLE_MS);
    assert_eq!(super::super::parse_watch_settle_ms(Some("bad")), super::super::DEFAULT_WATCH_SETTLE_MS);
    assert_eq!(super::super::parse_watch_settle_ms(Some("0")), 0);
    assert_eq!(super::super::parse_watch_settle_ms(Some(" 450 ")), 450);
    assert_eq!(super::super::parse_watch_settle_ms(Some("99999")), super::super::MAX_WATCH_SETTLE_MS);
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

#[tokio::test]
async fn native_policy_auto_selects_existing_local_dirs_and_honours_explicit_flags() {
    let temp = tempfile::tempdir().unwrap();
    let local = temp.path().join("ams000");
    std::fs::create_dir(&local).unwrap();
    let file = temp.path().join("ams8000_0001");
    std::fs::write(&file, []).unwrap();
    let dirs = vec![local.clone(), temp.path().join("missing"), file];
    for raw in [None, Some("auto"), Some(" AuTo ")] {
        assert_eq!(NativePolicy::parse(raw), NativePolicy::Local);
    }
    for raw in ["", "off", "0", "false", "unknown"] {
        let policy = NativePolicy::parse(Some(raw));
        assert_eq!(policy, NativePolicy::Off);
        assert!(policy.targets(&dirs).await.is_empty());
    }
    let force = NativePolicy::parse(Some("ON"));
    assert_eq!(force, NativePolicy::All);
    assert_eq!(force.targets(&dirs).await, dirs);
    let chosen = NativePolicy::Local.targets(&dirs).await;
    assert!(!chosen.contains(&dirs[1]));
    assert!(!chosen.contains(&dirs[2]));
    #[cfg(windows)]
    {
        assert_eq!(chosen, [local.clone()]);
        let network = [PathBuf::from(r"\\host\share\ams000"), PathBuf::from(r"\\?\UNC\host\share\ams000")];
        assert!(NativePolicy::Local.targets(&network).await.is_empty());
    }
    std::fs::remove_dir(&local).unwrap();
    assert!(NativePolicy::Local.targets(&dirs).await.is_empty());
    std::fs::create_dir(&local).unwrap();
    assert_eq!(NativePolicy::Local.targets(&dirs).await, chosen);
}

#[test]
fn only_local_batches_take_the_short_gap_including_when_a_share_joins_during_settle() {
    use std::time::Duration;
    let dirs = [PathBuf::from("local/ams000")];
    let pacing = SweepPacing::new(NativePolicy::Local, &dirs, None);
    let mut pending = WatchPendingNotes::default();
    let mut gate = WatchSweepGate::default();
    let first = Instant::now();
    let short = Duration::from_secs(1);
    let normal = Duration::from_secs(5);
    let paths = [dirs[0].join("ams8000_0001")];
    pending.note_paths(&paths);
    assert_eq!(pacing.gap(&pending), short);
    assert_eq!(SweepPacing::new(NativePolicy::All, &dirs, None).gap(&pending), normal);
    assert_eq!(SweepPacing::new(NativePolicy::Off, &dirs, None).gap(&pending), normal);
    gate.mark_dirty();
    assert!(gate.take_due(first, pacing.gap(&pending)));
    gate.mark_dirty();
    assert_eq!(gate.wait_until_due(first + short, pacing.gap(&pending)), Some(Duration::ZERO));
    pending.note_paths(&[PathBuf::from("share/acp000/acp7000_0001")]);
    assert_eq!(pacing.gap(&pending), normal);
    assert!(!gate.take_due(first + short, pacing.gap(&pending)));
    assert!(gate.take_due(first + normal, pacing.gap(&pending)));
    assert_eq!(pending.paths.len(), 2);
    for secs in [0, 2, 11] {
        assert_eq!(SweepPacing::new(NativePolicy::Local, &dirs, Some(secs)).gap(&pending), Duration::from_secs(secs));
    }
    pending.paths.clear();
    pending.note_paths(&paths);
    pending.rescan = true;
    assert_eq!(pacing.gap(&pending), normal);
}

#[test]
fn watch_burst_overflow_across_callback_and_settle_is_not_silent() {
    let paths: Vec<_> = (0..=WatchPendingNotes::MAX_PATHS)
        .map(|n| PathBuf::from(format!("ams{n}_0001")))
        .collect();
    let mut notes = WatchPendingNotes::default();
    notes.note_paths(&paths[..WatchPendingNotes::MAX_PATHS]);
    notes.note_paths(&paths[..2]);
    assert!(!notes.rescan, "重复事件不溢出");
    let mut later = WatchPendingNotes::default();
    later.note_paths(&paths[WatchPendingNotes::MAX_PATHS..]);
    notes.merge(later, &HashSet::new());
    assert!(notes.rescan);
    assert_eq!(notes.paths.len(), WatchPendingNotes::MAX_PATHS);
    let mut burst = WatchPendingNotes::default();
    burst.note_paths(&paths);
    let mut next = WatchPendingNotes::default();
    next.merge(burst, &HashSet::new());
    assert!(next.rescan);
    let _ = std::mem::take(&mut next);
    assert!(!next.has_changes());
}

#[test]
fn native_rescan_without_paths_wakes_consumer_and_write_close_preserves_last_save() {
    use notify::{Event, EventKind, event::{AccessKind, AccessMode, Flag}};
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let notes = std::sync::Mutex::new(WatchPendingNotes::default());
    handle_watch_event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)), &notes, &tx, None);
    assert_eq!(rx.try_recv(), Ok(()));
    let overflow = drain_watch_signals_and_notes(&mut rx, &notes);
    assert!(overflow.rescan && overflow.has_changes() && overflow.paths.is_empty());
    let path = PathBuf::from("ams8000_0001");
    let close = |mode| Event::new(EventKind::Access(AccessKind::Close(mode))).add_path(path.clone());
    handle_watch_event(Ok(close(AccessMode::Read)), &notes, &tx, None);
    assert!(rx.try_recv().is_err());
    handle_watch_event(Ok(close(AccessMode::Write)), &notes, &tx, None);
    handle_watch_event(Ok(close(AccessMode::Write)), &notes, &tx, None);
    assert_eq!(rx.try_recv(), Ok(()));
    let saved = drain_watch_signals_and_notes(&mut rx, &notes);
    assert_eq!(saved.paths, BTreeSet::from([path]));
    assert!(!saved.rescan);
}

#[test]
fn the_shared_watcher_callback_is_non_blocking() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../watch_helpers.rs"));
    let body = pin_slice(&src, concat!("fn ", "handle_watch_event("), concat!("fn ", "build_native_watcher("));
    assert!(!body.contains(concat!("block_", "on(")), "原生 watcher 回调不得阻塞");
    assert!(body.contains(concat!("try_", "send(())")), "原生 watcher 回调只能非阻塞 try_send(())");
    assert!(body.contains("is_candidate_db_file("), "原生 watcher 回调必须共用候选库文件门控");
}

#[tokio::test]
async fn build_native_watcher_filters_non_candidates_and_fires_on_candidate_write() {
    use notify::{RecursiveMode, Watcher};
    use std::sync::Arc;
    use std::time::Duration;
    let temp = tempfile::tempdir().expect("create tempdir");
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = Arc::new(std::sync::Mutex::new(super::super::WatchPendingNotes::default()));
    let mut nw = super::super::build_native_watcher(signal_tx, Arc::clone(&notes)).expect("create native watcher");
    nw.watch(temp.path(), RecursiveMode::NonRecursive).expect("watch tempdir");
    std::fs::write(temp.path().join("debug.log"), b"ignored").expect("write log");
    std::fs::write(temp.path().join("ams8000_0001 copy"), b"ignored copy").expect("write manual copy");
    tokio::time::sleep(Duration::from_millis(200)).await;
    {
        let pending = notes.lock().unwrap();
        assert!(pending.paths.is_empty(), "非候选文件不应进入待处理路径: {:?}", pending.paths);
    }
    assert!(signal_rx.try_recv().is_err(), "非候选文件不应触发 signal_rx 唤醒");
    let candidate = temp.path().join("ams8000_0001");
    std::fs::write(&candidate, b"candidate-payload").expect("write candidate");
    let recv = tokio::time::timeout(Duration::from_secs(5), signal_rx.recv())
        .await.expect("timed out waiting for native watcher event");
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
fn handle_watch_event_ignores_watched_directory_self_events() {
    use notify::{ Event, EventKind, event::{MetadataKind, ModifyKind}, };
    use std::sync::RwLock;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    let db_file = ams_dir.join("ams7998_0001");
    let watched_keys = RwLock::new(super::super::watched_dir_key_set(std::slice::from_ref(&ams_dir)));
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = std::sync::Mutex::new(super::super::WatchPendingNotes::default());

    // Event containing ONLY the watched directory `ams000` must not enqueue or signal.
    let dir_only_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))).add_path(ams_dir.clone());
    super::super::handle_watch_event(Ok(dir_only_event), &notes, &signal_tx, Some(&watched_keys));
    assert!(notes.lock().unwrap().paths.is_empty());
    assert!(signal_rx.try_recv().is_err());

    // Event containing both `ams000` and `ams7998_0001` must keep only `ams7998_0001`.
    let mixed_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
        .add_path(ams_dir).add_path(db_file.clone());
    super::super::handle_watch_event(Ok(mixed_event), &notes, &signal_tx, Some(&watched_keys));
    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert_eq!(drained.paths, BTreeSet::from([db_file]));
}

#[cfg(feature = "collab_relay")]
#[test]
fn native_watch_skips_a_file_while_its_landing_window_is_open() {
    use notify::{ Event, EventKind, event::{MetadataKind, ModifyKind}, };
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("ams8000_0001");
    let raw = file.to_string_lossy().replace('/', "\\");
    let begun = PathBuf::from(format!(r"\\?\{}", raw.to_ascii_uppercase()));
    let guard = crate::relay::landing::WindowGuard::open(&begun);
    assert!(crate::relay::landing::is_active(&file));
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    let notes = std::sync::Mutex::new(super::super::WatchPendingNotes::default());
    let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))).add_path(file.clone());
    super::super::handle_watch_event(Ok(event), &notes, &signal_tx, None);
    assert!(notes.lock().unwrap().paths.is_empty(), "落盘窗口内不入队");
    assert!(signal_rx.try_recv().is_err());
    drop(guard);
    assert!(!crate::relay::landing::is_active(&file));
    let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))).add_path(file.clone());
    super::super::handle_watch_event(Ok(event), &notes, &signal_tx, None);
    let drained = super::super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
    assert_eq!(drained.paths, std::collections::BTreeSet::from([file]));
}

#[test]
fn a_full_watcher_buffer_marks_only_distinct_overflow_and_clears_on_take() {
    use super::super::WatchPendingNotes;
    let paths: Vec<_> = (0..1000).map(|i| std::path::PathBuf::from(format!("ams{i}_0001"))).collect();
    let mut pending = WatchPendingNotes::default();
    pending.note_paths(&paths[..64]);
    pending.note_paths(&paths[..64]);
    assert!(!pending.rescan);
    pending.note_paths(&paths[64..65]);
    assert!(std::mem::take(&mut pending).rescan);
    assert!(!pending.rescan);
    pending.note_paths(&paths);
    assert!(pending.rescan);
    assert_eq!(pending.paths.len(), WatchPendingNotes::MAX_PATHS);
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
    assert!(signal_rx.try_recv().is_err(), "drain 必须同时排空已有 signal_rx token");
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
    use crate::runtime_exec::increment_host::{IncrementHost, Origin};
    let increment = IncrementHost::for_tests();
    increment.set_watch_policy(vec![8000], Origin::Config);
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
    let mut state = super::super::HeaderProbeState::default();
    let picked = super::super::select_header_probe_targets(
        &mut state,
        &increment,
        &candidates,
        &[hot_dir.clone()],
        super::super::MAX_HEADER_PROBE_PATHS,
    );
    let picked_paths: Vec<PathBuf> = picked.into_iter().map(|(p, _, _)| p).collect();
    assert_eq!(picked_paths, vec![hot_dir.join("ams8000_0001"), hot_dir.join("amssys")]);
    assert!(super::super::watch_scope_admits(&increment, "DESI", 8000));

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
    increment.set_watch_policy(Vec::new(), Origin::Config);
    let capped = super::super::select_header_probe_targets(&mut state, &increment, &candidates, &[hot_dir], super::super::MAX_HEADER_PROBE_PATHS);
    assert_eq!(capped.len(), super::super::MAX_HEADER_PROBE_PATHS);
}

#[test]
fn probe_rotates_across_tiers_and_survives_failures_and_directory_changes() {
    use crate::runtime_exec::increment_host::IncrementHost;
    use super::super::{CachedProbeCandidate, HeaderProbeState, select_header_probe_targets};
    let host = IncrementHost::for_tests();
    let dirs = [PathBuf::from("/share/ams000")];
    for count in [10usize, 32, 41, 100, 1000] {
        let mut state = HeaderProbeState::default();
        let mut candidates: BTreeMap<_, _> = (0..count).map(|i| {
            (dirs[0].join(format!("db{i}")), CachedProbeCandidate {
                db_type: if i + 1 == count { "SYST" } else { "DESI" }.into(),
                db_no: 7000 + i as u32, in_scope: true, sesno: Some(1), rev: 1,
            })
        }).collect();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..count.div_ceil(32) {
            let batch = select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32);
            assert_eq!(batch.len(), count.min(32));
            assert_eq!(batch.iter().map(|r| &r.0).collect::<std::collections::HashSet<_>>().len(), batch.len());
            for (path, _, rev) in batch {
                seen.insert(path.clone());
                state.sync_from_cached(&path, 1, rev);
                state.apply_probe_results(vec![(path, Err("offline".into()))]);
            }
        }
        assert_eq!(seen.len(), count);
        // 从任意相位连续取多轮。每个库每两次被选中的间隔均受预算约束。
        let mut last = BTreeMap::new();
        let mut max_gap = 0;
        for round in 0..(3 * count.div_ceil(32)) {
            for (path, _, _) in select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32) {
                if let Some(prev) = last.insert(path, round) {
                    max_gap = max_gap.max(round - prev);
                }
            }
        }
        assert_eq!(last.len(), count);
        assert_eq!(max_gap, count.div_ceil(32));
        eprintln!("[header-probe] candidates={count} max_gap_rounds={max_gap}");
        let old = dirs[0].join("db0");
        let new = dirs[0].join("replaced");
        let mut v = candidates.remove(&old).unwrap();
        v.rev = 2;
        candidates.insert(new.clone(), v);
        let next = (0..count.div_ceil(32)).flat_map(|_| {
            select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32)
        }).collect::<Vec<_>>();
        assert!(next.iter().any(|r| r.0 == new && r.2 == 2));
        assert!(!state.last_sesnos.contains_key(&old));
        assert!(select_header_probe_targets(&mut state, &host, &candidates, &[], 32).is_empty());
        assert!(state.last_sesnos.is_empty());
    }
}

#[test]
fn probe_resumes_after_empty_round_and_rejects_late_or_removed_candidates() {
    use super::super::{CachedProbeCandidate, HeaderProbeState, select_header_probe_targets};
    let host = crate::runtime_exec::increment_host::IncrementHost::for_tests();
    let dirs = [PathBuf::from("share")];
    let path = |id| dirs[0].join(format!("db{id:02}"));
    let mut candidates: BTreeMap<_, _> = (1..=41u32).map(|id| (path(id), CachedProbeCandidate {
        db_type: "DESI".into(), db_no: 7000 + id, in_scope: true, sesno: Some(5), rev: 1,
    })).collect();
    let mut state = HeaderProbeState::default();
    let first = select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32);
    assert_eq!(first.last().unwrap().0, path(32));
    state.sync_from_cached(&path(1), 5, 1);
    for _ in 0..2 {
        assert!(select_header_probe_targets(&mut state, &host, &candidates, &[], 32).is_empty());
        assert!(state.last_sesnos.is_empty());
    }
    let next = select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32);
    let expected: Vec<_> = (33..=41).chain(1..=23).map(path).collect();
    assert_eq!(next.iter().map(|row| row.0.clone()).collect::<Vec<_>>(), expected);
    candidates.remove(&path(33));
    candidates.get_mut(&path(34)).unwrap().rev = 2;
    state.sync_from_cached(&path(34), 9, 2);
    let heads = [
        (path(33), Ok(6)), (path(34), Ok(6)), (path(35), Ok(6)), (path(36), Err("offline".into())),
    ].into_iter().collect();
    assert_eq!(state.finish_round(next, heads, &candidates), vec![path(35)]);
    assert!(!state.last_sesnos.contains_key(&path(33)));
    assert_eq!(state.last_sesnos[&path(34)], (9, 2));
    assert_eq!(state.last_sesnos[&path(36)], (5, 1));
    let following = select_header_probe_targets(&mut state, &host, &candidates, &dirs, 32);
    assert_eq!(following[0].0, path(24));
}

#[tokio::test]
async fn header_probe_detects_changed_sesno_without_directory_rescan() {
    fn word0(dbno: u32, extent: u32) -> u32 { (dbno & 0x1FFF) | ((extent & 0x1FFF) << 13) | ((dbno & 0x3E000) << 13) }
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
    let results1: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()]).await.into_iter().collect();
    assert!(state.apply_probe_results(results1).is_empty());
    std::fs::write(&db_path, synthetic_db(8000, 11)).expect("write sesno 11");
    let results2: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()]).await.into_iter().collect();
    assert_eq!(state.apply_probe_results(results2), vec![db_path.clone()]);
    let results3: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()]).await.into_iter().collect();
    assert!(state.apply_probe_results(results3).is_empty());
    std::fs::write(&db_path, synthetic_db(8000, 12)).expect("write sesno 12");
    state.sync_from_cached(&db_path, 12, 5);
    let results4: Vec<_> = super::super::prefetch_latest_sesnos(vec![db_path.clone()]).await.into_iter().collect();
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
    let mut nw = super::super::build_native_watcher(signal_tx, Arc::clone(&notes)).expect("create native watcher");
    let mut native_mounted = super::super::MountState::new();
    assert!(native_mounted.mount(&mut nw, &dirs).is_empty());
    assert!(native_mounted.contains(&watched));
    std::fs::remove_dir_all(&watched).expect("drop watched dir");
    super::super::IncrementWatcher::new(&mgr).sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
    assert!(!native_mounted.contains(&watched));
    std::fs::create_dir_all(&watched).expect("recreate watched dir");
    super::super::IncrementWatcher::new(&mgr).sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
    assert!(native_mounted.contains(&watched));
    std::fs::write(watched.join("ams8000_0001"), b"recovered-payload").expect("write after remount");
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
    assert!(saw_file, "重挂后的 RecommendedWatcher 应恢复捕获候选库文件: {seen:?}");
}
