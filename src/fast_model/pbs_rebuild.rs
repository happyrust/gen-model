//! PBS 树全量重建（计划 `.planning/2026-11-25-pbs-tree`）：一道门、一份回执、清理那一笔事务，以及六段编排。
//!
//! 重建是「先清后建」：一笔事务清掉 `pbs` / `pbs_owner` / `pdms_major`，再逐段调 vendor 现成的生成函数从头建。
//! 接口触发（`POST /api/v1/pbs/rebuild`）与启动开关（`rebuild_ssc_tree`）走同一道门、同一份回执。
//!
//! 回执两处：进程内一份给 `/api/v1/health → pbs`；库里一份在 `pbs_build:main.receipt`，存整段 JSON 文本
//! （与 `room_build:main.reinit_receipt` 同一种存法），重启后读回。「没数」与「0」分开：数不出来的那一格是 `null`。

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::Instant;

use aios_core::aios_db_mgr::aios_mgr::AiosDBMgr;
use aios_core::options::DbOption;
use aios_core::room::algorithm::{RoomInfo, query_all_room_name_on, room_code_of};
use aios_core::ssc_setting::{
    set_pbs_fixed_node, set_pbs_node, set_pbs_room_major_node, set_pbs_room_node_from,
    set_pdms_major_code,
};
use aios_core::{RefU64, RefnoEnum};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::embedded_surql::replay_hd_room_code_on;

/// 接口触发（`POST /api/v1/pbs/rebuild`）。
pub(crate) const TRIGGER_API: &str = "api";
/// 启动开关 `rebuild_ssc_tree` 触发。
pub(crate) const TRIGGER_STARTUP: &str = "startup";

const INTERRUPTED_AT_READ_BACK: &str = "进程在这一次做完之前没了（重启后从库里读回）";
const DROPPED_UNSETTLED: &str = "没走到收尾就中断了";

// ---------------------------------------------------------------------------
// 门
// ---------------------------------------------------------------------------

static REBUILDING: AtomicBool = AtomicBool::new(false);

/// 占到门的凭据。拿着它的那一趟走完（`Drop`）门才重开；panic 展开走同一条路。
pub(crate) struct PbsTicket {
    gate: &'static AtomicBool,
}

impl Drop for PbsTicket {
    fn drop(&mut self) {
        self.gate.store(false, Ordering::Release);
    }
}

/// 占门。`None` = 已经有一趟在做：接口回 409 `updating`，启动那一趟跳过。
pub(crate) fn try_begin() -> Option<PbsTicket> {
    try_begin_in(&REBUILDING)
}

fn try_begin_in(gate: &'static AtomicBool) -> Option<PbsTicket> {
    gate.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()
        .map(|_| PbsTicket { gate })
}

/// 此刻有没有一趟在做。读接口据此回「重建中」的空树，免得读到半棵。
pub(crate) fn is_running() -> bool {
    REBUILDING.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

static DB_OPTION: OnceLock<DbOption> = OnceLock::new();

/// 启动时存下 `run_app` 实际用的那份配置（套过资产根、含环境变量覆盖）。接口触发一律用它：
/// `aios_core::get_db_option()` 只读配置文件，和这份可能不一致。
pub(crate) fn install_db_option(option: &DbOption) {
    let _ = DB_OPTION.set(option.clone());
}

/// 没存过（进程不是经 `run_app` 起来的）是 `None`，接口回 503 `not_ready`。
pub(crate) fn installed_db_option() -> Option<&'static DbOption> {
    DB_OPTION.get()
}

// ---------------------------------------------------------------------------
// 回执
// ---------------------------------------------------------------------------

/// 做到哪一段；失败时停在失败的那一段。写出来的名字就是 `/health.pbs.reinit.stage` 的值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PbsStage {
    Clear,
    MajorCode,
    FixedNode,
    RoomNode,
    RoomMajorNode,
    ElementNode,
    Done,
}

impl PbsStage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::MajorCode => "major-code",
            Self::FixedNode => "fixed-node",
            Self::RoomNode => "room-node",
            Self::RoomMajorNode => "room-major-node",
            Self::ElementNode => "element-node",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PbsStatus {
    Running,
    Done,
    Failed,
}

/// 三张表的行数。`None` = 没数到，不是 0。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TableCounts {
    pub pbs: Option<u64>,
    pub edges: Option<u64>,
    pub major: Option<u64>,
}

impl TableCounts {
    const ZERO: Self = Self {
        pbs: Some(0),
        edges: Some(0),
        major: Some(0),
    };

    /// `after` 比 `self` 多出来的行数；两边有一边没数到，那一格就是没数到。
    fn added_by(self, after: Self) -> Self {
        let diff = |before: Option<u64>, after: Option<u64>| {
            before.zip(after).map(|(before, after)| after.saturating_sub(before))
        };
        Self {
            pbs: diff(self.pbs, after.pbs),
            edges: diff(self.edges, after.edges),
            major: diff(self.major, after.major),
        }
    }
}

/// 一段做完记一笔：这一段让三张表各多了多少行、用了多久。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StageCount {
    pub stage: PbsStage,
    pub added: TableCounts,
    pub duration_ms: u64,
}

/// 回执本体：`/health` 给的、库里存的都是这一份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PbsReceipt {
    pub status: PbsStatus,
    pub trigger: String,
    pub stage: PbsStage,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// 清理那一笔删掉的行数（清理之前各有多少）。清理没提交是 `None`。
    pub cleared: Option<TableCounts>,
    /// 最近一次数到的行数：清理提交后归零，之后每段数一次。
    pub counts: Option<TableCounts>,
    #[serde(default)]
    pub stage_counts: Vec<StageCount>,
    /// 不判失败但要让人看见的事，比如某段一行没写（生成函数写库出错只打印、不返回错误）。
    #[serde(default)]
    pub warnings: Vec<String>,
    pub failed_stage: Option<PbsStage>,
    pub error: Option<String>,
}

