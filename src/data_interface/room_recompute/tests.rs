use super::*;
use crate::fast_model::room_resident::PanelDelta;
use e3d_model::ledger::{ChangeKind, LedgerEntry};

/// 任务表 `room_rebuild` 那行的 `result` 就是回执逐库的那一行，再加 `status` 与 `trigger`
/// （Spec 036 FR-022 / FR-023）。空根清单那一支照样带数：没盖章、带原因、有模型行、零根。
#[test]
fn room_rebuild_task_result_is_the_library_row_plus_status_and_trigger() {
    use crate::data_interface::task_registry::{
        TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState,
    };

    let registry = TaskRegistry::default();
    let done = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
        true,
        "整库重算完成并盖章：根 12、成员边 340".to_string(),
        LibraryRecomputeNumbers {
            has_model_rows: Some(true),
            roots: 12,
            covered: 12,
            relations: 340,
            elapsed_ms: 87,
        },
    );
    let unknown_plan = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
        false,
        "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章"
            .to_string(),
        LibraryRecomputeNumbers {
            has_model_rows: Some(true),
            ..Default::default()
        },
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

    // 没走到「有没有模型行」那一步就停了的库：那一格是 null，不是 false。
    let early = LibraryRoomRecomputeOutcome {
        stamped: false,
        detail: "读不出水位行: timeout".to_string(),
        ..Default::default()
    };
    let row = serde_json::to_value(early.for_library(6920)).unwrap();
    assert!(row["has_model_rows"].is_null(), "{row}");
    assert_eq!(row["roots"], 0);
}

/// 源码钉（Spec 036 FR-023）：「有没有模型行」与「根数」在空根清单那一支返回之前就记下。
///
/// 那一支是「库上有模型行、却不知道要算什么」——回执要把它列成「有模型、没重算到」。记数的两行若挨到那一支
/// 后面，这个库就带着「不知道有没有模型行」悄悄掉出「有模型的库」的分母。两个 `Ok(report)` 分支各记一次
/// 覆盖数与关系数：盖没盖章，写了多少都如实。
#[test]
fn the_empty_root_plan_branch_already_knows_the_library_has_model_rows() {
    let body = function_body(
        include_str!("../room_recompute.rs"),
        "async fn recompute_dbnum_room_edges_now_inner(",
    );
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
///
/// 只拿 MDB 声明（`expected_dbnums`）会漏掉「已经生成过模型、但不在声明里」的库——清边是全表删除，
/// 那些库的边被删掉后再也没人补（2026-11-17 实测）。
#[test]
fn room_rebuild_targets_is_the_union_of_every_source_that_can_own_room_edges() {
    let expected = vec![8000u32, 8001];
    let resident: BTreeSet<u32> = [8001u32, 8002].into_iter().collect();
    let registered = vec![(8002u32, "DESI".to_string()), (8003u32, "DESI".to_string())];
    let model_rows = vec![8003u32, 9001];
    let previous = vec![9001u32, 9002];

    let targets =
        room_rebuild_targets(&expected, &resident, &registered, &model_rows, &previous);

    assert_eq!(
        targets.into_iter().collect::<Vec<u32>>(),
        vec![8000, 8001, 8002, 8003, 9001, 9002],
        "五路并集、去重、升序；集外库（9001 / 9002）必须在内"
    );
}

/// 每一路单独都能把库带进来——少任何一路，那一类库就会在清边之后永久失联。
#[test]
fn room_rebuild_targets_admits_each_source_on_its_own() {
    let empty: BTreeSet<u32> = BTreeSet::new();
    let only = |targets: BTreeSet<u32>, dbnum: u32| {
        assert_eq!(
            targets.into_iter().collect::<Vec<u32>>(),
            vec![dbnum],
            "这一路单独也要把库带进来"
        );
    };
    only(room_rebuild_targets(&[7001], &empty, &[], &[], &[]), 7001);
    only(
        room_rebuild_targets(&[], &BTreeSet::from([7002u32]), &[], &[], &[]),
        7002,
    );
    only(
        room_rebuild_targets(&[], &empty, &[(7003, "DESI".to_string())], &[], &[]),
        7003,
    );
    only(room_rebuild_targets(&[], &empty, &[], &[7004], &[]), 7004);
    only(room_rebuild_targets(&[], &empty, &[], &[], &[7005]), 7005);
}

/// 五路都空就是空集；`0` 不是合法库号，不许混进清单。
#[test]
fn room_rebuild_targets_drops_the_empty_and_invalid_dbnum() {
    let empty: BTreeSet<u32> = BTreeSet::new();
    assert!(room_rebuild_targets(&[], &empty, &[], &[], &[]).is_empty());
    assert_eq!(
        room_rebuild_targets(
            &[0, 7006],
            &BTreeSet::from([0u32]),
            &[(0, "DESI".to_string())],
            &[7006],
            &[0]
        )
        .into_iter()
        .collect::<Vec<u32>>(),
        vec![7006]
    );
}

/// Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边、也没有房间边，不许进重建清单。
///
/// 2026-11-17 现场：29 个期望集之外另有 17 个库挂着欠账，全是 Meta 库。把它们拉进逐库重算，
/// 根清单必为空 → 命中「空清单不盖章」的拦截 → 整轮 `all_ok` 永假、`room_update_record`
/// 永远写不进去。这一格必须靠 `db_type` 剔掉，而不是靠根清单为空来兜。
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
        room_rebuild_targets(&[], &empty, &registered, &[], &[])
            .into_iter()
            .collect::<Vec<u32>>(),
        vec![8000],
        "水位这一路只收有模型半边的库"
    );
    // 别的路点名 Meta 库时照样收（它们是真的有边/有记录，不该被这一格吞掉）。
    assert_eq!(
        room_rebuild_targets(&[8191], &empty, &registered, &[], &[])
            .into_iter()
            .collect::<Vec<u32>>(),
        vec![8000, 8191]
    );
}

/// 「已经生成过模型」的持久证据按库去重、两张表取并集、空库行（`dbnum = NONE`）不算。
///
/// 这一路是「重新初始化房间模型」兜住集外库的唯一依据：它读错形状就等于那些库的边被
/// 全表清掉后再也补不回来。
#[tokio::test]
async fn dbnums_with_model_rows_unions_both_tables_and_skips_empty_rows() {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("isolated mem database");
    db.use_ns("room_recompute")
        .use_db("model_rows")
        .await
        .expect("fixture ns/db");
    db.query(
        "CREATE inst_relate:a SET dbnum = 8000; \
         CREATE inst_relate:b SET dbnum = 8000; \
         CREATE inst_relate:c SET dbnum = 8001; \
         CREATE inst_relate:empty SET dbnum = NONE; \
         CREATE tubi_relate:t SET dbnum = 8001; \
         CREATE tubi_relate:u SET dbnum = 9002;",
    )
    .await
    .expect("fixture transport")
    .check()
    .expect("fixture statements");

    let dbnums = dbnums_with_model_rows_on(&db)
        .await
        .expect("enumeration succeeds");
    assert_eq!(
        dbnums,
        vec![8000, 8001, 9002],
        "两张表取并集、按库去重、升序；dbnum 为 NONE 的行不算"
    );
}

/// 清扫器的两个旋钮：缺省 60 s / 2 库；覆盖值（含首尾空白）；非法值（0、负数、非数字、空串）退回缺省。
///
/// 纯函数接收 `Option<&str>`，不在多线程 `cargo test` 里 `set_var` / `remove_var` 改进程环境变量。
#[test]
fn debt_sweep_knobs_default_and_override() {
    assert_eq!(
        debt_sweep_interval_from(None),
        std::time::Duration::from_secs(60)
    );
    assert_eq!(debt_sweep_dbnums_per_tick_from(None), 2);

    assert_eq!(
        debt_sweep_interval_from(Some(" 15 ")),
        std::time::Duration::from_secs(15)
    );
    assert_eq!(debt_sweep_dbnums_per_tick_from(Some(" 5 ")), 5);

    // 0 与非数字都退回缺省：0 会让清扫器空转或一轮不干活，不能照抄。
    for bad in ["", "   ", "0", "-3", "abc"] {
        assert_eq!(
            debt_sweep_interval_from(Some(bad)),
            std::time::Duration::from_secs(60),
            "bad interval={bad:?}"
        );
        assert_eq!(
            debt_sweep_dbnums_per_tick_from(Some(bad)),
            2,
            "bad per_tick={bad:?}"
        );
    }
}

/// `debt_sweep_health()` 在没跑过时是「还没跑过」，不是「零欠账」——两者不能混。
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

