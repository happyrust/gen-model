//! ModelRefreshPolicy — 增量落库后的模型重生成执行端。
//! 这里只负责「执行」，不负责「决策」：生成根由调用方选定，本模块把它们喂给
//! 生产链路各自选完根后汇入这里：dbnum 任务的模型半边 `batch_worker::run_unit_worklist`
//! `manual_update::generate_unit_model`；整库模型就绪 `model_dbnum_ensure`；`lib.rs` 的
//! 定向重生成入口。`model_update_pending::drain` / `side_effect_pending::drain` 那两条
//! 队列链路已退役（ADR-065 D3 / ADR-072 D5）——模型重算在任务内同步完成，生成出的根经
//! `model_write_behind::publish` 进投影并登记刷盘，任务收尾前等它们拿到 durable ACK

use std::sync::Arc;

use aios_core::RefnoEnum;
use aios_core::pdms_types::*;
use anyhow::Context;

use crate::data_interface::tidb_manager::AiosDBManager;
use crate::fast_model::e3d_model_service::E3dModelService;
use crate::fast_model::room_model::MemoryRoomCalculator;

/// process-store 形态下这一批根用哪台房间计算器：任务传进来的那台（一任务一台，B/T1）或没有任务
enum TaskOrGroupRooms {
    Task(Arc<MemoryRoomCalculator>),
    Group(MemoryRoomCalculator),
}

