//! Intentionally red regressions. Only a new embedded mem:// fixture is written;
//! no SUL_DB, configuration, source models or process-global mirror are accessed.

use super::*;

#[derive(Deserialize)]
struct Alignment {
    #[serde(default)]
    model_room_generation: Option<String>,
}

async fn alignment(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) -> Option<String> {
    let row: Option<Alignment> = db
        .query("SELECT model_room_generation FROM ONLY dbnum_watermark:7000;")
        .await
        .expect("query fixture alignment")
        .check()
        .expect("alignment statement succeeds")
        .take(0)
        .expect("decode fixture alignment");
    row.and_then(|row| row.model_room_generation)
}

async fn count(db: &surrealdb::Surreal<surrealdb::engine::any::Any>, table: &str) -> u64 {
    #[derive(Deserialize)]
    struct CountRow {
        count: u64,
    }
    let counts: Vec<CountRow> = db
        .query(format!("SELECT count() AS count FROM {table} GROUP ALL;"))
        .await
        .expect("count fixture edges")
        .check()
        .expect("count statement succeeds")
        .take(0)
        .expect("decode fixture edge count");
    counts.first().map_or(0, |row| row.count)
}

/// 库内清理事务里一并写进去的回执标记（Spec 036 FR-001）。这里只要一段文本：带上单引号、反斜杠与非 ASCII 字符，
/// 写进去再读回来必须逐字相等。
const CLEAR_MARKER: &str = r#"{"state":"running","note":"it's 清理已提交 \ 做到一半"}"#;

/// `room_build:main` 上清理事务另带的两格：`resident_reference` 此刻有没有值、`reinit_receipt` 的原文。
async fn reference_and_receipt(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> (bool, Option<String>) {
    let mut response = db
        .query(
            "SELECT VALUE resident_reference != NONE FROM room_build:main; \
             SELECT VALUE reinit_receipt FROM room_build:main;",
        )
        .await
        .expect("read the reference and the receipt")
        .check()
        .expect("both reads succeed");
    let has_reference: Vec<bool> = response.take(0).expect("decode reference presence");
    let receipt: Vec<Option<String>> = response.take(1).expect("decode receipt text");
    (
        has_reference.first().copied().unwrap_or(false),
        receipt.into_iter().flatten().next(),
    )
}

/// `run_rooms_rebuild` 的函数体：从签名到行首的 `}` 为止。
fn run_rooms_rebuild_body() -> &'static str {
    let rebuild = include_str!("handlers.rs")
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let end = rebuild
        .find("\n}\r\n")
        .or_else(|| rebuild.find("\n}\n"))
        .unwrap_or(rebuild.len());
    &rebuild[..end]
}

#[tokio::test]
async fn room_rebuild_regression_same_generation_failure_keeps_alignment_owed() {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("new isolated memory database");
    db.use_ns("room_rebuild_regression")
        .use_db("same_generation_failure")
        .await
        .expect("fixture namespace and database");
    db.query(
        "CREATE pe:room; CREATE pe:panel; CREATE pe:member; \
         RELATE pe:panel->room_relate:edge->pe:member; \
         RELATE pe:room->room_panel_relate:edge->pe:panel; \
         CREATE dbnum_watermark:7000 SET applied_sesno = 1, model_sesno = 1, \
           model_room_generation = 'g1', model_room_stray_generations = [];",
    )
    .await
    .expect("create fixture")
    .check()
    .expect("valid fixture SQL");
    assert_eq!(count(&db, "room_relate").await, 1);
    assert_eq!(count(&db, "room_panel_relate").await, 1);
    let before = alignment(&db).await;
    assert_eq!(before.as_deref(), Some("g1"));
    assert!(
        crate::data_interface::room_recompute::library_alignment_owed(
            before.as_deref(),
            Some("g1")
        )
        .is_none(),
        "control: original edges are aligned"
    );

    // Execute the real production clear boundary. Inject failure immediately
    // afterwards by publishing neither replacement edges nor a success stamp.
    super::clear_room_rebuild_edges_on(&db, CLEAR_MARKER)
        .await
        .expect("clear fixture edges");
    assert_eq!(count(&db, "room_relate").await, 0);
    assert_eq!(count(&db, "room_panel_relate").await, 0);
    let after = alignment(&db).await;
    assert!(
        crate::data_interface::room_recompute::library_alignment_owed(after.as_deref(), Some("g1"))
            .is_some(),
        "cleared edges plus failed same-generation recompute must remain owed; alignment={after:?}"
    );
}

#[tokio::test]
async fn room_rebuild_regression_success_stamp_has_mirror_invalidation_contract() {
    use crate::data_interface::dbnum_state::{DbnumState, mirror_test_support::MirrorTestScope};
    use crate::data_interface::room_recompute::stamp_dbnum_room_generation_on;
    use crate::data_interface::watermark_row::{
        UNSETTLED_DROP_TEST_LOCK, render_room_generation_stamp, unsettled_drop_count,
    };
    use crate::fast_model::model_memory_store::ModelMemoryStore;

    let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;

    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem boots");
    db.use_ns("room_rebuild")
        .use_db("stamp_mirror_contract")
        .await
        .expect("use db");
    db.query(
        "CREATE dbnum_watermark:7000 SET dbnum = 7000, applied_sesno = 1, model_sesno = 1, \
         model_room_generation = 'g-old', model_room_stray_generations = ['g-stray'];",
    )
    .await
    .expect("seed")
    .check()
    .expect("seed check");

    let store = ModelMemoryStore::default();
    let drops_before = unsettled_drop_count();
    let stamped = stamp_dbnum_room_generation_on(&db, &store, 7000, "g-new", "整库").await;
    assert!(stamped, "mem 库上盖章必须成功");

    let state = DbnumState::read_on(&db, 7000)
        .await
        .expect("read watermark")
        .expect("watermark row exists");
    assert_eq!(state.model_room_generation.as_deref(), Some("g-new"));
    assert!(state.model_room_stray_generations.is_empty());
    assert_eq!(
        store.stamped_room_generation_for_test(7000).as_deref(),
        Some("g-new")
    );

    // 同一渲染入口的凭据在生产句柄提交后必须作废旧水位镜像，且不漏结算。
    let scope = MirrorTestScope::enable("room-stamp-mirror-invalidation");
    scope.seed(7000, 1, Some("g-old"));
    let (_, due) = render_room_generation_stamp(7000, "g-new").into_parts();
    due.committed(&aios_core::SUL_DB);
    assert!(
        !scope.is_cached(7000),
        "盖章凭据提交后必须作废该库水位镜像格"
    );
    assert_eq!(unsettled_drop_count(), drops_before);
}

/// 同一格的**第二个镜像**：库上 `model_room_generation` 的进程镜像
/// （`ModelMemoryStore::stamped_room_generations`，`ack_is_stray_room_evidence` 拿它判一枚 ACK 还能不能逐）。
///
/// 盖章成功后库行与逐出镜像读到同一代；写库失败时逐出镜像保持旧值不动，且凭据显式放弃不漏结算。
#[tokio::test]
async fn room_rebuild_regression_generation_stamp_feeds_the_process_eviction_mirror() {
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::data_interface::room_recompute::stamp_dbnum_room_generation_on;
    use crate::data_interface::watermark_row::{UNSETTLED_DROP_TEST_LOCK, unsettled_drop_count};
    use crate::fast_model::model_memory_store::ModelMemoryStore;

    let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;

    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem boots");
    db.use_ns("room_rebuild")
        .use_db("stamp_eviction_mirror")
        .await
        .expect("use db");

    let store = ModelMemoryStore::default();
    let drops_before = unsettled_drop_count();
    let stamped = stamp_dbnum_room_generation_on(&db, &store, 7001, "g2", "整库").await;
    assert!(stamped);
    assert_eq!(
        DbnumState::read_on(&db, 7001)
            .await
            .expect("read")
            .expect("row")
            .model_room_generation
            .as_deref(),
        Some("g2")
    );
    assert_eq!(
        store.stamped_room_generation_for_test(7001).as_deref(),
        Some("g2"),
        "整库重算盖章成功后逐出镜像读到的必须是同一代"
    );

    // 写库失败分支不得改写逐出镜像，且凭据必须走 abandoned 不触发漏结算。
    let disconnected: surrealdb::Surreal<surrealdb::engine::any::Any> =
        surrealdb::Surreal::init();
    let failed = stamp_dbnum_room_generation_on(&disconnected, &store, 7001, "g3", "整库").await;
    assert!(!failed, "未连接句柄盖章必须返回 false");
    assert_eq!(
        store.stamped_room_generation_for_test(7001).as_deref(),
        Some("g2"),
        "写库失败不得污染进程逐出镜像"
    );
    assert_eq!(unsettled_drop_count(), drops_before);

    let rebuild = include_str!("handlers.rs")
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let clear = rebuild
        .find("clear_room_rebuild_edges_on(")
        .expect("清边那一笔存在");
    let wipe = rebuild
        .find("clear_stamped_room_generations(")
        .expect("清边把整表写成 NONE，进程逐出镜像要跟着整表清（否则旧代号仍放行逐出）");
    assert!(wipe > clear, "清库成功之后才清镜像");
}

