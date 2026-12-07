//! 启动期的模型覆盖复核：模型水位 ↔ 数据水位对齐，落后的库排 `model_sesno → 文件最新` 的
//! ModelOnly 任务（ADR-058 D4 / ADR-079）。
//! `gen_root` 表退役之后（ADR-079），「这个库的模型欠到哪」只有两枚水位一个说法：
//! `dbnum_watermark.model_sesno` 是模型面唯一的持久事实（ADR-060：被写下的承诺，任务收尾一笔盖），
//! 它落后于 `applied_sesno` 就欠 `model_sesno → 文件最新` 这一窗；`0` = 从没追平过，整库重排。
//! 上一进程死在写库中途的库另有出路：写入标记 `writing{S,T}` → 整库 `Reinitialize`（ADR-073 D3，
//! [`schedule_unfinished_writes_for_reinitialize`]）。
//! 搬出 `model_update_pending.rs` 是计划 §4 **S5a**（缺口 G1）；两个调用点（`lib.rs:1348` 的服务启动、
//! `web_service::handlers:2068` 的人工 `update/execute`）一律写

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::data_interface::increment_host::{
    DataPhase, DiscoveredBatch, Enqueued, IncrementHost, StartupCoverage, StartupReconcile,
};
use crate::data_interface::model_coverage::{CatalogueReconcile, reconcile_catalogue_versions};

use aios_increment::reconcile::{
    GeneratorCheck, StartupPlan, model_only_batch, plan_startup_recovery,
};

/// 启动期把模型水位与数据水位对齐，落后的库排 ModelOnly（ADR-058 D4 / ADR-079）。
/// 1. 每个当前 MDB 里的 DESI 库读一次水位镜像行（启动水化那一次已经整表读过，这里零 I/O），
///    `model_sesno >= applied_sesno` 的库**连窗都不开**；
/// `POST /api/v1/dbnums/{dbnum}/model/rebuild`。
/// [落地][crate::data_interface::initialization_phase::InitializationCoordinator::record_startup_coverage]
/// [`begin_startup_reconcile`](crate::data_interface::initialization_phase::InitializationCoordinator::begin_startup_reconcile)
pub async fn reconcile_model_coverage_at_startup(increment: &IncrementHost) {
    let coverage = reconcile_model_coverage_at_startup_inner(increment).await;
    increment.record_startup_coverage(coverage);
    increment.settle_startup_reconcile();
    // 复核可能刚排进一批工作项；调度器的空闲等待是 30 秒一圈，不叫醒就白等一圈。
    increment.wake();
}

