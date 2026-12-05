//! 「重新初始化房间模型」的回执（Spec 036 FR-041 / FR-023 / FR-044），以及清理那几步里不属于入口函数的细节
//! （清盘上缓存、库内三路来源读齐的判定、进程内房间缓存作废、做完后数行数，FR-002 / FR-003 / FR-005）。
//!
//! 一次重新初始化做了什么、为什么是这个结果，在这里说全：清理（各删了多少）、生成（扫了多少库、认定漏斗、
//! 面板各有多少是重新生成的、谁失败了）、重算（哪些库、各算了多少、谁没算成）。失败只写后端日志等于没报告，
//! 所以每一处失败都要进这份回执。
//!
//! 两个去处：进程内一份给 `/api/v1/health → room_build.reinit`；库里一份在 `room_build:main.reinit_receipt`，
//! 后端重启后最近一次仍可查。
//!
//! 库里存的是**一整段 JSON 文本**，不是对象：回执带着原样的错误文本（路径里的反斜杠、引号、换行），存成文本往返
//! 逐字相等，库的类型推断碰不到它。那一格没有、不是文本、解析不了，都按「没有回执」算，不猜。
//!
//! 「没数」与「0」分开写：没做到、或数不出来的那一格是 `null`，数出来是零才写 `0`。
//!
//! 启动补齐（FR-033）也在这里：库内清理提交之后、成功收尾之前进程没了（或那一次没成），库里的房间数据是残的，
//! 下一次启动接着把它做完（[`complete_at_startup`]）。启动只多这一个分支。

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::dbnum_state::{DbnumState, escape_surql_str};
use crate::data_interface::room_recompute::{self, LibraryRoomRecompute};
use crate::fast_model::room_load::RoomLoadSummary;
use crate::fast_model::room_resident::{
    ForgottenRooms, ResidentBuildError, ResidentRoomModel, RoomUpdateRecord, StartupInitOutcome,
};

/// 库里那一格：`room_build:main.reinit_receipt`。
const RECEIPT_FIELD: &str = "reinit_receipt";

/// 谁触发的。现在只有「重新初始化房间模型」一个入口（`POST /api/v1/rooms/rebuild`）。
pub(crate) const TRIGGER_ROOMS_REBUILD: &str = "rooms_rebuild";

/// 清单来源读到了时写进 `recompute.sources` 的值；读不出来时写的是原因。
const SOURCE_READ: &str = "ok";

/// 收尾时点名没算成的库，最多列这么多个库号（全部的在 `recompute.libraries` 里）。
const UNSTAMPED_NAMED: usize = 12;

/// 盘上房间输入缓存的目录名：`<meshes_dir>/room-input-cache`，分组工件与面板几何工件都在里面。
/// `room_topology` 与 `room_resident` 各自拼的是同一个名字——源码钉
/// `the_cleared_directory_is_the_one_both_loaders_write` 守着三处一致。
pub(crate) const ROOM_INPUT_CACHE_DIR: &str = "room-input-cache";

/// 收尾时数三张房间表的行数，最多等这么久；等不到按「数不出来」算。
const ROW_COUNT_TIMEOUT: Duration = Duration::from_secs(30);

/// 读回库里写着「进行中」的回执时补的一句。
const INTERRUPTED_AT_READ_BACK: &str = "进程在这一次做完之前没了（重启后从库里读回）";

/// 启动补齐逐库重算时在任务表里记的「谁叫的」：与启动整库初始化同一个词——它就是那一步换了清单。
const TRIGGER_STARTUP_FULL_INIT: &str = "startup_full_init";

/// 一次重新初始化的结局。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReinitState {
    /// 还在做。
    Running,
    /// 每一步都成了：清理、生成、锚点回填、每个库的重算、更新记录。
    Succeeded,
    /// 有一步没成；哪一步、为什么，在 `error` 与各段里。
    Failed,
    /// 做到一半进程没了。
    Interrupted,
    /// 被中断的那一次由启动补齐做完了。
    CompletedAtStartup,
}

/// 做到哪一步了；失败时停在第一处失败的那一步。写出来的名字（`source-snapshot` 等）与进度帧的阶段名相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReinitStage {
    Clear,
    SourceSnapshot,
    PanelGenerate,
    MeshWarm,
    EdgeRecompute,
    Done,
}

impl ReinitStage {
    /// 生成阶段内部的三步：读取房间数据、重新生成面板、预热网格。
    fn is_generating(self) -> bool {
        matches!(
            self,
            Self::SourceSnapshot | Self::PanelGenerate | Self::MeshWarm
        )
    }

    /// 进度帧的阶段名是生成阶段的哪一步；不是生成阶段的回 `None`。
    fn generating_step(phase: &str) -> Option<Self> {
        serde_json::from_value::<Self>(serde_json::Value::String(phase.to_owned()))
            .ok()
            .filter(|stage| stage.is_generating())
    }
}

/// 装载此刻做到生成阶段的哪一步（按进度帧）。重新生成整体失败时用它记「停在哪一步」。
pub(crate) fn generating_stage_now() -> ReinitStage {
    ReinitStage::generating_step(&crate::fast_model::room_resident::progress().phase)
        .unwrap_or(ReinitStage::SourceSnapshot)
}

/// 重新生成整体没成时对外说的那句原因：回执、`/health` 的 blocked、启动协调器用的是同一份。
///
/// 装载器自己的话（[`ResidentBuildError`]）是替启动首建与任务开工刷新写的，带一句「本轮止步、存量边不动」。
/// 这条路上房间数据在生成之前就清掉了，照抄就是假话：只取它点名的形态与原因，后果按这条路的实情写。
/// 外面套着的说明照留；不是那一类错误的原样带出。
pub(crate) fn generate_failure(error: anyhow::Error) -> anyhow::Error {
    let Some(build) = error.downcast_ref::<ResidentBuildError>() else {
        return error;
    };
    let key = build
        .key
        .as_deref()
        .map(|key| format!(" {key}"))
        .unwrap_or_default();
    let said_here = format!(
        "常驻房间模型（{}{key}）建不起来，房间数据已在本轮清空、没有重建: {}",
        build.form.as_str(),
        build.reasons.join("; ")
    );
    anyhow::Error::msg(format!("{error:#}").replacen(&build.to_string(), &said_here, 1))
}

/// 清理段：清理之前各有多少。`None` = 没数（那一步没做，或数不出来），不是 0。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ClearCounts {
    pub room_relate: Option<u64>,
    pub room_panel_relate: Option<u64>,
    pub room_panel_anchor: Option<u64>,
    /// 带着房间对齐代号、这次被清掉代号的库数。
    pub alignment_rows: Option<u64>,
    /// 盘上房间输入缓存删掉的条目数。
    #[serde(default)]
    pub cache_files: Option<u64>,
}

/// 面板锚点回填（`room_panel_anchor`）的结果。没落库时两个数是 `None`，原因在 `error`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AnchorBackfill {
    pub rooms: Option<usize>,
    pub panels: Option<usize>,
    pub error: Option<String>,
}

/// 生成段：新模型是怎么装出来的。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct GenerateSection {
    /// MDB 声明的设计库数（有文件的 + 缺文件的）。
    pub libraries_declared: usize,
    /// 其中有文件、扫过的。
    pub libraries_scanned: usize,
    /// 声明了却没有文件的库号。
    pub libraries_missing: Vec<u32>,
    /// 在册房间数（= 认定漏斗的最后一格）。
    pub rooms: usize,
    /// 面板锚点回填；还没做到是 `None`。
    pub anchors: Option<AnchorBackfill>,
    /// 新模型的代号。
    pub generation: String,
    pub duration_ms: u64,
    /// 认定漏斗、现行规则、装载计数（读缓存 / 重新生成 / 无几何 / 失败及点名）。与
    /// `/health → room_build.resident` 的 `funnel` / `rule` / `load` 是同一份渲染（`room_load::health_fields`），
    /// 计数那一组在这里摊平成生成段自己的格。
    #[serde(flatten)]
    pub load: serde_json::Map<String, serde_json::Value>,
}

impl GenerateSection {
    pub(crate) fn of_model(model: &ResidentRoomModel, duration_ms: u64) -> Self {
        let missing: Vec<u32> = model
            .missing_dbnums
            .iter()
            .map(|(dbnum, _)| *dbnum)
            .collect();
        Self::assemble(
            model.expected_dbnums.len(),
            missing,
            model.map.rooms.len(),
            model.input_version(),
            duration_ms,
            model.load_summary().as_ref(),
        )
    }

    fn assemble(
        libraries_scanned: usize,
        libraries_missing: Vec<u32>,
        rooms: usize,
        generation: String,
        duration_ms: u64,
        summary: Option<&RoomLoadSummary>,
    ) -> Self {
        let mut load = serde_json::Map::new();
        for (name, value) in crate::fast_model::room_load::health_fields(summary) {
            match value {
                serde_json::Value::Object(counts) if name == "load" => load.extend(counts),
                // 没有装载报告：计数那一组整组不出（不填 0），也不留一个空的 `load`。
                serde_json::Value::Null if name == "load" => {}
                value => {
                    load.insert(name.to_string(), value);
                }
            }
        }
        Self {
            libraries_declared: libraries_scanned + libraries_missing.len(),
            libraries_scanned,
            libraries_missing,
            rooms,
            anchors: None,
            generation,
            duration_ms,
            load,
        }
    }
}

/// 重算清单在库里的三路来源（另两路来自新模型，不读库）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceRoute {
    Registered,
    ModelRows,
    PreviousRecord,
}

impl SourceRoute {
    /// 点名时用的名字。
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Registered => "登记过水位的库",
            Self::ModelRows => "有模型行的库",
            Self::PreviousRecord => "上一笔更新记录里的库",
        }
    }
}

/// 三路来源各读到没有：`None` = 还没读；`"ok"` = 读到了；其余 = 读不出来的原因。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceRoutes {
    pub registered: Option<String>,
    pub model_rows: Option<String>,
    pub previous_record: Option<String>,
}

impl SourceRoutes {
    fn of(&mut self, route: SourceRoute) -> &mut Option<String> {
        match route {
            SourceRoute::Registered => &mut self.registered,
            SourceRoute::ModelRows => &mut self.model_rows,
            SourceRoute::PreviousRecord => &mut self.previous_record,
        }
    }
}

/// 重算段：用新模型逐库重算房间归属。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecomputeSection {
    pub sources: SourceRoutes,
    /// 有模型的库数。`None` = 「有模型行的库」那一路没读到，说不出总数。
    pub libraries_with_models: Option<usize>,
    /// 其中这次算齐并盖了对齐代号的。与上一格相等 = 有模型的库全部重算到了。
    pub libraries_with_models_recomputed: usize,
    /// 清单里的库数。
    pub targets: usize,
    pub succeeded: usize,
    pub failed: usize,
    /// 写入的成员关系总数。
    pub relations: u64,
    /// 逐库结果，全列。
    pub libraries: Vec<LibraryRoomRecompute>,
    /// 房间更新记录写没写进库；还没走到那一步是 `None`。
    pub record_written: Option<bool>,
    pub duration_ms: Option<u64>,
}

/// 做完之后库里三张房间表实际各有多少行（收尾时数一次）。哪一张数不出来，那一格就是 `None`。
///
/// 与 `recompute.relations` 不是一个口径：那是逐根累加的**写入数**，生成根有嵌套时同一条边会算多次、写多次，
/// 比这里的实际行数大。核对「库里现在有多少」看这一组。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RowsAfter {
    pub room_relate: Option<u64>,
    pub room_panel_relate: Option<u64>,
    pub room_panel_anchor: Option<u64>,
}

/// 收尾时房间更新记录的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordSettle {
    Written,
    /// 该写，没写进库。
    WriteFailed,
    /// 前面有没成的步骤，按规矩不写。
    NotAttempted,
}

/// 启动补齐（FR-033）做的是哪一种。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum StartupAction {
    /// 逐库重算，清单是五路并集。
    Recompute,
    /// 清单在库里的来源读不出来：只按启动原来的清单重算。算完也不算补齐——回执留着，下一次启动再补。
    RecomputeFallback,
    /// 逐库重算其实已经做完（房间更新记录在库里、属于这一代模型，清单上的库都盖着这一代的对齐代号），差的只是
    /// 回执：只补收尾，一个库都不重算——回执的重算段里逐库结果是空的，库里实际有多少行看 `rows_after`。
    FinishOnly,
}

/// 启动补齐（FR-033）最近一次做的情况。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StartupNote {
    /// 哪一次启动做的：开始补齐的时刻。
    pub at: String,
    pub action: StartupAction,
    /// 补齐自己用了多久（不含启动装载模型的时间）；还在做、或没走到收尾是 `None`。
    pub duration_ms: Option<u64>,
    /// 这一次没补成的每一处，按发生次序连成一句；补成了（或还在做）是 `None`。
    pub error: Option<String>,
}

/// 回执本体：`/health` 给的、库里存的都是这一份。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReinitReceipt {
    pub state: ReinitState,
    pub stage: ReinitStage,
    pub trigger: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: Option<u64>,
    /// 没成的每一处，按发生次序连成一句；全成了是 `None`。
    pub error: Option<String>,
    /// 库里那一份是不是就是这一份。没落库时是 `false`：`/health` 照给，重启后这一次就查不到了。
    pub persisted: bool,
    /// 库内清理那笔事务提交了没有。提交之后库里已经没有旧的房间数据：这一次没成功收尾的话，要靠后面补齐
    /// （FR-033）。早于这一格的回执读回来是 `false`。
    #[serde(default)]
    pub clear_committed: bool,
    /// 这一次开工的时候，库里的房间数据就已经是「清过、没补齐」的——更早的一次留下的，那一次的回执被这一次换掉了。
    /// 这一次没走到自己的清理就结束的话（库没动），库里那个状态还在，补齐照样要做：这笔账跟着回执往下传，
    /// 直到有一次成功收尾（[`needs_completion`]）。早于这一格的回执读回来是 `false`。
    #[serde(default)]
    pub cleared_before: bool,
    pub clear: Option<ClearCounts>,
    pub generate: Option<GenerateSection>,
    pub recompute: Option<RecomputeSection>,
    /// 做完之后库里三张房间表的实际行数；库内清理没提交的那一次不数（库没动），是 `None`。
    #[serde(default)]
    pub rows_after: Option<RowsAfter>,
    /// 启动补齐（FR-033）最近一次做的情况：这一次清理之后没成功收尾，后来的启动接着做。没轮到过启动补齐
    /// （包括早于这一格的回执）是 `None`。补齐做成之前，上面的状态、原因、结束时刻都还是那一次的；
    /// 生成、重算两段与 `rows_after` 是最近一次补齐填的。
    #[serde(default)]
    pub startup: Option<StartupNote>,
}

/// 「有模型的库 N 个 / 已重算 N 个」（FR-023）。
///
/// 有模型 = 「有模型行的库」那一路点到的库，加上逐库重算时自己看到有模型行的库（进程内投影里有、库里还没落的）；
/// 已重算 = 其中这次算齐并盖了章的。那一路没读到时说不出总数，回 `None`——不拿逐库看到的那部分冒充全体。
fn coverage(
    model_row_dbnums: Option<&BTreeSet<u32>>,
    libraries: &[LibraryRoomRecompute],
) -> (Option<usize>, usize) {
    let seen_with_rows =
        |library: &LibraryRoomRecompute| library.numbers.has_model_rows == Some(true);
    let has_models = |library: &LibraryRoomRecompute| {
        seen_with_rows(library)
            || model_row_dbnums.is_some_and(|dbnums| dbnums.contains(&library.dbnum))
    };
    let recomputed = libraries
        .iter()
        .filter(|library| has_models(library) && library.stamped)
        .count();
    let with_models = model_row_dbnums.map(|dbnums| {
        let mut all: BTreeSet<u32> = dbnums.iter().copied().filter(|dbnum| *dbnum > 0).collect();
        all.extend(
            libraries
                .iter()
                .filter(|library| seen_with_rows(library))
                .map(|library| library.dbnum),
        );
        all.len()
    });
    (with_models, recomputed)
}

fn receipt_slot() -> &'static RwLock<Option<ReinitReceipt>> {
    static RECEIPT: OnceLock<RwLock<Option<ReinitReceipt>>> = OnceLock::new();
    RECEIPT.get_or_init(|| RwLock::new(None))
}