fn now() -> String {
    chrono::Local::now().to_rfc3339()
}

fn receipt_slot() -> &'static RwLock<Option<PbsReceipt>> {
    static RECEIPT: OnceLock<RwLock<Option<PbsReceipt>>> = OnceLock::new();
    RECEIPT.get_or_init(|| RwLock::new(None))
}

/// 最近一次回执（进程内那份）。
pub(crate) fn latest() -> Option<PbsReceipt> {
    receipt_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `/api/v1/health → pbs`。只读进程内那份，不查库：`/health` 有时间预算。
pub(crate) fn health() -> serde_json::Value {
    health_of(latest().as_ref(), is_running())
}

fn health_of(receipt: Option<&PbsReceipt>, running: bool) -> serde_json::Value {
    let status = match receipt.map(|receipt| receipt.status) {
        _ if running => "running",
        None => "idle",
        Some(PbsStatus::Running) => "running",
        Some(PbsStatus::Done) => "done",
        Some(PbsStatus::Failed) => "failed",
    };
    let reinit = receipt.map_or(serde_json::Value::Null, |receipt| {
        serde_json::to_value(receipt).unwrap_or_else(
            |error| serde_json::json!({ "status": "failed", "error": format!("回执渲染失败: {error}") }),
        )
    });
    serde_json::json!({ "status": status, "reinit": reinit })
}

/// 正在做的这一趟。每记一笔，进程内那份就跟着换，`/health` 随时看得到做到哪了；
/// [`PbsRun::finish_on`] 定结局并落库。
pub(crate) struct PbsRun<'a> {
    slot: &'a RwLock<Option<PbsReceipt>>,
    receipt: PbsReceipt,
    settled: bool,
}

/// 没走到收尾就被放下（panic 展开、后台任务被取消）：进程内那份不许永远停在「进行中」。
/// 这里落不了库；库里留的是最近一次进段时写下的那份，重启读回时改记失败。
impl Drop for PbsRun<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        self.receipt.status = PbsStatus::Failed;
        self.receipt.failed_stage.get_or_insert(self.receipt.stage);
        self.receipt.error = Some(match self.receipt.error.take() {
            Some(error) => format!("{error}；{DROPPED_UNSETTLED}"),
            None => DROPPED_UNSETTLED.to_owned(),
        });
        self.receipt.finished_at = Some(now());
        self.publish();
    }
}

impl PbsRun<'static> {
    /// 开张：状态「进行中」、停在 `clear`，进程内那份立刻换成这一份。
    pub(crate) fn open(trigger: &str) -> Self {
        Self::open_in(receipt_slot(), trigger)
    }
}

impl<'a> PbsRun<'a> {
    fn open_in(slot: &'a RwLock<Option<PbsReceipt>>, trigger: &str) -> Self {
        let run = Self {
            slot,
            receipt: PbsReceipt {
                status: PbsStatus::Running,
                trigger: trigger.to_owned(),
                stage: PbsStage::Clear,
                started_at: now(),
                finished_at: None,
                cleared: None,
                counts: None,
                stage_counts: Vec::new(),
                warnings: Vec::new(),
                failed_stage: None,
                error: None,
            },
            settled: false,
        };
        run.publish();
        run
    }

    pub(crate) fn receipt(&self) -> &PbsReceipt {
        &self.receipt
    }

    pub(crate) fn enter(&mut self, stage: PbsStage) {
        self.receipt.stage = stage;
        self.publish();
    }

    /// 清理提交了：记下删掉多少，当前行数归零。
    pub(crate) fn note_cleared(&mut self, cleared: TableCounts) {
        self.receipt.cleared = Some(cleared);
        self.receipt.counts = Some(TableCounts::ZERO);
        self.publish();
    }

    /// 一段做完：按段后数到的行数记这一段新增多少，并把它作为当前行数。返回这一段的新增。
    pub(crate) fn note_stage(
        &mut self,
        stage: PbsStage,
        after: TableCounts,
        duration_ms: u64,
    ) -> TableCounts {
        let added = self.receipt.counts.unwrap_or_default().added_by(after);
        self.receipt.stage_counts.push(StageCount {
            stage,
            added,
            duration_ms,
        });
        self.receipt.counts = Some(after);
        self.publish();
        added
    }

    pub(crate) fn note_warning(&mut self, warning: impl Into<String>) {
        self.receipt.warnings.push(warning.into());
        self.publish();
    }

    /// 记一处失败。第一处失败的段就是 `failed_stage`；之后不再往下做，由调用方直接收尾。
    pub(crate) fn note_failed(&mut self, stage: PbsStage, error: impl Into<String>) {
        self.receipt.failed_stage.get_or_insert(stage);
        self.receipt.error = Some(error.into());
        self.publish();
    }

    /// 把此刻这份写进库里（进段时调），进程中途没了，重启读回的也说得出停在哪一段。写不进去只打声。
    pub(crate) async fn checkpoint_on(&self, db: &Surreal<Any>) {
        if let Err(error) = write_receipt_on(db, &self.receipt).await {
            eprintln!(
                "[PBS 重建] 回执写不进库（{} 段；/health 照给）: {error:#}",
                self.receipt.stage.as_str()
            );
        }
    }

    /// 收尾：有失败就是 `failed`（停在失败的那一段），否则 `done`；落库、换进程内那份。
    pub(crate) async fn finish_on(mut self, db: &Surreal<Any>) -> PbsReceipt {
        if self.receipt.failed_stage.is_some() {
            self.receipt.status = PbsStatus::Failed;
        } else {
            self.receipt.status = PbsStatus::Done;
            self.receipt.stage = PbsStage::Done;
        }
        self.receipt.finished_at = Some(now());
        self.settled = true;
        self.checkpoint_on(db).await;
        self.publish();
        self.receipt.clone()
    }

    fn publish(&self) {
        *self.slot.write().unwrap_or_else(PoisonError::into_inner) = Some(self.receipt.clone());
    }
}

