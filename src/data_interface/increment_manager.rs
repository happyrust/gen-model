// 标准库导入
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

// AIOS核心模块导入
use aios_core::options::DbOption;
use aios_core::pdms_types::*;
use aios_core::pe::SPdmsElement;
use aios_core::tool::db_tool::db1_dehash;
use aios_core::version::{backup_data, backup_owner_relate};
use aios_core::{RefU64Vec, RefnoEnum};
use aios_core::{get_default_name, get_pe};
use anyhow::Context;

// 异步和工具库导入
use indexmap::{IndexMap, IndexSet};
use itertools::Itertools;
use notify::{Config, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};

use crate::data_interface::db_file_header;
use crate::data_interface::db_file_header::DbBasicInfo;
use crate::data_interface::db_file_registry::DbFileRegistry;
use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement};

// 其他依赖导入
use petgraph::visit::Walker;
use tokio::fs::create_dir_all;
use walkdir::WalkDir;

// 本地模块导入
use crate::api::element::gen_pdms_element_insert_sql;
use crate::data_interface::debug_scope;
use crate::data_interface::interface::PdmsDataInterface;
use crate::data_interface::project_paths::{MountState, path_starts_with};
use crate::data_interface::sesno_range::COLD_START_DB_TYPES;
use crate::data_interface::sweep_log;
use crate::data_interface::tidb_manager::AiosDBManager;
use crate::data_interface::update_scope::UpdateScope;
use crate::data_interface::watch_scope;
use crate::fast_model::aabb_refresh::update_inst_relate_aabbs_by_refnos_incremental;
use crate::fast_model::*;
use tracing_subscriber::fmt::format;

use crate::consts::PDMS_ELEMENTS_TABLE;

/// 初始化准入门：自动发现收不收这个库。`/dbnums` 逐行的 `awaiting_manual_initialization`
/// 用的也是它，两处一个口径。
pub(crate) fn automatic_discovery_admits(
    db_type: &str,
    initialized: bool,
    auto_initialize_new_dbnums: bool,
    already_queued: bool,
) -> bool {
    // An accepted manual initialization must survive Meta -> Design manifest refreshes.
    // Meta 库承载 MDB 声明与 UDA 字典，是设计库初始化的前置：站点一启动就要在库里，
    // 不等手动初始化（ADR-107）。
    initialized
        || auto_initialize_new_dbnums
        || already_queued
        || crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type)
            == crate::data_interface::initialization_phase::DataPhase::Meta
}

/// [`AiosDBManager::discover_batch`] 的三种结局。「拦下等手动初始化」此前与「水位已
/// 覆盖」折叠在同一个 `Ok(None)` 里，重扫收尾分不出该汇总谁——初始化准入门要有
/// 自己的桶与嗓音（对齐 out_of_scope / watch_excluded / debug_excluded 各说各话），
/// 就得先在这里把两种「没活」分开。
enum DiscoveryOutcome {
    /// 有活要干：基线（从未应用）或增量窗口，怎么干由 worker 冻结点的
    /// `needs_initial_load` 分家。
    Batch(crate::data_interface::batch_scheduler::DiscoveredBatch),
    /// 水位已覆盖（或合法空库凭据在案），本轮没活。
    UpToDate,
    /// 从未应用过且 `auto_initialize_new_dbnums = false`：不入队，等 plant-ui 手动初始化。
    /// Meta 库不会落到这里（ADR-107）。
    AwaitingManualInitialization,
}

/// 最近一轮自动发现被初始化准入门拦下的库（去重排序）。整面重扫整体覆写——手动
/// 初始化完成后下一轮自然清空；子集补扫（share-remount）只并入新增，它没看其余
/// 目录，没资格清别人。`/health` 据此点名；逐库真值仍以
/// `/dbnums.awaiting_manual_initialization` 为准（那一格按水位现算，不依赖重扫跑过）。
static AWAITING_MANUAL_INIT_SNAPSHOT: std::sync::Mutex<Vec<u32>> =
    std::sync::Mutex::new(Vec::new());

fn record_awaiting_manual_init(held: &[u32], full_surface: bool) {
    let mut snapshot = AWAITING_MANUAL_INIT_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if full_surface {
        snapshot.clear();
    }
    snapshot.extend_from_slice(held);
    snapshot.sort_unstable();
    snapshot.dedup();
}

/// `/health` 的「等待前端手动初始化」一格：最近一轮重扫被初始化准入门拦下的 dbnum。
pub fn awaiting_manual_initialization_snapshot() -> Vec<u32> {
    AWAITING_MANUAL_INIT_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn running_queue_row(
    rows: &[crate::data_interface::batch_scheduler::QueueRow],
) -> Option<&crate::data_interface::batch_scheduler::QueueRow> {
    rows.iter().find(|row| row.state == "running")
}

/// 入队前的 park 复判（2026-10-28，park 双入队缺陷）。
///
/// 扫描循环已经按 `batch_failure_parked` 判过一次（命中 → blocker + 跳过），但从那一判到 `enqueue_discovered`
/// 真正入队之间有一段窗口：循环还在扫别的文件时，另一条发现路（scope-refresh 与 reconcile 各自独立）排的同右端批次
/// 可能已经跑完并失败、账本刚写 `streak=1`；本轮早已算好的 `params` 若照常入队，就是同一右端的第二次尝试——
/// 实测两次失败相隔 545 ms，`DATA_BATCH_PARK_AFTER = 1` 的语义失守。活动闸只串行化发现轮、running 闸只挡在飞，
/// `batch_queue::enqueue` 此刻也没有同 dbnum 排队行可并（失败行已 `finish` 摘掉），三道都挡不住「刚失败」。
/// 所以在 `enqueue_discovered` 的 running 闸之前、仍持活动闸时再判一次——两条 drain 都在闸后，一处盖两路；
/// 查询右端前进会顺带清账，重复判是幂等的。
///
/// 命中时的处置与扫描循环那一段同口径：控制台一句、首次命中落盘 `record_park`、返回一条带库号的 blocker；
/// 入不入队由调用方决定（都不入）。库号用 HEAD 已有的 `with_dbnum` 带，不依赖未提交的 `scoped_to`，所以这条
/// blocker 挡的是整相而不是只挡本库——为的是本修复能作为独立补丁落到 HEAD（f7ee75b6）。
fn log_and_record_parked(
    origin: &str,
    db_no: u32,
    db_type: &str,
    project: &str,
    phase: crate::data_interface::initialization_phase::DataPhase,
    file_path: Option<&str>,
    parked: &crate::data_interface::batch_worker::ParkedVerdict,
) {
    let msg = if phase == crate::data_interface::initialization_phase::DataPhase::Meta {
        format!(
            "[{origin}] dbnum={db_no} 必备数据批次已失败（同右端第 {} 次）且右端未前进，已跳过并记录日志（不阻断后续阶段与部署，保存新会话或人工执行恢复）；原因：{}",
            parked.streak, parked.last_reason
        )
    } else {
        format!(
            "[{origin}] dbnum={db_no} 数据批次已失败（同右端第 {} 次）且右端未前进，本轮不自动重跑（保存新会话或人工执行恢复）；原因：{}",
            parked.streak, parked.last_reason
        )
    };
    log::error!("{msg}");
    println!("{msg}");
    if parked.first_notice {
        crate::data_interface::batch_failure_log::record_park(
            &crate::data_interface::batch_failure_log::BatchPark {
                dbnum: db_no,
                db_type,
                project,
                phase: phase.as_str(),
                streak: parked.streak,
                max_attempts: parked.park_after,
                cause: parked.cause,
                end_sesno: parked.end_sesno,
                file_path,
                last_reason: &parked.last_reason,
                first_at: &parked.first_at,
                last_at: &parked.last_at,
            },
        );
    }
}

fn park_blocker_before_enqueue(
    origin: &str,
    found: &crate::data_interface::batch_scheduler::DiscoveredBatch,
    parked: &crate::data_interface::batch_worker::ParkedVerdict,
) -> crate::data_interface::initialization_phase::PhaseBlocker {
    let msg = if found.phase == crate::data_interface::initialization_phase::DataPhase::Meta {
        format!(
            "[{origin}] dbnum={} 必备数据批次已失败（同右端第 {} 次）且右端未前进，入队前复判命中，已跳过并记录日志（不阻断后续阶段与部署，保存新会话或人工执行恢复）；原因：{}",
            found.dbnum, parked.streak, parked.last_reason
        )
    } else {
        format!(
            "[{origin}] dbnum={} 数据批次已失败（同右端第 {} 次）且右端未前进，入队前复判命中，\
             本轮不自动重跑（保存新会话或人工执行恢复）；原因：{}",
            found.dbnum, parked.streak, parked.last_reason
        )
    };
    log::error!("{msg}");
    println!("{msg}");
    if parked.first_notice {
        crate::data_interface::batch_failure_log::record_park(
            &crate::data_interface::batch_failure_log::BatchPark {
                dbnum: found.dbnum,
                db_type: &found.db_type,
                project: &found.project,
                phase: found.phase.as_str(),
                streak: parked.streak,
                max_attempts: parked.park_after,
                cause: parked.cause,
                end_sesno: parked.end_sesno,
                file_path: found.path.to_str(),
                last_reason: &parked.last_reason,
                first_at: &parked.first_at,
                last_at: &parked.last_at,
            },
        );
    }
    crate::data_interface::initialization_phase::PhaseBlocker::new(
        found.phase,
        format!(
            "dbnum={} 数据批次已失败（同右端第 {} 次），已暂停自动重试（新会话或人工执行恢复）",
            found.dbnum, parked.streak
        ),
    )
    .with_dbnum(found.dbnum)
    .with_project(found.project.clone())
}

/// 入队前的退避复判（ADR-110）：必备数据库的数据批次失败之后、退避到期之前，哪一轮发现都不重排它。
///
/// 失败之后紧跟着的重扫很多——SYST 入库后的范围刷新、换阶段重扫、周期对账——不拦的话两次自动重试几百毫秒就用完了，
/// 「过 10 秒、30 秒再试」成了空话：文件被占用、共享盘抖一下这类失败要的正是过一会儿。到期的那一轮整面重扫由 worker
/// 主循环按时补（`essential_data::take_due_retry`），那时这里放行。
///
/// 命中的行不入队，记一条只挡本库的阻断：Meta 相的屏障留在原地（设计库不会抢在它前面入库），同相的兄弟库照常出队。
/// 阻断的话里不带「还有几秒」：快道把阻断并入活动 epoch 时按原话去重（`merge_blockers`），带秒数就每轮多一条。
fn backoff_blocker_before_enqueue(
    origin: &str,
    found: &crate::data_interface::batch_scheduler::DiscoveredBatch,
    backoff: &crate::data_interface::batch_worker::BackoffVerdict,
) -> crate::data_interface::initialization_phase::PhaseBlocker {
    println!(
        "[{origin}] dbnum={} 上一次入库失败（同右端第 {} 次，上限 {}），约 {} 秒后自动重试，本轮不排",
        found.dbnum,
        backoff.streak,
        backoff.park_after,
        backoff.left.as_secs().max(1)
    );
    crate::data_interface::initialization_phase::PhaseBlocker::new(
        found.phase,
        format!(
            "dbnum={} 上一次入库失败（同右端第 {} 次），等自动重试：{}",
            found.dbnum, backoff.streak, backoff.last_reason
        ),
    )
    .scoped_to(found.dbnum)
    .with_project(found.project.clone())
}

/// 不连任何外部服务的管理器，给 `_on` 系列在 mem:// 上做行为测试。
#[cfg(test)]
pub(crate) fn offline_manager_for_tests() -> AiosDBManager {
    AiosDBManager {
        projects: Vec::new(),
        needed_parse_files: None,
        project_path: String::new(),
        db_option: Default::default(),
        watcher: Default::default(),
        rtree: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn automatic_discovery_keeps_existing_databases_and_cold_databases_are_opt_in() {
        assert!(!super::automatic_discovery_admits("DESI", false, false, false));
        assert!(super::automatic_discovery_admits("DESI", true, false, false));
        assert!(super::automatic_discovery_admits("DESI", false, true, false));
        assert!(super::automatic_discovery_admits("DESI", true, true, false));
        assert!(super::automatic_discovery_admits("DESI", false, false, true));
    }

    /// ADR-107：Meta 库从没初始化过、开关关着也照样准入；设计库与目录库照旧要开关。
    #[test]
    fn the_admission_gate_never_holds_meta_libraries() {
        for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
            assert!(
                super::automatic_discovery_admits(db_type, false, false, false),
                "{db_type}"
            );
        }
        for db_type in ["DESI", "ISOD", "CATA", "PADD", ""] {
            assert!(
                !super::automatic_discovery_admits(db_type, false, false, false),
                "{db_type}"
            );
        }
    }

    /// 快照是「最近一轮重扫」语义：整面覆写（**含空轮清空**——手动初始化完成后
    /// /health 那一格靠这一步熄掉），子集补扫只并入——补挂轮没看其余目录，没资格
    /// 清别人。输入不必预先去重排序，快照自己收口。
    #[test]
    fn the_awaiting_manual_init_snapshot_replaces_on_full_sweeps_and_merges_on_subsets() {
        super::record_awaiting_manual_init(&[8021, 8021, 7003], true);
        assert_eq!(
            super::awaiting_manual_initialization_snapshot(),
            vec![7003, 8021]
        );
        super::record_awaiting_manual_init(&[9001], false);
        assert_eq!(
            super::awaiting_manual_initialization_snapshot(),
            vec![7003, 8021, 9001]
        );
        super::record_awaiting_manual_init(&[], true);
        assert!(super::awaiting_manual_initialization_snapshot().is_empty());
    }

    /// 初始化准入门在重扫里有**自己的桶与嗓音**（2026-09-09）：拦下的库聚成收尾
    /// 一句汇总（不逐库刷屏），快照每轮无条件更新，且排在「声明了却没文件」那句
    /// 之前。快照更新不许挂在「桶非空」底下——空轮覆写正是清 /health 那一格的一步。
    #[test]
    fn the_sweep_gives_the_initialization_admission_gate_its_own_voice() {
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let summary = super::header_diagnostics_summary(&e3d_io::DatabaseHeaderDiagnostics {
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
        let startup = include_str!("../lib.rs");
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
        let sampler = include_str!("dabacon_tag_summary.rs");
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

    use super::*;
    use crate::SUL_DB;
    use std::path::Path;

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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
            super::warn_hot_dirs_once("测试：前缀没命中", &subject, &prefixes),
            1,
            "第一次要报"
        );
        assert_eq!(
            super::warn_hot_dirs_once("测试：前缀没命中", &subject, &prefixes),
            0,
            "同一个前缀第二次不许再报"
        );
        let other = [PathBuf::from("/share/Other")];
        assert_eq!(
            super::warn_hot_dirs_once("测试：前缀没命中", &other, &prefixes),
            1,
            "换一条新前缀照常报"
        );
        // 大小写不同：Windows 上是同一个前缀，不许再报；Linux 上是另一条路径，要报。
        assert_eq!(
            super::warn_hot_dirs_once(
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("increment_manager.rs");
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
        let src = include_str!("dbnum_state.rs");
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
            super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "PADD", 7322),
            super::ChangedFileDisposition::OutOfScope
        );
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "PROP", 7200),
            super::ChangedFileDisposition::OutOfScope
        );
        // When watch_scope is set, out-of-scope PADD is classified as WatchExcluded (still never escalates).
        watch_scope::set_dbnums_for_tests(vec![8000], watch_scope::Origin::Config);
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "PADD", 7322),
            super::ChangedFileDisposition::WatchExcluded
        );
        watch_scope::set_dbnums_for_tests(Vec::new(), watch_scope::Origin::Config);
        // Foreign SYST/COMM/MISC and foreign DESI must skip without escalating.
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "SYST", 8191),
            super::ChangedFileDisposition::SkipForeignOrOutOfScope
        );
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "ZDJ", "COMM", 8192),
            super::ChangedFileDisposition::SkipForeignOrOutOfScope
        );
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "DESI", 7015),
            super::ChangedFileDisposition::SkipForeignOrOutOfScope
        );
        // In-scope main project SYST -> InScopeSysMeta; declared DESI -> DesignInScope; CATA -> CatalogueObserve.
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "SYST", 8191),
            super::ChangedFileDisposition::InScopeSysMeta
        );
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaMarineSample", "DESI", 8000),
            super::ChangedFileDisposition::DesignInScope
        );
        assert_eq!(
            super::classify_changed_file_disposition(&option, &scope, "AvevaCatalogue", "CATA", 7000),
            super::ChangedFileDisposition::CatalogueObserve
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
        assert!(super::is_unchanged_sys_meta_state(
            &sys_state,
            "AvevaMarineSample",
            &path,
            "SYST",
            4096,
            281
        ));
        assert!(!super::is_unchanged_sys_meta_state(
            &sys_state,
            "AvevaMarineSample",
            &path,
            "SYST",
            4096,
            282
        ));
        assert!(!super::is_unchanged_sys_meta_state(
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
        assert!(super::is_unchanged_caught_up_desi_state(
            &desi_state,
            "AvevaMarineSample",
            &desi_path,
            "DESI",
            1024,
            42
        ));
        assert!(!super::is_unchanged_caught_up_desi_state(
            &desi_state,
            "AvevaMarineSample",
            &desi_path,
            "DESI",
            1024,
            43
        ));
        assert!(!super::is_unchanged_caught_up_desi_state(
            &desi_state,
            "AvevaMarineSample",
            &desi_path,
            "DESI",
            2048,
            42
        ));
    }

    fn write_synthetic_sweep_db(
        dir: &Path,
        name: &str,
        dbnum: u32,
        db_type: &str,
        sesno: u32,
        extra_bytes: usize,
    ) -> PathBuf {
        const WORDS_PER_PAGE: u32 = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
        let put_be = |page: &mut [u8], offset: usize, value: u32| {
            page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        };
        let element_word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
        let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
        put_be(&mut pages[0], 0x04, 2);
        put_be(&mut pages[0], 0x08, dbnum);
        put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
        put_be(&mut pages[0], 0x28, 1);
        put_be(&mut pages[0], 0x2C, 1);
        put_be(&mut pages[0], 0x30, 1);
        put_be(&mut pages[0], 0x34, WORDS_PER_PAGE);
        put_be(&mut pages[0], 0x38, element_word0);
        put_be(&mut pages[1], 0x00, 3);
        put_be(&mut pages[1], 0x04, u32::MAX);
        put_be(&mut pages[1], 0x0C, sesno);
        put_be(&mut pages[1], 0x1C, 2);
        put_be(&mut pages[1], 0x20, 1);
        put_be(&mut pages[2], 0x00, 5);
        let mut bytes = pages.concat();
        bytes.resize(bytes.len() + extra_bytes, 0);
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write synthetic sweep db");
        path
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
        let mgr = super::offline_manager_for_tests();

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
                (super::DiscoveryOutcome::Batch(found), true) => {
                    assert_eq!(found.phase, DataPhase::Meta, "{db_type}");
                    assert_eq!(found.applied_sesno, 0, "{db_type} 按首载入队");
                    assert_eq!(found.file_latest_sesno, 10, "{db_type}");
                }
                (super::DiscoveryOutcome::AwaitingManualInitialization, false) => {}
                (super::DiscoveryOutcome::Batch(_), false) => {
                    panic!("{db_type} 从没初始化过、开关关着：设计库要等手动初始化")
                }
                (_, true) => panic!("{db_type} 是 Meta 库：开关关着也必须入队"),
                (super::DiscoveryOutcome::UpToDate, false) => {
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
        let facts = super::collect_dir_sweep_facts(&watch_dirs, "test")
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
            super::catalogue_manifest_from_facts_with(&option, &facts, &closure, &priority);
        assert!(blockers.is_empty(), "{blockers:?}");
        assert!(selected.contains(&ams_cata) && selected.contains(&acp_cata));
        assert_eq!(cata_deps.len(), 2);
        assert!(!identities.is_empty());
        let _ = ams_sys;

        let collapse = super::collapse_extract_families_from_facts(&option, &facts);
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[8000]);
        let verdicts = super::CachedExtractVerdicts::default();
        assert!(watch_scope_admits("DESI", 8000));

        let fetched = vec![
            super::FetchedChangedFile {
                path: padd_file,
                file_size: 1024,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&ams_dir.join("ams7322_0001")),
                sesno: Some(Ok(3)),
            },
            super::FetchedChangedFile {
                path: foreign_sys.clone(),
                file_size: 1024,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&foreign_sys),
                sesno: Some(Ok(12)),
            },
            super::FetchedChangedFile {
                path: main_sys.clone(),
                file_size: sys_size,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&main_sys),
                sesno: Some(Ok(10)),
            },
            super::FetchedChangedFile {
                path: main_desi.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&main_desi),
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
            matches!(verdict, super::DirtySweepVerdict::Done),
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
                vec![super::FetchedChangedFile {
                    path: main_sys_advanced.clone(),
                    file_size: adv_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&main_sys_advanced),
                    sesno: Some(Ok(11)),
                }]
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict, super::DirtySweepVerdict::Escalate(_)),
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
                    super::FetchedChangedFile {
                        path: main_desi_advanced.clone(),
                        file_size: desi_adv_size,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&main_desi_advanced),
                        sesno: Some(Ok(8)),
                    },
                    super::FetchedChangedFile {
                        path: main_sys_advanced.clone(),
                        file_size: adv_size,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&main_sys_advanced),
                        sesno: Some(Ok(11)),
                    },
                ]
            )
            .await
            .unwrap();
        assert!(matches!(verdict, super::DirtySweepVerdict::Escalate(_)));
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7998]);
        let verdicts = super::CachedExtractVerdicts::default();

        // Path-sorted order puts `ams7998_0001` (DESI:7998, sesno 125->126) BEFORE
        // `amscom` (COMM:8190, pointing at old share path -> triggers escalation).
        let fetched = vec![
            super::FetchedChangedFile {
                path: desi_path.clone(),
                file_size: desi_size,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&desi_path),
                sesno: Some(Ok(126)),
            },
            super::FetchedChangedFile {
                path: comm_path.clone(),
                file_size: comm_size,
                modified_ms: None,
                info: super::try_parse_db_basic_info(&comm_path),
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
            matches!(verdict, super::DirtySweepVerdict::Escalate(_)),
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
        assert_eq!(check.gate, super::ScanGate::Proceed);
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

        let watched_keys = super::watched_dir_key_set(std::slice::from_ref(&ams_dir));
        assert!(super::is_watched_dir_path(&ams_dir, &watched_keys));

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
        let dir_fetched = super::prefetch_changed_file_with(ams_dir.clone(), |p| {
            dir_parse_calls.set(dir_parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        });
        assert!(dir_fetched.is_none(), "directory must be skipped by prefetch");
        assert_eq!(dir_parse_calls.get(), 0, "directory must never open as file");

        let desi_fetched =
            super::prefetch_changed_file_with(desi_path.clone(), super::try_parse_db_basic_info)
                .map(|mut item| {
                    item.sesno = Some(Ok(134));
                    item
                });
        let fetched: Vec<_> = [dir_fetched, desi_fetched].into_iter().flatten().collect();
        assert_eq!(fetched.len(), 1);

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7998]);
        let verdicts = super::CachedExtractVerdicts::default();
        let verdict = mgr
            .sweep_changed_files_on(&db, &scope, &verdicts, "test-dir-no-escalate", 2, fetched)
            .await
            .unwrap();
        assert!(
            matches!(verdict, super::DirtySweepVerdict::Done),
            "ams000 directory event must not escalate fast-path to full rescan"
        );

        // A genuinely deleted DB file is not a directory and must STILL produce `info: None` -> Escalate.
        let deleted_path = ams_dir.join("ams8000_0001");
        let missing_fetched =
            super::prefetch_changed_file_with(deleted_path.clone(), super::try_parse_db_basic_info)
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
            matches!(escalate_verdict, super::DirtySweepVerdict::Escalate(_)),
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7998]);
        let verdicts = super::CachedExtractVerdicts::default();
        let verdict = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-fast-path-merge",
                1,
                vec![super::FetchedChangedFile {
                    path: desi_path.clone(),
                    file_size: desi_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&desi_path),
                    sesno: Some(Ok(2)),
                }]
            )
            .await
            .unwrap();
        assert!(matches!(verdict, super::DirtySweepVerdict::Done));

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
        let source = include_str!("increment_manager.rs");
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7811, 7812, 7813, 7814]);
        let mut verdicts = super::CachedExtractVerdicts::default();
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
                    super::FetchedChangedFile {
                        path: desi_ok.clone(),
                        file_size: ok_size,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_ok),
                        sesno: Some(Ok(2)),
                    },
                    super::FetchedChangedFile {
                        path: desi_err.clone(),
                        file_size: err_size,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_err),
                        sesno: Some(Err("simulated smb timeout".to_string())),
                    },
                    super::FetchedChangedFile {
                        path: desi_shadow.clone(),
                        file_size: shadow_size,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_shadow),
                        sesno: Some(Ok(1)),
                    },
                ],
            )
            .await
            .unwrap();
        assert!(matches!(verdict, super::DirtySweepVerdict::Done));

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
                vec![super::FetchedChangedFile {
                    path: desi_shadow_only.clone(),
                    file_size: shadow_only_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&desi_shadow_only),
                    sesno: Some(Ok(1)),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(verdict_shadow_only, super::DirtySweepVerdict::Done));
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7821, 7822, 7823]);
        let verdicts = super::CachedExtractVerdicts::default();

        let verdict = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-167-escalate-baseline",
                3,
                vec![
                    super::FetchedChangedFile {
                        path: desi_a.clone(),
                        file_size: size_a,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_a),
                        sesno: Some(Ok(126)),
                    },
                    super::FetchedChangedFile {
                        path: desi_b.clone(),
                        file_size: size_b,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_b),
                        sesno: Some(Ok(42)),
                    },
                    super::FetchedChangedFile {
                        path: desi_c_new.clone(),
                        file_size: size_c_new,
                        modified_ms: None,
                        info: super::try_parse_db_basic_info(&desi_c_new),
                        sesno: Some(Ok(11)),
                    },
                ],
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict, super::DirtySweepVerdict::Escalate(_)),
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
        assert_eq!(check_a.gate, super::ScanGate::Proceed);
        assert_eq!(check_a.previous_observed_sesno, 125);
        let super::DiscoveryOutcome::Batch(batch_a) = mgr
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
        assert_eq!(check_b.gate, super::ScanGate::Proceed);
        assert_eq!(check_b.previous_observed_sesno, 40);
        let super::DiscoveryOutcome::Batch(batch_b) = mgr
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
            prev_verdicts: Option<super::CachedExtractVerdicts>,
        }
        impl Drop for TestHooksGuard {
            fn drop(&mut self) {
                *super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                *super::TEST_FORCE_HEADER_READ_PANIC_PATH
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                *super::TEST_OVERRIDE_SWEEP_SCOPE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                *super::LAST_EXTRACT_VERDICTS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = self.prev_verdicts.take();
                watch_scope::clear_for_tests();
            }
        }

        let _lease = watch_scope::test_guard();
        let _guard = TestHooksGuard {
            prev_verdicts: super::cached_extract_verdicts(),
        };

        let tmp = tempfile::tempdir().expect("tempdir");
        let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
        let other_dir = tmp.path().join("AvevaMarineSample").join("ams001");
        std::fs::create_dir_all(&ams_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let candidate = write_synthetic_sweep_db(&ams_dir, "ams7829_0001", 7829, "DESI", 1, 128);

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        Arc::make_mut(&mut mgr.watcher).watch_dirs = vec![ams_dir.clone(), other_dir.clone()];

        // 1) 目录枚举阻塞线程 panic → collect_dir_sweep_facts / catalogue_manifest_for_dirs 直接返回 Err。
        *super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ams_dir.clone());
        let walk_err = super::collect_dir_sweep_facts(std::slice::from_ref(&ams_dir), "test-walk-panic")
            .await
            .err()
            .expect("枚举线程 panic 必须返回 Err，不得退化为空 Vec");
        assert!(
            walk_err.to_string().contains("目录枚举线程异常退出"),
            "错误信息应点明枚举线程异常: {walk_err:#}"
        );

        // 2) 并发读头阻塞线程（try_remote_io）panic → catalogue_manifest_for_dirs 直接返回 Err。
        *super::TEST_FORCE_HEADER_READ_PANIC_PATH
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
        super::cache_extract_verdicts(&seeded_collapse);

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

        *super::TEST_OVERRIDE_SWEEP_SCOPE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(("test-enum-panic".to_string(), UpdateScope::for_tests("/ALL", &[7829])));
        *super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ams_dir.clone());
        mgr.sweep_dirs(
            "test-enum-panic",
            vec![ams_dir.clone()],
            super::SweepSurface::Full,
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

        let cached = super::cached_extract_verdicts().expect("判决缓存必须还在");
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
        *super::TEST_OVERRIDE_SWEEP_SCOPE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
            "test-remount-missing-panic".to_string(),
            UpdateScope::for_tests("/ALL", &[7829]),
        ));
        // 仅在枚举 missing_dirs 里的 other_dir 时注入 panic（empty_remount_dir 正常完成）。
        *super::TEST_FORCE_DIR_SWEEP_PANIC_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(other_dir.clone());
        let _ = std::fs::remove_file(&candidate);
        mgr.sweep_dirs(
            "test-remount-missing-panic",
            vec![empty_remount_dir],
            super::SweepSurface::RemountedSubset,
        )
        .await
        .unwrap();

        let cached_after_remount = super::cached_extract_verdicts().expect("补扫异常后判决缓存必须还在");
        assert!(
            cached_after_remount.represented.contains(&seeded_parent)
                && cached_after_remount
                    .dupes
                    .contains(&("AvevaMarineSample".to_string(), 7888)),
            "补扫缺失目录线程异常不得刷新空/局部判决缓存: {cached_after_remount:?}"
        );
    }

    /// GitHub #167 行为测试 (d)：确认快道登记行身份护栏的 `stored.is_file()` 不再裸露在
    /// async 路径中，并且运行时确实经 `remote_io_permits()` 远端 I/O 闸调度执行。
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn fast_path_stored_is_file_runs_through_remote_io_gate() {
        struct WatchScopeClearGuard;
        impl Drop for WatchScopeClearGuard {
            fn drop(&mut self) {
                watch_scope::clear_for_tests();
            }
        }

        // 静态护栏：sweep_changed_files / sweep_changed_files_on 不得裸调 `stored.is_file()`。
        let src = include_str!("increment_manager.rs");
        let fast_path = src
            .split_once(concat!("async fn ", "sweep_changed_files("))
            .expect("sweep_changed_files 未找到")
            .1
            .split_once(concat!("async fn ", "reinit_batch("))
            .expect("sweep_changed_files_on 之后应当是 reinit_batch")
            .0;
        assert!(
            !fast_path.contains("stored.is_file()"),
            "快道 async 路径不得直接裸调 stored.is_file(): {fast_path}"
        );
        assert!(
            fast_path.contains("remote_io(move || stored_probe.is_file()).await"),
            "快道身份护栏必须经 remote_io 远端 I/O 闸探测 stored 文件: {fast_path}"
        );

        // 行为验证：占满 remote_io_permits 信号量后，快道遇到 stored_differs==true 必须挂在闸前；
        // 归还许可后才在阻塞池完成探测并返回 Escalate（旧文件仍在盘上）。
        let _lease = watch_scope::test_guard();
        let _clear = WatchScopeClearGuard;
        watch_scope::set_dbnums_for_tests(vec![7831], watch_scope::Origin::Config);

        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("increment")
            .use_db("fast_path_remote_io_gate_stored_is_file")
            .await
            .unwrap();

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
            crate::data_interface::dbnum_state::escape_surql_str(&stored_old.display().to_string()),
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7831]);
        let verdicts = super::CachedExtractVerdicts::default();
        let fetched = vec![super::FetchedChangedFile {
            path: event_new.clone(),
            file_size: new_size,
            modified_ms: None,
            info: super::try_parse_db_basic_info(&event_new),
            sesno: Some(Ok(11)),
        }];

        let permits = super::remote_io_permits();
        let capacity = std::env::var("AIOS_REMOTE_IO_PERMITS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(16)
            .max(1);
        let held = permits
            .acquire_many_owned(capacity as u32)
            .await
            .expect("acquire all remote_io permits");

        let fut = mgr.sweep_changed_files_on(
            &db,
            &scope,
            &verdicts,
            "test-167-remote-io-gate",
            1,
            fetched,
        );
        tokio::pin!(fut);

        let blocked = tokio::time::timeout(std::time::Duration::from_millis(40), &mut fut).await;
        assert!(
            blocked.is_err(),
            "占满 remote_io 闸时，stored.is_file() 探测必须等待许可而非在 async 线程直接执行"
        );

        drop(held);
        let verdict = fut.await.unwrap();
        assert!(
            matches!(verdict, super::DirtySweepVerdict::Escalate(_)),
            "释放 remote_io 许可后，旧登记文件仍在盘上应升格为整面重扫"
        );
    }

    #[test]
    fn prefetch_changed_file_reuses_stamp_cached_basic_info_without_reopening_unchanged_files() {
        use std::cell::Cell;

        let tmp = tempfile::tempdir().expect("tempdir");
        let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
        std::fs::create_dir_all(&ams_dir).unwrap();
        let path = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 3, 64);

        let parse_calls = Cell::new(0usize);
        let first = super::prefetch_changed_file_with(path.clone(), |p| {
            parse_calls.set(parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        })
        .expect("first fetch");
        assert_eq!(parse_calls.get(), 1);
        assert_eq!(first.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)), Some(("PADD", 7322)));

        // Second fetch with unchanged (size, modified): must hit stamp cache (0 header opens).
        let second = super::prefetch_changed_file_with(path.clone(), |p| {
            parse_calls.set(parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        })
        .expect("second fetch");
        assert_eq!(parse_calls.get(), 1, "warm cache hit must not re-open file");
        assert_eq!(second.info, first.info);

        // Replacing/growing the file invalidates the stamp cache and re-parses the header.
        let _updated = write_synthetic_sweep_db(&ams_dir, "ams7322_0001", 7322, "PADD", 4, 256);
        let third = super::prefetch_changed_file_with(path.clone(), |p| {
            parse_calls.set(parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        })
        .expect("third fetch after size change");
        assert_eq!(parse_calls.get(), 2, "changed stamp must re-parse header");
        assert_eq!(third.info.as_ref().map(|i| i.db_no), Some(7322));

        // Cache reset on share remount forces fresh read.
        super::clear_candidate_basic_info_cache();
        let _fourth = super::prefetch_changed_file_with(path.clone(), |p| {
            parse_calls.set(parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        })
        .expect("fourth fetch after cache clear");
        assert_eq!(parse_calls.get(), 3);

        // Truncating to len == 0 must bypass AND purge stale cache entries.
        std::fs::write(&path, b"").expect("truncate to 0 bytes");
        let zeroed = super::prefetch_changed_file_with(path.clone(), |p| {
            parse_calls.set(parse_calls.get() + 1);
            super::try_parse_db_basic_info(p)
        })
        .expect("zero-length file still yields FetchedChangedFile");
        assert_eq!(parse_calls.get(), 4);
        assert!(zeroed.info.is_none());
        assert!(!super::CANDIDATE_BASIC_INFO_CACHE.contains_key(
            &crate::data_interface::project_paths::path_key(&path)
        ));
    }

    #[tokio::test]
    async fn resolve_changed_file_and_dir_sweep_never_skip_disk_open_for_in_scope_or_reconcile() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
        std::fs::create_dir_all(&ams_dir).unwrap();
        let desi_path = write_synthetic_sweep_db(&ams_dir, "ams7998_0001", 7998, "DESI", 10, 64);

        // Seed cache with stale info under the current (size, modified) stamp.
        let meta = std::fs::metadata(&desi_path).unwrap();
        let stale = super::DbBasicInfo {
            db_type: "PADD".into(),
            ses_pgno: 1,
            db_no: 9999,
        };
        super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));

        // Authoritative full-sweep fact collection must ignore the stale cache and parse DESI:7998 from disk.
        let facts = super::collect_dir_sweep_facts(std::slice::from_ref(&ams_dir), "test")
            .await
            .expect("目录枚举应当成功");
        assert_eq!(facts.len(), 1);
        assert_eq!(
            facts[0].candidates[0]
                .info
                .as_ref()
                .map(|i| (i.db_type.as_str(), i.db_no)),
            Some(("DESI", 7998))
        );

        // Fast-path in-scope refresh must ALSO open via ReadOnlyEngine/read_basic_and_latest_sesno
        // (ignoring stale cache even if SMB fs::metadata cached old stamp for 10s).
        super::record_candidate_basic_info(&desi_path, meta.len(), meta.modified().ok(), Some(&stale));
        let refreshed = super::resolve_changed_file_header_and_sesno_with(
            &desi_path,
            meta.len(),
            crate::data_interface::cata_closure::metadata_modified_ms(&meta),
            |p| super::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
            super::try_parse_db_basic_info,
        );
        assert_eq!(
            refreshed.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)),
            Some(("DESI", 7998))
        );
        assert_eq!(refreshed.sesno.ok(), Some(10));

        // If the open fails AND the file is now unreadable (e.g. truncated while SMB fs::metadata
        // is stale), `info` becomes `None` and the stale cache entry is evicted.
        std::fs::write(&desi_path, b"corrupt").unwrap();
        let truncated = super::resolve_changed_file_header_and_sesno_with(
            &desi_path,
            meta.len(),
            crate::data_interface::cata_closure::metadata_modified_ms(&meta),
            |p| super::db_file_header::read_basic_and_latest_sesno(p).map_err(|e| format!("{e:#}")),
            super::try_parse_db_basic_info,
        );
        assert!(truncated.info.is_none());
        assert!(truncated.sesno.is_err());
        assert!(!super::CANDIDATE_BASIC_INFO_CACHE.contains_key(
            &crate::data_interface::project_paths::path_key(&desi_path)
        ));
    }

    #[test]
    fn sys_meta_escalation_detail_names_transient_sesno_err_and_watermark_diffs() {
        use crate::data_interface::dbnum_state::DbnumState;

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

        let err_detail = super::sys_meta_escalation_detail(
            Some(&state),
            "AvevaMarineSample",
            &path,
            "COMM",
            3821568,
            Some(&Err("sharing violation".into())),
        );
        assert!(err_detail.contains("sesno_err=sharing violation"), "{err_detail}");

        let sesno_detail = super::sys_meta_escalation_detail(
            Some(&state),
            "AvevaMarineSample",
            &path,
            "COMM",
            3821568,
            Some(&Ok(2)),
        );
        assert!(sesno_detail.contains("sesno=applied:1/observed:1->file:2"), "{sesno_detail}");

        let missing_detail = super::sys_meta_escalation_detail(
            None,
            "AvevaMarineSample",
            &path,
            "COMM",
            3821568,
            Some(&Ok(1)),
        );
        assert_eq!(missing_detail, "watermark=missing");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn sweep_changed_files_on_updates_growing_comm_file_size_without_escalating() {
        use crate::data_interface::dbnum_state::DbnumState;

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
            .use_db("comm_append_no_escalate")
            .await
            .unwrap();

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
            crate::data_interface::dbnum_state::escape_surql_str(&comm_grown.display().to_string()),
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

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[7998]);
        let verdicts = super::CachedExtractVerdicts::default();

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
        assert!(!super::is_runtime_sys_append_without_sesno_change(
            &syst_state,
            "AvevaMarineSample",
            &ams_dir.join("amssys"),
            "SYST",
            8192,
            169,
        ));

        // Growing COMM with unchanged sesno=1 must NOT escalate and must update file_size in watermark.
        let verdict = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-comm-append",
                1,
                vec![super::FetchedChangedFile {
                    path: comm_grown.clone(),
                    file_size: grown_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&comm_grown),
                    sesno: Some(Ok(1)),
                }]
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict, super::DirtySweepVerdict::Done),
            "appending runtime pages to amscom without sesno change must not escalate"
        );
        let state_after = DbnumState::read_on(&db, 8190).await.unwrap().unwrap();
        assert_eq!(state_after.file_size, grown_size);
        assert_eq!(state_after.applied_sesno, 1);

        // Shrinking COMM (e.g. file replaced/truncated) must STILL escalate.
        let verdict_shrink = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-comm-shrink",
                1,
                vec![super::FetchedChangedFile {
                    path: comm_grown.clone(),
                    file_size: initial_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&comm_grown),
                    sesno: Some(Ok(1)),
                }]
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict_shrink, super::DirtySweepVerdict::Escalate(_)),
            "shrinking COMM file must still escalate"
        );

        // Advancing COMM sesno (1 -> 2) must STILL escalate.
        let verdict_sesno = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-comm-sesno-adv",
                1,
                vec![super::FetchedChangedFile {
                    path: comm_grown.clone(),
                    file_size: grown_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&comm_grown),
                    sesno: Some(Ok(2)),
                }]
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict_sesno, super::DirtySweepVerdict::Escalate(_)),
            "COMM sesno advance must still escalate"
        );
    }

    /// 库文件白名单。正反例全部取自 `D:/AVEVA/Projects/E3D3.1` 下真实躺着的文件
    /// ——副本的头部与正本一字不差，只能靠名字分辨；认错的代价是 dbnum 1112 拿到
    /// 五个候选、整个库被判「同号重复」而阻断。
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

    #[tokio::test]
    #[ignore = "manual live: copies one configured E3D header into a throwaway duplicate directory"]
    async fn live_watch_directory_blocks_duplicate_dbnum_files() {
        let mut manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let source = manager
            .watcher
            .watch_dirs
            .iter()
            .flat_map(|dir| {
                WalkDir::new(dir)
                    .max_depth(1)
                    .into_iter()
                    .filter_map(Result::ok)
            })
            .find_map(|entry| {
                // 判重不过范围门，所以随便一个能读出头的候选文件都能当夹具源。
                let path = entry.file_type().is_file().then(|| entry.into_path())?;
                is_candidate_db_file(&path).then_some(())?;
                Some((path.clone(), try_parse_db_basic_info(&path)?))
            })
            .expect("configured watch dirs contain an E3D database");
        let mut source_file = fs::File::open(&source.0).expect("open source E3D header");
        let mut header = [0u8; 60];
        source_file
            .read_exact(&mut header)
            .expect("read source E3D header");
        let fixture =
            std::env::temp_dir().join(format!("aios-duplicate-dbnum-{}", std::process::id()));
        fs::create_dir_all(&fixture).expect("create duplicate directory");
        // 副本必须取合 AVEVA 形态的名字：候选门先过 `is_pdms_db_file_name` 白名单，
        // 叫 first/second 根本进不了判重（本用例曾因此腐化——写于白名单落地之前，
        // 判重集合恒为空。dbnum 来自文件头，两个不同序号映射到同一个库号）。
        fs::write(fixture.join("ams9990_0001"), header).expect("write first header");
        fs::write(fixture.join("ams9990_0002"), header).expect("write second header");
        manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));

        // 判重键是 (归属项目, dbnum)；夹具目录不在任何监控目录的归属登记里，
        // `owning_project` 按约定退回配置里的主项目名。
        assert_eq!(
            manager.duplicate_dbnums_across_watch_dirs(),
            HashSet::from([(manager.db_option.project_name.clone(), source.1.db_no)])
        );

        fs::remove_dir_all(&fixture).expect("remove duplicate directory");
    }

    #[tokio::test]
    #[ignore = "manual live: copies one configured E3D header into a throwaway extract-tree directory"]
    async fn live_watch_directory_collapses_master_and_extract() {
        let mut manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let source = manager
            .watcher
            .watch_dirs
            .iter()
            .flat_map(|dir| {
                WalkDir::new(dir)
                    .max_depth(1)
                    .into_iter()
                    .filter_map(Result::ok)
            })
            .find_map(|entry| {
                let path = entry.file_type().is_file().then(|| entry.into_path())?;
                is_candidate_db_file(&path).then_some(())?;
                Some((path.clone(), try_parse_db_basic_info(&path)?))
            })
            .expect("configured watch dirs contain an E3D database");
        let mut source_file = fs::File::open(&source.0).expect("open source E3D header");
        let mut header = [0u8; 60];
        source_file
            .read_exact(&mut header)
            .expect("read source E3D header");
        let fixture = std::env::temp_dir().join(format!(
            "aios-extract-tree-{}-{}",
            std::process::id(),
            source.1.db_no
        ));
        fs::create_dir_all(&fixture).expect("create extract-tree directory");
        let master_name = format!("ams{}", source.1.db_no);
        let leaf_name = format!("ams{}_0001", source.1.db_no);
        fs::write(fixture.join(&master_name), header).expect("write master header");
        fs::write(fixture.join(&leaf_name), header).expect("write leaf header");
        manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));

        assert!(
            manager.duplicate_dbnums_across_watch_dirs().is_empty(),
            "master + unique extract must not Duplicate-block"
        );
        let collapsed = crate::data_interface::extract_family::collapse_extract_families([
            (
                manager.db_option.project_name.clone(),
                source.1.db_no,
                fixture.join(&master_name),
            ),
            (
                manager.db_option.project_name.clone(),
                source.1.db_no,
                fixture.join(&leaf_name),
            ),
        ]);
        assert_eq!(collapsed.selected.len(), 1);
        assert_eq!(
            collapsed.selected[0]
                .leaf_path
                .file_name()
                .and_then(|n| n.to_str()),
            Some(leaf_name.as_str())
        );

        fs::remove_dir_all(&fixture).expect("remove extract-tree directory");
    }

    /// ADR-023 live：真正从启动重扫入口检出“水位已追平、pe 零行”的幽灵水位。
    /// testbed 显式 `startup_autorun=false`，所以先断言首次导入窗口以 held 形态出现；再用
    /// 同 dbnum 的人工触发放行并消费，证明启动发现与 worker 基线闭环接得上。
    #[tokio::test]
    #[ignore = "manual live: wipes and rebuilds AIOS_MANUAL_UPDATE_DBNUM (default 7998)"]
    async fn live_startup_sweep_repairs_a_caught_up_ghost_watermark() {
        use crate::data_interface::batch_scheduler::BatchScheduler;
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::manual_update::dbnum_has_any_pe_row;
        use crate::data_interface::task_registry::{TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        // 本用例的前提是「启动自动执行关闭」——那样首次导入窗口才会以 held 形态出现。
        // 前提不满足就跳过，而不是把断言改成迁就当前配置：`queued` 与 `held` 是两种
        // 不同的启动行为，改断言等于让这条测试不再测它要测的东西。
        //
        // 要跑它：`AIOS_STARTUP_AUTORUN=off cargo test ... -- --ignored`（`DbOption.toml`
        // 里 `startup_autorun = true`，环境变量能双向压过配置）。
        if crate::options::startup_autorun() {
            eprintln!(
                "skip live_startup_sweep_repairs_a_caught_up_ghost_watermark: \
                 startup_autorun 当前为开，本用例要的是关（AIOS_STARTUP_AUTORUN=off）"
            );
            return;
        }
        let project = crate::test_support::manual_update_project().await;
        let dbnum = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
            .map(|value| value.parse::<u32>().expect("dbnum must be u32"))
            .unwrap_or(7998);
        let mgr = Arc::new(
            AiosDBManager::init_form_config()
                .await
                .expect("init manager"),
        );
        if DbnumState::applied_sesno(dbnum)
            .await
            .expect("read applied")
            == 0
        {
            mgr.initialize_project_dbnum_baseline(&project, dbnum)
                .await
                .expect("establish baseline");
        }
        let file_latest = DbnumState::read(dbnum)
            .await
            .expect("read state")
            .expect("registered state")
            .file_latest_sesno;
        SUL_DB
            .query(format!(
                "DELETE pe WHERE dbnum = {dbnum}; \
                 UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {file_latest}, \
                 sesno = {file_latest}, confirmed_empty_baseline_sesno = NONE;"
            ))
            .await
            .expect("seed caught-up ghost")
            .check()
            .expect("valid fixture");

        mgr.sweep_watch_dirs("live-startup-ghost")
            .await
            .expect("startup sweep");
        let row = BatchScheduler::global()
            .snapshot()
            .into_iter()
            .find(|row| row.dbnum == dbnum)
            .expect("startup sweep must enqueue target");
        assert_eq!(row.intent, "apply_window");
        assert_eq!(row.state, "held", "testbed 明确关闭启动自动执行");

        let receipt = mgr
            .enqueue_manual_update(&project, None, Some(&[dbnum]))
            .await;
        assert!(receipt.blocked.is_empty(), "放行不得转成阻断");
        let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
        assert!(ran >= 1, "启动发现的重建批次必须被消费");
        let task = TaskRegistry::global()
            .get(&row.task_id)
            .expect("task exists");
        assert_eq!(
            task.state,
            TaskState::Succeeded,
            "task result: {:?}",
            task.result
        );
        assert_eq!(
            DbnumState::applied_sesno(dbnum)
                .await
                .expect("read applied"),
            file_latest
        );
        assert!(dbnum_has_any_pe_row(dbnum).await.expect("probe backing"));
    }

    /// 全新库（范围内、从未解析：无水位行、无统计行、无 pe 行）的启动重扫路由随
    /// `auto_initialize_new_dbnums` 二分，本用例两拍各钉一半：**显式关掉**——重扫
    /// 发现它但不入队，留给 plant-ui 手动初始化（`/update/execute` 那条路不看这个
    /// 开关）；**缺省或显式开启**——自动发现并走全量基线（`needs_initial_load` →
    /// `initialize_dbnum_baseline`），全程不需要人工放行（ADR-023 §4 的生产缺省，
    /// 2026-09-10 翻回缺省）。两拍都用 `AutoInitializeNewDbnumsOverride` 钉死，
    /// 不靠缺省值——缺省翻面时这条用例不该跟着变。
    ///
    /// 与上一条幽灵水位用例的分界：那条留着登记行（水位在撒谎，属**已初始化库的
    /// 维护**，不受开关门控），这条**连登记行都没有**（`delete_dbnum_fast` 按
    /// DropRow 把 pe / 派生 / 统计 / 水位行全删），对应「新库文件第一次进入监控
    /// 目录」。testbed 配置 `startup_autorun=false`，
    /// 这里显式上弦模拟生产缺省，因此断言重扫行是 queued 而不是 held。
    ///
    /// watcher 换成只含目标库副本的一次性目录（与上面判重/抽取树用例同一手法）：
    /// 全目录重扫会把沙箱里其它未解析库一并入队，多相位清单要靠生产 worker 的
    /// 「相位切换后重扫」循环才能走完（ADR-025），`drain_queue_until_empty` 单独
    /// 消化不了，本用例要钉的又只是这一个库的路由。基线解析按 `included_db_files`
    /// 文件名在项目目录里定位，与发现路径无关，副本与正本同字节，解析结果一致。
    /// 结尾用正本路径补一次扫描裁决，`PathMigrated` 自动迁移把登记路径还原。
    #[tokio::test]
    #[ignore = "manual live: wipes and rebuilds AIOS_MANUAL_UPDATE_DBNUM (default 7998) from scratch"]
    async fn live_startup_sweep_baselines_a_never_parsed_db() {
        use crate::data_interface::batch_scheduler::BatchScheduler;
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::manual_update::dbnum_has_any_pe_row;
        use crate::data_interface::task_registry::{TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let dbnum = std::env::var("AIOS_MANUAL_UPDATE_DBNUM")
            .map(|value| value.parse::<u32>().expect("dbnum must be u32"))
            .unwrap_or(7998);
        let mut manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");

        // 目标正本与 file_latest 都从文件本体取：「从未解析」的库没有任何登记行
        // 可读，这正是本用例要模拟的前提。
        let real_path = manager
            .watch_dirs()
            .into_iter()
            .flat_map(|dir| {
                WalkDir::new(dir)
                    .max_depth(INGEST_MAX_DEPTH)
                    .into_iter()
                    .filter_map(Result::ok)
            })
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.into_path())
            .filter(|path| is_candidate_db_file(path))
            .find(|path| try_parse_db_basic_info(path).is_some_and(|info| info.db_no == dbnum))
            .expect("watch dirs contain the target dbnum file");
        let db_type = try_parse_db_basic_info(&real_path)
            .expect("read target header")
            .db_type;
        let file_name = real_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("target file name")
            .to_string();
        let file_latest =
            db_file_header::latest_sesno(&real_path).expect("read file latest sesno") as i32;
        assert!(file_latest > 0, "fixture db must contain sessions");

        let fixture =
            std::env::temp_dir().join(format!("aios-never-parsed-{}", std::process::id()));
        fs::create_dir_all(&fixture).expect("create fixture directory");
        fs::copy(&real_path, fixture.join(&file_name)).expect("copy target db file");
        manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
        let mgr = Arc::new(manager);

        crate::data_interface::fast_delete::delete_dbnum_fast(dbnum)
            .await
            .expect("wipe dbnum to a never-parsed state");
        assert!(
            DbnumState::read(dbnum).await.expect("read state").is_none(),
            "夹具必须回到「从未登记」：无水位行、无统计行"
        );

        // 模拟生产缺省 startup_autorun=true：重扫排出来的行不挂起，worker 直接消费。
        BatchScheduler::global().arm_auto_work();

        // 第一拍：auto_initialize_new_dbnums=false 时从未解析的库重扫**不入队**，
        // 等前端手动初始化。覆盖摁成 false 而不是依赖 testbed 配置，测试才不随
        // 现场 DbOption 漂移——缺省 2026-09-10 已翻成 true，这一拍靠的就是这个覆盖。
        {
            let _default_off = crate::options::AutoInitializeNewDbnumsOverride::set(false);
            mgr.sweep_watch_dirs("live-startup-never-parsed-default")
                .await
                .expect("default startup sweep");
            assert!(
                !BatchScheduler::global()
                    .snapshot()
                    .iter()
                    .any(|row| row.dbnum == dbnum),
                "缺省不自动初始化新库：从未解析的 dbnum 必须留给前端手动初始化"
            );
        }

        // 第二拍：开关打开（serve --auto-initialize-new-dbnums 的形状）——重扫自动
        // 发现并走全量基线。
        let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
        mgr.sweep_watch_dirs("live-startup-never-parsed")
            .await
            .expect("startup sweep");
        let row = BatchScheduler::global()
            .snapshot()
            .into_iter()
            .find(|row| row.dbnum == dbnum)
            .expect("startup sweep must enqueue the never-parsed dbnum");
        assert_eq!(row.intent, "apply_window");
        assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
        assert_eq!(row.end_sesno, file_latest);
        assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

        let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
        assert!(ran >= 1, "从未解析的库必须被自动消费");
        let task = TaskRegistry::global()
            .get(&row.task_id)
            .expect("task exists");
        assert_eq!(
            task.state,
            TaskState::Succeeded,
            "task result: {:?}",
            task.result
        );
        let result_text = serde_json::to_string(&task.result).expect("serialize result");
        assert!(
            result_text.contains("首次按需初始化完成"),
            "必须走基线分支而不是增量窗口: {result_text}"
        );
        assert_eq!(
            DbnumState::applied_sesno(dbnum)
                .await
                .expect("read applied"),
            file_latest
        );
        assert!(dbnum_has_any_pe_row(dbnum).await.expect("probe backing"));

        // 还原登记路径：对正本补一次扫描裁决，PathMigrated 属良性搬家、自动迁移。
        // 不还原的话，登记行会指着即将删除的临时目录，下一轮全目录扫描判 Missing。
        let restore = mgr
            .scan_and_check_file(
                &project,
                &real_path,
                &file_name,
                &db_type,
                dbnum,
                file_latest,
            )
            .await;
        assert_eq!(restore.gate, ScanGate::Proceed, "正本回归不得阻断");
        assert_eq!(
            DbnumState::read(dbnum)
                .await
                .expect("read state")
                .expect("registered state")
                .file_path,
            real_path.display().to_string(),
            "登记路径必须还原到正本"
        );
        fs::remove_dir_all(&fixture).expect("remove fixture directory");
    }

    /// 启动重扫类 live 夹具眼里，一个库文件的现场事实。
    ///
    /// 四项全部从**文件本体**取。这几条用例要模拟的正是「这个库从未解析过」，
    /// 那种状态下库里没有任何登记行可读，改从水位表取就成了循环论证。
    struct WatchedDbFile {
        path: PathBuf,
        db_type: String,
        /// 去扩展名的文件名，[`AiosDBManager::scan_and_check_file`] 的入参口径。
        file_stem: String,
        file_latest_sesno: i32,
    }

    /// 在**当前**监控目录里按 dbnum 找出正本。必须赶在把 watcher 换成一次性
    /// 目录之前调用。
    fn locate_watched_db(manager: &AiosDBManager, project: &str, dbnum: u32) -> WatchedDbFile {
        let path = manager
            .watch_dirs()
            .into_iter()
            .flat_map(|dir| {
                WalkDir::new(dir)
                    .max_depth(INGEST_MAX_DEPTH)
                    .into_iter()
                    .filter_map(Result::ok)
            })
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.into_path())
            .filter(|path| is_candidate_db_file(path))
            .find(|path| try_parse_db_basic_info(path).is_some_and(|info| info.db_no == dbnum))
            .unwrap_or_else(|| panic!("监控目录里没有 dbnum={dbnum} 的库文件"));
        let db_type = try_parse_db_basic_info(&path)
            .expect("read target header")
            .db_type;
        let file_stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("target file name")
            .to_string();
        let file_latest_sesno = db_file_header::latest_sesno(&path)
            .unwrap_or_else(|error| panic!("读 dbnum={dbnum} 的最新会话号失败: {error}"))
            as i32;
        assert!(file_latest_sesno > 0, "夹具库 dbnum={dbnum} 必须含会话");
        WatchedDbFile {
            path,
            db_type,
            file_stem,
            file_latest_sesno,
        }
    }

    /// 环境变量里的库号；没给就用默认值，给了但不是数字要当场喊出来。
    fn env_dbnum(key: &str, fallback: u32) -> u32 {
        match std::env::var(key) {
            Ok(raw) => raw
                .trim()
                .parse::<u32>()
                .unwrap_or_else(|_| panic!("{key} 必须是 u32，收到 {raw:?}")),
            Err(_) => fallback,
        }
    }

    /// 只含指定库副本的一次性监控目录。
    ///
    /// 启动重扫类 live 用例一律用它，不能拿真实监控目录整面重扫：沙箱里躺着
    /// 二十多个范围内却从未解析的 DESI 和一批 CATA，它们会一起进清单，而多相位
    /// 屏障要靠生产 worker 的「相位切换后重扫」循环才走得完，
    /// [`crate::data_interface::batch_worker::drain_queue_until_empty`] 单独消化
    /// 不了（ADR-025；2026-08-17 首轮红跑实测）。
    fn isolated_watch_dir(tag: &str, files: &[&WatchedDbFile]) -> PathBuf {
        let fixture = std::env::temp_dir().join(format!("aios-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&fixture);
        fs::create_dir_all(&fixture).expect("create fixture directory");
        for file in files {
            let name = file.path.file_name().expect("fixture file name");
            fs::copy(&file.path, fixture.join(name)).expect("copy fixture db file");
        }
        fixture
    }

    /// 队列快照里这个 dbnum 那一行；没有就是这一轮没排它。
    fn queued_row(dbnum: u32) -> Option<crate::data_interface::batch_scheduler::QueueRow> {
        crate::data_interface::batch_scheduler::BatchScheduler::global()
            .snapshot()
            .into_iter()
            .find(|row| row.dbnum == dbnum)
    }

    /// 把登记路径从一次性目录搬回正本：对正本补一次扫描裁决，`PathMigrated` 属
    /// 良性搬家、自动迁移。不还原的话，登记行会指着即将删除的临时目录，下一轮
    /// 全目录扫描就把它判成文件缺失。
    async fn restore_registered_path(
        mgr: &AiosDBManager,
        project: &str,
        dbnum: u32,
        file: &WatchedDbFile,
    ) {
        use crate::data_interface::dbnum_state::DbnumState;

        let restore = mgr
            .scan_and_check_file(
                project,
                &file.path,
                &file.file_stem,
                &file.db_type,
                dbnum,
                file.file_latest_sesno,
            )
            .await;
        assert_eq!(
            restore.gate,
            ScanGate::Proceed,
            "dbnum={dbnum} 正本回归不得阻断"
        );
        assert_eq!(
            DbnumState::read(dbnum)
                .await
                .expect("read state")
                .expect("registered state")
                .file_path,
            file.path.display().to_string(),
            "dbnum={dbnum} 登记路径必须还原到正本"
        );
    }

    /// 存量库与新库在**同一轮启动重扫**里各走各的路由。
    ///
    /// 场景就是现场那句「8000 早就解析过了，现在监控目录里多出来一个库」：存量
    /// 库水位追平文件且 pe 有数据支撑，新库一行登记都没有。要的结果是——存量库
    /// 一行都不排（`discover_batch` 的水位早退），新库走「发现从未解析过的文件」
    /// → worker `needs_initial_load` → `initialize_dbnum_baseline`，而不是拿
    /// `applied + 1` 去接一个根本不存在的增量窗口。本用例显式开启
    /// `auto_initialize_new_dbnums`（关掉时新库整轮不入队，那一半归
    /// [`live_startup_sweep_baselines_a_never_parsed_db`] 的第一拍钉）。
    ///
    /// 与 [`live_startup_sweep_baselines_a_never_parsed_db`] 的分界：那条的目录里
    /// 只有一个孤零零的新库，钉的是单库路由；这条钉的是**两条路由在同一份清单里
    /// 不串味**——首次导入不许顺手把存量库重解析一遍，增量窗口也不许接管新库。
    ///
    /// 库号可配：`AIOS_STARTUP_APPLIED_DBNUM`（默认 8000，存量）与
    /// `AIOS_STARTUP_NEW_DBNUM`（默认 7998，81 KB / 12 会话，秒级）。按现场口径
    /// 复现时把后者设成 7999（56 MB / 120 会话，基线以分钟计）。
    #[tokio::test]
    #[ignore = "manual live: wipes and rebuilds AIOS_STARTUP_NEW_DBNUM (default 7998)"]
    async fn live_startup_sweep_routes_a_new_db_to_baseline_beside_an_applied_one() {
        use crate::data_interface::batch_scheduler::BatchScheduler;
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::manual_update::dbnum_has_any_pe_row;
        use crate::data_interface::task_registry::{TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let applied_dbnum = env_dbnum("AIOS_STARTUP_APPLIED_DBNUM", 8000);
        let new_dbnum = env_dbnum("AIOS_STARTUP_NEW_DBNUM", 7998);
        assert_ne!(applied_dbnum, new_dbnum, "存量库与新库必须是两个不同的库");

        let mut manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let applied_file = locate_watched_db(&manager, &project, applied_dbnum);
        let new_file = locate_watched_db(&manager, &project, new_dbnum);

        // 存量库的基线要赶在换 watcher 之前建：`initialize_project_dbnum_baseline`
        // 扫的是项目目录与监控目录的交集，watcher 指到临时目录之后它一个候选都
        // 找不到。
        if DbnumState::applied_sesno(applied_dbnum)
            .await
            .expect("read applied")
            == 0
        {
            manager
                .initialize_project_dbnum_baseline(&project, applied_dbnum)
                .await
                .expect("establish the applied-side baseline");
        }
        let applied_before = DbnumState::applied_sesno(applied_dbnum)
            .await
            .expect("read applied");
        // 夹具前提写成断言而不是注释：存量库这一侧要的是「水位追平且有数据支撑」，
        // 那才是 `discover_batch` 早退的那一格。差一个会话就是普通增量、pe 零行
        // 就是幽灵水位，两种都会入队，本用例「一行都不排」也就无从断言。
        assert_eq!(
            applied_before, applied_file.file_latest_sesno,
            "夹具前提：dbnum={applied_dbnum} 要先追平文件（先跑一轮增量再来）"
        );
        assert!(
            dbnum_has_any_pe_row(applied_dbnum)
                .await
                .expect("probe applied backing"),
            "夹具前提：dbnum={applied_dbnum} 必须有数据支撑，否则它自己就是幽灵水位"
        );

        crate::data_interface::fast_delete::delete_dbnum_fast(new_dbnum)
            .await
            .expect("wipe the new dbnum to a never-parsed state");
        assert!(
            DbnumState::read(new_dbnum)
                .await
                .expect("read state")
                .is_none(),
            "夹具必须回到「从未登记」：无水位行、无统计行"
        );

        let fixture = isolated_watch_dir("startup-new-beside-applied", &[&applied_file, &new_file]);
        manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
        let mgr = Arc::new(manager);

        // 新库自动走基线是本用例的前提：显式开启 auto_initialize_new_dbnums。
        let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
        // 模拟生产缺省 startup_autorun=true：重扫排出来的行不挂起。
        BatchScheduler::global().arm_auto_work();
        mgr.sweep_watch_dirs("live-startup-new-beside-applied")
            .await
            .expect("startup sweep");

        assert!(
            queued_row(applied_dbnum).is_none(),
            "水位已追平的存量库不得入队：那是 discover_batch 的早退分支"
        );
        let row = queued_row(new_dbnum).expect("startup sweep must enqueue the never-parsed dbnum");
        assert_eq!(row.intent, "apply_window");
        assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
        assert_eq!(row.end_sesno, new_file.file_latest_sesno);
        assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

        let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
        assert!(ran >= 1, "新库必须被自动消费");
        let task = TaskRegistry::global()
            .get(&row.task_id)
            .expect("task exists");
        assert_eq!(
            task.state,
            TaskState::Succeeded,
            "task result: {:?}",
            task.result
        );
        let result_text = serde_json::to_string(&task.result).expect("serialize result");
        assert!(
            result_text.contains("首次按需初始化完成"),
            "必须走基线分支而不是增量窗口: {result_text}"
        );
        assert_eq!(
            DbnumState::applied_sesno(new_dbnum)
                .await
                .expect("read applied"),
            new_file.file_latest_sesno
        );
        assert!(
            dbnum_has_any_pe_row(new_dbnum)
                .await
                .expect("probe backing")
        );
        // 存量库全程一条批次都没跑，水位自然一格都不该走。
        assert_eq!(
            DbnumState::applied_sesno(applied_dbnum)
                .await
                .expect("read applied"),
            applied_before,
            "存量库的水位不许被新库那一轮带着走"
        );

        restore_registered_path(&mgr, &project, new_dbnum, &new_file).await;
        restore_registered_path(&mgr, &project, applied_dbnum, &applied_file).await;
        fs::remove_dir_all(&fixture).expect("remove fixture directory");
    }

    /// MDB 才是增量范围的定义：库文件一直躺在监控目录里，声明与否决定它跑不跑。
    ///
    /// 两拍：
    /// 1. 从登记的 **MDB 声明**里摘掉这个库 → 重扫一行都不排，而且**连观察值都
    ///    不写**（范围门排在 `record_observation` 之前，那条断言正是它的证据）。
    /// 2. 装回原声明、按 SYST 刷新的口径重做成员绑定 →
    ///    [`AiosDBManager::resweep_for_scope_change`]（SYST 落库后那条 `scope-refresh`
    ///    重扫）把它发现出来，照样走首次导入基线（全程显式开着
    ///    `auto_initialize_new_dbnums`——关掉时刚进范围的新库同样等前端手动初始化，
    ///    本用例钉的是范围门，不是初始化准入门）。
    ///
    /// 第二拍复刻的是生产里「有人往 MDB 里加一个库」的形状（ADR-085 D2）：那些**刚刚进入范围**
    /// 的设计库自己没有任何文件变更事件，不重扫就得等下次重启才会被发现。
    ///
    /// 夹具只动进程内的声明缓存与登记表：09-09 起配置 MDB 的范围不看库侧 `MDB` 表，改库侧 CURD
    /// 驱动不了它（此前的写法就是那么做的，从那天起这条用例测的已经不是生产路径）。SYS 文件本身
    /// 不动，所以第二拍不走 `reload_declaration_and_rebind`（它会从盘上读回同一份），而是直接装回
    /// 原声明再 `rebind`——两者对范围的效果相同。用完无论红绿都装回原样。库号与上一条用例同源。
    #[tokio::test]
    #[ignore = "manual live: needs SurrealDB + the configured MDB's SYS files; rebuilds AIOS_STARTUP_NEW_DBNUM (default 7998)"]
    async fn live_scope_refresh_baselines_a_db_the_mdb_just_declared() {
        use crate::data_interface::batch_scheduler::BatchScheduler;
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::manual_update::dbnum_has_any_pe_row;
        use crate::data_interface::mdb_closure;
        use crate::data_interface::mdb_membership::{self, RebindReason};
        use crate::data_interface::task_registry::{TaskRegistry, TaskState};

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let project = crate::test_support::manual_update_project().await;
        let applied_dbnum = env_dbnum("AIOS_STARTUP_APPLIED_DBNUM", 8000);
        let new_dbnum = env_dbnum("AIOS_STARTUP_NEW_DBNUM", 7998);
        assert_ne!(applied_dbnum, new_dbnum, "存量库与新库必须是两个不同的库");

        let mut manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let project_name = manager.db_option.project_name.clone();
        let mdb_name = manager.db_option.mdb_name.clone();
        // 与启动时 `init_mdb` 同一条路：从 SYS 读声明、绑定、登记。之后两拍都拿这份原声明做底。
        mdb_membership::rebind(
            &manager.db_option,
            &project_name,
            &mdb_name,
            RebindReason::Startup,
        )
        .expect("bind the configured MDB from its SYS file");
        let original = mdb_closure::cached_declaration(&project_name, &mdb_name)
            .expect("the declaration is cached once bound");
        let applied_file = locate_watched_db(&manager, &project, applied_dbnum);
        let new_file = locate_watched_db(&manager, &project, new_dbnum);

        crate::data_interface::fast_delete::delete_dbnum_fast(new_dbnum)
            .await
            .expect("wipe the new dbnum to a never-parsed state");

        let fixture = isolated_watch_dir("scope-refresh-new-db", &[&applied_file, &new_file]);
        manager.watcher = Arc::new(DbFileRegistry::new(vec![fixture.clone()]));
        let mgr = Arc::new(manager);
        // 本用例钉的是 MDB 范围门；初始化准入门显式敞开，别让两道门叠在一起。
        let _auto_init = crate::options::AutoInitializeNewDbnumsOverride::set(true);
        BatchScheduler::global().arm_auto_work();

        // 摘除态是一个必须还原的现场：主体的断言包在隔离壳里，无论红绿都先把
        // 声明与登记表装回原样，再把失败原样抛出去。
        let outcome = crate::data_interface::batch_worker::isolate_panic(async {
            let mut undeclared = (*original).clone();
            let before = undeclared.databases.len();
            undeclared
                .databases
                .retain(|database| database.dbnum != new_dbnum);
            assert_eq!(
                before - undeclared.databases.len(),
                1,
                "夹具前提：dbnum={new_dbnum} 本来就该在 MDB {mdb_name} 的声明里，且只有一项"
            );
            mdb_closure::install_declaration(undeclared);
            mdb_membership::rebind(
                &mgr.db_option,
                &project_name,
                &mdb_name,
                RebindReason::SystRefresh,
            )
            .expect("rebind without the target dbnum");

            mgr.sweep_watch_dirs("live-scope-refresh-undeclared")
                .await
                .expect("sweep while undeclared");
            assert!(
                queued_row(new_dbnum).is_none(),
                "MDB 没声明它，重扫不得入队"
            );
            assert!(
                DbnumState::read(new_dbnum)
                    .await
                    .expect("read state")
                    .is_none(),
                "范围外的库连观察值都不许写：范围门排在 record_observation 之前"
            );

            // 第二拍：MDB 声明它（SYST 落库后的刷新口径：换声明 → 重做绑定 → scope-refresh 重扫）。
            mdb_closure::install_declaration((*original).clone());
            let rebound = mdb_membership::rebind(
                &mgr.db_option,
                &project_name,
                &mdb_name,
                RebindReason::SystRefresh,
            )
            .expect("rebind with the target dbnum");
            assert!(
                rebound
                    .element_databases()
                    .any(|database| database.dbnum == new_dbnum),
                "装回的声明必须重新含有 dbnum={new_dbnum}"
            );

            mgr.resweep_for_scope_change()
                .await
                .expect("scope-refresh sweep");
            let row = queued_row(new_dbnum).expect("MDB 声明之后必须被 scope-refresh 发现");
            assert_eq!(row.intent, "apply_window");
            assert_eq!(row.start_sesno, 1, "水位 0 的首次导入窗口从 1 起");
            assert_eq!(row.end_sesno, new_file.file_latest_sesno);
            assert_eq!(row.state, "queued", "上弦后重扫行不得挂起");

            let ran = crate::data_interface::batch_worker::drain_queue_until_empty(&mgr).await;
            assert!(ran >= 1, "刚进范围的库必须被自动消费");
            let task = TaskRegistry::global()
                .get(&row.task_id)
                .expect("task exists");
            assert_eq!(
                task.state,
                TaskState::Succeeded,
                "task result: {:?}",
                task.result
            );
            let result_text = serde_json::to_string(&task.result).expect("serialize result");
            assert!(
                result_text.contains("首次按需初始化完成"),
                "刚进范围的库同样走基线，不是增量窗口: {result_text}"
            );
            assert_eq!(
                DbnumState::applied_sesno(new_dbnum)
                    .await
                    .expect("read applied"),
                new_file.file_latest_sesno
            );
            assert!(
                dbnum_has_any_pe_row(new_dbnum)
                    .await
                    .expect("probe backing")
            );

            restore_registered_path(&mgr, &project, new_dbnum, &new_file).await;
            restore_registered_path(&mgr, &project, applied_dbnum, &applied_file).await;
        })
        .await;

        mdb_closure::install_declaration((*original).clone());
        if let Err(error) = mdb_membership::rebind(
            &mgr.db_option,
            &project_name,
            &mdb_name,
            RebindReason::SystRefresh,
        ) {
            eprintln!("还原 MDB {mdb_name} 的成员绑定失败（进程内状态，重启即恢复）: {error:#}");
        }
        let _ = fs::remove_dir_all(&fixture);
        if let Err(reason) = outcome {
            panic!("{reason}");
        }
    }

    /// 黑名单那一道门。直接调被生产路径用的那个函数——这里过去是一份手抄的副本，
    /// 抄件永远绿着，改坏真函数也发现不了。
    #[test]
    fn test_should_exclude_file() {
        // 测试应该被排除的文件扩展名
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

        // 测试应该被排除的系统文件
        assert!(should_exclude_file(Path::new("thumbs.db")));
        assert!(should_exclude_file(Path::new("desktop.ini")));
        assert!(should_exclude_file(Path::new(".ds_store")));
        assert!(should_exclude_file(Path::new("~$document.docx")));

        // 测试隐藏文件
        assert!(should_exclude_file(Path::new(".hidden")));
        assert!(should_exclude_file(Path::new(".gitignore")));

        // 测试不应该被排除的文件
        assert!(!should_exclude_file(Path::new("data.db")));
        assert!(!should_exclude_file(Path::new("config.txt")));
        assert!(!should_exclude_file(Path::new("ams7334_0001")));
        assert!(!should_exclude_file(Path::new("zdj7015_0001")));
        assert!(!should_exclude_file(Path::new("document.pdf")));

        // 测试大小写不敏感
        assert!(should_exclude_file(Path::new("TEST.COM")));
        assert!(should_exclude_file(Path::new("Program.EXE")));
        assert!(should_exclude_file(Path::new("THUMBS.DB")));

        // 黑名单**挡不住**人手副本与带日期后缀的备份——它们没有扩展名、或者
        // 扩展名压根不在清单里。这就是白名单必须存在、且三条自动路径都得过它的
        // 全部理由（见 `is_candidate_db_file`）。
        assert!(!should_exclude_file(Path::new("ams1112_0001 copy")));
        assert!(!should_exclude_file(Path::new(
            "ams7997_0001.codex-before-d03-delete-20260727"
        )));
    }

    /// 候选库文件 = 黑名单 ∩ 白名单。这是三条自动路径与手动扫描共用的那道门，
    /// 也是「一个人手副本冻住整个库」这条事故链的唯一出口。
    ///
    /// 反例里那几个副本形态全部来自 `D:/AVEVA/Projects/E3D3.1` 下真实躺着的文件：
    /// 它们没有扩展名、头部与正本一字不差，黑名单一个都挡不住，所以这条测试
    /// 必须由白名单来兜。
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
            // 之外的整套项目库。
            "amssys",
            "amscom",
            "amsmis",
            "jeuglb",
            "TESsys",
            "TESglb",
        ] {
            assert!(
                is_candidate_db_file(Path::new(name)),
                "{name} 应当算候选库文件"
            );
        }

        for name in [
            // 人手复制的副本——黑名单挡不住，只有白名单能拦。
            "ams1112_0001 copy",
            "ams1112_0001 copy 3",
            "ams1112_0001_old",
            "TES1001_0001 - 副本",
            "ams7997_0001.codex-before-d03-delete-20260727",
            "amscom.codex-before-d03-relaunch-20260727",
            // 黑名单本来就该挡住的。
            "debug.log",
            "thumbs.db",
            ".gitignore",
            "ams000.7z",
            // 压根不是库文件。
            "DBOutput.txt",
            "_0001",
            "ab12_0001",
        ] {
            assert!(
                !is_candidate_db_file(Path::new(name)),
                "{name} 不该算候选库文件"
            );
        }
    }

    /// 两个实际扫描器必须过同一道候选门，且都在读文件头之前过。事件路径只做
    /// 廉价候选过滤，然后委托共享完整扫描，不再自行读取文件头。
    ///
    /// 漏掉任何一处的代价不是「多解析几个杂项文件」：`duplicate_dbnums_across_watch_dirs`
    /// 漏掉，一个 `ams1112_0001 copy` 就让 dbnum 1112 拿到两个候选、被判同号重复而
    /// **整库停更**；而手动预览（它过了白名单）看到的是唯一候选、报告一切正常。
    ///
    /// 这三道门嵌在依赖实库的大函数里，没法用纯函数钉住，所以直接钉源码。
    /// marker 用 `concat!` 拼接，避免本测试自己的字符串字面量先于真函数被命中。
    #[test]
    fn every_scanner_gates_on_the_shared_candidate_predicate() {
        let src = include_str!("increment_manager.rs");
        for (name, marker) in [
            // sweep_dirs 的枚举+读头挪进了 `collect_dir_sweep_facts`（blocking 池），
            // 门→头的次序钉在那里。
            (
                "collect_dir_sweep_facts",
                concat!("async fn ", "collect_dir_sweep_facts("),
            ),
            (
                "sweep_changed_files",
                concat!("async fn ", "sweep_changed_files("),
            ),
            (
                "duplicate_dbnums_across_watch_dirs",
                concat!("fn ", "duplicate_dbnums_across_watch_dirs("),
            ),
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

        let watch = src
            .split_once(concat!("pub async fn ", "async_watch("))
            .expect("async_watch 未找到")
            .1;
        assert!(watch.contains("is_candidate_db_file("));
        assert!(watch.contains("self.sweep_watch_dirs(\"watch\").await"));
        assert!(
            !watch.contains("scan_db_headers(&filtered_paths)"),
            "watcher 事件不得重新长出一条局部清单消费路径"
        );
    }

    /// 子集观察轮的默认值必须比全集对账轮密，两者调反不会有任何东西报错。
    ///
    /// 它们是两种东西：poll 是响应路径（决定发现延迟，只为变了的那几个 path 发
    /// 事件），对账是兜底路径（每轮为**每一个**候选库重读文件头、重查水位）。
    /// 把对账调得比 poll 还密，等于让最贵的那一轮变成主路径，而 poll 那一层再快
    /// 也没人受益——编译器和现有用例对此全都沉默，只能在这里钉一句。
    ///
    /// 它只管默认值：运行期的 `AIOS_WATCH_POLL_SECS=600` +
    /// `AIOS_WATCH_RECONCILE_SECS=300` 照样合法，这条断言证明不了任何现场安全性。
    #[test]
    fn the_default_subset_poll_stays_denser_than_the_default_full_reconcile() {
        assert!(
            DEFAULT_WATCH_POLL_SECS < DEFAULT_WATCH_RECONCILE_SECS,
            "子集轮询 {DEFAULT_WATCH_POLL_SECS}s 不得慢于全集对账 \
             {DEFAULT_WATCH_RECONCILE_SECS}s"
        );
    }

    /// ADR-085 D3：重挂轮补上目录后，**先**重做成员绑定、**再**补扫。反过来的话，补扫这一轮与
    /// 之后的房间参照、生成来源清单看到的仍是启动时那份「这个库缺件」的绑定，直到下一次重启。
    /// 取范围不再顺带重绑（D1）之后，这里是共享盘晚上线时唯一能把缺件补回来的地方。
    #[test]
    fn a_remount_rebinds_members_before_the_catch_up_sweep() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("async fn ", "remount_watch_dirs("))
            .expect("remount_watch_dirs 还在")
            .1;
        let rebind = body
            .find(concat!("RebindReason::", "Remount"))
            .expect("补上目录后必须重做成员绑定（ADR-085 D3）");
        let sweep = body
            .find(concat!("\"share", "-remount\""))
            .expect("补扫还在");
        assert!(rebind < sweep, "先重做绑定、再补扫");
    }

    /// 健康闸必须在重解析之前（ADR-085 D3 追记）：`plan_watch_dirs` 每被调一次就把全部
    /// 搜索根真扫一遍（远程 IO），闸的意义就是全健康时整轮跳过。闸若排在解析后面、
    /// 或没有早退出口，远程现场就是「每 `AIOS_WATCH_REMOUNT_SECS` 秒押着事件循环扫一遍根」。
    #[test]
    fn a_remount_tick_gates_the_replan_behind_plan_health() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("async fn ", "remount_watch_dirs("))
            .expect("remount_watch_dirs 还在")
            .1;
        let health = body.find("refresh_health").expect("健康复查还在");
        let gate = body.find("has_watch_gaps").expect("健康闸还在");
        // 钉调用形态而不是裸名——函数顶部的 use 导入行也带 `plan_watch_dirs`。
        let replan = body
            .find("plan_watch_dirs(&db_option)")
            .expect("重解析还在");
        assert!(
            health < gate && gate < replan,
            "必须先做免费的健康复查、再过健康闸，有缺口才重解析搜索根"
        );
        assert!(
            body[gate..replan].contains("return"),
            "健康闸要有早退出口：全健康的一拍在重解析之前就该返回"
        );
    }

    /// 闭包缓存不只重挂轮在刷：启动时主项目没定位到、后来被别的路径解析好时，缓存已经
    /// 没有缺口，监控清单却还是启动那份（2026-11-19 现场：同名项目两份，删掉一份后要重启
    /// 后端才能入队）。健康闸早退之前必须拿缓存里的目录对一遍清单，有缺的才放去重解析。
    #[test]
    fn a_healthy_plan_still_lets_unlisted_dirs_through_the_gate() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("async fn ", "remount_watch_dirs("))
            .expect("remount_watch_dirs 还在")
            .1;
        let gate = body.find("has_watch_gaps").expect("健康闸还在");
        let compare = body
            .find(concat!("dirs_not_in_", "watch_list("))
            .expect("早退前要拿闭包的目录对一遍监控清单");
        let replan = body
            .find("plan_watch_dirs(&db_option)")
            .expect("重解析还在");
        assert!(
            gate < compare && compare < replan,
            "对清单要在健康闸里、重解析之前"
        );
        assert!(
            body[compare..replan].contains("return"),
            "清单已经覆盖闭包时照旧早退，不重扫搜索根"
        );
    }

    /// 闸的核心语义：一串 burst 合成一轮，但**闸内到达的变化一次都不能被吞掉**。
    ///
    /// 限频最容易写成「刚扫完 N 秒内直接 continue」，那就把「上一轮重扫之后才发生
    /// 的新保存」也一起丢了，只能等下一拍周期对账（默认 300s）才被捡回来。所以脏
    /// 位只准被真正跑出去的那一轮清掉，不准被限频清掉。
    #[test]
    fn a_watch_burst_collapses_into_one_sweep_without_losing_the_last_change() {
        let gap = std::time::Duration::from_secs(5);
        let t0 = Instant::now();
        let mut gate = WatchSweepGate::default();

        // 首事件立刻开闸。
        gate.mark_dirty();
        assert!(gate.take_due(t0, gap));

        // 刚扫完 1 秒又来变化：这一轮不许跑，但脏位必须留着。
        gate.mark_dirty();
        assert!(!gate.take_due(t0 + std::time::Duration::from_secs(1), gap));
        // burst 里再来几条，仍然只欠一轮。
        gate.mark_dirty();
        gate.mark_dirty();
        assert!(!gate.take_due(t0 + std::time::Duration::from_secs(4), gap));

        // 闸一开，补上恰好一轮，不多不少。
        assert!(gate.take_due(t0 + gap, gap));
        assert!(!gate.take_due(t0 + gap, gap));
    }

    /// 欠着一轮时必须能算出「还要等多久」。
    ///
    /// 少了这一步，最后那次变化会一直挂在脏位上，直到下一条文件事件或下一拍对账
    /// 才被顺带扫走——限频就把发现延迟变成了无界的。
    #[test]
    fn a_pending_watch_sweep_always_reports_when_it_becomes_due() {
        let gap = std::time::Duration::from_secs(5);
        let t0 = Instant::now();
        let mut gate = WatchSweepGate::default();

        assert_eq!(gate.wait_until_due(t0, gap), None, "不欠账就不该排唤醒");

        gate.mark_dirty();
        assert_eq!(
            gate.wait_until_due(t0, gap),
            Some(std::time::Duration::ZERO),
            "首事件不必等"
        );
        assert!(gate.take_due(t0, gap));

        gate.mark_dirty();
        assert_eq!(
            gate.wait_until_due(t0 + std::time::Duration::from_secs(2), gap),
            Some(std::time::Duration::from_secs(3))
        );
        assert_eq!(
            gate.wait_until_due(t0 + std::time::Duration::from_secs(9), gap),
            Some(std::time::Duration::ZERO),
            "已经过期的欠账要立刻可跑"
        );
    }

    /// PollWatcher 的回调里一次等待都不许有。
    ///
    /// notify 8.0.0 的 poll 线程是**同时持着 `watches` 与 `data_builder` 两把互斥锁**
    /// 同步调用回调的（整轮 rescan 都在锁内），而重挂分支走的
    /// `MountState::mount` → `PollWatcher::watch()` 要的正是这两把锁。回调里只要有
    /// 一次等待（历史写法是往容量 1 的 futures channel 上阻塞发送），就凑齐了
    /// 「poll 线程等消费者、消费者等锁、锁在 poll 线程手里」的死锁三角，看门狗静默
    /// 死亡且不会自愈。这条只能钉源码：复现它要真的把共享盘挂掉。
    #[test]
    fn the_poll_watcher_callback_never_waits_on_the_event_loop() {
        let src = include_str!("increment_manager.rs");
        let callback = src
            .split_once(concat!("pub async fn ", "async_watch("))
            .expect("async_watch 未找到")
            .1
            .split_once(concat!("PollWatcher::", "new("))
            .expect("async_watch 必须自己建 PollWatcher")
            .1
            .split_once("Config::default()")
            .expect("PollWatcher::new 之后应当是 Config")
            .0;
        assert!(
            !callback.contains(concat!("block_", "on(")),
            "PollWatcher 回调不得阻塞：它在 notify 的锁内同步执行，等待会与重挂分支的 \
             PollWatcher::watch() 形成死锁"
        );
        assert!(
            callback.contains(concat!("try_", "send(())")),
            "回调只能非阻塞置位；容量满就丢那一位脏，变化本身由脏位与水位兜底"
        );
    }

    /// poll 线程的死活必须被主动探，不能靠「信号流关闭」推断。
    ///
    /// 发送端活在回调里、回调活在 `watcher` 的 `data_builder` 里，只要 `watcher`
    /// 对象还在栈上，poll 线程死透了发送端也不会被丢弃——那个 `None` 分支于是永远
    /// 等不到，看门狗的事件路径死了没有任何人会知道。而 notify 8.0.0 连
    /// `thread::spawn` 的返回值都 `let _ =` 丢掉，起不来与 panic 掉一样没有声音。
    ///
    /// `PollWatcher::poll()` 往控制 channel 发一次，Receiver 正是被那条线程拿着的，
    /// 线程没了 send 就失败——这是从外面唯一能拿到的真实证据。
    #[test]
    fn the_poll_thread_death_is_probed_not_inferred() {
        let src = include_str!("increment_manager.rs");
        let watch = src
            .split_once(concat!("pub async fn ", "async_watch("))
            .expect("async_watch 未找到")
            .1;
        assert!(
            watch.contains(concat!("watcher.", "poll()")),
            "对账那一拍必须主动探一次 PollWatcher 的轮询线程还在不在"
        );
    }

    #[test]
    fn watch_scope_excludes_unwatched_design_before_extract_duplicate_blocking() {
        let src = include_str!("increment_manager.rs");
        let sweep = src
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs exists")
            .1;
        let scope_gate = sweep
            .find("let in_scope = self.in_scope")
            .expect("scope gate exists");
        let extract_duplicate_gate = sweep
            .find("if extract_dupes.contains")
            .expect("extract duplicate gate exists");
        assert!(
            scope_gate < extract_duplicate_gate,
            "watch-scope 外的 DESI 抽取副本不得阻断被监听的 8000"
        );
    }

    /// 同号多文件的 blocker 记在**它自己**那个阶段上。
    ///
    /// 这里过去把 `blocked_dupes` 一律记成 `DataPhase::Design`：一个 CATA 或 DICT
    /// 的同号冲突会把 design 阶段拽成 blocked，而 design 侧可能一个问题都没有——
    /// 阶段就绪判定从此说谎，排查的人照着 design 找一整晚。db_type 在循环里本来
    /// 就有，判据与同一段里 `manifest_totals` 那行完全一致。
    #[test]
    fn a_duplicate_dbnum_blocker_is_recorded_on_its_own_phase() {
        let src = include_str!("increment_manager.rs");
        let sweep = src
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs exists")
            .1;
        let blockers = sweep
            .split_once("if !blocked_dupes.is_empty()")
            .expect("同号多文件的 blocker 出口")
            .1;
        let extend = blockers
            .split_once("params.retain(")
            .expect("blocker 出口之后就是 params 过滤")
            .0;
        assert!(
            !extend.contains("DataPhase::Design"),
            "不许把所有同号冲突硬编码成 Design：{extend}"
        );
        let mut insertions = 0usize;
        for (at, _) in sweep.match_indices("blocked_dupes.insert(") {
            insertions += 1;
            let tail = &sweep[at..sweep.len().min(at + 240)];
            assert!(
                tail.contains("DataPhase::of_db_type("),
                "每一处入账都要带上这条冲突自己的阶段: {tail}"
            );
        }
        assert!(insertions >= 3, "三个阻断分支都得记到 blocked_dupes 里");
    }

    /// 身份冲突的宽严策略必须同时覆盖 watcher 和人工执行；只改一条路径会让预览、
    /// 人工回执与启动 `/health` 对同一份文件给出相反结论。
    #[test]
    fn file_identity_conflict_policy_is_shared_by_watcher_and_manual_paths() {
        let watcher = include_str!("increment_manager.rs");
        let manual = include_str!("manual_update.rs");
        assert!(
            watcher.contains("crate::options::block_file_identity_conflicts()"),
            "watcher 必须读取统一配置"
        );
        assert!(
            watcher.contains("仅记录并跳过，不阻断其余库初始化"),
            "watcher 默认路径必须留可见记录"
        );
        assert!(
            manual.contains("crate::options::block_file_identity_conflicts()"),
            "人工执行必须读取统一配置"
        );
        assert!(
            manual.contains("当前配置为仅记录并跳过，不阻断其余库初始化"),
            "人工回执必须带出默认处置"
        );
        // 宽严档不只是「阻不阻断」，还包括阶段总数的账：仅记录跳过的库不会有批次，
        // 计进 total 就是给 /health 留一格永远走不完的进度。两条路径各有各的摘法，
        // 但都必须摘。
        assert!(
            watcher.contains("manifest_totals.retain"),
            "watcher 路径必须把仅记录跳过的库从阶段总数里摘掉"
        );
        assert!(
            manual.contains("manifest_lenient_excluded.insert(dbnum)")
                && manual.contains("!manifest_lenient_excluded.contains(dbnum)"),
            "人工路径必须把仅记录跳过的库从阶段总数里摘掉（与 watcher 的 retain 对齐）"
        );
    }

    /// 阻断裁决只能有一个权威，自动路径不许自己再列一份异常清单。
    ///
    /// 这里过去是 `match` 只列 `Rollback` / `PathMigrated`，其余走 `_ => true` 放行，
    /// 于是 `TypeChanged` 在自动路径上被静默放过，而手动预览把它标成阻断。
    #[test]
    fn the_auto_path_blocks_by_the_shared_anomaly_verdict() {
        let src = include_str!("increment_manager.rs");
        let body = src
            .split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on("))
            .expect("scan_and_check_file 未找到")
            .1;
        // 用「下一个函数定义」而不是缩进花括号来收边：这个文件是 CRLF 的，
        // 按 "\n    }\n" 找永远找不到。
        let body = body
            .split_once(concat!("pub async fn ", "init_watcher("))
            .expect("scan_and_check_file 之后应当是 init_watcher")
            .0;

        assert!(
            body.contains("classify_scan_on(") && body.contains("record_observation_on("),
            "分类与落库都必须走共用裁决，自动路径不得自己拼 check_file_against_state"
        );
        assert!(
            !body.contains("_ => true"),
            "不许有放行式兜底：新增一种异常时必须显式决定它阻不阻断"
        );

        let classify_at = body.find("classify_scan_on(").expect("已在上面断言过存在");
        let record_at = body
            .find("record_observation_on(")
            .expect("已在上面断言过存在");
        assert!(
            classify_at < record_at,
            "必须先裁决再落库：落库会按 dbnum 覆盖 db_type/file_path，\
             而它们正是 check_file_against_state 的判据"
        );
    }

    /// 读不出最新会话号的文件必须跳过本轮，不得吞成 sesno=0（2026-08-13 审计 P1）。
    ///
    /// 0 会对 applied > 0 的库伪造「文件回退」：把假观察值（file_latest_sesno=0）
    /// 写进登记行，控制台还播报一次实际不会发生的整库重建（reinit 形状 1..=0
    /// 过不了入队的 covers 守卫）。可见性各归各的通道：手动路径 warn 进回执、
    /// sweep 记阶段 blocker（2026-08-17 审核 P1，钉在 `sweep_skip_blocker_pins`），
    /// 两边都不许吞成 0。嵌在依赖实库的大函数里，钉源码（marker 用 `concat!`
    /// 拼接，避免本测试自己的字面量先被命中）。
    #[test]
    fn a_failed_sesno_read_is_skipped_not_zeroed_on_the_sweep_path() {
        let src = include_str!("increment_manager.rs");
        let body = src
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs 未找到")
            .1
            .split_once(concat!("fn ", "reinit_batch("))
            .expect("sweep_dirs 之后是 reinit_batch")
            .0;
        let read_at = body
            .find("let file_latest_sesno = match prefetched_or_live_sesno(")
            .expect("sweep_dirs 必须读文件最新会话号");
        let rest = &body[read_at..];
        // 窗口取到这条 match 语句收口为止。此前按字节数切（1200）：Err 分支先加了 blocker 登记、又加了必备数据
        // 报账（ADR-110），`continue` 被挤到窗口外面——钉的是「这条语句里读失败就跳过」，不是它有多长。
        let window = rest
            .split_once("\n                };")
            .expect("读最新会话号的 match 语句以 16 格缩进的 `};` 收口")
            .0;
        assert!(
            !window.contains("unwrap_or_default"),
            "读失败不得吞成 0（伪造回退 + 假观察值）: {window}"
        );
        assert!(
            window.contains("continue"),
            "读失败必须跳过本轮该文件: {window}"
        );
    }

    /// 回退播报不许声称一次可能不会发生的入队（2026-08-13 审计 P1 附带项）。
    ///
    /// reinit 形状（1..=file_latest）仍要过 `batch_queue::enqueue` 的 covers 守卫
    /// 与合并判定，实际落点由入队日志（`enqueue_discovered` 的 outcome 行）报告。
    /// 这句话曾写死「已按整库重建入队」，在空文件（file_latest=0）等边界下与
    /// 事实不符——日志说了一件没有发生的事。
    #[test]
    fn the_rollback_line_reports_disposition_not_a_presumed_enqueue() {
        let src = include_str!("increment_manager.rs");
        let body = src
            .split_once(concat!("pub(crate) async fn ", "scan_and_check_file_on("))
            .expect("scan_and_check_file 未找到")
            .1
            .split_once(concat!("pub async fn ", "init_watcher("))
            .expect("scan_and_check_file 之后应当是 init_watcher")
            .0;
        assert!(
            !body.contains(concat!("已按整库重建", "入队")),
            "播报不得预设入队结果，实际落点归入队日志"
        );
        assert!(
            body.contains("转整库重建"),
            "回退处置（转整库重建）必须仍然喊出来"
        );
    }

    /// `scan_and_check_file_on` 的裁决与落库都走给它的库：空库首见即放行，观察值登记在那个库里。
    #[tokio::test]
    async fn the_scan_verdict_and_observation_use_the_given_database() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("increment").use_db("scan_on").await.unwrap();
        let mgr = super::offline_manager_for_tests();

        let check = mgr
            .scan_and_check_file_on(
                &db,
                "AMS",
                std::path::Path::new("ams7997"),
                "ams7997",
                "DESI",
                7997,
                12,
            )
            .await;

        assert_eq!(check.gate, super::ScanGate::Proceed);
        assert_eq!(check.previous_observed_sesno, 0);
        let state = crate::data_interface::dbnum_state::DbnumState::read_on(&db, 7997)
            .await
            .unwrap()
            .expect("首见的观察值必须登记在给定的库里");
        assert_eq!(
            (state.owner_project.as_str(), state.file_latest_sesno),
            ("AMS", 12)
        );
    }

    /// ADR-023：水位已追平时不能在数值早退处漏掉幽灵水位。自动重扫必须先读
    /// 数据支撑，以共享空基线凭据裁决，并把异常形状提升为首次导入窗口；只有
    /// Rollback 才使用 Reinitialize 控制意图。
    #[test]
    fn a_caught_up_ghost_watermark_becomes_an_initial_load_apply_window() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("async fn ", "discover_batch("))
            .expect("discover_batch 未找到")
            .1
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("discover_batch 之后应当是 enqueue_discovered")
            .0;
        let read = body
            .find("DbnumState::read(")
            .expect("必须读取完整水位状态");
        let backing = body
            .find("dbnum_has_any_pe_row(")
            .expect("追平候选必须检查数据支撑");
        let credential = body
            .find("has_data_backing(")
            .expect("必须咨询共享空基线凭据");
        let promote = body
            .find("queued_applied = 0")
            .expect("幽灵水位必须提升为首次导入形状");
        let intent = body
            .find("BatchIntent::ApplyWindow")
            .expect("幽灵水位按首次导入窗口入队");
        assert!(
            read < backing && backing < credential && credential < promote && promote < intent,
            "启动发现顺序必须是状态→数据支撑→凭据→首次导入形状→普通窗口意图: {body}"
        );
    }

    #[test]
    fn watermark_or_data_backing_read_failure_becomes_a_phase_blocker() {
        let source = include_str!("increment_manager.rs");
        let sweep = source
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs 未找到")
            .1
            .split_once(concat!("fn ", "reinit_batch("))
            .expect("sweep_dirs 之后应当是 reinit_batch")
            .0;
        assert!(
            sweep.contains(concat!("Err(error) => phase_blockers", ".push(")),
            "窗口判断失败必须进入阶段 blocker: {sweep}"
        );
        // 每一条阻断都得说得出是哪个库：只报「meta 相被挡着」的话，被卡在屏障
        // 后面的那条任务还得自己回水位表里挨个找肇事者（ISSUE-025 §三）。
        // 每一处的取值范围到下一次提到 `phase_blockers` 为止——固定字符窗会随
        // 缩进和格式化漂移，长的那条 push 一换行就假红。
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
                    || (region.contains("SYS 文件解析失败:") && region.contains(".with_project(")),
                "阶段 blocker 必须带 dbnum；SYS 头损坏、库号未知时必须带 project: {region}"
            );
        }

        let discover = source
            .split_once(concat!("async fn ", "discover_batch("))
            .expect("discover_batch 未找到")
            .1
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("discover_batch 之后应当是 enqueue_discovered")
            .0;
        assert!(discover.contains("DbnumState::read(db_num)"));
        assert!(discover.contains("dbnum_has_any_pe_row(db_num)"));
        assert!(
            discover.matches(".with_context(").count() >= 2,
            "两项权威读取都必须上浮，不能 return None: {discover}"
        );
    }

    /// T-O-2（2026-10-27）：有行在跑时，发现轮不许再整轮早退。`enqueue_discovered` 的 running 闸
    /// 只保留「不换 epoch、不换 CATA 清单」这两件事，本轮发现的行必须在闸内就入队并记进活动 epoch
    /// 的账（`coordinator.adopt_rows`），否则一个库在跑，其它库的保存要等到它终态后的下一次重扫。
    /// 取值范围到 CATA 清单激活为止：那一句紧跟在 `if` 块之后，是闸外第一件事。
    #[test]
    fn a_running_row_no_longer_freezes_discovery_for_the_other_databases() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("enqueue_discovered 未找到")
            .1
            .split_once(concat!("fn ", "sweep_holds_rows("))
            .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
            .0;
        let gate = body
            .find("running_queue_row(&active_rows)")
            .expect("running 闸还在");
        let manifest = body
            .find(concat!("install_dependency_", "manifest("))
            .expect("CATA 依赖清单仍在闸后激活");
        let begin = body
            .find(".begin_discovery()")
            .expect("重扫仍要开自己的 epoch");
        assert!(
            gate < manifest && manifest < begin,
            "顺序必须是 running 闸 → CATA 清单 → 开 epoch: {body}"
        );
        let branch = &body[gate..manifest];
        let enqueue = branch
            .find("scheduler.enqueue(registry, &found, hold)")
            .expect("running 时本轮发现的行必须照样入队，不许整轮早退");
        let adopt = branch
            .find("coordinator.adopt_rows(active_epoch, adopted)")
            .expect("并入活动 epoch 的行必须记进协调器的账");
        assert!(enqueue < adopt, "先入队、后记账: {branch}");
        assert!(
            !branch.contains(".begin_discovery()"),
            "running 时不换 epoch：运行中任务的 job.epoch_id 与当前 epoch 不等时 mark_failed 会被静默忽略: {branch}"
        );
        assert!(
            !branch.contains(".await"),
            "活动闸内不得有 .await: {branch}"
        );
        // 原来的形状是「打一行日志就 return」：闸后的第一个 return 必须排在入队与记账之后。
        let first_return = branch.find("return;").expect("分支末尾仍以 return 收口");
        assert!(
            adopt < first_return,
            "闸后的第一个 return 必须在入队与记账之后，不能再整轮早退: {branch}"
        );
    }

    /// ADR-110：启动的「必备数据」那一步出结论之前，重扫排出来的 Meta 行要标成「启动必做」。两条入队路（有行在跑时
    /// 并入活动 epoch、正常装清单）都在入队之后紧跟着标；入队本身仍按 `hold` 走，不借「真实触发」那条路——那会给
    /// 整个进程上弦，把 `startup_autorun = false` 要挡住的设计库积压一起放开。记账时带标记的行不算挂起；有行标上
    /// 了就把清单拨到运行（整份挂起的清单过不了阶段闸）。行为那一半钉在 `batch_queue` / `batch_scheduler` /
    /// `initialization_phase` 的用例里，这里钉接线。
    /// 启动时按房间配置排上的含房设计库还在队里时（`is_queued_startup_room`），它的行同样算带标记、记账时不算
    /// 挂起；队里有这样的库（`has_queued_startup_room`）也把清单拨到运行。
    #[test]
    fn meta_rows_swept_before_the_startup_verdict_are_marked_startup_essential() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("enqueue_discovered 未找到")
            .1
            .split_once(concat!("fn ", "sweep_holds_rows("))
            .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
            .0;
        assert!(
            body.contains("essential_data::startup_pending()"),
            "只在启动那一步出结论之前标: {body}"
        );
        assert!(
            body.contains("essential_data::is_startup_must(startup_pending, found.phase)"),
            "只认 Meta 相的行: {body}"
        );
        let enqueue = "scheduler.enqueue(registry, &found, hold)";
        let mark = "scheduler.mark_startup_essential(found.dbnum)";
        assert_eq!(body.matches(enqueue).count(), 2, "两条入队路");
        assert_eq!(body.matches(mark).count(), 2, "两条入队路各标一次");
        let mut rest = body;
        for _ in 0..2 {
            let after = &rest[rest.find(enqueue).expect("入队")..];
            let marked = after.find(mark).expect("入队之后要标");
            assert!(
                !after[..marked].contains("let verb"),
                "标记紧跟在入队之后，中间不隔别的事: {}",
                &after[..marked]
            );
            rest = &after[enqueue.len()..];
        }
        assert!(
            !body.contains("scheduler.enqueue(registry, &found, false)"),
            "不借真实触发那条路入队：那会给整个进程上弦: {body}"
        );
        assert_eq!(
            body.matches("adopted.push((found.phase, hold && !(must || room_must)));").count(),
            2,
            "记账时带标记的行不算挂起"
        );
        assert_eq!(
            body.matches("if startup_marked || scheduler.has_queued_startup_room() {").count(),
            2,
            "两条路都在有行标上或队里有启动房间库时把清单拨到运行"
        );
        assert_eq!(body.matches("coordinator.arm();").count(), 2);
    }

    /// 2026-10-28 park 双入队：扫描循环里的 park 判定与 `enqueue_discovered` 的真正入队之间有一段窗口，另一条
    /// 发现路排的同右端批次在这段窗口里失败、账本刚写 `streak=1`，本轮算好的 `params` 若照常入队就是同右端
    /// 第二次尝试（两次失败相隔 545 ms，`DATA_BATCH_PARK_AFTER = 1` 失守）。所以仍持活动闸、running 闸之前
    /// 再判一次 `batch_failure_parked`，命中的行剔出 `params`、记一条 blocker：两条 drain（running 分支与正常路）
    /// 都在闸后，闸前这一处同时盖住两条路，而 HEAD 的 running 分支整轮早退、没有 drain，这一处对 HEAD 与工作树
    /// 都成立；正常路的 blocker 随 `install_manifest` 进本轮清单。helper `park_blocker_before_enqueue` 用 HEAD
    /// 已有的 `with_dbnum` 带库号（不依赖未提交的 `scoped_to`，blocker 挡整相而非只挡本库，好让本修复能独立落到
    /// HEAD f7ee75b6）、首次命中落盘。
    #[test]
    fn a_batch_parked_between_the_scan_and_the_enqueue_is_not_enqueued_a_second_time() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("enqueue_discovered 未找到")
            .1
            .split_once(concat!("fn ", "sweep_holds_rows("))
            .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
            .0;
        let guard = body.find("epoch_activation_guard();").expect("活动闸还在");
        let recheck = body
            .find("batch_failure_parked(")
            .expect("入队前要复判 park");
        let gate = body
            .find("running_queue_row(&active_rows)")
            .expect("running 闸还在");
        assert!(
            guard < recheck && recheck < gate,
            "复判要在活动闸内、running 闸之前，才能同时盖住闸后的两条 drain: {body}"
        );
        assert_eq!(
            body.matches("batch_failure_parked(").count(),
            1,
            "复判只许有闸前这一处，闸后两条 drain 里不得再留旧复判: {body}"
        );
        // 闸前那段复判：命中记 blocker、剔出 params（不入队）。
        assert!(
            body[recheck..gate].contains("park_blocker_before_enqueue("),
            "命中 park 的行要记 blocker: {}",
            &body[recheck..gate]
        );

        // running 分支：闸后第一处入队，必须排在复判之后。
        let first_enqueue = body
            .find("scheduler.enqueue(registry, &found, hold)")
            .expect("running 分支仍要入队");
        assert!(
            recheck < first_enqueue,
            "running 分支的入队必须在复判之后: {body}"
        );

        // 正常路：复判 → 装清单 → 入队，命中的 blocker 才进得了清单。
        //
        // 2026-11-15（GitHub #167）：装清单这一句不再是无条件的——快道路径改为并入
        // 活动 epoch（`merge_blockers` / `adopt_rows`），整面重扫才整份替换。两条路都
        // 必须在入队之前把本轮阻断记进协调器，否则命中的 park blocker 无处可去。
        let install = body
            .find("coordinator.install_manifest(epoch_id, phases, hold, phase_blockers);")
            .expect("装清单");
        let normal_enqueue = install
            + body[install..]
                .find("scheduler.enqueue(registry, &found, hold)")
                .expect("正常路入队");
        assert!(
            recheck < install && install < normal_enqueue,
            "正常路：复判要在装清单之前，命中的 blocker 才进得了清单: {body}"
        );

        // 闸前复判用的 helper：库号用 HEAD 已有的 with_dbnum 带（不依赖未提交的 scoped_to，blocker 挡整相而非
        // 只挡本库，好让本修复能独立落到 HEAD f7ee75b6），首次命中落盘，与扫描循环同口径。
        let helper = source
            .split_once(concat!("fn ", "park_blocker_before_enqueue("))
            .expect("park 复判 helper 在")
            .1
            .split_once("\n}\n")
            .expect("helper 以 } 收口")
            .0;
        assert!(
            helper.contains(".with_dbnum(found.dbnum)") && !helper.contains(".scoped_to("),
            "park blocker 要用 HEAD 已有的 with_dbnum 带库号，不得依赖未提交的 scoped_to: {helper}"
        );
        assert!(
            helper.contains("record_park(") && helper.contains("first_notice"),
            "首次命中要落盘 park 记录，与扫描循环同口径: {helper}"
        );
    }

    /// ADR-110：必备数据库的数据批次失败之后、退避到期之前，哪一轮发现都不重排它。判的位置与 park 复判相同（活动闸内、
    /// running 闸之前，唯一的入队入口），命中的行剔出 `params`、记一条只挡本库的阻断——阻断的话里不带「还有几秒」：
    /// 快道把阻断并入活动 epoch 时按原话去重，带秒数就每轮多一条。
    #[test]
    fn a_meta_batch_in_backoff_is_not_enqueued_until_its_retry_is_due() {
        let source = include_str!("increment_manager.rs");
        let body = source
            .split_once(concat!("fn ", "enqueue_discovered("))
            .expect("enqueue_discovered 未找到")
            .1
            .split_once(concat!("fn ", "sweep_holds_rows("))
            .expect("enqueue_discovered 之后应当是 sweep_holds_rows")
            .0;
        let query = concat!("batch_failure_", "backoff(");
        let park = body.find("batch_failure_parked(").expect("park 复判");
        let backoff = body.find(query).expect("入队前要复判退避");
        let gate = body
            .find("running_queue_row(&active_rows)")
            .expect("running 闸还在");
        assert!(
            park < backoff && backoff < gate,
            "退避复判排在 park 复判之后、running 闸之前: {body}"
        );
        assert_eq!(body.matches(query).count(), 1, "只判闸前这一处");
        assert!(
            body[backoff..gate].contains("backoff_blocker_before_enqueue("),
            "命中的行要记阻断: {}",
            &body[backoff..gate]
        );

        let helper = source
            .split_once(concat!("fn ", "backoff_blocker_before_enqueue("))
            .expect("退避复判 helper 在")
            .1
            .split_once("\n}\n")
            .expect("helper 以 } 收口")
            .0;
        assert!(
            helper.contains(".scoped_to(found.dbnum)"),
            "只挡本库，同相的兄弟库照常出队: {helper}"
        );
        let blocker = helper
            .split_once("PhaseBlocker::new(")
            .expect("阻断")
            .1;
        assert!(
            !blocker.contains("left"),
            "阻断的话里不带还有几秒（按原话去重）: {blocker}"
        );

        // 退避到期以后重试或在同 epoch 内重排的那一行：整面重扫装新清单时旧阻断整份替换；
        // 有行在跑（running_arm）与文件快道（merge_into_active）都不会换 epoch，都要在记账之后
        // 摘掉该库上一次失败留下的 scoped 阻断，防止继续被 blocked_by_phase 锁死在队列里。
        let running_arm = body[gate..]
            .split_once("return;")
            .expect("running 分支以 return 收口")
            .0;
        let adopt = running_arm
            .find("coordinator.adopt_rows(active_epoch, adopted);")
            .expect("并入路记账");
        let lift = running_arm
            .find("coordinator.lift_scoped_blockers(active_epoch, dbnum);")
            .expect("running 分支重新排上的库要摘掉自己的旧阻断");
        assert!(adopt < lift, "先记账、后摘阻断：屏障由这一行接着撑: {running_arm}");

        let merge_arm = &body[gate..];
        let merge_adopt = merge_arm
            .find("coordinator.adopt_rows(epoch_id, adopted);")
            .expect("快道并入路记账");
        let merge_lift = merge_arm[merge_adopt..]
            .find("coordinator.lift_scoped_blockers(epoch_id, dbnum);");
        assert!(
            merge_lift.is_some(),
            "快道并入路记账之后必须摘掉重排库的旧 scoped 阻断: {}",
            &merge_arm[merge_adopt..]
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn fast_path_re_enqueue_lifts_own_scoped_blocker_without_touching_other_dbnums() {
        use crate::data_interface::initialization_phase::{
            DataPhase, InitializationCoordinator, PhaseBlocker,
        };

        struct WatchScopeClearGuard;
        impl Drop for WatchScopeClearGuard {
            fn drop(&mut self) {
                watch_scope::clear_for_tests();
            }
        }

        struct QueuedDbnumCleanupGuard(Option<crate::data_interface::dbnum_state::DbnumState>);
        impl Drop for QueuedDbnumCleanupGuard {
            fn drop(&mut self) {
                let Some(applied) = self.0.take() else {
                    return;
                };
                if let Some(batch) = crate::data_interface::batch_scheduler::BatchScheduler::global()
                    .snapshot()
                    .into_iter()
                    .find(|b| b.dbnum == applied.dbnum)
                {
                    let _ = crate::data_interface::batch_scheduler::BatchScheduler::global()
                        .retire_covered_window(
                            crate::data_interface::task_registry::TaskRegistry::global(),
                            &batch.task_id,
                            &applied,
                        );
                }
            }
        }

        let _lease = watch_scope::test_guard();
        let _clear = WatchScopeClearGuard;
        watch_scope::set_dbnums_for_tests(vec![997_801], watch_scope::Origin::Config);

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
            crate::data_interface::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
        ))
        .await
        .unwrap()
        .check()
        .unwrap();

        let mut cleanup_state = crate::data_interface::dbnum_state::DbnumState::read_on(&db, 997_801)
            .await
            .unwrap()
            .expect("997801 watermark row seeded");
        cleanup_state.applied_sesno = 2;
        let cleanup_guard = QueuedDbnumCleanupGuard(Some(cleanup_state));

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

        let coordinator = InitializationCoordinator::global();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design, DataPhase::Design],
            false,
            [],
        );
        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(DataPhase::Design, "dbnum=997801 failed 727").scoped_to(997_801),
        );
        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(DataPhase::Design, "dbnum=997802 failed").scoped_to(997_802),
        );
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_801)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_802)));

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[997_801]);
        let verdicts = super::CachedExtractVerdicts::default();
        let verdict = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-fast-path-lift",
                1,
                vec![super::FetchedChangedFile {
                    path: desi_path.clone(),
                    file_size: desi_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&desi_path),
                    sesno: Some(Ok(2)),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(verdict, super::DirtySweepVerdict::Done));
        assert_eq!(coordinator.snapshot().epoch_id, epoch);
        assert!(
            coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_801)),
            "快道重排 997801 后必须摘掉其旧 scoped blocker，否则会假阻塞至 300s 重扫"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_802)),
            "其他 dbnum 的 scoped blocker 不得被连带摘除"
        );

        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(
                DataPhase::Design,
                "dbnum=997801 stale scoped before already-covered",
            )
            .scoped_to(997_801),
        );
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_801)));

        let queued_task_before = crate::data_interface::batch_scheduler::BatchScheduler::global()
            .snapshot()
            .into_iter()
            .find(|b| b.dbnum == 997_801)
            .map(|b| b.task_id)
            .expect("997801 必须仍在队列中");
        let design_total_before = coordinator
            .snapshot()
            .phases
            .get("design")
            .map(|p| p.total);

        let verdict_covered = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-fast-path-lift-already-covered",
                1,
                vec![super::FetchedChangedFile {
                    path: desi_path.clone(),
                    file_size: desi_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&desi_path),
                    sesno: Some(Ok(2)),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(verdict_covered, super::DirtySweepVerdict::Done));
        assert_eq!(coordinator.snapshot().epoch_id, epoch);
        assert_eq!(
            crate::data_interface::batch_scheduler::BatchScheduler::global()
                .snapshot()
                .into_iter()
                .find(|b| b.dbnum == 997_801)
                .map(|b| b.task_id),
            Some(queued_task_before),
            "AlreadyCovered 分支必须复用既有队列行 task_id"
        );
        assert_eq!(
            coordinator
                .snapshot()
                .phases
                .get("design")
                .map(|p| p.total),
            design_total_before,
            "已在活动 epoch 中的 AlreadyCovered 行不得重复记入 phases.total"
        );
        assert!(
            coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_801)),
            "AlreadyCovered 分支同样必须摘掉该库残留的 scoped blocker"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_802)),
            "AlreadyCovered 分支不得误摘其他 dbnum 的 scoped blocker"
        );

        drop(cleanup_guard);
        assert!(
            crate::data_interface::batch_scheduler::BatchScheduler::global()
                .snapshot()
                .iter()
                .all(|b| b.dbnum != 997_801),
            "测试收尾必须清掉队列里的新建 997801 批次"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn already_covered_over_epoch_zero_queued_row_adopts_into_active_epoch_before_lifting_scoped_blocker() {
        use crate::data_interface::batch_queue::BatchIntent;
        use crate::data_interface::batch_scheduler::{BatchScheduler, DiscoveredBatch};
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

        struct QueuedDbnumCleanupGuard(Option<DbnumState>);
        impl Drop for QueuedDbnumCleanupGuard {
            fn drop(&mut self) {
                let Some(applied) = self.0.take() else {
                    return;
                };
                if let Some(batch) = BatchScheduler::global()
                    .snapshot()
                    .into_iter()
                    .find(|b| b.dbnum == applied.dbnum)
                {
                    let _ = BatchScheduler::global().retire_covered_window(
                        TaskRegistry::global(),
                        &batch.task_id,
                        &applied,
                    );
                }
            }
        }

        let _lease = watch_scope::test_guard();
        let _clear = WatchScopeClearGuard;
        watch_scope::set_dbnums_for_tests(vec![997_803], watch_scope::Origin::Config);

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
            crate::data_interface::dbnum_state::escape_surql_str(&desi_path.display().to_string()),
        ))
        .await
        .unwrap()
        .check()
        .unwrap();

        let mut cleanup_state = DbnumState::read_on(&db, 997_803)
            .await
            .unwrap()
            .expect("997803 watermark row seeded");
        cleanup_state.applied_sesno = 2;
        let cleanup_guard = QueuedDbnumCleanupGuard(Some(cleanup_state));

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

        let coordinator = InitializationCoordinator::global();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Design], false, []);
        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(DataPhase::Design, "dbnum=997803 failed earlier").scoped_to(997_803),
        );
        coordinator.reconcile_pending(epoch, []);

        // 后台ModelOnly 以 epoch_id=0 排队（reconcile_pending 后清单上暂无挂账行，仅剩 997803 的 scoped blocker）。
        BatchScheduler::global().enqueue(
            TaskRegistry::global(),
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
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_803)));

        let mut mgr = super::offline_manager_for_tests();
        mgr.db_option.project_name = "AvevaMarineSample".to_string();
        let scope = UpdateScope::for_tests("/ALL", &[997_803]);
        let verdicts = super::CachedExtractVerdicts::default();
        let verdict = mgr
            .sweep_changed_files_on(
                &db,
                &scope,
                &verdicts,
                "test-adopt-epoch0-row",
                1,
                vec![super::FetchedChangedFile {
                    path: desi_path.clone(),
                    file_size: desi_size,
                    modified_ms: None,
                    info: super::try_parse_db_basic_info(&desi_path),
                    sesno: Some(Ok(2)),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(verdict, super::DirtySweepVerdict::Done));
        let snap = coordinator.snapshot();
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
            coordinator.allows_dbnum(DataPhase::Design, epoch, Some(997_803)),
            "记账后应摘除 997803 自己的 scoped blocker 使该行可出队"
        );

        drop(cleanup_guard);
    }

    #[test]
    fn native_events_env_flag_defaults_off_unless_explicitly_enabled() {
        assert!(!super::parse_native_events_flag(None));
        assert!(!super::parse_native_events_flag(Some("")));
        assert!(!super::parse_native_events_flag(Some("   ")));
        assert!(!super::parse_native_events_flag(Some("unrecognized")));
        // 与 `options::parse_bool_flag` 同一口径：enabled/disabled 不是真值。
        assert!(!super::parse_native_events_flag(Some("enabled")));
        assert!(!super::parse_native_events_flag(Some("disabled")));

        for enabled in ["1", "true", "TRUE", "on", "yes", " Yes "] {
            assert!(
                super::parse_native_events_flag(Some(enabled)),
                "{enabled} 应当开启原生事件监控"
            );
        }
        for disabled in ["0", "false", "FALSE", "off", "no", " Off "] {
            assert!(
                !super::parse_native_events_flag(Some(disabled)),
                "{disabled} 应当关闭原生事件监控"
            );
        }
    }

    #[test]
    fn settle_ms_and_header_probe_secs_parse_with_safe_defaults_and_bounds() {
        assert_eq!(
            super::parse_watch_settle_ms(None),
            super::DEFAULT_WATCH_SETTLE_MS
        );
        assert_eq!(
            super::parse_watch_settle_ms(Some("bad")),
            super::DEFAULT_WATCH_SETTLE_MS
        );
        assert_eq!(super::parse_watch_settle_ms(Some("0")), 0);
        assert_eq!(super::parse_watch_settle_ms(Some(" 450 ")), 450);
        assert_eq!(
            super::parse_watch_settle_ms(Some("99999")),
            super::MAX_WATCH_SETTLE_MS
        );

        assert_eq!(super::parse_header_probe_secs(None, false, false), 0);
        assert_eq!(super::parse_header_probe_secs(None, false, true), 0);
        assert_eq!(super::parse_header_probe_secs(None, true, false), 0);
        assert_eq!(
            super::parse_header_probe_secs(None, true, true),
            super::DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
        );
        assert_eq!(super::parse_header_probe_secs(Some("0"), true, true), 0);
        assert_eq!(super::parse_header_probe_secs(Some("7"), false, false), 7);
    }

    #[test]
    fn the_native_watcher_callback_is_also_non_blocking() {
        let src = include_str!("increment_manager.rs");
        let body = src
            .split_once(concat!("fn ", "handle_native_watch_event("))
            .expect("handle_native_watch_event 必须存在")
            .1
            .split_once(concat!("fn ", "build_native_watcher("))
            .expect("handle_native_watch_event 之后是 build_native_watcher")
            .0;
        assert!(
            !body.contains(concat!("block_", "on(")),
            "原生 watcher 回调不得阻塞"
        );
        assert!(
            body.contains(concat!("try_", "send(())")),
            "原生 watcher 回调只能非阻塞 try_send(())"
        );
        assert!(
            body.contains("is_candidate_db_file("),
            "原生 watcher 回调必须共用候选库文件门控"
        );
    }

    #[tokio::test]
    async fn build_native_watcher_filters_non_candidates_and_fires_on_candidate_write() {
        use notify::{RecursiveMode, Watcher};
        use std::sync::Arc;
        use std::time::Duration;

        let temp = tempfile::tempdir().expect("create tempdir");
        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = Arc::new(std::sync::Mutex::new(super::WatchPendingNotes::default()));
        let mut nw = super::build_native_watcher(signal_tx, Arc::clone(&notes))
            .expect("create native watcher");
        nw.watch(temp.path(), RecursiveMode::NonRecursive)
            .expect("watch tempdir");

        // 非候选文件（黑名单扩展名 & 人手副本）应当被回调过滤掉。
        std::fs::write(temp.path().join("debug.log"), b"ignored").expect("write log");
        std::fs::write(temp.path().join("ams8000_0001 copy"), b"ignored copy")
            .expect("write manual copy");
        tokio::time::sleep(Duration::from_millis(200)).await;
        {
            let pending = notes.lock().unwrap();
            assert!(
                pending.paths.is_empty(),
                "非候选文件不应进入待处理路径: {:?}",
                pending.paths
            );
        }
        assert!(
            signal_rx.try_recv().is_err(),
            "非候选文件不应触发 signal_rx 唤醒"
        );

        // 写入真正的候选库文件应当在亚秒/短窗口内唤醒 signal_rx 并记录路径。
        let candidate = temp.path().join("ams8000_0001");
        std::fs::write(&candidate, b"candidate-payload").expect("write candidate");

        let recv = tokio::time::timeout(Duration::from_secs(5), signal_rx.recv())
            .await
            .expect("timed out waiting for native watcher event");
        assert_eq!(recv, Some(()));
        let drained = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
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
    fn handle_native_watch_event_ignores_watched_directory_self_events() {
        use notify::{
            Event, EventKind,
            event::{MetadataKind, ModifyKind},
        };
        use std::sync::RwLock;

        let tmp = tempfile::tempdir().expect("tempdir");
        let ams_dir = tmp.path().join("AvevaMarineSample").join("ams000");
        let db_file = ams_dir.join("ams7998_0001");
        let watched_keys = RwLock::new(super::watched_dir_key_set(std::slice::from_ref(&ams_dir)));

        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = std::sync::Mutex::new(super::WatchPendingNotes::default());

        // Event containing ONLY the watched directory `ams000` must not enqueue or signal.
        let dir_only_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
            .add_path(ams_dir.clone());
        super::handle_native_watch_event(
            Ok(dir_only_event),
            &notes,
            &signal_tx,
            Some(&watched_keys),
        );
        assert!(notes.lock().unwrap().paths.is_empty());
        assert!(signal_rx.try_recv().is_err());

        // Event containing both `ams000` and `ams7998_0001` must keep only `ams7998_0001`.
        let mixed_event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
            .add_path(ams_dir)
            .add_path(db_file.clone());
        super::handle_native_watch_event(
            Ok(mixed_event),
            &notes,
            &signal_tx,
            Some(&watched_keys),
        );
        let drained = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
        assert_eq!(drained.paths, BTreeSet::from([db_file]));
    }

    /// 落盘窗口里的库文件先不入队。路径用 verbatim 前缀加大写，和监视器给出的原路径不是同一种写法。
    #[cfg(feature = "collab_relay")]
    #[test]
    fn native_watch_skips_a_file_while_its_landing_window_is_open() {
        use notify::{
            Event, EventKind,
            event::{MetadataKind, ModifyKind},
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("ams8000_0001");
        let raw = file.to_string_lossy().replace('/', "\\");
        let begun = PathBuf::from(format!(r"\\?\{}", raw.to_ascii_uppercase()));
        let guard = crate::relay::landing::WindowGuard::open(&begun);
        assert!(crate::relay::landing::is_active(&file));

        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = std::sync::Mutex::new(super::WatchPendingNotes::default());
        let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
            .add_path(file.clone());
        super::handle_native_watch_event(Ok(event), &notes, &signal_tx, None);
        assert!(notes.lock().unwrap().paths.is_empty(), "落盘窗口内不入队");
        assert!(signal_rx.try_recv().is_err());

        drop(guard);
        assert!(!crate::relay::landing::is_active(&file));
        let event = Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
            .add_path(file.clone());
        super::handle_native_watch_event(Ok(event), &notes, &signal_tx, None);
        let drained = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
        assert_eq!(drained.paths, std::collections::BTreeSet::from([file]));
    }

    #[test]
    fn drain_watch_signals_and_notes_preserves_subsequent_notifications() {
        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = std::sync::Mutex::new(super::WatchPendingNotes::default());

        let first = PathBuf::from("ams8000_0001");
        {
            let mut guard = notes.lock().unwrap();
            guard.note_paths(std::iter::once(&first));
        }
        let _ = signal_tx.try_send(());

        let drained = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
        assert!(drained.paths.contains(&first));
        assert!(
            signal_rx.try_recv().is_err(),
            "drain 必须同时排空已有 signal_rx token"
        );

        // drain 之后到来的新事件必须重新置位 signal_rx，不被上一轮吞掉。
        let second = PathBuf::from("ams8001_0001");
        {
            let mut guard = notes.lock().unwrap();
            guard.note_paths(std::iter::once(&second));
        }
        assert!(signal_tx.try_send(()).is_ok());
        assert_eq!(signal_rx.try_recv(), Ok(()));
        let next = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
        assert!(next.paths.contains(&second));
    }

    #[test]
    fn header_probe_target_selection_filters_by_poll_dirs_scope_and_cap() {
        let _lease = crate::data_interface::watch_scope::test_guard();
        crate::data_interface::watch_scope::set_dbnums_for_tests(
            vec![8000],
            crate::data_interface::watch_scope::Origin::Config,
        );

        let hot_dir = PathBuf::from("/share/ams000");
        let cold_dir = PathBuf::from("/share/acp000");
        let mut candidates = BTreeMap::new();
        candidates.insert(
            hot_dir.join("ams8000_0001"),
            super::CachedProbeCandidate {
                db_type: "DESI".to_string(),
                db_no: 8000,
                in_scope: true,
                sesno: Some(10),
                rev: 1,
            },
        );
        candidates.insert(
            hot_dir.join("amssys"),
            super::CachedProbeCandidate {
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
            super::CachedProbeCandidate {
                db_type: "DESI".to_string(),
                db_no: 7997,
                in_scope: false,
                sesno: Some(3),
                rev: 1,
            },
        );
        // 不在 poll_dirs 内，不应入选。
        candidates.insert(
            cold_dir.join("acp8000_0001"),
            super::CachedProbeCandidate {
                db_type: "DESI".to_string(),
                db_no: 8000,
                in_scope: true,
                sesno: Some(2),
                rev: 1,
            },
        );

        let picked = super::select_header_probe_targets(
            &candidates,
            &[hot_dir.clone()],
            super::MAX_HEADER_PROBE_PATHS,
        );
        let picked_paths: Vec<PathBuf> = picked.into_iter().map(|(p, _, _)| p).collect();
        assert_eq!(
            picked_paths,
            vec![hot_dir.join("ams8000_0001"), hot_dir.join("amssys")]
        );
        assert!(super::watch_scope_admits("DESI", 8000));

        // 超过 cap 时按 Tier（DESI/ISOD 优先）与容量截断。
        for i in 0..40u32 {
            let dbnum = 9000 + i;
            candidates.insert(
                hot_dir.join(format!("ams{dbnum}_0001")),
                super::CachedProbeCandidate {
                    db_type: "DESI".to_string(),
                    db_no: dbnum,
                    in_scope: true,
                    sesno: Some(1),
                    rev: 1,
                },
            );
        }
        crate::data_interface::watch_scope::set_dbnums_for_tests(
            Vec::new(),
            crate::data_interface::watch_scope::Origin::Config,
        );
        let capped = super::select_header_probe_targets(
            &candidates,
            &[hot_dir],
            super::MAX_HEADER_PROBE_PATHS,
        );
        assert_eq!(capped.len(), super::MAX_HEADER_PROBE_PATHS);

        crate::data_interface::watch_scope::clear_for_tests();
    }

    #[tokio::test]
    async fn header_probe_detects_changed_sesno_without_directory_rescan() {
        fn word0(dbno: u32, extent: u32) -> u32 {
            (dbno & 0x1FFF) | ((extent & 0x1FFF) << 13) | ((dbno & 0x3E000) << 13)
        }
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

        let mut state = super::HeaderProbeState::default();
        // 首次探测仅记录基线，不误报变更。
        let results1: Vec<_> = super::prefetch_latest_sesnos(vec![db_path.clone()])
            .await
            .into_iter()
            .collect();
        assert!(state.apply_probe_results(results1).is_empty());

        // 同长度原地推进 sesno（10 -> 11），不重扫目录即应检出。
        std::fs::write(&db_path, synthetic_db(8000, 11)).expect("write sesno 11");
        let results2: Vec<_> = super::prefetch_latest_sesnos(vec![db_path.clone()])
            .await
            .into_iter()
            .collect();
        assert_eq!(state.apply_probe_results(results2), vec![db_path.clone()]);

        // 会话号未变不再重复触发。
        let results3: Vec<_> = super::prefetch_latest_sesnos(vec![db_path.clone()])
            .await
            .into_iter()
            .collect();
        assert!(state.apply_probe_results(results3).is_empty());

        // sweep 已观测到新版本并刷新缓存 rev 时，sync_from_cached 同步基线不重报。
        std::fs::write(&db_path, synthetic_db(8000, 12)).expect("write sesno 12");
        state.sync_from_cached(&db_path, 12, 5);
        let results4: Vec<_> = super::prefetch_latest_sesnos(vec![db_path.clone()])
            .await
            .into_iter()
            .collect();
        assert!(state.apply_probe_results(results4).is_empty());
    }

    #[tokio::test]
    async fn sync_native_watch_dirs_recovers_after_directory_drop_and_return() {
        use std::sync::Arc;
        use std::time::Duration;

        let temp = tempfile::tempdir().expect("create tempdir");
        let watched = temp.path().join("Proj").join("ams000");
        std::fs::create_dir_all(&watched).expect("create watched dir");

        let mgr = super::offline_manager_for_tests();
        let dirs = vec![watched.clone()];

        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = Arc::new(std::sync::Mutex::new(super::WatchPendingNotes::default()));
        let mut nw = super::build_native_watcher(signal_tx, Arc::clone(&notes))
            .expect("create native watcher");
        let mut native_mounted = super::MountState::new();
        assert!(native_mounted.mount(&mut nw, &dirs).is_empty());
        assert!(native_mounted.contains(&watched));

        // 模拟共享盘掉线：目录消失后 sync 应将其摘除降级并释放句柄。
        std::fs::remove_dir_all(&watched).expect("drop watched dir");
        mgr.sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
        assert!(!native_mounted.contains(&watched));

        // 模拟共享盘恢复：目录重建后 sync 应自动 unwatch_lost + 重挂并恢复事件捕获。
        std::fs::create_dir_all(&watched).expect("recreate watched dir");
        mgr.sync_native_watch_dirs_for(&mut nw, &mut native_mounted, &dirs);
        assert!(native_mounted.contains(&watched));

        std::fs::write(watched.join("ams8000_0001"), b"recovered-payload")
            .expect("write after remount");
        // 目录重建自己也会打一条事件（路径是 ams000）。等到库文件那条，不要被前面的事件截走。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut saw_file = false;
        let mut seen = Vec::new();
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let recv = tokio::time::timeout(remaining, signal_rx.recv()).await;
            let Ok(Some(())) = recv else { break };
            let drained = super::drain_watch_signals_and_notes(&mut signal_rx, &notes);
            seen.extend(drained.paths.iter().cloned());
            if seen.iter().any(|p| p.file_name() == Some(std::ffi::OsStr::new("ams8000_0001"))) {
                saw_file = true;
                break;
            }
        }
        assert!(
            saw_file,
            "重挂后的 RecommendedWatcher 应恢复捕获候选库文件: {seen:?}"
        );
    }
}

/// 增量更新信息结构体
///
/// 用于存储和跟踪数据库中元素的增量变化信息
#[derive(Debug, Default, Clone)]
pub struct IncrementInfo {
    /// 元素的引用编号
    pub refno: RefU64,
    /// 数据库编号
    pub db_no: i32,
    /// 元素的属性映射
    pub attr: NamedAttrMap,
    /// 子元素的引用编号列表
    pub children: RefU64Vec,
    /// 元素的操作类型(增加/修改/删除)
    pub operation: EleOperation,
}

/// 这个文件名是不是一个 AVEVA 库文件。三位项目前缀打头，后面只认两种形态：
///
/// - `<前缀><库号>` 带或不带 `_<四位序号>`——`ams1112_0001`、`acp250705_0001`、
///   `TES1000_0001`，以及没有序号的老形态 `ams3001`、`zdj7209`、`TES001`；
/// - `<前缀>sys` / `com` / `mis` / `glb`——项目的系统、通信、杂项与 Global 库。
///   **`amssys` 就是 SYST 库 8191**，MDB 与 CURD 都存在它里面，认不出它等于
///   让本期执行范围再也刷新不了；Global Project 的 MDB 可从 `jeusys` 跨库引用
///   `jeuglb` 中的 DB 声明，漏掉 `glb` 同样会让范围为空。
///
/// 大小写不敏感：TEST 项目整套用的是大写 `TES…`，按小写认会把它 85 个库全吞掉。
///
/// 这是**白名单**，与 [`should_exclude_file`] 那份扩展名黑名单
/// 相反。黑名单只挡得住它列举过的东西，挡不住 `ams1112_0001 copy`、
/// `ams1112_0001 copy 3`、`ams1112_0001_old` 这类人手复制的副本——它们没有扩展名、
/// 头部与正本一字不差，于是 dbnum 1112 一口气拿到五个候选文件，整个库被判成
/// 「同号重复」而阻断。原先那条「名字含 `-` 就跳过」接不住带空格的副本，也接不住
/// `ams7997_0001.codex-before-d03-delete-20260727` 这种带日期后缀的备份。
///
/// 规则拿真实项目校过：`D:/AVEVA/Projects/E3D3.1` 下 8 个项目的库目录，999 个
/// 编号库 + 每项目的 sys/com/mis（Global Project 另有 glb）+ 一批无序号老库全部命中，
/// 杂项一个不漏地弃掉。
pub fn is_project_runtime_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 3
        && bytes[..3].iter().all(u8::is_ascii_alphabetic)
        && matches!(
            name[3..].to_ascii_lowercase().as_str(),
            "sys" | "com" | "mis" | "glb"
        )
}

pub fn is_pdms_db_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 3 || !bytes[..3].iter().all(u8::is_ascii_alphabetic) {
        return false;
    }
    let rest = &name[3..];
    if is_project_runtime_db_file_name(name) {
        return true;
    }
    // `<库号>` 或 `<库号>_<四位序号>`，别的一律不是。
    let (dbnum, seq) = match rest.split_once('_') {
        Some((dbnum, seq)) => (dbnum, Some(seq)),
        None => (rest, None),
    };
    if dbnum.is_empty() || !dbnum.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    seq.is_none_or(|seq| seq.len() == 4 && seq.bytes().all(|b| b.is_ascii_digit()))
}

/// 这个文件该不该被排除在监控之外（扩展名 / 系统文件 / 隐藏文件黑名单）。
///
/// 只挡它列举过的东西——挡不住 `ams1112_0001 copy` 这类没有扩展名的人手副本，
/// 那是 [`is_pdms_db_file_name`] 白名单的职责。两道门合起来才是
/// [`is_candidate_db_file`]，调用方一律用后者，不要单独用这一道。
fn should_exclude_file(file_path: &std::path::Path) -> bool {
    // 获取文件扩展名
    if let Some(extension) = file_path.extension() {
        if let Some(ext_str) = extension.to_str() {
            let ext_lower = ext_str.to_lowercase();

            // 排除的文件扩展名列表
            let excluded_extensions = [
                "com",    // COM可执行文件
                "exe",    // Windows可执行文件
                "dll",    // 动态链接库
                "sys",    // 系统文件
                "tmp",    // 临时文件
                "temp",   // 临时文件
                "log",    // 日志文件
                "bak",    // 备份文件
                "backup", // 备份文件
                "old",    // 旧文件
                "cache",  // 缓存文件
                "lock",   // 锁文件
                "pid",    // 进程ID文件
                "swp",    // Vim交换文件
                "swo",    // Vim交换文件
                "~",      // 临时备份文件
            ];

            if excluded_extensions.contains(&ext_lower.as_str()) {
                log::debug!("排除文件（扩展名）: {:?}", file_path);
                return true;
            }
        }
    }

    // 获取文件名
    if let Some(file_name) = file_path.file_name() {
        if let Some(name_str) = file_name.to_str() {
            let name_lower = name_str.to_lowercase();

            // 排除的文件名模式
            let excluded_patterns = [
                "thumbs.db",   // Windows缩略图缓存
                "desktop.ini", // Windows桌面配置
                ".ds_store",   // macOS文件夹配置
                "~$",          // Office临时文件前缀
            ];

            // 检查是否匹配排除模式
            for pattern in &excluded_patterns {
                if pattern.starts_with("~$") && name_lower.starts_with("~$") {
                    log::debug!("排除文件（临时文件）: {:?}", file_path);
                    return true;
                } else if name_lower == *pattern {
                    log::debug!("排除文件（系统文件）: {:?}", file_path);
                    return true;
                }
            }

            // 中继落盘的临时文件：`.incoming` 与 `.bak.*`（`name.bak.s12` 的扩展名不是 bak，
            // 上面的扩展名黑名单挡不住）。正式库文件没有这些后缀。
            if name_lower.ends_with(".incoming")
                || name_lower.ends_with(".bak")
                || name_lower.contains(".bak.")
            {
                log::debug!("排除文件（中继落盘临时文件）: {:?}", file_path);
                return true;
            }

            // 排除以点开头的隐藏文件（Unix风格）
            if name_str.starts_with('.') && name_str.len() > 1 {
                log::debug!("排除文件（隐藏文件）: {:?}", file_path);
                return true;
            }
        }
    }

    false
}

/// 这个路径是不是一个**候选库文件**：两道门都过才算。
///
/// 1. [`should_exclude_file`]——扩展名 / 系统文件黑名单；
/// 2. [`is_pdms_db_file_name`]——AVEVA 库命名白名单。
///
/// 三条自动路径（启动重扫 `sweep_watch_dirs`、文件事件 `async_watch`、重复 dbnum
/// 复查 `duplicate_dbnums_across_watch_dirs`）与手动候选扫描
/// (`manual_update::scan_project_candidates`) 必须共用这一个谓词。
///
/// 自动侧曾经只过黑名单。少的那道白名单不是「多解析几个杂项文件」的效率问题，
/// 而是**整个库停更**：`ams1112_0001 copy` 这类人手复制的副本没有扩展名、
/// 头部与正本一字不差，黑名单挡不住，于是 dbnum 1112 拿到两个候选、被 F6 判成
/// 「同号重复」而阻断，此后一条批次都不入队。现场只有一行 println，而手动预览
/// （它过了白名单）看到的是唯一候选、报告「无异常」——面板上永远查不出
/// 水位为什么不动。
///
/// 不在这里做 `is_file()`：那要多一次 stat，而三个调用点各自都已排除目录。
pub fn is_candidate_db_file(path: &std::path::Path) -> bool {
    if should_exclude_file(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        log::debug!("跳过文件名无法解析为 UTF-8 的条目: {}", path.display());
        return false;
    };
    if !is_pdms_db_file_name(name) {
        log::debug!("跳过不合 AVEVA 库命名的文件（副本 / 备份 / 杂项）: {name}");
        return false;
    }
    true
}

/// 「项目运行态」系统库：MDB / DB / CURD 这些**项目自身**的结构数据。
///
/// 与 DICT 目录库的区别是数据域，不是类型高低：DICT 是被主项目依赖的数据，
/// 跨项目引用是正常业务；SYST/COMM/MISC/GLB/GLOB 描述的是「那个项目自己怎么组织」，
/// 对本库毫无意义。而且 dbnum 在 AVEVA 里只在**项目内**唯一 —— 三个项目的
/// sys 库都是 8191，本库的状态层（`dbnum_watermark` 记录 id、`pe.dbnum` 聚合）却全部按裸
/// dbnum 做键，放进来就是三份数据抢同一行。
pub const PROJECT_RUNTIME_SYS_TYPES: [&str; 5] = ["SYST", "COMM", "MISC", "GLB", "GLOB"];

/// 这个库是不是「别的项目的运行态系统库」。
pub(crate) fn is_foreign_runtime_sys(db_option: &DbOption, project: &str, db_type: &str) -> bool {
    PROJECT_RUNTIME_SYS_TYPES.contains(&db_type)
        && !project
            .trim()
            .eq_ignore_ascii_case(db_option.project_name.trim())
}

fn is_foreign_design_data(db_option: &DbOption, project: &str, db_type: &str) -> bool {
    (db_type.eq_ignore_ascii_case("DESI") || db_type.eq_ignore_ascii_case("ISOD"))
        && !project
            .trim()
            .eq_ignore_ascii_case(db_option.project_name.trim())
}

/// 启动诊断日志里的有效 `e3d_version`。
///
/// DbOption 未配置时与 schema 加载保持同一口径：有模板目录覆盖就标出覆盖，
/// 否则明确标出产品默认值。这样
/// 「证据说的是什么」与「实际选的是什么」会并排出现在同一行。
fn configured_e3d_version_label() -> String {
    match crate::options::configured_e3d_version() {
        Ok(Some(version)) => version,
        Ok(None)
            if std::env::var_os(crate::data_interface::direct_store::TEMPLATE_DIR_ENV)
                .is_some() =>
        {
            format!(
                "explicit({})",
                crate::data_interface::direct_store::TEMPLATE_DIR_ENV
            )
        }
        Ok(None) => format!(
            "{}(default)",
            crate::data_interface::direct_store::DEFAULT_E3D_VERSION
        ),
        Err(error) => format!("读取失败({error})"),
    }
}

/// e3d-io 探针读到的版本证据，压成一段 `key=value`。
///
/// 探针只会给到「哪个字段、什么原始值、会话页在哪」，从不给出版本结论——目前没有任何
/// 库字段被证明能分开 2.1 与 3.1。字段名照 e3d-io 的 [`e3d_io::VersionEvidenceSource`]。
fn version_evidence_summary(evidence: &e3d_io::DatabaseVersionEvidence) -> String {
    format!(
        "field={} raw_value={:?} raw_text={:?} session_page={:?}",
        evidence.source.field_name(),
        evidence.raw_value,
        evidence.raw_text,
        evidence.session_page
    )
}

/// 页 0 与所选 session 上的版本邻近事实。
///
/// 三项都只作排障：CRINFO 是创建工具，TMPLVN 是模板兼容版本，DAB tag 是该
/// session 的最后写入引擎。任何一项都不得在这里映射成 `e3d210/e3d31`。
fn header_diagnostics_summary(evidence: &e3d_io::DatabaseHeaderDiagnostics) -> String {
    format!(
        "header_crinfo={:?} header_tmplno={} header_tmplvn={} header_format={:?} \
         header_session_page={} header_session_number={} session_dab_tag={:?}",
        evidence.creation_info,
        evidence.template_type_name.as_deref().unwrap_or("unknown"),
        evidence.template_version,
        evidence.header_format,
        evidence.session_page.page,
        evidence.session_number,
        evidence.dabacon_version_tag
    )
}

fn read_header_diagnostics_summary(path: &std::path::Path) -> String {
    match e3d_io::database_header_diagnostics(path) {
        Ok(evidence) => header_diagnostics_summary(&evidence),
        Err(error) => format!("header_diagnostics_error={error}"),
    }
}

/// 增量摄入的唯一判定：**本期 MDB 声明的 DESI**。
///
/// 只剩两条判据：
///
/// 1. 别的项目的运行态系统库（SYST/COMM/MISC/GLB/GLOB）永远不进——这不是可配的口味，
///    dbnum 在 AVEVA 里只在项目内唯一，三个项目的 sys 库都是 8191，而本库的状态层
///    全部按裸 dbnum 做键，放进来就是三份数据抢同一行；
/// 2. [`UpdateScope::admits`]——SYS meta（SYST/DICT/COMM/MISC/GLB/GLOB）放行，因为 MDB 的成员
///    名单本身就存在这些库里；其余只认本 MDB 声明过的 DESI。
///
/// 从前这里还串着一道 `should_process_database`：类型白名单 + `only_sync_sys` +
/// `exclude_db_nums` + `manual_db_nums`。它们制造的是同一句「不在本期执行范围」下的
/// 两种成因——「MDB 里没有这个库」与「有人在配置里把它划掉了」在现场长得一模一样。
/// issue #10 卡的正是这个：7999 被 `manual_db_nums` 挡着，watcher 每 30 秒发现一次
/// 增量、每次都跳过，而模型树看起来只是「不更新」。范围现在只由 MDB 定，手写名单
/// 不再参与增量判定（`manual_db_nums` / `exclude_db_nums` 仍供全量模型生成与按需
/// 基线解析使用，见 legacy 基线解析模块与 `manual_update::baseline_sync_options`）。
pub(crate) fn in_scope_with(
    db_option: &DbOption,
    scope: &UpdateScope,
    project: &str,
    db_type: &str,
    db_num: u32,
) -> bool {
    // 一个 Surreal 库只服务一个主项目。别的项目的运行态系统库不属于本库的数据域
    // ——这不是「异常阻断」，是压根不在摄入范围内，两者不能混为一谈。
    if is_foreign_runtime_sys(db_option, project, db_type) {
        log::debug!(
            "忽略非主项目的运行态系统库: project={project} db_type={db_type} dbnum={db_num}"
        );
        return false;
    }
    // DESI/ISOD dbnums are only unique within an AVEVA project, while the
    // durable data/model tables are keyed by bare dbnum. Do not let a foreign
    // project's same-number design file enter the primary project's queue.
    if is_foreign_design_data(db_option, project, db_type) {
        log::debug!("忽略非主项目的设计库: project={project} db_type={db_type} dbnum={db_num}");
        return false;
    }
    // 监听限定与调试限定收窄的是 watcher **自己扫出来**的活。按 dbnum 点名的入口
    // （`UpdateScope::unrestricted`）不是扫出来的——调用方已经指定了要哪个库，这两道门
    // 再关着就只会把点名挡掉，而且报出来的还是「未找到 dbnum」（2026-09-15 现场：1112
    // 不在 `watch_dbnums` 名单里，`initialize_project_dbnum_baseline` 找不到它）。
    // 跨项目那两道过滤（上面）照旧：那不是口味，是数据域。
    if !scope.is_unrestricted() {
        if !watch_scope_admits(db_type, db_num) {
            return false;
        }
        if !debug_scope_admits(db_type, db_num) {
            return false;
        }
    }
    scope.admits(db_type, db_num)
}

/// 监听限定（`DbOption.toml` 的 `watch_dbnums` / `serve --watch-dbnum`）对这个库
/// 放不放行。
///
/// SYS meta 永不受限，理由与 [`debug_scope_admits`] 逐字相同：MDB 的成员名单就存在
/// SYST/DICT/COMM/MISC/GLB/GLOB 里，圈掉它们只会得到一个「什么都没发现」的假现场。
///
/// 排在调试限定**之前**：两道门都关着时，人该先听见能跨重启活下去的那一道
/// ——命令行参数进程一停就没了，配置里的名单能躺一个月（issue #10 就是这么来的）。
///
/// 没配置、没给开关时恒为 `true`，判定与本特性引入前逐位相同。
pub(crate) fn watch_scope_admits(db_type: &str, db_num: u32) -> bool {
    COLD_START_DB_TYPES.contains(&db_type) || watch_scope::admits(db_num)
}

/// 命令行调试限定（`--debug-dbnum`）对这个库放不放行。
///
/// SYS meta 永不受限：MDB 的成员名单就存在 SYST/DICT/COMM/MISC/GLB/GLOB 里，圈掉它们就解不出
/// 「目标库在不在范围内」，只会得到一个「什么都没发现」的假现场（计划
/// `2026-08-17-dbnum-increment-trace-plan.md` D3）。
///
/// 没给开关时恒为 `true`，判定与本特性引入前逐位相同——这条由
/// [`debug_scope::admits`] 的单测与本模块的
/// `an_unset_debug_scope_leaves_the_scope_verdict_untouched` 一起钉着。
pub(crate) fn debug_scope_admits(db_type: &str, db_num: u32) -> bool {
    COLD_START_DB_TYPES.contains(&db_type) || debug_scope::admits(db_num)
}

/// 「这个库为什么被跳过」的唯一分发点。
///
/// 监听限定、调试限定与 MDB 范围判定是三种成因，**必须给三种说法**。它们说同一
/// 句话正是 issue #10 的病灶：7999 被 `manual_db_nums` 划掉，日志与「MDB 里没这个
///库」一字不差，于是没人看得出是自己在配置里划的。
pub(crate) fn skip_reason(scope: &UpdateScope, db_type: &str, db_num: u32) -> String {
    if !watch_scope_admits(db_type, db_num) {
        return watch_scope::excluded_reason(db_num);
    }
    if !debug_scope_admits(db_type, db_num) {
        return debug_scope::excluded_reason(db_num);
    }
    out_of_scope_reason(scope, db_type, db_num)
}

/// 「这个库为什么被跳过」——说给盯着控制台的人听。
///
/// 光说「不在本期执行范围」是句同义反复：人接着要问的一定是「哪个 MDB、它到底
/// 声明了什么」。范围只由 MDB 定之后这个答案是确定的，那就把它直接写进日志。
pub(crate) fn out_of_scope_reason(scope: &UpdateScope, db_type: &str, db_num: u32) -> String {
    let declared = scope.declared_desi().count();
    let extra = scope.extra_dbnums().count();
    if db_type != "DESI" {
        return format!(
            "不在本期执行范围，跳过数据库: 类型={db_type}, 编号={db_num}\
             （参与类型为 Meta、CATA 与 MDB 声明的 DESI，{db_type} 不参与）"
        );
    }
    format!(
        "不在本期执行范围，跳过数据库: 类型={db_type}, 编号={db_num}\
         （MDB {} 的 CURD 里没有它，extra_element_dbnums 补充名单里也没有；\
         本期声明了 {declared} 个 DESI，补充 {extra} 个）",
        scope.mdb()
    )
}

/// 同一句范围告警只说一次。
///
/// 文件事件是定时轮询（默认 [`DEFAULT_WATCH_POLL_SECS`] 一轮，间隔越短这条越
/// 要紧），范围没解出来的话每一轮都会重算出同一句话；
/// 每轮都打等于把它埋进自己的噪声里。换了一句（比如 MDB 从「一条都没有」变成
/// 「有但 CURD 是空的」）就该重新说。
fn warn_scope_once(warning: &str) {
    use std::sync::Mutex;
    static LAST: Mutex<String> = Mutex::new(String::new());

    let mut last = match LAST.lock() {
        Ok(last) => last,
        Err(poisoned) => poisoned.into_inner(),
    };
    if *last == warning {
        return;
    }
    last.clear();
    last.push_str(warning);
    println!("{warning}");
}

impl IncrementInfo {
    /// 检查元素是否被修改
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素被修改返回true，否则返回false
    #[inline]
    pub fn is_modified(&self) -> bool {
        matches!(self.operation, EleOperation::Modified)
    }

    /// 检查元素是否被删除
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素被删除返回true，否则返回false
    #[inline]
    pub fn is_deleted(&self) -> bool {
        matches!(self.operation, EleOperation::Deleted)
    }

    /// 检查元素是否为新增
    ///
    /// # 返回值
    ///
    /// * `bool` - 如果元素是新增的返回true，否则返回false
    #[inline]
    pub fn is_added(&self) -> bool {
        matches!(self.operation, EleOperation::Add)
    }
}

/// MySQL批量处理的大小常量
const BATCH_SIZE: usize = 100;

/// 更新world transform的批量大小（较小，因为涉及复杂计算）
const TRANSFORM_BATCH_SIZE: usize = 50;

/// 查询inst_relate数据的批量大小（最小，避免查询超时）
const QUERY_BATCH_SIZE: usize = 20;

/// 只认监控目录的**直属**文件。
///
/// 「能被摄入的文件集」必须等于「能被监听到的文件集」：`async_watch` 注册的是
/// `RecursiveMode::NonRecursive`，子目录里的库文件收不到任何变更事件。摄入它们
/// 只会在库里留下一份此后永不更新、看起来却很新鲜的数据（B4）。需要覆盖某个
/// 子目录时，把它配成监控目录，而不是把遍历放深。
pub(crate) const INGEST_MAX_DEPTH: usize = 1;

/// PollWatcher 子集观察轮的默认间隔（秒），`AIOS_WATCH_POLL_SECS` 覆盖。
///
/// 这一层单独决定**发现延迟**，但它不是一个「每 N 秒一轮」的时钟：notify 8.0.0 的
/// poll 线程是**整轮 rescan 跑完之后**才 `recv_timeout(interval)`（`poll.rs` 里那句
/// TODO 说的正是 v7 曾想从 delay 里减掉扫描耗时、至今没减）。所以真实周期是
/// 「rescan 自身耗时 + rescan 被回调卡住的时间 + 本间隔」。
///
/// 想调小它之前先看清代价：rescan 对**每一个**变化 path 单独发一条事件、不合并，
/// 而每条候选事件今天都会换来一轮完整清单重扫。一次 SAVEWORK 碰 K 个库文件就是
/// K 轮。间隔调小不会改变 K，只会让同一次保存跨到更多轮 rescan 里去。
/// 决定负载的是「每次保存产生多少轮重扫」，不是「单轮重扫多快」——后者本地实测
/// 0.35~0.83s（442~524 个库），共享盘上没有实测。
///
/// 共享盘另有一道地板：Windows SMB 客户端默认缓存目录元数据约 10s。
const DEFAULT_WATCH_POLL_SECS: u64 = 30;

/// 周期对账整面重扫的默认间隔（秒），`AIOS_WATCH_RECONCILE_SECS` 覆盖，0 = 关闭。
///
/// 它是兜底而不是响应路径。数据批次第一次失败就停自动重跑
/// （`batch_worker::DATA_BATCH_PARK_AFTER`），调短这个间隔不会多给几次自动重试，
/// 只会让下一次重扫更早打出「本轮不自动重跑」。空闲轮 panic 仍按
/// `batch_worker::MAX_ATTEMPTS` 计轮次。
const DEFAULT_WATCH_RECONCILE_SECS: u64 = 300;

/// 两轮 watch 触发的完整重扫之间的最小间隔（秒），`AIOS_WATCH_MIN_SWEEP_GAP_SECS`
/// 覆盖，0 = 不限频。
///
/// 它治的是「一次保存 = K 轮重扫」：事件只把 [`WatchSweepGate`] 置脏，闸在最小
/// 间隔内不再开第二轮，间隔一到补**恰好一轮**。注意这是限频不是丢弃——闸内到达的
/// 变化留在 dirty 位上，一定会被后面那一轮接住（`take_due` 的语义就是这条）。
///
/// 与「事件只标脏、判定必须走完整清单」不冲突：闸只改什么时候调那条权威路径，
/// 不新增任何按事件的局部判定。
const DEFAULT_WATCH_MIN_SWEEP_GAP_SECS: u64 = 5;

/// watch 事件触发完整重扫的限频闸：首事件立刻开一轮，闸内的后续变化攒成一位脏，
/// 间隔一到补**恰好一轮**。
///
/// 为什么需要它：notify 8.0.0 的 `rescan` 对每个变化 path 单独发一条事件，
/// 事件之间没有任何合并，而每条候选事件今天都换来一轮完整清单重扫。一次 SAVEWORK
/// 碰 K 个库文件就是 K 轮背靠背的重扫，K 轮扫出来的还是同一份结论。
///
/// 为什么不能简单地「刚扫完 N 秒内直接丢掉事件」：闸内到达的那次变化完全可能是
/// **上一轮重扫之后**才发生的新保存，丢掉它就只能等下一次周期对账（默认 300s）。
/// 所以脏位只能被真正跑出去的那一轮清掉，不能被限频清掉——`take_due` 与
/// [`Self::wait_until_due`] 成对，后者负责让调用方一定会在闸开时再回来一次。
#[derive(Debug, Default)]
struct WatchSweepGate {
    dirty: bool,
    last_run: Option<Instant>,
}

/// 回调攒给事件循环的东西：变化过的候选路径与监控器自身报的错，**只用于日志**。
///
/// 为什么不在回调里直接 `println!`：回调是在 notify 的两把锁内同步执行的，而
/// `println!` 要拿 stdout 锁——输出被重定向到一个没人读的管道时它会阻塞，于是又凑
/// 出与旧 `block_on(send)` 同一类的死锁。这里换成一段没有任何 I/O 的短临界区。
///
/// 路径只喂日志这一条纪律是硬的：判定必须回到完整清单重扫（守卫测试
/// `every_scanner_gates_on_the_shared_candidate_predicate` 钉的就是这个）。两个上限
/// 是为了让一个疯狂 churn 的目录撑不大它。
#[derive(Debug, Default)]
struct WatchPendingNotes {
    paths: BTreeSet<PathBuf>,
    errors: Vec<String>,
}

impl WatchPendingNotes {
    const MAX_PATHS: usize = 64;
    const MAX_ERRORS: usize = 16;

    fn note_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a PathBuf>) {
        for path in paths {
            if self.paths.len() >= Self::MAX_PATHS {
                break;
            }
            self.paths.insert(path.clone());
        }
    }

    fn note_error(&mut self, error: String) {
        if self.errors.len() < Self::MAX_ERRORS {
            self.errors.push(error);
        }
    }
}

impl WatchSweepGate {
    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 欠着一轮且已过最小间隔时取走这次重扫资格（清脏、记时间）；否则返回 false
    /// 并**保留脏位**。
    fn take_due(&mut self, now: Instant, min_gap: std::time::Duration) -> bool {
        if !self.dirty {
            return false;
        }
        if let Some(last_run) = self.last_run
            && now.duration_since(last_run) < min_gap
        {
            return false;
        }
        self.dirty = false;
        self.last_run = Some(now);
        true
    }

    /// 还欠着一轮时，距离闸打开还要等多久（可以立刻开则是零）；不欠时为 `None`。
    ///
    /// 事件循环靠它排一个定时唤醒。少了这一步，最后一次变化会一直挂在脏位上，
    /// 直到下一条事件或下一拍对账才被顺带扫出去——那正是限频不该付的代价。
    fn wait_until_due(
        &self,
        now: Instant,
        min_gap: std::time::Duration,
    ) -> Option<std::time::Duration> {
        if !self.dirty {
            return None;
        }
        Some(match self.last_run {
            Some(last_run) => min_gap.saturating_sub(now.duration_since(last_run)),
            None => std::time::Duration::ZERO,
        })
    }
}

/// 一次保存/burst 的默认落定窗口（毫秒），`AIOS_WATCH_SETTLE_MS` 覆盖（限幅 `0..=2000`）。
///
/// E3D `SAVEWORK` 会在 ~200-500ms 内连续触碰二十多个库文件，落定后再从 `notes`
/// 排空合并，避免后续几份文件被 `min_sweep_gap`（5s）挡到下一轮。
const DEFAULT_WATCH_SETTLE_MS: u64 = 350;
const MAX_WATCH_SETTLE_MS: u64 = 2000;

/// 原生 OS 监控不可用且开启了 `watch_dbnums` 时，主动库头探测的默认间隔（秒）。
const DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS: u64 = 5;

/// 主动库头探测单轮最多探测的文件数（按活跃度排序截断，避免无边界 SMB 读）。
const MAX_HEADER_PROBE_PATHS: usize = 32;

/// 缺省关闭。只有显式真值才挂 OS 原生监控；口径与 `options::parse_bool_flag` 相同
/// （`1`/`true`/`yes`/`on` 为开，`0`/`false`/`no`/`off` 为关，空串和认不出的值都当关）。
fn parse_native_events_flag(raw: Option<&str>) -> bool {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            log::warn!(
                "[watch] 无法识别 AIOS_WATCH_NATIVE_EVENTS={trimmed:?}，保持默认关闭"
            );
            false
        }
    }
}

fn native_events_enabled() -> bool {
    parse_native_events_flag(std::env::var("AIOS_WATCH_NATIVE_EVENTS").ok().as_deref())
}

fn parse_watch_settle_ms(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.min(MAX_WATCH_SETTLE_MS))
        .unwrap_or(DEFAULT_WATCH_SETTLE_MS)
}

fn watch_settle_duration() -> std::time::Duration {
    std::time::Duration::from_millis(parse_watch_settle_ms(
        std::env::var("AIOS_WATCH_SETTLE_MS").ok().as_deref(),
    ))
}

fn parse_header_probe_secs(
    raw: Option<&str>,
    native_failed: bool,
    has_watch_dbnums: bool,
) -> u64 {
    if let Some(secs) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return secs;
    }
    if native_failed && has_watch_dbnums {
        DEFAULT_WATCH_HEADER_PROBE_FALLBACK_SECS
    } else {
        0
    }
}

fn resolve_header_probe_secs(native_failed: bool, has_watch_dbnums: bool) -> u64 {
    parse_header_probe_secs(
        std::env::var("AIOS_WATCH_HEADER_PROBE_SECS").ok().as_deref(),
        native_failed,
        has_watch_dbnums,
    )
}

fn watched_dir_key_set(dirs: &[PathBuf]) -> HashSet<String> {
    dirs.iter()
        .map(|dir| crate::data_interface::project_paths::path_key(dir))
        .collect()
}

fn is_watched_dir_path(path: &Path, watched_dir_keys: &HashSet<String>) -> bool {
    watched_dir_keys.contains(&crate::data_interface::project_paths::path_key(path))
}

/// 收包正在把这个库 rename 上位。监视先别入队，等窗口结束后的事件或轮询再拾取。
fn landing_window_blocks(path: &Path) -> bool {
    #[cfg(feature = "collab_relay")]
    {
        if crate::relay::landing::is_active(path) {
            log::debug!(
                "[watch] 落盘窗口进行中，跳过本次文件事件: {}",
                path.display()
            );
            return true;
        }
        return false;
    }
    #[cfg(not(feature = "collab_relay"))]
    {
        let _ = path;
        false
    }
}

fn handle_native_watch_event(
    res: notify::Result<notify::Event>,
    notes: &std::sync::Mutex<WatchPendingNotes>,
    signal_tx: &tokio::sync::mpsc::Sender<()>,
    watched_dir_keys: Option<&std::sync::RwLock<HashSet<String>>>,
) {
    let mut pending = notes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let event = match res {
        Ok(event) => event,
        Err(error) => {
            pending.note_error(format!("{error:?}"));
            drop(pending);
            let _ = signal_tx.try_send(());
            return;
        }
    };
    let data_changed = matches!(
        event.kind,
        notify::EventKind::Create(_)
            | notify::EventKind::Modify(_)
            | notify::EventKind::Remove(_)
    );
    if !data_changed {
        return;
    }
    let watched_guard = watched_dir_keys.and_then(|lock| lock.read().ok());
    let mut candidates = event.paths.iter().filter(|path| {
        is_candidate_db_file(path)
            && !watched_guard
                .as_ref()
                .is_some_and(|keys| is_watched_dir_path(path, keys))
            && !landing_window_blocks(path)
    });
    let Some(first) = candidates.next() else {
        return;
    };
    pending.note_paths(std::iter::once(first).chain(candidates));
    drop(pending);
    let _ = signal_tx.try_send(());
}

fn build_native_watcher(
    signal_tx: tokio::sync::mpsc::Sender<()>,
    notes: Arc<std::sync::Mutex<WatchPendingNotes>>,
) -> notify::Result<RecommendedWatcher> {
    build_native_watcher_with_watched_dirs(signal_tx, notes, None)
}

fn build_native_watcher_with_watched_dirs(
    signal_tx: tokio::sync::mpsc::Sender<()>,
    notes: Arc<std::sync::Mutex<WatchPendingNotes>>,
    watched_dir_keys: Option<Arc<std::sync::RwLock<HashSet<String>>>>,
) -> notify::Result<RecommendedWatcher> {
    RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            handle_native_watch_event(res, &notes, &signal_tx, watched_dir_keys.as_deref());
        },
        Config::default(),
    )
}

/// 先排空 `signal_rx`，再锁 `notes` 取走已到达的路径与报错。
///
/// 生产者永远按「先写 `notes`、再 `try_send(())`」的顺序发布事件：
/// - 在 `notes.lock()` 之前完成的发布一定被本次 `mem::take` 拿走；
/// - 在 `notes.lock()` 之后完成的发布一定会在 `try_recv()` 清空之后再打进 `signal_tx`，
///   从而保证下一次循环必定被唤醒，零事件丢失。
fn drain_watch_signals_and_notes(
    signal_rx: &mut tokio::sync::mpsc::Receiver<()>,
    notes: &std::sync::Mutex<WatchPendingNotes>,
) -> WatchPendingNotes {
    while signal_rx.try_recv().is_ok() {}
    std::mem::take(&mut *notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

#[derive(Debug, Clone)]
struct CachedProbeCandidate {
    db_type: String,
    db_no: u32,
    in_scope: bool,
    sesno: Option<u32>,
    rev: u64,
}

#[derive(Debug, Default)]
struct ProbeCandidatesRegistry {
    initialized: bool,
    revision: u64,
    entries: BTreeMap<PathBuf, CachedProbeCandidate>,
}

static LAST_PROBE_CANDIDATES: std::sync::Mutex<ProbeCandidatesRegistry> =
    std::sync::Mutex::new(ProbeCandidatesRegistry {
        initialized: false,
        revision: 0,
        entries: BTreeMap::new(),
    });

fn refresh_probe_candidates(
    db_option: &DbOption,
    scope: &UpdateScope,
    dir_facts: &[DirSweepFacts],
    extract_parents: &HashSet<PathBuf>,
    prefetched_sesnos: &PrefetchedSesnos,
    full_surface: bool,
) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.initialized = true;
    reg.revision += 1;
    let rev = reg.revision;
    if full_surface {
        reg.entries.clear();
    } else {
        reg.entries.retain(|path, _| {
            !dir_facts
                .iter()
                .any(|dir| path_starts_with(path, &dir.watch_dir))
        });
    }
    for dir in dir_facts {
        let project = owning_project_of(db_option, &dir.watch_dir);
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                continue;
            };
            if extract_parents.contains(&cand.path) {
                continue;
            }
            let in_scope = in_scope_with(db_option, scope, &project, &info.db_type, info.db_no);
            let sesno = prefetched_sesnos
                .get(&cand.path)
                .and_then(|res| res.as_ref().ok().copied());
            reg.entries.insert(
                cand.path.clone(),
                CachedProbeCandidate {
                    db_type: info.db_type.clone(),
                    db_no: info.db_no,
                    in_scope,
                    sesno,
                    rev,
                },
            );
        }
    }
}

fn seed_probe_candidates_from_facts(dir_facts: &[DirSweepFacts]) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.initialized = true;
    reg.revision += 1;
    let rev = reg.revision;
    for dir in dir_facts {
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                continue;
            };
            let in_scope = watch_scope_admits(&info.db_type, info.db_no);
            reg.entries
                .entry(cand.path.clone())
                .or_insert_with(|| CachedProbeCandidate {
                    db_type: info.db_type.clone(),
                    db_no: info.db_no,
                    in_scope,
                    sesno: None,
                    rev,
                });
        }
    }
}

fn update_probe_candidate_sesno(path: &Path, sesno: u32) {
    let mut reg = LAST_PROBE_CANDIDATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reg.revision += 1;
    let rev = reg.revision;
    if let Some(entry) = reg.entries.get_mut(path) {
        entry.sesno = Some(sesno);
        entry.rev = rev;
    }
}

fn select_header_probe_targets(
    candidates: &BTreeMap<PathBuf, CachedProbeCandidate>,
    poll_dirs: &[PathBuf],
    max_paths: usize,
) -> Vec<(PathBuf, Option<u32>, u64)> {
    if poll_dirs.is_empty() || max_paths == 0 {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, &PathBuf, Option<u32>, u64)> = candidates
        .iter()
        .filter(|(path, cand)| {
            poll_dirs.iter().any(|dir| path_starts_with(path, dir))
                && watch_scope_admits(&cand.db_type, cand.db_no)
                && (cand.in_scope || cand.db_type.eq_ignore_ascii_case("CATA"))
        })
        .map(|(path, cand)| {
            let tier = if cand.in_scope
                && (cand.db_type.eq_ignore_ascii_case("DESI")
                    || cand.db_type.eq_ignore_ascii_case("ISOD"))
            {
                0
            } else if cand.in_scope {
                1
            } else {
                2
            };
            (tier, path, cand.sesno, cand.rev)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    ranked
        .into_iter()
        .take(max_paths)
        .map(|(_, path, sesno, rev)| (path.clone(), sesno, rev))
        .collect()
}

#[derive(Debug, Default)]
struct HeaderProbeState {
    last_sesnos: HashMap<PathBuf, (u32, u64)>,
}

impl HeaderProbeState {
    fn sync_from_cached(&mut self, path: &Path, sesno: u32, rev: u64) {
        match self.last_sesnos.get_mut(path) {
            Some((known_sesno, known_rev)) if rev > *known_rev => {
                *known_sesno = sesno;
                *known_rev = rev;
            }
            Some(_) => {}
            None => {
                self.last_sesnos.insert(path.to_path_buf(), (sesno, rev));
            }
        }
    }

    fn apply_probe_results(
        &mut self,
        results: Vec<(PathBuf, Result<u32, String>)>,
    ) -> Vec<PathBuf> {
        let mut changed = Vec::new();
        for (path, res) in results {
            let Ok(current) = res else {
                continue;
            };
            match self.last_sesnos.get_mut(&path) {
                Some((prev, _)) if *prev != current => {
                    *prev = current;
                    changed.push(path);
                }
                Some(_) => {}
                None => {
                    self.last_sesnos.insert(path, (current, 0));
                }
            }
        }
        changed.sort();
        changed
    }
}

/// 同一个**项目**里出现两次的 dbnum。
///
/// 键必须带归属项目：不同项目各自的 sys 库（amssys / acpsys / zdjsys）天然共用
/// dbnum=8191，只按 dbnum 判重会把三个正常的库一起阻断。防人手副本
/// （`ams1112_0001 copy`）靠的是「同项目内同号」，不受影响。
pub(crate) fn duplicate_dbnums(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
) -> HashSet<(String, u32)> {
    crate::data_interface::extract_family::collapse_extract_families(entries).duplicate_keys
}

/// 监控目录里落在 `project_dir` 下的那些。
///
/// 比较走 [`path_starts_with`] 而不是 `Path::starts_with`：后者逐段区分大小写，
/// 而 Windows 上 `D:/AVEVA/...ZDJ` 与 `d:\aveva\...zdj` 是同一个目录。判错的后果
/// 是手动侧「一个候选都没有」，自动侧却在监听同一个目录——两条路径就此分家。
fn dirs_under(watch_dirs: &[PathBuf], project_dir: &std::path::Path) -> Vec<PathBuf> {
    watch_dirs
        .iter()
        .filter(|dir| path_starts_with(dir, project_dir))
        .cloned()
        .collect()
}

/// 闭包里已经解析出来、监控清单里却还没有的库目录。
///
/// 比较走 `path_identity`，与 `record_discovered_watch_dirs` 判「没见过」同一口径：
/// 这里说缺、那边却登记不进去的话，重挂轮的健康闸就会每拍都放行、每拍都重扫搜索根。
/// `path_identity` 会 `canonicalize`，调用方要放在阻塞线程里。
fn dirs_not_in_watch_list(plan_dirs: &[PathBuf], watch_dirs: &[PathBuf]) -> Vec<PathBuf> {
    use crate::data_interface::project_paths::path_identity;

    let listed: HashSet<String> = watch_dirs.iter().map(|dir| path_identity(dir)).collect();
    plan_dirs
        .iter()
        .filter(|dir| !listed.contains(&path_identity(dir)))
        .cloned()
        .collect()
}

/// `poll_watch_dirs` 的纯函数版：`dirs` 里落在任一 `prefixes` 前缀下的那些。
/// 前缀为空表 = 不收窄，原样返回。口径与 [`path_starts_with`] 一致（字面归一、
/// Windows 大小写不敏感），不碰文件系统。
fn hot_dirs_among(watch_dirs: &[PathBuf], prefixes: &[PathBuf]) -> Vec<PathBuf> {
    if prefixes.is_empty() {
        return watch_dirs.to_vec();
    }
    watch_dirs
        .iter()
        .filter(|dir| {
            prefixes
                .iter()
                .any(|prefix| path_starts_with(dir, prefix))
        })
        .cloned()
        .collect()
}

/// `prefixes` 里一个监控目录都没命中的那些（口径同 [`hot_dirs_among`]）。
///
/// 收窄配置最典型的失效形态是**部分失效**：写对了三条、第四条拼错（盘符大小写、
/// 尾部分隔符、`*000` 写成了 `000`）。那时 `hot` 非空，一切照常工作，只是漏掉的那个
/// 目录一直在全量轮询里陪跑——不报错，只变慢，而慢很难归因到一个前缀的拼写。
/// 这个函数把「哪几条没生效」挑出来，告警才有内容可说。
fn unmatched_prefixes(watch_dirs: &[PathBuf], prefixes: &[PathBuf]) -> Vec<PathBuf> {
    prefixes
        .iter()
        .filter(|prefix| {
            !watch_dirs
                .iter()
                .any(|dir| path_starts_with(dir, prefix))
        })
        .cloned()
        .collect()
}

/// 热目录告警的按前缀去重（GitHub #160）。
///
/// `poll_watch_dirs` 每 `AIOS_WATCH_POLL_SECS`（默认 30s）跑一次，不去重的话一条
/// 写错的前缀一天刷 2880 行，日志里真正的新信息被淹掉。键用
/// [`crate::data_interface::project_paths::path_key`]（字面归一 + Windows 大小写
/// 不敏感），同一个前缀只报一次；进程内不重置——配置是环境变量，改它必然重启。
///
/// 走 `log::warn!` + `eprintln!` 双打：只有 log 的话现场控制台看不见退化已经发生
/// （与 [`crate::data_interface::project_paths::warn_unattributed_once`] 同一条纪律）。
/// 返回这一轮真正新报出来的条数，0 = 全都被去重挡掉（用例据此钉「同一条只报一次」）。
fn warn_hot_dirs_once(headline: &str, subjects: &[PathBuf], prefixes: &[PathBuf]) -> usize {
    static WARNED_HOT_MISS: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    let warned = WARNED_HOT_MISS.get_or_init(|| std::sync::Mutex::new(HashSet::new()));
    let Ok(mut warned) = warned.lock() else {
        return 0;
    };
    let fresh: Vec<String> = subjects
        .iter()
        .filter(|path| warned.insert(crate::data_interface::project_paths::path_key(path)))
        .map(|path| path.display().to_string())
        .collect();
    if fresh.is_empty() {
        return 0;
    }
    let msg = format!(
        "[watch] {headline}：{}（AIOS_WATCH_HOT_DIRS={:?}；同一条只报一次）",
        fresh.join("、"),
        prefixes
            .iter()
            .map(|prefix| prefix.display().to_string())
            .collect::<Vec<_>>()
    );
    log::warn!("{msg}");
    eprintln!("{msg}");
    fresh.len()
}

/// 头 60 字节读不到、或不是 dabacon 描述符页，都是 `None`（`DbBasicInfo::read` 的口径）。
fn try_parse_db_basic_info(path: &std::path::Path) -> Option<DbBasicInfo> {
    DbBasicInfo::read(path)
}

const MAX_CANDIDATE_BASIC_INFO_CACHE_ENTRIES: usize = 8192;

static CANDIDATE_BASIC_INFO_CACHE: std::sync::LazyLock<
    dashmap::DashMap<String, (u64, std::time::SystemTime, DbBasicInfo)>,
> = std::sync::LazyLock::new(dashmap::DashMap::new);

fn clear_candidate_basic_info_cache() {
    CANDIDATE_BASIC_INFO_CACHE.clear();
}

fn record_candidate_basic_info(
    path: &Path,
    file_size: u64,
    modified: Option<std::time::SystemTime>,
    info: Option<&DbBasicInfo>,
) {
    let key = crate::data_interface::project_paths::path_key(path);
    if file_size > 0
        && let Some(modified) = modified
        && let Some(info) = info
    {
        if CANDIDATE_BASIC_INFO_CACHE.len() >= MAX_CANDIDATE_BASIC_INFO_CACHE_ENTRIES {
            CANDIDATE_BASIC_INFO_CACHE.clear();
        }
        CANDIDATE_BASIC_INFO_CACHE.insert(key, (file_size, modified, info.clone()));
    } else {
        CANDIDATE_BASIC_INFO_CACHE.remove(&key);
    }
}

fn cached_db_basic_info_with<F>(
    path: &Path,
    file_size: u64,
    modified: Option<std::time::SystemTime>,
    parse_header: F,
) -> Option<DbBasicInfo>
where
    F: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    let key = crate::data_interface::project_paths::path_key(path);
    if file_size > 0
        && let Some(modified) = modified
    {
        if let Some(hit) = CANDIDATE_BASIC_INFO_CACHE.get(&key)
            && hit.0 == file_size
            && hit.1 == modified
        {
            return Some(hit.2.clone());
        }
        let parsed = parse_header(path);
        record_candidate_basic_info(path, file_size, Some(modified), parsed.as_ref());
        return parsed;
    }
    CANDIDATE_BASIC_INFO_CACHE.remove(&key);
    parse_header(path)
}

#[derive(Debug)]
struct RefreshedHeaderAndSesno {
    info: Option<DbBasicInfo>,
    file_size: u64,
    modified_ms: Option<u128>,
    sesno: Result<u32, String>,
}

fn resolve_changed_file_header_and_sesno_with<FRead, FBasic>(
    path: &Path,
    fallback_file_size: u64,
    fallback_modified_ms: Option<u128>,
    read_header_and_sesno: FRead,
    parse_basic_info: FBasic,
) -> RefreshedHeaderAndSesno
where
    FRead: FnOnce(&Path) -> Result<(DbBasicInfo, u32), String>,
    FBasic: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    match read_header_and_sesno(path) {
        Ok((fresh_info, sesno)) => {
            let (file_size, modified, modified_ms) = fs::metadata(path)
                .map(|m| {
                    (
                        m.len(),
                        m.modified().ok(),
                        crate::data_interface::cata_closure::metadata_modified_ms(&m),
                    )
                })
                .unwrap_or((fallback_file_size, None, fallback_modified_ms));
            record_candidate_basic_info(path, file_size, modified, Some(&fresh_info));
            RefreshedHeaderAndSesno {
                info: Some(fresh_info),
                file_size,
                modified_ms,
                sesno: Ok(sesno),
            }
        }
        Err(err) => {
            let fresh_info = parse_basic_info(path);
            if fresh_info.is_none() {
                CANDIDATE_BASIC_INFO_CACHE
                    .remove(&crate::data_interface::project_paths::path_key(path));
            }
            RefreshedHeaderAndSesno {
                info: fresh_info,
                file_size: fallback_file_size,
                modified_ms: fallback_modified_ms,
                sesno: Err(err),
            }
        }
    }
}

fn sys_meta_escalation_detail(
    state: Option<&crate::data_interface::dbnum_state::DbnumState>,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    sesno: Option<&Result<u32, String>>,
) -> String {
    match (sesno, state) {
        (Some(Err(err)), _) => format!("sesno_err={err}"),
        (None, _) => "sesno=none".to_string(),
        (Some(Ok(_)), None) => "watermark=missing".to_string(),
        (Some(Ok(file_latest_sesno)), Some(state)) => {
            let mut reasons = Vec::new();
            let stored = PathBuf::from(&state.file_path);
            if crate::data_interface::project_paths::path_key(&stored)
                != crate::data_interface::project_paths::path_key(path)
            {
                reasons.push(format!("path={}->{}", stored.display(), path.display()));
            }
            if !state.owner_project.trim().is_empty()
                && !state.owner_project.trim().eq_ignore_ascii_case(project.trim())
            {
                reasons.push(format!("project={}->{}", state.owner_project, project));
            }
            if !state.db_type.eq_ignore_ascii_case(db_type) {
                reasons.push(format!("type={}->{}", state.db_type, db_type));
            }
            if state.file_size != file_size {
                reasons.push(format!("size={}->{}", state.file_size, file_size));
            }
            if state.file_latest_sesno != *file_latest_sesno as i32
                || state.applied_sesno != *file_latest_sesno as i32
            {
                reasons.push(format!(
                    "sesno=applied:{}/observed:{}->file:{}",
                    state.applied_sesno, state.file_latest_sesno, file_latest_sesno
                ));
            }
            if reasons.is_empty() {
                "state_mismatch".to_string()
            } else {
                reasons.join(", ")
            }
        }
    }
}

/// 快道单文件预取：单次 `fs::metadata` 判定类型并取文件戳，目录条目（例如监控目录
/// `*000` 本体触发的 OS 事件）直接忽略返回 `None`，避免误当成「读不到库文件头」而
/// 升格整面重扫；已删除/不可达文件仍返回 `Some(info: None)` 交给快道升格裁决。
/// 普通文件命中 `(file_size, modified)` 缓存时跳过 `File::open` 60 字节头读。
fn prefetch_changed_file_with<F>(path: PathBuf, parse_header: F) -> Option<FetchedChangedFile>
where
    F: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    let Ok(meta) = fs::metadata(&path) else {
        CANDIDATE_BASIC_INFO_CACHE.remove(&crate::data_interface::project_paths::path_key(&path));
        return Some(FetchedChangedFile {
            path,
            file_size: 0,
            modified_ms: None,
            info: None,
            sesno: None,
        });
    };
    if meta.is_dir() {
        return None;
    }
    if !meta.is_file() {
        return Some(FetchedChangedFile {
            path,
            file_size: 0,
            modified_ms: None,
            info: None,
            sesno: None,
        });
    }
    let file_size = meta.len();
    let modified = meta.modified().ok();
    let modified_ms = crate::data_interface::cata_closure::metadata_modified_ms(&meta);
    let info = cached_db_basic_info_with(&path, file_size, modified, parse_header);
    Some(FetchedChangedFile {
        path,
        file_size,
        modified_ms,
        info,
        sesno: None,
    })
}

/// `IncrementManager::owning_project` 的纯函数版：不挂 `self`，blocking 线程池里
/// 的目录扫描也能用它（远程共享盘上枚举与读头都是 SMB 往返，不能睡在 async
/// worker 上做）。
fn owning_project_of(db_option: &DbOption, path: &std::path::Path) -> String {
    crate::data_interface::project_paths::project_of_path(path).unwrap_or_else(|| {
        let fallback = db_option.project_name.clone();
        crate::data_interface::project_paths::warn_unattributed_once(path, &fallback);
        fallback
    })
}

/// 枚举监控目录、收集候选文件并**并发**读基础头，在纯内存中归并出 DICT/CATA 清单。
/// 仅供 [`AiosDBManager::catalogue_manifest_for_dirs`] 与 `sweep_dirs` 共用同一份 `dir_facts`。
fn catalogue_manifest_from_facts(
    db_option: &DbOption,
    dir_facts: &[DirSweepFacts],
) -> (
    HashSet<PathBuf>,
    Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
    Vec<String>,
    Vec<(String, u32, PathBuf)>,
    Vec<(String, u32, String, PathBuf)>,
) {
    let closure_projects = crate::data_interface::project_paths::project_names(db_option);
    let project_priority = crate::options::catalogue_project_priority();
    catalogue_manifest_from_facts_with(db_option, dir_facts, &closure_projects, &project_priority)
}

fn catalogue_manifest_from_facts_with(
    db_option: &DbOption,
    dir_facts: &[DirSweepFacts],
    closure_projects: &[String],
    project_priority: &[String],
) -> (
    HashSet<PathBuf>,
    Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
    Vec<String>,
    Vec<(String, u32, PathBuf)>,
    Vec<(String, u32, String, PathBuf)>,
) {
    use crate::data_interface::initialization_phase::{
        CatalogueCandidate, DataPhase, PhaseBlocker, select_catalogue_candidates,
    };

    let mut by_type: HashMap<&'static str, Vec<CatalogueCandidate>> = HashMap::new();
    let mut blockers = Vec::new();
    let mut shadowed = Vec::new();
    let mut dependency_identities = Vec::new();
    for dir in dir_facts {
        for error in &dir.walk_errors {
            blockers.push(PhaseBlocker::new(
                DataPhase::Meta,
                format!("目录清单不可读 {}: {error}", dir.watch_dir.display()),
            ));
        }
        let project = owning_project_of(db_option, &dir.watch_dir);
        for cand in &dir.candidates {
            let Some(info) = &cand.info else {
                // 已知必备数据库认得出库号，只挡它自己；未知身份的才退成无库号阻断。
                let blocker = PhaseBlocker::new(
                    DataPhase::Meta,
                    format!("候选数据库头不可读: {}", cand.path.display()),
                );
                let blocker = if let Some(known) =
                    crate::data_interface::essential_data::known_at(&cand.path)
                {
                    blocker.scoped_to(known.dbnum).with_project(project.clone())
                } else {
                    blocker
                };
                blockers.push(blocker);
                continue;
            };
            dependency_identities.push((
                project.clone(),
                info.db_no,
                info.db_type.clone(),
                cand.path.clone(),
            ));
            let db_type = if info.db_type.eq_ignore_ascii_case("DICT") {
                "DICT"
            } else if info.db_type.eq_ignore_ascii_case("CATA") {
                "CATA"
            } else {
                continue;
            };
            by_type
                .entry(db_type)
                .or_default()
                .push(CatalogueCandidate {
                    project: project.clone(),
                    dbnum: info.db_no,
                    path: cand.path.clone(),
                });
        }
    }

    let identity_by_path = dependency_identities
        .into_iter()
        .map(|entry| (entry.3.clone(), entry))
        .collect::<HashMap<_, _>>();
    let identity_families = crate::data_interface::extract_family::collapse_extract_families(
        identity_by_path
            .values()
            .map(|(project, dbnum, _, path)| (project.clone(), *dbnum, path.clone())),
    );
    let dependency_identities = identity_families
        .selected
        .into_iter()
        .filter_map(|selected| identity_by_path.get(&selected.leaf_path).cloned())
        .collect::<Vec<_>>();

    let mut selected = HashSet::new();
    let mut cata_dependencies = Vec::new();
    // 选主的项目集合是 MDB 闭包（ADR-078），不再是人手勾的 `included_projects`。
    for (db_type, phase) in [("DICT", DataPhase::Meta), ("CATA", DataPhase::Catalogue)] {
        let result = select_catalogue_candidates(
            by_type.remove(db_type).unwrap_or_default(),
            closure_projects,
            project_priority,
        );
        if result.blockers.is_empty() {
            selected.extend(
                result
                    .selected
                    .iter()
                    .map(|candidate| candidate.path.clone()),
            );
            if db_type == "CATA" {
                cata_dependencies.extend(result.selected.iter().map(|candidate| {
                    (
                        candidate.project.clone(),
                        candidate.dbnum,
                        candidate.path.clone(),
                    )
                }));
            }
        }
        for candidate in result.shadowed {
            shadowed.push(format!(
                "{db_type}:{}:{}:{}",
                candidate.dbnum,
                candidate.project,
                candidate.path.display()
            ));
            sweep_log::note(format!(
                "[manifest] {db_type} dbnum={} 的 {} 被项目优先级遮蔽: {}",
                candidate.dbnum,
                candidate.project,
                candidate.path.display()
            ));
        }
        blockers.extend(
            result
                .blockers
                .into_iter()
                .map(|blocker| blocker.into_phase(phase)),
        );
    }
    (
        selected,
        blockers,
        shadowed,
        cata_dependencies,
        dependency_identities,
    )
}

/// 纯内存中按已解析的 `dir_facts` 归并抽取家族，不再重走目录枚举与读头。
fn collapse_extract_families_from_facts<'a>(
    db_option: &DbOption,
    dir_facts: impl IntoIterator<Item = &'a DirSweepFacts>,
) -> crate::data_interface::extract_family::CollapseResult {
    crate::data_interface::extract_family::collapse_extract_families(
        dir_facts.into_iter().flat_map(|dir| {
            let project = owning_project_of(db_option, &dir.watch_dir);
            dir.candidates.iter().filter_map(move |cand| {
                let info = cand.info.as_ref()?;
                Some((project.clone(), info.db_no, cand.path.clone()))
            })
        }),
    )
}

/// 文件事件快道的裁决：处理完了，或某份文件落在快道答不了的形状上、升格整面重扫。
enum DirtySweepVerdict {
    /// 变了的文件都过了一遍管线（含跳过/阻断），本轮事件消化完。
    Done,
    /// 快道答不了的形状（SYS meta / 同批同号 / 身份冲突 / 读不到头 / 无家族判决）：
    /// 原因随行，调用方升格为整面重扫——它才是那个看全集的裁决者。
    Escalate(String),
}

/// 一轮 sweep 的候选文件事实：路径 + 主干名 + 文件大小 + 修改时间戳 + 基础头信息。
struct SweepCandidate {
    path: PathBuf,
    file_name: String,
    file_size: u64,
    modified_ms: Option<u128>,
    info: Option<DbBasicInfo>,
}

/// 一个监控目录的事实：候选条目 + 枚举时读不动的条目。
struct DirSweepFacts {
    watch_dir: PathBuf,
    candidates: Vec<SweepCandidate>,
    walk_errors: Vec<String>,
}

/// 远端文件 I/O 并发闸：SMB/WAN 上几百个 spawn_blocking 同时 open 会把服务端
/// 会话或客户端重定向器打满，表现为读全体挂起、blocking 线程与 async worker
/// 一起停摆（/health 整体无应答）。permit 在 async 侧排队——等待不占 worker
/// 也不占 blocking 线程，只有真正跑文件 I/O 的那 N 个任务在 SMB 上。
/// 许可数可用 `AIOS_REMOTE_IO_PERMITS` 调（默认 16）。
fn remote_io_permits() -> Arc<tokio::sync::Semaphore> {
    static PERMITS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    PERMITS
        .get_or_init(|| {
            let permits = std::env::var("AIOS_REMOTE_IO_PERMITS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(16)
                .max(1);
            Arc::new(tokio::sync::Semaphore::new(permits))
        })
        .clone()
}

/// 在远端 I/O 闸内跑一段同步文件操作：先占 permit（async 侧排队），再进
/// blocking 池执行，permit 随 guard 离开作用域归还。
pub(crate) async fn remote_io<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permits = remote_io_permits();
    // 闸从不关闭，acquire_owned 只会因关闭失败——不会发生。
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
    match result {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// 与 [`remote_io`] 共用同一把远端 I/O 并发闸，但 blocking 线程异常退出时
/// 返回 `Err` 而不是在 async 侧 `resume_unwind`——给「枚举/扫盘失败时整轮返回错误、
/// 不装空清单也不刷新判决缓存」的调用方使用（GitHub #167）。
async fn try_remote_io<T, F>(work: F) -> anyhow::Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permits = remote_io_permits();
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
    result.map_err(|error| anyhow::anyhow!("远端 I/O 阻塞线程异常退出: {error}"))
}

#[cfg(test)]
static TEST_FORCE_DIR_SWEEP_PANIC_DIR: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
static TEST_FORCE_HEADER_READ_PANIC_PATH: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
static TEST_OVERRIDE_SWEEP_SCOPE: std::sync::Mutex<Option<(String, UpdateScope)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn take_test_dir_sweep_panic(dirs: &[PathBuf]) -> bool {
    let mut slot = TEST_FORCE_DIR_SWEEP_PANIC_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|target| dirs.iter().any(|dir| dir == target))
    {
        *slot = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
fn take_test_header_read_panic(path: &Path) -> bool {
    let mut slot = TEST_FORCE_HEADER_READ_PANIC_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.as_ref().is_some_and(|target| target == path) {
        *slot = None;
        true
    } else {
        false
    }
}

/// 枚举监控目录、收集候选文件并**并发**读基础头与文件大小——整个收集是同步文件 I/O，
/// 在 blocking 池里做；逐文件读头与一次 `metadata()` 用 join_all 并发（排序在内存中
/// 按文件大小降序，大文件优先，不在 `WalkDir::sort_by` 期间重复调 `metadata()`）。
/// 远程共享盘上这一步是整轮 sweep 最贵的部分，并发度由 `remote_io_permits` 封顶。
///
/// 线程异常退出时**上浮错误**，不再降级成空候选：空候选与「这些目录里确实一个库都
/// 没有」长得一模一样，重扫会据此装一份空清单、宣告 `data_ready`，把整片库的阻断
/// 一起抹掉（GitHub #167 同一族）。调用方各自决定降级方式。
async fn collect_dir_sweep_facts(
    watch_dirs: &[PathBuf],
    origin: &str,
) -> anyhow::Result<Vec<DirSweepFacts>> {
    let dirs = watch_dirs.to_vec();
    let origin_owned = origin.to_string();
    let mut facts = match tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if take_test_dir_sweep_panic(&dirs) {
            panic!("injected blocking dir enumeration panic for test");
        }
        dirs.into_iter()
            .map(|watch_dir| {
                let mut candidates = Vec::new();
                let mut walk_errors = Vec::new();
                for entry in WalkDir::new(&watch_dir).max_depth(INGEST_MAX_DEPTH) {
                    let dir_entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            walk_errors.push(format!("{error}"));
                            continue;
                        }
                    };
                    let file_type = dir_entry.file_type();
                    let path = dir_entry.path();
                    if file_type.is_dir() || (file_type.is_symlink() && path.is_dir()) {
                        continue;
                    }
                    if !is_candidate_db_file(path) {
                        continue;
                    }
                    let Some(file_name) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                    else {
                        println!(
                            "[{origin_owned}] 跳过无法解析文件名的条目: {}",
                            path.display()
                        );
                        continue;
                    };
                    candidates.push(SweepCandidate {
                        path: path.to_path_buf(),
                        file_name,
                        file_size: 0,
                        modified_ms: None,
                        info: None,
                    });
                }
                DirSweepFacts {
                    watch_dir,
                    candidates,
                    walk_errors,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    {
        Ok(facts) => facts,
        Err(error) => {
            anyhow::bail!("目录枚举线程异常退出（{origin}）: {error}");
        }
    };
    // 并发读头 + 单次 metadata：每个文件一个 try_remote_io future（permit 排队 + blocking 执行），
    // SMB 并发度由闸封顶；任一阻塞读头线程异常退出时整轮返回错误，不降级成空清单。
    let mut handles = Vec::new();
    for dir in &facts {
        for candidate in &dir.candidates {
            let path = candidate.path.clone();
            handles.push(try_remote_io(move || {
                #[cfg(test)]
                if take_test_header_read_panic(&path) {
                    panic!("injected blocking header read panic for test");
                }
                // 权威整扫永远真读磁盘 60 字节基础头，不因 SMB 10s 元数据缓存跳过；
                // 顺便刷新快道缓存，使随后的文件事件快道热启动。
                let info = try_parse_db_basic_info(&path);
                let (file_size, modified, modified_ms) = if info.is_some() {
                    fs::metadata(&path)
                        .map(|m| {
                            (
                                m.len(),
                                m.modified().ok(),
                                crate::data_interface::cata_closure::metadata_modified_ms(&m),
                            )
                        })
                        .unwrap_or((0, None, None))
                } else {
                    (0, None, None)
                };
                record_candidate_basic_info(&path, file_size, modified, info.as_ref());
                (file_size, modified_ms, info)
            }));
        }
    }
    let mut results = futures::future::join_all(handles).await.into_iter();
    for dir in &mut facts {
        for candidate in &mut dir.candidates {
            if let Some(res) = results.next() {
                let (file_size, modified_ms, info) = res.map_err(|error| {
                    anyhow::anyhow!("目录文件头读取线程异常退出（{origin}）: {error:#}")
                })?;
                candidate.file_size = file_size;
                candidate.modified_ms = modified_ms;
                candidate.info = info;
            }
        }
        // 大文件优先，与原遍历序一致，且在内存中排序、零额外 stat。
        dir.candidates.sort_by(|a, b| b.file_size.cmp(&a.file_size));
    }
    Ok(facts)
}

/// 预取的最新会话号表：键是文件路径，值是 `latest_sesno` 结果（错误串化，
/// `anyhow::Error` 不可 Clone）。主循环三个读头点（遮蔽 CATA、选中 CATA、入围
/// 设计库）在循环外一次并发读完，不再逐个串行等 SMB 往返。
type PrefetchedSesnos = HashMap<PathBuf, Result<u32, String>>;

async fn prefetch_latest_sesnos(paths: Vec<PathBuf>) -> PrefetchedSesnos {
    let handles = paths
        .into_iter()
        .map(|path| {
            remote_io(move || {
                (
                    path.clone(),
                    db_file_header::latest_sesno(&path).map_err(|e| format!("{e:#}")),
                )
            })
        })
        .collect::<Vec<_>>();
    futures::future::join_all(handles)
        .await
        .into_iter()
        .collect()
}

/// 取预取的会话号；预取漏了的路径（理论上不该有）回落到现场读，语义与原写法一致。
async fn prefetched_or_live_sesno(path: &Path, prefetched: &PrefetchedSesnos) -> anyhow::Result<u32> {
    if let Some(result) = prefetched.get(path) {
        return match result {
            Ok(sesno) => Ok(*sesno),
            Err(error) => Err(anyhow::anyhow!(error.clone())),
        };
    }
    let p = path.to_path_buf();
    remote_io(move || db_file_header::latest_sesno(&p))
        .await
}

/// 事件快道复用的最近一轮抽取家族判决（整面重扫时刷新）。没有它，单文件事件
/// 分不清「这是被叶子代表的抽取父文件」与「同号多文件」。
#[derive(Debug, Default, Clone)]
struct CachedExtractVerdicts {
    /// 被叶子代表的父文件与被精确副本遮蔽的别名：它们自己的事件不单独登记。
    represented: HashSet<PathBuf>,
    /// 文件名库号与头库号不一致 → (filename_dbnum, header_dbnum)。
    mismatches: HashMap<PathBuf, (u32, u32)>,
    /// 同项目内同号多文件 → (project, dbnum)。
    dupes: HashSet<(String, u32)>,
}

static LAST_EXTRACT_VERDICTS: std::sync::Mutex<Option<CachedExtractVerdicts>> =
    std::sync::Mutex::new(None);

fn cache_extract_verdicts(collapse: &crate::data_interface::extract_family::CollapseResult) {
    let mut represented: HashSet<PathBuf> = collapse.shadowed_parents.iter().cloned().collect();
    represented.extend(collapse.shadowed_aliases.iter().cloned());
    *LAST_EXTRACT_VERDICTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(CachedExtractVerdicts {
        represented,
        mismatches: collapse
            .mismatches
            .iter()
            .map(|m| {
                (
                    m.path.clone(),
                    (m.filename_dbnum, m.header_dbnum),
                )
            })
            .collect(),
        dupes: collapse.duplicate_keys.iter().cloned().collect(),
    });
}

fn cached_extract_verdicts() -> Option<CachedExtractVerdicts> {
    LAST_EXTRACT_VERDICTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 一次 F6 扫描裁决在自动路径上的处置（ADR-021）。
///
/// 过去 `scan_and_check_file` 返回 `bool`（放行 / 阻断），回退默认整库重建后
/// 处置变成三种：回退既不放行（增量窗口不许接手）也不阻断（不等人），而是
/// 由调用方按首次导入形状入队一条重建批次，清库归 worker 执行体的冻结点复核。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanGate {
    /// 无异常（或良性路径迁移）：照常走水位比对与增量发现。
    Proceed,
    /// 阻断类异常（类型变更 / 同号多文件 / 缺失 / 归属不符）或读状态失败：
    /// 本轮跳过，水位不动，等人处理。
    Blocked,
    /// 回退：按整库重建入队（applied=0 形状，窗口 1..file_latest），
    /// 扫描路径不删任何数据。
    Reinit,
}

/// [`AiosDBManager::scan_and_check_file`] 的完整回执：处置 + 本次观察登记之前的
/// 上一次扫描观察值。
///
/// 基线必须在这里随裁决一起带出来：`scan_and_check_file` 内部已经
/// `record_observation`，调用方事后再读 `dbnum_watermark` 拿到的只会是刚被
/// 推上去的新观察值——那正是 `merged_sesnos` 恒空的成因（先裁决，后落库）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanCheck {
    pub gate: ScanGate,
    /// `merged_sesnos` 的基线（`ScanVerdict::previous_file_latest_sesno`）。
    /// 读状态失败的 `Blocked` 分支拿不到真值，按未登记口径填 0——阻断的库
    /// 不入队，这个值不会被消费。
    pub previous_observed_sesno: i32,
}

/// 裁决 → 处置的唯一映射（纯函数，好测）。逐类点名、不留 `_ =>` 兜底：新增
/// 一种异常时这里编译不过，作者必须显式决定它放行、阻断还是重建。
fn scan_gate_for(verdict: &crate::data_interface::dbnum_state::ScanVerdict) -> ScanGate {
    use crate::data_interface::dbnum_state::FileAnomaly;

    match &verdict.anomaly {
        None | Some(FileAnomaly::PathMigrated { .. }) => ScanGate::Proceed,
        Some(FileAnomaly::Rollback { .. }) => ScanGate::Reinit,
        Some(
            FileAnomaly::TypeChanged { .. }
            | FileAnomaly::Duplicate { .. }
            | FileAnomaly::Missing { .. }
            | FileAnomaly::ForeignProject { .. }
            | FileAnomaly::NameChanged { .. },
        ) => ScanGate::Blocked,
    }
}

/// 一轮 `sweep_dirs` 扫的是整个候选面，还是补挂后刚恢复的那几个目录。
///
/// 「MDB 声明了却没解析到文件」这一句只在整面重扫里成立：子集补扫压根没看其余
/// 目录，说那些库「没文件」是事实性错误，与 issue #10 那种嗓音混同同一性质。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepSurface {
    /// 全部监控目录（`sweep_watch_dirs`：init / reconcile / scope-refresh）。
    Full,
    /// 共享盘重挂轮补挂成功的那几个目录（`share-remount`）。
    RemountedSubset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangedFileDisposition {
    DesignInScope,
    CatalogueObserve,
    SkipForeignOrOutOfScope,
    WatchExcluded,
    DebugExcluded,
    OutOfScope,
    InScopeSysMeta,
}

fn classify_changed_file_disposition(
    db_option: &DbOption,
    scope: &UpdateScope,
    project: &str,
    db_type: &str,
    db_no: u32,
) -> ChangedFileDisposition {
    if db_type.eq_ignore_ascii_case("CATA") {
        return ChangedFileDisposition::CatalogueObserve;
    }
    let in_scope = in_scope_with(db_option, scope, project, db_type, db_no);
    if !in_scope {
        if is_foreign_runtime_sys(db_option, project, db_type)
            || is_foreign_design_data(db_option, project, db_type)
        {
            return ChangedFileDisposition::SkipForeignOrOutOfScope;
        }
        if !watch_scope_admits(db_type, db_no) {
            return ChangedFileDisposition::WatchExcluded;
        }
        if !debug_scope_admits(db_type, db_no) {
            return ChangedFileDisposition::DebugExcluded;
        }
        return ChangedFileDisposition::OutOfScope;
    }
    if !db_type.eq_ignore_ascii_case("DESI") && !db_type.eq_ignore_ascii_case("ISOD") {
        return ChangedFileDisposition::InScopeSysMeta;
    }
    ChangedFileDisposition::DesignInScope
}

fn is_unchanged_sys_meta_state(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let stored = PathBuf::from(&state.file_path);
    let same_path = crate::data_interface::project_paths::path_key(&stored)
        == crate::data_interface::project_paths::path_key(path);
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && state.file_size == file_size
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

/// E3D 运行期每次登录/退出都会往 `COMM`（`amscom`）追加 ~60KB 非会话态通信页，
/// 其 `file_latest_sesno` 始终停在已追平的 `applied_sesno`（如 1），且 `COMM`/`MISC`/
/// `GLB`/`GLOB` 既不承载 MDB 声明（`SYST`），也不参与 `DICT/CATA` 选主清单。
/// 路径/归属/类型不变、会话号未前进且文件只增不缩时，只在 Phase 2 刷入 `file_size`
/// 观察值，不触发 5 目录整面重扫。
fn is_runtime_sys_append_without_sesno_change(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    if !matches!(
        db_type.to_ascii_uppercase().as_str(),
        "COMM" | "MISC" | "GLB" | "GLOB"
    ) {
        return false;
    }
    let stored = PathBuf::from(&state.file_path);
    let same_path = crate::data_interface::project_paths::path_key(&stored)
        == crate::data_interface::project_paths::path_key(path);
    let same_project = state.owner_project.trim().is_empty()
        || state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    same_path
        && same_project
        && state.db_type.eq_ignore_ascii_case(db_type)
        && file_size >= state.file_size
        && state.applied_sesno > 0
        && state.file_latest_sesno == file_latest_sesno as i32
        && state.applied_sesno == file_latest_sesno as i32
}

fn is_unchanged_caught_up_desi_state(
    state: &crate::data_interface::dbnum_state::DbnumState,
    project: &str,
    path: &Path,
    db_type: &str,
    file_size: u64,
    file_latest_sesno: u32,
) -> bool {
    let same_path = state.file_path == path.display().to_string();
    let same_project = !state.owner_project.trim().is_empty()
        && state.owner_project.trim().eq_ignore_ascii_case(project.trim());
    let same_type = state.db_type.eq_ignore_ascii_case(db_type);
    let same_size = state.file_size == file_size;
    let same_sesno = state.file_latest_sesno == file_latest_sesno as i32;
    let caught_up = state.initialized
        && state.applied_sesno > 0
        && file_latest_sesno as i32 == state.applied_sesno;
    same_path && same_project && same_type && same_size && same_sesno && caught_up
}

struct FetchedChangedFile {
    path: PathBuf,
    file_size: u64,
    modified_ms: Option<u128>,
    info: Option<DbBasicInfo>,
    sesno: Option<Result<u32, String>>,
}

async fn precompute_locator_fingerprints_from_facts(
    dir_facts: &[DirSweepFacts],
    watch_dirs: &[PathBuf],
    surface: SweepSurface,
    cata_dependencies: &[(String, u32, PathBuf)],
    dependency_identities: &[(String, u32, String, PathBuf)],
) -> HashMap<PathBuf, String> {
    let mut known_existing = HashSet::new();
    let mut known_file_fingerprints = HashMap::new();
    let mut all_dirs_walked_cleanly = true;
    for dir in dir_facts {
        if !dir.walk_errors.is_empty() {
            all_dirs_walked_cleanly = false;
        }
        for cand in &dir.candidates {
            known_existing.insert(cand.path.clone());
            if cand.info.is_some() && cand.file_size > 0 && cand.modified_ms.is_some() {
                known_file_fingerprints.insert(
                    cand.path.clone(),
                    crate::data_interface::cata_closure::format_file_fingerprint(
                        cand.file_size,
                        cand.modified_ms,
                    ),
                );
            }
        }
    }

    let mut precomputed = if surface == SweepSurface::RemountedSubset {
        crate::data_interface::cata_closure::dependency_manifest_fingerprints_snapshot()
    } else {
        HashMap::new()
    };

    let mut paths_to_compute = Vec::new();
    let mut seen_paths = HashSet::new();
    for path in cata_dependencies
        .iter()
        .map(|(_, _, path)| path)
        .chain(dependency_identities.iter().map(|(_, _, _, path)| path))
    {
        if !seen_paths.insert(path.clone()) {
            continue;
        }
        let in_scanned_dirs = surface == SweepSurface::Full
            || watch_dirs.iter().any(|dir| path_starts_with(path, dir));
        if in_scanned_dirs || !precomputed.contains_key(path) {
            paths_to_compute.push(path.clone());
        }
    }

    if !paths_to_compute.is_empty() {
        let computed = remote_io(move || {
            let existing_ref = all_dirs_walked_cleanly.then_some(&known_existing);
            crate::data_interface::cata_closure::locator_fingerprints_for_paths(
                &paths_to_compute,
                existing_ref,
                Some(&known_file_fingerprints),
            )
        })
        .await;
        precomputed.extend(computed);
    }

    precomputed
}

async fn probe_existing_dirs(dirs: Vec<PathBuf>) -> HashSet<PathBuf> {
    let mut seen = HashSet::new();
    let mut handles = Vec::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        handles.push(remote_io(move || {
            let exists = dir.is_dir();
            (dir, exists)
        }));
    }
    futures::future::join_all(handles)
        .await
        .into_iter()
        .filter_map(|(dir, exists)| exists.then_some(dir))
        .collect()
}

/// 释放进程内各读/生成缓存长期持有的源文件句柄（`DirectTreeProvider` /
/// `ElementAttributeProvider` / `MdbReadProvider` / `GENERATION_INPUT_CACHE` /
/// `HISTORICAL_INPUT_CACHE` / `WINDOW_PLAN_CACHE`）。
///
/// 共享盘断线期间若仍挂着已失效的 `std::fs::File` 句柄，Windows SMB2 + 内核缓存管理器
/// 会继续把断线前缓存的页或 EOF 喂给后续新开的 `File::open`，导致重挂补扫读到旧 sesno
/// 或短读失败。失联时立即释放、补扫前再清一次，才能保证 `share-remount` 看到最新文件头。
async fn release_cached_source_handles() {
    clear_candidate_basic_info_cache();
    let tree_cleared = crate::data_interface::direct_tree::invalidate_all().await;
    let attr_cleared = crate::data_interface::element_attributes::invalidate_all().await;
    let read_views_cleared = crate::data_interface::mdb_read_store::invalidate_all().unwrap_or(0);
    let model_inputs_cleared =
        crate::fast_model::e3d_model_service::forget_all_cached_db_handles();
    if tree_cleared + attr_cleared + read_views_cleared + model_inputs_cleared > 0 {
        println!(
            "[watch] 已释放缓存的源文件句柄（tree={tree_cleared}, attr={attr_cleared}, read_view={read_views_cleared}, model_input={model_inputs_cleared}），避免共享盘重连后读到陈旧文件缓存"
        );
    }
}

impl AiosDBManager {
    /// 这个项目里「能被摄入」的库目录，即监控目录中落在 `project_dir` 下的那些。
    ///
    /// 手动与自动两条触发路径喂的是同一个队列，因此必须共用同一份目录集合与同一个
    /// [`INGEST_MAX_DEPTH`]。手动侧过去递归整个项目目录，于是它能把监听不到的子目录
    /// 里的库排进队列——正好制造出自动侧专门在防的 B4。
    ///
    /// 监控目录是按项目收集的（每个项目取其 `*000` 库目录），所以按前缀过滤就能还原
    /// 「本项目的那几个」。
    pub(crate) fn ingestible_dirs(&self, project_dir: &std::path::Path) -> Vec<PathBuf> {
        dirs_under(&self.watch_dirs(), project_dir)
    }

    /// 当前真正生效的监控目录：启动时解析出的那批，并上共享盘恢复后才补挂进来的那批。
    ///
    /// 摄入侧必须读这一份而不是 `self.watcher.watch_dirs`——后者是启动快照，
    /// 补挂进来的目录只会被轮询、不会被摄入，正好制造出「监听得到但永不入队」。
    pub(crate) fn watch_dirs(&self) -> Vec<PathBuf> {
        use crate::data_interface::project_paths::{discovered_watch_dirs, path_identity};

        let mut dirs = self.watcher.watch_dirs.clone();
        let mut seen: HashSet<String> = dirs.iter().map(|dir| path_identity(dir)).collect();
        for dir in discovered_watch_dirs() {
            if seen.insert(path_identity(&dir)) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// PollWatcher 定时轮询实际挂载的监控面。
    ///
    /// `AIOS_WATCH_HOT_DIRS`（分号/逗号分隔的目录前缀，`path_starts_with` 口径）
    /// 命中的监控目录；未配置 = 全部监控目录，行为与收窄特性引入前逐位相同。
    ///
    /// 收窄只影响「文件事件发现」这一路：PollWatcher 每轮要 stat 命中目录下的
    /// 每一个文件，远端共享上一轮实测全量 ~8k 文件一轮 ~100s；命中面缩到单个
    /// `*000` 库目录（~450 文件）后同一动作 ~7s。冷目录里的变化不丢——
    /// `sweep_watch_dirs` 的 init / reconcile / scope-refresh 三条路扫的仍是
    /// [`Self::watch_dirs`] 全量，最迟在 `AIOS_WATCH_RECONCILE_SECS` 一个对账
    /// 周期被追回（入队按水位幂等，追的是真变化不是误报）。
    ///
    /// 前缀一个都没命中时退回全量并告警：收窄到零个目录等于事件路径全灭，
    /// 比不收窄更糟，静默挂着的看门狗是最难发现的失效形态。
    fn poll_watch_dirs(&self) -> Vec<PathBuf> {
        let dirs = self.watch_dirs();
        let prefixes: Vec<PathBuf> = std::env::var("AIOS_WATCH_HOT_DIRS")
            .unwrap_or_default()
            .split([';', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if prefixes.is_empty() {
            return dirs;
        }
        let hot = hot_dirs_among(&dirs, &prefixes);
        if hot.is_empty() && !dirs.is_empty() {
            warn_hot_dirs_once(
                "AIOS_WATCH_HOT_DIRS 一个前缀都没命中任何监控目录，已退回全量轮询",
                &dirs,
                &prefixes,
            );
            return dirs;
        }
        // 部分命中同样要说：写错一个前缀的人以为自己收窄了那一块，实际它一直在全量
        // 轮询里陪跑——这不会报错，只会慢，而慢很难归因到拼写（GitHub #160）。
        let unmatched = unmatched_prefixes(&dirs, &prefixes);
        if !unmatched.is_empty() {
            warn_hot_dirs_once(
                "AIOS_WATCH_HOT_DIRS 里这些前缀没命中任何监控目录（其余前缀照常生效）",
                &unmatched,
                &prefixes,
            );
        }
        hot
    }

    /// 文件的归属项目：看它落在哪个监控目录下。
    ///
    /// 解析不出来时退回配置里的主项目名并告警——那是「监控目录归属没登记」的信号，
    /// 而不是一个可以静默接受的默认值：归属记错会让执行侧去错误的项目目录里找文件，
    /// F6 判重键也随之退化。告警走 `warn_unattributed_once`（stderr + 按目录去重），
    /// 只有 log::warn 的话现场根本看不见退化已经发生。
    pub(crate) fn owning_project(&self, path: &std::path::Path) -> String {
        owning_project_of(&self.db_option, path)
    }

    fn duplicate_dbnums_across_watch_dirs(&self) -> HashSet<(String, u32)> {
        duplicate_dbnums(self.watch_dirs().into_iter().flat_map(|watch_dir| {
            let project = self.owning_project(&watch_dir);
            WalkDir::new(watch_dir)
                .max_depth(INGEST_MAX_DEPTH)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_file())
                .filter(|entry| is_candidate_db_file(entry.path()))
                .filter_map(move |entry| {
                    let info = try_parse_db_basic_info(entry.path())?;
                    Some((project.clone(), info.db_no, entry.path().to_path_buf()))
                })
        }))
    }

    /// Build the DICT/CATA ownership manifest and collect directory candidate facts
    /// in a single concurrent SMB pass before any observation write.
    ///
    /// 目录枚举线程异常退出时上浮错误，不降级成空清单：空清单会被下游当成
    /// 「这些目录里一个库都没有」装进去（GitHub #167 同一族）。每个调用方各自
    /// 决定降级口径——重扫记 blocker 且不装清单、事件探针按空候选跳过。
    async fn catalogue_manifest_for_dirs(
        &self,
        watch_dirs: &[PathBuf],
    ) -> anyhow::Result<(
        HashSet<PathBuf>,
        Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
        Vec<String>,
        Vec<(String, u32, PathBuf)>,
        Vec<(String, u32, String, PathBuf)>,
        Vec<DirSweepFacts>,
    )> {
        let dir_facts = collect_dir_sweep_facts(watch_dirs, "sweep").await?;
        let (selected, blockers, shadowed, cata_dependencies, dependency_identities) =
            catalogue_manifest_from_facts(&self.db_option, &dir_facts);
        Ok((
            selected,
            blockers,
            shadowed,
            cata_dependencies,
            dependency_identities,
            dir_facts,
        ))
    }

    /// Prepare the Catalogue dependency inputs for a direct dbnum initializer.
    ///
    /// `watch_dbnums` limits DESI data/model work; it must never narrow the
    /// CATA/DICT identity surface needed to interpret one admitted DESI file.
    /// The automatic watcher installs the same manifests during `sweep_dirs`.
    /// Specification tools (`initialize_ams_dbnums`, Python baseline helpers)
    /// do not run that sweep, so they enter through this explicit preparation.
    pub(crate) async fn prepare_dependency_manifests_for_initialization(
        &self,
    ) -> anyhow::Result<()> {
        let watch_dirs = self.watch_dirs();
        let (_, blockers, _, cata_dependencies, dependency_identities, dir_facts) = self
            .catalogue_manifest_for_dirs(&watch_dirs)
            .await
            .map_err(|error| anyhow::anyhow!("初始化依赖清单目录枚举失败: {error:#}"))?;
        if !blockers.is_empty() {
            let reasons = blockers
                .iter()
                .map(|blocker| format!("{}: {}", blocker.phase.as_str(), blocker.message))
                .collect::<Vec<_>>()
                .join("; ");
            anyhow::bail!("初始化依赖清单裁决失败: {reasons}");
        }
        let cata_count = cata_dependencies.len();
        let identity_count = dependency_identities.len();
        let precomputed_fingerprints = precompute_locator_fingerprints_from_facts(
            &dir_facts,
            &watch_dirs,
            SweepSurface::Full,
            &cata_dependencies,
            &dependency_identities,
        )
        .await;
        let _fp_guard = crate::data_interface::cata_closure::PrecomputedFingerprintsGuard::enter(
            precomputed_fingerprints,
        );
        let dependency_version =
            crate::data_interface::cata_closure::install_dependency_manifest(cata_dependencies);
        let identity_version =
            crate::data_interface::cata_closure::install_dependency_identity_manifest(
                dependency_identities,
            );
        drop(_fp_guard);
        println!(
            "[initialization-manifest] CATA 依赖不受 watch_dbnums 限制：选中 {cata_count} 个目录库，\
             身份 {identity_count} 个文件，依赖版本={dependency_version}，身份版本={identity_version}"
        );
        Ok(())
    }

    /// F6：自动 watcher 的「文件观察落库 + 异常检测」。
    ///
    /// 分类与落库都交给 [`DbnumState::classify_scan`] / [`DbnumState::record_observation`]
    /// ——手动预览、手动入队、worker 执行体走的是同两个函数，四条路径不可能再分叉。
    /// 这里只剩下自动路径独有的那部分：把裁决翻成日志，把处置翻成 [`ScanGate`]。
    ///
    /// 处置只由 [`scan_gate_for`] 说了算（它按 [`FileAnomaly`] 逐类点名）：回退
    /// 返回 [`ScanGate::Reinit`]，调用方按首次导入形状入队重建批次（ADR-021，
    /// 清库归 worker 执行体的冻结点复核，扫描路径不删任何数据）；其余阻断类
    /// 异常返回 [`ScanGate::Blocked`]，调用方跳过（水位不回退）。
    ///
    /// 回执同时带出 [`ScanCheck::previous_observed_sesno`]：要入队的调用方必须
    /// 用它冻结 `merged_sesnos` 基线，事后重读观察值拿到的已是本次推上去的新值。
    pub(crate) async fn scan_and_check_file(
        &self,
        project: &str,
        path: &std::path::Path,
        file_name: &str,
        db_type: &str,
        db_num: u32,
        file_latest_sesno: i32,
    ) -> ScanCheck {
        self.scan_and_check_file_on(
            &aios_core::SUL_DB,
            project,
            path,
            file_name,
            db_type,
            db_num,
            file_latest_sesno,
        )
        .await
    }

    /// 同 [`Self::scan_and_check_file`]，裁决与落库都走 `db` 那个库。
    pub(crate) async fn scan_and_check_file_on(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        project: &str,
        path: &std::path::Path,
        file_name: &str,
        db_type: &str,
        db_num: u32,
        file_latest_sesno: i32,
    ) -> ScanCheck {
        use crate::data_interface::dbnum_state::{DbnumState, FileAnomaly, FileObservation};

        // 远端 stat 也走闸：挂在死 SMB 句柄上的 metadata 不占 worker。
        let file_size = {
            let p = path.to_path_buf();
            remote_io(move || fs::metadata(&p).map(|m| m.len()).unwrap_or(0))
                .await
        };
        let obs = FileObservation {
            dbnum: db_num,
            project: project.to_string(),
            db_type: db_type.to_string(),
            file_name: file_name.to_string(),
            file_path: crate::data_interface::dbnum_state::normalize_stored_file_path(
                &path.display().to_string(),
            ),
            file_size,
            file_latest_sesno,
            file_modified_at: None,
        };
        // 读状态失败按阻断处理：水位读不出来就不知道有没有回退，宁可这一轮不入队，
        // 也不能拿一个默认的 0 当水位去跑（那会把老库判成首次导入）。
        let verdict = match DbnumState::classify_scan_on(db, &obs).await {
            Ok(verdict) => verdict,
            Err(e) => {
                println!("F6 读取 DBNUM 状态失败，本轮跳过 dbnum={db_num}: {e:#}");
                return ScanCheck {
                    gate: ScanGate::Blocked,
                    previous_observed_sesno: 0,
                };
            }
        };
        // 基线在 record_observation 覆盖它之前冻结（merged_sesnos 的语义锚点）。
        let previous_observed_sesno = verdict.previous_file_latest_sesno();
        if let Err(e) = DbnumState::record_observation_on(db, &obs, &verdict).await {
            println!("F6 记录扫描观察失败 dbnum={db_num}: {e}");
            return ScanCheck {
                gate: ScanGate::Blocked,
                previous_observed_sesno,
            };
        }

        // 逐个变体点名，不留 `_ =>` 兜底：将来新增一种异常时这里编译不过，
        // 作者必须显式决定它放行、阻断还是重建、怎么说。
        match &verdict.anomaly {
            None => {}
            Some(FileAnomaly::Rollback {
                file_latest_sesno: f,
                applied_sesno: a,
                ..
            }) => println!(
                "F6 文件回退/替换 dbnum={db_num}（file_latest={f} < applied={a}），\
                 转整库重建：按首次导入形状交由入队，实际落点见入队日志\
                 （worker 冻结点复核仍判回退才清空该库数据并重新解析，ADR-021）"
            ),
            Some(FileAnomaly::TypeChanged {
                stored_db_type,
                observed_db_type,
            }) => println!(
                "F6 库类型变更，阻断 dbnum={db_num}（登记 {stored_db_type} → 现场 {observed_db_type}）；\
                 登记身份保持不变，否则下一轮就检不出同一个异常"
            ),
            Some(FileAnomaly::Duplicate { paths }) => {
                println!("F6 同 dbnum 多文件，阻断 dbnum={db_num}: {paths:?}")
            }
            Some(FileAnomaly::Missing { path }) => {
                println!("F6 登记文件缺失，阻断 dbnum={db_num}: {path}")
            }
            Some(FileAnomaly::PathMigrated { old_path, new_path }) => println!(
                "F6 文件路径迁移 dbnum={db_num}: {old_path} -> {new_path}（已更新登记路径）"
            ),
            Some(FileAnomaly::NameChanged { old_path, new_path }) => println!(
                "F6 文件名与登记不符，跳过该文件 dbnum={db_num}: 登记 {old_path} -> 现场 {new_path}\
                 （库的身份是 dbnum + 约定文件名；不入队、不清库、不改登记，也不写观察值）"
            ),
            Some(FileAnomaly::ForeignProject {
                stored_project,
                observed_project,
            }) => println!(
                "F6 dbnum={db_num} 的登记行属于项目 {stored_project}，现场文件来自 \
                 {observed_project}，已阻断且不写任何观察值（dbnum 只在项目内唯一）"
            ),
        }

        let gate = scan_gate_for(&verdict);
        debug_scope::trace(debug_scope::TracePoint::Scan, db_num, || {
            serde_json::json!({
                "project": project,
                "db_type": db_type,
                "file_name": file_name,
                "applied_sesno": verdict.applied_sesno(),
                "previous_observed_sesno": previous_observed_sesno,
                "observed_file_latest_sesno": file_latest_sesno,
                "confirmed_empty_baseline_sesno": verdict.confirmed_empty_baseline_sesno(),
                "anomaly": verdict.anomaly.as_ref().map(|a| format!("{a:?}")),
                "gate": format!("{gate:?}"),
            })
        });
        ScanCheck {
            gate,
            previous_observed_sesno,
        }
    }

    // `execute_incr_update`（发现即执行的旧自动编排）随 ADR-011 合流退役：
    // 执行只发生在 `batch_worker` 的消费循环里（一条队列、一个消费者）。它独有的
    // 三步都有了新家——MySQL 可选同步进了 `execute_one_dbnum` 的成功分支，SYST
    // 派生（TEAM_DATA 镜像）已于 2026-09-07 随 feature = "sql" 退役、其补偿队列于
    // 2026-09-10 随非空间副作用队列一起删除（ADR-071 D9，d-300），
    // `notify_incr_applied` 摘要随之删除（plant-ui 只订 tasks 主题，它从未有过消费者）。

    /// 初始化文件监控器
    ///
    /// 在系统启动时扫描监控目录中的所有数据库文件，检查是否有待应用的会话；
    /// 有则**入队**（发现即入队，ADR-011 §2）。执行归数据批次 worker——重启后
    /// 的队列正是靠这次重扫从水位重建出来的（ADR-011 §4）。
    ///
    /// 只负责启动那一次性的目录准备，重扫本身见 [`Self::sweep_watch_dirs`]。
    pub async fn init_watcher(&self) -> anyhow::Result<()> {
        // assets/meshes——worker 消费本次入队的批次时就可能开始写网格，
        // 而调用方 `lib.rs` 建这个目录的那行排在 `init_watcher()` 之后。
        fs::create_dir_all("assets/meshes")?;
        self.sweep_watch_dirs("init").await
    }

    /// SYS meta 落库之后再重扫一次监控目录。
    ///
    /// 本期执行范围由 MDB 定，而 MDB 与 CURD 就存在 SYS meta 库里。全新项目的第一轮
    /// 只解析得出 SYS meta（那时范围还是空的），有人往 MDB 里加一个库也是同样的形状
    /// ——那些**刚刚进入范围**的设计库自己并没有文件变更事件，不重扫就得等下次重启
    /// 才会被发现。
    pub async fn resweep_for_scope_change(&self) -> anyhow::Result<()> {
        self.sweep_watch_dirs("scope-refresh").await
    }

    /// 重扫监控目录并入队：解范围 → 遍历 → F6 → 发现 → 入队。
    ///
    async fn sweep_watch_dirs(&self, origin: &str) -> anyhow::Result<()> {
        if crate::options::data_face().is_read_through() {
            // File events remain useful to the model/cache side, but this
            // routine is the ingest discovery path.  Never manufacture data
            // batches or advance applied_sesno in read-through mode.
            crate::data_interface::initialization_phase::InitializationCoordinator::global()
                .mark_data_ready_without_manifest();
            // run_read_through_core owns generation polling and targeted model refresh.
            // A filesystem notification must not start a second MDB-wide refresh.
            log::info!("[{origin}] read-through data face: skipped ingest sweep");
            return Ok(());
        }
        // Direct readers check their source identities on demand. Ingest discovery
        // does not build or refresh an element skeleton.
        let watch_dirs = self.watch_dirs();
        // 目录集合为空时这轮重扫会「成功地」扫出 0 个候选，与「确实没有新会话」
        // 长得一模一样。它同时也是手动摄入的候选面，所以必须自己喊出来。
        // 这个判定只属于整面重扫：子集补扫（share-remount）的列表由调用方保证非空。
        if watch_dirs.is_empty() {
            let msg = format!(
                "[{origin}] 监控目录列表为空：没有解析出任何 *000 库目录，本轮不会发现任何库；\
                 检查 DbOption.toml 的 project_path / project_search_paths / project_name（ADR-078：\
                 项目集合由 MDB 派生），启动日志「监控目录解析」一段列出了逐项目原因"
            );
            log::error!("{msg}");
            eprintln!("{msg}");
        }
        self.sweep_dirs(origin, watch_dirs, SweepSurface::Full)
            .await
    }

    /// 对给定目录子集做一轮发现与入队（[`Self::sweep_watch_dirs`] 的执行体）。
    ///
    /// 目录集合参数化是给共享盘重挂轮用的：补挂成功后只补扫刚恢复的那几个目录。
    /// 整面重扫在网络盘上可能分钟级，而那次 await 就睡在 `async_watch` 的事件
    /// select 循环里——扫多久，文件事件就积压多久。刚恢复的目录本来就必须扫
    /// （PollWatcher 不补发停机期间的事件），其余目录没有理由陪跑。
    ///
    /// `surface` 说清这份目录集合是不是完整候选面：只有整面重扫才有资格说
    /// 「MDB 声明的库本轮没解析到文件」（见收尾那一句）。
    async fn sweep_dirs(
        &self,
        origin: &str,
        watch_dirs: Vec<PathBuf>,
        surface: SweepSurface,
    ) -> anyhow::Result<()> {
        let time = Instant::now();
        // 本期执行范围与手动路径走同一个谓词（`in_scope`）。自动路径过去只过类型
        // 白名单，于是 MDB 外的设计库照样入队——预览说它不在范围里、队列里却有它的
        // 任务行，而两条路径喂的是同一个 worker。
        //
        // 解不出范围就一个库都不入队，与 `enqueue_manual_update` 同一条纪律：宁可这轮
        // 不跑，也不能退回「扫全项目」。全新项目不会撞上这条——库里一条 MDB 都没有时
        // `resolve` 给的是 bootstrap 范围（只放行 SYS meta），不是错误。
        let scope = {
            #[cfg(test)]
            let test_scope = {
                let mut slot = TEST_OVERRIDE_SWEEP_SCOPE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if slot.as_ref().is_some_and(|(o, _)| o == origin) {
                    slot.take().map(|(_, s)| s)
                } else {
                    None
                }
            };
            #[cfg(not(test))]
            let test_scope: Option<UpdateScope> = None;
            match test_scope {
                Some(scope) => scope,
                None => match self.update_scope(None).await {
                    Ok(scope) => scope,
                    Err(error) => {
                        let e3d_context = if origin == "init" {
                            // 版本证据只作诊断，不参与裁决（原因见下面 SYST 那段的注释）。
                            let e3d_version = configured_e3d_version_label();
                            match e3d_io::project_version_evidence(&self.db_option.project_path) {
                                Ok(evidence) => {
                                    let header =
                                        read_header_diagnostics_summary(evidence.database.as_path());
                                    format!(
                                        "；e3d_version={e3d_version}，项目数据库二进制版本证据: \
                                         database={} {} {header}（仅诊断，不用于选版本）",
                                        evidence.database.display(),
                                        version_evidence_summary(&evidence)
                                    )
                                }
                                Err(version_error) => format!(
                                    "；e3d_version={e3d_version}，项目数据库二进制版本证据读取失败: \
                                     {version_error}"
                                ),
                            }
                        } else {
                            String::new()
                        };
                        let msg = format!(
                            "[{origin}] 无法确定本期执行范围，未入队任何批次: {error:#}{e3d_context}"
                        );
                        log::error!("{msg}");
                        eprintln!("{msg}");
                        // 这一轮没扫成也要让必备数据的账知道（ADR-110）：启动那一步据此直接出结论，不干等到上限。
                        crate::data_interface::essential_data::record_sweep_failure(format!(
                            "无法确定本期执行范围，未入队任何批次: {error:#}"
                        ));
                        return Ok(());
                    }
                },
            }
        };
        // 从这里到 `sweep_log::finish` 之间，本轮的结论都攒进同一块（中间没有
        // 提前返回，见 `sweep_dirs` 的错误处理：解不出范围那一条在上面就走了）。
        // 稳态每 30s 一轮，这一块逐字不变，攒起来才能只在真变了的时候打。
        sweep_log::begin(origin);
        if let Some(warning) = scope.warning() {
            sweep_log::note(format!("[{origin}] {warning}"));
        }
        // 单次并发扫盘（WalkDir + remote_io 读头 + 单次 metadata）：CATA/DICT 清单、
        // 抽取家族裁决与主循环共享同一份 `dir_facts`，不再连扫三遍盘。
        //
        // 枚举失败时**不装清单、不换 epoch**：装一份空清单等于宣称「这些目录里一个库
        // 都没有」，`data_ready` 假绿、别的库的阻断一起被抹掉（GitHub #167 同一族）。
        // 保留上一轮的清单与阻断，只往活动 epoch 追加一条 Meta 阻断说明这一轮没扫成。
        let (
            selected_catalogue_paths,
            mut phase_blockers,
            shadowed,
            cata_dependencies,
            dependency_identities,
            dir_facts,
        ) = match self.catalogue_manifest_for_dirs(&watch_dirs).await {
            Ok(facts) => facts,
            Err(error) => {
                let msg = format!(
                    "[{origin}] 目录枚举失败，本轮不装清单、不改 epoch（沿用上一轮清单）: {error:#}"
                );
                log::error!("{msg}");
                eprintln!("{msg}");
                sweep_log::note(msg);
                let coordinator =
                    crate::data_interface::initialization_phase::InitializationCoordinator::global();
                let active_epoch = coordinator.snapshot().epoch_id;
                let added = coordinator.merge_blockers(
                    active_epoch,
                    [crate::data_interface::initialization_phase::PhaseBlocker::new(
                        crate::data_interface::initialization_phase::DataPhase::Meta,
                        format!("监控目录枚举失败，本轮清单未刷新: {error:#}"),
                    )],
                );
                sweep_log::note(format!(
                    "[{origin}] 已把本轮枚举失败记进活动 epoch={active_epoch} 的清单（新增 {added} 条）"
                ));
                crate::data_interface::essential_data::record_sweep_failure(format!(
                    "监控目录枚举失败，本轮清单未刷新: {error:#}"
                ));
                sweep_log::finish(origin, time.elapsed());
                return Ok(());
            }
        };

        let mut params: IndexMap<PathBuf, crate::data_interface::batch_scheduler::DiscoveredBatch> =
            IndexMap::new();
        // F6：同 dbnum 多文件检测（不挑选，与手动路径一致）。冲突库始终跳过；
        // 是否把阶段标成 blocker 由 `block_file_identity_conflicts` 统一裁决。
        // 按「归属项目 + dbnum」判重，跨项目同号的 sys 库不算重复。
        let mut seen_dbnums: HashMap<(String, u32), PathBuf> = HashMap::new();
        // 值是这条冲突所属的数据阶段：同号多文件在 CATA/DICT 上一样会发生，
        // 记到 Design 头上会让阶段就绪判定失真（一个 CATA 副本能把 design 拽黑）。
        let mut blocked_dupes: HashMap<
            (String, u32),
            crate::data_interface::initialization_phase::DataPhase,
        > = HashMap::new();
        let block_file_identity_conflicts = crate::options::block_file_identity_conflicts();
        // 抽取家族判决：整面重扫直接算；子集补扫若还有目录没扫到，补一次枚举再算。
        //
        // 补枚举失败时**不刷新**缓存判决、沿用上一轮那一份：把这一轮的局部事实当成
        // 全集，补扫目录里的同号副本与父/别名就会漏判（GitHub #167 同一族——局部
        // 结果被当成完整结论）。连缓存都没有时退回这一份局部事实，并说清它是局部。
        let partial_families = || collapse_extract_families_from_facts(&self.db_option, &dir_facts);
        let extract_families = if surface == SweepSurface::Full {
            Some(partial_families())
        } else {
            use crate::data_interface::project_paths::path_identity;
            let seen_dirs: HashSet<String> = dir_facts
                .iter()
                .map(|dir| path_identity(&dir.watch_dir))
                .collect();
            let missing_dirs: Vec<PathBuf> = self
                .watch_dirs()
                .into_iter()
                .filter(|dir| !seen_dirs.contains(&path_identity(dir)))
                .collect();
            if missing_dirs.is_empty() {
                Some(partial_families())
            } else {
                match collect_dir_sweep_facts(&missing_dirs, origin).await {
                    Ok(extra_facts) => Some(collapse_extract_families_from_facts(
                        &self.db_option,
                        dir_facts.iter().chain(extra_facts.iter()),
                    )),
                    Err(error) => {
                        let msg = format!(
                            "[{origin}] 补扫目录枚举失败，沿用上一轮抽取家族判决、不刷新缓存: {error:#}"
                        );
                        log::warn!("{msg}");
                        eprintln!("{msg}");
                        sweep_log::note(msg);
                        None
                    }
                }
            }
        };
        let (extract_parents, extract_dupes, extract_mismatches) = match extract_families {
            Some(extract_families) => {
                // 事件快道复用这份判决（见 `sweep_changed_files`）：整面重扫刷新一次，
                // 单文件事件不必为此重走一遍全目录枚举。
                cache_extract_verdicts(&extract_families);
                let parents: HashSet<PathBuf> = extract_families
                    .shadowed_parents
                    .into_iter()
                    .chain(extract_families.shadowed_aliases)
                    .collect();
                let mismatches: HashMap<PathBuf, (u32, u32)> = extract_families
                    .mismatches
                    .into_iter()
                    .map(|row| (row.path, (row.filename_dbnum, row.header_dbnum)))
                    .collect();
                (parents, extract_families.duplicate_keys, mismatches)
            }
            None => match cached_extract_verdicts() {
                Some(cached) => (cached.represented, cached.dupes, cached.mismatches),
                None => {
                    let partial = partial_families();
                    let parents: HashSet<PathBuf> = partial
                        .shadowed_parents
                        .into_iter()
                        .chain(partial.shadowed_aliases)
                        .collect();
                    let mismatches: HashMap<PathBuf, (u32, u32)> = partial
                        .mismatches
                        .into_iter()
                        .map(|row| (row.path, (row.filename_dbnum, row.header_dbnum)))
                        .collect();
                    (parents, partial.duplicate_keys, mismatches)
                }
            },
        };
        // 范围外的库：聚合成一句，别让 258 行「跳过」把重扫日志淹掉。
        let mut out_of_scope: Vec<String> = Vec::new();
        // 被 --debug-dbnum 圈掉的库：**单独的桶、单独的嗓音**。混进 out_of_scope
        // 会让控制台说它「不在 MDB 声明名单里」——对它们这句是事实性错误（在名单
        // 里，只是被调试限定圈掉，而且范围判定本轮根本没问过），正是 issue #10
        // 的嗓音混同（2026-08-18 审核 P1）。
        let mut debug_excluded: Vec<String> = Vec::new();
        // 被 watch_dbnums / --watch-dbnum 圈掉的库：**第三个桶、第三种嗓音**。
        // 理由同上，而且这一个更要紧——配置里的名单能跨重启活着。
        let mut watch_excluded: Vec<String> = Vec::new();
        // 被初始化准入门拦下的库（`auto_initialize_new_dbnums = false` 且从未应用过）：
        // **又一个桶、又一种嗓音**。它们在范围内、盘上有文件，既不是「不在名单」也
        // 不是「被限定圈掉」，是等 plant-ui 手动初始化——措辞混进上面任何一句都是
        // 事实性错误。
        let mut awaiting_manual_init: Vec<u32> = Vec::new();
        // 本轮在盘上解析到文件头的设计库号（DESI / ISOD，不问归属项目、不问过没过门）。
        // sweep 是文件驱动的：从盘上有的文件出发逐个过门，所以「MDB 声明了却没文件」
        // 的库在上面三个桶里都不会出现——这张表是收尾那一句唯一的依据。
        let mut seen_design_dbnums: BTreeSet<u32> = BTreeSet::new();
        // 目录库文件 → 文件最新会话。目录库不进数据面（ADR-058 D1），但它的会话前移
        // 是模型面目录级联的触发源（H1，2026-09-08）：收尾交给
        // `reconcile_catalogue_versions_after_sweep` 与上一轮比，前移了才开一次目录版本核对。
        // 选中的正本与被项目优先级遮蔽的同号副本都记（GitHub #47：设计库所在项目里有副本时，生成读的是副本）。
        // 读不到头的不进表（未知，不触发）。
        let mut catalogue_observed: crate::data_interface::model_coverage::ObservedCatalogueFiles =
            BTreeMap::new();
        let mut catalogue_unreadable: Vec<String> = Vec::new();
        let mut manifest_totals = Vec::new();
        // 必备数据（Meta 库）这一轮的见闻：逐文件的裁决攒在这里，入队之前交给 `essential_data::record_sweep`（ADR-110）。
        // 只记账，不改下面任何一道门的裁决。
        let mut essential_seen: Vec<crate::data_interface::essential_data::Observation> = Vec::new();
        let mut essential_unidentified: Vec<String> = Vec::new();
        let mut skip_lift_meta_dbnums: Vec<u32> = Vec::new();
        log::debug!("[{origin}] 监控目录: {watch_dirs:?}");

        // 最新会话号预取：主循环三个读头点（遮蔽 CATA、选中 CATA、入围设计库）
        // 一次并发读完，不再逐文件串行等 SMB 往返。
        let prefetched_sesnos = {
            let mut wants = Vec::new();
            for dir in &dir_facts {
                for cand in &dir.candidates {
                    let Some(info) = &cand.info else {
                        continue;
                    };
                    let path = cand.path.as_path();
                    if info.db_type.eq_ignore_ascii_case("CATA") {
                        wants.push(cand.path.clone());
                        continue;
                    }
                    if info.db_type.eq_ignore_ascii_case("DICT") {
                        if selected_catalogue_paths.contains(path) {
                            wants.push(cand.path.clone());
                        }
                        continue;
                    }
                    let project = owning_project_of(&self.db_option, path);
                    if !self.in_scope(&scope, &project, &info.db_type, info.db_no) {
                        continue;
                    }
                    if extract_parents.contains(path)
                        || extract_mismatches.contains_key(path)
                        || extract_dupes.contains(&(project.clone(), info.db_no))
                    {
                        continue;
                    }
                    wants.push(cand.path.clone());
                }
            }
            prefetch_latest_sesnos(wants).await
        };
        refresh_probe_candidates(
            &self.db_option,
            &scope,
            &dir_facts,
            &extract_parents,
            &prefetched_sesnos,
            surface == SweepSurface::Full,
        );

        // 遍历所有监控目录（深度见 [`INGEST_MAX_DEPTH`]）。
        for dir in &dir_facts {
            let watch_dir = &dir.watch_dir;
            // 单个条目读不动就跳过它。过去这里是 `?`：共享盘在遍历途中抖一下，
            // 整轮重扫就此中止，而启动路径上 `init_watcher()` 的 `?` 会把这个错误
            // 一路抛到 `run_cli`，**整个服务起不来**。同一条纪律见下面的文件名分支。
            for error in &dir.walk_errors {
                log::warn!("[{origin}] 跳过读不动的目录条目（{watch_dir:?}）: {error}");
                eprintln!("[{origin}] 跳过读不动的目录条目（{watch_dir:?}）: {error}");
            }
            for cand in &dir.candidates {
                let path = cand.path.as_path();
                let file_name = cand.file_name.as_str();
                let sys_filename = file_name.to_ascii_lowercase().ends_with("sys");

                // 解析数据库基本信息（已在 blocking 池读过）
                let Some(DbBasicInfo {
                    db_type,
                    ses_pgno,
                    db_no,
                }) = cand.info.clone()
                else {
                    let project = self.owning_project(path);
                    let known_essential = crate::data_interface::essential_data::known_at(path);
                    // 文件头读不出就不知道库号和类型。必备数据的账靠两条路认它，不让它被当成无关文件跳过（ADR-110）：
                    // 上一次运行登记过的库按路径认，记成读不出；主项目的系统库文件（sys / com / mis 结尾）认不出库号，
                    // 按文件名报。全新的库上字典库（DICT）的文件头读不出仍然认不出——它的文件名和设计库一个样子。
                    if let Some(known) = known_essential.as_ref() {
                        crate::data_interface::essential_data::sighted(
                            &mut essential_seen,
                            &known.db_type,
                            known.dbnum,
                            &project,
                            file_name,
                            None,
                            None,
                            crate::data_interface::essential_data::Sighting::Unreadable(
                                "文件头读不出（文件被占用、截断或损坏）".to_string(),
                            ),
                        );
                    } else if project.eq_ignore_ascii_case(&self.db_option.project_name)
                        && crate::data_interface::essential_data::is_system_file_name(file_name)
                    {
                        essential_unidentified.push(file_name.to_string());
                    }
                    if origin == "init"
                        && sys_filename
                        && project.eq_ignore_ascii_case(&self.db_option.project_name)
                    {
                        // 用 e3d-io 的探针再开一次，只为把「头到底哪里读不出」说清：它
                        // 能开说明基础头解析器与 e3d-io 的口径不一致，开不了就把它的原因
                        // 原样带上。探针不选版本（见下面 SYST 那段的注释）。
                        let reason = match e3d_io::database_version_evidence(path) {
                            Ok(evidence) => {
                                let header = read_header_diagnostics_summary(path);
                                format!(
                                    "基础头解析失败，但 e3d-io 能打开该文件（{} {header}）",
                                    version_evidence_summary(&evidence)
                                )
                            }
                            Err(error) => error.to_string(),
                        };
                        let msg = format!(
                            "[{origin}] SYS 文件解析失败: project={project} file={}；原因: {reason}",
                            path.display()
                        );
                        log::error!("{msg}");
                        eprintln!("{msg}");
                        phase_blockers.push(if let Some(known) = known_essential {
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                crate::data_interface::initialization_phase::DataPhase::Meta,
                                format!("SYS 文件解析失败: {}；原因: {reason}", path.display()),
                            )
                            .scoped_to(known.dbnum)
                            .with_project(project)
                        } else {
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                crate::data_interface::initialization_phase::DataPhase::Meta,
                                format!("SYS 文件解析失败: {}；原因: {reason}", path.display()),
                            )
                            .with_project(project)
                        });
                    } else {
                        println!("跳过无法读取 E3D 数据库头的文件: {}", path.display());
                    }
                    continue;
                };
                // 记在所有门之前：这里回答的是「盘上有没有这个库号的设计库文件」，
                // 不是「它进不进本轮」——后者是下面三个桶的事。
                if db_type.eq_ignore_ascii_case("DESI") || db_type.eq_ignore_ascii_case("ISOD") {
                    seen_design_dbnums.insert(db_no);
                }
                if (db_type.eq_ignore_ascii_case("DICT") || db_type.eq_ignore_ascii_case("CATA"))
                    && !selected_catalogue_paths.contains(path)
                {
                    // 被遮蔽的 CATA 副本不进数据面，但照样观察：模型面按目标设计库所在项目选目录文件
                    // （GitHub #47），它前移了也要开一次核对。读不到头就不记（未知，不触发）。
                    if db_type.eq_ignore_ascii_case("CATA")
                        && let Ok(sesno) = prefetched_or_live_sesno(path, &prefetched_sesnos).await
                    {
                        catalogue_observed.insert((db_no, path.to_path_buf()), sesno);
                    }
                    continue;
                }
                // 选中的目录库正本：不进数据面（`UpdateScope::admits` 只认 SYS meta 与 MDB 声明的
                // DESI / ISOD，ADR-058 D1），此前一路落到「不在 MDB 声明名单里」那个桶——对
                // 它是事实性错误（它在 MDB 里，只是不是数据面的类型），而且数据面就此对目录
                // 前移一声不响，模型面要等重启才知道目录换了版（H1）。这里记下它的最新会话，
                // 收尾与上一轮比；DICT 照旧往下走（它是 SYS meta，进 Meta 批次）。
                if db_type.eq_ignore_ascii_case("CATA") {
                    match prefetched_or_live_sesno(path, &prefetched_sesnos).await {
                        Ok(sesno) => {
                            catalogue_observed.insert((db_no, path.to_path_buf()), sesno);
                        }
                        Err(error) => {
                            catalogue_unreadable.push(format!("CATA:{db_no}"));
                            log::warn!(
                                "[{origin}] 目录库 dbnum={db_no} 最新会话号读取失败，本轮不据它判目录前移: {} : {error}",
                                path.display()
                            );
                        }
                    }
                    continue;
                }

                // 归属项目取自「文件落在哪个监控目录下」，不是配置里的主项目名。
                // 后者是 SurrealDB 的库名，拿它当归属会让 acp000 / ZDJ000 下的库被送去
                // 主项目目录里找，必然找不到、批次必然 failed（见 `project_of_path`）。
                // 必须先于范围门：范围门要用它判「是不是别的项目的运行态系统库」。
                let project = self.owning_project(path);
                if origin == "init"
                    && db_type.eq_ignore_ascii_case("SYST")
                    && project.eq_ignore_ascii_case(&self.db_option.project_name)
                {
                    // 只打证据，不裁决。页身份、WORL.UPGDNO、COMM.VERS 在 2.1 与 3.1
                    // 的样本里都分不开（见 e3d-io
                    // docs/evidence/2026-09-11-e3d-database-version.md）；CRINFO/TMPLVN/
                    // session DAB tag 又分别只说明创建工具、模板兼容版本与最后写入引擎，
                    // 仍不能可靠双向选版。选版本的唯一来源是 DbOption 的 e3d_version。
                    // 之前这里拿 detect_* 的失败当 Meta blocker
                    // 并把 SYS 文件跳掉——那样每次启动必中，手动模式也中。读不出证据只是
                    // 少一行诊断，SYS 照常往下走；文件真坏，后面的头解析 / MDB 解析会
                    // 用自己的原因报出来。
                    let e3d_version = configured_e3d_version_label();
                    let header = read_header_diagnostics_summary(path);
                    match e3d_io::database_version_evidence(path) {
                        Ok(evidence) => {
                            let msg = format!(
                                "[{origin}] SYS E3D 版本证据: project={project} file={} \
                                 dbnum={db_no} e3d_version={e3d_version} {} {header}\
                                 （仅诊断，不用于选版本）",
                                path.display(),
                                version_evidence_summary(&evidence)
                            );
                            log::info!("{msg}");
                            println!("{msg}");
                        }
                        Err(error) => {
                            let reason = error.to_string();
                            let msg = format!(
                                "[{origin}] SYS E3D 版本证据读取失败（仅诊断，不阻塞）: \
                                 project={project} file={} dbnum={db_no} \
                                 e3d_version={e3d_version} {header}；原因: {reason}",
                                path.display()
                            );
                            log::warn!("{msg}");
                            eprintln!("{msg}");
                        }
                    }
                }
                // 本期 MDB 声明的设计库（SYS meta 例外），与手动路径共用（`in_scope`）。
                let in_scope = self.in_scope(&scope, &project, &db_type, db_no);
                if !in_scope {
                    if is_foreign_runtime_sys(&self.db_option, &project, &db_type) {
                        sweep_log::note(format!(
                            "[{origin}] 忽略非主项目的运行态系统库: project={project} \
                             db_type={db_type} dbnum={db_no} file={file_name}\
                             （dbnum 只在项目内唯一，本库只承载主项目 {} 的系统库）",
                            self.db_option.project_name
                        ));
                        continue;
                    }
                    // 先分桶再入账：监听限定、调试限定与 MDB 范围是三种成因，聚合
                    // 也得各说各话（与 skip_reason 的分发顺序一致——监听门、调试门
                    // 在前，因为 in_scope_with 里范围判定压根没轮到执行）。
                    if !watch_scope_admits(&db_type, db_no) {
                        watch_excluded.push(format!("{db_type}:{db_no}"));
                        continue;
                    }
                    if !debug_scope_admits(&db_type, db_no) {
                        debug_excluded.push(format!("{db_type}:{db_no}"));
                        continue;
                    }
                    // 逐个打印会在整面重扫时刷屏（AvevaMarineSample 目录里躺着
                    // 287 个 DESI，MDB 只声明 29 个），聚合成一句收在循环外。
                    // DICT 由共享清单选择器裁决并由 UpdateScope 放行（SYS meta），CATA
                    // 在上面已经拐去目录版本观察，都不会落入这里；因此所有真正范围外
                    // 的文件都直接跳过。
                    out_of_scope.push(format!("{db_type}:{db_no}"));
                    continue;
                }
                // 抽取家族裁决仅阻断实际会执行的库。Watch Scope 下引入额外
                // 项目只是为了建立 CATA/PROP 依赖身份；该项目内与 8000 无关的
                // DESI 副本不得把 8000 的 Design 阶段变成 blocker。DICT 由
                // 权威清单选主后仍会进入这里，其身份冲突继续严格阻断；CATA 的
                // 同号冲突在 `catalogue_manifest_for_dirs` 里裁（Catalogue 相 blocker）。
                if extract_parents.contains(path) {
                    println!(
                        "[{origin}] 抽取树父层由叶子代表（dbnum={db_no}），本轮不单独登记: {}",
                        path.display()
                    );
                    continue;
                }
                if let Some((filename_dbnum, header_dbnum)) = extract_mismatches.get(path) {
                    blocked_dupes.insert(
                        (project.clone(), db_no),
                        crate::data_interface::initialization_phase::DataPhase::of_db_type(
                            &db_type,
                        ),
                    );
                    println!(
                        "F6 文件名库号与文件头不一致（filename={filename_dbnum} header={header_dbnum}），\
                         {}项目 {} 的 dbnum={db_no}：{}",
                        if block_file_identity_conflicts {
                            "阻断"
                        } else {
                            "仅记录并跳过"
                        },
                        project,
                        path.display()
                    );
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        None,
                        None,
                        crate::data_interface::essential_data::Sighting::Blocked(format!(
                            "文件名库号与文件头不一致（文件名 {filename_dbnum}，文件头 {header_dbnum}），这个库不入队"
                        )),
                    );
                    continue;
                }
                if extract_dupes.contains(&(project.clone(), db_no)) {
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        None,
                        None,
                        crate::data_interface::essential_data::Sighting::Blocked(
                            "同一项目内同库号有多个抽取或副本，这个库不入队".to_string(),
                        ),
                    );
                    blocked_dupes.insert(
                        (project.clone(), db_no),
                        crate::data_interface::initialization_phase::DataPhase::of_db_type(
                            &db_type,
                        ),
                    );
                    println!(
                        "F6 发现项目 {} 内同 dbnum={} 的多个抽取/副本，{}该 dbnum：{}",
                        project,
                        db_no,
                        if block_file_identity_conflicts {
                            "阻断"
                        } else {
                            "仅记录并跳过"
                        },
                        path.display()
                    );
                    continue;
                }
                manifest_totals.push((
                    crate::data_interface::initialization_phase::DataPhase::of_db_type(&db_type),
                    project.clone(),
                    db_no,
                ));
                // 读不出最新会话号：跳过该文件**并记进阶段 blockers**。老写法
                // `.unwrap_or_default()` 把读失败吞成 0：对 applied > 0 的库伪造出
                // 「文件回退」，把假观察值（file_latest_sesno = 0）写进登记行，还让
                // 控制台播报一次实际不会发生的整库重建——reinit 形状 1..=0 过不了
                // 入队的 covers 守卫，日志与事实不符（2026-08-13 审计 P1）。
                // 只 warn 不记 blocker 也不行（2026-08-17 审核 P1）：ADR-025 的清单
                // 会在缺着这个库的情况下宣告 data_ready、模型门照开，而 DICT/CATA
                // 头不可读是阻断 Meta 的（§6）——同一种「观察不完整」不能两副面孔。
                // 读失败多为共享盘瞬态，周期对账重扫（默认 300s）恢复即解。
                let file_latest_sesno = match prefetched_or_live_sesno(path, &prefetched_sesnos).await {
                    Ok(sesno) => sesno,
                    Err(error) => {
                        let phase =
                            crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                &db_type,
                            );
                        let msg = format!(
                            "[{origin}] 无法读取最新会话的数据库文件 {}（本轮不入队，该阶段保持未就绪）: {error}",
                            path.display()
                        );
                        log::warn!("{msg}");
                        eprintln!("{msg}");
                        let blocker_msg =
                            format!("dbnum={db_no} 最新会话号读取失败: {}", path.display());
                        phase_blockers.push(
                            if phase == crate::data_interface::initialization_phase::DataPhase::Meta
                            {
                                crate::data_interface::initialization_phase::PhaseBlocker::new(
                                    phase,
                                    blocker_msg,
                                )
                                .scoped_to(db_no)
                                .with_project(project.clone())
                            } else {
                                crate::data_interface::initialization_phase::PhaseBlocker::new(
                                    phase,
                                    blocker_msg,
                                )
                                .with_dbnum(db_no)
                                .with_project(project.clone())
                            },
                        );
                        crate::data_interface::essential_data::sighted(
                            &mut essential_seen,
                            &db_type,
                            db_no,
                            &project,
                            file_name,
                            None,
                            None,
                            crate::data_interface::essential_data::Sighting::Unreadable(format!(
                                "最新会话号读取失败：{error}"
                            )),
                        );
                        continue;
                    }
                };
                log::debug!("扫描 {path:?}: file_latest_sesno={file_latest_sesno}");

                // 建立文件名到完整路径的映射
                self.watcher
                    .file_name_full_path_map
                    .insert(file_name.to_owned(), path.to_path_buf());

                // F6：同一 dbnum 出现多个文件 → 阻断该 dbnum（不自动挑选）。
                //
                // 必须先于 scan_and_check_file（2026-07-26 审计 B3）：record_scan 按 dbnum
                // UPSERT 身份字段（file_name/file_path/file_size/file_latest_sesno），重复
                // 文件一旦先落库，就会把首见文件的身份覆盖掉，此后即使阻断该 dbnum，
                // dbnum_watermark 里记的也已经是「后来那个」文件，回退/迁移检测的基准被污染。
                //
                // 键是 (归属项目, dbnum) 而不是单独的 dbnum：不同项目各自的 sys 库
                // （amssys / acpsys / zdjsys）天然共用 dbnum=8191，只按 dbnum 判重会把
                // 三个正常的库一起阻断。同项目内的人手副本仍然照旧被拦住。
                if let Some(prev) = seen_dbnums.insert((project.clone(), db_no), path.to_path_buf())
                {
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        Some(file_latest_sesno as i32),
                        None,
                        crate::data_interface::essential_data::Sighting::Blocked(
                            "同一项目内同库号有多个文件，这个库不入队".to_string(),
                        ),
                    );
                    blocked_dupes.insert(
                        (project.clone(), db_no),
                        crate::data_interface::initialization_phase::DataPhase::of_db_type(
                            &db_type,
                        ),
                    );
                    println!(
                        "F6 发现项目 {} 内同 dbnum={} 的多个文件，{}该 dbnum：{:?} / {:?}",
                        project,
                        db_no,
                        if block_file_identity_conflicts {
                            "阻断"
                        } else {
                            "仅记录并跳过"
                        },
                        prev,
                        path
                    );
                    continue;
                }
                // F6：文件观察落库 + 回退/迁移检测；回退按整库重建入队（ADR-021），
                // 其余阻断类异常跳过（水位不回退）。
                let check = self
                    .scan_and_check_file(
                        &project,
                        path,
                        file_name,
                        &db_type,
                        db_no,
                        file_latest_sesno as i32,
                    )
                    .await;
                if check.gate == ScanGate::Blocked {
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        Some(file_latest_sesno as i32),
                        None,
                        crate::data_interface::essential_data::Sighting::Blocked(
                            "文件身份或观察异常，这个库这一轮不入队".to_string(),
                        ),
                    );
                    if block_file_identity_conflicts {
                        phase_blockers.push(
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                    &db_type,
                                ),
                                format!("dbnum={db_no} 文件身份/观察裁决阻断: {}", path.display()),
                            )
                            .with_dbnum(db_no)
                            .with_project(project.clone()),
                        );
                    } else {
                        sweep_log::note(format!(
                            "[{origin}] dbnum={db_no} 文件身份/观察异常仅记录并跳过，不阻断其余库初始化: {}",
                            path.display()
                        ));
                        manifest_totals.retain(|(_, owner_project, manifest_dbnum)| {
                            owner_project != &project || *manifest_dbnum != db_no
                        });
                    }
                    continue;
                }

                // 失败过的库不再自动重跑（进程内账本，见 batch_worker 的
                // `BatchFailureLedger`）：数据批次第一次失败就记失败日志并停。
                // park 不是放行——记 blocker 让该阶段可见地不就绪；文件长出新会话
                // （查询内部顺带清账）或人工执行（显式清零）后才会再跑。
                // 对 Reinit 与普通窗口一视同仁。
                if let Some(parked) = crate::data_interface::batch_worker::batch_failure_parked(
                    db_no,
                    file_latest_sesno as i32,
                ) {
                    let phase =
                        crate::data_interface::initialization_phase::DataPhase::of_db_type(&db_type);
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        Some(file_latest_sesno as i32),
                        None,
                        crate::data_interface::essential_data::Sighting::Parked,
                    );
                    log_and_record_parked(
                        origin,
                        db_no,
                        &db_type,
                        &project,
                        phase,
                        path.to_str(),
                        &parked,
                    );
                    if phase == crate::data_interface::initialization_phase::DataPhase::Meta {
                        skip_lift_meta_dbnums.push(db_no);
                    } else {
                        phase_blockers.push(
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                phase,
                                format!(
                                    "dbnum={db_no} 数据批次已失败（同右端第 {} 次），已暂停自动重试\
                                     （新会话或人工执行恢复）",
                                    parked.streak
                                ),
                            )
                            .scoped_to(db_no)
                            .with_project(project.clone()),
                        );
                    }
                    continue;
                }

                // 回退：按首次导入形状入队重建批次，绕过 discover_batch——那道门
                // 的「水位已覆盖」早退（file_latest <= applied）对回退恒成立，而
                // 这里的依据是 F6 裁决，不是水位比对。
                if check.gate == ScanGate::Reinit {
                    crate::data_interface::essential_data::sighted(
                        &mut essential_seen,
                        &db_type,
                        db_no,
                        &project,
                        file_name,
                        Some(file_latest_sesno as i32),
                        Some(0),
                        crate::data_interface::essential_data::Sighting::Queued,
                    );
                    params.insert(
                        path.to_path_buf(),
                        self.reinit_batch(
                            &project,
                            path,
                            &db_type,
                            db_no,
                            file_latest_sesno as i32,
                            check.previous_observed_sesno,
                        )
                        .await,
                    );
                    continue;
                }

                // 需不需要更新只看「文件会话号 vs 水位」；从未解析（水位 0）的库
                // 同样入队，worker 执行体的 `needs_initial_load` 会把基线接管过去
                // （与手动路径同口径——两条路径合流后只剩这一份判定）。唯一例外是
                // 初始化准入门：开关关着时从未应用过的库不入队，进桶等收尾汇总。
                match self
                    .discover_batch(
                        &project,
                        path,
                        &db_type,
                        db_no,
                        file_latest_sesno as i32,
                        check.previous_observed_sesno,
                    )
                    .await
                {
                    Ok(DiscoveryOutcome::Batch(found)) => {
                        crate::data_interface::essential_data::sighted(
                            &mut essential_seen,
                            &db_type,
                            db_no,
                            &project,
                            file_name,
                            Some(file_latest_sesno as i32),
                            Some(found.applied_sesno),
                            crate::data_interface::essential_data::Sighting::Queued,
                        );
                        params.insert(path.to_path_buf(), found);
                    }
                    Ok(DiscoveryOutcome::AwaitingManualInitialization) => {
                        awaiting_manual_init.push(db_no);
                    }
                    Ok(DiscoveryOutcome::UpToDate) => {
                        if crate::data_interface::initialization_phase::DataPhase::of_db_type(
                            &db_type,
                        ) == crate::data_interface::initialization_phase::DataPhase::Meta
                        {
                            skip_lift_meta_dbnums.push(db_no);
                        }
                        crate::data_interface::essential_data::sighted(
                            &mut essential_seen,
                            &db_type,
                            db_no,
                            &project,
                            file_name,
                            Some(file_latest_sesno as i32),
                            Some(file_latest_sesno as i32),
                            crate::data_interface::essential_data::Sighting::UpToDate,
                        );
                    }
                    Err(error) => {
                        crate::data_interface::essential_data::sighted(
                            &mut essential_seen,
                            &db_type,
                            db_no,
                            &project,
                            file_name,
                            Some(file_latest_sesno as i32),
                            None,
                            crate::data_interface::essential_data::Sighting::Blocked(format!(
                                "判断初始化窗口失败：{error:#}"
                            )),
                        );
                        phase_blockers.push(
                            crate::data_interface::initialization_phase::PhaseBlocker::new(
                                crate::data_interface::initialization_phase::DataPhase::of_db_type(
                                    &db_type,
                                ),
                                format!(
                                    "dbnum={db_no} 判断初始化窗口失败（{}）: {error:#}",
                                    path.display()
                                ),
                            )
                            .with_dbnum(db_no)
                            .with_project(project.clone()),
                        );
                    }
                }
            }
        }

        // 范围外的库一条条打会刷屏，一条不打又会让「我明明改了这个库」无处对账
        // ——按 MDB 口径报一次总数与样本，人一眼能判断是不是自己要的那个库落在外面。
        if !out_of_scope.is_empty() {
            let sample = out_of_scope.iter().take(12).join("、");
            sweep_log::note(format!(
                "[{origin}] {} 个库不在 MDB {} 的声明名单里，也不在 extra_element_dbnums 补充名单里，\
                 本轮不入队（本期声明 {} 个 DESI，补充 {} 个）：{sample}{}",
                out_of_scope.len(),
                scope.mdb(),
                scope.declared_desi().count(),
                scope.extra_dbnums().count(),
                if out_of_scope.len() > 12 { " …" } else { "" }
            ));
        }
        if !watch_excluded.is_empty() {
            let sample = watch_excluded.iter().take(12).join("、");
            let (watch_dbnums, watch_origin) = watch_scope::resolved();
            sweep_log::note(format!(
                "[{origin}] {} 个库被 {} {} 监听限定跳过（来自{}；这是监听限定，\
                 不是 MDB 范围判定——这些库在不在 MDB 名单里，本轮没有问过）：{sample}{}",
                watch_excluded.len(),
                watch_scope::WATCH_CONFIG_KEY,
                watch_dbnums.iter().join(","),
                watch_origin.describe(),
                if watch_excluded.len() > 12 {
                    " …"
                } else {
                    ""
                }
            ));
        }
        if !debug_excluded.is_empty() {
            let sample = debug_excluded.iter().take(12).join("、");
            sweep_log::note(format!(
                "[{origin}] {} 个库被 --debug-dbnum {} 调试限定跳过（这是调试限定，\
                 不是 MDB 范围判定——这些库在不在 MDB 名单里，本轮没有问过）：{sample}{}",
                debug_excluded.len(),
                debug_scope::dbnums().iter().join(","),
                if debug_excluded.len() > 12 {
                    " …"
                } else {
                    ""
                }
            ));
        }
        // 初始化准入门的桶。快照**每轮无条件更新**（整面覆写、子集补扫只并入）——
        // 手动初始化完成后下一轮重扫把 /health 那一格自己清掉；桶空时不占一行日志。
        awaiting_manual_init.sort_unstable();
        awaiting_manual_init.dedup();
        record_awaiting_manual_init(&awaiting_manual_init, surface == SweepSurface::Full);
        if !awaiting_manual_init.is_empty() {
            let sample = awaiting_manual_init.iter().take(12).join("、");
            sweep_log::note(format!(
                "[{origin}] {} 个库从未初始化，本轮自动发现不入队（auto_initialize_new_dbnums=false，\
                 等 plant-ui 手动更新初始化；配置该键 / AIOS_AUTO_INITIALIZE_NEW_DBNUMS / \
                 serve --auto-initialize-new-dbnums 可回自动。这些库在范围内、盘上有文件——\
                 这不是 MDB 范围判定，也不是监听/调试限定）：{sample}{}",
                awaiting_manual_init.len(),
                if awaiting_manual_init.len() > 12 {
                    " …"
                } else {
                    ""
                }
            ));
        }
        // 第四句：范围之内**声明了、本轮却没在盘上解析到文件**的设计库。上面三个桶
        // 都是从盘上有的文件出发分的，这样的库在哪个桶里都不会出现，数据面对它一声
        // 不响——此前只有骨架装载的 `problems` 与手动预览的 `not_in_project` 看得见它
        // （2026-09-07 现场的 6003 SCBDESI 就是这样）。
        //
        // 「范围之内」按 2026-09-08 共识 d-25：增量数据面的范围 = MDB 声明的 DESI ∩
        // 监听限定 ∩ 调试限定。域外的库不进这一句——它们不是「没文件」，是本轮
        // 「没有问过」，上面两个限定桶已经替它们说过话了。只点名、不记 blocker、
        // 不改范围定义；子集补扫没看其余目录，没资格说这句（`SweepSurface`）。
        if surface == SweepSurface::Full {
            let unseen_declared: Vec<u32> = scope
                .declared_desi()
                .filter(|dbnum| {
                    watch_scope_admits("DESI", *dbnum) && debug_scope_admits("DESI", *dbnum)
                })
                .filter(|dbnum| !seen_design_dbnums.contains(dbnum))
                .collect();
            if !unseen_declared.is_empty() {
                let sample = unseen_declared.iter().take(12).join("、");
                sweep_log::note(format!(
                    "[{origin}] {} 个 MDB {} 声明的设计库本轮在监控目录里没有解析到文件，\
                     数据面无从核对其水位（盘上没有这个库号的 DESI/ISOD 文件，或文件头读不出\
                     ——后者上面已逐个点名；只点名，不记 blocker）：{sample}{}",
                    unseen_declared.len(),
                    scope.mdb(),
                    if unseen_declared.len() > 12 {
                        " …"
                    } else {
                        ""
                    }
                ));
            }
        }
        // 目录库（H1，2026-09-08）：数据面不收它们，但模型面要知道目录换了版。整面重扫把
        // 本轮看到的每个目录库正本的最新会话交给模型面与上一轮比，前移了才开一次目录版本
        // 核对（另起任务，不在这里等）；周期对账那一拍强制复核一次，兜住 sweep 看不见的
        // 形状（启动那次反查失败、目录文件不在监控目录里）。子集补扫没看其余目录，不交。
        if surface == SweepSurface::Full {
            let observed = catalogue_observed.len();
            let verdict =
                crate::data_interface::model_coverage::reconcile_catalogue_versions_after_sweep(
                    origin,
                    catalogue_observed,
                    origin == "reconcile",
                );
            match verdict {
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Run { trigger } => {
                    sweep_log::note(format!(
                        "[{origin}] 目录版本核对已另起任务（{trigger}，本轮观察到 {observed} 个目录库）：\
                     目录库不进数据批次，前移只触发模型面重算引用它的根；结果见 /health.catalogue_reconcile"
                    ))
                }
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Seeded => {
                    log::debug!(
                        "[{origin}] 首轮 sweep 记下 {observed} 个目录库的最新会话；启动那次目录版本核对归 reconcile_model_coverage_at_startup"
                    )
                }
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Unchanged => {}
            }
            if !catalogue_unreadable.is_empty() {
                sweep_log::note(format!(
                    "[{origin}] {} 个目录库最新会话号读取失败，本轮不据它们判目录前移（未知，\
                     不是「没变」）：{}",
                    catalogue_unreadable.len(),
                    catalogue_unreadable.iter().take(12).join("、")
                ));
            }
        }

        // F6：移除被判为「同 dbnum 多文件」的文件。冲突库始终不入队；严格模式
        // 追加阶段 blocker，默认模式只把完整问题收进重扫日志。
        if !blocked_dupes.is_empty() {
            if block_file_identity_conflicts {
                phase_blockers.extend(blocked_dupes.iter().map(|((project, dbnum), phase)| {
                    crate::data_interface::initialization_phase::PhaseBlocker::new(
                        *phase,
                        format!("项目 {project} 内 dbnum={dbnum} 同号多文件"),
                    )
                    .with_dbnum(*dbnum)
                    .with_project(project.clone())
                }));
            } else {
                let sample = blocked_dupes
                    .keys()
                    .take(12)
                    .map(|(project, dbnum)| format!("{project}:{dbnum}"))
                    .join("、");
                sweep_log::note(format!(
                    "[{origin}] {} 个文件身份冲突仅记录并跳过，不阻断其余库初始化：{sample}{}",
                    blocked_dupes.len(),
                    if blocked_dupes.len() > 12 { " …" } else { "" }
                ));
            }
            params.retain(|_p, found| {
                !blocked_dupes.contains_key(&(found.project.clone(), found.dbnum))
            });
            manifest_totals.retain(|(_, project, dbnum)| {
                !blocked_dupes.contains_key(&(project.clone(), *dbnum))
            });
        }

        // 等所有文件检查完毕后，逐条入队；执行与发布归数据批次 worker。
        if !params.is_empty() {
            log::info!("[{origin}] 重扫待入队批次数: {}", params.len());
        }
        let precomputed_fingerprints = precompute_locator_fingerprints_from_facts(
            &dir_facts,
            &watch_dirs,
            surface,
            &cata_dependencies,
            &dependency_identities,
        )
        .await;
        // 入队之前报账：启动那一步轮询时看到的是「已发现、等入队」，不会在行还没排上的空档里误判成没活了。
        // 这一轮挡着 Meta 相的整相阻断（有候选文件连头都读不出、目录清单读不出、同号多文件……）一并报：挡着的时候
        // 这一相的行一条都出不了队，那本账据此约重试，ADR-110）。
        let essential_blocked = phase_blockers
            .iter()
            .filter(|blocker| {
                blocker.phase == crate::data_interface::initialization_phase::DataPhase::Meta
                    && blocker.blocks_whole_phase()
            })
            .map(|blocker| blocker.message.clone())
            .collect::<Vec<_>>();
        let unblocked_meta = crate::data_interface::essential_data::record_sweep(
            surface == SweepSurface::Full,
            essential_seen,
            essential_unidentified,
            essential_blocked,
        );
        if !unblocked_meta.is_empty() {
            phase_blockers.retain(|blocker| {
                let drop_blocker = blocker.phase
                    == crate::data_interface::initialization_phase::DataPhase::Meta
                    && blocker.dbnum_scoped
                    && blocker
                        .dbnum
                        .is_some_and(|db| unblocked_meta.contains(&db));
                if drop_blocker {
                    let msg = format!(
                        "[{origin}] dbnum={} 必备数据文件读取失败已达上限或已就绪，已跳过阻断并记录日志（不阻断后续阶段与部署）: {}",
                        blocker.dbnum.unwrap_or_default(),
                        blocker.message
                    );
                    log::error!("{msg}");
                    eprintln!("{msg}");
                }
                !drop_blocker
            });
            skip_lift_meta_dbnums.extend(unblocked_meta);
        }
        self.enqueue_discovered(
            origin,
            Self::sweep_holds_rows(),
            params,
            phase_blockers,
            shadowed,
            manifest_totals
                .into_iter()
                .map(|(phase, _, _)| phase)
                .collect(),
            cata_dependencies,
            dependency_identities,
            precomputed_fingerprints,
            false,
            skip_lift_meta_dbnums,
        );

        sweep_log::finish(origin, time.elapsed());

        anyhow::Ok(())
    }

    /// 文件事件快道（增量重扫）：只逐文件核对本轮变了的那几份候选，不走全目录枚举。
    ///
    /// 远端共享盘上整面重扫（枚举 + 逐文件读头 + 逐文件会话页）是分钟级，SAVEWORK
    /// 事件若每一拍都全扫，「检出→入队」就被它拖住——事件明明已经点名了哪几份文件。
    /// 这里复用整面重扫的同一条逐文件管线：归属项目、监听/调试限定、MDB 范围门、
    /// 抽取家族判决（用整扫缓存的最近一次判决）、F6 观察落库与回退/迁移分类、
    /// 失败账本 park、水位比对、入队——门一个不少，只是候选集从「盘上全部」换成
    /// 「事件报来的那几份」。
    ///
    /// 快道答不了的形状**升格为整面重扫**而不是就地猜：
    /// - 库类型是 SYS meta（DICT/SYST/COMM/MISC/GLB/GLOB）：成员名单与选主裁决
    ///   只长在整面清单上；
    /// - 头读不出 / 文件已消失 / 同批事件里同号多文件：判重要看全集；
    /// - 登记行指向别的路径且那个文件还在盘上：疑似身份冲突，全扫裁决；
    /// - 还没有一轮整面重扫的抽取家族判决：单文件事件分不清身份。
    /// CATA 例外：它不进数据面，观察按 (库号,文件) 键部分并入，前移仍触发目录核对。
    async fn sweep_changed_files(
        &self,
        origin: &str,
        changed: &BTreeSet<PathBuf>,
    ) -> anyhow::Result<DirtySweepVerdict> {
        let watched_dir_keys = watched_dir_key_set(&self.watch_dirs());
        // 黑名单 + AVEVA 库命名白名单，与整扫、watcher 回调共用同一谓词——事件
        // 报来的非候选文件（临时文件、副本改名途中）与被监控目录本身（如 *000）不进快道，也不值得升格。
        let paths: Vec<PathBuf> = changed
            .iter()
            .filter(|path| {
                is_candidate_db_file(path.as_path())
                    && !is_watched_dir_path(path.as_path(), &watched_dir_keys)
            })
            .cloned()
            .collect();
        if paths.is_empty() {
            return Ok(DirtySweepVerdict::Done);
        }

        let scope = match self.update_scope(None).await {
            Ok(scope) => scope,
            Err(error) => {
                return Ok(DirtySweepVerdict::Escalate(format!(
                    "本期执行范围解不出来（{error:#}），交整面重扫判定"
                )));
            }
        };
        let Some(verdicts) = cached_extract_verdicts() else {
            return Ok(DirtySweepVerdict::Escalate(
                "还没有一轮整面重扫的抽取家族判决，先补一轮整面重扫".into(),
            ));
        };

        // (a) 逐文件预取（remote_io）：单次 metadata（同时剔除目录）+ 戳缓存 60 字节基础头（不先调 latest_sesno）。
        let mut fetched: Vec<FetchedChangedFile> = {
            let handles = paths
                .iter()
                .map(|path| {
                    let path = path.clone();
                    remote_io(move || {
                        prefetch_changed_file_with(path, |p| try_parse_db_basic_info(p))
                    })
                })
                .collect::<Vec<_>>();
            futures::future::join_all(handles)
                .await
                .into_iter()
                .flatten()
                .collect()
        };
        // (b) 先用归属项目 + 范围/类型分类过滤；只为真正需要核对的文件经 `File::open`
        // 实读第 0 页与最新会话号（绕开 SMB 10s 元数据缓存与基础头缓存）。
        let sesno_targets: Vec<(usize, PathBuf, ChangedFileDisposition)> = fetched
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let info = item.info.as_ref()?;
                let project = owning_project_of(&self.db_option, &item.path);
                let disposition = classify_changed_file_disposition(
                    &self.db_option,
                    &scope,
                    &project,
                    &info.db_type,
                    info.db_no,
                );
                matches!(
                    disposition,
                    ChangedFileDisposition::CatalogueObserve
                        | ChangedFileDisposition::InScopeSysMeta
                        | ChangedFileDisposition::DesignInScope
                )
                .then(|| (idx, item.path.clone(), disposition))
            })
            .collect();
        if !sesno_targets.is_empty() {
            let sesno_handles = sesno_targets
                .iter()
                .map(|(idx, path, disposition)| {
                    let idx = *idx;
                    let path = path.clone();
                    let disposition = *disposition;
                    let (fallback_size, fallback_modified_ms) = fetched
                        .get(idx)
                        .map_or((0, None), |item| (item.file_size, item.modified_ms));
                    remote_io(move || {
                        let refreshed = resolve_changed_file_header_and_sesno_with(
                            &path,
                            fallback_size,
                            fallback_modified_ms,
                            |p| {
                                db_file_header::read_basic_and_latest_sesno(p)
                                    .map_err(|e| format!("{e:#}"))
                            },
                            |p| try_parse_db_basic_info(p),
                        );
                        (idx, disposition, refreshed)
                    })
                })
                .collect::<Vec<_>>();
            let mut sys_meta_retries = Vec::new();
            for (idx, disposition, refreshed) in futures::future::join_all(sesno_handles).await {
                if disposition == ChangedFileDisposition::InScopeSysMeta
                    && refreshed.sesno.is_err()
                    && refreshed.info.is_some()
                {
                    sys_meta_retries.push(idx);
                }
                if let Some(item) = fetched.get_mut(idx) {
                    item.info = refreshed.info;
                    item.file_size = refreshed.file_size;
                    item.modified_ms = refreshed.modified_ms;
                    item.sesno = Some(refreshed.sesno);
                }
            }
            // E3D `des.exe` 退出/保存时可能短暂触碰/锁住 `amscom`（COMM:8190），若头可读而
            // 会话页瞬时读败，等 150ms 后复核一次，避免无会话变化时误触发 5 目录整面重扫。
            if !sys_meta_retries.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                let retry_handles = sys_meta_retries
                    .into_iter()
                    .filter_map(|idx| {
                        let item = fetched.get(idx)?;
                        let path = item.path.clone();
                        let fallback_size = item.file_size;
                        let fallback_modified_ms = item.modified_ms;
                        Some(remote_io(move || {
                            let refreshed = resolve_changed_file_header_and_sesno_with(
                                &path,
                                fallback_size,
                                fallback_modified_ms,
                                |p| {
                                    db_file_header::read_basic_and_latest_sesno(p)
                                        .map_err(|e| format!("{e:#}"))
                                },
                                |p| try_parse_db_basic_info(p),
                            );
                            (idx, refreshed)
                        }))
                    })
                    .collect::<Vec<_>>();
                for (idx, refreshed) in futures::future::join_all(retry_handles).await {
                    if let Some(item) = fetched.get_mut(idx) {
                        item.info = refreshed.info;
                        item.file_size = refreshed.file_size;
                        item.modified_ms = refreshed.modified_ms;
                        item.sesno = Some(refreshed.sesno);
                    }
                }
            }
        }
        let probe_updates: Vec<(PathBuf, u32)> = fetched
            .iter()
            .filter_map(|item| match item.sesno {
                Some(Ok(sesno)) => Some((item.path.clone(), sesno)),
                _ => None,
            })
            .collect();

        let verdict = self
            .sweep_changed_files_on(
                &aios_core::SUL_DB,
                &scope,
                &verdicts,
                origin,
                changed.len(),
                fetched,
            )
            .await?;
        // 升格整面重扫时绝不提前推进探针缓存（避免紧接着的整面重扫若失败，探针误以为新会话已消费）。
        if matches!(verdict, DirtySweepVerdict::Done) {
            for (path, sesno) in probe_updates {
                update_probe_candidate_sesno(&path, sesno);
            }
        }
        Ok(verdict)
    }

    async fn sweep_changed_files_on(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        scope: &UpdateScope,
        verdicts: &CachedExtractVerdicts,
        origin: &str,
        changed_len: usize,
        fetched: Vec<FetchedChangedFile>,
    ) -> anyhow::Result<DirtySweepVerdict> {
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::data_interface::initialization_phase::{DataPhase, PhaseBlocker};

        let block_file_identity_conflicts = crate::options::block_file_identity_conflicts();

        let mut params: IndexMap<PathBuf, crate::data_interface::batch_scheduler::DiscoveredBatch> =
            IndexMap::new();
        let mut phase_blockers: Vec<PhaseBlocker> = Vec::new();
        let mut blocked_dupes: HashMap<(String, u32), DataPhase> = HashMap::new();
        let mut seen_dbnums: HashMap<(String, u32), PathBuf> = HashMap::new();
        let mut out_of_scope: Vec<String> = Vec::new();
        let mut debug_excluded: Vec<String> = Vec::new();
        let mut watch_excluded: Vec<String> = Vec::new();
        let mut awaiting_manual_init: Vec<u32> = Vec::new();
        // 快道自己那一小份遮蔽名单（被叶子代表的抽取父文件、被精确副本遮蔽的别名）。
        // 它只覆盖本轮变了的文件，所以调用方必须用 `merge_shadowed` 追加，
        // 不能整份替换（GitHub #167）。
        let mut shadowed: Vec<String> = Vec::new();
        let mut manifest_totals = Vec::new();
        let mut catalogue_observed: crate::data_interface::model_coverage::ObservedCatalogueFiles =
            BTreeMap::new();
        let mut escalate: Option<String> = None;
        let time = Instant::now();
        let fetched_paths: HashSet<PathBuf> = fetched.iter().map(|item| item.path.clone()).collect();
        let fetched_file_fingerprints: HashMap<PathBuf, String> = fetched
            .iter()
            .filter(|item| item.info.is_some() && item.file_size > 0 && item.modified_ms.is_some())
            .map(|item| {
                (
                    item.path.clone(),
                    crate::data_interface::cata_closure::format_file_fingerprint(
                        item.file_size,
                        item.modified_ms,
                    ),
                )
            })
            .collect();

        struct ReadyChangedFile {
            path: PathBuf,
            file_name: String,
            project: String,
            db_type: String,
            db_no: u32,
            file_latest_sesno: u32,
        }

        enum DeferredDesignSkip {
            Mismatch {
                project: String,
                db_no: u32,
                db_type: String,
                path: PathBuf,
                filename_dbnum: u32,
                header_dbnum: u32,
            },
            Dupe {
                project: String,
                db_no: u32,
                db_type: String,
                path: PathBuf,
            },
            StateReadError {
                project: String,
                db_no: u32,
                db_type: String,
                path: PathBuf,
                error: String,
            },
            SesnoReadError {
                project: String,
                db_no: u32,
                db_type: String,
                path: PathBuf,
                detail: String,
            },
        }

        let mut ready_candidates: Vec<ReadyChangedFile> = Vec::new();
        let mut runtime_sys_appends: Vec<ReadyChangedFile> = Vec::new();
        let mut deferred_skips: Vec<DeferredDesignSkip> = Vec::new();
        let mut catalogue_unreadable_paths: Vec<(u32, PathBuf)> = Vec::new();
        sweep_log::begin(origin);

        // Phase 1: 只读校验与升格判断——绝不修改 SurrealDB / 全局状态或提前刷出 Phase 2 日志。
        for FetchedChangedFile {
            path,
            file_size,
            modified_ms: _,
            info,
            sesno,
        } in fetched
        {
            let Some(DbBasicInfo {
                db_type,
                ses_pgno: _,
                db_no,
            }) = info
            else {
                escalate = Some(format!(
                    "{} 在事件后读不到库文件头（写途中、被替换或已删除），交整面重扫判定",
                    path.display()
                ));
                break;
            };
            let path = path.as_path();
            let file_name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_owned();

            // 归属项目取自「文件落在哪个监控目录下」（与整扫同一谓词）。
            let project = owning_project_of(&self.db_option, path);
            match classify_changed_file_disposition(
                &self.db_option,
                scope,
                &project,
                &db_type,
                db_no,
            ) {
                ChangedFileDisposition::CatalogueObserve => {
                    // 目录库：不进数据面，按 (库号,文件) 键部分并入观察表，前移仍触发核对。
                    match sesno {
                        Some(Ok(s)) => {
                            catalogue_observed.insert((db_no, path.to_path_buf()), s);
                        }
                        _ => {
                            catalogue_unreadable_paths.push((db_no, path.to_path_buf()));
                        }
                    }
                    continue;
                }
                ChangedFileDisposition::SkipForeignOrOutOfScope => {
                    // 别的项目的运行态系统库或设计库、或范围外 PADD/PROP 等：不进快道，也不升格整面重扫。
                    continue;
                }
                ChangedFileDisposition::WatchExcluded => {
                    watch_excluded.push(format!("{db_type}:{db_no}"));
                    continue;
                }
                ChangedFileDisposition::DebugExcluded => {
                    debug_excluded.push(format!("{db_type}:{db_no}"));
                    continue;
                }
                ChangedFileDisposition::OutOfScope => {
                    out_of_scope.push(format!("{db_type}:{db_no}"));
                    continue;
                }
                ChangedFileDisposition::InScopeSysMeta => {
                    // 仅对真正有变化/未知状态的在范围 SYS meta 升格；E3D SAVEWORK 仅触碰 mtime
                    // 而会话号与大小均未改变时跳过，避免触发整面重扫；COMM/MISC/GLB/GLOB
                    // 仅追加运行期页（文件只增不缩、会话号仍等于已追平水位）时也在 Phase 2
                    // 刷入 file_size 观察值而不触发整面重扫。
                    let state = DbnumState::read_on(db, db_no).await.ok().flatten();
                    let unchanged = if let Some(Ok(file_latest_sesno)) = sesno
                        && let Some(ref state) = state
                    {
                        is_unchanged_sys_meta_state(
                            state,
                            &project,
                            path,
                            &db_type,
                            file_size,
                            file_latest_sesno,
                        )
                    } else {
                        false
                    };
                    if unchanged {
                        continue;
                    }
                    if let Some(Ok(file_latest_sesno)) = sesno
                        && let Some(ref state) = state
                        && is_runtime_sys_append_without_sesno_change(
                            state,
                            &project,
                            path,
                            &db_type,
                            file_size,
                            file_latest_sesno,
                        )
                    {
                        runtime_sys_appends.push(ReadyChangedFile {
                            path: path.to_path_buf(),
                            file_name,
                            project,
                            db_type,
                            db_no,
                            file_latest_sesno,
                        });
                        continue;
                    }
                    let detail = sys_meta_escalation_detail(
                        state.as_ref(),
                        &project,
                        path,
                        &db_type,
                        file_size,
                        sesno.as_ref(),
                    );
                    escalate = Some(format!(
                        "{}（{db_type}:{db_no}）是系统/成员库（{detail}），单文件事件替不了整面名单，交整面重扫",
                        path.display()
                    ));
                    break;
                }
                ChangedFileDisposition::DesignInScope => {}
            }

            if seen_dbnums
                .insert((project.clone(), db_no), path.to_path_buf())
                .is_some()
            {
                escalate = Some(format!(
                    "同批事件里 dbnum={db_no} 出现多个文件，判重要看全集，交整面重扫"
                ));
                break;
            }
            // 抽取家族判决（整扫缓存的那一份）：被代表的父/别名、名头不符、同号多文件。
            if verdicts.represented.contains(path) {
                // 与整扫同形状的遮蔽串：这一份文件被叶子/精确副本代表，自己不进数据面。
                // 记进本轮 `shadowed` 让 `/health` 点得出它，而不是静默跳过。
                shadowed.push(format!(
                    "{db_type}:{db_no}:{project}:{}",
                    path.display()
                ));
                continue;
            }
            if let Some((filename_dbnum, header_dbnum)) = verdicts.mismatches.get(path) {
                deferred_skips.push(DeferredDesignSkip::Mismatch {
                    project,
                    db_no,
                    db_type,
                    path: path.to_path_buf(),
                    filename_dbnum: *filename_dbnum,
                    header_dbnum: *header_dbnum,
                });
                continue;
            }
            if verdicts.dupes.contains(&(project.clone(), db_no)) {
                deferred_skips.push(DeferredDesignSkip::Dupe {
                    project,
                    db_no,
                    db_type,
                    path: path.to_path_buf(),
                });
                continue;
            }

            // 登记行身份护栏：登记指向别的路径且那文件还在盘上 → 疑似同号多文件，
            // 全扫才有全集可裁（已消失的是合法 PathMigrated，照走分类管线）。
            let existing_state = match DbnumState::read_on(db, db_no).await {
                Ok(Some(state)) => {
                    let stored = PathBuf::from(&state.file_path);
                    let stored_differs = !state.file_path.is_empty()
                        && crate::data_interface::project_paths::path_key(&stored)
                            != crate::data_interface::project_paths::path_key(path);
                    let stored_exists = if stored_differs {
                        let stored_probe = stored.clone();
                        remote_io(move || stored_probe.is_file()).await
                    } else {
                        false
                    };
                    if stored_exists {
                        escalate = Some(format!(
                            "dbnum={db_no} 登记文件 {} 仍在盘上，事件文件 {} 疑似同号多文件，交整面重扫",
                            stored.display(),
                            path.display()
                        ));
                        break;
                    }
                    Some(state)
                }
                Ok(None) => None,
                Err(error) => {
                    deferred_skips.push(DeferredDesignSkip::StateReadError {
                        project,
                        db_no,
                        db_type,
                        path: path.to_path_buf(),
                        error: format!("{error:#}"),
                    });
                    continue;
                }
            };

            // 读不出最新会话号：记阶段 blocker + 跳过（同整扫口径），不升格——
            // 共享盘瞬态读失败由周期对账兜底，blocker 让该阶段可见地不就绪。
            let file_latest_sesno = match sesno {
                Some(Ok(s)) => s,
                other => {
                    let detail = match other {
                        Some(Err(e)) => e,
                        _ => "会话页读不到".to_string(),
                    };
                    deferred_skips.push(DeferredDesignSkip::SesnoReadError {
                        project,
                        db_no,
                        db_type,
                        path: path.to_path_buf(),
                        detail,
                    });
                    continue;
                }
            };

            // 会话号、大小、路径均未变且应用水位已追平时跳过 `scan_and_check_file` 写库与
            // `discover_batch` 二次读取，避免无会话前进的 mtime 抖动制造 SurrealDB 读写开销。
            if let Some(ref state) = existing_state
                && is_unchanged_caught_up_desi_state(
                    state,
                    &project,
                    path,
                    &db_type,
                    file_size,
                    file_latest_sesno,
                )
            {
                let backed = state.confirmed_empty_baseline_sesno == Some(state.applied_sesno)
                    || crate::data_interface::manual_update::dbnum_has_any_pe_row_on(db, db_no)
                        .await
                        .unwrap_or(false);
                if backed {
                    continue;
                }
            }

            ready_candidates.push(ReadyChangedFile {
                path: path.to_path_buf(),
                file_name,
                project,
                db_type,
                db_no,
                file_latest_sesno,
            });
        }

        // 升格前绝不写 `record_observation_on` / `catalogue_observed` / `awaiting_manual_init`：
        // 否则先于升格条件处理到的库会被提前把 `file_latest_sesno` 推到最新，紧接着升格出来的
        // 整面重扫就会把 `previous_observed_sesno` 冻结成新值，导致 `merged_sesnos` 变成空数组。
        if let Some(reason) = escalate {
            sweep_log::finish(origin, time.elapsed());
            return Ok(DirtySweepVerdict::Escalate(reason));
        }

        // Phase 2: 本轮确认不升格后再写观察水位、记录 blocker/冲突、同步目录观察/桶汇总并入队。
        for (db_no, path) in catalogue_unreadable_paths {
            log::warn!(
                "[{origin}] 目录库 dbnum={db_no} 最新会话号读取失败，本轮不据它判目录前移: {}",
                path.display()
            );
        }
        for skip in deferred_skips {
            match skip {
                DeferredDesignSkip::Mismatch {
                    project,
                    db_no,
                    db_type,
                    path,
                    filename_dbnum,
                    header_dbnum,
                } => {
                    blocked_dupes
                        .insert((project.clone(), db_no), DataPhase::of_db_type(&db_type));
                    println!(
                        "F6 文件名库号与文件头不一致（filename={filename_dbnum} header={header_dbnum}），\
                         {}项目 {} 的 dbnum={db_no}：{}",
                        if block_file_identity_conflicts {
                            "阻断"
                        } else {
                            "仅记录并跳过"
                        },
                        project,
                        path.display()
                    );
                }
                DeferredDesignSkip::Dupe {
                    project,
                    db_no,
                    db_type,
                    path,
                } => {
                    blocked_dupes
                        .insert((project.clone(), db_no), DataPhase::of_db_type(&db_type));
                    println!(
                        "F6 发现项目 {} 内同 dbnum={} 的多个抽取/副本，{}该 dbnum：{}",
                        project,
                        db_no,
                        if block_file_identity_conflicts {
                            "阻断"
                        } else {
                            "仅记录并跳过"
                        },
                        path.display()
                    );
                }
                DeferredDesignSkip::StateReadError {
                    project,
                    db_no,
                    db_type,
                    path,
                    error,
                } => {
                    let phase = DataPhase::of_db_type(&db_type);
                    manifest_totals.push((phase, project.clone(), db_no));
                    phase_blockers.push(
                        PhaseBlocker::new(
                            phase,
                            format!("dbnum={db_no} 登记行读取失败: {}", path.display()),
                        )
                        .with_dbnum(db_no)
                        .with_project(project),
                    );
                    log::warn!("[{origin}] dbnum={db_no} 登记行读取失败，本轮跳过: {error}");
                }
                DeferredDesignSkip::SesnoReadError {
                    project,
                    db_no,
                    db_type,
                    path,
                    detail,
                } => {
                    let phase = DataPhase::of_db_type(&db_type);
                    manifest_totals.push((phase, project.clone(), db_no));
                    let msg = format!(
                        "[{origin}] 无法读取最新会话的数据库文件 {}（本轮不入队，\
                             该阶段保持未就绪）: {detail}",
                        path.display()
                    );
                    log::warn!("{msg}");
                    eprintln!("{msg}");
                    phase_blockers.push(
                        PhaseBlocker::new(
                            phase,
                            format!("dbnum={db_no} 最新会话号读取失败: {}", path.display()),
                        )
                        .with_dbnum(db_no)
                        .with_project(project),
                    );
                }
            }
        }

        for ReadyChangedFile {
            path,
            file_name,
            project,
            db_type,
            db_no,
            file_latest_sesno,
        } in runtime_sys_appends
        {
            let _ = self
                .scan_and_check_file_on(
                    db,
                    &project,
                    path.as_path(),
                    &file_name,
                    &db_type,
                    db_no,
                    file_latest_sesno as i32,
                )
                .await;
        }

        let mut skip_lift_meta_dbnums: Vec<u32> = Vec::new();
        for ReadyChangedFile {
            path,
            file_name,
            project,
            db_type,
            db_no,
            file_latest_sesno,
        } in ready_candidates
        {
            let path = path.as_path();
            manifest_totals.push((DataPhase::of_db_type(&db_type), project.clone(), db_no));

            // F6：文件观察落库 + 回退/迁移检测（与整扫同一管线）。
            let check = self
                .scan_and_check_file_on(
                    db,
                    &project,
                    path,
                    &file_name,
                    &db_type,
                    db_no,
                    file_latest_sesno as i32,
                )
                .await;
            if check.gate == ScanGate::Blocked {
                if block_file_identity_conflicts {
                    phase_blockers.push(
                        PhaseBlocker::new(
                            DataPhase::of_db_type(&db_type),
                            format!("dbnum={db_no} 文件身份/观察裁决阻断: {}", path.display()),
                        )
                        .with_dbnum(db_no)
                        .with_project(project.clone()),
                    );
                } else {
                    manifest_totals.retain(|(_, owner_project, manifest_dbnum)| {
                        owner_project != &project || *manifest_dbnum != db_no
                    });
                }
                continue;
            }

            // 失败过的库不再自动重跑（与整扫同一条 park 门）。
            if let Some(parked) = crate::data_interface::batch_worker::batch_failure_parked(
                db_no,
                file_latest_sesno as i32,
            ) {
                let phase = DataPhase::of_db_type(&db_type);
                log_and_record_parked(
                    origin,
                    db_no,
                    &db_type,
                    &project,
                    phase,
                    path.to_str(),
                    &parked,
                );
                if phase == DataPhase::Meta {
                    skip_lift_meta_dbnums.push(db_no);
                } else {
                    phase_blockers.push(
                        PhaseBlocker::new(
                            phase,
                            format!(
                                "dbnum={db_no} 数据批次已失败（同右端第 {} 次），已暂停自动重试\
                                    （新会话或人工执行恢复）",
                                parked.streak
                            ),
                        )
                        .scoped_to(db_no)
                        .with_project(project.clone()),
                    );
                }
                continue;
            }

            // 回退：按首次导入形状入队重建批次，绕过 discover_batch（同整扫）。
            if check.gate == ScanGate::Reinit {
                params.insert(
                    path.to_path_buf(),
                    self.reinit_batch(
                        &project,
                        path,
                        &db_type,
                        db_no,
                        file_latest_sesno as i32,
                        check.previous_observed_sesno,
                    )
                    .await,
                );
                continue;
            }

            let discovery = if std::ptr::eq(db, &*aios_core::SUL_DB) {
                self.discover_batch(
                    &project,
                    path,
                    &db_type,
                    db_no,
                    file_latest_sesno as i32,
                    check.previous_observed_sesno,
                )
                .await
            } else {
                self.discover_batch_on(
                    db,
                    &project,
                    path,
                    &db_type,
                    db_no,
                    file_latest_sesno as i32,
                    check.previous_observed_sesno,
                )
                .await
            };
            match discovery {
                Ok(DiscoveryOutcome::Batch(found)) => {
                    params.insert(path.to_path_buf(), found);
                }
                Ok(DiscoveryOutcome::AwaitingManualInitialization) => {
                    awaiting_manual_init.push(db_no);
                }
                Ok(DiscoveryOutcome::UpToDate) => {
                    if DataPhase::of_db_type(&db_type) == DataPhase::Meta {
                        skip_lift_meta_dbnums.push(db_no);
                    }
                }
                Err(error) => phase_blockers.push(
                    PhaseBlocker::new(
                        DataPhase::of_db_type(&db_type),
                        format!(
                            "dbnum={db_no} 判断初始化窗口失败（{}）: {error:#}",
                            path.display()
                        ),
                    )
                    .with_dbnum(db_no)
                    .with_project(project.clone()),
                ),
            }
        }

        // CATA 观察部分并入（没扫到的库观察原样保留），前移仍触发目录核对。
        if !catalogue_observed.is_empty() {
            let observed = catalogue_observed.len();
            match crate::data_interface::model_coverage::observe_catalogue_files_partial(
                origin,
                &catalogue_observed,
            ) {
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Run { trigger } => {
                    sweep_log::note(format!(
                        "[{origin}] 目录版本核对已另起任务（{trigger}，快道本轮观察到 {observed} 个目录库文件）：\
                         结果见 /health.catalogue_reconcile"
                    ));
                }
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Seeded => {
                    log::debug!("[{origin}] 快道首轮记下 {observed} 个目录库文件会话");
                }
                crate::data_interface::model_coverage::CatalogueSweepVerdict::Unchanged => {}
            }
        }

        // 桶汇总（与整扫同一份嗓音）。
        if !watch_excluded.is_empty() {
            sweep_log::note(format!(
                "[{origin}] 快道跳过被监听限定圈掉的库: {}",
                watch_excluded.join("、")
            ));
        }
        if !debug_excluded.is_empty() {
            sweep_log::note(format!(
                "[{origin}] 快道跳过被调试限定圈掉的库: {}",
                debug_excluded.join("、")
            ));
        }
        if !out_of_scope.is_empty() {
            sweep_log::note(format!(
                "[{origin}] 快道跳过不在 MDB {} 声明名单里的库: {}",
                scope.mdb(),
                out_of_scope.join("、")
            ));
        }
        if !awaiting_manual_init.is_empty() {
            record_awaiting_manual_init(&awaiting_manual_init, false);
            sweep_log::note(format!(
                "[{origin}] 快道有 {} 个库等待手动初始化: {}",
                awaiting_manual_init.len(),
                awaiting_manual_init
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }

        // 文件身份冲突收尾（同整扫：params/manifest_totals 剔除 + 严格模式记 blocker）。
        if !blocked_dupes.is_empty() {
            if block_file_identity_conflicts {
                phase_blockers.extend(blocked_dupes.iter().map(|((project, dbnum), phase)| {
                    PhaseBlocker::new(*phase, format!("项目 {project} 内 dbnum={dbnum} 同号多文件"))
                        .with_dbnum(*dbnum)
                        .with_project(project.clone())
                }));
            } else {
                let sample = blocked_dupes
                    .keys()
                    .take(12)
                    .map(|(project, dbnum)| format!("{project}:{dbnum}"))
                    .join("、");
                sweep_log::note(format!(
                    "[{origin}] 快道 {} 个文件身份冲突仅记录并跳过: {sample}{}",
                    blocked_dupes.len(),
                    if blocked_dupes.len() > 12 { " …" } else { "" }
                ));
            }
            params.retain(|_p, found| {
                !blocked_dupes.contains_key(&(found.project.clone(), found.dbnum))
            });
            manifest_totals.retain(|(_, owner_project, manifest_dbnum)| {
                !blocked_dupes.contains_key(&(owner_project.clone(), *manifest_dbnum))
            });
        }

        let enqueued = params.len();
        if !params.is_empty() || !phase_blockers.is_empty() {
            // CATA 依赖清单按当前快照原样重装（幂等：内容相同不升版本）；身份清单同理。
            // 快道不重选正本——选主是整面重扫的事。
            let cata_dependencies: Vec<(String, u32, PathBuf)> =
                crate::data_interface::cata_closure::dependency_manifest_snapshot()
                    .into_iter()
                    .map(|f| (f.project, f.dbnum, f.path))
                    .collect();
            let dependency_identities: Vec<(String, u32, String, PathBuf)> =
                crate::data_interface::cata_closure::dependency_identity_manifest_snapshot()
                    .into_iter()
                    .map(|f| (f.project, f.dbnum, f.db_type, f.path))
                    .collect();
            let mut precomputed_fingerprints =
                crate::data_interface::cata_closure::dependency_manifest_fingerprints_snapshot();
            let mut dirty_or_missing = Vec::new();
            let mut seen_dep_paths = HashSet::new();
            for path in cata_dependencies
                .iter()
                .map(|(_, _, path)| path)
                .chain(dependency_identities.iter().map(|(_, _, _, path)| path))
            {
                if !seen_dep_paths.insert(path.clone()) {
                    continue;
                }
                let dirty = fetched_paths.contains(path)
                    || crate::data_interface::extract_family::parent_path_of(path)
                        .is_some_and(|parent| fetched_paths.contains(&parent));
                if dirty || !precomputed_fingerprints.contains_key(path) {
                    dirty_or_missing.push(path.clone());
                }
            }
            if !dirty_or_missing.is_empty() {
                let refreshed = remote_io(move || {
                    crate::data_interface::cata_closure::locator_fingerprints_for_paths(
                        &dirty_or_missing,
                        None,
                        Some(&fetched_file_fingerprints),
                    )
                })
                .await;
                precomputed_fingerprints.extend(refreshed);
            }
            self.enqueue_discovered(
                origin,
                Self::sweep_holds_rows(),
                params,
                phase_blockers,
                shadowed,
                manifest_totals
                    .into_iter()
                    .map(|(phase, _, _)| phase)
                    .collect(),
                cata_dependencies,
                dependency_identities,
                precomputed_fingerprints,
                // 快道只核对本轮变了的那几份文件，它的 blockers / shadowed 是**局部清单**：
                // 拿去整份替换会把别的库的账抹掉（GitHub #167），所以并入活动 epoch。
                true,
                skip_lift_meta_dbnums,
            );
        } else if !shadowed.is_empty() {
            // 仅观察到被代表/被遮蔽文件时也要把遮蔽记录并入活动 epoch，
            // 且不动 epoch_id、别的库的 blockers / shadowed / 阶段总数与 CATA 依赖清单。
            let _activation = crate::data_interface::batch_scheduler::epoch_activation_guard();
            let coordinator =
                crate::data_interface::initialization_phase::InitializationCoordinator::global();
            let active_epoch = coordinator.snapshot().epoch_id;
            let added_shadowed = coordinator.merge_shadowed(active_epoch, shadowed);
            if added_shadowed > 0 {
                sweep_log::note(format!(
                    "[{origin}] 快道并入活动 epoch={active_epoch}：新增 {added_shadowed} 条遮蔽（别的库的账不动）"
                ));
            }
        }

        println!(
            "[{origin}] 文件事件快道核对完成：{} 个候选文件，入队 {enqueued} 条批次（耗时 {:?}）",
            changed_len,
            time.elapsed()
        );
        sweep_log::finish(origin, time.elapsed());
        Ok(DirtySweepVerdict::Done)
    }

    /// 回退重建批次的入队形状（ADR-021）：显式 Reinitialize（零会话时 0..=0，
    /// 否则 1..file_latest）入队，数据一行不动——清库归 worker 执行体的冻结点复核
    /// （`execute_one_dbnum` 复核仍判回退才调 `wipe_dbnum_for_reinit`）。
    ///
    /// 与 [`Self::discover_batch`] 刻意分开：那道门按「文件会话号 vs 水位」判
    /// 有没有活，对回退恒判「已覆盖」；这里的依据是 F6 裁决。窗口时刻按
    /// `1..file_latest` 取——重建就是把整个文件当作待应用窗口。
    async fn reinit_batch(
        &self,
        project: &str,
        path: &std::path::Path,
        db_type: &str,
        db_num: u32,
        file_latest_sesno: i32,
        previous_observed_sesno: i32,
    ) -> crate::data_interface::batch_scheduler::DiscoveredBatch {
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let first_sesno = if file_latest_sesno == 0 { 0 } else { 1 };
        let (project_owned, path_owned) = (project.to_string(), path.to_path_buf());
        let (first_pending_sesno_time, file_latest_sesno_time) = remote_io(move || {
            crate::data_interface::manual_update::window_times_rfc3339(
                &project_owned,
                &path_owned,
                first_sesno,
                file_latest_sesno,
            )
        })
        .await;
        crate::data_interface::batch_scheduler::DiscoveredBatch {
            project: project.to_string(),
            dbnum: db_num,
            db_type: db_type.to_string(),
            phase: crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type),
            epoch_id: 0,
            intent: crate::data_interface::batch_queue::BatchIntent::Reinitialize,
            model_start_sesno: Some(0),
            path: path.to_path_buf(),
            file_name,
            applied_sesno: 0,
            file_latest_sesno,
            previous_observed_sesno,
            first_pending_sesno_time,
            file_latest_sesno_time,
            // 回退检出的重建：不是人点的（人工重新解析走 manual_update 那条入队路）。
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: std::collections::BTreeMap::new(),
        }
    }

    /// 一次发现的公共判定：读水位、比会话号，需要更新则给出待入队批次。
    ///
    /// 基线（水位 0、文件有会话）与增量窗口在这里不分家——都只是「有活要干」
    /// （[`DiscoveryOutcome::Batch`]），具体怎么干由 worker 冻结点重扫时的
    /// `execute_one_dbnum` 决定。`UpToDate` 表示水位已覆盖；从未应用过的非 Meta 库在
    /// `auto_initialize_new_dbnums = false` 时给 `AwaitingManualInitialization`
    /// ——不入队，由调用方进桶汇总。水位/数据支撑读取失败必须上浮给 manifest
    /// 记录为阶段 blocker，不能把未知状态伪装成 up-to-date。
    ///
    /// `file_name` 从 `path` 现取（完整文件名）：init 重扫与 watch 事件两个调用方
    /// 手里各是一种口径（一个全名一个去了扩展名的 stem），在这里统一。
    async fn discover_batch(
        &self,
        project: &str,
        path: &std::path::Path,
        db_type: &str,
        db_num: u32,
        file_latest_sesno: i32,
        previous_observed_sesno: i32,
    ) -> anyhow::Result<DiscoveryOutcome> {
        use crate::data_interface::dbnum_state::DbnumState;

        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let state = DbnumState::read(db_num)
            .await
            .with_context(|| format!("dbnum={db_num} 读取应用水位失败"))?;
        if !automatic_discovery_admits(
            db_type,
            state.as_ref().is_some_and(|state| state.initialized),
            crate::options::auto_initialize_new_dbnums(),
            crate::data_interface::batch_scheduler::BatchScheduler::global()
                .snapshot()
                .iter()
                .any(|row| row.dbnum == db_num),
        ) {
            // 逐库不打日志：一个新项目可能一次多出几十个库，交给 sweep 收尾那句汇总
            // （对齐 out_of_scope 的做法），/health 与 /dbnums 另各有一格。
            return Ok(DiscoveryOutcome::AwaitingManualInitialization);
        }
        let applied = state.as_ref().map(|state| state.applied_sesno).unwrap_or(0);
        let confirmed_empty_baseline_sesno = state
            .as_ref()
            .and_then(|state| state.confirmed_empty_baseline_sesno);
        let mut queued_applied = applied;
        if file_latest_sesno <= applied {
            if file_latest_sesno != applied || applied == 0 {
                return Ok(DiscoveryOutcome::UpToDate);
            }
            let has_any_data = crate::data_interface::manual_update::dbnum_has_any_pe_row(db_num)
                .await
                .with_context(|| format!("dbnum={db_num} 读取数据支撑失败"))?;
            if crate::data_interface::manual_update::has_data_backing(
                applied,
                has_any_data,
                confirmed_empty_baseline_sesno,
            ) {
                return Ok(DiscoveryOutcome::UpToDate);
            }
            println!(
                "发现追平幽灵水位: {file_name}, db_type={db_type}, applied_sesno={applied}，\
                 pe 零行且没有匹配的空基线凭据（按首次导入入队）"
            );
            queued_applied = 0;
        }
        if queued_applied == 0 {
            println!(
                "发现从未解析过的文件: {file_name}, db_type={db_type}, 文件最新sesno: {file_latest_sesno}（入队后由基线接管）"
            );
        } else {
            println!(
                "发现需要增量更新的文件: {file_name}, 当前数据库最大sesno: {applied}, 文件最新sesno: {file_latest_sesno}"
            );
        }
        // 队列「保存窗口」列显示的是两端保存的写入时刻（plant-ui ADR-0019），
        // 在这里一次开文件读两页。放在上面那两个早退之后：只有真的有活要干的库
        // 才付这个 IO，水位已覆盖的一律不读。远端读走闸，不占 worker。
        let (project_owned, path_owned) = (project.to_string(), path.to_path_buf());
        let (first_pending_sesno_time, file_latest_sesno_time) = remote_io(move || {
            crate::data_interface::manual_update::window_times_rfc3339(
                &project_owned,
                &path_owned,
                queued_applied + 1,
                file_latest_sesno,
            )
        })
        .await;
        Ok(DiscoveryOutcome::Batch(
            crate::data_interface::batch_scheduler::DiscoveredBatch {
                project: project.to_string(),
                dbnum: db_num,
                db_type: db_type.to_string(),
                phase: crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type),
                epoch_id: 0,
                intent: crate::data_interface::batch_queue::BatchIntent::ApplyWindow,
                model_start_sesno: None,
                path: path.to_path_buf(),
                file_name: file_name.to_string(),
                applied_sesno: queued_applied,
                file_latest_sesno,
                previous_observed_sesno,
                first_pending_sesno_time,
                file_latest_sesno_time,
                reinit_requested: false,
                regen_roots: Vec::new(),
                catalogue_stamps: std::collections::BTreeMap::new(),
            },
        ))
    }

    /// 把一批发现逐条入队并打日志（init 重扫与 watch 事件两条路径共用）。
    ///
    /// `hold` 分开重扫与真实触发：重扫看到的是**已经躺在那儿**的会话，谁都没要求
    /// 现在处理；文件事件与人工执行才是「有人正在这个库上干活」。判据用参数传而
    /// 不是在这里认 `origin` 字符串——重扫的来源有三个（init / scope-refresh /
    /// share-remount），漏认一个就是一次意外的自动开工。
    fn enqueue_discovered(
        &self,
        origin: &str,
        hold: bool,
        mut params: IndexMap<PathBuf, crate::data_interface::batch_scheduler::DiscoveredBatch>,
        mut phase_blockers: Vec<crate::data_interface::initialization_phase::PhaseBlocker>,
        shadowed: Vec<String>,
        manifest_totals: Vec<crate::data_interface::initialization_phase::DataPhase>,
        cata_dependencies: Vec<(String, u32, PathBuf)>,
        dependency_identities: Vec<(String, u32, String, PathBuf)>,
        precomputed_fingerprints: HashMap<PathBuf, String>,
        merge_into_active: bool,
        mut skip_lift_meta_dbnums: Vec<u32>,
    ) {
        use crate::data_interface::batch_queue::Enqueued;
        use crate::data_interface::batch_scheduler::BatchScheduler;
        use crate::data_interface::task_registry::TaskRegistry;

        let scheduler = BatchScheduler::global();
        let registry = TaskRegistry::global();
        // A second guard covers manual/test callers that assemble a partial
        // candidate map directly.  Full sweeps have already filtered before
        // observation, so this is normally an identity-preserving no-op.
        for (db_type, phase) in [
            (
                "DICT",
                crate::data_interface::initialization_phase::DataPhase::Meta,
            ),
            (
                "CATA",
                crate::data_interface::initialization_phase::DataPhase::Catalogue,
            ),
        ] {
            let candidates = params
                .values()
                .filter(|found| found.db_type.eq_ignore_ascii_case(db_type))
                .map(
                    |found| crate::data_interface::initialization_phase::CatalogueCandidate {
                        project: found.project.clone(),
                        dbnum: found.dbnum,
                        path: found.path.clone(),
                    },
                )
                .collect::<Vec<_>>();
            if candidates.is_empty() {
                continue;
            }
            let selection =
                crate::data_interface::initialization_phase::select_catalogue_candidates(
                    candidates,
                    &crate::data_interface::project_paths::project_names(&self.db_option),
                    &crate::options::catalogue_project_priority(),
                );
            let selected = selection
                .selected
                .iter()
                .map(|candidate| candidate.path.clone())
                .collect::<HashSet<_>>();
            params.retain(|path, found| {
                !found.db_type.eq_ignore_ascii_case(db_type) || selected.contains(path)
            });
            for candidate in selection.shadowed {
                sweep_log::note(format!(
                    "[{origin}] {db_type} dbnum={} 的 {} 被项目优先级遮蔽，不写 observation/水位/队列: {}",
                    candidate.dbnum,
                    candidate.project,
                    candidate.path.display()
                ));
            }
            phase_blockers.extend(
                selection
                    .blockers
                    .into_iter()
                    .map(|blocker| blocker.into_phase(phase)),
            );
        }
        let _activation = crate::data_interface::batch_scheduler::epoch_activation_guard();
        let coordinator =
            crate::data_interface::initialization_phase::InitializationCoordinator::global();
        let active_rows = scheduler.snapshot();
        // 启动必做（ADR-110）：启动的「必备数据」那一步出结论之前，重扫排出来的 Meta 行不挂起、队列暂停时照样出队——
        // 不看增量同步开关，也不看 startup_autorun。入队仍按 `hold` 走（不借「真实触发」那条路，那会给整个进程
        // 上弦、连设计库的积压一起放开），入队之后紧跟着标一下；设计库、目录库的行照旧听 `hold`。出了结论以后、
        // 以及不走启动主线的进程，这一位恒为假，下面一行都不会标。
        let startup_pending = crate::data_interface::essential_data::startup_pending();
        let startup_must = |found: &crate::data_interface::batch_scheduler::DiscoveredBatch| {
            crate::data_interface::essential_data::is_startup_must(startup_pending, found.phase)
        };
        // park 复判（2026-10-28，见 [`park_blocker_before_enqueue`]）：扫描循环判过一次，但从那一判到这里，
        // 另一条发现路排的同右端批次可能刚失败、账本刚写——此刻再排就是同右端第二次。放在 running 闸之前、
        // 仍持活动闸时只判这一处：本函数是唯一的入队入口，两条 drain（running 分支与正常路）都在闸后，闸前
        // 剔一次就同时盖住两条路；而 HEAD 的 running 分支是整轮早退、没有 drain，闸前这一处对 HEAD 与工作树
        // 都成立。命中的行剔出 `params`、记一条 blocker：正常路随 `install_manifest` 进本轮清单，running 分支
        // 与其它 blocker 一样留待下一次全清单重扫；控制台与首次落盘由 helper 打出，每库每轮最多消耗一次 `first_notice`。
        params.retain(
            |_path, found| match crate::data_interface::batch_worker::batch_failure_parked(
                found.dbnum,
                found.file_latest_sesno,
            ) {
                Some(parked) => {
                    let blocker = park_blocker_before_enqueue(origin, found, &parked);
                    if found.phase == crate::data_interface::initialization_phase::DataPhase::Meta {
                        skip_lift_meta_dbnums.push(found.dbnum);
                    } else {
                        phase_blockers.push(blocker);
                    }
                    false
                }
                None => true,
            },
        );
        // 退避复判（ADR-110，见 [`backoff_blocker_before_enqueue`]）：必备数据库刚失败过、还会自动重试、退避没到期的，这一轮
        // 不排。与上面的 park 复判同一个位置、同一个理由：本函数是唯一的入队入口，闸前剔一次就盖住所有发现路。
        params.retain(
            |_path, found| match crate::data_interface::batch_worker::batch_failure_backoff(
                found.dbnum,
                found.file_latest_sesno,
            ) {
                Some(backoff) => {
                    phase_blockers.push(backoff_blocker_before_enqueue(origin, found, &backoff));
                    false
                }
                None => true,
            },
        );
        // 过期窗口复判：扫描期间运行中批次可能刚把该库水位从 `found.applied_sesno` 推到 `>= found.file_latest_sesno`，
        // 此刻再把扫描时拍到的旧 ApplyWindow 入队只会跑出一笔 0 变更空任务覆盖前序任务的真实回执（如 partial）。
        params.retain(|_path, found| {
            if found.intent == crate::data_interface::batch_queue::BatchIntent::ApplyWindow
                && let Some(applied_after) =
                    crate::data_interface::batch_worker::apply_window_already_completed(
                        found.dbnum,
                        found.applied_sesno,
                        found.file_latest_sesno,
                    )
            {
                println!(
                    "[{origin}] dbnum={} 扫描期间已有批次将水位从 {} 推至 {applied_after}，跳过过期 ApplyWindow（右端 {}）",
                    found.dbnum, found.applied_sesno, found.file_latest_sesno
                );
                return false;
            }
            true
        });
        skip_lift_meta_dbnums.sort_unstable();
        skip_lift_meta_dbnums.dedup();
        let lift_skipped_meta_blockers = |epoch: u64| {
            for &dbnum in &skip_lift_meta_dbnums {
                let lifted = coordinator.lift_scoped_blockers(epoch, dbnum);
                if lifted > 0 {
                    sweep_log::note(format!(
                        "[{origin}] dbnum={dbnum} 已跳过、恢复最新或 park，从活动 epoch={epoch} 摘除 {lifted} 条滞留 Meta 阻断"
                    ));
                }
            }
        };
        if let Some(running) = running_queue_row(&active_rows) {
            // T-O-2（2026-10-27）：有行在跑时不换 epoch、不换 CATA 依赖清单——换 epoch 会让运行中任务的
            // `job.epoch_id` 与当前 epoch 不等，它的 `mark_failed` 从此被静默忽略；换清单会改变它读到的闭包。
            // 但本轮发现的行不再整批丢弃：直接盖活动 epoch 入队，用 `adopt_rows` 记进当前清单的账
            // （与「别的发现轮排的行」同一条收养口径），其它库不再因为一个库在跑而等到下一次重扫。
            // `phase_blockers` / `shadowed` / `manifest_totals` 仍留待任务终态后的下一次全清单重扫。
            let active_epoch = coordinator.snapshot().epoch_id;
            println!(
                "[{origin}] 保留活动 epoch={active_epoch}：task {} / dbnum={} 仍在运行；本轮 manifest 留待任务终态后的下一次重扫激活，发现的 {} 条行直接并入活动 epoch",
                running.task_id,
                running.dbnum,
                params.len()
            );
            let mut adopted = Vec::new();
            let mut retried: std::collections::BTreeMap<u32, i32> = std::collections::BTreeMap::new();
            let mut startup_marked = false;
            for (_path, mut found) in params.drain(..) {
                found.epoch_id = active_epoch;
                let outcome = scheduler.enqueue(registry, &found, hold);
                let must = startup_must(&found) && scheduler.mark_startup_essential(found.dbnum);
                let room_must = scheduler.is_queued_startup_room(found.dbnum);
                startup_marked |= must || room_must;
                let verb = match outcome.outcome {
                    Enqueued::New => "新排",
                    Enqueued::Merged => "并入会话",
                    Enqueued::AlreadyCovered => "已覆盖",
                    Enqueued::BehindRunning => "接在运行批次之后",
                };
                // 首次进入活动 epoch 的排队行（含从 epoch 0/旧 epoch 迁入的 Merged/AlreadyCovered）都要记账；已在当前 epoch 内的不重复加。
                if outcome.entered_epoch {
                    adopted.push((found.phase, hold && !(must || room_must)));
                }
                // 仅当 Queue 中确实存在该库的 Queued 行（position > 0）时才纳入摘阻断候选，避免 Running 覆盖无队列行时误摘。
                if outcome.info.position > 0 {
                    retried
                        .entry(found.dbnum)
                        .and_modify(|end| *end = (*end).max(found.file_latest_sesno))
                        .or_insert(found.file_latest_sesno);
                }
                let posture = if must {
                    "，启动必做"
                } else if hold {
                    "，挂起待增量触发"
                } else {
                    ""
                };
                println!(
                    "[{origin}] dbnum={} {verb}（并入活动 epoch={active_epoch}）：sesno {}..={}（task {}，排在第 {} 位{posture}）",
                    found.dbnum,
                    outcome.info.start_sesno,
                    outcome.info.end_sesno,
                    outcome.info.task_id,
                    outcome.info.position
                );
            }
            let counted = coordinator.adopt_rows(active_epoch, adopted);
            if counted > 0 {
                sweep_log::note(format!(
                    "[{origin}] 活动 epoch={active_epoch} 新记账 {counted} 条本轮发现的行（运行中 task {} 不受影响）",
                    running.task_id
                ));
            }
            // 已通过 park/backoff 闸并确有 Queued 行撑着屏障的库：记账在前、并发双检未停跑/退避后摘除该库此前失败留在活动 epoch 里的
            // scoped 阻断，否则同相重试会被旧阻断按在队列里直至下一次整面重扫。
            for (dbnum, end_sesno) in retried {
                if crate::data_interface::batch_worker::is_batch_failure_blocked_for_end(
                    dbnum, end_sesno,
                ) {
                    continue;
                }
                let lifted = coordinator.lift_scoped_blockers(active_epoch, dbnum);
                if lifted > 0 {
                    sweep_log::note(format!(
                        "[{origin}] dbnum={dbnum} 重新排上了，摘掉它上一次失败留在活动 epoch={active_epoch} 里的 {lifted} 条阻断"
                    ));
                }
            }
            lift_skipped_meta_blockers(active_epoch);
            // 有行标成了「启动必做」：清单要是整份挂着（startup_autorun = false），拨到运行，Meta 相才过得了阶段闸。
            if startup_marked || scheduler.has_queued_startup_room() {
                coordinator.arm();
            }
            return;
        }
        // 两份清单各有独立的版本计数器，谁也不是谁的续号；此前后者遮蔽前者，
        // 打出来的是身份清单的版本号，数的却是依赖清单的文件数，对不上账。
        let _fp_guard = crate::data_interface::cata_closure::PrecomputedFingerprintsGuard::enter(
            precomputed_fingerprints,
        );
        let dependency_manifest_version =
            crate::data_interface::cata_closure::install_dependency_manifest(cata_dependencies);
        let identity_manifest_version =
            crate::data_interface::cata_closure::install_dependency_identity_manifest(
                dependency_identities,
            );
        drop(_fp_guard);
        sweep_log::note(format!(
            "[manifest] CATA 依赖清单已激活：{} 个选中文件，版本={dependency_manifest_version}；\
             依赖身份清单：{} 个文件，版本={identity_manifest_version}",
            crate::data_interface::cata_closure::dependency_manifest_snapshot().len(),
            crate::data_interface::cata_closure::dependency_identity_manifest_snapshot().len()
        ));
        let active_epoch = coordinator.snapshot().epoch_id;
        // 并入活动 epoch 只对「已经有清单」的进程成立。epoch 0 是启动前的初态，
        // 那时没有任何清单可并（`merge_blockers` / `adopt_rows` 都拒绝 epoch 0），
        // 照旧走开 epoch 那条路——否则这一轮发现连阶段计数都不会被记下来。
        let merge_into_active = merge_into_active && active_epoch != 0;
        let epoch_id = if merge_into_active {
            // 快道的清单是**局部**的：它只核对了本轮变了的那几份文件。拿它去
            // `install_manifest` 等于宣称「别的库这轮都没阻断」——上一轮整面重扫给
            // 其它库记的阻断与遮蔽就此消失，`data_ready` 假绿（GitHub #167）。
            // 所以这里只追加，不动别的库的账；行本身照常入队，由 `adopt_rows` 记账。
            let added_blockers = coordinator.merge_blockers(active_epoch, phase_blockers);
            let added_shadowed = coordinator.merge_shadowed(active_epoch, shadowed);
            if added_blockers > 0 || added_shadowed > 0 {
                sweep_log::note(format!(
                    "[{origin}] 快道并入活动 epoch={active_epoch}：新增 {added_blockers} 条阻断、\
                     {added_shadowed} 条遮蔽（别的库的账不动）"
                ));
            }
            lift_skipped_meta_blockers(active_epoch);
            active_epoch
        } else {
            let epoch_id = coordinator.begin_discovery();
            let phases = params.values().map(|found| found.phase).collect::<Vec<_>>();
            coordinator.install_manifest(epoch_id, phases, hold, phase_blockers);
            coordinator.set_phase_totals(epoch_id, manifest_totals);
            coordinator.set_shadowed(epoch_id, shadowed);
            epoch_id
        };
        // 并入路的阶段计数只能由 `adopt_rows` 记：`install_manifest` 那一套是整份替换，
        // 在这里用它会把别的库的 total/pending 一起抹平。
        let mut adopted = Vec::new();
        let mut retried: std::collections::BTreeMap<u32, i32> = std::collections::BTreeMap::new();
        let mut startup_marked = false;
        for (_path, mut found) in params.drain(..) {
            found.epoch_id = epoch_id;
            let outcome = scheduler.enqueue(registry, &found, hold);
            let must = startup_must(&found) && scheduler.mark_startup_essential(found.dbnum);
            let room_must = scheduler.is_queued_startup_room(found.dbnum);
            startup_marked |= must || room_must;
            let verb = match outcome.outcome {
                Enqueued::New => "新排",
                Enqueued::Merged => "并入会话",
                Enqueued::AlreadyCovered => "已覆盖",
                Enqueued::BehindRunning => "接在运行批次之后",
            };
            // 首次进入活动 epoch 的排队行（含从 epoch 0/旧 epoch 迁入的 Merged/AlreadyCovered）都要记账；已在当前 epoch 内的不重复加。
            if merge_into_active && outcome.entered_epoch {
                adopted.push((found.phase, hold && !(must || room_must)));
            }
            // 仅当 Queue 中确实存在该库的 Queued 行（position > 0）时才纳入摘阻断候选。
            if merge_into_active && outcome.info.position > 0 {
                retried
                    .entry(found.dbnum)
                    .and_modify(|end| *end = (*end).max(found.file_latest_sesno))
                    .or_insert(found.file_latest_sesno);
            }
            let posture = if must {
                "，启动必做"
            } else if hold {
                "，挂起待增量触发"
            } else {
                ""
            };
            println!(
                "[{origin}] dbnum={} {verb}：sesno {}..={}（task {}，排在第 {} 位{posture}）",
                found.dbnum,
                outcome.info.start_sesno,
                outcome.info.end_sesno,
                outcome.info.task_id,
                outcome.info.position
            );
        }
        if merge_into_active {
            let counted = coordinator.adopt_rows(epoch_id, adopted);
            if counted > 0 {
                sweep_log::note(format!(
                    "[{origin}] 快道并入活动 epoch={epoch_id} 新记账 {counted} 条本轮发现的行"
                ));
            }
            for (dbnum, end_sesno) in retried {
                if crate::data_interface::batch_worker::is_batch_failure_blocked_for_end(
                    dbnum, end_sesno,
                ) {
                    continue;
                }
                let lifted = coordinator.lift_scoped_blockers(epoch_id, dbnum);
                if lifted > 0 {
                    sweep_log::note(format!(
                        "[{origin}] dbnum={dbnum} 重新排上了，摘掉它上一次失败留在活动 epoch={epoch_id} 里的 {lifted} 条阻断"
                    ));
                }
            }
        }
        // 有行标成了「启动必做」：清单要是整份挂着（startup_autorun = false），拨到运行，Meta 相才过得了阶段闸。
        // 行各自的挂起不动——设计库的行照旧等触发；Meta 相跑完换阶段重扫，那一轮没有标记行，清单回到「等触发」。
        if startup_marked || scheduler.has_queued_startup_room() {
            coordinator.arm();
        }
        // 本轮没再扫到、却还排在队里的行（别的发现轮排的，典型是 `/update/execute` 排的
        // 从未初始化库，而本轮 auto_initialize_new_dbnums 关着不入队）：盖成本轮 epoch，
        // 否则它们 blocked_by_phase 到下一次周期重扫。仍在活动闸内，没有并发发现轮。
        crate::data_interface::batch_scheduler::adopt_stale_rows_into(origin, epoch_id);
    }

    /// 重扫排出来的行要不要挂起：`startup_autorun` 开着就是历史行为（不挂起）。
    fn sweep_holds_rows() -> bool {
        !crate::data_interface::batch_scheduler::BatchScheduler::global().is_auto_work_armed()
    }

    /// [`Self::discover_batch`] 的指定连接版（供测试在 `mem://` 库上驱动 `sweep_changed_files_on`）。
    async fn discover_batch_on(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        project: &str,
        path: &std::path::Path,
        db_type: &str,
        db_num: u32,
        file_latest_sesno: i32,
        previous_observed_sesno: i32,
    ) -> anyhow::Result<DiscoveryOutcome> {
        use crate::data_interface::dbnum_state::DbnumState;

        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let state = DbnumState::read_on(db, db_num)
            .await
            .with_context(|| format!("dbnum={db_num} 读取应用水位失败"))?;
        if !automatic_discovery_admits(
            db_type,
            state.as_ref().is_some_and(|state| state.initialized),
            crate::options::auto_initialize_new_dbnums(),
            crate::data_interface::batch_scheduler::BatchScheduler::global()
                .snapshot()
                .iter()
                .any(|row| row.dbnum == db_num),
        ) {
            return Ok(DiscoveryOutcome::AwaitingManualInitialization);
        }
        let applied = state.as_ref().map(|state| state.applied_sesno).unwrap_or(0);
        let confirmed_empty_baseline_sesno = state
            .as_ref()
            .and_then(|state| state.confirmed_empty_baseline_sesno);
        let mut queued_applied = applied;
        if file_latest_sesno <= applied {
            if file_latest_sesno != applied || applied == 0 {
                return Ok(DiscoveryOutcome::UpToDate);
            }
            let has_any_data =
                crate::data_interface::manual_update::dbnum_has_any_pe_row_on(db, db_num)
                    .await
                    .with_context(|| format!("dbnum={db_num} 读取数据支撑失败"))?;
            if crate::data_interface::manual_update::has_data_backing(
                applied,
                has_any_data,
                confirmed_empty_baseline_sesno,
            ) {
                return Ok(DiscoveryOutcome::UpToDate);
            }
            queued_applied = 0;
        }
        let (project_owned, path_owned) = (project.to_string(), path.to_path_buf());
        let (first_pending_sesno_time, file_latest_sesno_time) = remote_io(move || {
            crate::data_interface::manual_update::window_times_rfc3339(
                &project_owned,
                &path_owned,
                queued_applied + 1,
                file_latest_sesno,
            )
        })
        .await;
        Ok(DiscoveryOutcome::Batch(
            crate::data_interface::batch_scheduler::DiscoveredBatch {
                project: project.to_string(),
                dbnum: db_num,
                db_type: db_type.to_string(),
                phase: crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type),
                epoch_id: 0,
                intent: crate::data_interface::batch_queue::BatchIntent::ApplyWindow,
                model_start_sesno: None,
                path: path.to_path_buf(),
                file_name,
                applied_sesno: queued_applied,
                file_latest_sesno,
                previous_observed_sesno,
                first_pending_sesno_time,
                file_latest_sesno_time,
                reinit_requested: false,
                regen_roots: Vec::new(),
                catalogue_stamps: std::collections::BTreeMap::new(),
            },
        ))
    }

    /// 重挂轮：复查已挂目录的健康；有缺口时重新解析配置、补挂缺席的目录，挂上了就补一次重扫。
    ///
    /// 重新解析不是每拍都做的了：健康闸（`has_watch_gaps` ∪ 缺席目录 ∪ 闭包里有、监控清单里没有的目录）
    /// 拦掉全健康轮——搜索根扫描是远程 IO，稳态下每拍重扫不会发现任何新东西（ADR-085 D3 追记）。
    /// 有缺口时重解析照旧是必须的：共享盘在启动那一刻不可达时，`plan_watch_dirs` 连它的
    /// `*000` 子目录都列不出来，那些目录压根没进过启动列表，只重试老列表永远等不到它们。
    /// 新解析出来的目录同时登记进 `project_paths::record_discovered_watch_dirs`，摄入侧才看得见它们。
    ///
    /// 补挂之后要重扫：PollWatcher 只报「挂载之后」的变化，停机 / 掉线期间攒下的
    /// 会话不会有任何事件，不重扫就要等下一次有人动那个库才被发现。
    async fn remount_watch_dirs(&self, watcher: &mut PollWatcher, mounted: &mut MountState) {
        use crate::data_interface::project_paths::{
            path_identity, plan_watch_dirs, record_discovered_watch_dirs, record_watch_dir_owners,
        };

        // 先复查已挂目录还在不在——这一段不碰搜索根：「挂上过」不等于「还在被监听」，
        // 中途掉线的目录不降级的话永远不会被这一轮回头看。失联目录恢复前必须先 unwatch
        // 再重挂——直接重挂会让 PollWatcher 把同一个目录列两遍，F6 立刻整库阻断。
        // 复查与补挂都只面对 PollWatcher 的监控面（AIOS_WATCH_HOT_DIRS 收窄后的那批），
        // 冷目录本来就不该被挂上，算进 missing 只会让重挂轮每拍都白跑。
        let dirs = self.poll_watch_dirs();
        let mut probe_dirs = dirs.clone();
        probe_dirs.extend(mounted.lost_dirs().iter().cloned());
        let reachable = probe_existing_dirs(probe_dirs).await;
        let newly_lost = mounted.refresh_health_with(&dirs, |dir| reachable.contains(dir));
        if !newly_lost.is_empty() {
            log::warn!("监控目录失联，降级等待恢复: {newly_lost:?}");
            eprintln!("监控目录失联，降级等待恢复: {newly_lost:?}");
            release_cached_source_handles().await;
        }
        let released = mounted.unwatch_lost_with(watcher, |dir| reachable.contains(dir));
        if released > 0 {
            println!("重挂轮解除了 {released} 个失联目录的旧监听，准备重挂");
        }
        // 失联目录已被 unwatch，自然落进 missing。
        let missing = mounted.missing_with(dirs, |dir| reachable.contains(dir));

        // 健康闸：最近一份闭包有缺口（根不可达 / 声明的项目没定位到 / 主项目没了 /
        // 声明读不到）或仍有目录该挂没挂上，才值得重扫搜索根。没缓存过闭包按
        // 「有缺口」处理——去现算一份正是这里的职责。全健康时整轮就到此为止：
        // 零搜索根 IO，一行日志也不打。
        //
        // 闭包没缺口还不算全健康：缓存不只这里在刷，成员绑定重做等路径也会现算一份。
        // 启动时主项目没定位到（同名项目两份、盘晚上线）、后来被别的路径解析好时，缓存
        // 已经没有缺口，监控清单却还是启动那份——这里不补，那些库目录直到重启都既不被
        // 轮询也不被摄入。所以早退前再拿缓存里的目录对一遍清单，只比对、不碰搜索根。
        let cached_plan = crate::data_interface::mdb_closure::cached_plan_for(&self.db_option);
        let plan_has_gaps = cached_plan
            .as_ref()
            .map(|plan| plan.has_watch_gaps())
            .unwrap_or(true);
        if !plan_has_gaps && missing.is_empty() {
            let watch_dirs = self.watch_dirs();
            let unlisted = tokio::task::spawn_blocking(move || {
                cached_plan
                    .map(|plan| dirs_not_in_watch_list(&plan.watch_dir_plan().dirs(), &watch_dirs))
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            if unlisted.is_empty() {
                return;
            }
            println!(
                "重挂轮：闭包里有 {} 个库目录不在监控清单里，重新解析并补登记: {unlisted:?}",
                unlisted.len()
            );
        }

        // 解析要走阻塞线程：对着一台掉线的共享机 `read_dir` / `canonicalize` 会卡住整个 runtime。
        let db_option = self.db_option.clone();
        let watch_dirs_snapshot = self.watcher.watch_dirs.clone();
        let (known, plan) = match tokio::task::spawn_blocking(move || {
            let known: HashSet<String> = watch_dirs_snapshot
                .iter()
                .map(|dir| path_identity(dir))
                .collect();
            let plan = plan_watch_dirs(&db_option);
            (known, plan)
        })
        .await
        {
            Ok(res) => res,
            Err(error) => {
                log::warn!("重挂轮解析监控目录失败: {error}");
                return;
            }
        };
        record_watch_dir_owners(&plan);
        let discovered = record_discovered_watch_dirs(plan.dirs(), &known);
        if !discovered.is_empty() {
            println!("重挂轮发现新的监控目录: {discovered:?}");
        }

        // 新发现的目录已并入 `self.watch_dirs()`，缺席判定要对合并后的清单重算；
        // 但只对 PollWatcher 监控面判缺席——冷目录不该被补挂。
        let updated_dirs = self.poll_watch_dirs();
        let updated_reachable = probe_existing_dirs(updated_dirs.clone()).await;
        let missing: Vec<PathBuf> = mounted
            .missing_with(updated_dirs, |dir| updated_reachable.contains(dir))
            .into_iter()
            .filter(|dir| updated_reachable.contains(dir))
            .collect();
        if missing.is_empty() {
            if !mounted.lost_dirs().is_empty() {
                log::debug!(
                    "重挂轮：{} 个失联目录仍离线，等待恢复: {:?}",
                    mounted.lost_dirs().len(),
                    mounted.lost_dirs()
                );
            }
            return;
        }

        let before = mounted.len();
        let failures = mounted.mount_with(watcher, &missing, |dir| updated_reachable.contains(dir));
        let added = mounted.len() - before;
        if added == 0 {
            log::warn!(
                "重挂轮：{} 个目录仍不可达（{}）",
                missing.len(),
                failures.join("；")
            );
            return;
        }

        // 只补扫这次真正挂上的目录，不做整面重扫：这段 await 睡在 async_watch 的
        // 事件 select 循环里，扫多久事件就积压多久；网络盘整面扫可能分钟级，而
        // 其余目录本轮什么都没发生，没有理由陪跑。
        let added_dirs: Vec<PathBuf> = missing
            .iter()
            .filter(|dir| mounted.contains_with(dir, |d| updated_reachable.contains(d)))
            .cloned()
            .collect();
        println!("重挂轮补挂了 {added} 个监控目录，开始补扫停机期间的会话: {added_dirs:?}");
        // 补扫前再次释放一次进程内缓存句柄，防止断线/恢复窗口期有请求刚打开过旧视图。
        release_cached_source_handles().await;
        // 补上的目录里可能正躺着启动时没绑到文件的声明成员（共享盘晚上线）：补扫之前先按当前
        // 声明重做成员绑定（ADR-085 D3），房间参照的缺件清单与生成来源清单才看得见它们。
        // 失败不挡补扫——补扫走文件、不看绑定；旧登记表照用，下一次重挂或 SYST 刷新再试。
        let db_option = self.db_option.clone();
        let rebound = tokio::task::spawn_blocking(move || {
            crate::data_interface::mdb_membership::rebind(
                &db_option,
                &db_option.project_name,
                &db_option.mdb_name,
                crate::data_interface::mdb_membership::RebindReason::Remount,
            )
        })
        .await;
        let rebind_failure = match rebound {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(join_error) => Some(format!("绑定线程异常退出: {join_error}")),
        };
        if let Some(reason) = rebind_failure {
            let message = format!(
                "重挂轮补上目录后重做 MDB {} 的成员绑定失败，沿用旧绑定照常补扫: {reason}",
                self.db_option.mdb_name
            );
            log::warn!("{message}");
            eprintln!("{message}");
        }
        if let Err(error) = self
            .sweep_dirs(
                "share-remount",
                added_dirs,
                SweepSurface::RemountedSubset,
            )
            .await
        {
            log::error!("补挂后的重扫失败: {error:#}");
            eprintln!("补挂后的重扫失败: {error:#}");
        }
    }

    async fn sync_native_watch_dirs(
        &self,
        native_watcher: &mut RecommendedWatcher,
        native_mounted: &mut MountState,
    ) {
        let dirs = self.poll_watch_dirs();
        let mut probe_dirs = dirs.clone();
        probe_dirs.extend(native_mounted.lost_dirs().iter().cloned());
        let reachable = probe_existing_dirs(probe_dirs).await;
        self.sync_native_watch_dirs_for_with(
            native_watcher,
            native_mounted,
            &dirs,
            |dir| reachable.contains(dir),
        );
    }

    fn sync_native_watch_dirs_for(
        &self,
        native_watcher: &mut RecommendedWatcher,
        native_mounted: &mut MountState,
        dirs: &[PathBuf],
    ) {
        self.sync_native_watch_dirs_for_with(native_watcher, native_mounted, dirs, |dir| {
            dir.is_dir()
        });
    }

    fn sync_native_watch_dirs_for_with(
        &self,
        native_watcher: &mut RecommendedWatcher,
        native_mounted: &mut MountState,
        dirs: &[PathBuf],
        is_dir: impl Fn(&Path) -> bool,
    ) {
        let newly_lost = native_mounted.refresh_health_with(dirs, &is_dir);
        if !newly_lost.is_empty() {
            log::warn!(
                "[watch] RecommendedWatcher 监控目录失联，释放旧监听并等待恢复后重挂: {newly_lost:?}"
            );
            for dir in &newly_lost {
                // 立即释放 ReadDirectoryChangesW 目录句柄，避免保留死掉的 SMB 句柄或阻塞删建。
                let _ = native_watcher.unwatch(dir.as_path());
            }
        }
        let released = native_mounted.unwatch_lost_with(native_watcher, &is_dir);
        if released > 0 {
            println!(
                "[watch] RecommendedWatcher 解除了 {released} 个失联目录的旧监听，准备重挂"
            );
        }
        let missing_native: Vec<PathBuf> = native_mounted
            .missing_with(dirs.iter().cloned(), &is_dir)
            .into_iter()
            .filter(|dir| is_dir(dir))
            .collect();
        if missing_native.is_empty() {
            return;
        }
        let before = native_mounted.len();
        let failures = native_mounted.mount_with(native_watcher, &missing_native, &is_dir);
        let added = native_mounted.len() - before;
        if added > 0 {
            println!(
                "[watch] RecommendedWatcher 补挂了 {added} 个监控目录（当前共 {} 个）",
                native_mounted.len()
            );
        }
        if !failures.is_empty() {
            log::warn!(
                "[watch] RecommendedWatcher 补挂部分目录失败（继续由 PollWatcher 兜底）: {}",
                failures.join("；")
            );
        }
    }

    async fn probe_changed_headers(
        &self,
        poll_dirs: &[PathBuf],
        state: &mut HeaderProbeState,
    ) -> Vec<PathBuf> {
        let (initialized, targets) = {
            let reg = LAST_PROBE_CANDIDATES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                reg.initialized,
                select_header_probe_targets(&reg.entries, poll_dirs, MAX_HEADER_PROBE_PATHS),
            )
        };
        let targets = if !initialized && !poll_dirs.is_empty() {
            // 枚举失败就按空候选跳过这一轮探针：探针只影响「哪些文件先读头」，
            // 不动清单、不动 epoch，不能因为一次线程异常把上一轮的候选表清空
            // （GitHub #167 同一族：局部/空结果不许冒充完整结论）。
            match collect_dir_sweep_facts(poll_dirs, "header-probe").await {
                Ok(dir_facts) => {
                    seed_probe_candidates_from_facts(&dir_facts);
                    let reg = LAST_PROBE_CANDIDATES
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    select_header_probe_targets(&reg.entries, poll_dirs, MAX_HEADER_PROBE_PATHS)
                }
                Err(error) => {
                    log::warn!("[header-probe] 目录枚举失败，本轮探针按空候选跳过: {error:#}");
                    Vec::new()
                }
            }
        } else {
            targets
        };
        if targets.is_empty() {
            return Vec::new();
        }
        let mut paths = Vec::with_capacity(targets.len());
        for (path, known_sesno, rev) in targets {
            if let Some(sesno) = known_sesno {
                state.sync_from_cached(&path, sesno, rev);
            }
            paths.push(path);
        }
        let results: Vec<(PathBuf, Result<u32, String>)> = prefetch_latest_sesnos(paths)
            .await
            .into_iter()
            .collect();
        state.apply_probe_results(results)
    }

    /// 开始异步监控数据文件夹
    ///
    /// 启动文件系统监控器，实时监测数据库文件的变化并执行增量更新。
    /// 当检测到文件修改时，会自动触发增量更新流程。
    ///
    /// # 返回值
    ///
    /// * `notify::Result<()>` - 成功返回Ok(())，失败返回监控错误
    ///
    /// # 监控流程
    ///
    /// 1. 创建异步文件监控器
    /// 2. 监控指定目录中的文件变化
    /// 3. 过滤只关心数据内容变化的事件
    /// 4. 扫描变化文件的头部信息
    /// 5. 比较会话号确定是否需要增量更新
    /// 6. 执行增量更新和模型同步
    /// 7. 启动时与每次数据变更事件前 drain 副作用补偿队列
    pub async fn async_watch(&self) -> notify::Result<()> {
        // 混合监控策略：
        // 1. 当 AIOS_WATCH_NATIVE_EVENTS 显式开启（1/true/yes/on；缺省关闭）时，挂载 OS 原生
        //    RecommendedWatcher（Windows SMB ReadDirectoryChangesW 实测 ~40-100ms），
        //    获得亚秒级变更感知；若某目录/文件系统不支持则告警并无缝退化。
        // 2. PollWatcher 定时轮询（AIOS_WATCH_POLL_SECS，默认 30s）+ 周期对账
        //    （AIOS_WATCH_RECONCILE_SECS，默认 300s）始终作为跨共享盘兜底。
        let poll_secs = std::env::var("AIOS_WATCH_POLL_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_WATCH_POLL_SECS);

        // 两轮 watch 重扫之间的最小间隔，见 `DEFAULT_WATCH_MIN_SWEEP_GAP_SECS`。
        let min_sweep_gap = std::time::Duration::from_secs(
            std::env::var("AIOS_WATCH_MIN_SWEEP_GAP_SECS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(DEFAULT_WATCH_MIN_SWEEP_GAP_SECS),
        );

        let settle_duration = watch_settle_duration();

        // 创建定时轮询文件监控器（PollWatcher）。
        //
        // 回调里**只许置位，不许等待**。这里过去是
        // `futures::executor::block_on(tx.send(res))` 打进一个容量 1 的 futures
        // channel，三件事叠起来就是一个不会自愈的死锁：
        // 1. notify 8.0.0 的 poll 线程在**同时持有 `watches` 与 `data_builder` 两把
        //    互斥锁**的情况下同步调用本回调（`poll.rs` 的 `run` 循环 +
        //    `EventEmitter::emit`），整轮 rescan 都在锁内；
        // 2. `futures::channel::mpsc::channel(1)` 的真实容量是 `buffer + sender 数`
        //    = 2，一轮 rescan 变化文件一多，第三条就把 poll 线程堵在 send 上——
        //    这跟「单轮重扫比轮询间隔慢」没关系，光靠数量就能触发；
        // 3. 唯一能腾出容量的是下面那个事件循环，而它同一时刻可能正走重挂分支，
        //    `MountState::mount` → `PollWatcher::watch()` 要的正是 poll 线程手里
        //    那两把锁。于是 poll 线程等消费者、消费者等锁、锁在 poll 线程手里，
        //    看门狗静默死亡。
        // 现在回调只做一段无 I/O 的短临界区加一次 `try_send`（满了就丢——丢掉的是
        // 「有事」这一位，不是变化本身：下面的闸把它当脏位用，而真正的判定从来只
        // 认水位）。要打印的东西攒进 `WatchPendingNotes`，由事件循环去打。
        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
        let notes = Arc::new(std::sync::Mutex::new(WatchPendingNotes::default()));
        let native_signal_tx = signal_tx.clone();
        let callback_notes = Arc::clone(&notes);
        let mut watcher = PollWatcher::new(
            move |res: notify::Result<notify::Event>| {
                let mut pending = callback_notes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let event = match res {
                    Ok(event) => event,
                    Err(error) => {
                        pending.note_error(format!("{error:?}"));
                        drop(pending);
                        let _ = signal_tx.try_send(());
                        return;
                    }
                };
                // 过滤事件类型，只处理增/改/删这类内容相关事件。
                // PollWatcher 通过 mtime 变化发出 Modify(Metadata(WriteTime))、
                // 新增发出 Create(Any)、删除发出 Remove(Any)，因此这里放宽为任意
                // Create/Modify/Remove（仅排除 Access 等纯访问事件）。最终是否真有
                // 增量仍由后续 sesno 水位复核兜底，误报只多一次廉价头部扫描。
                let data_changed = matches!(
                    event.kind,
                    notify::EventKind::Create(_)
                        | notify::EventKind::Modify(_)
                        | notify::EventKind::Remove(_)
                );
                if !data_changed {
                    return;
                }
                // 预过滤：只留候选库文件（黑名单 + AVEVA 库命名白名单，
                // 与启动重扫、重复 dbnum 复查、手动扫描共用 `is_candidate_db_file`）。
                // 它只看文件名、不碰文件，放在锁内是安全的。
                let mut candidates = event.paths
                    .iter()
                    .filter(|path| is_candidate_db_file(path) && !landing_window_blocks(path));
                let Some(first) = candidates.next() else {
                    return;
                };
                pending.note_paths(std::iter::once(first).chain(candidates));
                drop(pending);
                // 满了说明事件循环还欠着一轮没跑，那一位脏已经记下了，丢弃即可。
                let _ = signal_tx.try_send(());
            },
            Config::default().with_poll_interval(std::time::Duration::from_secs(poll_secs)),
        )?;
        println!(
            "async_watch 使用 PollWatcher 定时轮询（间隔 {poll_secs}s），适配远程共享目录的增量发现"
        );

        // 共享盘不会挑着服务启动的那一秒在线：晚上线、维护重启、网络抖动都是常态。
        // 因此挂载不是一次性动作——挂不上的目录进重挂轮，每 AIOS_WATCH_REMOUNT_SECS
        // 秒复查一次挂载健康；只有最近一份闭包带缺口或有目录缺席时才重新解析
        // （盘不在时连它的 `*000` 目录都列不出来），健康态整轮零搜索根 IO。
        // 挂上就补一次重扫把停机期间的会话追回来。设为 0 关闭重挂，退回
        // 「一个都挂不上就报错退出」。
        let remount_secs = std::env::var("AIOS_WATCH_REMOUNT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(60);
        let mut mounted = MountState::new();
        let watch_dirs = self.poll_watch_dirs();
        let sweep_dirs = self.watch_dirs();
        if watch_dirs.len() != sweep_dirs.len() {
            println!(
                "[watch] PollWatcher 监控面收窄到 {}/{} 个目录（AIOS_WATCH_HOT_DIRS）；\
                 其余目录由 init/reconcile/scope-refresh 整面重扫兜底: {watch_dirs:?}",
                watch_dirs.len(),
                sweep_dirs.len()
            );
        }
        log::debug!("async_watch 监控目录: {watch_dirs:?}");

        // 单个目录不可达（共享盘掉线、路径写错）不再 panic 掉整个看门狗（T903）：
        // 逐目录告警并继续挂载其余目录。一个都没挂上时也不能装作在工作——那等同于
        // 「看门狗在跑却什么都不监控」，是比 panic 更难发现的静默失效，所以要么进
        // 重挂轮并持续告警，要么（关掉重挂时）带着逐目录原因报错退出。
        let failures = mounted.mount(&mut watcher, &watch_dirs);
        if mounted.is_empty() {
            // 目录列表本身为空是另一种病（配置解析阶段就没解析出目录，见
            // `project_paths::plan_watch_dirs`），此处一个 for 都不会进，过去它与
            // 「三个共享盘全掉线」报的是同一句话。
            let detail = if watch_dirs.is_empty() {
                "监控目录列表为空：配置里没有解析出任何 *000 库目录。检查 DbOption.toml 的 \
                 project_path / project_search_paths / project_name（项目集合由 MDB 派生，ADR-078），\
                 启动日志「监控目录解析」一段列出了逐项目原因"
                    .to_string()
            } else {
                format!(
                    "没有任何监控目录挂载成功；逐目录原因: {}",
                    failures.join("；")
                )
            };
            if remount_secs == 0 {
                return Err(notify::Error::generic(&format!(
                    "{detail}（AIOS_WATCH_REMOUNT_SECS=0，重挂已关闭，看门狗退出）"
                )));
            }
            log::error!("{detail}；每 {remount_secs}s 重试一次，恢复即自动接管");
            eprintln!("{detail}；每 {remount_secs}s 重试一次，恢复即自动接管");
        } else {
            println!(
                "已挂载 {}/{} 个监控目录: {:?}",
                mounted.len(),
                watch_dirs.len(),
                watch_dirs
            );
        }

        // 周期对账重扫间隔（秒），0 = 关闭。
        let reconcile_secs = std::env::var("AIOS_WATCH_RECONCILE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(DEFAULT_WATCH_RECONCILE_SECS);

        // 伴生原生 OS 文件监控器（RecommendedWatcher）：挂载失败只告警降级，绝不阻断 async_watch。
        let native_enabled = native_events_enabled();
        let native_watched_dir_keys = Arc::new(std::sync::RwLock::new(watched_dir_key_set(
            &self.watch_dirs(),
        )));
        let mut native_mounted = MountState::new();
        let mut native_watcher = if native_enabled {
            match build_native_watcher_with_watched_dirs(
                native_signal_tx,
                Arc::clone(&notes),
                Some(Arc::clone(&native_watched_dir_keys)),
            ) {
                Ok(mut nw) => {
                    let native_failures = native_mounted.mount(&mut nw, &watch_dirs);
                    if !native_failures.is_empty() {
                        log::warn!(
                            "[watch] RecommendedWatcher 部分目录挂载失败（继续由 PollWatcher + reconcile 兜底）: {}",
                            native_failures.join("；")
                        );
                    }
                    Some(nw)
                }
                Err(error) => {
                    log::warn!(
                        "[watch] RecommendedWatcher 初始化失败，仅使用 PollWatcher + reconcile 兜底: {error:?}"
                    );
                    eprintln!(
                        "[watch] RecommendedWatcher 初始化失败，仅使用 PollWatcher + reconcile 兜底: {error:?}"
                    );
                    None
                }
            }
        } else {
            None
        };

        let native_failed = native_enabled
            && !watch_dirs.is_empty()
            && (native_watcher.is_none() || native_mounted.is_empty());
        let header_probe_secs = resolve_header_probe_secs(native_failed, watch_scope::active());

        if !native_enabled {
            println!(
                "[watch] AIOS_WATCH_NATIVE_EVENTS 已禁用；仅使用 PollWatcher（间隔 {poll_secs}s）+ reconcile（间隔 {reconcile_secs}s）"
            );
        } else if native_watcher.is_some() {
            println!(
                "[watch] RecommendedWatcher 原生事件已挂载 {}/{} 个目录（亚秒级变更检测，settle={}ms），并保留 PollWatcher（{poll_secs}s）+ reconcile（{reconcile_secs}s）兜底",
                native_mounted.len(),
                watch_dirs.len(),
                settle_duration.as_millis()
            );
        } else {
            println!(
                "[watch] RecommendedWatcher 不可用，已降级为 PollWatcher（{poll_secs}s）+ reconcile（{reconcile_secs}s）兜底"
            );
        }
        if header_probe_secs > 0 {
            println!(
                "[watch] 主动库头探测已启用（AIOS_WATCH_HEADER_PROBE_SECS={header_probe_secs}s，最多探测 {MAX_HEADER_PROBE_PATHS} 个活跃库头以绕过 SMB 元数据缓存）"
            );
        }

        // 网格目录要在看门狗起来之前就在。
        create_dir_all("assets/meshes")
            .await
            .map_err(|e| notify::Error::io(e))?;

        // 积压补偿（副作用 / 模型待重试）不再由 watcher 顺带做：合流之后
        // 那是数据批次 worker 空闲轮的职责——watcher 只负责「发现即入队」，
        // 事件回调再也不会被一轮增量执行堵住（ADR-011 §2 治的正是这个）。

        // 持续监听文件变化事件；与之并行的是共享盘重挂轮（见 `remount_secs`）。
        //
        // `Delay` 而不是默认的 `Burst`：本循环里每一拍都可能 await 一轮完整重扫，
        // 被挡久了以后 `Burst` 会把欠下的拍一次性连补出来，等于在最忙的时刻再排队
        // 几轮重挂。对账那一拍同理，理由见下。
        let mut remount_tick =
            tokio::time::interval(std::time::Duration::from_secs(remount_secs.max(1)));
        remount_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        remount_tick.tick().await; // interval 的第一拍是立即触发的，丢掉

        // 周期对账重扫：PollWatcher 的事件只发一次，处理途中失败（SUL_DB 连接抖动、
        // 服务器重启——2026-08-06 现场）事件就永久丢了，E3D 不再保存的话那次变更
        // 谁也追不回来。这里按固定间隔把「文件最新会话号 vs applied 水位」整面重比
        // 一遍，一切来源的漏事件都在一个周期内被追回。入队按水位判定天然幂等，
        // 与启动重扫 / 重挂补扫共用同一条 `sweep_watch_dirs` 路径。
        // `AIOS_WATCH_RECONCILE_SECS` 覆盖间隔，0 = 关闭；整面重扫在网络盘上可能
        // 较慢且与事件处理共用本循环，间隔别设太小。
        let mut reconcile_tick =
            tokio::time::interval(std::time::Duration::from_secs(reconcile_secs.max(1)));
        reconcile_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        reconcile_tick.tick().await; // 第一拍立即触发，而启动重扫刚扫过，丢掉

        let mut header_probe_tick =
            tokio::time::interval(std::time::Duration::from_secs(header_probe_secs.max(1)));
        header_probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if header_probe_secs > 0 {
            header_probe_tick.tick().await; // 跳过首拍，启动重扫刚扫过
        }
        let mut header_probe_state = HeaderProbeState::default();

        let mut gate = WatchSweepGate::default();
        // 攒到本轮重扫为止的变化路径：文件事件快道只核对这几份（整面重扫留给出
        // 了快道答不了的形状与周期对账）。
        let mut changed_paths = BTreeSet::new();
        loop {
            // 欠着一轮时排一个到期唤醒，否则最后那次变化会挂在脏位上等下一条事件。
            let gate_wait = gate.wait_until_due(Instant::now(), min_sweep_gap);
            tokio::select! {
                incoming = signal_rx.recv() => match incoming {
                    Some(()) => {
                        let pending = std::mem::take(
                            &mut *notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                        );
                        for error in pending.errors {
                            println!("文件监控错误: {error}");
                        }
                        if pending.paths.is_empty() {
                            // 只有监控器报错、没有候选变化：喊出来就够了，不必重扫。
                            continue;
                        }
                        let watched_keys = watched_dir_key_set(&self.watch_dirs());
                        let candidate_paths: Vec<PathBuf> = pending
                            .paths
                            .into_iter()
                            .filter(|path| !is_watched_dir_path(path, &watched_keys))
                            .collect();
                        if candidate_paths.is_empty() {
                            continue;
                        }
                        changed_paths.extend(candidate_paths);
                        gate.mark_dirty();
                    }
                    None => break,
                },
                _ = tokio::time::sleep(gate_wait.unwrap_or_default()), if gate_wait.is_some() => {}
                _ = remount_tick.tick(), if remount_secs > 0 => {
                    self.remount_watch_dirs(&mut watcher, &mut mounted).await;
                    if let Ok(mut keys) = native_watched_dir_keys.write() {
                        *keys = watched_dir_key_set(&self.watch_dirs());
                    }
                    if let Some(ref mut nw) = native_watcher {
                        self.sync_native_watch_dirs(nw, &mut native_mounted).await;
                    }
                    continue;
                }
                _ = header_probe_tick.tick(), if header_probe_secs > 0 => {
                    let poll_dirs = self.poll_watch_dirs();
                    let probed = self
                        .probe_changed_headers(&poll_dirs, &mut header_probe_state)
                        .await;
                    if probed.is_empty() {
                        continue;
                    }
                    println!(
                        "[watch] 主动库头探测发现 {} 份库文件 latest_sesno 变化: {probed:?}",
                        probed.len()
                    );
                    changed_paths.extend(probed);
                    gate.mark_dirty();
                }
                _ = reconcile_tick.tick(), if reconcile_secs > 0 => {
                    // 顺带探一次 poll 线程还在不在。`poll()` 往控制 channel 上发一次，
                    // 而那条 channel 的 Receiver 是被 poll 线程自己拿着的：线程没了
                    // （notify 8.0.0 连 `thread::spawn` 的返回值都 `let _ =` 丢掉，
                    // 起不来和 panic 掉一样没人知道），send 就失败。
                    //
                    // 这是本函数唯一真实的死亡探针，别指望下面那个 `None` 分支。
                    // 代价是一次额外的目录枚举（`poll()` 会叫醒线程立刻重扫一轮），
                    // 挂在 300s 这一拍上可以忽略；探不了「线程活着但卡死」——那要
                    // notify 自己吐进度，从外面看「卡住」和「厂里没人动」一模一样。
                    if let Err(error) = watcher.poll() {
                        // 每拍都喊：这是永久性故障，不是可以说一次就算的噪音。
                        // 事件路径已经没了，剩下的发现全靠本拍这轮对账。
                        let msg = format!(
                            "[reconcile] PollWatcher 轮询线程已消失，文件事件路径彻底失效，\
                             增量发现退化成每 {reconcile_secs}s 一次的对账；重启服务恢复: {error}"
                        );
                        log::error!("{msg}");
                        eprintln!("{msg}");
                    }
                    if let Err(error) = self.sweep_watch_dirs("reconcile").await {
                        // 失败不退避不计数：下一拍就是重试。
                        let msg = format!("[reconcile] 周期对账重扫失败，等下一拍重试: {error:#}");
                        log::warn!("{msg}");
                        eprintln!("{msg}");
                    }
                    // WP-E 稳态模型补偿（ADR-090 D1）：数据追平、模型落后的库补一条 ModelOnly；
                    // 范围 / 节流 / 入队形状全在 `reconcile_model_catch_up` 里，出错只告警、不挡下一拍。
                    crate::data_interface::startup_reconcile::reconcile_model_catch_up().await;
                    continue;
                }
            }

            // 限频（见 `WatchSweepGate`）：闸没开就继续等，脏位留着不丢。
            if !gate.take_due(Instant::now(), min_sweep_gap) {
                continue;
            }

            // 保存动作在文件系统上不是原子的，且 E3D SAVEWORK 会跨 ~200-500ms 连续落盘
            // 多份文件：先等一段 settle 窗口让同一次保存的原生/轮询事件尽量落进 notes，
            // 再按「先排空 signal_rx、后取 notes」的顺序合并出 dirty，保证不丢任何唤醒。
            if !settle_duration.is_zero() {
                tokio::time::sleep(settle_duration).await;
            }
            let settled = drain_watch_signals_and_notes(&mut signal_rx, &notes);
            for error in settled.errors {
                println!("文件监控错误: {error}");
            }
            let watched_keys = watched_dir_key_set(&self.watch_dirs());
            changed_paths.extend(
                settled
                    .paths
                    .into_iter()
                    .filter(|path| !is_watched_dir_path(path, &watched_keys)),
            );
            let dirty = std::mem::take(&mut changed_paths);
            if dirty.is_empty() {
                continue;
            }
            println!(
                "候选库文件发生变化，快道逐文件核对（{} 份）: {dirty:?}",
                dirty.len()
            );
            crate::data_interface::batch_scheduler::BatchScheduler::global().arm_auto_work();
            crate::data_interface::initialization_phase::InitializationCoordinator::global().arm();
            match self.sweep_changed_files("watch", &dirty).await {
                Ok(DirtySweepVerdict::Done) => {}
                Ok(DirtySweepVerdict::Escalate(reason)) => {
                    println!("[watch] 快道升格为整面重扫: {reason}");
                    if let Err(error) = self.sweep_watch_dirs("watch").await {
                        let message = format!(
                            "[watch] 完整清单重扫失败，等待下一次事件或对账重试: {error:#}"
                        );
                        log::warn!("{message}");
                        eprintln!("{message}");
                    }
                }
                Err(error) => {
                    let message =
                        format!("[watch] 文件快道核对失败，等待下一次事件或对账重试: {error:#}");
                    log::warn!("{message}");
                    eprintln!("{message}");
                }
            }
        }

        // 走到这里说明信号流已经关闭。对一个本该长驻的看门狗而言这不是正常终止：
        // 过去这里返回 Ok(())，调用方一路 .unwrap() 也是 Ok，看门狗就此静默死亡、
        // 增量再也不会被发现（T903）。
        //
        // 但别把这一条当成「poll 线程死了」的探针：发送端活在回调里、回调活在
        // `watcher` 的 `data_builder` 里，只要 `watcher` 这个对象还在栈上，poll
        // 线程死透了发送端也不会被丢弃，这里就永远等不到关闭。真正的死亡探针是
        // 对账那一拍上的 `watcher.poll()`。
        log::error!("async_watch 事件流意外关闭，增量看门狗已停止监听");
        Err(notify::Error::generic(
            "async_watch 事件流意外关闭，增量看门狗已停止监听",
        ))
    }

    /// 更新指定参考号及其子树的世界变换矩阵
    ///
    /// 当元素的变换属性（位置、旋转、缩放）发生变化时，需要更新该元素及其所有子节点中
    /// 有inst_relate数据的世界变换矩阵。这确保了3D模型在场景中的正确显示。
    ///
    /// # 算法优化
    ///
    /// 采用三步优化策略：
    /// 1. **智能筛选**: 直接获取子树中所有有inst_relate的几何节点，避免无效计算
    /// 2. **批量计算**: 批量获取世界变换矩阵，减少函数调用开销
    /// 3. **批量更新**: 批量执行数据库更新操作，提高IO效率
    ///
    /// # 参数
    ///
    /// * `refnos` - 发生变换变化的根节点参考号集合
    ///
    /// # 返回值
    ///
    /// * `anyhow::Result<()>` - 成功返回Ok(())，失败返回错误信息
    ///
    /// # 性能特点
    ///
    /// - **高效查询**: 使用递归SQL查询一次性获取所有相关节点
    /// - **内存友好**: 分批处理避免大量数据同时加载到内存
    /// - **错误可见**: 任一模型节点无法计算时返回错误，由 pending 任务重试
    pub(crate) async fn update_world_transforms(
        &self,
        refnos: &HashSet<RefnoEnum>,
    ) -> anyhow::Result<()> {
        // 如果没有需要更新的节点，直接返回
        if refnos.is_empty() {
            return Ok(());
        }

        println!("开始更新 {} 个元素及其子树的world transform", refnos.len());

        // 第一步：智能筛选 - 获取子树中所有有inst_relate的几何节点。子树按窗口前
        // 持久态解析，与锁域解析同一纪律（mutation_roots_resolve_against_the_
        // pre_window_persistent_state）。
        let refnos_with_inst_relate = self.get_inst_relate_nodes_in_subtree(refnos).await?;

        if refnos_with_inst_relate.is_empty() {
            println!("子树中没有节点有inst_relate数据，无需更新world transform");
            return Ok(());
        }

        println!(
            "子树中有inst_relate数据的节点数量: {}",
            refnos_with_inst_relate.len()
        );

        // 第二步：变换产物刷新走可路由的后半（写入全部经 execute_model_write）。
        let refnos_vec: Vec<RefnoEnum> = refnos_with_inst_relate.into_iter().collect();
        refresh_world_transform_products(&self.db_option, &refnos_vec).await
    }

    /// 获取指定参考号及其子树中所有有inst_relate数据的几何节点
    ///
    /// 这是一个高性能的树遍历查询方法，用于在复杂的层次结构中快速定位需要更新的几何节点。
    /// 该方法复用无深度上限、循环安全的 `pe_owner` 子树遍历，再批量筛选模型节点。
    ///
    /// # 算法优势
    ///
    /// - **智能过滤**: 只返回有inst_relate数据的节点，避免无效处理
    /// - **深度遍历**: 不设固定层数上限
    /// - **错误可见**: 查询或 record id 解码失败会保留待重试任务
    ///
    /// # 参数
    ///
    /// * `refnos` - 根节点的参考号集合，作为遍历的起始点
    ///
    /// # 返回值
    ///
    /// * `anyhow::Result<HashSet<RefnoEnum>>` - 子树中有inst_relate数据的参考号集合
    ///
    /// # SQL查询说明
    ///
    /// 查询通过 pe_owner 关系向下遍历：
    /// - 检查根节点本身是否有inst_relate
    /// - 循环安全地检查所有后代
    /// - 返回去重后的结果集
    async fn get_inst_relate_nodes_in_subtree(
        &self,
        refnos: &HashSet<RefnoEnum>,
    ) -> anyhow::Result<HashSet<RefnoEnum>> {
        use crate::SUL_DB;
        use crate::data_interface::helper::{collect_pe_subtree_refnos, pe_thing_to_refno};
        use surrealdb::sql::Thing;

        if refnos.is_empty() {
            return Ok(HashSet::new());
        }

        let mut result = HashSet::new();
        let roots = refnos.iter().copied().collect::<Vec<_>>();
        let subtree = collect_pe_subtree_refnos(&roots).await?;
        let subtree = subtree.into_iter().collect::<Vec<_>>();

        for chunk in subtree.chunks(QUERY_BATCH_SIZE) {
            let pe_keys: String = chunk
                .iter()
                .map(|refno| refno.to_pe_key())
                .collect::<Vec<_>>()
                .join(",");
            // 隐含直管段的行（out 指向共享单位几何 inst_info:⟨1⟩/⟨2⟩，挂在 BRAN/HANG
            // 名下）必须排除：它的 world_trans 是「单位圆柱 → 世界管段」的缩放矩阵，
            // 由生成层按分支成员的 arrive/leave 点现场推导；拿元素本身的世界变换去覆盖
            // 它，管段会被画成分支原点处的一个单位圆柱。
            //
            // 排除曾经的代价是「挪一个管件，管件动了而管段停在旧位置」（issue #5）。
            // 那条口子堵在计划层，管段的正确变换只有生成层算得出来，所以计划层的办法
            // 一律是「让拥有这段管的那个单元整根重生成」
            // （`model_update_plan::reroute_derived_geometry_units`）：
            //
            // - 位姿目标落在 BRAN/HANG 里（挪管件、挪整条分支）→ 目标本身改判重生成，
            //   根本不会排 Transform 工作项，走不到这里；
            // - 位姿目标在 BRAN/HANG 之上（挪 PIPE/STRU/ZONE/SITE）→ 它保留 Transform
            //   刷子树，同时子树里的每个 BRAN/HANG 各排一条 RegenRoot。
            //
            // 第二种情形下这道排除仍然会跳过子树里的管段行——那是对的：那些行由随后的
            // 重生成重写，这里拿元素的世界变换覆盖它们只会画出一堆单位圆柱。
            let sql = format!(
                "array::flatten(SELECT VALUE IF record::exists(type::thing('inst_relate', record::id(id))) \
                 AND type::thing('inst_relate', record::id(id)).out != inst_info:⟨1⟩ \
                 AND type::thing('inst_relate', record::id(id)).out != inst_info:⟨2⟩ \
                 {{ [id] }} ELSE {{ [] }} FROM [{pe_keys}]);"
            );
            let mut response = SUL_DB.query(&sql).await?.check()?;
            for value in response.take::<Vec<Thing>>(0)? {
                result.insert(pe_thing_to_refno(value)?);
            }
        }

        Ok(result)
    }
}

/// 子树展开之后的变换产物刷新（`update_world_transforms` 的后半，独立成函数以便
/// 在暂存窗口内单测）：重算世界变换 → trans 记录落库 → world_trans 指针改指 →
/// AABB 刷新 → 房间触发。
///
/// 写入必须全部经 `execute_model_write` 路由：暂存窗口内进暂存库 + journal
/// （ADR-017 I1 窗口计算期间持久层零写入），直写模式带写冲突重试。此前指针
/// UPDATE 直打持久层，是 2026-08-07 审核的 P0：窗口执行中途持久层出现指向
/// 暂存专属 trans 记录的悬空指针（窗口阻断则永久悬空、元素从一切
/// `world_trans.d != none` 读者里消失，D9 形态）；同时暂存里的旧指针让窗口内
/// AABB 刷新拿旧位置算包围盒，提交后模型画在新位置而空间树 / 房间归属停在
/// 旧位置（D1 复活）。
pub(crate) async fn refresh_world_transform_products(
    db_option: &DbOption,
    refnos_vec: &[RefnoEnum],
) -> anyhow::Result<()> {
    use aios_core::get_world_transform;

    for chunk in refnos_vec.chunks(TRANSFORM_BATCH_SIZE) {
        let mut update_sqls = Vec::new();
        let mut transform_map: HashMap<u64, String> = HashMap::new();

        // 批量计算和更新
        for &refno in chunk {
            // 重新计算该节点的世界变换矩阵
            if let Some(world_transform) = get_world_transform(refno).await? {
                // 必须写成 `trans:⟨hash⟩` 记录链接，不能直接塞裸对象：全部读者取的都是
                // `world_trans.d`（`query_insts`、`update_inst_relate_aabbs_by_refnos`…），
                // 而 inst_relate 是 schemaless 表，裸对象会被静默接受、`.d` 变成 none，
                // 于是该元素在几何查询里 world_trans 为空，在包围盒刷新的
                // `where world_trans.d != none` 处被整条过滤掉（ADR-010 D9）。
                let json = serde_json::to_string(&world_transform)
                    .map_err(|e| anyhow::anyhow!("序列化Transform失败: {}", e))?;
                let transform_hash = aios_core::gen_transform_hash(&world_transform);
                // world_trans_d 与指针同语句原子写（P4 写时物化）：值在内存渲染
                // 纯字面量，journal 维持纯数据；停留在旧值的行内副本会让读者
                // 拿到旧位置的几何（与指针不同步 = 静默错值，比缺值更糟）。
                update_sqls.push(format!(
                    "UPDATE {} SET world_trans = trans:⟨{}⟩, world_trans_d = {};",
                    refno.to_inst_relate_key(),
                    transform_hash,
                    json
                ));
                transform_map.entry(transform_hash).or_insert(json);
            } else {
                anyhow::bail!("无法计算已有模型节点 {refno} 的 world transform");
            }
        }

        // trans 记录要先落库，否则 world_trans 会指向不存在的记录，`.d` 一样取不到。
        crate::fast_model::utils::save_transforms_to_surreal(&transform_map).await?;

        // 指针批量改指：与 trans 记录、AABB 指针同一条写路由——暂存窗口内进
        // 暂存库 + journal，直写模式经 execute_surreal_checked 获得写冲突重试
        // （此前的裸 query 连冲突重试都没有）。
        if !update_sqls.is_empty() {
            let batch_sql = update_sqls.join("");
            println!("执行world transform更新SQL，批次大小: {}", chunk.len());
            crate::surreal_retry::execute_model_write(&batch_sql, "更新 world_trans 指针").await?;
        }
    }

    // world_trans 一变，inst_relate.aabb（由 world_trans * geo.trans 变换 geo.aabb 合并
    // 而来）立即失效。这条便宜路径不重生成几何，永远进不了 process_meshes_update_db_deep，
    // 不在这里显式刷新的话，包围盒与空间树会永久停在旧位置，房间归属随之算错（ADR-010 D1）。
    //
    // replace_exist 必须传 true：默认的 replace_mesh=false 会给 SQL 追加 `and aabb=none`，
    // 而这条路径上的元素全都已经有包围盒，会被整批跳过。
    // 纯 POS/ORI 移动正是「设备从 A 房挪到 B 房」。显式增量入口只为包围盒确实
    // 变化的目标建任务：直写时 AABB 指针、room pending、spatial epoch 同事务，
    // 暂存时把变化寄存进窗口并由尾事务收口，调用方不再做有崩溃窗口的后置入队。
    update_inst_relate_aabbs_by_refnos_incremental(refnos_vec, true).await?;

    println!("world transform更新完成");
    Ok(())
}

#[cfg(test)]
mod transform_subtree_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "manual live: requires the configured AvevaMarineSample Surreal database"]
    async fn live_transform_branch_includes_known_model_child() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let branch = RefnoEnum::from("24381/100817");
        let damp = RefnoEnum::from("24381/100819");
        let nodes = manager
            .get_inst_relate_nodes_in_subtree(&HashSet::from([branch]))
            .await
            .expect("collect model nodes in BRAN subtree");
        assert!(nodes.contains(&damp));
        manager
            .update_world_transforms(&HashSet::from([branch]))
            .await
            .expect("refresh BRAN subtree transforms");
    }
}

/// 2026-08-07 审核 P0 的回归：暂存窗口内纯位姿 Transform 的写路由。
///
/// 此前 `run_staged_non_regen_work` → `update_world_transforms` 的 world_trans
/// 指针批量 UPDATE 用 `SUL_DB.query` 直写持久层——窗口计算期间持久层被写入
/// 指向暂存专属 trans 记录的悬空指针，且暂存里的旧指针让窗口内 AABB 刷新拿
/// 旧位置算包围盒、房间变更判定失灵。该路径此前没有任何测试覆盖。
#[cfg(test)]
mod staged_transform_write_routing_tests {
    use super::*;

    /// 「回退即红」源码钉：变换产物刷新的函数体内不得出现 SUL_DB 直连，指针
    /// 批量 UPDATE 必须经 execute_model_write 路由。函数嵌着窗口设施与实库
    /// 查询、无法用纯函数钉住，与本文件其余源码钉同一手法（marker 用 `concat!`
    /// 拼接，避免本测试自己的字面量先于真函数被命中）。
    #[test]
    fn transform_pointer_updates_route_through_execute_model_write() {
        let src = include_str!("increment_manager.rs");
        let body = src
            .split_once(concat!(
                "pub(crate) async fn ",
                "refresh_world_transform_products("
            ))
            .expect("refresh_world_transform_products 必须存在")
            .1
            .split_once(concat!("mod ", "transform_subtree_tests"))
            .expect("函数体到下一个测试模块为止")
            .0;
        assert!(
            !body.contains(concat!("SUL", "_DB")),
            "变换产物刷新不得出现任何 SUL_DB 直连（2026-08-07 P0）"
        );
        assert!(
            body.contains("execute_model_write"),
            "world_trans 指针 UPDATE 必须经 execute_model_write 路由"
        );
    }
}

/// 重扫跳过分支的源码钉（2026-08-17 审核 P1/P2）。
///
/// marker 一律用 `concat!` 拼接：本模块自己的字面量不许先于真代码被
/// `split_once` / `find` 命中（同文件 `transform_pointer_updates_...` 的手法）。
#[cfg(test)]
mod sweep_skip_blocker_pins {
    /// 重扫路径上「跳过一个候选」必须留下阶段 blocker，不许无声。
    ///
    /// 会话号读失败若只 warn+continue，ADR-025 的清单会在缺着这个库的情况下
    /// 宣告 data_ready、模型门照开，而库持续读不动时外面没有任何痕迹；连败
    /// park 的跳过分支同理。回退到静默跳过就红。
    #[test]
    fn sweep_skips_always_leave_a_phase_blocker() {
        let source = include_str!("increment_manager.rs");
        let sweep = source
            .split_once(concat!("async fn ", "sweep_dirs("))
            .expect("sweep_dirs 必须存在")
            .1
            .split_once(concat!("fn ", "reinit_batch("))
            .expect("sweep_dirs 之后是 reinit_batch")
            .0;

        let sesno_err = sweep
            .split_once(concat!("无法读取最新会话", "的数据库文件"))
            .expect("会话号读失败分支必须存在")
            .1;
        let blocker_at = sesno_err
            .find(concat!("phase_blockers", ".push"))
            .expect("会话号读失败必须记阶段 blocker");
        let continue_at = sesno_err
            .find(concat!("continue", ";"))
            .expect("随后跳过该候选");
        assert!(blocker_at < continue_at, "blocker 必须在 continue 之前");

        let parked = sweep
            .split_once(concat!("batch_failure", "_parked("))
            .expect("连败 park 检查必须在重扫路径上")
            .1;
        let blocker_at = parked
            .find(concat!("phase_blockers", ".push"))
            .expect("park 的跳过必须记阶段 blocker");
        let continue_at = parked
            .find(concat!("continue", ";"))
            .expect("随后跳过该候选");
        assert!(
            blocker_at < continue_at,
            "park blocker 必须在 continue 之前"
        );

        // park 检查必须在两条入队分支（reinit / discover_batch）之前——
        // 它拦的是「再跑一遍注定失败的批次」，放行后再拦等于没拦。
        let park_at = sweep.find(concat!("batch_failure", "_parked(")).unwrap();
        // 调用可能被 rustfmt 断行（`self\n.discover_batch(`），marker 不带接收者。
        let reinit_at = sweep
            .find(concat!(".reinit", "_batch("))
            .expect("reinit 入队分支");
        let discover_at = sweep
            .find(concat!(".discover", "_batch("))
            .expect("discover 入队分支");
        assert!(
            park_at < reinit_at && park_at < discover_at,
            "park 检查必须先于任何入队分支"
        );
    }
}