/// 问题 1a：排在前面的库持续补不上时，轮转 + 退避保证后面的欠账好库下一拍就能被扫到。
#[tokio::test]
async fn debt_sweep_reaches_trailing_libraries_when_leading_ones_keep_failing() {
    use crate::data_interface::task_registry::TaskRegistry;

    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let mut owed = vec![
        (8880, "欠一次整库重算".to_string()),
        (8881, "欠一次整库重算".to_string()),
        (8882, "欠一次整库重算".to_string()),
        (8883, "欠一次整库重算".to_string()),
    ];

    // 第 1 拍（limit = 2）：尝试 8880、8881，两者持续失败。
    let tick1 = sweep_candidates_with(&state, &registry, "P", Some(owed.clone()), 2, |dbnum| async move {
        LibraryRoomRecomputeOutcome::whole_library(
            dbnum >= 8882,
            format!("dbnum={dbnum} 根清单取不出"),
        )
    })
    .await;
    let attempted1: Vec<u32> = tick1
        .swept
        .iter()
        .filter(|item| item["scope"] == "whole_library")
        .map(|item| item["dbnum"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(attempted1, vec![8880, 8881]);

    // 第 2 拍（limit = 2）：8880、8881 仍排在欠账名单最前面，但因轮转游标（指在 8881）且处于退避期，
    // 8882、8883 立刻轮到并补齐。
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
            (
                item["dbnum"].as_u64().unwrap() as u32,
                item["verdict"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        attempted2,
        vec![(8882, "盖上了".to_string()), (8883, "盖上了".to_string()),],
        "前排坏库不得饿死后排好库: {:?}",
        tick2.swept
    );

    // 8882、8883 已盖章退场，再跑一拍验证 8880、8881 退避到期（1 拍冷却已过）后仍会重试，不是永久放弃。
    owed.retain(|(dbnum, _)| *dbnum < 8882);
    let tick3 = sweep_candidates_with(&state, &registry, "P", Some(owed), 2, |dbnum| async move {
        LibraryRoomRecomputeOutcome::whole_library(
            false,
            format!("dbnum={dbnum} 根清单取不出"),
        )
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
    use crate::data_interface::task_registry::TaskRegistry;

    let _held_a = crate::data_interface::batch_worker::lock_dbnum_task(8884).await;
    let _held_b = crate::data_interface::batch_worker::lock_dbnum_task(8885).await;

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
    assert_eq!(
        whole_lib,
        vec![8890, 8891],
        "跳过的库不占名额，真正重算满 2 个才停"
    );
}

/// 问题 2：持续同因失败不刷爆任务表——只在首次失败、原因/欠账状态变化、或恢复成功时写任务行，
/// 同时失败次数与退避状态如实反映在 health 的 `failures` 里。
#[tokio::test]
async fn debt_sweep_deduplicates_repeated_identical_failures_in_task_registry_and_exposes_health()
 {
    use crate::data_interface::task_registry::{
        TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState,
    };

    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();
    let book = std::sync::Mutex::new(default_debt_sweep_book());

    // 拍 1：首次失败 -> 写 1 条失败任务行，首次失败仅轮转不额外跳过拍（remaining = 0）。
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
                LibraryRoomRecomputeOutcome::whole_library(
                    false,
                    "读不出水位行: timeout".to_string(),
                )
            },
        ),
    )
    .await;
    assert_eq!(
        registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
        1
    );
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 1);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 0);
    }

    // 拍 2：再次尝试仍是同一欠账+同一失败原因 -> 不新增任务行，失败次数涨到 2，接下来跳过 1 拍（拍 3 冷却）。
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
                LibraryRoomRecomputeOutcome::whole_library(
                    false,
                    "读不出水位行: timeout".to_string(),
                )
            },
        ),
    )
    .await;
    assert_eq!(
        registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
        1,
        "同一欠账状态下同样原因连续失败不得重复写任务行"
    );
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 2);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 1);
    }

    // 拍 3 跳过冷却，拍 4 到期重试且失败原因变了 -> 写第 2 条失败任务行，失败次数涨到 3，接下来跳过 2 拍（拍 5、6）。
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
                    LibraryRoomRecomputeOutcome::whole_library(
                        false,
                        "根清单取不出: missing file".to_string(),
                    )
                },
            ),
        )
        .await;
    }
    assert_eq!(
        registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
        2,
        "失败原因变化时要补记一条新任务行"
    );
    {
        let snap = book.lock().unwrap().clone();
        assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 3);
        assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 2);
    }

    // 拍 5、6 跳过冷却，拍 7 重试恢复成功 -> 写第 3 条（成功）任务行，且清空 failures 账。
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
                    LibraryRoomRecomputeOutcome::whole_library(
                        true,
                        "整库重算完成并盖章：根 3、成员边 5".to_string(),
                    )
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

/// 问题 3：单拍 panic 后 `in_flight` 由守卫复位成 `false`，留痕进 health，且下一拍照常执行。
#[tokio::test]
async fn debt_sweep_recovers_after_single_tick_panic_and_resets_in_flight() {
    use crate::data_interface::task_registry::TaskRegistry;

    let book = std::sync::Mutex::new(default_debt_sweep_book());
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let registry = TaskRegistry::default();

    // 第一拍在异步体内先确认 in_flight 已被守卫置为 true，随后触发 panic。
    run_sweep_tick_in(&book, &state, async {
        assert_eq!(
            book.lock().unwrap()["in_flight"],
            serde_json::json!(true),
            "进入单拍时守卫应立起 in_flight"
        );
        panic!("模拟单拍意外炸掉");
    })
    .await;

    let after_panic = book.lock().unwrap().clone();
    assert_eq!(
        after_panic["in_flight"],
        serde_json::json!(false),
        "panic 展开后守卫必须复位 in_flight"
    );
    assert!(
        after_panic["skipped"]
            .as_str()
            .is_some_and(|s| s.contains("模拟单拍意外炸掉")),
        "skipped 留痕: {after_panic}"
    );
    assert_eq!(
        after_panic["last_panic"]["message"],
        serde_json::json!("模拟单拍意外炸掉")
    );

    // 第二拍照常继续补账，last_swept 正常更新，last_panic 历史留痕保留备查。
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
                LibraryRoomRecomputeOutcome::whole_library(
                    true,
                    "整库重算完成并盖章".to_string(),
                )
            },
        ),
    )
    .await;

    let after_next = book.lock().unwrap().clone();
    assert_eq!(after_next["in_flight"], serde_json::json!(false));
    assert_eq!(after_next["skipped"], serde_json::Value::Null);
    assert_eq!(
        after_next["last_swept"][0]["dbnum"],
        serde_json::json!(6921)
    );
    assert_eq!(
        after_next["last_swept"][0]["verdict"],
        serde_json::json!("盖上了")
    );
    assert_eq!(
        after_next["last_panic"]["message"],
        serde_json::json!("模拟单拍意外炸掉"),
        "曾发生过的 panic 在 last_panic 留痕不静默抹掉"
    );
}

/// 顺手第 1 项与第 4 项：共用欠账评估纯函数行为一致，且整库重算入口统一串行拿 `lock_dbnum_task`。
#[test]
fn evaluate_alignment_debt_splits_scope_and_recompute_locks_dbnum_task() {
    use crate::data_interface::dbnum_state::DbnumState;

    let snapshot = evaluate_alignment_debt(
        "gen-now",
        Some(BTreeSet::from([7001, 7002, 7003])),
        vec![
            // 已对齐：不欠
            DbnumState {
                dbnum: 7001,
                model_room_generation: Some("gen-now".into()),
                ..Default::default()
            },
            // 代号旧：期望集内欠
            DbnumState {
                dbnum: 7002,
                model_room_generation: Some("gen-old".into()),
                ..Default::default()
            },
            // 期望集外代号旧：进 outside_scope
            DbnumState {
                dbnum: 7999,
                model_room_generation: Some("gen-old".into()),
                ..Default::default()
            },
        ],
        |_| Vec::new(),
    );
    // 7003 在期望集内且缺水位行，也必须被点进 owed_in_scope。
    let in_scope: Vec<u32> = snapshot.owed_in_scope.iter().map(|d| d.dbnum).collect();
    let outside: Vec<u32> = snapshot
        .owed_outside_scope
        .iter()
        .map(|d| d.dbnum)
        .collect();
    assert_eq!(in_scope, vec![7002, 7003]);
    assert_eq!(outside, vec![7999]);

    let source = include_str!("../room_recompute.rs");
    let entry_body = function_body(
        source,
        "pub(crate) async fn recompute_dbnum_room_edges_now(",
    );
    assert!(
        entry_body.contains("lock_dbnum_task(dbnum).await"),
        "startup_alignment / startup_full_init / rooms_rebuild 共用的整库重算入口必须持库任务锁: {entry_body}"
    );
    let targeted_startup = source
        .split_once("async fn apply_targeted_room_update_for_dbnum(")
        .expect("startup targeted updater")
        .1
        .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
        .expect("end of startup targeted updater")
        .0;
    let lock_pos = targeted_startup
        .find("lock_dbnum_task(dbnum).await")
        .expect("启动针对性房间增量写本库前也要持库任务锁");
    let write_pos = targeted_startup
        .find("recompute_dbnum_room_edges(")
        .expect("targeted write");
    assert!(lock_pos < write_pos);
}

/// Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边、也没有房间边：不许被点名欠账。
///
/// 2026-11-17 现场：29 个期望集之外还挂着 17 个库，全是 DICT / MISC / COMM / SYST，
/// `owed_outside_scope` 被这些假欠账占满，真正欠账的设计库看不出来。
#[test]
fn evaluate_alignment_debt_never_owes_for_meta_libraries() {
    use crate::data_interface::dbnum_state::DbnumState;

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
            // 设计库代号旧：照常欠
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
    assert!(
        outside.is_empty(),
        "Meta 库没有房间边可算，不许进欠账名单: {outside:?}"
    );
}

#[test]
fn debt_sweep_guards_skip_when_paused_or_edge_recompute_in_flight() {
    assert_eq!(sweep_guard_skip_reason(false, false), None);
    assert_eq!(
        sweep_guard_skip_reason(true, false),
        Some("队列处于暂停状态")
    );
    assert_eq!(
        sweep_guard_skip_reason(false, true),
        Some("整库房间重建在飞")
    );
    assert_eq!(
        sweep_guard_skip_reason(true, true),
        Some("队列处于暂停状态")
    );
    // 在未装常驻模型的纯单测进程内调用不会污染 LAST_SWEEP。
    trigger_immediate_debt_sweep();
    assert_eq!(
        debt_sweep_health()["skipped"],
        serde_json::json!("还没跑过")
    );
}

