use super::*;
use super::super::*;

#[cfg(test)]
fn pin_slice<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    src.split_once(start).unwrap_or_else(|| panic!("missing start `{start}`")).1
        .split_once(end).unwrap_or_else(|| panic!("missing end `{end}`")).0
}

#[cfg(test)]
fn assert_contains_all(body: &str, needles: &[&str]) {
    for n in needles { assert!(body.contains(n), "missing `{n}` in:\n{body}"); }
}

#[test]
fn direct_dbnum_initialization_prepares_catalogue_dependencies_before_scanning_target() {
    let direct = pin_slice(
        &concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs")),
        "pub async fn initialize_project_dbnum_baseline(",
        "pub async fn initialize_project_sys_metadata(",
    );
    let prepare = direct.find("prepare_dependency_manifests_for_initialization()").expect("dependency preparation");
    let target_scan = direct.find("scan_project_candidates(").expect("target scan");
    assert!(prepare < target_scan, "依赖清单必须在目标 DESI 扫描/写入前准备");
    let manager = include_str!("../../increment_manager.rs")
        .split_once("fn prepare_dependency_manifests_for_initialization(")
        .expect("preparation helper")
        .1
        .split_once("/// F6：")
        .expect("helper boundary").0;
    assert!(manager.contains("catalogue_manifest_for_dirs(&watch_dirs)"));
    assert!(manager.contains("DependencyScanUpdate::scanned("));
    assert!(!manager.contains(".in_scope("), "依赖解析不得走 DESI watch 范围门");
    assert!(!manager.contains("watch_scope::"), "依赖解析不得读取 watch 限定状态");
}

#[tokio::test]
async fn generation_lock_is_shared_by_root() {
    let first = generation_root_lock("123/456");
    let second = generation_root_lock("123/456");
    let weak = Arc::downgrade(&first);
    let guard = first.lock().await;
    assert!(second.try_lock().is_err(), "同一模型根的 worker 与按需生成必须串行");
    drop(guard);
    assert!(second.try_lock().is_ok());
    drop(first);
    drop(second);
    assert!(weak.upgrade().is_none(), "the keyed-lock registry must not retain every historical root");
}

#[test]
fn generation_lock_registry_prunes_dead_keys() {
    let key = "test/dead-generation-root".to_string();
    let lock = Arc::new(AsyncMutex::new(()));
    GENERATION_ROOT_LOCKS.insert(key.clone(), Arc::downgrade(&lock));
    drop(lock);
    prune_generation_root_locks();
    assert!(!GENERATION_ROOT_LOCKS.contains_key(&key));
}

/// `execute_one_dbnum` 曾经收集一次增量窗口只为算 `changed_elements` 和 DESI 单元
/// 完整解析第二遍。非 DESI 库（SYST/CATA/DICT）尤其亏——第一趟整份结果只换来两个
/// 标量；实测 dbnum=250206 单趟 collect 就要 5 分多钟。
#[test]
fn execute_one_dbnum_collects_the_window_exactly_once() {
    let src = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src.split_once(concat!("async fn ", "execute_one_dbnum")).expect("execute_one_dbnum 未找到").1;
    let body = body
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(body);
    let collects = body.matches("collect_window_for_candidate(").count();
    assert_eq!(
        collects, 1,
        "execute_one_dbnum 只应收集一次增量窗口（经 collect_window_for_candidate 统一入口），\
         实际 {collects} 次"
    );
    assert_eq!(body.matches("collect_changes(").count(), 0, "执行体不得绕过 collect_window 直调回放收集——那会造出第二个口径决定点");
    assert!(body.contains("apply_one_precollected_in("), "收集结果必须交给单库预收集通道，否则 pipeline 会把同一文件重新解析一遍");
}

/// 空保存与净窗口内自抵消的会话。fresh 与 crash replay 两条成功路径都读取
/// `session_sesnos`，并继续经过入队时冻结的 `previous_observed_sesno` 过滤。
#[test]
fn execute_receipt_uses_the_collected_session_manifest() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once(concat!("async fn ", "execute_one_dbnum"))
        .expect("execute_one_dbnum 未找到")
        .1
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(source);
    assert_contains_all(body, &[
        "sessions_merged_after(&collected.session_sesnos, previous_observed_sesno)",
        "sessions_merged_after(&success.session_sesnos, previous_observed_sesno)",
    ]);
    assert!(!body.contains("range_eles.keys().copied()"), "不得从操作 key 伪造保存清单: {body}");
}

#[test]
fn baseline_consumes_all_three_scan_gate_outcomes_before_data_work() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = pin_slice(&source, "pub(crate) async fn initialize_dbnum_baseline_in(", "pub async fn preview_manual_update(");
    let scan = body.find("match self").expect("基线必须消费扫描裁决而不是丢弃返回值");
    let proceed = body.find("ScanGate::Proceed").expect("Proceed 分支");
    let blocked = body.find("ScanGate::Blocked").expect("Blocked 分支");
    let reinit = body.find("ScanGate::Reinit").expect("Reinit 分支");
    let applied = body.find("dbnum_state::applied_sesno").expect("裁决后才读水位");
    let counts = body.find("baseline_counts_on(env.db, dbnum)").expect("基线计数");
    assert!(
        scan < proceed
            && proceed < applied
            && blocked < applied
            && reinit < applied
            && applied < counts,
        "顺序必须是 scan gate 三态 -> 水位/计数/解析: {body}"
    );
}

#[test]
fn the_baseline_clears_the_model_face_before_an_initial_write() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = pin_slice(&source, "pub(crate) async fn initialize_dbnum_baseline_in(", "pub async fn preview_manual_update(");
    let full_parse = body.find("if baseline_needs_full_parse(count, applied_sesno)").expect("全量解析分支");
    let generate = body.find("if model == ModelHalf::Generate").expect("只有整库生成那条路直写模型面");
    let clear = body.find("clear_model_face_before_initial(dbnum)").expect("直写前清模型面");
    let initialize = body.find("return initialize(").expect("初始化");
    assert!(full_parse < generate && generate < clear && clear < initialize, "顺序必须是 全量解析分支 -> 整库生成才清 -> 清模型面 -> 直写: {body}");
}

/// ADR-104 决定 3：整库初始化整段与库连接竞速。外壳只有一处 `.await`，就是 `bounded_by_link` 包着内层
#[test]
fn the_whole_initialization_races_the_link() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let shell: String = source
        .split_once("pub(crate) async fn initialize_dbnum_baseline_in(")
        .expect("外壳")
        .1
        .split_once("async fn initialize_dbnum_baseline_unbounded_in(")
        .expect("内层紧跟外壳")
        .0
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let inner_call = ["self.", "initialize_dbnum_baseline_unbounded_in("].concat();
    let bound = shell.find("dbnum_initialize::bounded_by_link(").expect("外壳走 bounded_by_link");
    let call = shell.find(&inner_call).expect("外壳调内层");
    let wait = shell.find(".await").expect("等有界外壳");
    assert!(bound < call && call < wait, "内层必须包在 bounded_by_link 里: {shell}");
    assert_eq!(shell.matches(".await").count(), 1, "外壳只等这一处: {shell}");
    assert!(shell.contains("LinkHandle::process()"), "认的是进程那一份库连接: {shell}");
    assert_eq!(source.matches(&inner_call).count(), 1, "内层只由外壳调");
}

#[test]
fn the_manual_receipt_says_what_the_dispatch_gate_waits_for() {
    let body = pin_slice(
        &concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs")),
        "async fn enqueue_from_scan(",
        "pub(crate) async fn enqueue_startup_room_dbnums(",
    );
    let enqueue = body.rfind("self.increment.enqueue(&found").expect("入队");
    let manual = body.rfind("if source.is_manual()").expect("只在人工执行的回执里说");
    let wait = body.find("self.increment.link_wait()").expect("回执说库连接在等什么");
    let push = body.find("receipt.warnings.push(wait.to_string())").expect("说进回执");
    assert!(
        enqueue < manual && manual < wait && !body[manual..wait].contains(';') && wait < push,
        "入队之后、只对人工执行说: {}",
        &body[manual..]
    );
}

/// 会静默的形状，所以要求声明排在第一条 `return receipt` 之前。
/// `preview_manual_update` 的早退返回 `Err`，调用方压根收不到预览，不存在被蒙蔽
#[test]
fn the_debug_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue = source.split_once("pub async fn enqueue_manual_update(").expect("enqueue_manual_update 必须存在").1;
    let announced = enqueue.find("receipt.warnings.extend(self.increment.debug_mode_notice())").expect("执行回执必须带上调试限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(announced < first_return, "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的");
    let preview = source.split_once("pub async fn preview_manual_update(").expect("preview_manual_update 必须存在").1;
    let seeded = preview
        .find("let mut warnings = Vec::from_iter(self.increment.debug_mode_notice());").expect("预览必须用调试限定声明给 warnings 播种，而不是事后 push");
    let other_warning = preview.find("warnings.extend(scope.warning()").expect("范围告警仍要进 warnings");
    assert!(seeded < other_warning, "播种必须是 warnings 的第一次赋值");
}

