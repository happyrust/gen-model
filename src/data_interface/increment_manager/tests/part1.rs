use super::*;
use super::super::*;

#[test]
fn automatic_discovery_keeps_existing_databases_and_cold_databases_are_opt_in() {
    assert!(!super::super::automatic_discovery_admits("DESI", false, false, false));
    assert!(super::super::automatic_discovery_admits("DESI", true, false, false));
    assert!(super::super::automatic_discovery_admits("DESI", false, true, false));
    assert!(super::super::automatic_discovery_admits("DESI", true, true, false));
    assert!(super::super::automatic_discovery_admits("DESI", false, false, true));
}


/// ADR-107：Meta 库从没初始化过、开关关着也照样准入；设计库与目录库照旧要开关。
#[test]
fn the_admission_gate_never_holds_meta_libraries() {
    for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
        assert!(
            super::super::automatic_discovery_admits(db_type, false, false, false),
            "{db_type}"
        );
    }
    for db_type in ["DESI", "ISOD", "CATA", "PADD", ""] {
        assert!(
            !super::super::automatic_discovery_admits(db_type, false, false, false),
            "{db_type}"
        );
    }
}


/// 快照是「最近一轮重扫」语义：整面覆写（**含空轮清空**——手动初始化完成后
/// /health 那一格靠这一步熄掉），子集补扫只并入——补挂轮没看其余目录，没资格
/// 清别人。输入不必预先去重排序，快照自己收口。
#[test]
fn the_awaiting_manual_init_snapshot_replaces_on_full_sweeps_and_merges_on_subsets() {
    super::super::record_awaiting_manual_init(&[8021, 8021, 7003], true);
    assert_eq!(
        super::super::awaiting_manual_initialization_snapshot(),
        vec![7003, 8021]
    );
    super::super::record_awaiting_manual_init(&[9001], false);
    assert_eq!(
        super::super::awaiting_manual_initialization_snapshot(),
        vec![7003, 8021, 9001]
    );
    super::super::record_awaiting_manual_init(&[], true);
    assert!(super::super::awaiting_manual_initialization_snapshot().is_empty());
}


/// 初始化准入门在重扫里有**自己的桶与嗓音**（2026-09-09）：拦下的库聚成收尾
/// 一句汇总（不逐库刷屏），快照每轮无条件更新，且排在「声明了却没文件」那句
/// 之前。快照更新不许挂在「桶非空」底下——空轮覆写正是清 /health 那一格的一步。
#[test]
fn the_sweep_gives_the_initialization_admission_gate_its_own_voice() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后应当是 reinit_batch")
        .0;
    let bucket_at = body
        .find(concat!("awaiting_manual_init", ".push("))
        .expect("缺初始化准入门的桶");
    let record_at = body
        .find(concat!("record_awaiting_manual_init", "("))
        .expect("快照必须在重扫里更新");
    let summary_at = body.find("个库从未初始化").expect("缺收尾汇总一句");
    let fourth_at = body
        .find("let unseen_declared")
        .expect("「声明了却没文件」那句");
    assert!(
        bucket_at < record_at && record_at < summary_at && summary_at < fourth_at,
        "顺序必须是 桶 → 快照 → 汇总 → 「声明了却没文件」"
    );
    let summary_gate = body
        .find(concat!("!awaiting_manual_init", ".is_empty()"))
        .expect("汇总的非空门");
    assert!(
        record_at < summary_gate,
        "快照更新必须在非空门之前（空轮也要覆写）"
    );
}


#[test]
fn startup_sys_scan_reports_version_evidence_without_blocking() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后应当是 reinit_batch")
        .0;
    assert!(
        body.contains("origin == \"init\"")
            && body.contains("db_type.eq_ignore_ascii_case(\"SYST\")")
            && body.contains("project.eq_ignore_ascii_case(&self.db_option.project_name)"),
        "版本证据只挂初始化启动时主项目的 SYST 文件"
    );
    assert!(
        body.contains("e3d_io::database_version_evidence(path)"),
        "SYS 版本证据必须来自数据库二进制探针"
    );
    assert!(
        body.contains("read_header_diagnostics_summary(path)"),
        "SYS 启动日志必须同时读取 CRINFO/TMPLVN/session DAB tag"
    );
    // e3d-io 2c6f11d 起 detect_* 一律返回 AutomaticVersionSelectionUnavailable：
    // 启动扫描再调它，就是每次启动都把主项目 SYS 从 Meta 批次里踢掉。
    assert!(
        !body.contains(concat!("e3d_io::", "detect_database_version("))
            && !body.contains(concat!("e3d_io::", "detect_project_version(")),
        "自动版本识别已废止，启动扫描只准读证据（*_version_evidence），不准调 detect_*"
    );
    assert!(
        body.contains("e3d_io::project_version_evidence(&self.db_option.project_path)")
            && body.contains("项目数据库二进制版本证据读取失败"),
        "SYS/MDB 先于文件扫描失败时也必须补充项目二进制版本证据或其读取失败原因"
    );
    for required in [
        "SYS E3D 版本证据:",
        "e3d_version={e3d_version}",
        "仅诊断，不用于选版本",
        "SYS E3D 版本证据读取失败",
        "原因: {reason}",
        "SYS 文件解析失败",
    ] {
        assert!(body.contains(required), "启动日志缺字段 {required}");
    }
    for required in [
        "header_crinfo=",
        "header_tmplvn=",
        "session_dab_tag=",
        "header_diagnostics_error=",
    ] {
        assert!(src.contains(required), "头诊断摘要缺字段 {required}");
    }
    // 版本证据是诊断，不是门：从证据日志到范围门之间不得有 blocker、不得 continue。
    let evidence_block = body
        .split_once("SYS E3D 版本证据:")
        .expect("版本证据日志")
        .1
        .split_once("let in_scope = self.in_scope(")
        .expect("版本证据之后应当是范围门")
        .0;
    assert!(
        !evidence_block.contains(concat!("phase_blockers", ".push("))
            && !evidence_block.contains("continue;"),
        "版本证据读不出来只能告警：不得进 Meta blocker，也不得把 SYS 文件跳掉"
    );
    assert!(
        body.matches(concat!("phase_blockers", ".push(")).count() >= 4,
        "SYS 头解析失败仍必须进入 Meta blocker，而不是只打一行日志"
    );
}


#[test]
fn startup_header_summary_names_creator_template_and_selected_session_writer() {
    let summary = super::super::header_diagnostics_summary(&e3d_io::DatabaseHeaderDiagnostics {
        database: PathBuf::from("amssys"),
        template_type_hash: e3d_attlib::db1_hash("SYST"),
        template_type_name: Some("SYST".to_owned()),
        template_version: -1,
        creation_info: Some("AVEVA Marine Project Creator Mk12.1.SP4.0".to_owned()),
        header_format: Some(1),
        session_page: e3d_io::page::PageId::new(1, 9601),
        session_number: 281,
        dabacon_version_tag: Some("2_35_23o".to_owned()),
    });
    for required in [
        "header_crinfo=Some(\"AVEVA Marine Project Creator Mk12.1.SP4.0\")",
        "header_tmplno=SYST",
        "header_tmplvn=-1",
        "header_format=Some(1)",
        "header_session_page=9601",
        "header_session_number=281",
        "session_dab_tag=Some(\"2_35_23o\")",
    ] {
        assert!(summary.contains(required), "缺 {required}: {summary}");
    }
}


#[test]
fn project_dabacon_tag_summary_is_pending_before_health_without_blocking_startup() {
    let startup = include_str!("../../../lib.rs");
    let sample = startup
        .find("dabacon_tag_summary::start_at_startup")
        .expect("启动必须采样项目 DAB tag");
    let health_server = startup
        .find("let web_task =")
        .expect("启动必须先拉起 health server");
    assert!(
        sample < health_server,
        "health 接请求前先登记 pending；实际文件扫描仍须在后台"
    );
    let sampler = include_str!("../../dabacon_tag_summary.rs");
    assert!(
        sampler.contains("tokio::spawn(refresh(project_root))"),
        "DAB tag 诊断不得让慢共享盘阻塞服务启动"
    );
    for required in [
        "项目 DAB tag 聚合:",
        "latest_tags=",
        "historical_session_tags=",
        "仅诊断，不用于选版本",
        "聚合失败（仅诊断，不阻塞）",
    ] {
        assert!(sampler.contains(required), "启动聚合日志缺 {required}");
    }
}


#[test]
fn reconcile_detects_a_running_row_before_replacing_the_epoch() {
    use crate::data_interface::batch_scheduler::QueueRow;
    let rows = vec![QueueRow {
        model_start_sesno: None,
        task_id: "db-epoch-1".into(),
        dbnum: 8000,
        db_type: "DESI".into(),
        phase: "design",
        epoch_id: 7,
        blocked_by_phase: None,
        intent: "apply_window",
        reinit_trigger: None,
        state: "running",
        start_sesno: 34,
        end_sesno: 232,
    }];
    let running = running_queue_row(&rows).expect("running task must hold its epoch");
    assert_eq!((running.epoch_id, running.dbnum), (7, 8000));
}


#[test]
fn duplicate_dbnums_are_detected_across_separate_paths() {
    let duplicates = duplicate_dbnums([
        ("AMS".to_string(), 7997, PathBuf::from("first")),
        ("AMS".to_string(), 8000, PathBuf::from("only")),
        ("AMS".to_string(), 7997, PathBuf::from("second")),
    ]);
    assert_eq!(duplicates, HashSet::from([("AMS".to_string(), 7997)]));
}


/// 不同项目各自的 sys 库天然共用 dbnum=8191（amssys / acpsys / zdjsys）。
/// 只按 dbnum 判重会把三个正常的库一起阻断——实测就是这么发生的。
#[test]
fn same_dbnum_in_different_projects_is_not_a_duplicate() {
    let duplicates = duplicate_dbnums([
        (
            "AvevaMarineSample".to_string(),
            8191,
            PathBuf::from("ams000/amssys"),
        ),
        (
            "AvevaCatalogue".to_string(),
            8191,
            PathBuf::from("acp000/acpsys"),
        ),
        ("ZDJ".to_string(), 8191, PathBuf::from("ZDJ000/zdjsys")),
    ]);
    assert!(duplicates.is_empty(), "跨项目同号不是重复: {duplicates:?}");
}


/// 同一个项目里的人手副本仍然要被拦住——这才是 F6 本来要防的东西。
#[test]
fn a_copy_inside_one_project_is_still_blocked() {
    let duplicates = duplicate_dbnums([
        (
            "AMS".to_string(),
            1112,
            PathBuf::from("ams000/ams1112_0001"),
        ),
        (
            "AMS".to_string(),
            1112,
            PathBuf::from("ams000/ams1112_0001 copy"),
        ),
    ]);
    assert_eq!(duplicates, HashSet::from([("AMS".to_string(), 1112)]));
}


/// ADR-028：主库与唯一抽取叶子是同一逻辑库，不是 Duplicate。
#[test]
fn extract_parent_and_leaf_are_not_duplicates() {
    let duplicates = duplicate_dbnums([
        ("AMS".to_string(), 7355, PathBuf::from("ams000/ams7355")),
        (
            "AMS".to_string(),
            7355,
            PathBuf::from("ams000/ams7355_0001"),
        ),
    ]);
    assert!(duplicates.is_empty(), "{duplicates:?}");
}


/// ADR-028：兄弟抽取仍按 Duplicate 阻断（现 live 夹具口径）。
#[test]
fn sibling_extracts_are_still_duplicates() {
    let duplicates = duplicate_dbnums([
        (
            "AMS".to_string(),
            9990,
            PathBuf::from("ams000/ams9990_0001"),
        ),
        (
            "AMS".to_string(),
            9990,
            PathBuf::from("ams000/ams9990_0002"),
        ),
    ]);
    assert_eq!(duplicates, HashSet::from([("AMS".to_string(), 9990)]));
}