#[tokio::test]
async fn debt_sweep_prioritizes_parked_hits_and_continues_while_candidates_remain() {
    use crate::data_interface::task_registry::TaskRegistry;

    let registry = TaskRegistry::default();
    // dbnum 段与 `debt_sweep_skipped_in_flight_libraries_do_not_consume_tick_limit`（8884/8885/
    // 8890–8892）错开：两条测试并行跑时都会对库加 `try_lock_dbnum_task`，共用一个库号就会
    // 互相把对方当成「有任务在飞」而跳过（2026-11-17 实测）。
    let owed: Vec<(u32, String)> = [8900, 8901, 8902, 8903]
        .into_iter()
        .map(|dbnum| (dbnum, "欠一次整库重算".to_string()))
        .collect();

    // 8903 有跨库停放命中：排到本拍最前；名额用满后还有未冷却候选 → 立即续扫。
    let state = std::sync::Mutex::new(DebtSweepState::default());
    let tick = sweep_candidates_prioritized(
        &state,
        &registry,
        "P",
        Some(owed.clone()),
        2,
        |dbnum| dbnum == 8903,
        |dbnum| async move {
            LibraryRoomRecomputeOutcome::whole_library(
                false,
                format!("dbnum={dbnum} 根清单取不出"),
            )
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

    // 名单一拍扫完：没有剩余候选，不立即空转。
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

/// 方案 S（issue #153）：清扫器准入纯函数复用 `scope_for_task`（停放优先、换代段次之、ACK 过期点名）
/// 与 `unaccounted_stray_generations` 护栏（重启前未记账 stray 代号退整库）。
#[test]
fn debt_sweep_plans_targeted_from_parked_and_swaps_and_falls_back_on_broken_chain_or_unaccounted_stray()
{
    let swap_g1_g2 = PanelSwap {
        from_generation: "g1".to_string(),
        to_generation: "g2".to_string(),
        panels: moved_panel(),
    };
    let parked_g1_g2 = parked("g1", "g2", 7998, &[40600]);
    let alignment = DurableAlignment {
        library: Some("g1".to_string()),
        resident: "g2".to_string(),
        stray: Vec::new(),
        stray_written_here: Vec::new(),
    };

    // 停放段与换代段同在时停放优先（免重复反查）。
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

    // 无停放段但换代段账本接得通 → 走换代段定向（典型：未被命中的其它已建库）。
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

    // 重启后账本与停放槽全空 → 退整库。
    assert_eq!(
        plan_debt_sweep_scope(&alignment, &[], &[], &[]),
        RoomRecomputeScope::WholeLibrary
    );

    // 重启前遗留的未记账 stray 代号（既不在链上、也不是本进程写的）→ 退整库。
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

/// 方案 S（issue #153）：清扫器定向结果在 `/health.room_build.debt_sweep.last_swept` 报
/// `scope: "targeted"`、重算根数与耗时，在任务表 `room_rebuild` 记 `scope: "dbnum_targeted"`。
#[tokio::test]
async fn debt_sweep_records_targeted_scope_roots_and_task_payload() {
    use crate::data_interface::task_registry::{TASK_KIND_ROOM_REBUILD, TaskRegistry};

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
            LibraryRoomRecomputeOutcome::targeted(
                true,
                "定向重算完成并盖章：根 1/1、成员边 0，耗时 12ms".to_string(),
                Some(1),
                Some(12),
            )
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
/// 该入口先按 `plan_debt_sweep_scope` 判准入，定向走共享的 `recompute_targeted_for_library`，
/// 成功盖章后只清消费过的停放段（`clear_consumed`），定不了退 `recompute_dbnum_room_edges_untracked`。
#[test]
fn debt_sweep_targeted_execution_shares_core_and_clears_only_consumed_parked_after_stamp() {
    let source = include_str!("../room_recompute.rs");
    let sweep = function_body(source, "async fn sweep_once() -> SweepOutcome {");
    assert!(
        sweep.contains("recompute_dbnum_room_edges_for_debt_sweep"),
        "sweep_once 必须接入方案 S 的定向优先执行体: {sweep}"
    );
    let body = function_body(
        source,
        "async fn recompute_dbnum_room_edges_for_debt_sweep(dbnum: u32) -> LibraryRoomRecomputeOutcome {",
    );
    let plan = body
        .find("plan_debt_sweep_scope(&alignment, &swaps, &parked, &acked)")
        .expect("先按共用准入纯函数判范围");
    let targeted = body
        .find("recompute_targeted_for_library(")
        .expect("定向调用共享核心");
    let stamp = body
        .find("stamp_dbnum_room_generation(dbnum, &generation, \"定向\")")
        .expect("定向成功后盖章");
    let clear = body
        .find("room_reverse::clear_consumed(dbnum, &used_parked)")
        .expect("盖章后只清消费过的停放段");
    let fallback = body
        .find("TargetedRecomputeOutcome::FallbackToWholeLibrary")
        .expect("定不了退整库分支");
    assert!(
        plan < targeted && targeted < stamp && stamp < clear && clear < fallback,
        "准入 → 定向核心 → 盖章 → 只清消费过的停放段 → 定不了退整库，顺序不能乱: {body}"
    );
    assert!(
        body[fallback..].contains("recompute_dbnum_room_edges_untracked(dbnum)"),
        "FallbackToWholeLibrary 必须退整库兜底"
    );
    assert!(
        !body.contains("room_reverse::clear("),
        "定向路径不许整槽清停放物（并发新停进来的要留着）"
    );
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
    assert!(
        room_definition_change(&[entry("?", ChangeKind::Unresolved, 4)]).is_none(),
        "连是什么都读不出的条目不算"
    );
    for (noun, kind) in [
        ("PANE", ChangeKind::AttributesModified),
        ("pane", ChangeKind::Created),
        ("FRMW", ChangeKind::AttributesModified),
        ("SBFR", ChangeKind::Reparented),
        ("CWALL", ChangeKind::MembersChanged),
        ("CFLOOR", ChangeKind::Deleted),
    ] {
        let reason = room_definition_change(&[
            entry("BRAN", ChangeKind::AttributesModified, 1),
            entry(noun, kind, 7),
        ])
        .unwrap_or_else(|| panic!("{noun} {kind:?} 必须触发"));
        assert!(
            reason.contains(&noun.to_ascii_uppercase()) && reason.contains("24383/7"),
            "{reason}"
        );
    }
}

/// 原因点名前 5 个，多了说总数。
#[test]
fn the_reason_names_a_bounded_sample() {
    let entries: Vec<_> = (0..8)
        .map(|id| entry("PANE", ChangeKind::AttributesModified, id))
        .collect();
    let reason = room_definition_change(&entries).unwrap();
    assert!(
        reason.starts_with("8 个房间定义族元素变了，例如 "),
        "{reason}"
    );
    assert_eq!(reason.matches("PANE 24383/").count(), 5, "{reason}");
}

/// 工作项：`RoomOnly`，目标是库不是根，一窗一条（同键去重）。
#[test]
fn the_room_only_item_targets_the_library_not_a_root() {
    let item = room_only_work_item(7997, "DESI", 163);
    assert_eq!(item.action, ModelWorkAction::RoomOnly);
    assert_eq!(item.target_refno, "dbnum=7997");
    assert_eq!((item.dbnum, item.source_end_sesno), (7997, 163));
    assert!(item.noun.is_empty());
    assert!(
        !item.action.is_room_recalc(),
        "它要随 side_actions 交给任务，不能被 `is_room_recalc` 那道旧过滤拦下"
    );
}

/// 源码钉（d-819 / ADR-073 D13 / 源码钉 17）：接线的三处各在其位——规划器从账本判房间定义族并排
/// `RoomOnly`；执行体把「要不要」交出去；收尾段在**刷盘之后、收尾之前**、`flush.all_acked()` 门内跑，
/// 跑不齐就扣 `all_roots_ok`。
/// 从 `start` 起到第一行只有 `}` 的地方（LF / CRLF 都认）。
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
        include_str!("../window_root_plan.rs"),
        "pub(crate) async fn build_model_update_plan_from_window(",
    );
    assert!(
        body.contains("room_definition_change(")
            && body.contains("sources.plan.ledger.entries()"),
        "规划器从本窗账本判房间定义族: {body}"
    );
    assert!(body.contains("room_only_work_item("), "排 RoomOnly 工作项");

    let worker = concat!(
        include_str!("../batch_worker/task_context.rs"),
        "\n",
        include_str!("../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../batch_worker/runner.rs"),
        "\n",
        include_str!("../batch_worker.rs"),
    );
    let executor = worker
        .split_once("async fn execute_frozen_batch_body(")
        .expect("执行体")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("执行体边界")
        .0;
    assert!(
        executor.contains("room_recompute::request_for_task("),
        "执行体把「要不要整库重算」交出去: {executor}"
    );
    // 第三条触发（电平型）：两个执行体都在开工前对齐**之后**、冻好本任务的计算器之后读库上那一格、喂给
    // `request_for_task`。顺序要紧——对齐之前读到的常驻代号是上一代，比对会白点一次（或漏点一次）；常驻代号
    // 从冻好的那台取（`rooms.generation()`，H1 2026-09-19），不另读生命周期——准入链的终点与收尾定向重算用的
    // 计算器必须是同一台。
    for (label, body) in [
        ("批次执行体", executor),
        (
            "ModelOnly 执行体",
            function_body(worker, "async fn execute_model_only_body("),
        ),
    ] {
        let refresh = body
            .find("refresh_room_reference_before_task(job.dbnum)")
            .unwrap_or_else(|| panic!("{label}: 开工前对齐"));
        let frozen = body
            .find("TaskRoomCalculator::freeze()")
            .unwrap_or_else(|| panic!("{label}: 一任务一台，对齐之后冻一次"));
        let owed = body
            .find("room_recompute::durable_alignment(job.dbnum, rooms.generation())")
            .unwrap_or_else(|| {
                panic!("{label}: 要拿本任务冻的计算器代号读库上的整库对齐代号（第三条触发 / 定向准入）: {body}")
            });
        let parked = body
            .find("room_recompute::parked_for_task(job.dbnum, alignment.as_ref())")
            .unwrap_or_else(|| panic!("{label}: 停放链（U3 b 档）按库上那一格取: {body}"));
        let swaps = body
            .find("room_recompute::swaps_for_task(alignment.as_ref())")
            .unwrap_or_else(|| panic!("{label}: 换代段账本（M1）按库上那一格取: {body}"));
        // F3（2026-09-19）：投影里本库每一根 ACK 的房间代号也在读过库上那一格之后取、喂给 `request_for_task`——
        // 库上已与常驻同代时代号不等的根就是欠账本身（空段定向），链接得通时代号不在链上的根一并点名。
        let acked = body
            .find("room_recompute::acked_roots_for_task(job.dbnum, alignment.as_ref())")
            .unwrap_or_else(|| {
                panic!("{label}: 投影里 ACK 的房间代号（F3）按库上那一格取: {body}")
            });
        let request = body
            .find("room_recompute::request_for_task(")
            .unwrap_or_else(|| panic!("{label}: request_for_task"));
        assert!(
            refresh < frozen
                && frozen < owed
                && owed < parked
                && parked < swaps
                && swaps < acked
                && acked < request,
            "{label}: 对齐 → 冻计算器 → 读库上那一格 → 取停放链 → 取账本 → 取 ACK 代号 → 合成触发，顺序不能乱"
        );
        assert!(
            body.contains("alignment.as_ref(),")
                && body.contains("&swaps,")
                && body.contains("&parked,")
                && body.contains("&acked,"),
            "{label}: 库上那一格、账本段、停放链与 ACK 代号要真的传进 request_for_task（三条触发、定向准入与 F3 点名都从它出发）: {body}"
        );
        assert!(
            body.contains("room_calculator: rooms.frozen().cloned(),"),
            "{label}: 冻的那台随回执交给收尾段，定向重算复用它（H1）: {body}"
        );
        assert!(
            !body.contains("resident_room_generation()"),
            "{label}: 常驻代号只从冻好的那台取，不另读生命周期（H1）"
        );
    }
    // ModelOnly 执行体同样：启动追平窗口与稳态窗口共用同一条规划入口，`RoomOnly` 工作项随
    // `side_actions` 进来，这里此前硬编码 `room_recompute: None`，停机期间的 PANE 改动被静默吃掉。
    let model_only = function_body(worker, "async fn execute_model_only_body(");
    assert!(
        model_only.contains("room_recompute::request_for_task(")
            && model_only.contains("Some(&room_reference)"),
        "ModelOnly 执行体也要把「要不要整库重算」交出去（三条触发都带上）: {model_only}"
    );
    // 规划失败的早退（模型半边没跑）仍是 `None`；跑完的那一份回执必须接住上面那句的结果。
    assert_eq!(
        model_only.matches("room_recompute: None").count(),
        1,
        "只有规划失败的早退才硬编码不重算: {model_only}"
    );
    assert!(
        model_only.contains("whole_library_model_only(job)"),
        "整库重排（起点 0）每一根都刚算过，不再空转一遍: {model_only}"
    );
    // 栅栏（等刷盘）自 2026-09-18 起在追平门之外，房间重算与模型收尾判决仍在追平门之内；
    // 三者的先后不变：刷盘之后、判决之前。
    let tail = worker
        .split_once(
            "let flush = if model_half_awaits_durable(initialization_closed_task, &job.db_type)",
        )
        .expect("DESI durable 栅栏")
        .1
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("收尾那一笔")
        .0;
    let flush = tail.find("await_units_durable(").expect("先等刷盘");
    let rooms = tail
        .find("run_room_recompute(")
        .expect("房间重算（定向 / 整库）在收尾段，带着 T 好对 DbSet@T 的根清单自证覆盖面");
    let outcome = tail.find("model_outcome_of(flush").expect("模型收尾判决");
    assert!(
        flush < rooms && rooms < outcome,
        "刷盘之后、模型收尾判决之前: {tail}"
    );
    assert!(
        tail.contains("let task_rooms = result.room_calculator.clone();")
            && tail.contains("task_rooms.as_ref(),")
            && tail.contains("file_latest_sesno,"),
        "分派带着本任务开工冻的那台计算器（定向复用它，H1）与 T: {tail}"
    );
    assert!(
        tail.contains("Some(request) if flush.all_acked()"),
        "刷盘没齐就不跑（那批根已判死）: {tail}"
    );
    assert!(
        tail.contains("outcome.all_roots_ok = false"),
        "算不齐扣 all_roots_ok、水位不盖: {tail}"
    );
    // 覆盖面不全（投影里没有本库全部根）只算「触到的根更新了」：durable 侧「整库对齐到这一代」那一格
    // 不许盖——盖了就是替没算过的根说话，正是 D14 要挡的「拿上一代的边冒充这一版」。
    assert!(
        tail.contains("RoomRecomputeVerdict::library_generation")
            && tail.contains("RoomRecomputeVerdict::rooms_ok"),
        "收尾要分开问两句：算齐了没有（水位）、覆盖整库了没有、对齐到哪一代（对齐代号）: {tail}"
    );

    // 旧过滤（「房间重算项不在内」）不得把 RoomOnly 拦在 side_actions 之外。
    let manual = include_str!("../manual_update.rs");
    assert!(
        manual.contains("&& !item.action.is_room_recalc()"),
        "side_actions 的过滤只拦 RoomRecalc*，RoomOnly 经它交给任务"
    );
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
    assert!(request_for_task(&[], None, None, &[], &[], &[]).is_none());
    assert!(
        request_for_task(
            &[],
            Some(&RoomReferenceRefresh::Rebuilt {
                previous_key: Some("a".into()),
                key: "b".into(),
                generation_changed: false,
                generation: "g".into(),
                previous_generation: Some("g".into()),
                diff: None,
                panels: None,
                elapsed_ms: 1,
            }),
            None,
            &[],
            &[],
            &[],
        )
        .is_none(),
        "文件前进但房间 / 面板没变：代号不变，不重算"
    );
    assert!(
        request_for_task(
            &[],
            Some(&RoomReferenceRefresh::Unchanged { key: "a".into() }),
            Some(&alignment(Some("g"), "g")),
            &[],
            &[],
            &[],
        )
        .is_none(),
        "库上与常驻同一代：不欠"
    );
    let planned =
        request_for_task(std::slice::from_ref(&item), None, None, &[], &[], &[]).unwrap();
    assert!(planned.reason.contains("房间定义族"), "{planned:?}");
    assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
    let swapped = request_for_task(
        &[],
        Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: None,
            key: "b".into(),
            generation_changed: true,
            generation: "b-gen".into(),
            previous_generation: None,
            diff: Some("removed=1 recalc=0".into()),
            panels: None,
            elapsed_ms: 1,
        }),
        None,
        &[],
        &[],
        &[],
    )
    .unwrap();
    assert!(
        swapped.reason.contains("换了房间代号") && swapped.reason.contains("removed=1"),
        "{swapped:?}"
    );
    // 第三条：库上欠着，原因原样带进来；单独一条也触发。
    let owed = request_for_task(
        &[],
        None,
        Some(&alignment(Some("old"), "new")),
        &[],
        &[],
        &[],
    )
    .unwrap();
    assert!(owed.reason.contains("old ≠ 此刻常驻代号 new"), "{owed:?}");
    assert_eq!(owed.scope, RoomRecomputeScope::WholeLibrary);
    let all = request_for_task(
        std::slice::from_ref(&item),
        Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: None,
            key: "b".into(),
            generation_changed: true,
            generation: "new".into(),
            previous_generation: None,
            diff: None,
            panels: None,
            elapsed_ms: 1,
        }),
        Some(&alignment(None, "new")),
        &[],
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(
        all.reason.matches("；").count(),
        2,
        "三条触发合成一句: {all:?}"
    );
}

