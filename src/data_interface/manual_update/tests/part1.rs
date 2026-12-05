use super::*;
use super::super::*;


#[test]
fn direct_dbnum_initialization_prepares_catalogue_dependencies_before_scanning_target() {
    let direct = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("pub async fn initialize_project_dbnum_baseline(")
        .expect("direct initializer")
        .1
        .split_once("pub async fn initialize_project_sys_metadata(")
        .expect("next initializer")
        .0;
    let prepare = direct
        .find("prepare_dependency_manifests_for_initialization()")
        .expect("dependency preparation");
    let target_scan = direct
        .find("scan_project_candidates(")
        .expect("target scan");
    assert!(
        prepare < target_scan,
        "依赖清单必须在目标 DESI 扫描/写入前准备"
    );

    let manager = include_str!("../../increment_manager.rs")
        .split_once("fn prepare_dependency_manifests_for_initialization(")
        .expect("preparation helper")
        .1
        .split_once("/// F6：")
        .expect("helper boundary")
        .0;
    assert!(manager.contains("catalogue_manifest_for_dirs(&watch_dirs)"));
    assert!(manager.contains("install_dependency_manifest(cata_dependencies)"));
    assert!(manager.contains("install_dependency_identity_manifest("));
    assert!(
        !manager.contains(".in_scope("),
        "依赖解析不得走 DESI watch 范围门"
    );
    assert!(
        !manager.contains("watch_scope::"),
        "依赖解析不得读取 watch 限定状态"
    );
}


#[tokio::test]
async fn generation_lock_is_shared_by_root() {
    let first = generation_root_lock("123/456");
    let second = generation_root_lock("123/456");
    let weak = Arc::downgrade(&first);
    let guard = first.lock().await;

    assert!(
        second.try_lock().is_err(),
        "同一模型根的 worker 与按需生成必须串行"
    );

    drop(guard);
    assert!(second.try_lock().is_ok());
    drop(first);
    drop(second);
    assert!(
        weak.upgrade().is_none(),
        "the keyed-lock registry must not retain every historical root"
    );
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
/// 归并，把结果丢掉后 `IncrementPipeline::apply` 内部又把**同一文件、同一窗口**
/// 完整解析第二遍。非 DESI 库（SYST/CATA/DICT）尤其亏——第一趟整份结果只换来两个
/// 标量；实测 dbnum=250206 单趟 collect 就要 5 分多钟。
///
/// 修法是把已收集结果交给 `apply_with_precollected`。这条链跨两个模块、要真实
/// E3D 文件才能端到端验证，所以在源码上钉住接线：谁把它换回 `apply`、或者再加
/// 一次 `collect_changes`，这里立刻红。
#[test]
fn execute_one_dbnum_collects_the_window_exactly_once() {
    let src = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src
        .split_once(concat!("async fn ", "execute_one_dbnum"))
        .expect("execute_one_dbnum 未找到")
        .1;
    // 截到测试模块为止，免得把本测试自己的字面量算进去。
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
    assert_eq!(
        body.matches("collect_changes(").count(),
        0,
        "执行体不得绕过 collect_window 直调回放收集——那会造出第二个口径决定点"
    );
    assert!(
        body.contains("apply_with_precollected_in("),
        "收集结果必须交给 apply_with_precollected，否则 pipeline 会把同一文件重新解析一遍"
    );
}


/// 批次保存清单必须来自文件会话页清单，而不是操作 key；后一种写法会丢掉
/// 空保存与净窗口内自抵消的会话。fresh 与 crash replay 两条成功路径都读取
/// `session_sesnos`，并继续经过入队时冻结的 `previous_observed_sesno` 过滤。
#[test]
fn execute_receipt_uses_the_collected_session_manifest() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once(concat!("async fn ", "execute_one_dbnum"))
        .expect("execute_one_dbnum 未找到")
        .1
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(source);

    assert!(
        body.contains(
            "sessions_merged_after(&collected.session_sesnos, previous_observed_sesno)"
        ),
        "预收集回执必须使用完整会话清单: {body}"
    );
    assert!(
        body.contains(
            "sessions_merged_after(&success.session_sesnos, previous_observed_sesno)"
        ),
        "崩溃重放后的最终回执必须使用实际成功窗口的完整会话清单: {body}"
    );
    assert!(
        !body.contains("range_eles.keys().copied()"),
        "不得从操作 key 伪造保存清单: {body}"
    );
}


/// 基线身份裁决是硬门，且必须发生在任何计数读取、解析和水位收口之前。
#[test]
fn baseline_consumes_all_three_scan_gate_outcomes_before_data_work() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn initialize_dbnum_baseline_in(")
        .expect("initialize_dbnum_baseline 必须存在")
        .1
        .split_once("pub async fn preview_manual_update(")
        .expect("preview follows baseline")
        .0;

    let scan = body
        .find("match self")
        .expect("基线必须消费扫描裁决而不是丢弃返回值");
    let proceed = body.find("ScanGate::Proceed").expect("Proceed 分支");
    let blocked = body.find("ScanGate::Blocked").expect("Blocked 分支");
    let reinit = body.find("ScanGate::Reinit").expect("Reinit 分支");
    let applied = body
        .find("DbnumState::applied_sesno")
        .expect("裁决后才读水位");
    let counts = body
        .find("baseline_counts_on(env.db, dbnum)")
        .expect("基线计数");
    assert!(
        scan < proceed
            && proceed < applied
            && blocked < applied
            && reinit < applied
            && applied < counts,
        "顺序必须是 scan gate 三态 -> 水位/计数/解析: {body}"
    );
}


/// T-D-6：`Initial` 直写只插不删，整库生成那条路在直写之前先清模型面（只数 `pe` 会把「`pe` 为 0、
/// 模型面还留着 legacy 行」当成空库）；`Skip` 不写模型面，不清。
#[test]
fn the_baseline_clears_the_model_face_before_an_initial_write() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn initialize_dbnum_baseline_in(")
        .expect("initialize_dbnum_baseline 必须存在")
        .1
        .split_once("pub async fn preview_manual_update(")
        .expect("preview follows baseline")
        .0;
    let full_parse = body
        .find("if baseline_needs_full_parse(count, applied_sesno)")
        .expect("全量解析分支");
    let generate = body
        .find("if model == ModelHalf::Generate")
        .expect("只有整库生成那条路直写模型面");
    let clear = body
        .find("clear_model_face_before_initial(dbnum)")
        .expect("直写前清模型面");
    let initialize = body.find("return initialize(").expect("初始化");
    assert!(
        full_parse < generate && generate < clear && clear < initialize,
        "顺序必须是 全量解析分支 -> 整库生成才清 -> 清模型面 -> 直写: {body}"
    );
}


/// ADR-104 决定 3：整库初始化整段与库连接竞速。外壳只有一处 `.await`，就是 `bounded_by_link` 包着内层
/// 那一处；内层只由外壳调。外壳里多一处读写库、或别处绕过外壳直调内层，断库时又会挂到库回来。
#[test]
fn the_whole_initialization_races_the_link() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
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
    let bound = shell
        .find("dbnum_initialize::bounded_by_link(")
        .expect("外壳走 bounded_by_link");
    let call = shell.find(&inner_call).expect("外壳调内层");
    let wait = shell.find(".await").expect("等有界外壳");
    assert!(bound < call && call < wait, "内层必须包在 bounded_by_link 里: {shell}");
    assert_eq!(shell.matches(".await").count(), 1, "外壳只等这一处: {shell}");
    assert!(
        shell.contains("LinkHandle::process()"),
        "认的是进程那一份库连接: {shell}"
    );
    assert_eq!(
        source.matches(&inner_call).count(),
        1,
        "内层只由外壳调"
    );
}


/// Spec 043 FR-022：人工执行的回执在派发门因库连接关着时说一句在等什么（文字出自 `LinkWait`，与节点
/// 确认那句同源），说在入队之后；节点来源在它自己的回执里说。
#[test]
fn the_manual_receipt_says_what_the_dispatch_gate_waits_for() {
    let body = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("async fn enqueue_from_scan(")
        .expect("enqueue_from_scan")
        .1
        .split_once("pub(crate) async fn enqueue_startup_room_dbnums(")
        .expect("enqueue_startup_room_dbnums follows")
        .0;
    let enqueue = body
        .rfind("scheduler.enqueue(registry, &found")
        .expect("入队");
    let manual = body
        .rfind("if source.is_manual()")
        .expect("只在人工执行的回执里说");
    let wait = body
        .find("scheduler.link_wait()")
        .expect("回执说库连接在等什么");
    let push = body
        .find("receipt.warnings.push(wait.to_string())")
        .expect("说进回执");
    assert!(
        enqueue < manual && manual < wait && !body[manual..wait].contains(';') && wait < push,
        "入队之后、只对人工执行说: {}",
        &body[manual..]
    );
}


