//! 一个 dbnum 初始化的编排（ADR-077）：**解析 ∥ 生成 ∥ 两条写入 lane → 排空 → 核对 → 一笔收尾**。
//! ```text
//!              ┌─ 解析 spawn_blocking ──► 同步交接 ──► [属性 lane: mpsc(8) → 单写者] ─┐
//! initialize ──┤                                                                          ├─► drain ×2 → 核对 → task_end（一笔）
//!              └─ produce_slices ──► mpsc(1) ──► 渲染(Initial + 房间边) ──► [模型 lane: mpsc(2) → 单写者] ─┘
//!   两条 lane 的这一层做得对（ADR-077 D8）。解析那一半（`baseline_ingest::stream_frozen_into`）与生成那一半
//!   （`E3dModelService::produce_slices` + `project_slice_for_initialization` + `model::initial_persist::render_slice`）
//!   根回执**不落库**（ADR-079：`gen_root` 退役）——两 lane 排空成功后逐根成败进进程内账本
//! * **水位一个写者。** `applied_sesno` + `model_sesno` + 写入标记 `finished` 在收尾那**一笔**
//! * **lane 失败**（解析器 / 闭包出错、任一写者有失败事务）→ 两条 lane 排空 → `wipe_dbnum_for_reinit` → `Err`。
//!   属性行照落、`applied_sesno` 照盖、写入标记照收，`model_sesno` 不盖，回执里 `Partial` + 逐根 `Failed`

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use aios_core::options::DbOption;
use anyhow::Context;
use e3d_io::refno::RefNo;
use surrealdb::{Surreal, engine::any::Any};

use aios_e3d_record::frozen_source::FrozenSource;
use crate::model_domain::generation_root::GenerationRoot;
use crate::runtime_exec::ingest_progress;
use crate::runtime_exec::batch_types::{ModelUnitResult, UnitGenStatus, UnitKind};
use crate::store_ops::persist_writer::{
    Lane, LaneSender, MODEL_LANE_DEPTH, OnWriteError, QUEUE_CAPACITY, WriteJob, WriterOutcome,
};
use aios_increment::task_end::{RoomGenerationStamp, TaskDataOutcome, TaskEnd, TaskModelOutcome};
use crate::store_ops::task_registry::TaskRegistry;
use crate::sul_db_link::LinkHandle;
use crate::versioned_db::baseline_ingest::{self, StreamedBaseline};

/// 模型半边跑不跑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelHalf {
    /// DESI 库随初始化一起生成整库模型、直写 RocksDB（dbnum 任务那条路）。
    Generate,
    /// 只落属性面（SYS meta / CATA、规格工具那条路：模型留给启动核对按凭证缺口排 ModelOnly）。
    Skip,
}

/// 一次初始化要的全部输入。文件身份已由调用方在冻结点复核过。
pub struct InitializationRequest<'a> {
    pub project: &'a str,
    pub dbnum: u32,
    pub db_type: &'a str,
    pub file_path: &'a Path,
    pub file_name: &'a str,
    /// 叶子 extract 旁的母库（ADR-028）：叶子缺号时整库再摄入一遍补父层。
    pub extract_parent: Option<&'a Path>,
    /// 本轮复核过的文件最新会话 = 初始化冻结的目标 `T`。
    pub file_latest_sesno: i32,
    /// `T` 那一版的保存时刻（水位行的 `applied_sesno_time` / `model_sesno_time`）；拿不到就不写。
    pub target_time: Option<String>,
    pub model: ModelHalf,
    pub increment: &'a crate::runtime_exec::increment_host::IncrementHost,
}

/// 一次初始化交回任务的东西。
#[derive(Debug, Clone, Default)]
pub struct InitializationOutcome {
    pub(crate) planned_roots: Option<crate::runtime_exec::batch_types::FrozenModelRoots>,
    pub model_progress: aios_increment::model_completion::ModelProgress,
    /// 库里这一 dbnum 的 `pe` 行数（含 WORL），与 2026-09-14 之前 `BaselineOutcome::elements` 同口径。
    pub elements: usize,
    /// 合法空库（ADR-021 空基线凭据）。
    pub confirmed_empty: bool,
    /// 逐根回执（模型半边跑了才有）：`Generated` / `Failed`。
    pub units: Vec<ModelUnitResult>,
    /// 模型半边的结论；`None` = 没跑模型（Skip / 非 DESI / 阶段开关关着）。
    pub model: Option<TaskModelOutcome>,
    pub warnings: Vec<String>,
    /// 两条 lane 的账。
    pub attribute_writer: WriterOutcome,
    pub model_writer: WriterOutcome,
    /// 收尾那一笔盖上了 `model_sesno`。
    pub model_stamped: bool,
}

/// 模型半边的产物（内存里的，写者那半在 lane 的账上）。
#[derive(Default)]
struct ModelHalfReport {
    planned: crate::runtime_exec::batch_types::FrozenModelRoots,
    deferred: usize,
    /// 没跑，模型工作留到以后（Skip / 阶段关着）；`Some(理由)` 进 warnings。
    skipped: Option<String>,
    /// 非 DESI 库本来就没有模型：和 `skipped` 一样不写模型结论，但没有欠下的模型工作，不进 warnings。
    no_models: bool,
    units: Vec<ModelUnitResult>,
    /// 交给模型 lane 的事务数与记录数。
    transactions: usize,
    records: usize,
    room_edges: usize,
    /// 排空成功后进空间树的盒子与它们的来源。
    tree_boxes: Vec<aios_core::accel_tree::acceleration_tree::RStarBoundingBox>,
    refreshed: Vec<aios_core::RefnoEnum>,
    /// 本次生成照的目录版本（CATA dbnum → 会话，取最旧）：整库都成时随 `model_sesno` 盖成库级
    /// 目录落款（ADR-079）。
    catalogue_sessions: std::collections::BTreeMap<u32, u32>,
    /// 本次逐根算房间用的那台计算器的代号（ADR-073 D14）：初始化生成的是这个库的**每一个**根，
    /// 它们的边都照这一代算，整库都成时随 `model_sesno` 盖成 `model_room_generation`。
    /// `None` = 房间开关关着（`frozen_room_calculator` 回 `Ok(None)`），收尾把库上那一格清空。
    room_generation: Option<String>,
    /// 模型半边自己的错（服务打不开、枚举失败、`Required` 报错…）：不是 lane 失败，进 warnings。
    failure: Option<String>,
}

impl ModelHalfReport {
    fn failed(reason: String) -> Self {
        Self {
            failure: Some(reason),
            ..Self::default()
        }
    }

    fn skipped(reason: String) -> Self {
        Self {
            skipped: Some(reason),
            ..Self::default()
        }
    }

    fn no_models() -> Self {
        Self {
            no_models: true,
            ..Self::default()
        }
    }

    /// 收尾那一笔要写的模型结论：跑了才有；跑了而一根没成 / 半边报错 = `all_roots_ok: false`。
    fn progress(&self) -> aios_increment::model_completion::ModelProgress {
        use aios_increment::model_completion::{ModelScope, ModelWork};
        if self.no_models {
            return Default::default();
        }
        ModelWork {
            executed: self.skipped.is_none(),
            planned: self.planned.len(),
            deferred: self.deferred,
            generated: self
                .units
                .iter()
                .filter(|unit| unit.status == UnitGenStatus::Generated)
                .count(),
            failed: self.failure.is_some()
                || !self.planned.matches(&self.units)
                || self
                    .units
                    .iter()
                    .any(|unit| unit.status != UnitGenStatus::Generated),
            pending: None,
        }
        .evaluate(ModelScope::WholeLibrary, true, true)
    }

    fn outcome(&self) -> Option<TaskModelOutcome> {
        if self.skipped.is_some() || self.no_models {
            return None;
        }
        let dead_roots = self
            .units
            .iter()
            .filter(|unit| unit.status == UnitGenStatus::Failed)
            .count();
        let all_roots_ok = self.progress().complete();
        Some(TaskModelOutcome {
            whole_library: true,
            catalogue_observations: Default::default(),
            all_roots_ok,
            dead_roots,
            catalogue_sessions: all_roots_ok.then(|| self.catalogue_sessions.clone()),
            room_generation: match (all_roots_ok, &self.room_generation) {
                (false, _) => RoomGenerationStamp::Untouched,
                (true, Some(generation)) => RoomGenerationStamp::Aligned(generation.clone()),
                (true, None) => RoomGenerationStamp::Cleared,
            },
        })
    }

