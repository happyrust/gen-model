//! Strict data-initialization ordering (ADR-025), amended by ADR-058 D7: the
//! data chain (Meta → Design) and the model chain run in parallel.  The model
//! gate opens when the manifest is installed (file identity resolved) instead
//! of when every data phase has settled; only the convergence banner
//! (`mark_model_ready`) and room post-processing still wait for `data_ready`.
//!
//! The queue itself is deliberately non-durable.  This coordinator therefore
//! keeps only reconstructible process state; watermarks and durable model work
//! remain the recovery authorities across restarts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde::Serialize;
use tokio::time::{Duration, sleep};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataPhase {
    Meta,
    Catalogue,
    Design,
}

impl DataPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Meta => "meta",
            Self::Catalogue => "catalogue",
            Self::Design => "design",
        }
    }

    pub fn of_db_type(db_type: &str) -> Self {
        match db_type.trim().to_ascii_uppercase().as_str() {
            "SYST" | "DICT" | "COMM" | "MISC" | "GLB" | "GLOB" => Self::Meta,
            "CATA" => Self::Catalogue,
            _ => Self::Design,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitializationStatus {
    Discovering,
    AwaitingTrigger,
    Running,
    Blocked,
    DataReady,
    ModelRunning,
    ModelReady,
}

impl InitializationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Discovering => "discovering",
            Self::AwaitingTrigger => "awaiting_trigger",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::DataReady => "data_ready",
            Self::ModelRunning => "model_running",
            Self::ModelReady => "model_ready",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PhaseCounts {
    pub total: usize,
    pub pending: usize,
    pub running: usize,
    pub failed: usize,
    pub blocked: usize,
}

/// 一条阶段阻断，带上「是谁挡的」。
///
/// 过去它是 `(DataPhase, String)`：相知道，dbnum 从来没进去过，对外快照连相也压掉
/// 了。2026-08-27 现场那条 DESI 任务因此只看得见「被 meta 挡着」，看不见挡它的是
/// 8191——meta 库不止一个，人得自己回水位表里挨个找哪个没追平（ISSUE-025 §三）。
///
/// 记 blocker 的那几处本来就握着 dbnum，只是在拼字符串时把它拌进去了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhaseBlocker {
    pub phase: DataPhase,
    pub dbnum: Option<u32>,
    pub project: Option<String>,
    /// 记下这条阻断的批次任务。扫描期的阻断（目录不可读、清单歧义）没有任务。
    pub task_id: Option<String>,
    /// 去 `/api/v1/batch-failures` 取全文原因的键。只有确实落过一条失败记录才给
    /// ——指向一个不存在的记录比不给更费人时间。
    pub reason_ref: Option<String>,
    pub message: String,
    /// 只挡 `dbnum` 这一个库（数据批次失败 / park 这类肇事者明确的阻断）；false = 挡整相（扫描期阻断）。
    /// 不进 `/health`：`blocked_by` 的形状不变。
    #[serde(skip)]
    pub dbnum_scoped: bool,
}

impl PhaseBlocker {
    pub fn new(phase: DataPhase, message: impl Into<String>) -> Self {
        Self {
            phase,
            dbnum: None,
            project: None,
            task_id: None,
            reason_ref: None,
            message: message.into(),
            dbnum_scoped: false,
        }
    }

    pub fn with_dbnum(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self
    }

    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    /// 这条阻断的全文原因已经落进 `logs/batch-failures-*.jsonl`，键是同一个 task_id。
    pub fn with_failure_record(mut self, task_id: impl Into<String>) -> Self {
        self.reason_ref = Some(task_id.into());
        self
    }

    /// 肇事者明确的阻断（数据批次失败 / park）只挡它自己那个库，同相的兄弟库照常放行。
    /// 扫描期阻断不走这里：它们认不准是谁的错，仍挡整相。
    pub fn scoped_to(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self.dbnum_scoped = true;
        self
    }

    pub fn blocks_whole_phase(&self) -> bool {
        !self.dbnum_scoped
    }

    /// `dbnum = None`（不指名库的问法）时只看相，只挡某一个库的阻断也算挡。
    pub fn blocks(&self, phase: DataPhase, dbnum: Option<u32>) -> bool {
        self.phase == phase && (!self.dbnum_scoped || dbnum.is_none() || self.dbnum == dbnum)
    }

    /// 兼容旧消费者的那一行字符串。形状不许变：`/health` 的 `blockers` 与
    /// `InitializationNotReady` 的错误串都念它。
    pub fn rendered(&self) -> String {
        format!("{}: {}", self.phase.as_str(), self.message)
    }
}

/// 本次启动核对了多大一片模型覆盖面（ADR-058 S2）。
///
/// 这些数此前只在控制台印一行「模型凭证核对完成：…」，滚过去就没了——而「模型面
/// 为什么还没追平」恰恰要回头看那一行。
///
/// 与 `/dbnums` 上那两列凭证的分工：这里是**启动那一刻的快照**，那边是活值。启动
/// 之后被按需 ensure 过的库会从 `no_credential_dbnums` 里「消失」而这份快照不变，
/// 两者可以合法地不同，界面上分开说。
#[derive(Debug, Clone, Serialize)]
pub struct StartupCoverage {
    /// `watch` = 本进程被监听限定域收窄，只核对了名单内的库；`all` = 全范围。
    pub scope: &'static str,
    /// 真正逐库核对过的库数（当前 MDB 的 DESI 成员、且在本进程范围内）。
    pub in_scope: usize,
    /// 当前 MDB 声明的 DESI 库数，不分范围（ADR-079 之前是 `gen_root` 里有凭证记录的库数）。
    pub candidates: usize,
    /// 启动那一刻当前 MDB 声明了、模型水位却从没盖过（`model_sesno <= 0`）的 DESI 库
    /// （ADR-079：库里没有逐根凭证可数，「没凭证」= 没有模型水位；这些库的模型由启动排的
    /// ModelOnly 整库生成，或随数据初始化一起做）。
    ///
    /// `null` = 这次连登记表 / MDB 成员都没读到，说不出有没有——它与空列表（每个库都盖过
    /// 模型水位）是两句话，合成一句就是拿「不知道」冒充绿灯。
    pub no_credential_dbnums: Option<Vec<u32>>,
    pub reconcile: StartupReconcile,
}

/// 启动复核的结果。[`StartupCoverage`] 的一格。
#[derive(Debug, Clone, Serialize)]
pub struct StartupReconcile {
    /// `pending` 还没落地 · `ok` 逐库核完 · `floors_failed` 连凭证下限都没读到
    /// （覆盖状态整体未知）· `unreadable` 有库取不到文件最新会话 · `window_failed`
    /// 有库开了退化窗口却没收口。
    ///
    /// 几种同时成立时取最重的那个（`floors_failed` > `window_failed` >
    /// `unreadable` > `ok`）：这一格是给人决定「要不要动手」的，不是统计。
    /// `not_in_mdb` **不参与**取重——那些库没有文件可核，不是这次复核没跑成。
    pub result: &'static str,
    /// 取不到文件最新会话（stat / 解会话失败、成员名单读不到）、按「未确认」跳过的库数。
    pub unreadable: usize,
    /// 当前 MDB 声明了、却没有登记行或**不在成员文件里**的库数（09-04 审核 #7；ADR-079 之前
    /// 这一栏数的是 `gen_root` 里有凭证却不在当前 MDB 的历史行）。它们没有文件可核，只能点名；
    /// 此前与 `unreadable` 混在一栏，留着一行历史库 `result` 就一辈子出不来 `ok`。
    pub not_in_mdb: usize,
    /// 反方向那一栏（GitHub #41，ADR-078 追记 2026-09-30）：登记表里盖过水位（`applied_sesno` 或
    /// `model_sesno` > 0）、当前 MDB 却**不再声明**的元素库（DESI / ISOD），升序。它们的数据 / 模型面状态
    /// （`pe` / noun 行、模型行、房间边、空间树条目）与水位行都还在，本期执行范围不再管；**不自动清**，
    /// 人工出口是 `DELETE /api/v1/dbnums/{dbnum}/data`（整库快删，先暂停队列）。不参与 `result` 取重。
    pub retired_from_mdb: Vec<u32>,
    /// 开了退化窗口但收口失败的库数。人工出口是
    /// `POST /api/v1/dbnums/{dbnum}/model/rebuild`。
    pub window_failed: usize,
    /// 一级过滤判定落后、需要开窗的库数。
    pub lagging: usize,
    /// 真正开成了退化窗口的库数（`lagging - window_failed`）。
    pub windows_opened: usize,
    /// 目录前移了、而反查**没能精确回答**（2026-09-06 计划 P3 护栏，ADR-058 实施约束 5）：
    /// 某个过期目录库的窗口收不了 / 是导入级窗口 / 变动件数超阈 / 零反向表且变动在目录内部层，
    /// 或整个反查没跑成。为真时那些库的**依赖根全部**按过期重排（反查跑成的情形），或一根
    /// 都没排、只剩按需 `ensure` 的目录指纹失配兜底（反查没跑成）；哪一种看 `catalogue_cascade`。
    ///
    /// 目录前移但反查精确命中、只排了引用它的根——**不算**退化，这一位为假。
    /// 2026-09-04 到 09-06 P2 期间它曾是「目录前移了、启动不为此排任何工作」的点名位。
    pub catalogue_cascade_degraded: bool,
    /// 具体是哪几个 CATA 库前移了（升序）。它说的是「有没有根落在旧目录上」，与
    /// `catalogue_cascade_degraded` 是两件事：前移且精确反查了的库也在这里。
    pub stale_catalogue_dbnums: Vec<u32>,
    /// 记录在案、却在当前 MDB 里读不到最新会话的 CATA 库数。它与「对不上」是两件事：
    /// 这一栏是**不知道**（换过 MDB、文件不在了），不是「已确认过期」。
    pub unreadable_catalogue_dbnums: usize,
    /// `stale_catalogue_dbnums` 里每个库一条：`记在案的最旧会话 → 文件最新` 这一窗变了
    /// 多少目录件、什么 noun、该库有没有反向引用表可供反查（2026-09-06 计划 P2，
    /// P3 反查的输入）。收不了的窗口带 `error`，那一窗是**未知**不是零。
    pub catalogue_windows: Vec<crate::data_interface::cata_cascade_window::CatalogueWindowReport>,
    /// 对上面那些窗口做的反查与排工（2026-09-06 计划 P3）：变动目录件 → 目录侧闭包 →
    /// 设计侧引用者 → 上卷到根 → 落款仍在旧目录上的根排 `RegenRoot`；退化库的依赖根全部重排。
    /// `null` = 没有过期目录库，反查没跑。带 `error` = 跑了没跑成，一根都没排（未知，不是零）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_cascade: Option<crate::data_interface::reverse_reference::CatalogueCascadeReport>,
    /// 数据面那一半（A3，2026-09-08）：目录版本核对排完根之后，已入库依赖行（`pe.dependency = true`
    /// 与它们的 `ref_rev`）随目录前移的账——候选是全部有 `cata_dependency_state` 行的目录库，
    /// 文件比依赖行新的 `Replace` 重渲、被删的落墓碑、推进状态行。此前这一步只在某个 DESI 批次的
    /// 闭包碰到那个目录库时才跑。`refreshed` 空且 `errors` 空 = 这一次没有依赖行要前移。
    pub catalogue_dependency_refresh:
        crate::data_interface::cata_dependency::CatalogueDependencyRefreshReport,
    /// 监听限定（`watch_dbnums`）之外、库级目录落款却落在旧目录上的设计库，升序（GitHub #67）。启动核对
    /// 不为它们收窗 / 反查 / 排工，`stale_catalogue_dbnums` 里也没有它们的目录库——只点名，不参与 `result`
    /// 取重。没限定时恒空。
    pub catalogue_behind_out_of_scope: Vec<u32>,
    /// 库级生成器落款（`dbnum_watermark.model_generator`）与本进程指纹不一致的 DESI 库，升序（GitHub #73）：
    /// 开关 `model_rebuild_on_generator_change` 开着时已各排一条 `ModelOnly` 起点 0（整库重排，理由
    /// `model_generator_changed`），关着时只点名。落款读不到的那一轮恒空。
    pub generator_stale_dbnums: Vec<u32>,
}

impl Default for StartupReconcile {
    fn default() -> Self {
        Self {
            result: "pending",
            unreadable: 0,
            not_in_mdb: 0,
            retired_from_mdb: Vec::new(),
            window_failed: 0,
            lagging: 0,
            windows_opened: 0,
            catalogue_cascade_degraded: false,
            stale_catalogue_dbnums: Vec::new(),
            unreadable_catalogue_dbnums: 0,
            catalogue_windows: Vec::new(),
            catalogue_cascade: None,
            catalogue_dependency_refresh: Default::default(),
            catalogue_behind_out_of_scope: Vec::new(),
            generator_stale_dbnums: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StartupRoomBootstrap {
    /// idle / initializing / ready / partial / blocked
    pub status: &'static str,
    pub dbnums_total: usize,
    pub dbnums_done: usize,
    pub dbnums_failed: usize,
    pub roots_total: usize,
    pub roots_ready: usize,
    pub roots_failed: usize,
    pub current_dbnum: Option<u32>,
    pub stage: Option<String>,
    pub room_edges_written: usize,
    pub max_transaction_bytes: usize,
    pub elapsed_ms: u128,
    pub rss_mib: Option<u64>,
    pub failure_samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitializationSnapshot {
    pub epoch_id: u64,
    pub status: &'static str,
    pub current_phase: Option<&'static str>,
    pub data_ready: bool,
    pub model_ready: bool,
    pub model_in_flight: bool,
    /// 模型写入准入门（ADR-058 D7）。`false` = 清单还没装好，或本次要求全量模型前置
    /// ——模型链此刻一根都不许生成。
    ///
    /// 它与 `data_ready` 分家之后，「模型面为什么不动」有了两个完全不同的答案：门
    /// 关着（等清单）与门开着但没活。少了这一位，外面只能拿 `data_ready` 猜，而
    /// ADR-058 D7 之后那个猜法恒错——两条链现在是并行的。
    pub model_phase_open: bool,
    /// 启动模型凭证复核（ADR-058 D4）还没落地：为真时 `model_ready` 不可能置位。
    pub startup_reconcile_pending: bool,
    /// 启动主线正在等待项目级房间计算。为真时 worker 不消费逐文件房间任务。
    pub startup_rooms_pending: bool,
    /// kv-mem 房间冷启动的项目级进度；与模型/房间版本三元组正交。
    pub room_bootstrap: StartupRoomBootstrap,
    /// 本次启动的模型覆盖面。`null` = 本进程没跑过启动复核（python 绑定、测试与
    /// 不经 `run_cli` 的入口都没有这一步），不是「覆盖为空」。
    pub startup: Option<StartupCoverage>,
    /// 启动主线等数据清单时判定「受阻且无批次在跑」、放弃等待降级进入监听的那一句理由
    /// （09-04 审核 #10）。`null` = 没降级过：要么等到了，要么还在等。它**不**清 `blockers`
    /// ——阻断还在，只是主线不再为它挂死；房间段随之跳过，完成横幅标 blocked。
    pub startup_data_wait_degraded: Option<String>,
    pub phases: BTreeMap<&'static str, PhaseCounts>,
    /// 渲染好的那份，形状与结构化之前一字不差。
    pub blockers: Vec<String>,
    /// 同一批阻断的结构化形态：相 + dbnum + 项目 + 任务 + 失败记录键。
    pub blocked_by: Vec<PhaseBlocker>,
    pub shadowed: Vec<String>,
}

#[derive(Debug, Clone)]
struct CoordinatorState {
    epoch_id: u64,
    status: InitializationStatus,
    current_phase: Option<DataPhase>,
    data_ready: bool,
    model_ready: bool,
    full_model_required: bool,
    /// 模型门。ADR-058 D7：它只等「文件身份解析完成」（清单装好），**不等**数据相
    /// 清零——`begin_discovery` 关、`install_manifest` 开（`full_model_required` 除外）。
    /// 数据链与模型链从此并行；仍然排在数据之后的只剩两处：`mark_model_ready`
    /// （收敛宣告要 `data_ready`，因为数据批次的尾事务还会往模型积压里添行）与
    /// `postprocess_allowed`（房间吃模型产物）。
    model_phase_open: bool,
    model_in_flight: bool,
    /// 服务启动的模型凭证复核（`reconcile_model_coverage_at_startup`）尚未落地。
    ///
    /// 清单一就绪模型门就自动开，worker 空闲轮随即可能把 `model_ready` 置位——而此刻
    /// 启动复核还在逐库读文件头，它随后入队的启动窗口工作项不会再把 `model_ready`
    /// 打回去。于是「持久模型工作单已收敛」会在积压刚被重新排出来的那一刻打出来。
    /// 这一位让 `model_ready` 在复核落地前不可能为真。默认 false：python 绑定、测试
    /// 与不经 `run_cli` 的入口没有这一步，不该被它拦住。
    startup_reconcile_pending: bool,
    startup_rooms_pending: bool,
    /// 启动期常驻房间参照模型尚未建成之前，阻断 `DataPhase::Meta` 之外的相（CATA/DESI）出队：
    /// 先让 `SYST` 等必备数据入库完成、再装载 `ResidentRoomModel`，避免 Design 任务抢在参照模型前跑。
    design_blocked_until_resident_ready: bool,
    room_bootstrap: StartupRoomBootstrap,
    /// 本次启动核对到的覆盖面。进程级事实，**不随 `begin_discovery` 清**：重扫开
    /// 一个新 epoch，但启动那一刻核了多少库不会因此改变。
    startup_coverage: Option<StartupCoverage>,
    /// 启动主线放弃等数据清单、降级进入监听的理由（#10）。进程级事实，同样不随 epoch 清。
    startup_data_wait_degraded: Option<String>,
    phases: BTreeMap<DataPhase, PhaseCounts>,
    blockers: Vec<PhaseBlocker>,
    shadowed: Vec<String>,
    needs_rescan: bool,
}

impl Default for CoordinatorState {
    fn default() -> Self {
        Self {
            epoch_id: 0,
            status: InitializationStatus::Discovering,
            current_phase: None,
            data_ready: false,
            model_ready: false,
            full_model_required: false,
            model_phase_open: true,
            model_in_flight: false,
            startup_reconcile_pending: false,
            startup_rooms_pending: false,
            design_blocked_until_resident_ready: false,
            room_bootstrap: StartupRoomBootstrap {
                status: "idle",
                ..Default::default()
            },
            startup_coverage: None,
            startup_data_wait_degraded: None,
            phases: BTreeMap::new(),
            blockers: Vec::new(),
            shadowed: Vec::new(),
            needs_rescan: false,
        }
    }
}

pub struct InitializationCoordinator {
    state: Mutex<CoordinatorState>,
}

static COORDINATOR: OnceLock<InitializationCoordinator> = OnceLock::new();

impl InitializationCoordinator {
    pub fn global() -> &'static Self {
        COORDINATOR.get_or_init(|| Self {
            state: Mutex::new(CoordinatorState::default()),
        })
    }

    fn state(&self) -> MutexGuard<'_, CoordinatorState> {
        self.state.lock().unwrap_or_else(|poisoned| {
            log::error!("初始化阶段锁曾因 panic 中毒，已恢复继续使用");
            poisoned.into_inner()
        })
    }

    /// 按当前的 `phases` / `blockers` 重算屏障：当前相、数据就绪、当前相是否被整相阻断。
    ///
    /// 返回值是「当前相被整相阻断」。三处调用方（装清单、并入阻断、收养行）各有自己的
    /// `status` 口径，但「屏障落在哪一相」只能有一个算法——它过去是复制粘贴的三份，
    /// 任一份漏掉 `blockers` 的相就会让 `data_ready` 提前为真。
    ///
    /// 相的口径是「还有 pending 或 running 的行」，不是「`phases` 里有这个键」：行跑完
    /// 之后键还在，按键算会把已清零的相永远当成屏障。
    fn recompute_barrier(state: &mut CoordinatorState) -> bool {
        state.current_phase = state
            .phases
            .iter()
            .find_map(|(phase, counts)| ((counts.pending + counts.running) > 0).then_some(*phase))
            .into_iter()
            .chain(state.blockers.iter().map(|blocker| blocker.phase))
            .min();
        state.data_ready = state.current_phase.is_none();
        state.current_phase.is_some_and(|current| {
            state
                .blockers
                .iter()
                .any(|blocker| blocker.phase == current && blocker.blocks_whole_phase())
        })
    }

    /// Start a complete observation pass.  No model write is admitted until
    /// the resulting manifest is installed and all of its data rows settle.
    pub fn begin_discovery(&self) -> u64 {
        let mut state = self.state();
        state.epoch_id = state.epoch_id.saturating_add(1);
        state.status = InitializationStatus::Discovering;
        state.current_phase = None;
        state.data_ready = false;
        state.model_ready = false;
        state.model_phase_open = false;
        state.phases.clear();
        state.blockers.clear();
        state.shadowed.clear();
        state.needs_rescan = false;
        state.epoch_id
    }

    pub fn install_manifest(
        &self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
        held: bool,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> bool {
        let mut state = self.state();
        if epoch_id != state.epoch_id {
            return false;
        }
        state.phases.clear();
        for phase in phases {
            let counts = state.phases.entry(phase).or_default();
            counts.total += 1;
            counts.pending += 1;
        }
        state.blockers = blockers.into_iter().collect();
        state.needs_rescan = false;
        let blocked_phases = state
            .blockers
            .iter()
            .map(|blocker| blocker.phase)
            .collect::<Vec<_>>();
        for phase in blocked_phases {
            state.phases.entry(phase).or_default().blocked += 1;
        }
        state.model_ready = false;
        // 清单装好 = 文件身份解析完成，模型面即刻开工（ADR-058 D7）；此前这里还要
        // `data_ready`，那是「生成器要读 pe」时代的前置，ADR-056 N7 之后已不成立。
        state.model_phase_open = !state.full_model_required;
        let current_is_blocked = Self::recompute_barrier(&mut state);
        state.status = if current_is_blocked {
            InitializationStatus::Blocked
        } else if state.data_ready {
            InitializationStatus::DataReady
        } else if held {
            InitializationStatus::AwaitingTrigger
        } else {
            InitializationStatus::Running
        };
        true
    }

    pub fn arm(&self) {
        let mut state = self.state();
        if state.status == InitializationStatus::AwaitingTrigger {
            state.status = InitializationStatus::Running;
        }
    }

    pub fn allows(&self, phase: DataPhase, epoch_id: u64) -> bool {
        self.allows_dbnum(phase, epoch_id, None)
    }

    /// 调度按行问：给了 `dbnum`，只挡它自己的阻断（[`PhaseBlocker::scoped_to`]）不再连坐同相兄弟库。
    pub fn allows_dbnum(&self, phase: DataPhase, epoch_id: u64, dbnum: Option<u32>) -> bool {
        // Legacy/direct test callers that do not participate in an installed
        // manifest remain executable; production discovery always uses a
        // positive epoch.
        if epoch_id == 0 {
            return true;
        }
        let state = self.state();
        if state.design_blocked_until_resident_ready && phase != DataPhase::Meta {
            return false;
        }
        epoch_id == state.epoch_id
            && state.status == InitializationStatus::Running
            && state.current_phase == Some(phase)
            && !state.model_in_flight
            && !state
                .blockers
                .iter()
                .any(|blocker| blocker.blocks(phase, dbnum))
    }

    /// Recompute the active barrier from the queue after a row settles.  The
    /// caller supplies only rows from the current manifest.
    pub fn reconcile_pending(
        &self,
        epoch_id: u64,
        pending: impl IntoIterator<Item = (DataPhase, bool)>,
    ) {
        let mut state = self.state();
        if epoch_id != state.epoch_id {
            return;
        }
        for counts in state.phases.values_mut() {
            counts.pending = 0;
            counts.running = 0;
        }
        for (phase, running) in pending {
            let counts = state.phases.entry(phase).or_default();
            if running {
                counts.running += 1;
            } else {
                counts.pending += 1;
            }
        }
        let previous_phase = state.current_phase;
        state.current_phase = state
            .phases
            .iter()
            .find_map(|(phase, counts)| ((counts.pending + counts.running) > 0).then_some(*phase));
        state.current_phase = state
            .current_phase
            .into_iter()
            .chain(state.blockers.iter().map(|blocker| blocker.phase))
            .min();
        if state.current_phase != previous_phase {
            if previous_phase == Some(DataPhase::Design) && state.current_phase.is_none() {
                state.data_ready = state.blockers.is_empty();
                state.status = if state.data_ready {
                    if state.model_ready {
                        InitializationStatus::ModelReady
                    } else {
                        InitializationStatus::DataReady
                    }
                } else {
                    InitializationStatus::Blocked
                };
                state.needs_rescan = false;
            } else {
                // A barrier transition is not complete merely because the current
                // in-memory rows drained.  The authoritative file snapshot must be
                // rebuilt before a later phase (or models) can run.
                state.status = InitializationStatus::Discovering;
                state.data_ready = false;
                state.needs_rescan = true;
            }
        } else if state.current_phase.is_some_and(|current| {
            state
                .blockers
                .iter()
                .any(|blocker| blocker.phase == current && blocker.blocks_whole_phase())
        }) {
            state.status = InitializationStatus::Blocked;
            state.data_ready = false;
        }
    }

    pub fn take_rescan_requested(&self) -> bool {
        let mut state = self.state();
        std::mem::take(&mut state.needs_rescan)
    }

    /// 只看不取：队列暂停时 worker 据此决定要不要做换阶段重扫，取走留给重扫本身
    /// （[`Self::take_rescan_requested`]）。
    pub fn rescan_requested(&self) -> bool {
        self.state().needs_rescan
    }

    /// 相取自 `blocker` 自己：一条阻断的相与它的肇事者是同一件事的两半，分两个
    /// 参数传就允许它们对不上。
    pub fn mark_failed(&self, epoch_id: u64, blocker: PhaseBlocker) {
        let mut state = self.state();
        if epoch_id != state.epoch_id {
            return;
        }
        let phase = blocker.phase;
        if blocker.blocks_whole_phase() {
            state.status = InitializationStatus::Blocked;
            state.current_phase = Some(phase);
        } else {
            state.current_phase = state.current_phase.into_iter().chain([phase]).min();
        }
        state.data_ready = false;
        state.model_ready = false;
        state.phases.entry(phase).or_default().failed += 1;
        state.blockers.push(blocker);
    }

    pub fn set_shadowed(&self, epoch_id: u64, shadowed: Vec<String>) {
        let mut state = self.state();
        if epoch_id == state.epoch_id {
            state.shadowed = shadowed;
        }
    }

    /// 把本轮发现新查出来的阻断**追加**进当前清单，而不是整份替换。
    ///
    /// 文件事件快道只核对了本轮变了的那几份文件，它的 `blockers` 是「局部清单」：
    /// 拿它去 `install_manifest` 等于宣称「别的库这轮都没阻断」——上一轮整面重扫给
    /// 其它库记的阻断就此消失，`data_ready` 假绿，模型门跟着开（GitHub #167）。
    ///
    /// 去重键是 `(phase, dbnum, project, message)`：同一个库同一条原因反复出现只算一条，
    /// 而同一库不同原因（例如先「同号多文件」后「窗口判断失败」）两条都留——后者不是
    /// 前者的重述，抹掉它人就少看见一种成因。`task_id` / `reason_ref` / `dbnum_scoped`
    /// 不进键：它们描述的是「这条阻断怎么来的」，同一个库同一条原因换了任务号仍是同一条。
    ///
    /// 返回真正追加进去的条数。epoch 对不上（清单期）一条都不加，返回 0。
    pub fn merge_blockers(
        &self,
        epoch_id: u64,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> usize {
        let mut state = self.state();
        if epoch_id == 0 || epoch_id != state.epoch_id {
            return 0;
        }
        let mut added = 0usize;
        for blocker in blockers {
            let duplicate = state.blockers.iter().any(|existing| {
                existing.phase == blocker.phase
                    && existing.dbnum == blocker.dbnum
                    && existing.project == blocker.project
                    && existing.message == blocker.message
            });
            if duplicate {
                continue;
            }
            // 与 `install_manifest` 同口径：`blocked` 数的是「这个相有几条阻断」，
            // 只挡单库的阻断也算该相的一条。
            state.phases.entry(blocker.phase).or_default().blocked += 1;
            state.blockers.push(blocker);
            added += 1;
        }
        if added == 0 {
            return 0;
        }
        let current_is_blocked = Self::recompute_barrier(&mut state);
        // 只往上收，不往下放：并入阻断只会让清单更严，不会让已经就绪的数据面重新就绪，
        // 也不会替人上弦。模型门不动——它等的是清单，不是阻断。
        state.model_ready = false;
        if current_is_blocked {
            state.status = InitializationStatus::Blocked;
        } else if !state.data_ready && state.status == InitializationStatus::DataReady {
            state.status = InitializationStatus::Running;
        }
        added
    }

    /// 把本轮新查出来的遮蔽名单**追加**进当前清单（同 [`Self::merge_blockers`] 的理由）。
    ///
    /// 按字符串去重：遮蔽串的形状是 `{db_type}:{dbnum}:{project}:{path}`，同一个文件被
    /// 两轮都判为遮蔽是同一条，重复留只会让 `/health` 越读越长。返回真正追加的条数。
    pub fn merge_shadowed(&self, epoch_id: u64, shadowed: impl IntoIterator<Item = String>) -> usize {
        let mut state = self.state();
        if epoch_id == 0 || epoch_id != state.epoch_id {
            return 0;
        }
        let mut added = 0usize;
        for entry in shadowed {
            if state.shadowed.contains(&entry) {
                continue;
            }
            state.shadowed.push(entry);
            added += 1;
        }
        added
    }

    pub fn set_phase_totals(&self, epoch_id: u64, phases: impl IntoIterator<Item = DataPhase>) {
        let mut state = self.state();
        if epoch_id != state.epoch_id {
            return;
        }
        let mut totals = BTreeMap::new();
        for phase in phases {
            *totals.entry(phase).or_insert(0usize) += 1;
        }
        for (phase, total) in totals {
            state.phases.entry(phase).or_default().total = total;
        }
    }

    /// 把别的发现轮排进队列、本轮清单没再扫到的行收进当前 epoch。
    ///
    /// 两条发现路各自 `begin_discovery()`：启动 / 周期重扫在 `increment_manager`，人工执行在
    /// `manual_update`。后一轮装清单只认自己扫到的行；前一轮排进队列、后一轮没再扫到的
    /// （典型：`/update/execute` 排的 14 条从未初始化的库，紧跟其后的启动重扫因
    /// `auto_initialize_new_dbnums=false` 不入队）就带着旧 epoch 留在队里——[`Self::allows`]
    /// 要 epoch 相等，它们从此 `blocked_by_phase`，直到 300 s 后的周期重扫再盖一次章。
    /// 2026-09-14 ams7997 冷初始化实测：`/health` 一答话就 POST execute，14 条行干等了 5 分钟。
    ///
    /// 调用方先用 `BatchScheduler::adopt_stale_rows` 把行改盖成新 epoch，再把它们的
    /// `(phase, held)` 交到这里记账：阶段 total / pending 各加一，重算当前相；有一条
    /// 不是挂起的就把状态拨到 `Running`（人按的执行本来就已上弦），全是挂起行才保留
    /// `AwaitingTrigger`。清单期（`epoch_id` 对不上）什么都不动，返回 0。
    pub fn adopt_rows(
        &self,
        epoch_id: u64,
        rows: impl IntoIterator<Item = (DataPhase, bool)>,
    ) -> usize {
        let mut state = self.state();
        if epoch_id == 0 || epoch_id != state.epoch_id {
            return 0;
        }
        let mut adopted = 0usize;
        let mut any_unheld = false;
        for (phase, held) in rows {
            let counts = state.phases.entry(phase).or_default();
            counts.total += 1;
            counts.pending += 1;
            any_unheld |= !held;
            adopted += 1;
        }
        if adopted == 0 {
            return 0;
        }
        let current_is_blocked = Self::recompute_barrier(&mut state);
        if !state.data_ready {
            state.model_ready = false;
        }
        state.status = if current_is_blocked {
            InitializationStatus::Blocked
        } else if state.data_ready {
            state.status
        } else if any_unheld || state.status == InitializationStatus::Running {
            InitializationStatus::Running
        } else {
            InitializationStatus::AwaitingTrigger
        };
        adopted
    }

    /// 一个库的行重新排上了（必备数据库失败之后的自动重试，ADR-110）：摘掉当前清单里**只挡它自己**的那些阻断——
    /// 那是它上一次失败留下的，行既然又排上了就该让它出队；再失败会再挂一条。挡整相的阻断不动。返回摘掉几条；
    /// 清单期（`epoch_id` 对不上）与 epoch 0 什么都不动。
    ///
    /// 整面重扫装新清单时阻断是整份替换的，用不着这个。它给「有行在跑、不换清单」那条并入路用：不摘的话重试的那一行
    /// 并入活动清单以后被自己上一次失败的阻断挡着（[`Self::allows_dbnum`]），要等到下一次整份装清单（周期对账，最长 300 秒）
    /// 才出得了队。调用方要先把这一行记进清单（[`Self::adopt_rows`]）再调：屏障由这一行自己接着撑，不会因为阻断摘了
    /// 就让后面的相抢先。`failed` / `blocked` 计数是这份清单的流水，不回退。
    pub fn lift_scoped_blockers(&self, epoch_id: u64, dbnum: u32) -> usize {
        let mut state = self.state();
        if epoch_id == 0 || epoch_id != state.epoch_id {
            return 0;
        }
        let before = state.blockers.len();
        state
            .blockers
            .retain(|blocker| !(blocker.dbnum_scoped && blocker.dbnum == Some(dbnum)));
        let lifted = before - state.blockers.len();
        if lifted > 0 {
            let current_is_blocked = Self::recompute_barrier(&mut state);
            if current_is_blocked {
                state.status = InitializationStatus::Blocked;
            } else if state.data_ready {
                if matches!(
                    state.status,
                    InitializationStatus::Running
                        | InitializationStatus::AwaitingTrigger
                        | InitializationStatus::Blocked
                ) {
                    state.status = InitializationStatus::DataReady;
                }
            } else if state.status == InitializationStatus::Blocked {
                state.status = InitializationStatus::Running;
            }
        }
        lifted
    }

    pub fn data_ready(&self) -> bool {
        self.state().data_ready
    }

    /// Configure whether startup must finish a configured full-model pass
    /// before durable/on-demand model generation may begin.  This is process
    /// policy, so it survives manifest replacement within the same startup.
    pub fn configure_model_bootstrap(&self, required: bool) {
        let mut state = self.state();
        state.full_model_required = required;
        // 门的另一半「文件身份已解析」由 `install_manifest` / `mark_data_ready_without_manifest`
        // 负责；这里只按策略关门，或在清单已装好时开门。发现期（含 epoch 0 的初态）
        // 不开：epoch 0 靠 `model_generation_allowed` 的旁路，清单期等 `install_manifest`。
        if required {
            state.model_phase_open = false;
        } else if state.status != InitializationStatus::Discovering {
            state.model_phase_open = true;
        }
        state.model_ready = false;
    }

    /// Full/manual synchronization has already awaited its three global data
    /// phases before the incremental manager is created, so it has no manifest
    /// rows to reconstruct.  Record that fact explicitly instead of relying on
    /// the legacy epoch-zero bypass for model writes.
    pub fn mark_data_ready_without_manifest(&self) {
        let mut state = self.state();
        if state.epoch_id == 0 {
            state.data_ready = true;
            state.status = InitializationStatus::DataReady;
            state.model_phase_open = !state.full_model_required;
        }
    }

    /// Wait for the installed data manifest to settle.  A blocked phase stays
    /// observable through health while the watcher is alive; a later complete
    /// scan installs a new epoch and releases this wait.
    pub async fn wait_for_data_ready(&self) {
        loop {
            if self.data_ready() {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn wait_for_model_ready(&self) {
        loop {
            if self.state().model_ready {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// Release durable model work after the configured startup-wide full model
    /// pass.  For deployments without that pass, the manifest opens this gate
    /// automatically as soon as it is installed (ADR-058 D7: file identity
    /// resolved, not data settled), so this explicit call is a no-op there.
    /// It still requires `data_ready`: it also moves `status` to `ModelRunning`,
    /// and `allows()` would then refuse every data phase still pending.
    pub fn open_model_phase(&self) -> bool {
        let mut state = self.state();
        if !state.data_ready || state.model_in_flight {
            return false;
        }
        state.model_phase_open = true;
        state.status = InitializationStatus::ModelRunning;
        true
    }

    pub fn begin_full_model(&self) -> bool {
        let mut state = self.state();
        if !state.data_ready || state.model_in_flight {
            return false;
        }
        state.model_in_flight = true;
        state.status = InitializationStatus::ModelRunning;
        state.model_ready = false;
        true
    }

    pub fn end_full_model(&self) {
        let mut state = self.state();
        state.model_in_flight = false;
        if state.data_ready {
            state.status = InitializationStatus::DataReady;
        }
    }

    /// 模型写入准入。ADR-058 D7：不看 `data_ready`——数据链（Meta → Design 摄入）与
    /// 模型链并行，模型面只等清单装好（`model_phase_open`）。仍然挡它的只有进行中的
    /// 全量模型（`model_in_flight`）与启动策略要求的全量前置（`full_model_required`）。
    pub fn model_generation_allowed(&self) -> bool {
        let state = self.state();
        !state.model_in_flight
            && ((state.epoch_id == 0 && !state.full_model_required) || state.model_phase_open)
    }

    /// Room/spatial post-processing is one barrier later than model writes.
    /// Epoch zero preserves the standalone Python/full-sync compatibility path,
    /// which does not install an incremental manifest.
    pub fn postprocess_allowed(&self) -> bool {
        let state = self.state();
        state.epoch_id == 0
            || (state.data_ready && state.model_ready && !state.startup_rooms_pending)
    }

    pub fn mark_model_running(&self) -> bool {
        let mut state = self.state();
        if !state.data_ready || !state.model_phase_open {
            return false;
        }
        state.status = InitializationStatus::ModelRunning;
        state.model_ready = false;
        true
    }

    pub fn mark_model_ready(&self) -> bool {
        let mut state = self.state();
        if state.data_ready
            && state.model_phase_open
            && !state.startup_reconcile_pending
            && !state.startup_rooms_pending
        {
            let changed = !state.model_ready;
            state.status = InitializationStatus::ModelReady;
            state.model_ready = true;
            changed
        } else {
            false
        }
    }

    /// 服务启动宣告「模型凭证复核还没跑完」：从此到 [`Self::settle_startup_reconcile`]
    /// 之间 `model_ready` 置不上，worker 空闲轮照常消化积压，只是不能宣告收敛。
    /// 必须在 worker 起来之前调，否则第一圈空闲轮就可能抢先置位。
    pub fn begin_startup_reconcile(&self) {
        let mut state = self.state();
        state.startup_reconcile_pending = true;
        state.model_ready = false;
        // 上一份覆盖面在这一刻作废：复核重跑期间摆着上一轮的数，比什么都不摆更糟。
        state.startup_coverage = None;
    }

    /// 落地本次启动核到的覆盖面。与 [`Self::settle_startup_reconcile`] 分开两步：
    /// 落地覆盖面是「核出了什么」，settle 是「已经排过了」——后者哪条出口都得走到，
    /// 前者只有复核函数自己给得出。
    pub fn record_startup_coverage(&self, coverage: StartupCoverage) {
        self.state().startup_coverage = Some(coverage);
    }

    /// 启动复核落地（成功、取数失败、无凭证记录都算落地——它是「已经排过了」，不是
    /// 「排成功了」）。不调这一下 `model_ready` 永远起不来，所以复核函数的每条出口都
    /// 得走到它。
    pub fn settle_startup_reconcile(&self) {
        let mut state = self.state();
        state.startup_reconcile_pending = false;
    }

    pub fn startup_reconcile_pending(&self) -> bool {
        self.state().startup_reconcile_pending
    }

    pub fn begin_startup_rooms(&self) {
        let mut state = self.state();
        state.startup_rooms_pending = true;
        state.model_ready = false;
        state.room_bootstrap = StartupRoomBootstrap {
            status: "initializing",
            ..Default::default()
        };
    }

    pub fn set_startup_room_totals(&self, dbnums_total: usize, roots_total: usize) {
        let mut state = self.state();
        state.room_bootstrap.dbnums_total = dbnums_total;
        state.room_bootstrap.roots_total = roots_total;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_startup_room_progress(
        &self,
        dbnums_done: usize,
        dbnums_failed: usize,
        roots_ready: usize,
        roots_failed: usize,
        current_dbnum: Option<u32>,
        stage: impl Into<String>,
        room_edges_written: usize,
        elapsed_ms: u128,
        rss_mib: Option<u64>,
    ) {
        let mut state = self.state();
        let progress = &mut state.room_bootstrap;
        progress.dbnums_done = dbnums_done;
        progress.dbnums_failed = dbnums_failed;
        progress.roots_ready = roots_ready;
        progress.roots_failed = roots_failed;
        progress.current_dbnum = current_dbnum;
        progress.stage = Some(stage.into());
        progress.room_edges_written = room_edges_written;
        progress.elapsed_ms = elapsed_ms;
        progress.rss_mib = rss_mib;
    }

    pub fn fail_startup_rooms(&self, status: &'static str, reason: impl Into<String>) {
        debug_assert!(matches!(status, "partial" | "blocked"));
        let mut state = self.state();
        state.startup_rooms_pending = true;
        state.model_ready = false;
        state.room_bootstrap.status = status;
        state.room_bootstrap.current_dbnum = None;
        state.room_bootstrap.stage = Some("failed".into());
        let reason = reason.into();
        if state.room_bootstrap.failure_samples.len() < 32 {
            state.room_bootstrap.failure_samples.push(reason);
        }
    }

    pub fn observe_startup_room_transaction_bytes(&self, bytes: usize) {
        let mut state = self.state();
        state.room_bootstrap.max_transaction_bytes =
            state.room_bootstrap.max_transaction_bytes.max(bytes);
    }

    pub fn settle_startup_rooms(&self) {
        let mut state = self.state();
        state.startup_rooms_pending = false;
        state.room_bootstrap.status = "ready";
        state.room_bootstrap.current_dbnum = None;
        state.room_bootstrap.stage = Some("complete".into());
    }

    pub fn begin_room_resident_gate(&self) {
        self.state().design_blocked_until_resident_ready = true;
    }

    pub fn release_room_resident_gate(&self) {
        self.state().design_blocked_until_resident_ready = false;
    }

    pub fn startup_rooms_pending(&self) -> bool {
        self.state().startup_rooms_pending
    }

    /// 启动主线判定数据清单「受阻且没有批次在跑」、放弃等待降级进入监听（09-04 审核 #10）。
    ///
    /// 只记一句理由给 `/health` 与完成横幅看；**不动** `data_ready`、不清 `blockers`——阻断
    /// 是真的，降级只是主线不再为它挂死。`data_ready` 随后由清单自己置位（阻断解除、
    /// 重扫换纪元），`mark_model_ready` 照旧等它。
    pub fn mark_startup_data_wait_degraded(&self, reason: impl Into<String>) {
        self.state().startup_data_wait_degraded = Some(reason.into());
    }

    pub fn snapshot(&self) -> InitializationSnapshot {
        let state = self.state();
        InitializationSnapshot {
            epoch_id: state.epoch_id,
            status: state.status.as_str(),
            current_phase: state.current_phase.map(DataPhase::as_str),
            data_ready: state.data_ready,
            model_ready: state.model_ready,
            model_in_flight: state.model_in_flight,
            model_phase_open: state.model_phase_open,
            startup_reconcile_pending: state.startup_reconcile_pending,
            startup_rooms_pending: state.startup_rooms_pending,
            room_bootstrap: state.room_bootstrap.clone(),
            startup: state.startup_coverage.clone(),
            startup_data_wait_degraded: state.startup_data_wait_degraded.clone(),
            phases: state
                .phases
                .iter()
                .map(|(phase, counts)| (phase.as_str(), counts.clone()))
                .collect(),
            blockers: state.blockers.iter().map(PhaseBlocker::rendered).collect(),
            blocked_by: state.blockers.clone(),
            shadowed: state.shadowed.clone(),
        }
    }
}

/// Typed model-write rejection shared by REST, Python and background drains.
#[derive(Debug, Clone)]
pub struct InitializationNotReady {
    pub snapshot: InitializationSnapshot,
}

impl std::fmt::Display for InitializationNotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "initialization_not_ready: status={} epoch={} current_phase={} blockers={}",
            self.snapshot.status,
            self.snapshot.epoch_id,
            self.snapshot.current_phase.unwrap_or("none"),
            self.snapshot.blockers.join(" | ")
        )
    }
}

impl std::error::Error for InitializationNotReady {}

pub fn require_model_generation() -> Result<(), InitializationNotReady> {
    let coordinator = InitializationCoordinator::global();
    if coordinator.model_generation_allowed() {
        Ok(())
    } else {
        Err(InitializationNotReady {
            snapshot: coordinator.snapshot(),
        })
    }
}

pub fn require_postprocess() -> Result<(), InitializationNotReady> {
    let coordinator = InitializationCoordinator::global();
    if coordinator.postprocess_allowed() {
        Ok(())
    } else {
        Err(InitializationNotReady {
            snapshot: coordinator.snapshot(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueCandidate {
    pub project: String,
    pub dbnum: u32,
    pub path: PathBuf,
}

/// [`select_catalogue_candidates`] 的一条阻断。
///
/// 它跨 DICT（meta 相）与 CATA（catalogue 相）复用，所以自己不知道相；相由调用方
/// 在 [`Self::into_phase`] 时补上。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueBlocker {
    pub dbnum: Option<u32>,
    pub project: Option<String>,
    pub message: String,
}

impl CatalogueBlocker {
    fn new(message: impl Into<String>) -> Self {
        Self {
            dbnum: None,
            project: None,
            message: message.into(),
        }
    }

    fn with_dbnum(mut self, dbnum: u32) -> Self {
        self.dbnum = Some(dbnum);
        self
    }

    fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn into_phase(self, phase: DataPhase) -> PhaseBlocker {
        PhaseBlocker {
            phase,
            dbnum: self.dbnum,
            project: self.project,
            task_id: None,
            reason_ref: None,
            message: self.message,
            dbnum_scoped: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueSelection {
    pub selected: Vec<CatalogueCandidate>,
    pub shadowed: Vec<CatalogueCandidate>,
    pub blockers: Vec<CatalogueBlocker>,
}

/// Resolve the repository's naked-dbnum limitation before any observation is
/// written.  Same-project duplicates always block; cross-project collisions are
/// decided by project rank.
///
/// Rank is `catalogue_project_priority` first, then every remaining project of
/// the MDB closure (`included_projects`; ADR-078: the main project first, then
/// the declared projects in CURD order) in that order.  The explicit list is
/// an override layer, not the whole ranking: leaving a project out of it means
/// "no opinion", not "unrankable".  `versioned_db::database` already builds its
/// full-sync project order exactly this way, and the config changelog has
/// documented this key's default as "same order as the project list" since
/// it was introduced.  While this function alone treated an unlisted project as
/// unrankable, one name missing from the list blocked the whole Catalogue phase
/// — and with it every Design batch behind the barrier.
pub fn select_catalogue_candidates(
    candidates: impl IntoIterator<Item = CatalogueCandidate>,
    included_projects: &[String],
    priority: &[String],
) -> CatalogueSelection {
    let included: HashSet<String> = included_projects
        .iter()
        .map(|project| project.trim().to_ascii_lowercase())
        .collect();
    let mut rank = HashMap::new();
    let mut blockers = Vec::new();
    for (index, project) in priority.iter().enumerate() {
        let key = project.trim().to_ascii_lowercase();
        if key.is_empty() || !included.contains(&key) {
            blockers.push(
                CatalogueBlocker::new(format!("catalogue_project_priority 含未知项目 {project:?}"))
                    .with_project(project.clone()),
            );
            continue;
        }
        if rank.insert(key.clone(), index).is_some() {
            blockers.push(
                CatalogueBlocker::new(format!("catalogue_project_priority 重复项目 {project:?}"))
                    .with_project(project.clone()),
            );
        }
    }
    // Offsets start past the explicit list so a named project always outranks an
    // unnamed one; `or_insert` keeps the first occurrence when the list repeats
    // a name.
    for (offset, project) in included_projects.iter().enumerate() {
        let key = project.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        rank.entry(key).or_insert(priority.len() + offset);
    }

    let mut by_dbnum: BTreeMap<u32, Vec<CatalogueCandidate>> = BTreeMap::new();
    let mut seen_project_dbnum: HashMap<(String, u32), PathBuf> = HashMap::new();
    let mut extract_shadowed = Vec::new();
    let included_candidates: Vec<CatalogueCandidate> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let project_key = candidate.project.trim().to_ascii_lowercase();
            if !included.contains(&project_key) {
                blockers.push(
                    CatalogueBlocker::new(format!(
                        "元件库候选归属项目不在 MDB 闭包里: {} dbnum={}",
                        candidate.project, candidate.dbnum
                    ))
                    .with_dbnum(candidate.dbnum)
                    .with_project(candidate.project.clone()),
                );
                return None;
            }
            Some(candidate)
        })
        .collect();
    let collapsed = crate::data_interface::extract_family::collapse_extract_families(
        included_candidates.iter().map(|candidate| {
            (
                candidate.project.clone(),
                candidate.dbnum,
                candidate.path.clone(),
            )
        }),
    );
    for mismatch in &collapsed.mismatches {
        // 两个号本来就对不上，挂哪个都是挑边。挂 header：`collapse_extract_families`
        // 把它记进 `duplicate_keys` 用的就是 header，管线其余部分也按它认库。
        blockers.push(
            CatalogueBlocker::new(format!(
                "CATA/DICT 文件名库号与文件头不一致: {} filename={} header={}",
                mismatch.path.display(),
                mismatch.filename_dbnum,
                mismatch.header_dbnum
            ))
            .with_dbnum(mismatch.header_dbnum),
        );
    }
    let mut by_path: HashMap<PathBuf, CatalogueCandidate> = included_candidates
        .into_iter()
        .map(|candidate| (candidate.path.clone(), candidate))
        .collect();
    for parent in &collapsed.shadowed_parents {
        if let Some(candidate) = by_path.remove(parent) {
            extract_shadowed.push(candidate);
        }
    }
    for alias in &collapsed.shadowed_aliases {
        if let Some(candidate) = by_path.remove(alias) {
            extract_shadowed.push(candidate);
        }
    }
    for key in &collapsed.duplicate_keys {
        let paths: Vec<String> = by_path
            .values()
            .filter(|candidate| {
                candidate.dbnum == key.1 && candidate.project.trim().eq_ignore_ascii_case(&key.0)
            })
            .map(|candidate| candidate.path.display().to_string())
            .collect();
        blockers.push(
            CatalogueBlocker::new(format!(
                "项目 {} 内 CATA/DICT dbnum={} 有多个抽取或副本: {}",
                key.0,
                key.1,
                paths.join(" / ")
            ))
            .with_dbnum(key.1)
            .with_project(key.0.clone()),
        );
    }
    for sel in collapsed.selected {
        if collapsed
            .duplicate_keys
            .contains(&(sel.project.clone(), sel.dbnum))
        {
            continue;
        }
        let Some(candidate) = by_path.remove(&sel.leaf_path) else {
            continue;
        };
        let project_key = candidate.project.trim().to_ascii_lowercase();
        if let Some(previous) =
            seen_project_dbnum.insert((project_key, candidate.dbnum), candidate.path.clone())
        {
            blockers.push(
                CatalogueBlocker::new(format!(
                    "项目 {} 内 CATA/DICT dbnum={} 有多个文件: {} / {}",
                    candidate.project,
                    candidate.dbnum,
                    previous.display(),
                    candidate.path.display()
                ))
                .with_dbnum(candidate.dbnum)
                .with_project(candidate.project.clone()),
            );
        }
        by_dbnum.entry(candidate.dbnum).or_default().push(candidate);
    }

    let mut selected = Vec::new();
    let mut shadowed = Vec::new();
    for (dbnum, mut group) in by_dbnum {
        if group.len() == 1 {
            selected.push(group.pop().expect("one candidate"));
            continue;
        }
        group.sort_by_key(|candidate| {
            rank.get(&candidate.project.trim().to_ascii_lowercase())
                .copied()
                .unwrap_or(usize::MAX)
        });
        let Some(winner_rank) = rank
            .get(&group[0].project.trim().to_ascii_lowercase())
            .copied()
        else {
            blockers.push(
                CatalogueBlocker::new(format!(
                    "跨项目 CATA/DICT dbnum={dbnum} 冲突，但候选归属项目名为空，\
                     排不进闭包项目顺序"
                ))
                .with_dbnum(dbnum),
            );
            continue;
        };
        let tied = group.iter().filter(|candidate| {
            rank.get(&candidate.project.trim().to_ascii_lowercase())
                .copied()
                == Some(winner_rank)
        });
        if tied.count() != 1 {
            blockers.push(
                CatalogueBlocker::new(format!("跨项目 CATA/DICT dbnum={dbnum} 优先级仍有歧义"))
                    .with_dbnum(dbnum),
            );
            continue;
        }
        selected.push(group.remove(0));
        shadowed.extend(group);
    }
    shadowed.extend(extract_shadowed);
    selected.sort_by_key(|candidate| candidate.dbnum);
    shadowed.sort_by_key(|candidate| candidate.dbnum);
    CatalogueSelection {
        selected,
        shadowed,
        blockers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coordinator() -> InitializationCoordinator {
        InitializationCoordinator {
            state: Mutex::new(CoordinatorState::default()),
        }
    }

    fn candidate(project: &str, dbnum: u32, path: &str) -> CatalogueCandidate {
        CatalogueCandidate {
            project: project.into(),
            dbnum,
            path: path.into(),
        }
    }

    #[test]
    fn phases_are_dependency_ordered() {
        assert!(DataPhase::Meta < DataPhase::Catalogue);
        assert!(DataPhase::Catalogue < DataPhase::Design);
        assert_eq!(DataPhase::of_db_type("DICT"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("COMM"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("MISC"), DataPhase::Meta);
        assert_eq!(DataPhase::of_db_type("CATA"), DataPhase::Catalogue);
        assert_eq!(DataPhase::of_db_type("DESI"), DataPhase::Design);
    }

    /// 2026-09-14 ams7997 冷初始化那 5 分钟：`/update/execute` 排的行盖着 epoch 1，启动重扫
    /// 紧跟着开了 epoch 2、装了一份空清单（auto_initialize 关着，它自己一条都不排）——
    /// 协调器于是 data_ready、往模型相走，那 14 条行 `allows()` 永远为假。收养之后：阶段
    /// 计数补上、当前相回到 meta、状态回到 Running，`allows(meta)` 立刻为真。
    #[test]
    fn adopting_rows_from_a_superseded_epoch_reopens_the_data_phase() {
        let coordinator = coordinator();
        let stale = coordinator.begin_discovery();
        coordinator.install_manifest(stale, [DataPhase::Meta, DataPhase::Design], false, []);
        let current = coordinator.begin_discovery();
        coordinator.install_manifest(current, [], false, []);
        let before = coordinator.snapshot();
        assert!(
            before.data_ready,
            "空清单：数据链直接就绪，正是把旧行晾在一边的形状"
        );
        assert!(
            !coordinator.allows(DataPhase::Meta, stale),
            "旧 epoch 的行不放行"
        );

        let adopted = coordinator.adopt_rows(
            current,
            [
                (DataPhase::Meta, false),
                (DataPhase::Meta, false),
                (DataPhase::Design, false),
            ],
        );
        assert_eq!(adopted, 3);
        let after = coordinator.snapshot();
        assert_eq!(after.status, "running");
        assert_eq!(after.current_phase, Some("meta"));
        assert!(!after.data_ready);
        assert_eq!(after.phases["meta"].total, 2);
        assert_eq!(after.phases["meta"].pending, 2);
        assert_eq!(after.phases["design"].total, 1);
        assert!(coordinator.allows(DataPhase::Meta, current));
        assert!(
            !coordinator.allows(DataPhase::Design, current),
            "design 仍排在 meta 之后"
        );
        // 收养的是排队行，随后照常出队对账：meta 清零后当前相前移，走既有的屏障重扫。
        coordinator.reconcile_pending(current, [(DataPhase::Design, false)]);
        assert_eq!(coordinator.snapshot().current_phase, Some("design"));
        assert!(coordinator.take_rescan_requested());
    }

    /// 全是挂起行（重扫排的）被收养时不许替人上弦：状态停在 awaiting_trigger，等真实触发。
    /// 有一条不是挂起的（人按的执行）就拨到 running——那条行入队时本来就已经上过弦。
    #[test]
    fn adopting_only_held_rows_keeps_the_trigger_gate_closed() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert_eq!(
            coordinator.adopt_rows(epoch, [(DataPhase::Design, true)]),
            1
        );
        assert_eq!(coordinator.snapshot().status, "awaiting_trigger");
        assert!(!coordinator.allows(DataPhase::Design, epoch));
        coordinator.arm();
        assert!(coordinator.allows(DataPhase::Design, epoch));

        let mixed = self::coordinator();
        let epoch = mixed.begin_discovery();
        mixed.install_manifest(epoch, [], false, []);
        assert_eq!(
            mixed.adopt_rows(
                epoch,
                [(DataPhase::Design, true), (DataPhase::Design, false)]
            ),
            2
        );
        assert_eq!(mixed.snapshot().status, "running");
    }

    /// ADR-110：`startup_autorun = false` 的站点启动时，清单整份挂着装进来；里面有带「启动必做」标记的 Meta 行时，
    /// 重扫把清单拨到运行（`arm`），Meta 相过得了阶段闸、设计库照旧过不了。Meta 跑完要一轮换阶段重扫；那一轮
    /// 只剩挂起的设计库行、没有标记行，清单按 `hold` 装，回到「等触发」——和这一轮之前一样。
    #[test]
    fn a_held_manifest_armed_for_startup_musts_runs_meta_then_awaits_trigger_again() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Meta, DataPhase::Meta, DataPhase::Design],
            true,
            [],
        );
        assert_eq!(coordinator.snapshot().status, "awaiting_trigger");
        assert!(
            !coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(8191)),
            "整份挂着的清单谁都不放"
        );

        coordinator.arm();
        assert_eq!(coordinator.snapshot().status, "running");
        assert!(coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(8191)));
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "阶段闸照旧：Meta 没跑完，设计库不放"
        );

        // Meta 两行都跑完，队里只剩那条挂起的设计库行：换阶段，要一轮重扫，重扫之前谁都不放。
        coordinator.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        assert!(coordinator.rescan_requested(), "换阶段要一轮重扫");
        assert_eq!(coordinator.snapshot().status, "discovering");
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)));

        // 换阶段重扫：Meta 都是最新，没有标记行；设计库那一行还挂着，清单按 hold 装。
        let next = coordinator.begin_discovery();
        coordinator.install_manifest(next, [DataPhase::Design], true, []);
        let after = coordinator.snapshot();
        assert_eq!(after.status, "awaiting_trigger");
        assert_eq!(after.current_phase, Some("design"));
        assert!(!after.data_ready, "设计库没入，数据清单不算就绪");
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, next, Some(8000)),
            "设计库的行照旧等触发"
        );
        assert!(!coordinator.rescan_requested(), "装完清单不再要重扫");
    }

    /// ADR-110：必备数据库失败之后自动重试，重试的那一行并入活动清单（有别的行在跑、不换清单）时，要摘掉它上一次
    /// 失败留下的、只挡它自己的阻断，不然它被自己的旧阻断挡着出不了队。只摘这一个库的：别的库的、挡整相的都不动；
    /// 屏障由并进来的那一行接着撑，后面的相不会抢先。
    #[test]
    fn a_retried_library_sheds_only_its_own_scoped_blockers() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Meta, DataPhase::Meta, DataPhase::Design],
            false,
            [],
        );
        // 5100 失败了：只挡它自己；另一个库 6002 也失败了。
        coordinator.mark_failed(epoch, PhaseBlocker::new(DataPhase::Meta, "文件被占用").scoped_to(5100));
        coordinator.mark_failed(epoch, PhaseBlocker::new(DataPhase::Meta, "解析失败").scoped_to(6002));
        coordinator.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        assert!(!coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(5100)));
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "Meta 还有库没入，设计库不放"
        );

        assert_eq!(coordinator.lift_scoped_blockers(0, 5100), 0, "epoch 0 不动");
        assert_eq!(coordinator.lift_scoped_blockers(epoch + 1, 5100), 0, "对不上号不动");
        assert!(!coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(5100)));

        // 重试的那一行先记进清单，再摘它的旧阻断。
        assert_eq!(coordinator.adopt_rows(epoch, [(DataPhase::Meta, false)]), 1);
        assert_eq!(coordinator.lift_scoped_blockers(epoch, 5100), 1);
        assert!(
            coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(5100)),
            "旧阻断摘了，重试的行出得了队"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(6002)),
            "别的库的阻断不动"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "屏障还在 Meta：设计库不会抢先"
        );
        assert_eq!(coordinator.lift_scoped_blockers(epoch, 5100), 0, "摘过了，再摘没有");

        // 挡整相的阻断（扫描期认不准是谁的错）不归这里管，带着库号也不摘。
        let whole = self::coordinator();
        let epoch = whole.begin_discovery();
        whole.install_manifest(
            epoch,
            [DataPhase::Meta],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "同号多文件").with_dbnum(5100)],
        );
        assert_eq!(whole.lift_scoped_blockers(epoch, 5100), 0);
        assert_eq!(whole.snapshot().status, "blocked");
    }

    /// 清单期（epoch 对不上）与 epoch 0 都不收：收进去的行会被下一次 `install_manifest`
    /// 清零，计数只会错。被阻断的相收养后仍是 blocked——收养不是放行。
    #[test]
    fn adoption_refuses_stale_epochs_and_respects_blockers() {
        let coordinator = coordinator();
        assert_eq!(coordinator.adopt_rows(0, [(DataPhase::Meta, false)]), 0);
        let old = coordinator.begin_discovery();
        let current = coordinator.begin_discovery();
        coordinator.install_manifest(current, [], false, []);
        assert_eq!(coordinator.adopt_rows(old, [(DataPhase::Meta, false)]), 0);
        assert!(
            coordinator.snapshot().data_ready,
            "对不上号的收养不许改任何状态"
        );

        let blocked = self::coordinator();
        let epoch = blocked.begin_discovery();
        blocked.install_manifest(
            epoch,
            [],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "DICT unreadable")],
        );
        assert_eq!(blocked.adopt_rows(epoch, [(DataPhase::Meta, false)]), 1);
        assert_eq!(blocked.snapshot().status, "blocked");
        assert!(!blocked.allows(DataPhase::Meta, epoch));
    }

    #[test]
    fn old_epoch_cannot_satisfy_new_manifest() {
        let coordinator = coordinator();
        let old = coordinator.begin_discovery();
        coordinator.install_manifest(old, [DataPhase::Meta], false, []);
        let new = coordinator.begin_discovery();
        coordinator.install_manifest(new, [DataPhase::Catalogue], false, []);
        coordinator.reconcile_pending(old, []);
        let snapshot = coordinator.snapshot();
        assert_eq!(snapshot.epoch_id, new);
        assert_eq!(snapshot.current_phase, Some("catalogue"));
        assert!(!snapshot.data_ready);
    }

    #[test]
    fn a_blocked_meta_phase_never_admits_design() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "DICT unreadable")],
        );
        assert!(!coordinator.allows(DataPhase::Design, epoch));
        assert_eq!(coordinator.snapshot().current_phase, Some("meta"));
    }

    #[test]
    fn a_catalogue_blocker_does_not_prevent_meta_from_settling_first() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Meta, DataPhase::Catalogue, DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Catalogue, "duplicate CATA")],
        );
        assert!(coordinator.allows(DataPhase::Meta, epoch));
        assert!(!coordinator.allows(DataPhase::Catalogue, epoch));
        assert!(!coordinator.allows(DataPhase::Design, epoch));
    }

    #[test]
    fn one_real_trigger_arms_the_whole_manifest() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Meta, DataPhase::Catalogue, DataPhase::Design],
            true,
            [],
        );
        assert!(!coordinator.allows(DataPhase::Meta, epoch));
        coordinator.arm();
        assert!(coordinator.allows(DataPhase::Meta, epoch));
    }

    #[test]
    fn configured_full_model_keeps_all_model_writes_closed_until_completion() {
        let coordinator = coordinator();
        coordinator.configure_model_bootstrap(true);
        coordinator.mark_data_ready_without_manifest();
        assert!(coordinator.data_ready());
        assert!(!coordinator.model_generation_allowed());
        assert!(!coordinator.mark_model_ready());
        assert!(!coordinator.snapshot().model_ready);

        assert!(coordinator.open_model_phase());
        assert!(coordinator.model_generation_allowed());
        assert!(coordinator.mark_model_ready());
        assert!(coordinator.snapshot().model_ready);
    }

    /// ADR-058 D7：模型门跟着清单开，不跟着数据相清零开。清单里还压着 Meta / Design
    /// 行时模型写入已准入；仍等数据的只有收敛宣告（`mark_model_ready`）与房间。
    #[test]
    fn model_gate_opens_with_the_manifest_not_with_data_ready() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        assert!(
            !coordinator.model_generation_allowed(),
            "发现期（身份还没解析完）模型门必须关着"
        );
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        assert!(!coordinator.data_ready());
        assert!(coordinator.allows(DataPhase::Meta, epoch), "数据链照常放行");
        assert!(
            coordinator.model_generation_allowed(),
            "清单装好即开模型门，不等 Meta → Design 摄完"
        );
        assert!(
            !coordinator.mark_model_ready(),
            "收敛宣告仍要 data_ready：数据尾事务还会往模型积压添行"
        );
        assert!(
            !coordinator.postprocess_allowed(),
            "房间仍排在数据与模型之后"
        );
        assert_eq!(coordinator.snapshot().status, "running");

        // 数据链全部落地后收敛才可宣告；模型门自始至终没有关过。
        let settled = coordinator.begin_discovery();
        coordinator.install_manifest(settled, [], false, []);
        assert!(coordinator.data_ready());
        assert!(coordinator.model_generation_allowed());
        assert!(coordinator.mark_model_ready());
        assert!(coordinator.postprocess_allowed());
    }

    /// 数据相被挡（头部不可读、同号重复）不是模型面的事：模型门保持打开，
    /// 只有收敛被打回。
    #[test]
    fn a_blocked_data_phase_does_not_close_the_model_gate() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "DICT unreadable")],
        );
        assert_eq!(coordinator.snapshot().status, "blocked");
        assert!(!coordinator.data_ready());
        assert!(coordinator.model_generation_allowed());

        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(DataPhase::Design, "DESI header unreadable").with_dbnum(8191),
        );
        assert!(coordinator.model_generation_allowed());
        assert!(!coordinator.snapshot().model_ready);
        assert!(!coordinator.mark_model_ready());
    }

    /// 策略要求的全量前置仍是硬门：清单装好也不开，直到显式 `open_model_phase`。
    #[test]
    fn a_required_full_model_pass_still_closes_the_gate_after_the_manifest() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta], false, []);
        assert!(coordinator.model_generation_allowed());
        coordinator.configure_model_bootstrap(true);
        assert!(!coordinator.model_generation_allowed());
        let next = coordinator.begin_discovery();
        coordinator.install_manifest(next, [], false, []);
        assert!(coordinator.data_ready());
        assert!(!coordinator.model_generation_allowed());
        assert!(coordinator.open_model_phase());
        assert!(coordinator.model_generation_allowed());
    }

    #[test]
    fn model_ready_waits_for_the_startup_reconcile_to_settle() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert!(coordinator.data_ready());
        assert!(coordinator.model_generation_allowed());

        coordinator.begin_startup_reconcile();
        assert!(coordinator.startup_reconcile_pending());
        assert!(coordinator.model_generation_allowed());
        assert!(!coordinator.mark_model_ready());
        assert!(!coordinator.snapshot().model_ready);
        assert!(coordinator.snapshot().startup_reconcile_pending);

        coordinator.settle_startup_reconcile();
        assert!(!coordinator.startup_reconcile_pending());
        assert!(coordinator.mark_model_ready());
        assert!(coordinator.snapshot().model_ready);
        assert!(!coordinator.snapshot().startup_reconcile_pending);
    }

    #[test]
    fn project_room_barrier_blocks_model_ready_until_rooms_settle() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        coordinator.begin_startup_rooms();
        assert!(
            !coordinator.mark_model_ready(),
            "room-enabled kv-mem must not advertise model_ready before startup rooms settle"
        );
        assert!(!coordinator.snapshot().model_ready);
        assert!(coordinator.snapshot().startup_rooms_pending);
        assert!(!coordinator.postprocess_allowed());

        coordinator.settle_startup_rooms();
        assert!(!coordinator.snapshot().startup_rooms_pending);
        assert!(coordinator.mark_model_ready());
        assert!(coordinator.snapshot().model_ready);
        assert!(coordinator.postprocess_allowed());
    }

    #[test]
    fn beginning_the_startup_reconcile_retracts_an_early_model_ready() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert!(coordinator.mark_model_ready());

        coordinator.begin_startup_reconcile();
        assert!(!coordinator.snapshot().model_ready);
        assert!(!coordinator.postprocess_allowed());
    }

    #[test]
    fn postprocessing_waits_for_model_settlement() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert!(coordinator.data_ready());
        assert!(coordinator.model_generation_allowed());
        assert!(!coordinator.postprocess_allowed());

        assert!(coordinator.mark_model_ready());
        assert!(coordinator.postprocess_allowed());
    }

    #[test]
    fn earlier_data_epoch_waits_for_an_in_flight_full_model_to_settle() {
        let coordinator = coordinator();
        coordinator.mark_data_ready_without_manifest();
        assert!(coordinator.begin_full_model());
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta], false, []);
        assert!(!coordinator.allows(DataPhase::Meta, epoch));
        coordinator.end_full_model();
        assert!(coordinator.allows(DataPhase::Meta, epoch));
    }

    #[test]
    fn cross_project_collision_uses_explicit_priority() {
        let result = select_catalogue_candidates(
            [
                candidate("Main", 7000, "main7000"),
                candidate("Catalogue", 7000, "cat7000"),
                candidate("Catalogue", 7001, "cat7001"),
            ],
            &["Main".into(), "Catalogue".into()],
            &["Catalogue".into(), "Main".into()],
        );
        assert!(result.blockers.is_empty(), "{:?}", result.blockers);
        assert_eq!(result.selected.len(), 2);
        assert_eq!(result.selected[0].project, "Catalogue");
        assert_eq!(result.shadowed, vec![candidate("Main", 7000, "main7000")]);
    }

    /// An unwritten priority list is "no opinion", not "unrankable": the naked
    /// dbnum tie-break has always been "whoever comes first in
    /// `included_projects`", which is what the full-sync path does too.
    /// Blocking instead turns one name missing from the config into a stalled
    /// Catalogue phase, and every Design batch waits behind that barrier.
    ///
    /// Candidates are handed in back-to-front on purpose: the winner must come
    /// from the configured project order, not from iteration order.
    #[test]
    fn cross_project_collision_falls_back_to_included_project_order() {
        let result = select_catalogue_candidates(
            [
                candidate("Catalogue", 7000, "cat7000"),
                candidate("Main", 7000, "main7000"),
            ],
            &["Main".into(), "Catalogue".into()],
            &[],
        );
        assert!(result.blockers.is_empty(), "{:?}", result.blockers);
        assert_eq!(result.selected, vec![candidate("Main", 7000, "main7000")]);
        assert_eq!(
            result.shadowed,
            vec![candidate("Catalogue", 7000, "cat7000")]
        );
    }

    /// The explicit list only reorders the projects it names; the rest keep
    /// their `included_projects` order behind them.  Both halves have to be
    /// live, or a half-written list silently becomes an all-or-nothing switch.
    #[test]
    fn a_partial_priority_list_ranks_the_rest_by_included_project_order() {
        let result = select_catalogue_candidates(
            [
                candidate("Main", 7000, "main7000"),
                candidate("Catalogue", 7000, "cat7000"),
                candidate("ZDJ", 7000, "zdj7000"),
                candidate("Catalogue", 7001, "cat7001"),
                candidate("Main", 7001, "main7001"),
            ],
            &["Main".into(), "Catalogue".into(), "ZDJ".into()],
            &["ZDJ".into()],
        );
        assert!(result.blockers.is_empty(), "{:?}", result.blockers);
        assert_eq!(
            result.selected,
            vec![
                // Named, so it beats Main even though Main leads the included list.
                candidate("ZDJ", 7000, "zdj7000"),
                // Neither is named, so the included order decides.
                candidate("Main", 7001, "main7001"),
            ]
        );
        assert_eq!(result.shadowed.len(), 3, "{:?}", result.shadowed);
    }

    /// A name that is not in `included_projects` still blocks.  It is a typo,
    /// not an omission, and the two want opposite handling — an omission now
    /// falls back to the included order, so the typo has to stay loud.
    #[test]
    fn a_priority_entry_outside_included_projects_still_blocks() {
        let result = select_catalogue_candidates(
            [candidate("Main", 7000, "main7000")],
            &["Main".into()],
            &["Typo".into()],
        );
        assert_eq!(result.blockers.len(), 1, "{:?}", result.blockers);
        assert!(
            result.blockers[0].message.contains("含未知项目"),
            "{:?}",
            result.blockers
        );
        assert_eq!(result.blockers[0].project.as_deref(), Some("Typo"));
    }

    #[test]
    fn same_project_extract_parent_and_leaf_are_not_blockers() {
        let result = select_catalogue_candidates(
            [
                candidate("AMS", 7355, "ams000/ams7355"),
                candidate("AMS", 7355, "ams000/ams7355_0001"),
            ],
            &["AMS".into()],
            &[],
        );
        assert!(result.blockers.is_empty(), "{:?}", result.blockers);
        assert_eq!(
            result.selected,
            vec![candidate("AMS", 7355, "ams000/ams7355_0001")]
        );
        assert_eq!(
            result.shadowed,
            vec![candidate("AMS", 7355, "ams000/ams7355")]
        );
    }

    #[test]
    fn sibling_extracts_still_block_catalogue_selection() {
        let result = select_catalogue_candidates(
            [
                candidate("AMS", 9990, "ams000/ams9990_0001"),
                candidate("AMS", 9990, "ams000/ams9990_0002"),
            ],
            &["AMS".into()],
            &[],
        );
        assert!(result.selected.is_empty());
        assert_eq!(result.blockers.len(), 1);
        // 归属说得出来，被挡住的人才跳得过去（ISSUE-025 §三）。
        assert_eq!(result.blockers[0].dbnum, Some(9990));
        assert_eq!(result.blockers[0].project.as_deref(), Some("AMS"));
    }

    #[test]
    fn exact_filename_dbnum_shadows_same_project_mismatched_alias() {
        let result = select_catalogue_candidates(
            [
                candidate("ZDJ", 7200, "ZDJ000/zdj7200_0001"),
                candidate("ZDJ", 7200, "ZDJ000/zdj7210"),
            ],
            &["ZDJ".into()],
            &["ZDJ".into()],
        );
        assert!(result.blockers.is_empty(), "{:?}", result.blockers);
        assert_eq!(
            result.selected,
            vec![candidate("ZDJ", 7200, "ZDJ000/zdj7200_0001")]
        );
        assert_eq!(
            result.shadowed,
            vec![candidate("ZDJ", 7200, "ZDJ000/zdj7210")]
        );
    }

    /// 8191 现场：meta 相被一个失败批次焊住，DESI 在屏障后面排着。快照要说得出
    /// **是哪个库**挡的、去哪儿取它的全文原因，而不是只丢一句「被 meta 挡着」。
    #[test]
    fn a_failed_batch_names_its_culprit_in_the_snapshot() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(
                DataPhase::Meta,
                "读取增量数据失败: 打开 dabacon 冻结快照失败",
            )
            .with_dbnum(8191)
            .with_project("JEU")
            .with_task("db-20260827-114844-000000")
            .with_failure_record("db-20260827-114844-000000"),
        );

        let snapshot = coordinator.snapshot();
        assert_eq!(snapshot.current_phase, Some("meta"));
        assert!(!coordinator.allows(DataPhase::Design, epoch));

        let blocker = snapshot.blocked_by.first().expect("one blocker");
        assert_eq!(blocker.phase, DataPhase::Meta);
        assert_eq!(blocker.dbnum, Some(8191));
        assert_eq!(blocker.project.as_deref(), Some("JEU"));
        assert_eq!(
            blocker.reason_ref.as_deref(),
            Some("db-20260827-114844-000000")
        );
    }

    /// 渲染串是旧消费者（`/health` 的 `blockers`、`InitializationNotReady` 的错误
    /// 串）唯一读的东西，结构化不许把它的形状改掉。
    #[test]
    fn the_rendered_string_keeps_its_pre_structuring_shape() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "dbnum=8191 同号多文件").with_dbnum(8191)],
        );
        assert_eq!(
            coordinator.snapshot().blockers,
            vec!["meta: dbnum=8191 同号多文件".to_string()]
        );
    }

    /// 扫描期的阻断没有任务，也就没有落盘的失败记录。`reason_ref` 这时必须为空
    /// ——指向一条不存在的记录，比不给更费人时间。
    #[test]
    fn room_resident_gate_blocks_design_while_allowing_meta() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        coordinator.begin_room_resident_gate();

        assert!(
            coordinator.allows_dbnum(DataPhase::Meta, epoch, Some(8191)),
            "Meta（SYST 等必备库）在常驻房间门开闭期间必须照常放行"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7997)),
            "常驻房间门未释放前不允许 Design 出队"
        );

        coordinator.release_room_resident_gate();
        coordinator.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        let epoch2 = coordinator.begin_discovery();
        coordinator.install_manifest(epoch2, [DataPhase::Design], false, []);
        assert!(
            coordinator.allows_dbnum(DataPhase::Design, epoch2, Some(7997)),
            "释放常驻房间门后 Design 恢复放行"
        );
    }

    #[test]
    fn a_scan_time_blocker_points_at_no_failure_record() {
        let blocker = CatalogueBlocker::new("目录清单不可读").into_phase(DataPhase::Meta);
        assert_eq!(blocker.task_id, None);
        assert_eq!(blocker.reason_ref, None);
    }

    /// T-O-1：一库数据批次失败 / park 只挡它自己，同相兄弟库照常出队；扫描期阻断仍挡整相。
    #[test]
    fn a_parked_dbnum_does_not_block_its_siblings_in_the_same_phase() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(
                DataPhase::Design,
                "dbnum=8000 数据批次已失败，已暂停自动重试",
            )
            .scoped_to(8000)],
        );
        assert_eq!(coordinator.snapshot().status, "running");
        assert!(coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7997)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)));
        assert!(
            !coordinator.allows(DataPhase::Design, epoch),
            "不指名库的问法仍按整相"
        );
        assert!(!coordinator.data_ready(), "park 未解，数据面不算就绪");

        coordinator.mark_failed(
            epoch,
            PhaseBlocker::new(DataPhase::Design, "dbnum=7999 数据批次未完整收口").scoped_to(7999),
        );
        assert_eq!(coordinator.snapshot().status, "running");
        assert!(coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7997)));
        assert!(!coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7999)));

        let scan_time = self::coordinator();
        let epoch = scan_time.begin_discovery();
        scan_time.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Design, "dbnum=8000 同号多文件").with_dbnum(8000)],
        );
        assert!(
            !scan_time.allows_dbnum(DataPhase::Design, epoch, Some(7997)),
            "扫描期阻断仍挡整相"
        );
    }

    /// ADR-094 D1 的另一半。上一条手拼的 `.scoped_to(..)` 只证明协调器认得「只挡一库」的阻断；数据批次
    /// 失败时**生产代码真正挂上来的那一条**（`batch_worker::data_batch_failure_blocker`，失败收口与 panic
    /// 隔离壳共用）也得是它。此前那两处拼的是 `.with_dbnum(..)`：一个库的批次一失败，协调器 `Blocked`，
    /// 同一轮清单里别的库的数据行全部出不了队，要等下一次发现轮（文件事件或周期重扫）重装清单。
    #[test]
    fn a_failed_data_batch_blocks_only_its_own_dbnum() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Design, DataPhase::Design], false, []);
        assert!(coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)));

        coordinator.mark_failed(
            epoch,
            crate::data_interface::batch_worker::data_batch_failure_blocker(
                DataPhase::Design,
                7997,
                "AvevaMarineSample",
                "db-20261111-025512-000000",
                "首次按需初始化失败: dbnum=7997 仍有 5086 行模型面残留",
            )
            .with_failure_record("db-20261111-025512-000000"),
        );

        let snapshot = coordinator.snapshot();
        assert_eq!(
            snapshot.status, "running",
            "只挡一库的阻断不把整相判 blocked"
        );
        assert!(
            coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "同相的兄弟库照常出队"
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(7997)),
            "肇事库自己被挡"
        );
        assert!(!coordinator.data_ready(), "阻断未解，数据面不算就绪");
        // `/health` 那一份照旧点得出是谁、去哪儿取全文原因。
        let blocker = snapshot.blocked_by.first().expect("one blocker");
        assert_eq!(blocker.dbnum, Some(7997));
        assert_eq!(blocker.project.as_deref(), Some("AvevaMarineSample"));
        assert_eq!(
            blocker.task_id.as_deref(),
            Some("db-20261111-025512-000000")
        );
        assert_eq!(
            blocker.reason_ref.as_deref(),
            Some("db-20261111-025512-000000")
        );
    }

    #[test]
    fn draining_design_phase_settles_without_requesting_rescan_while_meta_barrier_still_rescans() {
        let meta_to_design = coordinator();
        let epoch = meta_to_design.begin_discovery();
        meta_to_design.install_manifest(epoch, [DataPhase::Meta, DataPhase::Design], false, []);
        meta_to_design.reconcile_pending(epoch, [(DataPhase::Design, false)]);
        let snap = meta_to_design.snapshot();
        assert_eq!(snap.current_phase, Some("design"));
        assert_eq!(snap.status, "discovering");
        assert!(!snap.data_ready);
        assert!(meta_to_design.take_rescan_requested());

        let meta_to_none = coordinator();
        let epoch = meta_to_none.begin_discovery();
        meta_to_none.install_manifest(epoch, [DataPhase::Meta], false, []);
        meta_to_none.reconcile_pending(epoch, []);
        let snap = meta_to_none.snapshot();
        assert_eq!(snap.current_phase, None);
        assert_eq!(snap.status, "discovering");
        assert!(!snap.data_ready);
        assert!(meta_to_none.take_rescan_requested());

        let design_to_none = coordinator();
        let epoch = design_to_none.begin_discovery();
        design_to_none.install_manifest(epoch, [DataPhase::Design], false, []);
        design_to_none.reconcile_pending(epoch, []);
        let snap = design_to_none.snapshot();
        assert_eq!(snap.current_phase, None);
        assert_eq!(snap.status, "data_ready");
        assert!(snap.data_ready);
        assert!(!design_to_none.take_rescan_requested());
    }

    /// ADR-107：暂停中 worker 只看一眼「要不要换阶段重扫」，真去重扫的那一轮才取走。
    #[test]
    fn a_requested_rescan_can_be_seen_without_taking_it() {
        let meta_to_none = coordinator();
        let epoch = meta_to_none.begin_discovery();
        meta_to_none.install_manifest(epoch, [DataPhase::Meta], false, []);
        assert!(!meta_to_none.rescan_requested(), "meta 还没跑完，不该重扫");
        meta_to_none.reconcile_pending(epoch, []);
        assert!(meta_to_none.rescan_requested());
        assert!(meta_to_none.rescan_requested(), "看一眼不取走");
        assert!(meta_to_none.take_rescan_requested());
        assert!(!meta_to_none.rescan_requested());
    }

    /// GitHub #167：文件事件快道只核对本轮变了的那几份文件，它的 blocker 是**局部**
    /// 清单。并入只能追加，不能把上一轮整面重扫给别的库记的阻断顶掉——顶掉之后
    /// `data_ready` 假绿，模型门跟着开。
    #[test]
    fn merging_a_local_manifest_keeps_the_other_databases_blocked() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Meta, DataPhase::Design],
            false,
            [
                PhaseBlocker::new(DataPhase::Meta, "dbnum=8191 头不可读")
                    .with_dbnum(8191)
                    .with_project("AvevaMarineSample"),
                PhaseBlocker::new(DataPhase::Design, "dbnum=8000 同号多文件")
                    .with_dbnum(8000)
                    .with_project("AvevaMarineSample"),
            ],
        );
        assert_eq!(coordinator.snapshot().status, "blocked");
        let before = coordinator.snapshot();

        // 快道报了一条全新库的阻断（本轮事件命中的那个库）。
        let added = coordinator.merge_blockers(
            epoch,
            [PhaseBlocker::new(DataPhase::Design, "dbnum=7998 最新会话号读取失败")
                .with_dbnum(7998)
                .with_project("AvevaMarineSample")],
        );
        assert_eq!(added, 1);

        let after = coordinator.snapshot();
        assert_eq!(
            after.blocked_by.len(),
            before.blocked_by.len() + 1,
            "别的库的阻断必须原样留着: {:?}",
            after.blocked_by
        );
        assert_eq!(
            after.blockers,
            before
                .blockers
                .iter()
                .cloned()
                .chain(["design: dbnum=7998 最新会话号读取失败".to_string()])
                .collect::<Vec<_>>(),
            "旧阻断的顺序与渲染串都不该被重排"
        );
        assert_eq!(after.current_phase, Some("meta"), "屏障仍在最早的相上");
        assert_eq!(after.status, "blocked");
        assert!(!after.data_ready);
        assert_eq!(after.phases["design"].blocked, 2, "两条 design 阻断都算");
        assert_eq!(after.phases["meta"].blocked, 1);
    }

    /// 同一条阻断反复并入只算一条：快道每轮都会重报同一个读失败，不去重的话
    /// `/health` 的 `blocked_by` 会随轮数线性膨胀。
    #[test]
    fn merging_the_same_blocker_twice_counts_once() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [DataPhase::Design], false, []);
        let blocker = || {
            PhaseBlocker::new(DataPhase::Design, "dbnum=7998 最新会话号读取失败")
                .with_dbnum(7998)
                .with_project("AvevaMarineSample")
        };
        assert_eq!(coordinator.merge_blockers(epoch, [blocker()]), 1);
        assert_eq!(coordinator.merge_blockers(epoch, [blocker()]), 0);
        assert_eq!(coordinator.snapshot().blocked_by.len(), 1);
        assert_eq!(coordinator.snapshot().phases["design"].blocked, 1);
        // 同一库不同原因不是重述，两条都留：抹掉它人就少看见一种成因。
        assert_eq!(
            coordinator.merge_blockers(
                epoch,
                [PhaseBlocker::new(DataPhase::Design, "dbnum=7998 同号多文件").with_dbnum(7998)]
            ),
            1
        );
        assert_eq!(coordinator.snapshot().blocked_by.len(), 2);
    }

    /// 清单期（epoch 对不上）与 epoch 0 都不收：那时没有清单可并，追加进去的阻断
    /// 会被下一次 `install_manifest` 清零，计数只会错。
    #[test]
    fn merging_refuses_epochs_without_a_live_manifest() {
        let coordinator = coordinator();
        assert_eq!(
            coordinator.merge_blockers(0, [PhaseBlocker::new(DataPhase::Meta, "x")]),
            0
        );
        assert_eq!(
            coordinator.merge_shadowed(0, ["DICT:7000:p:/x".to_string()]),
            0
        );
        let old = coordinator.begin_discovery();
        let current = coordinator.begin_discovery();
        coordinator.install_manifest(current, [], false, []);
        assert_eq!(
            coordinator.merge_blockers(old, [PhaseBlocker::new(DataPhase::Meta, "x")]),
            0
        );
        assert_eq!(
            coordinator.merge_shadowed(old, ["DICT:7000:p:/x".to_string()]),
            0
        );
        let snap = coordinator.snapshot();
        assert!(snap.blocked_by.is_empty() && snap.shadowed.is_empty());
        assert!(snap.data_ready, "对不上号的并入不许改任何状态");
    }

    /// 并入的阻断若挡住当前相，状态必须从 `data_ready` / `running` 拨回 `blocked`：
    /// 这正是「阻断被顶掉」的另一半——顶掉是漏报，留着却不判 blocked 也是漏报。
    #[test]
    fn a_merged_whole_phase_blocker_flips_the_status_back_to_blocked() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        assert_eq!(coordinator.snapshot().status, "data_ready");

        assert_eq!(
            coordinator.merge_blockers(
                epoch,
                [PhaseBlocker::new(DataPhase::Meta, "监控目录枚举失败，本轮清单未刷新")]
            ),
            1
        );
        let snap = coordinator.snapshot();
        assert_eq!(snap.status, "blocked");
        assert!(!snap.data_ready);
        assert_eq!(snap.current_phase, Some("meta"));

        // 只挡单库的阻断不把整相判 blocked：兄弟库照常出队。
        let scoped = self::coordinator();
        let epoch = scoped.begin_discovery();
        scoped.install_manifest(epoch, [], false, []);
        assert_eq!(
            scoped.merge_blockers(
                epoch,
                [PhaseBlocker::new(DataPhase::Design, "dbnum=8000 已 park").scoped_to(8000)]
            ),
            1
        );
        let snap = scoped.snapshot();
        assert_ne!(snap.status, "blocked");
        assert!(!snap.data_ready, "阻断未解，数据面不算就绪");
        assert!(scoped.allows_dbnum(DataPhase::Design, epoch, Some(7997)));
        assert!(!scoped.allows_dbnum(DataPhase::Design, epoch, Some(8000)));
    }

    /// 遮蔽名单同理：快道只看得见本轮事件命中的文件，它的名单不许覆盖整面重扫的。
    #[test]
    fn merging_a_local_shadow_list_keeps_the_whole_sweep_entries() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(epoch, [], false, []);
        coordinator.set_shadowed(
            epoch,
            vec![
                "DICT:7000:AvevaCatalogue:C:/x/acp7000_0001".to_string(),
                "CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string(),
            ],
        );
        assert_eq!(
            coordinator.merge_shadowed(
                epoch,
                [
                    "CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string(),
                    "CATA:7002:AvevaCatalogue:C:/x/acp7002_0001".to_string(),
                ]
            ),
            1,
            "已在名单上的那条不重复追加"
        );
        assert_eq!(
            coordinator.snapshot().shadowed,
            vec![
                "DICT:7000:AvevaCatalogue:C:/x/acp7000_0001".to_string(),
                "CATA:7001:AvevaCatalogue:C:/x/acp7001_0001".to_string(),
                "CATA:7002:AvevaCatalogue:C:/x/acp7002_0001".to_string(),
            ]
        );
    }

    #[test]
    fn lifting_a_parked_meta_blocker_allows_design_and_data_ready_to_proceed() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            [DataPhase::Design],
            false,
            [PhaseBlocker::new(DataPhase::Meta, "dbnum=6891 上一次入库失败，等自动重试").scoped_to(6891)],
        );
        assert!(
            !coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "Meta 退避阻断还在时 Design 不能出队"
        );
        assert!(!coordinator.data_ready());

        assert_eq!(coordinator.lift_scoped_blockers(epoch, 6891), 1);
        assert!(
            coordinator.allows_dbnum(DataPhase::Design, epoch, Some(8000)),
            "摘掉停跑 Meta 阻断后 Design 照常出队"
        );

        coordinator.reconcile_pending(epoch, std::iter::empty());
        assert!(coordinator.data_ready(), "所有排期行完成后 data_ready 应为 true");
    }

    #[test]
    fn lifting_last_meta_blocker_transitions_status_to_data_ready() {
        let coordinator = coordinator();
        let epoch = coordinator.begin_discovery();
        coordinator.install_manifest(
            epoch,
            std::iter::empty(),
            false,
            [PhaseBlocker::new(DataPhase::Meta, "dbnum=5100 必备数据读取失败").scoped_to(5100)],
        );
        assert!(!coordinator.data_ready());
        assert_eq!(coordinator.snapshot().status, "running");

        assert_eq!(coordinator.lift_scoped_blockers(epoch, 5100), 1);
        let snap = coordinator.snapshot();
        assert!(snap.data_ready, "摘除最后一个 Meta 阻断且无排队任务时 data_ready 应为 true");
        assert_eq!(snap.status, "data_ready", "无待办行时应推进到 data_ready 状态");
    }
}