/// D7 护栏三：调试限定的声明必须进回执，且要排在任何一条早退分支**之前**。
///
/// 这条钉的不是「说法对不对」（那是护栏一），而是「到底说没说」。issue #10 的
/// 全部危害就在这里：收窄本身没错，错在收窄之后现场只剩一句与「MDB 里没这个
/// 库」一模一样的话，而回执里连一个字都没有。
///
/// 两个入口都要钉，但两者的危险形状不同，所以判据也不同。
///
/// `enqueue_manual_update` 每条路径都返回一份**回执**，包括那些早退的——那正是
/// 会静默的形状，所以要求声明排在第一条 `return receipt` 之前。
/// `preview_manual_update` 的早退返回 `Err`，调用方压根收不到预览，不存在被蒙蔽
/// 的可能；那里要求的是**用声明给 `warnings` 播种**，播种之后就没有哪条路径能
/// 产出一份不带声明的预览。
#[test]
fn the_debug_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));

    let enqueue = source
        .split_once("pub async fn enqueue_manual_update(")
        .expect("enqueue_manual_update 必须存在")
        .1;
    let announced = enqueue
        .find("receipt.warnings.extend(debug_scope::mode_notice())")
        .expect("执行回执必须带上调试限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(
        announced < first_return,
        "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的"
    );

    let preview = source
        .split_once("pub async fn preview_manual_update(")
        .expect("preview_manual_update 必须存在")
        .1;
    let seeded = preview
        .find("let mut warnings = Vec::from_iter(debug_scope::mode_notice());")
        .expect("预览必须用调试限定声明给 warnings 播种，而不是事后 push");
    let other_warning = preview
        .find("warnings.extend(scope.warning()")
        .expect("范围告警仍要进 warnings");
    assert!(seeded < other_warning, "播种必须是 warnings 的第一次赋值");
}


/// 同上，监听限定那一份。判据与调试限定逐条对齐，只是它更要紧：`--debug-dbnum`
/// 是人刚敲下去的，而 `watch_dbnums` 可以是配置里躺了一个月的名单——回执里不说，
/// 现场就完全没有线索可循。
#[test]
fn the_watch_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));

    let enqueue = source
        .split_once("pub async fn enqueue_manual_update(")
        .expect("enqueue_manual_update 必须存在")
        .1;
    let announced = enqueue
        .find("receipt.warnings.extend(watch_scope::mode_notice())")
        .expect("执行回执必须带上监听限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(
        announced < first_return,
        "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的"
    );

    let preview = source
        .split_once("pub async fn preview_manual_update(")
        .expect("preview_manual_update 必须存在")
        .1;
    let seeded = preview
        .find("warnings.extend(watch_scope::mode_notice());")
        .expect("预览必须在第一次赋值时就带上监听限定声明");
    let other_warning = preview
        .find("warnings.extend(scope.warning()")
        .expect("范围告警仍要进 warnings");
    assert!(
        seeded < other_warning,
        "监听声明必须排在任何业务告警之前，与调试声明同批播种"
    );
}


/// 同上，模型类型限定（`model_incremental_types`）那一份。它比监听限定更隐蔽：
/// 数据批次照常入队、照常提交，只有名单外类型的生成根静默留在队列里不生成——
/// 回执上不点名，「已入队」看起来就是「会生成」。
#[test]
fn the_model_type_scope_announces_itself_in_both_receipts() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));

    let enqueue = source
        .split_once("pub async fn enqueue_manual_update(")
        .expect("enqueue_manual_update 必须存在")
        .1;
    let announced = enqueue
        .find("receipt.warnings.extend(model_type_scope::mode_notice())")
        .expect("执行回执必须带上模型类型限定声明");
    let first_return = enqueue.find("return receipt").expect("必然有早退回执");
    assert!(
        announced < first_return,
        "声明必须排在第一条早退回执之前，否则那条路径上的回执是哑的"
    );

    let preview = source
        .split_once("pub async fn preview_manual_update(")
        .expect("preview_manual_update 必须存在")
        .1;
    let seeded = preview
        .find("warnings.extend(model_type_scope::mode_notice());")
        .expect("预览必须在第一次赋值时就带上模型类型限定声明");
    let other_warning = preview
        .find("warnings.extend(scope.warning()")
        .expect("范围告警仍要进 warnings");
    assert!(
        seeded < other_warning,
        "模型类型声明必须排在任何业务告警之前，与调试 / 监听声明同批播种"
    );
}


/// 范围外 CATA 必须收齐候选后先走 watcher 的同一 duplicate 权威；重复组在
/// `continue` 之前报路径，因此任何成员都到不了 `scan_and_check_file`。
#[test]
fn out_of_scope_cata_duplicates_are_blocked_before_any_observation() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let scan_body = source
        .split_once("fn scan_project_candidates(")
        .expect("candidate scan")
        .1
        .split_once("async fn record_out_of_scope_cata(")
        .expect("record follows scan")
        .0;
    assert!(
        !scan_body.contains("out_of_scope_cata.iter().any"),
        "候选扫描不得首见取一: {scan_body}"
    );

    let authority = source
        .split_once("fn duplicate_candidate_groups(")
        .expect("全候选判重辅助")
        .1
        .split_once("fn baseline_needs_full_parse(")
        .expect("helper boundary")
        .0;
    assert!(
        authority.contains("duplicate_dbnums("),
        "必须复用 watcher 的判重权威: {authority}"
    );

    let record = source
        .split_once("async fn record_out_of_scope_cata(")
        .expect("record function")
        .1
        .split_once("async fn preview_one_dbnum(")
        .expect("preview follows record")
        .0;
    let duplicate_gate = record.find("duplicate_paths.get").expect("重复组阻断门");
    let revoke = record
        .find("block_duplicate_file_identity")
        .expect("旧 locator 身份必须撤销");
    let skip = record[duplicate_gate..]
        .find("continue;")
        .map(|at| duplicate_gate + at)
        .expect("重复组必须整组跳过登记");
    let observation = record
        .find(".scan_and_check_file(")
        .expect("唯一候选进入统一扫描裁决");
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
        file_name: PathBuf::from(path)
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned(),
        db_type: db_type.to_string(),
        db_num: 7997,
        file_latest_sesno: 7,
        file_size: 60,
        file_modified_at: None,
        frozen: None,
        extract_parent: None,
    };
    let by_dbnum =
        IndexMap::from([(7997, vec![candidate("project/desi/ams7997_0001", "DESI")])]);
    let out_of_scope = vec![candidate("project/cata/ams7997_0002", "CATA")];

    let groups = duplicate_candidate_groups("AMS", &by_dbnum, &out_of_scope);
    let paths = groups.get(&7997).expect("跨 scope 同号组");
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().any(|path| path.ends_with("ams7997_0001")));
    assert!(paths.iter().any(|path| path.ends_with("ams7997_0002")));
}


/// 同一个窗口的交付单元归并也只能算一次。`execute_one_dbnum` 曾在落库前自己
/// 归并一次，`IncrementPipeline` 内部的 `build_model_update_plan` 又归并一次——
/// 两次各要一趟反向索引闭包和一趟属主图加载。更要命的是**口径不同**：手动这次
/// 用的是原始净变化，`model_affecting` 对纯 POS/ORI 也为真，于是一次位移会被
/// 判成整单重生成，而 plan 只排一条 `Transform`。现在单元表从 plan 上取。
#[test]
fn execute_one_dbnum_resolves_the_unit_rollup_exactly_once() {
    let src = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src
        .split_once(concat!("async fn ", "execute_one_dbnum"))
        .expect("execute_one_dbnum 未找到")
        .1;
    let body = body
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(body);

    for forbidden in [
        concat!("resolve_unit", "_rollup("),
        concat!("resolve_unit", "_rollup_without_reverse_index("),
    ] {
        assert!(
            !body.contains(forbidden),
            "execute_one_dbnum 不应自己归并交付单元（{forbidden}）；应取 model_plan.units"
        );
    }
    assert!(
        body.contains("model_plan.units"),
        "交付单元必须来自 pipeline 交回的 model_plan，两处各算一次口径会分叉"
    );
}


/// 预览与执行共用同一份规划器（S4 / Q5，2026-09-08）。
///
/// 2026-08-04 修掉过一次「预览说的不是执行要做的」（预览把容器位姿错报成「跳过模型生成」），
/// 当时的办法是让预览逐步复刻执行的 PE 分区序列（分区 → 改判 → 掩码 → rollup → 并子树）。
/// legacy PE 规划器退役后这条序列不再存在：预览直接拿 `build_effective_model_update_plan`
/// 的产物，「预览 == 执行」由同一个函数保证，而不是靠两处步骤对齐。旧序列在预览里一步
/// 都不许回来，`direct_read_mode` 那道已退役的门也不许回来。
#[test]
fn the_preview_takes_units_from_the_window_planner_not_a_replayed_partition() {
    let src = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = src
        .split_once(concat!("async fn ", "preview_one_dbnum"))
        .expect("preview_one_dbnum 未找到")
        .1;
    let body = body
        .split_once(concat!("\n#[cfg", "(test)]"))
        .map(|(head, _)| head)
        .unwrap_or(body);

    assert!(
        body.contains("build_effective_model_update_plan("),
        "预览必须走窗口规划器: {body}"
    );
    assert!(body.contains("preview.units = model_plan.units;"), "{body}");
    for forbidden in [
        concat!("direct_read", "_mode("),
        concat!("partition_operation", "_impacts("),
        concat!("reroute_derived", "_geometry_units("),
        concat!("mask_details", "_to_regen("),
        concat!("resolve_unit", "_rollup("),
        concat!("append_derived", "_geometry_units("),
    ] {
        assert!(
            !body.contains(forbidden),
            "预览不许再复刻 legacy 分区序列或问读模式（{forbidden}）；单元来自 build_effective_model_update_plan"
        );
    }
}


