use crate::model_domain::room_trigger::{room_definition_change_excluding_cache_stamps, room_definition_change_excluding_cache_stamps_with_room_noun, room_definition_change_from_base_nouns_with_room_noun, room_definition_change_from_panel_descendants, room_only_work_item, room_definition_change, room_definition_change_from_base_nouns};
use super::*;

use crate::model_domain::model_update_plan::ModelWorkAction;
use crate::room::resident::RoomReferenceRefresh;
use crate::room::resident::PanelDelta;
use e3d_model::ledger::{ChangeKind, LedgerEntry};

/// 任务表 `room_rebuild` 那行的 `result` 就是回执逐库的那一行，再加 `status` 与 `trigger`
#[test]
fn room_rebuild_task_result_is_the_library_row_plus_status_and_trigger() {
    use crate::store_ops::task_registry::{ TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState, };
    let registry = TaskRegistry::default();
    let done = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
        true,
        "整库重算完成并盖章：根 12、成员边 340".to_string(),
        LibraryRecomputeNumbers { has_model_rows: Some(true), roots: 12, covered: 12, relations: 340, elapsed_ms: 87, },
    );
    let unknown_plan = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
        false,
        "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章".to_string(),
        LibraryRecomputeNumbers { has_model_rows: Some(true),..Default::default() },
    );
    record_room_rebuild_task(&registry, "P", 7997, "rooms_rebuild", &done);
    record_room_rebuild_task(&registry, "P", 8000, "rooms_rebuild", &unknown_plan);
    let rows = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50);
    let row = |dbnum: u32| {
        rows.iter()
            .find(|row| row.dbnum == Some(dbnum))
            .unwrap_or_else(|| panic!("task row for dbnum {dbnum}"))
    };
    assert_eq!(row(7997).state, TaskState::Succeeded);
    assert_eq!(
        row(7997).result,
        Some(serde_json::json!({
            "status": "success",
            "scope": "whole_library",
            "trigger": "rooms_rebuild",
            "dbnum": 7997,
            "stamped": true,
            "detail": "整库重算完成并盖章：根 12、成员边 340",
            "has_model_rows": true,
            "roots": 12,
            "covered": 12,
            "relations": 340,
            "elapsed_ms": 87,
        }))
    );
    assert_eq!(row(8000).state, TaskState::Failed);
    assert_eq!(
        row(8000).result,
        Some(serde_json::json!({
            "status": "failed",
            "scope": "whole_library",
            "trigger": "rooms_rebuild",
            "dbnum": 8000,
            "stamped": false,
            "detail": "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章",
            "has_model_rows": true,
            "roots": 0,
            "covered": 0,
            "relations": 0,
            "elapsed_ms": 0,
        }))
    );
    let early = LibraryRoomRecomputeOutcome { stamped: false, detail: "读不出水位行: timeout".to_string(),..Default::default() };
    let row = serde_json::to_value(early.for_library(6920)).unwrap();
    assert!(row["has_model_rows"].is_null(), "{row}");
    assert_eq!(row["roots"], 0);
}

#[test]
fn the_empty_root_plan_branch_already_knows_the_library_has_model_rows() {
    let body = function_body(include_str!("../recompute.rs"), "async fn recompute_dbnum_room_edges_now_inner(");
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("执行体里找不到 `{needle}`"))
    };
    let unknown_plan = at("if roots.is_empty() && (has_projected || has_durable)");
    assert!(at("numbers.has_model_rows = Some(has_projected || has_rows);") < unknown_plan);
    assert!(at("numbers.has_model_rows = has_projected.then_some(true);") < unknown_plan);
    assert!(at("numbers.roots = roots.len();") < unknown_plan);
    assert_eq!(body.matches("numbers.note_report(&report);").count(), 2);
}

/// 「重新初始化房间模型」的逐库清单：五路来源各自都要贡献，去重后按库号升序。
/// 只拿 MDB 声明（`expected_dbnums`）会漏掉「已经生成过模型、但不在声明里」的库——清边是全表删除，
#[test]
fn room_rebuild_targets_is_the_union_of_every_source_that_can_own_room_edges() {
    let expected = vec![8000u32, 8001];
    let resident: BTreeSet<u32> = [8001u32, 8002].into_iter().collect();
    let registered = vec![(8002u32, "DESI".to_string()), (8003u32, "DESI".to_string())];
    let model_rows = vec![8003u32, 9001];
    let previous = vec![9001u32, 9002];
    let targets = room_rebuild_targets(&expected, &resident, &registered, &model_rows, &previous);
    assert_eq!(
        targets.into_iter().collect::<Vec<u32>>(),
        vec![8000, 8001, 8002, 8003, 9001, 9002],
        "五路并集、去重、升序；集外库（9001 / 9002）必须在内"
    );
}

#[test]
fn room_rebuild_targets_admits_each_source_on_its_own() {
    let empty: BTreeSet<u32> = BTreeSet::new();
    let only = |targets: BTreeSet<u32>, dbnum: u32| {
        assert_eq!(targets.into_iter().collect::<Vec<u32>>(), vec![dbnum], "这一路单独也要把库带进来");
    };
    only(room_rebuild_targets(&[7001], &empty, &[], &[], &[]), 7001);
    only(room_rebuild_targets(&[], &BTreeSet::from([7002u32]), &[], &[], &[]), 7002);
    only(room_rebuild_targets(&[], &empty, &[(7003, "DESI".to_string())], &[], &[]), 7003);
    only(room_rebuild_targets(&[], &empty, &[], &[7004], &[]), 7004);
    only(room_rebuild_targets(&[], &empty, &[], &[], &[7005]), 7005);
}

#[test]
fn room_rebuild_targets_drops_the_empty_and_invalid_dbnum() {
    let empty: BTreeSet<u32> = BTreeSet::new();
    assert!(room_rebuild_targets(&[], &empty, &[], &[], &[]).is_empty());
    assert_eq!(
        room_rebuild_targets(&[0, 7006], &BTreeSet::from([0u32]), &[(0, "DESI".to_string())], &[7006], &[0])
        .into_iter().collect::<Vec<u32>>(),
        vec![7006]
    );
}

/// 2026-11-17 现场：29 个期望集之外另有 17 个库挂着欠账，全是 Meta 库。把它们拉进逐库重算，
/// 根清单必为空 → 命中「空清单不盖章」的拦截 → 整轮 `all_ok` 永假、`room_update_record`
#[test]
fn room_rebuild_targets_skips_meta_libraries_from_the_watermark_route() {
    let empty: BTreeSet<u32> = BTreeSet::new();
    let registered = vec![
        (5100u32, "DICT".to_string()),
        (8189, "MISC".to_string()),
        (8190, "COMM".to_string()),
        (8191, "SYST".to_string()),
        (9001, "GLB".to_string()),
        (8000, "DESI".to_string()),
    ];
    assert_eq!(
        room_rebuild_targets(&[], &empty, &registered, &[], &[]).into_iter().collect::<Vec<u32>>(),
        vec![8000],
        "水位这一路只收有模型半边的库"
    );
    assert_eq!(
        room_rebuild_targets(&[8191], &empty, &registered, &[], &[]).into_iter().collect::<Vec<u32>>(),
        vec![8000, 8191]
    );
}

/// 「已经生成过模型」的持久证据按库去重、两张表取并集、空库行（`dbnum = NONE`）不算。
/// 这一路是「重新初始化房间模型」兜住集外库的唯一依据：它读错形状就等于那些库的边被
#[tokio::test]
async fn dbnums_with_model_rows_unions_both_tables_and_skips_empty_rows() {
    let db = surrealdb::engine::any::connect("mem://")
        .await.expect("isolated mem database");
    db.use_ns("room_recompute").use_db("model_rows").await.expect("fixture ns/db");
    db.query(
        "CREATE inst_relate:a SET dbnum = 8000; \
         CREATE inst_relate:b SET dbnum = 8000; \
         CREATE inst_relate:c SET dbnum = 8001; \
         CREATE inst_relate:empty SET dbnum = NONE; \
         CREATE tubi_relate:t SET dbnum = 8001; \
         CREATE tubi_relate:u SET dbnum = 9002;",
    )
    .await.expect("fixture transport").check().expect("fixture statements");
    let dbnums = dbnums_with_model_rows_on(&db).await.expect("enumeration succeeds");
    assert_eq!(dbnums, vec![8000, 8001, 9002], "两张表取并集、按库去重、升序；dbnum 为 NONE 的行不算");
}

/// 纯函数接收 `Option<&str>`，不在多线程 `cargo test` 里 `set_var` / `remove_var` 改进程环境变量。
#[test]
fn debt_sweep_knobs_default_and_override() {
    assert_eq!(debt_sweep_interval_from(None), std::time::Duration::from_secs(60));
    assert_eq!(debt_sweep_dbnums_per_tick_from(None), 2);
    assert_eq!(debt_sweep_interval_from(Some(" 15 ")), std::time::Duration::from_secs(15));
    assert_eq!(debt_sweep_dbnums_per_tick_from(Some(" 5 ")), 5);
    for bad in ["", "   ", "0", "-3", "abc"] {
        assert_eq!(debt_sweep_interval_from(Some(bad)), std::time::Duration::from_secs(60), "bad interval={bad:?}");
        assert_eq!(debt_sweep_dbnums_per_tick_from(Some(bad)), 2, "bad per_tick={bad:?}");
    }
}

#[test]
fn debt_sweep_health_reports_never_ran() {
    let health = debt_sweep_health();
    assert_eq!(health["in_flight"], serde_json::json!(false));
    assert_eq!(health["last_tick_at"], serde_json::Value::Null);
    assert_eq!(health["last_swept"], serde_json::json!([]));
    assert_eq!(health["skipped"], serde_json::json!("还没跑过"));
    assert_eq!(health["last_panic"], serde_json::Value::Null);
    assert_eq!(health["failures"], serde_json::json!({}));
}