/// 最近一次回执（进程内那份）。
pub(crate) fn latest() -> Option<ReinitReceipt> {
    receipt_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `/api/v1/health → room_build.reinit`：最近一次重新初始化的回执；从没跑过（库里也没有）是 `null`。
pub(crate) fn health() -> serde_json::Value {
    health_of(
        latest().as_ref(),
        &crate::fast_model::room_resident::progress().phase,
    )
}

/// 还在生成的那一次，步子跟着进度帧走：生成阶段内部（读取房间数据 / 重新生成面板 / 预热网格）换步是装载那边的事，
/// 回执自己只知道「在生成」。别的阶段、做完的回执，原样给。
fn health_of(receipt: Option<&ReinitReceipt>, live_phase: &str) -> serde_json::Value {
    let Some(receipt) = receipt else {
        return serde_json::Value::Null;
    };
    let mut shown = receipt.clone();
    if shown.state == ReinitState::Running && shown.stage.is_generating() {
        if let Some(step) = ReinitStage::generating_step(live_phase) {
            shown.stage = step;
        }
    }
    serde_json::to_value(&shown).unwrap_or_else(
        |error| serde_json::json!({ "state": "failed", "error": format!("回执渲染失败: {error}") }),
    )
}

/// 正在做的这一次。每记一笔，进程内那份就跟着换，`/health` 随时看得到做到哪了；[`ReinitRun::finish`] 定结局并落库。
pub(crate) struct ReinitRun<'a> {
    slot: &'a RwLock<Option<ReinitReceipt>>,
    receipt: ReinitReceipt,
    started: Instant,
    recompute_started: Option<Instant>,
    /// 「有模型行的库」那一路读到的库号；没读到是 `None`。
    model_row_dbnums: Option<BTreeSet<u32>>,
    /// 各步记下的失败，按发生次序；收尾时连成 `error`。
    failures: Vec<String>,
    /// 第一处失败发生在哪一步。
    failed_stage: Option<ReinitStage>,
    /// 结局定过了（走到了收尾）。
    settled: bool,
    /// 启动补齐接手的那一次原来停在哪一步；新开张的一次是 `None`（[`ReinitRun::resume_in`]）。
    resumed_from: Option<ReinitStage>,
}

/// 没走到收尾就被放下（panic 展开、后台任务被取消、新加的出口漏了收尾）：进程内那份不许永远停在
/// 「进行中」——改记「被中断」，停在哪一步照旧。这里落不了库，所以如实标「未落库」：清理事务提交过的那一趟，
/// 库里留着的是提交时写下的那份标记（[`ReinitRun::clear_marker`]，读回来即「被中断」），不是这一份。
///
/// 启动补齐接手的那一次：它的结局本来就不是「进行中」，照旧；只在 `startup` 里说这一次没补完。
impl Drop for ReinitRun<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Some(resumed_from) = self.resumed_from {
            self.failures
                .push("没走到收尾就中断了（库里留的是补齐之前那一份）".to_owned());
            self.receipt.stage = resumed_from;
            if let Some(note) = &mut self.receipt.startup {
                note.error = Some(self.failures.join("；"));
            }
            self.receipt.persisted = false;
            self.publish();
            return;
        }
        self.failures.push(
            if self.receipt.clear_committed {
                "没走到收尾就中断了（库里留的是清理提交时写下的那一份）"
            } else {
                "没走到收尾就中断了（库里没有这一趟的回执）"
            }
            .to_owned(),
        );
        self.receipt.state = ReinitState::Interrupted;
        self.receipt.error = Some(self.failures.join("；"));
        self.receipt.finished_at = Some(chrono::Local::now().to_rfc3339());
        self.receipt.duration_ms = Some(self.started.elapsed().as_millis() as u64);
        self.receipt.persisted = false;
        self.publish();
    }
}

impl ReinitRun<'static> {
    /// 开张：状态「进行中」，进程内那份立刻换成这一份。
    pub(crate) fn open(trigger: &str, stage: ReinitStage) -> Self {
        Self::open_in(receipt_slot(), trigger, stage)
    }

    /// 收尾：定结局、落库（进程主库）、换进程内那份。
    pub(crate) async fn finish(self) -> ReinitReceipt {
        self.finish_on(&aios_core::SUL_DB).await
    }

    /// 启动补齐接手进程内那份回执说的那一次（[`ReinitRun::resume_in`]）。
    fn resume(receipt: ReinitReceipt, action: StartupAction) -> Self {
        Self::resume_in(receipt_slot(), receipt, action)
    }
}

impl<'a> ReinitRun<'a> {
    fn open_in(slot: &'a RwLock<Option<ReinitReceipt>>, trigger: &str, stage: ReinitStage) -> Self {
        // 被这一次换掉的那份回执要是还欠着补齐，这笔账由这一次接过来（`cleared_before`）：不然这一次在自己的
        // 清理之前中止时，库里「清过、没补齐」的状态还在，说得出这件事的回执却没了。
        let cleared_before = slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(needs_completion);
        let run = Self {
            slot,
            receipt: ReinitReceipt {
                state: ReinitState::Running,
                stage,
                trigger: trigger.to_owned(),
                started_at: chrono::Local::now().to_rfc3339(),
                finished_at: None,
                duration_ms: None,
                error: None,
                persisted: false,
                clear_committed: false,
                cleared_before,
                clear: None,
                generate: None,
                recompute: None,
                rows_after: None,
                startup: None,
            },
            started: Instant::now(),
            recompute_started: None,
            model_row_dbnums: None,
            failures: Vec::new(),
            failed_stage: None,
            settled: false,
            resumed_from: None,
        };
        run.publish();
        run
    }

    /// 启动补齐（FR-033）接着做 `receipt` 说的那一次。回执还是那一份：状态、原因、开始与结束时刻都不动——补齐
    /// 做成之前，对外一直是那一次的结局；`startup` 记下这一次启动在补、补的是哪一种。生成、重算两段与行数是
    /// 那一次（或上一次补齐）留下的，清掉，由这一次重填；清理段留着（清理只做过那一回）。
    fn resume_in(
        slot: &'a RwLock<Option<ReinitReceipt>>,
        mut receipt: ReinitReceipt,
        action: StartupAction,
    ) -> Self {
        let resumed_from = receipt.stage;
        receipt.startup = Some(StartupNote {
            at: chrono::Local::now().to_rfc3339(),
            action,
            duration_ms: None,
            error: None,
        });
        receipt.persisted = false;
        receipt.generate = None;
        receipt.recompute = None;
        receipt.rows_after = None;
        let run = Self {
            slot,
            receipt,
            started: Instant::now(),
            recompute_started: None,
            model_row_dbnums: None,
            failures: Vec::new(),
            failed_stage: None,
            settled: false,
            resumed_from: Some(resumed_from),
        };
        run.publish();
        run
    }

    fn publish(&self) {
        *self.slot.write().unwrap_or_else(PoisonError::into_inner) = Some(self.receipt.clone());
    }

    fn fail(&mut self, failure: String) {
        self.failed_stage.get_or_insert(self.receipt.stage);
        self.failures.push(failure);
    }

    fn recompute_section(&mut self) -> &mut RecomputeSection {
        self.receipt.recompute.get_or_insert_with(Default::default)
    }

    /// 进入下一步。
    pub(crate) fn enter(&mut self, stage: ReinitStage) {
        self.receipt.stage = stage;
        self.publish();
    }

    /// 新模型装好了：生成段照这份模型的装载报告填。
    pub(crate) fn note_generated(&mut self, model: &ResidentRoomModel, duration_ms: u64) {
        self.receipt.generate = Some(GenerateSection::of_model(model, duration_ms));
        self.publish();
    }

    /// 重新生成整体没成：记下停在哪一步、为什么。
    pub(crate) fn note_generate_failed(&mut self, stage: ReinitStage, error: impl Into<String>) {
        self.receipt.stage = stage;
        self.fail(format!("重新生成房间模型失败：{}", error.into()));
        self.publish();
    }

    /// 一路清单来源读不出来：点名是哪一路、为什么。
    pub(crate) fn note_source_unreadable(&mut self, route: SourceRoute, error: impl Into<String>) {
        let error = error.into();
        self.fail(format!(
            "重算清单的来源「{}」读不出来：{error}",
            route.label()
        ));
        *self.recompute_section().sources.of(route) = Some(error);
        self.publish();
    }

    /// 三路都读过了：没被点名读不出来的，就是读到了。`model_row_dbnums` 是「有模型行的库」那一路读到的库号；
    /// 那一路读不出来时不采信——传进来的只会是顶替用的空清单，拿它当「一个有模型的库都没有」就是假话。
    pub(crate) fn note_sources_settled(&mut self, model_row_dbnums: &[u32]) {
        let sources = &mut self.recompute_section().sources;
        for route in [
            SourceRoute::Registered,
            SourceRoute::ModelRows,
            SourceRoute::PreviousRecord,
        ] {
            sources
                .of(route)
                .get_or_insert_with(|| SOURCE_READ.to_owned());
        }
        if sources.model_rows.as_deref() == Some(SOURCE_READ) {
            self.model_row_dbnums = Some(model_row_dbnums.iter().copied().collect());
        }
        self.refresh_recompute_totals();
        self.publish();
    }

    /// 库内三路来源至少一路读不出来（D1，清理之前就中止）：逐路点名；读到了的那几路照记「读到了」。
    pub(crate) fn note_sources_unreadable(&mut self, unreadable: &SourcesUnreadable) {
        for (route, error) in &unreadable.routes {
            self.note_source_unreadable(*route, error.clone());
        }
        self.note_sources_settled(unreadable.model_rows.as_deref().unwrap_or(&[]));
    }

    /// 盘上的房间输入缓存清掉了：删了多少项。
    pub(crate) fn note_cache_cleared(&mut self, files: u64) {
        self.receipt
            .clear
            .get_or_insert_with(Default::default)
            .cache_files = Some(files);
        self.publish();
    }

    /// 盘上的房间输入缓存没清完（卡在某一项上）：库还没动。已经删掉的几项照实记——缓存只管加速，
    /// 少了的下次装载会从设计文件重新生成。
    pub(crate) fn note_cache_clear_failed(&mut self, error: &CacheClearError) {
        self.fail(format!("清理盘上的房间输入缓存失败：{error}"));
        self.receipt
            .clear
            .get_or_insert_with(Default::default)
            .cache_files = Some(error.removed);
        self.publish();
    }

    /// 库内清理那笔事务里一并写进库的回执：与此刻进程内这份相同，只是「清理已提交」「已落库」——事务提交即生效，
    /// 回滚则库里还是上一次的回执。进程在清理之后、收尾之前没了的话，重启读回的就是它：状态「进行中」读回时
    /// 改记「被中断」（[`as_read_back`]），`clear_committed` 说明库里的房间数据已经清了、需要补齐（FR-033）。
    pub(crate) fn clear_marker(&self) -> String {
        let mut marker = self.receipt.clone();
        marker.clear_committed = true;
        marker.persisted = true;
        serde_json::to_string(&marker).expect("reinit receipt serializes")
    }

    /// 库内清理提交了：记下清理之前各有多少。盘上缓存那一格是先前记的，留着。
    pub(crate) fn note_cleared(&mut self, counts: ClearCounts) {
        let cache_files = self.receipt.clear.and_then(|clear| clear.cache_files);
        self.receipt.clear = Some(ClearCounts {
            cache_files: counts.cache_files.or(cache_files),
            ..counts
        });
        self.receipt.clear_committed = true;
        self.publish();
    }

    /// 库内清理没成（事务回滚，什么都没删）。
    pub(crate) fn note_clear_failed(&mut self, error: impl Into<String>) {
        self.fail(format!("清理库里的房间数据失败：{}", error.into()));
        self.publish();
    }

    /// 面板锚点回填好了。
    pub(crate) fn note_anchors(&mut self, rooms: usize, panels: usize) {
        self.set_anchors(AnchorBackfill {
            rooms: Some(rooms),
            panels: Some(panels),
            error: None,
        });
    }

    /// 面板锚点没回填上：表已经清了，这是一处失败。
    pub(crate) fn note_anchor_failure(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.fail(format!("面板锚点回填失败：{error}"));
        self.set_anchors(AnchorBackfill {
            rooms: None,
            panels: None,
            error: Some(error),
        });
    }

    fn set_anchors(&mut self, anchors: AnchorBackfill) {
        if let Some(generate) = &mut self.receipt.generate {
            generate.anchors = Some(anchors);
        }
        self.publish();
    }

    /// 逐库重算开工：清单里有多少个库。
    pub(crate) fn begin_recompute(&mut self, targets: usize) {
        self.receipt.stage = ReinitStage::EdgeRecompute;
        self.recompute_started = Some(Instant::now());
        self.recompute_section().targets = targets;
        self.refresh_recompute_totals();
        self.publish();
    }

    /// 一个库算完了（成没成都记）。
    pub(crate) fn note_library(&mut self, library: LibraryRoomRecompute) {
        self.recompute_section().libraries.push(library);
        self.refresh_recompute_totals();
        self.publish();
    }

    /// 房间更新记录的去向。
    pub(crate) fn note_record(&mut self, settle: RecordSettle) {
        self.recompute_section().record_written = Some(settle == RecordSettle::Written);
        if settle == RecordSettle::WriteFailed {
            self.fail("房间更新记录没写进库（下次启动会补检）".to_owned());
        }
        self.publish();
    }

    fn refresh_recompute_totals(&mut self) {
        let model_row_dbnums = self.model_row_dbnums.as_ref();
        let Some(section) = &mut self.receipt.recompute else {
            return;
        };
        section.succeeded = section
            .libraries
            .iter()
            .filter(|library| library.stamped)
            .count();
        section.failed = section.libraries.len() - section.succeeded;
        section.relations = section
            .libraries
            .iter()
            .map(|library| library.numbers.relations as u64)
            .sum();
        let (with_models, recomputed) = coverage(model_row_dbnums, &section.libraries);
        section.libraries_with_models = with_models;
        section.libraries_with_models_recomputed = recomputed;
    }

    /// 定结局：任何一处没成都不算成功，每一处都点名。
    fn settle(&mut self) {
        self.refresh_recompute_totals();
        let recompute_ms = self
            .recompute_started
            .map(|started| started.elapsed().as_millis() as u64);
        let mut unstamped: Vec<u32> = Vec::new();
        if let Some(section) = &mut self.receipt.recompute {
            section.duration_ms = recompute_ms;
            unstamped = section
                .libraries
                .iter()
                .filter(|library| !library.stamped)
                .map(|library| library.dbnum)
                .collect();
        }
        if !unstamped.is_empty() {
            let named: Vec<String> = unstamped
                .iter()
                .take(UNSTAMPED_NAMED)
                .map(u32::to_string)
                .collect();
            let more = if unstamped.len() > UNSTAMPED_NAMED {
                " 等"
            } else {
                ""
            };
            self.failed_stage.get_or_insert(ReinitStage::EdgeRecompute);
            self.failures.push(format!(
                "{} 个库的房间关系没算成：{}{more}（原因见逐库结果）",
                unstamped.len(),
                named.join("、")
            ));
        }
        if let Some(resumed_from) = self.resumed_from {
            // 启动补齐的结局：全部做成才改记「启动时补齐」；有一处没成，那一次的结局原样留着（下一次启动再补），
            // 这一次没成在哪、用了多久，记在 `startup` 里。
            let shortfall = (!self.failures.is_empty()).then(|| self.failures.join("；"));
            if shortfall.is_none() {
                self.receipt.state = ReinitState::CompletedAtStartup;
                self.receipt.stage = ReinitStage::Done;
                self.receipt.error = None;
                self.receipt.finished_at = Some(chrono::Local::now().to_rfc3339());
                // 从触发到补齐中间隔着重启，说不出「这一次用了多久」；补齐自己用的时间在 `startup` 里。
                self.receipt.duration_ms = None;
            } else {
                self.receipt.stage = resumed_from;
            }
            if let Some(note) = &mut self.receipt.startup {
                note.duration_ms = Some(self.started.elapsed().as_millis() as u64);
                note.error = shortfall;
            }
            self.settled = true;
            return;
        }
        if self.failures.is_empty() {
            self.receipt.state = ReinitState::Succeeded;
            self.receipt.stage = ReinitStage::Done;
            self.receipt.error = None;
        } else {
            self.receipt.state = ReinitState::Failed;
            self.receipt.stage = self.failed_stage.unwrap_or(self.receipt.stage);
            self.receipt.error = Some(self.failures.join("；"));
        }
        self.receipt.finished_at = Some(chrono::Local::now().to_rfc3339());
        self.receipt.duration_ms = Some(self.started.elapsed().as_millis() as u64);
        self.settled = true;
    }

    async fn finish_on(mut self, db: &Surreal<Any>) -> ReinitReceipt {
        // 库内清理提交过，就把三张房间表此刻实际的行数数进回执：成了看库里到底有多少，没成看是不是真的一行不剩。
        // 每个出口都经过这里，所以不用各自记着数。数不出来留空，不否掉结果。
        if self.receipt.clear_committed {
            self.receipt.rows_after = Some(count_room_rows_on(db).await);
        }
        self.settle();
        // 写进库的那份说的是自己：已落库。没写进去时，进程内这份改回「未落库」。
        self.receipt.persisted = true;
        if let Err(error) = write_receipt_on(db, &self.receipt).await {
            eprintln!(
                "[房间重新初始化] 回执没写进 room_build:main（/health 仍给进程内这份，重启后这一次查不到）: {error:#}"
            );
            self.receipt.persisted = false;
        }
        self.publish();
        self.receipt.clone()
    }
}

/// `UPSERT` 只动 `reinit_receipt` 一格：同一行上的空间凭据、参照、「建不起来」的记号、房间更新记录都不碰。
/// 整份回执是一段文本，过 `escape_surql_str` 放进单引号字面量。
pub(crate) fn render_receipt_write(receipt: &ReinitReceipt) -> String {
    let text = serde_json::to_string(receipt).expect("reinit receipt serializes");
    format!("UPSERT room_build:main SET {};", receipt_assignment(&text))
}