/// `/dbnums` 与预览对「够不着」必须给出同一档，否则两个界面讲反话。
///
/// 预览那边为 `declared_desi()` 里既没登记也没扫到的库补一行 `not_in_project`；
/// `/dbnums` 少了这段的话，同一个库要么整个不出现，要么只能落到 `excluded`
/// 那一档——而那句「不在当前 MDB 声明的名单里」正好是相反的意思（施工单 Q5）。
///
/// 这个循环走的是 `declared_desi()`，也就是本 MDB 亲口声明的库；范围只由 MDB 定
/// 之后，它们个个在范围内，再往里塞一道收窄门只会让「MDB 说有、面板不显示」
/// 卷土重来——`manual_db_nums` 时代正是这么把 issue #10 的 7999 藏起来的。
#[test]
fn the_dbnum_report_declares_unreachable_libraries_the_same_way_the_preview_does() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止")
        .0;
    assert!(
        report.contains("for dbnum in scope.declared_desi()"),
        "少了这一段，够不着的库在队列面板上根本不出现: {report}"
    );
    assert!(
        report.contains("not_in_project: true"),
        "补出来的行必须标成够不着，落到 excluded 就是反话: {report}"
    );
    assert!(
        !report.contains("should_process_database"),
        "MDB 声明过的库不许再被第二道手写名单筛一遍: {report}"
    );
}


/// `/dbnums` 的 `excluded_reason`：同一句「不参与」背后是哪一道门，面板要分得开——issue #10 就是
/// 「被监听名单划掉」与「MDB 里没这个库」长得一样。次序与跳过日志的分发点相同，原因句就是日志那一句。
#[test]
fn an_excluded_library_names_the_gate_that_kept_it_out() {
    let _lease = watch_scope::test_guard();
    let scope = UpdateScope::for_tests("/ALL", &[1112, 7997]);

    // 监听名单只点了 7997：MDB 声明的 1112 是被名单挡掉的，不是 MDB 没声明。
    watch_scope::set_dbnums_for_tests(vec![7997], watch_scope::Origin::Config);
    let watched_out = exclusion_of(&scope, "DESI", 1112);
    assert_eq!(watched_out.reason, "watch_dbnums");
    assert!(
        watched_out.detail.contains(watch_scope::WATCH_CONFIG_KEY)
            && watched_out.detail.contains("7997")
            && watched_out.detail.contains("DbOption.toml"),
        "原因句要带上名单和它的来源: {}",
        watched_out.detail
    );
    assert_eq!(
        watched_out.detail,
        crate::data_interface::increment_manager::skip_reason(&scope, "DESI", 1112),
        "与跳过日志同一句"
    );
    // 没有类型的登记行（只被房间盖章碰过）同样先撞上监听名单。
    assert_eq!(exclusion_of(&scope, "", 5052).reason, "watch_dbnums");

    // 没有监听名单时，剩下的是 MDB 范围那一道。
    watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
    let undeclared = exclusion_of(&scope, "DESI", 8000);
    assert_eq!(undeclared.reason, "not_declared_by_mdb");
    assert!(undeclared.detail.contains("/ALL"), "{}", undeclared.detail);
    assert_eq!(
        exclusion_of(&scope, "CATA", 7000).reason,
        "db_type_not_ingested"
    );
    assert_eq!(
        exclusion_of(&scope, "", 5052).reason,
        "db_type_not_ingested"
    );
    // 三道门都放行还被挡在外面，只剩跨项目那两道过滤。
    let foreign = exclusion_of(&scope, "DESI", 7997);
    assert_eq!(foreign.reason, "foreign_project");
    assert!(foreign.detail.contains("7997"), "{}", foreign.detail);
    watch_scope::clear_for_tests();

    // 两种形态取 `excluded` 与原因走的是同一个入口，带身份的那种把登记表里的旧观察值换成文件头上的数。
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止")
        .0;
    assert!(
        report.contains("self.exclusion(&scope, project, &db_type, state.dbnum)"),
        "登记行的排除与原因取自同一个入口: {report}"
    );
    assert!(
        report.contains("self.live_member_files(&scope, &mut report.warnings)")
            && report.contains("reported_file_facts("),
        "文件最新会话号报文件此刻的头，不报登记表里的旧观察值: {report}"
    );
}


/// `/dbnums` 带身份的形态报的 `file_latest_sesno` 是文件此刻的头，不是登记表里上次扫描看到的。
///
/// 2026-11-11 现场：1112 被监听名单排除后不再被扫，登记表停在 739，文件已经到 748——引导形状报 748，
/// 这一形态报 739，「模型生成」面板和模型树对同一个库说了两个数。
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
    // 当前 MDB 的成员：认成员绑定那份文件此刻的头，哪怕这一趟也扫到了它。
    assert_eq!(
        reported_file_facts(Some(&member), None, stored),
        (748, 21_344_256)
    );
    assert_eq!(
        reported_file_facts(Some(&member), Some((747, 21_000_000)), stored),
        (748, 21_344_256)
    );
    // 不是成员、但这一趟扫到了（目录库、系统库、补充名单里的库）：认刚扫到的。
    assert_eq!(
        reported_file_facts(None, Some((27, 4_096)), (25, 2_048)),
        (27, 4_096)
    );
    // 两头都没有：只剩登记表里的观察值可报。
    assert_eq!(reported_file_facts(None, None, stored), stored);
}