/// 同上，监听限定那一份。判据与调试限定逐条对齐，只是它更要紧：`--debug-dbnum`
/// 是人刚敲下去的，而 `watch_dbnums` 可以是配置里躺了一个月的名单——回执里不说，
#[test]
fn the_watch_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue = source.split_once("pub async fn enqueue_manual_update(").expect("enqueue_manual_update 必须存在").1;
    let announced = enqueue.find("receipt.warnings.extend(self.increment.watch_mode_notice())").expect("执行回执必须带上监听限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(announced < first_return, "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的");
    let preview = source.split_once("pub async fn preview_manual_update(").expect("preview_manual_update 必须存在").1;
    let seeded = preview.find("warnings.extend(self.increment.watch_mode_notice());").expect("预览必须在第一次赋值时就带上监听限定声明");
    let other_warning = preview.find("warnings.extend(scope.warning()").expect("范围告警仍要进 warnings");
    assert!(seeded < other_warning, "监听声明必须排在任何业务告警之前，与调试声明同批播种");
}

#[test]
fn the_model_type_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue = source.split_once("pub async fn enqueue_manual_update(").expect("enqueue_manual_update 必须存在").1;
    let announced = enqueue.find("receipt.warnings.extend(model_type_scope::mode_notice())").expect("执行回执必须带上模型类型限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(announced < first_return, "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的");
    let preview = source.split_once("pub async fn preview_manual_update(").expect("preview_manual_update 必须存在").1;
    let seeded = preview.find("warnings.extend(model_type_scope::mode_notice());").expect("预览必须在第一次赋值时就带上模型类型限定声明");
    let other_warning = preview.find("warnings.extend(scope.warning()").expect("范围告警仍要进 warnings");
    assert!(seeded < other_warning, "模型类型声明必须排在任何业务告警之前，与调试 / 监听声明同批播种");
}

/// 范围外 CATA 必须收齐候选后先走 watcher 的同一 duplicate 权威；重复组在
/// `continue` 之前报路径，因此任何成员都到不了 `scan_and_check_file`。
#[test]
fn out_of_scope_cata_duplicates_are_blocked_before_any_observation() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let scan_body = pin_slice(&source, "fn scan_project_candidates(", "async fn record_out_of_scope_cata(");
    assert!(!scan_body.contains("out_of_scope_cata.iter().any"), "候选扫描不得首见取一: {scan_body}");
    let authority = pin_slice(&source, "fn duplicate_candidate_groups(", "fn baseline_needs_full_parse(");
    assert!(authority.contains("duplicate_dbnums("), "必须复用 watcher 的判重权威: {authority}");
    let record = pin_slice(&source, "async fn record_out_of_scope_cata(", "async fn preview_one_dbnum(");
    let duplicate_gate = record.find("duplicate_paths.get").expect("重复组阻断门");
    let revoke = record.find("block_duplicate_file_identity").expect("旧 locator 身份必须撤销");
    let skip = record[duplicate_gate..]
        .find("continue;")
        .map(|at| duplicate_gate + at)
        .expect("重复组必须整组跳过登记");
    let observation = record.find(".scan_and_check_file(").expect("唯一候选进入统一扫描裁决");
    assert!(
        duplicate_gate < revoke && revoke < skip && skip < observation,
        "顺序必须是全候选判重结果 -> 整组 warning/continue -> 唯一候选登记: {record}"
    );
}

#[test]
fn out_of_scope_cata_collides_with_an_in_scope_candidate() {
    let candidate = |path: &str, db_type: &str| FileCandidate {
        project: "AvevaMarineSample".into(),
        path: PathBuf::from(path),
        file_name: PathBuf::from(path).file_name().expect("file name").to_string_lossy().into_owned(),
        db_type: db_type.to_string(),
        db_num: 7997,
        file_latest_sesno: 7,
        file_size: 60,
        file_modified_at: None,
        frozen: None,
        extract_parent: None,
    };
    let by_dbnum = IndexMap::from([(7997, vec![candidate("project/desi/ams7997_0001", "DESI")])]);
    let out_of_scope = vec![candidate("project/cata/ams7997_0002", "CATA")];
    let groups = duplicate_candidate_groups("AMS", &by_dbnum, &out_of_scope);
    let paths = groups.get(&7997).expect("跨 scope 同号组");
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().any(|path| path.ends_with("ams7997_0001")));
    assert!(paths.iter().any(|path| path.ends_with("ams7997_0002")));
}

/// 同一个窗口的交付单元归并也只能算一次。`execute_one_dbnum` 曾在落库前自己
#[test]
fn execute_one_dbnum_resolves_the_unit_rollup_exactly_once() {
    let src = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src.split_once(concat!("async fn ", "execute_one_dbnum")).expect("execute_one_dbnum 未找到").1;
    let body = body
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(body);
    for forbidden in [
        concat!("resolve_unit", "_rollup("),
        concat!("resolve_unit", "_rollup_without_reverse_index("),
    ] {
        assert!(!body.contains(forbidden), "execute_one_dbnum 不应自己归并交付单元（{forbidden}）；应取 model_plan.units");
    }
    assert!(body.contains("model_plan.units"), "交付单元必须来自 pipeline 交回的 model_plan，两处各算一次口径会分叉");
}

/// 2026-08-04 修掉过一次「预览说的不是执行要做的」（预览把容器位姿错报成「跳过模型生成」），
/// 都不许回来，`direct_read_mode` 那道已退役的门也不许回来。
#[test]
fn the_preview_takes_units_from_the_window_planner_not_a_replayed_partition() {
    let src = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src.split_once(concat!("async fn ", "preview_one_dbnum")).expect("preview_one_dbnum 未找到").1;
    let body = body
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(body);
    assert!(body.contains("build_effective_model_update_plan("), "预览必须走窗口规划器: {body}");
    assert!(body.contains("preview.units = model_plan.units;"), "{body}");
    for forbidden in [
        concat!("direct_read", "_mode("),
        concat!("partition_operation", "_impacts("),
        concat!("reroute_derived", "_geometry_units("),
        concat!("mask_details", "_to_regen("),
        concat!("resolve_unit", "_rollup("),
        concat!("append_derived", "_geometry_units("),
    ] {
        assert!(!body.contains(forbidden), "预览不许再复刻 legacy 分区序列或问读模式（{forbidden}）；单元来自 build_effective_model_update_plan");
    }
}

/// `/dbnums` 与预览对「够不着」必须给出同一档，否则两个界面讲反话。
/// 预览那边为 `declared_desi()` 里既没登记也没扫到的库补一行 `not_in_project`；
/// `/dbnums` 少了这段的话，同一个库要么整个不出现，要么只能落到 `excluded`
/// 卷土重来——`manual_db_nums` 时代正是这么把 issue #10 的 7999 藏起来的。
#[test]
fn the_dbnum_report_declares_unreachable_libraries_the_same_way_the_preview_does() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止").0;
    assert!(report.contains("for dbnum in scope.declared_desi()"), "少了这一段，够不着的库在队列面板上根本不出现: {report}");
    assert!(report.contains("not_in_project: true"), "补出来的行必须标成够不着，落到 excluded 就是反话: {report}");
    assert!(!report.contains("should_process_database"), "MDB 声明过的库不许再被第二道手写名单筛一遍: {report}");
}

/// `/dbnums` 的 `excluded_reason`：同一句「不参与」背后是哪一道门，面板要分得开——issue #10 就是
#[test]
fn an_excluded_library_names_the_gate_that_kept_it_out() {
    use crate::runtime_exec::increment_host::{IncrementHost, Origin, WATCH_CONFIG_KEY};
    let increment = IncrementHost::for_tests();
    let scope = UpdateScope::for_tests("/ALL", &[1112, 7997]);

    // 监听名单只点了 7997：MDB 声明的 1112 是被名单挡掉的，不是 MDB 没声明。
    increment.set_watch_policy(vec![7997], Origin::Config);
    let watched_out = exclusion_of(&increment, &scope, "DESI", 1112);
    assert_eq!(watched_out.reason, "watch_dbnums");
    assert!(
        watched_out.detail.contains(WATCH_CONFIG_KEY)
            && watched_out.detail.contains("7997")
            && watched_out.detail.contains("DbOption.toml"),
        "原因句要带上名单和它的来源: {}",
        watched_out.detail
    );
    assert_eq!(
        watched_out.detail,
        crate::runtime_exec::increment_manager::skip_reason(&increment, &scope, "DESI", 1112),
        "与跳过日志同一句"
    );
    assert_eq!(exclusion_of(&increment, &scope, "", 5052).reason, "watch_dbnums");
    increment.set_watch_policy(Vec::new(), Origin::Config);
    let undeclared = exclusion_of(&increment, &scope, "DESI", 8000);
    assert_eq!(undeclared.reason, "not_declared_by_mdb");
    assert!(undeclared.detail.contains("/ALL"), "{}", undeclared.detail);
    assert_eq!(exclusion_of(&increment, &scope, "CATA", 7000).reason, "db_type_not_ingested");
    assert_eq!(exclusion_of(&increment, &scope, "", 5052).reason, "db_type_not_ingested");
    let foreign = exclusion_of(&increment, &scope, "DESI", 7997);
    assert_eq!(foreign.reason, "foreign_project");
    assert!(foreign.detail.contains("7997"), "{}", foreign.detail);
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止").0;
    assert!(report.contains("self.exclusion(&scope, project, &db_type, state.dbnum)"), "登记行的排除与原因取自同一个入口: {report}");
    assert!(
        report.contains("self.live_member_files(&scope, &mut report.warnings)")
            && report.contains("reported_file_facts("),
        "文件最新会话号报文件此刻的头，不报登记表里的旧观察值: {report}"
    );
}

