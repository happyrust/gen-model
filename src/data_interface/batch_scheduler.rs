//! 数据批次调度器——队列真身（ADR-011 §2/§5/§6/§9）。
//!
//! 合并 / 冻结 / FIFO 的**判定**只有一份，在 [`batch_queue`]；本模块负责把那份
//! 纯逻辑接到进程状态上：队列行与 [`TaskRegistry`] 任务行一一对应、入队唤醒
//! 消费者、暂停只挡出队、库连接没落定时一条不出（派发门，Spec 043）。排行只有
//! [`BatchScheduler::enqueue`] 一个入口：人工执行、自动发现、启动与运行期的各种核对、worker
//! 自己的续跑都走它。要排的行由 [`DiscoveredBatch`] 上按意图的构造函数造，十七个字段怎么填
//! 只写在那里。
//!
//! 队列不持久（ADR-011 §4）：durable 语义在水位行上（`model_update_pending` 表已随 ADR-065、
//! ADR-071 退役），重启后由 `init_watcher` 重扫水位把队列重建出来。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::data_interface::batch_queue::{self, BatchIntent, BatchState, DataBatch, Enqueued};
use crate::data_interface::initialization_phase::{DataPhase, InitializationCoordinator};
use crate::data_interface::task_registry::{TaskRegistry, TaskState};
use crate::data_interface::write_state::{self, WriteState};
use crate::sul_db_link::{LinkHandle, LinkWait};

/// Serializes queue claiming with manifest/epoch activation. Lock order is
/// activation gate -> scheduler queue -> initialization coordinator.
static EPOCH_ACTIVATION_GATE: Mutex<()> = Mutex::new(());

pub(crate) fn epoch_activation_guard() -> MutexGuard<'static, ()> {
    EPOCH_ACTIVATION_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 一次发现（文件会话号超过水位）携带的全部入队信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredBatch {
    project: String,
    dbnum: u32,
    db_type: String,
    phase: DataPhase,
    epoch_id: u64,
    intent: BatchIntent,
    model_start_sesno: Option<i32>,
    path: PathBuf,
    /// 完整文件名（含扩展名，由 `discover_batch` 从 path 现取；仅作展示与
    /// 冻结重扫失败时的 fallback，执行一律以 `path` 为准）。
    file_name: String,
    /// 当前水位（入队时定左端用；执行时 worker 会重新读）。
    applied_sesno: i32,
    file_latest_sesno: i32,
    /// `merged_sesnos` 的基线：本次触发**登记观察之前**的上一次扫描观察值，
    /// 由发现方从裁决（`ScanVerdict::previous_file_latest_sesno`）里取、在
    /// `record_observation` 覆盖它之前冻结。执行侧不得再现读（见
    /// [`batch_queue::DataBatch::previous_observed_sesno`]）。
    previous_observed_sesno: i32,
    /// 第一条待应用保存（`applied_sesno + 1`）的 E3D 写入时刻（RFC3339）。
    /// 队列「保存窗口」列的左端（plant-ui ADR-0019）；读不到就是 `None`，那一格留空。
    first_pending_sesno_time: Option<String>,
    /// `file_latest_sesno` 那条保存的 E3D 写入时刻，窗口右端。
    file_latest_sesno_time: Option<String>,
    /// 人工「重新解析」（2026-09-10 重新计算契约 C2）：随 `Reinitialize` 意图一路带到冻结点，
    /// 见 [`batch_queue::DataBatch::reinit_requested`]。自动发现与回退检测恒 `false`。
    reinit_requested: bool,
    /// **明确要重算的根**（ADR-071 S4，2026-09-10）：目录级联反查命中、落款仍在旧目录上的根。
    /// 空 = 由规划器按凭证定（绝大多数入队）。它随队列行走（并入已排队行时取并集）、随冻结进
    /// [`FrozenBatch::regen_roots`]，任务体把它并进本任务的工作单——此前这份名单是写成
    /// `model_update_pending` 行等 drain 领的，那张队列表随 ADR-071 退役。
    regen_roots: Vec<RegenRoot>,
    /// **这条任务成了就盖的库级目录落款**（ADR-079）：`CATA dbnum → 会话`。目录级联排的任务带着它
    /// ——反查命中的根全部重算成了，「这个库的整份模型与该目录到这一版一致」就成立，收尾那一笔
    /// 随 `model_sesno` 合并写进 `dbnum_watermark.model_catalogue_sessions`；下一次目录版本核对
    /// 才不会把同一批根再排一遍。空 = 本任务没资格说这句话（绝大多数入队）。并入已排队行时取并集，
    /// 同一目录库取**较新**的会话。
    catalogue_stamps: BTreeMap<u32, u32>,
}

/// 一个明确要重算的生成根（`a/b` 拼法 + noun）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RegenRoot {
    pub refno: String,
    pub noun: String,
}

/// 队列行说的是哪个库的哪个文件。每种意图都要调用方给这五样。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchFile {
    pub project: String,
    pub dbnum: u32,
    pub db_type: String,
    pub path: PathBuf,
    /// 见 [`DiscoveredBatch::file_name`]。
    pub file_name: String,
}

/// 队列行上的三个会话号与两端保存的写入时刻，含义见 [`DiscoveredBatch`] 的同名字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchWindow {
    pub applied_sesno: i32,
    pub file_latest_sesno: i32,
    pub previous_observed_sesno: i32,
    pub first_pending_sesno_time: Option<String>,
    pub file_latest_sesno_time: Option<String>,
}

impl BatchWindow {
    /// 不是一次观察：三个会话号钉在同一个会话上，只有右端带时刻。
    ///
    /// 只补模型的行大多这样排：数据面已经到了 `sesno`，没有待应用的保存，也没有新并入的会话。
    pub(crate) fn pinned(sesno: i32, sesno_time: Option<String>) -> Self {
        Self {
            applied_sesno: sesno,
            file_latest_sesno: sesno,
            previous_observed_sesno: sesno,
            first_pending_sesno_time: None,
            file_latest_sesno_time: sesno_time,
        }
    }
}

/// 重建是谁要的。只有人工「重新解析」会把标记带到冻结点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReinitTrigger {
    /// 检出来的：文件回退、冻结源被替换。
    Detected,
    /// 人工「重新解析」。
    RequestedByUser,
}

/// 按意图造队列行。调用方只给这种意图要的那几样；意图、模型起点、阶段、章（epoch）、人工标记、
/// 名单与落款怎么填，只写在这里。
impl DiscoveredBatch {
    /// 十七个字段只在这里填一次。章是 0：发现方排行时还没有 epoch，装清单时再盖。
    fn row(
        file: BatchFile,
        window: BatchWindow,
        intent: BatchIntent,
        model_start_sesno: Option<i32>,
        phase: DataPhase,
    ) -> Self {
        Self {
            project: file.project,
            dbnum: file.dbnum,
            db_type: file.db_type,
            phase,
            epoch_id: 0,
            intent,
            model_start_sesno,
            path: file.path,
            file_name: file.file_name,
            applied_sesno: window.applied_sesno,
            file_latest_sesno: window.file_latest_sesno,
            previous_observed_sesno: window.previous_observed_sesno,
            first_pending_sesno_time: window.first_pending_sesno_time,
            file_latest_sesno_time: window.file_latest_sesno_time,
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: BTreeMap::new(),
        }
    }

    /// 开窗：把 `applied_sesno + 1 ..= file_latest_sesno` 应用进库。阶段按库类型定。
    pub(crate) fn apply_window(file: BatchFile, window: BatchWindow) -> Self {
        let phase = DataPhase::of_db_type(&file.db_type);
        Self::row(file, window, BatchIntent::ApplyWindow, None, phase)
    }

    /// 重建：把整个文件当作待应用窗口重新解析，模型从 0 起。清库归 worker 的冻结点。
    ///
    /// 重建的左端按 0 排，`window.applied_sesno` 由调用方给 0。
    pub(crate) fn reinitialize(
        file: BatchFile,
        window: BatchWindow,
        trigger: ReinitTrigger,
    ) -> Self {
        let phase = DataPhase::of_db_type(&file.db_type);
        Self {
            reinit_requested: trigger == ReinitTrigger::RequestedByUser,
            ..Self::row(file, window, BatchIntent::Reinitialize, Some(0), phase)
        }
    }

    /// 写到一半的任务（`writing` 标记）恢复成整库重建（ADR-073 D3）。
    ///
    /// 填法和 [`Self::reinitialize`] 不同：这里没有观察过文件。水位照登记行的应用水位，右端取标记
    /// 的目标与水位里较大的一个，并入基线就是水位，两端不带时刻，也不带模型起点。意图由
    /// [`write_state::recovery_batch_intent`] 定。
    pub(crate) fn recover_interrupted_write(
        file: BatchFile,
        applied_sesno: i32,
        marker: &WriteState,
    ) -> Self {
        let phase = DataPhase::of_db_type(&file.db_type);
        Self::row(
            file,
            BatchWindow {
                applied_sesno,
                file_latest_sesno: marker.end_sesno.max(applied_sesno),
                previous_observed_sesno: applied_sesno,
                first_pending_sesno_time: None,
                file_latest_sesno_time: None,
            },
            write_state::recovery_batch_intent(marker.intent),
            None,
            phase,
        )
    }

    /// 续跑：截断窗口的余量（ADR-017 拆窗）。
    ///
    /// 身份、意图、模型起点、章与阶段、名单与落款全部沿用冻结批次，左端取刚提交的水位。余量
    /// 不是一次新的观察：并入基线沿用本批冻结的那份，两端不带时刻。
    pub(crate) fn remainder_of(
        job: &FrozenBatch,
        committed_end_sesno: i32,
        file_latest_sesno: i32,
    ) -> Self {
        Self {
            epoch_id: job.epoch_id,
            // 余量是同一条重建的续跑：人说过要清库的话跟着走（清库本身在首段已经做完，
            // 续跑的冻结点若仍判无异常也不会再清——applied 已非 0，走的是增量分支）。
            reinit_requested: job.reinit_requested,
            regen_roots: job.regen_roots.clone(),
            catalogue_stamps: job.catalogue_stamps.clone(),
            ..Self::row(
                BatchFile {
                    project: job.project.clone(),
                    dbnum: job.dbnum,
                    db_type: job.db_type.clone(),
                    path: job.path.clone(),
                    file_name: job.file_name.clone(),
                },
                BatchWindow {
                    applied_sesno: committed_end_sesno,
                    file_latest_sesno,
                    previous_observed_sesno: job.previous_observed_sesno,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                },
                job.intent,
                job.model_start_sesno,
                job.phase,
            )
        }
    }

    /// 追平：只补模型，从模型水位 `model_start_sesno` 追到窗口右端。
    pub(crate) fn model_catch_up(
        file: BatchFile,
        model_start_sesno: i32,
        window: BatchWindow,
    ) -> Self {
        Self::row(
            file,
            window,
            BatchIntent::ModelOnly,
            Some(model_start_sesno),
            DataPhase::Design,
        )
    }

    /// 整库重排：只补模型，起点 0，`DbSet@T` 上的每一个根都重算（ADR-079）。
    ///
    /// 三个会话号钉在 `at_sesno` 上（[`BatchWindow::pinned`]）。钉在哪个会话由调用方定：运行期的
    /// 生成器核对给应用水位，人工整库重建给文件最新会话。冻结以后用
    /// [`FrozenBatch::is_whole_library_rebuild`] 认回来。
    pub(crate) fn whole_library_rebuild(
        file: BatchFile,
        at_sesno: i32,
        at_sesno_time: Option<String>,
    ) -> Self {
        Self::row(
            file,
            BatchWindow::pinned(at_sesno, at_sesno_time),
            BatchIntent::ModelOnly,
            Some(0),
            DataPhase::Design,
        )
    }

    /// 只带名单：只补模型，起点等于右端。规划器不开窗，进工作单的只有名单与账本里还欠着的根。
    ///
    /// `catalogue_stamps` 是这条任务成了就盖的库级目录落款（ADR-079），没有就给空表。区间上这条行
    /// 什么都不用做；名单或落款非空时 [`BatchScheduler::enqueue`] 照样给它排一条行。
    pub(crate) fn roots_only(
        file: BatchFile,
        at_sesno: i32,
        at_sesno_time: Option<String>,
        regen_roots: Vec<RegenRoot>,
        catalogue_stamps: BTreeMap<u32, u32>,
    ) -> Self {
        Self {
            regen_roots,
            catalogue_stamps,
            ..Self::row(
                file,
                BatchWindow::pinned(at_sesno, at_sesno_time),
                BatchIntent::ModelOnly,
                Some(at_sesno),
                DataPhase::Design,
            )
        }
    }

    /// 点名排在 `phase` 这个阶段，不按库类型定。
    pub(crate) fn in_phase(mut self, phase: DataPhase) -> Self {
        self.phase = phase;
        self
    }

    /// 接在正在跑的 `job` 后面，和它同一轮：章（epoch）与阶段跟它走。
    pub(crate) fn behind(mut self, job: &FrozenBatch) -> Self {
        self.epoch_id = job.epoch_id;
        self.phase = job.phase;
        self
    }

    /// 盖上章（epoch）。构造时章是 0，发现方装完清单、临入队前调。
    pub(crate) fn in_epoch(mut self, epoch_id: u64) -> Self {
        self.epoch_id = epoch_id;
        self
    }
}

/// 只读访问。排好的行在模块外只能读：要改章走 [`DiscoveredBatch::in_epoch`]，其余在构造时定死。
impl DiscoveredBatch {
    pub(crate) fn project(&self) -> &str {
        &self.project
    }

    pub(crate) fn dbnum(&self) -> u32 {
        self.dbnum
    }

    pub(crate) fn db_type(&self) -> &str {
        &self.db_type
    }

    pub(crate) fn phase(&self) -> DataPhase {
        self.phase
    }

    pub(crate) fn epoch_id(&self) -> u64 {
        self.epoch_id
    }

    pub(crate) fn intent(&self) -> BatchIntent {
        self.intent
    }

    pub(crate) fn model_start_sesno(&self) -> Option<i32> {
        self.model_start_sesno
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn file_name(&self) -> &str {
        &self.file_name
    }

    pub(crate) fn applied_sesno(&self) -> i32 {
        self.applied_sesno
    }

    pub(crate) fn file_latest_sesno(&self) -> i32 {
        self.file_latest_sesno
    }

    pub(crate) fn previous_observed_sesno(&self) -> i32 {
        self.previous_observed_sesno
    }

    pub(crate) fn reinit_requested(&self) -> bool {
        self.reinit_requested
    }

    pub(crate) fn regen_roots(&self) -> &[RegenRoot] {
        &self.regen_roots
    }

    pub(crate) fn catalogue_stamps(&self) -> &BTreeMap<u32, u32> {
        &self.catalogue_stamps
    }
}

/// 库级目录落款并入：同一目录库取较新的会话（两次核对先后排的都要盖到，盖到更新的那一版
/// 自然覆盖旧的那句话）。
pub(crate) fn merge_catalogue_stamps(into: &mut BTreeMap<u32, u32>, from: &BTreeMap<u32, u32>) {
    for (&dbnum, &session) in from {
        into.entry(dbnum)
            .and_modify(|kept| *kept = (*kept).max(session))
            .or_insert(session);
    }
}

/// 端点对得上才把时刻贴上去。
///
/// 队列行的端点未必等于这次发现的端点：排在运行批次之后的那条左端是
/// `running_end + 1`，右端也可能已经被别的触发推得更高。时刻只有在端点对得上时
/// 才是**那条保存**的时刻，对不上就空着——ADR-0019 的降级规则是缺席不摆假数据，
/// 一个贴错行的时刻比没有时刻更糟。
fn time_for(row_sesno: i32, observed_sesno: i32, observed_time: &Option<String>) -> Option<String> {
    if row_sesno == observed_sesno {
        observed_time.clone()
    } else {
        None
    }
}

/// 队列行的执行侧信息：`batch_queue::DataBatch` 只有纯粹的区间语义，
/// 执行还需要知道文件在哪、报进度记在哪个任务行上。
#[derive(Debug, Clone)]
struct RowMeta {
    task_id: String,
    project: String,
    path: PathBuf,
    file_name: String,
    /// The first execution of a file round captures this token. Window-budget
    /// remainders carry it forward so a later SAVEWORK cannot widen the round.
    frozen_source_token: Option<String>,
    /// 见 [`DiscoveredBatch::regen_roots`]；并入时取并集、去重。
    regen_roots: Vec<RegenRoot>,
    /// 见 [`DiscoveredBatch::catalogue_stamps`]；并入时同库取较新会话。
    catalogue_stamps: BTreeMap<u32, u32>,
    /// 见 [`NodeOrigin`]。并入时保留，截断窗口的余量行从运行行继承。
    node_origin: Option<NodeOrigin>,
    /// 重扫发现的行（入队时 `hold`），还没有真实触发并进来过。只给面板的来源一格用（[`RowNotes`]）：
    /// `held` 在空闲消化时会被放掉，放掉之后它仍然是巡检排出来的。
    rescan: bool,
}

/// 人确认后从节点带出的入库批次（Spec 041）：哪个节点、什么时候要的，以及这次一并带出的前置库批次。
///
/// 带着它的排队行在队列暂停时照样出队，阶段早于它的行一起放行（[`PauseExemptions`]）；任务详情里写成
/// `origin`（FR-032）。队列行结构不动，标记只活在调度器的行元数据里：队列不持久，重启后重扫排出的行没有它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeOrigin {
    pub refno: String,
    pub requested_at: String,
    /// 这次一并带出的前置库（元数据、元件库）批次：库号与任务号。
    pub prerequisites: Vec<(u32, String)>,
}

impl NodeOrigin {
    fn detail(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "node_generate",
            "refno": self.refno,
            "requested_at": self.requested_at,
        })
    }
}

/// 数据批次任务行的详情。每次重写都整份覆盖，所以节点来源要跟着一起写。
fn batch_detail(
    intent: &str,
    model_start_sesno: Option<i32>,
    frozen_target_sesno: i32,
    reinit_trigger: Option<&str>,
    origin: Option<&NodeOrigin>,
) -> serde_json::Value {
    let mut detail = serde_json::json!({
        "intent": intent,
        "model_start_sesno": model_start_sesno,
        "frozen_target_sesno": frozen_target_sesno,
        "stages": ["data", "generation", "publication", "spatial", "rooms"],
    });
    // 重建行多一格「谁排的」（契约 C4）：面板据它把「人点的重新解析」与
    // 「回退检出的重建」分开写，两件事措辞不同。
    if let Some(trigger) = reinit_trigger {
        detail["reinit_trigger"] = serde_json::Value::String(trigger.to_owned());
    }
    if let Some(origin) = origin {
        detail["origin"] = origin.detail();
    }
    detail
}