/// `/dbnums` 每行的 `write_state` 格（ADR-072 D1，spec §4.7）：有标记行时六个字段整格出，
/// `intent` 是字面 `apply_window` 这类字符串、`dbnum` 不重复出；没有标记行时**整格缺失**
/// ——不写 `null`，客户端按「没有这一格」处理。取数那一段读的是整表一趟，不逐库点名。
#[test]
fn the_dbnum_row_carries_the_write_marker_as_one_optional_cell() {
    let marked = DbnumStatus {
        dbnum: 7997,
        write_state: Some(WriteStateColumns::from(
            crate::data_interface::write_state::WriteState {
                dbnum: 7997,
                status: crate::data_interface::write_state::STATUS_WRITING.to_owned(),
                start_sesno: 41,
                end_sesno: 43,
                intent: crate::data_interface::write_state::WriteIntent::ApplyWindow,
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
    assert!(
        unmarked.get("write_state").is_none(),
        "没有标记行就整格缺失，不写 null: {unmarked}"
    );

    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止")
        .0;
    assert!(
        report.contains("write_state::load_all().await"),
        "写入标记整表一趟读回、逐行贴上: {report}"
    );
}


/// `/dbnums` 每行的 `room_alignment` 格（ADR-073 D14，spec §4.7）：三格整格出——库上那一格、
/// 此刻常驻这一代、以及「`e3d.room.lookup` 的第 2 层此刻成不成立」；没有这一格的行不写 `null`。
/// 取数与两枚水位同一趟（`list_registered` 那一次），不逐库回问库；而那句「成不成立」必须走
/// `query_service` 那一处判据——在这里另写一遍，面板就会说「对齐了」而同一个库的查询回
/// `not_computed`。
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
        &serde_json::json!({
            "generation": "efd4ebe1",
            "resident_generation": "efd4ebe1",
            "current": true,
        }),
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
        serde_json::to_value(&stray)
            .unwrap()
            .get("room_alignment")
            .expect("room_alignment cell"),
        &serde_json::json!({
            "generation": "efd4ebe1",
            "resident_generation": "efd4ebe1",
            "current": true,
            "stray_generations": ["00aa11bb22cc"],
        })
    );
    assert!(
        serde_json::to_value(DbnumStatus::default())
            .unwrap()
            .get("room_alignment")
            .is_none(),
        "没有这一格的行整格缺失，不写 null"
    );

    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let report = source
        .split_once("pub async fn dbnum_statuses(")
        .expect("dbnum_statuses 必须存在")
        .1
        .split_once("\n    /// 这个库进不进本期执行范围")
        .expect("函数体到下一个条目为止")
        .0;
    assert!(
        report.contains("state.model_room_generation.clone()")
            && report.contains("state.model_room_stray_generations.clone()"),
        "库上那一格与 F3 落库那一格都与两枚水位同一趟读回，不另开一趟: {report}"
    );
    assert!(
        report.contains("query_service::library_room_alignment_is_current("),
        "「第 2 层成不成立」只许有一处判据: {report}"
    );
}


#[test]
fn add_then_modify_is_a_single_add() {
    assert_eq!(
        seq(&[IncomingKind::Add, IncomingKind::Modify]),
        NetOp::Added
    );
}


#[test]
fn multiple_modify_is_a_single_modify() {
    assert_eq!(
        seq(&[
            IncomingKind::Modify,
            IncomingKind::Modify,
            IncomingKind::Modify
        ]),
        NetOp::Modified
    );
}


#[test]
fn modify_then_delete_is_a_delete() {
    assert_eq!(
        seq(&[IncomingKind::Modify, IncomingKind::Delete]),
        NetOp::Deleted
    );
}


#[test]
fn add_then_delete_cancels_out() {
    assert_eq!(
        seq(&[IncomingKind::Add, IncomingKind::Delete]),
        NetOp::Cancelled
    );
}


#[test]
fn add_modify_delete_cancels_out() {
    assert_eq!(
        seq(&[
            IncomingKind::Add,
            IncomingKind::Modify,
            IncomingKind::Delete
        ]),
        NetOp::Cancelled
    );
}


#[test]
fn delete_then_readd_is_added() {
    assert_eq!(
        seq(&[IncomingKind::Delete, IncomingKind::Add]),
        NetOp::Added
    );
}


#[test]
fn cancelled_then_readd_is_added() {
    assert_eq!(
        seq(&[IncomingKind::Add, IncomingKind::Delete, IncomingKind::Add]),
        NetOp::Added
    );
}


/// 「引用者算不算设计侧」的三种输入各有一个确定答案，未知那一档必须保守保留。
#[test]
fn an_unknown_referrer_database_is_kept_not_dropped() {
    let non_design: HashSet<u32> = HashSet::from([5052, 24381]);

    assert!(
        !referrer_is_design(Some(5052), &non_design),
        "确属目录库的引用者不该成为生成根"
    );
    assert!(
        referrer_is_design(Some(7997), &non_design),
        "设计库的引用者必须保留"
    );
    assert!(
        referrer_is_design(None, &non_design),
        "库号未知时保守保留：多算一次是可控成本，漏掉一个引用者是静默陈旧"
    );
}


/// 这条钉的正是拿 `RefU64::get_0()` 冒充 dbnum 时会挂的那一格。
///
/// `24381/100677` 的 Ref0 是 24381，而它真正属于设计库 7997。项目里只要存在
/// 一个 dbnum 恰好等于 24381 的目录库，旧写法就会把这个设计引用者丢掉——
/// 共享元件改了它不重生成，日志里一个字都没有。
#[test]
fn a_design_referrer_is_kept_even_when_its_ref0_collides_with_a_catalogue_dbnum() {
    let referrer = RefnoEnum::from("24381/100677");
    let ref0 = referrer.refno().get_0();
    let non_design: HashSet<u32> = HashSet::from([ref0]);

    assert!(
        non_design.contains(&ref0),
        "前提：Ref0 与某个非设计库的 dbnum 撞上了"
    );
    assert!(
        referrer_is_design(Some(7997), &non_design),
        "判断必须用真实 dbnum(7997)，不是 Ref0({ref0})"
    );
}


#[test]
fn delivery_types_union_uppercases_and_dedups() {
    let resolved = resolve_delivery_unit_types(&["PIPE".into(), "bran".into(), "  ".into()]);
    // Defaults first, in declaration order.
    assert_eq!(&resolved[..4], &["BRAN", "HANG", "SUPPO", "EQUI"]);
    // Only the genuinely new type is appended (BRAN is already a default).
    assert_eq!(resolved.len(), 5);
    assert!(resolved.contains(&"PIPE".to_string()));
}


#[test]
fn default_delivery_types_are_used_with_empty_config() {
    assert_eq!(
        resolve_delivery_unit_types(&[]),
        vec!["BRAN", "HANG", "SUPPO", "EQUI"]
    );
}


/// 判据只看水位、文件会话号与数据支撑，**不按 db_type 分叉**：SYS meta 曾被排除
/// 在外、改走 cold start 重放，而当时重放走的 legacy `pdms_io` 没有 ADR-006 的跨块
/// `CURD` 解析修复。解析器差异 2026-09-04 随退役消失（两条路同走 `e3d_collector`），
/// 判据不分叉这一条照旧。
#[test]
fn uninitialized_files_are_detected_for_on_demand_baseline() {
    assert!(needs_initial_load(0, 76, true, None));
    assert!(needs_initial_load(0, 12, true, None));
    assert!(!needs_initial_load(76, 76, true, None));
    // 空文件不是「没解析过」，没有会话可解析，别派一次白跑的基线。
    assert!(!needs_initial_load(0, 0, true, None));
}


/// ADR-021 数据支撑维度的真值表：水位非零而库里零行 = 水位在撒谎，按首次导入
/// 重建；有数据支撑的正常增量不受影响（回退到旧的两参判据时第一条会红）。
#[test]
fn a_lying_watermark_routes_to_the_baseline() {
    // 2026-08-13 现场形态：7350 applied=208、pe 零行、文件涨到 300 的话
    // 旧判据会走增量 209..300，1..208 永远缺失。
    assert!(needs_initial_load(208, 300, false, None));
    // 有数据支撑的正常增量：照旧走窗口。
    assert!(!needs_initial_load(208, 300, true, None));
    // 空文件仍然不派基线（没有会话可解析），数据支撑维度不改变这条。
    assert!(!needs_initial_load(208, 0, false, None));
    // 追平且零行、没有凭据就是 ADR-023 要在启动重扫检出的幽灵水位。
    assert!(needs_initial_load(50, 50, false, None));
    // 与当前水位绑定的凭据只豁免一次确实成功的合法空基线。
    assert!(!needs_initial_load(50, 50, false, Some(50)));
    // 水位后来推进，旧凭据自动失效。
    assert!(needs_initial_load(51, 51, false, Some(50)));
}


/// ADR-023 修订 ADR-021：追平候选必须在数值早退里查数据支撑，同时咨询与当前
/// 水位绑定的空基线凭据；否则幽灵水位永远没有批次，或合法空库无限重解析。
#[test]
fn the_caught_up_enqueue_gate_requires_data_backing_and_the_empty_credential() {
    let source = include_str!("../../increment_manager.rs");
    let body = source
        .split_once("async fn discover_batch(")
        .expect("discover_batch must exist")
        .1
        .split_once("fn enqueue_discovered(")
        .expect("enqueue_discovered follows discover_batch")
        .0;
    assert!(
        body.contains("file_latest_sesno <= applied"),
        "入队门必须保留「水位已覆盖」早退: {body}"
    );
    assert!(
        body.contains("dbnum_has_any_pe_row"),
        "追平门必须探测数据支撑: {body}"
    );
    assert!(
        body.contains("confirmed_empty_baseline_sesno") && body.contains("has_data_backing"),
        "追平门必须用当前水位的空基线凭据豁免合法空库: {body}"
    );
    assert!(
        !body.contains("needs_initial_load"),
        "扫描不应复制执行路由: {body}"
    );
}


/// ADR-021 顺序钉：回退的整库清空只许发生在执行体、且必须晚于冻结点的新鲜
/// 裁决（`classify_scan`）与 `requires_reinit` 闸门。清库挪到裁决之前，入队
/// 与执行之间被换回高水位版本的文件就会被误删整库。
#[test]
fn the_wipe_waits_for_a_fresh_verdict_inside_the_executor() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum must exist")
        .1
        .split_once("// Resolve and FIX this batch's window now")
        .expect("window resolution follows the reinit gate")
        .0;

    let classify = body
        .find("DbnumState::classify_scan_on(")
        .expect("executor must re-classify at the freeze point");
    let gate = body
        .find("FileAnomaly::requires_reinit")
        .expect("executor must gate the wipe on the reinit predicate");
    let wipe = body
        .find("wipe_dbnum_for_reinit_on(")
        .expect("executor must wipe through the shared fast_delete routine");
    let backing = body
        .find("dbnum_has_any_pe_row_on(")
        .expect("executor must probe data backing before routing");
    let route = body
        .find("needs_initial_load(")
        .expect("executor must route through the shared predicate");
    assert!(
        classify < gate && gate < wipe && wipe < backing && backing < route,
        "order must be classify -> reinit gate -> wipe -> data backing -> route: {body}"
    );
}


#[test]
fn a_zero_session_reinitialize_finishes_before_baseline_or_window_collection() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum must exist")
        .1;
    let wipe = body.find("wipe_dbnum_for_reinit_on(").expect("wipe");
    let empty = body
        .find("reinitialized && cand.file_latest_sesno == 0")
        .expect("zero-session exit");
    let baseline = body.find("needs_initial_load(").expect("baseline route");
    let collect = body
        .find("IncrementPipeline::collect_window")
        .expect("collector");
    assert!(
        wipe < empty && empty < baseline && baseline < collect,
        "{body}"
    );
    assert!(body[empty..baseline].contains("status: BatchStatus::Applied"));
}