#[tokio::test]
async fn debt_sweep_reaches_trailing_libraries_when_leading_ones_keep_failing() {
    use crate::store_ops::task_registry::TaskRegistry;
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let mut owed = vec![
        (8880, "欠一次整库重算".to_string()),
        (8881, "欠一次整库重算".to_string()),
        (8882, "欠一次整库重算".to_string()),
        (8883, "欠一次整库重算".to_string()),
    ];
    let tick1 = sweep_candidates_with(&state, &registry, "P", Some(owed.clone()), 2, |dbnum| async move {
        LibraryRoomRecomputeOutcome::whole_library(dbnum >= 8882, format!("dbnum={dbnum} 根清单取不出"))
    })
    .await;
    let attempted1: Vec<u32> = tick1
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(attempted1, vec![8880, 8881]);
    let tick2 = sweep_candidates_with(&state, &registry, "P", Some(owed.clone()), 2, |dbnum| async move {
        LibraryRoomRecomputeOutcome::whole_library(
            dbnum >= 8882,
            if dbnum >= 8882 {
                "整库重算完成并盖章".to_string()
            } else {
                format!("dbnum={dbnum} 根清单取不出")
            },
        )
    })
    .await;
    let attempted2: Vec<(u32, String)> = tick2
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| {
            (item["dbnum"].as_u64().unwrap() as u32, item["verdict"].as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(attempted2, vec![(8882, "盖上了".to_string()), (8883, "盖上了".to_string()),], "前排坏库不得饿死后排好库: {:?}", tick2.swept);
    owed.retain(|(dbnum, _)| *dbnum < 8882);
    let tick3 = sweep_candidates_with(&state, &registry, "P", Some(owed), 2, |dbnum| async move {
        LibraryRoomRecomputeOutcome::whole_library(false, format!("dbnum={dbnum} 根清单取不出"))
    })
    .await;
    let attempted3: Vec<u32> = tick3
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(attempted3, vec![8880, 8881], "退避到期后坏库照常重试");
}

/// 问题 1b：有任务在飞（`try_lock_dbnum_task` 拿不到）被跳过的库不占每拍的 `limit` 名额。
#[tokio::test]
async fn debt_sweep_skipped_in_flight_libraries_do_not_consume_tick_limit() {
    use crate::store_ops::task_registry::TaskRegistry;
    let _held_a = crate::runtime_exec::batch_worker::lock_dbnum_task(8884).await;
    let _held_b = crate::runtime_exec::batch_worker::lock_dbnum_task(8885).await;
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let owed = vec![
        (8884, "欠一次".to_string()),
        (8885, "欠一次".to_string()),
        (8890, "欠一次".to_string()),
        (8891, "欠一次".to_string()),
        (8892, "欠一次".to_string()),
    ];
    let outcome = sweep_candidates_with(&state, &registry, "P", Some(owed), 2, |_dbnum| async {
        LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章".to_string())
    })
    .await;
    let skipped: Vec<u32> = outcome
        .swept
        .iter()
        .filter(|item| item["scope"] == "skipped")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    let whole_lib: Vec<u32> = outcome
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(skipped, vec![8884, 8885], "被锁住的库记 skipped");
    assert_eq!(whole_lib, vec![8890, 8891], "跳过的库不占名额，真正重算满 2 个才停");
}

#[tokio::test]
async fn debt_sweep_deduplicates_repeated_identical_failures_in_task_registry_and_exposes_health()
 {
    use crate::store_ops::task_registry::{ TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState, };
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let book = std::sync::Mutex::new(default_debt_sweep_book());
    run_sweep_tick_in(
        &book,
        &state,
        sweep_candidates_with(
            &state,
            &registry,
            "P",
            Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
            2,
            |_| async {
                LibraryRoomRecomputeOutcome::whole_library(false, "读不出水位行: timeout".to_string())
            },
        ),
    )
    .await;
    assert_eq!(registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(), 1);
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 1);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 0);
    }

    run_sweep_tick_in(
        &book,
        &state,
        sweep_candidates_with(
            &state,
            &registry,
            "P",
            Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
            2,
            |_| async {
                LibraryRoomRecomputeOutcome::whole_library(false, "读不出水位行: timeout".to_string())
            },
        ),
    )
    .await;
    assert_eq!(registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(), 1, "同一欠账状态下同样原因连续失败不得重复写任务行");
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 2);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 1);
    }

    for _ in 0..2 {
        run_sweep_tick_in(
            &book,
            &state,
            sweep_candidates_with(
                &state,
                &registry,
                "P",
                Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                2,
                |_| async {
                    LibraryRoomRecomputeOutcome::whole_library(false, "根清单取不出: missing file".to_string())
                },
            ),
        )
        .await;
    }
    assert_eq!(registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(), 2, "失败原因变化时要补记一条新任务行");
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 3);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 2);
    }

    for _ in 0..3 {
        run_sweep_tick_in(
            &book,
            &state,
            sweep_candidates_with(
                &state,
                &registry,
                "P",
                Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                2,
                |_| async {
                    LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章：根 3、成员边 5".to_string())
                },
            ),
        )
        .await;
    }
    let rows = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50);
    assert_eq!(rows.len(), 3, "恢复成功时写成功任务行");
    assert_eq!(rows[0].state, TaskState::Succeeded);
    let snap = book.lock().unwrap().clone();
    assert_eq!(
        snap["failures"],
        serde_json::json!({}),
        "恢复后失败退避账清零"
    );
}

#[tokio::test]
async fn debt_sweep_recovers_after_single_tick_panic_and_resets_in_flight() {
    use crate::store_ops::task_registry::TaskRegistry;
    let book = std::sync::Mutex::new(default_debt_sweep_book());
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    run_sweep_tick_in(&book, &state, async {
        assert_eq!(book.lock().unwrap()["in_flight"], serde_json::json!(true), "进入单拍时守卫应立起 in_flight");
        panic!("模拟单拍意外炸掉");
    })
    .await;
    let after_panic = book.lock().unwrap().clone();
    assert_eq!(after_panic["in_flight"], serde_json::json!(false), "panic 展开后守卫必须复位 in_flight");
    assert!(
        after_panic["skipped"]
            .as_str()
            .is_some_and(|s| s.contains("模拟单拍意外炸掉")),
        "skipped 留痕: {after_panic}"
    );
    assert_eq!(after_panic["last_panic"]["message"], serde_json::json!("模拟单拍意外炸掉"));
    run_sweep_tick_in(
        &book,
        &state,
        sweep_candidates_with(
            &state,
            &registry,
            "P",
            Some(vec![(6921, "欠一次".to_string())]),
            2,
            |_| async {
                LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章".to_string())
            },
        ),
    )
    .await;
    let after_next = book.lock().unwrap().clone();
    assert_eq!(after_next["in_flight"], serde_json::json!(false));
    assert_eq!(after_next["skipped"], serde_json::Value::Null);
    assert_eq!(after_next["last_swept"][0]["dbnum"], serde_json::json!(6921));
    assert_eq!(after_next["last_swept"][0]["verdict"], serde_json::json!("盖上了"));
    assert_eq!(after_next["last_panic"]["message"], serde_json::json!("模拟单拍意外炸掉"), "曾发生过的 panic 在 last_panic 留痕不静默抹掉");
}

/// 顺手第 1 项与第 4 项：共用欠账评估纯函数行为一致，且整库重算入口统一串行拿 `lock_dbnum_task`。
#[test]
fn evaluate_alignment_debt_splits_scope_and_recompute_locks_dbnum_task() {
    use crate::store_ops::dbnum_state::DbnumState;
    let snapshot = evaluate_alignment_debt(
        "gen-now",
        Some(BTreeSet::from([7001, 7002, 7003])),
        vec![
            DbnumState { dbnum: 7001, model_room_generation: Some("gen-now".into()),..Default::default() },
            DbnumState { dbnum: 7002, model_room_generation: Some("gen-old".into()),..Default::default() },
            // 期望集外代号旧：进 outside_scope
            DbnumState { dbnum: 7999, model_room_generation: Some("gen-old".into()),..Default::default() },
        ],
        |_| Vec::new(),
    );
    let in_scope: Vec<u32> = snapshot.owed_in_scope.iter().map(|d| d.dbnum).collect();
    let outside: Vec<u32> = snapshot
        .owed_outside_scope
        .iter()
        .map(|d| d.dbnum)
        .collect();
    assert_eq!(in_scope, vec![7002, 7003]);
    assert_eq!(outside, vec![7999]);
    let source = include_str!("../recompute.rs");
    let entry_body = function_body(source, "pub(crate) async fn recompute_dbnum_room_edges_now(");
    assert!(
        entry_body.contains("lock_dbnum_task(dbnum).await"),
        "startup_alignment / startup_full_init / rooms_rebuild 共用的整库重算入口必须持库任务锁: {entry_body}"
    );
    let targeted_startup = source
        .split_once("async fn apply_targeted_room_update_for_dbnum(")
        .expect("startup targeted updater")
        .1.split_once("pub(crate) async fn run_startup_room_check(").expect("end of startup targeted updater").0;
    let lock_pos = targeted_startup.find("lock_dbnum_task(dbnum).await").expect("启动针对性房间增量写本库前也要持库任务锁");
    let write_pos = targeted_startup.find("recompute_dbnum_room_edges(").expect("targeted write");
    assert!(lock_pos < write_pos);
}

/// `owed_outside_scope` 被这些假欠账占满，真正欠账的设计库看不出来。
#[test]
fn evaluate_alignment_debt_never_owes_for_meta_libraries() {
    use crate::store_ops::dbnum_state::DbnumState;
    let meta = |dbnum: u32, db_type: &str| DbnumState {
        dbnum,
        db_type: db_type.to_string(),
        model_room_generation: None,
        ..Default::default()
    };
    let snapshot = evaluate_alignment_debt(
        "gen-now",
        Some(BTreeSet::from([8000])),
        vec![
            meta(5100, "DICT"),
            meta(8189, "MISC"),
            meta(8190, "COMM"),
            meta(8191, "SYST"),
            DbnumState {
                dbnum: 8000,
                db_type: "DESI".into(),
                model_room_generation: Some("gen-old".into()),
                ..Default::default()
            },
        ],
        |_| Vec::new(),
    );
    let in_scope: Vec<u32> = snapshot.owed_in_scope.iter().map(|d| d.dbnum).collect();
    let outside: Vec<u32> = snapshot
        .owed_outside_scope
        .iter()
        .map(|d| d.dbnum)
        .collect();
    assert_eq!(in_scope, vec![8000], "设计库照常点名");
    assert!(outside.is_empty(), "Meta 库没有房间边可算，不许进欠账名单: {outside:?}");
}

#[test]
fn debt_sweep_guards_skip_when_paused_or_edge_recompute_in_flight() {
    assert_eq!(sweep_guard_skip_reason(false, false, false), None);
    assert_eq!(sweep_guard_skip_reason(true, false, false), Some("队列处于暂停状态"));
    assert_eq!(sweep_guard_skip_reason(false, true, false), Some("整库房间重建在飞"));
    assert_eq!(sweep_guard_skip_reason(false, false, true), Some("整库房间重建在飞"));
    assert_eq!(sweep_guard_skip_reason(true, true, true), Some("队列处于暂停状态"));
    trigger_immediate_debt_sweep();
    assert_eq!(debt_sweep_health()["skipped"], serde_json::json!("还没跑过"));
}

#[tokio::test]
async fn sweep_candidates_stops_early_when_rebuild_starts_mid_tick() {
    use crate::store_ops::task_registry::TaskRegistry;
    use std::sync::atomic::{AtomicBool, Ordering};
    let registry = TaskRegistry::default();
    // 库号与 8910（停放命中用例）错开：并行时两条都会对库加 `try_lock_dbnum_task`，
    // 撞号会让这里跳过首库、改试下一库。
    let owed = vec![
        (8920, "欠重算".to_string()),
        (8921, "欠重算".to_string()),
    ];
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let stop = AtomicBool::new(false);
    let mut attempted_dbnums = Vec::new();
    let tick = sweep_candidates_prioritized_until(
        &state,
        &registry,
        "test",
        Some(owed),
        2,
        |_| false,
        || stop.load(Ordering::Acquire),
        |dbnum| {
            attempted_dbnums.push(dbnum);
            stop.store(true, Ordering::Release);
            async { LibraryRoomRecomputeOutcome::whole_library(true, "ok".into()) }
        },
    )
    .await;
    assert_eq!(attempted_dbnums, vec![8920]);
    assert_eq!(tick.swept.len(), 1);
    assert!(!tick.continue_immediately);
    assert!(state.lock().unwrap().failures.is_empty());
}

#[tokio::test]
async fn wait_for_debt_sweep_idle_waits_for_active_tick_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let guard = DEBT_SWEEP_TICK_LOCK.lock().await;
    let entered = std::sync::Arc::new(AtomicBool::new(false));
    let entered_flag = entered.clone();
    let waiter = tokio::spawn(async move {
        wait_for_debt_sweep_idle().await;
        entered_flag.store(true, Ordering::Release);
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!entered.load(Ordering::Acquire), "清扫 tick 未结束前不得放行重建");
    drop(guard);
    waiter.await.expect("waiter task finishes");
    assert!(entered.load(Ordering::Acquire));
}

#[tokio::test]
async fn debt_sweep_prioritizes_parked_hits_and_continues_while_candidates_remain() {
    use crate::store_ops::task_registry::TaskRegistry;
    let registry = TaskRegistry::default();
    // dbnum 段与 `debt_sweep_skipped_in_flight_libraries_do_not_consume_tick_limit`（8884/8885/
    // 8890–8892）错开：两条测试并行跑时都会对库加 `try_lock_dbnum_task`，共用一个库号就会
    let owed: Vec<(u32, String)> = [8900, 8901, 8902, 8903]
        .into_iter()
        .map(|dbnum| (dbnum, "欠一次整库重算".to_string()))
        .collect();
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let tick = sweep_candidates_prioritized(
        &state,
        &registry,
        "P",
        Some(owed.clone()),
        2,
        |dbnum| dbnum == 8903,
        |dbnum| async move {
            LibraryRoomRecomputeOutcome::whole_library(false, format!("dbnum={dbnum} 根清单取不出"))
        },
    )
    .await;
    let attempted: Vec<u32> = tick
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(attempted, vec![8903, 8900]);
    assert!(tick.continue_immediately);
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let tick = sweep_candidates_prioritized(
        &state,
        &registry,
        "P",
        Some(owed[..2].to_vec()),
        2,
        |_| false,
        |_dbnum| async {
            LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章".to_string())
        },
    )
    .await;
    assert!(!tick.continue_immediately);
}