/// 扫描裁决到自动路径处置的映射是策略红线（ADR-021）：回退转重建、其余阻断
/// 类异常跳过、无异常与良性搬家放行。逐类点名（不留 `_ =>` 兜底）：新增异常
/// 种类时这里编译不过，作者必须显式选边。
#[test]
fn the_scan_gate_maps_every_verdict_shape() {
    use crate::data_interface::dbnum_state::{FileAnomaly, ScanVerdict};

    let gate = |anomaly: Option<FileAnomaly>| {
        scan_gate_for(&ScanVerdict {
            prior: None,
            anomaly,
        })
    };
    assert_eq!(gate(None), ScanGate::Proceed);
    assert_eq!(
        gate(Some(FileAnomaly::PathMigrated {
            old_path: "/old".into(),
            new_path: "/new".into(),
        })),
        ScanGate::Proceed,
        "良性搬家照常放行"
    );
    assert_eq!(
        gate(Some(FileAnomaly::Rollback {
            file_latest_sesno: 114,
            applied_sesno: 120,
            file_latest_sesno_time: None,
            applied_sesno_time: None,
        })),
        ScanGate::Reinit,
        "回退不阻断，转整库重建入队"
    );
    assert_eq!(
        gate(Some(FileAnomaly::TypeChanged {
            stored_db_type: "DESI".into(),
            observed_db_type: "SYST".into(),
        })),
        ScanGate::Blocked
    );
    assert_eq!(
        gate(Some(FileAnomaly::Duplicate {
            paths: vec!["/a".into(), "/b".into()],
        })),
        ScanGate::Blocked
    );
    assert_eq!(
        gate(Some(FileAnomaly::Missing {
            path: "/gone".into()
        })),
        ScanGate::Blocked
    );
    assert_eq!(
        gate(Some(FileAnomaly::ForeignProject {
            stored_project: "AMS".into(),
            observed_project: "ZDJ".into(),
        })),
        ScanGate::Blocked,
        "身份歧义类异常照旧阻断，绝不自动清库"
    );
    assert_eq!(
        gate(Some(FileAnomaly::NameChanged {
            old_path: "/p/ams8000_0001".into(),
            new_path: "/p/zdj8000_0001".into(),
        })),
        ScanGate::Blocked,
        "换了文件名就是另一份文件：跳过，不迁移、不清库"
    );
}


/// B3（2026-07-26 审计）：`DbnumState::record_scan` 按 dbnum UPSERT 文件身份字段
/// （file_name / file_path / file_size / file_latest_sesno）。同一 dbnum 的第二个文件
/// 若先走 `scan_and_check_file`，就会把首见文件的身份覆盖掉——此后即便阻断了该
/// dbnum，回退 / 迁移检测的基准也已经被污染。故共享完整扫描必须先做重复 dbnum
/// 阻断、再落库观察；`async_watch` 只触发该扫描，不再维护第二套路径。
///
/// 这两步嵌在依赖实库的大函数里，没法用纯函数钉住，所以直接在源码上钉顺序。
/// marker 用 `concat!` 拼接，避免本测试自己的字符串字面量先于真函数被命中。
#[test]
fn duplicate_dbnum_guard_precedes_scan_record_on_the_shared_sweep() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    let guard_at = body
        .find("seen_dbnums.insert(")
        .expect("缺少重复 dbnum 阻断");
    let scan_at = body
        .find(".scan_and_check_file(")
        .expect("缺少 scan_and_check_file 调用");
    assert!(guard_at < scan_at);
}


/// 手动与自动喂的是同一个队列，入队口径只能有一份。自动路径过去只过类型白名单
/// 与手写的 dbnum 名单，于是 MDB 外的设计库照样入队——预览说它不在本期执行
/// 范围里，队列里却有它的任务行。
///
/// 手法同上：这道门嵌在依赖实库的大函数里，没法用纯函数钉住，只能钉源码。
#[test]
fn the_shared_sweep_gates_on_the_scope_predicate() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    let gate_at = body.find(".in_scope(").expect("缺少本期执行范围门控");
    let discover_at = body
        .find(".discover_batch(")
        .expect("缺少 discover_batch 调用");
    assert!(gate_at < discover_at);
}


/// ADR-025：CATA 是正式 Catalogue 阶段，不再是只登记、不入队的旁路。
/// 优先级清单必须在任何 observation 写入之前安装。
#[test]
fn catalogue_manifest_is_selected_before_observation_and_discovery() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    let manifest_at = body
        .find("catalogue_manifest_for_dirs(")
        .expect("缺少 CATA/DICT 权威清单裁决");
    let scan_at = body
        .find(".scan_and_check_file(")
        .expect("sweep_dirs: 缺少 scan_and_check_file 调用");
    let discover_at = body
        .find(".discover_batch(")
        .expect("sweep_dirs: 缺少 discover_batch 调用");
    assert!(manifest_at < scan_at && scan_at < discover_at);
}


/// 两条自动路径给批次定的「归属项目」必须来自文件所在的监控目录，不能是配置里
/// 的主项目名。
///
/// 后者是 SurrealDB 的库名，拿它当归属的后果实测过：`acp000\acp7006_0001` 被记成
/// `AvevaMarineSample`，执行侧于是去 `ams000` 里找它，`initialize_project_dbnum_baseline`
/// 报「项目 AvevaMarineSample 未找到 dbnum=7006」，批次每一轮都 failed 一次，
/// 而日志里只有一句「状态 failed」，看不出是归属记错了。
///
/// 这一步嵌在依赖实库的大函数里，没法用纯函数钉住，所以直接钉源码。
#[test]
fn shared_sweep_takes_the_owning_project_from_the_watch_dir() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    let discover_at = body
        .find(".discover_batch(")
        .expect("缺少 discover_batch 调用");
    let owning_at = body
        .find(concat!("self.owning_", "project("))
        .expect("归属项目必须取自监控目录");
    assert!(owning_at < discover_at);
}


/// 手动路径的候选目录必须与自动 watcher 的监控目录是同一份，否则手动执行能把
/// 监听不到的库排进队列（B4：数据落了库、此后永不更新，看起来却很新鲜）。
/// 监控目录按项目收集（每个项目取它的 `*000` 库目录），按前缀过滤就还原出本项目那几个。
#[test]
fn ingestible_dirs_are_the_watch_dirs_under_this_project() {
    let watch = vec![
        PathBuf::from("/proj/AvevaMarineSample/dabacon000"),
        PathBuf::from("/proj/Another/dabacon000"),
    ];
    assert_eq!(
        dirs_under(&watch, Path::new("/proj/AvevaMarineSample")),
        vec![PathBuf::from("/proj/AvevaMarineSample/dabacon000")]
    );
    // 前缀比的是路径分量不是字符串，`Aveva` 匹配不上 `AvevaMarineSample`。
    assert!(dirs_under(&watch, Path::new("/proj/Aveva")).is_empty());
    // 一个都没有时调用方要说话（手动侧回执里那句告警），不能静悄悄地报「没有候选」。
    assert!(dirs_under(&[], Path::new("/proj/AvevaMarineSample")).is_empty());
}


/// 重挂轮健康闸的第三个条件：闭包里有、监控清单里没有的目录要认出来，同一个目录换个
/// 写法不算缺；清单已经覆盖闭包时一个都不报，否则全健康的一拍也会去重扫搜索根。
#[test]
fn dirs_not_in_watch_list_names_only_what_the_watch_list_lacks() {
    let root = std::env::temp_dir().join(format!("aios-unlisted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let acw = root.join("acw000");
    let acx = root.join("acx000");
    std::fs::create_dir_all(&acw).unwrap();
    std::fs::create_dir_all(&acx).unwrap();
    let plan = vec![acw.clone(), acx.clone()];

    // 启动时主项目没定位到，清单是空的：闭包后来解析出的目录全要补。
    assert_eq!(dirs_not_in_watch_list(&plan, &[]), plan);
    assert_eq!(
        dirs_not_in_watch_list(&plan, &[root.join(".").join("acw000")]),
        vec![acx.clone()]
    );
    assert!(dirs_not_in_watch_list(&plan, &[acx.clone(), acw.clone()]).is_empty());

    let _ = std::fs::remove_dir_all(&root);
}


/// `AIOS_WATCH_HOT_DIRS` 的命中口径：前缀自身与其下目录都算；分量边界不许
/// 把 `Aveva` 误配给 `AvevaMarineSample`；空前缀表 = 不收窄。
#[test]
fn hot_dirs_among_keeps_only_dirs_under_the_given_prefixes() {
    let dirs = vec![
        PathBuf::from("/share/AvevaMarineSample/ams000"),
        PathBuf::from("/share/AvevaCatalogue/acp000"),
        PathBuf::from("/share/AvevaPlantSample/aps000"),
    ];
    // 项目前缀：盖住它下面的库目录，别的项目落选。
    assert_eq!(
        hot_dirs_among(
            &dirs,
            &[PathBuf::from("/share/AvevaMarineSample")]
        ),
        vec![PathBuf::from("/share/AvevaMarineSample/ams000")]
    );
    // 目录本体当前缀：相等也算命中。
    assert_eq!(
        hot_dirs_among(&dirs, &[PathBuf::from("/share/AvevaCatalogue/acp000")]),
        vec![PathBuf::from("/share/AvevaCatalogue/acp000")]
    );
    // 多前缀取并集；一个都不中 = 空（调用方据此退回全量并告警）。
    assert_eq!(
        hot_dirs_among(
            &dirs,
            &[
                PathBuf::from("/share/AvevaMarineSample/ams000"),
                PathBuf::from("/share/Nope")
            ]
        ),
        vec![PathBuf::from("/share/AvevaMarineSample/ams000")]
    );
    assert!(hot_dirs_among(&dirs, &[PathBuf::from("/share/Nope")]).is_empty());
    // 空前缀表不收窄；空目录表收窄也是空——两种「空」含义不同，调用方分开判。
    assert_eq!(hot_dirs_among(&dirs, &[]), dirs);
    assert!(hot_dirs_among(&[], &[PathBuf::from("/share")]).is_empty());
}


/// GitHub #160：部分失效是最难发现的那一种——`hot` 非空、一切照常跑，只有漏掉的
/// 那个目录一直在全量轮询里陪跑。`unmatched_prefixes` 把「哪几条没生效」挑出来，
/// 告警才有内容可说。
#[test]
fn unmatched_prefixes_names_exactly_the_prefixes_that_hit_nothing() {
    let dirs = vec![
        PathBuf::from("/share/AvevaMarineSample/ams000"),
        PathBuf::from("/share/AvevaCatalogue/acp000"),
    ];
    // 部分命中：只报没中的那一条。
    assert_eq!(
        unmatched_prefixes(
            &dirs,
            &[
                PathBuf::from("/share/AvevaMarineSample/ams000"),
                PathBuf::from("/share/Nope")
            ]
        ),
        vec![PathBuf::from("/share/Nope")]
    );
    // 全中：什么都不报。
    assert!(unmatched_prefixes(
        &dirs,
        &[
            PathBuf::from("/share/AvevaMarineSample"),
            PathBuf::from("/share/AvevaCatalogue/acp000")
        ]
    )
    .is_empty());
    // 全不中：全部照实报（调用方那时退回全量）。
    assert_eq!(
        unmatched_prefixes(&dirs, &[PathBuf::from("/share/Nope"), PathBuf::from("/x")]),
        vec![PathBuf::from("/share/Nope"), PathBuf::from("/x")]
    );
    // 空前缀表 = 不收窄，没有「没生效的前缀」可言。
    assert!(unmatched_prefixes(&dirs, &[]).is_empty());
    // 空目录表：每条前缀都没命中（这是实话，不是错报）。
    assert_eq!(
        unmatched_prefixes(&[], &[PathBuf::from("/share")]),
        vec![PathBuf::from("/share")]
    );
}


/// 告警按前缀去重：`poll_watch_dirs` 每 30s 一轮，不去重的话一条拼错的前缀
/// 一天刷 2880 行。同一个前缀第二次不再打，换一条新前缀照常打。
#[test]
fn a_hot_dir_warning_is_printed_once_per_prefix() {
    let prefixes = vec![PathBuf::from("/share/Nope")];
    let subject = [PathBuf::from("/share/Nope")];
    assert_eq!(
        super::super::warn_hot_dirs_once("测试：前缀没命中", &subject, &prefixes),
        1,
        "第一次要报"
    );
    assert_eq!(
        super::super::warn_hot_dirs_once("测试：前缀没命中", &subject, &prefixes),
        0,
        "同一个前缀第二次不许再报"
    );
    let other = [PathBuf::from("/share/Other")];
    assert_eq!(
        super::super::warn_hot_dirs_once("测试：前缀没命中", &other, &prefixes),
        1,
        "换一条新前缀照常报"
    );
    // 大小写不同：Windows 上是同一个前缀，不许再报；Linux 上是另一条路径，要报。
    assert_eq!(
        super::super::warn_hot_dirs_once(
            "测试：前缀没命中",
            &[PathBuf::from("/SHARE/nope")],
            &prefixes
        ),
        if cfg!(windows) { 0 } else { 1 }
    );
}


#[test]
fn unreadable_files_are_not_treated_as_e3d_databases() {
    assert!(try_parse_db_basic_info(Path::new("missing-e3d-db")).is_none());
}


/// 范围只由 MDB 定：`manual_db_nums` 这类手写名单再也不参与增量判定。
///
/// 它们在这道门上待了太久，代价是 issue #10——7999 被 `manual_db_nums` 挡在外面，
/// watcher 每 30 秒发现一次增量、每次跳过，日志上却与「MDB 里没这个库」一模一样。
/// 现在配置里怎么写都不影响：MDB 说了算。
#[test]
fn handwritten_dbnum_lists_no_longer_narrow_the_increment_scope() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let mut option = DbOption::default();
    option.project_name = "Main".to_string();
    option.manual_db_nums = Some(vec![1001]);
    option.exclude_db_nums = Some(vec![7997]);
    let scope = UpdateScope::for_tests("/ALL", &[1001, 7997]);

    for dbnum in [1001, 7997] {
        assert!(
            in_scope_with(&option, &scope, "Main", "DESI", dbnum),
            "MDB 声明了 {dbnum}，配置里的手写名单不该有否决权"
        );
    }
    assert!(
        !in_scope_with(&option, &scope, "Main", "DESI", 8000),
        "MDB 没声明 8000，它就不进范围"
    );
    assert!(
        in_scope_with(&option, &scope, "Main", "SYST", 8191),
        "SYS meta 始终解析：MDB 的成员名单本身就存在它里面"
    );
    watch_scope::clear_for_tests();
}


/// 按 dbnum 点名的入口（`UpdateScope::unrestricted`）不受 `watch_dbnums` / `--debug-dbnum`
/// 两道监听门管：那两道门收窄的是 watcher 扫出来的活，点名的库是调用方定的。
/// 2026-09-15 现场：1112 不在 `watch_dbnums` 里，`initialize_project_dbnum_baseline`
/// 报的却是「未找到 dbnum=1112」，于是配置里多了一条绕法。MDB 声明的正常范围照旧受两道门管；
/// 跨项目那两道过滤对点名也照旧生效。
#[test]
fn a_named_initialization_bypasses_the_watch_and_debug_gates() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(vec![7998, 8000], watch_scope::Origin::Config);
    debug_scope::set_dbnums(vec![8000]);
    let mut option = DbOption::default();
    option.project_name = "Main".to_string();

    let named = UpdateScope::unrestricted();
    assert!(
        in_scope_with(&option, &named, "Main", "DESI", 1112),
        "点名的库不该被 watch_dbnums / --debug-dbnum 挡住"
    );
    let declared = UpdateScope::for_tests("/ALL", &[1112, 8000]);
    assert!(
        !in_scope_with(&option, &declared, "Main", "DESI", 1112),
        "watcher 自己扫出来的活照旧受监听限定"
    );
    assert!(in_scope_with(&option, &declared, "Main", "DESI", 8000));

    debug_scope::set_dbnums(Vec::new());
    watch_scope::clear_for_tests();
}