/// 2026-11-12（用户定：人工执行是通用的「再试一次」）：数据已是最新的库上，人工执行清的是模型侧的重试资格
/// ——失败账那一页、整库重排的次数、失败根的退避——清完稳态补偿那三道闸里它管的两道就开了；已放弃的根不动，
/// 没有这种账的库什么都不发生（回 `None`，回执照旧只数 `up_to_date`）。
#[test]
fn a_manual_execute_on_an_up_to_date_library_releases_its_model_side_retry() {
    use crate::data_interface::batch_scheduler::ModelRetryReleased;
    use crate::data_interface::batch_worker::{
        ParkCause, batch_failure_parked, reset_batch_failure,
    };
    use crate::data_interface::model_root_ledger as ledger;
    use crate::data_interface::startup_reconcile::{
        all_chasing_backing_off, steady_catch_up_plan,
    };
    use std::time::Instant;
    // 两本账都是进程全局的：用自己的 dbnum。
    let dbnum = 996_401;
    let untouched = 996_402;
    for dbnum in [dbnum, untouched] {
        reset_batch_failure(dbnum);
        ledger::forget_dbnum(dbnum);
    }
    // 数据追平在 1139、模型水位停在 1130：稳态补偿该排一条补算，除非被闸挡住。
    let catch_up_enqueues = |dbnum: u32| {
        steady_catch_up_plan(
            1139,
            1130,
            1139,
            false,
            all_chasing_backing_off(dbnum, 1139, Instant::now()),
            batch_failure_parked(dbnum, 1139).is_some(),
        )
        .is_some()
    };

    assert_eq!(release_model_retry(dbnum), None, "没有账的库：什么都不发生");
    assert!(catch_up_enqueues(dbnum));

    // 停着（失败的根全部判死那一种），另有两根还在赶、退避期没过，一根已放弃。
    let root = |id: u32| ledger::parse_root(&format!("24384/{id}")).expect("refno");
    for dbnum in [dbnum, untouched] {
        ParkCause::ModelOnly.record_for_tests(dbnum, 1139, "2 根生成失败（都已判死）");
        ledger::record_failed(dbnum, root(1), "BRAN", 1139, "boom");
        ledger::record_transient_failure(
            dbnum,
            root(2),
            "EQUI",
            1139,
            "write-behind exhausted",
        );
        for _ in 0..ledger::DEAD_ROOT_STREAK {
            ledger::record_failed(dbnum, root(3), "BRAN", 1139, "dead");
        }
        assert!(
            !catch_up_enqueues(dbnum),
            "停着、欠账根全在退避：稳态补偿不排"
        );
    }

    assert_eq!(
        release_model_retry(dbnum),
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
    assert_eq!(
        ledger::chasing_roots(dbnum).len(),
        2,
        "还在赶的根仍在赶：清的是等多久，不是失败本身"
    );
    assert_eq!(
        release_model_retry(dbnum),
        None,
        "清过了，再点一次没有可清的"
    );

    // 没被这次执行点到的库原样停着。
    assert!(!catch_up_enqueues(untouched));
    assert!(batch_failure_parked(untouched, 1139).is_some());

    // 没停、只是失败根在退避的库：也放行（cause 为空）。
    reset_batch_failure(untouched);
    assert_eq!(
        release_model_retry(untouched),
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
        reset_batch_failure(dbnum);
        ledger::forget_dbnum(dbnum);
    }
}


/// 放行之后回执里那一句要说全三件事：清了什么、模型补算排上了没有（哪条任务、补哪一段）、没排是为什么
/// 以及这时该用哪条路；并提醒清的不是病因。
#[test]
fn the_release_notice_says_what_was_cleared_and_whether_the_catch_up_was_requeued() {
    use crate::data_interface::batch_scheduler::ModelRetryReleased;
    use crate::data_interface::startup_reconcile::CatchUpOutcome;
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
        Some(&CatchUpOutcome::Enqueued {
            task_id: "task-1".to_owned(),
            model_sesno: 0,
            applied_sesno: 1139,
        }),
    );
    assert!(
        whole.starts_with("dbnum=7997: 数据已是最新；人工执行是显式重试，已清：失败账（原因 whole_library_retry_limit，同右端连败 1 次，自动重跑已停）、整库重排连败 3 次的计数、4 根失败根的退避。")
            && whole.contains("模型补算已重新排队（task task-1：模型水位从没盖过，整库重排到会话 1139）")
            && whole.contains("清的是重试资格不是病因"),
        "{whole}"
    );

    let backoff_only = ModelRetryReleased {
        dbnum: 7998,
        backoff_cleared_roots: 1,
        ..Default::default()
    };
    let window = model_retry_notice(
        &backoff_only,
        Some(&CatchUpOutcome::Enqueued {
            task_id: "task-2".to_owned(),
            model_sesno: 1130,
            applied_sesno: 1139,
        }),
    );
    assert!(
        window.contains(
            "已清：1 根失败根的退避。模型补算已重新排队（task task-2：会话 1130 → 1139）"
        ) && !window.contains("失败账")
            && !window.contains("整库重排连败"),
        "{window}"
    );

    let skipped = model_retry_notice(
        &capped,
        Some(&CatchUpOutcome::Skipped(
            "不在监听范围内，稳态补偿不管它".to_owned(),
        )),
    );
    assert!(
        skipped.contains("这次没有另排模型补算：不在监听范围内，稳态补偿不管它（")
            && skipped.contains("/api/v1/tasks")
            && skipped.contains("POST /api/v1/dbnums/7997/model/rebuild）。清的是重试资格"),
        "{skipped}"
    );
    assert!(
        model_retry_notice(&capped, None).contains("模型补算留给下一拍周期对账"),
        "没有去向（不该发生）也要有话说"
    );
}


/// ADR-021 顺序钉的另一半：扫描路径只分类 + 入队，破坏性清库不得回流——
/// `startup_autorun = false` 与队列暂停对清库是真闸门的前提，就是它只存在
/// 于 worker 执行体。
#[test]
fn scan_paths_never_wipe() {
    // 钉调用形状（带左括号）而不是裸名：注释里允许提到这个例程指路，
    // 但任何扫描路径出现对它的调用就是破坏性动作越过了队列闸门。
    let scan_side = include_str!("../../increment_manager.rs");
    assert!(
        !scan_side.contains("wipe_dbnum_for_reinit(")
            && !scan_side.contains("wipe_dbnum_for_reinit_on("),
        "自动扫描路径（sweep/watch）不得调用整库清空"
    );
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue_body = source
        .split_once("pub async fn enqueue_manual_update(")
        .expect("enqueue_manual_update must exist")
        .1
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum follows enqueue_manual_update")
        .0;
    assert!(
        !enqueue_body.contains("wipe_dbnum_for_reinit(")
            && !enqueue_body.contains("wipe_dbnum_for_reinit_on("),
        "手动入队路径不得清库（清库归 worker 执行体）: {enqueue_body}"
    );
}


/// 审核 N1：水位落在被 MERGE CHANGES 并掉的会话上时，冻结点要判整库重建。
///
/// 链取 ams7741 的真实形状：留存 1、2、76..91，3..75 被并进 76。
#[test]
fn a_watermark_on_a_merged_session_asks_for_a_wipe() {
    let chain: Vec<u32> = [1, 2].into_iter().chain(76..=91).collect();

    // 数据水位被并掉：重建。
    let reason =
        merged_watermark_wipe_reason(&chain, 75, None, 91).expect("数据水位 75 不在链上");
    assert!(reason.contains("数据水位 75"), "{reason}");
    // 数据水位在链上、落后的模型水位被并掉：也重建。
    let reason = merged_watermark_wipe_reason(&chain, 77, Some(75), 91)
        .expect("模型水位 75 不在链上");
    assert!(reason.contains("模型水位 75"), "{reason}");

    // 两枚水位都在链上：照常走增量窗口。链上有缺口本身不算异常。
    assert_eq!(merged_watermark_wipe_reason(&chain, 2, None, 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(76), 91), None);
    // 模型水位没落后、或还没盖过章：不看它。
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(77), 91), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 77, Some(0), 91), None);
    // 没有待应用的会话：不开窗，不判。
    assert_eq!(merged_watermark_wipe_reason(&chain, 75, None, 75), None);
    assert_eq!(merged_watermark_wipe_reason(&chain, 0, None, 91), None);

    // 接线钉：执行体在清库之前问过这条判据。
    let body = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum must exist")
        .1;
    let asked = body
        .find("merged_watermark_wipe_reason(")
        .expect("执行体必须问水位在不在链上");
    let wipe = body.find("wipe_dbnum_for_reinit_on(").expect("wipe");
    assert!(asked < wipe, "先判水位在不在链上，再清库");
}