#[test]
fn debt_sweep_plans_targeted_from_parked_and_swaps_and_falls_back_on_broken_chain_or_unaccounted_stray()
{
    let swap_g1_g2 = PanelSwap { from_generation: "g1".to_string(), to_generation: "g2".to_string(), panels: moved_panel(), };
    let parked_g1_g2 = parked("g1", "g2", 7998, &[40600]);
    let alignment = DurableAlignment {
        library: Some("g1".to_string()),
        resident: "g2".to_string(),
        stray: Vec::new(),
        stray_written_here: Vec::new(),
    };
    match plan_debt_sweep_scope(&alignment, &[swap_g1_g2.clone()], &[parked_g1_g2.clone()], &[])
    {
        RoomRecomputeScope::Targeted {
            swaps,
            parked,
            stale_roots,
            generation,
        } => {
            assert!(swaps.is_empty(), "同两代停放段优先于换代段");
            assert_eq!(parked.len(), 1);
            assert!(stale_roots.is_empty());
            assert_eq!(generation, "g2");
        }
        other => panic!("有停放段应走 Targeted: {other:?}"),
    }

    match plan_debt_sweep_scope(&alignment, &[swap_g1_g2.clone()], &[], &[]) {
        RoomRecomputeScope::Targeted {
            swaps,
            parked,
            generation,
            ..
        } => {
            assert_eq!(swaps.len(), 1);
            assert!(parked.is_empty());
            assert_eq!(generation, "g2");
        }
        other => panic!("账本接得通应走 Targeted: {other:?}"),
    }

    assert_eq!(plan_debt_sweep_scope(&alignment, &[], &[], &[]), RoomRecomputeScope::WholeLibrary);
    let stray_alignment = DurableAlignment {
        library: Some("g1".to_string()),
        resident: "g2".to_string(),
        stray: vec!["g-pre-restart".to_string()],
        stray_written_here: Vec::new(),
    };
    assert_eq!(
        plan_debt_sweep_scope(&stray_alignment, &[swap_g1_g2], &[parked_g1_g2], &[]),
        RoomRecomputeScope::WholeLibrary
    );
}

#[test]
fn task_and_sweep_only_count_generations_on_the_selected_chain() {
    let mut behind = alignment(Some("g1"), "g3");
    behind.stray = vec!["g2".into()];
    let swaps = [swap("g1", "g2", moved_panel()), swap("g2", "g3", moved_panel())];
    // 停放段优先，直接到 g3 时不能把未选中账本分支里的 g2 算作已覆盖。
    let shortcut = [parked("g1", "g3", 7_997, &[11])];
    for parked in [&shortcut[..], &[]] {
        let request = TaskRoomAdmission::for_alignment(&behind)
            .with_swaps(&swaps)
            .with_parked(parked)
            .into_request(&[], None)
            .unwrap();
        assert_eq!(request.scope, plan_debt_sweep_scope(&behind, &swaps, parked, &[]));
        if parked.is_empty() {
            assert!(matches!(request.scope, RoomRecomputeScope::Targeted { .. }));
            assert!(!request.reason.contains("既不在准入链上"));
        } else {
            assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
            assert!(request.reason.contains("（g2）既不在准入链上"));
        }
    }
}

/// 方案 S（issue #153）：清扫器定向结果在 `/health.room_build.debt_sweep.last_swept` 报
/// `scope: "targeted"`、重算根数与耗时，在任务表 `room_rebuild` 记 `scope: "dbnum_targeted"`。
#[tokio::test]
async fn debt_sweep_records_targeted_scope_roots_and_task_payload() {
    use crate::store_ops::task_registry::{TASK_KIND_ROOM_REBUILD, TaskRegistry};
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let owed = vec![(8910, "代号 g1 ≠ g2".to_string())];
    let outcome = sweep_candidates_prioritized(
        &state,
        &registry,
        "P",
        Some(owed),
        2,
        |dbnum| dbnum == 8910,
        |_dbnum| async {
            LibraryRoomRecomputeOutcome::targeted(true, "定向重算完成并盖章：根 1/1、成员边 0，耗时 12ms".to_string(), Some(1), Some(12))
        },
    )
    .await;
    assert_eq!(outcome.swept.len(), 1);
    assert_eq!(outcome.swept[0]["dbnum"], serde_json::json!(8910));
    assert_eq!(outcome.swept[0]["scope"], serde_json::json!("targeted"));
    assert_eq!(outcome.swept[0]["recomputed_roots"], serde_json::json!(1));
    assert_eq!(outcome.swept[0]["elapsed_ms"], serde_json::json!(12));
    assert_eq!(outcome.swept[0]["verdict"], serde_json::json!("盖上了"));
    let tasks = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 10);
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0].detail.as_ref().and_then(|d| d.get("scope")),
        Some(&serde_json::json!("dbnum_targeted"))
    );
    assert_eq!(
        tasks[0]
            .result
            .as_ref()
            .and_then(|r| r.get("scope")),
        Some(&serde_json::json!("targeted"))
    );
}

/// 方案 S 源码钉（issue #153）：`sweep_once` 走 `recompute_dbnum_room_edges_for_debt_sweep`；
/// 成功盖章后只清消费过的停放段（`clear_consumed`），定不了退 `recompute_dbnum_room_edges_untracked`。
#[test]
fn debt_sweep_targeted_execution_shares_core_and_clears_only_consumed_parked_after_stamp() {
    let source = include_str!("../recompute.rs");
    let sweep = function_body(
        source,
        "async fn sweep_once(\n    increment: &dyn crate::model::batch_queue::BatchQueue,\n) -> SweepOutcome {",
    );
    assert!(sweep.contains("recompute_dbnum_room_edges_for_debt_sweep"), "sweep_once 必须接入方案 S 的定向优先执行体: {sweep}");
    let body = function_body(
        source,
        "async fn recompute_dbnum_room_edges_for_debt_sweep(dbnum: u32) -> LibraryRoomRecomputeOutcome {",
    );
    let plan = body.find("plan_debt_sweep_scope(&alignment, &swaps, &parked, &acked)").expect("先按共用准入纯函数判范围");
    let targeted = body.find("recompute_targeted_for_library(").expect("定向调用共享核心");
    let stamp = body
        .find("stamp_dbnum_room_generation(dbnum, &generation, \"定向\")")
        .expect("定向成功后盖章");
    let clear = body.find("reverse::clear_consumed(dbnum, &used_parked)").expect("盖章后只清消费过的停放段");
    let fallback = body.find("TargetedRecomputeOutcome::FallbackToWholeLibrary").expect("定不了退整库分支");
    assert!(
        plan < targeted && targeted < stamp && stamp < clear && clear < fallback,
        "准入 → 定向核心 → 盖章 → 只清消费过的停放段 → 定不了退整库，顺序不能乱: {body}"
    );
    assert!(body[fallback..].contains("recompute_dbnum_room_edges_untracked(dbnum)"), "FallbackToWholeLibrary 必须退整库兜底");
    assert!(!body.contains("reverse::clear("), "定向路径不许整槽清停放物（并发新停进来的要留着）");
}

fn entry(noun: &str, kind: ChangeKind, id: u32) -> LedgerEntry {
    LedgerEntry {
        refno: RefNo::new(24383, id),
        noun: noun.into(),
        kind,
        detail: String::new(),
        preempted_by: None,
        placement_changed: false,
    }
}

/// 房间定义族任一 noun、任一种改动都触发；别的 noun 不触发；读不出的条目不算。
#[test]
fn a_change_to_any_room_definition_noun_triggers_and_nothing_else_does() {
    assert!(room_definition_change(&[]).is_none());
    assert!(
        room_definition_change(&[
            entry("BRAN", ChangeKind::AttributesModified, 1),
            entry("EQUI", ChangeKind::Reparented, 2),
            entry("ZONE", ChangeKind::MembersChanged, 3),
        ])
        .is_none(),
        "构件 / 容器变了是逐根路径的事，不是房间定义"
    );
    assert!(room_definition_change(&[entry("?", ChangeKind::Unresolved, 4)]).is_none(), "连是什么都读不出的条目不算");
    for (noun, kind) in [
        ("PANE", ChangeKind::AttributesModified),
        ("pane", ChangeKind::Created),
        ("FRMW", ChangeKind::AttributesModified),
        ("SBFR", ChangeKind::Reparented),
        ("CWALL", ChangeKind::MembersChanged),
        ("CFLOOR", ChangeKind::Deleted),
    ] {
        let reason = room_definition_change(&[entry("BRAN", ChangeKind::AttributesModified, 1), entry(noun, kind, 7),])
        .unwrap_or_else(|| panic!("{noun} {kind:?} 必须触发"));
        assert!(reason.contains(&noun.to_ascii_uppercase()) && reason.contains("24383/7"), "{reason}");
    }
}

#[test]
fn the_reason_names_a_bounded_sample() {
    let entries: Vec<_> = (0..8)
        .map(|id| entry("PANE", ChangeKind::AttributesModified, id))
        .collect();
    let reason = room_definition_change(&entries).unwrap();
    assert!(reason.starts_with("8 个房间定义族元素变了，例如 "), "{reason}");
    assert_eq!(reason.matches("PANE 24383/").count(), 5, "{reason}");
}

#[test]
fn the_room_only_item_targets_the_library_not_a_root() {
    let item = room_only_work_item(7997, "DESI", 163);
    assert_eq!(item.action, ModelWorkAction::RoomOnly);
    assert_eq!(item.target_refno, "dbnum=7997");
    assert_eq!((item.dbnum, item.source_end_sesno), (7997, 163));
    assert!(item.noun.is_empty());
    assert!(!item.action.is_room_recalc(), "它要随 side_actions 交给任务，不能被 `is_room_recalc` 那道旧过滤拦下");
}

/// 源码钉（d-819 / ADR-073 D13 / 源码钉 17）：接线的三处各在其位——规划器从账本判房间定义族并排
fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
    let body = source.split_once(start).expect("function start").1;
    let end = body
        .find("\n}\r\n")
        .or_else(|| body.find("\n}\n"))
        .expect("function end");
    &body[..end]
}