pub(crate) async fn write_receipt_on(db: &Surreal<Any>, receipt: &PbsReceipt) -> anyhow::Result<()> {
    let text = serde_json::to_string(receipt)?;
    db.query("UPSERT pbs_build:main SET receipt = $receipt;")
        .bind(("receipt", text))
        .await?
        .check()?;
    Ok(())
}

/// 读回库里那份回执。没有那一行、那一格不是文本、解析不了，都按「没有」算；只有库读失败才是 `Err`。
pub(crate) async fn read_receipt_on(db: &Surreal<Any>) -> anyhow::Result<Option<PbsReceipt>> {
    let mut response = db
        .query(
            "SELECT VALUE (IF type::is_string(receipt) THEN receipt ELSE NONE END) FROM pbs_build:main;",
        )
        .await?
        .check()?;
    let rows: Vec<Option<String>> = response.take(0)?;
    let Some(text) = rows.into_iter().flatten().next() else {
        return Ok(None);
    };
    match serde_json::from_str(&text) {
        Ok(receipt) => Ok(Some(receipt)),
        Err(error) => {
            eprintln!("[PBS 重建] 库里的回执解析不了，按没有算: {error}");
            Ok(None)
        }
    }
}

/// 启动时把库里最近一次的回执读回进程，让 `/health.pbs.reinit` 在重启后仍查得到。只读回；
/// 进程内已有一份（本进程跑过）就不覆盖。
pub(crate) async fn restore_at_startup() {
    match read_receipt_on(&aios_core::SUL_DB).await {
        Ok(Some(receipt)) => {
            let receipt = as_read_back(receipt);
            println!(
                "[PBS 重建] 读回上一次的回执：{} 开始，结局 {:?}",
                receipt.started_at, receipt.status
            );
            receipt_slot()
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(receipt);
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("[PBS 重建] 读不出上一次的回执（/health 的 pbs.reinit 暂为空）: {error:#}")
        }
    }
}

/// 库里写着「进行中」的那一次，做它的进程已经不在了：改记失败，停在哪一段照留。别的结局原样。
/// 这样 `/health` 给出的 `running` 只可能来自本进程里活着的那一趟。
fn as_read_back(mut receipt: PbsReceipt) -> PbsReceipt {
    if receipt.status == PbsStatus::Running {
        receipt.status = PbsStatus::Failed;
        receipt.failed_stage.get_or_insert(receipt.stage);
        let said = format!("{}（停在 {} 段）", INTERRUPTED_AT_READ_BACK, receipt.stage.as_str());
        receipt.error = Some(match receipt.error.take() {
            Some(error) => format!("{error}；{said}"),
            None => said,
        });
    }
    receipt
}

// ---------------------------------------------------------------------------
// 库
// ---------------------------------------------------------------------------

/// 三张表此刻各有多少行。表还没建算 0。
pub(crate) async fn count_tables_on(db: &Surreal<Any>) -> anyhow::Result<TableCounts> {
    let mut response = db
        .query(
            "RETURN { \
               pbs: (SELECT count() FROM pbs GROUP ALL)[0].count ?? 0, \
               edges: (SELECT count() FROM pbs_owner GROUP ALL)[0].count ?? 0, \
               major: (SELECT count() FROM pdms_major GROUP ALL)[0].count ?? 0 \
             };",
        )
        .await?
        .check()?;
    let counts: Option<TableCounts> = response.take_serde(0)?;
    Ok(counts.unwrap_or_default())
}

/// 清理：一笔事务里先数后删三张表，同一笔把这一趟的回执写进 `pbs_build:main`。
///
/// 回执与清理同进退：提交了，进程此后没了，重启读回的回执也说得出「清过、没建完」；回滚了，三张表和
/// 库里的旧回执都原样。事务已提交但计数取不出来不算清理失败：那几格如实留空。
/// 显式 `db` 参数供隔离测试；生产传 `SUL_DB`。
///
/// `pbs` / `pbs_owner` 整表 `REMOVE`，不用 `DELETE`：这个 SurrealDB 分支上 RELATE 撞了已有的边 id 不覆盖那条边，
/// 却照样给自己写出边指针；`DELETE` 删不掉这条指针，节点重建后又挂回来，看着像同一个父节点下挂了两次。
/// 两张表都没有表定义，下一次写入自动建回。`pdms_major` 还有别的写者，照旧 `DELETE`。
pub(crate) async fn clear_pbs_tables_on(
    db: &Surreal<Any>,
    running_receipt: &PbsReceipt,
) -> Result<TableCounts, surrealdb::Error> {
    let text = serde_json::to_string(running_receipt).expect("pbs receipt serializes");
    let mut response = db
        .query(
            "BEGIN TRANSACTION; \
             LET $pbs = (SELECT count() FROM pbs GROUP ALL)[0].count ?? 0; \
             LET $edges = (SELECT count() FROM pbs_owner GROUP ALL)[0].count ?? 0; \
             LET $major = (SELECT count() FROM pdms_major GROUP ALL)[0].count ?? 0; \
             REMOVE TABLE IF EXISTS pbs; REMOVE TABLE IF EXISTS pbs_owner; DELETE pdms_major; \
             UPSERT pbs_build:main SET receipt = $receipt; \
             RETURN { pbs: $pbs, edges: $edges, major: $major }; \
             COMMIT TRANSACTION;",
        )
        .bind(("receipt", text))
        .await
        .and_then(|response| response.check())?;
    let counted = response.num_statements().saturating_sub(1);
    let counts = response
        .take_serde::<Option<TableCounts>>(counted)
        .unwrap_or_else(|error| {
            eprintln!("[PBS 重建] 清理已提交，但清理前的行数取不出来（回执里这几格留空）: {error}");
            None
        })
        .unwrap_or_default();
    Ok(counts)
}

// ---------------------------------------------------------------------------
// 六段编排
// ---------------------------------------------------------------------------