fn swap(from: &str, to: &str, panels: PanelDelta) -> PanelSwap {
    PanelSwap {
        from_generation: from.into(),
        to_generation: to.into(),
        panels,
    }
}

fn moved_panel() -> PanelDelta {
    use crate::fast_model::room_resident::{PanelBounds, PanelMove};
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

/// 定向准入的真值表（ADR-073 D13 反查，2026-09-17；H1 / M1 2026-09-19 改成沿账本接段）：只有「库上盖过 + 本任务冻得出
/// 计算器 + 换代段账本里从库上那一代到冻的这一代接得通、每一段面板变化非空」才定向；缺任何一条整库——库上更早 /
/// 从没盖过、常驻说不出代号、账本里那一段面板变化为空（换代另有原因）、账本空（重启后）、对齐与冻计算器之间又换了
/// 一代而账本没有后一段。定向时把链上各段原样带走，终点就是冻的那一代。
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
    assert_eq!(
        targeted.targeted_generation(),
        Some("g2"),
        "准入链的终点就是冻的那一代"
    );
    assert_eq!(RoomRecomputeScope::WholeLibrary.targeted_generation(), None);
    for (label, library, resident, ledger) in [
        ("库上是更早的代", Some("g0"), Some("g2"), vec![own.clone()]),
        ("库上从没盖过", None, Some("g2"), vec![own.clone()]),
        (
            "常驻说不出代号（冻不出）",
            Some("g1"),
            None,
            vec![own.clone()],
        ),
        (
            "面板变化为空（换代另有原因）",
            Some("g1"),
            Some("g2"),
            vec![swap("g1", "g2", PanelDelta::default())],
        ),
        (
            "账本空（重启后 / 从没换过代）",
            Some("g1"),
            Some("g2"),
            Vec::new(),
        ),
        (
            "账本里的段不从库上那一代起",
            Some("g1"),
            Some("g2"),
            vec![swap("g0", "g2", delta.clone())],
        ),
        (
            // H1（2026-09-19）：对齐装上 g2、冻计算器时常驻已是 g3，账本里没有 g2 → g3——这一段说不了 g2 → g3。
            "对齐与冻计算器之间又换了一代，账本没有后一段",
            Some("g1"),
            Some("g3"),
            vec![own.clone()],
        ),
    ] {
        assert_eq!(
            scope_for_task(library, resident, &ledger, &[], &[]),
            RoomRecomputeScope::WholeLibrary,
            "{label}"
        );
    }
    // M1：账本里有 g2 → g3（ensure 重建时记的）就接上——两段都反查、按冻的 g3 算。
    let ensure = swap("g2", "g3", delta.clone());
    assert_eq!(
        scope_for_task(
            Some("g1"),
            Some("g3"),
            &[own.clone(), ensure.clone()],
            &[],
            &[]
        ),
        RoomRecomputeScope::Targeted {
            swaps: vec![own.clone(), ensure.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g3".into(),
        },
        "对齐与冻之间换的那一代账本里有：两段接起来定向"
    );
    // 账本里的段不分谁记的：本任务 `Unchanged`（ensure 先重建了），库上 g1、冻 g2、账本 g1 → g2 → 定向。
    assert_eq!(
        scope_for_task(
            Some("g1"),
            Some("g2"),
            &[ensure.clone(), own.clone()],
            &[],
            &[]
        ),
        targeted,
        "谁重建谁记，谁来接都接得上（M1）"
    );
    // 库上已是这一代：不欠；问到这里的（规划器排了 `RoomOnly`）按整库办。
    assert_eq!(
        scope_for_task(Some("g2"), Some("g2"), &[own.clone()], &[], &[]),
        RoomRecomputeScope::WholeLibrary
    );
    // `request_for_task` 把范围带上：三条触发同时点亮（规划器 + 换代 + ③）仍是定向，多一句说接了哪几段。
    let item = room_only_work_item(7997, "DESI", 163);
    let request = request_for_task(
        std::slice::from_ref(&item),
        Some(&RoomReferenceRefresh::Rebuilt {
            previous_key: Some("k1".into()),
            key: "k2".into(),
            generation_changed: true,
            generation: "g2".into(),
            previous_generation: Some("g1".into()),
            diff: None,
            panels: Some(delta.clone()),
            elapsed_ms: 1,
        }),
        Some(&alignment(Some("g1"), "g2")),
        &[own.clone()],
        &[],
        &[],
    )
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

/// 准入链的真值表（U3 b 档，2026-09-17；M1 2026-09-19 账本段并入）：从库上那一代出发沿停放物 / 账本段 `from → to`
/// 逐段接，接到冻的那一代就定向——只停放链 / 停放链 + 账本段 / 两段停放接起来按链序 / 库上已越过的一段不要 /
/// 同一起点停放段优先于同两代的账本段（免一次反查）/ 一条路断了换另一条；链断 / 绕圈 / 库上从没盖过 / 常驻说不出
/// 代号 / 账本段面板变化为空而链要靠它 → 整库。`request_for_task` 接了哪几段各多一句原因。
#[test]
fn the_admission_walks_the_parked_chain_from_the_library_generation_to_the_resident() {
    let delta = moved_panel();
    let g1_g2 = parked("g1", "g2", 7_997, &[10, 11]);
    let g2_g3 = parked("g2", "g3", 7_999, &[12]);

    // 只停放链：本任务没换代，库上 g1，停放 g1→g2，冻 g2。
    assert_eq!(
        scope_for_task(Some("g1"), Some("g2"), &[], &[g1_g2.clone()], &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone()],
            stale_roots: Vec::new(),
            generation: "g2".into(),
        }
    );
    // 停放链 + 账本段：库上 g1，停放 g1→g2，账本 g2→g3（本任务自己那一次重建），冻 g3。
    let chained = scope_for_task(
        Some("g1"),
        Some("g3"),
        &[swap("g2", "g3", delta.clone())],
        &[g1_g2.clone()],
        &[],
    );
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
    // 两段停放接起来：库上 g1，停放 g1→g2、g2→g3（先后无关），冻 g3；用到的按链的顺序排。
    assert_eq!(
        scope_for_task(
            Some("g1"),
            Some("g3"),
            &[],
            &[g2_g3.clone(), g1_g2.clone()],
            &[]
        ),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone(), g2_g3.clone()],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    // 库上已越过的一段不要：库上 g2，停放 g1→g2、g2→g3，冻 g3。
    assert_eq!(
        scope_for_task(
            Some("g2"),
            Some("g3"),
            &[],
            &[g1_g2.clone(), g2_g3.clone()],
            &[]
        ),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g2_g3.clone()],
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    // 同一起点停放段优先：库上 g1，槽里 g1→g2，账本也有 g1→g2，冻 g2——用停放的（元素已在手，免一次反查）。
    assert_eq!(
        scope_for_task(
            Some("g1"),
            Some("g2"),
            &[swap("g1", "g2", delta.clone())],
            &[g1_g2.clone()],
            &[]
        ),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: vec![g1_g2.clone()],
            stale_roots: Vec::new(),
            generation: "g2".into(),
        }
    );
    // 一条路断了换另一条：库上 g1，停放 g1→g2 到不了 g3，账本有 g1→g3——走账本那条。
    assert_eq!(
        scope_for_task(
            Some("g1"),
            Some("g3"),
            &[swap("g1", "g3", delta.clone())],
            &[g1_g2.clone()],
            &[]
        ),
        RoomRecomputeScope::Targeted {
            swaps: vec![swap("g1", "g3", delta.clone())],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g3".into(),
        }
    );
    for (label, library, resident, ledger, slot) in [
        (
            "链断：停放 g2→g3，库上 g1",
            Some("g1"),
            Some("g3"),
            Vec::new(),
            vec![g2_g3.clone()],
        ),
        (
            "链断：停放 g1→g2 到不了冻的 g3",
            Some("g1"),
            Some("g3"),
            Vec::new(),
            vec![g1_g2.clone()],
        ),
        (
            "绕圈：g1→g2、g2→g1，冻 g3",
            Some("g1"),
            Some("g3"),
            Vec::new(),
            vec![g1_g2.clone(), parked("g2", "g1", 7_998, &[13])],
        ),
        (
            "库上从没盖过",
            None,
            Some("g2"),
            Vec::new(),
            vec![g1_g2.clone()],
        ),
        (
            "常驻说不出代号",
            Some("g1"),
            None,
            Vec::new(),
            vec![g1_g2.clone()],
        ),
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
        (
            "槽空、账本空、却欠着（重启后都丢了）",
            Some("g1"),
            Some("g2"),
            Vec::new(),
            Vec::new(),
        ),
    ] {
        assert_eq!(
            scope_for_task(library, resident, &ledger, &slot, &[]),
            RoomRecomputeScope::WholeLibrary,
            "{label}"
        );
    }
    // 库上已是这一代：不欠；停放物是越过的代（执行体在 `parked_for_task` 里顺手清掉）。
    assert_eq!(
        scope_for_task(Some("g2"), Some("g2"), &[], &[g1_g2.clone()], &[]),
        RoomRecomputeScope::WholeLibrary
    );

    // `request_for_task`：接了停放链的定向多一句原因，点名停的是谁、多少；③ 那一句照旧。
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k2".into() };
    let request = request_for_task(
        &[],
        Some(&unchanged),
        Some(&alignment(Some("g1"), "g3")),
        &[],
        &[g1_g2.clone(), g2_g3.clone()],
        &[],
    )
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
            && request.reason.contains(
                "别的库的面板变化停放到本库 2 段：2 个元素（g1 → g2，dbnum=7997 停放）、1 个元素（g2 → g3，dbnum=7999 停放）"
            ),
        "{}",
        request.reason
    );
}