impl TaskOrGroupRooms {
    fn calculator(&self) -> &MemoryRoomCalculator {
        match self {
            Self::Task(calculator) => calculator,
            Self::Group(calculator) => calculator,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RootGenerationFailure {
    pub root: String,
    pub error: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TargetedGenerationReport {
    pub completed: Vec<String>,
    pub failures: Vec<RootGenerationFailure>,
    pub room_edges_written: usize,
    pub rows_upserted: usize,
    pub commits: usize,
    pub max_transaction_bytes: usize,
    /// 这一批里被判**不画**的隐式管身点名账（见 `E3dPersistReport::tubes_not_drawn`）。
    pub tubes_not_drawn: Option<String>,
}

/// 读一个测试钩的环境变量，生产保护统一收在这里（T-O-5）：debug 构建（`cargo test` / `cargo run`
/// 默认 profile）照旧只看变量本身；release 构建还要显式设 `AIOS_ALLOW_TEST_HOOKS=1`，否则一律当没设
pub(crate) fn test_hook_var(name: &str) -> Option<String> {
    let allowed = cfg!(debug_assertions)
        || std::env::var_os("AIOS_ALLOW_TEST_HOOKS").is_some_and(|value| value == "1");
    if !allowed {
        return None;
    }
    std::env::var(name).ok()
}

/// 测试钩：`AIOS_TEST_FAIL_ROOTS=24384/24776,24384/23257`。
/// 名单里的根不进入生成器，回执记成失败。没设变量就是空名单；release 构建还要
/// `AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY` 一样走环境变量。
pub(crate) fn generation_failure_injected(root: &str) -> bool {
    root_named_in_fail_hook(test_hook_var("AIOS_TEST_FAIL_ROOTS").as_deref(), root)
}

pub(crate) fn root_named_in_fail_hook(spec: Option<&str>, root: &str) -> bool {
    spec.is_some_and(|spec| {
        spec.split(',')
            .map(str::trim)
            .any(|name| !name.is_empty() && name == root)
    })
}

fn injected_generation_failures(roots: &[String]) -> Vec<RootGenerationFailure> {
    let Some(spec) = test_hook_var("AIOS_TEST_FAIL_ROOTS") else {
        return Vec::new();
    };
    let named = spec
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect::<std::collections::HashSet<_>>();
    roots
        .iter()
        .filter(|root| named.contains(root.as_str()))
        .map(|root| {
            println!("[测试钩] 根 {root} 按 AIOS_TEST_FAIL_ROOTS 记成生成失败，不调用生成器");
            RootGenerationFailure {
                root: root.clone(),
                error: "AIOS_TEST_FAIL_ROOTS".to_string(),
            }
        })
        .collect()
}

/// 把逐根失败并回调用方给的根序。持久层允许同批部分成功，因此不能因为 failures 非空
fn report_from_failures(
    roots: &[String],
    failures: Vec<RootGenerationFailure>,
) -> TargetedGenerationReport {
    let failed = failures
        .iter()
        .map(|failure| failure.root.as_str())
        .collect::<std::collections::HashSet<_>>();
    let completed = roots
        .iter()
        .filter(|root| !failed.contains(root.as_str()))
        .cloned()
        .collect();
    TargetedGenerationReport {
        completed,
        failures,
        ..Default::default()
    }
}

#[cfg(test)]
static FAIL_GENERATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Deep module: one interface, swappable refresh adapters.
pub struct ModelRefreshPolicy;

impl ModelRefreshPolicy {
    /// Apply one already-frozen source session window through e3d-model's
    /// incremental API. The data pipeline owns window selection; this method
    /// `run_unit_worklist(…, None, …)` → 根级 `generate_roots`，D3）。P2 用它的
    #[allow(dead_code)]
    pub(crate) async fn apply_window(
        dbnum: u32,
        start_sesno: i32,
        end_sesno: i32,
    ) -> anyhow::Result<()> {
        let target_sesno = u32::try_from(end_sesno).context("invalid target session")?;
        let first_sesno = u32::try_from(start_sesno).context("invalid start session")?;
        let base_sesno = first_sesno.saturating_sub(1);
        // D1（ADR-056）：根级失败进 `model_update_pending` 重试账，不再有窗口级
        let failure_policy =
            crate::store_ops::geom_error::GeometryFailurePolicy::BestEffortFallback;
        crate::data_interface::batch_worker::set_active_task_stage("model_increment");
        let report = E3dModelService::from_current()
            .await?
            .apply_window(dbnum, base_sesno, target_sesno, failure_policy)
            .await?;
        if report.failed == 0 {
            Ok(())
        } else {
            anyhow::bail!(
                "e3d-model incremental generation reported {} failed geometry unit(s)",
                report.failed
            )
        }
    }

    /// Execute explicit, already-planned generation roots. The pending-work
    pub(crate) async fn generate_roots(
        mgr: &AiosDBManager,
        roots: &[String],
    ) -> anyhow::Result<()> {
        Self::generate_roots_with_rooms(mgr, roots, None).await
    }

    /// 同 [`Self::generate_roots`]，带上本任务冻住的房间计算器（一任务一台，B/T1）。
    pub(crate) async fn generate_roots_with_rooms(
        mgr: &AiosDBManager,
        roots: &[String],
        rooms: Option<Arc<MemoryRoomCalculator>>,
    ) -> anyhow::Result<()> {
        let report = Self::generate_roots_report(mgr, roots, rooms).await?;
        if report.failures.is_empty() {
            Ok(())
        } else {
            let examples = report
                .failures
                .iter()
                .take(3)
                .map(|failure| format!("{}: {}", failure.root, failure.error))
                .collect::<Vec<_>>()
                .join("; ");
            anyhow::bail!(
                "e3d-model generation failed for {} root(s): {examples}",
                report.failures.len()
            )
        }
    }

    /// `rooms` 是**本任务**开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，B/T1）：dbnum 任务的
    /// 批量重生成把它传进来，整批根共用；没有任务语境的调用方（路由轮询、手工重生成）给 `None`，房间那一半
    /// 照旧由 flush 时冻的那台算（或 process-store 形态下在这里按组冻一台）。
    pub(crate) async fn generate_roots_report(
        mgr: &AiosDBManager,
        roots: &[String],
        rooms: Option<Arc<MemoryRoomCalculator>>,
    ) -> anyhow::Result<TargetedGenerationReport> {
        Self::generate_roots_report_on_source(mgr, roots, None, None, rooms).await
    }

    /// 与 [`Self::generate_roots_report`] 同一条执行/持久化流水线，但设计文件严格钉在
    pub(crate) async fn generate_roots_report_from_frozen_source(
        mgr: &AiosDBManager,
        roots: &[String],
        source: &aios_e3d_record::frozen_source::FrozenSource,
        room_generation: Option<&str>,
    ) -> anyhow::Result<TargetedGenerationReport> {
        Self::generate_roots_report_on_source(mgr, roots, Some(source), room_generation, None).await
    }

    async fn generate_roots_report_on_source(
        mgr: &AiosDBManager,
        roots: &[String],
        explicit_source: Option<&aios_e3d_record::frozen_source::FrozenSource>,
        expected_room_generation: Option<&str>,
        task_rooms: Option<Arc<MemoryRoomCalculator>>,
    ) -> anyhow::Result<TargetedGenerationReport> {
        if roots.is_empty() {
            return Ok(TargetedGenerationReport::default());
        }
        let injected = injected_generation_failures(roots);
        if !injected.is_empty() && injected.len() == roots.len() {
            return Ok(report_from_failures(roots, injected));
        }
        let generate_roots: Vec<String> = if injected.is_empty() {
            Vec::new()
        } else {
            let failed = injected
                .iter()
                .map(|failure| failure.root.as_str())
                .collect::<std::collections::HashSet<_>>();
            roots
                .iter()
                .filter(|root| !failed.contains(root.as_str()))
                .cloned()
                .collect()
        };
        let roots_for_generate: &[String] = if injected.is_empty() {
            roots
        } else {
            generate_roots.as_slice()
        };
        let dbnum_probe = crate::bench_probe::span("gen.dbnum_for_roots");
        let dbnum = E3dModelService::dbnum_for_roots(roots).await?;
        drop(dbnum_probe);
        // memory 读源作用域（plan 2026-09-06 §8 R2）不等 ingest 初始化写者，也不把库当权威；发布目标另判：
        // ingest fallback 不走同步的逐根发布、就绪只看投影（`ProjectionOnly`），read-through 的 kv-mem
        // 是本进程正式 process store，仍走逐根模型行 + 房间边 + 回执事务。
        let memory_only = crate::model_domain::model_read_route::memory_only_for(dbnum);
        let publication_policy =
            crate::model_domain::model_read_route::publication_policy(memory_only);
        if !memory_only {
            mgr.increment.require_model_generation()?;
        }
        #[cfg(test)]
        if FAIL_GENERATIONS
            .fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            anyhow::bail!("injected model generation failure");
        }
        // D1（ADR-056）：模型失败不阻断水位，根级失败进重试账；`Required` 只属于
        // 已退役的暂存窗口。
        let failure_policy =
            crate::store_ops::geom_error::GeometryFailurePolicy::BestEffortFallback;
        crate::data_interface::batch_worker::set_active_task_stage("model_generate");
        // ADR-071 D1：没有初始化 run、不等 ACK、不等别的写者——同一 dbnum 只有本任务一个写者，
        // 生成完就地把行写进库。冻结源在手（任务窗口内）就钉它那一版文件，否则取文件最新。
        let mut diagnostic = crate::process_diagnostics::Operation::begin(
            "model.source.begin",
            format!(
                "dbnum={dbnum} roots={roots:?} frozen={}",
                explicit_source.is_some()
            ),
        );
        let service_probe = crate::bench_probe::span("gen.service_open");
        let service = match explicit_source {
            Some(source) => {
                anyhow::ensure!(
                    source.dbnum() as u32 == dbnum,
                    "explicit frozen source dbnum {} cannot generate roots owned by dbnum {dbnum}",
                    source.dbnum()
                );
                E3dModelService::from_frozen_source(source).await?
            }
            None => match crate::data_interface::batch_worker::active_frozen_source()? {
                Some(source) => {
                    anyhow::ensure!(
                        source.dbnum() as u32 == dbnum,
                        "active file round dbnum {} cannot generate roots owned by dbnum {dbnum}",
                        source.dbnum()
                    );
                    E3dModelService::from_frozen_source(&source).await?
                }
                None => E3dModelService::from_current().await?,
            },
        };
        drop(service_probe);
        diagnostic.stage(
            "model.geometry.begin",
            format!("dbnum={dbnum} roots={roots:?}"),
        );
        // 没带房间计算器来的调用方（页面按需生成、路由轮询、手工重生成）在持久档下这里冻一台交给生成 worker：
        // 逐元素的归属在烘焙时并行算好、随回执带到写后台，写后台三道闸过了就只渲染（`room_carried`）。不冻的话
        // 写后台落库时要一根一根回读网格重算（`room_recomputed`），而且是串行的——2026-12-01 实测最大的 SITE
        // 每次重新生成这一段 3.4 到 4 s。冻不出来（常驻模型在建 / 房间关着）就是 `None`，照旧由写后台那一头处置；
        let task_rooms = match task_rooms {
            Some(rooms) => Some(rooms),
            None if crate::options::store_mode().is_durable() => {
                let _probe = crate::bench_probe::span("gen.freeze_rooms");
                crate::fast_model::room_edge_recompute::TaskRoomCalculator::freeze()
                    .frozen()
                    .cloned()
            }
            None => None,
        };
        let generate_probe = crate::bench_probe::span("gen.generate_and_persist_roots");
        let persisted = service
            .generate_and_persist_roots(
                dbnum,
                roots_for_generate,
                failure_policy,
                task_rooms.clone(),
            )
            .await
            .map_err(|error| {
                diagnostic.finish(format!("geometry_failed dbnum={dbnum}: {error:#}"));
                error
            })?;
        drop(generate_probe);
        // `failed=0 failures=[]` 是这一行的常态，而「按设计不画」的那几根管就消失在这份
        let tubes_not_drawn = persisted.tubes_not_drawn.clone();
        diagnostic.stage(
            "model.geometry.done",
            format!(
                "dbnum={dbnum} failed={} failures={:?}{}",
                persisted.failed,
                persisted.failed_roots,
                tubes_not_drawn
                    .as_deref()
                    .map(|line| format!(" {line}"))
                    .unwrap_or_default()
            ),
        );
        let generation_failures = persisted
            .failed_roots
            .iter()
            .map(|(root, error)| RootGenerationFailure {
                root: format!("{}/{}", root.word0, root.word1),
                error: error.clone(),
            })
            .collect::<Vec<_>>();
        let mut generation_failures = generation_failures;
        generation_failures.extend(injected);
        let generation_failed_roots = generation_failures
            .iter()
            .map(|failure| failure.root.clone())
            .collect::<std::collections::HashSet<_>>();
        // `failed` 是元素计数，说不出是谁坏的；整批判死只在**没有一个根认领**那些失败时才成立。
        let failures_are_attributed =
            !generation_failures.is_empty() || !persisted.partial_roots.is_empty();
        if persisted.failed == 0 || failures_are_attributed {
            // 读透形态（`data_face = read-through`）：新生成的每根在**发布模型行之前**先把
            // 子树（DFS 访问名单 ∪ 祖先链）的数据面终态写透进 `pe` / `ATT_*` / `pe_owner`
            // ——plant-ui 拿到 ensure 回执后读模型行时 `in.owner` 已经在。生成服务只报名单
            // （ADR-057：模型面不认识库），读文件用的 `DbSet` 与生成钉同一版会话。
            let read_through_set = if crate::options::data_face().is_read_through()
                && crate::options::store_mode().is_durable()
                && !persisted.visited_by_root.is_empty()
            {
                match Self::open_read_through_source(&service, dbnum, &persisted) {
                    Ok(opened) => Some(opened),
                    Err(error) => {
                        log::error!(
                            "read_through_degraded: dbnum {dbnum} 的读透源打不开，本批 {} 根不能建立 durable mirror job：{error:#}",
                            roots.len()
                        );
                        return Ok(TargetedGenerationReport {
                            completed: Vec::new(),
                            failures: roots
                                .iter()
                                .map(|root| RootGenerationFailure {
                                    root: root.clone(),
                                    error: format!("durable mirror source unavailable: {error:#}"),
                                })
                                .collect(),
                            ..Default::default()
                        });
                    }
                }
            } else {
                None
            };
            // CATA 依赖块（plan 2026-09-06 §3 D6 (c)）：摄入 + 落库的形态下，每根发布前把它子树
            // （e3d-model DFS `visited`）依赖的目录链元素 Fresh 入库——服务 ADR-056 N7 下 `pe` 零行的库
            // 走按需 ensure 时属性面板也有目录属性可读。独立于模型发布事务，失败只 warning、不拦发布
            // （ADR-056 D1 的对偶：依赖块也不拦模型）。memory 路由不摄入属性/目录依赖；
            // read-through process store 只接模型行、房间边与根回执。
            let dependency_probe = crate::bench_probe::span("gen.open_dependency_source");
            let dependency_source = if !memory_only
                && !crate::options::data_face().is_read_through()
                && crate::options::store_mode().is_durable()
                && !persisted.visited_by_root.is_empty()
            {
                match Self::open_read_through_source(&service, dbnum, &persisted) {
                    Ok((set, _)) => Some(set),
                    Err(error) => {
                        log::warn!(
                            "cata_dependency_skipped: dbnum {dbnum} 的设计文件打不开，本批 {} 根的目录依赖不入库：{error:#}",
                            roots.len()
                        );
                        None
                    }
                }
            } else {
                None
            };
            drop(dependency_probe);
            // 生成通过 ModelWriteBehind::publish 原子写内存并登记根。持久档到这里时只报告
            // memory=ready；后台再跨根合块写 RocksDB。非持久档仍在这里同步调用适配器。
            // 开关关闭时得到 None：模型照常持久化、不写新房间边；开关开启但常驻模型不可用
            let rooms: anyhow::Result<Option<TaskOrGroupRooms>> = if publication_policy
                .uses_process_store()
                && !crate::options::store_mode().is_durable()
            {
                match task_rooms.as_ref() {
                    Some(task) => Ok(Some(TaskOrGroupRooms::Task(Arc::clone(task)))),
                    None => crate::fast_model::room_edge_recompute::frozen_room_calculator()
                        .and_then(|rooms| {
                            if let Some(expected) = expected_room_generation {
                                let actual = rooms
                                    .as_ref()
                                    .map(|calculator| calculator.resident_generation());
                                anyhow::ensure!(
                                    actual == Some(expected),
                                    "room resident generation changed before model publication: expected {expected}, actual {actual:?}"
                                );
                            }
                            Ok(rooms.map(TaskOrGroupRooms::Group))
                        }),
                }
            } else {
                Ok(None)
            };
            let mut failures = generation_failures;
            let mut room_edges_written = 0usize;
            let mut rows_upserted = 0usize;
            let mut commits = 0usize;
            let mut max_transaction_bytes = 0usize;
            let mut publishable: Vec<(String, e3d_io::refno::RefNo)> = Vec::new();
            // 一次交来好几根时，目录依赖合起来只办一次（seed 取并集、闭包解一遍）。没有数据窗口的调用方
            let mut dependencies_persisted = false;
            if let Some(set) = dependency_source.as_ref()
                && roots.len() > 1
            {
                let mut visited_lists = Vec::with_capacity(roots.len());
                for root in roots {
                    if generation_failed_roots.contains(root) {
                        continue;
                    }
                    let refno = crate::fast_model::e3d_model_service::parse_refno(root)?;
                    if let Some(visited) = persisted.visited_by_root.get(&refno) {
                        visited_lists.push(visited.as_slice());
                    }
                }
                let project = aios_core::get_db_option().project_name.clone();
                let watch_policy = mgr.increment.watch_policy();
                let _probe = crate::bench_probe::span("gen.cata_dependency_batch");
                match crate::model_domain::cata_dependency::persist_for_design_subtrees(
                    &project,
                    dbnum,
                    set,
                    &visited_lists,
                    &watch_policy,
                    crate::data_interface::batch_worker::active_data_window(),
                )
                .await
                {
                    Ok(report) => {
                        if let Some(warning) = report.warning(dbnum) {
                            log::warn!("dbnum {dbnum} 本批 {} 根: {warning}", roots.len());
                        }
                        dependencies_persisted = true;
                    }
                    Err(error) => log::warn!(
                        "cata_dependency_degraded: dbnum {dbnum} 本批 {} 根的目录依赖合办失败，退回逐根（不拦发布）：{error:#}",
                        roots.len()
                    ),
                }
            }
            for root in roots {
                if generation_failed_roots.contains(root) {
                    continue;
                }
                let refno = crate::fast_model::e3d_model_service::parse_refno(root)?;
                if !dependencies_persisted
                    && let (Some(set), Some(visited)) = (
                        dependency_source.as_ref(),
                        persisted.visited_by_root.get(&refno),
                    )
                {
                    let project = aios_core::get_db_option().project_name.clone();
                    let watch_policy = mgr.increment.watch_policy();
                    let _probe = crate::bench_probe::span("gen.cata_dependency_per_root");
                    match crate::model_domain::cata_dependency::persist_for_design_subtree(
                        &project,
                        dbnum,
                        set,
                        visited,
                        &watch_policy,
                        crate::data_interface::batch_worker::active_data_window(),
                    )
                    .await
                    {
                        Ok(report) => {
                            if let Some(warning) = report.warning(dbnum) {
                                log::warn!("root {root}: {warning}");
                            }
                        }
                        Err(error) => log::warn!(
                            "cata_dependency_degraded: root {root} 的目录依赖入库失败（不拦发布）：{error:#}"
                        ),
                    }
                }
                if let Some((set, source)) = read_through_set.as_ref() {
                    if let Some(visited) = persisted.visited_by_root.get(&refno) {
                        if let Err(error) =
                            Self::write_through_root(set, source, refno, visited).await
                        {
                            crate::fast_model::model_memory_store::ModelMemoryStore::global()
                                .invalidate_receipt(
                                    crate::fast_model::model_memory_store::ProjectionScope::Current,
                                    refno,
                                );
                            failures.push(RootGenerationFailure {
                                root: root.clone(),
                                error: format!("durable mirror hand-off failed: {error:#}"),
                            });
                            continue;
                        }
                    } else {
                        crate::fast_model::model_memory_store::ModelMemoryStore::global()
                            .invalidate_receipt(
                                crate::fast_model::model_memory_store::ProjectionScope::Current,
                                refno,
                            );
                        failures.push(RootGenerationFailure {
                            root: root.clone(),
                            error: "generation report omitted the root's frozen source visit set"
                                .into(),
                        });
                        continue;
                    }
                    if let Err(error) = Self::spool_model_root(source, refno) {
                        crate::fast_model::model_memory_store::ModelMemoryStore::global()
                            .invalidate_receipt(
                                crate::fast_model::model_memory_store::ProjectionScope::Current,
                                refno,
                            );
                        failures.push(RootGenerationFailure {
                            root: root.clone(),
                            error: format!("durable model mirror hand-off failed: {error:#}"),
                        });
                        continue;
                    }
                }
                // ingest 的内存路由不走这里的同步逐根发布（就绪只看投影；外部持久层下行由写后台另行落库）；
                // read-through 的 kv-mem 是正式 process store，必须继续走逐根模型行 + 房间边 + 回执事务。
                if !publication_policy.uses_process_store() {
                    continue;
                }
                if !crate::options::data_face().is_read_through()
                    || !crate::options::store_mode().is_durable()
                {
                    publishable.push((root.clone(), refno));
                }
            }
            if !publishable.is_empty() {
                if let Some((round_dbnum, _)) =
                    crate::data_interface::batch_worker::active_data_window()
                {
                    anyhow::ensure!(
                        round_dbnum == dbnum,
                        "file round {round_dbnum} cannot publish model roots for dbnum {dbnum}"
                    );
                }
                let refnos = publishable
                    .iter()
                    .map(|(_, refno)| *refno)
                    .collect::<Vec<_>>();
                let started = std::time::Instant::now();
                diagnostic.stage(
                    "model.publish.begin",
                    format!("dbnum={dbnum} roots={refnos:?}"),
                );
                if crate::options::store_mode().is_durable() {
                    diagnostic.stage(
                        "model.publish.done",
                        format!(
                            "dbnum={dbnum} durable=pending elapsed_ms={}",
                            started.elapsed().as_millis()
                        ),
                    );
                    println!(
                        "[model-write-behind] dbnum={dbnum} roots={} memory=ready durable=pending",
                        refnos.len()
                    );
                } else {
                    let batched = match &rooms {
                        Ok(rooms) => {
                            crate::fast_model::model_db_adapter::persist_roots_batched(
                                crate::fast_model::model_db_adapter::PersistTarget::process(),
                                crate::fast_model::model_memory_store::ModelMemoryStore::global(),
                                dbnum,
                                &refnos,
                                rooms.as_ref().map(TaskOrGroupRooms::calculator),
                            )
                            .await?
                        }
                        Err(error) => {
                            // 房间失败 = 该根失败（ADR-073 D1）：计算器冻不出来，本批一根都不落库，
                            let text =
                                format!("room calculator unavailable for this task: {error:#}");
                            crate::fast_model::model_db_adapter::BatchedPersist {
                                failed: refnos.iter().map(|refno| (*refno, text.clone())).collect(),
                                ..Default::default()
                            }
                        }
                    };
                    diagnostic.stage(
                        "model.publish.done",
                        format!(
                            "dbnum={dbnum} failed={:?} elapsed_ms={}",
                            batched.failed,
                            started.elapsed().as_millis()
                        ),
                    );
                    if let Some(rows) = batched.rows.as_ref() {
                        room_edges_written = batched.room_edges;
                        rows_upserted = rows.upserted;
                        commits = rows.commits;
                        max_transaction_bytes = batched.max_transaction_bytes;
                        println!(
                            "[model-persist] dbnum={dbnum} roots={} groups={} rows={} removed={} receipts={} room_edges={} room_carried={} room_recomputed={} commits={} max_transaction_bytes={} failed_roots={} elapsed_ms={}",
                            refnos.len(),
                            batched.groups,
                            rows.upserted,
                            rows.removed,
                            rows.receipts,
                            batched.room_edges,
                            batched.room_carried,
                            batched.room_recomputed,
                            rows.commits,
                            batched.max_transaction_bytes,
                            batched.failed.len(),
                            started.elapsed().as_millis()
                        );
                    }
                    let mut failed_by_refno = std::collections::BTreeMap::new();
                    for (refno, error) in batched.failed {
                        failed_by_refno.insert(
                            crate::fast_model::model_memory_store::packed_refno(refno),
                            error,
                        );
                    }
                    for (root, refno) in &publishable {
                        if let Some(error) = failed_by_refno
                            .get(&crate::fast_model::model_memory_store::packed_refno(*refno))
                        {
                            failures.push(RootGenerationFailure {
                                root: root.clone(),
                                error: error.clone(),
                            });
                        }
                    }
                }
            }
            let mut report = report_from_failures(roots, failures);
            report.room_edges_written = room_edges_written;
            report.rows_upserted = rows_upserted;
            report.commits = commits;
            report.max_transaction_bytes = max_transaction_bytes;
            report.tubes_not_drawn = tubes_not_drawn;
            diagnostic.finish(format!(
                "dbnum={dbnum} completed={:?} failures={:?} rows={} commits={} room_edges={}",
                report.completed,
                report.failures,
                report.rows_upserted,
                report.commits,
                report.room_edges_written
            ));
            Ok(report)
        } else {
            diagnostic.finish(format!(
                "dbnum={dbnum} geometry_failed={} roots={roots:?}",
                persisted.failed
            ));
            Ok(TargetedGenerationReport {
                completed: Vec::new(),
                failures: roots
                    .iter()
                    .map(|root| RootGenerationFailure {
                        root: root.clone(),
                        error: format!(
                            "e3d-model reported {} failed geometry unit(s)",
                            persisted.failed
                        ),
                    })
                    .collect(),
                ..Default::default()
            })
        }
    }

    /// 读透写行要读的那份文件：与生成同一个 dbnum、同一版会话（`E3dPersistReport::source_sesno`）。
    /// 打开走 `e3d_collector::open_pinned_set`——基线读行用的就是它，两边渲出的行要逐字段相同，
    fn open_read_through_source(
        service: &E3dModelService,
        dbnum: u32,
        persisted: &crate::fast_model::e3d_mesh_store::E3dPersistReport,
    ) -> anyhow::Result<(
        std::sync::Arc<e3d_io::db_element::DbSet>,
        crate::e3d_direct::read_through::ReadThroughSource,
    )> {
        let sesno = persisted
            .source_sesno
            .context("generation report carries no source session; cannot write through")?;
        let (file, db_type) = service.source_pin(dbnum)?;
        let schema = crate::e3d_direct::direct_store::DirectSchema::shared()?;
        let set = crate::e3d_direct::e3d_collector::open_pinned_set(
            schema.as_ref(),
            &file,
            &db_type,
            sesno,
        )?;
        let source = crate::e3d_direct::read_through::ReadThroughSource { dbnum, file, sesno };
        Ok((set, source))
    }

    /// 一根的写透：`visited ∪ 祖先链` → durable mirror spool。文件属性读取本身不受
    async fn write_through_root(
        set: &std::sync::Arc<e3d_io::db_element::DbSet>,
        source: &crate::e3d_direct::read_through::ReadThroughSource,
        root: e3d_io::refno::RefNo,
        visited: &[e3d_io::refno::RefNo],
    ) -> anyhow::Result<()> {
        use crate::e3d_direct::read_through;
        let refnos = match read_through::subtree_with_ancestors(set, root, visited) {
            Ok(refnos) => refnos,
            Err(error) => {
                log::error!(
                    "read_through_degraded: root {root} 的祖先链上溯失败，本根未写透：{error:#}"
                );
                return Err(error);
            }
        };
        match read_through::spool_write_through(set, source, &refnos) {
            Ok(receipt) => {
                log::info!(
                    "读透写透：根 {root} 写入 {} 个元素的数据面行（名单 {}，祖先在内；{} 块语句，{} ms，dbnum {} 会话 {}）",
                    receipt.written,
                    receipt.requested,
                    receipt.statements,
                    receipt.elapsed_ms,
                    receipt.dbnum,
                    receipt.sesno
                );
                if !receipt.missing.is_empty() {
                    log::warn!(
                        "读透写透：根 {root} 有 {} 个元素不在会话 {} 的索引里，未写：{}",
                        receipt.missing.len(),
                        receipt.sesno,
                        receipt
                            .missing
                            .iter()
                            .take(8)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                if receipt.foreign > 0 {
                    log::warn!(
                        "读透写透：根 {root} 的名单里有 {} 个不属于 dbnum {} 的元素，按 ADR-058 S3 不写",
                        receipt.foreign,
                        receipt.dbnum
                    );
                }
                for warning in &receipt.warnings {
                    log::warn!("{warning}");
                }
            }
            Err(error) => {
                log::error!("read_through_degraded: root {root} 持久镜像任务落盘失败：{error:#}");
                return Err(error);
            }
        }
        Ok(())
    }

    /// Freeze the model rows produced for this root into the same durable spool
    /// as the element mirror.  The queued SQL is a full idempotent replacement;
    /// replay never reads the current source files or the current memory store.
    fn spool_model_root(
        source: &crate::e3d_direct::read_through::ReadThroughSource,
        root: e3d_io::refno::RefNo,
    ) -> anyhow::Result<()> {
        let option = aios_core::get_db_option();
        let transaction = crate::fast_model::model_db_adapter::render_spooled_root(
            crate::fast_model::model_memory_store::ModelMemoryStore::global(),
            root,
        )?;
        let spool = crate::store_ops::mirror_spool::MirrorSpool::for_process(
            &option.surreal_ns,
            &option.project_name,
            &option.mdb_name,
        )?;
        let snapshot_epoch =
            crate::e3d_direct::mdb_memory_store::get(&option.project_name, &option.mdb_name)
                .map(|snapshot| snapshot.epoch())
                .unwrap_or_else(|| u64::from(source.sesno));
        spool.persist(
            snapshot_epoch,
            vec![(source.dbnum, source.sesno)],
            format!("model:{root}"),
            vec![transaction],
        )?;
        Ok(())
    }

    /// F1/F3（T304）补偿路径专用：补偿只有 `changed_refnos`（不含操作类型），故按**当前
    pub async fn cleanup_deleted_by_pe_state(refnos: &[RefU64]) -> anyhow::Result<()> {
        if refnos.is_empty() {
            return Ok(());
        }
        let mut deleted: Vec<RefnoEnum> = Vec::new();
        for chunk in refnos.chunks(200) {
            let keys = chunk
                .iter()
                .map(|r| RefnoEnum::from(*r).to_pe_key())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT VALUE id FROM [{keys}] WHERE deleted = true;");
            let mut response = aios_core::SUL_DB.query(sql).await?.check()?;
            for value in response.take::<Vec<surrealdb::sql::Thing>>(0)? {
                deleted.push(crate::e3d_direct::primitives::pe_thing_to_refno(value)?);
            }
        }
        if deleted.is_empty() {
            return Ok(());
        }
        println!(
            "ModelRefreshPolicy/compensate: 清理 {} 个已删除元素的旧几何（含子树）",
            deleted.len()
        );
        crate::data_interface::helper::delete_inst_relate_subtree(&deleted, 300).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fail_root_hook_matches_trimmed_names_and_ignores_a_blank_list() {
        assert!(!root_named_in_fail_hook(None, "24384/24776"));
        assert!(!root_named_in_fail_hook(Some(""), "24384/24776"));
        assert!(!root_named_in_fail_hook(Some("24384/23257"), "24384/24776"));
        assert!(root_named_in_fail_hook(
            Some(" 24384/23257, 24384/24776 "),
            "24384/24776"
        ));
    }

    #[test]
    fn a_failed_root_does_not_erase_successful_peers_from_the_report() {
        let roots = vec!["24383/10".into(), "24383/20".into(), "24383/30".into()];
        let report = report_from_failures(
            &roots,
            vec![RootGenerationFailure {
                root: "24383/20".into(),
                error: "room membership failed".into(),
            }],
        );
        assert_eq!(report.completed, vec!["24383/10", "24383/30"]);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].root, "24383/20");
    }

    /// ADR-056 D8-A（spec 035 T121）：CATA 必需依赖门 `prepare_required_dependencies`
    /// 与它的停滞看门狗整个退场——模型面经 `E3dDbResolver` 从文件读 CATA，
    /// 任何一处把「CATA 行必须先落库」重新立成模型或水位的前置，这里就红。
    #[test]
    fn the_cata_dependency_gate_is_gone() {
        let source = include_str!("model_refresh.rs");
        let production = source
            .split_once("mod tests {")
            .expect("test module must follow production code").0;
        for needle in [
            "fn prepare_required_dependencies",
            "await_required_dependency",
            "DEPENDENCY_STALL_TIMEOUT",
            "GeometryFailurePolicy::Required",
            "active_staging_writes",
        ] {
            assert!(
                !production.contains(needle),
                "model_refresh.rs 生产代码不得再含 `{needle}`（ADR-056 D1 / D8-A）"
            );
        }
    }

    fn generate_roots_report_body(source: &str) -> &str {
        source
            .split_once("pub(crate) async fn generate_roots_report(")
            .expect("generate_roots_report")
            .1
            .split_once("fn open_read_through_source(")
            .expect("generate_roots_report end")
            .0
    }

    /// 读透形态下，一根的写透排在它的模型行发布之前（计划 §3.2 第 5 条）：plant-ui 拿到
    /// ensure 回执后去读 `inst_relate.in.owner`，那时 `pe` 行必须已经在。反过来写就会有一段
    #[test]
    fn write_through_precedes_root_publication() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        let write_through = body
            .find("Self::write_through_root(")
            .expect("generate_roots_report 必须在读透形态下调 write_through_root");
        let publish = body
            .find("model_db_adapter::persist_roots_batched(")
            .expect("generate_roots_report 必须调 persist_roots_batched");
        assert!(write_through < publish, "写透必须排在 persist_roots_batched 之前");
        assert!(
            body.contains("crate::options::data_face().is_read_through()"),
            "写透只在读透形态下发生，判据必须是 data_face()"
        );
    }

    /// 随回执带到写后台。不冻的话写后台落库时逐根回读网格重算，而且是串行的。带了计算器来的（dbnum 任务）原样用它。
    #[test]
    fn callers_without_a_task_calculator_still_bake_room_edges_on_the_durable_store() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        let generate = body
            .find(".generate_and_persist_roots(")
            .expect("generate_roots_report 调生成");
        let before = &body[..generate];
        let freeze = before
            .find("TaskRoomCalculator::freeze()")
            .expect("生成之前冻一台计算器");
        let arms = &before[before[..freeze]
            .rfind("let task_rooms = match task_rooms {")
            .expect("只在调用方没带计算器时才冻")..];
        assert!(
            arms.contains("Some(rooms) => Some(rooms),"),
            "任务带来的那台原样用（一任务一台）: {arms}"
        );
        assert!(
            arms.contains("None if crate::options::store_mode().is_durable() =>"),
            "只在持久档冻：非持久档由下面按组冻的那台管同步发布: {arms}"
        );
        assert!(
            body[generate..].contains("task_rooms.clone(),"),
            "冻好的那台交给生成"
        );
    }

    /// RocksDB 模式只把已在 kv-mem 可读的根交给后台 writer，不等待数据库事务；
    #[test]
    fn durable_model_rows_cross_only_the_atomic_write_behind_publish_seam() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        for needle in [
            "wait_for_task_root_acks",
            "wait_for_dbnum(",
            "render_file_model_publish_root",
            "initialization_source",
            "model_db_adapter::persist_root(",
        ] {
            assert!(!body.contains(needle), "generate_roots_report 不得再含 `{needle}`（ADR-071）");
        }
        assert_eq!(
            body.matches("model_db_adapter::persist_roots_batched(")
                .count(),
            1,
            "非持久 process store 仍只走一次跨根合块落库"
        );
        assert!(!body.contains("model_db_adapter::enqueue_roots_write_behind("));
        assert!(
            concat!(
                include_str!("../fast_model/e3d_model_service.rs"),
                "\n",
                include_str!("../fast_model/e3d_model_service/delta_publish.rs"),
            )
            .contains("model_write_behind::publish")
        );
        assert!(body.contains("memory=ready durable=pending"));
    }

    #[test]
    fn read_through_process_store_does_not_skip_model_and_room_publication() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        assert!(
            body.contains("model_read_route::publication_policy(memory_only)"),
            "read/write routing must be split before deciding whether to publish"
        );
        assert!(
            !body.contains("if memory_only {\n                    continue;\n                }"),
            "memory-routed read-through uses the volatile process store; it must not skip publication"
        );
        assert!(
            body.contains("model_db_adapter::persist_roots_batched("),
            "the volatile process store must reuse the same per-root model+room transaction"
        );
    }

