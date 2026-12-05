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
pub fn automatic_discovery_admits(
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
    eprintln!("{msg}");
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
    eprintln!("{msg}");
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


mod watch_helpers;
pub use watch_helpers::{
    IncrementInfo, PROJECT_RUNTIME_SYS_TYPES, is_candidate_db_file, is_pdms_db_file_name,
    is_project_runtime_db_file_name, watch_scope_admits,
};
#[allow(unused_imports)]
pub(crate) use watch_helpers::*;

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
            let mut retried = Vec::new();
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
                // 只有真的多出一行（New / BehindRunning）才记账；Merged / AlreadyCovered 的行早已在账上。
                if matches!(outcome.outcome, Enqueued::New | Enqueued::BehindRunning) {
                    adopted.push((found.phase, hold && !(must || room_must)));
                    if found.phase == crate::data_interface::initialization_phase::DataPhase::Meta {
                        retried.push(found.dbnum);
                    }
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
            // 必备数据库的行重新排上了（失败之后的自动重试，ADR-110）：这条路不换清单，它上一次失败挂在活动清单里、
            // 只挡它自己的阻断还在——不摘的话这一行被自己的旧阻断挡着，要等下一次整份装清单才出得了队。记账在前、摘在后：
            // 屏障由这一行自己接着撑。没失败过的库没有这样的阻断，这一句对它们是空操作。
            for dbnum in retried {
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
            // 只有真的多出一行才记账：Merged / AlreadyCovered 的行早已在账上。
            if merge_into_active
                && matches!(outcome.outcome, Enqueued::New | Enqueued::BehindRunning)
            {
                adopted.push((found.phase, hold && !(must || room_must)));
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
mod tests;