/// `/health` 的欠账点名（issue #57 / #165）：`owed_dbnums_in_scope` 与 `alignment_debt_health`
/// 共用同一份欠账评估实现（`collect_alignment_debt`），并由第三条电平触发同一个判据
/// （`DurableAlignment::owed()`）产出，不许长出并行的简化判据——不然 health 报的欠账、
/// 清扫器真正会补的欠账与任务触发真正会补的欠账对不上。这一格不作数时（开关关着 / 非落盘 /
/// 常驻没装上）必须是 `null`，不能冒充零欠账。
#[tokio::test]
async fn room_rebuild_regression_health_alignment_debt_uses_the_same_owed_verdict() {
    let source = include_str!("../data_interface/room_recompute.rs");
    let face = source
        .split_once("struct AlignmentDebtSnapshot {")
        .expect("共用欠账点名段存在")
        .1
        .split_once("\n/// 一段换代")
        .expect("欠账点名面边界")
        .0;
    assert!(
        face.contains("pub(crate) async fn owed_dbnums_in_scope()")
            && face.contains("pub(crate) async fn alignment_debt_health()")
            && face.matches("collect_alignment_debt()").count() >= 3,
        "owed_dbnums_in_scope 与 alignment_debt_health 必须共用同一份欠账评估入口: {face}"
    );
    assert!(
        face.contains("is_durable()"),
        "非落盘形态这一面不作数（水位行活不过重启）"
    );
    assert!(
        face.contains("frozen_room_calculator"),
        "常驻代号从冻计算器拿——开关关着 / 没装上时这面不答话"
    );
    assert!(
        face.contains("DurableAlignment") && face.contains(".owed()"),
        "欠账判定复用第三条电平触发同一个 DurableAlignment::owed()，不长并行判据"
    );
    assert!(
        face.contains("stray_generations_written"),
        "欠账含 stray 账（盖章之后按别代写过根的证词）"
    );
    // 期望集拆分（2026-10-17 线上实证）：注册水位行的库比整库重建的期望清单宽——
    // 期望集外的欠账（重建够不着、只有任务轮到才追）要和期望集内的分开报，
    // 不然那批永远还不掉的账会训练操作员对这面免疫。
    assert!(
        face.contains("expected_dbnums()") && face.contains("owed_outside_scope"),
        "欠账要按期望集（重建逐库清单的同源口径）拆「还得掉 / 够不着」两格"
    );
    // 「为什么欠」格（issue #57 第二半）：逐库失败原因不能再只活在 stderr——
    // 每个欠账条目要挂上最近一次整库重算的留底（`recompute_attempt_for`），
    // 远端不读日志就能看见 ENOENT 一类原因。
    assert!(
        face.contains("recompute_attempt_for") && face.contains("\"last_attempt\""),
        "欠账条目要挂最近一次重算留底（last_attempt）"
    );
    // 评估集 ⊇ 期望集（2026-10-17 副本库实测）：期望集内却连水位行都没建的库，
    // `list_registered` 产不出它们——但不等于不欠。触发侧 durable_alignment 对
    // 缺行照样判「从没对齐过」，这面要同判（library: None 构 DurableAlignment），
    // 不然第一类欠账隐身：注册行里永远没有它、owed_dbnums 永远 []。
    assert!(
        face.contains("registered_dbnums") && face.contains("library: None"),
        "期望集内缺水位行的库要按「从没对齐过」补进评估集"
    );
    let recompute = source
        .split_once("async fn recompute_dbnum_room_edges_now(")
        .expect("整库重算入口存在")
        .1;
    assert!(
        recompute.matches("note_recompute_attempt").count() >= 5,
        "recompute_dbnum_room_edges_now 的每个失败出口都要记一笔——漏一个出口，health 就答不出那一种欠: {recompute}"
    );
    // 盖章要 UPSERT 不能 UPDATE（issue #57 副案，副本库实测）：期望集里的库可能从没在这台
    // 节点入库过——水位行不存在时 UPDATE 静默空转，账面盖章、库里什么都没有，欠账永远还不掉。
    // 且建行时行内 `dbnum` 列必须一起写：登记表按行内 dbnum 认库，光有 record id 的稀疏行
    // 会被 states_from_rows 滤掉、等于没注册。这里直接在空 mem:// 库上实跑盖章行为验收。
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem boots");
    db.use_ns("room_rebuild")
        .use_db("upsert_registers_missing_row")
        .await
        .expect("use db");
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::default();
    assert!(
        crate::data_interface::room_recompute::stamp_dbnum_room_generation_on(
            &db, &store, 7009, "g-fresh", "整库"
        )
        .await
    );
    let registered = crate::data_interface::dbnum_state::DbnumState::list_registered_on(&db)
        .await
        .expect("list registered");
    let row = registered
        .iter()
        .find(|state| state.dbnum == 7009)
        .expect("空库上盖章必须建行并写行内 dbnum，否则登记表认不出该库");
    assert_eq!(row.model_room_generation.as_deref(), Some("g-fresh"));
    assert!(row.model_room_stray_generations.is_empty());
    assert_eq!(
        store.stamped_room_generation_for_test(7009).as_deref(),
        Some("g-fresh")
    );
    let handlers = include_str!("handlers.rs");
    assert!(
        handlers.contains(
            r#""alignment_debt": crate::data_interface::room_recompute::alignment_debt_health().await"#
        ),
        "room_build 要挂上 alignment_debt——不读 stderr 就能看见哪几间库欠着整库房间重算"
    );
}

/// 「在飞」不许只活在展示帧里（2026-10-15）：整库重建的第三段跑在 `Ready` 下，而任务开工前对齐的
/// 换代（`refresh_before_task` → `initialize_file_backed_at_startup` → `mark_loading`）会把展示帧
/// **清零重写成别的相位**——拿 `phase` 与逐库计数当准入判据，换代一过闸就被抹开，第二趟
/// 「重新生成房间」踩着第一趟的逐库循环进来，两趟交错清边、互相覆盖盖章（#53 的老面孔）。
/// 因此：「在飞」单列一格（`ResidentProgress::edge_recompute_in_flight`），清零展示帧时由
/// `reset_progress_in` 从被换掉的那帧接手，准入读那一格；`run_rooms_rebuild` 的第三段由守卫
/// （`start_edge_recompute`，见 `fast_model::room_resident::RoomRebuildFlight`）开工、由它的
/// `Drop` 放开——手工成对在 panic 展开的路上到不了（第五笔）。
/// 行为侧（换代清零之后闸仍拒、循环跑完闸重开）见
/// `fast_model::room_resident::room_rebuild_regression_tests::room_rebuild_regression_a_generation_swap_must_not_reopen_the_edge_loop_gate`。
#[test]
fn room_rebuild_regression_the_edge_loop_flight_is_not_a_display_frame_fact() {
    let source = include_str!("handlers.rs");
    let rebuild = source
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let guard = rebuild
        .find("let _flight = resident::start_edge_recompute(")
        .expect("第三段开工：相位 / 库数 / 「在飞」由守卫一次立起，且要绑在名字上活到函数末尾");
    let loop_start = rebuild
        .find("for dbnum in &dbnums {")
        .expect("逐库循环存在");
    assert!(guard < loop_start, "开工在循环之前: {rebuild}");
    assert!(
        !rebuild.contains("note_edge_recompute_finished("),
        "放开只许走守卫 Drop（panic 展开的那条路上手工成对到不了）: {rebuild}"
    );

    let resident = include_str!("../fast_model/room_resident.rs");
    let reset = resident
        .split_once("fn reset_progress_in(progress: &RwLock<ResidentProgress>, phase: &str) {")
        .expect("reset_progress_in exists")
        .1;
    let reset_body = reset
        .split_once("\r\n}\r\n")
        .or_else(|| reset.split_once("\n}\n"))
        .expect("reset_progress_in body ends")
        .0;
    assert!(
        reset_body.contains("edge_recompute_in_flight: in_flight"),
        "清零展示帧要接手「在飞」那一格: {reset_body}"
    );
    assert!(
        reset_body.contains("let in_flight = slot.edge_recompute_in_flight;")
            && !reset_body.contains("dbnums_done"),
        "接手只读「在飞」那一格；相位 + 计数是展示，停在中途不是判据（第五笔）: {reset_body}"
    );

    let gate = resident
        .split_once("fn try_begin_rebuild_in(")
        .expect("rebuild gate exists")
        .1;
    let gate_head = &gate[..gate
        .find("reset_progress_in(progress, \"clear\")")
        .expect("gate admits after the checks")];
    assert!(
        gate_head.contains("edge_recompute_in_flight"),
        "准入读那一格，不只读相位: {gate_head}"
    );
    assert!(
        !gate_head.contains("edge-recompute") && !gate_head.contains("dbnums_done"),
        "准入不许再读相位 / 计数兜底——循环里炸掉之后停在半路的展示帧会把重建口焊死到重启: {gate_head}"
    );
}