#[test]
fn the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end() {
    let body = function_body(
        include_str!("../../model/window_root_plan.rs"),
        "pub(crate) async fn build_model_update_plan_from_window(",
    );
    assert!(
        body.contains("room_definition_change_excluding_cache_stamps(")
            && body.contains("sources.plan.ledger.entries()")
            && body.contains("&sources.cache_stamp_refnos"),
        "规划器从本窗账本判房间定义族（过滤纯缓存戳属性）: {body}"
    );
    assert!(body.contains("room_only_work_item("), "排 RoomOnly 工作项");
    let worker = concat!(
        include_str!("../../runtime_exec/task_context.rs"),
        "\n",
        include_str!("../../runtime_exec/increment_host.rs"),
        "\n",
        include_str!("../../../crates/aios-increment/src/failure.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker/runner.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker.rs"),
    );
    let executor = worker
        .split_once("async fn execute_frozen_batch_body(")
        .expect("执行体").1.split_once("fn batch_regen_is_allowed(").expect("执行体边界").0;
    assert!(executor.contains("admission.into_request("), "执行体把「要不要整库重算」交出去: {executor}");
    // 从冻好的那台取（`rooms.generation()`，H1 2026-09-19），不另读生命周期——准入链的终点与收尾定向重算用的
    for (label, body) in [
        ("批次执行体", executor),
        ("ModelOnly 执行体", function_body(worker, "async fn execute_model_only_body(")),
    ] {
        let refresh = body
            .find("refresh_reference_at(job.dbnum,")
            .unwrap_or_else(|| panic!("{label}: 开工前对齐"));
        let frozen = body
            .find("TaskRoomCalculator::freeze()")
            .unwrap_or_else(|| panic!("{label}: 一任务一台，对齐之后冻一次"));
        let prepare = body
            .find("TaskRoomAdmission::prepare(job.dbnum, &rooms)")
            .unwrap_or_else(|| panic!("{label}: 冻好计算器之后用同一台准备准入快照: {body}"));
        let request = body
            .find("admission.into_request(&side_actions, ")
            .unwrap_or_else(|| panic!("{label}: 任务主体之后用掉准入快照: {body}"));
        assert!(
            refresh < frozen && frozen < prepare && prepare < request,
            "{label}: 对齐 → 冻计算器 → 开工采集准入 → 收尾判决，顺序不能乱"
        );
        assert!(body.contains("room_calculator: rooms.frozen().cloned(),"), "{label}: 冻的那台随回执交给收尾段，定向重算复用它（H1）: {body}");
        assert!(!body.contains("resident_room_generation()"), "{label}: 常驻代号只从冻好的那台取，不另读生命周期（H1）");
    }
    // `side_actions` 进来，这里此前硬编码 `room_recompute: None`，停机期间的 PANE 改动被静默吃掉。
    let model_only = function_body(worker, "async fn execute_model_only_body(");
    assert!(
        model_only.contains("admission.into_request(&side_actions, Some(&room_reference))"),
        "ModelOnly 执行体也要把「要不要整库重算」交出去（三条触发都带上）: {model_only}"
    );
    // 规划失败的早退（模型半边没跑）仍是 `None`；跑完的那一份回执必须接住上面那句的结果。
    assert_eq!(model_only.matches("room_recompute: None").count(), 1, "只有规划失败的早退才硬编码不重算: {model_only}");
    assert!(model_only.contains("job.requests_full_model()"), "整库重排（起点 0）每一根都刚算过，不再空转一遍: {model_only}");
    let tail = worker
        .split_once("let flush = if result.model_phase.awaits_durable(&job.db_type)")
        .expect("DESI durable 栅栏")
        .1
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("收尾那一笔").0;
    let flush = tail.find("await_units_durable(").expect("先等刷盘");
    let rooms = tail.find("run_room_recompute(").expect("房间重算（定向 / 整库）在收尾段，带着 T 好对 DbSet@T 的根清单自证覆盖面");
    let outcome = tail.find("model_outcome_of(flush").expect("模型收尾判决");
    assert!(flush < rooms && rooms < outcome, "刷盘之后、模型收尾判决之前: {tail}");
    assert!(
        tail.contains("let task_rooms = result.room_calculator.clone();")
            && tail.contains("task_rooms.as_ref(),")
            && tail.contains("file_latest_sesno,"),
        "分派带着本任务开工冻的那台计算器（定向复用它，H1）与 T: {tail}"
    );
    assert!(tail.contains("Some(request) if flush.all_acked()"), "刷盘没齐就不跑（那批根已判死）: {tail}");
    assert!(tail.contains("outcome.all_roots_ok = false"), "算不齐扣 all_roots_ok、水位不盖: {tail}");
    assert!(
        tail.contains("RoomRecomputeVerdict::library_generation")
            && tail.contains("RoomRecomputeVerdict::rooms_ok"),
        "收尾要分开问两句：算齐了没有（水位）、覆盖整库了没有、对齐到哪一代（对齐代号）: {tail}"
    );
    let manual = include_str!("../../runtime_exec/manual_update.rs");
    assert!(manual.contains("&& !item.action.is_room_recalc()"), "side_actions 的过滤只拦 RoomRecalc*，RoomOnly 经它交给任务");
}

fn alignment(library: Option<&str>, resident: &str) -> DurableAlignment {
    DurableAlignment {
        library: library.map(str::to_owned),
        resident: resident.to_owned(),
        stray: Vec::new(),
        stray_written_here: Vec::new(),
    }
}

/// 三条触发各自成句，都没有就是 `None`；代号没变的重建不触发。
#[test]
fn a_task_recomputes_rooms_on_either_trigger() {
    let item = room_only_work_item(7997, "DESI", 163);
    assert!(TaskRoomAdmission::disabled()
        .into_request(&[], None).is_none());
    assert!(
        TaskRoomAdmission::disabled()
            .into_request(&[], Some(&RoomReferenceRefresh::Rebuilt {
                previous_key: Some("a".into()),
                key: "b".into(),
                generation_changed: false,
                generation: "g".into(),
                previous_generation: Some("g".into()),
                diff: None,
                panels: None,
                elapsed_ms: 1,
            }))
            .is_none(),
        "文件前进但房间 / 面板没变：代号不变，不重算"
    );
    assert!(
        TaskRoomAdmission::for_alignment(&alignment(Some("g"), "g"))
            .into_request(&[], Some(&RoomReferenceRefresh::Unchanged { key: "a".into() }))
            .is_none(),
        "库上与常驻同一代：不欠"
    );
    let planned = TaskRoomAdmission::disabled()
        .into_request(std::slice::from_ref(&item), None).unwrap();
    assert!(planned.reason.contains("房间定义族"), "{planned:?}");
    assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
    let swapped = TaskRoomAdmission::disabled()
        .into_request(&[], Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: None,
            key: "b".into(),
            generation_changed: true,
            generation: "b-gen".into(),
            previous_generation: None,
            diff: Some("removed=1 recalc=0".into()),
            panels: None,
            elapsed_ms: 1,
        }))
        .unwrap();
    assert!(swapped.reason.contains("换了房间代号") && swapped.reason.contains("removed=1"), "{swapped:?}");
    let owed = TaskRoomAdmission::for_alignment(&alignment(Some("old"), "new"))
        .into_request(&[], None).unwrap();
    assert!(owed.reason.contains("old ≠ 此刻常驻代号 new"), "{owed:?}");
    assert_eq!(owed.scope, RoomRecomputeScope::WholeLibrary);
    let all = TaskRoomAdmission::for_alignment(&alignment(None, "new"))
        .into_request(std::slice::from_ref(&item), Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: None,
            key: "b".into(),
            generation_changed: true,
            generation: "new".into(),
            previous_generation: None,
            diff: None,
            panels: None,
            elapsed_ms: 1,
        }))
        .unwrap();
    assert_eq!(all.reason.matches("；").count(), 2, "三条触发合成一句: {all:?}");
}

fn swap(from: &str, to: &str, panels: PanelDelta) -> PanelSwap {
    PanelSwap { from_generation: from.into(), to_generation: to.into(), panels, }
}

fn moved_panel() -> PanelDelta {
    use crate::room::resident::{PanelBounds, PanelMove};
    use aios_core::{RefU64, RefnoEnum};
    PanelDelta {
        recalc: vec![PanelMove {
            panel: RefnoEnum::from(RefU64::from_two_nums(24381, 7)),
            old: Some(PanelBounds([[0.0; 3], [1.0; 3]])),
            new: Some(PanelBounds([[5.0; 3], [6.0; 3]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    }
}

#[test]
fn a_task_goes_targeted_only_when_the_ledger_explains_the_librarys_whole_debt() {
    let delta = moved_panel();
    let own = swap("g1", "g2", delta.clone());
    let targeted = RoomRecomputeScope::Targeted {
        swaps: vec![own.clone()],
        parked: Vec::new(),
        stale_roots: Vec::new(),
        generation: "g2".into(),
    };
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[own.clone()], &[], &[]),
        targeted,
        "库上 g1、冻 g2、账本 g1 → g2：定向，带着这一段的面板变化"
    );
    assert_eq!(targeted.targeted_generation(), Some("g2"), "准入链的终点就是冻的那一代");
    assert_eq!(RoomRecomputeScope::WholeLibrary.targeted_generation(), None);
    for (label, library, resident, ledger) in [
        ("库上是更早的代", Some("g0"), Some("g2"), vec![own.clone()]),
        ("库上从没盖过", None, Some("g2"), vec![own.clone()]),
        ("常驻说不出代号（冻不出）", Some("g1"), None, vec![own.clone()]),
        ("面板变化为空（换代另有原因）", Some("g1"), Some("g2"), vec![swap("g1", "g2", PanelDelta::default())]),
        ("账本空（重启后 / 从没换过代）", Some("g1"), Some("g2"), Vec::new()),
        ("账本里的段不从库上那一代起", Some("g1"), Some("g2"), vec![swap("g0", "g2", delta.clone())]),
        ("对齐与冻计算器之间又换了一代，账本没有后一段", Some("g1"), Some("g3"), vec![own.clone()]),
    ] {
        assert_eq!(scope_for_task(library, resident, &ledger, &[], &[]), RoomRecomputeScope::WholeLibrary, "{label}");
    }
    let ensure = swap("g2", "g3", delta.clone());
    assert_eq!(
        scope_for_task(Some("g1"), Some("g3"), &[own.clone(), ensure.clone()], &[], &[]),
        RoomRecomputeScope::Targeted {
            swaps: vec![own.clone(), ensure.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g3".into(),
        },
        "对齐与冻之间换的那一代账本里有：两段接起来定向"
    );
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[ensure.clone(), own.clone()], &[], &[]),
        targeted,
        "谁重建谁记，谁来接都接得上（M1）"
    );
    assert_eq!(scope_for_task(Some("g2"), Some("g2"), &[own.clone()], &[], &[]), RoomRecomputeScope::WholeLibrary);
    let item = room_only_work_item(7997, "DESI", 163);
    let request = TaskRoomAdmission::for_alignment(&alignment(Some("g1"), "g2"))
        .with_swaps(std::slice::from_ref(&own))
        .into_request(std::slice::from_ref(&item), Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: Some("k1".into()),
            key: "k2".into(),
            generation_changed: true,
            generation: "g2".into(),
            previous_generation: Some("g1".into()),
            diff: None,
            panels: Some(delta.clone()),
            elapsed_ms: 1,
        }))
        .unwrap();
    assert_eq!(request.scope, targeted);
    assert_eq!(request.reason.matches("；").count(), 3, "{request:?}");
    assert!(
        request.reason.contains("沿换代段账本接了 1 段：g1 → g2（removed=0 renumbered_rooms=0 recalc=1 (geometry_only 1)）"),
        "{}",
        request.reason
    );
}

fn parked(from: &str, to: &str, by: u32, elements: &[i64]) -> RoomRoots {
    RoomRoots {
        from_generation: from.into(),
        to_generation: to.into(),
        elements: elements
            .iter()
            .map(|element| (*element, vec![*element + 1]))
            .collect(),
        parked_by: by,
        parked_at: std::time::Instant::now(),
    }
}