/// `reinit_receipt = '<回执文本>'`：写那一格的赋值片段。收尾落库（[`render_receipt_write`]）与库内清理事务里的
/// 标记（`web_service::handlers::clear_room_rebuild_edges_on`）是同一种写法，读回来逐字相等。
pub(crate) fn receipt_assignment(text: &str) -> String {
    format!("{RECEIPT_FIELD} = '{}'", escape_surql_str(text))
}

pub(crate) async fn write_receipt_on(
    db: &Surreal<Any>,
    receipt: &ReinitReceipt,
) -> anyhow::Result<()> {
    db.query(render_receipt_write(receipt)).await?.check()?;
    Ok(())
}

/// 库里那一格的原文。没有那一行、那一格是空的、存的不是文本，都是 `None`。
async fn read_receipt_text_on(db: &Surreal<Any>) -> anyhow::Result<Option<String>> {
    let mut response = db
        .query(format!(
            "SELECT VALUE (IF type::is_string({RECEIPT_FIELD}) THEN {RECEIPT_FIELD} ELSE NONE END) FROM room_build:main;"
        ))
        .await?
        .check()?;
    let rows: Vec<Option<String>> = response.take(0)?;
    Ok(rows.into_iter().flatten().next())
}

/// 读回库里那份回执。那一格没有、不是文本、解析不了，都按「没有」算；只有库读失败才是 `Err`。
pub(crate) async fn read_receipt_on(db: &Surreal<Any>) -> anyhow::Result<Option<ReinitReceipt>> {
    let Some(text) = read_receipt_text_on(db).await? else {
        return Ok(None);
    };
    match serde_json::from_str(&text) {
        Ok(receipt) => Ok(Some(receipt)),
        Err(error) => {
            eprintln!("[房间重新初始化] 库里的回执解析不了，按没有算: {error}");
            Ok(None)
        }
    }
}

/// 启动时把库里最近一次的回执读回进程，让 `/health` 在重启后仍查得到（FR-041）。只读回，不改任何东西；
/// 进程内已经有一份（本进程跑过）就不覆盖。
pub(crate) async fn restore_at_startup() {
    match read_receipt_on(&aios_core::SUL_DB).await {
        Ok(Some(receipt)) => {
            let receipt = as_read_back(receipt);
            println!(
                "[房间重新初始化] 读回上一次的回执：{} 开始，结局 {:?}",
                receipt.started_at, receipt.state
            );
            restore_in(receipt_slot(), receipt);
        }
        Ok(None) => {}
        Err(error) => eprintln!(
            "[房间重新初始化] 读不出上一次的回执（/health 的 room_build.reinit 暂为空）: {error:#}"
        ),
    }
}

fn restore_in(slot: &RwLock<Option<ReinitReceipt>>, receipt: ReinitReceipt) {
    slot.write()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert(as_read_back(receipt));
}

/// 读回来的回执如实改记：库里写着「进行中」的那一次，做它的进程已经不在了——它是「被中断」。别的结局原样。
/// 停在哪一步、清理提交没有（`clear_committed`）、已经记下的各段都留着。
///
/// 这样 `/health` 给出的「进行中」只可能是本进程里活着的 [`ReinitRun`] 写的，不会是上一个进程留下的。
fn as_read_back(mut receipt: ReinitReceipt) -> ReinitReceipt {
    if receipt.state == ReinitState::Running {
        receipt.state = ReinitState::Interrupted;
        receipt.error = Some(match receipt.error.take() {
            Some(error) => format!("{error}；{INTERRUPTED_AT_READ_BACK}"),
            None => INTERRUPTED_AT_READ_BACK.to_owned(),
        });
    }
    receipt
}

// ---------------------------------------------------------------------------
// 启动补齐（FR-033）。启动行为唯一的新增分支：没有需要补齐的回执时，这一节什么都不做。
// ---------------------------------------------------------------------------

/// 「需要补齐」（FR-033）：库里的房间数据清过——这一次清的，或这一次开工时就已经是清过没补齐的——而这一次没有
/// 成功收尾。「进行中」不算：库里写着「进行中」的回执读回时已经改记「被中断」（[`as_read_back`]），进程内还写着
/// 「进行中」的只可能是此刻活着的那一趟，它自己会走到收尾。
pub(crate) fn needs_completion(receipt: &ReinitReceipt) -> bool {
    (receipt.clear_committed || receipt.cleared_before)
        && matches!(
            receipt.state,
            ReinitState::Interrupted | ReinitState::Failed
        )
}

/// 登记过水位的一个库：启动补齐只用这三格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredLibrary {
    pub dbnum: u32,
    pub db_type: String,
    /// 库上盖着的对齐代号（`dbnum_watermark.model_room_generation`）；没盖是 `None`。
    pub stamp: Option<String>,
}

/// 启动补齐定方案要看的东西：两路来自这次启动刚装上的模型，其余现读库（各读一次）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupEvidence {
    /// 刚装上的模型是哪一代（`ResidentRoomModel::input_version`）：逐库盖的对齐代号、房间更新记录里记的都是它。
    pub generation: String,
    /// MDB 声明的设计库。
    pub expected_dbnums: Vec<u32>,
    /// 模型里含房的库。
    pub resident_room_dbnums: BTreeSet<u32>,
    /// 清单在库里的三路来源；任何一路读不出来就是 `Err`，点名是哪几路。
    pub sources: Result<InDbSources, SourcesUnreadable>,
    /// 各库此刻盖着的对齐代号，没盖的不在里面（与「登记过水位」那一路是同一次读）。
    pub stamps: BTreeMap<u32, String>,
    /// 库里那笔房间更新记录属于哪一代模型；没有记录、记录没写完整、读不出来，都是 `None`
    /// （与「上一笔记录」那一路是同一次读）。
    pub record_generation: Option<String>,
    /// 启动原来的整库初始化清单（`room_recompute::startup_full_init_targets`）：来源读不齐时退回它。
    pub baseline: BTreeSet<u32>,
}

impl StartupEvidence {
    /// 把读到的东西摆成证据。读不出来的那一路带着原因进 `sources`；对齐代号、记录的代号、启动原来的清单各自只用
    /// 读到了的部分——启动原来的清单本来就是这么拼的：模型里含房的库，并上上一笔记录里的库（读到了才并），
    /// 再并上 MDB 声明的设计库（`room_recompute::check_and_init_rooms_at_startup` 的开头）。
    pub(crate) fn assemble(
        generation: String,
        expected_dbnums: Vec<u32>,
        resident_room_dbnums: BTreeSet<u32>,
        registered: Result<Vec<RegisteredLibrary>, String>,
        model_rows: Result<Vec<u32>, String>,
        record: Result<Option<RoomUpdateRecord>, String>,
    ) -> Self {
        let stamps: BTreeMap<u32, String> = registered
            .as_ref()
            .map(|libraries| {
                libraries
                    .iter()
                    .filter_map(|library| Some((library.dbnum, library.stamp.clone()?)))
                    .collect()
            })
            .unwrap_or_default();
        let read_record = record.as_ref().ok().and_then(Option::as_ref);
        let record_generation = read_record
            .filter(|record| !record.room_updated_at.trim().is_empty())
            .map(|record| record.generation.clone());
        let mut room_dbnums = resident_room_dbnums.clone();
        if let Some(record) = read_record {
            room_dbnums.extend(record.room_dbnum_sesnos.keys().copied());
        }
        let baseline = room_recompute::startup_full_init_targets(&room_dbnums, &expected_dbnums);
        let sources = SourceReads {
            registered: registered.map(|libraries| {
                libraries
                    .into_iter()
                    .map(|library| (library.dbnum, library.db_type))
                    .collect()
            }),
            model_rows,
            previous_record: record.map(|record| {
                record
                    .map(|record| {
                        record
                            .room_dbnum_sesnos
                            .keys()
                            .copied()
                            .collect::<Vec<u32>>()
                    })
                    .unwrap_or_default()
            }),
        }
        .settle();
        Self {
            generation,
            expected_dbnums,
            resident_room_dbnums,
            sources,
            stamps,
            record_generation,
            baseline,
        }
    }
}

/// 启动补齐怎么做。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupPlan {
    pub action: StartupAction,
    /// 清单：要逐库重算的库；只补收尾时是核对过对齐代号的那些库（不重算）。
    pub targets: BTreeSet<u32>,
}

/// 启动补齐的方案（纯函数）：
/// - 清单在库里的来源有一路读不出来 → 退回启动原来的清单（[`StartupAction::RecomputeFallback`]）；
/// - 读齐了 → 清单是与重新初始化相同的五路并集（`room_recompute::room_rebuild_targets`）。库里那笔房间更新记录
///   属于这一代模型、清单上每个库又都盖着这一代的对齐代号，逐库重算就是已经做完了，只补收尾
///   （[`StartupAction::FinishOnly`]）；差任何一样都整套重算（[`StartupAction::Recompute`]）。
///
/// 「记录在」本身不算数：记录可能是按启动原来那份较小的清单算完写下的，清单之外的库还空着。对齐代号只在一个库的
/// 房间关系整库对齐之后才盖，清理那笔事务又把所有库的代号一并抹掉，所以「此刻盖着这一代」只能是清理之后算齐的。
pub(crate) fn plan_startup_completion(evidence: &StartupEvidence) -> StartupPlan {
    let sources = match &evidence.sources {
        Ok(sources) => sources,
        Err(_) => {
            return StartupPlan {
                action: StartupAction::RecomputeFallback,
                targets: evidence.baseline.clone(),
            };
        }
    };
    let targets = room_recompute::room_rebuild_targets(
        &evidence.expected_dbnums,
        &evidence.resident_room_dbnums,
        &sources.registered,
        &sources.model_rows,
        &sources.previous_record,
    );
    let generation = evidence.generation.as_str();
    let finished = !generation.trim().is_empty()
        && evidence.record_generation.as_deref() == Some(generation)
        && targets.iter().all(|dbnum| {
            room_recompute::library_alignment_owed(
                evidence.stamps.get(dbnum).map(String::as_str),
                Some(generation),
            )
            .is_none()
        });
    StartupPlan {
        action: if finished {
            StartupAction::FinishOnly
        } else {
            StartupAction::Recompute
        },
        targets,
    }
}

/// 现读一遍启动补齐要看的东西。库内三路的读法与重新初始化相同（`web_service::handlers::run_rooms_rebuild` 的 S1）。
async fn read_startup_evidence(outcome: &StartupInitOutcome) -> StartupEvidence {
    let registered = DbnumState::list_registered()
        .await
        .map(|states| {
            states
                .into_iter()
                .map(|state| RegisteredLibrary {
                    dbnum: state.dbnum,
                    db_type: state.db_type,
                    stamp: state.model_room_generation,
                })
                .collect::<Vec<_>>()
        })
        .map_err(|error| format!("{error:#}"));
    let model_rows = room_recompute::dbnums_with_model_rows()
        .await
        .map_err(|error| format!("{error:#}"));
    let record = crate::fast_model::room_resident::read_room_update_record_on(&aios_core::SUL_DB)
        .await
        .map_err(|error| format!("{error:#}"));
    StartupEvidence::assemble(
        outcome.model.input_version(),
        outcome.expected_dbnums(),
        outcome.model.room_dbnums(),
        registered,
        model_rows,
        record,
    )
}

/// 启动补齐（FR-033）——启动行为唯一的新增分支，`room_recompute::check_and_init_rooms_at_startup` 的第一句。
///
/// 上一次重新初始化在库内清理提交之后没有成功收尾（进程没了，或那一次没成）：库里的房间数据是残的。这一次启动的
/// 模型已经装好，接着把它做完：逐库重算的清单与重新初始化相同（五路并集），全部算齐、写了房间更新记录，回执才改记
/// 「启动时补齐」并落库；在那之前回执一直是那一次的结局。做的次序与重新初始化的后半程相同：面板锚点 → 立「在飞」
/// → 逐库重算 → 全部算齐才写记录 → 回执收尾落库。
///
/// 补齐期间持着与手动触发那一趟同一份独占：再触发的那一趟过不了闸，经接口触发的生成也不接。
///
/// 返回 `true` = 启动的房间检查由这里做完了（逐库重算过，成没成都在回执里），调用方不再往下走；`false` = 往下照常：
/// 没有需要补齐的回执（只看进程内那一份，不读库、不打日志），或逐库重算其实已经做完、这里只补了收尾，或此刻另有一趟
/// 重新初始化在做。
pub(crate) async fn complete_at_startup(outcome: &StartupInitOutcome) -> bool {
    use crate::fast_model::room_resident as resident;
    if !latest().as_ref().is_some_and(needs_completion) {
        return false;
    }
    // 先取独占再读库：取到手之后没有哪一趟重新初始化能开工，读到的证据在这一趟里不会被清理改掉。
    let Some(_exclusive) = resident::try_resume_rebuild() else {
        println!(
            "[房间启动补齐] 此刻另有一趟重新初始化在做（它从清理重新来过），启动补齐让位，启动的房间检查照常"
        );
        return false;
    };
    // 取到独占之后再看一眼：上一眼与取到独占之间，可能刚有一趟做完、换了回执。
    let Some(receipt) = latest().filter(needs_completion) else {
        return false;
    };
    let evidence = read_startup_evidence(outcome).await;
    let plan = plan_startup_completion(&evidence);
    println!(
        "[房间启动补齐] 上一次房间重新初始化（{} 开始，结局 {:?}）在库内清理之后没有成功收尾，这一次启动接着做",
        receipt.started_at, receipt.state
    );
    let mut run = ReinitRun::resume(receipt, plan.action);
    let list_from = match &evidence.sources {
        Ok(sources) => {
            run.note_sources_settled(&sources.model_rows);
            format!(
                "MDB 声明 {}、模型含房 {}、登记过水位 {}、有模型行 {}、上一笔记录 {}，五路并集",
                evidence.expected_dbnums.len(),
                evidence.resident_room_dbnums.len(),
                sources.registered.len(),
                sources.model_rows.len(),
                sources.previous_record.len()
            )
        }
        Err(unreadable) => {
            for (route, error) in &unreadable.routes {
                eprintln!(
                    "[房间启动补齐] 重算清单的来源「{}」读不出来，只按启动原来的清单重算；算完也不算补齐，下一次启动再补: {error}",
                    route.label()
                );
            }
            run.note_sources_unreadable(unreadable);
            "清单来源没读齐，按启动原来的清单".to_owned()
        }
    };
    run.note_generated(&outcome.model, outcome.elapsed_ms as u64);
    // 锚点表随库内清理整表清过：照这次启动的模型回填，没回填上是一处失败（启动段先前那一遍是尽力而为，不报数）。
    match crate::fast_model::room_anchor_sync::sync_room_anchors_reporting(&outcome.model).await {
        Ok(stats) => run.note_anchors(stats.rooms, stats.panels),
        Err(error) => {
            eprintln!("[房间启动补齐] 面板锚点（room_panel_anchor）没回填上: {error:#}");
            run.note_anchor_failure(format!("{error:#}"));
        }
    }
    if plan.action == StartupAction::FinishOnly {
        println!(
            "[房间启动补齐] 逐库重算已经做完：房间更新记录在库里、属于这一代模型，清单上 {} 个库（{list_from}）都盖着这一代的对齐代号；只补回执的收尾",
            plan.targets.len()
        );
        // 记录就在库里（方案是照着它定的），这一格照实记「写了」。往下的启动房间检查照常做（它要把记录装进进程、
        // 按水位做增量检测）。
        run.note_record(RecordSettle::Written);
        report_startup_completion(&run.finish().await);
        return false;
    }
    let targets: Vec<u32> = plan.targets.iter().copied().collect();
    println!(
        "[房间启动补齐] 逐库重算 {} 个库（{list_from}）",
        targets.len()
    );
    // 相位 / 库数 / 「在飞」一次就位，守卫活到函数末尾（回执收尾落定之后）才放；独占声明在它前面，最后归还。
    let _flight = resident::start_edge_recompute(targets.len());
    run.begin_recompute(targets.len());
    let mut all_ok = true;
    for dbnum in &targets {
        let library =
            room_recompute::recompute_dbnum_room_edges_reporting(*dbnum, TRIGGER_STARTUP_FULL_INIT)
                .await;
        if !library.stamped {
            all_ok = false;
        }
        run.note_library(library);
        resident::note_recompute_dbnum_done();
    }
    // 全部算齐才写房间更新记录（与启动整库初始化、重新初始化同一条规矩），写没写进库照实记。整库重算没有「没看」的库：
    // 留白集合为空；上一笔记录不沿用。
    let record = if !all_ok {
        RecordSettle::NotAttempted
    } else if room_recompute::refresh_room_update_record_with_model(
        &outcome.model,
        &BTreeSet::new(),
        None,
    )
    .await
    {
        RecordSettle::Written
    } else {
        RecordSettle::WriteFailed
    };
    run.note_record(record);
    report_startup_completion(&run.finish().await);
    true
}