/// 第三条触发的真值表（电平型，2026-09-17）：库上那一格与此刻常驻代号不等就欠——包括库上没有那一格；
/// 相等不欠；常驻说不出代号（开关关 / 还在装 / `Blocked`）没有可对齐的目标，不欠。
#[test]
fn the_library_owes_a_recompute_until_its_durable_alignment_matches_the_resident() {
    assert!(library_alignment_owed(Some("efd4ebe1"), Some("efd4ebe1")).is_none());
    let stale =
        library_alignment_owed(Some("00aa11bb22cc33dd"), Some("efd4ebe1ffff0000")).unwrap();
    assert!(
        stale.contains("00aa11bb22cc")
            && stale.contains("efd4ebe1ffff")
            && stale.contains("欠一次整库重算"),
        "{stale}"
    );
    let never = library_alignment_owed(None, Some("efd4ebe1")).unwrap();
    assert!(
        never.contains("没有整库房间对齐代号") && never.contains("efd4ebe1"),
        "{never}"
    );
    assert!(
        library_alignment_owed(Some("efd4ebe1"), None).is_none()
            && library_alignment_owed(None, None).is_none(),
        "常驻说不出代号 = 没有可对齐的目标"
    );
}

fn acked(root: u32, generation: Option<&str>) -> AckedRoot {
    AckedRoot {
        root: RefNo::new(24383, root),
        room_generation: generation.map(str::to_owned),
    }
}

/// F3（2026-09-19）：常驻代号是输入摘要、不单调——库上 g1、中间一代 g2 是空段（进保护集）没进账本、期间 `/model/ensure`
/// 按 g2 生成了几根、常驻又回到 g1：库上 g1 == 常驻 g1，③ 不欠、账本没段，那几根的边却是 g2 算的。投影里 ACK 的房间代号
/// 是唯一证据：库上已与常驻同代时，代号 ≠ 这一代的根（没算房间的 `None` 也算）走空段定向、只算它们；都对得上才是「不欠」；
/// 链接得通时，代号不在链上任一代的根一并点名，在链上的不点（各段反查过）；链断退整库时不看。`request_for_task`：
/// F3 单独就是一条触发；库上同代却被 ①/② 问到仍整库（它们说不出欠什么）；说不出常驻代号时 ACK 不看。
#[test]
fn a_stale_ack_in_an_aligned_library_is_the_debt_itself_and_goes_targeted_on_its_own() {
    let stale_two = [
        acked(10, Some("g1")),
        acked(30, Some("g2")),
        acked(20, None),
    ];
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
    // 链接得通：库上 g1、冻 g2、账本 g1 → g2；ACK g1 / g2 在链上不点名，gx（中间那一代）与没算房间的点名。
    let own = swap("g1", "g2", moved_panel());
    let mixed = [
        acked(10, Some("g1")),
        acked(30, Some("g2")),
        acked(20, Some("gx")),
        acked(40, None),
    ];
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
    // 停放段的两端同样算在链上。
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

    // `request_for_task`：Unchanged + 库上同代 + 有代号不等的 ACK → F3 单独触发、空段定向、原因点名。
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let current = alignment(Some("g1"), "g1");
    let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &stale_two)
        .expect("F3 alone triggers");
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
    assert!(
        request_for_task(
            &[],
            Some(&unchanged),
            Some(&current),
            &[],
            &[],
            &[acked(10, Some("g1"))],
        )
        .is_none(),
        "都对得上：不欠"
    );
    // 库上同代却被 ① 问到：整库（① 说不出欠什么），F3 那一句不加。
    let item = room_only_work_item(7997, "DESI", 163);
    let planned = request_for_task(
        std::slice::from_ref(&item),
        Some(&unchanged),
        Some(&current),
        &[],
        &[],
        &stale_two,
    )
    .unwrap();
    assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
    assert!(!planned.reason.contains("F3"), "{}", planned.reason);
    // ② 同理：本任务刚换回这一代。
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
    let rebuilt =
        request_for_task(&[], Some(&back), Some(&current), &[], &[], &stale_two).unwrap();
    assert_eq!(rebuilt.scope, RoomRecomputeScope::WholeLibrary);
    // 库上欠着、链接得通：③ 那一句 + F3 一句 + 账本一句，范围带着点名的根。
    let chained = request_for_task(
        &[],
        Some(&unchanged),
        Some(&alignment(Some("g1"), "g2")),
        &[own.clone()],
        &[],
        &mixed,
    )
    .unwrap();
    assert_eq!(
        chained.reason.matches("；").count(),
        2,
        "{}",
        chained.reason
    );
    assert!(
        matches!(&chained.scope, RoomRecomputeScope::Targeted { stale_roots, .. } if stale_roots.len() == 2),
        "{chained:?}"
    );
    // 说不出常驻代号（冻不出 / 开关关）：没有可比对的目标，ACK 不看。
    assert!(request_for_task(&[], Some(&unchanged), None, &[], &[], &stale_two).is_none());
}