/// D7 护栏二：没给 `--debug-dbnum`，入范围判定必须与本特性引入前逐位相同。
///
/// 它拦的是「默认值写错成某个库」这类低级但致命的错——一旦发生，服务看起来
/// 一切正常，只是永远不处理其他库。
#[test]
fn an_unset_debug_scope_leaves_the_scope_verdict_untouched() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let mut option = DbOption::default();
    option.project_name = "Main".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7997, 7998, 8000]);

    for dbnum in [7997, 7998, 8000] {
        assert!(
            in_scope_with(&option, &scope, "Main", "DESI", dbnum),
            "未设调试限定时 {dbnum} 必须照旧进范围"
        );
    }
    for db_type in COLD_START_DB_TYPES {
        assert!(in_scope_with(&option, &scope, "Main", db_type, 8191));
    }
    watch_scope::clear_for_tests();
}


/// D7 护栏一：调试限定挡掉的库，说法必须与 MDB 范围判定那句**无交集**。
///
/// 回退到复用 `out_of_scope_reason` 就红。两句话长得一样，人就分不出「MDB 里
/// 没有这个库」和「我自己在命令行上把它划掉了」——那正是 issue #10。
#[test]
fn the_debug_exclusion_never_speaks_with_the_scope_verdicts_voice() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let scope = UpdateScope::for_tests("/ALL", &[7998]);
    let mdb_voice = out_of_scope_reason(&scope, "DESI", 7997);

    debug_scope::set_dbnums(vec![7998]);
    let debug_voice = skip_reason(&scope, "DESI", 7997);
    let in_scope_voice = skip_reason(&scope, "DESI", 7998);
    debug_scope::set_dbnums(Vec::new());

    assert_ne!(debug_voice, mdb_voice);
    assert!(debug_voice.contains("--debug-dbnum"), "{debug_voice}");
    assert!(
        !debug_voice.contains("不在本期执行范围"),
        "调试限定不得借用范围判定的措辞: {debug_voice}"
    );
    // 限定域**内**的库若真的不在 MDB 范围里，仍旧要听到范围判定那句。
    assert_eq!(in_scope_voice, out_of_scope_reason(&scope, "DESI", 7998));
    watch_scope::clear_for_tests();
}


/// SYS meta 不受调试限定（D3）：MDB 的成员名单存在它们里面，圈掉就解不出
/// 「目标库在不在范围内」，只会得到一个「什么都没发现」的假现场。
#[test]
fn the_debug_scope_never_gates_sys_meta() {
    let _lease = debug_scope::test_guard();
    debug_scope::set_dbnums(vec![7998]);
    for db_type in COLD_START_DB_TYPES {
        assert!(
            debug_scope_admits(db_type, 8191),
            "{db_type} 不该被调试限定挡住"
        );
    }
    assert!(!debug_scope_admits("DESI", 8191));
    debug_scope::set_dbnums(Vec::new());
}


/// 没配置 `watch_dbnums`、没给 `--watch-dbnum`，入范围判定必须与本特性引入前
/// 逐位相同。这个字段的形状与坑过人的 `manual_db_nums` 一样：默认值一旦不是
/// 空表，服务看起来一切正常，只是永远不处理别的库。
#[test]
fn an_unset_watch_scope_leaves_the_scope_verdict_untouched() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let mut option = DbOption::default();
    option.project_name = "Main".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7997, 7998, 8000]);

    for dbnum in [7997, 7998, 8000] {
        assert!(
            in_scope_with(&option, &scope, "Main", "DESI", dbnum),
            "未设监听限定时 {dbnum} 必须照旧进范围"
        );
    }
    for db_type in COLD_START_DB_TYPES {
        assert!(in_scope_with(&option, &scope, "Main", db_type, 8191));
    }
    watch_scope::clear_for_tests();
}


/// 监听限定挡掉的库，说法必须与 MDB 范围判定、调试限定那两句都**无交集**。
///
/// 三种成因说同一句话就是 issue #10：人分不出「MDB 里没有这个库」「我在命令行
/// 上划的」「一个月前有人写进配置了」，而这三种的处置完全不同。
#[test]
fn the_watch_exclusion_never_borrows_the_other_two_voices() {
    let _lease = watch_scope::test_guard();
    let scope = UpdateScope::for_tests("/ALL", &[7998]);
    let mdb_voice = out_of_scope_reason(&scope, "DESI", 7997);

    watch_scope::set_dbnums_for_tests(vec![7998], watch_scope::Origin::Config);
    let watch_voice = skip_reason(&scope, "DESI", 7997);
    let in_scope_voice = skip_reason(&scope, "DESI", 7998);
    watch_scope::clear_for_tests();

    assert_ne!(watch_voice, mdb_voice);
    assert!(
        watch_voice.contains(watch_scope::WATCH_CONFIG_KEY),
        "{watch_voice}"
    );
    assert!(
        !watch_voice.contains("不在本期执行范围"),
        "监听限定不得借用范围判定的措辞: {watch_voice}"
    );
    assert!(
        !watch_voice.contains("--debug-dbnum"),
        "监听限定不得借用调试限定的措辞: {watch_voice}"
    );
    // 限定域**内**的库若真的不在 MDB 范围里，仍旧要听到范围判定那句。
    assert_eq!(in_scope_voice, out_of_scope_reason(&scope, "DESI", 7998));
}


/// 两道门都关着时，先听见能跨重启活下去的那一道：命令行参数进程一停就没了，
/// 配置里的名单能躺一个月。
#[test]
fn the_watch_verdict_is_announced_before_the_debug_one() {
    let _lease = watch_scope::test_guard();
    let scope = UpdateScope::for_tests("/ALL", &[7997]);
    watch_scope::set_dbnums_for_tests(vec![7998], watch_scope::Origin::Config);
    debug_scope::set_dbnums(vec![8000]);
    let reason = skip_reason(&scope, "DESI", 7997);
    debug_scope::set_dbnums(Vec::new());
    watch_scope::clear_for_tests();

    assert!(
        reason.contains(watch_scope::WATCH_CONFIG_KEY) && !reason.contains("--debug-dbnum"),
        "两道门都关着时该先报监听限定: {reason}"
    );
}


/// SYS meta 不受监听限定：MDB 的成员名单存在它们里面，圈掉就解不出「目标库在
/// 不在范围内」，只会得到一个「什么都没发现」的假现场。
#[test]
fn the_watch_scope_never_gates_sys_meta() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(vec![7998], watch_scope::Origin::Config);
    for db_type in COLD_START_DB_TYPES {
        assert!(
            watch_scope_admits(db_type, 8191),
            "{db_type} 不该被监听限定挡住"
        );
    }
    assert!(!watch_scope_admits("DESI", 8191));
    watch_scope::clear_for_tests();
}


/// 入范围判定读的是**进程级**调试限定，而 `cargo test` 默认多线程并行：
/// 一条用例装载了限定域，另一条同时断言 1001 在范围内，谁先跑都会红。
///
/// 2026-08-17 实测过这个形状——
/// `handwritten_dbnum_lists_no_longer_narrow_the_increment_scope` 与
/// `the_debug_exclusion_never_speaks_with_the_scope_verdicts_voice` 撞在一起，
/// 报出来的却是「MDB 声明了 1001，配置里的手写名单不该有否决权」，看着像 issue #10
/// 复发。所以这条规矩不能只写在 `debug_scope` 的模块注释里：凡是碰这几个判定的
/// 用例，都必须先拿串行闸。监听限定域同理，`watch_scope::test_guard()` 借的就是
/// 同一把锁——两个限定域各持一把必然出现锁序问题。
#[test]
fn every_scope_verdict_test_holds_the_debug_scope_serialisation_lease() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let verdicts = [
        concat!("in_scope_", "with("),
        concat!("skip_", "reason("),
        concat!("debug_scope_", "admits("),
        concat!("watch_scope_", "admits("),
    ];
    let lease = concat!("test_", "guard()");
    for chunk in src.split("#[test]").skip(1) {
        let body = chunk.split_once("\n    }").map_or(chunk, |(body, _)| body);
        let name = body
            .split_once("fn ")
            .and_then(|(_, rest)| rest.split_once('('))
            .map_or("<未命名>", |(name, _)| name);
        if name == "every_scope_verdict_test_holds_the_debug_scope_serialisation_lease" {
            continue;
        }
        if verdicts.iter().any(|call| body.contains(call)) {
            assert!(
                body.contains(lease),
                "{name} 调用了入范围判定却没拿 debug_scope / watch_scope 的 test_guard()，\
                 它会与装载限定域的用例并行相撞"
            );
        }
    }
}