/// 收尾那一笔落定之前不许放开「在飞」（第五笔）：守卫活到函数末尾，`run_rooms_rebuild` 里既没有
/// 提前的手工放开，收尾（写 `room_update_record`）也落在守卫的作用域之内。
#[test]
fn room_rebuild_regression_the_flight_is_held_until_the_settle_lands() {
    let source = include_str!("handlers.rs");
    let rebuild = source
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let end = rebuild
        .find("\n}\r\n")
        .or_else(|| rebuild.find("\n}\n"))
        .unwrap_or(rebuild.len());
    let body = &rebuild[..end];
    let guard = body
        .find("start_edge_recompute(")
        .expect("守卫开工：第三段的「在飞」由它持有");
    let loop_start = body.find("for dbnum in &dbnums {").expect("逐库循环存在");
    let settle = body
        .find("refresh_room_update_record_with_model(")
        .expect("收尾要把「这一版全好了」写成记录");
    assert!(guard < loop_start, "守卫在循环之前立起: {body}");
    assert!(loop_start < settle, "收尾在循环之后: {body}");
    assert!(
        !body.contains("note_edge_recompute_finished("),
        "放开只走守卫 Drop——它活到函数末尾（收尾之后），谁都不许提前手工放开: {body}"
    );
}

/// 限定域口径（2026-10-15，用户）：**watch 目前只是作为增量监测的范围，不要限定房间的初始化**。
/// `room_resident` 早有同一条源码钉（`room_files_never_consult_the_watch_scope`：房间是参照系，
/// 限定域圈的是数据批次）。这里把房间侧另外两处也钉上：
///
/// - 启动整库房间初始化（`check_and_init_rooms_at_startup` 的 `NeedsFullInit` 臂）：目标库集合是
///   `room_dbnums ∪ expected_dbnums`，**不看 `watch_scope`**。此前它按 `admits` 过滤（全被滤掉时才退回
///   `room_dbnums`），未监听库的房间因此从没被初始化过；
/// - 整库重建（`run_rooms_rebuild` 的逐库列表）：同上，此前也按 `admits` 过滤。
///
/// 增量那一臂**保留** `watch_scope`（监测范围）——但它跳过的库必须在记录里留白
/// （`hold_unchecked_room_sesnos`），不得替它说「已看过最新」。
#[test]
fn room_initialization_and_the_full_rebuild_never_consult_the_watch_scope() {
    let source = include_str!("handlers.rs");
    let rebuild = source
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1
        .split_once("\n}\r\n")
        .or_else(|| {
            source
                .split_once("async fn run_rooms_rebuild(")
                .expect("rebuild body exists")
                .1
                .split_once("\n}\n")
        })
        .expect("rebuild body ends")
        .0;
    assert!(
        rebuild.contains("expected_dbnums()"),
        "重建逐库列表把本次初始化覆盖到的设计库号作为其中一路来源: {rebuild}"
    );
    // 清边是全表删除，清单只拿 MDB 声明会漏掉「已生成模型、但不在声明里」的库（2026-11-17）。
    // 逐库清单必须走那个五路并集纯函数。五路里库内的三路在清理之前读齐（清理会改写水位行、清空更新记录）；
    // 另外两路来自新模型，所以并集在新模型装好之后、逐库循环之前做（Spec 036：先清、再生成、后重算）。
    let disk_clear = rebuild
        .find("clear_room_input_cache(")
        .expect("清盘上缓存那一步存在");
    let clear = rebuild
        .find("clear_room_rebuild_edges_on(")
        .expect("清边那一步存在");
    for route in [
        "DbnumState::list_registered(",
        "dbnums_with_model_rows(",
        "read_room_update_record_on(",
    ] {
        let read = rebuild.find(route).unwrap_or_else(|| {
            panic!("清单的五路来源少了 `{route}`——那一路的库会被全表清边删掉后永不补算: {rebuild}")
        });
        assert!(
            read < disk_clear && read < clear,
            "库内来源 `{route}` 必须在清理之前读（清理会改写水位行、清空更新记录）: {rebuild}"
        );
    }
    assert!(
        rebuild.contains("room_dbnums()"),
        "清单的五路来源少了 `room_dbnums()`——那一路的库会被全表清边删掉后永不补算: {rebuild}"
    );
    let generate = rebuild
        .find("rebuild_resident_model(")
        .expect("重新生成那一步存在");
    let targets = rebuild
        .find("room_recompute::room_rebuild_targets(")
        .expect("逐库清单来自五路并集，不是 MDB 声明一家");
    let loop_start = rebuild
        .find("for dbnum in &dbnums {")
        .expect("逐库循环存在");
    assert!(
        generate < targets && targets < loop_start,
        "并集要用新模型的两路，所以在新模型装好之后、逐库循环之前: {rebuild}"
    );
    assert!(
        !rebuild.contains("watch_scope"),
        "整库重建不得按限定域圈库（房间是参照系，不是增量的一部分）: {rebuild}"
    );

    let room_recompute = include_str!("../data_interface/room_recompute.rs");
    let startup = room_recompute
        .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
        .expect("startup room check exists")
        .1;
    let full_init = startup
        .split_once("StartupRoomCheckPlan::NeedsFullInit => {")
        .expect("full init arm exists")
        .1
        .split_once("StartupRoomCheckPlan::UpToDate")
        .expect("full init arm ends at the up-to-date arm")
        .0;
    assert!(
        full_init.contains("startup_full_init_targets("),
        "首次整库初始化的目标集合走那个纯函数（∪，不看限定域）: {full_init}"
    );
    assert!(
        !full_init.contains("watch_scope"),
        "首次整库初始化不得被限定域过滤: {full_init}"
    );

    let incremental = startup
        .split_once("StartupRoomCheckPlan::NeedsIncrementalCheck {")
        .expect("incremental arm exists")
        .1;
    assert!(
        incremental.contains("watch_scope::admits(dbnum)"),
        "增量监测的范围仍是限定域（这一条保留）: {incremental}"
    );
    assert!(
        incremental.contains("unchecked.insert(dbnum)") && incremental.contains("&unchecked,"),
        "被限定域跳过、这一轮没看的库要进留白集合，并随记录构造交下去: {incremental}"
    );
    let refresh = room_recompute
        .split_once("pub(crate) async fn refresh_room_update_record_with_model(")
        .expect("watermark refresh exists")
        .1;
    assert!(
        refresh.contains("hold_unchecked_room_sesnos("),
        "留白在记录构造里落地（排在 source_sessions 回填之后，免得回填替没看的库说话）: {refresh}"
    );
}