/// 重建的后台本体：清理 → 专业码 → 固定骨架 → 房间 → 房间专业 → 构件，每段直接调 vendor 现成的函数；
/// 房间段的房间清单由这里给（在册房间，[`room_list_on`]）。
///
/// - 清理没提交：三张表原样，回执点名，结束。
/// - 清理提交之后整轮不回滚（与房间重建同构）：哪一段没成，库里就停在那一段的样子，回执点名，修好原因再触发。
/// - 票据最后放：回执落定之后下一次触发才过得了闸。
///
/// `db_option` 用启动存下的那份（[`install_db_option`]）；`AiosDBMgr` 只是选项壳，就地造，不重新连库。
pub(crate) async fn run(ticket: PbsTicket, mut run: PbsRun<'static>, db_option: DbOption) -> PbsReceipt {
    let db: &Surreal<Any> = &aios_core::SUL_DB;
    let _stopped = run_stages(db, &mut run, db_option).await;
    let receipt = run.finish_on(db).await;
    drop(ticket);
    receipt
}

/// 启动开关 `rebuild_ssc_tree` 那一趟：与接口同一道门、同一份回执，同步走完。没成只记回执、打一行声，
/// 不让启动失败：PBS 只影响 PBS 树，不影响模型生成。
pub(crate) async fn run_at_startup(db_option: &DbOption) {
    let Some(ticket) = try_begin() else {
        eprintln!("[PBS 重建] 已有一趟在做，启动这一趟跳过");
        return;
    };
    let receipt = run(ticket, PbsRun::open(TRIGGER_STARTUP), db_option.clone()).await;
    match receipt.status {
        PbsStatus::Done => println!(
            "[PBS 重建] 启动重建完成：{:?}；warning {} 条",
            receipt.counts,
            receipt.warnings.len()
        ),
        _ => eprintln!(
            "[PBS 重建] 启动重建没成（停在 {} 段，启动继续）: {}",
            receipt.failed_stage.map_or("?", PbsStage::as_str),
            receipt.error.as_deref().unwrap_or("")
        ),
    }
}

/// `Err(())` = 停在某一段，原因已经记进回执。
async fn run_stages(db: &Surreal<Any>, run: &mut PbsRun<'_>, db_option: DbOption) -> Result<(), ()> {
    match clear_pbs_tables_on(db, run.receipt()).await {
        Ok(cleared) => run.note_cleared(cleared),
        Err(error) => {
            run.note_failed(PbsStage::Clear, format!("清理事务没提交，三张表原样: {error}"));
            return Err(());
        }
    }
    let aios_mgr = AiosDBMgr { db_option };
    let mut handles = Vec::new();
    run_stage(db, run, PbsStage::MajorCode, set_pdms_major_code(&aios_mgr)).await?;
    run_stage(db, run, PbsStage::FixedNode, set_pbs_fixed_node(&mut handles)).await?;
    let (rooms, room_notes) = run_stage(db, run, PbsStage::RoomNode, async {
        let list = room_list_on(db).await?;
        let built = set_pbs_room_node_from(list.rooms, &mut handles).await?;
        Ok((built, list.notes))
    })
    .await?;
    for note in room_notes {
        run.note_warning(note);
    }
    run_stage(
        db,
        run,
        PbsStage::RoomMajorNode,
        set_pbs_room_major_node(&rooms, &mut handles),
    )
    .await?;
    run_stage(db, run, PbsStage::ElementNode, async {
        // 构件段按 `fn::room_code(构件)[0]` 拼「房间码 + 专业」找父节点，得和房间段同一口径（hd 版）；
        // 后起的 rs-server 会按目录序重灌磁盘脚本、把它换成 hh 版，开跑前用后端内置的再盖回来。
        replay_hd_room_code_on(db).await?;
        let built = set_pbs_node(&mut handles).await;
        futures::future::join_all(handles.drain(..)).await;
        built
    })
    .await?;
    Ok(())
}

/// 一段：进段（回执落库一次）→ 调用 → 数三张表、记这一段新增 → 判。
///
/// vendor 里有 `unwrap`：调用包一层 `catch_unwind`，panic 记成这一段失败，回执不会停在「进行中」。
/// 失败了也数一次：停在半路的库里有多少，回执如实说。
async fn run_stage<T>(
    db: &Surreal<Any>,
    run: &mut PbsRun<'_>,
    stage: PbsStage,
    work: impl Future<Output = anyhow::Result<T>>,
) -> Result<T, ()> {
    run.enter(stage);
    run.checkpoint_on(db).await;
    let started = Instant::now();
    let outcome = AssertUnwindSafe(work).catch_unwind().await;
    let duration_ms = started.elapsed().as_millis() as u64;
    let after = match count_tables_on(db).await {
        Ok(counts) => counts,
        Err(error) => {
            run.note_warning(format!("{} 段之后数不出行数: {error:#}", stage.as_str()));
            TableCounts::default()
        }
    };
    let added = run.note_stage(stage, after, duration_ms);
    let value = match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            run.note_failed(stage, format!("{error:#}"));
            return Err(());
        }
        Err(panic) => {
            run.note_failed(stage, format!("panic: {}", panic_text(panic.as_ref())));
            return Err(());
        }
    };
    match verdict_of(stage, added) {
        Verdict::Wrote => Ok(value),
        Verdict::Warn(warning) => {
            run.note_warning(warning);
            Ok(value)
        }
        Verdict::Fail(error) => {
            run.note_failed(stage, error);
            Err(())
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Wrote,
    Warn(String),
    Fail(String),
}

/// 段后判零写入：vendor 的生成函数写库出错只打印、照样返回 `Ok`，「这一段成了」只能看行数。
/// 骨架段节点或边一行没写判失败（整棵树挂在骨架上）；其余段一行没写只记 warning——个别项目里房间、
/// 构件真可能没有，vendor 的输入查询也可能与现库对不上、查空不报错。数不出来的不判。
fn verdict_of(stage: PbsStage, added: TableCounts) -> Verdict {
    let watched: Vec<(&str, Option<u64>)> = match stage {
        PbsStage::Clear | PbsStage::Done => Vec::new(),
        PbsStage::MajorCode => vec![("pdms_major", added.major)],
        _ => vec![("pbs", added.pbs), ("pbs_owner", added.edges)],
    };
    let empty: Vec<&str> = watched
        .iter()
        .filter(|(_, rows)| *rows == Some(0))
        .map(|(table, _)| *table)
        .collect();
    if empty.is_empty() {
        return Verdict::Wrote;
    }
    let said = format!(
        "{} 段 {} 一行没写：要么这一段的输入查空（项目里没有，或 vendor 的查询与现库对不上），要么写库出错被吞（vendor 只打印、不返回错误），看后端日志",
        stage.as_str(),
        empty.join(" / ")
    );
    if stage == PbsStage::FixedNode {
        Verdict::Fail(said)
    } else {
        Verdict::Warn(said)
    }
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "（不是文本的 panic）".to_owned())
}