/// 重扫日志里，调试排除与 MDB 范围排除必须是**两个聚合桶、两种嗓音**。
///
/// D7 护栏一只钉了 `skip_reason` 的两种说法无交集，没钉「sweep 真的走它」——
/// 2026-08-18 审核发现被 `--debug-dbnum` 圈掉的库照样进 `out_of_scope` 聚合，
/// 控制台说它「不在 MDB 声明名单里」，而它明明在名单里（范围判定压根没轮到
/// 执行）：那句是事实性错误，正是 issue #10 的嗓音混同。sweep 依赖实库与
/// 文件系统，只能钉源码形状。
#[test]
fn the_sweep_keeps_debug_exclusions_out_of_the_scope_bucket() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    // 分桶判定必须问调试门本身，且先于范围桶入账。
    let debug_gate = body
        .find(concat!("debug_scope_", "admits(&db_type, db_no)"))
        .expect("sweep 缺调试排除分桶判定");
    let debug_bucket = body
        .find(concat!("debug_excluded", ".push("))
        .expect("sweep 缺调试排除桶入账");
    let scope_bucket = body
        .find(concat!("out_of_scope", ".push("))
        .expect("sweep 缺范围外桶入账");
    assert!(
        debug_gate < debug_bucket && debug_bucket < scope_bucket,
        "调试分桶必须先于范围桶入账，否则调试排除又会混回 MDB 的嗓音"
    );
    // 调试桶的聚合要点名开关并自证不是范围判定；MDB 桶那句不许提开关。
    assert!(
        body.contains("个库被 --debug-dbnum") && body.contains("不是 MDB 范围判定"),
        "调试排除聚合必须点名 --debug-dbnum 并自证不是范围判定"
    );
    let scope_print = body.split_once("个库不在 MDB").expect("范围外聚合未找到").1;
    // 只看到这条 println 语句收口为止（首个 `);`），不许把后面的调试聚合扫进来。
    let scope_print = scope_print
        .split_once(");")
        .map_or(scope_print, |(statement, _)| statement);
    assert!(
        !scope_print.contains("--debug-dbnum"),
        "MDB 范围聚合不许借调试限定的嗓音"
    );
}


/// 同上，第三个桶：被 `watch_dbnums` 圈掉的库不许混进另外两个聚合。
///
/// 它比调试桶更要紧——配置里的名单能跨重启活着，而混同之后控制台会说它「不在
/// MDB 声明名单里」，那句是事实性错误（范围判定本轮压根没轮到执行）。
#[test]
fn the_sweep_keeps_watch_exclusions_out_of_the_other_two_buckets() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1;
    let watch_gate = body
        .find(concat!("watch_scope_", "admits(&db_type, db_no)"))
        .expect("sweep 缺监听排除分桶判定");
    let watch_bucket = body
        .find(concat!("watch_excluded", ".push("))
        .expect("sweep 缺监听排除桶入账");
    let debug_bucket = body
        .find(concat!("debug_excluded", ".push("))
        .expect("sweep 缺调试排除桶入账");
    let scope_bucket = body
        .find(concat!("out_of_scope", ".push("))
        .expect("sweep 缺范围外桶入账");
    assert!(
        watch_gate < watch_bucket && watch_bucket < debug_bucket,
        "监听分桶必须先于调试桶入账，与 skip_reason 的分发顺序一致"
    );
    assert!(watch_bucket < scope_bucket);
    // 监听桶的聚合要点名配置键、说清来源，并自证不是范围判定。
    let watch_print = body
        .split_once("个库被 {} {} 监听限定跳过")
        .expect("监听排除聚合未找到")
        .1
        .split_once(");")
        .map_or("", |(statement, _)| statement);
    assert!(
        watch_print.contains("不是 MDB 范围判定")
            && watch_print.contains(concat!("watch_origin", ".describe()")),
        "监听排除聚合必须自证不是范围判定并点名来源: {watch_print}"
    );
    assert!(
        !watch_print.contains("--debug-dbnum"),
        "监听排除聚合不许借调试限定的嗓音: {watch_print}"
    );
}


/// 第四句「MDB 声明了却没解析到文件」只许说**范围之内**的库，且只在整面重扫里说。
///
/// sweep 是文件驱动的，声明了却没文件的库在三个桶里都不会出现——这一句是它在数据面
/// 唯一的出处（2026-09-07 现场的 6003 SCBDESI）。但 2026-09-08 共识 d-25 把增量数据面
/// 的范围定成 MDB 声明 ∩ 监听限定（∩ 调试限定）：域外的库不是「没文件」，是本轮
/// 「没有问过」，把它们点进这一句就是又一次嗓音混同；子集补扫没看其余目录，说
/// 「没文件」是事实性错误。sweep 依赖实库与文件系统，只能钉源码形状。
#[test]
fn the_sweep_names_unseen_declared_design_databases_only_inside_the_scope() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后是 reinit_batch")
        .0;
    // 「见过」记在范围门之前：它回答的是盘上有没有，不是进不进本轮。
    let seen_at = body
        .find(concat!("seen_design_dbnums", ".insert("))
        .expect("sweep 缺「盘上见过的设计库」登记");
    let gate_at = body
        .find("let in_scope = self.in_scope")
        .expect("sweep 缺范围门");
    assert!(seen_at < gate_at, "「盘上见过」必须记在范围门之前");
    // 第四句排在三个桶的聚合之后，且门在 SweepSurface::Full 上。
    let statement = body
        .split_once("let unseen_declared")
        .expect("sweep 缺「声明了却没解析到文件」的收尾")
        .1;
    let unseen_at = body.find("let unseen_declared").unwrap();
    for voice in ["个库不在 MDB", "监听限定跳过", "个库被 --debug-dbnum"] {
        let at = body
            .find(voice)
            .unwrap_or_else(|| panic!("缺三个桶之一: {voice}"));
        assert!(at < unseen_at, "第四句必须排在「{voice}」那个桶的聚合之后");
    }
    let gate = &body[..unseen_at];
    assert!(
        gate.rsplit("if ")
            .next()
            .is_some_and(|tail| tail.contains(concat!("SweepSurface::", "Full"))),
        "第四句必须门在 SweepSurface::Full 上，子集补扫无资格说「没文件」"
    );
    // 过滤与打印之间必须问过监听门与调试门（d-25），且措辞不借三个桶的嗓音。
    // 到 `sweep_log::note(format!(…));` 收口为止（首个 `));`），不把后面的 F6 扫进来。
    let statement = statement
        .split_once("));")
        .map_or(statement, |(statement, _)| statement);
    assert!(
        statement.contains(concat!("watch_scope_", "admits(\"DESI\""))
            && statement.contains(concat!("debug_scope_", "admits(\"DESI\"")),
        "第四句只许点名 MDB ∩ 监听限定 ∩ 调试限定之内的库: {statement}"
    );
    let print = statement
        .split_once("sweep_log::note(")
        .expect("第四句要走 sweep_log::note")
        .1;
    assert!(
        print.contains("没有解析到文件"),
        "第四句要说清是「没解析到文件」"
    );
    for voice in [
        "不在 MDB",
        "监听限定跳过",
        "--debug-dbnum",
        "不在本期执行范围",
    ] {
        assert!(
            !print.contains(voice),
            "第四句不许借「{voice}」的嗓音: {print}"
        );
    }
}


/// H1 (a)（2026-09-08）：摄入形态下目录库不进数据批次，目录换了版只有 sweep 能第一个
/// 知道。钉三件事：① 选中的 CATA 正本在范围门**之前**拐去目录版本观察并 `continue`
/// ——回到从前它就落进「不在 MDB 声明名单里」那个桶、模型面等重启；② 观察在整面重扫
/// 收尾交给 `reconcile_catalogue_versions_after_sweep`，门在 `SweepSurface::Full`，
/// 周期对账那一拍（`origin == "reconcile"`）强制复核；③ 收尾在三个桶与第四句之后、
/// 入队之前——它不是数据面的桶，不借那几句的嗓音。sweep 依赖实库，只能钉源码。
#[test]
fn the_ingest_sweep_hands_catalogue_sessions_to_the_model_face() {
    let src = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let body = src
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("fn ", "reinit_batch("))
        .expect("sweep_dirs 之后是 reinit_batch")
        .0;
    // ① 观察记在范围门之前，且随即 continue（不进 in_scope、不进三个桶）。
    let observe_at = body
        .find(concat!("catalogue_observed", ".insert("))
        .expect("sweep 缺目录库最新会话的观察");
    let gate_at = body
        .find("let in_scope = self.in_scope")
        .expect("sweep 缺范围门");
    assert!(observe_at < gate_at, "目录观察必须记在范围门之前");
    let after_observe = &body[observe_at..gate_at];
    assert!(
        after_observe.contains("continue;"),
        "目录库观察完必须 continue，不许再落进范围判定的桶"
    );
    assert!(
        !after_observe.contains("out_of_scope.push"),
        "目录库不许进「不在 MDB 声明名单里」那个桶"
    );
    // 读失败的那句不许借「无法读取最新会话的数据库文件」（那是 DESI 阶段 blocker 的嗓音）。
    let cata_read = &body[observe_at..gate_at];
    assert!(!cata_read.contains(concat!("无法读取最新会话", "的数据库文件")));
    // ② 收尾交给模型面，门在 Full，reconcile 那一拍强制。
    let handoff_at = body
        .find(concat!("reconcile_catalogue_versions_", "after_sweep("))
        .expect("sweep 收尾缺目录版本核对的交接");
    let gate = &body[..handoff_at];
    assert!(
        gate.rsplit("if ")
            .next()
            .is_some_and(|tail| tail.contains(concat!("SweepSurface::", "Full"))),
        "目录交接必须门在 SweepSurface::Full 上"
    );
    let call = &body[handoff_at..];
    let call = call.split_once(");").map_or(call, |(call, _)| call);
    assert!(
        call.contains("origin == \"reconcile\""),
        "周期对账那一拍必须强制复核: {call}"
    );
    // ③ 顺序：三个桶 → 第四句 → 目录交接 → 入队。
    let fourth_at = body.find("let unseen_declared").expect("第四句");
    let enqueue_at = body
        .find(concat!("self.enqueue_", "discovered("))
        .expect("入队");
    assert!(fourth_at < handoff_at && handoff_at < enqueue_at);
    let print = &body[handoff_at..enqueue_at];
    for voice in [
        "不在 MDB",
        "监听限定跳过",
        "--debug-dbnum",
        "不在本期执行范围",
    ] {
        assert!(!print.contains(voice), "目录交接不许借「{voice}」的嗓音");
    }
}


/// 归属不符的观察**一个字都不许写**。
///
/// 阻断路径本来就只写观察值（file_size / file_latest_sesno / scanned_at），
/// 但那恰恰是被写脏的那几个：`dbnum_watermark:8191` 挂着 amssys 的身份，
/// `file_latest_sesno` 却是 zdjsys 的 52 —— 面板上看到的是一个不存在的文件状态。
/// 这两步嵌在依赖实库的函数里，只能钉源码。
#[test]
fn a_foreign_project_observation_is_not_persisted_at_all() {
    let src = include_str!("../../dbnum_state.rs");
    let body = src
        .split_once(concat!("pub async fn ", "record_observation("))
        .expect("record_observation 未找到")
        .1;
    let guard_at = body
        .find(concat!("is_foreign_", "project"))
        .expect("record_observation 必须先挡掉归属不符的观察");
    let blocked_at = body
        .find(concat!("record_blocked_", "observation("))
        .expect("record_observation 应当有阻断落库分支");
    assert!(
        guard_at < blocked_at,
        "归属校验必须先于阻断落库：阻断分支写的正是被跨项目写脏的那几个观察字段"
    );

    let classify = src
        .split_once(concat!("pub async fn ", "classify_scan("))
        .expect("classify_scan 未找到")
        .1;
    let owner_at = classify
        .find("owner_project")
        .expect("classify_scan 必须先比对登记行的归属项目");
    let check_at = classify
        .find(concat!("check_file_against_", "state("))
        .expect("classify_scan 应当调用 check_file_against_state");
    assert!(
        owner_at < check_at,
        "归属校验要先于回退/类型判据：两个项目的文件放一起比，判据本身就没有意义"
    );
}