/// 整库清边是清掉本轮不会枚举到的旧根之唯一保证；清边失败的那一趟不许走到「盖成最新」。
///
/// Spec 036 起清边排在重新生成之前，没清成就直接结束：不生成、不重算，更不会盖记录——状态放回占门之前
/// 那一帧，回执点名。（此前的写法是「逐库重算照跑，但 `all_ok` 从清边结果起步」，现在根本走不到那里。）
/// 钉的是那条失败分支的形状：记失败 → 放回状态 → 回执收尾 → 返回，四句都在重新生成之前；
/// 走得到逐库循环的只有清成了的那一支，成功记录仍只在逐库全成功时写。
#[test]
fn room_rebuild_regression_a_failed_global_clear_must_veto_success_stamp() {
    let source = include_str!("handlers.rs");
    let rebuild = source
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let clear_result = rebuild
        .find("let cleared = match clear_room_rebuild_edges_on(")
        .expect("清边结果必须当场分叉：没清成就不往下走");
    let generate = rebuild
        .find("rebuild_resident_model(")
        .expect("重新生成那一步存在");
    assert!(clear_result < generate, "清边在重新生成之前: {rebuild}");
    let failed_arm = &rebuild[clear_result..generate];
    let noted = failed_arm
        .find("receipt.note_clear_failed(")
        .expect("清边失败要进回执");
    let restored = failed_arm
        .find("ticket.restore_displaced();")
        .expect("清边失败 = 什么都没删，状态放回占门之前那一帧");
    let settled = failed_arm
        .find("receipt.finish().await;")
        .expect("失败的那一趟也要把回执收尾落库");
    let returned = failed_arm
        .find("return;")
        .expect("清边失败直接返回，不进入生成与重算");
    assert!(
        noted < restored && restored < settled && settled < returned,
        "清边失败分支：记失败 → 放回状态 → 回执收尾 → 返回: {failed_arm}"
    );
    let all_ok = rebuild
        .find("let mut all_ok = true;")
        .expect("走到逐库循环的只有清成了的那一支，整轮判据从「都成了」起步");
    let loop_start = rebuild
        .find("for dbnum in &dbnums {")
        .expect("逐库循环存在");
    let stamp = rebuild
        .find("if all_ok {")
        .expect("成功记录只在逐库重算都成功时写入");
    assert!(generate < all_ok && all_ok < loop_start && loop_start < stamp);
}

/// 房间更新记录没写进库就不许报「完成」：启动整库初始化、启动增量检测、整库重建三处收尾都拿
/// `refresh_room_update_record_with_model` 的结果分叉——写不进库就不推进 `room_updated_at`，留到下次启动补检。
#[test]
fn room_update_record_write_failures_are_never_reported_as_done() {
    let room_recompute = include_str!("../data_interface/room_recompute.rs");
    let refresh = room_recompute
        .split_once("pub(crate) async fn refresh_room_update_record_with_model(")
        .expect("record refresh exists")
        .1;
    let signature = &refresh[..refresh.find('{').expect("function body")];
    assert!(
        signature.contains("-> bool"),
        "写没写进库要交回给调用方: {signature}"
    );
    let startup = room_recompute
        .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
        .expect("startup room check exists")
        .1;
    assert_eq!(
        startup
            .matches("if refresh_room_update_record_with_model(")
            .count(),
        2,
        "整库初始化与增量检测两处收尾都按写库结果分叉"
    );

    let rebuild = include_str!("handlers.rs")
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let settle = rebuild
        .find("if crate::data_interface::room_recompute::refresh_room_update_record_with_model(")
        .expect("重建收尾按写库结果分叉");
    let done = rebuild.find("整库房间边重算完成").expect("完成那一句");
    assert!(settle < done, "写进库之后才报完成: {rebuild}");
}

// 2026-10-16 audit: intentionally red until the corresponding production fixes.
// Behavior tests and narrowly scoped source contracts; no production DB.
#[test]
fn room_startup_audit_regression_missing_watermark_is_not_up_to_date() {
    use crate::data_interface::room_recompute::{StartupRoomCheckPlan, plan_startup_room_check};
    use crate::fast_model::room_resident::RoomUpdateRecord;
    use std::collections::{BTreeMap, BTreeSet};

    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-16T10:00:00+08:00".into(),
        room_dbnum_sesnos: BTreeMap::from([(7000, 10)]),
        generation: "g1".into(),
    };
    let rooms = BTreeSet::from([7000]);
    let control = crate::data_interface::dbnum_state::DbnumState {
        dbnum: 7000,
        applied_sesno: 10,
        applied_sesno_time: Some("2026-10-16T09:00:00+08:00".into()),
        initialized: true,
        ..Default::default()
    };
    assert!(
        matches!(
            plan_startup_room_check(&rooms, &[control], Some(&record), "g1"),
            StartupRoomCheckPlan::UpToDate { .. }
        ),
        "control: an unchanged known watermark can be up to date"
    );
    let plan = plan_startup_room_check(&rooms, &[], Some(&record), "g1");
    assert!(
        !matches!(plan, StartupRoomCheckPlan::UpToDate { .. }),
        "a room-bearing library with no watermark has no alignment proof: {plan:?}"
    );
}

#[test]
fn room_startup_audit_regression_current_generation_is_checked_before_up_to_date() {
    // Behavior test: unchanged timestamps do not certify edges against a new model.
    use crate::data_interface::room_recompute::{StartupRoomCheckPlan, plan_startup_room_check};
    use crate::fast_model::room_resident::RoomUpdateRecord;
    use std::collections::{BTreeMap, BTreeSet};

    let rooms = BTreeSet::from([7000]);
    let states = vec![crate::data_interface::dbnum_state::DbnumState {
        dbnum: 7000,
        applied_sesno: 10,
        applied_sesno_time: Some("2026-10-16T09:00:00+08:00".into()),
        initialized: true,
        ..Default::default()
    }];
    let mut record = RoomUpdateRecord {
        room_updated_at: "2026-10-16T10:00:00+08:00".into(),
        room_dbnum_sesnos: BTreeMap::from([(7000, 10)]),
        generation: "g1".into(),
    };
    assert!(
        matches!(
            plan_startup_room_check(&rooms, &states, Some(&record), "g1"),
            StartupRoomCheckPlan::UpToDate { .. }
        ),
        "control: matching generation and unchanged sessions need no update"
    );
    for (saved, current) in [("g1", "g2"), ("", "g1"), ("g1", ""), ("", "")] {
        record.generation = saved.into();
        assert_eq!(
            plan_startup_room_check(&rooms, &states, Some(&record), current),
            StartupRoomCheckPlan::NeedsFullInit,
            "different or unknown generations cannot certify alignment: saved={saved:?}, current={current:?}"
        );
    }
}

#[test]
fn room_startup_audit_regression_missing_watermark_vetoes_an_incremental_plan() {
    use crate::data_interface::room_recompute::{StartupRoomCheckPlan, plan_startup_room_check};
    use crate::fast_model::room_resident::RoomUpdateRecord;
    use std::collections::{BTreeMap, BTreeSet};

    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-16T10:00:00+08:00".into(),
        room_dbnum_sesnos: BTreeMap::from([(7000, 10), (7001, 20)]),
        generation: "g1".into(),
    };
    let states = vec![crate::data_interface::dbnum_state::DbnumState {
        dbnum: 7000,
        applied_sesno: 11,
        applied_sesno_time: Some("2026-10-16T11:00:00+08:00".into()),
        initialized: true,
        ..Default::default()
    }];
    assert!(
        matches!(
            plan_startup_room_check(&BTreeSet::from([7000]), &states, Some(&record), "g1"),
            StartupRoomCheckPlan::NeedsIncrementalCheck { .. }
        ),
        "control: a newer session in the same generation keeps window-based incremental checking"
    );
    assert_eq!(
        plan_startup_room_check(&BTreeSet::from([7000, 7001]), &states, Some(&record), "g1"),
        StartupRoomCheckPlan::NeedsFullInit,
        "a second room-bearing library without a watermark must not disappear from an incremental plan"
    );
}

#[test]
fn room_startup_audit_regression_runner_passes_installed_generation_to_planner() {
    // Wiring contract only; generation truth table is tested above by behavior.
    let source = include_str!("../data_interface/room_recompute.rs");
    let runner = source
        .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
        .expect("runner exists")
        .1;
    let call = runner
        .split_once("match plan_startup_room_check(")
        .expect("planner dispatch exists")
        .1
        .split_once(") {")
        .expect("planner call ends")
        .0;
    assert!(
        call.contains("&outcome.model.input_version()"),
        "the runner must supply the installed model generation, not the saved record generation"
    );
}

#[test]
fn room_startup_audit_regression_foreign_hits_are_handed_off_before_panel_writes() {
    // Wiring contract only, not cross-library geometry end-to-end verification.
    // Callback behavior tests below prove ordering and failure propagation.
    let source = include_str!("../data_interface/room_recompute.rs");
    let body = source
        .split_once("async fn apply_targeted_room_update_for_dbnum(")
        .expect("startup targeted updater exists")
        .1
        .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
        .expect("updater ends before runner")
        .0;
    let write = body
        .find("match recompute_dbnum_room_edges(")
        .expect("targeted persistence boundary exists");
    let foreign = body
        .find("affected.foreign.keys()")
        .expect("foreign library keys are consumed");
    let barrier = body
        .find("return startup_room_update_after_foreign(")
        .expect("the dependency barrier result must be returned, including failures");
    assert!(
        foreign < barrier && barrier < write,
        "foreign dependencies must gate local persistence, not be discarded"
    );
    assert!(
        body.contains("startup_room_fallback_targets(")
            && body.contains("&outcome.expected_dbnums()"),
        "without reverse lookup, fallback must cover MDB targets rather than only the source library"
    );
}