// ---------------------------------------------------------------------------
// 房间清单
// ---------------------------------------------------------------------------

/// 房间段的输入：「厂房 → 房间」，连同要进回执的说明（清单从哪来、少了哪些）。
struct RoomList {
    rooms: HashMap<String, BTreeSet<RoomInfo>>,
    notes: Vec<String>,
}

/// 房间清单取常驻房间模型里的在册房间——与房间页签（`/api/v1/spatial/rooms`）同一份。vendor 自己的口径
/// （ARCH 站点下第三层、带名字的 FRMW）漏掉不在那一层的房间，那些房间里的构件就挂在不存在的父节点下。
/// 模型不可用（房间体制没启用、还在初始化、失败）时退回 vendor 口径，回执写明原因。
async fn room_list_on(db: &Surreal<Any>) -> anyhow::Result<RoomList> {
    let availability = crate::fast_model::spatial_rooms::rooms_availability();
    let Some(model) = availability.model else {
        let reason = availability.reason.map(|reason| format!("：{reason}")).unwrap_or_default();
        return Ok(RoomList {
            rooms: query_all_room_name_on(db).await?,
            notes: vec![format!(
                "在册房间不可用（{}{reason}），房间清单退回 vendor 口径（ARCH 站点下第三层的 FRMW）",
                availability.status
            )],
        });
    };
    let registered: Vec<(RefnoEnum, String)> = model
        .map
        .rooms
        .iter()
        .map(|room| (room.room, room.room_num.clone()))
        .collect();
    registered_room_list_on(db, &registered).await
}

#[derive(Debug, Deserialize)]
struct RoomFrmwRow {
    id: RefnoEnum,
    name: Option<String>,
    #[serde(default)]
    uda: Option<serde_json::Value>,
}