/// 队列暂停时可以出队的行（Spec 041）：带节点来源标记的排队行，以及阶段早于某条带标记排队行的行
/// （它的前置库要先跑完，设计库行才过得了阶段闸）；另有 Meta 库的首载（ADR-107，
/// [`batch_queue::is_essential_first_load`]）、人工点名的 Meta 重新解析（ADR-108，
/// [`batch_queue::is_manual_meta_reinit`]）与带「启动必做」标记的 Meta 行（ADR-110，
/// [`batch_queue::DataBatch::startup_essential`]），暂停与否都照跑。
#[derive(Debug, Default)]
struct PauseExemptions {
    tagged: BTreeSet<u32>,
    latest_tagged_phase: Option<DataPhase>,
    meta_released: bool,
}

impl PauseExemptions {
    fn of(state: &QueueState) -> Self {
        let tagged: BTreeSet<u32> = state
            .meta
            .iter()
            .filter(|((_, running), meta)| !*running && meta.node_origin.is_some())
            .map(|((dbnum, _), _)| *dbnum)
            .collect();
        let latest_tagged_phase = state
            .queue
            .iter()
            .filter(|b| b.state == BatchState::Queued && tagged.contains(&b.dbnum))
            .map(|b| b.phase)
            .max();
        let meta_released = state.queue.iter().any(|b| {
            b.state == BatchState::Queued
                && !b.held
                && (b.startup_essential
                    || batch_queue::is_startup_room(b)
                    || batch_queue::is_essential_first_load(b)
                    || batch_queue::is_manual_meta_reinit(b))
        });
        Self {
            tagged,
            latest_tagged_phase,
            meta_released,
        }
    }

    fn admits(&self, batch: &DataBatch) -> bool {
        self.tagged.contains(&batch.dbnum)
            || batch.startup_essential
            || batch_queue::is_startup_room(batch)
            || batch_queue::is_essential_first_load(batch)
            || batch_queue::is_manual_meta_reinit(batch)
            || self
                .latest_tagged_phase
                .is_some_and(|phase| batch.phase < phase)
    }

    /// 暂停中有没有排队行照样放行：派发门据此决定要不要往下看。
    fn releases_any(&self) -> bool {
        !self.tagged.is_empty() || self.meta_released
    }
}

/// 派发门的裁定（Spec 043 FR-020，ADR-104）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchGate {
    /// 照常派发；暂停中只派放行的行（规则在 [`batch_queue`]）。
    Open,
    /// 暂停着，没有放行的行：照旧不出队，用不着看库连接。
    Paused,
    /// 库连接不是「连着并已落定」：一条不出，行留在队里、不进失败账。041 放行的节点批次一样挡。
    Link(LinkWait),
}

/// 派发门：先判暂停，再判库连接。`released` 是暂停中有没有行照样放行（[`PauseExemptions`]），
/// `link` 是库连接在等什么（[`LinkHandle::wait_reason`]，连着并已落定是 `None`）。
fn dispatch_gate(paused: bool, released: bool, link: Option<LinkWait>) -> DispatchGate {
    if paused && !released {
        return DispatchGate::Paused;
    }
    match link {
        Some(wait) => DispatchGate::Link(wait),
        None => DispatchGate::Open,
    }
}

/// 冻结出队后交给 worker 的一份快照。
#[derive(Debug, Clone)]
pub struct FrozenBatch {
    pub task_id: String,
    pub project: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: DataPhase,
    pub epoch_id: u64,
    pub intent: BatchIntent,
    pub model_start_sesno: Option<i32>,
    pub path: PathBuf,
    pub file_name: String,
    pub start_sesno: i32,
    pub end_sesno: i32,
    /// 入队时冻结的 `merged_sesnos` 基线（见 [`batch_queue::DataBatch::previous_observed_sesno`]）。
    pub previous_observed_sesno: i32,
    /// Stable file generation + frozen round target. `None` only before the
    /// first slice of a newly discovered file round reaches the freeze point.
    pub frozen_source_token: Option<String>,
    /// 人工「重新解析」标记（见 [`batch_queue::DataBatch::reinit_requested`]）。冻结点
    /// `execute_one_dbnum` 据它判清库；只随 `Reinitialize` 意图为真。
    pub reinit_requested: bool,
    /// 明确要重算的根（见 [`DiscoveredBatch::regen_roots`]），任务体并进工作单。
    pub regen_roots: Vec<RegenRoot>,
    /// 本任务成了就盖的库级目录落款（见 [`DiscoveredBatch::catalogue_stamps`]）。
    pub catalogue_stamps: BTreeMap<u32, u32>,
}

impl FrozenBatch {
    /// 「整库重排的 ModelOnly」：模型起点为 0 / 缺席，`DbSet@T` 上的每一个根都在本任务重算。
    ///
    /// 和 [`DiscoveredBatch::whole_library_rebuild`] 是一对：那边把起点填成 0，这边把它认回来。
    /// 这句判据只写在这里。
    pub(crate) fn is_whole_library_rebuild(&self) -> bool {
        self.intent == BatchIntent::ModelOnly
            && self.model_start_sesno.is_none_or(|floor| floor <= 0)
    }
}

/// `Reinitialize` 行是谁排的：`manual`（人工重新解析）/ `rollback`（回退检出）；
/// 其余意图没有这一格。面板与回执据它分得开「人点的」与「检出的」（契约 C4）。
pub fn reinit_trigger(intent: BatchIntent, reinit_requested: bool) -> Option<&'static str> {
    match (intent, reinit_requested) {
        (BatchIntent::Reinitialize, true) => Some("manual"),
        (BatchIntent::Reinitialize, false) => Some("rollback"),
        _ => None,
    }
}

/// 入队回执的一行（HTTP 202 与日志共用；rollout 第九节第 7 条）。
#[derive(Debug, Clone, Serialize)]
pub struct EnqueuedBatchInfo {
    pub task_id: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: &'static str,
    pub epoch_id: u64,
    pub intent: &'static str,
    /// `reinitialize` 行才有：`manual` / `rollback`（[`reinit_trigger`]）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reinit_trigger: Option<&'static str>,
    pub model_start_sesno: Option<i32>,
    /// 在排队中的位置（1 起，含运行中的行不算）。
    pub position: usize,
    pub start_sesno: i32,
    pub end_sesno: i32,
}

/// [`BatchScheduler::adopt_stale_rows`] 改了章的一条排队行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedRow {
    pub dbnum: u32,
    pub task_id: String,
    pub phase: DataPhase,
    pub held: bool,
    pub from_epoch: u64,
}