/// 一个 Surreal 库只服务一个主项目：别的项目的运行态系统库（SYST/COMM/MISC/GLB/GLOB）
/// 压根不该进摄入范围。
///
/// dbnum 在 AVEVA 里只在**项目内**唯一 —— 三个项目的 sys 库都是 8191，而本库的
/// 状态层（`dbnum_watermark` 的记录 id、`pe.dbnum` 聚合）
/// 全部按裸 dbnum 做键。放进来的实测后果：`dbnum_watermark:8191` 记着 amssys
/// 的身份，`file_latest_sesno` 却被 zdjsys 的值写脏。
///
/// DICT 目录库不在此列：它是被主项目依赖的数据，dbnum 也不冲突，照旧摄入。
#[test]
fn foreign_project_runtime_sys_databases_are_out_of_scope() {
    let _lease = debug_scope::test_guard();
    let mut option = DbOption::default();
    option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[8000]);

    for db_type in PROJECT_RUNTIME_SYS_TYPES {
        assert!(
            in_scope_with(&option, &scope, "AvevaMarineSample", db_type, 8191),
            "主项目自己的 {db_type} 必须摄入"
        );
        assert!(
            !in_scope_with(&option, &scope, "AvevaCatalogue", db_type, 8191),
            "别的项目的 {db_type} 不该进范围"
        );
    }

    assert!(
        in_scope_with(&option, &scope, "AvevaCatalogue", "DICT", 7006),
        "目录库是主项目依赖的数据，跨项目照旧摄入"
    );
    assert!(
        !in_scope_with(&option, &scope, "ZDJ", "DESI", 7015),
        "别的项目同号 DESI 不得抢主项目裸 dbnum 状态"
    );
}


#[test]
fn changed_file_disposition_skips_out_of_scope_and_foreign_dbs_without_escalation() {
    let _lease = watch_scope::test_guard();
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let mut option = DbOption::default();
    option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[8000]);

    // Out-of-scope PADD / PROP / ENGI / SCHE must NOT be classified as InScopeSysMeta.
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "PADD", 7322),
        super::super::ChangedFileDisposition::OutOfScope
    );
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "PROP", 7200),
        super::super::ChangedFileDisposition::OutOfScope
    );
    // When watch_scope is set, out-of-scope PADD is classified as WatchExcluded (still never escalates).
    watch_scope::set_dbnums_for_tests(vec![8000], watch_scope::Origin::Config);
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "PADD", 7322),
        super::super::ChangedFileDisposition::WatchExcluded
    );
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    // Foreign SYST/COMM/MISC and foreign DESI must skip without escalating.
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "SYST", 8191),
        super::super::ChangedFileDisposition::SkipForeignOrOutOfScope
    );
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "ZDJ", "COMM", 8192),
        super::super::ChangedFileDisposition::SkipForeignOrOutOfScope
    );
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "DESI", 7015),
        super::super::ChangedFileDisposition::SkipForeignOrOutOfScope
    );
    // In-scope main project SYST -> InScopeSysMeta; declared DESI -> DesignInScope; CATA -> CatalogueObserve.
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "SYST", 8191),
        super::super::ChangedFileDisposition::InScopeSysMeta
    );
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "DESI", 8000),
        super::super::ChangedFileDisposition::DesignInScope
    );
    assert_eq!(
        super::super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "CATA", 7000),
        super::super::ChangedFileDisposition::CatalogueObserve
    );
    watch_scope::clear_for_tests();
}


#[test]
fn unchanged_state_predicates_detect_mtime_only_touches() {
    use crate::data_interface::dbnum_state::DbnumState;
    let path = PathBuf::from(r"D:\share\AvevaMarineSample\ams000\amssys");
    let sys_state = DbnumState {
        dbnum: 8191,
        owner_project: "AvevaMarineSample".into(),
        db_type: "SYST".into(),
        file_path: path.display().to_string(),
        file_size: 4096,
        file_latest_sesno: 281,
        applied_sesno: 281,
        initialized: true,
        ..Default::default()
    };
    assert!(super::super::is_unchanged_sys_meta_state(
        &sys_state,
        "AvevaMarineSample",
        &path,
        "SYST",
        4096,
        281
    ));
    assert!(!super::super::is_unchanged_sys_meta_state(
        &sys_state,
        "AvevaMarineSample",
        &path,
        "SYST",
        4096,
        282
    ));
    assert!(!super::super::is_unchanged_sys_meta_state(
        &sys_state,
        "AvevaMarineSample",
        &path,
        "SYST",
        8192,
        281
    ));

    let desi_path = PathBuf::from(r"D:\share\AvevaMarineSample\ams000\ams8000_0001");
    let desi_state = DbnumState {
        dbnum: 8000,
        owner_project: "AvevaMarineSample".into(),
        db_type: "DESI".into(),
        file_path: desi_path.display().to_string(),
        file_size: 1024,
        file_latest_sesno: 42,
        applied_sesno: 42,
        initialized: true,
        ..Default::default()
    };
    assert!(super::super::is_unchanged_caught_up_desi_state(
        &desi_state,
        "AvevaMarineSample",
        &desi_path,
        "DESI",
        1024,
        42
    ));
    assert!(!super::super::is_unchanged_caught_up_desi_state(
        &desi_state,
        "AvevaMarineSample",
        &desi_path,
        "DESI",
        1024,
        43
    ));
    assert!(!super::super::is_unchanged_caught_up_desi_state(
        &desi_state,
        "AvevaMarineSample",
        &desi_path,
        "DESI",
        2048,
        42
    ));
}


/// ADR-107：开关关着、库里从没有水位时，Meta 库（这里是主项目的 SYST 与一个 DICT）照样发现成
/// 首载批次，设计库仍进「等待手动初始化」——新站点的启动重扫就把必备数据排进去。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn discovery_admits_never_initialized_meta_libraries_while_the_gate_is_closed() {
    use crate::data_interface::initialization_phase::DataPhase;

    let _gate_closed = crate::options::AutoInitializeNewDbnumsOverride::set(false);
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("meta_admission_test")
        .await
        .unwrap();
    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let mgr = super::super::offline_manager_for_tests();

    for (name, dbnum, db_type, meta) in [
        ("amssys", 996611, "SYST", true),
        ("ams996612_0001", 996612, "DICT", true),
        ("ams996613_0001", 996613, "DESI", false),
    ] {
        let path = write_synthetic_sweep_db(&ams_dir, name, dbnum, db_type, 10, 0);
        let outcome = mgr
            .discover_batch_on(&db, "AvevaMarineSample", &path, db_type, dbnum, 10, 0)
            .await
            .unwrap_or_else(|error| panic!("{db_type} dbnum={dbnum}: {error:#}"));
        match (outcome, meta) {
            (super::super::DiscoveryOutcome::Batch(found), true) => {
                assert_eq!(found.phase, DataPhase::Meta, "{db_type}");
                assert_eq!(found.applied_sesno, 0, "{db_type} 按首载入队");
                assert_eq!(found.file_latest_sesno, 10, "{db_type}");
            }
            (super::super::DiscoveryOutcome::AwaitingManualInitialization, false) => {}
            (super::super::DiscoveryOutcome::Batch(_), false) => {
                panic!("{db_type} 从没初始化过、开关关着：设计库要等手动初始化")
            }
            (_, true) => panic!("{db_type} 是 Meta 库：开关关着也必须入队"),
            (super::super::DiscoveryOutcome::UpToDate, false) => {
                panic!("{db_type} 文件有会话、库里没有水位，不是「已是最新」")
            }
        }
    }
}


#[tokio::test]
async fn collect_dir_sweep_facts_derives_manifest_and_extract_families_in_one_pass() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    let acp_dir = tmp.path().join("AvevaCatalogue").join("acp000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    std::fs::create_dir_all(&acp_dir).unwrap();

    let ams_sys = write_synthetic_sweep_db(&ams_dir, "amssys", 8191, "SYST", 10, 0);
    let ams_cata = write_synthetic_sweep_db(&ams_dir, "ams7000_0001", 7000, "CATA", 5, 256);
    let ams_parent = write_synthetic_sweep_db(&ams_dir, "ams7355", 7355, "DESI", 1, 0);
    let _ams_leaf = write_synthetic_sweep_db(&ams_dir, "ams7355_0001", 7355, "DESI", 2, 512);
    let ams_desi = write_synthetic_sweep_db(&ams_dir, "ams8000_0001", 8000, "DESI", 7, 1024);
    // Non-candidate copy with valid header: must be filtered before header parse.
    let _ams_copy =
        write_synthetic_sweep_db(&ams_dir, "ams8000_0001 copy", 8000, "DESI", 7, 1024);
    let acp_cata = write_synthetic_sweep_db(&acp_dir, "acp7001_0001", 7001, "CATA", 8, 0);

    crate::data_interface::project_paths::record_watch_dir_owners(
        &crate::data_interface::project_paths::WatchDirPlan {
            projects: vec![
                crate::data_interface::project_paths::ProjectWatchDirs {
                    project: "AvevaMarineSample".into(),
                    root: Some(tmp.path().join("AvevaMarineSample")),
                    db_dirs: vec![ams_dir.clone()],
                    problem: None,
                },
                crate::data_interface::project_paths::ProjectWatchDirs {
                    project: "AvevaCatalogue".into(),
                    root: Some(tmp.path().join("AvevaCatalogue")),
                    db_dirs: vec![acp_dir.clone()],
                    problem: None,
                },
            ],
        },
    );

    let watch_dirs = vec![ams_dir.clone(), acp_dir.clone()];
    let facts = super::super::collect_dir_sweep_facts(&watch_dirs, "test")
        .await
        .expect("目录枚举应当成功");
    assert_eq!(facts.len(), 2);
    // Copy filename filtered out -> only 5 candidates in ams_dir, sorted descending by size.
    assert_eq!(facts[0].candidates.len(), 5);
    assert_eq!(facts[0].candidates[0].path, ams_desi);
    assert!(facts[0].candidates[0].file_size >= facts[0].candidates[1].file_size);
    assert_eq!(facts[1].candidates.len(), 1);
    assert_eq!(facts[1].candidates[0].path, acp_cata);

    let mut option = DbOption::default();
    option.project_name = "AvevaMarineSample".to_string();
    let closure = vec![
        "AvevaMarineSample".to_string(),
        "AvevaCatalogue".to_string(),
    ];
    let priority = closure.clone();
    let (selected, blockers, _shadowed, cata_deps, identities) =
        super::super::catalogue_manifest_from_facts_with(&option, &facts, &closure, &priority);
    assert!(blockers.is_empty(), "{blockers:?}");
    assert!(selected.contains(&ams_cata) && selected.contains(&acp_cata));
    assert_eq!(cata_deps.len(), 2);
    assert!(!identities.is_empty());
    let _ = ams_sys;

    let collapse = super::super::collapse_extract_families_from_facts(&option, &facts);
    assert!(collapse.shadowed_parents.contains(&ams_parent));
    assert!(
        !collapse.duplicate_keys.contains(&("AvevaMarineSample".to_string(), 8000)),
        "copy file must be excluded before duplicate detection: {:?}",
        collapse.duplicate_keys
    );
}