/// `/dbnums` 带身份的形态报的 `file_latest_sesno` 是文件此刻的头，不是登记表里上次扫描看到的。
#[test]
fn a_registered_row_reports_the_file_as_it_is_now_not_as_last_scanned() {
    let member = LiveMemberFile {
        db_type: "DESI".to_owned(),
        file_name: "ams1112_0001".to_owned(),
        file_path: "D:/proj/ams1112_0001".to_owned(),
        file_size: 21_344_256,
        file_latest_sesno: 748,
    };
    let stored = (739, 20_938_752);
    assert_eq!(reported_file_facts(Some(&member), None, stored), (748, 21_344_256));
    assert_eq!(reported_file_facts(Some(&member), Some((747, 21_000_000)), stored), (748, 21_344_256));
    assert_eq!(reported_file_facts(None, Some((27, 4_096)), (25, 2_048)), (27, 4_096));
    assert_eq!(reported_file_facts(None, None, stored), stored);
}

/// `/dbnums` 每行的 `write_state` 格（ADR-072 D1，spec §4.7）：有标记行时六个字段整格出，
/// `intent` 是字面 `apply_window` 这类字符串、`dbnum` 不重复出；没有标记行时**整格缺失**
#[test]
fn the_dbnum_row_carries_the_write_marker_as_one_optional_cell() {
    let marked = DbnumStatus {
        dbnum: 7997,
        write_state: Some(WriteStateColumns::from(
            aios_increment::write_state::WriteState {
                dbnum: 7997,
                status: aios_increment::write_state::STATUS_WRITING.to_owned(),
                start_sesno: 41,
                end_sesno: 43,
                intent: aios_increment::write_state::WriteIntent::ApplyWindow,
                started_at: Some("2026-09-10T17:02:11Z".to_owned()),
                finished_at: None,
            },
        )),
        ..Default::default()
    };
    let json = serde_json::to_value(&marked).unwrap();
    let cell = json.get("write_state").expect("write_state cell");
    assert_eq!(
        cell,
        &serde_json::json!({
            "status": "writing",
            "start_sesno": 41,
            "end_sesno": 43,
            "intent": "apply_window",
            "started_at": "2026-09-10T17:02:11Z",
            "finished_at": null,
        })
    );
    let unmarked = serde_json::to_value(DbnumStatus::default()).unwrap();
    assert!(unmarked.get("write_state").is_none(), "没有标记行就整格缺失，不写 null: {unmarked}");
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止").0;
    assert!(report.contains("write_state::load_all().await"), "写入标记整表一趟读回、逐行贴上: {report}");
}

/// `/dbnums` 每行的 `room_alignment` 格（ADR-073 D14，spec §4.7）：三格整格出——库上那一格、
/// 此刻常驻这一代、以及「`e3d.room.lookup` 的第 2 层此刻成不成立」；没有这一格的行不写 `null`。
#[test]
fn the_dbnum_row_carries_the_durable_room_alignment_as_one_optional_cell() {
    let aligned = DbnumStatus {
        dbnum: 7997,
        room_alignment: Some(RoomAlignmentColumns {
            generation: Some("efd4ebe1".to_owned()),
            resident_generation: Some("efd4ebe1".to_owned()),
            current: true,
            stray_generations: Vec::new(),
        }),
        ..Default::default()
    };
    let json = serde_json::to_value(&aligned).unwrap();
    assert_eq!(
        json.get("room_alignment").expect("room_alignment cell"),
        &serde_json::json!({ "generation": "efd4ebe1", "resident_generation": "efd4ebe1", "current": true, }),
        "F3 落库那一格空时不出，形状对既有读者不变"
    );
    // 库上记着盖章之后按另一代写过根（F3 落库）：多出一格 `stray_generations`——下一个任务欠一次房间重算。
    let stray = DbnumStatus {
        dbnum: 7997,
        room_alignment: Some(RoomAlignmentColumns {
            generation: Some("efd4ebe1".to_owned()),
            resident_generation: Some("efd4ebe1".to_owned()),
            current: true,
            stray_generations: vec!["00aa11bb22cc".to_owned()],
        }),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(&stray).unwrap().get("room_alignment").expect("room_alignment cell"),
        &serde_json::json!({
            "generation": "efd4ebe1",
            "resident_generation": "efd4ebe1",
            "current": true,
            "stray_generations": ["00aa11bb22cc"],
        })
    );
    assert!(serde_json::to_value(DbnumStatus::default()).unwrap().get("room_alignment").is_none(), "没有这一格的行整格缺失，不写 null");
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止").0;
    assert!(
        report.contains("state.model_room_generation.clone()")
            && report.contains("state.model_room_stray_generations.clone()"),
        "库上那一格与 F3 落库那一格都与两枚水位同一趟读回，不另开一趟: {report}"
    );
    assert!(report.contains("query_service::library_room_alignment_is_current("), "「第 2 层成不成立」只许有一处判据: {report}");
}

#[test]
fn add_then_modify_is_a_single_add() {
    assert_eq!(seq(&[IncomingKind::Add, IncomingKind::Modify]), NetOp::Added);
}

#[test]
fn multiple_modify_is_a_single_modify() {
    assert_eq!(seq(&[IncomingKind::Modify, IncomingKind::Modify, IncomingKind::Modify]), NetOp::Modified);
}

#[test]
fn modify_then_delete_is_a_delete() {
    assert_eq!(seq(&[IncomingKind::Modify, IncomingKind::Delete]), NetOp::Deleted);
}

#[test]
fn add_then_delete_cancels_out() {
    assert_eq!(seq(&[IncomingKind::Add, IncomingKind::Delete]), NetOp::Cancelled);
}

#[test]
fn add_modify_delete_cancels_out() {
    assert_eq!(seq(&[IncomingKind::Add, IncomingKind::Modify, IncomingKind::Delete]), NetOp::Cancelled);
}

#[test]
fn delete_then_readd_is_added() {
    assert_eq!(seq(&[IncomingKind::Delete, IncomingKind::Add]), NetOp::Added);
}

#[test]
fn cancelled_then_readd_is_added() {
    assert_eq!(seq(&[IncomingKind::Add, IncomingKind::Delete, IncomingKind::Add]), NetOp::Added);
}

#[test]
fn an_unknown_referrer_database_is_kept_not_dropped() {
    let non_design: HashSet<u32> = HashSet::from([5052, 24381]);
    assert!(!referrer_is_design(Some(5052), &non_design), "确属目录库的引用者不该成为生成根");
    assert!(referrer_is_design(Some(7997), &non_design), "设计库的引用者必须保留");
    assert!(referrer_is_design(None, &non_design), "库号未知时保守保留：多算一次是可控成本，漏掉一个引用者是静默陈旧");
}

/// 这条钉的正是拿 `RefU64::get_0()` 冒充 dbnum 时会挂的那一格。
/// `24381/100677` 的 Ref0 是 24381，而它真正属于设计库 7997。项目里只要存在
/// 一个 dbnum 恰好等于 24381 的目录库，旧写法就会把这个设计引用者丢掉——
#[test]
fn a_design_referrer_is_kept_even_when_its_ref0_collides_with_a_catalogue_dbnum() {
    let referrer = RefnoEnum::from("24381/100677");
    let ref0 = referrer.refno().get_0();
    let non_design: HashSet<u32> = HashSet::from([ref0]);
    assert!(non_design.contains(&ref0), "前提：Ref0 与某个非设计库的 dbnum 撞上了");
    assert!(referrer_is_design(Some(7997), &non_design), "判断必须用真实 dbnum(7997)，不是 Ref0({ref0})");
}