#[test]
fn the_admission_walks_the_parked_chain_from_the_library_generation_to_the_resident() {
    let delta = moved_panel();
    let g1_g2 = parked("g1", "g2", 7_997, &[10, 11]);
    let g2_g3 = parked("g2", "g3", 7_999, &[12]);
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[], &[g1_g2.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone()],
            stale_roots: Vec::new(),
            generation: "g2".into(),
        }
    );
    let chained = scope_for_task(Some("g1"), Some("g3"), &[swap("g2", "g3", delta.clone())], &[g1_g2.clone()], &[]);
    assert_eq!(
        chained,
        RoomRecomputeScope::Targeted {
            swaps: vec![swap("g2", "g3", delta.clone())],
            parked: vec![g1_g2.clone()],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    assert_eq!(chained.targeted_generation(), Some("g3"));
    assert_eq!(
        scope_for_task(Some("g1"), Some("g3"), &[], &[g2_g3.clone(), g1_g2.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone(), g2_g3.clone()],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    assert_eq!(
        scope_for_task(Some("g2"), Some("g3"), &[], &[g1_g2.clone(), g2_g3.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g2_g3.clone()],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[swap("g1", "g2", delta.clone())], &[g1_g2.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone()],
            stale_roots: Vec::new(),
            generation: "g2".into(),
        }
    );
    assert_eq!(
        scope_for_task(Some("g1"), Some("g3"), &[swap("g1", "g3", delta.clone())], &[g1_g2.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: vec![swap("g1", "g3", delta.clone())],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    for (label, library, resident, ledger, slot) in [
        ("链断：停放 g2→g3，库上 g1", Some("g1"), Some("g3"), Vec::new(), vec![g2_g3.clone()]),
        ("链断：停放 g1→g2 到不了冻的 g3", Some("g1"), Some("g3"), Vec::new(), vec![g1_g2.clone()]),
        ("绕圈：g1→g2、g2→g1，冻 g3", Some("g1"), Some("g3"), Vec::new(), vec![g1_g2.clone(), parked("g2", "g1", 7_998, &[13])]),
        ("库上从没盖过", None, Some("g2"), Vec::new(), vec![g1_g2.clone()]),
        ("常驻说不出代号", Some("g1"), None, Vec::new(), vec![g1_g2.clone()]),
        (
            "账本段面板变化为空而链要靠它：g1→g2 停放、账本 g2→g3 空 delta",
            Some("g1"),
            Some("g3"),
            vec![swap("g2", "g3", PanelDelta::default())],
            vec![g1_g2.clone()],
        ),
        (
            "账本段不在链上：库上 g1、停放 g1→g2、账本 g5→g3",
            Some("g1"),
            Some("g3"),
            vec![swap("g5", "g3", delta.clone())],
            vec![g1_g2.clone()],
        ),
        ("槽空、账本空、却欠着（重启后都丢了）", Some("g1"), Some("g2"), Vec::new(), Vec::new()),
    ] {
        assert_eq!(scope_for_task(library, resident, &ledger, &slot, &[]), RoomRecomputeScope::WholeLibrary, "{label}");
    }
    assert_eq!(scope_for_task(Some("g2"), Some("g2"), &[], &[g1_g2.clone()], &[]), RoomRecomputeScope::WholeLibrary);
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k2".into() };
    let request = TaskRoomAdmission::for_alignment(&alignment(Some("g1"), "g3"))
        .with_parked(&[g1_g2.clone(), g2_g3.clone()])
        .into_request(&[], Some(&unchanged))
        .unwrap();
    assert_eq!(
        request.scope,
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2, g2_g3],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    assert!(
        request.reason.contains("g1 ≠ 此刻常驻代号 g3")
            && request.reason.contains("别的库的面板变化停放到本库 2 段：2 个元素（g1 → g2，dbnum=7997 停放）、1 个元素（g2 → g3，dbnum=7999 停放）"),
        "{}",
        request.reason
    );
}

/// 相等不欠；常驻说不出代号（开关关 / 还在装 / `Blocked`）没有可对齐的目标，不欠。
#[test]
fn the_library_owes_a_recompute_until_its_durable_alignment_matches_the_resident() {
    assert!(library_alignment_owed(Some("efd4ebe1"), Some("efd4ebe1")).is_none());
    let stale = library_alignment_owed(Some("00aa11bb22cc33dd"), Some("efd4ebe1ffff0000")).unwrap();
    assert!(stale.contains("00aa11bb22cc") && stale.contains("efd4ebe1ffff") && stale.contains("欠一次整库重算"), "{stale}");
    let never = library_alignment_owed(None, Some("efd4ebe1")).unwrap();
    assert!(never.contains("没有整库房间对齐代号") && never.contains("efd4ebe1"), "{never}");
    assert!(
        library_alignment_owed(Some("efd4ebe1"), None).is_none()
            && library_alignment_owed(None, None).is_none(),
        "常驻说不出代号 = 没有可对齐的目标"
    );
}

fn acked(root: u32, generation: Option<&str>) -> AckedRoot {
    AckedRoot { root: RefNo::new(24383, root), room_generation: generation.map(str::to_owned), }
}

/// 是唯一证据：库上已与常驻同代时，代号 ≠ 这一代的根（没算房间的 `None` 也算）走空段定向、只算它们；都对得上才是「不欠」；
#[test]
fn a_stale_ack_in_an_aligned_library_is_the_debt_itself_and_goes_targeted_on_its_own() {
    let stale_two = [acked(10, Some("g1")), acked(30, Some("g2")), acked(20, None),];
    let empty_segment = RoomRecomputeScope::Targeted {
        swaps: Vec::new(),
        parked: Vec::new(),
        stale_roots: vec![RefNo::new(24383, 20), RefNo::new(24383, 30)],
        generation: "g1".into(),
    };
    assert_eq!(
        scope_for_task(Some("g1"), Some("g1"), &[], &[], &stale_two),
        empty_segment,
        "库上 g1 == 常驻 g1：ACK 不是 g1 的两根（另一代 / 没算房间）就是欠账，打包 refno 序"
    );
    assert_eq!(
        scope_for_task(Some("g1"), Some("g1"), &[], &[], &[acked(10, Some("g1"))]),
        RoomRecomputeScope::WholeLibrary,
        "都对得上：没有可点名的欠账（被 ①/② 问到才会走到这里，按整库办）"
    );
    let own = swap("g1", "g2", moved_panel());
    let mixed = [acked(10, Some("g1")), acked(30, Some("g2")), acked(20, Some("gx")), acked(40, None),];
    let off_chain = vec![RefNo::new(24383, 20), RefNo::new(24383, 40)];
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[own.clone()], &[], &mixed),
        RoomRecomputeScope::Targeted {
            swaps: vec![own.clone()],
            parked: Vec::new(),
            stale_roots: off_chain.clone(),
            generation: "g2".into(),
        }
    );
    let slot = parked("g1", "g2", 7_997, &[11]);
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[], &[slot.clone()], &mixed),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![slot],
            stale_roots: off_chain,
            generation: "g2".into(),
        }
    );
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[], &[], &mixed),
        RoomRecomputeScope::WholeLibrary,
        "链断退整库：每一根都算，ACK 不看"
    );
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let current = alignment(Some("g1"), "g1");
    let request = TaskRoomAdmission::for_alignment(&current)
        .with_acks(stale_two.to_vec())
        .into_request(&[], Some(&unchanged)).expect("F3 alone triggers");
    assert_eq!(request.scope, empty_segment);
    assert!(
        request
            .reason
            .contains("投影里 2 根的 ACK 房间代号不在准入链上")
            && request.reason.contains("24383/20、24383/30"),
        "{}",
        request.reason
    );
    assert_eq!(request.reason.matches("；").count(), 0, "只有这一句");
    assert!(TaskRoomAdmission::for_alignment(&current)
        .with_acks([acked(10, Some("g1"))])
        .into_request(&[], Some(&unchanged)).is_none(), "都对得上：不欠");
    let item = room_only_work_item(7997, "DESI", 163);
    let planned = TaskRoomAdmission::for_alignment(&current)
        .with_acks(stale_two.to_vec())
        .into_request(std::slice::from_ref(&item), Some(&unchanged))
        .unwrap();
    assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
    assert!(!planned.reason.contains("F3"), "{}", planned.reason);
    let back = RoomReferenceRefresh::Rebuilt {
        previous_key: Some("k2".into()),
        key: "k1".into(),
        generation_changed: true,
        generation: "g1".into(),
        previous_generation: Some("g2".into()),
        diff: None,
        panels: None,
        elapsed_ms: 1,
    };
    let rebuilt = TaskRoomAdmission::for_alignment(&current)
        .with_acks(stale_two.to_vec())
        .into_request(&[], Some(&back)).unwrap();
    assert_eq!(rebuilt.scope, RoomRecomputeScope::WholeLibrary);
    let chained = TaskRoomAdmission::for_alignment(&alignment(Some("g1"), "g2"))
        .with_swaps(std::slice::from_ref(&own))
        .with_acks(mixed)
        .into_request(&[], Some(&unchanged))
        .unwrap();
    assert_eq!(chained.reason.matches("；").count(), 2, "{}", chained.reason);
    assert!(
        matches!(&chained.scope, RoomRecomputeScope::Targeted { stale_roots, .. } if stale_roots.len() == 2),
        "{chained:?}"
    );
    assert!(TaskRoomAdmission::disabled()
        .with_acks(stale_two.to_vec())
        .into_request(&[], Some(&unchanged)).is_none());
}

/// F3 落库（2026-09-19）：库上 == 常驻、③ 不欠、账本没段，而水位行上记着「盖章之后本库有根按另一代写过边」
/// （`model_room_stray_generations`）——那是刷盘按另一代写边时同事务记下的、重启也不丢的证据：欠一次。范围照 F3：
#[test]
fn the_library_owes_a_recompute_when_the_watermark_remembers_writes_at_another_generation() {
    assert!(stray_generations_owed(Some("g1"), &[]).is_none());
    assert!(stray_generations_owed(Some("g1"), &["g1".to_string()]).is_none(), "与库上同代的记录不是证据（那几根的边与盖章一致）");
    let owed = stray_generations_owed(Some("g1"), &["g1".to_string(), "g2".to_string()]).unwrap();
    assert!(owed.contains("另 1 代写过边（g2）") && owed.contains("F3 落库"), "{owed}");
    let mut current = alignment(Some("g1"), "g1");
    assert!(current.owed().is_none());
    current.stray = vec!["g2".to_string()];
    assert!(
        current
            .owed()
            .is_some_and(|reason| reason.contains("F3 落库")),
        "库上 == 常驻却记着另一代写过根：欠"
    );
    let mut behind = alignment(Some("g1"), "g2");
    behind.stray = vec!["gx".to_string()];
    assert!(
        behind
            .owed()
            .is_some_and(|reason| reason.contains("g1 ≠ 此刻常驻代号 g2")),
        "库上 ≠ 常驻：③ 那一句在前"
    );

    // 重启后：进程内没有 ACK → 整库；原因只有 F3 落库那一句。
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let request = TaskRoomAdmission::for_alignment(&current)
        .into_request(&[], Some(&unchanged))
        .expect("the watermark cell alone triggers");
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
    assert!(request.reason.contains("F3 落库") && request.reason.matches("；").count() == 0, "{}", request.reason);
    current.stray_written_here = vec!["g2".to_string()];
    let request = TaskRoomAdmission::for_alignment(&current)
        .with_acks([acked(10, Some("g1")), acked(30, Some("g2"))])
        .into_request(&[], Some(&unchanged))
        .unwrap();
    assert_eq!(
        request.scope,
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![RefNo::new(24383, 30)],
            generation: "g1".into(),
        }
    );
    assert_eq!(request.reason.matches("；").count(), 1, "{}", request.reason);
}

/// F3 落库收口（2026-09-19 晚，ADR-073 D13 收口总表第 11 行）：那一格记的是**代号**不是根。重启前那一世按 g2 写过的根，
#[test]
fn a_stray_generation_nobody_here_wrote_and_no_chain_explains_forces_the_whole_library() {
    let library_only = BTreeSet::from(["g1"]);
    let mut current = alignment(Some("g1"), "g1");
    current.stray = vec!["g1".to_string()];
    assert!(current.unaccounted_stray_generations(&library_only).is_empty(), "与库上同代的记录不算");
    current.stray = vec!["g2".to_string()];
    assert_eq!(current.unaccounted_stray_generations(&library_only), vec!["g2".to_string()], "没人写过、链也说不了：点不到");
    current.stray_written_here = vec!["g2".to_string()];
    assert!(current.unaccounted_stray_generations(&library_only).is_empty(), "本进程写的：那几根的 ACK 在投影里");
    current.stray_written_here = Vec::new();
    assert!(current.unaccounted_stray_generations(&BTreeSet::from(["g1", "g2", "g3"])).is_empty(), "在准入链上：它那一代到链尾之间各段都反查过");
    current.stray = vec!["g3".to_string(), "g2".to_string(), "g3".to_string()];
    current.stray_written_here = vec!["g3".to_string()];
    assert_eq!(current.unaccounted_stray_generations(&library_only), vec!["g2".to_string()], "字典序、去重，只剩说不了的那一代");
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let witnesses = [acked(10, Some("g1")), acked(30, Some("g3"))];
    assert_eq!(
        scope_for_task(Some("g1"), Some("g1"), &[], &[], &witnesses),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![RefNo::new(24383, 30)],
            generation: "g1".into(),
        },
        "准入本身只看得见 g3 那一根"
    );
    let request = TaskRoomAdmission::for_alignment(&current)
        .with_acks(witnesses)
        .into_request(&[], Some(&unchanged))
        .expect("the cell alone triggers");
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
    assert!(
        request.reason.contains("F3 落库")
            && request
                .reason
                .contains("（g2）既不在准入链上、也不是本进程这一世写的")
            && !request.reason.contains("点名重算"),
        "{}",
        request.reason
    );
    current.stray = vec!["g2".to_string()];
    current.stray_written_here = Vec::new();
    let request = TaskRoomAdmission::for_alignment(&current)
        .with_acks([acked(10, Some("g1")), acked(30, Some("g2"))])
        .into_request(&[], Some(&unchanged))
        .unwrap();
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary, "有见证 ≠ 全见证：这一世没写过 g2，格里的 g2 就是别人的");
    let mut behind = alignment(Some("g1"), "g3");
    behind.stray = vec!["g2".to_string()];
    let direct = swap("g1", "g3", moved_panel());
    let request = TaskRoomAdmission::for_alignment(&behind)
        .with_swaps(std::slice::from_ref(&direct))
        .into_request(&[], None).unwrap();
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
    assert!(request.reason.contains("g1 ≠ 此刻常驻代号 g3") && request.reason.contains("（g2）既不在准入链上"), "{}", request.reason);
    let via_g2 = [swap("g1", "g2", moved_panel()), swap("g2", "g3", moved_panel()),];
    let request = TaskRoomAdmission::for_alignment(&behind)
        .with_swaps(&via_g2)
        .into_request(&[], None).unwrap();
    assert_eq!(
        request.scope,
        RoomRecomputeScope::Targeted {
            swaps: via_g2.to_vec(),
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g3".into(),
        },
        "g2 在链上：g2 → g3 那一段反查过，没命中的根边没变"
    );
}