/// F3 落库（2026-09-19）：库上 == 常驻、③ 不欠、账本没段，而水位行上记着「盖章之后本库有根按另一代写过边」
/// （`model_room_stray_generations`）——那是刷盘按另一代写边时同事务记下的、重启也不丢的证据：欠一次。范围照 F3：
/// 进程内还有代号不等的 ACK 就点名（空段定向）；重启后 ACK 丢了就整库（多算不漏算）。与库上同代的记录不算证据；
/// 库上 ≠ 常驻时 ③ 那一句在前，这一格不另说。
#[test]
fn the_library_owes_a_recompute_when_the_watermark_remembers_writes_at_another_generation() {
    assert!(stray_generations_owed(Some("g1"), &[]).is_none());
    assert!(
        stray_generations_owed(Some("g1"), &["g1".to_string()]).is_none(),
        "与库上同代的记录不是证据（那几根的边与盖章一致）"
    );
    let owed =
        stray_generations_owed(Some("g1"), &["g1".to_string(), "g2".to_string()]).unwrap();
    assert!(
        owed.contains("另 1 代写过边（g2）") && owed.contains("F3 落库"),
        "{owed}"
    );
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
    let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &[])
        .expect("the watermark cell alone triggers");
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
    assert!(
        request.reason.contains("F3 落库") && request.reason.matches("；").count() == 0,
        "{}",
        request.reason
    );
    // 进程还活着（那一格的 g2 是本进程写的）：投影里 ACK 代号不等的根就是那几根 → 空段定向点名它们（两句原因）。
    current.stray_written_here = vec!["g2".to_string()];
    let request = request_for_task(
        &[],
        Some(&unchanged),
        Some(&current),
        &[],
        &[],
        &[acked(10, Some("g1")), acked(30, Some("g2"))],
    )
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
    assert_eq!(
        request.reason.matches("；").count(),
        1,
        "{}",
        request.reason
    );
}