#[test]
fn delivery_types_union_uppercases_and_dedups() {
    let resolved = resolve_delivery_unit_types(&["PIPE".into(), "bran".into(), "  ".into()]);
    assert_eq!(&resolved[..4], &["BRAN", "HANG", "SUPPO", "EQUI"]);
    assert_eq!(resolved.len(), 5);
    assert!(resolved.contains(&"PIPE".to_string()));
}

#[test]
fn default_delivery_types_are_used_with_empty_config() {
    assert_eq!(resolve_delivery_unit_types(&[]), vec!["BRAN", "HANG", "SUPPO", "EQUI"]);
}

/// 在外、改走 cold start 重放，而当时重放走的 legacy `pdms_io` 没有 ADR-006 的跨块
/// `CURD` 解析修复。解析器差异 2026-09-04 随退役消失（两条路同走 `e3d_collector`），
#[test]
fn uninitialized_files_are_detected_for_on_demand_baseline() {
    assert!(needs_initial_load(0, 76, true, None));
    assert!(needs_initial_load(0, 12, true, None));
    assert!(!needs_initial_load(76, 76, true, None));
    assert!(!needs_initial_load(0, 0, true, None));
}

/// ADR-021 数据支撑维度的真值表：水位非零而库里零行 = 水位在撒谎，按首次导入
#[test]
fn a_lying_watermark_routes_to_the_baseline() {
    assert!(needs_initial_load(208, 300, false, None));
    assert!(!needs_initial_load(208, 300, true, None));
    assert!(!needs_initial_load(208, 0, false, None));
    assert!(needs_initial_load(50, 50, false, None));
    assert!(!needs_initial_load(50, 50, false, Some(50)));
    assert!(needs_initial_load(51, 51, false, Some(50)));
}

#[test]
fn the_caught_up_enqueue_gate_requires_data_backing_and_the_empty_credential() {
    let source = include_str!("../../increment_manager.rs");
    let body = pin_slice(&source, "async fn discover_batch(", "fn enqueue_discovered(");
    assert!(body.contains("file_latest_sesno <= applied"), "入队门必须保留「水位已覆盖」早退: {body}");
    assert!(body.contains("dbnum_has_any_pe_row"), "追平门必须探测数据支撑: {body}");
    assert!(
        body.contains("confirmed_empty_baseline_sesno") && body.contains("has_data_backing"),
        "追平门必须用当前水位的空基线凭据豁免合法空库: {body}"
    );
    assert!(!body.contains("needs_initial_load"), "扫描不应复制执行路由: {body}");
}

/// 裁决（`classify_scan`）与 `requires_reinit` 闸门。清库挪到裁决之前，入队
#[test]
fn the_wipe_waits_for_a_fresh_verdict_inside_the_executor() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn preflight_one_dbnum(")
        .expect("execute_one_dbnum must exist")
        .1
        .split_once("// Resolve and FIX this batch's window now")
        .expect("window resolution follows the reinit gate").0;
    let classify = body.find("dbnum_state::classify_scan_on(").expect("executor must re-classify at the freeze point");
    let gate = body.find("FileAnomaly::requires_reinit").expect("executor must gate the wipe on the reinit predicate");
    let wipe = body.find("wipe_frozen_dbnum_for_reinit_on(").expect("executor must wipe through the shared fast_delete routine");
    let backing = body.rfind("dbnum_has_any_pe_row_on(").expect("executor must probe data backing before routing");
    let route = body.find("needs_initial_load(").expect("executor must route through the shared predicate");
    assert!(
        classify < gate && gate < wipe && wipe < backing && backing < route,
        "order must be classify -> reinit gate -> wipe -> data backing -> route: {body}"
    );
}

#[test]
fn a_zero_session_reinitialize_finishes_before_baseline_or_window_collection() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source.split_once("pub(crate) async fn begin_reinitialization(").expect("重初始化入口").1;
    let wipe = body.find("wipe_frozen_dbnum_for_reinit_on(").expect("wipe");
    let empty = body.find("reinitialized && cand.file_latest_sesno == 0").expect("zero-session exit");
    let baseline = body.find("needs_initial_load(").expect("baseline route");
    let collect = body.find("IncrementPipeline::collect_window").expect("collector");
    assert!(wipe < empty && empty < baseline && baseline < collect, "{body}");
    assert!(body[empty..baseline].contains("status: BatchStatus::Applied"));
}

/// ——失败账那一页、整库重排的次数、失败根的退避——清完稳态补偿那三道闸里它管的两道就开了；已放弃的根不动，
/// 没有这种账的库什么都不发生（回 `None`，回执照旧只数 `up_to_date`）。
#[test]
fn a_manual_execute_on_an_up_to_date_library_releases_its_model_side_retry() {
    use crate::runtime_exec::increment_host::{
        DataPhase, IncrementHost, ModelRetryReleased, ParkCause,
    };
    use crate::model_domain::model_root_ledger as ledger;
    use crate::runtime_exec::startup_reconcile::steady_catch_up_plan;
    use crate::model_domain::model_root_ledger::all_chasing_backing_off;
    use std::time::Instant;
    let increment = IncrementHost::for_tests();
    let dbnum = 996_401;
    let untouched = 996_402;
    for dbnum in [dbnum, untouched] {
        increment.reset_batch_failure(dbnum);
        ledger::forget_dbnum(dbnum);
    }
    let catch_up_enqueues = |dbnum: u32| {
        steady_catch_up_plan(
            1139,
            1130,
            1139,
            false,
            all_chasing_backing_off(dbnum, 1139, Instant::now()),
            increment.batch_failure_parked(dbnum, 1139).is_some(),
        )
        .is_some()
    };
    assert_eq!(release_model_retry(&increment, dbnum), None, "没有账的库：什么都不发生");
    increment.record_batch_failure(dbnum, 1139, "data", ParkCause::DataBatch, DataPhase::Design);
    assert_eq!(release_model_retry(&increment, dbnum), None);
    assert!(increment.batch_failure_parked(dbnum, 1139).is_some());
    increment.reset_batch_failure(dbnum);
    assert!(catch_up_enqueues(dbnum));
    let root = |id: u32| ledger::parse_root(&format!("24384/{id}")).expect("refno");
    for dbnum in [dbnum, untouched] {
        increment.record_batch_failure(
            dbnum,
            1139,
            "2 根生成失败（都已判死）",
            ParkCause::ModelOnly,
            DataPhase::Design,
        );
        ledger::record_failed(dbnum, root(1), "BRAN", 1139, "boom");
        ledger::record_transient_failure(dbnum, root(2), "EQUI", 1139, "write-behind exhausted");
        for _ in 0..ledger::DEAD_ROOT_STREAK {
            ledger::record_failed(dbnum, root(3), "BRAN", 1139, "dead");
        }
        assert!(!catch_up_enqueues(dbnum), "停着、欠账根全在退避：稳态补偿不排");
    }

    assert_eq!(
        release_model_retry(&increment, dbnum),
        Some(ModelRetryReleased {
            dbnum,
            cause: Some("model_only"),
            streak: 1,
            parked: true,
            whole_library_failed_runs: 0,
            backoff_cleared_roots: 2,
        })
    );
    assert!(catch_up_enqueues(dbnum), "放行之后稳态补偿这就能排");
    assert!(
        ledger::entry(dbnum, root(3)).is_some_and(|entry| entry.is_refused()),
        "已放弃的根不动"
    );
    assert_eq!(ledger::chasing_roots(dbnum).len(), 2, "还在赶的根仍在赶：清的是等多久，不是失败本身");
    assert_eq!(release_model_retry(&increment, dbnum), None, "清过了，再点一次没有可清的");
    assert!(!catch_up_enqueues(untouched));
    assert!(increment.batch_failure_parked(untouched, 1139).is_some());
    increment.reset_batch_failure(untouched);
    assert_eq!(
        release_model_retry(&increment, untouched),
        Some(ModelRetryReleased {
            dbnum: untouched,
            cause: None,
            streak: 0,
            parked: false,
            whole_library_failed_runs: 0,
            backoff_cleared_roots: 2,
        })
    );
    for dbnum in [dbnum, untouched] {
        increment.reset_batch_failure(dbnum);
        ledger::forget_dbnum(dbnum);
    }
}

