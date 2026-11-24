//! 进程级任务注册表：队列与任务的 UI 视图（ADR-011 §3 / §11）。
//!
//! 从 `web_service::tasks` 搬到 feature 无关层：`web_service` 整个在
//! `http_api` 门后，而合流后的队列消费者（单 worker）不分编译形态都要写
//! 任务状态——队列真身只能有一份，不能随 feature 分叉（rollout 第九节第 4 条）。
//!
//! durable 语义由应用/模型水位与写入状态承担；本表仅内存、重启即清空，
//! 数据批次由 `init_watcher` 重扫水位重建，整库即时模型任务则由调用方重新发起。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use chrono::{DateTime, Local};
use indexmap::IndexMap;
use serde::Serialize;

/// 一个数据批次（dbnum × 会话区间）的任务行。
pub const TASK_KIND_DATA_BATCH: &str = "data_batch";
/// 历史模型 drain kind；pending 表退役后不再创建新行，常量仅供兼容既有事件/测试。
pub const TASK_KIND_MODEL_DRAIN: &str = "model_drain";
/// 人工触发的指定 dbnum 全量模型重建。
pub const TASK_KIND_MODEL_REBUILD: &str = "model_rebuild";
/// 读透 / memory-routed 库的整库即时生成；以进程内投影为准，不进数据批次队列、不盖水位
/// （外部持久层下产物照样经写后台落库，见 `model_read_route` 模块文档）。
pub const TASK_KIND_DBNUM_MODEL_ENSURE: &str = "dbnum_model_ensure";
/// A read-only source session rebuilt into the dedicated historical kv-mem.
pub const TASK_KIND_MODEL_HISTORY: &str = "model_history";
/// 整库房间重算（`recompute_dbnum_room_edges_now`：启动对齐 / 「重新生成房间」逐库那一轮）。
/// 它不是退役的 `room_recalc`（下注）：那是随每批数据走的「房间轮」，这是一次性、按库的整库重写，
/// 此前只在 stdout 有一行「整库房间重算完成」，增量记录页看不到（计划 2026-10-24 W6）。
pub const TASK_KIND_ROOM_REBUILD: &str = "room_rebuild";
/// 页面发起的一次 RVM 对拍：本程序生成、E3D TTY 导出、再比对。只读，不进增量账本。
pub const TASK_KIND_RVM_CHECK: &str = "rvm_check";
/// 显示用粗网格回填（ADR-096，`POST /api/v1/mesh-lod1/backfill`）：按库枚举交付单元根、只写 `lod1-v1/`。
pub const TASK_KIND_MESH_LOD1_BACKFILL: &str = "mesh_lod1_backfill";
/// 分组写侧（GPWL / GPSET / GPITEM）：把一批 `GroupWriteOp` 落到真库。
pub const TASK_KIND_GROUP_WRITE: &str = "group_write";
// 房间轮那一种 kind（`room_recalc`）随房间流程退役（ADR-073 D1 / W1）：房间归属随每个
// 生成根在数据批次任务里算完写完，没有独立的房间任务行；`GET /tasks?kind=room_recalc`
// 从此恒回空列表（spec §4.7.2）。

/// 分层保留的兜底上限（ADR-011 §11 + rollout 第九节第 8 条）：
/// 首轮放宽 `manual_db_nums` 后 287 条排队 + 287 条终态就要 ≥574，
/// 200 差了一个量级；1000 = 574 打底 + 全局最近终态的余量。
const MAX_TASKS: usize = 1000;

/// 分步账的环形上限（ISSUE-025 §一）。正常批次十来个阶段远用不满；能用满的是
/// 阶段来回横跳的病态现场，而那正是最需要「最近脚印」的时候——所以挤掉最老的、
/// 保留最新的，并把挤掉的条数记在 [`TaskEntry::steps_dropped`] 里（「悄悄丢比
/// 丢本身更糟」，沿用 `debug_scope` 环形缓存那条口径）。
const MAX_TASK_STEPS: usize = 32;

/// 分步账的一行：一个阶段从进入到被替换（或任务收尾）的结算。
///
/// 阶段行原本全是 `println!`，一个字都不进 JSONL——于是「死在收集」与「收集正常、
/// 跑了 40 分钟之后写回才死」在失败记录里长得一模一样（ISSUE-025 §一）。这一行
/// 就是那条阶段行的落盘形态：`at` 是进入时刻，`ms` 是这一步占用的时长。
#[derive(Debug, Clone, Serialize)]
pub struct TaskStep {
    /// 阶段的稳定英文值（与 `current_stage` 同一本字典，面板同一份 `STAGE` 翻译）。
    pub name: String,
    /// 进入该阶段的时刻（RFC3339）。
    pub at: String,
    /// 该阶段占用的毫秒数。进入时刻解析不动（不该发生）时记 0 而不是丢整步——
    /// 「耗时未知」至少还答得出「走到了哪一步」，步骤缺席连这个都答不了。
    pub ms: u64,
    /// 这一步是不是正常走完了。换阶段结算的恒为 `true`（任务走过去了）；
    /// 终态结算的按终态定，见 [`TaskRegistry::finish`]。
    pub ok: bool,
}

/// `steps_dropped` 为 0 时不序列化：账是全的，这一格没话要说。
fn step_count_is_zero(count: &u64) -> bool {
    *count == 0
}

/// 任务状态机：`queued -> running -> succeeded | partial | failed`；冻结重扫完全覆盖
/// 后继行时，该后继按 ADR-011 §5 直接 `queued -> succeeded`（`absorbed_by_running`）。
///
/// `queued` 随 ADR-011 §3 引入——数据批次在队列里排队时就要有一行可看。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Succeeded,
    Partial,
    /// 初始化门或数据优先级在本页中途关闭；未执行的持久行原样保留。
    Yielded,
    Failed,
}

impl TaskState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Yielded => "yielded",
            Self::Failed => "failed",
        }
    }

    /// 终态才可被容量剔除；queued / running 永不剔除（ADR-011 §11）。
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Partial | Self::Yielded | Self::Failed
        )
    }
}

/// 数据段的入库进度（spec 041 FR-060）：已确认写进库的条数 / 冻结点那一刻要写的条数。
///
/// `total = None` = 分母还没有（索引没读完），界面只写已存多少、不画百分比。`unit` 写明数的是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DataProgress {
    pub done: u64,
    pub total: Option<u64>,
    pub unit: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskEntry {
    pub task_id: String,
    pub kind: &'static str,
    pub state: TaskState,
    pub project: String,
    /// 入队时刻。合流后它的语义不再是开跑时刻——「已排」与「已用」是两个起点
    /// （rollout 第二节第 2 项），开跑时刻见 [`Self::started_at`]。
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 数据批次的库号（ADR-011 §3：队列行必须自带，它是排序键也是合并键）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dbnum: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_type: Option<String>,
    /// 会话区间左端（入队时的水位 + 1）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_sesno: Option<i32>,
    /// 会话区间右端。排队中会被后来的触发推高（并入会话），冻结后不再变。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_sesno: Option<i32>,
    /// 区间左端那条保存在 E3D 里的写入时刻（RFC3339，ADR-020 第 2 项那把尺子）。
    ///
    /// 界面的「保存窗口」列显示的是这一对时刻而不是 sesno（plant-ui ADR-0019）；
    /// 序号仍是执行边界，时刻只是显示代理。读不到 → `None` → 那一格**留空**，
    /// 不许回落成 sesno，也不许拿挂钟时刻顶替。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sesno_time: Option<String>,
    /// 区间右端那条保存的写入时刻。
    ///
    /// **它必须与 `end_sesno` 同生共死**：排队中被并入推高右端时一起刷新，冻结点重扫
    /// 定下真实上界时一起改写。只推序号不刷时刻的话，窗口会停在入队观察到的那一刻——
    /// 并入得越多，界面上这个时刻越骗人。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sesno_time: Option<String>,
    /// 阶段二进度：本批次已生成的交付单元数（口径按数据批次，ADR-0007 迁移）。
    /// 房间轮任务复用同一对字段记 done/total。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_done: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_units: Option<u32>,
    /// `units_done` 里失败的那一部分（spec 041）：初始化的模型段边跑边报「成 / 败」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_failed: Option<u32>,
    /// 数据段的入库进度（spec 041）；只有整库解析保存那一路写。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_progress: Option<DataProgress>,
    /// 目录依赖一段的写入进度（spec 043 FR-041）：已写成的事务笔数 / 渲完时定下的总笔数，单位 `transactions`。
    /// 总数定下之前不写；不算进 [`Self::data_progress`]。闭包解析到哪了是另一组格子（`dependency_refnos_*`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_write_progress: Option<DataProgress>,
    /// 该任务累计广播过的进度事件数（重连后前端用于对齐，见 spec §5.4）。
    pub events_seen: u64,
    /// 当前执行子阶段。数据批次使用稳定英文值，供 `/tasks` 与 `/health` 对账。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_last_progress_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_dbnum: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_refnos_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_refnos_parsed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_refnos_missing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stall_deadline: Option<String>,
    /// kind 专属的详情（如房间轮的 `{panels, elements, dead_letters}`，
    /// ADR-011 §10）；建行时写入，与终态 `result` 互不替代。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    /// 终态结果 JSON；queued / running 时为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// 有界分步账（ISSUE-025 §一）：每次阶段切换结算上一步，`finish` 结算最后
    /// 一步。`current_stage` 只说得出「现在在哪」，这本账说得出「一路怎么走的、
    /// 哪一步慢」——失败记录落盘时原样带走（`batch_failure_log`）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<TaskStep>,
    /// 被 [`MAX_TASK_STEPS`] 挤掉的更早步数；0 = 账是全的。
    #[serde(skip_serializing_if = "step_count_is_zero")]
    pub steps_dropped: u64,
    /// 补排链（增量记录页，计划 2026-10-24 W2）：本行是没收口的失败批次时，重新覆盖了它的窗口的
    /// 那条后继数据批次。只在服务端自己把后继排进来 / 扩窗时写（[`TaskRegistry::link_supersession`]），
    /// 不按时间猜；`None` = 还没有后继，或本行根本不是没收口的失败批次。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// 反向：本行入队 / 扩窗时覆盖掉的失败批次（认领序）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// 元素级变化清单的条数（计划 2026-10-24 W3）：数据窗口落地时由 `task_change_list::attach_to_task` 写，清单本身走
    /// `GET /tasks/{id}/changes`。`None` = 没有清单（非数据批次 / 非 DESI / 崩溃回放 / 老版本），客户端不画入口。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes_total: Option<u32>,
}