    /// 进任务回执 `warnings` 的句子：模型工作留到以后、半边自己的错。
    fn warnings(&self, dbnum: u32) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.deferred > 0 {
            warnings.push(format!(
                "dbnum={dbnum} 初始化因模型类型限制暂扣 {} 个根，模型水位未推进",
                self.deferred
            ));
        }
        if let Some(reason) = &self.skipped {
            warnings.push(format!("dbnum={dbnum} 初始化未生成模型：{reason}"));
        }
        if let Some(reason) = &self.failure {
            warnings.push(format!(
                "dbnum={dbnum} 初始化模型半边失败（属性面已落库，模型水位不盖）：{reason}"
            ));
        }
        warnings
    }

    /// 两 lane 排空成功之后，把逐根成败记进进程内账本（ADR-079：`gen_root` 回执 / 死信留痕的替身）。
    /// 排在收尾那一笔之前：账本是本进程的工作记录，收尾盖不盖章都要记。
    fn record_in_ledger(&self, dbnum: u32, source_end_sesno: i32) {
        use crate::model_domain::model_root_ledger as ledger;
        for unit in &self.units {
            match unit.status {
                UnitGenStatus::Generated => ledger::record_generated_str(
                    dbnum,
                    &unit.root_refno,
                    &unit.noun,
                    source_end_sesno,
                ),
                // ISSUE-029：连败判死的回执在这里不用——初始化收尾的盖章判据只看本任务成败，
                _ => {
                    ledger::record_failed_str(
                        dbnum,
                        &unit.root_refno,
                        &unit.noun,
                        source_end_sesno,
                        unit.message
                            .as_deref()
                            .unwrap_or("initialization root failed"),
                    );
                }
            }
        }
    }
}

/// 数据半边的产物：叶子那一份 + 父层补缺那一份（有的话）。
struct DataHalfReport {
    leaf: StreamedBaseline,
    /// 父层补缺摄入了母库（`Fresh`，已有行赢）；补过之后 `parsed_count` 不再能与 pe 行数对账。
    parent_filled: bool,
    /// 入库时已经送进属性 lane 的层级索引（[`send_tree_index`]）；状态行等收尾那一笔写。
    tree_index: Option<crate::store_ops::tree_idx::IngestIndex>,
}