#[test]
fn the_release_notice_says_what_was_cleared_and_whether_the_catch_up_was_requeued() {
    use crate::runtime_exec::increment_host::ModelRetryReleased;
    use crate::runtime_exec::startup_reconcile::CatchUpOutcome;
    let capped = ModelRetryReleased {
        dbnum: 7997,
        cause: Some("whole_library_retry_limit"),
        streak: 1,
        parked: true,
        whole_library_failed_runs: 3,
        backoff_cleared_roots: 4,
    };
    let whole = model_retry_notice(
        &capped,
        Some(&CatchUpOutcome::Enqueued { task_id: "task-1".to_owned(), model_sesno: 0, applied_sesno: 1139, }),
    );
    assert!(
        whole.starts_with("dbnum=7997: 数据已是最新；人工执行是显式重试，已清：失败账（原因 whole_library_retry_limit，同右端连败 1 次，自动重跑已停）、整库重排连败 3 次的计数、4 根失败根的退避。")
            && whole.contains("模型补算已重新排队（task task-1：模型水位从没盖过，整库重排到会话 1139）")
            && whole.contains("清的是重试资格不是病因"),
        "{whole}"
    );
    let backoff_only = ModelRetryReleased { dbnum: 7998, backoff_cleared_roots: 1,..Default::default() };
    let window = model_retry_notice(
        &backoff_only,
        Some(&CatchUpOutcome::Enqueued { task_id: "task-2".to_owned(), model_sesno: 1130, applied_sesno: 1139, }),
    );
    assert!(
        window.contains("已清：1 根失败根的退避。模型补算已重新排队（task task-2：会话 1130 → 1139）") && !window.contains("失败账")
            && !window.contains("整库重排连败"),
        "{window}"
    );
    let skipped = model_retry_notice(&capped, Some(&CatchUpOutcome::Skipped("不在监听范围内，稳态补偿不管它".to_owned())));
    assert!(
        skipped.contains("这次没有另排模型补算：不在监听范围内，稳态补偿不管它（")
            && skipped.contains("/api/v1/tasks")
            && skipped.contains("POST /api/v1/dbnums/7997/model/rebuild）。清的是重试资格"),
        "{skipped}"
    );
    assert!(model_retry_notice(&capped, None).contains("模型补算留给下一拍周期对账"), "没有去向（不该发生）也要有话说");
}

/// `startup_autorun = false` 与队列暂停对清库是真闸门的前提，就是它只存在
#[test]
fn scan_paths_never_wipe() {
    let scan_side = include_str!("../../increment_manager.rs");
    assert!(
        !scan_side.contains("wipe_dbnum_for_reinit(")
            && !scan_side.contains("wipe_dbnum_for_reinit_on(") && !scan_side.contains("wipe_frozen_dbnum_for_reinit_on("),
        "自动扫描路径（sweep/watch）不得调用整库清空"
    );
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue_body = pin_slice(&source, "pub async fn enqueue_manual_update(", "pub(crate) async fn preflight_one_dbnum(");
    assert!(
        !enqueue_body.contains("wipe_dbnum_for_reinit(")
            && !enqueue_body.contains("wipe_dbnum_for_reinit_on(") && !enqueue_body.contains("wipe_frozen_dbnum_for_reinit_on("),
        "手动入队路径不得清库（清库归 worker 执行体）: {enqueue_body}"
    );
}

/// 审核 N1：水位落在被 MERGE CHANGES 并掉的会话上时，冻结点要判整库重建。
#[test]
fn a_watermark_on_a_merged_session_asks_for_a_wipe() {
    let chain: Vec<u32> = [1, 2].into_iter().chain(76..=91).collect();
    let reason = merged_watermark_wipe_reason(&chain, 75, None, 91).expect("数据水位 75 不在链上");
    assert!(reason.contains("数据水位 75"), "{reason}");
    let reason = merged_watermark_wipe_reason(&chain, 77, Some(75), 91).expect("模型水位 75 不在链上");
    assert!(reason.contains("模型水位 75"), "{reason}");
    assert_eq!(merged_watermark_wipe_reason(&chain, 2, None, 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(76), 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(77), 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(0), 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 75, None, 75), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 0, None, 91), None);
    let body = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("pub(crate) async fn preflight_one_dbnum(").expect("preflight_one_dbnum must exist").1;
    let asked = body.find("merged_watermark_wipe_reason(").expect("执行体必须问水位在不在链上");
    let wipe = body.find("wipe_frozen_dbnum_for_reinit_on(").expect("wipe");
    assert!(asked < wipe, "先判水位在不在链上，再清库");
}

#[test]
fn identity_conflicts_block_every_reinit_and_rollback_requires_a_fresh_verdict() {
    use aios_increment::ReinitCause::*;
    for cause in [None, Some(Manual), Some(Rollback), Some(InterruptedWrite), Some(SourceReplacement)] {
        assert_eq!(
            reinit_wipe_decision(cause, Some("文件回退".to_owned()), true),
            ReinitWipeDecision::Wipe("检测到回退（文件回退）".to_owned())
        );
        assert_eq!(
            reinit_wipe_decision(cause, Some("同号多文件".to_owned()), false),
            ReinitWipeDecision::Skip("同号多文件".to_owned())
        );
    }
    assert_eq!(reinit_wipe_decision(Some(Manual), None, false), ReinitWipeDecision::Wipe("人工重新解析".to_owned()));
    assert_eq!(reinit_wipe_decision(Some(Rollback), None, false), ReinitWipeDecision::Proceed);
    assert_eq!(reinit_wipe_decision(None, None, false), ReinitWipeDecision::Proceed);
}

/// （上面 `scan_paths_never_wipe` 已钉）；执行体的清库只经 [`reinit_wipe_decision`] 一处裁。
#[test]
fn the_manual_reinitialize_flag_rides_the_batch_and_the_wipe_is_decided_once() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue_body = pin_slice(&source, "pub async fn enqueue_manual_update_with(", "pub(crate) async fn execute_one_dbnum(");
    assert!(enqueue_body.contains("options.reinitialize && selected_dbnums.is_none()"), "全范围重新解析必须整次拒绝: {enqueue_body}");
    let flag = enqueue_body.find("intent = BatchIntent::Reinitialize;").expect("人工请求改写意图");
    let carry = enqueue_body.rfind("reinit_requested,").expect("标记随 DiscoveredBatch 入队");
    assert!(flag < carry, "先定意图再带标记入队: {enqueue_body}");
    let execute_after = source.split_once("pub(crate) async fn preflight_one_dbnum(").expect("preflight_one_dbnum must exist").1;
    let execute_body = execute_after
        .split_once("\n#[cfg(test)]")
        .map_or(execute_after, |(body, _)| body);
    let decision = execute_body.find("reinit_wipe_decision(").expect("冻结点必须经三格裁决");
    let wipe = execute_body.find("wipe_frozen_dbnum_for_reinit_on(").expect("清库仍在执行体");
    assert!(decision < wipe, "先裁决再清库: {execute_body}");
    assert_eq!(execute_body.matches("wipe_frozen_dbnum_for_reinit_on(").count(), 1, "执行体里清库只有一处调用");
}

/// 模型侧的重试只对人工放、失败账只对人工清；停自动重跑的库在定窗口之前跳过；目标库或任何前置库排不了，
#[test]
fn a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = pin_slice(&source, concat!("async fn enqueue_", "from_scan("), "pub(crate) async fn enqueue_startup_room_dbnums(");
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("扫描入队体里缺 {needle}"))
    };
    let rolled_back = at("IngestReason::FileRolledBack");
    let rebuild = body.rfind("intent = BatchIntent::Reinitialize;").expect("人工执行的回退照旧转整库重建");
    assert!(rolled_back < rebuild, "节点来源的回退在改写成整库重建之前跳过");
    let verify = at("current_files::verified_on(");
    assert!(body[..verify].contains("if source.is_manual() && !options.reinitialize"));
    assert_eq!(body.matches("source.record_current(").count(), 2);
    assert!(body.rfind("source.record_current(") > body.rfind("has_data_backing("));
    let parked = at("source.skips_parked(&self.increment, dbnum, cand.file_latest_sesno)");
    let window = at("window_times_rfc3339(");
    let reset = at("reset_batch_failure(dbnum)");
    assert!(parked < window && window < reset, "停自动重跑的库在定窗口之前跳过");
    let enqueue = at("self.increment.enqueue(&found, false)");
    assert!(enqueue < reset);
    assert!(body[enqueue..reset].contains("if source.is_manual() && outcome.info.position > 0"),
        "只有排上了新任务的人工请求能清掉失败账");
    let early = at("source.enqueues_nothing(&to_enqueue)");
    let gate = at("epoch_activation_guard();");
    assert!(body.rfind("to_enqueue.push(DiscoveredBatch {").unwrap() < early && early < gate, "全排或不排的早退在收集完之后、活动闸之前");
    assert!(body[early..gate].contains("return receipt;"));
}