/// 启动补齐收尾之后打一句：补成了，还是没补成、为什么。
fn report_startup_completion(receipt: &ReinitReceipt) {
    let note = receipt.startup.as_ref();
    let took = note
        .and_then(|note| note.duration_ms)
        .map(|ms| format!("，用时 {ms} ms"))
        .unwrap_or_default();
    match note.and_then(|note| note.error.as_deref()) {
        None if receipt.persisted => {
            println!("[房间启动补齐] 补齐完成，回执改记「启动时补齐」并已落库{took}")
        }
        None => eprintln!(
            "[房间启动补齐] 补齐完成{took}，但回执没写进库：库里还是补齐之前那一份，下一次启动会再补一次收尾"
        ),
        Some(error) => eprintln!(
            "[房间启动补齐] 这一次没补成{took}，回执仍是那一次的结局，下一次启动再补: {error}"
        ),
    }
}

// ---------------------------------------------------------------------------
// 清理（FR-001 – FR-005）里不属于入口函数的部分：库内三路来源读齐的判定、清盘上缓存、作废进程内缓存、
// 做完后数行数。库内那笔事务在 `web_service::handlers::clear_room_rebuild_edges_on`。
// ---------------------------------------------------------------------------

/// 重算清单在库里的三路来源各自读到了什么；读不出来的那一路带着原因。
pub(crate) struct SourceReads {
    /// 登记过水位的库：`(库号, 库类型)`。
    pub registered: Result<Vec<(u32, String)>, String>,
    /// 有模型行的库。
    pub model_rows: Result<Vec<u32>, String>,
    /// 上一笔房间更新记录里的库。
    pub previous_record: Result<Vec<u32>, String>,
}

/// 三路都读到了：原样交给 `room_recompute::room_rebuild_targets`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InDbSources {
    pub registered: Vec<(u32, String)>,
    pub model_rows: Vec<u32>,
    pub previous_record: Vec<u32>,
}

/// 至少一路读不出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourcesUnreadable {
    /// 读不出来的各路与原因，按「登记过水位 / 有模型行 / 上一笔记录」的固定次序。
    pub routes: Vec<(SourceRoute, String)>,
    /// 「有模型行的库」那一路读到的库号；那一路读不出来是 `None`。
    pub model_rows: Option<Vec<u32>>,
}

impl SourceReads {
    /// 三路读齐才算数（D1）：清理是整表删除，少读一路就会有库被清掉却不补算，所以任何一路读不出来都在
    /// 清理之前中止，并点名是哪几路、为什么。读到的内容原样交出去，不增不减。
    pub(crate) fn settle(self) -> Result<InDbSources, SourcesUnreadable> {
        match (self.registered, self.model_rows, self.previous_record) {
            (Ok(registered), Ok(model_rows), Ok(previous_record)) => Ok(InDbSources {
                registered,
                model_rows,
                previous_record,
            }),
            (registered, model_rows, previous_record) => {
                let mut routes = Vec::new();
                if let Err(error) = registered {
                    routes.push((SourceRoute::Registered, error));
                }
                let model_rows = match model_rows {
                    Ok(dbnums) => Some(dbnums),
                    Err(error) => {
                        routes.push((SourceRoute::ModelRows, error));
                        None
                    }
                };
                if let Err(error) = previous_record {
                    routes.push((SourceRoute::PreviousRecord, error));
                }
                Err(SourcesUnreadable { routes, model_rows })
            }
        }
    }
}

/// 清盘上缓存时要删的一项是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheEntry {
    /// 普通文件。
    File,
    /// 链接（符号链接、Windows 的目录联接）：只删链接本身，不跟过去。
    Link,
    /// 已经删空的子目录。
    EmptyDir,
}

/// 清盘上缓存没清完：卡在哪一项、为什么、此前已经删掉几项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheClearError {
    pub removed: u64,
    pub path: PathBuf,
    pub reason: String,
}

impl std::fmt::Display for CacheClearError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} 删不掉：{}（此前已删 {} 项）",
            self.path.display(),
            self.reason,
            self.removed
        )
    }
}

/// 把 `dir` 里的条目删光（文件、链接、子目录），`dir` 本身留着；返回删掉的条目数——文件与链接各算一项，
/// 子目录里的也算，子目录本身不算。`dir` 不存在 = 0 项、成功。
///
/// 任何一项删不掉就停下并点名（FR-005），后面的不再碰。按名字的次序删，同一份目录每次删的次序相同。
/// 链接只删链接本身、不跟过去：这个目录之外的东西一个不碰（FR-004）。删除动作由调用方给（测试注入失败）。
pub(crate) fn clear_cache_dir_with(
    dir: &Path,
    remove: &mut dyn FnMut(&Path, CacheEntry) -> std::io::Result<()>,
) -> Result<u64, CacheClearError> {
    let mut removed = 0;
    clear_cache_entries(dir, remove, &mut removed, true)?;
    Ok(removed)
}

fn clear_cache_entries(
    dir: &Path,
    remove: &mut dyn FnMut(&Path, CacheEntry) -> std::io::Result<()>,
    removed: &mut u64,
    is_root: bool,
) -> Result<(), CacheClearError> {
    let stuck = |removed: u64, path: &Path, error: std::io::Error| CacheClearError {
        removed,
        path: path.to_path_buf(),
        reason: error.to_string(),
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if is_root && error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(stuck(*removed, dir, error)),
    };
    let mut listed = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| stuck(*removed, dir, error))?;
        let path = entry.path();
        // `DirEntry::file_type` 不跟链接：链接就是链接，不是它指向的文件或目录。
        let kind = entry
            .file_type()
            .map_err(|error| stuck(*removed, &path, error))?;
        listed.push((path, kind));
    }
    listed.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, kind) in listed {
        let entry = if kind.is_symlink() {
            CacheEntry::Link
        } else if kind.is_dir() {
            clear_cache_entries(&path, remove, removed, false)?;
            CacheEntry::EmptyDir
        } else {
            CacheEntry::File
        };
        remove(&path, entry).map_err(|error| stuck(*removed, &path, error))?;
        if entry != CacheEntry::EmptyDir {
            *removed += 1;
        }
    }
    Ok(())
}

fn remove_cache_entry(path: &Path, entry: CacheEntry) -> std::io::Result<()> {
    match entry {
        CacheEntry::File => std::fs::remove_file(path),
        CacheEntry::EmptyDir => std::fs::remove_dir(path),
        // 指向目录的链接在 Windows 上要按目录删（删的仍是链接本身），其余按文件删。
        CacheEntry::Link => std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path)),
    }
}

/// 清空盘上的房间输入缓存 `<meshes_dir>/room-input-cache`（FR-002），返回删掉的条目数。只动这一个目录里的条目：
/// 与构件模型共用的 `.mesh` 文件在它的上一级，一个不碰（FR-004）。删文件放到阻塞线程上做。
pub(crate) async fn clear_room_input_cache() -> Result<u64, CacheClearError> {
    let dir = crate::options::meshes_dir().join(ROOM_INPUT_CACHE_DIR);
    let named = dir.clone();
    match tokio::task::spawn_blocking(move || clear_cache_dir_with(&dir, &mut remove_cache_entry))
        .await
    {
        Ok(result) => result,
        Err(error) => Err(CacheClearError {
            removed: 0,
            path: named,
            reason: format!("清理任务没跑完: {error}"),
        }),
    }
}

/// [`invalidate_in_process`] 放掉了什么（日志用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct InProcessInvalidation {
    /// 分组缓存放掉的代数。
    pub group_generations: usize,
    /// 房间模型、面板网格、换代段。
    pub rooms: ForgottenRooms,
    /// 停放的反查链清掉的条数。
    pub parked_reverse: usize,
}

/// 作废进程内的房间缓存（FR-003），库内清理提交之后调。纯内存，不会失败。
///
/// 分组缓存两代；已装上的房间模型两代（两种形态）连同面板网格缓存与换代段账本；停放的反查链；面板锚点同步代号；
/// 上一笔房间更新记录的镜像。
///
/// FR-003 里另外两项——水位镜像、已盖章代号镜像——是库上那两格的镜像，留在入口函数里紧跟库内清理成功的那一支
/// （写库成功即作废镜像；`web_service` 那边的源码钉认这个位置）。开工前对齐的失败退避账**不清**：
/// 那本账只许开工前对齐一处写，按文件版本键生效，重新初始化成功后装上的模型与该键一致，留着无害。
pub(crate) fn invalidate_in_process() -> InProcessInvalidation {
    let group_generations = crate::fast_model::room_topology::clear_group_cache();
    let rooms = crate::fast_model::room_resident::forget_installed_models();
    let parked_reverse = crate::data_interface::room_reverse::clear_all();
    crate::fast_model::room_anchor_sync::invalidate_synced_generation();
    crate::fast_model::room_resident::record_room_update_record(None);
    InProcessInvalidation {
        group_generations,
        rooms,
        parked_reverse,
    }
}

