use std::collections::{BTreeMap, BTreeSet};

use crate::dbnum_state::DbnumState;

/// 启动或稳态模型追平判定出的单库恢复计划。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupModelRecoveryPlan {
    /// ModelOnly 任务的左端：`model_sesno`（`0` = 整库重排）。
    pub model_start_sesno: i32,
    pub reason: &'static str,
}

/// 生成根只能来自元素库：DESI 与 ISOD。
pub fn is_element_db(db_type: &str) -> bool {
    db_type.eq_ignore_ascii_case("DESI") || db_type.eq_ignore_ascii_case("ISOD")
}

/// 把两枚水位折成调度器要的恢复计划。
pub fn startup_model_recovery_plan(
    applied_sesno: i32,
    model_sesno: i32,
) -> Option<StartupModelRecoveryPlan> {
    if applied_sesno <= 0 || model_sesno >= applied_sesno {
        return None;
    }
    Some(StartupModelRecoveryPlan {
        model_start_sesno: model_sesno.max(0),
        reason: if model_sesno <= 0 {
            "model_never_stamped"
        } else {
            "model_watermark_behind"
        },
    })
}

/// 当前 MDB 声明了但模型水位从未落款（`model_sesno <= 0`）的库编号。
pub fn dbnums_without_model_watermark(
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
    admits: impl Fn(u32) -> bool,
) -> Vec<u32> {
    declared
        .iter()
        .copied()
        .filter(|dbnum| {
            admits(*dbnum)
                && registered
                    .get(dbnum)
                    .is_none_or(|state| state.model_sesno <= 0)
        })
        .collect()
}

/// 登记表里仍保留数据/模型水位、但当前 MDB 已不再声明的元素库（DESI/ISOD），升序返回。
pub fn dbnums_retired_from_mdb(
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
) -> Vec<u32> {
    registered
        .values()
        .filter(|state| {
            is_element_db(&state.db_type)
                && (state.applied_sesno > 0 || state.model_sesno > 0)
                && !declared.contains(&state.dbnum)
        })
        .map(|state| state.dbnum)
        .collect()
}

/// 已移出当前 MDB 的元素库启动提示横幅（空列表返回 `None`）。
pub fn retired_from_mdb_banner(retired: &[u32]) -> Option<String> {
    if retired.is_empty() {
        return None;
    }
    let sample = retired
        .iter()
        .take(12)
        .map(|dbnum| dbnum.to_string())
        .collect::<Vec<_>>()
        .join("、");
    Some(format!(
        "MDB 退出核对：{} 个元素库已不在当前 MDB 的声明里，库里仍留着它们的数据 / 模型面状态与水位行：{sample}{}。\
         不自动清（GitHub #41）；确认不再需要时先暂停队列，再逐库 DELETE /api/v1/dbnums/{{dbnum}}/data 整库快删",
        retired.len(),
        if retired.len() > 12 { " …" } else { "" }
    ))
}

/// 启动复核结论取重：`window_failed` > `unreadable` > `ok`。
pub fn startup_reconcile_result(window_failed: usize, unreadable: usize) -> &'static str {
    if window_failed > 0 {
        "window_failed"
    } else if unreadable > 0 {
        "unreadable"
    } else {
        "ok"
    }
}

/// 稳态补偿的入队判定。
pub fn steady_catch_up_verdict(
    applied_sesno: i32,
    model_sesno: i32,
    file_latest_sesno: i32,
    queue_has_row: bool,
    all_chasing_backing_off: bool,
    parked: bool,
) -> Result<StartupModelRecoveryPlan, &'static str> {
    if applied_sesno != file_latest_sesno {
        return Err(
            "数据水位与文件最新会话不一致（有窗口待应用，或文件回退过）：模型跟着数据批次走",
        );
    }
    let Some(plan) = startup_model_recovery_plan(applied_sesno, model_sesno) else {
        return Err("模型水位已追平数据水位（或数据水位还没建立），没有欠着的");
    };
    if queue_has_row {
        return Err("队列里已经有这个库的任务");
    }
    if all_chasing_backing_off {
        return Err("欠账的根全在退避期");
    }
    if parked {
        return Err("失败账上还停着");
    }
    Ok(plan)
}

/// 库级模型生成器落款是否陈旧或缺失。
pub fn generator_stale(model_sesno: i32, stamped: Option<&str>, current: &str) -> bool {
    model_sesno > 0 && stamped != Some(current)
}