/// 收养过期排队行的公共尾巴：改章 + 协调器记账 + 一行日志。两条发现路（启动 / 周期重扫、
/// 人工执行）装完清单、排完自己的行之后各调一次；worker 每次 drain 开头再调一次兜底
/// （不等 300 s 周期重扫）。调用方须已持有 [`epoch_activation_guard`]，或处在没有并发
/// 发现轮的上下文里。返回收养的行数。
pub(crate) fn adopt_stale_rows_into(origin: &str, epoch_id: u64) -> usize {
    let adopted = BatchScheduler::global().adopt_stale_rows(epoch_id);
    if adopted.is_empty() {
        return 0;
    }
    let counted = InitializationCoordinator::global()
        .adopt_rows(epoch_id, adopted.iter().map(|row| (row.phase, row.held)));
    let listed = adopted
        .iter()
        .map(|row| {
            format!(
                "dbnum={}({}{})",
                row.dbnum,
                row.phase.as_str(),
                if row.held { "，挂起" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("、");
    println!(
        "[{origin}] 收养 {} 条别的发现轮排的排队行进 epoch={epoch_id}（协调器记账 {counted} 条）：{listed}——\
         不收养它们会 blocked_by_phase 到下一次周期重扫",
        adopted.len()
    );
    adopted.len()
}

/// 一次入队的结果：落点 + 对应任务行。
#[derive(Debug, Clone)]
pub struct EnqueueOutcome {
    pub outcome: Enqueued,
    pub info: EnqueuedBatchInfo,
}

/// [`BatchScheduler::next_dispatch`] 的结果（ADR-011 2026-08-09 修订）。
#[derive(Debug)]
pub enum DispatchOutcome {
    /// 冻结了一条批次；`exclusive` = 该批次要求独占（派发方在它收敛前不得再派发）。
    Frozen { job: FrozenBatch, exclusive: bool },
    /// FIFO 首个可跑行要求独占但在飞非空：等在飞收敛，不越过它派发。
    HeadNeedsExclusive,
    /// 无事可派（空队列 / 暂停 / 可跑行的 dbnum 都在跑）。
    Idle,
}

/// 手动「扫描 + 入队」的选项（`enqueue_manual_update_with`）。缺省 = 今天 `/update/execute` 的行为。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ManualEnqueueOptions {
    /// 人工「重新解析」（2026-09-10 重新计算契约 C2 / C3）：名单里的库按整库重建入队
    /// （`intent = Reinitialize` + `reinit_requested`），worker 冻结点清库后按首次导入重新解析。
    /// 只许与显式 `dbnums` 名单同用；全范围清库重建不接受。
    pub reinitialize: bool,
}

/// 手动触发「扫描 + 入队”的整体回执（POST /update/execute 的 202 响应体）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ManualEnqueueReceipt {
    pub project: String,
    /// 本次执行范围照哪个 MDB 解的（带前导 `/`）。
    ///
    /// 预览与执行是两次独立解析，中间 MDB 可能被改过；不报出来的话，人只能假定
    /// 这次跑的范围跟预览时看到的那份一样。
    #[serde(default)]
    pub mdb: String,
    /// SurrealDB namespace actually used by the service.
    #[serde(default)]
    pub namespace: String,
    /// 本次扫描到的候选 dbnum 数（含最新与被阻断的）。
    pub scanned: usize,
    /// 新排的行（含接在运行中批次之后的）。
    pub enqueued: Vec<EnqueuedBatchInfo>,
    /// 并入既有排队行的（目标会话号被推高）。
    pub merged: Vec<EnqueuedBatchInfo>,
    /// 已被既有排队行覆盖、无需动作的 dbnum。
    pub already_covered: Vec<u32>,
    /// 阻断的库（同号多文件 / 回退）——压根不入队（ADR-011 结果段）。
    pub blocked: Vec<BlockedDbnum>,
    /// 跨项目裸 dbnum 冲突中被显式项目优先级遮蔽的候选。
    #[serde(default)]
    pub shadowed: Vec<ShadowedCandidate>,
    /// 水位已覆盖文件、无事可做的 dbnum 数。
    pub up_to_date: usize,
    /// 数据已是最新（算在 `up_to_date` 里）、模型侧却欠着的库里，这次被放行重试的那些
    /// （2026-11-12：人工执行是通用的「再试一次」）。清的是失败账与失败根的退避；模型补算随本次执行重新排队，
    /// 排没排上看 `/tasks` 与 `/health.model_catch_up_enqueued_total`。没有这种库时为空。
    #[serde(default)]
    pub model_retry_released: Vec<ModelRetryReleased>,
    /// 本次请求带了 `dbnums` 子集（ADR-020）而**没被勾选**的库：不扫描、不入队、
    /// 水位不动，等下一次执行。全范围请求时恒为空。
    pub unselected: Vec<u32>,
    pub warnings: Vec<String>,
}

/// 人工执行对一个「数据已是最新」的库放行的那一笔（[`ManualEnqueueReceipt::model_retry_released`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelRetryReleased {
    pub dbnum: u32,
    /// 清掉的失败账是哪种原因让它停的：`data_batch` / `model_only` / `whole_library_retry_limit`
    /// （`/health.batch_failures.<dbnum>.cause` 同一个词）。`null` = 这个库没停，清的只是整库重排的次数或失败根的退避。
    pub cause: Option<&'static str>,
    /// 清账前同右端连续失败几次（失败账上没有它为 0）。
    pub streak: u32,
    /// 清账前是不是已经停了自动重跑（`/health.batch_failures.<dbnum>.parked`）。
    pub parked: bool,
    /// 清账前整库重排连败几次（没有在数为 0）。
    pub whole_library_failed_runs: u32,
    /// 清掉退避、这就可以重算的失败根数（还在赶、退避期没过的那些）。
    pub backoff_cleared_roots: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedDbnum {
    pub dbnum: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowedCandidate {
    pub project: String,
    pub dbnum: u32,
    pub file_path: String,
    pub selected_project: String,
}

/// 队列快照的一行（含运行中的），供面板/日志。
#[derive(Debug, Clone, Serialize)]
pub struct QueueRow {
    pub task_id: String,
    pub dbnum: u32,
    pub db_type: String,
    pub phase: &'static str,
    pub epoch_id: u64,
    pub blocked_by_phase: Option<&'static str>,
    pub intent: &'static str,
    /// `reinitialize` 行才有：`manual` / `rollback`（[`reinit_trigger`]）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reinit_trigger: Option<&'static str>,
    pub model_start_sesno: Option<i32>,
    /// `running` / `queued` / `held`。`held` = 重扫排出来的积压，等这个 dbnum
    /// 真的来一次增量才会被派发（见 [`batch_queue::DataBatch::held`]）。
    pub state: &'static str,
    pub start_sesno: i32,
    pub end_sesno: i32,
}

pub struct BatchScheduler {
    /// 与 `meta` 同锁维护：`queue[i]` 的元数据在 `meta[(dbnum, is_running)]`。
    /// 运行时不变量（batch_queue 三条规则保证）：同一 dbnum 至多一行排队 +
    /// 一行运行中，因此 `(dbnum, state)` 是队列行的唯一键。
    inner: Mutex<QueueState>,
    /// 暂停只挡出队，不碰正在跑的那条（ADR-011 §9）。
    paused: AtomicBool,
    /// 本进程是否已经被「真实触发」上过弦。
    ///
    /// 起手取值见 [`initial_auto_work_armed`]；两个来源都不成立时启动为 false，
    /// 第一次非重扫入队（watch 事件 / 人工执行）把它扳成 true 且不再落回。它管的是
    /// worker 空闲轮那侧的持久积压（房间重算目标、模型单元）——那些行不按 dbnum 分，
    /// 没法像队列行那样逐条挂起，只能整体等一个「有人在干活了」的信号。批次侧的挂起
    /// 是逐行的，两者互不替代。
    auto_work_armed: AtomicBool,
    /// 入队 / 恢复时唤醒 worker。
    notify: Notify,
    /// 库连接状态（Spec 043）：派发门只在「连着并已落定」时开。生产是进程那一份，取的那一刻起探活。
    link: LinkHandle,
    /// 派发门此刻是不是因库连接关着，只为关上、打开各写一行日志。
    link_gate_closed: AtomicBool,
}

#[derive(Default)]
struct QueueState {
    queue: Vec<DataBatch>,
    meta: HashMap<(u32, bool), RowMeta>,
    /// Only the transactional attribute/structure write phase, not the whole Task.
    data_writing_dbnums: BTreeSet<u32>,
}

/// Releases the publisher bandwidth gate even when the data phase returns early or panics.
pub(crate) struct DataWriteGuard<'a> {
    scheduler: &'a BatchScheduler,
    dbnum: u32,
}

impl Drop for DataWriteGuard<'_> {
    fn drop(&mut self) {
        self.scheduler
            .queue()
            .data_writing_dbnums
            .remove(&self.dbnum);
    }
}

static SCHEDULER: OnceLock<BatchScheduler> = OnceLock::new();

/// 本进程起手就上弦吗（ADR-048）。
///
/// 两个来源，任一成立即上弦：
///
/// * `startup_autorun=true` —— 历史行为，「整库照常自动干活」。
/// * 声明了监听限定域（`watch_dbnums` / `--watch-dbnum`）—— 这句话本身就是
///   「本次跑就要这几个库」，比 `startup_autorun` 更窄也更明确。
///
/// 为什么必须把第二个来源接进来：`startup_autorun=false` 的本意是「别自作主张把
/// 整库都跑了」，它的解封条件是「某个 dbnum 真的来一次增量」。可一旦同一份配置里
/// `sync_live=false`（不起 watcher），那个条件永远不会发生——`model_update_pending`
/// 里的持久积压于是既不可消费、也不可收口、也不会复活，三条出路一条都没有。
/// 明明白白写了限定域却什么都不跑，是本仓最忌讳的静默失效。
///
/// **不覆盖启动全量房间重建**：那道门（`lib.rs` 的 `skip_startup_room_build`）
/// 直读 `startup_autorun()`，与本函数无关。收窄到几个库的人要的正是「别为 2 万
/// 面板的全量重建付十几秒」，让限定域把它一起拖回来是反的。
pub(crate) fn initial_auto_work_armed(startup_autorun: bool, watch_scope_active: bool) -> bool {
    startup_autorun || watch_scope_active
}

impl BatchScheduler {
    pub fn global() -> &'static BatchScheduler {
        SCHEDULER.get_or_init(|| BatchScheduler {
            inner: Mutex::new(QueueState::default()),
            paused: AtomicBool::new(false),
            auto_work_armed: AtomicBool::new(initial_auto_work_armed(
                crate::options::startup_autorun(),
                crate::data_interface::watch_scope::active(),
            )),
            notify: Notify::new(),
            link: LinkHandle::process(),
            link_gate_closed: AtomicBool::new(false),
        })
    }

    /// 取队列锁，并从中毒中恢复。
    ///
    /// 队列不持久（ADR-011 §4），durable 语义在水位行上，
    /// 所以中毒状态最坏是某一行元数据没更新完。而让每一次后续加锁都跟着 panic，
    /// 会把「一个批次挂了」放大成看门狗入队、队列面板、worker 全线连坐——偏偏
    /// `/health` 读的是 `AtomicBool`、不碰这把锁，外面还一直报 ok。
    fn queue(&self) -> MutexGuard<'_, QueueState> {
        self.inner.lock().unwrap_or_else(|poisoned| {
            log::error!("数据批次队列锁曾因 panic 中毒，已恢复继续使用");
            poisoned.into_inner()
        })
    }

    /// 把一次发现放进队列，并让注册表跟上（新行 / 并入 / 无动作）。
    ///
    /// 三种落点都会唤醒 worker：即便 `AlreadyCovered`，manual 触发的语义也是
    /// 「别等下一个 30s 轮询」——worker 醒来发现队列没变化也只亏一次空转。
    ///
    /// `hold` 见 [`batch_queue::DataBatch::held`]：重扫发现的行挂起，真实触发的
    /// 不挂起并顺带放行同 dbnum 的积压。真实触发同时给整个进程上弦
    /// （[`Self::arm_auto_work`]），空闲轮的持久积压也从那一刻起开始消化。
    pub fn enqueue(
        &self,
        registry: &TaskRegistry,
        found: &DiscoveredBatch,
        hold: bool,
    ) -> EnqueueOutcome {
        if !hold {
            self.arm_auto_work();
            InitializationCoordinator::global().arm();
        }
        let outcome = {
            let mut state = self.queue();
            let mut outcome = batch_queue::enqueue(
                &mut state.queue,
                found.dbnum,
                &found.db_type,
                found.applied_sesno,
                found.file_latest_sesno,
                found.previous_observed_sesno,
                found.model_start_sesno,
                hold,
                found.intent,
                found.reinit_requested,
                found.phase,
                found.epoch_id,
            );
            // 带明确根名单 / 库级目录落款的 ModelOnly（目录级联）不能被「区间已覆盖」吞掉：运行中的
            // 批次不会重算这几根（它的工作单在冻结时就定了）、也不会盖那份落款，排队行又不存在时，
            // 给它排一条退化区间 `[end, end]` 的 ModelOnly 行接在运行行之后——区间语义上什么都不用做，
            // 名单与落款才是活。
            if (!found.regen_roots.is_empty() || !found.catalogue_stamps.is_empty())
                && found.intent == BatchIntent::ModelOnly
                && outcome == Enqueued::AlreadyCovered
                && !state
                    .queue
                    .iter()
                    .any(|b| b.dbnum == found.dbnum && b.state == BatchState::Queued)
            {
                let end = state
                    .queue
                    .iter()
                    .find(|b| b.dbnum == found.dbnum && b.state == BatchState::Running)
                    .map(|b| b.end_sesno.max(found.file_latest_sesno))
                    .unwrap_or(found.file_latest_sesno);
                state.queue.push(batch_queue::DataBatch {
                    dbnum: found.dbnum,
                    phase: found.phase,
                    epoch_id: found.epoch_id,
                    db_type: found.db_type.clone(),
                    intent: BatchIntent::ModelOnly,
                    model_start_sesno: Some(end),
                    start_sesno: end,
                    end_sesno: end,
                    previous_observed_sesno: found.previous_observed_sesno,
                    state: BatchState::Queued,
                    held: hold,
                    reinit_requested: false,
                    startup_essential: false,
                    startup_room: false,
                });
                outcome = Enqueued::New;
            }

            let queued_row = state
                .queue
                .iter()
                .find(|b| b.dbnum == found.dbnum && b.state == BatchState::Queued)
                .cloned();
            let position = state
                .queue
                .iter()
                .filter(|b| b.state == BatchState::Queued)
                .position(|b| b.dbnum == found.dbnum)
                .map(|i| i + 1)
                .unwrap_or(0);

            // 排队行缺席只有一条合法出口：`AlreadyCovered`——纯规则的 `covers` 守卫
            // 拦下了运行中批次冻结区间（或水位）已覆盖的触发。批次运行期间的重复执行、
            // 迟到的 watch 事件、只动 mtime 的重扫都落在这里，不是失步；回执带上
            // 运行行的 task_id 供对账。其余判定此刻必有排队行，真没有才是队列失步。
            // 这里持着锁，panic 会把锁毒掉、连累看门狗与面板，所以失步也只退回
            // 空回执并告警。
            let rewrites_detail = queued_row.is_some();
            let info = match queued_row {
                None => {
                    let task_id = if outcome == Enqueued::AlreadyCovered {
                        let running_task_id = state
                            .meta
                            .get(&(found.dbnum, true))
                            .map(|m| m.task_id.clone());
                        log::debug!(
                            "dbnum={} 的触发已被运行中批次冻结区间或水位覆盖，无需入队",
                            found.dbnum
                        );
                        running_task_id.unwrap_or_default()
                    } else {
                        log::error!(
                            "dbnum={} 入队判定为 {:?} 却找不到排队行，队列已失步",
                            found.dbnum,
                            outcome
                        );
                        String::new()
                    };
                    EnqueuedBatchInfo {
                        task_id,
                        dbnum: found.dbnum,
                        db_type: found.db_type.clone(),
                        phase: found.phase.as_str(),
                        epoch_id: found.epoch_id,
                        intent: found.intent.as_str(),
                        reinit_trigger: reinit_trigger(found.intent, found.reinit_requested),
                        model_start_sesno: found.model_start_sesno,
                        position,
                        start_sesno: found.applied_sesno + 1,
                        end_sesno: found.file_latest_sesno,
                    }
                }
                Some(row) => {
                    let merging = matches!(outcome, Enqueued::Merged | Enqueued::AlreadyCovered);
                    let existing = merging
                        .then(|| {
                            state
                                .meta
                                .get(&(found.dbnum, false))
                                .map(|m| m.task_id.clone())
                        })
                        .flatten();
                    let task_id = match existing {
                        Some(task_id) => {
                            // 文件可能在两次触发之间被挪动，执行按最后一次观察到的路径走。
                            if let Some(meta) = state.meta.get_mut(&(found.dbnum, false)) {
                                meta.path = found.path.clone();
                                meta.file_name = found.file_name.clone();
                                // 明确根名单取并集：并进已排队行的名单一根都不能丢。
                                if !found.regen_roots.is_empty() {
                                    meta.regen_roots.extend(found.regen_roots.iter().cloned());
                                    meta.regen_roots.sort();
                                    meta.regen_roots.dedup();
                                }
                                // 库级目录落款同理取并集，同一目录库取较新的会话。
                                merge_catalogue_stamps(
                                    &mut meta.catalogue_stamps,
                                    &found.catalogue_stamps,
                                );
                                if !hold {
                                    meta.rescan = false;
                                }
                            }
                            if outcome == Enqueued::Merged {
                                registry.replace_queued_range(
                                    &task_id,
                                    row.start_sesno,
                                    time_for(
                                        row.start_sesno,
                                        if found.intent == BatchIntent::Reinitialize {
                                            if found.file_latest_sesno == 0 { 0 } else { 1 }
                                        } else {
                                            found.applied_sesno + 1
                                        },
                                        &found.first_pending_sesno_time,
                                    ),
                                    row.end_sesno,
                                    time_for(
                                        row.end_sesno,
                                        found.file_latest_sesno,
                                        &found.file_latest_sesno_time,
                                    ),
                                );
                                // 扩窗之后可能盖住了一条没收口的失败批次：补排链跟着窗口走。
                                registry.link_supersession(&task_id);
                            }
                            task_id
                        }
                        None => {
                            if merging {
                                log::error!(
                                    "dbnum={} 有排队行却没有元数据，补建任务行",
                                    found.dbnum
                                );
                            }
                            let task_id = TaskRegistry::new_task_id("db");
                            registry.insert_queued_batch(
                                &task_id,
                                &found.project,
                                found.dbnum,
                                &found.db_type,
                                row.start_sesno,
                                time_for(
                                    row.start_sesno,
                                    found.applied_sesno + 1,
                                    &found.first_pending_sesno_time,
                                ),
                                row.end_sesno,
                                time_for(
                                    row.end_sesno,
                                    found.file_latest_sesno,
                                    &found.file_latest_sesno_time,
                                ),
                            );
                            state.meta.insert(
                                (found.dbnum, false),
                                RowMeta {
                                    task_id: task_id.clone(),
                                    project: found.project.clone(),
                                    path: found.path.clone(),
                                    file_name: found.file_name.clone(),
                                    frozen_source_token: None,
                                    regen_roots: found.regen_roots.clone(),
                                    catalogue_stamps: found.catalogue_stamps.clone(),
                                    node_origin: None,
                                    rescan: hold,
                                },
                            );
                            // 新行的窗口从水位 + 1 起：同库上一条没收口的失败批次（水位没推进）必然被它重新覆盖，
                            // 这一刻把两行连起来（计划 2026-10-24 W2）——面板上失败行立刻说得出「已被补排」。
                            registry.link_supersession(&task_id);
                            task_id
                        }
                    };
                    EnqueuedBatchInfo {
                        task_id,
                        dbnum: found.dbnum,
                        db_type: found.db_type.clone(),
                        phase: row.phase.as_str(),
                        epoch_id: row.epoch_id,
                        intent: row.intent.as_str(),
                        reinit_trigger: reinit_trigger(row.intent, row.reinit_requested),
                        model_start_sesno: row.model_start_sesno,
                        position,
                        start_sesno: row.start_sesno,
                        end_sesno: row.end_sesno,
                    }
                }
            };
            let origin = [false, true]
                .into_iter()
                .filter_map(|running| state.meta.get(&(found.dbnum, running)))
                .find(|meta| meta.task_id == info.task_id)
                .and_then(|meta| meta.node_origin.clone());
            (EnqueueOutcome { outcome, info }, origin, rewrites_detail)
        };
        let (outcome, origin, rewrites_detail) = outcome;
        // 详情只按排队行重写。没有排队行时回执指向在跑的那条（或为空），它的详情不拿这次触发的意图去改写：
        // 重建行的 `intent` / `reinit_trigger` 会被一次迟到的普通保存冲掉，冻结后的右端也会被改低。
        if rewrites_detail && !outcome.info.task_id.is_empty() {
            registry.set_detail(
                &outcome.info.task_id,
                batch_detail(
                    outcome.info.intent,
                    outcome.info.model_start_sesno,
                    outcome.info.end_sesno,
                    outcome.info.reinit_trigger,
                    origin.as_ref(),
                ),
            );
        }
        // 阶段闸的当下裁定跟着入队一起记。入队成功不等于会被执行：屏障是按
        // **阶段**关的，别的项目的一处身份歧义就能让本行永远停在 queued，而回执里
        // 只写着「已覆盖」。2026-08-17 的 7998 就是这么消失的，追踪必须把这两件事
        // 摆在同一条记录里，否则读的人还得自己去 /health 拼。
        // 协调器的 allows/snapshot 取证在闭包里：未启用追踪时一把锁都不多拿。
        crate::data_interface::debug_scope::trace(
            crate::data_interface::debug_scope::TracePoint::Enqueue,
            found.dbnum,
            || {
                let phase_admits = InitializationCoordinator::global().allows_dbnum(
                    found.phase,
                    found.epoch_id,
                    Some(found.dbnum),
                );
                let snapshot = InitializationCoordinator::global().snapshot();
                serde_json::json!({
                    "origin": "scheduler",
                    "task_id": outcome.info.task_id,
                    "outcome": format!("{:?}", outcome.outcome),
                    "held": hold,
                    "intent": outcome.info.intent,
                    "phase": outcome.info.phase,
                    "epoch_id": outcome.info.epoch_id,
                    "position": outcome.info.position,
                    "start_sesno": outcome.info.start_sesno,
                    "end_sesno": outcome.info.end_sesno,
                    "previous_observed_sesno": found.previous_observed_sesno,
                    "phase_admits_dispatch": phase_admits,
                    "initialization_status": snapshot.status,
                    "current_phase": snapshot.current_phase,
                    "blockers": snapshot.blockers,
                })
            },
        );
        self.notify.notify_one();
        outcome
    }

    /// 把这个库排队中的那一行标成「启动必做」（ADR-110）：挂起的放行，队列暂停时照样出队。只认 Meta 相的排队行，
    /// 规则在 [`batch_queue::mark_startup_essential`]；返回有没有标上。
    ///
    /// **不给进程上弦**（对比 [`Self::enqueue`] 的 `hold = false`）：上弦说的是「有人动了数据，积压可以开始收了」，
    /// 启动必做只管必备数据这几行——`startup_autorun = false` 的站点启动时入 Meta 库，设计库的积压照旧等自己的触发。
    pub(crate) fn mark_startup_essential(&self, dbnum: u32) -> bool {
        let marked = batch_queue::mark_startup_essential(&mut self.queue().queue, dbnum);
        if marked {
            self.notify.notify_one();
        }
        marked
    }

    /// 把这个库排队中的那一行标成「启动房间落库」：放行挂起，队列暂停时照样出队（只认 `Design` 相排队行）。
    pub(crate) fn mark_startup_room(&self, dbnum: u32) -> bool {
        let marked = batch_queue::mark_startup_room(&mut self.queue().queue, dbnum);
        if marked {
            self.notify.notify_one();
        }
        marked
    }

    pub(crate) fn has_queued_startup_room(&self) -> bool {
        self.queue()
            .queue
            .iter()
            .any(|b| b.state == BatchState::Queued && batch_queue::is_startup_room(b))
    }

    pub(crate) fn is_queued_startup_room(&self, dbnum: u32) -> bool {
        self.queue()
            .queue
            .iter()
            .any(|b| b.dbnum == dbnum && b.state == BatchState::Queued && batch_queue::is_startup_room(b))
    }

    /// 唤醒等待队列调度的 worker（如常驻房间门释放后重新评估当前排队行）。
    pub(crate) fn notify_worker(&self) {
        self.notify.notify_one();
    }

    /// FIFO 出队并冻结（暂停时恒 None）。注册表行随之转 running。
    pub fn freeze_next(&self, registry: &TaskRegistry) -> Option<FrozenBatch> {
        match self.next_dispatch(registry, true, |_| false) {
            DispatchOutcome::Frozen { job, .. } => Some(job),
            DispatchOutcome::HeadNeedsExclusive | DispatchOutcome::Idle => None,
        }
    }

    /// 并发口径的出队并冻结（ADR-011 2026-08-09 修订）。
    ///
    /// 规则在 [`batch_queue::freeze_next_concurrent`]：同 dbnum 恒串行、独占批次
    /// 保住 FIFO 位置。`is_exclusive` 由调用方（batch_worker）按 db_type / 基线 /
    /// 应急直写判定，队列层不掺业务口径。暂停时只放 [`PauseExemptions`] 认的行。
    /// 暂停之后再过派发门（[`dispatch_gate`]，Spec 043）：库连接不是「连着并已落定」就一条不出。
    pub fn next_dispatch(
        &self,
        registry: &TaskRegistry,
        in_flight_empty: bool,
        is_exclusive: impl Fn(&batch_queue::DataBatch) -> bool,
    ) -> DispatchOutcome {
        let _activation = epoch_activation_guard();
        let mut state = self.queue();
        let paused = self.paused.load(Ordering::SeqCst);
        let exemptions = if paused {
            PauseExemptions::of(&state)
        } else {
            PauseExemptions::default()
        };
        // 门关着时行留在队里、不进失败账；worker 在 `wait_for_work` 里等库连接落定。
        match dispatch_gate(paused, exemptions.releases_any(), self.link.wait_reason()) {
            DispatchGate::Link(wait) => {
                self.note_link_gate(Some(wait), &state.queue);
                return DispatchOutcome::Idle;
            }
            DispatchGate::Open => self.note_link_gate(None, &state.queue),
            DispatchGate::Paused => {}
        }
        let index = match batch_queue::freeze_next_with_pause_exemptions(
            &mut state.queue,
            paused,
            in_flight_empty,
            &is_exclusive,
            |batch| {
                batch.epoch_id == 0
                    || InitializationCoordinator::global().allows_dbnum(
                        batch.phase,
                        batch.epoch_id,
                        Some(batch.dbnum),
                    )
            },
            |batch| exemptions.admits(batch),
        ) {
            batch_queue::NextDispatch::Freeze(index) => index,
            batch_queue::NextDispatch::HeadNeedsExclusive => {
                return DispatchOutcome::HeadNeedsExclusive;
            }
            batch_queue::NextDispatch::Idle => return DispatchOutcome::Idle,
        };
        let row = state.queue[index].clone();
        let exclusive = is_exclusive(&row);
        // 元数据缺失说明队列失步。此处持着锁，panic 会毒掉锁把整条链连坐，
        // 而这一行既然没有文件路径也就无从执行——把它摘掉、报错、让下一条上。
        let Some(meta) = state.meta.remove(&(row.dbnum, false)) else {
            log::error!("dbnum={} 被冻结却没有排队元数据，丢弃该行", row.dbnum);
            state.queue.remove(index);
            return DispatchOutcome::Idle;
        };
        state.meta.insert((row.dbnum, true), meta.clone());
        registry.mark_started(&meta.task_id);
        let epoch_id = row.epoch_id;
        let outcome = DispatchOutcome::Frozen {
            job: FrozenBatch {
                task_id: meta.task_id,
                project: meta.project,
                dbnum: row.dbnum,
                db_type: row.db_type,
                phase: row.phase,
                epoch_id: row.epoch_id,
                intent: row.intent,
                model_start_sesno: row.model_start_sesno,
                path: meta.path,
                file_name: meta.file_name,
                start_sesno: row.start_sesno,
                end_sesno: row.end_sesno,
                previous_observed_sesno: row.previous_observed_sesno,
                frozen_source_token: meta.frozen_source_token,
                reinit_requested: row.reinit_requested,
                regen_roots: meta.regen_roots,
                catalogue_stamps: meta.catalogue_stamps,
            },
            exclusive,
        };
        let pending = state
            .queue
            .iter()
            .filter(|batch| batch.epoch_id == epoch_id)
            .map(|batch| (batch.phase, batch.state == BatchState::Running))
            .collect::<Vec<_>>();
        drop(state);
        InitializationCoordinator::global().reconcile_pending(epoch_id, pending);
        outcome
    }

    /// 把仍在排队、却盖着过期 epoch 的行改盖成 `epoch_id`，返回它们的身份供协调器记账与日志。
    ///
    /// 后一轮发现装清单只认自己扫到的行；前一轮排的、后一轮没再扫到的行就带着旧 epoch 留在
    /// 队里，`allows()` 一律不放行——它们不是「已完成」（那一档由 [`Self::retire_covered_window`]
    /// 按持久水位判），只是没人再给它们盖章。这里只改**排队**行：运行中的行带着自己的 epoch
    /// 跑完，`finish` 按当前 epoch 对账；`epoch_id == 0` 的行是旁路 / 测试行，不动。
    ///
    /// 调用方拿回执去 `InitializationCoordinator::adopt_rows`：改章与记账分两步是因为两把锁
    /// 各归各的模块，队列锁不能在协调器锁里面拿。
    pub fn adopt_stale_rows(&self, epoch_id: u64) -> Vec<AdoptedRow> {
        if epoch_id == 0 {
            return Vec::new();
        }
        let mut state = self.queue();
        let QueueState { queue, meta, .. } = &mut *state;
        let mut adopted = Vec::new();
        for row in queue.iter_mut() {
            if row.state != BatchState::Queued || row.epoch_id == 0 || row.epoch_id == epoch_id {
                continue;
            }
            adopted.push(AdoptedRow {
                dbnum: row.dbnum,
                task_id: meta
                    .get(&(row.dbnum, false))
                    .map(|meta| meta.task_id.clone())
                    .unwrap_or_default(),
                phase: row.phase,
                held: row.held,
                from_epoch: row.epoch_id,
            });
            row.epoch_id = epoch_id;
        }
        adopted
    }

    /// A delayed discovery may arrive after its window committed and survive a
    /// manifest change. Retire it only with a matching durable applied watermark;
    /// epoch mismatch alone is never evidence that its work is complete.
    pub(crate) fn retire_covered_window(
        &self,
        registry: &TaskRegistry,
        task_id: &str,
        applied: &crate::data_interface::dbnum_state::DbnumState,
    ) -> bool {
        let mut state = self.queue();
        let Some(meta) = state.meta.get(&(applied.dbnum, false)) else {
            return false;
        };
        if meta.task_id != task_id
            || !applied.initialized
            || applied.owner_project.is_empty()
            || !meta.project.eq_ignore_ascii_case(&applied.owner_project)
            || meta.path != std::path::PathBuf::from(&applied.file_path)
            || state
                .queue
                .iter()
                .any(|b| b.dbnum == applied.dbnum && b.state == BatchState::Running)
        {
            return false;
        }
        let Some(index) = state.queue.iter().position(|b| {
            b.dbnum == applied.dbnum
                && b.state == BatchState::Queued
                && b.intent == BatchIntent::ApplyWindow
                && b.db_type.eq_ignore_ascii_case(&applied.db_type)
                && b.end_sesno <= applied.applied_sesno
        }) else {
            return false;
        };
        state.queue.remove(index);
        state.meta.remove(&(applied.dbnum, false));
        drop(state);
        registry.finish(
            task_id,
            TaskState::Succeeded,
            serde_json::json!({
                "status": "already_applied", "applied_sesno": applied.applied_sesno,
            }),
        );
        true
    }

    /// 批次执行完毕：把运行中的那行从队列里摘掉（终态只留在注册表历史里）。
    pub fn finish(&self, dbnum: u32) {
        let mut state = self.queue();
        state
            .queue
            .retain(|b| !(b.dbnum == dbnum && b.state == BatchState::Running));
        state.meta.remove(&(dbnum, true));
        let epoch_id = InitializationCoordinator::global().snapshot().epoch_id;
        let pending = state
            .queue
            .iter()
            .filter(|batch| batch.epoch_id == epoch_id)
            .map(|batch| (batch.phase, batch.state == BatchState::Running))
            .collect::<Vec<_>>();
        drop(state);
        InitializationCoordinator::global().reconcile_pending(epoch_id, pending);
    }

    /// 冻结点重扫定下真实上界之后，把它回写到运行中的队列行与任务行。
    ///
    /// ADR-011 §5 把冻结点定义为「执行真正开始之前」的那次重扫，而排队期间显示的
    /// 右端只是**入队时观察到的预期上界**——两次触发之间文件还在长。不回写会有两个
    /// 后果：面板上显示的区间比实际应用的窄；以及紧接着排在后面那条的左端
    /// （`running_end + 1`）建在一个过时的数上。
    /// `end_sesno_time` 是这个真实上界那条保存的 E3D 写入时刻；读不到就传 `None`，
    /// 那一格会空着——冻结把序号改了，入队时那个旧时刻立刻就是错的，不能留着。
    pub fn record_frozen_end(
        &self,
        registry: &TaskRegistry,
        dbnum: u32,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) {
        let (task_id, absorbed_task_id, shifted_task_id) = {
            let mut state = self.queue();
            let changed = match state
                .queue
                .iter_mut()
                .find(|b| b.dbnum == dbnum && b.state == BatchState::Running)
            {
                Some(row) if row.end_sesno != end_sesno => {
                    row.end_sesno = end_sesno;
                    true
                }
                _ => false,
            };
            if !changed {
                return;
            }
            let task_id = state.meta.get(&(dbnum, true)).map(|m| m.task_id.clone());
            let mut absorbed_task_id = None;
            let mut shifted_task_id = None;
            if let Some(index) = state
                .queue
                .iter()
                .position(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
            {
                if state.queue[index].intent == BatchIntent::Reinitialize {
                    // 控制意图必须真正到达下一冻结点；运行批次的数值覆盖不能销掉它。
                } else if state.queue[index].end_sesno <= end_sesno {
                    state.queue.remove(index);
                    absorbed_task_id = state.meta.remove(&(dbnum, false)).map(|m| m.task_id);
                } else if state.queue[index].start_sesno <= end_sesno {
                    state.queue[index].start_sesno = end_sesno + 1;
                    shifted_task_id = state.meta.get(&(dbnum, false)).map(|m| m.task_id.clone());
                }
            }
            (task_id, absorbed_task_id, shifted_task_id)
        };
        if let Some(task_id) = task_id {
            registry.set_frozen_range(&task_id, end_sesno, end_sesno_time);
            // 冻结重扫推高了右端：窗口变了，补排链重新核一遍。
            registry.link_supersession(&task_id);
        }
        if let Some(task_id) = shifted_task_id {
            // 后继行的左端变成 `end_sesno + 1`，那条保存的时刻这里读不到（要开文件），
            // 而它下一轮被并入时会连同时刻一起刷新。空着比留一个上一任左端的时刻好。
            registry.set_queued_start(&task_id, end_sesno + 1, None);
        }
        if let Some(task_id) = absorbed_task_id {
            let result = serde_json::json!({ "status": "absorbed_by_running" });
            registry.finish(&task_id, TaskState::Succeeded, result.clone());
            #[cfg(feature = "http_api")]
            crate::web_service::events::publish(
                crate::web_service::events::Topic::Tasks,
                "task_finished",
                Some(task_id.clone()),
                serde_json::json!({
                    "task_id": task_id,
                    "state": TaskState::Succeeded.as_str(),
                    "result": result,
                }),
            );
        }
    }

    /// Attach the stable source token captured by the first slice of a file
    /// round. Remainder rows reuse it instead of observing a later SAVEWORK.
    pub(crate) fn record_frozen_source(&self, dbnum: u32, running: bool, token: String) {
        if let Some(meta) = self.queue().meta.get_mut(&(dbnum, running)) {
            meta.frozen_source_token = Some(token);
        }
    }

    /// 给这个库排着的行打上节点来源标记（Spec 041），返回那条任务号；这个库没有排着的行时返回 `None`。
    ///
    /// 不新增行；已有标记的不覆盖（留第一次要的节点与时刻）。详情跟着重写出 `origin`，再唤醒 worker：
    /// 它空闲时 30 秒才自己醒一次（`IDLE_WAKE`），暂停中的放行等不起。
    pub fn tag_node_origin(
        &self,
        registry: &TaskRegistry,
        dbnum: u32,
        origin: NodeOrigin,
    ) -> Option<String> {
        let (task_id, detail) = {
            let mut state = self.queue();
            let row = state
                .queue
                .iter()
                .find(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
                .cloned()?;
            let meta = state.meta.get_mut(&(dbnum, false))?;
            let origin = meta.node_origin.get_or_insert(origin).clone();
            let detail = batch_detail(
                row.intent.as_str(),
                row.model_start_sesno,
                row.end_sesno,
                reinit_trigger(row.intent, row.reinit_requested),
                Some(&origin),
            );
            (meta.task_id.clone(), detail)
        };
        registry.set_detail(&task_id, detail);
        self.notify.notify_one();
        Some(task_id)
    }

    /// 截断窗口的余量排回队列之后，把运行行的节点来源标记带给它：同一次带出的续跑，暂停时一样放行。
    pub fn inherit_node_origin(&self, registry: &TaskRegistry, dbnum: u32) {
        let origin = self.node_origin_of(dbnum, true);
        if let Some(origin) = origin {
            self.tag_node_origin(registry, dbnum, origin);
        }
    }

    /// 这一行的节点来源标记（给队列快照的读者与 `/health` 用）。
    pub fn node_origin_of(&self, dbnum: u32, running: bool) -> Option<NodeOrigin> {
        self.queue()
            .meta
            .get(&(dbnum, running))
            .and_then(|meta| meta.node_origin.clone())
    }

    /// 队列暂停中、有带节点来源标记的行排着：worker 据此在暂停时也做阶段重扫，否则系统库那一步跑完后
    /// 初始化停在「等重扫」，设计库行过不了阶段闸。
    pub fn node_rows_wait_under_pause(&self) -> bool {
        if !self.is_paused() {
            return false;
        }
        let state = self.queue();
        state.queue.iter().any(|b| {
            b.state == BatchState::Queued
                && state
                    .meta
                    .get(&(b.dbnum, false))
                    .is_some_and(|meta| meta.node_origin.is_some())
        })
    }

    /// 唤醒 worker 消化一轮（不入队任何东西）。
    ///
    /// 给绕过队列、直接改 `model_update_pending` 表的入口用（如死信人工复活）：
    /// 不叫醒的话，复活的行要等 `IDLE_WAKE` 兜底轮询才被捡走，最多晚 30 秒。
    pub fn wake(&self) {
        self.notify.notify_one();
    }

    /// 暂停出队（正在跑的那条会跑完为止——服务端没有中止接口）。
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    /// 恢复出队并唤醒 worker。
    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.notify.notify_one();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// 设置暂停并**持久化**（ADR-011 §9：暂停是操作意图不是派生态，必须活过重启，
    /// 否则重启后队列立刻开吃，把暂停的用意整个抹掉且毫无提示）。
    ///
    /// 与水位同库（`queue_control:main`），不进队列表。先落库再改内存旗标：
    /// 持久化失败时宁可保持现状并报错，也不要「界面显示已暂停、重启后又开吃」。
    pub async fn set_paused_persistent(&self, paused: bool) -> anyhow::Result<()> {
        aios_core::SUL_DB
            .query(format!(
                "UPSERT queue_control:main SET paused = {paused}, updated_at = time::now();"
            ))
            .await
            .map_err(|e| anyhow::anyhow!("持久化队列暂停标志失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("持久化队列暂停标志语句失败: {e}"))?;
        if paused {
            self.pause();
        } else {
            self.resume();
        }
        Ok(())
    }

    /// 启动时恢复持久化的暂停状态（worker 起跑前调用）。
    ///
    /// 返回恢复后的暂停值；读不到记录视为未暂停。
    pub async fn restore_persisted_pause(&self) -> anyhow::Result<bool> {
        let mut response = aios_core::SUL_DB
            .query("SELECT VALUE paused FROM queue_control:main;")
            .await
            .map_err(|e| anyhow::anyhow!("读取队列暂停标志失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("读取队列暂停标志语句失败: {e}"))?;
        let stored: Vec<bool> = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码队列暂停标志失败: {e}"))?;
        let paused = stored.first().copied().unwrap_or(false);
        self.paused.store(paused, Ordering::SeqCst);
        Ok(paused)
    }

    /// 本进程是否已被真实触发上过弦（见 [`Self::auto_work_armed`] 字段说明）。
    pub fn is_auto_work_armed(&self) -> bool {
        self.auto_work_armed.load(Ordering::SeqCst)
    }

    /// 哪些库正在执行属性/结构数据写入阶段。
    ///
    /// 初始化期间模型生成会继续把冻结结果交给本地日志；模型发布消费者只用这个
    /// 瞬时信号给**同一个库**的数据批次让出数据库写带宽。队列仍由原有状态机负责，
    /// 调用方不得据此认领、完成或修改批次。
    pub(crate) fn begin_data_write(&self, dbnum: u32) -> DataWriteGuard<'_> {
        self.queue().data_writing_dbnums.insert(dbnum);
        DataWriteGuard {
            scheduler: self,
            dbnum,
        }
    }

    pub(crate) fn data_writing_dbnums(&self) -> Vec<u32> {
        self.queue().data_writing_dbnums.iter().copied().collect()
    }

    /// 上弦并唤醒 worker：有人真的动了数据，空闲轮那侧的积压可以开始收了。
    ///
    /// 只进不退，且不落库。它描述的是「本进程这一趟里发生过真实增量」，重启后
    /// 本来就该回到「等下一次触发」——这正是 `startup_autorun=false` 的用意，
    /// 不是需要跨重启保留的操作意图（那是 `queue_control:main` 管的暂停）。
    pub fn arm_auto_work(&self) {
        if !self.auto_work_armed.swap(true, Ordering::SeqCst) {
            println!("检测到真实增量触发：本进程开始消化持久积压（房间重算 / 模型单元）");
            self.notify.notify_one();
        }
    }

    /// 等新工作（入队 / 恢复）或超时。超时兜底轮询：唤醒丢失也只是晚一拍。
    ///
    /// 库连接没落定时派发门关着（Spec 043 FR-020），这里同时等它落定：一落定就醒，不等兜底那一拍。
    pub async fn wait_for_work(&self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, async {
            if self.link.is_settled() {
                self.notify.notified().await;
            } else {
                tokio::select! {
                    () = self.notify.notified() => {}
                    () = self.link.until_settled() => {}
                }
            }
        })
        .await;
    }

    /// 派发门此刻因库连接在等什么；连着并已落定是 `None`。入队回执据它补一句（Spec 043 FR-022）。
    pub fn link_wait(&self) -> Option<LinkWait> {
        self.link.wait_reason()
    }

    /// 一次性排空的调用方（命令行探针、Python 绑定）排空之前先等派发门：进程刚起时探活还没回过，
    /// 不等就一条不出。落定了返回 `None`；等满 `limit` 还没落定，返回在等什么。
    pub async fn wait_for_link(&self, limit: Duration) -> Option<LinkWait> {
        let _ = tokio::time::timeout(limit, self.link.until_settled()).await;
        self.link.wait_reason()
    }

    /// 派发门因库连接关上、打开各写一行日志，只在变化时写。有行排着才算关上：空队列关不关没人在等。
    fn note_link_gate(&self, wait: Option<LinkWait>, queue: &[DataBatch]) {
        let Some(wait) = wait else {
            if self.link_gate_closed.swap(false, Ordering::SeqCst) {
                let message = "派发门打开：库连接已落定，排着的行照常出队";
                log::info!("{message}");
                println!("{message}");
            }
            return;
        };
        let waiting = queue
            .iter()
            .filter(|b| b.state == BatchState::Queued && !b.held)
            .count();
        if waiting > 0 && !self.link_gate_closed.swap(true, Ordering::SeqCst) {
            let message = format!("派发门关着：{wait}；排着的 {waiting} 条留在队里，不记失败");
            log::warn!("{message}");
            println!("{message}");
        }
    }

    /// 队列快照（含运行中行），按队列序。
    pub fn snapshot(&self) -> Vec<QueueRow> {
        let state = self.queue();
        state
            .queue
            .iter()
            .map(|b| {
                let running = b.state == BatchState::Running;
                let task_id = state
                    .meta
                    .get(&(b.dbnum, running))
                    .map(|m| m.task_id.clone())
                    .unwrap_or_default();
                QueueRow {
                    task_id,
                    dbnum: b.dbnum,
                    db_type: b.db_type.clone(),
                    phase: b.phase.as_str(),
                    epoch_id: b.epoch_id,
                    blocked_by_phase: (b.epoch_id != 0
                        && !InitializationCoordinator::global().allows_dbnum(
                            b.phase,
                            b.epoch_id,
                            Some(b.dbnum),
                        ))
                    .then(|| {
                        InitializationCoordinator::global()
                            .snapshot()
                            .current_phase
                            .unwrap_or("manifest")
                    }),
                    intent: b.intent.as_str(),
                    reinit_trigger: reinit_trigger(b.intent, b.reinit_requested),
                    model_start_sesno: b.model_start_sesno,
                    // 挂起行单列一个状态，不混进 queued：它不会自己往前走，
                    // 显示成排队会让人以为消费者卡住了，而那是完全不同的故障。
                    state: match (running, b.held) {
                        (true, _) => "running",
                        (false, true) => "held",
                        (false, false) => "queued",
                    },
                    start_sesno: b.start_sesno,
                    end_sesno: b.end_sesno,
                }
            })
            .collect()
    }

    /// `GET /api/v1/queue` 的行（spec 041 T406）：[`Self::snapshot`] 的每一行按任务号并上任务行的进度格子
    /// 与面板队列表的几格注记（[`RowNotes`]）。[`QueueRow`] 本身不加字段：日志与别的读者还是原来的形状。
    pub fn panel_rows(&self, registry: &TaskRegistry) -> Vec<serde_json::Value> {
        let notes = self.row_notes();
        self.snapshot()
            .iter()
            .map(|row| {
                panel_row(
                    row,
                    registry.get(&row.task_id).as_ref(),
                    notes.get(&row.task_id),
                )
            })
            .collect()
    }

    fn row_notes(&self) -> BTreeMap<String, RowNotes> {
        let paused = self.is_paused();
        let link = self.link.wait_reason();
        let state = self.queue();
        let exemptions = paused.then(|| PauseExemptions::of(&state));
        let coordinator = InitializationCoordinator::global();
        let mut blockers = None;
        let mut notes = BTreeMap::new();
        for b in &state.queue {
            let running = b.state == BatchState::Running;
            let Some(meta) = state.meta.get(&(b.dbnum, running)) else {
                continue;
            };
            let blocked = b.epoch_id != 0
                && !coordinator.allows_dbnum(b.phase, b.epoch_id, Some(b.dbnum));
            let waiting_on = if blocked {
                let blockers = blockers.get_or_insert_with(|| coordinator.snapshot().blocked_by);
                waiting_on(&state.queue, b, blockers)
            } else {
                Vec::new()
            };
            let pause_release = exemptions.as_ref().and_then(|exemptions| {
                if running {
                    if meta.node_origin.is_some() {
                        Some("node_generate")
                    } else if b.startup_essential {
                        Some("startup")
                    } else if batch_queue::is_startup_room(b) {
                        Some("startup_room")
                    } else if batch_queue::is_essential_first_load(b) {
                        Some("essential")
                    } else if batch_queue::is_manual_meta_reinit(b) {
                        Some("manual_reinit")
                    } else if exemptions
                        .latest_tagged_phase
                        .is_some_and(|phase| b.phase < phase)
                    {
                        Some("prerequisite")
                    } else {
                        None
                    }
                } else if exemptions.admits(b) {
                    Some(if exemptions.tagged.contains(&b.dbnum) {
                        "node_generate"
                    } else if b.startup_essential {
                        // 启动那一轮排出来的 Meta 行一律写「启动必做」，首载也不例外：它们出队靠的是同一条规矩。
                        // 没带标记的（启动那一步出了结论以后才排的）照原来的说法。
                        "startup"
                    } else if batch_queue::is_startup_room(b) {
                        "startup_room"
                    } else if batch_queue::is_essential_first_load(b) {
                        "essential"
                    } else if batch_queue::is_manual_meta_reinit(b) {
                        "manual_reinit"
                    } else {
                        "prerequisite"
                    })
                } else {
                    None
                }
            });
            let waiting_on_link = if running || b.held {
                None
            } else {
                match dispatch_gate(paused, pause_release.is_some(), link) {
                    DispatchGate::Link(wait) => Some(wait),
                    DispatchGate::Open | DispatchGate::Paused => None,
                }
            };
            notes.insert(
                meta.task_id.clone(),
                RowNotes {
                    source: row_source(meta, b),
                    origin_refno: meta.node_origin.as_ref().map(|origin| origin.refno.clone()),
                    startup_essential: b.startup_essential,
                    startup_room: b.startup_room,
                    pause_release,
                    waiting_on,
                    waiting_on_link,
                },
            );
        }
        notes
    }
}

/// 面板队列表在 [`QueueRow`] 之外要的几格（spec 041 §6），按任务号并进队列快照的行。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowNotes {
    /// `node_generate` / `manual` / `rollback` / `rescan` / `trigger`，见 [`row_source`]。
    source: &'static str,
    /// 带出这一库的节点（行上有 [`NodeOrigin`] 时）。
    origin_refno: Option<String>,
    /// 这一行带着「启动必做」标记（ADR-110）。没暂停时也写：`startup_autorun = false` 的站点上，它解释了
    /// 为什么这一行没有像别的重扫行那样挂起。
    startup_essential: bool,
    /// 这一行带着「启动房间落库」标记：配置了房间时把含房设计库（`pe`/属性/模型）落库。
    startup_room: bool,
    /// 队列暂停时这一行照样出队的缘由：`node_generate`（自己带着节点来源）/ `essential`（Meta 库首载，
    /// ADR-107）/ `manual_reinit`（人工点名的 Meta 重新解析，ADR-108）/ `startup`（带「启动必做」标记的 Meta 行，
    /// 首载、增量窗口、回退重建都算，ADR-110）/ `startup_room`（含房设计库启动落库）/ `prerequisite`（阶段早于某条
    /// 带标记的排队行）。没暂停时都没有。暂停时在跑的行按同一判据标：出队时队列是否处于暂停没有
    /// 记下来，所以暂停前就在跑的行分不出来，也会被标上。
    pause_release: Option<&'static str>,
    /// 被阶段闸挡着时在等的库号（[`waiting_on`]）；没被挡是空。
    waiting_on: Vec<u32>,
    /// 派发门因库连接关着时这一排队行在等什么（Spec 043 FR-021）。在跑的、挂起的、暂停挡着的都没有。
    waiting_on_link: Option<LinkWait>,
}

/// 这一行是怎么来的。节点带出优先（带出到重建行上也写节点），其次是重建行的「谁排的」，再是重扫发现、
/// 还没有真实触发并进来的（面板写「巡检」），其余都是真实触发（保存事件 / 人工执行 / 余量续跑）。
fn row_source(meta: &RowMeta, batch: &DataBatch) -> &'static str {
    if meta.node_origin.is_some() {
        "node_generate"
    } else if let Some(trigger) = reinit_trigger(batch.intent, batch.reinit_requested) {
        trigger
    } else if meta.rescan {
        "rescan"
    } else {
        "trigger"
    }
}

/// 一条被阶段闸挡着的行在等谁：队里阶段比它早、还排着或在跑的库（挂起的不算，它们不会自己往前走），
/// 加上协调器记着的、挡在它之前的库（失败 / 停放，[`InitializationCoordinator`] 快照的 `blocked_by`）。
fn waiting_on(
    queue: &[DataBatch],
    row: &DataBatch,
    blockers: &[crate::data_interface::initialization_phase::PhaseBlocker],
) -> Vec<u32> {
    let mut dbnums = queue
        .iter()
        .filter(|other| other.phase < row.phase && !other.held)
        .map(|other| other.dbnum)
        .chain(
            blockers
                .iter()
                .filter(|blocker| blocker.phase < row.phase)
                .filter_map(|blocker| blocker.dbnum),
        )
        .collect::<Vec<_>>();
    dbnums.sort_unstable();
    dbnums.dedup();
    dbnums
}

/// 队列快照的一行并上任务行的格子与注记。缺席的格子不写（不写 `null`），与任务行自己的序列化同一口径。
fn panel_row(
    row: &QueueRow,
    task: Option<&crate::data_interface::task_registry::TaskEntry>,
    notes: Option<&RowNotes>,
) -> serde_json::Value {
    let mut value = serde_json::to_value(row).unwrap_or_default();
    if let Some(task) = task {
        let cells = [
            ("stage", serde_json::json!(task.current_stage)),
            ("started_at", serde_json::json!(task.started_at)),
            ("data_progress", serde_json::json!(task.data_progress)),
            (
                "dependency_write_progress",
                serde_json::json!(task.dependency_write_progress),
            ),
            ("units_done", serde_json::json!(task.units_done)),
            ("total_units", serde_json::json!(task.total_units)),
            ("units_failed", serde_json::json!(task.units_failed)),
        ];
        for (key, cell) in cells {
            if !cell.is_null() {
                value[key] = cell;
            }
        }
    }
    if let Some(notes) = notes {
        value["source"] = serde_json::json!(notes.source);
        if let Some(refno) = &notes.origin_refno {
            value["origin"] = serde_json::json!("node_generate");
            value["origin_refno"] = serde_json::json!(refno);
        }
        if notes.startup_essential {
            value["startup_essential"] = serde_json::json!(true);
        }
        if notes.startup_room {
            value["startup_room"] = serde_json::json!(true);
        }
        if let Some(release) = notes.pause_release {
            value["pause_release"] = serde_json::json!(release);
        }
        if !notes.waiting_on.is_empty() {
            value["waiting_on"] = serde_json::json!(notes.waiting_on);
        }
        if let Some(wait) = &notes.waiting_on_link {
            value["waiting_on_link"] = wait.view();
        }
    }
    value
}

/// 一个 dbnum 此刻在数据面上的处境。
///
/// 它回答的是一句很窄的话：**这个库现在拿不到，等一等会不会有？** 依赖库还在入库
/// 与依赖库根本不在这个项目里，对调用方是两件事——前者重试，后者去修项目——而两者
/// 在错误里长得一模一样。
///
/// 判据只用进程内已有的两本账：批次队列与初始化阶段。**不读库、不碰磁盘**，所以
/// 同步可调，错误映射那一层用得起；代价是它只知道「有没有在途工作」，不知道那份
/// 工作会不会成功，这一点由调用方在措辞上负责。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DbnumIngestState {
    /// 队列里有它的行。`state` 是 [`QueueRow::state`] 那三个字面值之一。
    Queued { state: &'static str },
    /// 队列里没它，但整个数据面还没收敛：它的文件可能只是还没轮到。
    DataFaceInitializing { phase: Option<&'static str> },
    /// 数据面已经收敛，队列里也没有它：拿不到就是确定性的拿不到。
    Settled,
}

pub fn dbnum_ingest_state(dbnum: u32) -> DbnumIngestState {
    if let Some(row) = BatchScheduler::global()
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
    {
        return DbnumIngestState::Queued { state: row.state };
    }
    let initialization = InitializationCoordinator::global().snapshot();
    if initialization.data_ready {
        DbnumIngestState::Settled
    } else {
        DbnumIngestState::DataFaceInitializing {
            phase: initialization.current_phase,
        }
    }
}

#[cfg(test)]
impl BatchScheduler {
    /// 测试里的「真实触发」入队：不挂起，与 watch 事件 / 人工执行同口径。
    fn enqueue_live(&self, registry: &TaskRegistry, found: &DiscoveredBatch) -> EnqueueOutcome {
        self.enqueue(registry, found, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(dbnum: u32, applied: i32, latest: i32) -> DiscoveredBatch {
        // 时刻用「sesno 的分钟数」编出来，好在断言里一眼认出它贴到了哪条保存上。
        let at = |sesno: i32| Some(format!("2026-08-07T10:{:02}:00+08:00", sesno % 60));
        DiscoveredBatch {
            project: "P".into(),
            dbnum,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            path: PathBuf::from(format!("D:/proj/db{dbnum}")),
            file_name: format!("db{dbnum}"),
            applied_sesno: applied,
            file_latest_sesno: latest,
            // 与 batch_queue 的测试助手同一约定：基线拿水位顶替。
            previous_observed_sesno: applied,
            first_pending_sesno_time: at(applied + 1),
            file_latest_sesno_time: at(latest),
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: BTreeMap::new(),
        }
    }

    fn reinit_found(dbnum: u32, applied: i32, latest: i32) -> DiscoveredBatch {
        DiscoveredBatch {
            intent: BatchIntent::Reinitialize,
            ..found(dbnum, applied, latest)
        }
    }

    fn regen(refno: &str, noun: &str) -> RegenRoot {
        RegenRoot {
            refno: refno.into(),
            noun: noun.into(),
        }
    }

    /// ADR-071 S4：目录级联的明确根名单随 ModelOnly 任务走。下限 = 目标（区间语义上什么都不用做）
    /// 时 `batch_queue` 判「已覆盖」、不排行——名单不能被吞掉：给它一条退化区间 `[T, T]` 的
    /// ModelOnly 行；并进已排队行时名单取并集；冻结时整份名单进 `FrozenBatch`。
    #[test]
    fn explicit_regen_roots_survive_coverage_merge_and_freeze() {
        let (scheduler, registry) = fresh();
        let cascade = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(50),
            regen_roots: vec![regen("24384/26229", "BRAN"), regen("24384/5", "EQUI")],
            ..found(7997, 50, 50)
        };
        let outcome = scheduler.enqueue_live(&registry, &cascade);
        assert_eq!(outcome.outcome, Enqueued::New, "已覆盖也要为名单排一条行");
        assert_eq!((outcome.info.start_sesno, outcome.info.end_sesno), (50, 50));
        assert_eq!(outcome.info.intent, "model_only");

        // 第二次级联并进同一条排队行：名单取并集、去重。
        let more = DiscoveredBatch {
            regen_roots: vec![regen("24384/5", "EQUI"), regen("24384/77", "PIPE")],
            ..cascade.clone()
        };
        let merged = scheduler.enqueue_live(&registry, &more);
        assert_ne!(merged.outcome, Enqueued::New);
        assert_eq!(merged.info.task_id, outcome.info.task_id);

        let frozen = scheduler.freeze_next(&registry).expect("running row");
        assert_eq!(frozen.intent, BatchIntent::ModelOnly);
        assert_eq!(frozen.model_start_sesno, Some(50));
        assert_eq!(
            frozen.regen_roots,
            vec![
                regen("24384/26229", "BRAN"),
                regen("24384/5", "EQUI"),
                regen("24384/77", "PIPE"),
            ]
        );

        // 没有名单的普通发现照旧：区间已覆盖就不排行。
        let plain = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(50),
            ..found(8000, 50, 50)
        };
        assert_eq!(
            scheduler.enqueue_live(&registry, &plain).outcome,
            Enqueued::AlreadyCovered
        );
    }

    /// ADR-079：目录级联排的 ModelOnly 带着「成了就盖」的库级目录落款。名单为空、落款非空
    /// （反查精确、这个库一根都没被波及）也要排一条行——不排，落款永远盖不上，下次核对又点名；
    /// 并进已排队行时同库取较新会话；冻结时整份落款进 `FrozenBatch`。
    #[test]
    fn catalogue_stamps_survive_coverage_merge_and_freeze() {
        let (scheduler, registry) = fresh();
        let stamp_only = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(50),
            catalogue_stamps: BTreeMap::from([(7000, 13)]),
            ..found(7997, 50, 50)
        };
        let outcome = scheduler.enqueue_live(&registry, &stamp_only);
        assert_eq!(outcome.outcome, Enqueued::New, "已覆盖也要为落款排一条行");
        let later = DiscoveredBatch {
            catalogue_stamps: BTreeMap::from([(7000, 12), (5052, 185)]),
            regen_roots: vec![regen("24384/5", "EQUI")],
            ..stamp_only.clone()
        };
        let merged = scheduler.enqueue_live(&registry, &later);
        assert_eq!(merged.info.task_id, outcome.info.task_id);
        let frozen = scheduler.freeze_next(&registry).expect("running row");
        assert_eq!(
            frozen.catalogue_stamps,
            BTreeMap::from([(7000, 13), (5052, 185)]),
            "同库取较新会话，别的库并进来"
        );
        assert_eq!(frozen.regen_roots, vec![regen("24384/5", "EQUI")]);

        let mut into = BTreeMap::from([(1, 5)]);
        merge_catalogue_stamps(&mut into, &BTreeMap::from([(1, 4), (2, 1)]));
        assert_eq!(into, BTreeMap::from([(1, 5), (2, 1)]));
    }

    /// 契约 C2 / C4：人工重新解析的标记从发现行进队列、再进冻结批与快照 / 回执 / 任务详情。
    #[test]
    fn a_manual_reinitialize_carries_its_trigger_from_discovery_to_the_frozen_batch() {
        let (scheduler, registry) = fresh();
        let manual = DiscoveredBatch {
            reinit_requested: true,
            ..reinit_found(7997, 42, 50)
        };
        let outcome = scheduler.enqueue_live(&registry, &manual);
        assert_eq!(outcome.outcome, Enqueued::New);
        assert_eq!(outcome.info.intent, "reinitialize");
        assert_eq!(outcome.info.reinit_trigger, Some("manual"));
        let rows = scheduler.snapshot();
        assert_eq!(rows[0].reinit_trigger, Some("manual"));
        let detail = registry
            .get(&outcome.info.task_id)
            .and_then(|t| t.detail)
            .expect("任务详情");
        assert_eq!(detail["reinit_trigger"], "manual");
        assert_eq!(detail["intent"], "reinitialize");

        // 回退检出的重建并进来：标记不丢，回执照旧说 manual。
        let merged = scheduler.enqueue_live(&registry, &reinit_found(7997, 42, 50));
        assert_eq!(merged.info.reinit_trigger, Some("manual"));

        // 冻结：标记随冻结批到 worker。
        let frozen = scheduler.freeze_next(&registry).expect("running row");
        assert!(frozen.reinit_requested);
        assert_eq!(frozen.intent, BatchIntent::Reinitialize);

        // 对照：回退检出的重建行是 rollback，普通窗口没有这一格。
        let auto = scheduler.enqueue_live(&registry, &reinit_found(8000, 20, 26));
        assert_eq!(auto.info.reinit_trigger, Some("rollback"));
        let plain = scheduler.enqueue_live(&registry, &found(8010, 3, 5));
        assert_eq!(plain.info.reinit_trigger, None);
    }

    #[test]
    fn reinitialize_intent_is_visible_and_not_absorbed_by_a_running_row() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        scheduler.freeze_next(&registry).expect("running row");
        let successor = scheduler.enqueue_live(&registry, &reinit_found(7997, 42, 0));
        assert_eq!(successor.outcome, Enqueued::BehindRunning);
        assert_eq!(successor.info.intent, "reinitialize");
        scheduler.record_frozen_end(&registry, 7997, 12, None);
        let rows = scheduler.snapshot();
        assert_eq!(rows.len(), 2, "重建后继不得按会话号被运行行吸收");
        assert_eq!(rows[1].intent, "reinitialize");
        assert_eq!((rows[1].start_sesno, rows[1].end_sesno), (0, 0));
    }

    /// 在跑的那条已经盖住、又没有排队行的触发：回执指向在跑的任务，但不改写它的详情——重建行的 `intent`
    /// 与 `reinit_trigger` 不被一次迟到的普通保存冲成 `apply_window`。
    #[test]
    fn a_trigger_covered_by_the_running_row_leaves_its_detail_alone() {
        let (scheduler, registry) = fresh();
        let rebuild = scheduler.enqueue_live(&registry, &reinit_found(7997, 42, 50));
        scheduler.freeze_next(&registry).expect("running row");
        let detail = |task_id: &str| registry.get(task_id).and_then(|t| t.detail).expect("任务详情");
        let before = detail(&rebuild.info.task_id);
        assert_eq!(before["intent"], "reinitialize");

        let covered = scheduler.enqueue_live(&registry, &found(7997, 42, 50));
        assert_eq!(covered.outcome, Enqueued::AlreadyCovered);
        assert_eq!(covered.info.task_id, rebuild.info.task_id, "回执照旧指向在跑的那条");
        let after = detail(&rebuild.info.task_id);
        assert_eq!(after, before);
        assert_eq!(after["reinit_trigger"], "rollback");
    }

    #[test]
    fn only_data_write_phase_is_visible_to_database_bandwidth_peers() {
        let (scheduler, registry) = fresh();
        assert!(scheduler.data_writing_dbnums().is_empty());

        scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        scheduler.freeze_next(&registry).expect("running row");
        assert!(scheduler.data_writing_dbnums().is_empty());

        {
            let _guard = scheduler.begin_data_write(7997);
            assert_eq!(scheduler.data_writing_dbnums(), vec![7997]);
        }
        assert!(scheduler.data_writing_dbnums().is_empty());

        scheduler.finish(7997);
        assert!(scheduler.data_writing_dbnums().is_empty());
    }

    #[test]
    fn data_write_guard_releases_after_panic() {
        let (scheduler, _) = fresh();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = scheduler.begin_data_write(7999);
            panic!("fixture panic");
        }));
        assert!(scheduler.data_writing_dbnums().is_empty());
    }

    fn fresh() -> (BatchScheduler, TaskRegistry) {
        (
            BatchScheduler {
                inner: Mutex::new(QueueState::default()),
                paused: AtomicBool::new(false),
                // 下面的性质与冷启动挂起无关，起手就当作已上弦；挂起那条路径由
                // `batch_queue` 的纯规则测试与本模块末尾几条单独覆盖。
                auto_work_armed: AtomicBool::new(true),
                notify: Notify::new(),
                link: LinkHandle::steady(),
                link_gate_closed: AtomicBool::new(false),
            },
            TaskRegistry::default(),
        )
    }

    /// 库连接由测试手动翻（Spec 043 派发门）。
    fn fresh_on(link: LinkHandle) -> (BatchScheduler, TaskRegistry) {
        let (mut scheduler, registry) = fresh();
        scheduler.link = link;
        (scheduler, registry)
    }

    #[test]
    fn delayed_committed_window_retires_only_with_matching_durable_evidence() {
        use crate::data_interface::dbnum_state::DbnumState;
        let (scheduler, registry) = fresh();
        let task = scheduler.enqueue_live(&registry, &found(8000, 452, 453));
        let mut applied = DbnumState {
            dbnum: 8000,
            owner_project: "P".into(),
            db_type: "DESI".into(),
            file_path: "D:/proj/db8000".into(),
            applied_sesno: 452,
            initialized: true,
            ..Default::default()
        };
        assert!(!scheduler.retire_covered_window(&registry, &task.info.task_id, &applied));
        applied.applied_sesno = 453;
        applied.owner_project = "other".into();
        assert!(!scheduler.retire_covered_window(&registry, &task.info.task_id, &applied));
        applied.owner_project = "P".into();
        assert!(scheduler.retire_covered_window(&registry, &task.info.task_id, &applied));
        assert!(scheduler.snapshot().is_empty());
        let reinit = scheduler.enqueue_live(&registry, &reinit_found(8000, 453, 0));
        assert!(!scheduler.retire_covered_window(&registry, &reinit.info.task_id, &applied));
        assert_eq!(scheduler.snapshot().len(), 1);
    }

    #[test]
    fn epoch_activation_gate_blocks_task_freeze_until_install_finishes() {
        use std::sync::{Arc, Barrier, mpsc};

        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 1));
        let scheduler = Arc::new(scheduler);
        let registry = Arc::new(registry);
        let gate_held = Arc::new(Barrier::new(2));
        let release_gate = Arc::new(Barrier::new(2));

        let holder = {
            let gate_held = gate_held.clone();
            let release_gate = release_gate.clone();
            std::thread::spawn(move || {
                let _guard = epoch_activation_guard();
                gate_held.wait();
                release_gate.wait();
            })
        };
        gate_held.wait();

        let (tx, rx) = mpsc::channel();
        let freezer = {
            let scheduler = scheduler.clone();
            let registry = registry.clone();
            std::thread::spawn(move || {
                tx.send(scheduler.freeze_next(&registry).is_some()).unwrap();
            })
        };
        assert!(
            rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "freezing must wait behind manifest/epoch activation"
        );
        release_gate.wait();
        assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap());
        holder.join().unwrap();
        freezer.join().unwrap();
    }

    /// 2026-09-14 ams7997 那 5 分钟的队列侧：收养只改**排队**行的章。运行中的行带着自己的
    /// epoch 跑完（`finish` 按当前 epoch 对账）；epoch 0 是旁路 / 测试行，不动；已经盖着
    /// 目标 epoch 的不重复收；目标 epoch 为 0 什么都不收。回执带上 dbnum / 相 / 挂起位 /
    /// 任务号 / 原 epoch，协调器记账与日志都只靠它。
    #[test]
    fn adopting_stale_rows_restamps_only_queued_rows_from_other_epochs() {
        let (scheduler, registry) = fresh();
        let stamped = |dbnum: u32, epoch_id: u64, phase: DataPhase| DiscoveredBatch {
            epoch_id,
            phase,
            ..found(dbnum, 0, 5)
        };
        // epoch 1：人按的执行排了三条（一条 meta、两条 design），其中一条 design 已在跑。
        scheduler.enqueue_live(&registry, &stamped(7997, 1, DataPhase::Design));
        scheduler.enqueue_live(&registry, &stamped(1112, 1, DataPhase::Meta));
        // 重扫排的挂起行：收养要把「挂起」原样带回给协调器。
        scheduler.enqueue(&registry, &stamped(8000, 1, DataPhase::Design), true);
        // 旁路行与已经盖着目标 epoch 的行都不该出现在回执里。
        scheduler.enqueue_live(&registry, &stamped(8010, 0, DataPhase::Design));
        scheduler.enqueue_live(&registry, &stamped(8020, 2, DataPhase::Design));
        {
            // 7997 那条正在跑。出队要过协调器的 `allows`，这里不为一条单测去拨全局协调器的
            // epoch，直接把行置成运行态——收养判的只是 `state`，不是它怎么进的运行态。
            let mut state = scheduler.queue();
            let running = state
                .queue
                .iter_mut()
                .find(|row| row.dbnum == 7997)
                .expect("7997 已入队");
            running.state = BatchState::Running;
        }

        assert!(
            scheduler.adopt_stale_rows(0).is_empty(),
            "epoch 0 不是可收养的目标"
        );

        let mut adopted = scheduler.adopt_stale_rows(2);
        adopted.sort_by_key(|row| row.dbnum);
        assert_eq!(
            adopted
                .iter()
                .map(|row| (row.dbnum, row.phase, row.held, row.from_epoch))
                .collect::<Vec<_>>(),
            vec![
                (1112, DataPhase::Meta, false, 1),
                (8000, DataPhase::Design, true, 1),
            ],
            "只有排队、盖着别的非零 epoch 的行被收养"
        );
        assert!(
            adopted.iter().all(|row| !row.task_id.is_empty()),
            "回执要带任务号，日志与协调器记账靠它对上任务行"
        );

        let epoch_of = |dbnum: u32| {
            scheduler
                .snapshot()
                .into_iter()
                .find(|row| row.dbnum == dbnum)
                .map(|row| (row.epoch_id, row.state))
                .expect("行还在队里")
        };
        assert_eq!(epoch_of(1112), (2, "queued"));
        assert_eq!(epoch_of(8000), (2, "held"), "收养不改挂起位");
        assert_eq!(
            epoch_of(7997),
            (1, "running"),
            "运行中的行带着自己的 epoch 跑完"
        );
        assert_eq!(epoch_of(8010), (0, "queued"), "旁路行不动");
        assert_eq!(epoch_of(8020), (2, "queued"));

        assert!(
            scheduler.adopt_stale_rows(2).is_empty(),
            "第二次再收：没有过期行了"
        );
    }

    #[test]
    fn enqueue_creates_a_queued_task_row_linked_to_the_batch() {
        let (scheduler, registry) = fresh();
        let outcome = scheduler.enqueue_live(&registry, &found(7997, 1023, 1034));
        assert_eq!(outcome.outcome, Enqueued::New);
        assert_eq!(outcome.info.position, 1);
        assert_eq!(outcome.info.start_sesno, 1024);

        let entry = registry.get(&outcome.info.task_id).expect("任务行已建");
        assert_eq!(entry.state.as_str(), "queued");
        assert_eq!(entry.dbnum, Some(7997));
        assert_eq!(entry.end_sesno, Some(1034));
    }

    /// 入队时冻结的基线要原样走完「发现 → 队列行 → 冻结快照」全程，合并只认最早
    /// 那一次——worker 拿到的 `FrozenBatch` 就是它计算 `merged_sesnos` 的唯一依据。
    #[test]
    fn the_frozen_job_carries_the_earliest_enqueue_baseline() {
        let (scheduler, registry) = fresh();
        let mut first = found(7997, 1023, 1034);
        first.previous_observed_sesno = 1030;
        scheduler.enqueue_live(&registry, &first);
        // 排队期间的第二次触发：它的「上一次观察」已被首次入队扫描推到 1034。
        let mut second = found(7997, 1023, 1041);
        second.previous_observed_sesno = 1034;
        scheduler.enqueue_live(&registry, &second);

        let job = scheduler.freeze_next(&registry).expect("有排队项");
        assert_eq!((job.start_sesno, job.end_sesno), (1024, 1041));
        assert_eq!(
            job.previous_observed_sesno, 1030,
            "冻结快照带的必须是最早那次观察，不是合并触发的"
        );
    }

    #[test]
    fn merge_updates_the_same_task_row_instead_of_adding_one() {
        let (scheduler, registry) = fresh();
        let first = scheduler.enqueue_live(&registry, &found(7997, 1023, 1034));
        let second = scheduler.enqueue_live(&registry, &found(7997, 1023, 1041));
        assert_eq!(second.outcome, Enqueued::Merged);
        assert_eq!(
            second.info.task_id, first.info.task_id,
            "合并不该另开任务行"
        );
        assert_eq!(
            registry.get(&first.info.task_id).unwrap().end_sesno,
            Some(1041)
        );
        assert_eq!(scheduler.snapshot().len(), 1);
    }

    #[test]
    fn freeze_marks_the_task_running_and_finish_removes_the_row() {
        let (scheduler, registry) = fresh();
        let queued = scheduler.enqueue_live(&registry, &found(7997, 1023, 1038));
        let job = scheduler.freeze_next(&registry).expect("有排队项");
        assert_eq!(job.task_id, queued.info.task_id);
        assert_eq!(job.end_sesno, 1038, "冻结时区间已定死");
        assert_eq!(
            registry.get(&job.task_id).unwrap().state.as_str(),
            "running"
        );

        // 运行期间新保存：另起一行接在右端之后（同 dbnum 两行）。
        let behind = scheduler.enqueue_live(&registry, &found(7997, 1023, 1041));
        assert_eq!(behind.outcome, Enqueued::BehindRunning);
        assert_eq!(behind.info.start_sesno, 1039);
        assert_eq!(scheduler.snapshot().len(), 2);

        scheduler.finish(job.dbnum);
        let rows = scheduler.snapshot();
        assert_eq!(rows.len(), 1, "终态行不留在队列里");
        assert_eq!(rows[0].state, "queued");
    }

    /// 批次运行中、无新保存时的重复触发（再点一次执行 / 迟到的 watch 事件 /
    /// 只动 mtime 的重扫）：`covers` 守卫判 AlreadyCovered 且不产生排队行——
    /// 这是纯规则的合法出口，不是失步；回执要对到运行中的任务行，且不多排行。
    #[test]
    fn a_trigger_covered_by_the_running_batch_maps_to_its_task_row() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 1023, 1038));
        let job = scheduler.freeze_next(&registry).expect("有排队项");

        let repeat = scheduler.enqueue_live(&registry, &found(7997, 1023, 1038));
        assert_eq!(repeat.outcome, Enqueued::AlreadyCovered);
        assert_eq!(repeat.info.task_id, job.task_id, "回执应对到运行中的任务行");
        assert_eq!(scheduler.snapshot().len(), 1, "不该因重复触发多排一行");
    }

    /// 挂起行在 `/queue` 上必须是 `held` 而不是 `queued`，被放行后才转回 `queued`。
    ///
    /// 界面读的就是这个字段。显示成 `queued` 的话，一条永远不动的行与「消费者卡住了」
    /// 长得一模一样——而后者是要立刻叫人的故障，前者是本来就该这样。
    #[test]
    fn a_held_row_says_so_in_the_queue_snapshot() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue(&registry, &found(7997, 102, 132), true);
        let rows = scheduler.snapshot();
        assert_eq!(rows.len(), 1, "挂起行照样入队占位");
        assert_eq!(rows[0].state, "held");
        assert!(scheduler.freeze_next(&registry).is_none(), "挂起行不出队");

        scheduler.enqueue_live(&registry, &found(7997, 102, 133));
        assert_eq!(scheduler.snapshot()[0].state, "queued", "真实触发放行了它");
        let job = scheduler.freeze_next(&registry).expect("放行后可出队");
        assert_eq!(
            (job.start_sesno, job.end_sesno),
            (103, 133),
            "积压与新会话合成一条一起跑"
        );
    }

    /// 上弦只由真实触发扳动，重扫入队多少行都不算。
    #[test]
    fn only_a_real_trigger_arms_the_process() {
        let (scheduler, registry) = fresh();
        scheduler.auto_work_armed.store(false, Ordering::SeqCst);
        scheduler.enqueue(&registry, &found(7997, 102, 132), true);
        assert!(!scheduler.is_auto_work_armed(), "重扫不上弦");
        scheduler.enqueue_live(&registry, &found(8000, 34, 40));
        assert!(scheduler.is_auto_work_armed(), "真实触发上弦");
    }

    /// ADR-048：起手上弦有两个来源，任一成立即上弦。
    ///
    /// 第三行是本次要修的那格。回退成 `startup_autorun` 单来源就会红——而那正是
    /// 现场那 7655 行 `model_update_pending` 无人认领的形状：配置里白纸黑字写了
    /// `watch_dbnums`，进程却当作「没人要求我干活」。
    #[test]
    fn a_declared_watch_scope_arms_the_process_just_like_autorun_does() {
        assert!(
            initial_auto_work_armed(true, false),
            "历史行为：整库自动干活"
        );
        assert!(initial_auto_work_armed(true, true), "两个都在照样上弦");
        assert!(
            initial_auto_work_armed(false, true),
            "写了 watch_dbnums 就是「本次跑就要这几个库」，必须上弦"
        );
        assert!(
            !initial_auto_work_armed(false, false),
            "两个来源都没有才是「起来先看看」"
        );
    }

    /// 起手取值必须**同时**取两个来源，不能只接一个就算改完。
    ///
    /// 纯函数那条只钉真值表；没有这条的话，把 `global()` 里的实参写死成
    /// `false` 也能全绿。
    #[test]
    fn the_global_scheduler_feeds_both_arming_sources_in() {
        let source = include_str!("batch_scheduler.rs");
        let body = source
            .split_once("pub fn global() -> &'static BatchScheduler {")
            .expect("global 必须存在")
            .1
            .split_once("\n    /// 取队列锁")
            .expect("global 之后是队列锁")
            .0;
        assert!(
            body.contains("initial_auto_work_armed("),
            "起手上弦必须走那个纯函数，不许就地拼条件: {body}"
        );
        assert!(
            body.contains("crate::options::startup_autorun()"),
            "第一个来源不能丢: {body}"
        );
        assert!(
            body.contains("crate::data_interface::watch_scope::active()"),
            "第二个来源不能丢（ADR-048）: {body}"
        );
    }

    #[test]
    fn pausing_blocks_freeze_but_not_enqueue() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        scheduler.pause();
        assert!(scheduler.freeze_next(&registry).is_none(), "暂停期间不出队");
        let outcome = scheduler.enqueue_live(&registry, &found(7997, 0, 12));
        assert_eq!(outcome.outcome, Enqueued::Merged, "暂停挡的是出队不是入队");
        scheduler.resume();
        assert!(scheduler.freeze_next(&registry).is_some());
    }

    /// Spec 043 T404：派发门先判暂停，再判库连接；暂停中放行的行（041）一样等库连接。
    #[test]
    fn the_dispatch_gate_checks_pause_before_the_link() {
        let now = chrono::Local::now();
        let waits = [
            LinkWait::Unknown,
            LinkWait::Down { since: Some(now) },
            LinkWait::Settling {
                since: now,
                until: now,
            },
        ];
        for wait in waits {
            assert_eq!(
                dispatch_gate(true, false, Some(wait)),
                DispatchGate::Paused,
                "暂停先判"
            );
            assert_eq!(
                dispatch_gate(true, true, Some(wait)),
                DispatchGate::Link(wait),
                "暂停中放行的行一样等库连接"
            );
            assert_eq!(dispatch_gate(false, false, Some(wait)), DispatchGate::Link(wait));
        }
        assert_eq!(dispatch_gate(true, false, None), DispatchGate::Paused);
        assert_eq!(dispatch_gate(true, true, None), DispatchGate::Open);
        assert_eq!(dispatch_gate(false, false, None), DispatchGate::Open);
    }

    /// Spec 043 T404：派发处先读暂停，再过派发门，最后才交给 `batch_queue` 挑行；门里也是先暂停后库连接。
    #[test]
    fn next_dispatch_reads_pause_then_the_gate_then_picks() {
        let source = include_str!("batch_scheduler.rs");
        let body = source
            .split_once("    pub fn next_dispatch(")
            .expect("next_dispatch 必须存在")
            .1
            .split_once("\n    }\n")
            .expect("next_dispatch 的结尾")
            .0;
        let pause = body.find("self.paused.load(").expect("读暂停");
        let gate = body.find("dispatch_gate(paused,").expect("派发门");
        let pick = body
            .find("batch_queue::freeze_next_with_pause_exemptions(")
            .expect("挑行");
        assert!(pause < gate && gate < pick, "{body}");
        let gate_fn = source
            .split_once("fn dispatch_gate(")
            .expect("派发门判定")
            .1
            .split_once("\n}\n")
            .expect("判定的结尾")
            .0;
        let paused_first = gate_fn.find("if paused").expect("先判暂停");
        let link_next = gate_fn.find("match link").expect("再判库连接");
        assert!(paused_first < link_next, "{gate_fn}");
    }

    /// Spec 043 US2：库连接没落定时排着的行不出队、留在队里、不进失败，快照写明在等什么；落定了照常出队。
    #[tokio::test(start_paused = true)]
    async fn queued_rows_wait_for_the_link_to_settle() {
        let settle = crate::sul_db_link::SETTLE;
        let (link, manual) = LinkHandle::manual(settle);
        let (scheduler, registry) = fresh_on(link);
        let queued = scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        let waiting = |scheduler: &BatchScheduler| {
            panel_row_of(&scheduler.panel_rows(&registry), 7997)["waiting_on_link"].clone()
        };

        assert!(scheduler.freeze_next(&registry).is_none(), "还没探到：不出队");
        assert_eq!(waiting(&scheduler), serde_json::json!({ "reason": "unknown" }));

        manual.down();
        assert!(scheduler.freeze_next(&registry).is_none(), "断着：不出队");
        assert_eq!(waiting(&scheduler)["reason"], "down");
        assert!(waiting(&scheduler)["since"].is_string());
        assert_eq!(scheduler.snapshot()[0].state, "queued", "行留在队里");
        assert_eq!(
            registry.get(&queued.info.task_id).unwrap().state,
            TaskState::Queued,
            "不进失败"
        );

        manual.recovered();
        assert!(
            scheduler.freeze_next(&registry).is_none(),
            "刚恢复、没落定：不出队"
        );
        assert_eq!(waiting(&scheduler)["reason"], "settling");
        assert!(waiting(&scheduler)["until"].is_string());

        tokio::time::advance(settle).await;
        assert!(waiting(&scheduler).is_null(), "落定了就不写");
        let job = scheduler.freeze_next(&registry).expect("落定后照常出队");
        assert_eq!(job.task_id, queued.info.task_id);
    }

    /// Spec 043 US2 场景 4：暂停照旧优先——暂停挡着的行只算暂停、不写等库连接；041 放行的节点批次一样等库连接。
    #[test]
    fn under_pause_released_rows_still_wait_for_the_link() {
        let (link, manual) = LinkHandle::manual(crate::sul_db_link::SETTLE);
        let (scheduler, registry) = fresh_on(link);
        scheduler.enqueue_live(&registry, &found(8000, 0, 40));
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535"));
        scheduler.pause();
        manual.down();

        assert!(scheduler.freeze_next(&registry).is_none(), "放行的行也等库连接");
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 7997)["pause_release"], "node_generate");
        assert_eq!(panel_row_of(&rows, 7997)["waiting_on_link"]["reason"], "down");
        assert!(
            panel_row_of(&rows, 8000).get("waiting_on_link").is_none(),
            "暂停挡着的行只算暂停"
        );

        manual.up();
        assert_eq!(scheduler.freeze_next(&registry).map(|job| job.dbnum), Some(7997));
        assert!(scheduler.freeze_next(&registry).is_none(), "8000 等恢复");
    }

    async fn let_tasks_run() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    /// Spec 043 FR-020：库连接没落定时 worker 等活也等它落定，一落定就醒，不等兜底超时。
    #[tokio::test(start_paused = true)]
    async fn the_worker_wakes_when_the_link_settles() {
        let settle = crate::sul_db_link::SETTLE;
        let (link, manual) = LinkHandle::manual(settle);
        let (scheduler, _registry) = fresh_on(link);
        let scheduler = std::sync::Arc::new(scheduler);
        manual.down();
        let waiter = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.wait_for_work(Duration::from_secs(3600)).await }
        });
        let_tasks_run().await;
        assert!(!waiter.is_finished(), "断着：等");

        manual.recovered();
        tokio::time::advance(settle - Duration::from_secs(1)).await;
        let_tasks_run().await;
        assert!(!waiter.is_finished(), "落定之前不醒");

        tokio::time::advance(Duration::from_secs(2)).await;
        let_tasks_run().await;
        assert!(waiter.is_finished(), "一落定就醒");
    }

    #[test]
    fn positions_count_queued_rows_only() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(1, 0, 5));
        scheduler.freeze_next(&registry).unwrap();
        let second = scheduler.enqueue_live(&registry, &found(2, 0, 5));
        let third = scheduler.enqueue_live(&registry, &found(3, 0, 5));
        assert_eq!(second.info.position, 1, "运行中的行不占排队位置");
        assert_eq!(third.info.position, 2);
    }

    #[test]
    fn frozen_rescan_recomputes_the_successor_under_the_scheduler_lock() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        scheduler.freeze_next(&registry).unwrap();
        let absorbed = scheduler.enqueue_live(&registry, &found(7997, 0, 12));
        scheduler.record_frozen_end(&registry, 7997, 12, None);
        assert_eq!(scheduler.snapshot().len(), 1);
        let entry = registry.get(&absorbed.info.task_id).unwrap();
        assert_eq!(entry.state, TaskState::Succeeded);
        assert_eq!(entry.result.unwrap()["status"], "absorbed_by_running");

        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        scheduler.freeze_next(&registry).unwrap();
        let shifted = scheduler.enqueue_live(&registry, &found(7997, 0, 15));
        scheduler.record_frozen_end(&registry, 7997, 12, None);
        let rows = scheduler.snapshot();
        assert_eq!((rows[1].start_sesno, rows[1].end_sesno), (13, 15));
        let shifted_entry = registry.get(&shifted.info.task_id).unwrap();
        assert_eq!(shifted_entry.start_sesno, Some(13));
        assert!(
            shifted_entry.start_sesno_time.is_none(),
            "后继行的左端被推到 13，原来那个属于 sesno 1 的时刻必须一起清掉"
        );
    }

    /// 入队时贴上去的时刻必须真的属于队列行的那两个端点。
    ///
    /// 排在运行批次之后的那条，左端是 `running_end + 1` 而不是这次发现的水位 + 1——
    /// 照着 `found` 里的时刻直接贴，就会把一条别的保存的时刻写在这一行上。
    #[test]
    fn a_window_time_is_only_attached_when_the_endpoint_matches() {
        let (scheduler, registry) = fresh();
        let first = scheduler.enqueue_live(&registry, &found(7997, 0, 10));
        let entry = registry.get(&first.info.task_id).unwrap();
        assert_eq!(
            (entry.start_sesno, entry.end_sesno),
            (Some(1), Some(10)),
            "第一条的两端就是这次发现的两端"
        );
        assert!(entry.start_sesno_time.is_some() && entry.end_sesno_time.is_some());

        // 冻结之后再触发：新行排在运行批次后面，左端是 11，而 `found` 手里的左端
        // 时刻描述的是 sesno 1 那条保存——端点对不上，这一格只能空着。
        scheduler.freeze_next(&registry).unwrap();
        let behind = scheduler.enqueue_live(&registry, &found(7997, 0, 15));
        let entry = registry.get(&behind.info.task_id).unwrap();
        assert_eq!((entry.start_sesno, entry.end_sesno), (Some(11), Some(15)));
        assert!(
            entry.start_sesno_time.is_none(),
            "左端是 11 而手里的时刻属于 sesno 1，不许贴上去"
        );
        assert!(
            entry.end_sesno_time.is_some(),
            "右端 15 与发现的右端一致，时刻照贴"
        );
    }

    fn node_origin(refno: &str) -> NodeOrigin {
        NodeOrigin {
            refno: refno.into(),
            requested_at: "2026-11-19T15:00:00+08:00".into(),
            prerequisites: vec![(1112, "db-prerequisite".into())],
        }
    }

    fn origin_in_detail(registry: &TaskRegistry, task_id: &str) -> serde_json::Value {
        registry
            .get(task_id)
            .and_then(|entry| entry.detail)
            .map(|detail| detail["origin"].clone())
            .unwrap_or_default()
    }

    /// Spec 041：标记打在这个库排着的行上，详情写出来源；第二次打不覆盖第一次；并入保留标记，详情重写时照带。
    #[test]
    fn a_node_tag_lands_on_the_queued_row_and_survives_a_merge() {
        let (scheduler, registry) = fresh();
        assert_eq!(
            scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535")),
            None,
            "没有排着的行就不打"
        );
        let first = scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        assert_eq!(origin_in_detail(&registry, &first.info.task_id), serde_json::Value::Null);
        assert_eq!(
            scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535")),
            Some(first.info.task_id.clone())
        );
        assert_eq!(
            origin_in_detail(&registry, &first.info.task_id),
            serde_json::json!({
                "kind": "node_generate",
                "refno": "24381/535",
                "requested_at": "2026-11-19T15:00:00+08:00",
            })
        );
        let detail = registry.get(&first.info.task_id).unwrap().detail.unwrap();
        assert_eq!(detail["intent"], "apply_window", "详情其余几格照旧");
        assert_eq!(detail["frozen_target_sesno"], 92);

        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/999"));
        assert_eq!(
            scheduler.node_origin_of(7997, false).map(|origin| origin.refno),
            Some("24381/535".to_owned()),
            "留第一次要的节点"
        );

        let merged = scheduler.enqueue_live(&registry, &found(7997, 0, 95));
        assert_eq!(merged.outcome, Enqueued::Merged);
        assert_eq!(merged.info.task_id, first.info.task_id);
        assert!(scheduler.node_origin_of(7997, false).is_some(), "并入保留标记");
        assert_eq!(
            origin_in_detail(&registry, &first.info.task_id)["refno"],
            "24381/535",
            "并入重写详情时来源一起写出"
        );
        assert_eq!(
            registry.get(&first.info.task_id).unwrap().detail.unwrap()["frozen_target_sesno"],
            95
        );
    }

    /// Spec 041：暂停时只放带标记的行与阶段早于它的行；同阶段没标记的等恢复。
    #[test]
    fn under_pause_only_tagged_rows_and_their_earlier_phases_dispatch() {
        let (scheduler, registry) = fresh();
        let catalogue = DiscoveredBatch {
            db_type: "CATA".into(),
            phase: DataPhase::Catalogue,
            ..found(1112, 0, 7)
        };
        scheduler.enqueue_live(&registry, &catalogue);
        scheduler.enqueue_live(&registry, &found(8000, 0, 40));
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.pause();
        assert!(scheduler.freeze_next(&registry).is_none(), "没有标记：一条不出队");
        assert!(!scheduler.node_rows_wait_under_pause());

        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535"));
        assert!(scheduler.node_rows_wait_under_pause());
        assert_eq!(
            scheduler.freeze_next(&registry).map(|job| job.dbnum),
            Some(1112),
            "阶段早于带标记行的元件库先走"
        );
        scheduler.finish(1112);
        assert_eq!(
            scheduler.freeze_next(&registry).map(|job| job.dbnum),
            Some(7997),
            "带标记的 7997 出队，排在它前面的 8000 不动"
        );
        assert!(scheduler.freeze_next(&registry).is_none(), "8000 等恢复");
        assert!(
            !scheduler.node_rows_wait_under_pause(),
            "带标记的行已在跑，不算在等"
        );
        assert_eq!(
            scheduler.node_origin_of(7997, true).map(|origin| origin.refno),
            Some("24381/535".to_owned()),
            "标记随冻结带到运行行"
        );

        scheduler.resume();
        assert_eq!(scheduler.freeze_next(&registry).map(|job| job.dbnum), Some(8000));
    }

    /// Spec 041：截断窗口补排的余量行从运行行继承标记，详情一并写出来源。
    #[test]
    fn the_window_remainder_inherits_the_running_rows_tag() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535"));
        scheduler.freeze_next(&registry).expect("running row");

        scheduler.inherit_node_origin(&registry, 7997);
        assert!(
            scheduler.snapshot().iter().all(|row| row.state == "running"),
            "没有余量行就不打"
        );

        // 这一段只提交到 50，余量 51..=92 排在运行行后面。
        scheduler.record_frozen_end(&registry, 7997, 50, None);
        let remainder = scheduler.enqueue_live(&registry, &found(7997, 50, 92));
        assert_eq!(remainder.outcome, Enqueued::BehindRunning);
        assert!(scheduler.node_origin_of(7997, false).is_none());
        scheduler.inherit_node_origin(&registry, 7997);
        assert_eq!(
            scheduler.node_origin_of(7997, false).map(|origin| origin.refno),
            Some("24381/535".to_owned())
        );
        assert_eq!(
            origin_in_detail(&registry, &remainder.info.task_id)["kind"],
            "node_generate"
        );
    }

    fn panel_row_of(rows: &[serde_json::Value], dbnum: u32) -> serde_json::Value {
        rows.iter()
            .find(|row| row["dbnum"] == dbnum)
            .cloned()
            .unwrap_or_default()
    }

    /// Spec 041 §6：队列表的「来源」一格。重扫发现的写巡检，真实触发并进来之后改写触发；重建行写谁排的；
    /// 节点带出优先，并写出节点号。
    #[test]
    fn queue_rows_say_where_they_came_from() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue(&registry, &found(8001, 0, 5), true);
        scheduler.enqueue(&registry, &found(8002, 0, 5), true);
        scheduler.enqueue_live(&registry, &found(8002, 0, 6));
        scheduler.enqueue_live(&registry, &found(8003, 0, 5));
        scheduler.enqueue_live(
            &registry,
            &DiscoveredBatch {
                reinit_requested: true,
                ..reinit_found(8004, 3, 5)
            },
        );
        scheduler.enqueue_live(&registry, &reinit_found(8005, 3, 5));
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535"));

        let rows = scheduler.panel_rows(&registry);
        assert_eq!(rows.len(), 6, "8002 的两次并成一行");
        let source = |dbnum: u32| panel_row_of(&rows, dbnum)["source"].clone();
        assert_eq!(source(8001), "rescan");
        assert_eq!(panel_row_of(&rows, 8001)["state"], "held");
        assert_eq!(source(8002), "trigger", "真实触发并进重扫行之后不再是巡检");
        assert_eq!(source(8003), "trigger");
        assert_eq!(source(8004), "manual");
        assert_eq!(source(8005), "rollback");
        assert_eq!(source(7997), "node_generate");
        assert_eq!(panel_row_of(&rows, 7997)["origin"], "node_generate");
        assert_eq!(panel_row_of(&rows, 7997)["origin_refno"], "24381/535");
        assert!(panel_row_of(&rows, 8003).get("origin").is_none());
    }

    /// Spec 041 S13：暂停时放行的排队行写明缘由——带标记的是节点带出，阶段早于它的是前置库；其余什么都不写
    /// （面板写「暂停中」）。没暂停就没有放行一说。
    #[test]
    fn under_pause_released_rows_say_why() {
        let (scheduler, registry) = fresh();
        let catalogue = DiscoveredBatch {
            db_type: "CATA".into(),
            phase: DataPhase::Catalogue,
            ..found(1112, 0, 7)
        };
        scheduler.enqueue_live(&registry, &catalogue);
        scheduler.enqueue_live(&registry, &found(8000, 0, 40));
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.tag_node_origin(&registry, 7997, node_origin("24381/535"));
        let rows = scheduler.panel_rows(&registry);
        assert!(rows.iter().all(|row| row.get("pause_release").is_none()));

        scheduler.pause();
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 1112)["pause_release"], "prerequisite");
        assert_eq!(panel_row_of(&rows, 7997)["pause_release"], "node_generate");
        assert!(panel_row_of(&rows, 8000).get("pause_release").is_none());

        // 暂停中放行出队并正在跑的行也照样标出缘由，面板「正在跑」卡片才能显示「暂停中放行」。
        let cat_job = scheduler.freeze_next(&registry).expect("prerequisite pops under pause");
        assert_eq!(cat_job.dbnum, 1112);
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 1112)["state"], "running");
        assert_eq!(panel_row_of(&rows, 1112)["pause_release"], "prerequisite");
        scheduler.finish(1112);

        let node_job = scheduler.freeze_next(&registry).expect("node_generate pops under pause");
        assert_eq!(node_job.dbnum, 7997);
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 7997)["state"], "running");
        assert_eq!(panel_row_of(&rows, 7997)["pause_release"], "node_generate");
        assert!(panel_row_of(&rows, 8000).get("pause_release").is_none());
    }

    /// ADR-107：暂停中 Meta 库的首载照样出队并写明 `essential`；同为 Meta 的增量窗口与设计库行照旧听暂停，
    /// 暂停标志不动。
    #[test]
    fn under_pause_meta_first_loads_still_go() {
        let (scheduler, registry) = fresh();
        let meta = |dbnum: u32, db_type: &str, applied: i32, latest: i32| DiscoveredBatch {
            db_type: db_type.into(),
            phase: DataPhase::Meta,
            ..found(dbnum, applied, latest)
        };
        scheduler.enqueue_live(&registry, &found(8000, 0, 40));
        scheduler.enqueue_live(&registry, &meta(8190, "COMM", 30, 31));
        scheduler.enqueue_live(&registry, &meta(8191, "SYST", 0, 1512));
        scheduler.pause();

        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 8191)["pause_release"], "essential");
        assert!(panel_row_of(&rows, 8190).get("pause_release").is_none());
        assert!(panel_row_of(&rows, 8000).get("pause_release").is_none());

        let job = scheduler
            .freeze_next(&registry)
            .expect("暂停中 Meta 首载照样出队");
        assert_eq!(job.dbnum, 8191);
        assert!(
            scheduler.freeze_next(&registry).is_none(),
            "Meta 的增量窗口与设计库行照旧听暂停"
        );
        assert!(scheduler.is_paused(), "暂停标志不动");
    }

    /// ADR-108：暂停中人工点名的 Meta 重新解析照样出队并写明 `manual_reinit`；回退检测排出来的 Meta 重建、
    /// 设计库的人工重新解析与 Meta 增量窗口照旧听暂停，暂停标志不动。
    #[test]
    fn under_pause_a_manual_meta_reinitialize_still_goes() {
        let (scheduler, registry) = fresh();
        let meta = |db_type: &str, batch: DiscoveredBatch| DiscoveredBatch {
            db_type: db_type.into(),
            phase: DataPhase::Meta,
            ..batch
        };
        let manual = |batch: DiscoveredBatch| DiscoveredBatch {
            reinit_requested: true,
            ..batch
        };
        scheduler.enqueue_live(&registry, &manual(reinit_found(7997, 0, 50)));
        scheduler.enqueue_live(&registry, &meta("COMM", found(8190, 30, 31)));
        scheduler.enqueue_live(&registry, &meta("DICT", reinit_found(8001, 0, 30)));
        scheduler.enqueue_live(&registry, &meta("SYST", manual(reinit_found(8191, 0, 1512))));
        scheduler.pause();

        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 8191)["pause_release"], "manual_reinit");
        for dbnum in [7997, 8190, 8001] {
            assert!(
                panel_row_of(&rows, dbnum).get("pause_release").is_none(),
                "{dbnum}"
            );
        }

        let job = scheduler
            .freeze_next(&registry)
            .expect("暂停中人工 Meta 重新解析照样出队");
        assert_eq!(job.dbnum, 8191);
        assert!(
            scheduler.freeze_next(&registry).is_none(),
            "设计库人工重新解析、Meta 回退重建与增量窗口照旧听暂停"
        );
        assert!(scheduler.is_paused(), "暂停标志不动");
    }

    /// ADR-110：启动那一轮重扫排出来的 Meta 行标成「启动必做」——挂起的放行，队列暂停时增量窗口也照样出队，都写明
    /// `startup`（带标记的首载也写它）。设计库的行不认这个标记，挂起与暂停照旧；进程不因此上弦；后来的重扫
    /// 并进来，标记与放行都还在。
    #[test]
    fn startup_essential_meta_rows_are_released_without_arming_the_process() {
        let (scheduler, registry) = fresh();
        scheduler.auto_work_armed.store(false, Ordering::SeqCst);
        let meta = |dbnum: u32, db_type: &str, applied: i32, latest: i32| DiscoveredBatch {
            db_type: db_type.into(),
            phase: DataPhase::Meta,
            ..found(dbnum, applied, latest)
        };
        // 重扫排出来的（hold = true）：一条 Meta 增量窗口、一条 Meta 首载、一条设计库。
        scheduler.enqueue(&registry, &meta(8191, "SYST", 1456, 1512), true);
        scheduler.enqueue(&registry, &meta(8190, "COMM", 0, 1), true);
        scheduler.enqueue(&registry, &found(8000, 0, 40), true);
        assert!(scheduler.freeze_next(&registry).is_none(), "没标之前三行都挂着");

        assert!(scheduler.mark_startup_essential(8191));
        assert!(scheduler.mark_startup_essential(8190));
        assert!(!scheduler.mark_startup_essential(8000), "设计库的行不认");
        assert!(!scheduler.mark_startup_essential(9999), "队里没有的库");
        assert!(!scheduler.is_auto_work_armed(), "启动必做不给进程上弦");

        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 8191)["state"], "queued");
        assert_eq!(panel_row_of(&rows, 8191)["startup_essential"], true);
        assert_eq!(panel_row_of(&rows, 8190)["startup_essential"], true);
        assert_eq!(panel_row_of(&rows, 8000)["state"], "held");
        assert!(panel_row_of(&rows, 8000).get("startup_essential").is_none());
        assert!(
            rows.iter().all(|row| row.get("pause_release").is_none()),
            "没暂停就没有放行一说"
        );

        // 后来的重扫又看到 SYST 长了一个会话：并进同一行，标记与放行都还在。
        scheduler.enqueue(&registry, &meta(8191, "SYST", 1456, 1513), true);
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 8191)["state"], "queued");
        assert_eq!(panel_row_of(&rows, 8191)["end_sesno"], 1513);
        assert_eq!(panel_row_of(&rows, 8191)["startup_essential"], true);

        scheduler.pause();
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 8191)["pause_release"], "startup");
        assert_eq!(
            panel_row_of(&rows, 8190)["pause_release"],
            "startup",
            "带标记的首载也写 startup：出队靠的是同一条规矩"
        );
        assert!(panel_row_of(&rows, 8000).get("pause_release").is_none());

        let first = scheduler
            .freeze_next(&registry)
            .expect("暂停中带「启动必做」的增量窗口照样出队");
        assert_eq!((first.dbnum, first.start_sesno, first.end_sesno), (8191, 1457, 1513));
        scheduler.finish(8191);
        let second = scheduler.freeze_next(&registry).expect("Meta 首载照样出队");
        assert_eq!(second.dbnum, 8190);
        scheduler.finish(8190);
        assert!(
            scheduler.freeze_next(&registry).is_none(),
            "设计库的行挂着，暂停也挡着"
        );
        assert!(scheduler.is_paused(), "暂停标志不动");
        assert!(!scheduler.is_auto_work_armed(), "跑完也没有上弦");
    }

    /// ADR-110：没带标记的 Meta 增量窗口（启动那一步出了结论以后才排的）照旧听暂停、听挂起，与这一轮之前一样。
    #[test]
    fn unmarked_meta_increments_still_obey_pause_and_hold() {
        let (scheduler, registry) = fresh();
        let comm = DiscoveredBatch {
            db_type: "COMM".into(),
            phase: DataPhase::Meta,
            ..found(8190, 30, 31)
        };
        scheduler.enqueue(&registry, &comm, true);
        assert_eq!(scheduler.snapshot()[0].state, "held");
        assert!(scheduler.freeze_next(&registry).is_none(), "挂起的增量窗口不出队");

        scheduler.enqueue_live(&registry, &comm);
        scheduler.pause();
        let rows = scheduler.panel_rows(&registry);
        assert!(panel_row_of(&rows, 8190).get("pause_release").is_none());
        assert!(panel_row_of(&rows, 8190).get("startup_essential").is_none());
        assert!(scheduler.freeze_next(&registry).is_none(), "暂停挡着");
        scheduler.resume();
        assert_eq!(
            scheduler.freeze_next(&registry).map(|job| job.dbnum),
            Some(8190),
            "恢复之后照常出队"
        );
    }

    #[test]
    fn startup_room_bypasses_pause_and_hold_for_design_only() {
        let (scheduler, registry) = fresh();
        scheduler.auto_work_armed.store(false, Ordering::SeqCst);
        scheduler.enqueue(&registry, &found(7997, 0, 50), true);
        scheduler.enqueue(&registry, &found(8000, 0, 40), true);
        assert!(scheduler.freeze_next(&registry).is_none());

        assert!(scheduler.mark_startup_room(7997));
        assert!(scheduler.has_queued_startup_room());
        assert!(scheduler.is_queued_startup_room(7997));
        assert!(!scheduler.is_queued_startup_room(8000));
        assert!(!scheduler.is_auto_work_armed());

        scheduler.pause();
        let rows = scheduler.panel_rows(&registry);
        assert_eq!(panel_row_of(&rows, 7997)["startup_room"], true);
        assert_eq!(panel_row_of(&rows, 7997)["pause_release"], "startup_room");
        assert!(panel_row_of(&rows, 8000).get("startup_room").is_none());

        let first = scheduler
            .freeze_next(&registry)
            .expect("暂停与 hold 下标记为 startup_room 的含房设计库照常出队");
        assert_eq!(first.dbnum, 7997);
        scheduler.finish(7997);
        assert!(!scheduler.has_queued_startup_room());
        assert!(scheduler.freeze_next(&registry).is_none(), "非含房设计库 8000 仍挂着");
    }

    /// Spec 041 §6：被阶段闸挡着的行在等谁——队里阶段更早、会自己往前走的行，加上协调器记着的更早阶段的
    /// 失败库；同阶段的、挂起的、没有库号的扫描期阻断都不算。
    #[test]
    fn a_blocked_row_names_what_it_waits_for() {
        use crate::data_interface::initialization_phase::PhaseBlocker;
        let batch = |dbnum: u32, phase: DataPhase, held: bool| DataBatch {
            dbnum,
            phase,
            epoch_id: 3,
            db_type: "DESI".into(),
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            start_sesno: 1,
            end_sesno: 2,
            previous_observed_sesno: 0,
            state: BatchState::Queued,
            held,
            reinit_requested: false,
            startup_essential: false,
            startup_room: false,
        };
        let queue = vec![
            batch(8191, DataPhase::Meta, false),
            batch(1112, DataPhase::Catalogue, false),
            batch(1113, DataPhase::Catalogue, true),
            batch(8000, DataPhase::Design, false),
            batch(7997, DataPhase::Design, false),
        ];
        let failed = PhaseBlocker {
            dbnum: Some(1114),
            ..PhaseBlocker::new(DataPhase::Catalogue, "dbnum=1114 失败")
        };
        let scan = PhaseBlocker::new(DataPhase::Catalogue, "目录不可读");
        assert_eq!(
            waiting_on(&queue, &queue[4], &[failed.clone(), scan]),
            vec![1112, 1114, 8191]
        );
        assert_eq!(waiting_on(&queue, &queue[1], &[failed]), vec![8191]);
        assert!(waiting_on(&queue, &queue[0], &[]).is_empty());
    }

    /// Spec 041 T406：在跑的行并上任务行的进度格子；排着的行没有这些格子（不写 `null`），来源照写。
    /// Spec 043 起多一格目录依赖。
    #[test]
    fn panel_rows_carry_the_task_progress_cells() {
        let (scheduler, registry) = fresh();
        scheduler.enqueue_live(&registry, &found(7997, 0, 92));
        scheduler.enqueue_live(&registry, &found(8000, 0, 40));
        let job = scheduler.freeze_next(&registry).expect("running row");
        registry.set_stage(&job.task_id, "ingest_and_generate");
        registry.set_data_progress(&job.task_id, 1200, Some(5000));
        registry.set_dependency_write_progress(&job.task_id, 7, 68);
        registry.set_unit_totals(&job.task_id, 40);
        registry.set_units_done(&job.task_id, 12);
        registry.set_units_failed(&job.task_id, 1);

        let rows = scheduler.panel_rows(&registry);
        assert_eq!(rows.len(), 2);
        let running = panel_row_of(&rows, job.dbnum);
        assert_eq!(running["state"], "running");
        assert_eq!(running["task_id"], job.task_id.as_str());
        assert_eq!(running["stage"], "ingest_and_generate");
        assert!(running["started_at"].is_string(), "{running}");
        assert_eq!(
            running["data_progress"],
            serde_json::json!({ "done": 1200, "total": 5000, "unit": "elements" })
        );
        assert_eq!(
            running["dependency_write_progress"],
            serde_json::json!({ "done": 7, "total": 68, "unit": "transactions" })
        );
        assert_eq!(running["units_done"], 12);
        assert_eq!(running["total_units"], 40);
        assert_eq!(running["units_failed"], 1);
        assert_eq!(running["source"], "trigger");

        let queued = panel_row_of(&rows, if job.dbnum == 7997 { 8000 } else { 7997 });
        assert_eq!(queued["state"], "queued");
        assert_eq!(queued["source"], "trigger");
        for absent in [
            "stage",
            "started_at",
            "data_progress",
            "dependency_write_progress",
            "units_done",
            "total_units",
            "units_failed",
            "origin",
            "startup_essential",
            "startup_room",
            "pause_release",
            "waiting_on",
            "waiting_on_link",
        ] {
            assert!(queued.get(absent).is_none(), "{absent}: {queued}");
        }
    }

    fn file_of(dbnum: u32) -> BatchFile {
        BatchFile {
            project: "P".into(),
            dbnum,
            db_type: "DESI".into(),
            path: PathBuf::from(format!("D:/proj/db{dbnum}")),
            file_name: format!("db{dbnum}"),
        }
    }

    /// 与 [`found`] 同一约定的窗口：基线拿水位顶替，时刻按会话号编。
    fn window_of(applied: i32, latest: i32) -> BatchWindow {
        let at = |sesno: i32| Some(format!("2026-08-07T10:{:02}:00+08:00", sesno % 60));
        BatchWindow {
            applied_sesno: applied,
            file_latest_sesno: latest,
            previous_observed_sesno: applied,
            first_pending_sesno_time: at(applied + 1),
            file_latest_sesno_time: at(latest),
        }
    }

    fn frozen_job() -> FrozenBatch {
        FrozenBatch {
            task_id: "task-1".into(),
            project: "P".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 7,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            path: PathBuf::from("D:/proj/db8000"),
            file_name: "db8000".into(),
            start_sesno: 40,
            end_sesno: 90,
            previous_observed_sesno: 39,
            frozen_source_token: Some("round-token".into()),
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: BTreeMap::new(),
        }
    }

    /// 队列行按意图造：每种意图造出来的行，十七个字段逐个对上（[`found`] 是一份写全了的行）。
    /// 开窗：调用方给的身份与窗口原样落位，没有模型起点，章是 0，阶段按库类型定。
    #[test]
    fn an_apply_window_row_is_the_observed_window_in_the_phase_of_its_db_type() {
        assert_eq!(
            DiscoveredBatch::apply_window(file_of(8000), window_of(40, 43)),
            found(8000, 40, 43)
        );
        let phase_of = |db_type: &str| {
            let file = BatchFile {
                db_type: db_type.into(),
                ..file_of(8191)
            };
            DiscoveredBatch::apply_window(file, window_of(0, 5)).phase
        };
        assert_eq!(phase_of("SYST"), DataPhase::Meta);
        assert_eq!(phase_of("CATA"), DataPhase::Catalogue);
        assert_eq!(phase_of("DESI"), DataPhase::Design);
    }

    /// 重建：模型从 0 起，带着是谁要求的；窗口照调用方给的排。
    #[test]
    fn a_reinitialize_row_starts_the_model_at_zero_and_says_who_asked() {
        let expected = |requested_by_user: bool| DiscoveredBatch {
            intent: BatchIntent::Reinitialize,
            model_start_sesno: Some(0),
            reinit_requested: requested_by_user,
            ..found(8000, 0, 43)
        };
        assert_eq!(
            DiscoveredBatch::reinitialize(
                file_of(8000),
                window_of(0, 43),
                ReinitTrigger::RequestedByUser,
            ),
            expected(true),
            "人工重新解析"
        );
        assert_eq!(
            DiscoveredBatch::reinitialize(file_of(8000), window_of(0, 43), ReinitTrigger::Detected),
            expected(false),
            "回退检出、冻结源被替换"
        );
    }

    /// 写到一半的任务恢复成整库重建：水位照登记行，右端取标记的目标与水位里较大的一个，并入基线
    /// 就是水位，两端不带时刻，也不带模型起点。
    #[test]
    fn an_interrupted_write_recovery_row_keeps_the_watermark_and_has_no_model_start() {
        let marker = |end_sesno: i32| WriteState {
            dbnum: 8000,
            status: write_state::STATUS_WRITING.into(),
            start_sesno: 40,
            end_sesno,
            intent: write_state::WriteIntent::ApplyWindow,
            started_at: None,
            finished_at: None,
        };
        let expected = |latest: i32| DiscoveredBatch {
            intent: BatchIntent::Reinitialize,
            first_pending_sesno_time: None,
            file_latest_sesno_time: None,
            ..found(8000, 40, latest)
        };
        assert_eq!(
            DiscoveredBatch::recover_interrupted_write(file_of(8000), 40, &marker(43)),
            expected(43)
        );
        assert_eq!(
            DiscoveredBatch::recover_interrupted_write(file_of(8000), 40, &marker(12)),
            expected(40),
            "标记的目标比水位还低时，右端取水位"
        );
    }

    /// 续跑：身份、意图、模型起点、章与阶段、人工标记、名单与落款都沿用冻结批次；左端是刚提交的
    /// 水位，并入基线沿用冻结那份，两端不带时刻。
    #[test]
    fn a_remainder_row_continues_the_frozen_batch_from_the_committed_watermark() {
        let job = FrozenBatch {
            db_type: "SYST".into(),
            phase: DataPhase::Meta,
            intent: BatchIntent::Reinitialize,
            model_start_sesno: Some(0),
            reinit_requested: true,
            regen_roots: vec![regen("24384/5", "EQUI")],
            catalogue_stamps: BTreeMap::from([(7000, 13)]),
            ..frozen_job()
        };
        assert_eq!(
            DiscoveredBatch::remainder_of(&job, 60, 90),
            DiscoveredBatch {
                project: "P".into(),
                dbnum: 8000,
                db_type: "SYST".into(),
                phase: DataPhase::Meta,
                epoch_id: 7,
                intent: BatchIntent::Reinitialize,
                model_start_sesno: Some(0),
                path: PathBuf::from("D:/proj/db8000"),
                file_name: "db8000".into(),
                applied_sesno: 60,
                file_latest_sesno: 90,
                previous_observed_sesno: 39,
                first_pending_sesno_time: None,
                file_latest_sesno_time: None,
                reinit_requested: true,
                regen_roots: vec![regen("24384/5", "EQUI")],
                catalogue_stamps: BTreeMap::from([(7000, 13)]),
            }
        );
    }

    /// 只补模型的三种行都排在 Design 阶段，靠模型起点区分：追平从模型水位起，整库重排从 0 起，
    /// 只带名单的起点等于右端。
    #[test]
    fn model_only_rows_differ_only_in_where_the_model_starts() {
        let time = || Some("2026-08-07T10:40:00+08:00".to_string());
        let pinned = |model_start_sesno: i32| DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(model_start_sesno),
            first_pending_sesno_time: None,
            file_latest_sesno_time: time(),
            ..found(8000, 40, 40)
        };
        assert_eq!(
            DiscoveredBatch::model_catch_up(file_of(8000), 30, BatchWindow::pinned(40, time())),
            pinned(30),
            "追平"
        );
        assert_eq!(
            DiscoveredBatch::whole_library_rebuild(file_of(8000), 40, time()),
            pinned(0),
            "整库重排"
        );
        let roots = vec![regen("24384/26229", "BRAN")];
        let stamps = BTreeMap::from([(7000, 13)]);
        assert_eq!(
            DiscoveredBatch::roots_only(file_of(8000), 40, time(), roots.clone(), stamps.clone()),
            DiscoveredBatch {
                regen_roots: roots,
                catalogue_stamps: stamps,
                ..pinned(40)
            },
            "只带名单"
        );

        // 库类型不是设计库也照排 Design：只补模型的活都在这个阶段。
        let cata = BatchFile {
            db_type: "CATA".into(),
            ..file_of(7000)
        };
        assert_eq!(
            DiscoveredBatch::whole_library_rebuild(cata, 40, time()).phase,
            DataPhase::Design
        );

        // 启动时含房设计库的追平带着真实观察到的窗口，三个会话号不钉在一处。
        assert_eq!(
            DiscoveredBatch::model_catch_up(file_of(8000), 30, window_of(40, 43)),
            DiscoveredBatch {
                intent: BatchIntent::ModelOnly,
                model_start_sesno: Some(30),
                ..found(8000, 40, 43)
            }
        );
    }

    /// 两个改口：点名阶段只动阶段；接在运行中的任务后面只动章与阶段。
    #[test]
    fn in_phase_and_behind_change_nothing_but_the_phase_and_the_epoch() {
        let syst = BatchFile {
            db_type: "SYST".into(),
            ..file_of(8191)
        };
        let plain = DiscoveredBatch::apply_window(syst, window_of(0, 5));
        assert_eq!(plain.phase, DataPhase::Meta);
        assert_eq!(
            plain.clone().in_phase(DataPhase::Design),
            DiscoveredBatch {
                phase: DataPhase::Design,
                ..plain.clone()
            }
        );
        let job = FrozenBatch {
            phase: DataPhase::Catalogue,
            ..frozen_job()
        };
        assert_eq!(
            plain.clone().behind(&job),
            DiscoveredBatch {
                phase: DataPhase::Catalogue,
                epoch_id: 7,
                ..plain
            }
        );
    }

    /// 整库重排冻结以后要认得回来：起点为 0 / 缺席的 ModelOnly 才是；别的意图起点是 0 也不算。
    #[test]
    fn a_whole_library_rebuild_is_recognized_after_freezing() {
        let (scheduler, registry) = fresh();
        let time = Some("2026-08-07T10:40:00+08:00".to_string());
        let row = DiscoveredBatch::whole_library_rebuild(file_of(8000), 40, time);
        assert_eq!(
            scheduler.enqueue_live(&registry, &row).outcome,
            Enqueued::New
        );
        let frozen = scheduler.freeze_next(&registry).expect("整库重排排上了");
        assert!(frozen.is_whole_library_rebuild());

        let model_only = |model_start_sesno: Option<i32>| FrozenBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno,
            ..frozen_job()
        };
        assert!(model_only(Some(0)).is_whole_library_rebuild());
        assert!(
            model_only(None).is_whole_library_rebuild(),
            "起点缺席按从没追平过算"
        );
        assert!(!model_only(Some(30)).is_whole_library_rebuild(), "追平");
        let reinit = FrozenBatch {
            intent: BatchIntent::Reinitialize,
            model_start_sesno: Some(0),
            ..frozen_job()
        };
        assert!(
            !reinit.is_whole_library_rebuild(),
            "重建的起点也是 0，但它不是只补模型"
        );
    }
}