#[tokio::test]
async fn room_startup_audit_regression_foreign_updates_finish_before_local_panel_writes() {
    use crate::data_interface::room_recompute::startup_room_update_after_foreign;
    let calls = std::cell::RefCell::new(Vec::new());
    let ok = startup_room_update_after_foreign(
        [7011, 7010, 7011],
        |dbnum| {
            calls.borrow_mut().push(dbnum);
            std::future::ready(true)
        },
        || {
            calls.borrow_mut().push(7000);
            std::future::ready(true)
        },
    )
    .await;
    assert!(ok);
    assert_eq!(
        *calls.borrow(),
        vec![7010, 7011, 7000],
        "deduplicated foreign libraries must finish before the local panel writer runs"
    );
}

#[tokio::test]
async fn room_startup_audit_regression_a_failed_foreign_update_blocks_local_panel_writes() {
    use crate::data_interface::room_recompute::startup_room_update_after_foreign;
    let calls = std::cell::RefCell::new(Vec::new());
    let ok = startup_room_update_after_foreign(
        [7011, 7010],
        |dbnum| {
            calls.borrow_mut().push(dbnum);
            std::future::ready(dbnum != 7010)
        },
        || {
            calls.borrow_mut().push(7000);
            std::future::ready(true)
        },
    )
    .await;
    assert!(
        !ok,
        "foreign failure must veto the startup completion record"
    );
    assert_eq!(
        *calls.borrow(),
        vec![7010, 7011],
        "other foreign libraries may recover, but the local panel writer must never run"
    );
}

#[tokio::test]
async fn room_startup_audit_regression_local_failure_is_not_hidden_by_foreign_success() {
    use crate::data_interface::room_recompute::startup_room_update_after_foreign;
    let calls = std::cell::RefCell::new(Vec::new());
    for foreign in [vec![], vec![7010]] {
        calls.borrow_mut().clear();
        let ok = startup_room_update_after_foreign(
            foreign.clone(),
            |dbnum| {
                calls.borrow_mut().push(dbnum);
                std::future::ready(true)
            },
            || {
                calls.borrow_mut().push(7000);
                std::future::ready(false)
            },
        )
        .await;
        assert!(!ok);
        let expected: Vec<_> = foreign.into_iter().chain([7000]).collect();
        assert_eq!(*calls.borrow(), expected);
    }
}

#[test]
fn room_startup_audit_regression_unavailable_reverse_lookup_covers_all_mdb_targets() {
    use crate::data_interface::room_recompute::startup_room_fallback_targets;
    use std::collections::BTreeSet;
    assert_eq!(
        startup_room_fallback_targets(7000, &[7010, 7011, 7010], &BTreeSet::from([7012])),
        BTreeSet::from([7000, 7010, 7011, 7012]),
        "missing reverse lookup cannot fall back to the defining library alone"
    );
    assert_eq!(
        startup_room_fallback_targets(7000, &[], &BTreeSet::new()),
        BTreeSet::from([7000])
    );
}

async fn assert_room_clear_atomic_with_fault(fault_schema: &str) {
    use crate::fast_model::room_resident::{
        RoomUpdateRecord, read_room_update_record_on, write_room_update_record_on,
    };
    use std::collections::BTreeMap;

    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("isolated mem database");
    db.use_ns("room_startup_audit")
        .use_db("partial_clear")
        .await
        .expect("fixture ns/db");
    db.query(
        "CREATE pe:room; CREATE pe:panel; CREATE pe:member; \
         RELATE pe:panel->room_relate:edge->pe:member; \
         RELATE pe:room->room_panel_relate:edge->pe:panel; \
         CREATE dbnum_watermark:7000 SET applied_sesno=10, model_sesno=10, \
           model_room_generation='g1', model_room_stray_generations=[];",
    )
    .await
    .expect("fixture transport")
    .check()
    .expect("fixture statements");
    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-16T10:00:00+08:00".into(),
        room_dbnum_sesnos: BTreeMap::from([(7000, 10)]),
        generation: "g1".into(),
    };
    write_room_update_record_on(&db, &record)
        .await
        .expect("initial success proof");
    // 清理事务另带的两格（Spec 036 FR-001）先放上旧值：清成了一并换掉，回滚了原样留着。
    db.query(
        "UPSERT room_build:main SET resident_reference = { composite: 'old' }, \
         reinit_receipt = 'old receipt';",
    )
    .await
    .expect("old reference and receipt transport")
    .check()
    .expect("old reference and receipt statement");
    // Schema faults are local to this fresh mem:// connection, never production.
    // The final-record-only case also proves that an earlier watermark update rolls back.
    if !fault_schema.is_empty() {
        db.query(fault_schema)
            .await
            .expect("fault schema transport")
            .check()
            .expect("fault schema valid");
    }
    assert_eq!(count(&db, "room_relate").await, 1);
    assert_eq!(count(&db, "room_panel_relate").await, 1);
    assert_eq!(alignment(&db).await.as_deref(), Some("g1"));
    assert_eq!(
        read_room_update_record_on(&db).await.unwrap(),
        Some(record.clone())
    );

    assert_eq!(
        reference_and_receipt(&db).await,
        (true, Some("old receipt".to_owned())),
        "control: the reference and the receipt hold their old values"
    );

    let result = super::clear_room_rebuild_edges_on(&db, CLEAR_MARKER).await;
    if fault_schema.is_empty() {
        let counts = result.expect("atomic clear succeeds without injected faults");
        assert_eq!(
            counts,
            crate::fast_model::room_reinit::ClearCounts {
                room_relate: Some(1),
                room_panel_relate: Some(1),
                room_panel_anchor: Some(0),
                alignment_rows: Some(1),
                cache_files: None,
            },
            "清理返回的是删之前数到的行数；空表数出来是 0，不是没数"
        );
        assert_eq!(count(&db, "room_relate").await, 0);
        assert_eq!(count(&db, "room_panel_relate").await, 0);
        assert_eq!(alignment(&db).await, None);
        assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);
        assert_eq!(
            reference_and_receipt(&db).await,
            (false, Some(CLEAR_MARKER.to_owned())),
            "同一笔事务里：参照清掉，回执换成传进来的那份标记（逐字读回）"
        );
        return;
    }
    assert!(
        result.is_err(),
        "control: required fields reject NONE invalidation"
    );
    let members = count(&db, "room_relate").await;
    let panels = count(&db, "room_panel_relate").await;
    let generation = alignment(&db).await;
    let persisted = read_room_update_record_on(&db)
        .await
        .expect("read proof after fault");
    let damaged = members != 1 || panels != 1;
    let old_proof = generation.as_deref() == Some("g1") && persisted == Some(record.clone());
    assert!(
        !(damaged && old_proof),
        "partial clear destroyed edges but kept both old success credentials: members={members}, panels={panels}, generation={generation:?}, record={persisted:?}"
    );
    assert_eq!(members, 1, "failed transaction must retain member edges");
    assert_eq!(panels, 1, "failed transaction must retain topology edges");
    assert_eq!(
        generation.as_deref(),
        Some("g1"),
        "failed transaction must retain watermark"
    );
    assert_eq!(
        persisted,
        Some(record),
        "failed transaction must retain the old record"
    );
    assert_eq!(
        reference_and_receipt(&db).await,
        (true, Some("old receipt".to_owned())),
        "failed transaction must retain the old reference and the old receipt"
    );
}

#[tokio::test]
async fn room_startup_audit_regression_partial_clear_cannot_leave_old_success_proof() {
    assert_room_clear_atomic_with_fault(
        "DEFINE FIELD model_room_generation ON TABLE dbnum_watermark TYPE string; \
         DEFINE FIELD room_update_record ON TABLE room_build TYPE object;",
    )
    .await;
}

#[tokio::test]
async fn room_startup_audit_regression_final_record_failure_rolls_back_the_clear() {
    assert_room_clear_atomic_with_fault(
        "DEFINE FIELD room_update_record ON TABLE room_build TYPE object;",
    )
    .await;
}

#[tokio::test]
async fn room_startup_audit_regression_successful_clear_invalidates_both_credentials() {
    assert_room_clear_atomic_with_fault("").await;
}