#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn sweep_changed_files_on_ignores_padd_foreign_sys_and_unchanged_files() {
    use crate::data_interface::dbnum_state::DbnumState;

    struct WatchScopeClearGuard;
    impl Drop for WatchScopeClearGuard {
        fn drop(&mut self) {
            watch_scope::clear_for_tests();
        }
    }

    let _lease = watch_scope::test_guard();
    let _clear = WatchScopeClearGuard;
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("dirty_sweep_test")
        .await
        .unwrap();
    db.query(
        "CREATE dbnum_watermark:8000 SET dbnum = 8000, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams8000_0001', file_path = '', file_size = 0, \
         file_latest_sesno = 7, applied_sesno = 7, state_revision = 1, \
         confirmed_empty_baseline_sesno = 7;\
         CREATE dbnum_watermark:996502 SET dbnum = 996502, owner_project = 'AvevaMarineSample', \
         db_type = 'SYST', file_name = 'amssys', file_path = '', file_size = 0, \
         file_latest_sesno = 10, applied_sesno = 10, state_revision = 1;",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    let zdj_dir = tmp.path().join("ZDJ").join("ZDJ000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    std::fs::create_dir_all(&zdj_dir).unwrap();

    let padd_file = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 3, 0);
    let foreign_sys = write_synthetic_sweep_db(&zdj_dir, "zdjsys", 8191, "SYST", 12, 0);
    let main_sys = write_synthetic_sweep_db(&ams_dir, "amssys", 996502, "SYST", 10, 0);
    let main_desi = write_synthetic_sweep_db(&ams_dir, "ams8000_0001", 8000, "DESI", 7, 0);
    let sys_size = std::fs::metadata(&main_sys).unwrap().len();
    let desi_size = std::fs::metadata(&main_desi).unwrap().len();

    db.query(format!(
        "UPDATE dbnum_watermark:8000 SET file_path = '{}', file_size = {desi_size};\
         UPDATE dbnum_watermark:996502 SET file_path = '{}', file_size = {sys_size};",
        crate::data_interface::dbnum_state::escape_surql_str(&main_desi.display().to_string()),
        crate::data_interface::dbnum_state::escape_surql_str(&main_sys.display().to_string()),
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[8000]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    assert!(watch_scope_admits("DESI", 8000));

    let fetched = vec![
        super::super::FetchedChangedFile {
            path: padd_file,
            file_size: 1024,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&ams_dir.join("ams7322_0001")),
            sesno: Some(Ok(3)),
        },
        super::super::FetchedChangedFile {
            path: foreign_sys.clone(),
            file_size: 1024,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&foreign_sys),
            sesno: Some(Ok(12)),
        },
        super::super::FetchedChangedFile {
            path: main_sys.clone(),
            file_size: sys_size,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&main_sys),
            sesno: Some(Ok(10)),
        },
        super::super::FetchedChangedFile {
            path: main_desi.clone(),
            file_size: desi_size,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&main_desi),
            sesno: Some(Ok(7)),
        },
    ];

    // Note: `zdj_dir` isn't in global WATCH_DIR_OWNERS unless recorded; register owners via a WatchDirPlan.
    crate::data_interface::project_paths::record_watch_dir_owners(
        &crate::data_interface::project_paths::WatchDirPlan {
            projects: vec![
                crate::data_interface::project_paths::ProjectWatchDirs {
                    project: "AvevaMarineSample".into(),
                    root: Some(tmp.path().join("AvevaMarineSample")),
                    db_dirs: vec![ams_dir.clone()],
                    problem: None,
                },
                crate::data_interface::project_paths::ProjectWatchDirs {
                    project: "ZDJ".into(),
                    root: Some(tmp.path().join("ZDJ")),
                    db_dirs: vec![zdj_dir.clone()],
                    problem: None,
                },
            ],
        },
    );

    let verdict = mgr
        .sweep_changed_files_on(&db, &scope, &verdicts, "test-dirty", 4, fetched)
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Done),
        "out-of-scope PADD, foreign SYST, and unchanged SYST/DESI must not escalate"
    );
    let desi_after = DbnumState::read_on(&db, 8000).await.unwrap().unwrap();
    assert_eq!(
        desi_after.state_revision, 1,
        "unchanged DESI must skip record_observation_on write"
    );

    // When main SYST advances its session number, it must escalate to full rescan.
    let main_sys_advanced =
        write_synthetic_sweep_db(&ams_dir, "amssys", 996502, "SYST", 11, 256);
    let adv_size = std::fs::metadata(&main_sys_advanced).unwrap().len();
    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-dirty-adv",
            1,
            vec![super::super::FetchedChangedFile {
                path: main_sys_advanced.clone(),
                file_size: adv_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&main_sys_advanced),
                sesno: Some(Ok(11)),
            }]
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)),
        "in-scope SYST with advanced sesno must escalate"
    );

    // When both a DESI (8000, sesno 7 -> 8) and an in-scope SYST (996502, sesno 10 -> 11)
    // appear in the same dirty batch, escalating to full rescan must NOT advance 8000's
    // observed watermark before the escalation returns, otherwise the subsequent full sweep
    // freezes `previous_observed_sesno = 8` and leaves `merged_sesnos` empty.
    let main_desi_advanced =
        write_synthetic_sweep_db(&ams_dir, "ams8000_0001", 8000, "DESI", 8, 256);
    let desi_adv_size = std::fs::metadata(&main_desi_advanced).unwrap().len();
    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-dirty-escalate-preserves-obs",
            2,
            vec![
                super::super::FetchedChangedFile {
                    path: main_desi_advanced.clone(),
                    file_size: desi_adv_size,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&main_desi_advanced),
                    sesno: Some(Ok(8)),
                },
                super::super::FetchedChangedFile {
                    path: main_sys_advanced.clone(),
                    file_size: adv_size,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&main_sys_advanced),
                    sesno: Some(Ok(11)),
                },
            ]
        )
        .await
        .unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)));
    let desi_after_escalate = DbnumState::read_on(&db, 8000).await.unwrap().unwrap();
    assert_eq!(
        desi_after_escalate.file_latest_sesno, 7,
        "escalating fast-path must not pre-bump DESI file_latest_sesno before full sweep runs"
    );
}


#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn sweep_changed_files_on_does_not_poison_previous_observed_sesno_when_later_file_escalates() {
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::sessions_merged_after;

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
        .use_db("dirty_sweep_escalate_regression")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();

    let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 126, 256);
    let comm_path = write_synthetic_sweep_db(&ams_dir, "amscom", 8190, "COMM", 1, 0);
    let desi_size = std::fs::metadata(&desi_path).unwrap().len();
    let comm_size = std::fs::metadata(&comm_path).unwrap().len();

    db.query(format!(
        "CREATE dbnum_watermark:7998 SET dbnum = 7998, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7998_0001', file_path = '{}', file_size = {desi_size}, \
         file_latest_sesno = 125, applied_sesno = 125, state_revision = 1;\
         CREATE dbnum_watermark:8190 SET dbnum = 8190, owner_project = 'AvevaMarineSample', \
         db_type = 'COMM', file_name = 'amscom', \
         file_path = '\\\\\\\\192.168.1.5\\\\e3dproj\\\\AvevaMarineSample\\\\ams000\\\\amscom', \
         file_size = {comm_size}, file_latest_sesno = 1, applied_sesno = 1, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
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

    // Path-sorted order puts `ams7998_0001` (DESI:7998, sesno 125->126) BEFORE
    // `amscom` (COMM:8190, pointing at old share path -> triggers escalation).
    let fetched = vec![
        super::super::FetchedChangedFile {
            path: desi_path.clone(),
            file_size: desi_size,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&desi_path),
            sesno: Some(Ok(126)),
        },
        super::super::FetchedChangedFile {
            path: comm_path.clone(),
            file_size: comm_size,
            modified_ms: None,
            info: super::super::try_parse_db_basic_info(&comm_path),
            sesno: Some(Ok(1)),
        },
    ];

    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-533646-regression",
            2,
            fetched
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)),
        "amscom pointing to old share path must escalate"
    );

    // (b) 7998 watermark must remain 100% untouched (file_latest_sesno=125, state_revision=1).
    let state_7998 = DbnumState::read_on(&db, 7998).await.unwrap().unwrap();
    assert_eq!(state_7998.file_latest_sesno, 125);
    assert_eq!(state_7998.state_revision, 1);

    // (c) Subsequent full-sweep scan_and_check_file_on must freeze previous_observed_sesno == 125
    // so sessions_merged_after(&[126], check.previous_observed_sesno) produces [126], never [].
    let check = mgr
        .scan_and_check_file_on(
            &db,
            "AvevaMarineSample",
            &desi_path,
            "ams7998_0001",
            "DESI",
            7998,
            126,
        )
        .await;
    assert_eq!(check.gate, super::super::ScanGate::Proceed);
    assert_eq!(check.previous_observed_sesno, 125);
    assert_eq!(sessions_merged_after(&[126], check.previous_observed_sesno), vec![126]);
}


#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn prefetch_changed_file_skips_directories_and_preserves_deleted_file_escalation() {
    use std::cell::Cell;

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
        .use_db("dirty_sweep_dir_skip_test")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();

    // Notice `is_candidate_db_file(".../ams000")` is true because `ams000` matches `ams` + `000`,
    // which is why RecommendedWatcher directory self-events used to reach `sweep_changed_files`.
    assert!(is_candidate_db_file(&ams_dir));

    let watched_keys = super::super::watched_dir_key_set(std::slice::from_ref(&ams_dir));
    assert!(super::super::is_watched_dir_path(&ams_dir, &watched_keys));

    let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 134, 256);
    let desi_size = std::fs::metadata(&desi_path).unwrap().len();
    db.query(format!(
        "CREATE dbnum_watermark:7998 SET dbnum = 7998, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7998_0001', file_path = '{}', file_size = {desi_size}, \
         file_latest_sesno = 134, applied_sesno = 134, initialized = true, \
         confirmed_empty_baseline_sesno = 134, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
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

    // Directory path must return `None` from prefetch and never trigger header-unreadable escalation.
    let dir_parse_calls = Cell::new(0usize);
    let dir_fetched = super::super::prefetch_changed_file_with(ams_dir.clone(), |p| {
        dir_parse_calls.set(dir_parse_calls.get() + 1);
        super::super::try_parse_db_basic_info(p)
    });
    assert!(dir_fetched.is_none(), "directory must be skipped by prefetch");
    assert_eq!(dir_parse_calls.get(), 0, "directory must never open as file");

    let desi_fetched =
        super::super::prefetch_changed_file_with(desi_path.clone(), super::super::try_parse_db_basic_info)
            .map(|mut item| {
                item.sesno = Some(Ok(134));
                item
            });
    let fetched: Vec<_> = [dir_fetched, desi_fetched].into_iter().flatten().collect();
    assert_eq!(fetched.len(), 1);

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7998]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    let verdict = mgr
        .sweep_changed_files_on(&db, &scope, &verdicts, "test-dir-no-escalate", 2, fetched)
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Done),
        "ams000 directory event must not escalate fast-path to full rescan"
    );

    // A genuinely deleted DB file is not a directory and must STILL produce `info: None` -> Escalate.
    let deleted_path = ams_dir.join("ams8000_0001");
    let missing_fetched =
        super::super::prefetch_changed_file_with(deleted_path.clone(), super::super::try_parse_db_basic_info)
            .expect("deleted file still produces FetchedChangedFile");
    assert!(missing_fetched.info.is_none());
    let escalate_verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-deleted-still-escalates",
            1,
            vec![missing_fetched]
        )
        .await
        .unwrap();
    assert!(
        matches!(escalate_verdict, super::super::DirtySweepVerdict::Escalate(_)),
        "deleted candidate DB file must still escalate"
    );
}


/// GitHub #167：文件事件快道只核对本轮变了的那几份文件，它的 blockers / shadowed
/// 是**局部清单**。并进活动 epoch 之后，上一轮整面重扫给别的库记的阻断与遮蔽必须
/// 原样留着，epoch 也不许换（换 epoch 会让运行中任务的 `job.epoch_id` 对不上，
/// 它的 `mark_failed` 从此被静默忽略）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn the_fast_path_merges_into_the_active_epoch_instead_of_replacing_its_manifest() {
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::initialization_phase::{
        DataPhase, InitializationCoordinator, PhaseBlocker,
    };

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
        .use_db("fast_path_merge_epoch")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();
    let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 2, 256);
    let desi_size = std::fs::metadata(&desi_path).unwrap().len();
    db.query(format!(
        "CREATE dbnum_watermark:7998 SET dbnum = 7998, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7998_0001', file_path = '{}', file_size = {desi_size}, \
         file_latest_sesno = 1, applied_sesno = 1, initialized = true, \
         confirmed_empty_baseline_sesno = 1, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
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

    // 活动 epoch 里已经有整面重扫装好的清单：别的库一条阻断、一条遮蔽。
    let coordinator = InitializationCoordinator::global();
    let epoch = coordinator.begin_discovery();
    coordinator.install_manifest(
        epoch,
        [DataPhase::Design],
        false,
        [PhaseBlocker::new(DataPhase::Design, "dbnum=8000 同号多文件")
            .with_dbnum(8000)
            .with_project("AvevaMarineSample")],
    );
    coordinator.set_shadowed(
        epoch,
        vec!["CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()],
    );

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7998]);
    let verdicts = super::super::CachedExtractVerdicts::default();
    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-fast-path-merge",
            1,
            vec![super::super::FetchedChangedFile {
                path: desi_path.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&desi_path),
                sesno: Some(Ok(2)),
            }]
        )
        .await
        .unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Done));

    let snapshot = coordinator.snapshot();
    assert_eq!(
        snapshot.epoch_id, epoch,
        "快道不许换 epoch：换掉之后运行中任务的 job.epoch_id 对不上，它的 mark_failed 会被静默忽略"
    );
    assert!(
        snapshot
            .blockers
            .contains(&"design: dbnum=8000 同号多文件".to_string()),
        "别的库的阻断被快道的局部清单顶掉了: {:?}",
        snapshot.blockers
    );
    assert!(
        snapshot
            .shadowed
            .contains(&"CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()),
        "别的库的遮蔽被快道的局部清单顶掉了: {:?}",
        snapshot.shadowed
    );
    // 本轮发现的那条行照常入队，并记进活动 epoch 的账。
    assert!(
        DbnumState::read_on(&db, 7998)
            .await
            .unwrap()
            .is_some(),
        "7998 的登记行必须还在"
    );
}