impl TaskEntry {
    /// 一行空白任务：只有身份与入队时刻，其余全缺席。新增 kind 的建行从它起改几个字段，
    /// 不再把三十行全字段字面量再抄一遍。
    pub(crate) fn blank(task_id: &str, kind: &'static str, project: &str) -> TaskEntry {
        TaskEntry {
            task_id: task_id.to_string(),
            kind,
            state: TaskState::Queued,
            project: project.to_string(),
            created_at: Local::now().to_rfc3339(),
            started_at: None,
            finished_at: None,
            dbnum: None,
            db_type: None,
            start_sesno: None,
            end_sesno: None,
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: None,
            total_units: None,
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: None,
            stage_started_at: None,
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: None,
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        }
    }

    /// 数据窗口有没有应用进库（`result.batch.status == "applied"`）。失败批次里只有**没应用**的
    /// 才会被下一窗重新覆盖——水位没推进，下一窗必然从同一个起点重来（`batch_worker::batch_failure_blocks_data_phase`
    /// 同一条判据）。
    fn data_applied(&self) -> bool {
        self.result
            .as_ref()
            .and_then(|result| result.get("batch"))
            .and_then(|batch| batch.get("status"))
            .and_then(serde_json::Value::as_str)
            == Some("applied")
    }
}

/// `(kind, dbnum)` 原子 single-flight 的准入结果。
///
/// 调用方只有拿到 `Created` 才能启动 worker；`Existing` 必须复用同一任务的固定
/// `total_units` 与进度，不能在注册表锁外再做一次「先查后插」。
#[derive(Debug, Clone)]
pub enum DbnumModelEnsureAdmission {
    Created(TaskEntry),
    Existing(TaskEntry),
}

/// 把当前阶段结算成一步账。任务还没报过阶段时什么都不记。
///
/// 独立函数而不是 `TaskRegistry` 的方法：调用点都已持有 `entries()` 锁内的
/// `&mut TaskEntry`，方法形态会撞二次取锁。
fn settle_step(entry: &mut TaskEntry, now: DateTime<Local>, ok: bool) {
    let Some(name) = entry.current_stage.clone() else {
        return;
    };
    let Some(at) = entry.stage_started_at.clone() else {
        return;
    };
    let ms = DateTime::parse_from_rfc3339(&at)
        .ok()
        .and_then(|started| {
            now.signed_duration_since(started)
                .num_milliseconds()
                .try_into()
                .ok()
        })
        .unwrap_or(0);
    if entry.steps.len() >= MAX_TASK_STEPS {
        entry.steps.remove(0);
        entry.steps_dropped += 1;
    }
    entry.steps.push(TaskStep { name, at, ms, ok });
}

/// 模型消费页认领时发到 WS `tasks` 主题的 `task_started` 载荷。
///
/// 比数据批次那条（`{task_id, kind, project}`）多带 `total_units`（本页认领的根数）与
/// `detail`（认领时的 `epoch_id / queue_total / roots[] / root_samples_truncated`，
/// `roots[].target_refno` 为 `a/b`）：浏览器端据 `roots` 就能在收口前把「正在重算的根」
/// 标出来，而不必再回 `GET /tasks/{id}`。`roots` 只是样本（`model_update_pending` 建行
/// 时最多放 10 条，其余计入 `root_samples_truncated`），与 REST 任务详情里的同一份。
#[cfg(feature = "http_api")]
fn model_drain_started_payload(
    task_id: &str,
    project: &str,
    total: u32,
    detail: &serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "task_id": task_id,
        "kind": TASK_KIND_MODEL_DRAIN,
        "project": project,
        "total_units": total,
        "detail": detail,
    })
}

/// 模型消费页收口时的 `task_finished` 载荷。
///
/// 数据批次的 `task_finished` 只有 `{task_id, state, result}`；这里另带 `kind`、`project`
/// 与收口时刻的 `detail`——客户端要拿 `detail.roots[].target_refno` 与自己已加载的
/// 生成根求交，决定重载哪几根，缺了 `kind` 它连「这是不是一页模型消化」都分不出来，
/// 只能对任何 `task_finished` 都去 REST 对齐一遍。`result` 即 `finish_model_drain_task`
/// 交上来的 `{completed, failed, unstarted, claimed_epoch, current_epoch, yield_reason, failures}`。
#[cfg(feature = "http_api")]
fn model_drain_finished_payload(entry: &TaskEntry) -> serde_json::Value {
    serde_json::json!({
        "task_id": entry.task_id,
        "kind": entry.kind,
        "project": entry.project,
        "state": entry.state.as_str(),
        "result": entry.result.clone().unwrap_or(serde_json::Value::Null),
        "detail": entry.detail.clone().unwrap_or(serde_json::Value::Null),
    })
}

/// 进程启动时刻（RFC3339）。`ensure_batch_worker` 启动时触发初始化，因此它
/// 锚定的是服务真正起来的时间，而不是第一次被问到的时间——「队列已重建，
/// 排队时长从重启起算」那句话靠它才说得出来（ADR-011 §4）。
/// 收口行进落盘账本（[`super::task_history_log`]）。单测里不写：`cargo test` 不该往仓库的 `logs/`
/// 里塞假任务，那份文件是真服务重启后要预热回来的。
fn record_history(entry: &TaskEntry) {
    if cfg!(test) {
        return;
    }
    super::task_history_log::TaskHistory::global().record(entry);
}

static PROCESS_STARTED_AT: OnceLock<String> = OnceLock::new();

pub fn process_started_at() -> &'static str {
    PROCESS_STARTED_AT.get_or_init(|| Local::now().to_rfc3339())
}

/// 插入序即时间序的注册表。
///
/// 容量剔除按三条规则（ADR-011 §11），顺序即优先级：
/// 1. queued 与 running 永不剔除；
/// 2. 每个 dbnum 保留最近一条终态（先剔「同 dbnum 有更新终态」的旧终态）；
/// 3. 剩余容量给全局最近若干条（最老的终态先走）。
#[derive(Default)]
pub struct TaskRegistry {
    inner: Mutex<IndexMap<String, TaskEntry>>,
}

static REGISTRY: OnceLock<TaskRegistry> = OnceLock::new();

/// 任务序号，进程内单调递增。
///
/// 曾经的后缀是 `rand::random::<u16>()`，而时间戳只到秒——`init_watcher` 的重扫
/// 在一个紧循环里逐个 dbnum 建行，整批都落在同一秒。放宽 `manual_db_nums` 后有
/// 287 个库要排队（rollout 六之二实测），16 位随机在 287 条下的生日碰撞概率约
/// 47%；而 `insert_entry` 是按 task_id 覆盖的，撞上就是一整行任务凭空消失、
/// 两个库的进度打在同一行上。序号把这个概率问题变成不可能。
static NEXT_TASK_SEQ: AtomicU64 = AtomicU64::new(0);