/// 生成器变更时的整库重排判决。
pub fn generator_recovery_plan(
    model_sesno: i32,
    stamped: Option<&str>,
    current: &str,
    enabled: bool,
) -> Option<StartupModelRecoveryPlan> {
    (enabled && generator_stale(model_sesno, stamped, current)).then_some(
        StartupModelRecoveryPlan {
            model_start_sesno: 0,
            reason: "model_generator_changed",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_element_db_and_recovery_plans() {
        assert!(is_element_db("DESI"));
        assert!(is_element_db("isod"));
        assert!(!is_element_db("CATA"));
        assert!(!is_element_db("SYST"));

        let behind = startup_model_recovery_plan(43, 42).expect("behind");
        assert_eq!(behind.model_start_sesno, 42);
        assert_eq!(behind.reason, "model_watermark_behind");

        let never = startup_model_recovery_plan(43, 0).expect("never stamped");
        assert_eq!(never.model_start_sesno, 0);
        assert_eq!(never.reason, "model_never_stamped");
        assert!(startup_model_recovery_plan(43, 43).is_none());
        assert!(startup_model_recovery_plan(43, 44).is_none(), "模型水位高于数据水位也不是欠账");
        assert!(startup_model_recovery_plan(0, 0).is_none());
        assert_eq!(
            startup_model_recovery_plan(43, -1).map(|plan| plan.model_start_sesno),
            Some(0),
            "负值按从没盖过"
        );

        assert_eq!(startup_reconcile_result(1, 2), "window_failed");
        assert_eq!(startup_reconcile_result(0, 2), "unreadable");
        assert_eq!(startup_reconcile_result(0, 0), "ok");
    }

    #[test]
    fn reconcile_mdb_membership_and_retired_banner() {
        let row = |dbnum: u32, db_type: &str, applied: i32, model: i32| DbnumState {
            dbnum,
            db_type: db_type.to_string(),
            applied_sesno: applied,
            model_sesno: model,
            ..Default::default()
        };
        let registered: BTreeMap<u32, DbnumState> = [
            row(8000, "DESI", 10, 10),
            row(8001, "DESI", 10, 0),
            row(7999, "DESI", 12, 12),
            row(7998, "DESI", 0, 5),
            row(7997, "DESI", 0, 0),
            row(9002, "ISOD", 3, 0),
            row(7355, "CATA", 40, 0),
        ]
        .into_iter()
        .map(|s| (s.dbnum, s))
        .collect();
        let declared: BTreeSet<u32> = [8000, 8001, 8002, 8003].into_iter().collect();

        assert_eq!(
            dbnums_without_model_watermark(&declared, &registered, |d| d != 8003),
            vec![8001, 8002]
        );
        let retired = dbnums_retired_from_mdb(&declared, &registered);
        assert_eq!(retired, vec![7998, 7999, 9002], "只剩模型水位也算；从没盖过的历史行不算");
        let banner = retired_from_mdb_banner(&retired).expect("banner");
        assert!(
            banner.contains("3 个元素库")
                && banner.contains("7998、7999、9002。")
                && banner.contains("不自动清")
                && banner.contains("DELETE /api/v1/dbnums/{dbnum}/data"),
            "{banner}"
        );
        assert!(retired_from_mdb_banner(&[]).is_none());
        let truncated = retired_from_mdb_banner(&(1..=13).collect::<Vec<_>>()).expect("13 个");
        assert!(truncated.contains("13 个元素库") && truncated.contains("11、12 …。"), "{truncated}");
    }

    #[test]
    fn reconcile_steady_catch_up_and_generator_stale() {
        assert_eq!(
            steady_catch_up_verdict(26, 20, 26, false, false, false).map(|p| p.model_start_sesno),
            Ok(20)
        );
        assert!(steady_catch_up_verdict(26, 20, 30, false, false, false).is_err());
        assert!(steady_catch_up_verdict(26, 20, 26, true, false, false).is_err());
        assert!(steady_catch_up_verdict(26, 20, 26, false, true, false).is_err());
        assert!(steady_catch_up_verdict(26, 20, 26, false, false, true).is_err());
        let never = steady_catch_up_verdict(26, 0, 26, false, false, false).expect("没盖过也要排");
        assert_eq!((never.model_start_sesno, never.reason), (0, "model_never_stamped"));
        assert!(steady_catch_up_verdict(26, 30, 26, false, false, false).is_err());
        assert!(steady_catch_up_verdict(26, 20, 10, false, false, false).is_err());
        let why = |applied, model, latest, queued, backoff, parked| {
            steady_catch_up_verdict(applied, model, latest, queued, backoff, parked)
                .expect_err("这一格不排")
        };
        assert!(why(26, 20, 30, true, true, true).contains("数据水位与文件最新会话不一致"));
        assert!(why(26, 26, 26, true, true, true).contains("模型水位已追平"));
        assert!(why(0, 0, 0, false, false, false).contains("模型水位已追平"));
        assert!(why(26, 20, 26, true, true, true).contains("队列里已经有这个库的任务"));
        assert!(why(26, 20, 26, false, true, true).contains("欠账的根全在退避期"));
        assert!(why(26, 20, 26, false, false, true).contains("失败账上还停着"));

        assert!(generator_stale(26, None, "gen-v2"));
        assert!(generator_stale(26, Some("gen-v1"), "gen-v2"));
        assert!(!generator_stale(26, Some("gen-v2"), "gen-v2"));
        assert!(!generator_stale(0, None, "gen-v2"));
        let plan = generator_recovery_plan(26, Some("gen-v1"), "gen-v2", true).expect("stale");
        assert_eq!(plan.model_start_sesno, 0);
        assert_eq!(plan.reason, "model_generator_changed");
        assert!(generator_recovery_plan(26, None, "gen-v2", false).is_none());
    }
}