#[tokio::test]
async fn room_rebuild_regression_clear_wipes_room_panel_anchor_atomically() {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("isolated mem database");
    db.use_ns("room_rebuild_regression")
        .use_db("clear_panel_anchor")
        .await
        .expect("fixture ns/db");
    db.query(
        "CREATE pe:room; CREATE pe:panel; CREATE pe:member; \
         RELATE pe:panel->room_relate:edge->pe:member; \
         RELATE pe:room->room_panel_relate:edge->pe:panel; \
         CREATE room_panel_anchor:panel SET room_code = '1RX-R144', min_z = -20.0, max_z = 2705.0, generation = 'g1'; \
         CREATE dbnum_watermark:7000 SET applied_sesno=10, model_sesno=10, \
           model_room_generation='g1', model_room_stray_generations=[];",
    )
    .await
    .expect("fixture transport")
    .check()
    .expect("fixture statements");

    assert_eq!(count(&db, "room_panel_anchor").await, 1);
    let counts = super::clear_room_rebuild_edges_on(&db, CLEAR_MARKER)
        .await
        .expect("clear succeeds");
    assert_eq!(
        counts.room_panel_anchor,
        Some(1),
        "锚点表清掉几行要数得出来"
    );
    assert_eq!(count(&db, "room_panel_anchor").await, 0);
    assert_eq!(count(&db, "room_relate").await, 0);
    assert_eq!(count(&db, "room_panel_relate").await, 0);
}

/// 清理要说得出「清掉了多少」（Spec 036 FR-041）：三张表各自的行数、带着对齐代号的库数，
/// 都是同一笔事务里删之前数的。四个数故意各不相同，数串了格会红；没带代号的库不算进库数。
/// 已经空了再清一次，数出来是 0——不是「没数」。
#[tokio::test]
async fn room_rebuild_regression_clear_reports_what_it_removed() {
    use crate::fast_model::room_reinit::ClearCounts;

    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("isolated mem database");
    db.use_ns("room_rebuild_regression")
        .use_db("clear_counts")
        .await
        .expect("fixture ns/db");
    db.query(
        "CREATE pe:room; CREATE pe:panel; CREATE pe:m1; CREATE pe:m2; \
         RELATE pe:panel->room_relate:e1->pe:m1; \
         RELATE pe:panel->room_relate:e2->pe:m2; \
         RELATE pe:room->room_panel_relate:e1->pe:panel; \
         CREATE room_panel_anchor:a SET generation = 'g1'; \
         CREATE room_panel_anchor:b SET generation = 'g1'; \
         CREATE room_panel_anchor:c SET generation = 'g1'; \
         CREATE dbnum_watermark:7000 SET applied_sesno=10, model_sesno=10, \
           model_room_generation='g1', model_room_stray_generations=[]; \
         CREATE dbnum_watermark:7001 SET applied_sesno=10, model_sesno=10;",
    )
    .await
    .expect("fixture transport")
    .check()
    .expect("fixture statements");

    let first = super::clear_room_rebuild_edges_on(&db, CLEAR_MARKER)
        .await
        .expect("clear succeeds");
    assert_eq!(
        first,
        ClearCounts {
            room_relate: Some(2),
            room_panel_relate: Some(1),
            room_panel_anchor: Some(3),
            alignment_rows: Some(1),
            cache_files: None,
        }
    );
    assert_eq!(count(&db, "room_relate").await, 0);
    assert_eq!(count(&db, "room_panel_relate").await, 0);
    assert_eq!(count(&db, "room_panel_anchor").await, 0);
    assert_eq!(
        count(&db, "dbnum_watermark").await,
        2,
        "水位行只清代号，不删行"
    );

    let second = super::clear_room_rebuild_edges_on(&db, CLEAR_MARKER)
        .await
        .expect("clearing empty tables succeeds");
    assert_eq!(
        second,
        ClearCounts {
            room_relate: Some(0),
            room_panel_relate: Some(0),
            room_panel_anchor: Some(0),
            alignment_rows: Some(0),
            cache_files: None,
        }
    );
}

/// 库上有模型行却一根根清单都折不出来：不许盖章，也不许报「算齐」。
///
/// 「重新初始化房间模型」先把三张房间表整表删空。若这种库被空清单的覆盖面自证
/// （`roots.iter().all(..)` 对空集恒真）判成算齐，边就永久消失了——`/health` 还会显示已对齐。
#[test]
fn room_rebuild_regression_an_empty_root_plan_on_a_library_with_model_rows_is_not_current() {
    let source = include_str!("../data_interface/room_recompute.rs");
    let inner = source
        .split_once("async fn recompute_dbnum_room_edges_now_inner(")
        .expect("整库重算执行体存在")
        .1;
    let empty_guard = inner
        .find("if roots.is_empty() && (has_projected || has_durable)")
        .expect("空清单 + 有模型行必须单独拦一道，不许直接进重算");
    let recompute = inner
        .find("match recompute_dbnum_room_edges(")
        .expect("重算调用存在");
    assert!(
        empty_guard < recompute,
        "拦截必须排在重算之前，否则空清单已经进覆盖面自证了: {inner}"
    );
    let guard_body = &inner[empty_guard..recompute];
    assert!(
        guard_body.contains("return false"),
        "这一道必须直接判失败，不许继续往下盖章: {guard_body}"
    );
    assert!(
        guard_body.contains("note_recompute_attempt("),
        "失败原因要留底，`/health` 的 last_attempt 才说得清为什么欠: {guard_body}"
    );
}

/// 现场形状（2026-11-17，AvevaMarineSample /ALL @8022）：29 个 MDB 声明的设计库之外，
/// 水位表里还有 17 个库挂着欠账，全是 DICT / MISC / COMM / SYST（Meta）。
///
/// 两条约束同时钉住：
/// 1. Meta 库不许进重建清单（拉进去根清单必空 → 整轮 `all_ok` 永假 → 更新记录写不进去）；
/// 2. 集外**设计库**必须进清单（现场 `owed_outside_scope` 的病灶）。
#[test]
fn room_rebuild_regression_the_live_shape_excludes_meta_but_keeps_off_mdb_design_libraries() {
    use crate::data_interface::room_recompute::room_rebuild_targets;
    use std::collections::BTreeSet;

    // 现场 expected_dbnums 的前几个 + 一个「有模型行但不在声明里」的设计库。
    let expected = vec![1112u32, 7997, 8000, 250705];
    let model_rows = vec![7997u32, 8000];
    let resident: BTreeSet<u32> = BTreeSet::new();
    let registered: Vec<(u32, String)> = vec![
        (1112, "DESI".into()),
        (5100, "DICT".into()),
        (6002, "DICT".into()),
        (7997, "DESI".into()),
        (8189, "MISC".into()),
        (8190, "COMM".into()),
        (8191, "SYST".into()),
        (8000, "DESI".into()),
        (9002, "DESI".into()),
        (250705, "DESI".into()),
    ];

    let targets: Vec<u32> =
        room_rebuild_targets(&expected, &resident, &registered, &model_rows, &[])
            .into_iter()
            .collect();

    assert!(
        !targets
            .iter()
            .any(|dbnum| [5100, 6002, 8189, 8190, 8191].contains(dbnum)),
        "Meta 库不进重建清单: {targets:?}"
    );
    assert!(
        targets.contains(&9002),
        "水位表里有、MDB 声明里没有的设计库必须补进清单（这正是现场漏算的那一类）: {targets:?}"
    );
    assert_eq!(
        targets,
        vec![1112, 7997, 8000, 9002, 250705],
        "并集去重升序，且只剔 Meta"
    );
}

#[test]
fn room_rebuild_regression_rebuild_wires_initialization_coordinator_and_anchor_sync() {
    let source = include_str!("handlers.rs");
    let rebuild = source
        .split_once("async fn run_rooms_rebuild(")
        .expect("rebuild body exists")
        .1;
    let end = rebuild
        .find("\n}\r\n")
        .or_else(|| rebuild.find("\n}\n"))
        .unwrap_or(rebuild.len());
    let body = &rebuild[..end];
    assert!(
        body.contains("initialization.fail_startup_rooms(\"blocked\""),
        "重建失败必须回写 InitializationCoordinator 的 blocked 状态: {body}"
    );
    let clear = body.find("clear_room_rebuild_edges_on(").expect("清边存在");
    let sync = body
        .find("sync_room_anchors_reporting(&outcome.model)")
        .expect("清边后必须回填房间面板锚点，且要拿得到成败（进回执）");
    let settle = body
        .find("initialization.settle_startup_rooms()")
        .expect("重建成功必须 settle_startup_rooms 解开 model_ready 门");
    assert!(clear < sync && sync < settle, "{body}");
}

// ---------------------------------------------------------------------------
// Spec 036「重新初始化房间模型」：先清、再生成、后重算。下面是新顺序的源码钉与生成入口那道门的判定。
// ---------------------------------------------------------------------------