/// 源码钉（ADR-073 D13 反查，2026-09-17）：收尾段的分派——请求说定向先走 `run_targeted_room_recompute`，它回 `None`
/// `run_room_only_recompute`；定向那一路先枚举根清单、再 `room::reverse::affected_roots`（自己那一段）、再
/// `room::reverse::fold_parked`（停放链）、两路的根并起来以 `RootScope::Targeted` 调 `recompute_dbnum_room_edges`，
/// 面板级语句经 `render_panel_delta_statements`（只有自己那一段有）；算不出的根与整库同一处置
/// （`settle_room_recompute_failures`）；成功的结论是 `Targeted(重算那台计算器的代号)`，与 `WholeLibrary` 同样说得了
#[test]
fn the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer()
 {
    let worker = concat!(
        include_str!("../../runtime_exec/task_context.rs"),
        "\n",
        include_str!("../../runtime_exec/increment_host.rs"),
        "\n",
        include_str!("../../../crates/aios-increment/src/failure.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker/runner.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker.rs"),
    );
    let dispatch = function_body(worker, "async fn run_room_recompute(");
    assert!(
        dispatch.contains("RoomRecomputeScope::WholeLibrary =>")
            && dispatch.contains("RoomRecomputeScope::Targeted {")
            && dispatch.contains("stale_roots,")
            && dispatch.contains("} => {"),
        "两种范围各走一路: {dispatch}"
    );
    assert!(
        dispatch.contains("run_targeted_room_recompute(")
            && dispatch.contains("swaps,")
            && dispatch.contains("parked,")
            && dispatch.contains("stale_roots,")
            && dispatch.contains("None =>")
            && dispatch
                .matches("run_room_only_recompute(env, job, ")
                .count()
                == 2,
        "定向定不了（None）退整库；整库直接整库；点名的根（F3）随范围交给定向那一路: {dispatch}"
    );
    // H1（2026-09-19）：定向那一路拿的是本任务开工冻的那台（`task_rooms`）与准入链的终点代号；没冻出（`None`）
    assert!(
        dispatch.contains("let targeted = match task_rooms {")
            && dispatch.contains("Some(rooms) => {")
            && dispatch.contains("request.scope.targeted_generation(),")
            && dispatch.contains("rooms,"),
        "定向复用本任务冻的计算器、带上准入链终点: {dispatch}"
    );
    assert!(!dispatch.contains("frozen_room_calculator()"), "分派处不新冻计算器（整库那一路在 run_room_only_recompute 里自己冻）");
    // 定向清的是消费过的那几段（`clear_consumed(job.dbnum, parked)`，parked = 接进准入链的快照，L3 2026-09-19），
    // 整库才整槽清（`clear(job.dbnum)`）。
    let decided = dispatch.find("let verdict = match &request.scope {").expect("先定结论");
    let consumed = dispatch.find("reverse::clear_consumed(job.dbnum, parked)").expect("定向成功后只清消费过的段");
    let cleared = dispatch.find("reverse::clear(job.dbnum)").expect("整库成功后清本库的槽");
    assert!(decided < consumed && decided < cleared, "结论定了才动槽: {dispatch}");
    assert!(
        dispatch.contains(
            "(RoomRecomputeVerdict::Targeted(_), RoomRecomputeScope::Targeted { parked, .. }) => {"
        ) && dispatch.contains(
            "(RoomRecomputeVerdict::WholeLibrary(_) | RoomRecomputeVerdict::Targeted(_), _) => {"
        ),
        "定向结论按快照清消费过的段；整库结论整槽清；Failed / PartialCoverage / Disabled 留着: {dispatch}"
    );
    assert_eq!(worker.matches("reverse::clear(").count(), 1, "执行体里整槽清只此一处（准入处的顺手清在 recompute::parked_for_task）");
    assert_eq!(worker.matches("reverse::clear_consumed(").count(), 1, "执行体里按段清只此一处");
    let targeted_wrapper = function_body(worker, "async fn run_targeted_room_recompute(");
    assert!(
        targeted_wrapper.contains("recompute_targeted_for_library(")
            && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))")
            && targeted_wrapper.contains("TargetedRecomputeOutcome::FallbackToWholeLibrary")
            && targeted_wrapper.contains("settle_room_recompute_failures("),
        "任务侧薄壳必须委托共享的 recompute_targeted_for_library 并保持失败/回退语义: {targeted_wrapper}"
    );
    let recompute_src = include_str!("../recompute.rs");
    let targeted = function_body(recompute_src, "pub(crate) async fn recompute_targeted_for_library(");
    assert!(!targeted.contains("frozen_room_calculator()"), "定向路复用调用方冻的计算器，不在收尾新冻「此刻这一代」: {targeted}");
    let guard = targeted.find("if expected_generation != Some(rooms.resident_generation()) {").expect("入口对准入链终点与计算器代号");
    assert!(
        guard
            < targeted.find("window_root_plan::library_target_roots(dbnum, target_sesno)").expect("先枚举根清单"),
        "代号对不上在枚举根清单之前就退整库: {targeted}"
    );
    assert!(targeted.contains("&swap.to_generation,"), "停放给别的库的那一段以自己这一段的 to 收尾（== 计算器代号，入口对过）: {targeted}");
    // 停放（U3 b 档；F1 2026-09-19 改在反查完成就停）：折不出根的分类过关之后、`recompute_dbnum_room_edges(` 之前，
    let park = targeted.find("park_foreign_hits(").expect("反查完成后把别的库的命中停放给它");
    let classified = targeted.find("if !still_stuck.is_empty() {").expect("折不出根的最后一层分类");
    let recompute_at = targeted.find("recompute_dbnum_room_edges(").expect("定向重算");
    let decided = targeted.find("Some(uncovered) if uncovered.is_empty() => {").expect("覆盖面对上的那一臂");
    assert!(classified < park && park < recompute_at && park < decided, "停放在分类过关之后、重算之前，不等结论: {targeted}");
    assert_eq!(targeted.matches("park_foreign_hits(").count(), 1, "只此一处停放");
    assert!(targeted.contains("TargetedRecomputeOutcome::Succeeded {"), "定向成功结论");
    assert!(
        !function_body(worker, "async fn run_room_only_recompute(").contains("park_foreign_hits("),
        "整库那一路不停放：反查没跑、说不了别的库欠什么"
    );
    let enumerate = targeted
        .find("window_root_plan::library_target_roots(dbnum, target_sesno)").expect("先枚举 DbSet@T 的根清单（折根的靶子）");
    let lookup = targeted.find("affected_roots(").expect("自己那一段：反查命中的根");
    let lookup_call: String = targeted[lookup..].split_once(".await").expect("反查是一句 await").0.split_whitespace().collect();
    assert_eq!(
        lookup_call,
        "affected_roots(target.db(),store,dbnum,&swap.panels,&library_roots,rooms.room_panels(),)",
        "反查拿本段的面板变化、本库的根清单，剔的是这台计算器的房间面板（与重算同口径）: {targeted}"
    );
    let parked = targeted.find("fold_parked(parked, &library_roots)").expect("停放链：折成本库的根（U3 b 档）");
    let recompute = targeted.find("recompute_dbnum_room_edges(").expect("定向重算");
    assert!(enumerate < lookup && lookup < parked && parked < recompute, "根清单 → 反查 → 折停放 → 重算，顺序不能乱: {targeted}");
    assert!(targeted.contains("for swap in swaps {"), "链上每一段换代各反查一次（M1：账本里的段不止本任务自己那一次）；没有换代段就没有反查那一路: {targeted}");
    assert!(
        targeted.contains("for (swap, foreign) in swaps.iter().zip(&foreign_by_swap) {"),
        "停放按段：每一段的别的库命中连同**那一段**的 from → to 停出去，别的库的链才接得上: {targeted}"
    );
    assert!(
        targeted.contains(".chain(parked_roots.iter())")
            && targeted.contains(".chain(stale_roots.iter())")
            && targeted.contains("RootScope::Targeted {")
            && targeted.contains("roots: &roots,")
            && targeted.contains("panel_statements: &panel_statements,")
            && targeted.contains("render_panel_delta_statements(&swap.panels)"),
        "三路的根并起来只重算它们（反查命中 + 停放折出 + F3 点名），面板级语句（只有换代段有）随 RootScope::Targeted 交出去: {targeted}"
    );
    let stamped = targeted.find("Some(uncovered) if uncovered.is_empty() => {").expect("覆盖面对上的那一臂");
    let aligned = targeted
        .find("align_room_acks_along_chain(store, dbnum, &on_chain, &generation)").expect("盖章时对齐链上的 ACK（F3）");
    let verdict_at = targeted.find("TargetedRecomputeOutcome::Succeeded {").expect("定向的结论");
    assert!(stamped < aligned && aligned < verdict_at, "链上的 ACK 在覆盖面对上之后、结论之前对齐: {targeted}");
    assert_eq!(targeted.matches("align_room_acks_along_chain(").count(), 1, "只此一处对齐；`Failed` / 退整库都不动 ACK");
    assert!(
        !function_body(worker, "async fn run_room_only_recompute(").contains("align_room_acks_along_chain("),
        "整库那一路每一根都算、ACK 由 recompute_dbnum_room_edges 自己对齐，不走链"
    );
    // F2（2026-09-19）：要反查的面板自己的 `room_panel_relate` 也补在面板级语句里（按本任务计算器的在册视图），
    // 面板级语句整串进最后一笔（F1：`recompute_dbnum_room_edges` 里作 epilogue，不再是 prelude）。
    assert!(
        targeted.contains("render_recalc_panel_topology_statements(")
            && targeted.contains("swap.panels.recalc.iter().map(|entry| entry.panel)"),
        "链上每一块 recalc 面板自己的拓扑边随面板级语句一起写: {targeted}"
    );
    let adapter = function_body(
        include_str!("../edge_recompute.rs"),
        "pub(crate) async fn recompute_room_roots(",
    );
    assert!(
        adapter
            .contains("pack_publication_transactions(\"\", &pieces, panel_statements, false)"),
        "面板级语句作 epilogue 进最后一笔：命中的根都重写之后才删面板级的边，中途失败不丢 durable_panel_members 的证据: {adapter}"
    );
    assert!(targeted.contains("room_recompute_uncovered(Some(&roots), &report.covered_roots)"), "覆盖面对的是并起来的根: {targeted}");
    for (fallback, marker) in [
        ("计算器不是准入链终点那一代（H1）", "if expected_generation != Some(rooms.resident_generation()) {"),
        ("树不就绪", "Ok(ReverseLookup::TreeUnavailable(state)) =>"),
        ("有命中 / 停放的元素还在 T 上却折不出根", "if !stuck.is_empty() {"),
    ] {
        let at = targeted
            .find(marker)
            .unwrap_or_else(|| panic!("{fallback}: {targeted}"));
        let rest = &targeted[at..];
        let ret = rest.find("return TargetedRecomputeOutcome::FallbackToWholeLibrary {").expect("退整库");
        assert!(
            ret < rest.find("recompute_dbnum_room_edges(").unwrap_or(usize::MAX),
            "{fallback} → 在重算之前就退整库（FallbackToWholeLibrary）: {rest}"
        );
    }
    assert!(
        targeted_wrapper.contains("settle_room_recompute_failures(")
            && function_body(worker, "async fn run_room_only_recompute(").contains("settle_room_recompute_failures("),
        "算不出的根两路同一处置"
    );
    assert!(
        targeted.contains("let generation = rooms.resident_generation().to_string();")
            && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))"),
        "定向的结论带着重算那台计算器的代号: {targeted}"
    );
    let verdict = function_body(worker, "    pub(crate) fn library_generation(&self) -> Option<&str> {");
    assert!(
        verdict.contains("Self::WholeLibrary(generation) | Self::Targeted(generation) => Some(generation)"),
        "定向与整库同样说得了「整库对齐到这一代」: {verdict}"
    );
}

