use super::freshness::{
    judge_generation_roots_cache_current_with, meta_library_is_vacuously_current,
};
use super::reconcile::{
    CATALOGUE_CASCADE_SEED_CAP, CatalogueReconcileState, ReconcileCoordinator,
    StaleCatalogueWindow, cascade_stale_catalogue_windows, observe_catalogue_files_in,
    request_reconcile_run_with, split_catalogue_seeds,
};
use super::*;
use crate::e3d_direct::cata_cascade_window::CatalogueWindowReportExt;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use aios_core::RefnoEnum;
use crate::runtime_exec::increment_host::IncrementHost;

    #[test]
    fn stale_catalogue_windows_reach_both_exits_and_the_banner() {
        // 这棵树 CRLF / LF 混用，`include_str!` 原样带回来；探针按 LF 写，先归一。
        let source = include_str!("reconcile.rs").replace("\r\n", "\n");
        // `inner` 自 S5a 起住在 `startup_reconcile.rs`；目录版本核对本体还在本文件。
        let startup = include_str!("../../runtime_exec/startup_reconcile.rs").replace("\r\n", "\n");
        let inner = startup
            .split_once("async fn reconcile_model_coverage_at_startup_inner(")
            .expect("inner exists").1;
        for (probe, why) in [
            ("windows: catalogue_windows,", "从核对结果里解构出来"),
            (
                "coverage.reconcile.catalogue_windows = catalogue_windows;",
                "gen_root 无凭证的早退出口也要带上它",
            ),
            (
                "unreadable_catalogue_dbnums: unreadable_catalogue,\n        catalogue_windows,",
                "正常出口的结果结构里紧跟目录那三格",
            ),
        ] {
            assert!(inner.contains(probe), "{why}: 找不到 {probe:?}");
        }
        assert!(
            inner.contains("println!(\"  {}\", window.banner_line());"),
            "每个过期库的窗口要在横幅上占一行"
        );
        let reconcile = source
            .split_once("async fn reconcile_catalogue_versions(")
            .expect("reconcile exists")
            .1
            .split_once("fn collect_stale_catalogue_windows(")
            .expect("collector follows").0;
        assert!(
            reconcile.contains("let spans: Vec<(u32, u32, u32, Option<PathBuf>)> = stale"),
            "只对过期库收窗，S/T 各取记在案与这组读的那份文件最新（GitHub #47）: {reconcile}"
        );
        assert!(
            reconcile.contains("group_libraries_by_catalogue_files(")
                && !reconcile.contains("source::latest_source_version(dbnum)"),
            "过期判据按设计库真读的那份文件比，不拿 MDB 声明那份比（GitHub #47）: {reconcile}"
        );
        assert!(
            reconcile.contains("spawn_blocking(move || collect_stale_catalogue_windows(&spans))"),
            "收窗是文件 I/O，必须在阻塞任务里"
        );
    }

    fn stale_window(
        dbnum: u32,
        changes: usize,
        truncated: Option<usize>,
        error: Option<&str>,
    ) -> StaleCatalogueWindow {
        use crate::e3d_direct::cata_cascade_window::{
            CatalogueChange, CatalogueChangeKind, CatalogueWindow, CatalogueWindowReport,
        };
        if let Some(error) = error {
            return StaleCatalogueWindow {
                report: CatalogueWindowReport::failed(dbnum, 1, 2, error.to_string()),
                window: None,
            };
        }
        let window = CatalogueWindow {
            dbnum,
            base_sesno: 1,
            target_sesno: 2,
            changes: (0..changes)
                .map(|seq| CatalogueChange {
                    refno: format!("{dbnum}/{seq}"),
                    key: (dbnum, seq as u32),
                    kind: if seq % 3 == 0 {
                        CatalogueChangeKind::Added
                    } else if seq % 3 == 1 {
                        CatalogueChangeKind::Modified
                    } else {
                        CatalogueChangeKind::Deleted
                    },
                    noun: (seq % 2 == 0).then(|| "SCOM".to_string()),
                    owner: None,
                })
                .collect(),
            relocated_only: 0,
            unreadable_records: 0,
            truncated_candidates: truncated,
            reference_tables: vec!["CATR".into()],
        };
        StaleCatalogueWindow { report: CatalogueWindowReport::from_window(&window), window: Some(window), }
    }

    /// P3 护栏（2026-09-06 计划）：收不了 / 导入级 / 超阈的窗口退化并各说各的原因，其余窗口的
    #[test]
    fn catalogue_seeds_split_degraded_windows_from_seeds() {
        let collected = vec![
            stale_window(7000, 3, None, None),
            stale_window(7001, 0, None, Some("session 1 is not on the chain")),
            stale_window(7002, 0, Some(48_213), None),
            stale_window(7003, CATALOGUE_CASCADE_SEED_CAP + 1, None, None),
            stale_window(7004, CATALOGUE_CASCADE_SEED_CAP, None, None),
        ];
        let (seeds, degraded) = split_catalogue_seeds(&collected);
        assert_eq!(seeds.len(), 3 + CATALOGUE_CASCADE_SEED_CAP);
        assert!(seeds.iter().all(|seed| {
            let dbnum = seed.refno.dbno();
            dbnum == 7000 || dbnum == 7004
        }));
        let odd = |n: usize| (0..n).filter(|seq| seq % 2 == 1).count();
        assert_eq!(
            seeds.iter().filter(|seed| seed.noun.is_none()).count(),
            odd(3) + odd(CATALOGUE_CASCADE_SEED_CAP),
            "读不出 noun 的种子照收，闭包会再读记录头"
        );
        assert_eq!(
            degraded.keys().copied().collect::<Vec<_>>(),
            vec![7001, 7002, 7003]
        );
        assert!(degraded[&7001].contains("收不了"), "{}", degraded[&7001]);
        assert!(degraded[&7001].contains("not on the chain"));
        assert!(degraded[&7002].contains("48213 个"), "{}", degraded[&7002]);
        assert!(degraded[&7002].contains("导入级窗口"));
        assert!(
            degraded[&7003].contains("变动目录件 51 个"),
            "{}",
            degraded[&7003]
        );
        assert!(degraded[&7003].contains("阈值 50"));
    }

    /// 没有过期库就没有反查——`None`，而不是一份全 0 的回执（`/health` 上 `null` 与 0 是两句话）。
    #[tokio::test]
    async fn no_stale_catalogue_means_no_cascade_report() {
        let increment = IncrementHost::for_tests();
        assert!(
            cascade_stale_catalogue_windows(
                &increment,
                &[],
                &CatalogueFileOverrides::new(),
                &BTreeMap::new()
            )
            .await
            .is_none()
        );
    }

    /// 「落款仍在旧目录上」的过滤器（ADR-079：库级）真跑一遍：水位行上 `model_catalogue_sessions`
    /// 记着 `dbnum = X 且 session < T` 的设计库进名单；落款已到 T 的、记的是别的目录库的、没有落款的都不进。
    /// GitHub #47：设计库按「生成真读的目录文件」分组——AMS `/ALL` 的形状：ACP 的库读 `acp7000`、AMS 的库读
    /// `ams7355`，MDB 声明的是 `ams7000` / `aps7355`；全按声明读的库（SCB）自成一组、覆盖表为空。
    #[test]
    fn libraries_group_by_the_catalogue_files_their_generation_reads() {
        let file = |name: &str| PathBuf::from(format!(r"D:\proj\{name}"));
        let libraries = BTreeMap::from([
            (7015, BTreeMap::from([(7000, 272), (7355, 15)])),
            (7022, BTreeMap::from([(7000, 272)])),
            (8000, BTreeMap::from([(7000, 274), (7355, 15)])),
            (6003, BTreeMap::from([(7000, 274), (7016, 3)])),
        ]);
        let declared = |catalogue: u32| match catalogue {
            7000 => Some(file("ams7000_0001")),
            7355 => Some(file("aps7355_0001")),
            _ => None,
        };
        let file_for = |library: u32, catalogue: u32| match (library, catalogue) {
            (7015 | 7022, 7000) => Some(file("acp7000_0001")),
            (8000, 7355) => Some(file("ams7355_0001")),
            (6003, 7000) => Some(PathBuf::from(r"d:\PROJ\AMS7000_0001")),
            (_, 7016) => None,
            (_, catalogue) => declared(catalogue),
        };
        let groups = group_libraries_by_catalogue_files(&libraries, file_for, declared);
        let shape: Vec<(Vec<(u32, PathBuf)>, Vec<u32>)> = groups
            .iter()
            .map(|(overrides, members)| {
                (
                    overrides
                        .iter()
                        .map(|(dbnum, path)| (*dbnum, path.clone()))
                        .collect(),
                    members.keys().copied().collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (vec![], vec![6003]),
                (vec![(7000, file("acp7000_0001"))], vec![7015, 7022]),
                (vec![(7355, file("ams7355_0001"))], vec![8000]),
            ]
        );
        // 分组之后每组各取最旧：ACP 那组的 7000 是 272、不再把 AMS / SCB 的 274 拖成「落在旧目录上」。
        assert_eq!(
            oldest_catalogue_sessions(&groups[&CatalogueFileOverrides::new()]),
            BTreeMap::from([(7000, 274), (7016, 3)])
        );
        let acp = CatalogueFileOverrides::from([(7000, file("acp7000_0001"))]);
        assert_eq!(
            oldest_catalogue_sessions(&groups[&acp]),
            BTreeMap::from([(7000, 272), (7355, 15)])
        );
    }

    #[test]
    fn grouped_reconcile_parts_merge_into_one_report() {
        use crate::e3d_direct::cata_cascade_window::CatalogueWindowReport;
        use crate::model_domain::reverse_reference::CatalogueCascadeReport;
        let mut merged = CatalogueReconcile::default();
        merged.absorb(CatalogueReconcile {
            stale: vec![7000],
            unreadable: 1,
            unreadable_dbnums: BTreeSet::from([7016]),
            windows: vec![CatalogueWindowReport::failed(7000, 272, 274, "a".into())],
            cascade: Some(CatalogueCascadeReport {
                seeds: 2,
                enqueued: BTreeMap::from([(7015, 3)]),
                stamp_only: vec![7022],
                ..CatalogueCascadeReport::default()
            }),
            behind_out_of_scope: vec![7997],
            ..CatalogueReconcile::default()
        });
        merged.absorb(CatalogueReconcile {
            stale: vec![7355, 7000],
            unreadable: 1,
            unreadable_dbnums: BTreeSet::from([7016]),
            windows: vec![CatalogueWindowReport::failed(7355, 14, 15, "b".into())],
            cascade: Some(CatalogueCascadeReport {
                seeds: 1,
                enqueued: BTreeMap::from([(8000, 4), (7015, 1)]),
                error: Some("x".into()),
                ..CatalogueCascadeReport::default()
            }),
            behind_out_of_scope: vec![7997, 7333],
            ..CatalogueReconcile::default()
        });
        assert_eq!(merged.stale, vec![7000, 7355]);
        assert_eq!(merged.behind_out_of_scope, vec![7333, 7997]);
        assert_eq!(merged.unreadable, 1, "两组都读不到 7016，只算一个库");
        assert_eq!(merged.windows.len(), 2);
        let cascade = merged.cascade.expect("cascade merged");
        assert_eq!(cascade.seeds, 3);
        assert_eq!(cascade.enqueued, BTreeMap::from([(7015, 4), (8000, 4)]));
        assert_eq!(cascade.stamp_only, vec![7022]);
        assert_eq!(cascade.error.as_deref(), Some("x"));
    }

    #[test]
    fn catalogue_stamps_split_by_watch_scope_and_only_behind_outsiders_are_named() {
        let libraries = BTreeMap::from([
            (7997, BTreeMap::from([(5052, 189), (7000, 274)])),
            (8000, BTreeMap::from([(7000, 274)])),
            (7333, BTreeMap::from([(7320, 306)])),
            (250705, BTreeMap::from([(250700, 23)])),
        ]);
        let (inside, outside) =
            split_libraries_by_watch_scope(libraries.clone(), |dbnum| matches!(dbnum, 7998 | 8000));
        assert_eq!(inside.keys().copied().collect::<Vec<_>>(), vec![8000]);
        assert_eq!(
            outside.keys().copied().collect::<Vec<_>>(),
            vec![7333, 7997, 250705]
        );
        let (all, none) = split_libraries_by_watch_scope(libraries.clone(), |_| true);
        assert_eq!(all, libraries);
        assert!(none.is_empty());
        // 7997 的 5052 落款 189 < 文件 190 → 落后；7333 追平；250705 的目录读不到 → 未知。
        let latest = |library: u32, catalogue: u32| match (library, catalogue) {
            (7997, 5052) => Some(190),
            (7997, 7000) => Some(274),
            (7333, 7320) => Some(306),
            (250705, 250700) => None,
            _ => unreachable!("{library}/{catalogue} 不在域外名单上"),
        };
        assert_eq!(libraries_behind_any_catalogue(&outside, latest), vec![7997]);
        let rolled_back = BTreeMap::from([(7997, BTreeMap::from([(5052, 189)]))]);
        assert!(libraries_behind_any_catalogue(&rolled_back, |_, _| Some(188)).is_empty());
    }

    /// 静默跳过被限定挡掉的库；启动复核两个出口都带 `catalogue_behind_out_of_scope`。
    #[test]
    fn the_catalogue_reconcile_scopes_stamps_before_grouping_and_never_skips_silently() {
        let source = include_str!("reconcile.rs").replace("\r\n", "\n");
        let driver = source
            .split_once("async fn reconcile_published_root_stamps(")
            .expect("driver exists").1;
        let split = driver
            .find("split_libraries_by_watch_scope(libraries,")
            .expect("域内 / 域外先分开");
        let grouped = driver
            .find("group_libraries_by_catalogue_files(")
            .expect("再按目录文件分组");
        assert!(split < grouped, "分域要在分组之前，域外的库一窗都不收");
        let enqueue = source
            .split_once("async fn enqueue_catalogue_cascade(")
            .expect("enqueue exists")
            .1
            .split_once("async fn latest_design_version(")
            .expect("helper follows").0;
        assert!(
            !enqueue.contains("|| !in_scope(dbnum)")
                && enqueue.contains("account.libraries_out_of_scope.push(dbnum);"),
            "被限定挡掉的库要记账、横幅点名，不许静默 continue"
        );
        let startup = include_str!("../../runtime_exec/startup_reconcile.rs").replace("\r\n", "\n");
        let inner = startup
            .split_once("async fn reconcile_model_coverage_at_startup_inner(")
            .expect("inner exists").1;
        assert!(
            inner.matches("catalogue_behind_out_of_scope").count() >= 4,
            "解构、启动横幅、两个出口都要带上它"
        );
    }

    #[tokio::test]
    async fn libraries_behind_a_catalogue_are_those_still_stamped_before_its_target() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("libraries_behind_catalogue")
            .await
            .expect("select fixture db");
        db.query(
            "CREATE dbnum_watermark:8000 SET dbnum = 8000, model_sesno = 26, model_catalogue_sessions = [ \
               { dbnum: 7000, session: 184 }, { dbnum: 7001, session: 3 } ];\
             CREATE dbnum_watermark:8001 SET dbnum = 8001, model_sesno = 30, model_catalogue_sessions = [ \
               { dbnum: 7000, session: 100 }, { dbnum: 7001, session: 1 } ];\
             CREATE dbnum_watermark:8002 SET dbnum = 8002, model_sesno = 12, model_catalogue_sessions = [ \
               { dbnum: 7000, session: 185 } ];\
             CREATE dbnum_watermark:8003 SET dbnum = 8003, model_sesno = 5;\
             CREATE dbnum_watermark:8004 SET dbnum = 8004, model_sesno = 5, model_catalogue_sessions = [];",
        )
        .await
        .expect("seed")
        .check()
        .expect("seed statements");

        let libraries = library_catalogue_stamps_on(&db).await.expect("read stamps");
        assert_eq!(
            libraries.keys().copied().collect::<Vec<_>>(),
            vec![8000, 8001, 8002],
            "没有落款的库不在里面"
        );
        assert_eq!(libraries[&8000], BTreeMap::from([(7000, 184), (7001, 3)]));
        assert_eq!(
            oldest_catalogue_sessions(&libraries),
            BTreeMap::from([(7000, 100), (7001, 1)]),
            "跨库取最旧"
        );
        assert_eq!(
            published_catalogue_sessions_on(&db).await.expect("oldest"),
            BTreeMap::from([(7000, 100), (7001, 1)])
        );
        assert_eq!(
            libraries_behind_catalogue(&libraries, 7000, 185),
            BTreeSet::from([8000, 8001]),
            "8002 已落在 185 上、8003 / 8004 没有落款——都不在名单里"
        );
        assert!(
            libraries_behind_catalogue(&libraries, 7000, 100).is_empty(),
            "T 不高于任何落款时名单为空"
        );
        assert_eq!(
            libraries_behind_catalogue(&libraries, 7001, 4),
            BTreeSet::from([8000, 8001])
        );
        assert_eq!(libraries_behind_catalogue(&libraries, 7002, 4), BTreeSet::new(), "没人照过的目录库没有落后的库");
    }

    /// ADR-079 之后它只读水位镜像与进程内账本，一行 `gen_root` 都不问。
    #[test]
    fn model_gate_is_monotone_reads_the_watermark_and_the_ledger_only() {
        let body = include_str!("freshness.rs")
            .split_once("pub async fn model_coverage_current(")
            .expect("model gate exists")
            .1
            .split_once("pub(super) fn meta_library_is_vacuously_current(")
            .expect("model gate ends before meta check").0;
        assert!(
            body.contains("library_coverage_on(&SUL_DB, dbnum)"),
            "库级覆盖读水位镜像，不再问收据"
        );
        assert!(
            body.contains("model_root_ledger::census(dbnum).chasing"),
            "还在赶的根从账本数（ADR-079）: {body}"
        );
        assert!(
            !body.contains("gen_root") && !body.contains("SELECT"),
            "模型门不再扫任何一张表（ADR-079）: {body}"
        );
        assert!(
            !body.contains("source_end_sesno_time"),
            "时刻列只记不比（ADR-054）: {body}"
        );
        assert!(
            !body.contains("!= {}"),
            "等值判据会让 ensure 生成的更新版本被门判成缺口: {body}"
        );
        assert!(
            body.contains("latest_source_version(dbnum)"),
            "模型门必须与启动复核共用文件最新会话标尺: {body}"
        );
        assert!(
            !body.contains("applied_sesno"),
            "数据应用水位不代表模型生成时点（ADR-054）: {body}"
        );
    }

    /// `watch_dbnums` 收窄到 SYST 时若照常比文件最新会话，`source_file_of` 只会在
    /// MDB 成员表里扑空、空闲轮每轮报「没有 dbnum N 的库文件」，模型就绪门永不过。
    #[test]
    fn meta_db_types_are_vacuously_covered() {
        for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB"] {
            assert!(meta_library_is_vacuously_current(db_type), "{db_type} 是 Meta 库，没有模型半边，覆盖恒真");
        }
        for db_type in ["DESI", "CATA", "PDS", ""] {
            assert!(!meta_library_is_vacuously_current(db_type), "{db_type} 有模型半边（或非 Meta），照常按水位比对");
        }
    }

    #[test]
    fn model_gate_early_returns_for_meta_before_source_version() {
        let body = include_str!("freshness.rs")
            .replace("\r\n", "\n")
            .split_once("pub async fn model_coverage_current(")
            .expect("model gate exists")
            .1
            .split_once("pub(super) fn meta_library_is_vacuously_current(")
            .expect("model gate ends before meta check").0.to_owned();
        assert!(
            body.contains("dbnum_state::read(dbnum)"),
            "Meta 判相读水位登记的 db_type: {body}"
        );
        let meta_at = body
            .find("meta_library_is_vacuously_current(&state.db_type)")
            .expect("Meta 库早退判据缺失");
        let source_at = body
            .find("latest_source_version(dbnum)")
            .expect("源文件比对缺失");
        assert!(
            meta_at < source_at,
            "Meta 早退必须先于 latest_source_version，否则 SYST 先撞「没有 dbnum N 的库文件」"
        );
    }

    /// ADR-079：凭证判据不读任何一张逐根表——本文件的生产半边没有一句 `gen_root`。
    #[test]
    fn the_coverage_reader_never_touches_a_per_root_table() {
        let source = include_str!("freshness.rs");
        let production = source
            .split(concat!("#[cfg(test)]\n", "mod tests"))
            .next().expect("production half");
        for forbidden in ["FROM gen_root", "gen_root:", "type::record('gen_root'"] {
            assert!(!production.contains(forbidden), "覆盖取数不许再读逐根凭证行: {forbidden}");
        }
    }

    #[tokio::test]
    async fn request_reconcile_run_coalesces_inflight_triggers_and_never_runs_two_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;
        static COORD: Mutex<ReconcileCoordinator> = Mutex::new(ReconcileCoordinator {
            running: false,
            pending: None,
        });

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::<(String, &'static str, Vec<u32>)>::new()));
        let first_entered = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());
        let finished_all = Arc::new(Notify::new());

        let make_runner = || {
            let active = active.clone();
            let max_active = max_active.clone();
            let calls = calls.clone();
            let first_entered = first_entered.clone();
            let release_first = release_first.clone();
            let finished_all = finished_all.clone();
            move |origin: String, trigger: &'static str, advanced: Vec<u32>| {
                let active = active.clone();
                let max_active = max_active.clone();
                let calls = calls.clone();
                let first_entered = first_entered.clone();
                let release_first = release_first.clone();
                let finished_all = finished_all.clone();
                async move {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(cur, Ordering::SeqCst);
                    let idx = {
                        let mut log = calls.lock().unwrap();
                        log.push((origin, trigger, advanced));
                        log.len()
                    };
                    if idx == 1 {
                        first_entered.notify_one();
                        release_first.notified().await;
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                    if idx == 2 {
                        finished_all.notify_one();
                    }
                }
            }
        };
        assert!(request_reconcile_run_with(
            &COORD,
            "watch",
            "catalogue_file_advanced",
            &[7000],
            make_runner(),
        ));
        first_entered.notified().await;

        // 在飞期间先后合并三条触发（含 periodic 与另一组 advanced dbnum）：
        assert!(!request_reconcile_run_with(
            &COORD,
            "watch",
            "catalogue_file_advanced",
            &[7001],
            make_runner(),
        ));
        assert!(!request_reconcile_run_with(
            &COORD,
            "reconcile",
            "periodic",
            &[],
            make_runner(),
        ));
        assert!(!request_reconcile_run_with(
            &COORD,
            "watch",
            "catalogue_file_advanced",
            &[7002, 7001],
            make_runner(),
        ));

        release_first.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(2), finished_all.notified())
            .await
            .expect("coalesced second run finishes");
        tokio::task::yield_now().await;

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        let log = calls.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![
                ("watch".to_string(), "catalogue_file_advanced", vec![7000]),
                ("watch".to_string(), "catalogue_file_advanced", vec![7001, 7002]),
            ]
        );
        assert!(!COORD.lock().unwrap().running);
        assert!(COORD.lock().unwrap().pending.is_none());
    }

    #[tokio::test]
    async fn request_reconcile_run_never_loses_wakeups_or_overlaps_under_concurrent_triggers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COORD: Mutex<ReconcileCoordinator> = Mutex::new(ReconcileCoordinator {
            running: false,
            pending: None,
        });

        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let last_seen = Arc::new(AtomicUsize::new(0));
        let latest_submitted = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for i in 1..=40usize {
            let active = active.clone();
            let max_active = max_active.clone();
            let last_seen = last_seen.clone();
            let latest_submitted = latest_submitted.clone();
            handles.push(tokio::spawn(async move {
                latest_submitted.fetch_max(i, Ordering::SeqCst);
                let runner = {
                    let active = active.clone();
                    let max_active = max_active.clone();
                    let last_seen = last_seen.clone();
                    let latest_submitted = latest_submitted.clone();
                    move |_origin: String, _trigger: &'static str, _advanced: Vec<u32>| {
                        let active = active.clone();
                        let max_active = max_active.clone();
                        let last_seen = last_seen.clone();
                        let latest_submitted = latest_submitted.clone();
                        async move {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            max_active.fetch_max(cur, Ordering::SeqCst);
                            let observed = latest_submitted.load(Ordering::SeqCst);
                            tokio::task::yield_now().await;
                            last_seen.fetch_max(observed, Ordering::SeqCst);
                            active.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                };
                request_reconcile_run_with(&COORD, "watch", "catalogue_file_advanced", &[i as u32], runner);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if !COORD.lock().unwrap().running && COORD.lock().unwrap().pending.is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("coordinator drains cleanly");
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert_eq!(last_seen.load(Ordering::SeqCst), 40);
    }

    #[tokio::test]
    async fn request_reconcile_run_recovers_running_flag_after_panic() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::sync::Notify;
        static COORD: Mutex<ReconcileCoordinator> = Mutex::new(ReconcileCoordinator {
            running: false,
            pending: None,
        });

        let should_panic = Arc::new(AtomicBool::new(true));
        let ran = Arc::new(AtomicUsize::new(0));
        let second_done = Arc::new(Notify::new());

        let make_runner = || {
            let should_panic = should_panic.clone();
            let ran = ran.clone();
            let second_done = second_done.clone();
            move |_origin: String, _trigger: &'static str, _advanced: Vec<u32>| {
                let should_panic = should_panic.clone();
                let ran = ran.clone();
                let second_done = second_done.clone();
                async move {
                    if should_panic.swap(false, Ordering::SeqCst) {
                        panic!("simulated reconcile failure");
                    }
                    ran.fetch_add(1, Ordering::SeqCst);
                    second_done.notify_one();
                }
            }
        };
        assert!(request_reconcile_run_with(
            &COORD,
            "watch",
            "catalogue_file_advanced",
            &[7000],
            make_runner(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if !COORD.lock().unwrap().running {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("panic guard clears running flag");
        assert!(request_reconcile_run_with(
            &COORD,
            "watch",
            "catalogue_file_advanced",
            &[7001],
            make_runner(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), second_done.notified())
            .await
            .expect("subsequent run executes after panic");
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn partial_catalogue_observation_merges_without_erasing_unscanned_keys() {
        let mut state = CatalogueReconcileState {
            latest: None,
            observed: None,
        };
        let f7000 = PathBuf::from("ams7000_0001");
        let f7001 = PathBuf::from("ams7001_0001");
        let f7002 = PathBuf::from("ams7002_0001");

        let first = BTreeMap::from([((7000, f7000.clone()), 10), ((7001, f7001.clone()), 20)]);
        assert_eq!(
            observe_catalogue_files_in(&mut state, &first),
            (CatalogueSweepVerdict::Seeded, Vec::new())
        );

        // 快道只扫到 7000 前移到 11：触发 7000，且 7001 的观察 20 原样保留。
        let partial_adv = BTreeMap::from([((7000, f7000.clone()), 11)]);
        assert_eq!(
            observe_catalogue_files_in(&mut state, &partial_adv),
            (
                CatalogueSweepVerdict::Run { trigger: "catalogue_file_advanced" },
                vec![7000]
            )
        );
        assert_eq!(state.observed.as_ref().unwrap().get(&(7001, f7001.clone())), Some(&20));

        let partial_same = BTreeMap::from([((7001, f7001.clone()), 20)]);
        assert_eq!(
            observe_catalogue_files_in(&mut state, &partial_same),
            (CatalogueSweepVerdict::Unchanged, Vec::new())
        );

        // 新出现 7002：触发 7002，且 7000=11 / 7001=20 均保留。
        let partial_new = BTreeMap::from([((7002, f7002.clone()), 1)]);
        assert_eq!(
            observe_catalogue_files_in(&mut state, &partial_new),
            (
                CatalogueSweepVerdict::Run { trigger: "catalogue_file_advanced" },
                vec![7002]
            )
        );
        assert_eq!(state.observed.as_ref().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn durable_fallback_query_error_preserves_memory_hits_and_treats_misses_as_not_current() {
        use crate::model_domain::model_root_ledger::{RootEntry, RootOutcome, parse_root};

        let lib_hit_root = "24383/10";
        let ledger_hit_root = "24384/20";
        let cold_miss_root = "24384/21";
        let failed_ledger_root = "24384/22";

        let versions = vec![
            (lib_hit_root.to_owned(), 8000, 25),
            (ledger_hit_root.to_owned(), 8001, 20),
            (cold_miss_root.to_owned(), 8001, 20),
            (failed_ledger_root.to_owned(), 8001, 20),
        ];
        let libraries = BTreeMap::from([
            (
                8000,
                Some(LibraryCredential {
                    model_sesno: 25,
                    catalogue: Vec::new(),
                }),
            ),
            (8001, None),
        ]);
        let ledger_hit_parsed = parse_root(ledger_hit_root).unwrap();
        let failed_parsed = parse_root(failed_ledger_root).unwrap();
        let cold_miss_parsed = parse_root(cold_miss_root).unwrap();

        let mut queried_roots = Vec::new();
        let current = judge_generation_roots_cache_current_with(
            versions,
            &libraries,
            |_| None,
            |dbnum, root| match (dbnum, root) {
                (8001, r) if r == ledger_hit_parsed => Some(RootEntry {
                    noun: "BRAN".into(),
                    outcome: RootOutcome::Generated,
                    source_end_sesno: 20,
                    failure_streak: 0,
                    consecutive_failures: 0,
                    retry_at: None,
                }),
                (8001, r) if r == failed_parsed => Some(RootEntry {
                    noun: "BRAN".into(),
                    outcome: RootOutcome::Failed {
                        error: "bake boom".into(),
                    },
                    source_end_sesno: 20,
                    failure_streak: 1,
                    consecutive_failures: 1,
                    retry_at: None,
                }),
                _ => None,
            },
            true,
            |roots| {
                queried_roots = roots;
                async { Err(anyhow::anyhow!("simulated SurrealDB connection failure")) }
            },
        )
        .await;

        assert_eq!(queried_roots, vec![cold_miss_parsed], "只有内存未命中且无悬着失败的根才去查持久库");
        assert_eq!(
            current,
            HashSet::from([lib_hit_root.to_owned(), ledger_hit_root.to_owned()]),
            "持久库查询报错时，内存已命中的根照常判当前，未命中的根按不当前处理"
        );
    }

    /// `anc CONTAINS <外层根>` 同时命中两者的行，回读必须取保守最小值 10，不能拿子根的 20
    #[tokio::test]
    async fn nested_child_root_newer_sesno_does_not_mark_stale_outer_root_current() {
        use crate::model_domain::generation_root::refno_to_e3d;
        use crate::model_domain::model_root_ledger::parse_root;
        use crate::model::memory_store::packed_refno;

        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem db");
        db.use_ns("test")
            .use_db("nested_durable_sesno")
            .await
            .expect("use ns/db");
        db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL)
            .await
            .expect("define indices")
            .check()
            .expect("check indices");

        let outer = parse_root("24383/100").unwrap();
        let outer_member = parse_root("24383/101").unwrap();
        let inner = parse_root("24383/200").unwrap();
        let inner_member = parse_root("24383/201").unwrap();
        let outer_tube_only = parse_root("24383/300").unwrap();
        let inner_tube_branch = parse_root("24383/301").unwrap();

        let p_outer = packed_refno(refno_to_e3d(outer));
        let p_outer_member = packed_refno(refno_to_e3d(outer_member));
        let p_inner = packed_refno(refno_to_e3d(inner));
        let p_inner_member = packed_refno(refno_to_e3d(inner_member));
        let p_outer_tube = packed_refno(refno_to_e3d(outer_tube_only));
        let p_inner_tube = packed_refno(refno_to_e3d(inner_tube_branch));

        // 刻意让子根（id 较小）排在索引前面，旧的无 ORDER BY LIMIT 1 + max 必然误拿 20：
        // - `inst_relate:⟨24383_050⟩`：属于嵌套子根 inner，已单独重建到会话 20，祖先链含 [self, inner, outer]
        // - `inst_relate:⟨24383_900⟩`：属于外层根 outer 自己的直属件，仍停在旧会话 10，祖先链含 [self, outer]
        // 另测 `tubi_relate` 同款嵌套情形。
        db.query(format!(
            "INSERT INTO inst_relate [\
               {{ id: inst_relate:⟨24383_050⟩, in: {}, anc: [{p_inner_member}, {p_inner}, {p_outer}], model_sesno: 20 }},\
               {{ id: inst_relate:⟨24383_900⟩, in: {}, anc: [{p_outer_member}, {p_outer}], model_sesno: 10 }}\
             ];\
             INSERT RELATION INTO tubi_relate [\
               {{ id: tubi_relate:[{}, 0], in: {}, out: inst_geo:m1, anc: [{p_inner_tube}, {p_outer_tube}], model_sesno: 20 }},\
               {{ id: tubi_relate:[{}, 0], in: {}, out: inst_geo:m2, anc: [{p_outer_tube}], model_sesno: 10 }}\
             ];",
            inner_member.to_pe_key(),
            outer_member.to_pe_key(),
            inner_tube_branch.to_pe_key(),
            inner_tube_branch.to_pe_key(),
            outer_tube_only.to_pe_key(),
            outer_tube_only.to_pe_key(),
        ))
        .await
        .expect("seed rows")
        .check()
        .expect("check seed");
        let sesnos = durable_roots_model_sesnos_on(&db, &[outer, inner, outer_tube_only, inner_tube_branch])
            .await
            .expect("query durable sesnos");
        assert_eq!(sesnos.get(&outer), Some(&10), "外层根保守版本应停在 10");
        assert_eq!(sesnos.get(&inner), Some(&20), "内层子根版本应为 20");
        assert_eq!(sesnos.get(&outer_tube_only), Some(&10), "管身表上外层根同样不能被子分支的 20 冒充");
        assert_eq!(sesnos.get(&inner_tube_branch), Some(&20));

        let libraries = BTreeMap::from([(7997, None)]);
        let current_at_20 = judge_generation_roots_cache_current_with(
            vec![
                ("24383/100".to_owned(), 7997, 20),
                ("24383/200".to_owned(), 7997, 20),
                ("24383/300".to_owned(), 7997, 20),
            ],
            &libraries,
            |_| None,
            |_, _| None,
            true,
            |roots| {
                let db = &db;
                async move { durable_roots_model_sesnos_on(db, &roots).await }
            },
        )
        .await;
        assert_eq!(
            current_at_20,
            HashSet::from(["24383/200".to_owned()]),
            "目标会话 20 下外层旧根不能被子根的新版本误判成已追平"
        );
        let current_at_10 = judge_generation_roots_cache_current_with(
            vec![
                ("24383/100".to_owned(), 7997, 10),
                ("24383/200".to_owned(), 7997, 10),
            ],
            &libraries,
            |_| None,
            |_, _| None,
            true,
            |roots| {
                let db = &db;
                async move { durable_roots_model_sesnos_on(db, &roots).await }
            },
        )
        .await;
        assert_eq!(
            current_at_10,
            HashSet::from(["24383/100".to_owned(), "24383/200".to_owned()])
        );
    }

    #[tokio::test]
    async fn empty_root_does_not_invalidate_other_durable_versions() {
        use crate::model_domain::model_root_ledger::parse_root;

        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("empty_durable_sesno").await.unwrap();
        crate::store_ops::embedded_surql::define_test_tables(&db).await;
        let present = parse_root("24383/101").unwrap();
        let absent = parse_root("24383/102").unwrap();
        assert!(durable_roots_model_sesnos_on(&db, &[absent]).await.unwrap().is_empty());
        db.query(format!(
            "CREATE inst_relate:fixture SET in = {}, model_sesno = 447;",
            present.to_pe_key()
        )).await.unwrap().check().unwrap();
        let versions = durable_roots_model_sesnos_on(&db, &[absent, present]).await.unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions.get(&present), Some(&447));
    }

    /// GitHub #168（第 4 点核实）：按根回读的四句单索引查询在 `INST_RELATE_INDEX_SQL` 下全部经索引规划，
    /// 不退回 `TableScan`（即使是没有命中行的未生成根也只点查对应索引键，不扫两张整表）。
    #[tokio::test]
    async fn durable_root_sesno_queries_are_planned_through_anc_and_in_indexes() {
        use crate::model_domain::model_root_ledger::parse_root;

        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem db");
        db.use_ns("test")
            .use_db("durable_sesno_explain")
            .await
            .expect("use ns/db");
        db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL)
            .await
            .expect("define indices")
            .check()
            .expect("check indices");

        let root = parse_root("24383/99999").unwrap();
        let queries = durable_root_min_sesno_queries(root);
        let expected_indexes = [
            "idx_inst_relate_anc",
            "idx_inst_relate_in",
            "idx_tubi_relate_anc",
            "idx_tubi_relate_in",
        ];
        for (query, expected_index) in queries.iter().zip(expected_indexes) {
            let mut response = db
                .query(format!("{query} EXPLAIN FULL;"))
                .await
                .expect("explain query")
                .check()
                .expect("check explain");
            let plan: surrealdb::types::Value = response.take(0).expect("take plan");
            let plan_text = surrealdb::types::ToSql::to_sql(&plan);
            assert!(
                !plan_text.contains("TableScan") && plan_text.contains(expected_index),
                "{query} must use {expected_index} without table scan, got plan: {plan_text}"
            );
        }
    }