/// F3 落库收口（2026-09-19 晚，ADR-073 D13 收口总表第 11 行）：那一格记的是**代号**不是根。重启前那一世按 g2 写过的根，
/// ACK 随重启丢了；重启后下一个任务之前若又有根按别的一代（g3）刷了盘、或按同一代 g2 再刷了几根，投影里就有了
/// 代号不等的 ACK，`scope_for_task` 只点名**它们**、定向盖章把整格清掉——g2 那几根的陈旧边就此无人认领。规则：
/// `stray` 里既不与库上同代、又不在准入链上、也不是本进程这一世写进去的代号（`stray_written_here`，写过的根 ACK 都在投影里）
/// → 定向说不全欠账，整库。链上的不算（各段都反查过）。
#[test]
fn a_stray_generation_nobody_here_wrote_and_no_chain_explains_forces_the_whole_library() {
    let library_only = BTreeSet::from(["g1"]);
    let mut current = alignment(Some("g1"), "g1");
    current.stray = vec!["g1".to_string()];
    assert!(
        current
            .unaccounted_stray_generations(&library_only)
            .is_empty(),
        "与库上同代的记录不算"
    );
    current.stray = vec!["g2".to_string()];
    assert_eq!(
        current.unaccounted_stray_generations(&library_only),
        vec!["g2".to_string()],
        "没人写过、链也说不了：点不到"
    );
    current.stray_written_here = vec!["g2".to_string()];
    assert!(
        current
            .unaccounted_stray_generations(&library_only)
            .is_empty(),
        "本进程写的：那几根的 ACK 在投影里"
    );
    current.stray_written_here = Vec::new();
    assert!(
        current
            .unaccounted_stray_generations(&BTreeSet::from(["g1", "g2", "g3"]))
            .is_empty(),
        "在准入链上：它那一代到链尾之间各段都反查过"
    );
    current.stray = vec!["g3".to_string(), "g2".to_string(), "g3".to_string()];
    current.stray_written_here = vec!["g3".to_string()];
    assert_eq!(
        current.unaccounted_stray_generations(&library_only),
        vec!["g2".to_string()],
        "字典序、去重，只剩说不了的那一代"
    );

    // 第 11 行原形：库上 g1 == 常驻 g1，格里 [g2, g3]；g3 是这一世写的（A30 的 ACK 是 g3），g2 是重启前写的。
    // 单看 `scope_for_task` 只点名 A30；`request_for_task` 看见 g2 没人认领 → 整库，原因里带这一句。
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
    let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &witnesses)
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

    // 同一代再刷：重启后常驻又回到 g2、按 g2 刷了 A30（格里已含 g2，这一世没写），常驻回 g1——A30 作证不了重启前那几根。
    current.stray = vec!["g2".to_string()];
    current.stray_written_here = Vec::new();
    let request = request_for_task(
        &[],
        Some(&unchanged),
        Some(&current),
        &[],
        &[],
        &[acked(10, Some("g1")), acked(30, Some("g2"))],
    )
    .unwrap();
    assert_eq!(
        request.scope,
        RoomRecomputeScope::WholeLibrary,
        "有见证 ≠ 全见证：这一世没写过 g2，格里的 g2 就是别人的"
    );

    // 链接得通也一样：库上 g1、冻 g3、账本 g1 → g3，格里 g2 不在链上、没人写 → 整库；账本 g1 → g2 → g3 时 g2 在链上，照旧定向。
    let mut behind = alignment(Some("g1"), "g3");
    behind.stray = vec!["g2".to_string()];
    let direct = swap("g1", "g3", moved_panel());
    let request =
        request_for_task(&[], None, Some(&behind), &[direct.clone()], &[], &[]).unwrap();
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
    assert!(
        request.reason.contains("g1 ≠ 此刻常驻代号 g3")
            && request.reason.contains("（g2）既不在准入链上"),
        "{}",
        request.reason
    );
    let via_g2 = [
        swap("g1", "g2", moved_panel()),
        swap("g2", "g3", moved_panel()),
    ];
    let request = request_for_task(&[], None, Some(&behind), &via_g2, &[], &[]).unwrap();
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
/// （树不就绪 / 根清单枚举不出来 / 有命中却折不出根 / 停放的元素折不出根 / 覆盖面对不上）就退
/// `run_room_only_recompute`；定向那一路先枚举根清单、再 `room_reverse::affected_roots`（自己那一段）、再
/// `room_reverse::fold_parked`（停放链）、两路的根并起来以 `RootScope::Targeted` 调 `recompute_dbnum_room_edges`，
/// 面板级语句经 `render_panel_delta_statements`（只有自己那一段有）；算不出的根与整库同一处置
/// （`settle_room_recompute_failures`）；成功的结论是 `Targeted(重算那台计算器的代号)`，与 `WholeLibrary` 同样说得了
/// 「整库对齐到这一代」。本库的槽只在分派处、按成功的结论清（U3 b 档）。
#[test]
fn the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer()
 {
    let worker = concat!(
        include_str!("../batch_worker/task_context.rs"),
        "\n",
        include_str!("../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../batch_worker/runner.rs"),
        "\n",
        include_str!("../batch_worker.rs"),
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
    // 同样退整库，不在收尾新冻。
    assert!(
        dispatch.contains("let targeted = match task_rooms {")
            && dispatch.contains("Some(rooms) => {")
            && dispatch.contains("request.scope.targeted_generation(),")
            && dispatch.contains("rooms,"),
        "定向复用本任务冻的计算器、带上准入链终点: {dispatch}"
    );
    assert!(
        !dispatch.contains("frozen_room_calculator()"),
        "分派处不新冻计算器（整库那一路在 run_room_only_recompute 里自己冻）"
    );
    // 清槽（U3 b 档 / L3）：只在分派处、结论是 `WholeLibrary` / `Targeted` 才动槽；整个执行体别处不清。
    // 定向清的是消费过的那几段（`clear_consumed(job.dbnum, parked)`，parked = 接进准入链的快照，L3 2026-09-19），
    // 整库才整槽清（`clear(job.dbnum)`）。
    let decided = dispatch
        .find("let verdict = match &request.scope {")
        .expect("先定结论");
    let consumed = dispatch
        .find("room_reverse::clear_consumed(job.dbnum, parked)")
        .expect("定向成功后只清消费过的段");
    let cleared = dispatch
        .find("room_reverse::clear(job.dbnum)")
        .expect("整库成功后清本库的槽");
    assert!(
        decided < consumed && decided < cleared,
        "结论定了才动槽: {dispatch}"
    );
    assert!(
        dispatch.contains(
            "(RoomRecomputeVerdict::Targeted(_), RoomRecomputeScope::Targeted { parked, .. }) => {"
        ) && dispatch.contains(
            "(RoomRecomputeVerdict::WholeLibrary(_) | RoomRecomputeVerdict::Targeted(_), _) => {"
        ),
        "定向结论按快照清消费过的段；整库结论整槽清；Failed / PartialCoverage / Disabled 留着: {dispatch}"
    );
    assert_eq!(
        worker.matches("room_reverse::clear(").count(),
        1,
        "执行体里整槽清只此一处（准入处的顺手清在 room_recompute::parked_for_task）"
    );
    assert_eq!(
        worker.matches("room_reverse::clear_consumed(").count(),
        1,
        "执行体里按段清只此一处"
    );
    let targeted_wrapper = function_body(worker, "async fn run_targeted_room_recompute(");
    assert!(
        targeted_wrapper.contains("recompute_targeted_for_library(")
            && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))")
            && targeted_wrapper.contains("TargetedRecomputeOutcome::FallbackToWholeLibrary")
            && targeted_wrapper.contains("settle_room_recompute_failures("),
        "任务侧薄壳必须委托共享的 recompute_targeted_for_library 并保持失败/回退语义: {targeted_wrapper}"
    );
    let recompute_src = include_str!("../room_recompute.rs");
    let targeted = function_body(
        recompute_src,
        "pub(crate) async fn recompute_targeted_for_library(",
    );
    // H1（2026-09-19）：定向路**不**新冻——用传进来的那台；入口先对准入链终点与它的代号，不等退整库。
    assert!(
        !targeted.contains("frozen_room_calculator()"),
        "定向路复用调用方冻的计算器，不在收尾新冻「此刻这一代」: {targeted}"
    );
    let guard = targeted
        .find("if expected_generation != Some(rooms.resident_generation()) {")
        .expect("入口对准入链终点与计算器代号");
    assert!(
        guard
            < targeted
                .find("window_root_plan::library_target_roots(dbnum, target_sesno)")
                .expect("先枚举根清单"),
        "代号对不上在枚举根清单之前就退整库: {targeted}"
    );
    assert!(
        targeted.contains("&swap.to_generation,"),
        "停放给别的库的那一段以自己这一段的 to 收尾（== 计算器代号，入口对过）: {targeted}"
    );
    // 停放（U3 b 档；F1 2026-09-19 改在反查完成就停）：折不出根的分类过关之后、`recompute_dbnum_room_edges(` 之前，
    // **不以结论为条件**——反查已经完整，本库算没算齐不改变别的库欠什么；此前等结论定为 `Targeted` 才停，`Failed`
    // 一次就把 B 库的欠账连同证据（第一笔已删的成员边）一起丢了。树不就绪 / 反查读库失败 / 仍卡住的回退
    // 都在它之前，反查说不了完整时到不了停放。
    let park = targeted
        .find("park_foreign_hits(")
        .expect("反查完成后把别的库的命中停放给它");
    let classified = targeted
        .find("if !still_stuck.is_empty() {")
        .expect("折不出根的最后一层分类");
    let recompute_at = targeted
        .find("recompute_dbnum_room_edges(")
        .expect("定向重算");
    let decided = targeted
        .find("Some(uncovered) if uncovered.is_empty() => {")
        .expect("覆盖面对上的那一臂");
    assert!(
        classified < park && park < recompute_at && park < decided,
        "停放在分类过关之后、重算之前，不等结论: {targeted}"
    );
    assert_eq!(
        targeted.matches("park_foreign_hits(").count(),
        1,
        "只此一处停放"
    );
    assert!(
        targeted.contains("TargetedRecomputeOutcome::Succeeded {"),
        "定向成功结论"
    );
    assert!(
        !function_body(worker, "async fn run_room_only_recompute(")
            .contains("park_foreign_hits("),
        "整库那一路不停放：反查没跑、说不了别的库欠什么"
    );
    let enumerate = targeted
        .find("window_root_plan::library_target_roots(dbnum, target_sesno)")
        .expect("先枚举 DbSet@T 的根清单（折根的靶子）");
    let lookup = targeted
        .find("affected_roots(")
        .expect("自己那一段：反查命中的根");
    let lookup_call: String = targeted[lookup..]
        .split_once(".await")
        .expect("反查是一句 await")
        .0
        .split_whitespace()
        .collect();
    assert_eq!(
        lookup_call,
        "affected_roots(target.db(),store,dbnum,&swap.panels,&library_roots,rooms.room_panels(),)",
        "反查拿本段的面板变化、本库的根清单，剔的是这台计算器的房间面板（与重算同口径）: {targeted}"
    );
    let parked = targeted
        .find("fold_parked(parked, &library_roots)")
        .expect("停放链：折成本库的根（U3 b 档）");
    let recompute = targeted
        .find("recompute_dbnum_room_edges(")
        .expect("定向重算");
    assert!(
        enumerate < lookup && lookup < parked && parked < recompute,
        "根清单 → 反查 → 折停放 → 重算，顺序不能乱: {targeted}"
    );
    assert!(
        targeted.contains("for swap in swaps {"),
        "链上每一段换代各反查一次（M1：账本里的段不止本任务自己那一次）；没有换代段就没有反查那一路: {targeted}"
    );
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
    // F3（2026-09-19）：盖章那一臂里、结论之前，把链上的 ACK 一并对齐到链尾——链外的代号是下一个任务要点名的证据，不动。
    let stamped = targeted
        .find("Some(uncovered) if uncovered.is_empty() => {")
        .expect("覆盖面对上的那一臂");
    let aligned = targeted
        .find("align_room_acks_along_chain(store, dbnum, &on_chain, &generation)")
        .expect("盖章时对齐链上的 ACK（F3）");
    let verdict_at = targeted
        .find("TargetedRecomputeOutcome::Succeeded {")
        .expect("定向的结论");
    assert!(
        stamped < aligned && aligned < verdict_at,
        "链上的 ACK 在覆盖面对上之后、结论之前对齐: {targeted}"
    );
    assert_eq!(
        targeted.matches("align_room_acks_along_chain(").count(),
        1,
        "只此一处对齐；`Failed` / 退整库都不动 ACK"
    );
    assert!(
        !function_body(worker, "async fn run_room_only_recompute(")
            .contains("align_room_acks_along_chain("),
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
        include_str!("../../fast_model/model_db_adapter.rs"),
        "pub async fn recompute_dbnum_room_edges(",
    );
    assert!(
        adapter
            .contains("pack_publication_transactions(\"\", &pieces, panel_statements, false)"),
        "面板级语句作 epilogue 进最后一笔：命中的根都重写之后才删面板级的边，中途失败不丢 durable_panel_members 的证据: {adapter}"
    );
    assert!(
        targeted.contains("room_recompute_uncovered(Some(&roots), &report.covered_roots)"),
        "覆盖面对的是并起来的根: {targeted}"
    );
    for (fallback, marker) in [
        (
            "计算器不是准入链终点那一代（H1）",
            "if expected_generation != Some(rooms.resident_generation()) {",
        ),
        ("树不就绪", "Ok(ReverseLookup::TreeUnavailable(state)) =>"),
        (
            // M2（2026-09-19）：折不出根的元素（反查命中的 + 停放链上的）只有**还在 DbSet@T 上**的才拦；
            // 已不存在的（本窗删掉的残留）忽略。
            "有命中 / 停放的元素还在 T 上却折不出根",
            "if !stuck.is_empty() {",
        ),
    ] {
        let at = targeted
            .find(marker)
            .unwrap_or_else(|| panic!("{fallback}: {targeted}"));
        let rest = &targeted[at..];
        let ret = rest
            .find("return TargetedRecomputeOutcome::FallbackToWholeLibrary {")
            .expect("退整库");
        assert!(
            ret < rest
                .find("recompute_dbnum_room_edges(")
                .unwrap_or(usize::MAX),
            "{fallback} → 在重算之前就退整库（FallbackToWholeLibrary）: {rest}"
        );
    }
    assert!(
        targeted_wrapper.contains("settle_room_recompute_failures(")
            && function_body(worker, "async fn run_room_only_recompute(")
                .contains("settle_room_recompute_failures("),
        "算不出的根两路同一处置"
    );
    assert!(
        targeted.contains("let generation = rooms.resident_generation().to_string();")
            && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))"),
        "定向的结论带着重算那台计算器的代号: {targeted}"
    );
    let verdict = function_body(
        worker,
        "    pub(crate) fn library_generation(&self) -> Option<&str> {",
    );
    assert!(
        verdict.contains(
            "Self::WholeLibrary(generation) | Self::Targeted(generation) => Some(generation)"
        ),
        "定向与整库同样说得了「整库对齐到这一代」: {verdict}"
    );
}