/// 回执标记写不进去、参照清不掉，清理都不许生效（FR-001）：这两格与三张表、对齐代号、更新记录是同一笔事务。
/// 反过来——表清了却没留下标记——进程此后没了的话，重启读回的回执说不出「库里的房间数据清过、没做完」。
#[tokio::test]
async fn room_reinit_the_receipt_marker_and_the_reference_share_the_clear_transaction() {
    assert_room_clear_atomic_with_fault(
        "DEFINE FIELD reinit_receipt ON TABLE room_build TYPE object;",
    )
    .await;
    assert_room_clear_atomic_with_fault(
        "DEFINE FIELD resident_reference ON TABLE room_build TYPE object;",
    )
    .await;
}

/// 先清、再生成（FR-030）：盘上缓存、库内清理、进程内失效三步都排在重新生成之前，次序也固定——盘在库之前
/// （盘上删不掉就中止时库还没动），进程内失效在库内清理提交之后（提交之前中止的话旧模型要原样留着）。
/// 装载传的是「全部重新生成」：缓存刚清过，也不读别人趁这一小段写进来的。
#[test]
fn room_reinit_clears_disk_database_and_process_before_generating() {
    let body = run_rooms_rebuild_body();
    let disk = body
        .find("reinit::clear_room_input_cache()")
        .expect("清盘上的房间输入缓存");
    let database = body.find("clear_room_rebuild_edges_on(").expect("库内清理");
    let process = body
        .find("reinit::invalidate_in_process()")
        .expect("进程内失效");
    let generate = body
        .find("resident::rebuild_resident_model(RoomLoadPolicy::Regenerate)")
        .expect("装载传的是「全部重新生成」");
    assert!(
        disk < database && database < process && process < generate,
        "盘 → 库 → 进程 → 重新生成: {body}"
    );
    assert_eq!(
        body.matches("rebuild_resident_model(").count(),
        1,
        "重新生成只有这一处，没有读缓存的另一条路: {body}"
    );
}

/// 与任务开工前对齐互斥（plan Complexity 5）：重新初始化持着对齐的那把串行锁清理、生成、装上新模型，状态翻过
/// 之后放开。持锁的这一段里不许出现逐库重算——它要拿库任务锁，而持着库任务锁的任务正等着这把锁，两边会互相等死。
#[test]
fn room_reinit_never_recomputes_a_library_while_holding_the_refresh_lock() {
    let body = run_rooms_rebuild_body();
    let held = body
        .find("let refresh_guard = resident::hold_refresh_lock().await;")
        .expect("开头就拿开工前对齐的串行锁，绑在名字上");
    let reasserted = body
        .find("ticket.reassert_loading();")
        .expect("拿到锁之后重申装载中");
    let flipped = body
        .find("resident::record_startup_init(Ok(&outcome)).await;")
        .expect("新模型装上之后翻就绪 / 有缺口");
    let released = body
        .find("drop(refresh_guard);")
        .expect("状态翻过之后放开串行锁");
    let loop_start = body.find("for dbnum in &dbnums {").expect("逐库循环存在");
    assert!(
        held < reasserted && reasserted < flipped && flipped < released && released < loop_start,
        "拿锁 → 重申 → 清理与生成 → 翻状态 → 放锁 → 逐库循环: {body}"
    );
    assert!(
        !body[held..released].contains("recompute_dbnum_room_edges"),
        "持锁期间不许逐库重算（它要拿库任务锁）: {body}"
    );
    assert_eq!(
        body.matches("drop(refresh_guard)").count(),
        1,
        "放锁只有这一处；提前返回的几条路由作用域收口放开: {body}"
    );
    for step in [
        "DbnumState::list_registered(",
        "reinit::clear_room_input_cache()",
    ] {
        assert!(
            body.find(step).is_some_and(|at| at > reasserted),
            "`{step}` 要在拿到锁、重申装载中之后: {body}"
        );
    }
}

/// 每个失败分支都写回执（FR-044）：哪一步没成、为什么，不许只进日志。提前返回之前回执必须收尾落库——
/// 少一处，那一趟在 `/health` 里就停在「被中断」，库里也没有它的结局。
#[test]
fn room_reinit_every_failure_branch_lands_in_the_receipt() {
    let body = run_rooms_rebuild_body();
    for (failure, note) in [
        (
            "库内来源读不出来",
            "receipt.note_sources_unreadable(&unreadable);",
        ),
        ("盘上缓存删不掉", "receipt.note_cache_clear_failed(&error);"),
        ("库内清理没提交", "receipt.note_clear_failed("),
        ("重新生成失败", "receipt.note_generate_failed("),
        ("面板锚点没回填上", "receipt.note_anchor_failure("),
        ("某个库没算齐", "receipt.note_library(library);"),
        (
            "更新记录没写进库",
            "receipt.note_record(RecordSettle::WriteFailed);",
        ),
        (
            "有库没算齐所以没写记录",
            "receipt.note_record(RecordSettle::NotAttempted);",
        ),
    ] {
        assert!(
            body.contains(note),
            "「{failure}」要进回执（`{note}`）: {body}"
        );
    }

    let mut early_returns = 0;
    let mut rest = body;
    while let Some((before, after)) = rest.split_once("return;") {
        assert!(
            before.trim_end().ends_with("receipt.finish().await;"),
            "提前返回之前要先把回执收尾落库: {before}"
        );
        early_returns += 1;
        rest = after;
    }
    assert_eq!(
        early_returns, 4,
        "提前返回四处：库内来源、盘上缓存、库内清理、重新生成: {body}"
    );

    // 清理提交之前的三处还要把状态放回占门之前那一帧；提交之后的那一处（重新生成失败）不放——旧模型已经不在了。
    assert_eq!(
        body.matches("ticket.restore_displaced();").count(),
        3,
        "放回状态恰好三处: {body}"
    );
    let committed = body
        .find("receipt.note_cleared(")
        .expect("库内清理提交之后记数");
    assert!(
        body.rfind("ticket.restore_displaced();")
            .is_some_and(|at| at < committed),
        "清理一旦提交就不许再把旧状态放回去: {body}"
    );

    // 重新生成失败时，原因先按这条路的实情改写（装载器那句带着「存量边不动」，这条路上房间数据已经清了）：
    // 回执、`/health` 的 blocked、启动协调器记的都是改写之后的同一份。
    let reworded = body
        .find("let error = reinit::generate_failure(error);")
        .expect("重新生成失败的原因先改写");
    for sink in [
        "receipt.note_generate_failed(",
        "resident::record_startup_init(Err(&error)).await;",
        "initialization.fail_startup_rooms(",
    ] {
        assert!(
            body.find(sink).is_some_and(|at| at > reworded),
            "`{sink}` 记的要是改写之后的原因: {body}"
        );
    }
}

/// 接线：占到门才开回执、起后台任务，凭据与回执一起交进去（独占跟着凭据活到后台任务走完）；202 报的起步阶段是
/// `clear`。生成入口那道门把「有一趟在做」交给判定函数，而且先问计算器、后读那一格——反过来的话，两次读之间
/// 开始的那一趟有可能两样都放行。
#[test]
fn room_reinit_entry_hands_the_ticket_and_the_receipt_to_the_background_run() {
    fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let text = source
            .split_once(signature)
            .unwrap_or_else(|| panic!("{signature} 不在了"))
            .1;
        let end = text
            .find("\n}\r\n")
            .or_else(|| text.find("\n}\n"))
            .unwrap_or(text.len());
        &text[..end]
    }

    let source = include_str!("handlers.rs");
    let entry = function_body(source, "pub async fn rooms_rebuild(");
    let gate = entry
        .find("let Some(ticket) = resident::try_begin_rebuild() else {")
        .expect("占门：占不到就 409");
    let opened = entry
        .find("reinit::ReinitRun::open(reinit::TRIGGER_ROOMS_REBUILD, reinit::ReinitStage::Clear)")
        .expect("占到门就开回执，起步阶段是清理");
    let spawned = entry
        .find("tokio::spawn(run_rooms_rebuild(ticket, receipt));")
        .expect("凭据与回执一起交给后台任务");
    assert!(gate < opened && opened < spawned, "{entry}");
    assert!(
        entry.contains(r#""phase": "clear""#),
        "202 报的起步阶段是 clear: {entry}"
    );

    let door = function_body(
        source,
        "fn require_room_resident_ready() -> Result<(), ApiError> {",
    );
    let calculator = door
        .find("resident::current_for_calculation()")
        .expect("问计算器冻不冻得出来");
    let active = door
        .find("resident::rebuild_in_progress()")
        .expect("读「有一趟重新初始化在做」");
    assert!(
        calculator < active,
        "先问计算器、后读「有一趟在做」: {door}"
    );
    assert!(
        door.contains("room_generation_door("),
        "判定交给纯函数: {door}"
    );
}