/// 2026-09-14 ams7997 冷初始化那 5 分钟（`/health` 一答话就 POST execute，14 条行盖着
/// epoch 1；紧跟着的启动重扫开 epoch 2、装空清单，它们从此 `blocked_by_phase`，等 300 s
/// 1. 人工执行的 epoch 在逐库裁决（带 `.await`）**之后**、活动闸**之内**开：收集 → 活动闸
///    → 开 epoch → 装清单 → 入队 → 收养一口气做完，中间没有 `.await`，启动 / 周期重扫插
#[test]
fn a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted() {
    let source = concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = pin_slice(&source, "pub async fn enqueue_manual_update_with(", "pub(crate) async fn enqueue_startup_room_dbnums(");
    assert_eq!(body.matches(".begin_discovery()").count(), 1, "人工执行只开一次 epoch: {body}");
    let gate = body.find("epoch_activation_guard();").expect("开 epoch 要在活动闸内");
    let begin = body.find(".begin_discovery()").expect("开 epoch");
    let last_collect = body.rfind("to_enqueue.push(DiscoveredBatch {").expect("圈里只收集");
    let install = body.find(".install_manifest(").expect("装清单");
    let enqueue = body.find("self.increment.enqueue(&found, false)").expect("入队");
    let adopt = body.find("adopt_stale_rows_into(").expect("收养");
    assert!(
        last_collect < gate
            && gate < begin
            && begin < install
            && install < enqueue
            && enqueue < adopt,
        "顺序必须是 收集 → 活动闸 → 开 epoch → 装清单 → 入队 → 收养: {body}"
    );
    assert!(
        !body[gate..adopt].contains(".await"),
        "活动闸内不得有 .await：那道闸是 std Mutex，跨 await 会把 worker 出队与重扫一起挂住: {}",
        &body[gate..adopt]
    );
    assert!(body[..gate].contains("epoch_id: 0,"), "圈里收集的行先盖 0，圈后统一改章: {body}");
    assert!(!body[..gate].contains("self.increment.enqueue("), "圈里（活动闸外、带 .await）不得入队: {body}");

    // 先在 `increment_manager.rs` 里把生产函数体切出来，再在体内找字面量。
    // 不能直接在整份源码上 `rfind`：本文件 `mod tests` 在**前部**（159 行），生产函数
    // 于是 `scan_side[..sweep_install].rfind("epoch_activation_guard();")` 会命中测试
    // 断言自己的 `.find("epoch_activation_guard();")`，切出的区间跨进测试代码，里面
    // 自然有 `.await`，误报（2026-10-29 修）。
    let scan_source = include_str!("../../increment_manager.rs");
    let scan_body = scan_source
        .split_once("fn enqueue_discovered(")
        .map_or(scan_source, |(_, body)| body);
    let sweep_install = scan_body
        .rfind(".install_manifest(epoch_id, phases, hold, phase_blockers);").expect("重扫装清单");
    let sweep_adopt = scan_body.rfind("adopt_stale_rows_into(origin, epoch_id);").expect("重扫装完清单也要收养");
    assert!(sweep_install < sweep_adopt, "重扫先装清单再收养");
    let sweep_gate = scan_body[..sweep_install].rfind("epoch_activation_guard();").expect("重扫的开 epoch / 装清单在活动闸内");
    assert!(
        !scan_body[sweep_gate..sweep_adopt].contains(".await"),
        "重扫活动闸内不得有 .await: {}",
        &scan_body[sweep_gate..sweep_adopt]
    );
    let drain = concat!(
        include_str!("../../task_context.rs"),
        "\n",
        include_str!("../../increment_host.rs"),
        "\n",
        include_str!("../../../../crates/aios-increment/src/failure.rs"),
        "\n",
        include_str!("../../batch_worker/runner.rs"),
        "\n",
        include_str!("../../batch_worker.rs"),
    )
        .split_once("pub async fn drain_queue_until_empty(").expect("queue drain must exist").1;
    let worker_adopt = drain
        .find("adopt_stale_rows_into(\"worker\", epoch_id);")
        .expect("worker 每次 drain 开头收养过期行");
    let first_dispatch = drain.find("increment.next_dispatch(").expect("出队");
    assert!(worker_adopt < first_dispatch, "收养必须早于出队: {drain}");
}

/// paged read of `pe`.
#[test]
fn a_design_baseline_uses_deduplicated_fine_grained_roots() {
    let r = |n| RefnoEnum::from(RefU64((7997u64 << 32) | n));
    let nodes = HashMap::from([
        (r(1), owner_node(None, "WORL")),
        (r(2), owner_node(Some(r(1)), "SITE")),
        (r(3), owner_node(Some(r(2)), "ZONE")),
        (r(4), owner_node(Some(r(3)), "BRAN")),
        (r(5), owner_node(Some(r(4)), "TUBI")),
        (r(6), owner_node(Some(r(4)), "ELBO")),
        (r(7), owner_node(Some(r(3)), "STRU")),
        (r(8), owner_node(Some(r(7)), "GENSEC")),
        (r(9), owner_node(Some(r(3)), "EQUI")),
    ]);
    let mut members: HashMap<RefnoEnum, Vec<RefnoEnum>> = HashMap::new();
    for (&refno, node) in &nodes {
        if let Some(owner) = node.owner {
            members.entry(owner).or_default().push(refno);
        }
    }
    let roots = crate::model_domain::generation_root::enumerate_generation_roots_in_subtree(
        r(1),
        &resolve_delivery_unit_types(&[]),
        |candidate| {
            let node = nodes.get(&candidate).expect("graph node");
            Ok(crate::model_domain::generation_root::SubtreeElement {
                noun: node.noun.clone(),
                name: node.name.clone(),
                members: members.get(&candidate).cloned().unwrap_or_default(),
            })
        },
    )
    .unwrap();
    assert_eq!(roots.len(), 3);
    let picked = roots
        .iter()
        .map(|root| (root.root.to_pdms_str(), root.noun.clone()))
        .collect::<HashSet<_>>();
    assert_eq!(
        picked,
        HashSet::from([
            (r(4).to_pdms_str(), "BRAN".to_string()),
            (r(7).to_pdms_str(), "STRU".to_string()),
            (r(9).to_pdms_str(), "EQUI".to_string()),
        ])
    );
    assert!(
        roots
            .iter()
            .all(|root| !matches!(root.noun.as_str(), "WORL" | "SITE" | "ZONE"))
    );
    // 只有 DESI 有模型半边：非 DESI 库的初始化不枚举根（`dbnum_initialize::model_half` 直接跳过）。
    let source = include_str!("../../dbnum_initialize.rs");
    assert!(
        source.contains("if !db_type.eq_ignore_ascii_case(\"DESI\")"),
        "非 DESI 的初始化必须跳过模型半边"
    );
}

/// SYS 元数据的引导顺序：SYS 五类先、DICT 后（`UdaKeyMap` 要 DICT 先于 DESI 落）、
/// 设计 / 目录库不进这条路；同档按 dbnum 升序，与扫描顺序无关。
#[test]
fn sys_metadata_candidates_take_sys_then_dict_and_nothing_else() {
    fn cand(db_num: u32, db_type: &str) -> FileCandidate {
        FileCandidate {
            project: "AvevaMarineSample".into(),
            path: PathBuf::from(format!("ams{db_num}_0001")),
            file_name: format!("ams{db_num}_0001"),
            db_type: db_type.into(),
            db_num,
            file_latest_sesno: 1,
            file_size: 0,
            file_modified_at: None,
            frozen: None,
            extract_parent: None,
        }
    }
    let scanned = vec![
        cand(7997, "DESI"),
        cand(6672, "DICT"),
        cand(8191, "SYST"),
        cand(212, "CATA"),
        cand(1529, "dict"),
        cand(8188, "GLOB"),
        cand(8189, "MISC"),
        cand(8190, "COMM"),
        cand(5001, "PROP"),
    ];
    let ordered: Vec<(u32, &str)> = sys_metadata_candidates(scanned.iter())
        .into_iter()
        .map(|cand| (cand.db_num, cand.db_type.as_str()))
        .collect();
    assert_eq!(
        ordered,
        vec![(8188, "GLOB"), (8189, "MISC"), (8190, "COMM"), (8191, "SYST"), (1529, "dict"), (6672, "DICT"),]
    );
}

/// 取母库最新（`None`）。legacy 时代靠一份受限配置（`included_db_files = [本文件]`）去约束
/// `dbnum_initialize::data_half`（都只往属性 lane 流），薄壳这里只剩身份门与路由。
#[test]
fn on_demand_baseline_ingests_exactly_the_named_file() {
    let shell = pin_slice(
        &concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs")),
        "pub(crate) async fn initialize_dbnum_baseline_in(",
        "pub async fn preview_manual_update(",
    );
    assert!(
        !shell.contains("baseline_ingest::ingest_file(")
            && !shell.contains("stream_frozen_into("),
        "薄壳不自己摄入：解析归 dbnum_initialize 的数据半边: {shell}"
    );
    assert!(
        shell.contains("file_path,")
            && shell.contains("file_latest_sesno,")
            && shell.contains("initialize("),
        "薄壳把点名的文件与本轮复核过的 file_latest_sesno 原样交给编排: {shell}"
    );
    assert!(!shell.contains("included_db_files") && !shell.contains("manual_db_nums"), "基线不再经受限配置绑清单: {shell}");
    let body = pin_slice(&include_str!("../../dbnum_initialize.rs"), "async fn data_half(", "async fn model_half(");
    assert_eq!(body.matches("baseline_ingest::stream_frozen_into(").count(), 2, "叶子基线 + 父层补缺，恰好两个摄入调用点: {body}");
    let leaf = body.split_once("baseline_ingest::stream_frozen_into(").unwrap().1.split_once(".await").unwrap().0;
    assert!(leaf.contains("frozen,") && leaf.contains("&sender"), "叶子基线用编排冻好的源（本轮复核过的 file_latest_sesno）、流进属性 lane: {leaf}");
    let parent = body.rsplit_once("baseline_ingest::frozen_source_for(").unwrap().1.split_once(")?").unwrap().0;
    assert!(parent.contains("&parent,") && parent.contains("None"), "父层补缺摄入母库文件、目标会话取母库最新: {parent}");
}