/// 2026-09-10 重新计算契约 C2：冻结点清库的三格裁决。人工请求只在「无异常」那一格说话——
/// 它不能把身份歧义翻成清库（ADR-021 §5 不放宽），也不需要在回退那一格重复。
#[test]
fn a_manual_reinitialize_wipes_only_when_the_fresh_verdict_has_no_anomaly() {
    // ① 回退：清库，人有没有要求都一样，措辞点名「检测到回退」。
    for requested in [false, true] {
        assert_eq!(
            reinit_wipe_decision(requested, Some("文件回退".to_owned()), true),
            ReinitWipeDecision::Wipe("检测到回退（文件回退）".to_owned())
        );
    }
    // ② 身份歧义：Skipped 等人，人要求重新解析也不放宽。
    for requested in [false, true] {
        assert_eq!(
            reinit_wipe_decision(requested, Some("同号多文件".to_owned()), false),
            ReinitWipeDecision::Skip("同号多文件".to_owned())
        );
    }
    // ③ 无异常：人要求过才清库；没人要求就是普通窗口 / 基线。
    assert_eq!(
        reinit_wipe_decision(true, None, false),
        ReinitWipeDecision::Wipe("人工重新解析".to_owned())
    );
    assert_eq!(
        reinit_wipe_decision(false, None, false),
        ReinitWipeDecision::Proceed
    );
}


/// 人工重新解析的标记要从入队一路带到冻结点：入队路只改意图与标记、**不清库**
/// （上面 `scan_paths_never_wipe` 已钉）；执行体的清库只经 [`reinit_wipe_decision`] 一处裁。
#[test]
fn the_manual_reinitialize_flag_rides_the_batch_and_the_wipe_is_decided_once() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let enqueue_body = source
        .split_once("pub async fn enqueue_manual_update_with(")
        .expect("enqueue_manual_update_with must exist")
        .1
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum follows")
        .0;
    assert!(
        enqueue_body.contains("options.reinitialize && selected_dbnums.is_none()"),
        "全范围重新解析必须整次拒绝: {enqueue_body}"
    );
    let flag = enqueue_body
        .find("intent = BatchIntent::Reinitialize;")
        .expect("人工请求改写意图");
    let carry = enqueue_body
        .rfind("reinit_requested,")
        .expect("标记随 DiscoveredBatch 入队");
    assert!(flag < carry, "先定意图再带标记入队: {enqueue_body}");

    let execute_after = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum must exist")
        .1;
    let execute_body = execute_after
        .split_once("\n#[cfg(test)]")
        .map_or(execute_after, |(body, _)| body);
    let decision = execute_body
        .find("reinit_wipe_decision(")
        .expect("冻结点必须经三格裁决");
    let wipe = execute_body
        .find("wipe_dbnum_for_reinit_on(")
        .expect("清库仍在执行体");
    assert!(decision < wipe, "先裁决再清库: {execute_body}");
    assert_eq!(
        execute_body.matches("wipe_dbnum_for_reinit_on(").count(),
        1,
        "执行体里清库只有一处调用"
    );
}


/// Spec 041 P2：节点来源与人工执行同一份扫描与入队，只在几处分叉。回退记下就跳过，在改写成整库重建之前；
/// 模型侧的重试只对人工放、失败账只对人工清；停自动重跑的库在定窗口之前跳过；目标库或任何前置库排不了，
/// 在活动闸之前整次早退（一行都不排、不开新的一轮）。
#[test]
fn a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once(concat!("async fn enqueue_", "from_scan("))
        .expect("人工执行与节点来源共用的扫描入队体")
        .1
        .split_once("pub(crate) async fn enqueue_startup_room_dbnums(")
        .expect("enqueue_startup_room_dbnums follows")
        .0;
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("扫描入队体里缺 {needle}"))
    };
    let rolled_back = at("IngestReason::FileRolledBack");
    let rebuild = body
        .rfind("intent = BatchIntent::Reinitialize;")
        .expect("人工执行的回退照旧转整库重建");
    assert!(rolled_back < rebuild, "节点来源的回退在改写成整库重建之前跳过");

    let release = at("release_model_retry(dbnum)");
    assert!(
        body[..release].rfind("if source.is_manual()") > body[..release].rfind("has_data_backing("),
        "「已是最新」里只对人工放模型侧的重试"
    );
    let parked = at("source.skips_parked(dbnum, cand.file_latest_sesno)");
    let window = at("window_times_rfc3339(");
    let reset = at("reset_batch_failure(dbnum)");
    assert!(parked < window && window < reset, "停自动重跑的库在定窗口之前跳过");
    assert!(body[window..reset].contains("if source.is_manual()"), "失败账只对人工清");

    let early = at("source.enqueues_nothing(&to_enqueue)");
    let gate = at("epoch_activation_guard();");
    assert!(
        body.rfind("to_enqueue.push(DiscoveredBatch {").unwrap() < early && early < gate,
        "全排或不排的早退在收集完之后、活动闸之前"
    );
    assert!(body[early..gate].contains("return receipt;"));
}


/// 2026-09-14 ams7997 冷初始化那 5 分钟（`/health` 一答话就 POST execute，14 条行盖着
/// epoch 1；紧跟着的启动重扫开 epoch 2、装空清单，它们从此 `blocked_by_phase`，等 300 s
/// 周期重扫再盖章）的三道钉：
///
/// 1. 人工执行的 epoch 在逐库裁决（带 `.await`）**之后**、活动闸**之内**开：收集 → 活动闸
///    → 开 epoch → 装清单 → 入队 → 收养一口气做完，中间没有 `.await`，启动 / 周期重扫插
///    不进来；圈里只收集、不入队，行先盖 0、圈后统一改章。
/// 2. 两条发现路（人工执行、启动 / 周期重扫）装完清单都收养别的发现轮排下、本轮没再扫到
///    的排队行。
/// 3. worker 每次 drain 开头再收养一次兜底，且早于出队——不等下一次周期重扫。
#[test]
fn a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub async fn enqueue_manual_update_with(")
        .expect("enqueue_manual_update_with must exist")
        .1
        .split_once("pub(crate) async fn enqueue_startup_room_dbnums(")
        .expect("enqueue_startup_room_dbnums follows")
        .0;
    assert_eq!(
        body.matches(".begin_discovery()").count(),
        1,
        "人工执行只开一次 epoch: {body}"
    );
    let gate = body
        .find("epoch_activation_guard();")
        .expect("开 epoch 要在活动闸内");
    let begin = body.find(".begin_discovery()").expect("开 epoch");
    let last_collect = body
        .rfind("to_enqueue.push(DiscoveredBatch {")
        .expect("圈里只收集");
    let install = body.find(".install_manifest(").expect("装清单");
    let enqueue = body
        .find("scheduler.enqueue(registry, &found, false)")
        .expect("入队");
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
    assert!(
        body[..gate].contains("epoch_id: 0,"),
        "圈里收集的行先盖 0，圈后统一改章: {body}"
    );
    assert!(
        !body[..gate].contains("scheduler.enqueue("),
        "圈里（活动闸外、带 .await）不得入队: {body}"
    );

    // 启动 / 周期重扫：装完清单、排完自己的行，同一把活动闸内收养。
    //
    // 先在 `increment_manager.rs` 里把生产函数体切出来，再在体内找字面量。
    // 不能直接在整份源码上 `rfind`：本文件 `mod tests` 在**前部**（159 行），生产函数
    // 在后（约 4900 行），测试模块里也写着这些字面量，最后一次出现落在生产代码之后，
    // 于是 `scan_side[..sweep_install].rfind("epoch_activation_guard();")` 会命中测试
    // 断言自己的 `.find("epoch_activation_guard();")`，切出的区间跨进测试代码，里面
    // 自然有 `.await`，误报（2026-10-29 修）。
    let scan_source = include_str!("../../increment_manager.rs");
    let scan_body = scan_source
        .split_once("fn enqueue_discovered(")
        .map_or(scan_source, |(_, body)| body);
    let sweep_install = scan_body
        .rfind("coordinator.install_manifest(epoch_id, phases, hold, phase_blockers);")
        .expect("重扫装清单");
    let sweep_adopt = scan_body
        .rfind("adopt_stale_rows_into(origin, epoch_id);")
        .expect("重扫装完清单也要收养");
    assert!(sweep_install < sweep_adopt, "重扫先装清单再收养");
    let sweep_gate = scan_body[..sweep_install]
        .rfind("epoch_activation_guard();")
        .expect("重扫的开 epoch / 装清单在活动闸内");
    assert!(
        !scan_body[sweep_gate..sweep_adopt].contains(".await"),
        "重扫活动闸内不得有 .await: {}",
        &scan_body[sweep_gate..sweep_adopt]
    );

    // worker：每次 drain 开头兜底收养，早于第一处出队。
    let drain = concat!(
        include_str!("../../batch_worker/task_context.rs"),
        "\n",
        include_str!("../../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../../batch_worker/runner.rs"),
        "\n",
        include_str!("../../batch_worker.rs"),
    )
        .split_once("pub async fn drain_queue_until_empty(")
        .expect("queue drain must exist")
        .1;
    let worker_adopt = drain
        .find("adopt_stale_rows_into(\"worker\", epoch_id);")
        .expect("worker 每次 drain 开头收养过期行");
    let first_dispatch = drain.find("next_dispatch(registry").expect("出队");
    assert!(worker_adopt < first_dispatch, "收养必须早于出队: {drain}");
}