    #[test]
    fn one_bad_generation_root_does_not_charge_every_sibling_in_the_dbnum() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        assert!(
            body.contains("let generation_failures = persisted") && body.contains(".failed_roots")
        );
        assert!(body.contains("generation_failed_roots.contains(root)"));
        assert!(
            body.contains("persisted.failed == 0 || failures_are_attributed"),
            "identified bad roots must leave successful siblings on the publication path"
        );
        assert!(
            body.contains("!generation_failures.is_empty() || !persisted.partial_roots.is_empty()"),
            "部分发布的根自己认领了那些失败，同样不该把兄弟判死"
        );
    }

    #[test]
    fn explicit_frozen_source_precedes_task_context_and_current_files() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let body = generate_roots_report_body(&source);
        let explicit = body
            .find("match explicit_source")
            .expect("source selection must start with the explicit task snapshot");
        let task_context = body
            .find("active_frozen_source()")
            .expect("normal data tasks still consume their task-local source");
        let current = body
            .find("E3dModelService::from_current()")
            .expect("ordinary on-demand calls retain the current-source fallback");
        assert!(explicit < task_context && task_context < current);
        assert!(
            body.contains("E3dModelService::from_frozen_source(source).await?"),
            "the explicit source must be passed to the generator unchanged"
        );
    }

    #[test]
    fn durable_spool_failure_blocks_root_publication() {
        let source = include_str!("model_refresh.rs").replace("\r\n", "\n");
        let production = source.split_once("mod tests {").expect("tests").0;
        let helper = production
            .split_once("async fn write_through_root(")
            .expect("write_through_root")
            .1
            .split_once("pub async fn cleanup_deleted_by_pe_state(")
            .expect("write_through_root end").0;
        assert!(helper.contains("anyhow::Result<()>"));
        assert!(helper.contains("return Err(error)"));
        assert!(helper.contains("read_through_degraded"), "失败要有名字");
        let body = generate_roots_report_body(&source);
        assert!(body.contains("invalidate_receipt("));
        assert!(body.contains("durable model mirror hand-off failed"));
        let opening = body
            .split_once("Self::open_read_through_source(")
            .expect("open_read_through_source call").1;
        assert!(
            opening
                .trim_start()
                .starts_with("&service, dbnum, &persisted) {"),
            "读透源打开失败要走 match 分支记日志，不许 `?`：{}",
            &opening[..opening.len().min(80)]
        );
    }

}