/// 源码钉（ADR-073 D13 / U1 第二半，2026-09-17）：整库重算对不在投影里的根**回读库上几何**——收尾段先枚举
/// `DbSet@T` 的根清单、再把它交给 `recompute_dbnum_room_edges` 靶着回读；`recompute_dbnum_room_edges` 对点名
/// 的根经 `durable_records_of_root` 读库、经 `durable_room_inputs` 折成同一形状、走**同一个**
/// `calculate_for_root` / `render_root_room_edges`；投影里有回执的根不回读。此前为「同一代下反复点、每次都
/// 覆盖不全」设的去重表（`PARTIAL_COVERAGE_SETTLED` / `settle_partial_coverage` / `rearm_library`）随之退役，
/// 第三条触发只看库上的事实。
#[test]
fn the_library_recompute_reads_back_the_durable_geometry_of_roots_outside_the_projection() {
    let recompute = function_body(
        concat!(
        include_str!("../batch_worker/task_context.rs"),
        "\n",
        include_str!("../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../batch_worker/runner.rs"),
        "\n",
        include_str!("../batch_worker.rs"),
    ),
        "async fn run_room_only_recompute(",
    );
    let enumerate = recompute
        .find("library_generation_roots(dbnum, target_sesno)")
        .expect("先枚举 DbSet@T 的根清单");
    let call = recompute
        .find("recompute_dbnum_room_edges(")
        .expect("整库重算");
    assert!(
        enumerate < call && recompute.contains("expected.as_deref(),"),
        "根清单在重算之前取、并作为靶子交给 recompute_dbnum_room_edges: {recompute}"
    );
    for retired in ["settle_partial_coverage(", "rearm_library("] {
        assert!(
            !recompute.contains(retired),
            "去重表已退役，收尾段不该再有 {retired}: {recompute}"
        );
    }
    // 只看本模块的生产段——这段测试自己的字面量不算。
    let production = include_str!("../room_recompute.rs")
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test module")
        .0;
    assert!(
        !production.contains("static PARTIAL_COVERAGE_SETTLED")
            && !production.contains("fn settle_partial_coverage(")
            && !production.contains("fn rearm_library("),
        "去重表已退役，本模块不该再定义它"
    );

    let adapter = include_str!("../../fast_model/model_db_adapter.rs");
    let body = adapter
        .split_once("pub async fn recompute_dbnum_room_edges(")
        .expect("recompute_dbnum_room_edges")
        .1;
    let body = &body[..body
        .find("\n}\r\n")
        .or_else(|| body.find("\n}\n"))
        .expect("end")];
    assert!(
        body.contains("library_roots: Option<&[RefNo]>"),
        "点名的根清单进签名: {body}"
    );
    assert!(
        body.contains("!projected_set.contains(&packed_refno(*root))"),
        "投影里有回执的根不回读: {body}"
    );
    let read = body
        .find("model_record_reader::durable_records_of_root(")
        .expect("回读库上几何");
    let fold = body
        .find("room_model::durable_room_inputs(&rows)")
        .expect("折成房间判定的输入");
    assert!(read < fold, "先读库、再折形状: {body}");
    assert_eq!(
        body.matches("rooms.calculate_for_root(").count(),
        1,
        "两种来源走同一个判定入口（共用的那一段）: {body}"
    );
    assert_eq!(
        body.matches("rooms.render_root_room_edges(").count(),
        1,
        "两种来源走同一套渲染: {body}"
    );
}

#[test]
fn startup_room_check_plans_full_init_when_room_update_record_is_absent_or_empty() {
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::fast_model::room_resident::RoomUpdateRecord;

    let room_dbnums = BTreeSet::from([7001, 7002]);
    let states = vec![DbnumState {
        dbnum: 7001,
        applied_sesno: 10,
        applied_sesno_time: Some("2026-10-15T10:00:00+08:00".to_string()),
        initialized: true,
        ..Default::default()
    }];
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states, None, "g1"),
        StartupRoomCheckPlan::NeedsFullInit
    );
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
    use crate::data_interface::dbnum_state::DbnumState;
    use crate::fast_model::room_resident::RoomUpdateRecord;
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
        StartupRoomCheckPlan::UpToDate {
            room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
        }
    );

    // 7002 的时间戳推进到 13:00（sesno 20 -> 25），应只点名 7002 的窗口 (20, 25]。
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
    let updated = build_latest_room_update_record(
        &room_dbnums,
        &states_outdated,
        "g2",
        "2026-10-15T12:30:00+08:00",
    );
    assert_eq!(updated.room_updated_at, "2026-10-15T13:00:00+08:00");
    assert_eq!(updated.room_dbnum_sesnos.get(&7001), Some(&10));
    assert_eq!(updated.room_dbnum_sesnos.get(&7002), Some(&25));
    assert_eq!(
        plan_startup_room_check(&room_dbnums, &states_outdated, Some(&updated), "g2"),
        StartupRoomCheckPlan::UpToDate {
            room_updated_at: "2026-10-15T13:00:00+08:00".to_string(),
        }
    );
}

#[tokio::test]
async fn detect_room_data_in_pe_window_and_room_update_record_roundtrip_on_surreal() {
    use crate::fast_model::room_resident::{
        RoomUpdateRecord, clear_room_update_record_on, read_room_update_record_on,
        write_room_update_record_on,
    };
    use std::collections::BTreeMap;

    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem surreal");
    db.use_ns("room_startup_check")
        .use_db("window_and_record")
        .await
        .expect("ns/db");

    // 1. 初始未写 room_update_record 时读取为 None。
    assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);

    // 2. 写入 RoomUpdateRecord 后可读回。
    let record = RoomUpdateRecord {
        room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
        room_dbnum_sesnos: BTreeMap::from([(7001, 10), (7002, 20)]),
        generation: "gen-v1".to_string(),
    };
    write_room_update_record_on(&db, &record).await.unwrap();
    assert_eq!(
        read_room_update_record_on(&db).await.unwrap(),
        Some(record.clone())
    );

    // 3. 在 pe 表中写入 7001 窗口 (10, 15] 的普通构件（BRAN / EQUI）和 7002 窗口 (20, 25] 的房间元素（PANE）。
    db.query(
        "CREATE pe:7001_100 SET dbnum = 7001, sesno = 12, noun = 'BRAN';              CREATE pe:7001_101 SET dbnum = 7001, sesno = 15, noun = 'EQUI';              CREATE pe:7002_200 SET dbnum = 7002, sesno = 20, noun = 'PANE';              CREATE pe:7002_201 SET dbnum = 7002, sesno = 23, noun = 'PANE';",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    assert_eq!(
        detect_room_data_in_pe_window_on(&db, 7001, 10, 15)
            .await
            .unwrap(),
        None,
        "仅包含 BRAN/EQUI 的更新窗口不应触发房间增量"
    );
    let hit = detect_room_data_in_pe_window_on(&db, 7002, 20, 25)
        .await
        .unwrap()
        .expect("窗口 (20, 25] 含 PANE 必须命中");
    assert!(hit.contains("PANE") && hit.contains("7002_201"), "{hit}");

    // 4. 清理后读回为 None。
    clear_room_update_record_on(&db).await.unwrap();
    assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);
}

#[test]
fn window_hits_build_targeted_panel_delta_for_registered_and_removed_panels() {
    use crate::fast_model::room_model::{RoomPanelMap, RoomPanels};
    use crate::fast_model::room_resident::{ResidentForm, ResidentManifest, ResidentRoomModel};
    use crate::fast_model::room_topology::RoomGroup;
    use std::sync::Arc;

    let r1 = aios_core::RefnoEnum::from("24384_26248");
    let p1 = aios_core::RefnoEnum::from("24384_26250");
    let p_removed = aios_core::RefnoEnum::from("24384_99999");

    let groups = vec![RoomGroup {
        room: r1,
        name: "/1RX-RM03-R972".to_string(),
        panels: vec![p1],
    }];
    let map = RoomPanelMap {
        rooms: vec![RoomPanels {
            room: r1,
            room_num: "R972".to_string(),
            panels: vec![p1],
        }],
        all_panels: [p1].into_iter().collect(),
    };
    let model = ResidentRoomModel::assemble(
        ResidentManifest {
            form: ResidentForm::Published,
            key: "k1".to_string(),
        },
        groups,
        map,
        vec![],
        Arc::default(),
    )
    .with_room_files(std::collections::BTreeMap::from([(r1, 8000)]));

    let hits = vec![
        RoomWindowHit {
            refno: r1,
            noun: "FRMW".to_string(),
        },
        RoomWindowHit {
            refno: p_removed,
            noun: "PANE".to_string(),
        },
    ];
    let delta = build_panel_delta_from_window_hits(&model, 8000, &hits);
    assert_eq!(delta.recalc.len(), 1);
    assert_eq!(delta.recalc[0].panel, p1);
    assert_eq!(delta.removed, vec![p_removed]);
}

/// 口径（2026-10-15）：整库初始化的目标集合是并集，**不看限定域**——watch 只是增量监测的范围。
#[test]
fn the_full_init_targets_are_the_union_and_never_the_watch_scope() {
    let rooms: BTreeSet<u32> = [7997, 8000].into_iter().collect();
    let expected = [8000, 8210, 24381];
    assert_eq!(
        startup_full_init_targets(&rooms, &expected),
        BTreeSet::from([7997, 8000, 8210, 24381]),
        "并集：含房的库一个不落 + 本次初始化覆盖到的库"
    );
    assert_eq!(
        startup_full_init_targets(&BTreeSet::new(), &[]),
        BTreeSet::new(),
        "两边都空就是空"
    );
    assert_eq!(
        startup_full_init_targets(&rooms, &[]),
        rooms,
        "初始化覆盖不到任何库时，含房的库也不能被甩掉"
    );
}

/// 增量这轮没看的库（限定域外被跳过）在记录里留白：保留上一笔会话号，上一笔没有就 0；
/// 看过的库照旧写当前水位，整体时间戳照旧推进。
#[test]
fn an_unchecked_library_keeps_its_previous_sesno_in_the_record() {
    let mut record = crate::fast_model::room_resident::RoomUpdateRecord {
        room_updated_at: "2026-10-15T22:00:00+08:00".into(),
        room_dbnum_sesnos: std::collections::BTreeMap::from([
            (7997, 401),
            (8000, 77),
            (8210, 12),
        ]),
        generation: "g9".into(),
    };
    let previous = crate::fast_model::room_resident::RoomUpdateRecord {
        room_updated_at: "2026-10-15T20:00:00+08:00".into(),
        room_dbnum_sesnos: std::collections::BTreeMap::from([(7997, 399), (8000, 0)]),
        generation: "g8".into(),
    };
    hold_unchecked_room_sesnos(&mut record, Some(&previous), &BTreeSet::from([7997, 8210]));
    assert_eq!(
        record.room_dbnum_sesnos[&7997], 399,
        "上一笔有基线：留着，不许推进"
    );
    assert_eq!(
        record.room_dbnum_sesnos[&8210], 0,
        "上一笔没有基线：写 0，不替它说看过最新"
    );
    assert_eq!(
        record.room_dbnum_sesnos[&8000], 77,
        "看过的库照旧写当前水位"
    );
    assert_eq!(
        record.room_updated_at, "2026-10-15T22:00:00+08:00",
        "整体时间戳照旧推进"
    );
}