/// A baseline used to advance its watermark and queue nothing, so every root
/// the user never edited again stayed modelless forever (incremental windows
/// only revisit what changed). Design baselines must therefore generate the
/// whole database's roots — since ADR-077 D6 they come from the file through
/// the same `enumerate_generation_roots_in_subtree` walk (deduplicated,
/// delivery-unit granularity, never a WORL / SITE / ZONE), no longer from a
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
    let roots = crate::data_interface::generation_root::enumerate_generation_roots_in_subtree(
        r(1),
        &resolve_delivery_unit_types(&[]),
        |candidate| {
            let node = nodes.get(&candidate).expect("graph node");
            Ok(crate::data_interface::generation_root::SubtreeElement {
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
        vec![
            (8188, "GLOB"),
            (8189, "MISC"),
            (8190, "COMM"),
            (8191, "SYST"),
            (1529, "dict"),
            (6672, "DICT"),
        ]
    );
}


/// 基线只吃**点名的那一个文件**：叶子基线冻结在本轮复核过的 `file_latest_sesno`，父层补缺
/// 取母库最新（`None`）。legacy 时代靠一份受限配置（`included_db_files = [本文件]`）去约束
/// 全量同步壳；壳退役后这条纪律直接长在入参上。2026-09-14 起（ADR-077）两个摄入点住在
/// `dbnum_initialize::data_half`（都只往属性 lane 流），薄壳这里只剩身份门与路由。
#[test]
fn on_demand_baseline_ingests_exactly_the_named_file() {
    let shell = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("pub(crate) async fn initialize_dbnum_baseline_in(")
        .expect("initialize_dbnum_baseline 必须存在")
        .1
        .split_once("pub async fn preview_manual_update(")
        .expect("preview follows baseline")
        .0;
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
    assert!(
        !shell.contains("included_db_files") && !shell.contains("manual_db_nums"),
        "基线不再经受限配置绑清单: {shell}"
    );

    let body = include_str!("../../dbnum_initialize.rs")
        .split_once("async fn data_half(")
        .expect("data_half")
        .1
        .split_once("async fn model_half(")
        .expect("model_half follows")
        .0;
    assert_eq!(
        body.matches("baseline_ingest::stream_frozen_into(").count(),
        2,
        "叶子基线 + 父层补缺，恰好两个摄入调用点: {body}"
    );
    let leaf = body
        .split_once("baseline_ingest::stream_frozen_into(")
        .unwrap()
        .1
        .split_once(".await")
        .unwrap()
        .0;
    assert!(
        leaf.contains("frozen,") && leaf.contains("&sender"),
        "叶子基线用编排冻好的源（本轮复核过的 file_latest_sesno）、流进属性 lane: {leaf}"
    );
    let parent = body
        .rsplit_once("baseline_ingest::frozen_source_for(")
        .unwrap()
        .1
        .split_once(")?")
        .unwrap()
        .0;
    assert!(
        parent.contains("&parent,") && parent.contains("None"),
        "父层补缺摄入母库文件、目标会话取母库最新: {parent}"
    );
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
    let baseline = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("pub(crate) async fn initialize_dbnum_baseline_in(")
        .expect("initialize_dbnum_baseline")
        .1
        .split_once("pub async fn preview_manual_update(")
        .expect("baseline branch end")
        .0;
    assert!(
        !baseline.contains("dbnum_info_table")
            && !baseline.contains("baseline_stats_need_rebuild(")
            && !baseline.contains("rebuild_dbnum_info_from_pe("),
        "基线完整性不再拿 dbnum_info_table 对账、也不在这里重建统计（ADR-071 D6）"
    );

    let cleanup = baseline
        .find("if baseline_has_uncommitted_rows(count, applied_sesno)")
        .expect("baseline must detect uncommitted rows");
    let parse = baseline
        .find("if baseline_needs_full_parse(count, applied_sesno)")
        .expect("baseline must route the full parse into the orchestration");
    assert!(cleanup < parse, "stale rows must be wiped before replay");
    // 水位不再在摄入一完就先推（ADR-077 D7 / D12）：全量解析那条路上没有 `finalize_baseline`，
    // 它只剩「已有基线、不重解析」那条幂等路。
    let full_parse = &baseline[parse..];
    let idempotent = full_parse
        .find("// 已有行、水位也在")
        .expect("idempotent tail");
    assert!(
        !full_parse[..idempotent].contains("finalize_baseline"),
        "全量解析那条路的 applied 由 dbnum_initialize 的收尾一笔盖"
    );
}


/// 回退整库重建（live，ADR-021）：`wipe_dbnum_for_reinit` 一次做对四件事——
/// 该 dbnum 的 pe 行**全部**物理消失（幸存行也不留）、统计出清、
/// 水位**清值不删行**（登记身份原地不动）、spatial epoch 同批递增。
/// （第二条异步账的队列 / 恢复记录随 ADR-072 D5 整体退役，清库路上不再有它们。）
///
/// 四个断言各钉一个失败模式：
///
/// * **全删**而不是只删高于文件水位的行——留幸存行就要求「幸存行与新文件
///   同一段历史」，文件被换成另一段历史时基线完整性校验会把库卡在半修状态
///   （2026-08-12 的缝合式对齐正是被这一点淘汰的）；
/// * `applied_sesno` 必须是「写 0」而不是删行：行没了，读侧迁移/启动播种会把
///   旧水位捞回来（2026-08-04 播种审计第 5 条），首次导入分支就永远轮不到；
/// * 身份字段留在原地，下一轮 classify 才认得这个库（不会误判成首次登记或
///   路径迁移）；
/// * epoch 不递增的话，清库删掉 room_relate / inst_relate 行之后崩溃重启，
///   会按指纹相等复用一棵还留着被删构件包围盒的树（ADR-010 D4 幽灵形态）。
///
/// 用 `999_999_021` 魔术 dbnum 与 `4000000021` 保留段 ref0 自建夹具，跑完即清。
/// 空库即可验证，不需要解析过的 E3D 工程。
#[tokio::test]
#[ignore = "manual live: requires the configured Surreal database"]
async fn live_rollback_wipe_clears_the_dbnum_for_reinit() {
    crate::test_support::init_test_db()
        .await
        .expect("connect surreal");

    let dbnum = 999_999_021u32;
    let ref0 = 4_000_000_021u64;
    let cleanup = format!(
        "DELETE pe:{ref0}_1; DELETE pe:{ref0}_2; \
         DELETE ZZWM:{ref0}_1; DELETE ZZWM:{ref0}_2; \
         DELETE inst_relate:{ref0}_2; \
         DELETE dbnum_watermark:{dbnum};"
    );
    SUL_DB
        .query(&cleanup)
        .await
        .expect("pre-clean fixture")
        .check()
        .expect("valid pre-clean");

    // 库侧状态停在会话 60：sesno=40 的幸存元素 + sesno=60 的「未来」元素
    // （文件回卷到 50 之后它就是幽灵），幽灵挂着 inst_relate 派生行——realign 之后
    // 它们必须全部出清。
    SUL_DB
        .query(format!(
            "CREATE pe:{ref0}_1 SET dbnum = {dbnum}, sesno = 40, noun = 'ZZWM', \
             name = '/zz-realign-keep'; \
             CREATE pe:{ref0}_2 SET dbnum = {dbnum}, sesno = 60, noun = 'ZZWM', \
             name = '/zz-realign-ghost'; \
             CREATE ZZWM:{ref0}_2 SET dbnum = {dbnum}; \
             CREATE inst_relate:{ref0}_2 SET dbnum = {dbnum};"
        ))
        .await
        .expect("seed fixture")
        .check()
        .expect("valid fixture");

    DbnumState::advance_applied(dbnum, 60, None)
        .await
        .expect("establish watermark");
    DbnumState::force_scan_identity_for_test(&FileObservation {
        dbnum,
        project: "TestProject".to_string(),
        db_type: "DESI".to_string(),
        file_name: "zz_realign.dbnum".to_string(),
        file_path: r"D:\zz_realign\desi_1".to_string(),
        file_size: 4096,
        file_latest_sesno: 60,
        file_modified_at: None,
    })
    .await
    .expect("register identity");

    // 文件被还原到会话 50（回退形态）：整库清空重建。epoch 两端各读一次，
    // 差值就是「清库在库侧留下痕迹」的证据。
    let (epoch_before, _) = crate::fast_model::aabb_tree::read_db_spatial_epoch_stamp()
        .await
        .expect("read spatial epoch before wipe");
    let report = crate::data_interface::fast_delete::wipe_dbnum_for_reinit(dbnum)
        .await
        .expect("wipe rolled-back dbnum for reinit");
    let (epoch_after, _) = crate::fast_model::aabb_tree::read_db_spatial_epoch_stamp()
        .await
        .expect("read spatial epoch after wipe");

    let mut response = SUL_DB
        .query(format!(
            "RETURN [record::exists(pe:{ref0}_1), record::exists(pe:{ref0}_2), \
             record::exists(inst_relate:{ref0}_2), record::exists(ZZWM:{ref0}_2)];"
        ))
        .await
        .expect("inspect state after wipe")
        .check()
        .expect("valid inspection");
    let exists: Vec<bool> = response.take(0).expect("existence flags");

    let state = DbnumState::read(dbnum)
        .await
        .expect("read state after wipe")
        .expect("watermark row must survive the wipe");

    SUL_DB
        .query(&cleanup)
        .await
        .expect("cleanup fixture")
        .check()
        .expect("valid cleanup");

    assert_eq!(report.pe_rows, 2, "整库清空：幸存行与幽灵一并计入删除规模");
    assert_eq!(
        exists,
        vec![false, false, false, false],
        "整库清空：pe（幸存行也不留）/ 派生行 / noun 行必须全部物理消失"
    );
    assert_eq!(
        state.applied_sesno, 0,
        "写 0 不删行：读侧迁移不得把旧水位捞回来"
    );
    assert_eq!(state.file_name, "zz_realign.dbnum", "登记身份原地不动");
    assert_eq!(state.db_type, "DESI", "登记身份原地不动");
    assert!(
        epoch_after > epoch_before,
        "清库必须在同批元数据阶段递增 spatial epoch（{epoch_before} -> {epoch_after}），\
         否则崩溃重启会复用一棵还留着被删构件包围盒的树"
    );
}


/// SYS 基线的 PE 统计包含 WORL 根，而解析器返回值不包含根；完整性比较必须
/// 先剔除显式统计出来的根行，不能假定二者原样相等。
#[test]
fn baseline_completeness_excludes_the_persisted_world_row() {
    assert!(baseline_parse_matches(225, 1, 224));
    assert!(baseline_parse_matches(1_229, 1, 1_228));
    assert!(!baseline_parse_matches(225, 0, 224));
    assert!(!baseline_parse_matches(224, 1, 224));
}


/// TEST dbnum=5101 回归：PE=1 的纯根库全量解析成功后返回 0 个业务元素，
/// 必须视为合法基线并推进水位。
#[test]
fn root_only_empty_db_is_a_legitimate_baseline() {
    assert!(baseline_parse_confirmed_empty(Some(0), 1, 1));
    assert!(baseline_parse_confirmed_empty(Some(0), 0, 0));
    assert!(!baseline_parse_confirmed_empty(None, 1, 1));
    assert!(!baseline_parse_confirmed_empty(Some(0), 2, 1));
    assert!(!baseline_parse_confirmed_empty(Some(34_653), 34_654, 1));
}


/// 核对表 R2：有 XGEOMETRY 祖先的元素不进模型工作，**但搬进搬出的那一次要照常处理**。
///
/// 四种两态组合各钉一条。中间那两条（搬进 / 搬出）是这道门唯一会出错的地方：
/// 只看 post 会让「从 XGEOM 里搬出来的东西」永远不画，只看 pre 会让「搬进去的」永远不擦。
#[test]
fn the_xgeometry_gate_lets_a_move_across_the_boundary_through() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (9, Some(3), "XGEOM"),
        // 前态：10 在 XGEOM 底下，11 在普通 ZONE 底下。
        (10, Some(9), "BOX"),
        (11, Some(3), "BOX"),
        // 前态就在里面、后态也在里面（纯改）。
        (12, Some(9), "BOX"),
        // 只在前态（本窗口被删）。
        (13, Some(9), "BOX"),
    ]);
    // 10 搬出 XGEOM，11 搬进 XGEOM。
    snap.overlay.insert(r(10), owner_node(Some(r(3)), "BOX"));
    snap.overlay.insert(r(11), owner_node(Some(r(9)), "BOX"));
    snap.deleted_post.insert(r(13));
    // 只在后态（本窗口新建在 XGEOM 底下）。
    snap.overlay.insert(r(14), owner_node(Some(r(9)), "BOX"));

    let candidates = HashSet::from([r(10), r(11), r(12), r(13), r(14), r(99)]);
    let gated = xgeometry_gates(&snap, &candidates);

    assert!(!gated.contains(&r(10)), "从 XGEOM 搬出来的必须照常处理");
    assert!(!gated.contains(&r(11)), "搬进 XGEOM 的那一次也必须照常处理");
    assert!(gated.contains(&r(12)), "两态都在 XGEOM 底下才挡");
    assert!(gated.contains(&r(13)), "删除看前态");
    assert!(gated.contains(&r(14)), "新建看后态");
    assert!(
        !gated.contains(&r(99)),
        "图里根本没有的判不了，落在不挡这一侧"
    );
}