/// `DbSet@T` 的根清单、再把它交给 `recompute_dbnum_room_edges` 靶着回读；`recompute_dbnum_room_edges` 对点名
/// 的根经 `durable_records_of_root` 读库、经 `durable_room_inputs` 折成同一形状、走**同一个**
/// `calculate_for_root` / `render_root_room_edges`；投影里有回执的根不回读。此前为「同一代下反复点、每次都
#[test]
fn the_library_recompute_reads_back_the_durable_geometry_of_roots_outside_the_projection() {
    let recompute = function_body(
        concat!(
        include_str!("../../runtime_exec/task_context.rs"),
        "\n",
        include_str!("../../runtime_exec/increment_host.rs"),
        "\n",
        include_str!("../../../crates/aios-increment/src/failure.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker/runner.rs"),
        "\n",
        include_str!("../../runtime_exec/batch_worker.rs"),
    ),
        "async fn run_room_only_recompute(",
    );
    let enumerate = recompute.find("library_generation_roots(dbnum, target_sesno)").expect("先枚举 DbSet@T 的根清单");
    let call = recompute.find("recompute_dbnum_room_edges(").expect("整库重算");
    assert!(
        enumerate < call && recompute.contains("expected.as_deref(),"),
        "根清单在重算之前取、并作为靶子交给 recompute_dbnum_room_edges: {recompute}"
    );
    for retired in ["settle_partial_coverage(", "rearm_library("] {
        assert!(!recompute.contains(retired), "去重表已退役，收尾段不该再有 {retired}: {recompute}");
    }
    let production = include_str!("../recompute.rs")
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test module").0;
    assert!(
        !production.contains("static PARTIAL_COVERAGE_SETTLED")
            && !production.contains("fn settle_partial_coverage(")
            && !production.contains("fn rearm_library("),
        "去重表已退役，本模块不该再定义它"
    );
    let adapter = include_str!("../edge_recompute.rs");
    let body = adapter.split_once("pub async fn recompute_dbnum_room_edges(").expect("recompute_dbnum_room_edges").1;
    let body = &body[..body
        .find("\n}\r\n")
        .or_else(|| body.find("\n}\n"))
        .expect("end")];
    assert!(body.contains("library_roots: Option<&[RefNo]>"), "点名的根清单进签名: {body}");
    assert!(body.contains("store.receipted_roots(") && body.contains("recompute_room_roots("));
    let body = function_body(adapter, "pub(crate) async fn recompute_room_roots(");
    let snapshot = body.find("store.root_snapshot(scope, root)").expect("逐根同时读取回执与几何");
    let read = body.find("record_reader::durable_records_of_root(").expect("回读库上几何");
    let fold = body.find("model::durable_room_inputs(&rows)").expect("折成房间判定的输入");
    assert!(snapshot < read && read < fold, "逐根检查快照，缺失时回读库再折形状: {body}");
    assert_eq!(body.matches("rooms.calculate_for_root(").count(), 1, "两种来源走同一个判定入口（共用的那一段）: {body}");
    assert_eq!(body.matches("batch.render(rooms, &mut out)").count(), 1, "冷热根聚合后只渲染一次: {body}");
}

#[test]
fn startup_room_check_plans_full_init_when_room_update_record_is_absent_or_empty() {
    use crate::store_ops::dbnum_state::DbnumState;
    use crate::room::resident::RoomUpdateRecord;
    let room_dbnums = BTreeSet::from([7001, 7002]);
    let states = vec![DbnumState {
        dbnum: 7001,
        applied_sesno: 10,
        applied_sesno_time: Some("2026-10-15T10:00:00+08:00".to_string()),
        initialized: true,
        ..Default::default()
    }];
    assert_eq!(plan_startup_room_check(&room_dbnums, &states, None, "g1"), StartupRoomCheckPlan::NeedsFullInit);
    let empty_record = RoomUpdateRecord {
        room_updated_at: String::new(),
        room_dbnum_sesnos: Default::default(),
        generation: "g1".to_string(),
    };
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states, Some(&empty_record), "g1"),
        StartupRoomCheckPlan::NeedsFullInit
    );
}

#[test]
fn startup_room_check_only_compares_dbnums_that_have_rooms_and_detects_newer_timestamps() {
    use crate::store_ops::dbnum_state::DbnumState;
    use crate::room::resident::RoomUpdateRecord;
    use std::collections::BTreeMap;

    // 7001、7002 有房间；7999 无房间（即使 7999 时间戳更新，也不应触发房间增量检查）。
    let room_dbnums = BTreeSet::from([7001, 7002]);
    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
        room_dbnum_sesnos: BTreeMap::from([(7001, 10), (7002, 20)]),
        generation: "g1".to_string(),
    };
    let states_up_to_date = vec![
        DbnumState {
            dbnum: 7001,
            applied_sesno: 10,
            applied_sesno_time: Some("2026-10-15T11:30:00+08:00".to_string()),
            initialized: true,
            ..Default::default()
        },
        DbnumState {
            dbnum: 7002,
            applied_sesno: 20,
            applied_sesno_time: Some("2026-10-15T12:00:00+08:00".to_string()),
            initialized: true,
            ..Default::default()
        },
        DbnumState {
            dbnum: 7999,
            applied_sesno: 99,
            applied_sesno_time: Some("2026-10-15T15:00:00+08:00".to_string()),
            initialized: true,
            ..Default::default()
        },
    ];
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states_up_to_date, Some(&record), "g1"),
        StartupRoomCheckPlan::UpToDate { room_updated_at: "2026-10-15T12:00:00+08:00".to_string(), }
    );
    let mut states_outdated = states_up_to_date.clone();
    states_outdated[1].applied_sesno = 25;
    states_outdated[1].applied_sesno_time = Some("2026-10-15T13:00:00+08:00".to_string());
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states_outdated, Some(&record), "g1"),
        StartupRoomCheckPlan::NeedsIncrementalCheck {
            room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
            outdated_dbnums: vec![(7002, 20, 25)],
        }
    );

    // 完成检测后构造最新记录：room_updated_at 至少不早于所有含房 dbnum 的最新时刻，且会话号已推进到 25。
    let updated = build_latest_room_update_record(&room_dbnums, &states_outdated, "g2", "2026-10-15T12:30:00+08:00");
    assert_eq!(updated.room_updated_at, "2026-10-15T13:00:00+08:00");
    assert_eq!(updated.room_dbnum_sesnos.get(&7001), Some(&10));
    assert_eq!(updated.room_dbnum_sesnos.get(&7002), Some(&25));
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states_outdated, Some(&updated), "g2"),
        StartupRoomCheckPlan::UpToDate { room_updated_at: "2026-10-15T13:00:00+08:00".to_string(), }
    );
}

#[tokio::test]
async fn detect_room_data_in_pe_window_and_room_update_record_roundtrip_on_surreal() {
    use crate::room::resident::{
        RoomUpdateRecord, clear_room_update_record_on, read_room_update_record_on,
        write_room_update_record_on,
    };
    use std::collections::BTreeMap;
    let db = surrealdb::engine::any::connect("mem://")
        .await.expect("mem surreal");
    db.use_ns("room_startup_check").use_db("window_and_record").await.expect("ns/db");

    // 1. 初始未写 room_update_record 时读取为 None。
    assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);
    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
        room_dbnum_sesnos: BTreeMap::from([(7001, 10), (7002, 20)]),
        generation: "gen-v1".to_string(),
    };
    write_room_update_record_on(&db, &record).await.unwrap();
    assert_eq!(read_room_update_record_on(&db).await.unwrap(), Some(record.clone()));

    // 3. 在 pe 表中写入 7001 窗口 (10, 15] 的普通构件（BRAN / EQUI）和 7002 窗口 (20, 25] 的房间元素（PANE）。
    db.query(
        "CREATE pe:7001_100 SET dbnum = 7001, sesno = 12, noun = 'BRAN';              CREATE pe:7001_101 SET dbnum = 7001, sesno = 15, noun = 'EQUI';              CREATE pe:7002_200 SET dbnum = 7002, sesno = 20, noun = 'PANE';              CREATE pe:7002_201 SET dbnum = 7002, sesno = 23, noun = 'PANE';",
    )
    .await.unwrap().check().unwrap();
    assert_eq!(detect_room_data_in_pe_window_on(&db, 7001, 10, 15).await.unwrap(), None, "仅包含 BRAN/EQUI 的更新窗口不应触发房间增量");
    let hit = detect_room_data_in_pe_window_on(&db, 7002, 20, 25).await.unwrap().expect("窗口 (20, 25] 含 PANE 必须命中");
    assert!(hit.contains("PANE") && hit.contains("7002_201"), "{hit}");

    // 4. 清理后读回为 None。
    clear_room_update_record_on(&db).await.unwrap();
    assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);
}

#[test]
fn window_hits_build_targeted_panel_delta_for_registered_and_removed_panels() {
    use crate::room::model::{RoomPanelMap, RoomPanels};
    use crate::room::resident::{ResidentForm, ResidentManifest, ResidentRoomModel};
    use crate::room::topology::RoomGroup;
    use std::sync::Arc;
    let r1 = aios_core::RefnoEnum::from("24384_26248");
    let p1 = aios_core::RefnoEnum::from("24384_26250");
    let p_removed = aios_core::RefnoEnum::from("24384_99999");
    let groups = vec![RoomGroup { room: r1, name: "/1RX-RM03-R972".to_string(), panels: vec![p1], }];
    let map = RoomPanelMap {
        rooms: vec![RoomPanels { room: r1, room_num: "R972".to_string(), panels: vec![p1], }],
        all_panels: [p1].into_iter().collect(),
    };
    let model = ResidentRoomModel::assemble(
        ResidentManifest { form: ResidentForm::Published, key: "k1".to_string(), },
        groups,
        map,
        vec![],
        Arc::default(),
    )
    .with_room_files(std::collections::BTreeMap::from([(r1, 8000)]));
    let hits = vec![
        RoomWindowHit { refno: r1, noun: "FRMW".to_string(), },
        RoomWindowHit { refno: p_removed, noun: "PANE".to_string(), },
    ];
    let delta = build_panel_delta_from_window_hits(&model, 8000, &hits);
    assert_eq!(delta.recalc.len(), 1);
    assert_eq!(delta.recalc[0].panel, p1);
    assert_eq!(delta.removed, vec![p_removed]);
}

#[test]
fn the_full_init_targets_are_the_union_and_never_the_watch_scope() {
    let rooms: BTreeSet<u32> = [7997, 8000].into_iter().collect();
    let expected = [8000, 8210, 24381];
    assert_eq!(
        startup_full_init_targets(&rooms, &expected),
        BTreeSet::from([7997, 8000, 8210, 24381]),
        "并集：含房的库一个不落 + 本次初始化覆盖到的库"
    );
    assert_eq!(startup_full_init_targets(&BTreeSet::new(), &[]), BTreeSet::new(), "两边都空就是空");
    assert_eq!(startup_full_init_targets(&rooms, &[]), rooms, "初始化覆盖不到任何库时，含房的库也不能被甩掉");
}