impl TaskRegistry {
    /// 进程级单例：worker（feature 无关）与 web_service（`http_api` 门内）
    /// 共用同一份，队列真身不随编译形态分叉。
    pub fn global() -> &'static TaskRegistry {
        REGISTRY.get_or_init(TaskRegistry::default)
    }

    /// 取表锁，并从中毒中恢复。
    ///
    /// 注册表只是一份 UI 视图，durable 语义在水位与 `model_update_pending` 表上。
    /// 持锁者 panic 之后让每一次后续访问都跟着 panic，会把「一个批次挂了」放大成
    /// 「队列面板、看门狗入队、HTTP 全线瘫痪」，而 `/health` 还在报 ok。中毒的
    /// 数据最坏是某一行状态没更新完，远好过连坐。
    fn entries(&self) -> MutexGuard<'_, IndexMap<String, TaskEntry>> {
        self.inner.lock().unwrap_or_else(|poisoned| {
            log::error!("任务注册表锁曾因 panic 中毒，已恢复继续使用");
            poisoned.into_inner()
        })
    }

    pub fn new_task_id(prefix: &str) -> String {
        format!(
            "{}-{}-{:06}",
            prefix,
            Local::now().format("%Y%m%d-%H%M%S"),
            NEXT_TASK_SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// 新排一条数据批次（state = queued）。返回该行 task_id。
    ///
    /// 两个时刻参数各自紧跟自己的 sesno：类型不同，写反了编译期就挡住。
    pub fn insert_queued_batch(
        &self,
        task_id: &str,
        project: &str,
        dbnum: u32,
        db_type: &str,
        start_sesno: i32,
        start_sesno_time: Option<String>,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) {
        self.insert_entry(TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_DATA_BATCH,
            state: TaskState::Queued,
            project: project.to_string(),
            created_at: Local::now().to_rfc3339(),
            started_at: None,
            finished_at: None,
            dbnum: Some(dbnum),
            db_type: Some(db_type.to_string()),
            start_sesno: Some(start_sesno),
            end_sesno: Some(end_sesno),
            start_sesno_time,
            end_sesno_time,
            units_done: None,
            total_units: None,
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: None,
            stage_started_at: None,
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: None,
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        });
    }

    /// 建一条模型消费页。它不是第二份队列：重启恢复只看 durable pending，
    /// TaskRegistry 仅把本次认领的 epoch、来源与根暴露给 REST/Python/Plant UI。
    ///
    /// 同时把这一行镜像成 WS `tasks` 主题的 `task_started`（见 [`model_drain_started_payload`]）。
    /// 数据批次的两条事件发在 `batch_worker` 的调用点上；模型消费页的认领与收口却全部
    /// 只经过本方法与 [`Self::finish`] 这两个口（`model_update_pending::DrainPageProgress`
    /// 的 claim 与 `finish_model_drain_task`），所以镜像就钉在行的旁边——浏览器端
    /// （plant3d-web 的模型变更同步）此前只能 15 s 轮询 `GET /tasks?kind=model_drain`
    /// 对齐，因为 drain 一页收口在 WS 上一声不响。
    pub fn insert_running_model_drain(
        &self,
        task_id: &str,
        project: &str,
        total: u32,
        detail: serde_json::Value,
    ) {
        #[cfg(feature = "http_api")]
        let started_payload = model_drain_started_payload(task_id, project, total, &detail);
        let now = Local::now().to_rfc3339();
        self.insert_entry(TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_MODEL_DRAIN,
            state: TaskState::Running,
            project: project.to_string(),
            created_at: now.clone(),
            started_at: Some(now),
            finished_at: None,
            dbnum: None,
            db_type: None,
            start_sesno: None,
            end_sesno: None,
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: Some(0),
            total_units: Some(total),
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: None,
            stage_started_at: None,
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: Some(detail),
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        });
        #[cfg(feature = "http_api")]
        crate::web_service::events::publish(
            crate::web_service::events::Topic::Tasks,
            "task_started",
            Some(task_id.to_string()),
            started_payload,
        );
    }

    pub fn insert_running_model_rebuild(
        &self,
        task_id: &str,
        project: &str,
        dbnum: u32,
        total: u32,
        detail: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        self.insert_entry(TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_MODEL_REBUILD,
            state: TaskState::Running,
            project: project.to_string(),
            created_at: now.clone(),
            started_at: Some(now),
            finished_at: None,
            dbnum: Some(dbnum),
            db_type: Some("DESI".to_string()),
            start_sesno: None,
            end_sesno: None,
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: Some(0),
            total_units: Some(total),
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: Some("coverage_scan".to_string()),
            stage_started_at: Some(Local::now().to_rfc3339()),
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: Some(detail),
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        });
    }

    /// 建一条整库房间重算行（state = running）。`detail` 带 `scope` / `trigger`，收口走 [`Self::finish`]。
    pub fn insert_running_room_rebuild(
        &self,
        task_id: &str,
        project: &str,
        dbnum: u32,
        detail: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_ROOM_REBUILD, project);
        entry.state = TaskState::Running;
        entry.started_at = Some(now.clone());
        entry.dbnum = Some(dbnum);
        entry.db_type = Some("DESI".to_string());
        entry.current_stage = Some("room_recompute".to_string());
        entry.stage_started_at = Some(now);
        entry.detail = Some(detail);
        self.insert_entry(entry);
    }

    /// 把刚排进来 / 刚扩窗的数据批次行与它重新覆盖的失败批次连起来（计划 2026-10-24 W2）。
    ///
    /// 判据全是服务端自己写下的事实，不按时间猜：同库、更早入队、终态 `failed` 且数据没应用
    /// （水位没推进，下一窗必然从同一起点重来）、它的右端落在后继的 `[start_sesno, end_sesno]` 里、
    /// 还没被别的后继认领。`partial`（数据已应用、单元失败）不算：那些根走 durable pending 的重试账，
    /// 下一窗不重覆盖它。返回这次认领的失败批次 id。
    pub fn link_supersession(&self, successor_task_id: &str) -> Vec<String> {
        let mut inner = self.entries();
        let Some(successor) = inner.get(successor_task_id).cloned() else {
            return Vec::new();
        };
        if successor.kind != TASK_KIND_DATA_BATCH {
            return Vec::new();
        }
        let (Some(dbnum), Some(start), Some(end)) =
            (successor.dbnum, successor.start_sesno, successor.end_sesno)
        else {
            return Vec::new();
        };
        let covered: Vec<String> = inner
            .values()
            .filter(|t| t.task_id != successor.task_id && t.kind == TASK_KIND_DATA_BATCH)
            .filter(|t| t.dbnum == Some(dbnum) && t.state == TaskState::Failed)
            .filter(|t| t.superseded_by.is_none() && !t.data_applied())
            .filter(|t| t.created_at < successor.created_at)
            .filter(|t| t.end_sesno.is_some_and(|e| start <= e && e <= end))
            .map(|t| t.task_id.clone())
            .collect();
        for id in &covered {
            if let Some(failed) = inner.get_mut(id) {
                failed.superseded_by = Some(successor.task_id.clone());
            }
        }
        if let Some(row) = inner.get_mut(successor_task_id) {
            for id in &covered {
                if !row.supersedes.contains(id) {
                    row.supersedes.push(id.clone());
                }
            }
        }
        covered
    }

    fn dbnum_model_ensure_entry(
        task_id: &str,
        project: &str,
        dbnum: u32,
        db_type: &str,
        total: u32,
        detail: serde_json::Value,
    ) -> TaskEntry {
        let now = Local::now().to_rfc3339();
        TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_DBNUM_MODEL_ENSURE,
            state: TaskState::Running,
            project: project.to_string(),
            created_at: now.clone(),
            started_at: Some(now.clone()),
            finished_at: None,
            dbnum: Some(dbnum),
            db_type: Some(db_type.to_string()),
            start_sesno: None,
            end_sesno: None,
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: Some(0),
            total_units: Some(total),
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: Some("generate".to_string()),
            stage_started_at: Some(now),
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: Some(detail),
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        }
    }

    /// 当前同库整库即时生成。只返回非终态；终态快照由模型任务模块短期保留，
    /// 下一次显式 ensure 可以创建新任务。
    pub fn active_dbnum_model_ensure(&self, dbnum: u32) -> Option<TaskEntry> {
        self.entries()
            .values()
            .rev()
            .find(|entry| {
                entry.kind == TASK_KIND_DBNUM_MODEL_ENSURE
                    && entry.dbnum == Some(dbnum)
                    && !entry.state.is_terminal()
            })
            .cloned()
    }

    /// 在**同一把注册表锁**内按 `(dbnum_model_ensure, dbnum)` get-or-create。
    ///
    /// `proposed_task_id` 只在确实创建时使用。并发请求如果已经有活动行，返回那一行，
    /// 因而只有 `Created` 一方有权 spawn。
    pub fn get_or_create_dbnum_model_ensure(
        &self,
        proposed_task_id: &str,
        project: &str,
        dbnum: u32,
        db_type: &str,
        total: u32,
        detail: serde_json::Value,
    ) -> DbnumModelEnsureAdmission {
        let mut inner = self.entries();
        if let Some(existing) = inner.values().rev().find(|entry| {
            entry.kind == TASK_KIND_DBNUM_MODEL_ENSURE
                && entry.dbnum == Some(dbnum)
                && !entry.state.is_terminal()
        }) {
            return DbnumModelEnsureAdmission::Existing(existing.clone());
        }

        if inner.len() >= MAX_TASKS {
            Self::evict_one(&mut inner);
        }
        let entry = Self::dbnum_model_ensure_entry(
            proposed_task_id,
            project,
            dbnum,
            db_type,
            total,
            detail,
        );
        if let Some(existing) = inner.get(&entry.task_id) {
            log::error!(
                "task_id 撞键 {}：既有行(kind={} state={} dbnum={:?})将被整库即时生成行(dbnum={dbnum})覆盖",
                entry.task_id,
                existing.kind,
                existing.state.as_str(),
                existing.dbnum,
            );
        }
        inner.insert(entry.task_id.clone(), entry.clone());
        DbnumModelEnsureAdmission::Created(entry)
    }

    /// 一次 RVM 比对。建行时还不知道库号，解析节点之后用 [`Self::set_dbnum`] 补上。
    /// `detail` 里不许出现密码。
    pub fn insert_running_rvm_check(
        &self,
        task_id: &str,
        project: &str,
        detail: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_RVM_CHECK, project);
        entry.state = TaskState::Running;
        entry.started_at = Some(now.clone());
        entry.units_done = Some(0);
        entry.total_units = Some(4);
        entry.current_stage = Some("queued".to_string());
        entry.stage_started_at = Some(now);
        entry.detail = Some(detail);
        self.insert_entry(entry);
    }

    /// 一次粗网格回填（ADR-096）。`total_units` 等枚举完根再由 [`Self::set_unit_totals`] 补；
    /// 一次可以跨几个库，`detail` 里记库号清单，`dbnum` 留空。
    pub fn insert_running_mesh_lod1_backfill(
        &self,
        task_id: &str,
        project: &str,
        detail: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_MESH_LOD1_BACKFILL, project);
        entry.state = TaskState::Running;
        entry.started_at = Some(now.clone());
        entry.units_done = Some(0);
        entry.current_stage = Some("queued".to_string());
        entry.stage_started_at = Some(now);
        entry.detail = Some(detail);
        self.insert_entry(entry);
    }

    /// 一次分组写侧（GPWL / GPSET / GPITEM）。一批可以跨库，所以 `dbnum` 留空，op 条数等请求形状
    /// 记在 `detail` 里；进度只按阶段推进（`validating` → `writing` → `done`），不细到逐条 op——
    /// 写侧是一个库一个事务，中途的条数没有对外意义。
    pub fn insert_running_group_write(
        &self,
        task_id: &str,
        project: &str,
        request: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_GROUP_WRITE, project);
        entry.state = TaskState::Running;
        entry.started_at = Some(now.clone());
        entry.current_stage = Some("validating".to_string());
        entry.stage_started_at = Some(now);
        entry.detail = Some(request);
        self.insert_entry(entry);
    }

    /// 在**同一把注册表锁**内原子检查并登记运行中的 `group_write` 任务：
    /// 若当前已有处于 `Running` 状态的 `group_write`，返回 `Err(running_task_id)`；
    /// 否则登记新行并返回 `Ok(())`，消除「先查忙放锁、再插表」的 TOCTOU 竞态。
    pub fn try_insert_running_group_write(
        &self,
        task_id: &str,
        project: &str,
        request: serde_json::Value,
    ) -> Result<(), String> {
        let mut inner = self.entries();
        if let Some(running) = inner
            .values()
            .rev()
            .find(|entry| entry.kind == TASK_KIND_GROUP_WRITE && entry.state == TaskState::Running)
        {
            return Err(running.task_id.clone());
        }
        if inner.len() >= MAX_TASKS {
            Self::evict_one(&mut inner);
        }
        let now = Local::now().to_rfc3339();
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_GROUP_WRITE, project);
        entry.state = TaskState::Running;
        entry.started_at = Some(now.clone());
        entry.current_stage = Some("validating".to_string());
        entry.stage_started_at = Some(now);
        entry.detail = Some(request);
        if let Some(existing) = inner.get(&entry.task_id) {
            log::error!(
                "task_id 撞键 {}：既有行(kind={} state={} dbnum={:?})将被分组写行覆盖",
                entry.task_id,
                existing.kind,
                existing.state.as_str(),
                existing.dbnum,
            );
        }
        inner.insert(entry.task_id.clone(), entry);
        Ok(())
    }

    pub fn set_dbnum(&self, task_id: &str, dbnum: u32, db_type: &str) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.dbnum = Some(dbnum);
            entry.db_type = Some(db_type.to_string());
        }
    }

    pub fn insert_running_model_history(
        &self,
        task_id: &str,
        project: &str,
        dbnum: u32,
        detail: serde_json::Value,
    ) {
        let now = Local::now().to_rfc3339();
        self.insert_entry(TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_MODEL_HISTORY,
            state: TaskState::Running,
            project: project.to_string(),
            created_at: now.clone(),
            started_at: Some(now.clone()),
            finished_at: None,
            dbnum: Some(dbnum),
            db_type: Some("DESI".to_string()),
            start_sesno: None,
            end_sesno: None,
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: Some(0),
            total_units: Some(1),
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: Some("historical_generation".to_string()),
            stage_started_at: Some(now),
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: Some(detail),
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        });
    }

    pub fn set_units_done(&self, task_id: &str, done: u32) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.units_done != Some(done) {
                entry.units_done = Some(done);
                entry.stage_last_progress_at = Some(Local::now().to_rfc3339());
                entry.events_seen = entry.events_seen.saturating_add(1);
            }
        }
    }

    pub fn set_units_failed(&self, task_id: &str, failed: u32) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.units_failed != Some(failed) {
                entry.units_failed = Some(failed);
                entry.stage_last_progress_at = Some(Local::now().to_rfc3339());
                entry.events_seen = entry.events_seen.saturating_add(1);
            }
        }
    }

    /// 数据段入库进度（`unit` 固定为 `elements`）。只增不减是写入方（`ingest_progress`）的纪律，这里照写。
    pub fn set_data_progress(&self, task_id: &str, done: u64, total: Option<u64>) {
        let progress = DataProgress {
            done,
            total,
            unit: "elements",
        };
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.data_progress != Some(progress) {
                entry.data_progress = Some(progress);
                entry.stage_last_progress_at = Some(Local::now().to_rfc3339());
                entry.events_seen = entry.events_seen.saturating_add(1);
            }
        }
    }

    /// 目录依赖一段的进度（`unit` 固定为 `transactions`，spec 043 FR-041）。只在总数定下后写，所以分母总在。
    pub fn set_dependency_write_progress(&self, task_id: &str, done: u64, total: u64) {
        let progress = DataProgress {
            done,
            total: Some(total),
            unit: "transactions",
        };
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.dependency_write_progress != Some(progress) {
                entry.dependency_write_progress = Some(progress);
                entry.stage_last_progress_at = Some(Local::now().to_rfc3339());
                entry.events_seen = entry.events_seen.saturating_add(1);
            }
        }
    }

    fn insert_entry(&self, entry: TaskEntry) {
        let mut inner = self.entries();
        if inner.len() >= MAX_TASKS {
            Self::evict_one(&mut inner);
        }
        // `new_task_id` 之后撞键已不可能，真撞上就是编程错误。而 `IndexMap::insert`
        // 会把旧行连同它的进度与终态一并吞掉，界面上表现为一条任务凭空消失——
        // 这种事必须吵出来，不能靠人事后从「怎么少了一行」倒推。
        if let Some(existing) = inner.get(&entry.task_id) {
            log::error!(
                "task_id 撞键 {}：既有行(kind={} state={} dbnum={:?})将被新行(kind={} dbnum={:?})覆盖",
                entry.task_id,
                existing.kind,
                existing.state.as_str(),
                existing.dbnum,
                entry.kind,
                entry.dbnum
            );
        }
        inner.insert(entry.task_id.clone(), entry);
    }

    /// 容量剔除一条（找不到可剔的就任由超容——queued/running 永不剔除）。
    fn evict_one(inner: &mut IndexMap<String, TaskEntry>) {
        // 规则 2：先剔「同 dbnum 存在更新终态」的旧终态，最老优先。
        // IndexMap 迭代序即插入序（时间序），第一个命中的就是最老的。
        let superseded = inner
            .values()
            .filter(|t| t.state.is_terminal())
            .find(|t| {
                t.dbnum.is_some_and(|dbnum| {
                    inner.values().any(|other| {
                        other.task_id != t.task_id
                            && other.state.is_terminal()
                            && other.dbnum == Some(dbnum)
                            && other.created_at > t.created_at
                    })
                })
            })
            .map(|t| t.task_id.clone());
        let victim = superseded.or_else(|| {
            // 规则 3：没有可让位的旧终态时，全局最老的终态先走。
            inner
                .values()
                .find(|t| t.state.is_terminal())
                .map(|t| t.task_id.clone())
        });
        if let Some(id) = victim {
            inner.shift_remove(&id);
        }
    }

    /// 排队中的行被后来的触发并入会话：只推高右端（ADR-011 §5）。
    ///
    /// 时刻跟着序号一起动，且**只在序号真的抬高时才动**：否则一次没抬高的并入会把
    /// 右端时刻换成一个更早的值，序号与时刻当场对不上。
    pub fn update_queued_range(
        &self,
        task_id: &str,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.state == TaskState::Queued && end_sesno > entry.end_sesno.unwrap_or(0) {
                entry.end_sesno = Some(end_sesno);
                entry.end_sesno_time = end_sesno_time;
            }
        }
    }

    /// 控制意图提升排队行时同时替换两端；与普通只抬高右端的合并不同，重建可能
    /// 把 `43..=50` 改成 `1..=7`，甚至改成 `0..=0`。
    pub fn replace_queued_range(
        &self,
        task_id: &str,
        start_sesno: i32,
        start_sesno_time: Option<String>,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.state == TaskState::Queued {
                entry.start_sesno = Some(start_sesno);
                entry.start_sesno_time = start_sesno_time;
                entry.end_sesno = Some(end_sesno);
                entry.end_sesno_time = end_sesno_time;
            }
        }
    }

    pub fn set_queued_start(
        &self,
        task_id: &str,
        start_sesno: i32,
        start_sesno_time: Option<String>,
    ) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.state == TaskState::Queued {
                entry.start_sesno = Some(start_sesno);
                entry.start_sesno_time = start_sesno_time;
            }
        }
    }

    /// 冻结点重扫定下真实上界后回写（ADR-011 §5）。
    ///
    /// 与 `update_queued_range` 相反：那个只推高排队行、开跑后一概不动；这个只作用
    /// 于已经开跑的行，且直接赋值不取 max——冻结点看到什么就是什么，界面显示的
    /// 区间必须是真正要应用的那个。
    ///
    /// 时刻同样直接赋值，**包括赋成 `None`**：冻结把序号改了，旧时刻立刻就是错的，
    /// 读不到新时刻时宁可让那一格空着，也不能留一个对不上的时刻在上面。
    pub fn set_frozen_range(&self, task_id: &str, end_sesno: i32, end_sesno_time: Option<String>) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.state == TaskState::Running {
                entry.end_sesno = Some(end_sesno);
                entry.end_sesno_time = end_sesno_time;
            }
        }
    }

    /// 出队冻结：queued → running，记录开跑时刻。
    pub fn mark_started(&self, task_id: &str) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.state = TaskState::Running;
            entry.started_at = Some(Local::now().to_rfc3339());
        }
    }

    /// 本批次的交付单元总数（阶段二进度分母），不低于已完成数。传 0（本窗工作单 0 根）时已有的分母不动：
    /// 初始化的模型半边已经把总数与完成数抄进来（`ingest_progress`）之后，收尾段那句不能改写分母（总数出现后不变，
    /// FR-062）——模型半边半路停下（库连接断了）时完成数比总数少，按完成数改写就成了满格。
    pub fn set_unit_totals(&self, task_id: &str, total: u32) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            let done = entry.units_done.unwrap_or(0);
            let total = match entry.total_units {
                Some(kept) if total == 0 => kept,
                _ => total,
            };
            entry.total_units = Some(total.max(done));
            entry.units_done = Some(done);
        }
    }

    /// 这批的元素级变化清单有几条（`task_change_list::attach_to_task`）。
    pub fn set_changes_total(&self, task_id: &str, total: u32) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.changes_total = Some(total);
        }
    }

    pub fn bump_units_done(&self, task_id: &str) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.units_done = Some(entry.units_done.unwrap_or(0) + 1);
        }
    }

    pub fn bump_events(&self, task_id: &str) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.events_seen += 1;
        }
    }

    /// 记录数据批次的可观测子阶段。重复报告同一阶段只刷新进展时刻，不重置起点；
    /// 真换了阶段时先把上一步结算进分步账（走过去了即 `ok`）。
    pub fn set_stage(&self, task_id: &str, stage: &str) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            let now = Local::now();
            if entry.current_stage.as_deref() != Some(stage) {
                settle_step(entry, now, true);
                entry.current_stage = Some(stage.to_string());
                entry.stage_started_at = Some(now.to_rfc3339());
            }
            entry.stage_last_progress_at = Some(now.to_rfc3339());
        }
    }

    /// 依赖闭包的实质进展；调用一次即代表停滞计时可以重新起算。
    pub fn set_dependency_progress(
        &self,
        task_id: &str,
        stage: &str,
        dbnum: Option<u32>,
        path: Option<String>,
        total: u64,
        parsed: u64,
        missing: u64,
        stall_secs: i64,
    ) {
        self.set_stage(task_id, stage);
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            let now = Local::now();
            entry.dependency_dbnum = dbnum;
            entry.dependency_path = path;
            entry.dependency_refnos_total = Some(total);
            entry.dependency_refnos_parsed = Some(parsed);
            entry.dependency_refnos_missing = Some(missing);
            entry.stage_last_progress_at = Some(now.to_rfc3339());
            entry.stall_deadline = Some((now + chrono::Duration::seconds(stall_secs)).to_rfc3339());
            entry.events_seen = entry.events_seen.saturating_add(1);
        }
    }

    /// 更新当前依赖定位但不把它算作实质进展；用于进入一个可能卡住的文件/块之前。
    ///
    /// 它是 `set_stage` 之外唯一会翻 `current_stage` 的口，所以分步账的结算也得
    /// 在这儿挂一份——漏掉它，依赖阶段之间的切换就从账本上消失了。
    pub fn set_dependency_location(
        &self,
        task_id: &str,
        stage: &str,
        dbnum: Option<u32>,
        path: Option<String>,
        total: u64,
    ) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            if entry.current_stage.as_deref() != Some(stage) {
                let now = Local::now();
                settle_step(entry, now, true);
                entry.current_stage = Some(stage.to_string());
                entry.stage_started_at = Some(now.to_rfc3339());
            }
            entry.dependency_dbnum = dbnum;
            entry.dependency_path = path;
            entry.dependency_refnos_total = Some(total);
        }
    }

    /// `/health` 的单一活动依赖快照；同一时刻 CATA 全局锁只允许一个解析者。
    pub fn active_dependency_snapshot(&self) -> Option<TaskEntry> {
        self.entries()
            .values()
            .find(|entry| {
                entry.state == TaskState::Running
                    && entry
                        .current_stage
                        .as_deref()
                        .is_some_and(|stage| stage.starts_with("dependency_"))
            })
            .cloned()
    }

    /// 覆盖 kind 专属详情。房间轮收尾时必须用收敛后的计数覆盖建行时那份
    /// （`{panels, elements, dead_letters}`）：`finish` 从不动 `detail`，而收敛到 0
    /// 的下一空闲轮不再建新行——不覆盖的话，客户端泳道读到的 live 永远停在本轮
    /// 开跑前的数字，30 分钟后被判成「饥饿」刷红且永不自愈（2026-07-30 审计 B2）。
    pub fn set_detail(&self, task_id: &str, detail: serde_json::Value) {
        let mut inner = self.entries();
        if let Some(entry) = inner.get_mut(task_id) {
            entry.detail = Some(detail);
        }
    }

    pub fn finish(&self, task_id: &str, state: TaskState, result: serde_json::Value) {
        // 只有模型消费页在这儿镜像 `task_finished`：数据批次 / 房间轮的那条由
        // `batch_worker` 在自己的调用点发（带它们各自的 result 形状），这里再发一次
        // 就是同一收口两条事件。载荷在锁内拼好、锁外发——broadcast 不阻塞，但没必要
        // 让别的读者等一次 JSON 拼装。
        #[cfg(feature = "http_api")]
        let mut finished_payload: Option<serde_json::Value> = None;
        let mut finished_entry: Option<TaskEntry> = None;
        {
            let mut inner = self.entries();
            if let Some(entry) = inner.get_mut(task_id) {
                let now = Local::now();
                // 最后一步在这儿结算。`current_stage` 照旧不清（它是「死在哪一步」那
                // 一格），但它占用的时长到此为止。`ok` 按终态定：Succeeded / Partial
                // 算走完了——Partial 的失败在交付单元层，不在阶段层；Failed / Yielded
                // 算没走完——前者死在这一步，后者是门在这一步中途关了。
                settle_step(
                    entry,
                    now,
                    matches!(state, TaskState::Succeeded | TaskState::Partial),
                );
                entry.state = state;
                entry.finished_at = Some(now.to_rfc3339());
                entry.stall_deadline = None;
                entry.result = Some(result);
                #[cfg(feature = "http_api")]
                if entry.kind == TASK_KIND_MODEL_DRAIN {
                    finished_payload = Some(model_drain_finished_payload(entry));
                }
                finished_entry = Some(entry.clone());
            }
        }
        // 落盘账本在锁外写：文件 IO 不该让别的读者等。
        if let Some(entry) = finished_entry.as_ref() {
            record_history(entry);
        }
        #[cfg(feature = "http_api")]
        if let Some(payload) = finished_payload {
            crate::web_service::events::publish(
                crate::web_service::events::Topic::Tasks,
                "task_finished",
                Some(task_id.to_string()),
                payload,
            );
        }
    }

    pub fn get(&self, task_id: &str) -> Option<TaskEntry> {
        self.entries().get(task_id).cloned()
    }

    /// 有没有数据批次任务正在跑（任一库）。
    ///
    /// 「在飞」的**唯一来源**（ADR-071 / 计划 v3 S7）。读路原先问的是
    /// `SideEffectCompensator::has_collecting_file_rounds()`——那问的是「文件轮次那一行
    /// 还开着吗」，而那一行随账本一起退役；同一件事今天在注册表里就有答案，不必查库。
    ///
    /// 只看 `Running`：`Queued` 还没开始动这个库的数据，把它算进「在飞」会让读路在
    /// 一整条积压队列的存续期间都说「更新中」。
    pub fn has_running_data_batch(&self) -> bool {
        self.entries()
            .values()
            .any(|task| task.kind == TASK_KIND_DATA_BATCH && task.state == TaskState::Running)
    }

    /// 这个库有没有数据批次任务正在跑（初始化 / 增量 / ModelOnly 同一种任务）。
    ///
    /// 替掉的是初始化发布 run 的 `model_publish_queue::blocks_dbnum(dbnum)`（ADR-071 S5，
    /// d-300）：「某库在飞」的唯一来源是注册表，不再是 journal 里有没有一条 run。
    pub fn has_running_data_batch_for(&self, dbnum: u32) -> bool {
        self.entries().values().any(|task| {
            task.kind == TASK_KIND_DATA_BATCH
                && task.state == TaskState::Running
                && task.dbnum == Some(dbnum)
        })
    }

    /// 正在跑数据批次任务的库（去重、升序）。替掉发布 run 的 `blocked_dbnums()`：启动播种 /
    /// 迁移 / 待办清理要绕开的「正在被写的库」从这里拿。
    pub fn running_data_batch_dbnums(&self) -> Vec<u32> {
        let mut dbnums: Vec<u32> = self
            .entries()
            .values()
            .filter(|task| task.kind == TASK_KIND_DATA_BATCH && task.state == TaskState::Running)
            .filter_map(|task| task.dbnum)
            .collect();
        dbnums.sort_unstable();
        dbnums.dedup();
        dbnums
    }

    /// 与 [`Self::list`] 同一口径，再加一个入队时刻上界（不含）：`/tasks?before=` 往回翻。
    /// 显式按 `created_at` 倒序——注册表的插入序与入队时刻基本一致，但归档合并时两边要同一把尺子。
    pub fn list_before(
        &self,
        state: Option<&str>,
        kind: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Vec<TaskEntry> {
        let inner = self.entries();
        let mut rows: Vec<TaskEntry> = inner
            .values()
            .filter(|t| state.is_none_or(|s| t.state.as_str() == s))
            .filter(|t| kind.is_none_or(|k| t.kind == k))
            .filter(|t| before.is_none_or(|b| t.created_at.as_str() < b))
            .cloned()
            .collect();
        rows.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        rows.truncate(limit);
        rows
    }

    /// 注册表里现有的全部 task_id（与落盘归档合并时去重：注册表里那份更新）。
    pub fn task_ids(&self) -> HashSet<String> {
        self.entries().keys().cloned().collect()
    }

    /// 按创建时间倒序（最近优先）过滤列出。
    pub fn list(&self, state: Option<&str>, kind: Option<&str>, limit: usize) -> Vec<TaskEntry> {
        let inner = self.entries();
        inner
            .values()
            .rev()
            .filter(|t| state.map_or(true, |s| t.state.as_str() == s))
            .filter(|t| kind.map_or(true, |k| t.kind == k))
            .take(limit)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(registry: &TaskRegistry, task_id: &str, dbnum: u32, created_at: &str) {
        registry.insert_entry(TaskEntry {
            task_id: task_id.to_string(),
            kind: TASK_KIND_DATA_BATCH,
            state: TaskState::Succeeded,
            project: "P".into(),
            created_at: created_at.to_string(),
            started_at: None,
            finished_at: Some(created_at.to_string()),
            dbnum: Some(dbnum),
            db_type: Some("DESI".into()),
            start_sesno: Some(1),
            end_sesno: Some(2),
            start_sesno_time: None,
            end_sesno_time: None,
            units_done: None,
            total_units: None,
            units_failed: None,
            data_progress: None,
            dependency_write_progress: None,
            events_seen: 0,
            current_stage: None,
            stage_started_at: None,
            stage_last_progress_at: None,
            dependency_dbnum: None,
            dependency_path: None,
            dependency_refnos_total: None,
            dependency_refnos_parsed: None,
            dependency_refnos_missing: None,
            stall_deadline: None,
            detail: None,
            result: None,
            steps: Vec::new(),
            steps_dropped: 0,
            superseded_by: None,
            supersedes: Vec::new(),
            changes_total: None,
        });
    }

    /// 只关心区间的用例走这个；关心时刻的用例直接调 `insert_queued_batch`。
    fn queue_row(registry: &TaskRegistry, task_id: &str, dbnum: u32, start: i32, end: i32) {
        registry.insert_queued_batch(task_id, "P", dbnum, "DESI", start, None, end, None);
    }

    /// 一条已收口的失败数据批次（入队时刻显式给，免得同一纳秒建两行分不出先后）。
    fn failed_row(
        registry: &TaskRegistry,
        task_id: &str,
        dbnum: u32,
        start: i32,
        end: i32,
        created_at: &str,
        batch_status: &str,
    ) {
        let mut entry = TaskEntry::blank(task_id, TASK_KIND_DATA_BATCH, "P");
        entry.state = TaskState::Failed;
        entry.created_at = created_at.to_string();
        entry.finished_at = Some(created_at.to_string());
        entry.dbnum = Some(dbnum);
        entry.db_type = Some("DESI".into());
        entry.start_sesno = Some(start);
        entry.end_sesno = Some(end);
        entry.result = Some(serde_json::json!({
            "status": "failed",
            "batch": { "dbnum": dbnum, "start_sesno": start, "end_sesno": end, "status": batch_status },
        }));
        registry.insert_entry(entry);
    }

    /// 进度两格（spec 041）：没写过就不出现在 JSON 里（非初始化的行一字不变）；写过之后
    /// `data_progress` 带着单位，分母还没有时是 `null`——界面靠它决定画不画百分比。
    #[test]
    fn progress_cells_stay_absent_until_written() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "db-1", 7, 1, 2);
        let blank = serde_json::to_value(registry.get("db-1").unwrap()).unwrap();
        assert!(blank.get("data_progress").is_none(), "{blank}");
        assert!(blank.get("units_failed").is_none(), "{blank}");

        registry.set_data_progress("db-1", 120, None);
        let row = serde_json::to_value(registry.get("db-1").unwrap()).unwrap();
        assert_eq!(
            row["data_progress"],
            serde_json::json!({ "done": 120, "total": null, "unit": "elements" })
        );
        registry.set_data_progress("db-1", 250, Some(1000));
        registry.set_units_failed("db-1", 2);
        let row = serde_json::to_value(registry.get("db-1").unwrap()).unwrap();
        assert_eq!(
            row["data_progress"],
            serde_json::json!({ "done": 250, "total": 1000, "unit": "elements" })
        );
        assert_eq!(row["units_failed"], 2);
        assert!(row.get("stage_last_progress_at").is_some(), "{row}");
    }

    /// 目录依赖一格（spec 043 FR-041）：没写过就不出现；写过之后单位是事务笔数、分母总在，数据那一格不动。
    #[test]
    fn the_dependency_cell_stays_apart_from_the_data_cell() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "db-1", 7, 1, 2);
        let blank = serde_json::to_value(registry.get("db-1").unwrap()).unwrap();
        assert!(blank.get("dependency_write_progress").is_none(), "{blank}");

        registry.set_data_progress("db-1", 1000, Some(1000));
        registry.set_dependency_write_progress("db-1", 3, 68);
        let row = serde_json::to_value(registry.get("db-1").unwrap()).unwrap();
        assert_eq!(
            row["dependency_write_progress"],
            serde_json::json!({ "done": 3, "total": 68, "unit": "transactions" })
        );
        assert_eq!(
            row["data_progress"],
            serde_json::json!({ "done": 1000, "total": 1000, "unit": "elements" })
        );
    }

    /// 补排链（计划 2026-10-24 W2），复现 2026-10-23 实测：E3D 还在写时 654→654 被提交前身份复核拦下，
    /// 5 s 后重扫排出 654→655。后继一入队两行就要互指；认领不重复，也不给第二个后继。
    #[test]
    fn a_follow_up_window_links_the_refused_batch_it_covers() {
        let registry = TaskRegistry::default();
        failed_row(
            &registry,
            "db-2",
            8000,
            654,
            654,
            "2026-10-23T12:53:24+08:00",
            "failed",
        );
        // 别的库的失败批次不关本库的事。
        failed_row(
            &registry,
            "db-x",
            7998,
            654,
            654,
            "2026-10-23T12:53:24+08:00",
            "failed",
        );
        queue_row(&registry, "db-4", 8000, 654, 655);

        assert_eq!(registry.link_supersession("db-4"), vec!["db-2".to_string()]);
        assert_eq!(
            registry.get("db-2").unwrap().superseded_by.as_deref(),
            Some("db-4")
        );
        assert_eq!(
            registry.get("db-4").unwrap().supersedes,
            vec!["db-2".to_string()]
        );
        assert!(registry.get("db-x").unwrap().superseded_by.is_none());

        assert!(
            registry.link_supersession("db-4").is_empty(),
            "再核一遍不重复认领"
        );
        assert_eq!(registry.get("db-4").unwrap().supersedes.len(), 1);
        queue_row(&registry, "db-6", 8000, 654, 657);
        assert!(
            registry.link_supersession("db-6").is_empty(),
            "已被认领的失败批次不再给第二个后继"
        );
        // 序列化上只有有话说的行才带这两格：老客户端不认字段也不会被空值绊到。
        let plain = serde_json::to_value(registry.get("db-6").unwrap()).unwrap();
        assert!(plain.get("superseded_by").is_none() && plain.get("supersedes").is_none());
        let linked = serde_json::to_value(registry.get("db-2").unwrap()).unwrap();
        assert_eq!(linked["superseded_by"], "db-4");
    }

    /// 数据已应用的批次不进链（水位推进了，下一窗不重覆盖它）；窗口没盖住右端的后继也不算；
    /// 非数据批次的行不参与。
    #[test]
    fn applied_or_uncovered_batches_are_not_superseded() {
        let registry = TaskRegistry::default();
        failed_row(
            &registry,
            "db-applied",
            8000,
            650,
            652,
            "2026-10-23T12:00:00+08:00",
            "applied",
        );
        failed_row(
            &registry,
            "db-failed",
            8000,
            653,
            653,
            "2026-10-23T12:10:00+08:00",
            "failed",
        );
        queue_row(&registry, "db-miss", 8000, 654, 655);
        assert!(
            registry.link_supersession("db-miss").is_empty(),
            "没盖住 653"
        );
        queue_row(&registry, "db-cover", 8000, 653, 655);
        assert_eq!(
            registry.link_supersession("db-cover"),
            vec!["db-failed".to_string()]
        );
        assert!(registry.get("db-applied").unwrap().superseded_by.is_none());
        registry.insert_running_model_rebuild("mr-1", "P", 8000, 1, serde_json::json!({}));
        assert!(registry.link_supersession("mr-1").is_empty());
    }

    /// `list_before` 按入队时刻倒序、上界不含（`/tasks?before=` 的账）；`task_ids` 是全集。
    #[test]
    fn list_before_pages_by_created_at_exclusive() {
        let registry = TaskRegistry::default();
        terminal(&registry, "db-a", 1, "2026-10-23T10:00:00+08:00");
        terminal(&registry, "db-c", 3, "2026-10-23T12:00:00+08:00");
        terminal(&registry, "db-b", 2, "2026-10-23T11:00:00+08:00");
        let page = registry.list_before(None, None, Some("2026-10-23T12:00:00+08:00"), 10);
        assert_eq!(
            page.iter().map(|t| t.task_id.as_str()).collect::<Vec<_>>(),
            vec!["db-b", "db-a"]
        );
        assert_eq!(registry.list_before(None, None, None, 1)[0].task_id, "db-c");
        assert_eq!(registry.task_ids().len(), 3);
    }

    /// 整库房间重算行（计划 2026-10-24 W6）：建行即 running、带库号与触发，收口按终态结算最后一步。
    #[test]
    fn a_room_rebuild_row_is_running_until_finished() {
        let registry = TaskRegistry::default();
        registry.insert_running_room_rebuild(
            "room-1",
            "P",
            8000,
            serde_json::json!({ "scope": "dbnum_full", "trigger": "startup_full_init" }),
        );
        let row = registry.get("room-1").unwrap();
        assert_eq!(row.kind, TASK_KIND_ROOM_REBUILD);
        assert_eq!(row.state, TaskState::Running);
        assert_eq!(row.dbnum, Some(8000));
        assert_eq!(row.detail.as_ref().unwrap()["trigger"], "startup_full_init");
        registry.finish(
            "room-1",
            TaskState::Succeeded,
            serde_json::json!({ "status": "success", "stamped": true }),
        );
        let row = registry.get("room-1").unwrap();
        assert!(row.state.is_terminal());
        assert_eq!(row.steps.len(), 1, "收口结算了 room_recompute 那一步");
        assert!(row.steps[0].ok);
    }

    /// 「在飞」的唯一来源（ADR-071 / 计划 v3 S7）：读路拿它替掉
    /// `has_collecting_file_rounds()`，所以三种状态各自该答什么必须钉住。
    #[test]
    fn only_a_running_data_batch_counts_as_a_publication_in_flight() {
        let registry = TaskRegistry::default();
        assert!(!registry.has_running_data_batch(), "空注册表不在飞");

        queue_row(&registry, "t-1", 7997, 1, 9);
        assert!(
            !registry.has_running_data_batch(),
            "排着队还没动这个库，读路不该说更新中"
        );

        registry.mark_started("t-1");
        assert!(registry.has_running_data_batch());

        registry.finish("t-1", TaskState::Succeeded, serde_json::Value::Null);
        assert!(!registry.has_running_data_batch(), "终态不在飞");

        terminal(&registry, "t-2", 1112, "2026-09-10T09:00:00+08:00");
        assert!(!registry.has_running_data_batch());
    }

    fn fill_to_capacity_with_queued(registry: &TaskRegistry, count: usize) {
        for i in 0..count {
            queue_row(registry, &format!("q-{i}"), 90_000 + i as u32, 1, 2);
        }
    }

    #[test]
    fn dependency_progress_is_visible_and_terminal_state_clears_the_deadline() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "dep", 8000, 34, 232);
        registry.mark_started("dep");
        registry.set_dependency_progress(
            "dep",
            "dependency_closure",
            Some(7355),
            Some("C:/fixture/ams7355".into()),
            20,
            12,
            1,
            300,
        );
        let active = registry
            .active_dependency_snapshot()
            .expect("active dependency");
        assert_eq!(active.current_stage.as_deref(), Some("dependency_closure"));
        assert_eq!(active.dependency_refnos_parsed, Some(12));
        assert!(active.stall_deadline.is_some());

        registry.finish(
            "dep",
            TaskState::Failed,
            serde_json::json!({"error":"stall"}),
        );
        assert!(registry.active_dependency_snapshot().is_none());
        assert!(registry.get("dep").unwrap().stall_deadline.is_none());
    }

    /// 终态必须留着 `current_stage`：那是 `/tasks` 上唯一说得出「死在哪一步」的
    /// 字段，面板照着它画。`stall_deadline` 相反——它是活着的任务才有的死线，留到
    /// 终态就变成一个永远过期的时刻。两者同在 `finish` 里，很容易被一起清掉。
    ///
    /// 收集口有十几个各自具名的硬失败出口，回执那句原话分不出它发生在收集还是
    /// 写回；2026-08-27 的 SYST 8191 现场就缺这一格。
    #[test]
    fn a_failed_task_keeps_the_stage_it_died_at() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "batch", 8191, 36, 37);
        registry.mark_started("batch");
        registry.set_stage("batch", "data_parse");
        registry.set_stage("batch", "collect_window");
        registry.finish(
            "batch",
            TaskState::Failed,
            serde_json::json!({"batch":{"message":"读取增量数据失败: 终稿合成: …"}}),
        );

        let entry = registry.get("batch").expect("failed batch stays listed");
        assert_eq!(
            entry.current_stage.as_deref(),
            Some("collect_window"),
            "终态丢了阶段，面板就只剩「失败了」三个字"
        );
        assert!(
            entry.stage_started_at.is_some(),
            "阶段起点要一起留下：它决定这一步走了多久"
        );
    }

    /// 043e：初始化的模型半边在 2,112 / 6,772 时断库停下，收尾段「本窗工作单 0 根」把分母改成了 2,112，
    /// 面板显示模型 100%。
    #[test]
    fn an_empty_worklist_keeps_the_denominator_of_a_half_done_model_half() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "batch", 7997, 1, 2);
        registry.set_unit_totals("batch", 6_772);
        registry.set_units_done("batch", 2_112);
        registry.set_unit_totals("batch", 0);
        let entry = registry.get("batch").expect("task row");
        assert_eq!(
            (entry.total_units, entry.units_done),
            (Some(6_772), Some(2_112))
        );

        let fresh = TaskRegistry::default();
        queue_row(&fresh, "quiet", 7997, 1, 2);
        fresh.set_unit_totals("quiet", 0);
        let entry = fresh.get("quiet").expect("task row");
        assert_eq!((entry.total_units, entry.units_done), (Some(0), Some(0)));
    }

    /// 分步账（ISSUE-025 §一）：换阶段结算上一步，`finish` 按终态结算最后一步。
    ///
    /// `died_at` 只有一格，回答不了「死在收集」与「收集正常、写回才死」的区别；
    /// 这本账要能回答的正是「一路怎么走的、每步多久、最后一步走完没有」。
    /// 依赖定位（`set_dependency_location`）是 `set_stage` 之外唯一翻阶段的口，
    /// 走它切的阶段也必须入账。
    #[test]
    fn stage_switches_settle_a_bounded_step_ledger() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "batch", 8191, 36, 37);
        registry.mark_started("batch");
        registry.set_stage("batch", "identity_check");
        registry.set_stage("batch", "identity_check"); // 同阶段重复报告不产生新步
        registry.set_stage("batch", "collect_window");
        registry.set_dependency_location("batch", "dependency_index", Some(7355), None, 3);
        registry.finish("batch", TaskState::Failed, serde_json::json!({}));

        let entry = registry.get("batch").expect("entry");
        let names = entry
            .steps
            .iter()
            .map(|step| step.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["identity_check", "collect_window", "dependency_index"],
            "每个阶段一步，重复报告不加步: {names:?}"
        );
        let oks = entry.steps.iter().map(|step| step.ok).collect::<Vec<_>>();
        assert_eq!(
            oks,
            [true, true, false],
            "走过去的步是 ok，死在手里的那步不是"
        );
        assert!(
            entry.steps.iter().all(|step| !step.at.is_empty()),
            "每步都要带进入时刻"
        );
        assert_eq!(entry.steps_dropped, 0, "没挤掉就不许谎报");
        assert_eq!(
            entry.current_stage.as_deref(),
            Some("dependency_index"),
            "账本不替代 died_at 那一格，两者要说同一句话"
        );

        // 成功收尾的最后一步是走完了的。
        queue_row(&registry, "good", 30999, 1, 2);
        registry.mark_started("good");
        registry.set_stage("good", "collect_window");
        registry.finish("good", TaskState::Succeeded, serde_json::json!({}));
        let good = registry.get("good").expect("entry");
        assert_eq!(good.steps.len(), 1);
        assert!(good.steps[0].ok, "成功任务的最后一步不该画成没走完");
    }

    /// 环上限挤掉最老的、留最新的，并把挤掉的条数说出来——最需要看「最近脚印」的
    /// 恰恰是阶段来回横跳把账挤爆的病态现场（「悄悄丢比丢本身更糟」）。
    #[test]
    fn the_step_ring_keeps_the_newest_and_counts_the_dropped() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "ring", 8191, 1, 2);
        registry.mark_started("ring");
        let total = MAX_TASK_STEPS + 4;
        for index in 0..total {
            registry.set_stage("ring", &format!("stage_{index}"));
        }
        registry.finish("ring", TaskState::Failed, serde_json::json!({}));

        let entry = registry.get("ring").expect("entry");
        assert_eq!(entry.steps.len(), MAX_TASK_STEPS);
        assert_eq!(
            entry.steps_dropped,
            (total - MAX_TASK_STEPS) as u64,
            "挤掉几条要照实说"
        );
        assert_eq!(
            entry.steps.last().map(|step| step.name.as_str()),
            Some(format!("stage_{}", total - 1).as_str()),
            "留下的必须是最新的一段"
        );
    }

    #[test]
    fn queued_and_running_rows_survive_eviction() {
        let registry = TaskRegistry::default();
        fill_to_capacity_with_queued(&registry, MAX_TASKS);
        registry.mark_started("q-0");

        // 满容之后再插入：没有终态可剔，queued/running 一条都不能丢。
        queue_row(&registry, "overflow", 1, 1, 2);
        assert!(registry.get("q-0").is_some(), "running 行被剔除");
        assert!(registry.get("q-1").is_some(), "queued 行被剔除");
        assert!(registry.get("overflow").is_some());
    }

    #[test]
    fn each_dbnum_keeps_its_latest_terminal_entry() {
        let registry = TaskRegistry::default();
        // 同一个 dbnum 两条终态 + 其它 dbnum 各一条，垫到满容。
        terminal(&registry, "old-7997", 7997, "2026-07-27T10:00:00+08:00");
        terminal(&registry, "new-7997", 7997, "2026-07-27T11:00:00+08:00");
        for i in 0..(MAX_TASKS - 2) {
            terminal(
                &registry,
                &format!("t-{i}"),
                10_000 + i as u32,
                "2026-07-27T12:00:00+08:00",
            );
        }

        queue_row(&registry, "trigger", 7997, 3, 4);
        assert!(
            registry.get("old-7997").is_none(),
            "同 dbnum 的旧终态应最先让位"
        );
        assert!(
            registry.get("new-7997").is_some(),
            "每个 dbnum 保留最近一条终态"
        );
    }

    #[test]
    fn overflow_evicts_the_oldest_terminal_when_every_dbnum_is_unique() {
        let registry = TaskRegistry::default();
        terminal(&registry, "oldest", 1, "2026-07-27T09:00:00+08:00");
        for i in 0..(MAX_TASKS - 1) {
            terminal(
                &registry,
                &format!("t-{i}"),
                100 + i as u32,
                "2026-07-27T10:00:00+08:00",
            );
        }
        queue_row(&registry, "trigger", 7997, 1, 2);
        assert!(registry.get("oldest").is_none(), "全局最老的终态先走");
        assert!(registry.get("trigger").is_some());
    }

    #[test]
    fn merge_only_raises_the_queued_end_sesno() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "row", 7997, 1024, 1034);
        registry.update_queued_range("row", 1041, None);
        assert_eq!(registry.get("row").unwrap().end_sesno, Some(1041));
        registry.update_queued_range("row", 1030, None);
        assert_eq!(
            registry.get("row").unwrap().end_sesno,
            Some(1041),
            "并入会话只推高不降低"
        );

        registry.mark_started("row");
        registry.update_queued_range("row", 2000, None);
        assert_eq!(
            registry.get("row").unwrap().end_sesno,
            Some(1041),
            "冻结之后区间不再变"
        );
    }

    /// 保存窗口那一列显示的是时刻，所以时刻必须与右端序号同生共死：并入推高了就
    /// 跟着换，没推高就一个字都不许动。只推序号不刷时刻的话，窗口会停在入队观察到
    /// 的那一刻，并入得越多界面上越骗人；反过来在没推高时也跟着换，就会出现
    /// 「序号是新的、时刻是旧的」这种自相矛盾的一行。
    #[test]
    fn the_window_time_moves_with_the_end_sesno_and_only_with_it() {
        let registry = TaskRegistry::default();
        registry.insert_queued_batch(
            "row",
            "P",
            7997,
            "DESI",
            1024,
            Some("2026-08-01T09:12:00+08:00".into()),
            1034,
            Some("2026-08-07T14:33:00+08:00".into()),
        );

        registry.update_queued_range("row", 1041, Some("2026-08-07T15:42:00+08:00".into()));
        let entry = registry.get("row").unwrap();
        assert_eq!(entry.end_sesno, Some(1041));
        assert_eq!(
            entry.end_sesno_time.as_deref(),
            Some("2026-08-07T15:42:00+08:00"),
            "并入推高了右端，时刻必须跟着走"
        );

        // 一次没推高的并入：序号不动，时刻也不许被换成更早的那个。
        registry.update_queued_range("row", 1030, Some("2026-08-02T08:00:00+08:00".into()));
        let entry = registry.get("row").unwrap();
        assert_eq!(entry.end_sesno, Some(1041));
        assert_eq!(
            entry.end_sesno_time.as_deref(),
            Some("2026-08-07T15:42:00+08:00"),
            "右端没抬高，时刻不能退回去"
        );
        assert_eq!(
            entry.start_sesno_time.as_deref(),
            Some("2026-08-01T09:12:00+08:00"),
            "左端与并入无关，全程不动"
        );

        // 冻结点直接赋值：读不到新时刻时宁可空着，也不能留一个对不上的旧时刻。
        registry.mark_started("row");
        registry.set_frozen_range("row", 1038, None);
        let entry = registry.get("row").unwrap();
        assert_eq!(entry.end_sesno, Some(1038));
        assert!(
            entry.end_sesno_time.is_none(),
            "冻结改了序号，旧时刻立刻就是错的，必须清掉"
        );
    }

    #[test]
    fn task_ids_minted_within_one_second_are_all_distinct() {
        // `init_watcher` 的重扫在一个紧循环里逐个 dbnum 建行，整批落在同一秒。
        // 放宽 `manual_db_nums` 后那一批是 287 条（rollout 六之二实测），这里取
        // 300 覆盖它。旧的 u16 随机后缀在这个量级下约 47% 会撞。
        let ids: std::collections::HashSet<String> =
            (0..300).map(|_| TaskRegistry::new_task_id("db")).collect();
        assert_eq!(ids.len(), 300, "同一秒内生成的 task_id 必须互不相同");
    }

    #[test]
    fn task_ids_keep_the_kind_prefix_and_sort_by_mint_order() {
        let first = TaskRegistry::new_task_id("db");
        let second = TaskRegistry::new_task_id("db");
        assert!(first.starts_with("db-"), "客户端按前缀区分 kind：{first}");
        assert!(
            first < second,
            "序号单调，字典序即入队序：{first} 应排在 {second} 之前"
        );
    }

    #[test]
    fn started_at_is_set_on_freeze_not_on_enqueue() {
        let registry = TaskRegistry::default();
        queue_row(&registry, "row", 7997, 1, 2);
        assert!(registry.get("row").unwrap().started_at.is_none());
        registry.mark_started("row");
        let entry = registry.get("row").unwrap();
        assert_eq!(entry.state, TaskState::Running);
        assert!(
            entry.started_at.is_some(),
            "「已排」与「已用」是两个起点，开跑时刻不能缺"
        );
    }

    #[test]
    fn dbnum_model_ensure_admission_is_atomic_single_flight() {
        let registry = TaskRegistry::default();
        let first = registry.get_or_create_dbnum_model_ensure(
            "whole-1",
            "P",
            7997,
            "DESI",
            12,
            serde_json::json!({"source_sesno": 42}),
        );
        let second = registry.get_or_create_dbnum_model_ensure(
            "whole-2",
            "P",
            7997,
            "DESI",
            99,
            serde_json::json!({"source_sesno": 43}),
        );

        let DbnumModelEnsureAdmission::Created(created) = first else {
            panic!("first request must create");
        };
        let DbnumModelEnsureAdmission::Existing(existing) = second else {
            panic!("second request must reuse");
        };
        assert_eq!(created.task_id, "whole-1");
        assert_eq!(existing.task_id, created.task_id);
        assert_eq!(existing.total_units, Some(12), "fixed denominator must win");
        assert!(registry.get("whole-2").is_none(), "only one row may exist");

        registry.finish("whole-1", TaskState::Succeeded, serde_json::json!({}));
        let third = registry.get_or_create_dbnum_model_ensure(
            "whole-3",
            "P",
            7997,
            "DESI",
            8,
            serde_json::json!({"source_sesno": 44}),
        );
        let DbnumModelEnsureAdmission::Created(created) = third else {
            panic!("a terminal predecessor must not block a new explicit task");
        };
        assert_eq!(created.task_id, "whole-3");
        assert_eq!(created.total_units, Some(8));
    }

    #[test]
    fn concurrent_dbnum_model_ensure_admission_has_exactly_one_creator() {
        let registry = std::sync::Arc::new(TaskRegistry::default());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles = (0..8)
            .map(|index| {
                let registry = registry.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let proposed = format!("whole-race-{index}");
                    barrier.wait();
                    registry.get_or_create_dbnum_model_ensure(
                        &proposed,
                        "P",
                        7997,
                        "DESI",
                        12,
                        serde_json::json!({"source_sesno": 42}),
                    )
                })
            })
            .collect::<Vec<_>>();
        let admissions = handles
            .into_iter()
            .map(|handle| handle.join().expect("admission thread"))
            .collect::<Vec<_>>();
        assert_eq!(
            admissions
                .iter()
                .filter(|admission| matches!(admission, DbnumModelEnsureAdmission::Created(_)))
                .count(),
            1
        );
        let task_ids = admissions
            .iter()
            .map(|admission| match admission {
                DbnumModelEnsureAdmission::Created(entry)
                | DbnumModelEnsureAdmission::Existing(entry) => entry.task_id.as_str(),
            })
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(task_ids.len(), 1, "every caller must receive the winner");
    }

    #[test]
    fn concurrent_group_write_admission_allows_at_most_one_running() {
        let registry = std::sync::Arc::new(TaskRegistry::default());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles = (0..8)
            .map(|index| {
                let registry = registry.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let id = format!("group-write-race-{index}");
                    barrier.wait();
                    (
                        id.clone(),
                        registry.try_insert_running_group_write(
                            &id,
                            "P",
                            serde_json::json!({ "ops": 1 }),
                        ),
                    )
                })
            })
            .collect::<Vec<_>>();
        let results: Vec<(String, Result<(), String>)> = handles
            .into_iter()
            .map(|handle| handle.join().expect("admission thread"))
            .collect();
        let winners: Vec<&str> = results
            .iter()
            .filter_map(|(id, res)| res.is_ok().then_some(id.as_str()))
            .collect();
        assert_eq!(winners.len(), 1, "并发抢锁必须且只能放行一条 group_write");
        let winner = winners[0];
        for (_, res) in &results {
            if let Err(running_id) = res {
                assert_eq!(running_id, winner, "被拒方看到的应是唯一获胜者");
            }
        }

        // 收口后允许下一批进入。
        registry.finish(winner, TaskState::Succeeded, serde_json::json!({}));
        assert_eq!(
            registry.try_insert_running_group_write(
                "group-write-next",
                "P",
                serde_json::json!({ "ops": 2 }),
            ),
            Ok(())
        );
    }

    #[test]
    fn yielded_model_drain_is_terminal_and_keeps_its_root_identity() {
        let registry = TaskRegistry::default();
        registry.insert_running_model_drain(
            "model-1",
            "P",
            1,
            serde_json::json!({
                "epoch_id": 7,
                "roots": [{
                    "dbnum": 8000,
                    "source_end_sesno": 224,
                    "target_refno": "1/2",
                    "action": "regen_root",
                    "revision": 3
                }]
            }),
        );
        registry.finish(
            "model-1",
            TaskState::Yielded,
            serde_json::json!({ "completed": 0, "unstarted": 1 }),
        );

        let entry = registry
            .get("model-1")
            .expect("model task must remain visible");
        assert_eq!(entry.kind, TASK_KIND_MODEL_DRAIN);
        assert_eq!(entry.state.as_str(), "yielded");
        assert!(entry.state.is_terminal());
        assert_eq!(entry.detail.unwrap()["roots"][0]["target_refno"], "1/2");
    }

    /// 把 broadcast 里此刻攒着的、属于 `task_id` 的事件全部取出（其它测试并行发的
    /// 事件不算；`Lagged` 说明别的测试灌得太快，跳过继续取——我们的两条就在后面）。
    #[cfg(feature = "http_api")]
    fn drain_events_for(
        rx: &mut tokio::sync::broadcast::Receiver<crate::web_service::events::WsEvent>,
        task_id: &str,
    ) -> Vec<crate::web_service::events::WsEvent> {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut out = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(event) => {
                    if event.task_id.as_deref() == Some(task_id) {
                        out.push(event);
                    }
                }
                Err(TryRecvError::Lagged(_)) => continue,
                Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
            }
        }
        out
    }

    #[cfg(feature = "http_api")]
    #[test]
    fn model_drain_claim_and_settle_are_mirrored_to_ws_tasks_topic() {
        use crate::web_service::events::{Topic, event_sender};

        let mut rx = event_sender().subscribe();
        let registry = TaskRegistry::default();
        let task_id = "model-ws-mirror-1";
        registry.insert_running_model_drain(
            task_id,
            "P",
            2,
            serde_json::json!({
                "epoch_id": 9,
                "queue_total": 40,
                "roots": [
                    { "dbnum": 8000, "target_refno": "1/2", "action": "regen_root", "revision": 3 },
                    { "dbnum": 8000, "target_refno": "1/3", "action": "regen_root", "revision": 1 }
                ],
                "root_samples_truncated": 0
            }),
        );
        registry.finish(
            task_id,
            TaskState::Succeeded,
            serde_json::json!({ "completed": 2, "failed": 0, "unstarted": 0 }),
        );

        let events = drain_events_for(&mut rx, task_id);
        assert_eq!(
            events.iter().map(|e| e.ty).collect::<Vec<_>>(),
            vec!["task_started", "task_finished"],
            "认领一条、收口一条，不多不少"
        );
        assert!(events.iter().all(|e| e.topic == Topic::Tasks));

        let started = &events[0].payload;
        assert_eq!(started["kind"], TASK_KIND_MODEL_DRAIN);
        assert_eq!(started["project"], "P");
        assert_eq!(started["total_units"], 2);
        assert_eq!(
            started["detail"]["roots"][1]["target_refno"], "1/3",
            "认领时的根样本要随 task_started 一起到客户端"
        );

        let finished = &events[1].payload;
        assert_eq!(
            finished["kind"], TASK_KIND_MODEL_DRAIN,
            "客户端靠 kind 才分得出这是一页模型消化，数据批次的 task_finished 没有这一格"
        );
        assert_eq!(finished["state"], "succeeded");
        assert_eq!(finished["result"]["completed"], 2);
        assert_eq!(
            finished["detail"]["roots"][0]["target_refno"], "1/2",
            "重载哪几根靠 detail.roots[].target_refno，收口时必须还在"
        );
    }

    #[cfg(feature = "http_api")]
    #[test]
    fn non_drain_rows_do_not_publish_from_the_registry() {
        use crate::web_service::events::event_sender;

        let mut rx = event_sender().subscribe();
        let registry = TaskRegistry::default();
        let task_id = "db-ws-mirror-none";
        queue_row(&registry, task_id, 7997, 1, 2);
        registry.mark_started(task_id);
        registry.finish(task_id, TaskState::Succeeded, serde_json::json!({}));

        assert!(
            drain_events_for(&mut rx, task_id).is_empty(),
            "数据批次的 task_started / task_finished 由 batch_worker 在调用点发；注册表再发就是同一收口两条事件"
        );
    }
}