/// 三张房间表此刻各有多少行。哪一张数不出来（库读失败、超时），那一格就是 `None`，原因只进日志：
/// 这是核对用的数，不否掉结果。
pub(crate) async fn count_room_rows_on(db: &Surreal<Any>) -> RowsAfter {
    const TABLES: [&str; 3] = ["room_relate", "room_panel_relate", "room_panel_anchor"];
    let sql: String = TABLES
        .iter()
        .map(|table| format!("RETURN (SELECT count() FROM {table} GROUP ALL)[0].count ?? 0;"))
        .collect();
    let mut response =
        match tokio::time::timeout(ROW_COUNT_TIMEOUT, db.query(sql).into_future()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                eprintln!("[房间重新初始化] 做完后的行数没数出来（回执里留空）: {error:#}");
                return RowsAfter::default();
            }
            Err(_) => {
                eprintln!(
                    "[房间重新初始化] 做完后的行数 {} 秒内没数出来（回执里留空）",
                    ROW_COUNT_TIMEOUT.as_secs()
                );
                return RowsAfter::default();
            }
        };
    let mut cell = |index: usize| match response.take::<Option<u64>>(index) {
        Ok(count) => count,
        Err(error) => {
            eprintln!(
                "[房间重新初始化] {} 的行数没数出来（回执里留空）: {error:#}",
                TABLES[index]
            );
            None
        }
    };
    RowsAfter {
        room_relate: cell(0),
        room_panel_relate: cell(1),
        room_panel_anchor: cell(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::room_recompute::LibraryRecomputeNumbers;
    use crate::fast_model::room_load::{
        FailedPanel, GroupLoadCounts, PanelLoadCounts, RoomFunnel, RoomLoadPolicy, RoomRule,
    };

    fn new_slot() -> RwLock<Option<ReinitReceipt>> {
        RwLock::new(None)
    }

    fn shown(slot: &RwLock<Option<ReinitReceipt>>) -> serde_json::Value {
        health_of(slot.read().unwrap().as_ref(), "")
    }

    fn library(
        dbnum: u32,
        has_model_rows: Option<bool>,
        stamped: bool,
        relations: usize,
    ) -> LibraryRoomRecompute {
        LibraryRoomRecompute {
            dbnum,
            stamped,
            detail: if stamped {
                "整库重算完成并盖章".to_owned()
            } else {
                "根清单取不出".to_owned()
            },
            numbers: LibraryRecomputeNumbers {
                has_model_rows,
                roots: 4,
                covered: if stamped { 4 } else { 0 },
                relations,
                elapsed_ms: 12,
            },
        }
    }

    fn summary(failed: usize) -> RoomLoadSummary {
        RoomLoadSummary {
            policy: RoomLoadPolicy::Regenerate,
            groups: GroupLoadCounts {
                from_cache: 0,
                rescanned: 29,
            },
            funnel: RoomFunnel {
                candidates: 7339,
                keyword_hits: 215,
                compliant: 215,
            },
            rule: RoomRule {
                room_noun: "FRMW".to_owned(),
                panel_depth: 2,
                key_words: vec!["-RM".to_owned()],
                extract_rule: None,
                name_rule: Some(r"^[A-Z]\d{3}$".to_owned()),
                name_rule_text: "一个大写字母加三位数字".to_owned(),
            },
            panels: PanelLoadCounts {
                registered: 230,
                from_cache: 0,
                regenerated: 230 - failed,
                without_geometry: 0,
                failed,
            },
            failed_panels: (0..failed)
                .map(|index| FailedPanel {
                    dbnum: 7997,
                    panel: format!("24381/{index}"),
                    reason: "e3d-service-unavailable".to_owned(),
                })
                .collect(),
        }
    }

    fn generate(failed: usize) -> GenerateSection {
        GenerateSection::assemble(
            29,
            vec![9002],
            215,
            "g-new".to_owned(),
            10_062,
            Some(&summary(failed)),
        )
    }

    async fn mem_db(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("isolated mem database");
        db.use_ns("room_reinit")
            .use_db(name)
            .await
            .expect("fixture ns/db");
        db
    }

    /// 回执里的阶段名就是进度帧的阶段名：面板拿同一串字面去对两边。
    #[test]
    fn stage_names_are_the_progress_phase_names() {
        let name = |stage: ReinitStage| serde_json::to_value(stage).unwrap();
        assert_eq!(name(ReinitStage::Clear), "clear");
        assert_eq!(name(ReinitStage::SourceSnapshot), "source-snapshot");
        assert_eq!(name(ReinitStage::PanelGenerate), "panel-generate");
        assert_eq!(name(ReinitStage::MeshWarm), "mesh-warm");
        assert_eq!(name(ReinitStage::EdgeRecompute), "edge-recompute");
        assert_eq!(name(ReinitStage::Done), "done");

        // 进度帧那边立阶段名的地方：占门（`clear`）、装载器（`mesh-warm`）、立「在飞」（`edge-recompute`）在
        // `room_resident.rs` 的生产代码里；「读取房间数据」那一步由调用方立——启动段与重新初始化入口各一处。
        let resident = production_part(include_str!("room_resident.rs"));
        for phase in ["clear", "mesh-warm", "edge-recompute"] {
            assert!(
                resident.contains(&format!("\"{phase}\"")),
                "进度帧那边用的是同一个阶段名: {phase}"
            );
        }
        for (caller, source) in [
            ("lib.rs", include_str!("../lib.rs")),
            (
                "web_service/handlers.rs",
                include_str!("../web_service/handlers.rs"),
            ),
        ] {
            assert!(
                source.contains("mark_loading(\"source-snapshot\")"),
                "{caller} 立「读取房间数据」那一步用的是同一个阶段名"
            );
        }
        assert_eq!(
            name(ReinitStage::PanelGenerate),
            crate::fast_model::room_resident::PANEL_GENERATE_PHASE
        );

        assert_eq!(
            ReinitStage::generating_step("source-snapshot"),
            Some(ReinitStage::SourceSnapshot)
        );
        assert_eq!(
            ReinitStage::generating_step("panel-generate"),
            Some(ReinitStage::PanelGenerate)
        );
        assert_eq!(
            ReinitStage::generating_step("mesh-warm"),
            Some(ReinitStage::MeshWarm)
        );
        for phase in ["edge-recompute", "clear", "done", "spatial-tree", ""] {
            assert_eq!(
                ReinitStage::generating_step(phase),
                None,
                "不是生成阶段的步子: {phase}"
            );
        }
    }

    #[test]
    fn a_run_is_visible_from_the_moment_it_opens_and_unknown_parts_are_null() {
        let slot = new_slot();
        assert_eq!(shown(&slot), serde_json::Value::Null, "从没跑过是 null");
        let _run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        let json = shown(&slot);
        assert_eq!(json["state"], "running");
        assert_eq!(json["stage"], "clear");
        assert_eq!(json["trigger"], "rooms_rebuild");
        assert_eq!(json["persisted"], false);
        assert!(json["started_at"].as_str().is_some_and(|at| !at.is_empty()));
        for part in [
            "finished_at",
            "duration_ms",
            "error",
            "clear",
            "generate",
            "recompute",
        ] {
            assert!(json[part].is_null(), "{part} 还没做到，应为 null: {json}");
        }
    }

    #[test]
    fn a_generating_receipt_follows_the_live_progress_phase_and_nothing_else_does() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        let live = |phase: &str| health_of(slot.read().unwrap().as_ref(), phase)["stage"].clone();
        assert_eq!(live("panel-generate"), "panel-generate");
        assert_eq!(live("mesh-warm"), "mesh-warm");
        assert_eq!(
            live("spatial-tree"),
            "source-snapshot",
            "认不得的阶段不改回执自己记的那一步"
        );
        assert_eq!(
            live("edge-recompute"),
            "source-snapshot",
            "上一轮留下的进度帧不把这一次往前拉"
        );
        run.enter(ReinitStage::Clear);
        assert_eq!(live("mesh-warm"), "clear", "出了生成阶段就不再跟进度帧");
        run.begin_recompute(0);
        assert_eq!(live("mesh-warm"), "edge-recompute");
        run.settle();
        run.publish();
        assert_eq!(live("panel-generate"), "done", "做完的回执不跟进度帧走");
    }

    #[test]
    fn counts_never_taken_stay_null_and_measured_zeros_stay_zero() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_cleared(ClearCounts {
            room_relate: Some(0),
            room_panel_relate: Some(215),
            room_panel_anchor: Some(230),
            alignment_rows: Some(0),
            cache_files: None,
        });
        run.note_source_unreadable(SourceRoute::ModelRows, "枚举模型行所属库失败: timeout");
        let json = shown(&slot);
        assert_eq!(json["clear"]["room_relate"], 0, "数出来是零写 0");
        assert_eq!(json["clear"]["alignment_rows"], 0);
        assert_eq!(json["clear"]["room_panel_relate"], 215);
        assert!(
            json["clear"]["cache_files"].is_null(),
            "没清过缓存，不写 0: {json}"
        );
        let sources = &json["recompute"]["sources"];
        assert_eq!(sources["model_rows"], "枚举模型行所属库失败: timeout");
        for route in ["registered", "previous_record"] {
            assert!(
                sources[route].is_null(),
                "三路还没读完，{route} 还不知道: {json}"
            );
        }

        // 三路读完：没被点名读不出来的记「读到了」；读不出来的那一路不采信传进来的清单。
        run.note_sources_settled(&[7997, 8000]);
        let json = shown(&slot);
        let sources = &json["recompute"]["sources"];
        assert_eq!(sources["registered"], "ok");
        assert_eq!(sources["previous_record"], "ok");
        assert_eq!(sources["model_rows"], "枚举模型行所属库失败: timeout");
        assert!(
            json["recompute"]["libraries_with_models"].is_null(),
            "那一路没读到，总数说不出来: {json}"
        );
        assert!(json["recompute"]["record_written"].is_null());
        assert!(json["recompute"]["duration_ms"].is_null());

        // 清理提交了、数却没数出来：整组 null，不是 0。
        run.note_cleared(ClearCounts::default());
        let json = shown(&slot);
        for name in [
            "room_relate",
            "room_panel_relate",
            "room_panel_anchor",
            "alignment_rows",
            "cache_files",
        ] {
            assert!(json["clear"][name].is_null(), "{name}: {json}");
        }
    }

    #[test]
    fn coverage_counts_libraries_with_models_against_those_stamped() {
        let model_rows = BTreeSet::from([7997, 8000, 9002, 0]);
        let libraries = vec![
            library(7997, Some(true), true, 10),
            library(8000, Some(true), false, 0),
            // 那一路点到了，逐库重算没走到「有没有模型行」的判定：仍算有模型的库。
            library(9002, None, true, 4),
            // 没有模型行的声明库：盖了章也不计入。
            library(1112, Some(false), true, 0),
            // 只在进程内投影里有模型行：那一路没点到，逐库重算看到了。
            library(5555, Some(true), true, 2),
        ];
        assert_eq!(coverage(Some(&model_rows), &libraries), (Some(4), 3));
        assert_eq!(
            coverage(None, &libraries),
            (None, 2),
            "那一路没读到：总数说不出来，已重算只数逐库自己看到有模型行的"
        );
        assert_eq!(coverage(Some(&BTreeSet::new()), &[]), (Some(0), 0));

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.note_sources_settled(&[7997, 8000, 9002]);
        run.begin_recompute(libraries.len());
        assert_eq!(shown(&slot)["recompute"]["libraries_with_models"], 3);
        for library in libraries {
            run.note_library(library);
        }
        let json = shown(&slot);
        let section = &json["recompute"];
        assert_eq!(section["libraries_with_models"], 4);
        assert_eq!(section["libraries_with_models_recomputed"], 3);
        assert_eq!(section["targets"], 5);
        assert_eq!(section["succeeded"], 4);
        assert_eq!(section["failed"], 1);
        assert_eq!(section["relations"], 16);
        assert_eq!(
            section["libraries"].as_array().unwrap().len(),
            5,
            "逐库全列"
        );
        assert_eq!(
            section["libraries"][1],
            serde_json::json!({
                "dbnum": 8000,
                "stamped": false,
                "detail": "根清单取不出",
                "has_model_rows": true,
                "roots": 4,
                "covered": 0,
                "relations": 0,
                "elapsed_ms": 12,
            })
        );
        assert!(section["libraries"][2]["has_model_rows"].is_null());
    }

    #[test]
    fn the_generate_section_lists_at_most_fifty_failed_panels_and_keeps_the_total() {
        let json = serde_json::to_value(generate(60)).unwrap();
        assert_eq!(json["panels_failed"], 60, "总数如实");
        assert_eq!(
            json["failed_panels"].as_array().unwrap().len(),
            50,
            "点名最多 50 条"
        );
        assert_eq!(
            json["failed_panels"][0],
            serde_json::json!({ "dbnum": 7997, "panel": "24381/0", "reason": "e3d-service-unavailable" })
        );
        assert_eq!(json["libraries_declared"], 30);
        assert_eq!(json["libraries_scanned"], 29);
        assert_eq!(json["libraries_missing"], serde_json::json!([9002]));
        assert_eq!(json["rooms"], 215);
        assert_eq!(json["panels"], 230);
        assert_eq!(json["panels_from_cache"], 0);
        assert_eq!(json["panels_regenerated"], 170);
        assert_eq!(json["panels_without_geometry"], 0);
        assert_eq!(json["groups_from_cache"], 0);
        assert_eq!(json["groups_rescanned"], 29);
        assert_eq!(json["policy"], "regenerate");
        assert_eq!(
            json["funnel"],
            serde_json::json!({ "candidates": 7339, "keyword_hits": 215, "compliant": 215 })
        );
        assert_eq!(json["rule"]["room_noun"], "FRMW");
        assert_eq!(json["rule"]["key_words"], serde_json::json!(["-RM"]));
        assert_eq!(json["generation"], "g-new");
        assert_eq!(json["duration_ms"], 10_062);
        assert!(json["anchors"].is_null(), "锚点还没回填");
        assert!(
            json.get("load").is_none(),
            "计数摊平在生成段里，不再套一层: {json}"
        );

        // 模型不带装载报告：漏斗与规则是 null，计数那一组整组不出——拿不到就是拿不到，不填 0。
        let bare = serde_json::to_value(GenerateSection::assemble(
            2,
            Vec::new(),
            1,
            "g".to_owned(),
            5,
            None,
        ))
        .unwrap();
        for name in ["funnel", "rule"] {
            assert!(
                bare.get(name).is_some_and(|value| value.is_null()),
                "{name}: {bare}"
            );
        }
        for name in [
            "load",
            "panels",
            "panels_failed",
            "failed_panels",
            "groups_rescanned",
        ] {
            assert!(bare.get(name).is_none(), "{name}: {bare}");
        }
        assert_eq!(bare["libraries_declared"], 2);
        assert_eq!(bare["rooms"], 1);
    }

    #[test]
    fn a_run_succeeds_only_when_every_step_did() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.receipt.generate = Some(generate(0));
        run.note_sources_settled(&[7997]);
        run.enter(ReinitStage::Clear);
        run.note_cleared(ClearCounts {
            room_relate: Some(1200),
            room_panel_relate: Some(215),
            room_panel_anchor: Some(230),
            alignment_rows: Some(2),
            cache_files: None,
        });
        run.note_anchors(215, 230);
        run.begin_recompute(2);
        run.note_library(library(7997, Some(true), true, 1100));
        run.note_library(library(1112, Some(false), true, 0));
        run.note_record(RecordSettle::Written);
        run.settle();
        let receipt = run.receipt.clone();
        assert_eq!(receipt.state, ReinitState::Succeeded);
        assert_eq!(receipt.stage, ReinitStage::Done);
        assert_eq!(receipt.error, None);
        assert!(receipt.finished_at.is_some() && receipt.duration_ms.is_some());
        let section = receipt.recompute.as_ref().unwrap();
        assert_eq!(
            section.sources,
            SourceRoutes {
                registered: Some("ok".to_owned()),
                model_rows: Some("ok".to_owned()),
                previous_record: Some("ok".to_owned()),
            }
        );
        assert_eq!(section.record_written, Some(true));
        assert!(section.duration_ms.is_some());
        assert_eq!(
            (
                section.libraries_with_models,
                section.libraries_with_models_recomputed
            ),
            (Some(1), 1)
        );
        assert_eq!(
            receipt.generate.as_ref().unwrap().anchors,
            Some(AnchorBackfill {
                rooms: Some(215),
                panels: Some(230),
                error: None
            })
        );
    }

    #[test]
    fn a_run_fails_when_any_step_failed_and_names_each_one() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.receipt.generate = Some(generate(0));
        run.note_source_unreadable(SourceRoute::PreviousRecord, "decode failed");
        run.note_sources_settled(&[7997]);
        run.enter(ReinitStage::Clear);
        run.note_anchor_failure("room_panel_anchor 事务提交失败");
        run.begin_recompute(3);
        run.note_library(library(7997, Some(true), true, 10));
        run.note_library(library(8000, Some(true), false, 0));
        run.note_library(library(9002, None, false, 0));
        run.note_record(RecordSettle::NotAttempted);
        run.settle();
        let receipt = run.receipt.clone();
        assert_eq!(receipt.state, ReinitState::Failed);
        assert_eq!(
            receipt.stage,
            ReinitStage::SourceSnapshot,
            "停在第一处失败的那一步"
        );
        let error = receipt.error.as_deref().unwrap();
        for needle in [
            "上一笔更新记录里的库",
            "decode failed",
            "面板锚点回填失败",
            "2 个库的房间关系没算成：8000、9002",
        ] {
            assert!(
                error.contains(needle),
                "每一处失败都要点名，缺 `{needle}`: {error}"
            );
        }
        assert_eq!(
            receipt.recompute.as_ref().unwrap().record_written,
            Some(false)
        );
        assert!(
            !error.contains("更新记录没写进库"),
            "按规矩没去写，不是写失败: {error}"
        );
        let anchors = receipt.generate.as_ref().unwrap().anchors.clone().unwrap();
        assert_eq!((anchors.rooms, anchors.panels), (None, None));
        assert_eq!(
            anchors.error.as_deref(),
            Some("room_panel_anchor 事务提交失败")
        );

        // 只有库没算成：停在重算那一步；记录该写没写进去也是一处失败。
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.begin_recompute(1);
        run.note_library(library(8000, Some(true), false, 0));
        run.settle();
        assert_eq!(run.receipt.stage, ReinitStage::EdgeRecompute);
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 1));
        run.note_record(RecordSettle::WriteFailed);
        run.settle();
        assert_eq!(run.receipt.state, ReinitState::Failed);
        assert!(
            run.receipt
                .error
                .as_deref()
                .unwrap()
                .contains("更新记录没写进库")
        );

        // 重新生成整体没成：停在装载当时的那一步。
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.note_generate_failed(ReinitStage::PanelGenerate, "读文件侧房间分组失败");
        run.settle();
        assert_eq!(run.receipt.stage, ReinitStage::PanelGenerate);
        assert!(run.receipt.generate.is_none() && run.receipt.recompute.is_none());
        assert!(
            run.receipt
                .error
                .as_deref()
                .unwrap()
                .contains("读文件侧房间分组失败")
        );
    }

    /// 落库只动自己那一格，往返逐字相等——错误文本里的反斜杠、单双引号、换行都原样回来。
    #[tokio::test]
    async fn the_receipt_roundtrips_byte_for_byte_and_touches_only_its_own_field() {
        use crate::fast_model::room_resident::{
            RoomUpdateRecord, read_resident_blocked_on, read_room_update_record_on,
            render_resident_blocked_write, write_room_update_record_on,
        };
        let db = mem_db("roundtrip").await;
        db.query("UPSERT room_build:main SET spatial_epoch = 355, tree_entries = 105650;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let record = RoomUpdateRecord {
            room_updated_at: "2026-11-18T10:00:00+08:00".into(),
            room_dbnum_sesnos: std::collections::BTreeMap::from([(7997, 10)]),
            generation: "g1".into(),
        };
        write_room_update_record_on(&db, &record).await.unwrap();
        db.query(render_resident_blocked_write(Some("旧原因")))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(read_receipt_on(&db).await.unwrap(), None, "还没写过");

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.receipt.generate = Some(generate(3));
        run.note_source_unreadable(
            SourceRoute::ModelRows,
            "D:\\meshes\\room-input-cache\\a'b\"c 打不开\n第二行\t制表 {\"k\": 1} \\'",
        );
        run.begin_recompute(1);
        run.note_library(library(8000, Some(true), false, 0));
        run.settle();
        let mut receipt = run.receipt.clone();
        receipt.persisted = true;

        write_receipt_on(&db, &receipt).await.unwrap();
        assert_eq!(
            read_receipt_text_on(&db).await.unwrap().as_deref(),
            Some(serde_json::to_string(&receipt).unwrap().as_str()),
            "库里那一格与写进去的文本逐字相等"
        );
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(receipt.clone()));

        // 同一行别的格原样。
        #[derive(Deserialize)]
        struct Stamp {
            spatial_epoch: u64,
            tree_entries: u64,
        }
        let stamps: Vec<Stamp> = db
            .query("SELECT spatial_epoch, tree_entries FROM room_build:main;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take_serde(0)
            .unwrap();
        assert_eq!(stamps.len(), 1, "仍是同一行");
        assert_eq!(
            (stamps[0].spatial_epoch, stamps[0].tree_entries),
            (355, 105650),
            "空间凭据没动"
        );
        assert_eq!(read_room_update_record_on(&db).await.unwrap(), Some(record));
        assert_eq!(
            read_resident_blocked_on(&db).await.unwrap().as_deref(),
            Some("旧原因")
        );

        // 再写一份：只留最近一次。
        let mut newer = receipt.clone();
        newer.started_at = "2026-11-18T12:00:00+08:00".into();
        newer.error = None;
        newer.state = ReinitState::Succeeded;
        write_receipt_on(&db, &newer).await.unwrap();
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(newer));
    }

    #[tokio::test]
    async fn an_absent_or_unreadable_receipt_reads_as_none() {
        let db = mem_db("unreadable").await;
        assert_eq!(read_receipt_on(&db).await.unwrap(), None, "连那一行都没有");
        for (case, value) in [
            ("那一格是空的", "NONE"),
            ("不是 JSON", "'not json'"),
            ("JSON 但不是回执", "'{\"state\":\"nonsense\"}'"),
            ("存成了对象而不是文本", "{ state: 'running' }"),
            ("存成了数字", "42"),
        ] {
            db.query(format!(
                "UPSERT room_build:main SET {RECEIPT_FIELD} = {value};"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
            assert_eq!(read_receipt_on(&db).await.unwrap(), None, "{case}");
        }
    }

    #[tokio::test]
    async fn finishing_persists_the_receipt_and_says_so_when_it_could_not() {
        let db = mem_db("finish").await;
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 3));
        run.note_record(RecordSettle::Written);
        let receipt = run.finish_on(&db).await;
        assert_eq!(receipt.state, ReinitState::Succeeded);
        assert!(receipt.persisted);
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(receipt.clone()));
        assert_eq!(slot.read().unwrap().clone(), Some(receipt));

        // 那一格写不进去（这个临时库里把它定成整数）：结局照定，进程内那份标「未落库」。
        let broken = mem_db("finish_broken").await;
        broken
            .query(format!(
                "DEFINE FIELD {RECEIPT_FIELD} ON TABLE room_build TYPE int;"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 3));
        run.note_record(RecordSettle::Written);
        let receipt = run.finish_on(&broken).await;
        assert_eq!(receipt.state, ReinitState::Succeeded, "没落库不改结局");
        assert!(!receipt.persisted);
        assert_eq!(
            slot.read()
                .unwrap()
                .as_ref()
                .map(|receipt| receipt.persisted),
            Some(false)
        );
        assert_eq!(read_receipt_on(&broken).await.unwrap(), None);
    }

    #[test]
    fn restoring_at_startup_never_replaces_a_receipt_this_process_already_has() {
        let slot = new_slot();
        let mut old = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        old.settle();
        let from_db = old.receipt.clone();
        let empty = new_slot();
        restore_in(&empty, from_db.clone());
        assert_eq!(
            empty.read().unwrap().clone(),
            Some(from_db.clone()),
            "空的就装上"
        );

        let live = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
        restore_in(&slot, from_db);
        assert_eq!(
            slot.read().unwrap().as_ref().map(|receipt| receipt.state),
            Some(ReinitState::Running),
            "本进程正在做的那一份不被库里的旧回执盖掉"
        );
        drop(live);
    }

    #[test]
    fn a_run_dropped_before_it_settles_reads_as_interrupted_not_running() {
        let slot = new_slot();
        {
            let mut run =
                ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::SourceSnapshot);
            run.enter(ReinitStage::Clear);
            run.note_clear_failed("boom");
            assert_eq!(shown(&slot)["state"], "running");
        }
        let json = shown(&slot);
        assert_eq!(
            json["state"], "interrupted",
            "没走到收尾就放下，不许永远停在进行中: {json}"
        );
        assert_eq!(json["stage"], "clear", "停在哪一步照旧");
        assert_eq!(json["persisted"], false);
        assert!(json["finished_at"].is_string() && json["duration_ms"].is_u64());
        let error = json["error"].as_str().expect("中断要说原因");
        assert!(
            error.contains("boom") && error.contains("没走到收尾"),
            "先前记下的失败与「中断」都在: {error}"
        );

        // 走到收尾的那一份，放下时不改。
        let slot = new_slot();
        {
            let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
            run.settle();
            run.publish();
        }
        assert_eq!(shown(&slot)["state"], "succeeded");
    }

    // ---- 清理：盘上缓存（T302） ----

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"x").unwrap();
    }

    /// 目录里的条目删净并逐项计数（子目录里的也算，子目录本身不算）；目录本身留着（FR-002）。
    #[test]
    fn clearing_the_cache_dir_removes_and_counts_every_entry_and_keeps_the_dir() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join(ROOM_INPUT_CACHE_DIR);
        touch(&cache.join("groups-7997.bin"));
        touch(&cache.join("panel-a.geo"));
        touch(&cache.join("nested").join("panel-b.geo"));
        touch(&cache.join("nested").join("deeper").join("panel-c.geo"));
        std::fs::create_dir_all(cache.join("empty")).unwrap();

        assert_eq!(
            clear_cache_dir_with(&cache, &mut remove_cache_entry),
            Ok(4),
            "四个文件各算一项，子目录本身不算"
        );
        assert!(cache.is_dir(), "缓存目录本身留着");
        assert_eq!(
            std::fs::read_dir(&cache).unwrap().count(),
            0,
            "里面一项不剩（子目录也删了）"
        );

        // 已经空了再清一次：0 项、成功。目录不存在也是 0 项、成功——不替它建目录。
        assert_eq!(clear_cache_dir_with(&cache, &mut remove_cache_entry), Ok(0));
        let absent = root.path().join("no-such-dir");
        assert_eq!(
            clear_cache_dir_with(&absent, &mut remove_cache_entry),
            Ok(0)
        );
        assert!(!absent.exists());
    }

    /// 有一项删不掉：停在那一项，点名路径与原因，报出此前已删几项；后面的不再碰（FR-005）。
    #[test]
    fn a_cache_entry_that_cannot_be_removed_fails_the_clear_and_is_named() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join(ROOM_INPUT_CACHE_DIR);
        for name in ["a.bin", "b.bin", "c.bin"] {
            touch(&cache.join(name));
        }
        let stuck = cache.join("b.bin");
        let mut refuse_b = |path: &Path, entry: CacheEntry| {
            if path == stuck {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "被别的进程占用",
                ));
            }
            remove_cache_entry(path, entry)
        };
        let error = clear_cache_dir_with(&cache, &mut refuse_b).unwrap_err();
        assert_eq!(error.removed, 1, "按名字次序删：a 删了，卡在 b");
        assert_eq!(error.path, stuck);
        assert!(error.reason.contains("被别的进程占用"), "{error}");
        let shown = error.to_string();
        assert!(
            shown.contains("b.bin")
                && shown.contains("被别的进程占用")
                && shown.contains("已删 1 项"),
            "点名路径、原因、已删几项: {shown}"
        );
        assert!(!cache.join("a.bin").exists());
        assert!(
            stuck.is_file() && cache.join("c.bin").is_file(),
            "卡住之后的不再碰"
        );

        // 删空了的子目录删不掉，同样是失败、同样点名；里面已经删掉的文件照实计数。
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join(ROOM_INPUT_CACHE_DIR);
        touch(&cache.join("nested").join("panel.geo"));
        let mut refuse_dirs = |path: &Path, entry: CacheEntry| match entry {
            CacheEntry::EmptyDir => Err(std::io::Error::other("目录被占用")),
            _ => remove_cache_entry(path, entry),
        };
        let error = clear_cache_dir_with(&cache, &mut refuse_dirs).unwrap_err();
        assert_eq!(
            (error.removed, error.path.clone()),
            (1, cache.join("nested"))
        );
    }

    /// 只动 `room-input-cache` 这一个目录：同级的 `.mesh` 文件（与构件模型共用）和别的目录一个不少（FR-004）。
    #[test]
    fn sibling_mesh_files_and_other_directories_are_never_touched() {
        let root = tempfile::tempdir().unwrap();
        let meshes = root.path();
        let kept = [
            meshes.join("1001.mesh"),
            meshes.join("1002.mesh"),
            meshes.join("lod").join("1001_L1.mesh"),
            meshes.join("room-input-cache.bak").join("old.bin"),
        ];
        for path in &kept {
            touch(path);
        }
        let cache = meshes.join(ROOM_INPUT_CACHE_DIR);
        touch(&cache.join("groups-7997.bin"));
        touch(&cache.join("panels").join("24381_17.geo"));

        assert_eq!(clear_cache_dir_with(&cache, &mut remove_cache_entry), Ok(2));
        for path in &kept {
            assert!(path.is_file(), "{} 不许动", path.display());
        }
        assert_eq!(
            std::fs::read_dir(meshes).unwrap().count(),
            5,
            "上一级的条目一个不少：两个 .mesh、lod、.bak、缓存目录本身"
        );
    }

    /// 文件里 `mod tests` 之前的部分（生产代码）。
    fn production_part(source: &str) -> &str {
        source
            .split_once("\nmod tests {")
            .map_or(source, |(production, _)| production)
    }

    /// 清的目录就是两个装载器写的那个目录：三处拼的是同一个名字，都在 `meshes_dir` 下面。
    #[test]
    fn the_cleared_directory_is_the_one_both_loaders_write() {
        assert_eq!(ROOM_INPUT_CACHE_DIR, "room-input-cache");
        for (name, source) in [
            ("room_resident.rs", include_str!("room_resident.rs")),
            ("room_topology.rs", include_str!("room_topology.rs")),
        ] {
            assert!(
                production_part(source).contains(".join(\"room-input-cache\")"),
                "{name} 拼缓存目录的字面量变了：清理清的就不是它写的那个目录了"
            );
        }
        assert!(
            production_part(include_str!("room_reinit.rs"))
                .contains("crate::options::meshes_dir().join(ROOM_INPUT_CACHE_DIR)"),
            "清理拼目录的起点与装载器相同：meshes_dir"
        );
    }

    // ---- 清理：库内三路来源（T306） ----

    /// 三路各是「读到 / 读不出来」，共八种：只有三路都读到才往下走，内容原样；其余一律中止，
    /// 读不出来的每一路都点名、原因原样、次序固定。
    #[test]
    fn the_three_in_db_sources_settle_only_when_all_three_were_read() {
        let registered = || vec![(7997u32, "DESI".to_owned()), (9002, "CATA".to_owned())];
        let model_rows = || vec![7997u32, 8000];
        let previous = || vec![7997u32];
        for mask in 0u8..8 {
            let fails = |bit: u8| mask & (1 << bit) != 0;
            let reads = SourceReads {
                registered: if fails(0) {
                    Err("水位表读超时".to_owned())
                } else {
                    Ok(registered())
                },
                model_rows: if fails(1) {
                    Err("模型行枚举失败".to_owned())
                } else {
                    Ok(model_rows())
                },
                previous_record: if fails(2) {
                    Err("记录解析不了".to_owned())
                } else {
                    Ok(previous())
                },
            };
            let settled = reads.settle();
            if mask == 0 {
                assert_eq!(
                    settled,
                    Ok(InDbSources {
                        registered: registered(),
                        model_rows: model_rows(),
                        previous_record: previous(),
                    }),
                    "三路都读到：原样交出去"
                );
                continue;
            }
            let unreadable = settled.expect_err("任何一路读不出来都中止");
            let mut expected = Vec::new();
            if fails(0) {
                expected.push((SourceRoute::Registered, "水位表读超时".to_owned()));
            }
            if fails(1) {
                expected.push((SourceRoute::ModelRows, "模型行枚举失败".to_owned()));
            }
            if fails(2) {
                expected.push((SourceRoute::PreviousRecord, "记录解析不了".to_owned()));
            }
            assert_eq!(unreadable.routes, expected, "组合 {mask:03b}");
            assert_eq!(
                unreadable.model_rows,
                if fails(1) { None } else { Some(model_rows()) },
                "组合 {mask:03b}：「有模型行的库」读到了就带着，读不出来就没有"
            );
        }
    }

    /// 来源读不出来的那一趟：回执逐路点名，读到了的照记「读到了」；结局失败、停在清理、清理没提交。
    #[test]
    fn unreadable_sources_are_named_in_the_receipt_and_nothing_was_cleared() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        let unreadable = SourceReads {
            registered: Err("水位表读超时".to_owned()),
            model_rows: Ok(vec![7997, 8000]),
            previous_record: Err("记录解析不了".to_owned()),
        }
        .settle()
        .unwrap_err();
        run.note_sources_unreadable(&unreadable);
        run.settle();
        run.publish();
        let json = shown(&slot);
        assert_eq!(json["state"], "failed");
        assert_eq!(json["stage"], "clear");
        assert_eq!(json["clear_committed"], false);
        assert!(
            json["clear"].is_null() && json["rows_after"].is_null(),
            "什么都没清、库没动: {json}"
        );
        let sources = &json["recompute"]["sources"];
        assert_eq!(sources["registered"], "水位表读超时");
        assert_eq!(sources["model_rows"], "ok");
        assert_eq!(sources["previous_record"], "记录解析不了");
        assert_eq!(json["recompute"]["libraries_with_models"], 2);
        let error = json["error"].as_str().expect("失败要说原因");
        for named in [
            "登记过水位的库",
            "水位表读超时",
            "上一笔更新记录里的库",
            "记录解析不了",
        ] {
            assert!(error.contains(named), "{named}: {error}");
        }
        assert!(
            !error.contains("有模型行的库"),
            "读到了的那一路不点名: {error}"
        );
    }

    // ---- 清理：回执里的三格与事务里的标记（T301） ----

    /// 盘上缓存那一格先记，库内清理提交后还在；提交了才算「清理已提交」。盘上缓存卡住的那一趟：
    /// 已删的照实记，结局失败，清理没提交。
    #[test]
    fn cache_and_database_clear_counts_are_recorded_separately() {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_cache_cleared(444);
        let json = shown(&slot);
        assert_eq!(json["clear"]["cache_files"], 444);
        assert!(
            json["clear"]["room_relate"].is_null(),
            "库还没清，不写 0: {json}"
        );
        assert_eq!(json["clear_committed"], false);

        run.note_cleared(ClearCounts {
            room_relate: Some(59_305),
            room_panel_relate: Some(215),
            room_panel_anchor: Some(230),
            alignment_rows: Some(29),
            cache_files: None,
        });
        let json = shown(&slot);
        assert_eq!(
            json["clear"]["cache_files"], 444,
            "先前记的盘上缓存那一格留着"
        );
        assert_eq!(json["clear"]["room_relate"], 59_305);
        assert_eq!(json["clear"]["alignment_rows"], 29);
        assert_eq!(json["clear_committed"], true);

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_cache_clear_failed(&CacheClearError {
            removed: 3,
            path: PathBuf::from("room-input-cache").join("b.bin"),
            reason: "被别的进程占用".to_owned(),
        });
        run.settle();
        run.publish();
        let json = shown(&slot);
        assert_eq!(json["state"], "failed");
        assert_eq!(json["stage"], "clear");
        assert_eq!(json["clear"]["cache_files"], 3, "已经删掉的照实记");
        assert_eq!(json["clear_committed"], false);
        let error = json["error"].as_str().expect("失败要说原因");
        assert!(
            error.contains("b.bin") && error.contains("被别的进程占用"),
            "点名卡在哪一项: {error}"
        );
    }

    /// 清理事务里写进库的标记：与进程内那份只差「清理已提交」「已落库」两格；用与收尾落库同一种写法写进去，
    /// 逐字读得回；读回进程时是「被中断」、停在清理、清理已提交。
    #[tokio::test]
    async fn the_clear_marker_reads_back_as_interrupted_with_the_clear_committed() {
        let db = mem_db("marker").await;
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_sources_settled(&[7997]);
        run.note_cache_cleared(12);
        let marker = run.clear_marker();
        let parsed: ReinitReceipt = serde_json::from_str(&marker).unwrap();
        assert_eq!(
            parsed,
            ReinitReceipt {
                clear_committed: true,
                persisted: true,
                ..run.receipt.clone()
            }
        );
        assert_eq!(parsed.state, ReinitState::Running);
        assert!(
            !run.receipt.clear_committed,
            "取标记不改进程内那份：事务还没提交"
        );

        db.query(format!(
            "UPSERT room_build:main SET {};",
            receipt_assignment(&marker)
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(
            read_receipt_text_on(&db).await.unwrap().as_deref(),
            Some(marker.as_str()),
            "写进去的与读回来的逐字相等"
        );
        let read = read_receipt_on(&db).await.unwrap().expect("标记读得回来");
        assert_eq!(read, parsed);

        let restored = new_slot();
        restore_in(&restored, read);
        let json = shown(&restored);
        assert_eq!(json["state"], "interrupted", "做它的进程已经不在了: {json}");
        assert_eq!(json["stage"], "clear");
        assert_eq!(json["clear_committed"], true);
        assert_eq!(json["clear"]["cache_files"], 12);
        assert_eq!(json["recompute"]["sources"]["model_rows"], "ok");
        assert!(
            json["error"]
                .as_str()
                .is_some_and(|error| error.contains(INTERRUPTED_AT_READ_BACK)),
            "要说是怎么中断的: {json}"
        );
    }

    /// 读回时只改「进行中」的那一种：改记「被中断」，其余各格留着；别的结局原样；再改一次不变。
    #[test]
    fn only_a_running_receipt_is_rewritten_when_read_back() {
        let slot = new_slot();
        let base = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::MeshWarm)
            .receipt
            .clone();
        assert_eq!(base.state, ReinitState::Running);

        let read = as_read_back(ReinitReceipt {
            clear_committed: true,
            ..base.clone()
        });
        assert_eq!(read.state, ReinitState::Interrupted);
        assert_eq!(read.stage, ReinitStage::MeshWarm, "停在哪一步照旧");
        assert!(read.clear_committed, "清理提交没有照旧");
        assert_eq!(read.error.as_deref(), Some(INTERRUPTED_AT_READ_BACK));
        assert_eq!(as_read_back(read.clone()), read, "再改一次不变");

        let with_error = as_read_back(ReinitReceipt {
            error: Some("面板锚点回填失败：x".to_owned()),
            ..base.clone()
        });
        assert_eq!(
            with_error.error,
            Some(format!("面板锚点回填失败：x；{INTERRUPTED_AT_READ_BACK}")),
            "先前记下的失败留着"
        );

        for state in [
            ReinitState::Succeeded,
            ReinitState::Failed,
            ReinitState::Interrupted,
            ReinitState::CompletedAtStartup,
        ] {
            let settled = ReinitReceipt {
                state,
                ..base.clone()
            };
            assert_eq!(as_read_back(settled.clone()), settled, "{state:?} 原样");
        }
    }

    /// 清理提交之后没走到收尾就被放下：进程内那份改记「被中断」，并说明库里留的是哪一份。
    #[test]
    fn a_run_dropped_after_the_clear_says_which_copy_the_database_holds() {
        let slot = new_slot();
        {
            let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
            run.note_cleared(ClearCounts::default());
            run.enter(ReinitStage::PanelGenerate);
        }
        let json = shown(&slot);
        assert_eq!(json["state"], "interrupted");
        assert_eq!(json["stage"], "panel-generate");
        assert_eq!(json["clear_committed"], true);
        assert_eq!(json["persisted"], false);
        let error = json["error"].as_str().expect("中断要说原因");
        assert!(
            error.contains("没走到收尾") && error.contains("清理提交时写下的那一份"),
            "{error}"
        );
    }

    /// 重新生成失败时对外的那句话不许说「存量边不动」：这条路上房间数据在生成之前就清掉了。装载器点名的形态、键、
    /// 原因照留，外面套着的说明照留；不是装载器那一类错误的原样带出。
    #[test]
    fn a_generate_failure_never_claims_the_old_edges_were_kept() {
        use crate::fast_model::room_resident::ResidentForm;

        let build = |key: Option<&str>| ResidentBuildError {
            form: ResidentForm::Published,
            key: key.map(str::to_owned),
            reasons: vec!["读文件侧房间分组失败: attlib.dat 打不开".to_owned()],
        };
        let loader_words = build(None).to_string();
        assert!(
            loader_words.contains("存量边不动"),
            "装载器那句话改了，这里的改写要跟着看一眼: {loader_words}"
        );

        let said = format!("{:#}", generate_failure(anyhow::Error::new(build(None))));
        assert_eq!(
            said,
            "常驻房间模型（published）建不起来，房间数据已在本轮清空、没有重建: \
             读文件侧房间分组失败: attlib.dat 打不开"
        );

        let wrapped = anyhow::Error::new(build(Some("k1"))).context("外层说明");
        let said = format!("{:#}", generate_failure(wrapped));
        assert_eq!(
            said,
            "外层说明: 常驻房间模型（published k1）建不起来，房间数据已在本轮清空、没有重建: \
             读文件侧房间分组失败: attlib.dat 打不开"
        );

        let other = generate_failure(anyhow::anyhow!("库连不上").context("读分组"));
        assert_eq!(format!("{other:#}"), "读分组: 库连不上");
    }

    // ---- 做完后库里的实际行数（T312） ----

    /// 收尾时数出来的是库里三张表实际的行数（没有行的表是 0，不是空），随回执落库；清理没提交的那一趟不数。
    #[tokio::test]
    async fn finishing_counts_the_rows_actually_in_the_three_tables() {
        let db = mem_db("rows_after").await;
        db.query(
            "CREATE room_relate:a SET n = 1; CREATE room_relate:b SET n = 2; CREATE room_relate:c SET n = 3; \
             CREATE room_panel_relate:a SET n = 1; CREATE room_panel_relate:b SET n = 2;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let in_db = RowsAfter {
            room_relate: Some(3),
            room_panel_relate: Some(2),
            room_panel_anchor: Some(0),
        };
        assert_eq!(count_room_rows_on(&db).await, in_db);

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_cleared(ClearCounts::default());
        let receipt = run.finish_on(&db).await;
        assert_eq!(receipt.rows_after, Some(in_db));
        assert_eq!(
            shown(&slot)["rows_after"],
            serde_json::json!({ "room_relate": 3, "room_panel_relate": 2, "room_panel_anchor": 0 })
        );
        assert_eq!(
            read_receipt_on(&db).await.unwrap(),
            Some(receipt),
            "行数随回执落库"
        );

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_clear_failed("事务回滚");
        let receipt = run.finish_on(&db).await;
        assert_eq!(receipt.rows_after, None, "库没动的那一趟不数");
        assert!(shown(&slot)["rows_after"].is_null());
    }

    /// 数不出来（这个连接没选命名空间，每一句都报错）：三格都是 `null`，不是 0；结局照定，不被它否掉。
    #[tokio::test]
    async fn rows_that_cannot_be_counted_stay_null_and_never_veto_the_outcome() {
        let unusable = surrealdb::engine::any::connect("mem://")
            .await
            .expect("isolated mem database");
        assert_eq!(count_room_rows_on(&unusable).await, RowsAfter::default());

        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_cleared(ClearCounts::default());
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 3));
        run.note_record(RecordSettle::Written);
        let receipt = run.finish_on(&unusable).await;
        assert_eq!(
            receipt.state,
            ReinitState::Succeeded,
            "行数数不出来不改结局"
        );
        assert_eq!(receipt.rows_after, Some(RowsAfter::default()));
        let json = shown(&slot);
        for table in ["room_relate", "room_panel_relate", "room_panel_anchor"] {
            assert!(
                json["rows_after"][table].is_null(),
                "{table} 数不出来是 null，不是 0: {json}"
            );
        }
    }

    /// 从 `signature` 起到函数体收口（第一处行首 `}`）之前的源码。
    fn function_text<'a>(source: &'a str, signature: &str) -> &'a str {
        let text = source
            .split_once(signature)
            .unwrap_or_else(|| panic!("{signature} 不在了"))
            .1;
        let end = text
            .find("\n}\n")
            .or_else(|| text.find("\n}\r\n"))
            .unwrap_or(text.len());
        &text[..end]
    }

    /// 接线的守护：`/health` 的 `room_build` 挂着这一格；重新初始化入口的每个出口（提前返回、正常走完）都把回执
    /// 收尾落库；启动时从库里读回。少一处，「上一次做了什么」就没有、只在进程里、或者重启就丢。
    #[test]
    fn the_receipt_is_served_by_health_settled_on_every_exit_and_restored_at_startup() {
        let handlers = include_str!("../web_service/handlers.rs");
        assert!(
            handlers.contains(r#""reinit": crate::fast_model::room_reinit::health(),"#),
            "/health 的 room_build 要挂上 reinit 这一格"
        );

        let rebuild = function_text(handlers, "async fn run_rooms_rebuild(");
        let mut rest = rebuild;
        while let Some((before, after)) = rest.split_once("return;") {
            assert!(
                before.trim_end().ends_with("receipt.finish().await;"),
                "run_rooms_rebuild 的提前返回之前要先把回执收尾落库，这一处没有: …{}",
                before
                    .char_indices()
                    .rev()
                    .nth(160)
                    .map_or(before, |(at, _)| &before[at..])
            );
            rest = after;
        }
        let last_statement = rebuild
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//"))
            .last();
        assert_eq!(
            last_statement,
            Some("receipt.finish().await;"),
            "run_rooms_rebuild 正常走完的最后一句是回执收尾落库"
        );

        let startup = function_text(
            include_str!("../lib.rs"),
            "async fn prepare_room_resident_at_startup(",
        );
        assert!(
            startup.contains("crate::fast_model::room_reinit::restore_at_startup().await;"),
            "启动的房间段要把库里的回执读回进程"
        );
    }

    // ---- 启动补齐（T401 / T402） ----

    /// 一份「清理提交之后被中断」的回执，像重启后从库里读回来的那样：清理事务写下的标记，读回时改记「被中断」。
    fn interrupted_after_clear() -> ReinitReceipt {
        let slot = new_slot();
        let mut run = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_sources_settled(&[7997]);
        run.note_cache_cleared(12);
        let marker: ReinitReceipt = serde_json::from_str(&run.clear_marker()).unwrap();
        as_read_back(marker)
    }

    /// 上一个进程在清理提交之后没了：库里是清理事务写下的那份标记。返回重启后的进程内回执槽与读回来的那一份。
    async fn restarted_after_clear(
        db: &Surreal<Any>,
    ) -> (RwLock<Option<ReinitReceipt>>, ReinitReceipt) {
        let before = new_slot();
        let mut run = ReinitRun::open_in(&before, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        run.note_sources_settled(&[7997]);
        run.note_cache_cleared(12);
        db.query(format!(
            "UPSERT room_build:main SET {};",
            receipt_assignment(&run.clear_marker())
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        drop(run);

        let slot = new_slot();
        restore_in(
            &slot,
            read_receipt_on(db).await.unwrap().expect("标记读得回来"),
        );
        let read = slot.read().unwrap().clone().expect("读回进程了");
        (slot, read)
    }

    /// 「需要补齐」的判定表：库里清过（这一次清的，或开工时就已经是清过没补齐的），而且没有成功收尾。
    /// 「进行中」不算——那只可能是本进程里活着的一趟。
    #[test]
    fn completion_is_owed_after_a_clear_that_never_reached_a_successful_end() {
        let base = interrupted_after_clear();
        assert_eq!(base.state, ReinitState::Interrupted);
        assert!(base.clear_committed);
        assert!(
            needs_completion(&base),
            "清理事务写下的标记读回来就是「需要补齐」"
        );

        let table = [
            (true, false, ReinitState::Interrupted, true),
            (true, false, ReinitState::Failed, true),
            (false, true, ReinitState::Interrupted, true),
            (false, true, ReinitState::Failed, true),
            (true, true, ReinitState::Failed, true),
            (false, false, ReinitState::Interrupted, false),
            (false, false, ReinitState::Failed, false),
            (true, false, ReinitState::Running, false),
            (false, true, ReinitState::Running, false),
            (true, false, ReinitState::Succeeded, false),
            (false, true, ReinitState::Succeeded, false),
            (true, false, ReinitState::CompletedAtStartup, false),
            (false, true, ReinitState::CompletedAtStartup, false),
        ];
        for (clear_committed, cleared_before, state, owed) in table {
            let receipt = ReinitReceipt {
                clear_committed,
                cleared_before,
                state,
                ..base.clone()
            };
            assert_eq!(
                needs_completion(&receipt),
                owed,
                "清理提交 {clear_committed}、开工前已清 {cleared_before}、结局 {state:?}"
            );
        }
    }

    /// 早于 `cleared_before`、`startup` 这两格的回执照样读得回来：都按「没有」算。
    #[test]
    fn receipts_written_before_the_startup_fields_still_parse() {
        let receipt = interrupted_after_clear();
        let mut json = serde_json::to_value(&receipt).unwrap();
        let object = json.as_object_mut().unwrap();
        assert!(object.remove("cleared_before").is_some());
        assert!(object.remove("startup").is_some());
        let parsed: ReinitReceipt = serde_json::from_value(json).unwrap();
        assert!(!parsed.cleared_before);
        assert_eq!(parsed.startup, None);
        assert_eq!(parsed, receipt);
    }

    /// 换掉一份还欠着补齐的回执的那一次，把这笔账接过来：它在自己的清理之前中止（库没动），库里仍是上一次清过
    /// 没补齐的样子，回执仍说「需要补齐」；直到有一次成功收尾，账才了结。
    #[tokio::test]
    async fn a_run_that_replaces_a_receipt_still_owed_completion_takes_the_debt_over() {
        let db = mem_db("debt").await;
        let slot = new_slot();

        // 第一次：清理提交之后重新生成没成。
        let mut first = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        assert!(!first.receipt.cleared_before, "前面没有回执");
        first.note_cleared(ClearCounts::default());
        first.note_generate_failed(ReinitStage::SourceSnapshot, "attlib.dat 打不开");
        let first = first.finish_on(&db).await;
        assert!(needs_completion(&first));

        // 第二次：没走到自己的清理就中止（清单来源读不出来）。
        let mut second = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        assert!(second.receipt.cleared_before);
        assert_eq!(shown(&slot)["cleared_before"], true);
        second.note_source_unreadable(SourceRoute::ModelRows, "库连不上");
        let second = second.finish_on(&db).await;
        assert_eq!(second.state, ReinitState::Failed);
        assert!(!second.clear_committed, "这一次自己没清");
        assert_eq!(second.rows_after, None, "这一次没动库，不数行数");
        assert!(
            needs_completion(&second),
            "库里仍是上一次清过没补齐的样子：这笔账不许随回执被换掉而消失"
        );
        let stored = read_receipt_on(&db).await.unwrap().expect("落库了");
        assert!(
            needs_completion(&as_read_back(stored)),
            "重启读回来仍然需要补齐"
        );

        // 第三次：做成了。
        let mut third = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        assert!(third.receipt.cleared_before);
        third.note_cleared(ClearCounts::default());
        third.note_record(RecordSettle::Written);
        let third = third.finish_on(&db).await;
        assert_eq!(third.state, ReinitState::Succeeded);
        assert!(!needs_completion(&third));

        let fourth = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        assert!(!fourth.receipt.cleared_before, "成功收尾之后不再带着");
    }

    fn registered_library(dbnum: u32, db_type: &str, stamp: Option<&str>) -> RegisteredLibrary {
        RegisteredLibrary {
            dbnum,
            db_type: db_type.to_owned(),
            stamp: stamp.map(str::to_owned),
        }
    }

    fn update_record(generation: &str, dbnums: &[u32]) -> RoomUpdateRecord {
        RoomUpdateRecord {
            room_updated_at: "2026-11-18T15:00:00+08:00".to_owned(),
            room_dbnum_sesnos: dbnums.iter().map(|dbnum| (*dbnum, 3)).collect(),
            generation: generation.to_owned(),
        }
    }

    /// 启动补齐读到的东西。模型那两路固定：MDB 声明 7997、7998，模型含房 7997。
    struct EvidenceParts {
        generation: &'static str,
        registered: Result<Vec<RegisteredLibrary>, String>,
        model_rows: Result<Vec<u32>, String>,
        record: Result<Option<RoomUpdateRecord>, String>,
    }

    impl EvidenceParts {
        /// 逐库重算其实已经做完的局面：记录属于这一代，五路并集上的库（7997、7998、8500、9001、9002）都盖着这一代。
        /// 9001 只登记过水位，9002 只有模型行，8500 只在上一笔记录里——都在 MDB 声明之外；17 是元数据库，不进清单。
        fn finished() -> Self {
            Self {
                generation: "g-now",
                registered: Ok(vec![
                    registered_library(7997, "DESI", Some("g-now")),
                    registered_library(7998, "DESI", Some("g-now")),
                    registered_library(8500, "DESI", Some("g-now")),
                    registered_library(9001, "DESI", Some("g-now")),
                    registered_library(9002, "DESI", Some("g-now")),
                    registered_library(17, "DICT", None),
                ]),
                model_rows: Ok(vec![7997, 9002]),
                record: Ok(Some(update_record("g-now", &[7997, 8500]))),
            }
        }

        fn restamp(mut self, dbnum: u32, stamp: Option<&str>) -> Self {
            let libraries = self.registered.as_mut().expect("那一路读到了");
            let library = libraries
                .iter_mut()
                .find(|library| library.dbnum == dbnum)
                .expect("有这个库");
            library.stamp = stamp.map(str::to_owned);
            self
        }

        fn evidence(self) -> StartupEvidence {
            StartupEvidence::assemble(
                self.generation.to_owned(),
                vec![7997, 7998],
                BTreeSet::from([7997]),
                self.registered,
                self.model_rows,
                self.record,
            )
        }
    }

    /// 启动补齐的方案表（来源读齐了的那一半）：清单是五路并集；只有「记录属于这一代 + 清单上每个库都盖着这一代」
    /// 才只补收尾，差任何一样都整套重算。
    #[test]
    fn the_startup_plan_only_skips_the_recompute_when_every_listed_library_is_proven_current() {
        let union = BTreeSet::from([7997, 7998, 8500, 9001, 9002]);

        let finished = plan_startup_completion(&EvidenceParts::finished().evidence());
        assert_eq!(finished.action, StartupAction::FinishOnly);
        assert_eq!(
            finished.targets, union,
            "核对的是五路并集：声明之外的 8500 / 9001 / 9002 在，元数据库 17 不在"
        );

        let recompute = |parts: EvidenceParts, why: &str| {
            let plan = plan_startup_completion(&parts.evidence());
            assert_eq!(plan.action, StartupAction::Recompute, "{why}");
            plan.targets
        };

        assert_eq!(
            recompute(
                EvidenceParts::finished().restamp(9001, None),
                "声明之外、只登记过水位的库没盖章"
            ),
            union
        );
        assert_eq!(
            recompute(
                EvidenceParts::finished().restamp(7998, Some("g-old")),
                "有一个库盖的是上一代"
            ),
            union
        );

        // 只有模型行、连水位行都没有的库：没地方盖章，当然没算过；它仍在清单里。
        let mut no_watermark_row = EvidenceParts::finished();
        no_watermark_row
            .registered
            .as_mut()
            .unwrap()
            .retain(|library| library.dbnum != 9002);
        assert_eq!(
            recompute(no_watermark_row, "只有模型行的库没有对齐代号"),
            union
        );

        // 记录不在：那一路的 8500 仍由「登记过水位」带进清单。
        let mut no_record = EvidenceParts::finished();
        no_record.record = Ok(None);
        assert_eq!(
            recompute(no_record, "没有房间更新记录，盖章再齐也要重算"),
            union
        );

        let mut stale_record = EvidenceParts::finished();
        stale_record.record = Ok(Some(update_record("g-old", &[7997, 8500])));
        assert_eq!(recompute(stale_record, "记录属于上一代模型"), union);

        let mut blank_record = EvidenceParts::finished();
        blank_record.record = Ok(Some(RoomUpdateRecord {
            room_updated_at: "  ".to_owned(),
            ..update_record("g-now", &[7997, 8500])
        }));
        assert_eq!(recompute(blank_record, "记录没写完整"), union);

        // 模型代号是空的：盖章与记录「恰好」也是空串，不算证明。
        let mut no_generation = EvidenceParts::finished();
        no_generation.generation = "";
        no_generation.record = Ok(Some(update_record("", &[7997, 8500])));
        for dbnum in [7997, 7998, 8500, 9001, 9002] {
            no_generation = no_generation.restamp(dbnum, Some(""));
        }
        assert_eq!(recompute(no_generation, "模型代号为空"), union);
    }

    /// 方案表的另一半：库内三路任何一路读不出来，都退回启动原来的清单——模型含房的库、上一笔记录里的库
    /// （读到了才并）、MDB 声明的设计库；读不出来的那一路带着原因。
    #[test]
    fn the_startup_plan_falls_back_to_the_startup_list_when_a_source_is_unreadable() {
        let fallback = |parts: EvidenceParts, route: SourceRoute| {
            let evidence = parts.evidence();
            let unreadable = evidence.sources.clone().expect_err("有一路读不出来");
            assert_eq!(
                unreadable.routes,
                vec![(route, "库连不上".to_owned())],
                "点名的是读不出来的那一路"
            );
            let plan = plan_startup_completion(&evidence);
            assert_eq!(plan.action, StartupAction::RecomputeFallback);
            assert_eq!(plan.targets, evidence.baseline, "清单就是启动原来那一份");
            evidence
        };

        let mut parts = EvidenceParts::finished();
        parts.registered = Err("库连不上".to_owned());
        let evidence = fallback(parts, SourceRoute::Registered);
        assert_eq!(evidence.baseline, BTreeSet::from([7997, 7998, 8500]));
        assert!(
            evidence.stamps.is_empty(),
            "那一路没读到，就没有对齐代号可说"
        );

        let mut parts = EvidenceParts::finished();
        parts.model_rows = Err("库连不上".to_owned());
        let evidence = fallback(parts, SourceRoute::ModelRows);
        assert_eq!(evidence.baseline, BTreeSet::from([7997, 7998, 8500]));

        let mut parts = EvidenceParts::finished();
        parts.record = Err("库连不上".to_owned());
        let evidence = fallback(parts, SourceRoute::PreviousRecord);
        assert_eq!(
            evidence.baseline,
            BTreeSet::from([7997, 7998]),
            "记录读不出来就不并它：与启动原来的拼法相同"
        );
        assert_eq!(evidence.record_generation, None);
    }

    /// 启动补齐全部做成：回执改记「启动时补齐」并落库——还是那一次的回执（触发、开始时刻、清理段照旧），生成、
    /// 重算两段是这一次填的；做成之前对外一直是「被中断」。
    #[tokio::test]
    async fn a_resumed_run_that_finishes_everything_is_recorded_as_completed_at_startup() {
        let db = mem_db("resume_done").await;
        let (slot, read) = restarted_after_clear(&db).await;
        assert!(needs_completion(&read));

        let mut run = ReinitRun::resume_in(&slot, read.clone(), StartupAction::Recompute);
        let json = shown(&slot);
        assert_eq!(
            json["state"], "interrupted",
            "做成之前仍是那一次的结局: {json}"
        );
        assert_eq!(json["stage"], "clear");
        assert_eq!(
            json["persisted"], false,
            "进程内这份多了补齐的记录，库里还没有"
        );
        assert_eq!(json["startup"]["action"], "recompute");
        assert_eq!(json["startup"]["error"], serde_json::Value::Null);
        assert_eq!(json["startup"]["duration_ms"], serde_json::Value::Null);
        assert_eq!(
            json["recompute"],
            serde_json::Value::Null,
            "那一次留下的半截数清掉了，由这一次重填"
        );
        assert_eq!(json["clear"]["cache_files"], 12, "清理段留着");

        run.note_sources_settled(&[7997]);
        run.receipt.generate = Some(generate(0));
        run.note_anchors(215, 230);
        run.begin_recompute(2);
        let json = shown(&slot);
        assert_eq!(json["stage"], "edge-recompute", "补到哪一步看得到");
        assert_eq!(json["state"], "interrupted");
        run.note_library(library(7997, Some(true), true, 10));
        run.note_library(library(7998, Some(false), true, 0));
        run.note_record(RecordSettle::Written);
        let done = run.finish_on(&db).await;

        assert_eq!(done.state, ReinitState::CompletedAtStartup);
        assert_eq!(done.stage, ReinitStage::Done);
        assert_eq!(done.error, None, "那一次「被中断」的说法不再留着");
        assert_eq!(done.trigger, read.trigger);
        assert_eq!(done.started_at, read.started_at, "还是那一次");
        assert!(done.finished_at.is_some());
        assert_eq!(done.duration_ms, None, "中间隔着重启，说不出这一次用了多久");
        assert!(done.persisted);
        assert!(done.clear_committed);
        assert_eq!(done.clear.and_then(|clear| clear.cache_files), Some(12));
        let note = done.startup.as_ref().expect("补齐的记录");
        assert_eq!(note.action, StartupAction::Recompute);
        assert_eq!(note.error, None);
        assert!(note.duration_ms.is_some(), "补齐自己用了多久");
        let recompute = done.recompute.as_ref().expect("重算段");
        assert_eq!(
            (recompute.targets, recompute.succeeded, recompute.failed),
            (2, 2, 0)
        );
        assert_eq!(recompute.record_written, Some(true));
        assert_eq!(recompute.libraries_with_models, Some(1));
        assert_eq!(recompute.libraries_with_models_recomputed, 1);
        assert!(
            done.generate
                .as_ref()
                .is_some_and(|generate| generate.anchors.is_some()),
            "生成段与锚点是这一次填的"
        );
        assert!(done.rows_after.is_some(), "清理提交过：收尾时数了行数");
        assert!(!needs_completion(&done), "账了结了");

        assert_eq!(
            read_receipt_on(&db).await.unwrap(),
            Some(done.clone()),
            "库里就是这一份"
        );
        assert_eq!(slot.read().unwrap().clone(), Some(done.clone()));
        assert_eq!(shown(&slot)["state"], "completed_at_startup");
        assert_eq!(as_read_back(done.clone()), done, "再读回来原样");
    }

    /// 启动补齐没做成（有库没算齐）：那一次的结局原样留着，库里也是；这一次差在哪记在 `startup` 里，
    /// 下一次启动读回来仍然需要补齐。
    #[tokio::test]
    async fn a_resumed_run_that_falls_short_leaves_the_earlier_ending_in_place() {
        let db = mem_db("resume_short").await;
        let (slot, read) = restarted_after_clear(&db).await;

        let mut run = ReinitRun::resume_in(&slot, read.clone(), StartupAction::Recompute);
        run.note_sources_settled(&[7997, 9999]);
        run.begin_recompute(2);
        run.note_library(library(7997, Some(true), true, 10));
        run.note_library(library(9999, Some(true), false, 0));
        run.note_record(RecordSettle::NotAttempted);
        let after = run.finish_on(&db).await;

        assert_eq!(after.state, ReinitState::Interrupted);
        assert_eq!(after.stage, read.stage, "停在哪一步说的还是那一次");
        assert_eq!(after.error, read.error);
        assert_eq!(after.finished_at, read.finished_at);
        assert_eq!(after.duration_ms, read.duration_ms);
        assert!(after.persisted);
        let note = after.startup.as_ref().expect("补齐的记录");
        assert!(note.duration_ms.is_some());
        let error = note.error.as_deref().expect("没补成要说差在哪");
        assert!(
            error.contains("1 个库的房间关系没算成") && error.contains("9999"),
            "{error}"
        );
        let recompute = after.recompute.as_ref().expect("重算段是这一次的");
        assert_eq!((recompute.succeeded, recompute.failed), (1, 1));
        assert_eq!(recompute.record_written, Some(false));
        assert_eq!(recompute.libraries_with_models, Some(2));
        assert_eq!(recompute.libraries_with_models_recomputed, 1);
        assert!(needs_completion(&after));

        let stored = read_receipt_on(&db).await.unwrap().expect("落库了");
        assert_eq!(stored, after);
        assert!(needs_completion(&as_read_back(stored)), "下一次启动接着补");
    }

    /// 清单来源没读齐、退回启动原来的清单的那一次：清单上的库全算齐、记录也写了，仍不算补齐——点名哪一路没读到，
    /// 回执留着等下一次启动。
    #[tokio::test]
    async fn a_fallback_run_never_counts_as_completed() {
        let db = mem_db("resume_fallback").await;
        let (slot, read) = restarted_after_clear(&db).await;

        let mut run = ReinitRun::resume_in(&slot, read, StartupAction::RecomputeFallback);
        run.note_sources_unreadable(&SourcesUnreadable {
            routes: vec![(SourceRoute::ModelRows, "库连不上".to_owned())],
            model_rows: None,
        });
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 10));
        run.note_record(RecordSettle::Written);
        let after = run.finish_on(&db).await;

        assert_eq!(after.state, ReinitState::Interrupted);
        assert!(needs_completion(&after));
        let note = after.startup.as_ref().expect("补齐的记录");
        assert_eq!(note.action, StartupAction::RecomputeFallback);
        let error = note.error.as_deref().expect("要说为什么不算补齐");
        assert!(
            error.contains("有模型行的库") && error.contains("库连不上"),
            "{error}"
        );
        let recompute = after.recompute.as_ref().expect("重算段");
        assert_eq!(recompute.sources.model_rows.as_deref(), Some("库连不上"));
        assert_eq!(recompute.sources.registered.as_deref(), Some(SOURCE_READ));
        assert_eq!(
            recompute.libraries_with_models, None,
            "那一路没读到，说不出总数"
        );
        assert_eq!(recompute.record_written, Some(true));
        assert_eq!(shown(&slot)["startup"]["action"], "recompute-fallback");
    }

    /// 只补收尾：一个库都不重算，回执改记「启动时补齐」；重算段里逐库结果是空的，记录记「写了」。
    #[tokio::test]
    async fn a_finish_only_run_completes_without_recomputing_any_library() {
        let db = mem_db("resume_finish_only").await;
        let (slot, read) = restarted_after_clear(&db).await;

        let mut run = ReinitRun::resume_in(&slot, read, StartupAction::FinishOnly);
        run.note_sources_settled(&[7997]);
        run.note_record(RecordSettle::Written);
        let done = run.finish_on(&db).await;

        assert_eq!(done.state, ReinitState::CompletedAtStartup);
        assert_eq!(done.stage, ReinitStage::Done);
        assert_eq!(done.error, None);
        let recompute = done.recompute.as_ref().expect("重算段");
        assert!(recompute.libraries.is_empty());
        assert_eq!(recompute.targets, 0);
        assert_eq!(recompute.record_written, Some(true));
        assert_eq!(
            done.startup.as_ref().map(|note| note.action),
            Some(StartupAction::FinishOnly)
        );
        assert_eq!(shown(&slot)["startup"]["action"], "finish-only");
        assert!(!needs_completion(&done));
    }

    /// 接手的是「失败」的那一次（清理之后重新生成没成）：补的时候锚点没回填上就不算补成，那一次的失败原因照旧；
    /// 下一次启动再补、都成了，改记「启动时补齐」，先前的失败原因与上一次补齐留下的说法都不再留着。
    #[tokio::test]
    async fn a_failed_run_is_completed_the_same_way_and_an_anchor_failure_blocks_it() {
        let db = mem_db("resume_failed").await;
        let slot = new_slot();
        let mut failed = ReinitRun::open_in(&slot, TRIGGER_ROOMS_REBUILD, ReinitStage::Clear);
        failed.note_cleared(ClearCounts::default());
        failed.note_generate_failed(ReinitStage::SourceSnapshot, "attlib.dat 打不开");
        let failed = failed.finish_on(&db).await;
        assert_eq!(failed.state, ReinitState::Failed);
        assert!(needs_completion(&failed));

        let mut run = ReinitRun::resume_in(&slot, failed.clone(), StartupAction::Recompute);
        run.receipt.generate = Some(generate(0));
        run.note_anchor_failure("写锚点表超时");
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 10));
        run.note_record(RecordSettle::Written);
        let after = run.finish_on(&db).await;
        assert_eq!(after.state, ReinitState::Failed);
        assert_eq!(after.stage, failed.stage);
        assert_eq!(after.error, failed.error, "那一次的失败原因照旧");
        assert!(
            after
                .startup
                .as_ref()
                .and_then(|note| note.error.as_deref())
                .is_some_and(|error| error.contains("面板锚点回填失败")),
            "这一次差在锚点: {:?}",
            after.startup
        );
        assert!(needs_completion(&after));

        let stored = read_receipt_on(&db).await.unwrap().expect("落库了");
        let mut run = ReinitRun::resume_in(&slot, as_read_back(stored), StartupAction::Recompute);
        assert_eq!(
            shown(&slot)["generate"],
            serde_json::Value::Null,
            "上一次补齐填的两段也清掉重填"
        );
        run.begin_recompute(1);
        run.note_library(library(7997, Some(true), true, 10));
        run.note_record(RecordSettle::Written);
        let done = run.finish_on(&db).await;
        assert_eq!(done.state, ReinitState::CompletedAtStartup);
        assert_eq!(done.error, None);
        assert_eq!(
            done.startup.as_ref().and_then(|note| note.error.clone()),
            None
        );
        assert!(!needs_completion(&done));
    }

    /// 启动补齐做到一半被放下：那一次的结局照旧，只在 `startup` 里说这一次没补完、库里留的是哪一份。
    #[test]
    fn a_resumed_run_dropped_midway_keeps_the_earlier_ending() {
        let read = interrupted_after_clear();
        let slot = new_slot();
        {
            let mut run = ReinitRun::resume_in(&slot, read.clone(), StartupAction::Recompute);
            run.begin_recompute(3);
            run.note_library(library(7997, Some(true), true, 10));
        }
        let left = slot.read().unwrap().clone().expect("进程内那份还在");
        assert_eq!(left.state, read.state);
        assert_eq!(left.stage, read.stage);
        assert_eq!(left.error, read.error);
        assert_eq!(left.finished_at, read.finished_at);
        assert!(!left.persisted);
        let note = left.startup.as_ref().expect("补齐的记录");
        assert_eq!(note.duration_ms, None);
        assert!(
            note.error.as_deref().is_some_and(
                |error| error.contains("没走到收尾") && error.contains("补齐之前那一份")
            ),
            "{:?}",
            note.error
        );
        assert!(needs_completion(&left));
    }

    /// 启动补齐的接线（T402）：
    /// - 它是启动房间检查的第一句，做过就返回；整库初始化那一臂里没有它，清单照旧来自 `startup_full_init_targets(`；
    /// - 没有需要补齐的回执时，不读库、不打日志就返回；
    /// - 先取独占，再读库，再接手回执；清单来自方案（五路并集的那个纯函数），不看限定域；
    /// - 全部算齐才写记录，按写库结果分叉；只补收尾、逐库重算两个出口都把回执收尾落库。
    #[test]
    fn startup_completion_is_wired_as_the_first_statement_of_the_startup_room_check() {
        let room_recompute = production_part(include_str!("../data_interface/room_recompute.rs"));
        let startup = function_text(
            room_recompute,
            "pub(crate) async fn check_and_init_rooms_at_startup(",
        );
        let call = startup
            .find("if crate::fast_model::room_reinit::complete_at_startup(outcome).await {")
            .expect("启动房间检查要先问一句要不要补齐");
        let first_read = startup
            .find("read_room_update_record_on(")
            .expect("往下照常：读房间更新记录");
        let planner = startup
            .find("match plan_startup_room_check(")
            .expect("往下照常：定启动计划");
        assert!(
            call < first_read && first_read < planner,
            "补齐排在启动房间检查的最前面"
        );
        assert!(
            startup[call..first_read].contains("return;"),
            "补齐做过了就不再往下走"
        );
        assert_eq!(
            room_recompute.matches("complete_at_startup(").count(),
            1,
            "只有这一处调用"
        );
        let full_init = startup
            .split_once("StartupRoomCheckPlan::NeedsFullInit => {")
            .expect("整库初始化那一臂")
            .1
            .split_once("StartupRoomCheckPlan::UpToDate")
            .expect("到「已是最新」那一臂为止")
            .0;
        assert!(
            full_init.contains("startup_full_init_targets(") && !full_init.contains("room_reinit"),
            "没有需要补齐的回执时，整库初始化那一臂与原来相同: {full_init}"
        );

        // 「不看限定域」不在这里重复钉：`room_resident::tests::room_files_never_consult_the_watch_scope` 逐行管着这份文件。
        let reinit = production_part(include_str!("room_reinit.rs"));
        let complete = function_text(reinit, "pub(crate) async fn complete_at_startup(");
        let gate = complete
            .find("if !latest().as_ref().is_some_and(needs_completion) {")
            .expect("先看进程内的回执");
        let gate_return = gate
            + complete[gate..]
                .find("return false;")
                .expect("没有需要补齐的回执就返回");
        assert!(
            !complete[..gate_return].contains(".await")
                && !complete[..gate_return].contains("println!"),
            "没有需要补齐的回执时：不读库、不打日志"
        );
        let exclusive = complete
            .find("resident::try_resume_rebuild()")
            .expect("取独占");
        let evidence = complete
            .find("read_startup_evidence(outcome).await")
            .expect("读证据");
        let resume = complete.find("ReinitRun::resume(").expect("接手回执");
        assert!(
            gate_return < exclusive && exclusive < evidence && evidence < resume,
            "先取独占，再读库，再接手回执"
        );
        assert!(
            !complete[..evidence].contains(".await"),
            "取到独占之前不读库"
        );
        assert!(
            complete.contains("plan_startup_completion(&evidence)"),
            "做法与清单来自方案"
        );
        let flight = complete
            .find("resident::start_edge_recompute(")
            .expect("立「在飞」");
        let loop_start = complete.find("for dbnum in &targets {").expect("逐库循环");
        let gate_record = complete.find("if !all_ok {").expect("没算齐就不写记录");
        let record = complete
            .find("room_recompute::refresh_room_update_record_with_model(")
            .expect("写房间更新记录");
        assert!(
            flight < loop_start && loop_start < gate_record && gate_record < record,
            "立「在飞」→ 逐库重算 → 全部算齐才写记录"
        );
        let after_record = &complete[record..];
        let written = after_record
            .find("RecordSettle::Written")
            .expect("写进库了记「写了」");
        let write_failed = after_record
            .find("RecordSettle::WriteFailed")
            .expect("没写进库记「没写进」");
        assert!(written < write_failed, "按写库结果分叉");
        assert_eq!(
            complete.matches("run.finish().await").count(),
            2,
            "只补收尾、逐库重算两个出口都把回执收尾落库"
        );

        let plan = function_text(reinit, "pub(crate) fn plan_startup_completion(");
        assert!(
            plan.contains("room_recompute::room_rebuild_targets("),
            "清单是与重新初始化相同的五路并集"
        );
        assert!(
            plan.contains("room_recompute::library_alignment_owed("),
            "只补收尾要逐库核对对齐代号，判据与欠账那一条相同"
        );
    }
}