/// 跑一次初始化。返回 `Err` = 库里已经清干净（或清不干净也已经报出来），下一轮从 0 重来。
pub(crate) async fn initialize(
    db: &Surreal<Any>,
    db_option: &DbOption,
    request: InitializationRequest<'_>,
) -> anyhow::Result<InitializationOutcome> {
    let dbnum = request.dbnum;
    let target_sesno = u32::try_from(request.file_latest_sesno).with_context(|| {
        format!(
            "dbnum={dbnum} 目标会话 {} 不合法",
            request.file_latest_sesno
        )
    })?;
    let started = Instant::now();
    let frozen = baseline_ingest::frozen_source_for(
        request.file_path,
        dbnum,
        request.db_type,
        Some(target_sesno),
    )?;
    // 写入标记 `writing{0, T}`（ADR-072 D1）：从这里起到收尾那一笔之间崩，下次启动整库重来。
    baseline_ingest::mark_initialization_writing_on(db, dbnum, frozen.target_sesno()).await?;

    // 从这里起有写者在跑：之后的任何失败都要先排空、再清库。库连接断了 lane 不排空、自己提前收工（ADR-104）。
    crate::runtime_exec::task_context::set_active_task_stage("ingest_and_generate");
    let link = LinkHandle::process();
    let publication = std::sync::Arc::new(crate::spatial::state::ModelPublication::begin().await);
    let attributes = Lane::spawn_on(
        db.clone(),
        "element batch",
        QUEUE_CAPACITY,
        OnWriteError::Continue,
        link.clone(),
    );
    let model_lane = Lane::spawn_on(
        db.clone(),
        "model slice",
        MODEL_LANE_DEPTH,
        OnWriteError::StopWriting,
        link.clone(),
    );

    // 入库进度（spec 041，目录依赖一段 spec 043）：各段的分子是两条 lane 各自写成的数，总数与失败由
    let progress = ingest_progress::Run::start(
        attributes.written_units(),
        attributes.written_dependency(),
        model_lane.written_units(),
    );
    let watch_policy = request.increment.watch_policy();
    let data = ingest_progress::scoped(
        progress.progress(),
        data_half(
            db_option,
            request.project,
            &frozen,
            request.file_path,
            request.extract_parent,
            attributes.sender(),
            &watch_policy,
        ),
    );
    let model = ingest_progress::scoped(
        progress.progress(),
        model_half(
            request.model,
            request.increment,
            dbnum,
            request.db_type,
            &frozen,
            model_lane.sender().with_lifetime(publication.clone()),
        ),
    );
    // 数据半边一错就掐掉模型半边（`try_join` 丢掉另一个 future → 生产端下一次 hand-off 自己停）；
    let halves =
        futures::future::try_join(data, async { Ok::<_, anyhow::Error>(model.await) }).await;

    crate::runtime_exec::task_context::set_active_task_stage("drain_lanes");
    let (attribute_writer, model_writer) =
        futures::future::join(attributes.drain(), model_lane.drain()).await;
    drop(progress);
    crate::memory_accounting::stage(dbnum, "writers_drained");
    // 解析任务是 spawn 出去的，攒下的属性解析失败在这里落库；排在裁决之前——解析失败恰恰是最需要留痕的那一次。
    if let Err(error) = crate::store_ops::parse_error::flush_on(db).await {
        log::warn!("{error:#}");
    }

    // ── 裁决：lane 失败 → 清库 → Err；库连接断了不清库（ADR-104）───────────────────────────
    let writers = [&attribute_writer, &model_writer];
    let writer_failures = [
        attribute_writer.failure("attribute lane"),
        model_writer.failure("model lane"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let (data, mut model) = match halves {
        Ok((data, model)) => (data, model),
        Err(error) => {
            // lane 停收时半边那头只看得到 send 失败，断开的来龙去脉在 lane 的账里，一并带上。
            let summary = std::iter::once(format!("{error:#}"))
                .chain(writer_failures)
                .collect::<Vec<_>>()
                .join("；");
            return wipe_and_bail(db, &link, &writers, dbnum, request.file_name, summary).await;
        }
    };
    if !writer_failures.is_empty() {
        let summary = writer_failures.join("；");
        return wipe_and_bail(db, &link, &writers, dbnum, request.file_name, summary).await;
    }
    data.leaf.acknowledge(started);
    // 模型 lane 排空成功 = 交出去的每一笔都在库里了：逐根成败进进程内账本（ADR-079）。
    model.record_in_ledger(dbnum, request.file_latest_sesno);

    // ── 核对（ADR-077 D11）：属性面照旧数两次 `pe`；模型面不数库，任务手里的清单就是证据 ────
    crate::runtime_exec::task_context::set_active_task_stage("verify");
    let (pe_count, root_count) = baseline_counts_on(db, dbnum).await?;
    let parsed_count = (!data.parent_filled).then_some(data.leaf.stats.elements);
    let confirmed_empty = aios_increment::discovery::baseline_parse_confirmed_empty(
        parsed_count,
        pe_count,
        root_count,
    );
    if !confirmed_empty {
        anyhow::ensure!(pe_count > 0, "dbnum={dbnum} 基线解析完成后仍没有 PE 数据");
        if let Some(parsed_count) = parsed_count {
            anyhow::ensure!(
                aios_increment::discovery::baseline_parse_matches(
                    pe_count,
                    root_count,
                    parsed_count
                ),
                "dbnum={dbnum} 基线不完整: PE={pe_count} WORL={root_count} 本次成功解析={parsed_count}; 不推进 applied_sesno"
            );
        }
    }

    // 入库时写下的索引只在它算过的元素与库里的 `pe` 行一样多时才算数；对不上（库里有这一次没流过的行）就不写
    let tree_index = data.tree_index.filter(|index| {
        let complete = index.elements == pe_count;
        if !complete {
            log::warn!(
                "[tree_idx] dbnum={dbnum} 入库时算索引用了 {} 个元素，库里有 {pe_count} 行 pe，不写状态行，留给后台对账",
                index.elements
            );
        }
        complete
    });

    let warnings = model.warnings(dbnum);

    // ── 空间树：盒子在内存里攒着，两 lane 都排空成功了才进树（ADR-077 D5 (b)）──────────────
    if !model.tree_boxes.is_empty() || !model.refreshed.is_empty() {
        let synced = crate::spatial::aabb_tree::converge_tree_after_persist(
            &model.refreshed,
            std::mem::take(&mut model.tree_boxes),
            &[],
        )
        .await;
        log::info!("dbnum={dbnum} 初始化后空间树收敛：{synced} 条进树");
    }

    // 模型生产者可能在已发送部分事务后退出，不能把缺少盒清单的结果当成已同步。
    if model.failure.is_none() || model_writer.transactions == 0 {
        publication.converged();
    }
    drop(publication);

    // ── 收尾一笔（ADR-077 D7）：applied + 写入标记 finished + model ──────────────────────
    crate::runtime_exec::task_context::set_active_task_stage("task_end");
    crate::memory_accounting::stage(dbnum, "spatial_synced");
    let model_outcome = model.outcome();
    let end = TaskEnd {
        dbnum,
        target_sesno: request.file_latest_sesno,
        target_time: request.target_time.clone(),
        data: Some(TaskDataOutcome {
            confirmed_empty,
            tree_index,
        }),
        model: model_outcome.clone(),
        // 初始化从 0 起算整库，连续性闸恒真（ADR-092 D2）。
        model_base_sesno: Some(0),
    };
    let receipt = crate::runtime_exec::task_end::commit_task_end_on(db, &end)
        .await
        .with_context(|| {
            format!("dbnum={dbnum} 初始化收尾一笔未落（写入标记仍是 writing，下次启动整库重来）")
        })?;

    println!(
        "dbnum={dbnum} 初始化完成 耗时={}ms pe={pe_count} worl={root_count} 属性 lane: tx={} bytes={} 冲突重试={} 超时={}；模型 lane: tx={} bytes={} 冲突重试={} 超时={} 根={} 失败根={} 记录={} 房间边={} model_sesno={}",
        started.elapsed().as_millis(),
        attribute_writer.transactions,
        attribute_writer.bytes,
        attribute_writer.conflict_retries,
        attribute_writer.timeouts,
        model_writer.transactions,
        model_writer.bytes,
        model_writer.conflict_retries,
        model_writer.timeouts,
        model.units.len(),
        model
            .units
            .iter()
            .filter(|unit| unit.status == UnitGenStatus::Failed)
            .count(),
        model.records,
        model.room_edges,
        receipt
            .model_sesno
            .map(|sesno| sesno.to_string())
            .unwrap_or_else(|| "未盖".to_owned()),
    );

    crate::bench_probe::dump(&format!("initialize dbnum={dbnum}"));

    if request.db_type.eq_ignore_ascii_case("DESI") {
        crate::room::recompute::trigger_immediate_debt_sweep();
    }

    let mut model_progress = model.progress();
    if model_progress.model_scope.is_some() {
        model_progress.model_watermark_advanced = Some(receipt.model_watermark_advanced);
    }
    Ok(InitializationOutcome {
        planned_roots: model_outcome.as_ref().map(|_| model.planned),
        model_progress,
        elements: pe_count,
        confirmed_empty,
        units: model.units,
        model: model_outcome,
        warnings,
        attribute_writer,
        model_writer,
        model_stamped: receipt.model_sesno.is_some_and(|s| s >= request.file_latest_sesno)
            && !receipt.model_watermark_discontinuous && !receipt.blocked_by_data,
    })
}

/// lane 失败的出口：清库、报错。清库自己失败也要 Err——两个原因并成一句。
/// 写入标记仍是 writing，库回来以后整库重来。清库途中才断开的这里接不住，要靠外层的
async fn wipe_and_bail<T>(
    db: &Surreal<Any>,
    link: &LinkHandle,
    writers: &[&WriterOutcome],
    dbnum: u32,
    file_name: &str,
    summary: String,
) -> anyhow::Result<T> {
    if let Some(lost) = baseline_ingest::link_lost_at_failure(writers, link) {
        return Err(baseline_ingest::stop_without_wipe(
            "初始化",
            file_name,
            dbnum,
            lost,
            &summary,
        ));
    }
    log::error!("initialization failed: file={file_name} dbnum={dbnum}: {summary}");
    println!("{file_name}: 初始化失败，清库后重来（dbnum={dbnum}）: {summary}");
    baseline_ingest::wipe_after_failure_on(db, dbnum).await?;
    anyhow::bail!("dbnum={dbnum} 初始化失败: {summary}")
}

/// 断开以后还等内层多久走到自己的出口。数据阶段断开时写入 lane 同一刻停下，内层随即走到不清库的出口，
const INNER_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// 整库初始化的外壳（ADR-104 决定 3）：整段与库连接竞速，常驻探活判断开后内层 [`INNER_EXIT_GRACE`] 内
/// 没自己停下就丢下、直接失败，不等哪一步挂到库回来。内层已起的写者自己会停；写入标记仍是 writing，
/// 内层没走到不清库的出口（[`baseline_ingest::stop_without_wipe`]）就被截断时，这里补记一次断库停下，
pub(crate) async fn bounded_by_link<T>(
    link: &LinkHandle,
    dbnum: u32,
    inner: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let task_row = crate::runtime_exec::task_context::active_task_id()
        .map(|task_id| (TaskRegistry::global(), task_id));
    bounded_by_link_on(task_row, link, dbnum, inner).await
}

/// [`bounded_by_link`] 的本体。`task_row`：本任务的任务行（登记表、任务号），任务之外（命令行、单测）是 `None`。
async fn bounded_by_link_on<T>(
    task_row: Option<(&TaskRegistry, String)>,
    link: &LinkHandle,
    dbnum: u32,
    inner: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let stops_before = baseline_ingest::link_lost_stops(dbnum);
    let what = format!("dbnum={dbnum} 整库初始化");
    let mut inner = std::pin::pin!(inner);
    let outcome = tokio::select! {
        biased;
        outcome = &mut inner => outcome,
        () = link.until_down() => match tokio::time::timeout(INNER_EXIT_GRACE, &mut inner).await {
            Ok(outcome) => outcome,
            Err(_) => {
                let what = match task_row.and_then(|(registry, id)| stop_point(registry, &id)) {
                    Some(stopped) => format!("{what}，{stopped}"),
                    None => what,
                };
                crate::sul_db_link::on_link(link, &what, inner).await
            }
        },
    };
    match outcome {
        Err(error)
            if crate::sul_db_link::is_link_lost(&error)
                && baseline_ingest::link_lost_stops(dbnum) == stops_before =>
        {
            baseline_ingest::note_link_lost_stop(dbnum);
            Err(error.context(format!(
                "dbnum={dbnum} 整库初始化停下：库连接断了，写入标记仍是 writing；\
                 库恢复后人工执行这个库或重启后端，整库重来"
            )))
        }
        outcome => outcome,
    }
}

/// 外壳丢下内层时内层停在哪：任务行上的步骤与进度，和面板看到的同一份。进度是采样器每秒抄进去的，
/// 走到这里 lane 已停了一个宽限，写成的数早已不动。行上什么都没有时 `None`。
fn stop_point(registry: &TaskRegistry, task_id: &str) -> Option<String> {
    let row = registry.get(task_id)?;
    let mut counts = Vec::new();
    if let Some(data) = row.data_progress {
        counts.push(format!("数据 {} 条", done_of(data.done, data.total)));
    }
    if let Some(dependency) = row.dependency_write_progress {
        counts.push(format!(
            "目录依赖 {} 笔",
            done_of(dependency.done, dependency.total)
        ));
    }
    if let Some(total) = row.total_units {
        let done = row.units_done.unwrap_or(0);
        counts.push(match row.units_failed.filter(|failed| *failed > 0) {
            Some(failed) => format!("模型 {done} / {total} 根、其中失败 {failed} 根"),
            None => format!("模型 {done} / {total} 根"),
        });
    }
    let counts = counts.join("，");
    let stage = row.current_stage.as_deref().map(stage_word);
    match (stage, counts.is_empty()) {
        (Some(stage), true) => Some(format!("停在「{stage}」")),
        (Some(stage), false) => Some(format!("停在「{stage}」（{counts}）")),
        (None, false) => Some(format!("停下时{counts}")),
        (None, true) => None,
    }
}

fn done_of(done: u64, total: Option<u64>) -> String {
    total.map_or_else(|| done.to_string(), |total| format!("{done} / {total}"))
}

/// 步骤名用面板（`qStageWord`）的说法：回执在面板「原因：」里原样显示。外壳只包着初始化，只列这一路的步骤。
fn stage_word(stage: &str) -> &str {
    match stage {
        "ingest_and_generate" => "解析保存与模型生成",
        "dependency_index" | "dependency_closure" => "目录依赖",
        "drain_lanes" => "等待写入完成",
        "verify" => "核对",
        "task_end" => "收尾提交",
        other => other,
    }
}

/// 属性半边：叶子文件流进属性 lane；叶子缺号时母库整库再流一遍（`Fresh`，已有行赢）。
async fn data_half(
    db_option: &DbOption,
    project: &str,
    frozen: &FrozenSource,
    file_path: &Path,
    extract_parent: Option<&Path>,
    sender: LaneSender,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<DataHalfReport> {
    let mut leaf = baseline_ingest::stream_frozen_into(
        db_option,
        project,
        frozen,
        &sender,
        watch_policy,
    )
    .await?;
    let dbnum = leaf.dbnum;
    let mut hierarchy = leaf.hierarchy.take();
    let parent = extract_parent
        .map(Path::to_path_buf)
        .or_else(|| crate::e3d_direct::extract_family::parent_path_of(file_path))
        .filter(|path| path.is_file() && path != file_path);
    let mut parent_filled = false;
    if let Some(parent) = parent {
        match crate::e3d_direct::extract_family::parent_gap_refno_count(file_path, &parent) {
            Ok(0) => {}
            Ok(gap) => {
                println!(
                    "dbnum={dbnum} 父层有 {gap} 个叶子缺号，补解析 {}",
                    parent.display()
                );
                // 母库整库再摄入进同一个 dbnum：`Fresh` 已有行赢，叶子 extract 里正在改的版本不会被
                // 母库的旧版本覆盖；目标会话取母库最新。
                let parent_frozen =
                    baseline_ingest::frozen_source_for(&parent, dbnum, &leaf.db_type, None)?;
                let parent_streamed =
                    baseline_ingest::stream_frozen_into(
                        db_option,
                        project,
                        &parent_frozen,
                        &sender,
                        watch_policy,
                    )
                        .await
                        .with_context(|| {
                            format!(
                                "dbnum={dbnum} 父层补解析失败 {}；不推进 applied_sesno",
                                parent.display()
                            )
                        })?;
                // 母库那一遍的元素接在叶子后面，去重时先到的算数（[`first_wins`]）。
                hierarchy = hierarchy
                    .zip(parent_streamed.hierarchy)
                    .map(|(mut elements, parent)| {
                        elements.extend(parent);
                        elements
                    });
                parent_filled = true;
            }
            Err(error) => anyhow::bail!(
                "dbnum={dbnum} 父层缺号探测失败 {}: {error:#}",
                parent.display()
            ),
        }
    }
    let tree_index = match hierarchy {
        Some(elements) => send_tree_index(dbnum, &first_wins(elements), &sender).await?,
        None => None,
    };
    drop(sender);
    Ok(DataHalfReport {
        leaf,
        parent_filled,
        tree_index,
    })
}

/// 同一个 refno 只留先流进来的那一个：叶子在前、母库在后，与 `Fresh`（`INSERT IGNORE`，已有行赢）落库的结果一致。
fn first_wins(
    elements: Vec<crate::store_ops::tree_idx::Element>,
) -> Vec<crate::store_ops::tree_idx::Element> {
    let mut seen = std::collections::HashSet::with_capacity(elements.len());
    elements
        .into_iter()
        .filter(|element| seen.insert(element.refno))
        .collect()
}

/// 入库时直接写层级索引（ADR-114 D3）：叶子与父层补缺都流完了，整库的属主关系都在手里，一次算出全部路径，
/// 没走到收尾的任何情形都没有状态行，半套索引不会被当成可用。库不能建索引时只出声，留给收尾之后的后台对账。
async fn send_tree_index(
    dbnum: u32,
    elements: &[crate::store_ops::tree_idx::Element],
    sender: &LaneSender,
) -> anyhow::Result<Option<crate::store_ops::tree_idx::IngestIndex>> {
    let render_started = Instant::now();
    let (statements, index) = match crate::store_ops::tree_idx::ingest_statements(dbnum, elements) {
        Ok(rendered) => rendered,
        Err(reason) => {
            println!("[tree_idx] dbnum={dbnum} 入库时不写索引：{reason}；收尾之后由后台对账处理");
            return Ok(None);
        }
    };
    let render_ms = render_started.elapsed().as_millis();
    crate::store_ops::tree_idx::wait_for_reconcile(dbnum).await;
    let enqueue_started = Instant::now();
    let transactions = statements.len();
    for (number, sql) in statements.into_iter().enumerate() {
        sender
            .send_async(WriteJob::new(
                sql,
                format!("tree_idx dbnum={dbnum} tx#{number}"),
            ))
            .await
            .map_err(|error| anyhow::anyhow!("dbnum={dbnum} 层级索引送进属性 lane 失败: {error}"))?;
    }
    let enqueue_ms = enqueue_started.elapsed().as_millis();
    println!(
        "[tree_idx] dbnum={dbnum} 入库时写索引：{} 个元素，{} 行，{} 个属主行缺失，{transactions} 笔，渲染 {render_ms} ms，入队 {enqueue_ms} ms",
        index.elements,
        index.rows,
        index.dangling,
    );
    Ok(Some(index))
}

/// 模型半边：从文件枚举交付单元根 → 并行生成 → 逐片渲成事务文本 → 模型 lane。
async fn model_half(
    mode: ModelHalf,
    increment: &crate::runtime_exec::increment_host::IncrementHost,
    dbnum: u32,
    db_type: &str,
    frozen: &FrozenSource,
    sender: LaneSender,
) -> ModelHalfReport {
    if mode == ModelHalf::Skip {
        return ModelHalfReport::skipped("调用方只要属性面（模型留给启动核对）".to_owned());
    }
    if !db_type.eq_ignore_ascii_case("DESI") {
        return ModelHalfReport::no_models();
    }
    if !crate::options::model_incremental() {
        return ModelHalfReport::skipped(
            "model_incremental=false，本窗模型工作不执行，模型阶段开启后由恢复任务按凭证缺口重排"
                .to_owned(),
        );
    }
    if let Err(error) = increment.require_model_generation() {
        return ModelHalfReport::failed(format!("模型生成门未开: {error}"));
    }
    let result = model_half_inner(dbnum, frozen, sender).await;
    crate::memory_accounting::stage(dbnum, "model_finished");
    match result {
        Ok(report) => report,
        Err(error) => ModelHalfReport::failed(format!("{error:#}")),
    }
}

/// 模型半边的生成输入（`initialization_roots` / `produce_slices` 用的 `DbSet` + 池级元素缓存 + 整库属主表）
/// 留在进程级 `GENERATION_INPUT_CACHE` 里，键是本次冻结源的摘要——之后没有人再按这个键来取，
/// 却要占到进程退出（7997 上元素缓存一项约 720 MB）。挂在 drop 上放：模型半边跑完时切片手里的 `Arc`
struct ReleaseGenerationInput(crate::model::source_inputs::GenerationInputKey);

impl Drop for ReleaseGenerationInput {
    fn drop(&mut self) {
        let dbnum = self.0.0;
        // 这里只清理可重算的布尔结果。其它任务正在使用的几何体仍由各自的 Arc 持有。
        crate::memory_accounting::stage(dbnum, "before_csg_release");
        e3d_model::csg::forget_memo();
        crate::memory_accounting::stage(dbnum, "before_input_release");
        let forgotten = crate::model::source_inputs::forget_frozen_input(&self.0);
        crate::memory_accounting::stage(dbnum, "input_released");
        log::info!("dbnum={dbnum} 初始化模型半边结束，释放生成输入缓存 {forgotten} 条");
    }
}

async fn model_half_inner(
    dbnum: u32,
    frozen: &FrozenSource,
    sender: LaneSender,
) -> anyhow::Result<ModelHalfReport> {
    use crate::model::service::E3dModelService;

    let service = E3dModelService::from_frozen_source(frozen).await?;
    // 根从文件枚举（ADR-077 D6）：模型面开工不等属性面。
    let _release = ReleaseGenerationInput(service.frozen_input_key(dbnum)?);
    let roots = service.initialization_roots(dbnum)?;
    crate::memory_accounting::stage(dbnum, "roots_ready");
    // 模型增量类型限定是消费门：名单外的根照常存在、只是本进程不生成它（不算失败、不留回执）。
    let (admitted, withheld): (Vec<GenerationRoot>, Vec<GenerationRoot>) = roots
        .into_iter()
        .partition(|root| crate::model_domain::model_type_scope::admits(&root.noun));
    let deferred = withheld.len();
    if deferred > 0 {
        println!(
            "dbnum={dbnum} 初始化：{} 个根按 model_incremental_types 暂扣不生成",
            deferred
        );
    }
    drop(withheld);
    let nouns = admitted
        .iter()
        .map(|root| {
            (
                crate::model_domain::generation_root::refno_to_e3d(root.root),
                root.noun.clone(),
            )
        })
        .collect::<HashMap<RefNo, String>>();
    let new_report = || ModelHalfReport {
        planned: crate::runtime_exec::batch_types::FrozenModelRoots::new(
            nouns.keys().map(|root| (dbnum, format!("{}/{}", root.word0, root.word1))),
        ),
        deferred,
        ..Default::default()
    };
    if admitted.is_empty() {
        let report = new_report();
        println!("dbnum={dbnum} 初始化：没有交付单元根可生成");
        return Ok(report);
    }
    // 入库进度（spec 041）：总数是放行的根；每笔事务带上它的根数，模型 lane 写成才算完成，失败的另记。
    let progress = ingest_progress::current().unwrap_or_default();
    progress.set_model_total(nouns.len() as u64);
    // 冻计算器之前先把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）：初始化的库多半就是刚出现 /
    crate::room::edge_recompute::refresh_room_reference_before_task(dbnum).await;
    // 房间计算器任务开工冻一次（ADR-073 D1）；冻不出来 = 本批一根都不落（房间失败 = 该根失败）。
    let rooms = match crate::room::edge_recompute::frozen_room_calculator() {
        Ok(rooms) => rooms,
        Err(error) => {
            let mut report = new_report();
            let reason = format!("room calculator unavailable for this task: {error:#}");
            for (root, noun) in &nouns {
                report.units.push(failed_unit(dbnum, *root, noun, &reason));
            }
            progress.model_failed(nouns.len() as u64);
            report.failure = Some(reason);
            return Ok(report);
        }
    };
    let root_strings = admitted
        .into_iter()
        .map(|root| root.root.to_pdms_str())
        .collect::<Vec<_>>();
    println!(
        "dbnum={dbnum} 初始化模型生成开始：交付单元根={}（并行生成 → 切片 → 模型 lane 直写）",
        root_strings.len()
    );
    let failure_policy =
        crate::store_ops::geom_error::GeometryFailurePolicy::BestEffortFallback;
    let cap = crate::model::initial_persist::default_transaction_cap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let produce = async {
        let outcome = service
            .produce_slices(
                dbnum,
                &root_strings,
                failure_policy,
                &tx,
                None,
                crate::model::service::RunAheadFor::DirectWrite,
            )
            .await;
        drop(tx);
        outcome
    };
    let consume = async {
        // 发送失败时立即释放接收端，避免生产者继续等待下一片的空位。
        let mut rx = rx;
        let mut report = new_report();
        let mut room_history = crate::model::initial_persist::InitialRoomEdges::default();
        loop {
            // 等生成交出下一片的时间：这一格大，说明慢在生成；小而下面几格大，说明慢在渲染或写库。
            let waiting = crate::bench_probe::span("init.model.recv_wait");
            let Some(batch) = rx.recv().await else {
                break;
            };
            drop(waiting);
            let project_probe = crate::bench_probe::span("init.model.project_slice");
            let projection = service.project_slice_for_initialization(batch, failure_policy)?;
            drop(project_probe);
            let commits = projection
                .commits
                .into_iter()
                .map(|(root, commit, _)| (root, commit))
                .collect::<Vec<_>>();
            // 初始化绕过投影直写，必须在发送前核对实际生成目标，不能把缺回执当成无依赖。
            for (root, commit) in &commits {
                let target = commit
                    .receipt
                    .as_ref()
                    .filter(|(id, _)| id == root)
                    .and_then(|(_, receipt)| receipt.model_target.as_ref())
                    .with_context(|| format!("初始化根 {root:?} 缺少对应的生成目标，保留模型缺口"))?;
                for (dbnum, session) in target.catalogue_sessions() {
                    report
                        .catalogue_sessions
                        .entry(dbnum)
                        .and_modify(|kept| *kept = (*kept).min(session))
                        .or_insert(session);
                }
            }
            let render_probe = crate::bench_probe::span("init.model.render_slice");
            let rendered = crate::model::initial_persist::render_slice_with_history(
                dbnum,
                &commits,
                rooms.as_ref(),
                cap,
                &mut room_history,
            );
            drop(render_probe);
            for transaction in rendered.transactions {
                let label = transaction.label();
                for root in &transaction.roots {
                    report.units.push(generated_unit(dbnum, *root, &nouns));
                }
                let roots = transaction.roots.len() as u64;
                report.transactions += 1;
                report.records += transaction.records;
                report.room_edges += transaction.room_edges;
                report.tree_boxes.extend(transaction.tree_boxes);
                report.refreshed.extend(transaction.refreshed);
                // 模型 lane 只有两格深：队列满了这里就等写者，这一格的累计用时是渲染被库拖住的时间。
                let _send_probe = crate::bench_probe::span("init.model.lane_send");
                sender
                    .send_async(WriteJob::new(transaction.sql, label).with_units(roots))
                    .await
                    .context("模型分片写入队列失败")?;
            }
            for (root, reason) in projection.failures.into_iter().chain(rendered.dead_letters) {
                log::error!("dbnum={dbnum} 初始化根 {root} 失败：{reason}");
                let noun = nouns.get(&root).cloned().unwrap_or_default();
                // 死信不再往库里写痕（`gen_root` 退役，ADR-079）：失败只进进程内账本
                // （收尾时随单元清单一起记），`model_sesno` 不盖就是它在库里的全部说法。
                report.units.push(failed_unit(dbnum, root, &noun, &reason));
                progress.model_failed(1);
            }
            // GitHub #74：有失败元素却按冷根口径发布了幸存件的根——提交在上面的事务里、单元已记 `generated`，
            // 这里只把「哪几件没算出来」写进 message 点名。不进失败账、水位照盖（与增量路的 `partial_roots` 同一口径：
            for (root, reason) in projection.partial {
                log::warn!("dbnum={dbnum} 初始化根 {root} 按冷根口径发布了幸存件：{reason}");
                note_published_survivors(&mut report.units, root, &reason);
            }
        }
        Ok::<_, anyhow::Error>(report)
    };
    let (produced, consumed) = futures::future::join(produce, consume).await;
    let mut report = consumed?;
    produced?;
    // 票据放行时新网格的单文件已经刷盘发布；收尾的 drain 只兜住没经票据的写。
    tokio::task::spawn_blocking(crate::model::mesh_store::drain_mesh_writes).await??;
    // 这一库的每个根都是这台计算器算的房间（ADR-073 D14）：整库都成时收尾那一笔把代号盖进
    // `model_room_generation`，冷重启后 `e3d.room.lookup` 靠它替没有 ACK 的根说话。
    report.room_generation = rooms
        .as_ref()
        .map(|calculator| calculator.resident_generation().to_owned());
    // 枚举到了、却既没成也没败的根（生产端提前停了）——如实记失败，别让它们静默消失。
    let seen = report
        .units
        .iter()
        .map(|unit| unit.root_refno.clone())
        .collect::<std::collections::HashSet<_>>();
    for (root, noun) in &nouns {
        let key = format!("{}/{}", root.word0, root.word1);
        if !seen.contains(&key) {
            report.units.push(failed_unit(
                dbnum,
                *root,
                noun,
                "root was neither generated nor reported",
            ));
            progress.model_failed(1);
        }
    }
    drop(sender);
    Ok(report)
}

fn generated_unit(dbnum: u32, root: RefNo, nouns: &HashMap<RefNo, String>) -> ModelUnitResult {
    ModelUnitResult {
        dbnum,
        root_refno: format!("{}/{}", root.word0, root.word1),
        noun: nouns.get(&root).cloned().unwrap_or_default(),
        status: UnitGenStatus::Generated,
        attempts: 0,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    }
}

fn failed_unit(dbnum: u32, root: RefNo, noun: &str, reason: &str) -> ModelUnitResult {
    ModelUnitResult {
        dbnum,
        root_refno: format!("{}/{}", root.word0, root.word1),
        noun: noun.to_owned(),
        status: UnitGenStatus::Failed,
        attempts: 1,
        message: Some(reason.to_owned()),
        old_owner: None,
        new_owner: None,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    }
}

/// GitHub #74：把「按冷根口径发布了幸存件」写进这一根已记 `generated` 的单元。没记成 `generated`（这一根
fn note_published_survivors(units: &mut [ModelUnitResult], root: RefNo, reason: &str) {
    let key = format!("{}/{}", root.word0, root.word1);
    if let Some(unit) = units
        .iter_mut()
        .rev()
        .find(|unit| unit.root_refno == key && matches!(unit.status, UnitGenStatus::Generated))
    {
        unit.message = Some(format!("published survivors; {reason}"));
    }
}

/// `db` 那个库里的 pe 行数与 WORL 根数（`pe_dbnum_noun` 整键索引，见 `common.surql` 注释）。
pub(crate) async fn baseline_counts_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<(usize, usize)> {
    #[derive(serde::Deserialize)]
    struct CountRow {
        count: usize,
    }
    async fn scalar_count(db: &Surreal<Any>, sql: String) -> anyhow::Result<usize> {
        let rows = db.query(sql).await?.check()?.take::<Vec<CountRow>>(0)?;
        Ok(rows.first().map(|row| row.count).unwrap_or_default())
    }
    let pe_count = scalar_count(
        db,
        format!("SELECT count() AS count FROM pe WHERE dbnum = {dbnum} GROUP ALL"),
    )
    .await?;
    let root_count = scalar_count(
        db,
        format!(
            "SELECT count() AS count FROM pe WHERE dbnum = {dbnum} AND noun = 'WORL' GROUP ALL"
        ),
    )
    .await?;
    Ok((pe_count, root_count))
}

/// 初始化直写前清模型面残留（T-D-6）：`Initial` 是 `INSERT IGNORE` 幂等写，旧
/// `inst_relate` / `tubi_relate` 指针行不清会让新行输掉冲突、几何永久指向旧 mesh。
/// 残留按本库 Ref0 区间删，与整库模型清理同一份渲染；清不干净不开工。
/// 只认 `pe` 的话，这样的库每次初始化都被这里拒掉，只能人工清库（2026-11-10 / 11 的 7997）。`pe` 没圈到的
/// Ref0 逐个按位解码核对：解出来是本库才进区间；解到别的库说明这些行的 `dbnum` 列与 id 对不上，按区间删会
/// **房间归属只清本库构件的**（2026-11-22）：`room_relate` 归构件所在的库管，随后的初始化重算的也只是本库的构件，
/// 所以清的是构件在本库的边；别的库的构件算在本库面板名下的边不在清的范围里（`fast_delete::room_member_scope_of`）。
/// 返回按 `dbnum` 列看见的残留行数（区间里没带 `dbnum` 列的旧行照删但不进计数），几遍累计。
pub(crate) async fn clear_model_face_before_initial_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<usize> {
    if dbnum == 0 {
        anyhow::bail!("dbnum must be greater than zero");
    }
    let mut cleared = 0usize;
    for pass in 1..=ENTRY_CLEAR_PASSES {
        let scope = crate::runtime_exec::fast_delete::model_face_scope_on(db, dbnum)
            .await
            .context("拒绝 Initial 直写（先人工核对这些行）")?;
        if scope.is_empty() {
            return Ok(cleared);
        }
        if !scope.vouched_by_decoding.is_empty() {
            println!(
                "dbnum={dbnum} 模型面残留落在 pe 圈不到的 Ref0 {:?} 上\
                 （按位解码确认属于本库），按这些 Ref0 清模型面",
                scope.vouched_by_decoding
            );
        }
        cleared += scope.residue_rows;
        crate::runtime_exec::fast_delete::wipe_model_face_residue_on(db, dbnum, scope.ref0s)
            .await?;
        #[cfg(test)]
        if let Ok(Some(landing)) =
            ROWS_LANDING_DURING_ENTRY_CLEAR.try_with(|landing| landing.borrow_mut().pop())
        {
            db.query(landing).await?.check()?;
        }
        // 区间之外、`dbnum` 列还点得到的残留 wipe 够不着——删完复查。
        let leftover =
            crate::runtime_exec::fast_delete::model_face_residue_rows_on(db, dbnum).await?;
        if leftover == 0 {
            return Ok(cleared);
        }
        if pass == ENTRY_CLEAR_PASSES {
            anyhow::bail!(
                "dbnum={dbnum} 模型面连清 {ENTRY_CLEAR_PASSES} 遍，复查仍有 {leftover} 行按 dbnum 列点得到的残留\
                 （清理期间一直有行落进这个库，或者这些行落在 Ref0 区间够不着的地方），拒绝 Initial 直写"
            );
        }
        println!(
            "dbnum={dbnum} 模型面清完复查又有 {leftover} 行（清理期间有按需生成的根落库），\
             再圈一遍、再清（第 {pass} / {ENTRY_CLEAR_PASSES} 遍）"
        );
    }
    unreachable!("the last pass returns or bails")
}

/// 初始化入口清模型面最多清几遍（[`clear_model_face_before_initial_on`]）。一遍够用是常态；多出来的两遍只为
/// 「清的时候写后台正好落进来一批」——写后台 250 ms 轮询一次、一批最多 512 根，连着三遍都撞上不是这种事。
pub(crate) const ENTRY_CLEAR_PASSES: usize = 3;

#[cfg(test)]
tokio::task_local! {
    /// 测试钩：每清完一遍、复查之前要在库上执行的语句——模拟清理期间写后台落进来的一批。从末尾取，取完为止。
    pub(crate) static ROWS_LANDING_DURING_ENTRY_CLEAR: std::cell::RefCell<Vec<String>>;
}

/// `clear_model_face_before_initial_on` 的生产入口（`SUL_DB`）。
pub(crate) async fn clear_model_face_before_initial(dbnum: u32) -> anyhow::Result<usize> {
    clear_model_face_before_initial_on(&aios_core::SUL_DB, dbnum).await
}

/// 测试夹具：两个互不相干的 `mem://` 库，同一个 `dbnum` 各有一份 `pe`（行号前缀都是 `ref0`）：
/// `a` 三行、一个 WORL；`b` 五行、两个 WORL。
#[cfg(test)]
pub(crate) async fn two_databases_sharing_a_dbnum(
    dbnum: u32,
    ref0: u32,
) -> (Surreal<Any>, Surreal<Any>) {
    async fn seeded(name: &str, dbnum: u32, ref0: u32, nouns: &[&str]) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("two_databases").use_db(name).await.unwrap();
        let sql = nouns
            .iter()
            .enumerate()
            .map(|(n, noun)| {
                format!(
                    "CREATE pe:{ref0}_{} SET dbnum = {dbnum}, noun = '{noun}';",
                    n + 1
                )
            })
            .collect::<String>();
        db.query(sql).await.unwrap().check().unwrap();
        db
    }
    (
        seeded("a", dbnum, ref0, &["WORL", "SITE", "ZONE"]).await,
        seeded("b", dbnum, ref0, &["WORL", "WORL", "SITE", "ZONE", "EQUI"]).await,
    )
}

#[cfg(test)]
mod tests {
    fn code_lines_mentioning<'a>(source: &'a str, needle: &str) -> Vec<&'a str> {
        source
            .lines()
            .filter(|line| {
                let code = line.trim_start();
                !code.starts_with("//") && code.contains(needle)
            })
            .collect()
    }

    fn production() -> &'static str {
        include_str!("dbnum_initialize.rs")
            .split_once("#[cfg(test)]")
            .expect("tests follow")
            .0
    }

    #[test]
    fn published_survivors_are_named_on_the_generated_unit_only() {
        use super::*;
        let partial = RefNo::new(23714, 997);
        let dead = RefNo::new(23714, 998);
        let nouns = HashMap::from([(partial, "STRU".to_owned()), (dead, "FRMW".to_owned())]);
        let mut units = vec![generated_unit(7330, partial, &nouns), failed_unit(7330, dead, "FRMW", "producer failed"),];
        note_published_survivors(&mut units, partial, "1 geometry element(s) failed: 23714/1013");
        note_published_survivors(&mut units, dead, "must not replace the failure");
        assert_eq!(units[0].status, UnitGenStatus::Generated);
        assert_eq!(units[0].message.as_deref(), Some("published survivors; 1 geometry element(s) failed: 23714/1013"));
        assert_eq!(units[1].message.as_deref(), Some("producer failed"));
    }

    /// ADR-077 D5：初始化编排不碰投影、不登记 write-behind；D6：不读 `pe` 枚举根。
    #[test]
    fn the_orchestration_touches_neither_the_projection_nor_the_pe_table_for_roots() {
        for forbidden in [
            "ModelMemoryStore",
            "ModelWriteBehind",
            "write_behind::",
            "load_baseline_nodes",
            "baseline_model_plan",
            "enqueue_model_watermark_write_behind",
            "finalize_baseline(",
        ] {
            assert!(
                code_lines_mentioning(production(), forbidden).is_empty(),
                "初始化编排不许出现 `{forbidden}`"
            );
        }
    }

    #[test]
    fn drains_precede_the_verdict_and_the_single_closing_transaction() {
        let body = production()
            .split_once("pub(crate) async fn initialize(")
            .expect("initialize")
            .1
            .split_once("async fn wipe_and_bail<")
            .expect("wipe helper follows").0;
        let drain = body
            .find("futures::future::join(attributes.drain(), model_lane.drain())")
            .expect("both lanes drain together");
        let wipe = body.find("wipe_and_bail(").expect("lane failure wipes");
        let counts = body
            .find("baseline_counts_on(db, dbnum)")
            .expect("verification counts");
        let converge = body
            .find("converge_tree_after_persist(")
            .expect("tree convergence after the drains");
        let tail = body
            .find("commit_task_end_on(")
            .expect("closing transaction");
        assert!(
            drain < wipe && wipe < counts && counts < converge && converge < tail,
            "顺序必须是 排空两 lane → 裁决清库 → 核对 → 空间树 → 收尾一笔"
        );
        assert_eq!(
            body.matches("commit_task_end_on(").count(),
            1,
            "收尾只有一笔"
        );
        assert!(
            body.contains("data: Some(TaskDataOutcome {\n            confirmed_empty,\n            tree_index,\n        }),"),
            "收尾那一笔同时盖 applied、收写入标记"
        );
        assert!(
            body.find("mark_initialization_writing_on(").unwrap()
                < body.find("Lane::spawn_on(").unwrap(),
            "写入标记落在任何写者起来之前（ADR-072 W1）"
        );
    }

    #[test]
    fn the_marker_the_lanes_the_ledger_and_the_tail_write_to_the_given_database() {
        let body = production()
            .split_once("pub(crate) async fn initialize(")
            .expect("initialize")
            .1
            .split_once("async fn wipe_and_bail<")
            .expect("wipe helper follows").0;
        for global in ["SUL_DB", "get_db_option", "Lane::spawn("] {
            assert!(
                code_lines_mentioning(body, global).is_empty(),
                "initialize 体内不许直接用 `{global}`"
            );
        }
        for on_db in [
            "mark_initialization_writing_on(db, ",
            "parse_error::flush_on(db)",
            "commit_task_end_on(db, &end)",
        ] {
            assert!(
                body.contains(on_db),
                "initialize 里缺 `{on_db}`：这一笔要落在给定的库"
            );
        }
    }

    /// 跑完即弃：模型半边一结束就把本 dbnum 的生成输入（`DbSet` + 元素缓存 + 属主表）从进程级缓存里放掉。
    /// 初始化用冻结源摘要当键，之后没人再取；不放就要占到进程退出，多库长驻按 dbnum 累加。
    #[test]
    fn the_model_half_forgets_its_generation_input_however_it_ends() {
        let body = production().split_once("async fn model_half_inner(").unwrap().1;
        let armed = body.find("let _release = ReleaseGenerationInput(service.frozen_input_key(dbnum)?);").unwrap();
        assert!(armed < body.find("service.initialization_roots(dbnum)?").unwrap());
        let release = production()
            .split_once("impl Drop for ReleaseGenerationInput")
            .expect("the guard releases on drop")
            .1
            .split_once("\n}")
            .expect("impl ends").0;
        assert!(
            release.contains("forget_frozen_input(&self.0)"),
            "守卫 drop 时放掉本 dbnum 的生成输入缓存"
        );
        assert!(
            code_lines_mentioning(
                production()
                    .split_once("async fn model_half_inner(")
                    .expect("inner").1,
                "forget_generation_input"
            )
            .is_empty(),
            "放缓存只在守卫一处，inner 里的切片还握着 Arc"
        );
    }

    /// 非 DESI 库本来就没有模型：不进回执告警（系统库、字典库每个都在批次汇总行记一条「告警=1」，
    #[test]
    fn a_library_without_models_is_not_a_warning() {
        use super::ModelHalfReport;
        let no_models = ModelHalfReport::no_models();
        assert!(no_models.warnings(7).is_empty());
        assert!(no_models.outcome().is_none());

        let deferred = ModelHalfReport::skipped("model_incremental=false".to_owned());
        assert_eq!(
            deferred.warnings(7),
            ["dbnum=7 初始化未生成模型：model_incremental=false"]
        );
        assert!(deferred.outcome().is_none());

        let failed = ModelHalfReport::failed("服务打不开".to_owned());
        assert_eq!(
            failed.warnings(7),
            ["dbnum=7 初始化模型半边失败（属性面已落库，模型水位不盖）：服务打不开"]
        );
        let body = production()
            .split_once("async fn model_half(")
            .expect("model_half")
            .1
            .split_once("async fn model_half_inner(")
            .expect("inner follows").0;
        assert!(
            body.contains("return ModelHalfReport::no_models();"),
            "非 DESI 那条出口给 no_models，不给 skipped"
        );
    }

    #[test]
    fn the_leaf_wins_when_the_parent_fills_the_same_refno() {
        use crate::store_ops::tree_idx::Element;
        let refno = |n: u32| aios_core::RefU64::from_two_nums(7997 | (1 << 13), n);
        let element = |n: u32, noun: &str| Element {
            refno: refno(n),
            owner: None,
            noun: noun.to_owned(),
            deleted: false,
        };
        let kept = super::first_wins(vec![
            element(1, "LEAF"),
            element(2, "LEAF"),
            element(1, "PARENT"),
            element(3, "PARENT"),
        ]);
        assert_eq!(
            kept.iter()
                .map(|element| (element.refno, element.noun.as_str()))
                .collect::<Vec<_>>(),
            vec![(refno(1), "LEAF"), (refno(2), "LEAF"), (refno(3), "PARENT")]
        );
    }

    #[test]
    fn the_halves_only_feed_the_lanes() {
        let source = production();
        for half in ["async fn data_half(", "async fn model_half_inner("] {
            // 函数体到第一行顶格 `}` 为止。按行走而不是找 `"\n}\n"`：编辑器把文件存成 CRLF
            let body = source
                .split_once(half)
                .expect(half)
                .1
                .lines()
                .take_while(|line| *line != "}")
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!body.is_empty(), "{half} 的函数体为空");
            for forbidden in [
                "Lane::spawn",
                "drain(",
                "wipe_after_failure_on(",
                "commit_task_end_on(",
            ] {
                assert!(
                    code_lines_mentioning(&body, forbidden).is_empty(),
                    "{half} 不许 `{forbidden}`"
                );
            }
        }
    }

    /// `baseline_counts_on` 数给它的那个库：两个库同一 dbnum 行数不同，各数各的。
    #[tokio::test]
    async fn baseline_counts_on_counts_the_database_it_is_given() {
        let (a, b) = super::two_databases_sharing_a_dbnum(7961, 24361).await;

        assert_eq!(super::baseline_counts_on(&a, 7961).await.unwrap(), (3, 1));
        assert_eq!(super::baseline_counts_on(&b, 7961).await.unwrap(), (5, 2));
        assert_eq!(
            super::baseline_counts_on(&a, 7962).await.unwrap(),
            (0, 0),
            "别的 dbnum 不算"
        );
    }

    /// 清库会整份作废进程级目录记忆，拿着 memo 单测那把锁跑；锁留在同步栈上，不跨 `.await`。
    #[test]
    fn a_lost_link_fails_without_wiping() {
        use super::{
            LinkHandle, WriterOutcome, baseline_counts_on, two_databases_sharing_a_dbnum,
            wipe_and_bail,
        };
        use crate::sul_db_link::{LinkLost, SETTLE, is_link_lost};
        let _memo = crate::model_domain::cata_dependency::memo_test_guard();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (a, b) = two_databases_sharing_a_dbnum(7959, 24359).await;
                let (link, manual) = LinkHandle::manual(SETTLE);
                let clean = WriterOutcome::default();
                let lost = WriterOutcome {
                    errors: 1,
                    link_lost: Some(LinkLost {
                        since: None,
                        misses: 3,
                        what: "element batch #2 没写完".to_string(),
                    }),
                    abandoned: 5,
                    ..WriterOutcome::default()
                };
                manual.up();
                let error = wipe_and_bail::<()>(&a, &link, &[&lost, &clean], 7959, "x", "s".into())
                    .await
                    .unwrap_err();
                assert!(is_link_lost(&error), "{error:#}");
                assert!(format!("{error:#}").contains("没清库"), "{error:#}");
                assert_eq!(
                    baseline_counts_on(&a, 7959).await.unwrap(),
                    (3, 1),
                    "lane 的账里记着断开：一行不清"
                );
                manual.down();
                let error = wipe_and_bail::<()>(&a, &link, &[&clean], 7959, "x", "s".into())
                    .await
                    .unwrap_err();
                assert!(is_link_lost(&error), "{error:#}");
                assert_eq!(
                    baseline_counts_on(&a, 7959).await.unwrap(),
                    (3, 1),
                    "探活此刻判断开：一行不清"
                );
                manual.up();
                let error = wipe_and_bail::<()>(&b, &link, &[&clean], 7959, "x", "s".into())
                    .await
                    .unwrap_err();
                assert!(!is_link_lost(&error), "{error:#}");
                assert_eq!(
                    baseline_counts_on(&b, 7959).await.unwrap(),
                    (0, 0),
                    "连着、账里也没记：照旧清库"
                );
            });
    }

    #[tokio::test(start_paused = true)]
    async fn the_initialization_shell_drops_the_inner_when_the_link_is_lost() {
        use super::{INNER_EXIT_GRACE, LinkHandle, bounded_by_link};
        use crate::sul_db_link::{LinkLost, SETTLE, is_link_lost};
        use crate::versioned_db::baseline_ingest::{link_lost_stops, stop_without_wipe};
        use std::time::Duration;
        const DBNUM: u32 = 7953;
        let (link, manual) = LinkHandle::manual(SETTLE);
        let before = link_lost_stops(DBNUM);
        manual.up();
        assert_eq!(
            bounded_by_link(&link, DBNUM, async { Ok(7) }).await.unwrap(),
            7
        );
        let error = bounded_by_link::<()>(&link, DBNUM, async { anyhow::bail!("核对不过") })
            .await
            .unwrap_err();
        assert!(!is_link_lost(&error), "{error:#}");
        assert_eq!(link_lost_stops(DBNUM), before, "连着时不记");
        let inner = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let lost = LinkLost {
                since: None,
                misses: 3,
                what: "element batch tx#56 没写完".to_string(),
            };
            Err(stop_without_wipe("初始化", "x", DBNUM, lost, "s"))
        };
        let flip = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            manual.down();
        };
        let (outcome, ()) = tokio::join!(bounded_by_link::<()>(&link, DBNUM, inner), flip);
        let error = outcome.unwrap_err();
        assert!(is_link_lost(&error), "{error:#}");
        assert_eq!(link_lost_stops(DBNUM), before + 1, "内层出口记过的不重记");
        let text = format!("{error:#}");
        assert!(
            text.contains("tx#56 没写完") && !text.contains("整库初始化停下"),
            "{text}"
        );
        let started = tokio::time::Instant::now();
        let error = bounded_by_link::<()>(&link, DBNUM, std::future::pending())
            .await
            .unwrap_err();
        let waited = started.elapsed();
        assert!(waited >= INNER_EXIT_GRACE && waited < INNER_EXIT_GRACE + Duration::from_secs(1), "{waited:?}");
        assert!(is_link_lost(&error), "{error:#}");
        assert_eq!(link_lost_stops(DBNUM), before + 2, "外壳截断的补记一次");
        let text = format!("{error:#}");
        assert!(
            text.contains("dbnum=7953 整库初始化停下")
                && text.contains("写入标记仍是 writing")
                && text.contains("人工执行这个库或重启后端"),
            "{text}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_dropped_inner_leaves_where_it_stopped_in_the_error() {
        use super::{LinkHandle, bounded_by_link_on, stop_point};
        use crate::store_ops::task_registry::TaskRegistry;
        use crate::sul_db_link::{SETTLE, is_link_lost};
        const DBNUM: u32 = 7954;
        let registry: &'static TaskRegistry = Box::leak(Box::new(TaskRegistry::default()));
        for task_id in ["db-1", "db-2", "db-3"] {
            registry.insert_queued_batch(task_id, "P", DBNUM, "DESI", 0, None, 2, None);
        }
        assert_eq!(stop_point(registry, "db-1"), None, "行上什么都没有");
        assert_eq!(stop_point(registry, "db-9"), None, "没有这一行");

        registry.set_stage("db-1", "ingest_and_generate");
        registry.set_data_progress("db-1", 0, Some(170_085));
        registry.set_unit_totals("db-1", 6_772);
        registry.set_units_done("db-1", 2_128);
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.down();
        let error = bounded_by_link_on::<()>(Some((registry, "db-1".to_string())), &link, DBNUM, std::future::pending())
        .await
        .unwrap_err();
        assert!(is_link_lost(&error), "{error:#}");
        let text = format!("{error:#}");
        assert!(
            text.contains(
                "dbnum=7954 整库初始化，停在「解析保存与模型生成」（数据 0 / 170085 条，\
                 模型 2128 / 6772 根）"
            ) && text.contains("dbnum=7954 整库初始化停下"),
            "{text}"
        );
        let error = bounded_by_link_on::<()>(None, &link, DBNUM, std::future::pending())
            .await
            .unwrap_err();
        assert!(!format!("{error:#}").contains("停在"), "{error:#}");

        registry.set_stage("db-1", "dependency_closure");
        registry.set_data_progress("db-1", 170_085, Some(170_085));
        registry.set_dependency_write_progress("db-1", 12, 69);
        registry.set_units_failed("db-1", 3);
        assert_eq!(
            stop_point(registry, "db-1").as_deref(),
            Some(
                "停在「目录依赖」（数据 170085 / 170085 条，目录依赖 12 / 69 笔，\
                 模型 2128 / 6772 根、其中失败 3 根）"
            )
        );
        registry.set_stage("db-2", "wipe_reinit");
        assert_eq!(
            stop_point(registry, "db-2").as_deref(),
            Some("停在「wipe_reinit」")
        );
        registry.set_data_progress("db-3", 40, None);
        assert_eq!(stop_point(registry, "db-3").as_deref(), Some("停下时数据 40 条"));
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    #[test]
    fn held_initialization_is_distinct_from_an_empty_library() {
        let held = ModelHalfReport {
            deferred: 2,
            ..Default::default()
        };
        let conclusion = held.outcome().unwrap();
        assert!(!conclusion.all_roots_ok);
        assert_eq!(conclusion.dead_roots, 0);
        assert!(conclusion.catalogue_sessions.is_none());
        assert_eq!(conclusion.room_generation, RoomGenerationStamp::Untouched);
        assert!(ModelHalfReport::default().outcome().unwrap().all_roots_ok);
    }
}