/// 枚举线程异常退出时，重扫不许把「空候选」当成「这些目录里没有库」：那会装一份
/// 空清单、宣告 `data_ready`，把整片库的阻断一起抹掉。这条钉源码——真正让
/// `spawn_blocking` panic 需要往 blocking 池里塞一个必 panic 的闭包，代价远大于
/// 它证明的东西。
#[test]
fn a_failed_directory_enumeration_never_installs_an_empty_manifest() {
    let source = concat!(include_str!("../../increment_manager.rs"), "\n", include_str!("../../increment_manager/watch_helpers.rs"));
    let sweep = source
        .split_once(concat!("async fn ", "sweep_dirs("))
        .expect("sweep_dirs 未找到")
        .1
        .split_once(concat!("async fn ", "sweep_changed_files("))
        .expect("sweep_dirs 之后应当是 sweep_changed_files")
        .0;
    let failure = sweep
        .find("目录枚举失败，本轮不装清单")
        .expect("枚举失败必须有单独的处理分支，不能与正常路共用装清单");
    let bail = sweep[failure..]
        .find("return Ok(());")
        .expect("枚举失败要早退");
    // 正常路的装清单在 `enqueue_discovered` 里，sweep_dirs 这一层能钉的是
    // 「失败分支必须在入队调用之前早退」——早退之后就走不到装清单那一步。
    let enqueue = sweep
        .find("self.enqueue_discovered(")
        .expect("正常路仍要入队");
    assert!(
        failure < enqueue && failure + bail < enqueue,
        "枚举失败的分支必须在入队（及其后的装清单）之前 return: {sweep}"
    );
    assert!(
        !sweep[failure..failure + bail].contains("begin_discovery()"),
        "枚举失败不许开新 epoch，否则运行中任务的行全部失效: {}",
        &sweep[failure..failure + bail]
    );
    assert!(
        sweep[failure..failure + bail].contains("merge_blockers("),
        "枚举失败要往活动 epoch 追加一条阻断，而不是静默跳过: {}",
        &sweep[failure..failure + bail]
    );
    // 错误不许在 `collect_dir_sweep_facts` 里被吞成空 Vec。
    let collect = source
        .split_once(concat!("async fn ", "collect_dir_sweep_facts("))
        .expect("collect_dir_sweep_facts 未找到")
        .1
        .split_once("    // 并发读头 + 单次 metadata")
        .expect("收集函数边界")
        .0;
    assert!(
        collect.contains("anyhow::bail!("),
        "线程异常必须上浮成 Err，不能 return Vec::new(): {collect}"
    );
    assert!(
        !collect.contains("本轮按空候选降级"),
        "空候选冒充完整结论正是这个缺陷: {collect}"
    );
}


/// GitHub #167 行为测试 (a)：快道跑完后，别的库既有的阻断（blockers）、遮蔽名单
/// （shadowed）以及各阶段总数（phases.total）必须保持不变，同时快道本轮新产生的
/// 阻断、遮蔽与入队行并入活动 epoch（含「仅遮蔽、无入队/无阻断」路径）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn fast_path_preserves_other_dbs_blockers_shadowed_and_phase_totals() {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::initialization_phase::{
        DataPhase, InitializationCoordinator, PhaseBlocker,
    };
    use crate::data_interface::task_registry::TaskRegistry;

    struct WatchScopeClearGuard;
    impl Drop for WatchScopeClearGuard {
        fn drop(&mut self) {
            watch_scope::clear_for_tests();
        }
    }

    let _lease = watch_scope::test_guard();
    let _clear = WatchScopeClearGuard;
    watch_scope::set_dbnums_for_tests(vec![7811, 7812, 7813, 7814], watch_scope::Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("fast_path_preserves_global_manifest")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();

    let desi_ok = write_synthetic_sweep_db(&ams_dir, "ams7811_0001", 7811, "DESI", 2, 256);
    let desi_err = write_synthetic_sweep_db(&ams_dir, "ams7812_0001", 7812, "DESI", 3, 256);
    let desi_shadow = write_synthetic_sweep_db(&ams_dir, "ams7813", 7813, "DESI", 1, 256);
    let desi_shadow_only = write_synthetic_sweep_db(&ams_dir, "ams7814", 7814, "DESI", 1, 256);
    let ok_size = std::fs::metadata(&desi_ok).unwrap().len();
    let err_size = std::fs::metadata(&desi_err).unwrap().len();
    let shadow_size = std::fs::metadata(&desi_shadow).unwrap().len();
    let shadow_only_size = std::fs::metadata(&desi_shadow_only).unwrap().len();

    db.query(format!(
        "CREATE dbnum_watermark:7811 SET dbnum = 7811, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7811_0001', file_path = '{}', file_size = {ok_size}, \
         file_latest_sesno = 1, applied_sesno = 1, initialized = true, \
         confirmed_empty_baseline_sesno = 1, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&desi_ok.display().to_string()),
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

    // 先模拟一轮整面重扫装好全局清单：Meta=2、Catalogue=1、Design=4，并带别的库的阻断与遮蔽。
    let coordinator = InitializationCoordinator::global();
    let epoch = coordinator.begin_discovery();
    coordinator.install_manifest(
        epoch,
        [DataPhase::Design],
        false,
        [PhaseBlocker::new(DataPhase::Design, "dbnum=8000 同号多文件")
            .with_dbnum(8000)
            .with_project("AvevaMarineSample")],
    );
    coordinator.set_phase_totals(
        epoch,
        [
            DataPhase::Meta,
            DataPhase::Meta,
            DataPhase::Catalogue,
            DataPhase::Design,
            DataPhase::Design,
            DataPhase::Design,
            DataPhase::Design,
        ],
    );
    coordinator.set_shadowed(
        epoch,
        vec!["CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()],
    );

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    let scope = UpdateScope::for_tests("/ALL", &[7811, 7812, 7813, 7814]);
    let mut verdicts = super::super::CachedExtractVerdicts::default();
    verdicts.represented.insert(desi_shadow.clone());
    verdicts.represented.insert(desi_shadow_only.clone());

    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-167-preserve-globals",
            3,
            vec![
                super::super::FetchedChangedFile {
                    path: desi_ok.clone(),
                    file_size: ok_size,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_ok),
                    sesno: Some(Ok(2)),
                },
                super::super::FetchedChangedFile {
                    path: desi_err.clone(),
                    file_size: err_size,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_err),
                    sesno: Some(Err("simulated smb timeout".to_string())),
                },
                super::super::FetchedChangedFile {
                    path: desi_shadow.clone(),
                    file_size: shadow_size,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_shadow),
                    sesno: Some(Ok(1)),
                },
            ],
        )
        .await
        .unwrap();
    assert!(matches!(verdict, super::super::DirtySweepVerdict::Done));

    let snap = coordinator.snapshot();
    assert_eq!(snap.epoch_id, epoch, "快道不得开启新 epoch");
    assert!(
        snap.blockers
            .contains(&"design: dbnum=8000 同号多文件".to_string()),
        "别的库既有的 blocker 必须原样保留: {:?}",
        snap.blockers
    );
    assert!(
        snap.blockers
            .iter()
            .any(|b| b.contains("dbnum=7812 最新会话号读取失败")),
        "快道本轮新查出的 blocker 必须并入活动 epoch: {:?}",
        snap.blockers
    );
    assert!(
        snap.shadowed
            .contains(&"CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()),
        "别的库既有的 shadowed 必须原样保留: {:?}",
        snap.shadowed
    );
    let expected_shadow_7813 = format!("DESI:7813:AvevaMarineSample:{}", desi_shadow.display());
    assert!(
        snap.shadowed.contains(&expected_shadow_7813),
        "快道本轮新查出的 shadowed 必须并入活动 epoch: {:?}",
        snap.shadowed
    );
    assert_eq!(
        snap.phases.get("meta").map(|p| p.total),
        Some(2),
        "Meta 阶段总数必须保持不变: {:?}",
        snap.phases
    );
    assert_eq!(
        snap.phases.get("catalogue").map(|p| p.total),
        Some(1),
        "Catalogue 阶段总数必须保持不变: {:?}",
        snap.phases
    );
    assert_eq!(
        snap.phases.get("design").map(|p| p.total),
        Some(5),
        "Design 阶段总数应在既有 4 基础上仅增补新收养的 1 条行（不得被局部清单覆写成 1）: {:?}",
        snap.phases
    );

    // 仅观察到 shadowed（无 params、无 blockers）时也应把 shadowed 并入活动 epoch，且不覆写其余全局状态。
    let verdict_shadow_only = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-167-shadowed-only",
            1,
            vec![super::super::FetchedChangedFile {
                path: desi_shadow_only.clone(),
                file_size: shadow_only_size,
                modified_ms: None,
                info: super::super::try_parse_db_basic_info(&desi_shadow_only),
                sesno: Some(Ok(1)),
            }],
        )
        .await
        .unwrap();
    assert!(matches!(verdict_shadow_only, super::super::DirtySweepVerdict::Done));
    let snap2 = coordinator.snapshot();
    assert_eq!(snap2.epoch_id, epoch);
    let expected_shadow_7814 =
        format!("DESI:7814:AvevaMarineSample:{}", desi_shadow_only.display());
    assert!(
        snap2.shadowed.contains(&expected_shadow_7814),
        "仅遮蔽快道也应把新遮蔽项并入活动 epoch: {:?}",
        snap2.shadowed
    );
    assert_eq!(snap2.phases.get("meta").map(|p| p.total), Some(2));
    assert_eq!(snap2.phases.get("catalogue").map(|p| p.total), Some(1));
    assert_eq!(snap2.phases.get("design").map(|p| p.total), Some(5));

    // 清理测试排进全局调度器的 7811 排队行，避免串味其他测试。
    let scheduler = BatchScheduler::global();
    if let Some(row) = scheduler.snapshot().into_iter().find(|r| r.dbnum == 7811) {
        assert_eq!(row.epoch_id, epoch, "快道入队行必须挂在活动 epoch 上");
        let mut covered = DbnumState::read_on(&db, 7811).await.unwrap().unwrap();
        covered.applied_sesno = row.end_sesno;
        covered.initialized = true;
        let _ = scheduler.retire_covered_window(TaskRegistry::global(), &row.task_id, &covered);
    }
}