#[test]
fn partial_baseline_is_rebuilt_before_advancing_watermark() {
    assert!(baseline_needs_full_parse(21_000, 0));
    assert!(baseline_has_uncommitted_rows(21_000, 0));
    assert!(baseline_needs_full_parse(0, 83));
    assert!(!baseline_has_uncommitted_rows(0, 0));
    assert!(!baseline_has_uncommitted_rows(21_000, 83));
    assert!(!baseline_needs_full_parse(34_653, 83));
    // `pe_count == info_count` 那道对账随 ADR-071 D6 退役：基线分支不许再读 dbnum_info_table。
    let baseline = pin_slice(
        &concat!(include_str!("../../../model_domain/unit_rollup.rs"), "\n", include_str!("../rollup.rs"), "\n", include_str!("../types.rs"), "\n", include_str!("../../manual_update.rs")),
        "pub(crate) async fn initialize_dbnum_baseline_in(",
        "pub async fn preview_manual_update(",
    );
    assert!(
        !baseline.contains("dbnum_info_table")
            && !baseline.contains("baseline_stats_need_rebuild(")
            && !baseline.contains("rebuild_dbnum_info_from_pe("),
        "基线完整性不再拿 dbnum_info_table 对账、也不在这里重建统计（ADR-071 D6）"
    );
    let cleanup = baseline
        .find("if baseline_has_uncommitted_rows(count, applied_sesno)").expect("baseline must detect uncommitted rows");
    let parse = baseline
        .find("if baseline_needs_full_parse(count, applied_sesno)")
        .expect("baseline must route the full parse into the orchestration");
    assert!(cleanup < parse, "stale rows must be wiped before replay");
    // 水位不再在摄入一完就先推（ADR-077 D7 / D12）：全量解析那条路上没有 `finalize_baseline`，
    let full_parse = &baseline[parse..];
    let idempotent = full_parse
        .find("// 已有行、水位也在")
        .expect("idempotent tail");
    assert!(!full_parse[..idempotent].contains("finalize_baseline"), "全量解析那条路的 applied 由 dbnum_initialize 的收尾一笔盖");
}

#[test]
fn baseline_completeness_excludes_the_persisted_world_row() {
    assert!(baseline_parse_matches(225, 1, 224));
    assert!(baseline_parse_matches(1_229, 1, 1_228));
    assert!(!baseline_parse_matches(225, 0, 224));
    assert!(!baseline_parse_matches(224, 1, 224));
}

/// TEST dbnum=5101 回归：PE=1 的纯根库全量解析成功后返回 0 个业务元素，
#[test]
fn root_only_empty_db_is_a_legitimate_baseline() {
    assert!(baseline_parse_confirmed_empty(Some(0), 1, 1));
    assert!(baseline_parse_confirmed_empty(Some(0), 0, 0));
    assert!(!baseline_parse_confirmed_empty(None, 1, 1));
    assert!(!baseline_parse_confirmed_empty(Some(0), 2, 1));
    assert!(!baseline_parse_confirmed_empty(Some(34_653), 34_654, 1));
}

#[test]
fn the_xgeometry_gate_lets_a_move_across_the_boundary_through() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (9, Some(3), "XGEOM"),
        (10, Some(9), "BOX"),
        (11, Some(3), "BOX"),
        (12, Some(9), "BOX"),
        (13, Some(9), "BOX"),
    ]);
    snap.overlay.insert(r(10), owner_node(Some(r(3)), "BOX"));
    snap.overlay.insert(r(11), owner_node(Some(r(9)), "BOX"));
    snap.deleted_post.insert(r(13));
    snap.overlay.insert(r(14), owner_node(Some(r(9)), "BOX"));
    let candidates = HashSet::from([r(10), r(11), r(12), r(13), r(14), r(99)]);
    let gated = xgeometry_gates(&snap, &candidates);
    assert!(!gated.contains(&r(10)), "从 XGEOM 搬出来的必须照常处理");
    assert!(!gated.contains(&r(11)), "搬进 XGEOM 的那一次也必须照常处理");
    assert!(gated.contains(&r(12)), "两态都在 XGEOM 底下才挡");
    assert!(gated.contains(&r(13)), "删除看前态");
    assert!(gated.contains(&r(14)), "新建看后态");
    assert!(!gated.contains(&r(99)), "图里根本没有的判不了，落在不挡这一侧");
}

#[test]
fn the_xgeometry_gate_climbs_the_whole_owner_chain() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "ZONE"),
        (3, Some(2), "XGEOM"),
        (4, Some(3), "SUBE"),
        (5, Some(4), "BOX"),
        (6, Some(2), "BOX"),
    ]);
    assert!(under_xgeometry(&snap, r(5), false), "隔两级也要挡");
    assert!(under_xgeometry(&snap, r(3), false), "XGEOM 自己也算在内");
    assert!(!under_xgeometry(&snap, r(6), false));
    assert!(!under_xgeometry(&snap, r(2), false), "XGEOM 的属主不挡");
}

#[test]
fn zone_rollup_reports_both_sides_of_a_cross_zone_move() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (5, Some(3), "EQUI"),
        (6, Some(5), "BOX"),
    ]);
    snap.overlay.insert(r(6), owner_node(Some(r(30)), "BOX"));
    let details = [NetChangeDetail { refno: r(6), net: NetOp::Modified, model_affecting: true, }];
    let zones = build_zone_rollup(&snap, &details, &[]);
    assert_eq!(zones.len(), 2);
    let old = zones
        .iter()
        .find(|zone| zone.zone_refno == r(3).to_pdms_str())
        .expect("old zone");
    let new = zones
        .iter()
        .find(|zone| zone.zone_refno == r(30).to_pdms_str())
        .expect("new zone");
    assert_eq!((old.modified, old.moved_out), (1, 1));
    assert_eq!((new.modified, new.moved_in), (1, 1));
}

#[test]
fn zone_rollup_keeps_unknown_as_an_explicit_reporting_bucket() {
    let snap = base_snap(&[(6, None, "BOX")]);
    let zones = build_zone_rollup(
        &snap,
        &[NetChangeDetail { refno: r(6), net: NetOp::Modified, model_affecting: true, }],
        &[],
    );
    assert_eq!(zones.len(), 1);
    assert!(zones[0].zone_refno.is_empty());
    assert_eq!(zones[0].name, "ZONE 归属未知");
    assert_eq!(zones[0].modified, 1);
}

#[test]
fn site_rollup_reports_both_sides_of_a_cross_site_move() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (20, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "EQUI"),
        (6, Some(5), "BOX"),
    ]);
    // BOX 6 连同它的 EQUI 挪到另一个 SITE 下的新 ZONE。
    snap.overlay.insert(r(31), owner_node(Some(r(20)), "ZONE"));
    snap.overlay.insert(r(6), owner_node(Some(r(31)), "BOX"));
    let details = [NetChangeDetail { refno: r(6), net: NetOp::Modified, model_affecting: true, }];
    let sites = build_site_rollup(&snap, &details, &[]);
    assert_eq!(sites.len(), 2);
    let old = sites
        .iter()
        .find(|site| site.site_refno == r(2).to_pdms_str())
        .expect("old site");
    let new = sites
        .iter()
        .find(|site| site.site_refno == r(20).to_pdms_str())
        .expect("new site");
    assert_eq!((old.modified, old.moved_out), (1, 1));
    assert_eq!((new.modified, new.moved_in), (1, 1));
}

#[test]
fn site_rollup_keeps_unknown_as_an_explicit_reporting_bucket() {
    let snap = base_snap(&[(6, None, "BOX")]);
    let sites = build_site_rollup(
        &snap,
        &[NetChangeDetail { refno: r(6), net: NetOp::Modified, model_affecting: true, }],
        &[],
    );
    assert_eq!(sites.len(), 1);
    assert!(sites[0].site_refno.is_empty());
    assert_eq!(sites[0].name, "SITE 归属未知");
    assert_eq!(sites[0].modified, 1);
}