/// 启动水化段的**第一步**（ADR-073 D3）：把上一进程死在写库中途的库排成
/// `Reinitialize`。这里只分类和排队；整库清空留在 worker 冻结点执行。
/// [`hydrate_watermark_mirror`](crate::data_interface::dbnum_state::hydrate_watermark_mirror)
pub async fn schedule_unfinished_writes_for_reinitialize(increment: &IncrementHost) -> Vec<String> {
    let states = match crate::data_interface::write_state::writing_states().await {
        Ok(states) => states,
        Err(error) => {
            return vec![format!(
                "写入标记扫描失败：本次启动不能安排未完成写入重建（是未知，不是「都干净」），下次启动重试: {error:#}"
            )];
        }
    };
    if states.is_empty() {
        return Vec::new();
    }
    // 排队要的是登记行里的项目 / 库类型 / 文件路径。读不到就只回退不排队——watcher 首扫
    let registered = crate::data_interface::dbnum_state::list_registered()
        .await
        .map(|rows| {
            rows.into_iter()
                .map(|state| (state.dbnum, state))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();

    let mut lines = vec![format!(
        "写入标记扫描：{} 个库上一次死在写库中途，逐库安排 Reinitialize（ADR-073 D3）",
        states.len()
    )];
    for state in states {
        lines.push(format!(
            "  dbnum={} interrupted_intent={} 窗口 {}→{}，保留标记等待 worker 整库重建",
            state.dbnum,
            state.intent.as_str(),
            state.start_sesno,
            state.end_sesno
        ));
        lines.push(format!(
            "    {}",
            schedule_reinitialize(increment, registered.get(&state.dbnum), &state)
        ));
    }
    lines
}

/// 把未完成写入排成整库重建。排不成时保留 `writing` 标记；watcher 首扫产生的
/// 任意同库批次到 worker 冻结点后也会被该标记就地转成 Reinitialize。
fn schedule_reinitialize(
    increment: &IncrementHost,
    state: Option<&crate::data_interface::dbnum_state::DbnumState>,
    marker: &crate::data_interface::write_state::WriteState,
) -> String {
    let Some(state) = state else {
        return format!(
            "dbnum={} 在登记表里没有行，Reinitialize 暂未排成；writing 标记保留",
            marker.dbnum
        );
    };
    if state.file_path.is_empty() {
        return format!(
            "dbnum={} 登记行没有文件路径，Reinitialize 暂未排成；writing 标记保留",
            marker.dbnum
        );
    }
    let path = std::path::PathBuf::from(&state.file_path);
    let intent = crate::data_interface::write_state::recovery_batch_intent(marker.intent);
    let applied = state.applied_sesno.max(0);
    let found = DiscoveredBatch {
        project: state.owner_project.clone(),
        dbnum: marker.dbnum,
        db_type: state.db_type.clone(),
        phase: DataPhase::of_db_type(&state.db_type),
        epoch_id: 0,
        intent,
        model_start_sesno: None,
        path,
        file_name: state.file_name.clone(),
        applied_sesno: applied,
        file_latest_sesno: marker.end_sesno.max(applied),
        previous_observed_sesno: applied,
        first_pending_sesno_time: None,
        file_latest_sesno_time: None,
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: BTreeMap::new(),
    };
    let outcome = increment.enqueue(&found, false);
    format!(
        "dbnum={} 已排整库重建 intent={} task={}",
        marker.dbnum, outcome.info.intent, outcome.info.task_id
    )
}

use aios_increment::reconcile::{
    dbnums_retired_from_mdb, dbnums_without_model_watermark, retired_from_mdb_banner,
};

pub(crate) async fn current_mdb_design_dbnums() -> anyhow::Result<BTreeSet<u32>> {
    tokio::task::spawn_blocking(crate::data_interface::model_source::mdb_design_dbnums)
        .await
        .map_err(|error| anyhow::anyhow!("读取 MDB 成员的阻塞任务异常: {error}"))?
        .map(|dbnums| dbnums.into_iter().collect())
}

/// 启动复核为一个落后的库取右端时的三种结局（09-04 审核 #7）。
enum StartupTargetLookup {
    Found(crate::data_interface::model_source::SourceVersion),
    /// 这个 dbnum 不在当前 MDB：没有文件可核，只能点名——它**不是**「这次没确认」。
    NotInMdb,
    /// 成员名单读不到、stat 失败、解会话失败：这一轮没确认。
    Unreadable(anyhow::Error),
}

use aios_increment::reconcile::startup_reconcile_result;

async fn reconcile_model_coverage_at_startup_inner(increment: &IncrementHost) -> StartupCoverage {
    let mut coverage = StartupCoverage {
        scope: if increment.watch_active() {
            "watch"
        } else {
            "all"
        },
        in_scope: 0,
        candidates: 0,
        no_credential_dbnums: None,
        reconcile: StartupReconcile::default(),
    };
    let registered = match crate::data_interface::dbnum_state::list_registered().await {
        Ok(rows) => rows,
        Err(error) => {
            println!("模型水位恢复扫描失败：读不到 DBNUM 注册表，本次按未确认处理: {error:#}");
            coverage.reconcile.result = "watermarks_failed";
            return coverage;
        }
    };
    let registered_by_dbnum = registered
        .into_iter()
        .map(|state| (state.dbnum, state))
        .collect::<BTreeMap<_, _>>();
    // `watch_dbnums=[]` means unrestricted watcher intake, not unrestricted MDB
    // initialization. Startup model recovery is still scoped to the current MDB's
    // declared DESI set; historical watermark rows outside that set are retained
    // but must not reopen work in this project startup.
    let mdb_design_dbnums = match current_mdb_design_dbnums().await {
        Ok(dbnums) => dbnums,
        Err(error) => {
            println!(
                "模型水位核对失败：读取当前 MDB 的 DESI 成员名单失败，启动覆盖范围未知: {error:#}"
            );
            coverage.reconcile.result = "mdb_members_failed";
            return coverage;
        }
    };
    let candidate_dbnums = mdb_design_dbnums.clone();
    coverage.candidates = candidate_dbnums.len();
    coverage.no_credential_dbnums = Some(dbnums_without_model_watermark(
        &mdb_design_dbnums,
        &registered_by_dbnum,
        |dbnum| increment.watch_admits(dbnum),
    ));
    // GitHub #41：反方向那一栏——盖过水位、却不再被当前 MDB 声明的元素库。只点名，不清、不排工。
    let retired_from_mdb = dbnums_retired_from_mdb(&mdb_design_dbnums, &registered_by_dbnum);
    if let Some(banner) = retired_from_mdb_banner(&retired_from_mdb) {
        println!("{banner}");
    }
    // 目录那一格挂在开窗之前、也挂在候选为空的早退之前：目录前移与本库有没有落后是两件
    let CatalogueReconcile {
        stale: stale_catalogue,
        unreadable: unreadable_catalogue,
        windows: catalogue_windows,
        cascade: catalogue_cascade,
        behind_out_of_scope: catalogue_behind_out_of_scope,
        dependency_refresh: catalogue_dependency_refresh,
        ..
    } = reconcile_catalogue_versions(increment).await;
    // 目录那一位的语义（P3 起）：前移了**且**反查没能精确回答——某个库退化、或整个反查没跑成。
    let catalogue_cascade_degraded = catalogue_cascade
        .as_ref()
        .is_some_and(|cascade| cascade.is_degraded());
    if !stale_catalogue.is_empty() {
        println!(
            "目录版本核对：{} 个 CATA 库已前移到新会话，而库级目录落款还在旧目录上 \
             dbnum={stale_catalogue:?}。下面每库一行是这一窗变了什么，末行是反查排了什么\
             （2026-09-06 计划 P3）；反查没跑成 / 退化的库只剩按需 ensure 的目录落款判据兜底，\
             或人工 POST /api/v1/dbnums/{{dbnum}}/model/rebuild：",
            stale_catalogue.len()
        );
        for window in &catalogue_windows {
            println!("  {}", window.banner_line());
        }
        if let Some(cascade) = &catalogue_cascade {
            println!("  {}", cascade.banner_line());
        }
    }
    if unreadable_catalogue > 0 {
        println!(
            "目录版本核对：{unreadable_catalogue} 个记在案的 CATA 库在当前 MDB 里读不到最新会话\
             （换过 MDB / 文件不在了），这几个是**未知**、不算已确认过期"
        );
    }
    // GitHub #67：限定域外落后的库启动时说一次——这是它们唯一会被说出来的时刻（周期拍安静时不重复）。
    if !catalogue_behind_out_of_scope.is_empty() {
        println!(
            "{}",
            crate::data_interface::model_coverage::behind_out_of_scope_line(
                &catalogue_behind_out_of_scope
            )
        );
    }
    // A3：数据面那一半——已入库依赖行随目录前移。安静的一次不出声。
    if let Some(line) = catalogue_dependency_refresh.banner_line() {
        println!("目录版本核对：{line}");
    }
    // 数据库架构版本：启动时全局核对一次，只点名、不排任务（与 generator 的自动重排刻意不同）。
    // 有 watch_dbnums 时那就是句假话（2026-10-29 演练发现：只放开 7352 却列了 29 个库）。
    let reconcile_dbnums = match crate::data_interface::storage_upgrade::scope_dbnums(increment).await {
        Ok(dbnums) => dbnums,
        Err(error) => {
            log::warn!("数据库架构版本升级范围核对失败，按 MDB 候选 ∩ 监听范围退避: {error:#}");
            candidate_dbnums
                .iter()
                .copied()
                .filter(|dbnum| increment.watch_admits(*dbnum))
                .collect()
        }
    };
    match crate::data_interface::storage_version_reconcile::report_and_log(&reconcile_dbnums).await
    {
        Ok(report) => {
            crate::data_interface::storage_upgrade::observe_startup(&report).await;
            if !report.is_caught_up()
                && !crate::data_interface::storage_upgrade::is_fresh_database()
            {
                println!(
                    "数据库架构版本不匹配（库里 {} / 期望 {}）：请在运维面板或 POST /api/v1/storage-version/upgrade 升级，升级会清空并重新解析、生成以下库：{:?}",
                    report
                        .stored
                        .map_or_else(|| "none".to_owned(), |value| value.to_string()),
                    report.expected,
                    reconcile_dbnums
                );
            }
        }
        Err(error) => {
            println!("数据库架构版本核对：读不到 storage_version:current，本次跳过: {error:#}");
        }
    }

    if candidate_dbnums.is_empty() {
        println!("模型水位核对：没有需要恢复的库");
        coverage.reconcile.result = "ok";
        coverage.reconcile.retired_from_mdb = retired_from_mdb;
        coverage.reconcile.catalogue_cascade_degraded = catalogue_cascade_degraded;
        coverage.reconcile.stale_catalogue_dbnums = stale_catalogue;
        coverage.reconcile.unreadable_catalogue_dbnums = unreadable_catalogue;
        coverage.reconcile.catalogue_windows = catalogue_windows;
        coverage.reconcile.catalogue_cascade = catalogue_cascade;
        coverage.reconcile.catalogue_dependency_refresh = catalogue_dependency_refresh;
        coverage.reconcile.catalogue_behind_out_of_scope = catalogue_behind_out_of_scope;
        return coverage;
    }

    // GitHub #73：库级生成器落款。读不到（`None`）这一轮不按生成器排——不许一次库抖动把每个库都排一遍。
    let generator_rebuild_enabled = crate::options::model_rebuild_on_generator_change();
    let stamped_generators = match crate::data_interface::generator_reconcile::stamped_generators()
        .await
    {
        Ok(map) => Some(map),
        Err(error) => {
            println!("生成器核对：读不到水位行的生成器落款，本次启动不按生成器排重算: {error:#}");
            None
        }
    };
    let StartupRecoveryExecution {
        examined,
        windows,
        enqueued,
        unreadable,
        mut not_in_mdb,
        generator_stale,
    } = execute_startup_recoveries(
        increment,
        &candidate_dbnums,
        &registered_by_dbnum,
        &GeneratorCheck {
            current: crate::data_interface::generator_reconcile::current_generator(),
            enabled: generator_rebuild_enabled,
            stamps: stamped_generators.as_ref(),
        },
        |dbnum| async move {
            match tokio::task::spawn_blocking(move || {
                match crate::data_interface::model_source::source_file_lookup(dbnum) {
                    Ok(None) => StartupTargetLookup::NotInMdb,
                    Err(error) => StartupTargetLookup::Unreadable(error),
                    Ok(Some(_)) => {
                        match crate::data_interface::model_source::latest_source_version(dbnum) {
                            Ok(target) => StartupTargetLookup::Found(target),
                            Err(error) => StartupTargetLookup::Unreadable(error),
                        }
                    }
                }
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(error) => StartupTargetLookup::Unreadable(anyhow::anyhow!(
                    "读取文件最新会话的阻塞任务异常: {error}"
                )),
            }
        },
    )
    .await;
    let window_failed = 0usize;
    for line in crate::data_interface::cross_db_handoff::replay_pending_handoffs(
        increment, "startup", false, None,
    )
    .await
    {
        println!("[startup-handoff] {line}");
    }
    if !not_in_mdb.is_empty() {
        not_in_mdb.sort_unstable();
        let sample = not_in_mdb
            .iter()
            .take(12)
            .map(|dbnum| dbnum.to_string())
            .collect::<Vec<_>>()
            .join("、");
        println!(
            "模型水位核对：{} 个库在当前 MDB 里声明了、却没有登记行或不在成员文件里；\
             没有文件可核，只点名、不计入「未确认」：{sample}{}",
            not_in_mdb.len(),
            if not_in_mdb.len() > 12 { " …" } else { "" }
        );
    }
    if !generator_stale.is_empty() {
        println!(
            "生成器核对：{} 个库的库级生成器落款与本进程不一致 dbnum={generator_stale:?}（{}）；{}",
            generator_stale.len(),
            crate::build_info::vendor_build_ids(),
            if generator_rebuild_enabled {
                "已按整库重排处理（ModelOnly 起点 0，reason=model_generator_changed）"
            } else {
                "开关 model_rebuild_on_generator_change 关着，只点名；要重算请 POST /api/v1/dbnums/{dbnum}/model/rebuild"
            }
        );
    }
    println!(
        "模型水位核对完成：核对 {examined} 库，落后 {windows} 库，排队 {enqueued} 项，\
         取不到文件最新 {unreadable} 库，不在当前 MDB {} 库",
        not_in_mdb.len()
    );
    coverage.in_scope = examined;
    coverage.reconcile = StartupReconcile {
        // 最重的那一档说了算：开窗失败要人动手，取不到文件最新只是这一轮没确认；
        result: startup_reconcile_result(window_failed, unreadable),
        unreadable,
        not_in_mdb: not_in_mdb.len(),
        retired_from_mdb,
        window_failed,
        lagging: windows,
        windows_opened: windows - window_failed,
        // 目录那一格**不参与** `result` 的取重：`result` 说的是「这次复核本身跑成没跑成」，
        catalogue_cascade_degraded,
        stale_catalogue_dbnums: stale_catalogue,
        unreadable_catalogue_dbnums: unreadable_catalogue,
        catalogue_windows,
        catalogue_behind_out_of_scope,
        catalogue_cascade,
        catalogue_dependency_refresh,
        generator_stale_dbnums: generator_stale,
    };
    coverage
}

struct StartupRecoveryExecution {
    examined: usize,
    windows: usize,
    enqueued: usize,
    unreadable: usize,
    not_in_mdb: Vec<u32>,
    generator_stale: Vec<u32>,
}

async fn execute_startup_recoveries<F, Fut>(
    increment: &IncrementHost,
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, crate::data_interface::dbnum_state::DbnumState>,
    generator: &GeneratorCheck<'_>,
    mut lookup_source: F,
) -> StartupRecoveryExecution
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = StartupTargetLookup>,
{
    let StartupPlan {
        examined,
        not_registered: mut not_in_mdb,
        generator_stale,
        recoveries,
    } = plan_startup_recovery(
        declared,
        registered,
        |dbnum| increment.watch_admits(dbnum),
        generator,
    );

    let mut windows = 0usize;
    let mut enqueued = 0usize;
    let mut unreadable = 0usize;
    for (dbnum, recovery) in recoveries {
        let state = &registered[&dbnum];
        let source = match lookup_source(dbnum).await {
            StartupTargetLookup::Found(target) => target,
            StartupTargetLookup::NotInMdb => {
                not_in_mdb.push(dbnum);
                continue;
            }
            StartupTargetLookup::Unreadable(error) => {
                unreadable += 1;
                println!(
                    "模型水位核对跳过 dbnum={dbnum}（取不到文件最新会话，按未确认处理，\
                     启动继续）: {error:#}"
                );
                continue;
            }
        };
        println!(
            "[model-completion] dbnum={dbnum} applied={} model={} reason={}",
            state.applied_sesno, state.model_sesno, recovery.reason,
        );
        if source.sesno < state.applied_sesno as u32 {
            unreadable += 1;
            println!(
                "模型恢复跳过 dbnum={dbnum}：登记应用水位 {} 超过文件最新 {}",
                state.applied_sesno, source.sesno
            );
            continue;
        }
        windows += 1;
        let outcome = increment.enqueue(&model_only_batch(state, recovery, source.file), false);
        if outcome.outcome != Enqueued::AlreadyCovered {
            enqueued += 1;
        }
        println!(
            "启动模型恢复已排 Task dbnum={dbnum} model={}→{} intent={} task={}",
            recovery.model_start_sesno, state.applied_sesno, outcome.info.intent, outcome.info.task_id
        );
    }

    StartupRecoveryExecution {
        examined,
        windows,
        enqueued,
        unreadable,
        not_in_mdb,
        generator_stale,
    }
}

/// `/health.model_catch_up_enqueued_total`：本进程稳态补偿累计排了几条 `ModelOnly`（进程内计数）。
static MODEL_CATCH_UP_ENQUEUED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// `/health` 用：稳态补偿累计入队数。
pub fn model_catch_up_enqueued_total() -> u64 {
    MODEL_CATCH_UP_ENQUEUED_TOTAL.load(Ordering::Relaxed)
}

#[cfg(test)]
use aios_increment::reconcile::steady_catch_up_verdict;
use aios_increment::reconcile::{CatchUpGates, plan_steady_catch_up};

/// 稳态补偿这一拍对一个库的去向（[`reconcile_model_catch_up_for`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CatchUpOutcome {
    /// 排了一条 `ModelOnly`（新排、并入既有行或接在运行批次之后）：从 `model_sesno` 补到 `applied_sesno`
    /// （`model_sesno = 0` 是整库重排）。
    Enqueued {
        task_id: String,
        model_sesno: i32,
        applied_sesno: i32,
    },
    /// 没排，一句话说为什么。
    Skipped(String),
}

/// [`steady_catch_up_verdict`] 的第二道闸：这个库的欠账根（生成根账本里还在赶的）是不是**全**在退避期。
pub(crate) fn all_chasing_backing_off(dbnum: u32, applied_sesno: i32, now: Instant) -> bool {
    let chasing = crate::data_interface::model_root_ledger::chasing_entries(dbnum);
    !chasing.is_empty()
        && chasing.iter().all(|(root, _)| {
            crate::data_interface::model_root_ledger::deferral(dbnum, *root, applied_sesno, now)
                .is_some()
        })
}

/// 周期对账拍上的稳态模型补偿（WP-E）：数据追平、模型却落后的库各补一条 `ModelOnly`——
/// 右端 `applied`），范围收窄到「监听域（`watch_scope::admits`）∩ 当前 MDB 的 DESI 成员」，
pub(crate) async fn reconcile_model_catch_up(increment: &IncrementHost) {
    reconcile_model_catch_up_for(increment, None).await;
}

/// [`reconcile_model_catch_up`] 的本体。`only = None` 是周期对账那一拍：看范围里的每个库，不看返回值。
/// `only = Some(名单)` 是人工执行（`update/execute`，2026-11-12）：它刚给名单里的库清了失败账与失败根的退避
/// （`manual_update::release_model_retry`），模型补算这就该重排——排法还是这里的同一枚水位判据、同一个入队形状，
async fn execute_steady_catch_up<B, F, Fut>(
    increment: &IncrementHost,
    declared: &BTreeSet<u32>,
    registered: &BTreeMap<u32, crate::data_interface::dbnum_state::DbnumState>,
    only: Option<&BTreeSet<u32>>,
    is_backing_off: B,
    mut lookup_source: F,
) -> (usize, BTreeMap<u32, CatchUpOutcome>)
where
    B: Fn(u32, i32) -> bool,
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<
        Output = anyhow::Result<crate::data_interface::model_source::SourceVersion>,
    >,
{
    let mut outcomes: BTreeMap<u32, CatchUpOutcome> = BTreeMap::new();
    if let Some(only) = only {
        for dbnum in only.difference(declared) {
            outcomes.insert(
                *dbnum,
                CatchUpOutcome::Skipped("不在当前 MDB 的 DESI 成员里，稳态补偿不管它".to_owned()),
            );
        }
    }
    if declared.is_empty() {
        return (0, outcomes);
    }
    let queued: BTreeSet<u32> = increment
        .snapshot()
        .into_iter()
        .map(|row| row.dbnum)
        .collect();
    let verdicts = plan_steady_catch_up(
        declared,
        registered,
        |dbnum| increment.watch_admits(dbnum),
        only,
        &CatchUpGates {
            queued: &queued,
            all_chasing_backing_off: &is_backing_off,
            parked: &|dbnum, latest| increment.batch_failure_parked(dbnum, latest).is_some(),
        },
    );
    let mut enqueued = 0usize;
    for (dbnum, verdict) in verdicts {
        let mut skip = |reason: &str| {
            if only.is_some() {
                outcomes.insert(dbnum, CatchUpOutcome::Skipped(reason.to_owned()));
            }
        };
        let plan = match verdict {
            Ok(plan) => plan,
            Err(reason) => {
                skip(reason);
                continue;
            }
        };
        let state = &registered[&dbnum];
        let source = match lookup_source(dbnum).await {
            Ok(source) => source,
            Err(error) => {
                log::warn!(
                    "[reconcile] model catch-up 跳过 dbnum={dbnum}（取不到文件最新会话）: {error:#}"
                );
                skip("取不到文件最新会话（见服务日志）");
                continue;
            }
        };
        // 文件比 applied 还旧 = 源回退过：这超出稳态补偿能修的范围，等数据面裁决（回退重建）。
        if source.sesno < state.applied_sesno as u32 {
            skip("文件比数据水位还旧（回退过）：等数据面裁决");
            continue;
        }
        let outcome = increment.enqueue(&model_only_batch(state, plan, source.file), false);
        if outcome.outcome == Enqueued::AlreadyCovered {
            skip("队列里已有覆盖它的任务");
            continue;
        }
        enqueued += 1;
        println!(
            "[reconcile] model catch-up dbnum={dbnum} model={} applied={} reason={} task={}",
            state.model_sesno, state.applied_sesno, plan.reason, outcome.info.task_id
        );
        if only.is_some() {
            outcomes.insert(
                dbnum,
                CatchUpOutcome::Enqueued {
                    task_id: outcome.info.task_id.clone(),
                    model_sesno: state.model_sesno,
                    applied_sesno: state.applied_sesno,
                },
            );
        }
    }
    (enqueued, outcomes)
}

pub(crate) async fn reconcile_model_catch_up_for(
    increment: &IncrementHost,
    only: Option<&BTreeSet<u32>>,
) -> BTreeMap<u32, CatchUpOutcome> {
    let aborted = |reason: &str| -> BTreeMap<u32, CatchUpOutcome> {
        only.into_iter()
            .flatten()
            .map(|dbnum| (*dbnum, CatchUpOutcome::Skipped(reason.to_owned())))
            .collect()
    };
    let declared = match current_mdb_design_dbnums().await {
        Ok(dbnums) => dbnums,
        Err(error) => {
            log::warn!(
                "[reconcile] model catch-up：取不到当前 MDB 的 DESI 成员，这一拍不排: {error:#}"
            );
            return aborted("取不到当前 MDB 的 DESI 成员，这一拍没跑成（见服务日志）");
        }
    };
    if declared.is_empty() {
        return only
            .into_iter()
            .flatten()
            .map(|dbnum| {
                (
                    *dbnum,
                    CatchUpOutcome::Skipped(
                        "不在当前 MDB 的 DESI 成员里，稳态补偿不管它".to_owned(),
                    ),
                )
            })
            .collect();
    }
    let registered = match crate::data_interface::dbnum_state::list_registered().await {
        Ok(rows) => rows
            .into_iter()
            .map(|state| (state.dbnum, state))
            .collect::<BTreeMap<_, _>>(),
        Err(error) => {
            log::warn!("[reconcile] model catch-up：读不到 DBNUM 注册表，这一拍不排: {error:#}");
            return aborted("读不到 DBNUM 注册表，这一拍没跑成（见服务日志）");
        }
    };
    let now = Instant::now();
    let (enqueued, outcomes) = execute_steady_catch_up(
        increment,
        &declared,
        &registered,
        only,
        |dbnum, applied| all_chasing_backing_off(dbnum, applied, now),
        |dbnum| async move {
            tokio::task::spawn_blocking(move || {
                crate::data_interface::model_source::latest_source_version(dbnum)
            })
            .await
            .map_err(|error| anyhow::anyhow!("取文件最新会话的阻塞任务异常: {error}"))?
        },
    )
    .await;
    if enqueued > 0 {
        MODEL_CATCH_UP_ENQUEUED_TOTAL.fetch_add(enqueued as u64, Ordering::Relaxed);
        increment.wake();
    }
    let _ = crate::data_interface::cross_db_handoff::replay_pending_handoffs(
        increment, "catch_up", true, only,
    )
    .await;
    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steady_catch_up_waits_out_a_failed_roots_backoff_and_then_retries() {
        use crate::data_interface::model_root_ledger as ledger;
        use std::time::Duration;
        // 账本是进程全局的：用自己的 dbnum。
        let dbnum = 995_001;
        ledger::forget_dbnum(dbnum);
        let root = ledger::parse_root("24384/7").expect("refno");
        let enqueues = |at: Instant, parked: bool| {
            steady_catch_up_verdict(
                1139,
                1138,
                1139,
                false,
                all_chasing_backing_off(dbnum, 1139, at),
                parked,
            )
            .is_ok()
        };
        assert!(
            !all_chasing_backing_off(dbnum, 1139, Instant::now()),
            "没有欠账根不算「全在退避」"
        );
        ledger::record_failed(dbnum, root, "EQUI", 1139, "boom");
        let failed_at = Instant::now();
        assert!(!enqueues(failed_at, false), "刚失败：退避期里不排");
        let first_due = failed_at + ledger::RETRY_BACKOFF_BASE + Duration::from_secs(1);
        assert!(enqueues(first_due, false), "30 s 退避到期：排一条重试");

        ledger::record_failed(dbnum, root, "EQUI", 1139, "boom");
        let failed_again = Instant::now();
        assert!(!enqueues(failed_again + ledger::RETRY_BACKOFF_BASE + Duration::from_secs(1), false), "再败一次退避翻倍：30 s 之后还不排");
        assert!(enqueues(failed_again + ledger::RETRY_BACKOFF_BASE * 2 + Duration::from_secs(1), false), "60 s 到期再排");

        let other = ledger::parse_root("24384/8").expect("refno");
        ledger::record_failed(dbnum, other, "BRAN", 1139, "boom");
        let both_failed = Instant::now();
        assert!(!enqueues(both_failed, false));
        assert!(enqueues(
            both_failed + ledger::RETRY_BACKOFF_BASE + Duration::from_secs(1),
            false
        ));

        assert!(!enqueues(first_due, true));
        ledger::forget_dbnum(dbnum);
    }

    fn desi_state(dbnum: u32, applied: i32, model: i32) -> crate::data_interface::dbnum_state::DbnumState {
        crate::data_interface::dbnum_state::DbnumState {
            dbnum,
            owner_project: "AMS".to_owned(),
            db_type: "DESI".to_owned(),
            file_name: format!("ams{dbnum}_0001"),
            applied_sesno: applied,
            file_latest_sesno: applied,
            model_sesno: model,
            ..Default::default()
        }
    }

    fn source_version(dbnum: u32, sesno: u32) -> crate::data_interface::model_source::SourceVersion {
        crate::data_interface::model_source::SourceVersion {
            dbnum,
            db_type: "DESI".to_owned(),
            file: std::path::PathBuf::from(format!("/ams/ams{dbnum}_0001")),
            sesno,
            session_time: Some("2026-12-07T00:00:00Z".to_owned()),
        }
    }

    #[tokio::test]
    async fn startup_recovery_execution_enqueues_changed_generators_and_lagging_libraries_and_classifies_source_errors() {
        let increment = IncrementHost::for_tests();
        let registered: BTreeMap<u32, _> = [
            desi_state(8000, 26, 20), // 普通落后：应排 20→26
            desi_state(8001, 26, 20), // 同时落后又生成器陈旧：生成器应压过水位，排 0→26
            desi_state(8002, 26, 20), // 不在当前 MDB：应入 not_in_mdb
            desi_state(8003, 26, 20), // 源回退（sesno < applied）：应入 unreadable，不入队
            desi_state(8004, 26, 20), // 读源报错：应入 unreadable，不入队
            desi_state(8005, 26, 26), // 已追平：不动
        ]
        .into_iter()
        .map(|state| (state.dbnum, state))
        .collect();
        let declared: BTreeSet<u32> = [8000, 8001, 8002, 8003, 8004, 8005, 8006].into_iter().collect();
        let stamps: BTreeMap<u32, Option<String>> = [
            (8000, Some("gen-v2".to_owned())),
            (8001, Some("gen-v1".to_owned())),
            (8002, Some("gen-v2".to_owned())),
            (8003, Some("gen-v2".to_owned())),
            (8004, Some("gen-v2".to_owned())),
            (8005, Some("gen-v2".to_owned())),
        ]
        .into_iter()
        .collect();
        let check = GeneratorCheck {
            current: "gen-v2",
            enabled: true,
            stamps: Some(&stamps),
        };

        let first = execute_startup_recoveries(&increment, &declared, &registered, &check, |dbnum| async move {
            match dbnum {
                8000 | 8001 => StartupTargetLookup::Found(source_version(dbnum, 26)),
                8002 => StartupTargetLookup::NotInMdb,
                8003 => StartupTargetLookup::Found(source_version(dbnum, 25)),
                _ => StartupTargetLookup::Unreadable(anyhow::anyhow!("stat failed")),
            }
        })
        .await;

        assert_eq!(first.examined, 7);
        assert_eq!(first.windows, 2);
        assert_eq!(first.enqueued, 2);
        assert_eq!(first.unreadable, 2);
        assert_eq!(first.not_in_mdb, vec![8006, 8002]);
        assert_eq!(first.generator_stale, vec![8001]);

        let rows = increment.snapshot();
        assert_eq!(rows.len(), 2);
        let by_db: BTreeMap<u32, _> = rows.into_iter().map(|row| (row.dbnum, row)).collect();
        assert_eq!(by_db[&8000].intent, "model_only");
        assert_eq!(by_db[&8000].model_start_sesno, Some(20));
        assert_eq!(by_db[&8001].intent, "model_only");
        assert_eq!(by_db[&8001].model_start_sesno, Some(0));

        // 重复跑一次：队列已有同库行，enqueued 不应再累加。
        let second = execute_startup_recoveries(&increment, &declared, &registered, &check, |dbnum| async move {
            match dbnum {
                8000 | 8001 => StartupTargetLookup::Found(source_version(dbnum, 26)),
                8002 => StartupTargetLookup::NotInMdb,
                8003 => StartupTargetLookup::Found(source_version(dbnum, 25)),
                _ => StartupTargetLookup::Unreadable(anyhow::anyhow!("stat failed")),
            }
        })
        .await;
        assert_eq!(second.windows, 2);
        assert_eq!(second.enqueued, 0, "重复执行命中 AlreadyCovered，不重复计数");

        // 开关关闭：8001 只点名（仍出现在 generator_stale），按普通水位排 20。
        let fresh = IncrementHost::for_tests();
        let disabled_check = GeneratorCheck {
            current: "gen-v2",
            enabled: false,
            stamps: Some(&stamps),
        };
        let off = execute_startup_recoveries(&fresh, &declared, &registered, &disabled_check, |dbnum| async move {
            match dbnum {
                8000 | 8001 => StartupTargetLookup::Found(source_version(dbnum, 26)),
                8002 => StartupTargetLookup::NotInMdb,
                8003 => StartupTargetLookup::Found(source_version(dbnum, 25)),
                _ => StartupTargetLookup::Unreadable(anyhow::anyhow!("stat failed")),
            }
        })
        .await;
        assert_eq!(off.generator_stale, vec![8001]);
        let off_rows: BTreeMap<u32, _> = fresh.snapshot().into_iter().map(|row| (row.dbnum, row)).collect();
        assert_eq!(off_rows[&8001].model_start_sesno, Some(20), "开关关闭时不整库重排");
    }

    #[tokio::test]
    async fn steady_catch_up_execution_enqueues_only_eligible_libraries_and_reports_skip_reasons() {
        let increment = IncrementHost::for_tests();
        let registered: BTreeMap<u32, _> = [
            desi_state(8000, 26, 20), // 合格：应入队
            desi_state(8001, 26, 20), // 预先排队：应 Skipped
            desi_state(8002, 26, 20), // 退避中：应 Skipped
            desi_state(8003, 26, 20), // 源回退：应 Skipped
            desi_state(8004, 26, 20), // 在 declared 中但不在 only 中：不进 outcomes 也不入队
        ]
        .into_iter()
        .map(|state| (state.dbnum, state))
        .collect();
        let declared: BTreeSet<u32> = [8000, 8001, 8002, 8003, 8004].into_iter().collect();

        // 预先把 8001 放进队列。
        let _ = increment.enqueue(
            &model_only_batch(
                &registered[&8001],
                aios_increment::reconcile::StartupModelRecoveryPlan {
                    model_start_sesno: 20,
                    reason: "seed",
                },
                std::path::PathBuf::from("/ams/ams8001_0001"),
            ),
            false,
        );

        let only: BTreeSet<u32> = [8000, 8001, 8002, 8003, 8009].into_iter().collect();
        let (enqueued, outcomes) = execute_steady_catch_up(
            &increment,
            &declared,
            &registered,
            Some(&only),
            |dbnum, _| dbnum == 8002,
            |dbnum| async move {
                match dbnum {
                    8003 => Ok(source_version(dbnum, 25)),
                    _ => Ok(source_version(dbnum, 26)),
                }
            },
        )
        .await;

        assert_eq!(enqueued, 1);
        assert!(!outcomes.contains_key(&8004), "only 名单外不出现在结果里");
        assert!(matches!(outcomes.get(&8000), Some(CatchUpOutcome::Enqueued { model_sesno: 20, applied_sesno: 26, .. })));
        assert!(matches!(outcomes.get(&8001), Some(CatchUpOutcome::Skipped(msg)) if msg.contains("队列")));
        assert!(matches!(outcomes.get(&8002), Some(CatchUpOutcome::Skipped(msg)) if msg.contains("退避")));
        assert!(matches!(outcomes.get(&8003), Some(CatchUpOutcome::Skipped(msg)) if msg.contains("回退")));
        assert!(matches!(outcomes.get(&8009), Some(CatchUpOutcome::Skipped(msg)) if msg.contains("MDB")));

        let rows: BTreeMap<u32, _> = increment.snapshot().into_iter().map(|row| (row.dbnum, row)).collect();
        assert_eq!(rows[&8000].intent, "model_only");
        assert_eq!(rows[&8000].model_start_sesno, Some(20));
        assert!(!rows.contains_key(&8004));
    }
}
