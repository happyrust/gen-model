use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::batch_queue::BatchIntent;
use crate::dbnum_state::DbnumState;
use crate::effects::DiscoveredBatch;
use crate::phase::DataPhase;

/// 启动或稳态模型追平判定出的单库恢复计划。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupModelRecoveryPlan {
    /// ModelOnly 任务的左端：`model_sesno`（`0` = 整库重排）。
    pub model_start_sesno: i32,
    pub reason: &'static str,
}

impl StartupModelRecoveryPlan {
    pub const GENERATOR_CHANGED: Self = Self {
        model_start_sesno: 0,
        reason: "model_generator_changed",
    };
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

/// 按登记行排一条 ModelOnly：右端是登记的数据水位，`plan.model_start_sesno` 是左端（`0` = 整库重排）。
pub fn model_only_batch(
    state: &DbnumState,
    plan: StartupModelRecoveryPlan,
    path: PathBuf,
) -> DiscoveredBatch {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| state.file_name.clone());
    DiscoveredBatch {
        project: state.owner_project.clone(),
        dbnum: state.dbnum,
        db_type: state.db_type.clone(),
        phase: DataPhase::Design,
        epoch_id: 0,
        intent: BatchIntent::ModelOnly,
        model_start_sesno: Some(plan.model_start_sesno),
        path,
        file_name,
        applied_sesno: state.applied_sesno,
        file_latest_sesno: state.applied_sesno,
        previous_observed_sesno: state.applied_sesno,
        first_pending_sesno_time: None,
        file_latest_sesno_time: state.applied_sesno_time.clone(),
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: BTreeMap::new(),
    }
}

/// 本轮核对读到的库级生成器落款。`stamps = None` = 落款读不到，这一轮不按生成器判。
pub struct GeneratorCheck<'a> {
    pub current: &'a str,
    pub enabled: bool,
    pub stamps: Option<&'a BTreeMap<u32, Option<String>>>,
}

fn design_library_in_scope<'a>(
    dbnum: u32,
    registered: &'a BTreeMap<u32, DbnumState>,
    admits: &impl Fn(u32) -> bool,
) -> Option<&'a DbnumState> {
    if !admits(dbnum) {
        return None;
    }
    registered
        .get(&dbnum)
        .filter(|state| state.db_type.eq_ignore_ascii_case("DESI") && state.applied_sesno > 0)
}

/// 当前 MDB 声明的、监听域内、登记为 DESI 且有数据水位的库里，库级生成器落款与本进程不一致的那些（升序）。
/// 第一格是核对过的库数。
pub fn generator_stale_libraries(
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
    admits: impl Fn(u32) -> bool,
    current: &str,
    stamps: &BTreeMap<u32, Option<String>>,
) -> (usize, Vec<u32>) {
    let mut examined = 0;
    let mut stale = Vec::new();
    for &dbnum in declared {
        let Some(state) = design_library_in_scope(dbnum, registered, &admits) else {
            continue;
        };
        if state.model_sesno <= 0 {
            continue;
        }
        examined += 1;
        let stamped = stamps.get(&dbnum).and_then(|stamped| stamped.as_deref());
        if generator_stale(state.model_sesno, stamped, current) {
            stale.push(dbnum);
        }
    }
    (examined, stale)
}

/// 启动复核的判决：哪些库要排 ModelOnly、从哪排。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StartupPlan {
    /// 监听域内的声明库数。
    pub examined: usize,
    /// 声明了却没有登记行的库。
    pub not_registered: Vec<u32>,
    pub generator_stale: Vec<u32>,
    /// 升序；生成器变了的库整库重排，压过「只欠一窗」的水位判决。
    pub recoveries: Vec<(u32, StartupModelRecoveryPlan)>,
}

pub fn plan_startup_recovery(
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
    admits: impl Fn(u32) -> bool,
    generator: &GeneratorCheck<'_>,
) -> StartupPlan {
    let generator_stale = generator
        .stamps
        .map(|stamps| {
            generator_stale_libraries(declared, registered, &admits, generator.current, stamps).1
        })
        .unwrap_or_default();
    let mut plan = StartupPlan::default();
    for &dbnum in declared {
        if !admits(dbnum) {
            continue;
        }
        plan.examined += 1;
        if !registered.contains_key(&dbnum) {
            plan.not_registered.push(dbnum);
            continue;
        }
        let Some(state) = design_library_in_scope(dbnum, registered, &admits) else {
            continue;
        };
        let rebuild = generator.enabled && generator_stale.contains(&dbnum);
        let recovery = if rebuild {
            Some(StartupModelRecoveryPlan::GENERATOR_CHANGED)
        } else {
            startup_model_recovery_plan(state.applied_sesno, state.model_sesno)
        };
        if let Some(recovery) = recovery {
            plan.recoveries.push((dbnum, recovery));
        }
    }
    plan.generator_stale = generator_stale;
    plan
}