/// ADR-020 第 3 项 + ADR-025：`dbnums` 子集只约束 Design；缺省 = 全范围；
#[test]
fn execute_subset_gates_design_and_never_gates_prerequisite_phases() {
    use std::collections::BTreeSet;
    assert!(subset_selects(None, "DESI", 8000));
    assert!(subset_selects(None, "SYST", 7001));
    let selection: BTreeSet<u32> = [8000].into_iter().collect();
    // 勾选内的 DESI 放行，勾选外的 DESI 拦下（不入队、水位不动）。
    assert!(subset_selects(Some(&selection), "DESI", 8000));
    assert!(!subset_selects(Some(&selection), "DESI", 8005));
    for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "CATA"] {
        assert!(subset_selects(Some(&selection), db_type, 7001));
    }
}

#[test]
fn normal_granularity_uses_significant_owner_without_an_mdu() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (4, Some(3), "PIPE"),
        (5, Some(4), "GASK"),
    ]);
    let root = resolve_change_unit(&snap, r(5), &default_unit_types(), false)
        .expect("normal-granularity root must be resolved");
    assert_eq!(root.root, r(4));
    assert_eq!(root.noun, "PIPE");
}

#[test]
fn default_unit_types_pick_nearest_ancestor() {
    for unit_noun in DEFAULT_DELIVERY_UNIT_TYPES {
        let snap = base_snap(&[
            (1, None, "WORL"),
            (2, Some(1), "SITE"),
            (3, Some(2), "ZONE"),
            (10, Some(3), unit_noun),
            (11, Some(10), "GASK"),
        ]);
        let unit = resolve_change_unit(&snap, r(11), &default_unit_types(), false).expect("unit must resolve");
        assert_eq!(unit.root, r(10), "{unit_noun}");
        assert_eq!(unit.noun, *unit_noun);
    }
}

#[test]
fn ftub_and_its_children_roll_up_to_their_branch() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (10, Some(3), "PIPE"),
        (11, Some(10), "BRAN"),
        (12, Some(11), "FTUB"),
        (13, Some(12), "TUBE"),
    ]);
    let unit = resolve_change_unit(&snap, r(12), &default_unit_types(), false).expect("FTUB must resolve to its owning BRAN");
    assert_eq!(unit.root, r(11));
    assert_eq!(unit.noun, "BRAN");
    let child_unit = resolve_change_unit(&snap, r(13), &default_unit_types(), false)
        .expect("FTUB child must resolve to its owning BRAN");
    assert_eq!(child_unit.root, r(11));
    assert_eq!(child_unit.noun, "BRAN");
}

#[test]
fn appended_custom_type_matches_and_no_zone_fallback() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (4, Some(3), "PIPE"),
        (11, Some(4), "GASK"),
    ]);
    let custom = resolve_delivery_unit_types(&["pipe".to_string()]);
    let unit = resolve_change_unit(&snap, r(11), &custom, false).expect("unit must resolve");
    assert_eq!(unit.root, r(4));
    assert_eq!(unit.noun, "PIPE");
    let normal = resolve_change_unit(&snap, r(11), &default_unit_types(), false).expect("normal root must resolve");
    assert_eq!(normal.root, r(4));
    assert_eq!(normal.noun, "PIPE");
}

#[test]
fn nested_delivery_types_pick_only_the_nearest() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (7, Some(3), "SUPPO"),
        (8, Some(7), "HANG"),
        (9, Some(8), "GASK"),
    ]);
    let unit = resolve_change_unit(&snap, r(9), &default_unit_types(), false).expect("unit");
    assert_eq!(unit.root, r(8));
    let unit = resolve_change_unit(&snap, r(7), &default_unit_types(), false).expect("unit");
    assert_eq!(unit.root, r(7));
    assert_eq!(unit.noun, "SUPPO");
}

#[test]
fn same_unit_moving_zones_is_just_a_modify() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
    ]);
    snap.overlay.insert(r(5), owner_node(Some(r(30)), "BRAN"));
    let (units, no_gen, warnings) = build_unit_rollup(&snap, &[change(5, NetOp::Modified, true)], &default_unit_types());
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);
    let unit = unit_of(&units, 5);
    assert_eq!(unit.modified, 1);
    assert_eq!(unit.moved_in, 0);
    assert_eq!(unit.moved_out, 0);
    assert!(unit.will_generate);
}


// freeze_next 会把批次标为运行中。给每个用例独立的登记表，避免影响其它库的旧水位读取。
fn startup_room_test_manager() -> crate::runtime_exec::db_manager_host::AiosDBManager {
    use crate::runtime_exec::increment_host::ControlPlaneConfig;
    use crate::store_ops::task_registry::TaskRegistry;
    use crate::sul_db_link::LinkHandle;

    let mut mgr = crate::runtime_exec::increment_manager::offline_manager_for_tests();
    mgr.increment = std::sync::Arc::new(IncrementHost::new(
        ControlPlaneConfig { startup_autorun: true, ..Default::default() },
        LinkHandle::always_open_for_tests(),
        Box::leak(Box::new(TaskRegistry::default())),
    ));
    mgr
}

fn startup_batch(dbnum: u32, intent: BatchIntent, end: i32) -> DiscoveredBatch {
    DiscoveredBatch {
        project: "P".into(),
        dbnum,
        db_type: "DESI".into(),
        phase: DataPhase::Design,
        epoch_id: 0,
        intent,
        model_start_sesno: (intent == BatchIntent::ModelOnly).then_some(723),
        path: format!("ams{dbnum}_0001").into(),
        file_name: format!("ams{dbnum}_0001"),
        applied_sesno: 725,
        file_latest_sesno: end,
        previous_observed_sesno: 725,
        first_pending_sesno_time: None,
        file_latest_sesno_time: None,
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: Default::default(),
    }
}

#[test]
fn startup_room_upgrade_counts_once_before_any_reconciliation() {
    let mgr = startup_room_test_manager();
    let service = ManualUpdateService::new(&mgr);
    let host = &mgr.increment;
    let first = startup_batch(7997, BatchIntent::ApplyWindow, 726);
    service.enqueue_startup_room_batches(vec![first.clone()]);
    let epoch = host.initialization_snapshot().epoch_id;
    assert_ne!(epoch, 0);
    assert_eq!(host.freeze_next().unwrap().dbnum, 7997);
    let queued = host.enqueue(&startup_batch(8000, BatchIntent::ModelOnly, 725), false);
    assert_eq!(queued.info.epoch_id, 0);
    let before = host.initialization_snapshot();
    assert_eq!(before.phases["design"].pending, 0);
    for _ in 0..2 {
        let data = startup_batch(8000, BatchIntent::ApplyWindow, 727);
        let targets = service.enqueue_startup_room_batches(vec![data, first.clone()]);
        assert_eq!(targets.len(), 2);
        // 先读快照。派发与 finish 都会按实际队列重算 pending，不能靠它们纠正漏计。
        let snapshot = host.initialization_snapshot();
        assert_eq!(snapshot.epoch_id, epoch);
        assert!(!snapshot.data_ready);
        let counts = &snapshot.phases["design"];
        assert_eq!((counts.total, counts.pending, counts.running), (2, 1, 1));
    }
    host.finish(7997);
    assert!(!host.data_ready());
    let job = host.freeze_next().unwrap();
    assert_eq!(job.dbnum, 8000);
    assert_eq!(job.task_id, queued.info.task_id);
    assert_eq!(job.intent, BatchIntent::ApplyWindow);
    assert_eq!(job.model_start_sesno, Some(723));
    host.finish(8000);
    assert_eq!(host.initialization_snapshot().phases["design"].pending, 0);
    assert!(host.data_ready());
}

#[test]
fn startup_room_rechecks_park_before_enqueuing_and_waiting() {
    use crate::runtime_exec::increment_host::ParkCause;
    for intent in [BatchIntent::ApplyWindow, BatchIntent::ModelOnly] {
        let mgr = startup_room_test_manager();
        let host = &mgr.increment;
        let scanned = vec![
            startup_batch(8000, intent, 727),
            startup_batch(7997, BatchIntent::ApplyWindow, 726),
        ];
        host.record_batch_failure(8000, 727, "data", ParkCause::DataBatch, DataPhase::Design);
        let targets = ManualUpdateService::new(&mgr).enqueue_startup_room_batches(scanned);
        assert_eq!(targets.iter().map(|t| t.dbnum).collect::<Vec<_>>(), [7997]);
        assert!(host.batch_failure_parked(8000, 727).is_some());
        assert_eq!(host.snapshot().len(), 1);
        assert_eq!(host.initialization_snapshot().phases["design"].pending, 1);
        assert_eq!(host.freeze_next().unwrap().dbnum, 7997);
    }
}