#[test]
fn an_unchecked_library_keeps_its_previous_sesno_in_the_record() {
    let mut record = crate::room::resident::RoomUpdateRecord {
        room_updated_at: "2026-10-15T22:00:00+08:00".into(),
        room_dbnum_sesnos: std::collections::BTreeMap::from([(7997, 401), (8000, 77), (8210, 12),]),
        generation: "g9".into(),
    };
    let previous = crate::room::resident::RoomUpdateRecord {
        room_updated_at: "2026-10-15T20:00:00+08:00".into(),
        room_dbnum_sesnos: std::collections::BTreeMap::from([(7997, 399), (8000, 0)]),
        generation: "g8".into(),
    };
    hold_unchecked_room_sesnos(&mut record, Some(&previous), &BTreeSet::from([7997, 8210]));
    assert_eq!(record.room_dbnum_sesnos[&7997], 399, "上一笔有基线：留着，不许推进");
    assert_eq!(record.room_dbnum_sesnos[&8210], 0, "上一笔没有基线：写 0，不替它说看过最新");
    assert_eq!(record.room_dbnum_sesnos[&8000], 77, "看过的库照旧写当前水位");
    assert_eq!(record.room_updated_at, "2026-10-15T22:00:00+08:00", "整体时间戳照旧推进");
}

#[test]
fn cache_stamp_only_room_definition_changes_do_not_trigger_room_only_while_real_and_rename_changes_do() {
    let pane_key = (24383, 101);
    let frmw_key = (24383, 102);
    let cache_stamps = BTreeSet::from([pane_key, frmw_key]);

    // 纯缓存戳属性修改（PANE / FRMW / SBFR / CWALL / CFLOOR）不触发 RoomOnly。
    for noun in ["PANE", "FRMW", "SBFR", "CWALL", "CFLOOR"] {
        assert_eq!(
            room_definition_change_excluding_cache_stamps(
                &[entry(noun, ChangeKind::AttributesModified, 101)],
                &cache_stamps,
            ),
            None,
            "{noun} 纯缓存戳属性修改不应触发 RoomOnly"
        );
    }

    // 房间 NAME 改名（MetadataOnly，不在 cache_stamps 中）仍必须触发 RoomOnly。
    let rename = room_definition_change_excluding_cache_stamps(
        &[entry("FRMW", ChangeKind::AttributesModified, 202)],
        &cache_stamps,
    )
    .expect("FRMW 改名不在 cache_stamps 中必须触发 RoomOnly");
    assert!(rename.contains("FRMW 24383/202"), "{rename}");

    // 所有结构性变更即便 refno 在 cache_stamps 中也绝不允许被过滤。
    for kind in [
        ChangeKind::Created,
        ChangeKind::Deleted,
        ChangeKind::TypeChanged,
        ChangeKind::Reparented,
        ChangeKind::MembersChanged,
        ChangeKind::OpaqueRecordChange,
    ] {
        assert!(
            room_definition_change_excluding_cache_stamps(
                &[entry("PANE", kind, 101)],
                &cache_stamps,
            )
            .is_some(),
            "{kind:?} 结构变更不得被 cache_stamp 过滤"
        );
    }

    // 混合窗口：PANE 仅缓存戳 + FRMW 实改，仅报告 FRMW 实改。
    let mixed = room_definition_change_excluding_cache_stamps(
        &[
            entry("PANE", ChangeKind::AttributesModified, 101),
            entry("FRMW", ChangeKind::AttributesModified, 203),
        ],
        &cache_stamps,
    )
    .expect("混合窗口真实 FRMW 修改必须触发 RoomOnly");
    assert!(
        mixed.contains("FRMW 24383/203") && !mixed.contains("24383/101"),
        "{mixed}"
    );
}

#[test]
fn type_changed_base_room_nouns_trigger_room_only_even_when_target_is_non_room() {
    let pane = e3d_io::refno::RefNo::new(24383, 301);
    let box_el = e3d_io::refno::RefNo::new(24383, 302);
    assert_eq!(
        room_definition_change_from_base_nouns(&[(box_el, "BOX".into())]),
        None
    );
    let reason = room_definition_change_from_base_nouns(&[
        (box_el, "BOX".into()),
        (pane, "PANE".into()),
    ])
    .expect("base PANE type change must trigger RoomOnly");
    assert!(reason.contains("PANE 24383/301"), "{reason}");
}

#[test]
fn custom_room_hierarchy_noun_and_pane_descendants_trigger_room_only() {
    let empty_stamps = BTreeSet::new();
    let zone_entry = entry("ZONE", ChangeKind::AttributesModified, 401);
    assert_eq!(
        room_definition_change_excluding_cache_stamps_with_room_noun(
            &[zone_entry.clone()],
            &empty_stamps,
            None,
        ),
        None
    );
    let custom_hit = room_definition_change_excluding_cache_stamps_with_room_noun(
        &[zone_entry],
        &empty_stamps,
        Some("ZONE"),
    )
    .expect("custom RoomHierarchy noun must trigger RoomOnly");
    assert!(custom_hit.contains("ZONE 24383/401"), "{custom_hit}");

    let custom_base = room_definition_change_from_base_nouns_with_room_noun(
        &[(e3d_io::refno::RefNo::new(24383, 402), "ZONE".into())],
        Some("ZONE"),
    )
    .expect("base custom room noun type change must trigger RoomOnly");
    assert!(custom_base.contains("ZONE 24383/402"), "{custom_base}");

    assert_eq!(room_definition_change_from_panel_descendants(&[]), None);
    let pane = e3d_io::refno::RefNo::new(24383, 500);
    let pave = e3d_io::refno::RefNo::new(24383, 501);
    let nbox = e3d_io::refno::RefNo::new(24383, 502);
    let desc_hit = room_definition_change_from_panel_descendants(&[
        (pave, "PAVE".into(), pane),
        (nbox, "NBOX".into(), pane),
    ])
    .expect("PANE descendants must trigger RoomOnly");
    assert!(
        desc_hit.contains("PAVE 24383/501")
            && desc_hit.contains("NBOX 24383/502")
            && desc_hit.contains("24383/500"),
        "{desc_hit}"
    );
}

#[test]
fn startup_targeted_alignment_guard_rejects_unstamped_mismatched_and_stray_watermarks() {
    use crate::store_ops::dbnum_state::DbnumState;

    assert!(!startup_targeted_dbnum_is_aligned(None, "gen-1"));
    assert!(!startup_targeted_dbnum_is_aligned(
        Some(&DbnumState {
            dbnum: 8000,
            model_room_generation: None,
            ..Default::default()
        }),
        "gen-1"
    ));
    assert!(!startup_targeted_dbnum_is_aligned(
        Some(&DbnumState {
            dbnum: 8000,
            model_room_generation: Some("gen-old".into()),
            ..Default::default()
        }),
        "gen-1"
    ));
    assert!(!startup_targeted_dbnum_is_aligned(
        Some(&DbnumState {
            dbnum: 8000,
            model_room_generation: Some("gen-1".into()),
            model_room_stray_generations: vec!["gen-stray".into()],
            ..Default::default()
        }),
        "gen-1"
    ));
    assert!(startup_targeted_dbnum_is_aligned(
        Some(&DbnumState {
            dbnum: 8000,
            model_room_generation: Some("gen-1".into()),
            model_room_stray_generations: Vec::new(),
            ..Default::default()
        }),
        "gen-1"
    ));

    let source = include_str!("../recompute.rs");
    let targeted_startup = source
        .split_once("async fn apply_targeted_room_update_for_dbnum(")
        .expect("startup targeted updater")
        .1
        .split_once("pub(crate) async fn run_startup_room_check(")
        .expect("end of startup targeted updater")
        .0;
    let guard_pos = targeted_startup
        .find("startup_targeted_dbnum_is_aligned(")
        .expect("必须检查库上对齐代号");
    let coverage_pos = targeted_startup
        .find("room_recompute_uncovered(")
        .expect("必须检查 targeted 覆盖完整性");
    let fallback_pos = targeted_startup
        .find("recompute_dbnum_room_edges_now_locked(dbnum, \"startup_alignment\").await")
        .expect("必须有单库全量兜底回退");
    assert!(guard_pos < coverage_pos && coverage_pos < fallback_pos);
}

/// 停放槽在准入时的三档（PLAN 4.2）：已对齐清槽、欠账读槽、对齐读不出（`None`）不动槽。各用独立库号，避免并行测试抢同一个槽。
#[test]
fn task_admission_handles_the_parked_slot_by_alignment_state() {
    let aligned_db = 7_931;
    let owed_db = 7_932;
    let unknown_db = 7_933;
    for dbnum in [aligned_db, owed_db, unknown_db] {
        crate::room::reverse::clear(dbnum);
        crate::room::reverse::park(dbnum, parked("g0", "g1", 1, &[11]));
    }

    let aligned = alignment(Some("g1"), "g1");
    assert!(parked_for_task(aligned_db, Some(&aligned)).is_empty());
    assert!(crate::room::reverse::pending(aligned_db).is_empty(), "已对齐：过期停放物清掉");

    let owed = alignment(Some("g0"), "g1");
    let taken = parked_for_task(owed_db, Some(&owed));
    assert_eq!(taken.len(), 1, "欠账：读出待处理停放物");
    assert_eq!(crate::room::reverse::pending(owed_db).len(), 1, "欠账读槽不清槽");

    assert!(parked_for_task(unknown_db, None).is_empty());
    assert_eq!(crate::room::reverse::pending(unknown_db).len(), 1, "水位读不出 / 计算器不在：槽保留");

    let missing_row = alignment(None, "g1");
    assert!(missing_row.owed().is_some(), "水位行不存在按欠账处理");

    for dbnum in [aligned_db, owed_db, unknown_db] {
        crate::room::reverse::clear(dbnum);
    }
}

/// 账本与 ACK 的读取门：对齐读不出时两者都不读；已对齐不读账本。
#[test]
fn task_admission_reads_swaps_and_acks_only_when_alignment_allows() {
    assert!(swaps_for_task(None).is_empty());
    assert!(swaps_for_task(Some(&alignment(Some("g1"), "g1"))).is_empty());
    assert!(acked_roots_for_task(7_934, None).is_empty());
}

/// 空准入快照（`alignment == None`）不能吞掉工作项与刷新换代两条触发。
#[test]
fn task_admission_without_alignment_still_honours_room_only_items() {
    let item = room_only_work_item(7_935, "DESI", 163);
    let request = TaskRoomAdmission::disabled()
        .into_request(std::slice::from_ref(&item), None)
        .expect("RoomOnly 单独触发");
    assert!(matches!(request.scope, RoomRecomputeScope::WholeLibrary));
}

/// Meta 库与延迟路径拿到的空快照：不采集任何准入依据，没有工作项与刷新换代时不产生重算请求，
/// 有 RoomOnly 时仍整库重算。
#[test]
fn a_disabled_admission_reads_nothing_and_only_honours_explicit_triggers() {
    assert!(TaskRoomAdmission::disabled().into_request(&[], None).is_none());
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    assert!(TaskRoomAdmission::disabled().into_request(&[], Some(&unchanged)).is_none());
    let item = room_only_work_item(7_936, "DESI", 163);
    let request = TaskRoomAdmission::disabled()
        .into_request(std::slice::from_ref(&item), None)
        .expect("RoomOnly 单独触发");
    assert!(matches!(request.scope, RoomRecomputeScope::WholeLibrary));
}

#[tokio::test]
async fn a_compound_tube_key_alone_is_model_evidence() -> anyhow::Result<()> {
    use surrealdb::engine::any::{Any, connect};
    assert!(has_model_rows_on(&surrealdb::Surreal::<Any>::init(), 8000).await.is_err());
    let db = connect("mem://").await?;
    db.use_ns("test").use_db("room_row_presence").await?;
    assert!(!has_model_rows_on(&db, 8000).await?);
    db.query("CREATE tubi_relate:[pe:⟨24384_1⟩, 7] SET dbnum = 8000;").await?.check()?;
    assert!(has_model_rows_on(&db, 8000).await?);
    assert!(!has_model_rows_on(&db, 7997).await?);
    db.query("CREATE inst_relate:one SET dbnum = 7997;").await?.check()?;
    assert!(has_model_rows_on(&db, 7997).await?);
    Ok(())
}

#[tokio::test]
async fn frozen_delivery_empty_list_does_not_cover_a_cold_library_with_rows() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("coverage").use_db("cold").await.unwrap();
    db.query("CREATE inst_relate:present SET dbnum = 8000;").await.unwrap().check().unwrap();
    assert!(has_model_rows_on(&db, 8000).await.unwrap());
    let task_can_stamp = room_recompute_uncovered(Some(&[]), &[])
        .is_some_and(|missing| missing.is_empty());
    assert!(!task_can_stamp, "持久行还在，零根不能证明整库对齐");
}