/// 门判的是**祖先链**，不是自身一层——XGEOM 名下隔几级的元素照样挡。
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
    let details = [NetChangeDetail {
        refno: r(6),
        net: NetOp::Modified,
        model_affecting: true,
    }];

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
        &[NetChangeDetail {
            refno: r(6),
            net: NetOp::Modified,
            model_affecting: true,
        }],
        &[],
    );
    assert_eq!(zones.len(), 1);
    assert!(zones[0].zone_refno.is_empty());
    assert_eq!(zones[0].name, "ZONE 归属未知");
    assert_eq!(zones[0].modified, 1);
}


/// ADR-020 第 1 项：SITE 桶与 ZONE 同引擎——跨 SITE 挪动两边都记，单元
/// 双侧解析（挪动的单元可以出现在两个桶里）。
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
    let details = [NetChangeDetail {
        refno: r(6),
        net: NetOp::Modified,
        model_affecting: true,
    }];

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


/// 解析不出 SITE 祖先的变化进显式的「SITE 归属未知」桶，不静默丢弃。
#[test]
fn site_rollup_keeps_unknown_as_an_explicit_reporting_bucket() {
    let snap = base_snap(&[(6, None, "BOX")]);
    let sites = build_site_rollup(
        &snap,
        &[NetChangeDetail {
            refno: r(6),
            net: NetOp::Modified,
            model_affecting: true,
        }],
        &[],
    );
    assert_eq!(sites.len(), 1);
    assert!(sites[0].site_refno.is_empty());
    assert_eq!(sites[0].name, "SITE 归属未知");
    assert_eq!(sites[0].modified, 1);
}


/// ADR-020 第 3 项 + ADR-025：`dbnums` 子集只约束 Design；缺省 = 全范围；
/// Meta/Catalogue 前置阶段永远随批。
#[test]
fn execute_subset_gates_design_and_never_gates_prerequisite_phases() {
    use std::collections::BTreeSet;

    // 缺省（不带字段）= 全范围，行为与今天完全一致。
    assert!(subset_selects(None, "DESI", 8000));
    assert!(subset_selects(None, "SYST", 7001));

    let selection: BTreeSet<u32> = [8000].into_iter().collect();
    // 勾选内的 DESI 放行，勾选外的 DESI 拦下（不入队、水位不动）。
    assert!(subset_selects(Some(&selection), "DESI", 8000));
    assert!(!subset_selects(Some(&selection), "DESI", 8005));
    // Meta/Catalogue 不是勾选对象，子集再窄也释放完整前置阶段。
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
        let unit = resolve_change_unit(&snap, r(11), &default_unit_types(), false)
            .expect("unit must resolve");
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

    let unit = resolve_change_unit(&snap, r(12), &default_unit_types(), false)
        .expect("FTUB must resolve to its owning BRAN");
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

    // With PIPE appended, the nearest PIPE ancestor is the delivery unit.
    let custom = resolve_delivery_unit_types(&["pipe".to_string()]);
    let unit = resolve_change_unit(&snap, r(11), &custom, false).expect("unit must resolve");
    assert_eq!(unit.root, r(4));
    assert_eq!(unit.noun, "PIPE");

    // Without it, the shared normal-granularity rule uses significant owner.
    let normal = resolve_change_unit(&snap, r(11), &default_unit_types(), false)
        .expect("normal root must resolve");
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

    // Leaf under HANG-inside-SUPPO resolves to HANG (nearest), never SUPPO.
    let unit = resolve_change_unit(&snap, r(9), &default_unit_types(), false).expect("unit");
    assert_eq!(unit.root, r(8));

    // A change on the SUPPO element itself resolves to itself (self match).
    let unit = resolve_change_unit(&snap, r(7), &default_unit_types(), false).expect("unit");
    assert_eq!(unit.root, r(7));
    assert_eq!(unit.noun, "SUPPO");
}


#[test]
fn same_unit_moving_zones_is_just_a_modify() {
    // BRAN 5 moves from ZONE 3 to ZONE 30. The delivery-unit root (BRAN 5)
    // is unchanged, so without ZONE tracking this is a plain modify — no
    // move — on unit 5.
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
    ]);
    snap.overlay.insert(r(5), owner_node(Some(r(30)), "BRAN"));

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(5, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);

    let unit = unit_of(&units, 5);
    assert_eq!(unit.modified, 1);
    assert_eq!(unit.moved_in, 0);
    assert_eq!(unit.moved_out, 0);
    assert!(unit.will_generate);
}