/// 生成入口那道房间门的真值表（FR-031）。判定是纯函数，四个输入：本进程算不算房间、有没有一趟重新初始化在做、
/// 进度帧、冻不冻得出计算器。
#[test]
fn room_generation_door_refuses_from_the_trigger_to_the_end_of_the_recompute() {
    use crate::fast_model::room_resident::{RESIDENT_MODEL_UPDATING, ResidentProgress};

    let idle = ResidentProgress::default();
    let loading = || -> Result<(), String> {
        Err(format!(
            "{RESIDENT_MODEL_UPDATING}: room resident model is not ready (loading:mesh-warm)"
        ))
    };
    let blocked = || -> Result<(), String> {
        Err(format!(
            "{RESIDENT_MODEL_UPDATING}: room resident model is not ready (blocked)"
        ))
    };

    // 就绪：放行。
    assert_eq!(
        super::room_generation_door(true, false, &idle, Ok(())),
        Ok(())
    );

    // 装载中 / 未通过：不放，原因照传（与此前的文案一字不差）。
    assert_eq!(
        super::room_generation_door(true, false, &idle, loading()),
        loading()
    );
    assert_eq!(
        super::room_generation_door(true, false, &idle, blocked()),
        blocked()
    );

    // 就绪但逐库重算在飞：不放，文案带阶段与进度。
    let recomputing = ResidentProgress {
        phase: "edge-recompute".to_owned(),
        dbnums_done: 3,
        dbnums_total: 29,
        edge_recompute_in_flight: true,
        ..ResidentProgress::default()
    };
    let refused = super::room_generation_door(true, false, &recomputing, Ok(()))
        .expect_err("逐库重算在飞时不接生成");
    assert!(refused.starts_with(RESIDENT_MODEL_UPDATING), "{refused}");
    assert!(
        refused.contains("逐库重算")
            && refused.contains("阶段 edge-recompute")
            && refused.contains("3/29 个库"),
        "{refused}"
    );

    // 展示帧还停在 edge-recompute、「在飞」已经放下（上一趟走完了）：放行——判据是那一格，不是相位。
    let finished = ResidentProgress {
        edge_recompute_in_flight: false,
        ..recomputing.clone()
    };
    assert_eq!(
        super::room_generation_door(true, false, &finished, Ok(())),
        Ok(())
    );

    // 有一趟重新初始化在做：不放——哪怕此刻计算器冻得出来（占门之后状态被开工前对齐改写成就绪的那一小段）。
    let clearing = ResidentProgress {
        phase: "clear".to_owned(),
        ..ResidentProgress::default()
    };
    let refused = super::room_generation_door(true, true, &clearing, Ok(()))
        .expect_err("重新初始化期间不接生成");
    assert!(refused.starts_with(RESIDENT_MODEL_UPDATING), "{refused}");
    assert!(
        refused.contains("重新初始化") && refused.contains("阶段 clear"),
        "{refused}"
    );

    // 重新初始化在做、计算器也冻不出来（装载中）：说的是重新初始化，带它此刻的阶段与进度。
    let warming = ResidentProgress {
        phase: "mesh-warm".to_owned(),
        meshes_done: 40,
        meshes_total: 100,
        ..ResidentProgress::default()
    };
    let refused = super::room_generation_door(true, true, &warming, loading())
        .expect_err("重新初始化期间不接生成");
    assert!(
        refused.contains("重新初始化") && refused.contains("40/100 个网格"),
        "{refused}"
    );

    // 重新初始化的后半段（逐库重算）：两个判据都立着，说的仍是重新初始化。
    let refused = super::room_generation_door(true, true, &recomputing, Ok(()))
        .expect_err("重新初始化的逐库重算期间不接生成");
    assert!(
        refused.contains("重新初始化") && refused.contains("3/29 个库"),
        "{refused}"
    );

    // 不支持（本进程不算房间）：没有这道门，别的输入是什么都放行。
    assert_eq!(
        super::room_generation_door(false, true, &recomputing, blocked()),
        Ok(())
    );
}

/// 整库生成的两条异步入口也过房间门（FR-031）：只拦重新初始化那一趟——判定仍是 `room_generation_door`，但不问
/// 计算器（装载中 / 未通过不归它管，真值表在上一条：计算器一格传 `Ok(())` 的那几行）。接线上门在各自的范围 /
/// 路由判定之后、建任务之前：永久性的拒绝（范围外 400、「以 database 模型为准」）先于「稍后重试」，被拒时一个任务
/// 都没建。
#[test]
fn whole_library_model_entries_refuse_while_a_room_reinit_is_running() {
    fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let text = source
            .split_once(signature)
            .unwrap_or_else(|| panic!("{signature} 不在了"))
            .1;
        let end = text
            .find("\n}\r\n")
            .or_else(|| text.find("\n}\n"))
            .unwrap_or(text.len());
        &text[..end]
    }

    const DOOR: &str = "require_no_room_reinit_in_progress()?;";

    let source = include_str!("handlers.rs");

    let door = function_body(
        source,
        "fn require_no_room_reinit_in_progress() -> Result<(), ApiError> {",
    );
    assert!(
        door.contains("room_generation_door("),
        "判定交给同一个纯函数: {door}"
    );
    assert!(
        door.contains("resident::rebuild_in_progress()"),
        "读的是「有一趟重新初始化在做」: {door}"
    );
    assert!(
        !door.contains("current_for_calculation"),
        "装载中 / 未通过不归这道门管: {door}"
    );
    assert!(
        door.contains(r#"ApiError::coded(StatusCode::CONFLICT, "updating", message)"#),
        "与按需生成同一个码: {door}"
    );

    // 整库重算：两臂各一道。database 臂在范围判定之后、入队之前；memory 臂在建任务之前。
    let rebuild = function_body(source, "pub async fn dbnum_model_rebuild(");
    let scope = rebuild
        .find("watch_scope::admits(dbnum)")
        .expect("database 臂先判范围");
    let durable = rebuild
        .find("model_rebuild::start(")
        .expect("database 臂把根投进模型协调器");
    let memory = rebuild
        .find("model_dbnum_ensure::start_forced(")
        .expect("memory 臂建整库即时任务");
    let doors: Vec<usize> = rebuild.match_indices(DOOR).map(|(at, _)| at).collect();
    assert_eq!(doors.len(), 2, "两臂各一道门: {rebuild}");
    assert!(
        scope < doors[0] && doors[0] < durable,
        "database 臂：范围 → 门 → 入队: {rebuild}"
    );
    assert!(
        durable < doors[1] && doors[1] < memory,
        "memory 臂：门 → 建任务: {rebuild}"
    );

    // 整库补齐：「以 database 模型为准」的拒绝 → 门 → 建任务。
    let ensure = function_body(source, "pub async fn dbnum_model_ensure(");
    let database = ensure
        .find("if route.is_database()")
        .expect("database 路由先拒，不建任务");
    let door_at = ensure.find(DOOR).expect("整库补齐也过门");
    let start = ensure.find("model_dbnum_ensure::start(").expect("建任务");
    assert!(
        database < door_at && door_at < start,
        "database 拒绝 → 门 → 建任务: {ensure}"
    );
    assert_eq!(ensure.matches(DOOR).count(), 1, "{ensure}");
}

/// 门的文案里那句进度：阶段名，加上这一阶段自己的那一对计数。每一格填了不同的数，拿错一对就会红。
#[test]
fn room_progress_text_names_the_stage_and_its_own_pair_of_counts() {
    use crate::fast_model::room_resident::ResidentProgress;

    let frame = |phase: &str| ResidentProgress {
        phase: phase.to_owned(),
        files_done: 1,
        files_total: 2,
        meshes_done: 3,
        meshes_total: 4,
        panels_done: 5,
        panels_total: 6,
        dbnums_done: 7,
        dbnums_total: 8,
        ..ResidentProgress::default()
    };
    for (phase, expected) in [
        ("clear", "阶段 clear"),
        (
            "source-snapshot",
            "阶段 source-snapshot，已完成 1/2 个设计库文件",
        ),
        ("panel-generate", "阶段 panel-generate，已完成 5/6 块面板"),
        ("mesh-warm", "阶段 mesh-warm，已完成 3/4 个网格"),
        ("edge-recompute", "阶段 edge-recompute，已完成 7/8 个库"),
        ("", "阶段 未知"),
    ] {
        assert_eq!(super::room_progress_text(&frame(phase)), expected);
    }
}