/// 稳态补偿的逐库闸：队列快照、欠账根退避、数据批次 park。
pub struct CatchUpGates<'a> {
    pub queued: &'a BTreeSet<u32>,
    pub all_chasing_backing_off: &'a dyn Fn(u32, i32) -> bool,
    pub parked: &'a dyn Fn(u32, i32) -> bool,
}

/// 稳态补偿对当前 MDB 声明库逐个判（升序）。`only` 限定名单；不在名单里的库不出现在结果里。
pub fn plan_steady_catch_up(
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
    admits: impl Fn(u32) -> bool,
    only: Option<&BTreeSet<u32>>,
    gates: &CatchUpGates<'_>,
) -> Vec<(u32, Result<StartupModelRecoveryPlan, &'static str>)> {
    declared
        .iter()
        .copied()
        .filter(|dbnum| only.is_none_or(|only| only.contains(dbnum)))
        .map(|dbnum| {
            let verdict = if !admits(dbnum) {
                Err("不在监听范围内，稳态补偿不管它")
            } else if let Some(state) = registered.get(&dbnum) {
                if state.db_type.eq_ignore_ascii_case("DESI") {
                    steady_catch_up_verdict(
                        state.applied_sesno,
                        state.model_sesno,
                        state.file_latest_sesno,
                        gates.queued.contains(&dbnum),
                        (gates.all_chasing_backing_off)(dbnum, state.applied_sesno),
                        (gates.parked)(dbnum, state.file_latest_sesno),
                    )
                } else {
                    Err("登记的不是 DESI 库")
                }
            } else {
                Err("DBNUM 注册表里没有它")
            };
            (dbnum, verdict)
        })
        .collect()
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
    }

    fn library(dbnum: u32, db_type: &str, applied: i32, model: i32) -> DbnumState {
        DbnumState {
            dbnum,
            owner_project: "AMS".to_string(),
            db_type: db_type.to_string(),
            file_name: format!("ams{dbnum}_0001"),
            applied_sesno: applied,
            file_latest_sesno: applied,
            applied_sesno_time: Some("t".to_string()),
            model_sesno: model,
            ..Default::default()
        }
    }

    fn registry(rows: &[DbnumState]) -> BTreeMap<u32, DbnumState> {
        rows.iter().map(|row| (row.dbnum, row.clone())).collect()
    }

    #[test]
    fn a_model_only_batch_runs_from_the_plan_start_to_the_registered_data_watermark() {
        let state = library(8000, "DESI", 26, 20);
        let plan = startup_model_recovery_plan(26, 20).expect("behind");
        let batch = model_only_batch(&state, plan, PathBuf::from("/p/ams8000_0001"));
        assert_eq!(batch.intent, BatchIntent::ModelOnly);
        assert_eq!(batch.phase, DataPhase::Design);
        assert_eq!(batch.model_start_sesno, Some(20));
        assert_eq!(
            (batch.applied_sesno, batch.file_latest_sesno, batch.previous_observed_sesno),
            (26, 26, 26)
        );
        assert_eq!(batch.file_name, "ams8000_0001");
        assert_eq!(batch.project, "AMS");
        assert_eq!(batch.file_latest_sesno_time.as_deref(), Some("t"));
        assert!(batch.regen_roots.is_empty() && batch.catalogue_stamps.is_empty());
        let rootless = model_only_batch(&state, plan, PathBuf::from("/"));
        assert_eq!(rootless.file_name, "ams8000_0001", "路径没有文件名时用登记行的");
    }

    #[test]
    fn startup_plan_rebuilds_changed_generators_whole_and_catches_up_lagging_watermarks() {
        let registered = registry(&[
            library(8000, "DESI", 26, 26),
            library(8001, "DESI", 26, 20),
            library(8002, "DESI", 26, 26),
            library(8003, "DESI", 26, 0),
            library(8004, "CATA", 26, 0),
            library(8005, "DESI", 0, 0),
            library(8006, "DESI", 26, 20),
        ]);
        let declared: BTreeSet<u32> = (8000..=8007).collect();
        let stamps: BTreeMap<u32, Option<String>> = [
            (8000, Some("gen-v2".to_string())),
            (8001, Some("gen-v2".to_string())),
            (8002, Some("gen-v1".to_string())),
        ]
        .into_iter()
        .collect();
        let admits = |dbnum: u32| dbnum != 8006;
        let check = |enabled, stamps| GeneratorCheck {
            current: "gen-v2",
            enabled,
            stamps,
        };

        let plan = plan_startup_recovery(&declared, &registered, admits, &check(true, Some(&stamps)));
        assert_eq!(plan.examined, 7, "8006 在监听域外不算");
        assert_eq!(plan.not_registered, vec![8007]);
        assert_eq!(plan.generator_stale, vec![8002], "8003 没盖过模型水位，归水位核对");
        let recoveries: Vec<(u32, i32, &str)> = plan
            .recoveries
            .iter()
            .map(|(dbnum, plan)| (*dbnum, plan.model_start_sesno, plan.reason))
            .collect();
        assert_eq!(
            recoveries,
            vec![
                (8001, 20, "model_watermark_behind"),
                (8002, 0, "model_generator_changed"),
                (8003, 0, "model_never_stamped"),
            ]
        );

        let off = plan_startup_recovery(&declared, &registered, admits, &check(false, Some(&stamps)));
        assert_eq!(off.generator_stale, vec![8002], "开关关着照样点名");
        assert!(off.recoveries.iter().all(|(dbnum, _)| *dbnum != 8002), "关着不排");

        let unreadable = plan_startup_recovery(&declared, &registered, admits, &check(true, None));
        assert!(unreadable.generator_stale.is_empty(), "落款读不到这一轮不按生成器判");
        assert_eq!(unreadable.recoveries.len(), 2);
    }

    #[test]
    fn generator_scan_counts_stamped_design_libraries_in_scope_and_flags_missing_stamps() {
        let registered = registry(&[
            library(7997, "DESI", 10, 10),
            library(7998, "DESI", 10, 10),
            library(7999, "DESI", 10, 0),
            library(8000, "DESI", 10, 10),
            library(8001, "ISOD", 10, 10),
            library(8002, "DESI", 10, 10),
        ]);
        let declared: BTreeSet<u32> = [7997, 7998, 7999, 8001, 8002].into_iter().collect();
        let stamps: BTreeMap<u32, Option<String>> =
            [(7997, Some("gen-v2".to_string())), (7998, None)].into_iter().collect();
        let (examined, stale) =
            generator_stale_libraries(&declared, &registered, |dbnum| dbnum != 8002, "gen-v2", &stamps);
        assert_eq!(examined, 2, "8000 不在 MDB，8001 不是 DESI，7999 没盖过，8002 域外");
        assert_eq!(stale, vec![7998], "旧行没有落款也算不一致");
    }

    #[test]
    fn steady_plan_names_why_each_declared_library_is_skipped() {
        let registered = registry(&[
            library(8000, "DESI", 26, 20),
            library(8001, "DESI", 26, 26),
            library(8002, "CATA", 26, 0),
            library(8003, "DESI", 26, 20),
            library(8004, "DESI", 26, 20),
            library(8005, "DESI", 26, 20),
        ]);
        let declared: BTreeSet<u32> = (8000..=8007).collect();
        let queued: BTreeSet<u32> = [8003].into_iter().collect();
        let gates = CatchUpGates {
            queued: &queued,
            all_chasing_backing_off: &|dbnum, applied| dbnum == 8004 && applied == 26,
            parked: &|dbnum, latest| dbnum == 8005 && latest == 26,
        };
        let verdicts = plan_steady_catch_up(&declared, &registered, |dbnum| dbnum != 8007, None, &gates);
        let reasons: Vec<(u32, Result<i32, &str>)> = verdicts
            .into_iter()
            .map(|(dbnum, verdict)| (dbnum, verdict.map(|plan| plan.model_start_sesno)))
            .collect();
        assert_eq!(
            reasons,
            vec![
                (8000, Ok(20)),
                (8001, Err("模型水位已追平数据水位（或数据水位还没建立），没有欠着的")),
                (8002, Err("登记的不是 DESI 库")),
                (8003, Err("队列里已经有这个库的任务")),
                (8004, Err("欠账的根全在退避期")),
                (8005, Err("失败账上还停着")),
                (8006, Err("DBNUM 注册表里没有它")),
                (8007, Err("不在监听范围内，稳态补偿不管它")),
            ]
        );
        let only: BTreeSet<u32> = [8000, 8009].into_iter().collect();
        let named = plan_steady_catch_up(&declared, &registered, |_| true, Some(&only), &gates);
        assert_eq!(named.len(), 1, "名单外与不在 MDB 的不出现");
        assert_eq!(named[0].0, 8000);
    }
}