/// 在册房间（房间 FRMW + 房号）→「厂房 → 房间」。FRMW 的名字与 `/BPENCODEID` 从库里读，房间码用 vendor 的
/// `room_code_of`——构件段按 `fn::room_code` 找父节点，两边必须是同一个码；厂房是名字去掉首字符后按 `-` 切的首段。
/// 库里读不到名字的房间不进清单（库里也不会有构件的房间码指向它），回执点名。
async fn registered_room_list_on(
    db: &Surreal<Any>,
    registered: &[(RefnoEnum, String)],
) -> anyhow::Result<RoomList> {
    let mut rooms: HashMap<String, BTreeSet<RoomInfo>> = HashMap::new();
    if registered.is_empty() {
        return Ok(RoomList {
            rooms,
            notes: Vec::new(),
        });
    }
    let keys = registered
        .iter()
        .map(|(refno, _)| refno.to_pe_key())
        .collect::<Vec<_>>()
        .join(",");
    let mut response = db
        .query(format!(
            "SELECT id, name, fn::get_uda_value(id, '/BPENCODEID') AS uda FROM [{keys}];"
        ))
        .await?
        .check()?;
    let rows: Vec<RoomFrmwRow> = response.take_serde(0)?;
    let frmws: HashMap<RefU64, RoomFrmwRow> = rows.into_iter().map(|row| (row.id.refno(), row)).collect();
    let mut unnamed = Vec::new();
    for (refno, room_num) in registered {
        let frmw = frmws.get(&refno.refno());
        let factory = frmw
            .and_then(|row| row.name.as_deref())
            .and_then(|name| name.split('-').next())
            .and_then(|first| first.get(1..))
            .filter(|factory| !factory.is_empty());
        let (Some(frmw), Some(factory)) = (frmw, factory) else {
            unnamed.push(refno.to_string());
            continue;
        };
        let uda = frmw.uda.as_ref().and_then(|value| value.as_str());
        rooms.entry(factory.to_owned()).or_default().insert(RoomInfo {
            name: room_num.clone(),
            refno: *refno,
            code: room_code_of(factory, room_num, uda),
        });
    }
    let notes = if unnamed.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "在册房间 {} 间在库里读不到 FRMW 名字，没进房间清单：{}{}",
            unnamed.len(),
            unnamed.iter().take(5).cloned().collect::<Vec<_>>().join("、"),
            if unnamed.len() > 5 { " 等" } else { "" }
        )]
    };
    Ok(RoomList { rooms, notes })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaked_gate() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    async fn mem_db(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("new isolated memory database");
        db.use_ns("pbs_rebuild").use_db(name).await.expect("fixture namespace and database");
        db
    }

    fn running_receipt() -> PbsReceipt {
        let slot = RwLock::new(None);
        let run = PbsRun::open_in(&slot, TRIGGER_API);
        let receipt = run.receipt().clone();
        std::mem::forget(run);
        receipt
    }

    #[test]
    fn the_gate_admits_one_run_at_a_time_and_reopens_when_the_ticket_drops() {
        let gate = leaked_gate();
        let ticket = try_begin_in(gate).expect("门空着，占得到");
        assert!(try_begin_in(gate).is_none(), "第一趟还在，第二趟占不到");
        drop(ticket);
        assert!(try_begin_in(gate).is_some(), "票据放下后门重开");
    }

    #[test]
    fn the_gate_reopens_when_the_run_panics() {
        let gate = leaked_gate();
        let unwound = std::panic::catch_unwind(|| {
            let _ticket = try_begin_in(gate).expect("门空着");
            panic!("生成函数里的 unwrap");
        });
        assert!(unwound.is_err());
        assert!(try_begin_in(gate).is_some(), "panic 展开也放门");
    }

    #[test]
    fn health_says_idle_running_done_or_failed() {
        let idle = health_of(None, false);
        assert_eq!(idle["status"], "idle");
        assert!(idle["reinit"].is_null(), "从没跑过是 null");

        let mut receipt = running_receipt();
        assert_eq!(health_of(Some(&receipt), true)["status"], "running");
        assert_eq!(health_of(None, true)["status"], "running", "门在跑就是 running");

        receipt.status = PbsStatus::Done;
        receipt.stage = PbsStage::Done;
        let done = health_of(Some(&receipt), false);
        assert_eq!(done["status"], "done");
        assert_eq!(done["reinit"]["trigger"], "api");
        assert_eq!(done["reinit"]["stage"], "done");

        receipt.status = PbsStatus::Failed;
        receipt.stage = PbsStage::RoomMajorNode;
        receipt.failed_stage = Some(PbsStage::RoomMajorNode);
        let failed = health_of(Some(&receipt), false);
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["reinit"]["failed_stage"], "room-major-node");
    }

    #[test]
    fn a_stage_records_what_it_added_and_unknown_counts_stay_unknown() {
        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        run.note_cleared(TableCounts { pbs: Some(9), edges: Some(8), major: Some(7) });
        let after = TableCounts { pbs: Some(14), edges: Some(13), major: Some(0) };
        let added = run.note_stage(PbsStage::FixedNode, after, 5);
        assert_eq!(added, after, "清理后从零起算");
        let partial = TableCounts { pbs: Some(20), edges: None, major: Some(0) };
        let added = run.note_stage(PbsStage::RoomNode, partial, 5);
        assert_eq!(added, TableCounts { pbs: Some(6), edges: None, major: Some(0) });
        let shown = slot.read().unwrap().clone().expect("进程内那份跟着换");
        assert_eq!(shown.stage_counts.len(), 2);
        assert_eq!(shown.cleared, Some(TableCounts { pbs: Some(9), edges: Some(8), major: Some(7) }));
        run.settled = true;
    }

    #[test]
    fn a_run_dropped_before_finishing_reads_failed_not_running() {
        let slot = RwLock::new(None);
        {
            let mut run = PbsRun::open_in(&slot, TRIGGER_STARTUP);
            run.enter(PbsStage::ElementNode);
        }
        let shown = slot.read().unwrap().clone().expect("还在");
        assert_eq!(shown.status, PbsStatus::Failed);
        assert_eq!(shown.failed_stage, Some(PbsStage::ElementNode));
        assert!(shown.error.as_deref().is_some_and(|error| error.contains(DROPPED_UNSETTLED)));
        assert!(shown.finished_at.is_some());
    }

    #[test]
    fn a_running_receipt_read_back_after_restart_is_failed_at_its_stage() {
        let mut receipt = running_receipt();
        receipt.stage = PbsStage::RoomNode;
        let read_back = as_read_back(receipt);
        assert_eq!(read_back.status, PbsStatus::Failed);
        assert_eq!(read_back.failed_stage, Some(PbsStage::RoomNode));
        let error = read_back.error.expect("点名原因");
        assert!(error.contains(INTERRUPTED_AT_READ_BACK) && error.contains("room-node"), "{error}");
    }

    #[tokio::test]
    async fn the_receipt_round_trips_through_the_database_as_text() {
        let db = mem_db("round_trip").await;
        assert_eq!(read_receipt_on(&db).await.unwrap(), None, "没有那一行就是没有");
        let mut receipt = running_receipt();
        receipt.error = Some("路径 D:\\x\\专业分类.xlsx 里的 'quote' \"dq\"".to_owned());
        receipt.warnings.push("room-node 一行没写".to_owned());
        write_receipt_on(&db, &receipt).await.unwrap();
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(receipt));
    }

    #[tokio::test]
    async fn finishing_a_run_persists_the_settled_receipt() {
        let db = mem_db("finish").await;
        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        run.note_failed(PbsStage::MajorCode, "缺 resource/专业分类.xlsx");
        let settled = run.finish_on(&db).await;
        assert_eq!(settled.status, PbsStatus::Failed);
        assert_eq!(settled.failed_stage, Some(PbsStage::MajorCode));
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(settled.clone()));
        assert_eq!(slot.read().unwrap().clone(), Some(settled));
    }

    #[tokio::test]
    async fn clearing_counts_then_deletes_all_three_tables_and_writes_the_receipt_in_one_go() {
        let db = mem_db("clear").await;
        db.query(
            "CREATE pbs:0 SET name = '/*'; CREATE pbs:1 SET name = '一号机组'; \
             RELATE pbs:1->pbs_owner:[pbs:0, 0]->pbs:0; \
             CREATE pdms_major:1 SET noun = 'SITE'; CREATE pdms_major:2 SET noun = 'ZONE';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(
            count_tables_on(&db).await.unwrap(),
            TableCounts { pbs: Some(2), edges: Some(1), major: Some(2) }
        );
        let receipt = running_receipt();
        let cleared = clear_pbs_tables_on(&db, &receipt).await.unwrap();
        assert_eq!(cleared, TableCounts { pbs: Some(2), edges: Some(1), major: Some(2) });
        assert_eq!(count_tables_on(&db).await.unwrap(), TableCounts::ZERO);
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(receipt));
    }

    #[tokio::test]
    async fn clearing_empty_or_missing_tables_counts_zero() {
        let db = mem_db("clear_empty").await;
        let cleared = clear_pbs_tables_on(&db, &running_receipt()).await.unwrap();
        assert_eq!(cleared, TableCounts::ZERO);
    }

    #[tokio::test]
    async fn a_clear_that_cannot_commit_leaves_the_tables_and_the_old_receipt() {
        let db = mem_db("clear_rollback").await;
        let old = running_receipt();
        write_receipt_on(&db, &old).await.unwrap();
        db.query(
            "CREATE pbs:0 SET name = '/*'; CREATE pdms_major:1 SET noun = 'SITE'; \
             DEFINE FIELD receipt ON pbs_build ASSERT $value = NONE OR $value CONTAINS 'old';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let mut fresh = running_receipt();
        fresh.trigger = "fresh".to_owned();
        assert!(
            clear_pbs_tables_on(&db, &fresh).await.is_err(),
            "回执写不进去，整笔不提交"
        );
        assert_eq!(
            count_tables_on(&db).await.unwrap(),
            TableCounts { pbs: Some(1), edges: Some(0), major: Some(1) },
            "没提交就什么都没删"
        );
        assert_eq!(read_receipt_on(&db).await.unwrap(), Some(old));
    }

    #[test]
    fn only_an_empty_skeleton_fails_other_empty_stages_warn() {
        let zero = TableCounts::ZERO;
        let some = TableCounts { pbs: Some(13), edges: Some(13), major: Some(0) };
        assert!(matches!(verdict_of(PbsStage::FixedNode, zero), Verdict::Fail(_)));
        assert!(
            matches!(verdict_of(PbsStage::FixedNode, TableCounts { edges: Some(0), ..some }), Verdict::Fail(_)),
            "骨架只有节点没有边也是坏的"
        );
        assert_eq!(verdict_of(PbsStage::FixedNode, some), Verdict::Wrote);
        assert!(matches!(verdict_of(PbsStage::RoomNode, zero), Verdict::Warn(_)));
        assert!(matches!(verdict_of(PbsStage::ElementNode, zero), Verdict::Warn(_)));
        assert!(matches!(verdict_of(PbsStage::MajorCode, zero), Verdict::Warn(_)));
        assert_eq!(verdict_of(PbsStage::MajorCode, some), Verdict::Warn(
            "major-code 段 pdms_major 一行没写：要么这一段的输入查空（项目里没有，或 vendor 的查询与现库对不上），要么写库出错被吞（vendor 只打印、不返回错误），看后端日志".to_owned()
        ));
        assert_eq!(
            verdict_of(PbsStage::FixedNode, TableCounts::default()),
            Verdict::Wrote,
            "数不出来的不判"
        );
    }

    #[tokio::test]
    async fn a_stage_that_writes_rows_is_recorded_with_what_it_added() {
        let db = mem_db("stage_wrote").await;
        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        run.note_cleared(TableCounts::ZERO);
        let work = async {
            db.query("CREATE pbs:0; CREATE pbs:1; RELATE pbs:1->pbs_owner:[pbs:0, 0]->pbs:0;")
                .await?
                .check()?;
            anyhow::Ok(7)
        };
        let value = run_stage(&db, &mut run, PbsStage::FixedNode, work).await;
        assert_eq!(value, Ok(7));
        let receipt = run.receipt().clone();
        assert_eq!(receipt.stage, PbsStage::FixedNode);
        assert_eq!(receipt.failed_stage, None);
        assert_eq!(receipt.stage_counts.len(), 1);
        assert_eq!(
            receipt.stage_counts[0].added,
            TableCounts { pbs: Some(2), edges: Some(1), major: Some(0) }
        );
        assert_eq!(read_receipt_on(&db).await.unwrap().map(|r| r.stage), Some(PbsStage::FixedNode), "进段时落库");
        run.settled = true;
    }

    #[tokio::test]
    async fn an_empty_skeleton_stops_the_run_and_an_empty_room_stage_only_warns() {
        let db = mem_db("stage_empty").await;
        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        run.note_cleared(TableCounts::ZERO);
        assert_eq!(run_stage(&db, &mut run, PbsStage::RoomNode, async { anyhow::Ok(()) }).await, Ok(()));
        assert_eq!(run.receipt().warnings.len(), 1);
        assert_eq!(run_stage(&db, &mut run, PbsStage::FixedNode, async { anyhow::Ok(()) }).await, Err(()));
        assert_eq!(run.receipt().failed_stage, Some(PbsStage::FixedNode));
        run.settled = true;
    }

    #[tokio::test]
    async fn a_stage_that_errors_or_panics_is_failed_at_that_stage() {
        let db = mem_db("stage_failed").await;
        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        run.note_cleared(TableCounts::ZERO);
        let missing = async { Err::<(), _>(anyhow::anyhow!("缺 resource/ssc_level.xlsx")) };
        assert_eq!(run_stage(&db, &mut run, PbsStage::MajorCode, missing).await, Err(()));
        assert_eq!(run.receipt().failed_stage, Some(PbsStage::MajorCode));
        assert_eq!(run.receipt().error.as_deref(), Some("缺 resource/ssc_level.xlsx"));

        let slot = RwLock::new(None);
        let mut run = PbsRun::open_in(&slot, TRIGGER_API);
        let panics = async {
            if true {
                panic!("called `Option::unwrap()` on a `None` value");
            }
            anyhow::Ok(())
        };
        assert_eq!(run_stage(&db, &mut run, PbsStage::ElementNode, panics).await, Err(()));
        let receipt = run.receipt().clone();
        assert_eq!(receipt.failed_stage, Some(PbsStage::ElementNode));
        assert!(receipt.error.as_deref().is_some_and(|error| error.starts_with("panic: called")));
        run.settled = true;
    }

    #[test]
    fn startup_goes_through_this_module_not_the_generators() {
        let lib = include_str!("../lib.rs");
        assert!(!lib.contains("set_pbs_"), "lib.rs 不再直接调 PBS 生成函数，只经 pbs_rebuild");
        assert!(!lib.contains("set_pdms_major_code"), "专业码那一段也归 pbs_rebuild");
        assert!(
            lib.contains("pbs_rebuild::run_at_startup("),
            "启动开关那段走 pbs_rebuild 的同一道门、同一份回执"
        );
        assert!(lib.contains("pbs_rebuild::install_db_option("), "接口触发用启动那份配置");
        assert!(lib.contains("pbs_rebuild::restore_at_startup()"), "重启后读回上一次回执");
    }

    /// 房间段的输入（vendor `query_all_room_name`）：在 SurrealDB 2.x 上要查得到 ARCH 站点下的房间，房间码要与
    /// 构件段找父节点用的 `fn::room_code` 同形。任一条不成立，房间段就一行不写、构件全挂在不存在的父节点下。
    #[tokio::test]
    async fn the_room_stage_input_finds_arch_rooms_with_room_code_shaped_codes() {
        let db = mem_db("room_stage_input").await;
        db.query(
            r#"
            DEFINE FUNCTION fn::get_uda_value($pe: record, $name: string) { RETURN NONE; };
            CREATE pe:⟨24381_1000⟩ SET noun = 'SITE', name = '/1RX-ARCHHB';
            CREATE pe:⟨24381_1001⟩ SET noun = 'ZONE', name = '/1RX-RM';
            CREATE pe:⟨24381_1002⟩ SET noun = 'STRU', name = '/1RX-RM05';
            CREATE pe:⟨24381_2001⟩ SET noun = 'FRMW', refno = FRMW:⟨24381_2001⟩;
            CREATE pe:⟨24381_2002⟩ SET noun = 'FRMW', refno = FRMW:⟨24381_2002⟩;
            CREATE FRMW:⟨24381_2001⟩ SET NAME = '/1RX-RM05-R512';
            CREATE FRMW:⟨24381_2002⟩ SET NAME = NONE;
            CREATE SITE:⟨24381_1000⟩ SET REFNO = pe:⟨24381_1000⟩, NAME = '/1RX-ARCHHB';
            RELATE pe:⟨24381_1001⟩->pe_owner->pe:⟨24381_1000⟩;
            RELATE pe:⟨24381_1002⟩->pe_owner->pe:⟨24381_1001⟩;
            RELATE pe:⟨24381_2001⟩->pe_owner->pe:⟨24381_1002⟩;
            RELATE pe:⟨24381_2002⟩->pe_owner->pe:⟨24381_1002⟩;
            "#,
        )
        .await
        .expect("seed")
        .check()
        .expect("seed statements");
        let rooms = aios_core::room::algorithm::query_all_room_name_on(&db)
            .await
            .expect("room query");
        let found = rooms
            .iter()
            .flat_map(|(factory, set)| set.iter().map(move |room| (factory.clone(), room.name.clone(), room.code.clone())))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            vec![("1RX".to_owned(), "R512".to_owned(), "1RX-R512".to_owned())],
            "没名字的 FRMW 不算房间；房间码是「厂房-房间号」"
        );
    }

    /// 房间段的清单取在册房间，不看 ARCH 站点那一层：名字取库里 FRMW 的 `name`，`/BPENCODEID` 有值（不是 `unset`）
    /// 就是房间码，否则「厂房-房号」；库里没有的在册房间不进清单、回执点名。
    #[tokio::test]
    async fn the_room_list_is_the_registered_rooms_coded_like_single_room_code() {
        let db = mem_db("registered_room_list").await;
        db.query(
            r#"
            DEFINE FUNCTION fn::get_uda_value($pe: record, $name: string) {
                RETURN IF $name == '/BPENCODEID' THEN $pe.bpencodeid ELSE NONE END;
            };
            CREATE pe:⟨24381_1001⟩ SET noun = 'FRMW', name = '/1RX-RM16-R162';
            CREATE pe:⟨24381_5112⟩ SET noun = 'FRMW', name = '/1LR-RM05-L509', bpencodeid = '1LR-L509A';
            CREATE pe:⟨24381_5113⟩ SET noun = 'FRMW', name = '/1LR-RM05-L510', bpencodeid = 'unset';
            "#,
        )
        .await
        .expect("seed")
        .check()
        .expect("seed statements");
        let registered = [
            (RefnoEnum::from("24381_1001"), "R162".to_owned()),
            (RefnoEnum::from("24381_5112"), "L509".to_owned()),
            (RefnoEnum::from("24381_5113"), "L510".to_owned()),
            (RefnoEnum::from("24384_26248"), "R972".to_owned()),
        ];
        let list = registered_room_list_on(&db, &registered)
            .await
            .expect("room list");
        let mut found = list
            .rooms
            .iter()
            .flat_map(|(factory, set)| {
                set.iter().map(move |room| {
                    (factory.clone(), room.name.clone(), room.refno.to_string(), room.code.clone())
                })
            })
            .collect::<Vec<_>>();
        found.sort();
        let row = |factory: &str, room: &str, refno: &str, code: &str| {
            (factory.to_owned(), room.to_owned(), refno.to_owned(), code.to_owned())
        };
        assert_eq!(
            found,
            vec![
                row("1LR", "L509", "24381_5112", "1LR-L509A"),
                row("1LR", "L510", "24381_5113", "1LR-L510"),
                row("1RX", "R162", "24381_1001", "1RX-R162"),
            ],
            "在册房间都进清单（不在 ARCH 站点下也进）；UDA 有值用 UDA，unset 与没有都按「厂房-房号」"
        );
        assert_eq!(list.notes.len(), 1, "{:?}", list.notes);
        assert!(
            list.notes[0].contains("24384_26248"),
            "库里没有的在册房间点名：{:?}",
            list.notes
        );
    }
}