/// GitHub #167 行为测试 (b)：快道处理多份文件时，排在升格文件之前的多个库都不会被提前
/// 写入观察水位；升格后的整面重扫经 `scan_and_check_file_on` + `discover_batch_on`
/// 产出的待入队批次 `previous_observed_sesno` 精确等于事件前观察值。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn fast_path_escalation_preserves_pre_event_baseline_for_leading_batches() {
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::manual_update::sessions_merged_after;

    struct WatchScopeClearGuard;
    impl Drop for WatchScopeClearGuard {
        fn drop(&mut self) {
            watch_scope::clear_for_tests();
        }
    }

    let _lease = watch_scope::test_guard();
    let _clear = WatchScopeClearGuard;
    watch_scope::set_dbnums_for_tests(vec![7821, 7822, 7823], watch_scope::Origin::Config);

    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("increment")
        .use_db("fast_path_escalation_batch_baseline")
        .await
        .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    std::fs::create_dir_all(&ams_dir).unwrap();

    let desi_a = write_synthetic_sweep_db(&ams_dir, "ams7821_0001", 7821, "DESI", 126, 256);
    let desi_b = write_synthetic_sweep_db(&ams_dir, "ams7822_0001", 7822, "DESI", 42, 256);
    // 7823 的登记路径仍留在盘上，新事件路径不同 → 触发登记行身份护栏升格整面重扫。
    let desi_c_old = write_synthetic_sweep_db(&ams_dir, "ams7823_0001", 7823, "DESI", 10, 256);
    let desi_c_new = write_synthetic_sweep_db(&ams_dir, "ams7823_0002", 7823, "DESI", 11, 256);

    let size_a = std::fs::metadata(&desi_a).unwrap().len();
    let size_b = std::fs::metadata(&desi_b).unwrap().len();
    let size_c_old = std::fs::metadata(&desi_c_old).unwrap().len();
    let size_c_new = std::fs::metadata(&desi_c_new).unwrap().len();

    db.query(format!(
        "CREATE dbnum_watermark:7821 SET dbnum = 7821, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7821_0001', file_path = '{}', file_size = {size_a}, \
         file_latest_sesno = 125, applied_sesno = 125, initialized = true, state_revision = 1;\
         CREATE dbnum_watermark:7822 SET dbnum = 7822, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7822_0001', file_path = '{}', file_size = {size_b}, \
         file_latest_sesno = 40, applied_sesno = 40, initialized = true, state_revision = 1;\
         CREATE dbnum_watermark:7823 SET dbnum = 7823, owner_project = 'AvevaMarineSample', \
         db_type = 'DESI', file_name = 'ams7823_0001', file_path = '{}', file_size = {size_c_old}, \
         file_latest_sesno = 10, applied_sesno = 10, initialized = true, state_revision = 1;",
        crate::data_interface::dbnum_state::escape_surql_str(&desi_a.display().to_string()),
        crate::data_interface::dbnum_state::escape_surql_str(&desi_b.display().to_string()),
        crate::data_interface::dbnum_state::escape_surql_str(&desi_c_old.display().to_string()),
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
    let scope = UpdateScope::for_tests("/ALL", &[7821, 7822, 7823]);
    let verdicts = super::super::CachedExtractVerdicts::default();

    let verdict = mgr
        .sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-167-escalate-baseline",
            3,
            vec![
                super::super::FetchedChangedFile {
                    path: desi_a.clone(),
                    file_size: size_a,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_a),
                    sesno: Some(Ok(126)),
                },
                super::super::FetchedChangedFile {
                    path: desi_b.clone(),
                    file_size: size_b,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_b),
                    sesno: Some(Ok(42)),
                },
                super::super::FetchedChangedFile {
                    path: desi_c_new.clone(),
                    file_size: size_c_new,
                    modified_ms: None,
                    info: super::super::try_parse_db_basic_info(&desi_c_new),
                    sesno: Some(Ok(11)),
                },
            ],
        )
        .await
        .unwrap();
    assert!(
        matches!(verdict, super::super::DirtySweepVerdict::Escalate(_)),
        "排在后面的 7823 登记旧文件仍在盘上，快道必须升格为整面重扫"
    );

    // 排在升格文件之前的 7821 / 7822 观察值完全未被快道污染。
    let state_a = DbnumState::read_on(&db, 7821).await.unwrap().unwrap();
    let state_b = DbnumState::read_on(&db, 7822).await.unwrap().unwrap();
    assert_eq!((state_a.file_latest_sesno, state_a.state_revision), (125, 1));
    assert_eq!((state_b.file_latest_sesno, state_b.state_revision), (40, 1));

    // 升格后的整面重扫：两库的入队批次基线必须精确等于事件前观察值（125 与 40）。
    let check_a = mgr
        .scan_and_check_file_on(&db, "AvevaMarineSample", &desi_a, "ams7821_0001", "DESI", 7821, 126)
        .await;
    assert_eq!(check_a.gate, super::super::ScanGate::Proceed);
    assert_eq!(check_a.previous_observed_sesno, 125);
    let super::super::DiscoveryOutcome::Batch(batch_a) = mgr
        .discover_batch_on(
            &db,
            "AvevaMarineSample",
            &desi_a,
            "DESI",
            7821,
            126,
            check_a.previous_observed_sesno,
        )
        .await
        .unwrap()
    else {
        panic!("7821 应产出待入队批次");
    };
    assert_eq!(batch_a.previous_observed_sesno, 125);
    assert_eq!(
        sessions_merged_after(&[126], batch_a.previous_observed_sesno),
        vec![126]
    );

    let check_b = mgr
        .scan_and_check_file_on(&db, "AvevaMarineSample", &desi_b, "ams7822_0001", "DESI", 7822, 42)
        .await;
    assert_eq!(check_b.gate, super::super::ScanGate::Proceed);
    assert_eq!(check_b.previous_observed_sesno, 40);
    let super::super::DiscoveryOutcome::Batch(batch_b) = mgr
        .discover_batch_on(
            &db,
            "AvevaMarineSample",
            &desi_b,
            "DESI",
            7822,
            42,
            check_b.previous_observed_sesno,
        )
        .await
        .unwrap()
    else {
        panic!("7822 应产出待入队批次");
    };
    assert_eq!(batch_b.previous_observed_sesno, 40);
    assert_eq!(
        sessions_merged_after(&[41, 42], batch_b.previous_observed_sesno),
        vec![41, 42]
    );
}


/// GitHub #167 行为测试 (c)：阻塞线程 panic/异常退出时，`collect_dir_sweep_facts` 与
/// `catalogue_manifest_for_dirs` 返回 `Err`（绝不按空继续跑），`sweep_dirs` 不装空清单、
/// 不换 epoch、不宣告 `data_ready`，且不刷新 `cache_extract_verdicts` 判决缓存。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn blocking_thread_panic_returns_error_without_wiping_manifest_or_extract_cache() {
    use crate::data_interface::extract_family::CollapseResult;
    use crate::data_interface::initialization_phase::{
        DataPhase, InitializationCoordinator, PhaseBlocker,
    };

    struct TestHooksGuard {
        prev_verdicts: Option<super::super::CachedExtractVerdicts>,
    }
    impl Drop for TestHooksGuard {
        fn drop(&mut self) {
            *super::super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            *super::super::TEST_FORCE_HEADER_READ_PANIC_PATH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            *super::super::TEST_OVERRIDE_SWEEP_SCOPE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            *super::super::LAST_EXTRACT_VERDICTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.prev_verdicts.take();
            watch_scope::clear_for_tests();
        }
    }

    let _lease = watch_scope::test_guard();
    let _guard = TestHooksGuard {
        prev_verdicts: super::super::cached_extract_verdicts(),
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
    let other_dir = tmp.path().join("AvevaMarineSample").join("ams001");
    std::fs::create_dir_all(&ams_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    let candidate = write_synthetic_sweep_db(&ams_dir, "ams7829_0001", 7829, "DESI", 1, 128);

    let mut mgr = super::super::offline_manager_for_tests();
    mgr.db_option.project_name = "AvevaMarineSample".to_string();
    Arc::make_mut(&mut mgr.watcher).watch_dirs = vec![ams_dir.clone(), other_dir.clone()];

    // 1) 目录枚举阻塞线程 panic → collect_dir_sweep_facts / catalogue_manifest_for_dirs 直接返回 Err。
    *super::super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ams_dir.clone());
    let walk_err = super::super::collect_dir_sweep_facts(std::slice::from_ref(&ams_dir), "test-walk-panic")
        .await
        .err()
        .expect("枚举线程 panic 必须返回 Err，不得退化为空 Vec");
    assert!(
        walk_err.to_string().contains("目录枚举线程异常退出"),
        "错误信息应点明枚举线程异常: {walk_err:#}"
    );

    // 2) 并发读头阻塞线程（try_remote_io）panic → catalogue_manifest_for_dirs 直接返回 Err。
    *super::super::TEST_FORCE_HEADER_READ_PANIC_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(candidate.clone());
    let header_err = mgr
        .catalogue_manifest_for_dirs(std::slice::from_ref(&ams_dir))
        .await
        .err()
        .expect("读头阻塞线程 panic 必须返回 Err，不得装空清单");
    assert!(
        header_err.to_string().contains("目录文件头读取线程异常退出"),
        "错误信息应点明读头线程异常: {header_err:#}"
    );

    // 3) 预置活动 epoch 清单与非空抽取家族判决缓存；整面 sweep_dirs 遇枚举线程 panic：
    //    不得装空清单、不得换 epoch、不得宣告 data_ready、不得覆写判决缓存。
    let seeded_parent = ams_dir.join("ams7999");
    let seeded_collapse = CollapseResult {
        selected: Vec::new(),
        shadowed_parents: vec![seeded_parent.clone()],
        shadowed_aliases: Vec::new(),
        duplicate_keys: [("AvevaMarineSample".to_string(), 7888u32)]
            .into_iter()
            .collect(),
        mismatches: Vec::new(),
    };
    super::super::cache_extract_verdicts(&seeded_collapse);

    let coordinator = InitializationCoordinator::global();
    let epoch = coordinator.begin_discovery();
    coordinator.install_manifest(
        epoch,
        [DataPhase::Design],
        false,
        [PhaseBlocker::new(DataPhase::Design, "dbnum=8000 既有阻断")
            .with_dbnum(8000)
            .with_project("AvevaMarineSample")],
    );
    coordinator.set_phase_totals(epoch, [DataPhase::Meta, DataPhase::Design, DataPhase::Design]);
    coordinator.set_shadowed(
        epoch,
        vec!["CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()],
    );

    *super::super::TEST_OVERRIDE_SWEEP_SCOPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(("test-enum-panic".to_string(), UpdateScope::for_tests("/ALL", &[7829])));
    *super::super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ams_dir.clone());
    mgr.sweep_dirs(
        "test-enum-panic",
        vec![ams_dir.clone()],
        super::super::SweepSurface::Full,
    )
    .await
    .unwrap();

    let snap = coordinator.snapshot();
    assert_eq!(snap.epoch_id, epoch, "枚举异常不得开新 epoch");
    assert!(!snap.data_ready, "枚举异常不得装空清单并宣告 data_ready");
    assert!(
        snap.blockers.contains(&"design: dbnum=8000 既有阻断".to_string()),
        "原有阻断必须保留: {:?}",
        snap.blockers
    );
    assert!(
        snap.blockers
            .iter()
            .any(|b| b.contains("监控目录枚举失败，本轮清单未刷新")),
        "枚举失败必须往活动 epoch 追加 Meta 阻断: {:?}",
        snap.blockers
    );
    assert!(
        snap.shadowed
            .contains(&"CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string()),
        "原有遮蔽名单必须保留: {:?}",
        snap.shadowed
    );
    assert_eq!(snap.phases.get("meta").map(|p| p.total), Some(1));
    assert_eq!(snap.phases.get("design").map(|p| p.total), Some(2));

    let cached = super::super::cached_extract_verdicts().expect("判决缓存必须还在");
    assert!(
        cached.represented.contains(&seeded_parent)
            && cached.dupes.contains(&("AvevaMarineSample".to_string(), 7888)),
        "枚举异常不得清空或覆盖抽取家族判决缓存: {cached:?}"
    );

    // 4) RemountedSubset 补扫缺失目录（missing_dirs）的第二次阻塞枚举线程 panic：
    //    不得用局部事实刷新 cache_extract_verdicts，原有非空判决缓存必须原样保留。
    let empty_remount_dir = tmp.path().join("AvevaMarineSample").join("ams002");
    std::fs::create_dir_all(&empty_remount_dir).unwrap();
    Arc::make_mut(&mut mgr.watcher).watch_dirs =
        vec![empty_remount_dir.clone(), other_dir.clone()];
    *super::super::TEST_OVERRIDE_SWEEP_SCOPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
        "test-remount-missing-panic".to_string(),
        UpdateScope::for_tests("/ALL", &[7829]),
    ));
    // 仅在枚举 missing_dirs 里的 other_dir 时注入 panic（empty_remount_dir 正常完成）。
    *super::super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(other_dir.clone());
    let _ = std::fs::remove_file(&candidate);
    mgr.sweep_dirs(
        "test-remount-missing-panic",
        vec![empty_remount_dir],
        super::super::SweepSurface::RemountedSubset,
    )
    .await
    .unwrap();

    let cached_after_remount = super::super::cached_extract_verdicts().expect("补扫异常后判决缓存必须还在");
    assert!(
        cached_after_remount.represented.contains(&seeded_parent)
            && cached_after_remount
                .dupes
                .contains(&("AvevaMarineSample".to_string(), 7888)),
        "补扫缺失目录线程异常不得刷新空/局部判决缓存: {cached_after_remount:?}"
    );
}
