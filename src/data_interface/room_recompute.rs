//! 面板自身的变化 → 本库整库房间归属重算（`RoomOnly`，d-819 / ADR-073 D13）。
//! 逐根路径（ADR-073 D1）只算「本根在哪些面板里」。面板那一侧变了——PANE 的几何 / 属主、
//! FRMW / SBFR 改名（房间号、进出 `room_key_word`）、`project_hd` 下 CWALL / CFLOOR 搬迁——
//! 它名下**别的根**的成员边与 `room_num` 一个都不会被碰到：这是逐根路径的天然盲区
//! （ADR-073 §未决 U1），原来填它的结构触发账本（ADR-010 D12 / ADR-040 D4）已随房间流程退役。
//! 1. **规划期**：窗口规划器看本窗变更集（e3d-model 的 `ChangeLedger`），碰到房间定义族的
//!    `ModelWorkAction::RoomOnly` 工作项（[`room_only_work_item`]）。**不解析 `detail` 散文**
//! 2. **执行期**：任务开工前对齐（ADR-073 D12）换了房间代号——别的库的面板 / 房间变了、进了
//! 3. **电平型再武装**（2026-09-17）：库上 durable 侧的整库对齐代号（`dbnum_watermark.model_room_generation`，
//!    ADR-073 D14）与此刻常驻代号不等 = 这个库欠一次整库重算（[`library_alignment_owed`]）。前两条是
//!    账本不再含那条 PANE 变更、再探又是 `Unchanged`，边就永久陈旧到下一次不相关的 PANE 变化。这一条
//! （`model_db_adapter::recompute_dbnum_room_edges`），不重生几何、不动模型行、不动空间树。
//! （`room_resident::SwapLedger`：每一次常驻重建对着被换下的那一代算出的面板变化 `from → to → PanelDelta`，谁重建谁记
//! （不查空间），几何变了 / 换了房的拿新盒反查（`room_reverse`：全局树 + 管身范围查询）谁进来、拿库上名下的成员边查谁离开，命中的根只重算它们
//! （`RootScope::Targeted`）；成功即盖 `Aligned`（命中根算齐 = 库上每条边都与这一代一致）。树不就绪 / 折不出根 /
//! （`batch_worker::run_targeted_room_recompute`）。此前收尾新冻一台「此刻这一代」——scope 按 g2 定、边按 g3 算、盖 g3，
//! **ACK 代号不在链上的根（F3，2026-09-19）**：常驻代号是输入摘要、不单调——一块 PANE 的 `.mesh` 暂时读不出（重建 → g2，进保护集
//! 这一段是空段、不进账本）、期间 `/model/ensure` 按 g2 生成了几根（P 不在索引，进 P 的根拿不到 P 的边）、`.mesh` 恢复（重建 → g1，
//! （`Targeted { swaps: [], parked: [], stale_roots }`，[`scope_for_task`]）；库上欠着、链接得通时，代号不在链上任一代的根一并点名
//! （它那一代与链的差链说不了）。定向成功盖章那一刻把代号在链上的 ACK 一并对齐到链尾（`model_db_adapter::align_room_acks_along_chain`），
//! 此后本库「ACK ≠ 库上代号」只剩一种含义——盖章之后另一代写的，读侧 `query_service::room_edges_ready` 拿它一票否决。

use crate::data_interface::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::data_interface::room_reverse::RoomRoots;
use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope, packed_refno};
use crate::fast_model::room_resident::RoomReferenceRefresh;
use e3d_io::refno::RefNo;
use std::collections::BTreeSet;

/// 房间定义族：房间节点（FRMW / SBFR）、`project_hd` 的容器（CWALL / CFLOOR）、面板本体（PANE）。
/// 与 `room_topology::RoomHierarchy` 两种口径的并集——按 noun 判，不分口径：不在本项目层级里的
/// noun 在本项目的文件里本来就不出现。
pub(crate) const ROOM_DEFINITION_NOUNS: [&str; 5] = ["PANE", "FRMW", "SBFR", "CWALL", "CFLOOR"];

/// 判断给定 `noun` 是否属于房间定义族（内置 5 类或运行期 `RoomHierarchy` 自定义房间节点类型）。
pub(crate) fn is_room_definition_noun(noun: &str, configured_room_noun: Option<&str>) -> bool {
    let trimmed = noun.trim();
    if ROOM_DEFINITION_NOUNS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(trimmed))
    {
        return true;
    }
    configured_room_noun
        .map(str::trim)
        .filter(|custom| !custom.is_empty())
        .is_some_and(|custom| custom.eq_ignore_ascii_case(trimmed))
}

/// 变更集里碰到房间定义族的元素了没有。`Some(原因)` 点名前几个 `noun refno（改动种类）`；
/// `None` = 这一窗一个都没碰。`Unresolved`（连是什么都读不出）的条目不算——它的 noun 是 `"?"`。
pub(crate) fn room_definition_change(entries: &[e3d_model::ledger::LedgerEntry]) -> Option<String> {
    room_definition_change_excluding_cache_stamps(entries, &BTreeSet::new())
}

/// [`room_definition_change`] 的去戳变体：同一元素的改动若已由元数据门全集判为纯缓存戳
/// (`NoModelTier::CacheStamp`：`CACHID` / `SPAMAP`) 且条目类型为 `AttributesModified`，
/// 则不触发 `RoomOnly` 整库重算；`MetadataOnly`（如房间 `NAME` 改名）、`UnreadAttribute`
/// 以及所有结构性变更均照常触发。
pub(crate) fn room_definition_change_excluding_cache_stamps(
    entries: &[e3d_model::ledger::LedgerEntry],
    cache_stamp_refnos: &BTreeSet<(u32, u32)>,
) -> Option<String> {
    room_definition_change_excluding_cache_stamps_with_room_noun(entries, cache_stamp_refnos, None)
}

/// 带可选自定义房间节点类型的去戳变体，使自定义 `RoomHierarchy` 也能命中 `RoomOnly` 规划触发。
pub(crate) fn room_definition_change_excluding_cache_stamps_with_room_noun(
    entries: &[e3d_model::ledger::LedgerEntry],
    cache_stamp_refnos: &BTreeSet<(u32, u32)>,
    configured_room_noun: Option<&str>,
) -> Option<String> {
    let hits: Vec<&e3d_model::ledger::LedgerEntry> = entries
        .iter()
        .filter(|entry| entry.kind != e3d_model::ledger::ChangeKind::Unresolved)
        .filter(|entry| is_room_definition_noun(&entry.noun, configured_room_noun))
        .filter(|entry| {
            !(entry.kind == e3d_model::ledger::ChangeKind::AttributesModified
                && cache_stamp_refnos.contains(&(entry.refno.word0, entry.refno.word1)))
        })
        .collect();
    if hits.is_empty() {
        return None;
    }
    let sample = hits
        .iter()
        .take(5)
        .map(|entry| {
            format!(
                "{} {}（{}）",
                entry.noun.to_ascii_uppercase(),
                entry.refno,
                entry.kind.label()
            )
        })
        .collect::<Vec<_>>()
        .join("、");
    Some(if hits.len() > 5 {
        format!("{} 个房间定义族元素变了，例如 {sample}", hits.len())
    } else {
        format!("{} 个房间定义族元素变了：{sample}", hits.len())
    })
}

/// 补充检查 `TypeChanged` 元素在 S 端（`base`）的原类型：
/// 当房间定义族成员（例如 `PANE`）改型为非房间类型时，账本 `entry.noun` 只记录了目标新类型，
/// 仍需依据基线旧类型触发一次 `RoomOnly` 整库重算，消除旧房间边残留。
pub(crate) fn room_definition_change_from_base_nouns(entries: &[(RefNo, String)]) -> Option<String> {
    room_definition_change_from_base_nouns_with_room_noun(entries, None)
}

/// 带可选自定义房间节点类型的 S 端改型前类型判定。
pub(crate) fn room_definition_change_from_base_nouns_with_room_noun(
    entries: &[(RefNo, String)],
    configured_room_noun: Option<&str>,
) -> Option<String> {
    let hits: Vec<&(RefNo, String)> = entries
        .iter()
        .filter(|(_, noun)| is_room_definition_noun(noun, configured_room_noun))
        .collect();
    if hits.is_empty() {
        return None;
    }
    let sample = hits
        .iter()
        .take(5)
        .map(|(refno, noun)| format!("{} {}（原类型改型）", noun.to_ascii_uppercase(), refno))
        .collect::<Vec<_>>()
        .join("、");
    Some(if hits.len() > 5 {
        format!("{} 个房间定义族元素改型，例如 {sample}", hits.len())
    } else {
        format!("{} 个房间定义族元素改型：{sample}", hits.len())
    })
}

/// `PANE` 下属几何子节点（如 `PLOO` / `PAVE` / `PLOPEN` / `NBOX`）发生变化时的 `RoomOnly` 触发说明。
pub(crate) fn room_definition_change_from_panel_descendants(
    entries: &[(RefNo, String, RefNo)],
) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let sample = entries
        .iter()
        .take(5)
        .map(|(child, noun, panel)| {
            format!("{} {}（所属面板 {}）", noun.to_ascii_uppercase(), child, panel)
        })
        .collect::<Vec<_>>()
        .join("、");
    Some(if entries.len() > 5 {
        format!("{} 个面板几何子元素变了，例如 {sample}", entries.len())
    } else {
        format!("{} 个面板几何子元素变了：{sample}", entries.len())
    })
}

/// 本库这一窗的 `RoomOnly` 工作项：`target_refno = dbnum=<n>`（不是根，一窗最多一条）。
pub(crate) fn room_only_work_item(dbnum: u32, db_type: &str, end_sesno: i32) -> ModelWorkItem {
    ModelWorkItem {
        dbnum,
        db_type: db_type.to_string(),
        source_end_sesno: end_sesno,
        action: ModelWorkAction::RoomOnly,
        target_refno: format!("dbnum={dbnum}"),
        noun: String::new(),
    }
}

/// 第三条触发（电平型，2026-09-17）的纯函数形态：库上 durable 侧的整库对齐代号
/// （`dbnum_watermark.model_room_generation`，ADR-073 D14）与此刻常驻代号不等 = 这个库欠一次整库重算。
/// `resident` 为 `None`（开关关着 / 常驻还在装 / `Blocked`）= 没有可对齐的目标，不触发——那种局面下
/// 计算器也冻不出，重算无从谈起。`library` 为 `None`（旧行、从没整库对齐过、关着开关生成的）当然不等：
pub fn library_alignment_owed(
    library: Option<&str>,
    resident: Option<&str>,
) -> Option<String> {
    let resident = resident?;
    if library == Some(resident) {
        return None;
    }
    let short = |generation: &str| generation.chars().take(12).collect::<String>();
    Some(match library {
        Some(library) => format!(
            "库上整库房间对齐代号 {} ≠ 此刻常驻代号 {}（欠一次整库重算，D14）",
            short(library),
            short(resident)
        ),
        None => format!(
            "库上没有整库房间对齐代号（从没整库对齐过 / 关着开关生成的），此刻常驻代号 {}（欠一次整库重算，D14）",
            short(resident)
        ),
    })
}

/// 库上 durable 侧的整库对齐代号（`dbnum_watermark.model_room_generation`，D14）与此刻的常驻代号——一次读数，
/// 第三条触发（[`DurableAlignment::owed`]）与定向准入（[`scope_for_task`]：库上是不是**上一代**）都从它出发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DurableAlignment {
    /// 库上那一格；`None` = 旧行 / 从没整库对齐过 / 关着开关生成的。
    pub library: Option<String>,
    /// 此刻（开工前对齐之后）的常驻代号。
    pub resident: String,
    /// 库上那一格盖章**之后**本库有根按哪几代写过边（`dbnum_watermark.model_room_stray_generations`，F3 落库 2026-09-19）：
    /// 刷盘一组按另一代写边时随那一组同事务记下、盖章时清空。库上 == 常驻时 ③ 不欠，这一格替重启后丢了 ACK 的那几根说话。
    pub stray: Vec<String>,
    /// `stray` 里哪几代是**本进程这一世**写进去的（`ModelMemoryStore::stray_generations_written`，F3 落库收口 2026-09-19 晚）：
    /// 只有这些代号写过的根，ACK 还在投影里、`scope_for_task` 点名点得到；其余是重启前那一世写的——那几根点不到，
    pub stray_written_here: Vec<String>,
}

impl DurableAlignment {
    /// 第三条触发（电平型）：库上那一格与常驻代号不等就欠；相等时库上记着盖章之后按另一代写过根（F3 落库）也欠。
    pub(crate) fn owed(&self) -> Option<String> {
        library_alignment_owed(self.library.as_deref(), Some(self.resident.as_str()))
            .or_else(|| stray_generations_owed(self.library.as_deref(), &self.stray))
    }

    /// `stray` 里定向**说不了**的那几代：既不与库上同代（那几根的边与盖章一致）、又不在准入链上（它那一代到链尾之间
    /// 面板动了什么各段都反查过，没命中就是边没变）、也不是本进程这一世写的（写过的根 ACK 都在投影里，
    /// `stale_acked_roots` 点得到）。非空 = 那几代的根点不到（重启前那一世写的），只有整库能覆盖它们。字典序。
    pub(crate) fn unaccounted_stray_generations(&self, on_chain: &BTreeSet<&str>) -> Vec<String> {
        let mut unaccounted: Vec<String> = self
            .stray
            .iter()
            .filter(|generation| Some(generation.as_str()) != self.library.as_deref())
            .filter(|generation| !on_chain.contains(generation.as_str()))
            .filter(|generation| !self.stray_written_here.contains(generation))
            .cloned()
            .collect();
        unaccounted.sort();
        unaccounted.dedup();
        unaccounted
    }
}

/// F3 落库那一格的纯函数形态：库上记着「盖章之后按这几代写过根」（去掉与库上同代的——那几根的边与盖章一致），
/// 非空 = 欠一次。库上 == 常驻时 ③ 不欠、账本没段、进程内 ACK 可能已随重启丢了，只有这一格还说得出「有根的边是另一代算的」；
pub(crate) fn stray_generations_owed(library: Option<&str>, stray: &[String]) -> Option<String> {
    let short = |generation: &str| generation.chars().take(12).collect::<String>();
    let strays: Vec<String> = stray
        .iter()
        .map(String::as_str)
        .filter(|generation| Some(*generation) != library)
        .map(short)
        .collect();
    if strays.is_empty() {
        return None;
    }
    Some(format!(
        "库上记着盖章之后本库有根按另 {} 代写过边（{}），那几根的边不是库上这一代算的（欠一次，F3 落库）",
        strays.len(),
        strays.join("、")
    ))
}

/// 第三条触发的取数：库上那一格与两枚水位同一行（`DbnumState::read`），常驻代号是**本任务冻好的那台计算器**的
/// 从那台计算器上取。冻不出 / 开关关（`None`）= 没有可对齐的目标，直接 `None`；水位行读不出**不**触发（读错不是
pub(crate) async fn durable_alignment(
    dbnum: u32,
    resident: Option<&str>,
) -> Option<DurableAlignment> {
    let resident = resident?;
    let (library, stray) = match crate::data_interface::dbnum_state::read(dbnum).await {
        Ok(state) => state
            .map(|state| {
                (
                    state.model_room_generation,
                    state.model_room_stray_generations,
                )
            })
            .unwrap_or_default(),
        Err(error) => {
            log::warn!(
                "dbnum={dbnum} 读不出水位行上的整库房间对齐代号，这一轮不按「欠整库重算」处理: {error:#}"
            );
            return None;
        }
    };
    Some(DurableAlignment {
        library,
        resident: resident.to_owned(),
        stray,
        stray_written_here: ModelMemoryStore::global().stray_generations_written(dbnum),
    })
}

/// `/health` 的欠账点名（issue #57）：逐库看 durable 侧整库对齐那一格（含盖章之后按别代写过根的 stray
/// 账，与 [`DurableAlignment::owed`] 同一判据、同一句欠账文案），与常驻代号不等（含从没盖过）的库点名。
/// 欠账按常驻模型的期望集（`/rooms/rebuild` 逐库循环那张清单的同源口径）分两格：
/// - `owed_dbnums`：期望集内的欠账——下一次整库重建点名会到、还得了的债；`[]` = 收敛。
/// - `owed_outside_scope`：有水位行却不在期望集里的欠账——重建的逐库循环永远不会碰它，
///   期望集拿不出来（无常驻参照）时不硬分，全部进 `owed_dbnums`、`expected_dbnums` 给 `null`。
/// `None` = 这一面不作数：开关关着（冻不出计算器）、非落盘形态（水位行活不过重启）、常驻参照没装上、
/// 或水位列表读不出来——不作数与「零欠账」是两回事，JSON 里它是 `null`，不是空数组。
/// 欠账清扫器（[`sweep_room_alignment_debt`]）的名单源就是这里的 `owed_dbnums`：它要的是
/// [`owed_dbnums_in_scope`] 与 [`alignment_debt_health`] 共用这一个评估入口，
/// 保证清扫器真正会补的名单与 `/health.room_build.alignment_debt` 点名的名单永不分叉。
#[derive(Debug, Clone)]
struct AlignmentDebtSnapshot {
    resident: String,
    expected: Option<BTreeSet<u32>>,
    owed_in_scope: Vec<OwedLibraryDebt>,
    owed_outside_scope: Vec<OwedLibraryDebt>,
}

#[derive(Debug, Clone)]
struct OwedLibraryDebt {
    dbnum: u32,
    alignment: DurableAlignment,
    reason: String,
}

fn evaluate_alignment_debt(
    resident: &str,
    expected: Option<BTreeSet<u32>>,
    states: Vec<crate::data_interface::dbnum_state::DbnumState>,
    mut stray_written_here: impl FnMut(u32) -> Vec<String>,
) -> AlignmentDebtSnapshot {
    // 评估集 = 注册水位行 ∪ 期望集：触发侧 `durable_alignment(job.dbnum)` 对**水位行还没建**的库
    // 照样判欠（行缺 = 从没对齐过），这面不能因为它没注册就失声——否则「期望集内、库上一行都没有」
    let mut registered_dbnums = BTreeSet::new();
    let mut owed_in_scope = Vec::new();
    let mut owed_outside_scope = Vec::new();
    let mut push_owed = |state_dbnum: u32, alignment: DurableAlignment| {
        if let Some(reason) = alignment.owed() {
            let entry = OwedLibraryDebt {
                dbnum: state_dbnum,
                alignment,
                reason,
            };
            match &expected {
                Some(scope) if !scope.contains(&state_dbnum) => owed_outside_scope.push(entry),
                _ => owed_in_scope.push(entry),
            }
        }
    };
    for state in states {
        registered_dbnums.insert(state.dbnum);
        // Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边、也没有房间边，判它们「欠一次整库
        // 重算」是假欠账：`owed_dbnums` / `owed_outside_scope` 会长期挂着这些库，运维看不出真正
        // 欠账的是哪几个设计库（2026-11-17 现场 17 个 Meta 库全在 outside_scope）。判据与
        // `batch_worker::room_half_applies` / `model_coverage::meta_library_is_vacuously_current` 同一处。
        if crate::data_interface::increment_host::DataPhase::of_db_type(&state.db_type)
            == crate::data_interface::increment_host::DataPhase::Meta
        {
            continue;
        }
        let alignment = DurableAlignment {
            library: state.model_room_generation,
            resident: resident.to_owned(),
            stray: state.model_room_stray_generations,
            stray_written_here: stray_written_here(state.dbnum),
        };
        push_owed(state.dbnum, alignment);
    }
    // 期望集内、水位行还没建的库：与 `durable_alignment` 读空行同一判法——`library: None` → 欠一次。
    if let Some(scope) = &expected {
        for dbnum in scope.iter().copied() {
            if registered_dbnums.contains(&dbnum) {
                continue;
            }
            let alignment = DurableAlignment {
                library: None,
                resident: resident.to_owned(),
                stray: Vec::new(),
                stray_written_here: stray_written_here(dbnum),
            };
            push_owed(dbnum, alignment);
        }
    }
    AlignmentDebtSnapshot {
        resident: resident.to_owned(),
        expected,
        owed_in_scope,
        owed_outside_scope,
    }
}

async fn collect_alignment_debt() -> Option<AlignmentDebtSnapshot> {
    if !crate::options::store_mode().is_durable() {
        return None;
    }
    let rooms = match crate::fast_model::room_edge_recompute::frozen_room_calculator() {
        Ok(Some(rooms)) => rooms,
        Ok(None) | Err(_) => return None,
    };
    let resident = rooms.resident_generation().to_owned();
    let expected: Option<BTreeSet<u32>> = rooms
        .expected_dbnums()
        .map(|dbnums| dbnums.iter().copied().collect());
    // 水位列表走 Surreal；共享盘或库抖动时这一读会挂住，把 /health 和欠账清扫一起拖死。
    let states = match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::data_interface::dbnum_state::list_registered(),
    )
    .await
    {
        Ok(Ok(states)) => states,
        Ok(Err(error)) => {
            log::warn!("房间欠账评估读已注册水位列表失败，这一轮不点名欠账: {error:#}");
            return None;
        }
        Err(elapsed) => {
            log::warn!("房间欠账评估读已注册水位列表超时（2 秒），这一轮不点名欠账: {elapsed}");
            return None;
        }
    };
    let store = ModelMemoryStore::global();
    Some(evaluate_alignment_debt(
        &resident,
        expected,
        states,
        |dbnum| store.stray_generations_written(dbnum),
    ))
}

pub async fn owed_dbnums_in_scope() -> Option<Vec<u32>> {
    Some(
        collect_alignment_debt()
            .await?
            .owed_in_scope
            .into_iter()
            .map(|entry| entry.dbnum)
            .collect(),
    )
}

pub async fn alignment_debt_health() -> Option<serde_json::Value> {
    let snapshot = collect_alignment_debt().await?;
    let render_entry = |item: OwedLibraryDebt| {
        serde_json::json!({
            "dbnum": item.dbnum,
            "library_generation": item.alignment.library,
            "stray_generations": item.alignment.stray,
            "owed": item.reason,
            // 「为什么欠」的最近一次留底：进程内账本（`LAST_RECOMPUTE`），重启清零——
            "last_attempt": recompute_attempt_for(item.dbnum),
        })
    };
    let owed_dbnums: Vec<serde_json::Value> = snapshot
        .owed_in_scope
        .into_iter()
        .map(render_entry)
        .collect();
    let owed_outside_scope: Vec<serde_json::Value> = snapshot
        .owed_outside_scope
        .into_iter()
        .map(render_entry)
        .collect();
    Some(serde_json::json!({
        "resident_generation": snapshot.resident,
        "expected_dbnums": snapshot
            .expected
            .map(|scope| scope.into_iter().collect::<Vec<_>>()),
        "owed_dbnums": owed_dbnums,
        "owed_outside_scope": owed_outside_scope,
    }))
}

/// 最近一次整库房间重算的逐库留底（进程内账本，`/health` 欠账点名的「为什么欠」格，issue #57）。
/// `recompute_dbnum_room_edges_now` 的每个出口记一笔：盖上了的 `stamped=true`；没盖上的把
static LAST_RECOMPUTE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u32, RecomputeAttempt>>,
> = std::sync::LazyLock::new(std::sync::Mutex::default);

#[derive(Debug, Clone, serde::Serialize)]
struct RecomputeAttempt {
    /// 这次尝试结束的时刻（本机时区 RFC3339，与 `room_updated_at` 同制式）。
    at: String,
    /// 整库对齐代号盖上了没有。
    stamped: bool,
    /// 一句话结果——与 stderr 同一句话（失败含覆盖计数与逐根样例）。
    detail: String,
}

fn note_recompute_attempt(dbnum: u32, stamped: bool, detail: impl Into<String>) {
    LAST_RECOMPUTE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            dbnum,
            RecomputeAttempt {
                at: chrono::Local::now().to_rfc3339(),
                stamped,
                detail: detail.into(),
            },
        );
}

fn recompute_attempt_for(dbnum: u32) -> Option<RecomputeAttempt> {
    LAST_RECOMPUTE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&dbnum)
        .cloned()
}

/// 一段换代（`from → to → 面板动了什么`）；定义在常驻模型那边（谁重建谁记，`room_resident::SwapLedger`），这里只是
/// 准入链的一种段。
pub(crate) use crate::fast_model::room_resident::PanelSwap;

/// 这个任务的房间重算要算多大范围（ADR-073 D13 反查，2026-09-17）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoomRecomputeScope {
    /// 整库：`DbSet@T` 的每一根（今天的 D13）。
    WholeLibrary,
    /// 定向（反向传播）：库上那一代 → 本任务冻的计算器这一代之间面板动了什么就是本库的全部欠账——换代段账本里的段
    Targeted {
        /// 链上要反查的换代段（链序）：本任务自己那一次重建的、`/model/ensure` / 初始化 lane 重建时记的都在账本里
        swaps: Vec<PanelSwap>,
        /// 别的库停放给本库的（链序）。随 U3-3 接进准入链、U3-4 消费。
        parked: Vec<RoomRoots>,
        /// 投影里 ACK 的房间代号**不在准入链上任一代**的根（F3，2026-09-19；打包 refno 序、去重）：它们的边是链外那一代算的
        /// 点名重算。库上已与常驻同代时链长 0，这一格就是欠账的全部（`swaps` / `parked` 都空——空段定向）。
        stale_roots: Vec<RefNo>,
        /// 准入链的终点 = 本任务冻的计算器代号（`DurableAlignment::resident`）：收尾的定向重算拿它对那台计算器，
        /// 不等就不是同一段欠账、退整库（H1）。
        generation: String,
    },
}

impl RoomRecomputeScope {
    /// 定向那一档准入链的终点代号（= 本任务冻的计算器代号）；整库 = `None`。
    pub(crate) fn targeted_generation(&self) -> Option<&str> {
        match self {
            Self::WholeLibrary => None,
            Self::Targeted { generation, .. } => Some(generation),
        }
    }
}

/// 这个任务要跑的房间重算：为什么（三条触发合成一句）与算多大。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomRecomputeRequest {
    pub reason: String,
    pub scope: RoomRecomputeScope,
}

/// 准入链上的一段：换代段（要反查）或停放段（元素已在手，折根即可）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChainSegment<'a> {
    Swap(&'a PanelSwap),
    Parked(&'a RoomRoots),
}

impl<'a> ChainSegment<'a> {
    fn from_generation(&self) -> &'a str {
        match self {
            Self::Swap(swap) => &swap.from_generation,
            Self::Parked(entry) => &entry.from_generation,
        }
    }

    fn to_generation(&self) -> &'a str {
        match self {
            Self::Swap(swap) => &swap.to_generation,
            Self::Parked(entry) => &entry.to_generation,
        }
    }
}

/// 投影里本库一根的 ACK 说它的边是哪一代算的（F3 的证据，[`acked_roots`]）：`room_generation` = `Some(代号)`
/// （发布时算了房间、ACK 带代号）；`None` = 发布时没算房间（开关关着 / 计算器没在）——同样不是常驻这一代算的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AckedRoot {
    pub root: RefNo,
    pub room_generation: Option<String>,
}

/// 投影里本库每一根的 ACK 房间代号（F3）：只收「回执与 ACK 对得上」的根——候选前移了的（在途重生成）由它自己的刷盘另记
/// 新 ACK，点名它是白算一次；只剩 ACK 没回执的也不收（`evict_missing_root` 2026-09-22 起连 ACK 一起删，这一档正常不再出现，
pub(crate) fn acked_roots(store: &ModelMemoryStore, dbnum: u32) -> Vec<AckedRoot> {
    let scope = ProjectionScope::Current;
    store
        .roots(scope)
        .into_iter()
        .filter(|root| root.dbno() == dbnum)
        .filter_map(|root| {
            let receipt = store.receipt(scope, root)?;
            let ack = store.publication_ack(scope, root)?;
            if ack.dbnum != dbnum || !ack.matches(&receipt) {
                return None;
            }
            Some(AckedRoot {
                root,
                room_generation: if ack.room_membership {
                    ack.room_generation
                } else {
                    None
                },
            })
        })
        .collect()
}

/// [`acked_roots`] 的执行体取数：两个执行体在读过库上那一格之后调。说不出常驻代号 / 库上那一格读不出（`alignment` 为 `None`）
/// 就没有可比对的目标，不取。
pub(crate) fn acked_roots_for_task(
    dbnum: u32,
    alignment: Option<&DurableAlignment>,
) -> Vec<AckedRoot> {
    if alignment.is_none() {
        return Vec::new();
    }
    acked_roots(ModelMemoryStore::global(), dbnum)
}

/// ACK 房间代号不在 `on_chain` 里任一代的根（没算房间的 `None` 也算），打包 refno 序、去重。
fn stale_acked_roots(acked: &[AckedRoot], on_chain: &BTreeSet<&str>) -> Vec<RefNo> {
    let mut stale: Vec<RefNo> = acked
        .iter()
        .filter(|entry| {
            !entry
                .room_generation
                .as_deref()
                .is_some_and(|generation| on_chain.contains(generation))
        })
        .map(|entry| entry.root)
        .collect();
    stale.sort_by_key(|root| packed_refno(*root));
    stale.dedup();
    stale
}

/// 定向准入（纯函数，链式）。只有「库上那一代 → 本任务冻的计算器这一代之间，面板动了什么本进程**全知道**」时才定向：
/// 从库上 `model_room_generation` 出发，每一步接一段——换代段账本里的一段（`PanelSwap::from → to`，谁重建谁记，
pub(crate) fn scope_for_task(
    library_generation: Option<&str>,
    resident_generation: Option<&str>,
    swaps: &[PanelSwap],
    parked: &[RoomRoots],
    acked: &[AckedRoot],
) -> RoomRecomputeScope {
    let (Some(library), Some(resident)) = (library_generation, resident_generation) else {
        return RoomRecomputeScope::WholeLibrary;
    };
    if library == resident {
        // 库上已是这一代：链上没有欠账。投影里 ACK 代号 ≠ 这一代的根是唯一说得清的欠账（F3）——只算它们；一根都没有
        let stale_roots = stale_acked_roots(acked, &BTreeSet::from([resident]));
        if stale_roots.is_empty() {
            return RoomRecomputeScope::WholeLibrary;
        }
        return RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots,
            generation: resident.to_owned(),
        };
    }
    let mut visited = BTreeSet::new();
    let mut path: Vec<ChainSegment<'_>> = Vec::new();
    if !walk_chain(library, resident, swaps, parked, &mut visited, &mut path) {
        return RoomRecomputeScope::WholeLibrary;
    }
    let mut on_chain: BTreeSet<&str> = BTreeSet::from([library, resident]);
    let mut used_swaps = Vec::new();
    let mut used_parked = Vec::new();
    for segment in path {
        on_chain.insert(segment.from_generation());
        on_chain.insert(segment.to_generation());
        match segment {
            ChainSegment::Swap(swap) => used_swaps.push(swap.clone()),
            ChainSegment::Parked(entry) => used_parked.push(entry.clone()),
        }
    }
    RoomRecomputeScope::Targeted {
        swaps: used_swaps,
        parked: used_parked,
        stale_roots: stale_acked_roots(acked, &on_chain),
        generation: resident.to_owned(),
    }
}

/// 深度优先：从 `cursor` 出发沿段走到 `target`，走到了 `path` 里就是链序的各段。同一起点停放段先试；已访问的代号不再进。
fn walk_chain<'a>(
    cursor: &str,
    target: &str,
    swaps: &'a [PanelSwap],
    parked: &'a [RoomRoots],
    visited: &mut std::collections::BTreeSet<String>,
    path: &mut Vec<ChainSegment<'a>>,
) -> bool {
    if cursor == target {
        return true;
    }
    if !visited.insert(cursor.to_owned()) {
        return false;
    }
    let candidates = parked
        .iter()
        .filter(|entry| entry.from_generation == cursor)
        .map(ChainSegment::Parked)
        .chain(
            swaps
                .iter()
                .filter(|swap| swap.from_generation == cursor && !swap.panels.is_empty())
                .map(ChainSegment::Swap),
        );
    for segment in candidates {
        path.push(segment.clone());
        if walk_chain(
            segment.to_generation(),
            target,
            swaps,
            parked,
            visited,
            path,
        ) {
            return true;
        }
        path.pop();
    }
    false
}

/// 换代段账本（M1）的取数，两个执行体在读过库上那一格之后调：库上欠着（③）才拿账本里的段去接准入链；不欠 / 说不出
pub(crate) fn swaps_for_task(alignment: Option<&DurableAlignment>) -> Vec<PanelSwap> {
    match alignment.map(DurableAlignment::owed) {
        Some(Some(_)) => crate::fast_model::room_resident::swap_segments(),
        _ => Vec::new(),
    }
}

/// 停放链（U3 b 档）的取数，两个执行体在开工前对齐、读过库上那一格之后调：库上欠着（③）才拿本库槽里的停放物去接
/// 水位读不出）不动槽、也不接链。
pub(crate) fn parked_for_task(dbnum: u32, alignment: Option<&DurableAlignment>) -> Vec<RoomRoots> {
    match alignment.map(DurableAlignment::owed) {
        Some(Some(_)) => crate::data_interface::room_reverse::pending(dbnum),
        Some(None) => {
            let cleared = crate::data_interface::room_reverse::clear(dbnum);
            if cleared > 0 {
                println!(
                    "dbnum={dbnum} 库上房间对齐代号已与常驻同代，槽里 {cleared} 段停放物说的都是越过的代，清掉"
                );
            }
            Vec::new()
        }
        None => Vec::new(),
    }
}

/// 这个任务要不要跑房间重算、为什么、算多大。三条触发合成一句：规划器排的 `RoomOnly` 工作项
/// （本窗碰了房间定义族）、开工前对齐换了房间代号、库上整库对齐代号欠着（[`DurableAlignment::owed`]）；第四句是
/// 单独也触发（空段定向）。都没有 = `None`。范围由 [`scope_for_task`] 定（账本里的换代段 `swaps` + 停放链 `parked` +
/// 点名的 `stale_roots`）；库上已与常驻同代却被 ①/② 问到仍按整库办——它们说不出欠什么，整库覆盖 F3 点名的那几根。
pub(crate) fn request_for_task(
    side_actions: &[ModelWorkItem],
    refresh: Option<&RoomReferenceRefresh>,
    alignment: Option<&DurableAlignment>,
    swaps: &[PanelSwap],
    parked: &[RoomRoots],
    acked: &[AckedRoot],
) -> Option<RoomRecomputeRequest> {
    let mut reasons = Vec::new();
    if side_actions
        .iter()
        .any(|item| item.action == ModelWorkAction::RoomOnly)
    {
        reasons.push("本窗变更集碰到房间定义族（PANE / FRMW / SBFR / CWALL / CFLOOR）".to_string());
    }
    if let Some(RoomReferenceRefresh::Rebuilt {
        generation_changed: true,
        diff,
        ..
    }) = refresh
    {
        reasons.push(format!(
            "开工前对齐换了房间代号{}",
            diff.as_deref()
                .map(|diff| format!("（在册视图之差 {diff}）"))
                .unwrap_or_default()
        ));
    }
    if let Some(owed) = alignment.and_then(DurableAlignment::owed) {
        reasons.push(owed);
    }
    // 库上已与常驻同代却被 ①/② 问到：它们说不出欠什么，整库（与今天同；F3 点名的根整库也覆盖）。其余由准入链定，
    let library_current = alignment.is_some_and(|alignment| alignment.owed().is_none());
    let mut scope = if library_current && !reasons.is_empty() {
        RoomRecomputeScope::WholeLibrary
    } else {
        scope_for_task(
            alignment.and_then(|alignment| alignment.library.as_deref()),
            alignment.map(|alignment| alignment.resident.as_str()),
            swaps,
            parked,
            acked,
        )
    };
    // F3 落库收口（2026-09-19 晚，D13 收口总表第 11 行）：那一格里记着的代号，凡是既不在准入链上、又不是本进程这一世写进去的
    // ——重启前那一世写的，那几根的 ACK 已随重启丢了，`acked` 里点不到它们——定向说不全欠账，退整库。链上的不算（各段都反查过）；
    // 本进程写过的不算（写过的根 ACK 都在投影里，`stale_acked_roots` 已点名）。库上 == 常驻时链就是常驻这一代。
    if let (
        Some(alignment),
        RoomRecomputeScope::Targeted {
            swaps: used_swaps,
            parked: used,
            generation,
            ..
        },
    ) = (alignment, &scope)
    {
        let mut on_chain: BTreeSet<&str> = BTreeSet::from([generation.as_str()]);
        on_chain.extend(alignment.library.as_deref());
        for swap in used_swaps {
            on_chain.insert(swap.from_generation.as_str());
            on_chain.insert(swap.to_generation.as_str());
        }
        for entry in used {
            on_chain.insert(entry.from_generation.as_str());
            on_chain.insert(entry.to_generation.as_str());
        }
        let unaccounted = alignment.unaccounted_stray_generations(&on_chain);
        if !unaccounted.is_empty() {
            reasons.push(format!(
                "库上记着盖章之后按 {} 代写过边（{}）既不在准入链上、也不是本进程这一世写的（重启前写的，那几根的 ACK 已丢，点名点不到）——整库",
                unaccounted.len(),
                unaccounted
                    .iter()
                    .map(|generation| generation.chars().take(12).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
            scope = RoomRecomputeScope::WholeLibrary;
        }
    }
    if let RoomRecomputeScope::Targeted {
        swaps: used_swaps,
        parked: used,
        stale_roots,
        ..
    } = &scope
    {
        if !stale_roots.is_empty() {
            reasons.push(format!(
                "投影里 {} 根的 ACK 房间代号不在准入链上（库上盖章之后中间那一代生成的，F3），点名重算：例如 {}",
                stale_roots.len(),
                stale_roots
                    .iter()
                    .take(5)
                    .map(RefNo::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        if !used_swaps.is_empty() {
            reasons.push(format!(
                "沿换代段账本接了 {} 段：{}",
                used_swaps.len(),
                used_swaps
                    .iter()
                    .map(PanelSwap::summary)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        if !used.is_empty() {
            reasons.push(format!(
                "别的库的面板变化停放到本库 {} 段：{}",
                used.len(),
                used.iter()
                    .map(RoomRoots::summary)
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
    }
    if reasons.is_empty() {
        return None;
    }
    Some(RoomRecomputeRequest {
        reason: reasons.join("；"),
        scope,
    })
}

/// 启动房间检查的四步计划结果：
/// 3. 存在房间更新时间记录，且部分有房间的 `dbnum` 时间戳超过该记录 → `NeedsIncrementalCheck`，
///    列出需要检查窗口 `(from_sesno, to_sesno]` 是否包含房间数据的 `(dbnum, from_sesno, to_sesno)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRoomCheckPlan {
    NeedsFullInit,
    UpToDate {
        room_updated_at: String,
    },
    NeedsIncrementalCheck {
        room_updated_at: String,
        outdated_dbnums: Vec<(u32, i32, i32)>,
    },
}

/// 判断单个有房间的 `dbnum` 的水位时间戳是否超过房间更新时间记录（`RoomUpdateRecord`）。
/// 优先使用 `applied_sesno_time`，缺省回退 `model_sesno_time`，按 RFC3339 时刻比较：
/// - 若 `dbnum` 的时刻严格晚于 `record.room_updated_at`，返回 `true`；
/// - 若时刻不晚于 `record.room_updated_at`，但 `record.room_dbnum_sesnos` 记录的会话号小于当前 `applied_sesno`
///   （例如同一秒内多次保存），同样返回 `true`；
/// - 若 `dbnum` 无有效时间戳，则按 `record.room_dbnum_sesnos` 中的会话号兜底比对。
pub(crate) fn is_dbnum_timestamp_newer_than_room(
    dbnum: u32,
    applied_sesno: i32,
    applied_sesno_time: Option<&str>,
    model_sesno_time: Option<&str>,
    record: &crate::fast_model::room_resident::RoomUpdateRecord,
) -> bool {
    if record.room_updated_at.trim().is_empty() {
        return true;
    }
    let recorded_sesno = record.room_dbnum_sesnos.get(&dbnum).copied();
    let candidate_time = applied_sesno_time
        .filter(|s| !s.trim().is_empty())
        .or_else(|| model_sesno_time.filter(|s| !s.trim().is_empty()));
    if let (Ok(room_dt), Some(Ok(dbnum_dt))) = (
        chrono::DateTime::parse_from_rfc3339(&record.room_updated_at),
        candidate_time.map(chrono::DateTime::parse_from_rfc3339),
    ) {
        if dbnum_dt > room_dt {
            return true;
        }
        if let Some(prev_sesno) = recorded_sesno {
            return applied_sesno > prev_sesno;
        }
        return false;
    }
    match recorded_sesno {
        Some(prev_sesno) => applied_sesno > prev_sesno,
        None => applied_sesno > 0,
    }
}

/// 根据当前参照代号、含房库集合、水位与持久记录制定启动计划。
pub fn plan_startup_room_check(
    room_dbnums: &BTreeSet<u32>,
    states: &[crate::data_interface::dbnum_state::DbnumState],
    existing_record: Option<&crate::fast_model::room_resident::RoomUpdateRecord>,
    current_generation: &str,
) -> StartupRoomCheckPlan {
    let Some(record) = existing_record.filter(|r| !r.room_updated_at.trim().is_empty()) else {
        return StartupRoomCheckPlan::NeedsFullInit;
    };
    if current_generation.trim().is_empty() || record.generation != current_generation {
        return StartupRoomCheckPlan::NeedsFullInit;
    }
    let state_by_dbnum: std::collections::BTreeMap<
        u32,
        &crate::data_interface::dbnum_state::DbnumState,
    > = states.iter().map(|s| (s.dbnum, s)).collect();
    let mut outdated_dbnums = Vec::new();
    for &dbnum in room_dbnums {
        let Some(state) = state_by_dbnum.get(&dbnum).copied() else {
            return StartupRoomCheckPlan::NeedsFullInit;
        };
        if is_dbnum_timestamp_newer_than_room(
            dbnum,
            state.applied_sesno,
            state.applied_sesno_time.as_deref(),
            state.model_sesno_time.as_deref(),
            record,
        ) {
            let from_sesno = record
                .room_dbnum_sesnos
                .get(&dbnum)
                .copied()
                .unwrap_or(0)
                .max(0);
            let to_sesno = state.applied_sesno.max(0);
            outdated_dbnums.push((dbnum, from_sesno, to_sesno));
        }
    }
    if outdated_dbnums.is_empty() {
        StartupRoomCheckPlan::UpToDate {
            room_updated_at: record.room_updated_at.clone(),
        }
    } else {
        StartupRoomCheckPlan::NeedsIncrementalCheck {
            room_updated_at: record.room_updated_at.clone(),
            outdated_dbnums,
        }
    }
}

/// 构造最新的 `RoomUpdateRecord`：汇总所有含房 `dbnum` 的 `applied_sesno`，并取当前挂钟与各含房 `dbnum`
/// 最新保存时刻的最大值作为 `room_updated_at`，确保更新后 `room_updated_at >= max(applied_sesno_time)`。
pub(crate) fn build_latest_room_update_record(
    room_dbnums: &BTreeSet<u32>,
    states: &[crate::data_interface::dbnum_state::DbnumState],
    generation: &str,
    now_rfc3339: &str,
) -> crate::fast_model::room_resident::RoomUpdateRecord {
    let state_by_dbnum: std::collections::BTreeMap<
        u32,
        &crate::data_interface::dbnum_state::DbnumState,
    > = states.iter().map(|s| (s.dbnum, s)).collect();
    let mut room_dbnum_sesnos = std::collections::BTreeMap::new();
    let mut latest_ts = now_rfc3339.to_string();
    let mut latest_dt = chrono::DateTime::parse_from_rfc3339(now_rfc3339).ok();

    for &dbnum in room_dbnums {
        if let Some(state) = state_by_dbnum.get(&dbnum).copied() {
            room_dbnum_sesnos.insert(dbnum, state.applied_sesno);
            for candidate in [
                state.applied_sesno_time.as_deref(),
                state.model_sesno_time.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(candidate) {
                    if latest_dt.is_none_or(|cur| dt > cur) {
                        latest_dt = Some(dt);
                        latest_ts = candidate.to_string();
                    }
                }
            }
        } else {
            room_dbnum_sesnos.insert(dbnum, 0);
        }
    }

    crate::fast_model::room_resident::RoomUpdateRecord {
        room_updated_at: latest_ts,
        room_dbnum_sesnos,
        generation: generation.to_string(),
    }
}

/// 启动整库房间初始化的目标库集合：本次初始化覆盖到的设计库号 ∪ 常驻模型现在含房的库。
/// **不看 `watch_scope`**（2026-10-15 口径）：限定域只是增量监测的范围，不许限定房间的初始化——
/// `room_resident` 的源码钉 `room_files_never_consult_the_watch_scope` 说的同一条
/// `room_dbnums`），未监听库的房间因此从没被初始化过；`run_rooms_rebuild` 的逐库列表同病。
pub(crate) fn startup_full_init_targets(
    room_dbnums: &BTreeSet<u32>,
    expected_dbnums: &[u32],
) -> BTreeSet<u32> {
    room_dbnums
        .iter()
        .copied()
        .chain(expected_dbnums.iter().copied())
        .collect()
}

/// 「重新初始化房间模型」（`POST /api/v1/rooms/rebuild`）的逐库清单。
/// 清边是全表删除（`clear_room_rebuild_edges_on` 那一笔把三张房间表整表清空），所以**凡是库上
/// 可能有房间边的库，都必须进这一趟的重算**。只拿 MDB 声明的 DESI 库号（`expected_dbnums`）
/// 会漏掉一批：副本库、只经读透注册过的库、别的会话生成过模型的库——它们的边被删掉以后再也
/// 没人补，`/health.room_build.alignment_debt.owed_outside_scope` 里会一直挂着，而清扫器
/// - `expected_dbnums`：MDB 声明的设计库，本次初始化枚举到的全集（哪怕库上一行都没有）；
/// - `resident_room_dbnums`：常驻参照模型此刻含房的库（面板来源在哪些文件里）；
/// - `registered`：`dbnum_watermark` 里有行的库 `(dbnum, db_type)`——凡初始化过的库都在这。
///   （`batch_worker::room_half_applies` 同一个判据），本来就没有房间边可算，拉进来只会让
/// - `model_row_dbnums`：`inst_relate` / `tubi_relate` 里有行的库——「已经生成过模型」的持久证据，
/// - `previous_record_dbnums`：上一笔 `room_update_record` 记过的含房库，防止「边刚被清、模型行
/// **不看 `watch_scope`**（与 [`startup_full_init_targets`] 同一条口径：限定域只是增量监测的范围）。
pub fn room_rebuild_targets(
    expected_dbnums: &[u32],
    resident_room_dbnums: &BTreeSet<u32>,
    registered: &[(u32, String)],
    model_row_dbnums: &[u32],
    previous_record_dbnums: &[u32],
) -> BTreeSet<u32> {
    expected_dbnums
        .iter()
        .copied()
        .chain(resident_room_dbnums.iter().copied())
        .chain(
            registered
                .iter()
                .filter(|(_, db_type)| {
                    crate::data_interface::increment_host::DataPhase::of_db_type(db_type)
                        != crate::data_interface::increment_host::DataPhase::Meta
                })
                .map(|(dbnum, _)| *dbnum),
        )
        .chain(model_row_dbnums.iter().copied())
        .chain(previous_record_dbnums.iter().copied())
        .filter(|dbnum| *dbnum > 0)
        .collect()
}

/// 库上有模型行（`inst_relate` / `tubi_relate`）的 dbnum 清单。
/// 这是「这个库已经生成过模型」的持久证据：不读 MDB 声明、不读进程内投影，冷重启后照样有。
/// 「重新初始化房间模型」拿它兜住那些不在 MDB 声明里的库——否则全表清边之后它们的房间边
/// 永远补不回来（[`room_rebuild_targets`] 的注释里那一类）。
/// 两句 `GROUP BY` 各走 `idx_inst_relate_dbnum` / `idx_tubi_relate_dbnum`。只在重建入口跑一次，
pub async fn dbnums_with_model_rows() -> anyhow::Result<Vec<u32>> {
    dbnums_with_model_rows_on(&aios_core::SUL_DB).await
}

/// 同 [`dbnums_with_model_rows`]，读的是 `db`（隔离测试入口）。
/// 照 `dbnum_state::CURRENT_DATABASE_WATERMARKS` 的同一写法：`GROUP BY dbnum` 取一行一库，
/// 再按字段解码——`SELECT VALUE ... GROUP BY` 的返回形状随版本变，不赌它。
pub(crate) async fn dbnums_with_model_rows_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<Vec<u32>> {
    #[derive(serde::Deserialize)]
    struct DbnumRow {
        dbnum: u32,
    }
    let mut response = db
        .query(
            "SELECT dbnum FROM inst_relate WHERE dbnum != NONE GROUP BY dbnum; \
             SELECT dbnum FROM tubi_relate WHERE dbnum != NONE GROUP BY dbnum;",
        )
        .await
        .map_err(|e| anyhow::anyhow!("枚举模型行所属库失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("枚举模型行所属库语句失败: {e}"))?;
    let insts: Vec<DbnumRow> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码 inst_relate 库号失败: {e}"))?;
    let tubis: Vec<DbnumRow> = response
        .take(1)
        .map_err(|e| anyhow::anyhow!("解码 tubi_relate 库号失败: {e}"))?;
    let mut seen = BTreeSet::new();
    let mut dbnums = Vec::new();
    for row in insts.into_iter().chain(tubis) {
        if seen.insert(row.dbnum) {
            dbnums.push(row.dbnum);
        }
    }
    Ok(dbnums)
}

/// 增量监测这一轮**没看**的库（不在 `watch_dbnums` 监听范围内被跳过）在水位记录里的留白。
/// 跳掉检查是限定域的本分，但记录不许替它说「已看过最新」：那一格保留上一笔记录里的会话号
/// （上一笔没有就写 `0`），下一个启动仍把它算成「欠一次增量检查」。`room_updated_at` 照旧推进，
pub(crate) fn hold_unchecked_room_sesnos(
    record: &mut crate::fast_model::room_resident::RoomUpdateRecord,
    previous: Option<&crate::fast_model::room_resident::RoomUpdateRecord>,
    unchecked: &BTreeSet<u32>,
) {
    for dbnum in unchecked {
        let previous_sesno = previous
            .and_then(|previous| previous.room_dbnum_sesnos.get(dbnum).copied())
            .unwrap_or(0);
        record.room_dbnum_sesnos.insert(*dbnum, previous_sesno);
    }
}

/// 更新窗口内命中的单个房间定义族元素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomWindowHit {
    pub refno: aios_core::RefnoEnum,
    pub noun: String,
}

/// 更新窗口 `(from_sesno, to_sesno]` 的房间数据检测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomWindowDetection {
    pub reason: String,
    pub hits: Vec<RoomWindowHit>,
}

/// 查询指定 `dbnum` 在更新窗口 `(from_sesno, to_sesno]` 的 `pe` 表中是否包含房间定义族元素
/// （`PANE` / `FRMW` / `SBFR` / `CWALL` / `CFLOOR`），并返回全部命中元素及摘要。
/// 若 `from_sesno >= to_sesno` 且 `to_sesno > 0`（例如仅时间戳前移而旧记录未存 `room_dbnum_sesnos`），
/// 则检查 `sesno == to_sesno` 那一版的数据。
pub(crate) async fn detect_room_window_hits_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
    from_sesno: i32,
    to_sesno: i32,
) -> anyhow::Result<Option<RoomWindowDetection>> {
    #[derive(serde::Deserialize)]
    struct PeRoomHit {
        id: String,
        noun: String,
    }

    let cond = if from_sesno < to_sesno {
        format!("<int>sesno > {from_sesno} AND <int>sesno <= {to_sesno}")
    } else if to_sesno > 0 {
        format!("<int>sesno = {to_sesno}")
    } else {
        "<int>sesno >= 0".to_string()
    };
    let sql = format!(
        "SELECT record::id(id) AS id, noun FROM pe \
         WHERE dbnum = {dbnum} AND ({cond}) \
         AND noun IN ['PANE', 'FRMW', 'SBFR', 'CWALL', 'CFLOOR'] \
         ORDER BY id;"
    );
    let mut response = db.query(sql).await?.check()?;
    let raw_hits: Vec<PeRoomHit> = response.take(0)?;
    if raw_hits.is_empty() {
        return Ok(None);
    }
    let sample = raw_hits
        .iter()
        .take(5)
        .map(|h| format!("{} {}", h.noun.to_ascii_uppercase(), h.id))
        .collect::<Vec<_>>()
        .join("、");
    let hits = raw_hits
        .into_iter()
        .map(|h| RoomWindowHit {
            refno: aios_core::RefnoEnum::from(h.id.as_str()),
            noun: h.noun.to_ascii_uppercase(),
        })
        .collect();
    Ok(Some(RoomWindowDetection {
        reason: format!(
            "dbnum={dbnum} 窗口 ({from_sesno}, {to_sesno}] 命中房间定义族元素：{sample}"
        ),
        hits,
    }))
}

/// 查询指定 `dbnum` 在更新窗口 `(from_sesno, to_sesno]` 的 `pe` 表中是否包含房间定义族元素
/// （`PANE` / `FRMW` / `SBFR` / `CWALL` / `CFLOOR`）。
pub(crate) async fn detect_room_data_in_pe_window_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
    from_sesno: i32,
    to_sesno: i32,
) -> anyhow::Result<Option<String>> {
    Ok(detect_room_window_hits_on(db, dbnum, from_sesno, to_sesno)
        .await?
        .map(|det| det.reason))
}

/// 根据更新窗口内命中的房间定义族元素与当前常驻房间模型构造针对性 [`PanelDelta`]：
/// - 命中的 `PANE` 直接作为受影响面板；
/// - 命中的房间节点（`FRMW` / `SBFR`）展开为其在常驻模型（在册 `map` 与原始 `groups`）名下的所有面板；
/// - 若仅命中中间层容器（如 `CWALL` / `CFLOOR`）且未直接匹配到顶层房间号，则退回取该 `dbnum` 在常驻模型名下的全部在册面板；
/// - 当前在册的面板归入 `recalc`（附带当前世界盒供 `room_reverse` 反查），不在册的面板归入 `removed`（清边并重算原成员）。
pub(crate) fn build_panel_delta_from_window_hits(
    model: &crate::fast_model::room_resident::ResidentRoomModel,
    dbnum: u32,
    hits: &[RoomWindowHit],
) -> crate::fast_model::room_resident::PanelDelta {
    use crate::fast_model::room_resident::{PanelDelta, PanelMove};

    let mut touched_panels = BTreeSet::new();
    for hit in hits {
        if hit.noun == "PANE" {
            touched_panels.insert(hit.refno);
        } else {
            for room in &model.map.rooms {
                if room.room == hit.refno {
                    touched_panels.extend(room.panels.iter().copied());
                }
            }
            for group in &model.groups {
                if group.room == hit.refno {
                    touched_panels.extend(group.panels.iter().copied());
                }
            }
        }
    }
    if touched_panels.is_empty() && !hits.is_empty() {
        touched_panels.extend(model.map_for_dbnum(dbnum).all_panels);
    }

    let mut delta = PanelDelta::default();
    for panel in touched_panels {
        if model.map.all_panels.contains(&panel) {
            delta.recalc.push(PanelMove {
                panel,
                old: None,
                new: model.current_bounds(panel),
            });
        } else {
            delta.removed.push(panel);
        }
    }
    delta.recalc.sort_by_key(|entry| entry.panel);
    delta.recalc.dedup_by_key(|entry| entry.panel);
    delta.removed.sort();
    delta.removed.dedup();
    delta
}

/// 按给定常驻模型汇总所有含房 `dbnum` 的最新时间戳并写入 `room_build:main`。
/// `unchecked`：这一轮**没看**的库（增量分支里被 `watch_scope` 跳过）——构造之后经
/// [`hold_unchecked_room_sesnos`] 把它们的会话号还原成上一笔记录的值，不推进。整库初始化与整库重建
/// 没有「没看」的库，传空集合与 `None`。
pub async fn refresh_room_update_record_with_model(
    model: &crate::fast_model::room_resident::ResidentRoomModel,
    unchecked: &BTreeSet<u32>,
    previous: Option<&crate::fast_model::room_resident::RoomUpdateRecord>,
) -> bool {
    let states = match crate::data_interface::dbnum_state::list_registered().await {
        Ok(states) => states,
        Err(error) => {
            eprintln!(
                "[房间启动检查] 读取 dbnum_watermark 列表失败，无法刷新房间更新时间记录: {error:#}"
            );
            return false;
        }
    };
    let room_dbnums = model.room_dbnums();
    let now = chrono::Local::now().to_rfc3339();
    let mut record =
        build_latest_room_update_record(&room_dbnums, &states, &model.input_version(), &now);
    let source_sessions = model.stats().source_sessions;
    for (&dbnum, sesno_slot) in &mut record.room_dbnum_sesnos {
        if *sesno_slot <= 0 {
            if let Some(&src_sesno) = source_sessions.get(&dbnum) {
                *sesno_slot = src_sesno as i32;
            }
        }
    }
    // 留白排在回填之后：没看的库连「常驻模型知道的那一代」都不算数——那一格说的是「看过的最新」。
    hold_unchecked_room_sesnos(&mut record, previous, unchecked);
    match crate::fast_model::room_resident::write_room_update_record_on(&aios_core::SUL_DB, &record)
        .await
    {
        Ok(()) => {
            crate::fast_model::room_resident::record_room_update_record(Some(record));
            true
        }
        Err(error) => {
            eprintln!("[房间启动检查] 写入 room_build:main.room_update_record 失败: {error:#}");
            false
        }
    }
}

/// 校验 `affected_roots` 中的 `unresolved` 元素是否全部可忽略（已不在 `DbSet@T` 上，或祖先链完整但不在生成范围内）。
async fn unresolved_elements_are_ignorable(
    dbnum: u32,
    target_sesno: u32,
    unresolved: &[aios_core::RefnoEnum],
    unresolved_ancestors: &std::collections::BTreeMap<
        aios_core::RefnoEnum,
        Vec<aios_core::RefnoEnum>,
    >,
) -> bool {
    if unresolved.is_empty() {
        return true;
    }
    let candidates: Vec<RefNo> = unresolved
        .iter()
        .map(|r| crate::data_interface::generation_root::refno_to_e3d(*r))
        .collect();
    let Ok(gone) =
        crate::data_interface::window_root_plan::missing_at_target(dbnum, target_sesno, candidates)
            .await
    else {
        return false;
    };
    let gone_set: std::collections::HashSet<aios_core::RefnoEnum> = gone
        .into_iter()
        .map(crate::data_interface::generation_root::refno_from_e3d)
        .collect();
    let stuck: Vec<aios_core::RefnoEnum> = unresolved
        .iter()
        .copied()
        .filter(|r| !gone_set.contains(r))
        .collect();
    if stuck.is_empty() {
        return true;
    }
    let mut seen = BTreeSet::new();
    let ancestor_refnos: Vec<RefNo> = stuck
        .iter()
        .flat_map(|r| unresolved_ancestors.get(r).into_iter().flatten())
        .filter(|level| seen.insert(**level))
        .map(|level| crate::data_interface::generation_root::refno_to_e3d(*level))
        .collect();
    let Ok(gone_ancestors) = crate::data_interface::window_root_plan::missing_at_target(
        dbnum,
        target_sesno,
        ancestor_refnos,
    )
    .await
    else {
        return false;
    };
    let gone_anc_set: std::collections::HashSet<aios_core::RefnoEnum> = gone_ancestors
        .into_iter()
        .map(crate::data_interface::generation_root::refno_from_e3d)
        .collect();
    stuck.iter().all(|r| {
        unresolved_ancestors.get(r).is_some_and(|chain| {
            !chain.is_empty() && chain.iter().all(|lvl| !gone_anc_set.contains(lvl))
        })
    })
}

/// 启动反查不可用时的覆盖面：MDB 设计库 ∪ 含房库 ∪ 当前源库，不受增量监听范围过滤。
pub fn startup_room_fallback_targets(
    source_dbnum: u32,
    expected_dbnums: &[u32],
    room_dbnums: &BTreeSet<u32>,
) -> BTreeSet<u32> {
    let mut targets = startup_full_init_targets(room_dbnums, expected_dbnums);
    targets.insert(source_dbnum);
    targets
}

/// 外库先补齐，本库的破坏性面板写入后执行。同代也适用，不依赖换代停放链。
/// 回调是隔离测试入口；生产传真实逐库重算与本库执行体。外库失败时不调用本库，
pub async fn startup_room_update_after_foreign<F, Fut, L, LocalFut>(
    foreign_dbnums: impl IntoIterator<Item = u32>,
    mut recompute_foreign: F,
    local_update: L,
) -> bool
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = bool>,
    L: FnOnce() -> LocalFut,
    LocalFut: std::future::Future<Output = bool>,
{
    let mut all_ok = true;
    for dbnum in foreign_dbnums.into_iter().collect::<BTreeSet<_>>() {
        if !recompute_foreign(dbnum).await {
            eprintln!("[房间启动检查] dbnum={dbnum} 跨库房间补算未完成，本轮不推进完成记录");
            all_ok = false;
        }
    }
    if !all_ok {
        return false;
    }
    local_update().await
}

/// 启动针对性增量写库前核对库上对齐凭据：只有库上 `model_room_generation` 与常驻代号一致、
/// 且没有 `model_room_stray_generations` 杂记时，局部面板增量才足以保持整库边与当前代对齐；
/// 否则必须回退单库整库重算以补齐并盖章。
pub(crate) fn startup_targeted_dbnum_is_aligned(
    state: Option<&crate::data_interface::dbnum_state::DbnumState>,
    resident_generation: &str,
) -> bool {
    state.is_some_and(|s| {
        s.model_room_generation.as_deref() == Some(resident_generation)
            && s.model_room_stray_generations.is_empty()
    })
}

/// 对检测到房间数据变更的 `dbnum` 执行针对性房间增量更新：
/// - 若存在 `PanelDelta`（常驻模型换代差分或窗口命中构造的面板增量），优先通过 `room_reverse::affected_roots`
///   做面板包围盒 + 存量成员反向定位，仅对受影响根执行 `RootScope::Targeted` 边更新；
/// - 反查命中的外库先整库补齐，全部成功后才允许本库面板级写入；
async fn apply_targeted_room_update_for_dbnum(
    dbnum: u32,
    outcome: &crate::fast_model::room_resident::StartupInitOutcome,
    window_delta: Option<&crate::fast_model::room_resident::PanelDelta>,
) -> bool {
    use crate::data_interface::room_reverse::ReverseLookup;
    use crate::fast_model::model_db_adapter::PersistTarget;
    use crate::fast_model::room_edge_recompute::{
        RootScope, frozen_room_calculator, recompute_dbnum_room_edges,
        render_panel_delta_statements, render_recalc_panel_topology_statements,
    };

    let effective_delta = outcome
        .panels
        .as_ref()
        .filter(|d| !d.is_empty())
        .or_else(|| window_delta.filter(|d| !d.is_empty()));

    if let Some(delta) = effective_delta {
        if let Ok(Some(rooms)) = frozen_room_calculator() {
            let state = crate::data_interface::dbnum_state::read(dbnum)
                .await
                .ok()
                .flatten();
            let target_sesno = state
                .map(|s| s.file_latest_sesno.max(s.applied_sesno))
                .unwrap_or_default()
                .max(0) as u32;
            if let Ok(roots) =
                crate::data_interface::window_root_plan::enumerate_target_roots(dbnum, target_sesno)
                    .await
            {
                let library_roots: Vec<RefNo> = roots
                    .iter()
                    .map(|r| crate::data_interface::generation_root::refno_to_e3d(r.root))
                    .collect();
                let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
                let mut panel_statements = render_panel_delta_statements(delta);
                panel_statements.push_str(&render_recalc_panel_topology_statements(
                    &rooms,
                    delta.recalc.iter().map(|m| m.panel),
                ));
                if let Ok(ReverseLookup::Resolved(affected)) =
                    crate::data_interface::room_reverse::affected_roots(
                        &aios_core::SUL_DB,
                        store,
                        dbnum,
                        delta,
                        &library_roots,
                        rooms.room_panels(),
                    )
                    .await
                {
                    // Same-generation startup work cannot rely on the swap parking
                    let foreign_dbnums = affected.foreign.keys().copied().collect::<Vec<_>>();
                    return startup_room_update_after_foreign(
                        foreign_dbnums,
                        |dbnum| recompute_dbnum_room_edges_now(dbnum, "startup_alignment"),
                        || async {
                            let _task =
                                crate::data_interface::batch_worker::lock_dbnum_task(dbnum).await;
                            let current_state = crate::data_interface::dbnum_state::read(dbnum)
                                .await
                                .ok()
                                .flatten();
                            if !startup_targeted_dbnum_is_aligned(
                                current_state.as_ref(),
                                rooms.resident_generation(),
                            ) {
                                eprintln!(
                                    "[房间启动检查] dbnum={dbnum} 水位对齐代号未对齐或存在 stray 记录，回退单库重算并盖章"
                                );
                            } else if unresolved_elements_are_ignorable(
                                dbnum,
                                target_sesno,
                                &affected.unresolved,
                                &affected.unresolved_ancestors,
                            )
                            .await
                            {
                                match recompute_dbnum_room_edges(
                                    PersistTarget::process(),
                                    store,
                                    dbnum,
                                    &rooms,
                                    None,
                                    RootScope::Targeted {
                                        roots: &affected.roots,
                                        panel_statements: &panel_statements,
                                    },
                                )
                                .await
                                {
                                    Ok(report)
                                        if report.failed.is_empty()
                                            && room_recompute_uncovered(
                                                Some(&affected.roots),
                                                &report.covered_roots,
                                            )
                                            .is_some_and(|uncovered| uncovered.is_empty()) =>
                                    {
                                        println!(
                                            "[房间启动检查] dbnum={dbnum} 针对性房间增量更新完成（{}）：命中根 {}、重算 {}、成员边 {}，耗时 {}ms",
                                            delta.summary(),
                                            affected.roots.len(),
                                            report.recomputed,
                                            report.room_edges,
                                            report.elapsed_ms
                                        );
                                        return true;
                                    }
                                    Ok(report) => {
                                        let uncovered_count = room_recompute_uncovered(
                                            Some(&affected.roots),
                                            &report.covered_roots,
                                        )
                                        .map_or(affected.roots.len(), |uncovered| uncovered.len());
                                        eprintln!(
                                            "[房间启动检查] dbnum={dbnum} 针对性房间增量存在失败（{} 根）或未覆盖（{} 根），回退单库重算",
                                            report.failed.len(),
                                            uncovered_count
                                        );
                                    }
                                    Err(error) => {
                                        eprintln!(
                                            "[房间启动检查] dbnum={dbnum} 针对性房间增量写库失败（{error:#}），回退单库重算"
                                        );
                                    }
                                }
                            }
                            recompute_dbnum_room_edges_now_locked(dbnum, "startup_alignment").await
                        },
                    ).await;
                }
            }
        }
    }

    // No complete reverse lookup: recomputing only the defining library cannot
    // prove that members in other MDB libraries are current. Do not use watch scope.
    let targets = startup_room_fallback_targets(
        dbnum,
        &outcome.expected_dbnums(),
        &outcome.model.room_dbnums(),
    );
    startup_room_update_after_foreign(
        targets,
        |dbnum| recompute_dbnum_room_edges_now(dbnum, "startup_alignment"),
        || async { true },
    )
    .await
}

/// 启动时的房间初始化与基于时间戳的增量检测入口（在常驻房间模型就绪后调用）：
/// 2. 若已存在房间更新时间记录，则找出所有有房间的 `dbnum`（`ResidentRoomModel::room_dbnums` 并上上次记录的含房库），
///    用各含房 `dbnum` 的水位时间戳与房间更新时间记录做对比；
/// 3. 若某个含房 `dbnum` 的时间戳超过房间更新时间记录，则检查该 `dbnum` 更新窗口内的数据是否包含
///    房间相关数据（`PANE` / `FRMW` / `SBFR` / `CWALL` / `CFLOOR`），若有则按命中面板执行针对性房间增量更新；
/// 4. 所有含房 `dbnum` 检测（及按需增量更新）完成后，推进并持久化最新房间更新时间记录。
pub(crate) async fn check_and_init_rooms_at_startup(
    outcome: &crate::fast_model::room_resident::StartupInitOutcome,
    increment: &crate::data_interface::increment_host::IncrementHost,
) {
    // Spec 036 FR-033——启动唯一的新增分支：上一次房间重新初始化在库内清理提交之后没有成功收尾，库里的房间数据是残的，
    // 这一次启动接着把它做完（逐库清单换成与重新初始化相同的五路并集），做过就不再往下走。没有那样的回执时它只看一眼
    // 进程内的回执就回 `false`——不读库、不打日志——往下与原来逐句相同。放在判定之前而不是整库初始化那一臂里：
    if crate::fast_model::room_reinit::complete_at_startup(outcome).await {
        return;
    }
    let existing_record = match crate::fast_model::room_resident::read_room_update_record_on(
        &aios_core::SUL_DB,
    )
    .await
    {
        Ok(record) => record,
        Err(error) => {
            eprintln!("[房间启动检查] 读取 room_build:main.room_update_record 失败: {error:#}");
            None
        }
    };
    let states = match crate::data_interface::dbnum_state::list_registered().await {
        Ok(states) => states,
        Err(error) => {
            eprintln!("[房间启动检查] 读取 dbnum_watermark 列表失败: {error:#}");
            return;
        }
    };
    let mut room_dbnums = outcome.model.room_dbnums();
    if let Some(record) = &existing_record {
        room_dbnums.extend(record.room_dbnum_sesnos.keys().copied());
    }
    match plan_startup_room_check(
        &room_dbnums,
        &states,
        existing_record.as_ref(),
        &outcome.model.input_version(),
    ) {
        StartupRoomCheckPlan::NeedsFullInit => {
            // 目标集合 =「本次初始化覆盖到的库 ∪ 现在含房的库」，**不看限定域**：watch 只是增量监测的
            // 范围，房间初始化不归它圈（[`startup_full_init_targets`]，2026-10-15 口径）。
            let target_dbnums = startup_full_init_targets(&room_dbnums, &outcome.expected_dbnums());
            println!(
                "[房间启动检查] 启动对齐凭据不适用（记录、参照代号或含房库水位），开始完整房间初始化（共 {} 个 dbnum）...",
                target_dbnums.len()
            );
            let mut all_ok = true;
            for dbnum in &target_dbnums {
                if !recompute_dbnum_room_edges_now(*dbnum, "startup_full_init").await {
                    all_ok = false;
                }
            }
            if all_ok {
                // 完整初始化覆盖全部目标，不留 unchecked；旧记录可能存在，但不能沿用其对齐凭据。
                if refresh_room_update_record_with_model(&outcome.model, &BTreeSet::new(), None)
                    .await
                {
                    println!("[房间启动检查] 完整房间初始化重算已完成");
                } else {
                    eprintln!(
                        "[房间启动检查] 完整房间初始化重算已完成但写入更新记录失败，下次启动继续补检"
                    );
                }
            } else {
                eprintln!(
                    "[房间启动检查] 完整房间初始化有部分 dbnum 未全部完成，暂不写入 room_updated_at，下次启动继续补检"
                );
            }
        }
        StartupRoomCheckPlan::UpToDate { room_updated_at } => {
            if let Some(record) = existing_record {
                crate::fast_model::room_resident::record_room_update_record(Some(record));
            }
            println!(
                "[房间启动检查] 所有含房 dbnum（{} 个）时间戳均未超过房间更新时间 {}，无需增量更新",
                room_dbnums.len(),
                room_updated_at
            );
        }
        StartupRoomCheckPlan::NeedsIncrementalCheck {
            room_updated_at,
            outdated_dbnums,
        } => {
            println!(
                "[房间启动检查] 发现 {} 个含房 dbnum 时间戳超过房间更新时间 {}，开始检测房间数据变更...",
                outdated_dbnums.len(),
                room_updated_at
            );
            let mut all_ok = true;
            // 这一轮没看的库：限定域圈的是增量监测，跳过的库在记录里留白（`hold_unchecked_room_sesnos`）。
            let mut unchecked: BTreeSet<u32> = BTreeSet::new();
            for (dbnum, from_sesno, to_sesno) in outdated_dbnums {
                if !increment.watch_admits(dbnum) {
                    println!(
                        "[房间启动检查] dbnum={dbnum} 时间戳超过房间记录，但不在 watch_dbnums 监听范围内，跳过（本轮不检查，水位不推进）"
                    );
                    unchecked.insert(dbnum);
                    continue;
                }
                match detect_room_window_hits_on(&aios_core::SUL_DB, dbnum, from_sesno, to_sesno)
                    .await
                {
                    Ok(Some(detection)) => {
                        let window_delta = build_panel_delta_from_window_hits(
                            &outcome.model,
                            dbnum,
                            &detection.hits,
                        );
                        println!(
                            "[房间启动检查] {} → 执行针对性房间增量更新（面板增量: {}）",
                            detection.reason,
                            window_delta.summary()
                        );
                        if !apply_targeted_room_update_for_dbnum(
                            dbnum,
                            outcome,
                            Some(&window_delta),
                        )
                        .await
                        {
                            all_ok = false;
                        }
                    }
                    Ok(None) => {
                        println!(
                            "[房间启动检查] dbnum={dbnum} 时间戳超过房间记录，但窗口 ({from_sesno}, {to_sesno}] 未包含房间定义元素，跳过"
                        );
                    }
                    Err(error) => {
                        eprintln!(
                            "[房间启动检查] dbnum={dbnum} 检查窗口房间数据失败（{error:#}），保守执行房间增量更新"
                        );
                        let fallback_delta =
                            build_panel_delta_from_window_hits(&outcome.model, dbnum, &[]);
                        if !apply_targeted_room_update_for_dbnum(
                            dbnum,
                            outcome,
                            (!fallback_delta.is_empty()).then_some(&fallback_delta),
                        )
                        .await
                        {
                            all_ok = false;
                        }
                    }
                }
            }
            if all_ok {
                if refresh_room_update_record_with_model(
                    &outcome.model,
                    &unchecked,
                    existing_record.as_ref(),
                )
                .await
                {
                    println!("[房间启动检查] 含房 dbnum 增量检测完成，已更新最新房间时间戳");
                    if !unchecked.is_empty() {
                        println!(
                            "[房间启动检查] 其中 {} 个库不在 watch_dbnums 监听范围内，本轮未检查：其水位保持上一笔记录，欠账留存",
                            unchecked.len()
                        );
                    }
                } else {
                    eprintln!(
                        "[房间启动检查] 含房 dbnum 增量检测虽完成但写入更新记录失败，暂不推进 room_updated_at，下次启动继续补检"
                    );
                }
            } else {
                eprintln!(
                    "[房间启动检查] 含房 dbnum 增量更新存在未完成项，暂不推进 room_updated_at，下次启动继续补检"
                );
            }
        }
    }
}

/// 对 `dbnum` 用现有几何整库重算两张房间边（与 `RoomOnly` 同一个执行体
/// `recompute_dbnum_room_edges`）；算齐整库才盖 `model_room_generation`，
/// 算不齐 / 失败只记日志——欠账留着，下一个任务按 D14 兜底再算。
/// 串行化契约：进入前按库拿 [`batch_worker::lock_dbnum_task`]（清扫器在外面已经用
/// `try_lock_dbnum_task` 试过锁，走 [`recompute_dbnum_room_edges_now_locked`]），
/// 避免 `startup_alignment` / `startup_full_init` / `POST /rooms/rebuild` 与欠账清扫器
/// 这一轮在任务表里占一行 `room_rebuild`（计划 2026-10-24 W6）：此前它只在 stdout 有一句
/// （`startup_alignment` / `startup_full_init` / `rooms_rebuild`）；终态按「盖上对齐代号没有」定，
/// `result.detail` 是留底账本（[`note_recompute_attempt`]）里与 stderr 同文的那一句。
pub(crate) async fn recompute_dbnum_room_edges_now(dbnum: u32, trigger: &'static str) -> bool {
    let _task = crate::data_interface::batch_worker::lock_dbnum_task(dbnum).await;
    recompute_dbnum_room_edges_now_locked(dbnum, trigger).await
}

/// 与 [`recompute_dbnum_room_edges_now`] 同一条路（同一把按库的任务锁、任务表里同样的一行），只是把这个库的结果
/// 整份交回去，不只是成没成。「重新初始化房间模型」的回执逐库列的就是它（Spec 036 FR-023 / FR-041）。
pub async fn recompute_dbnum_room_edges_reporting(
    dbnum: u32,
    trigger: &'static str,
) -> LibraryRoomRecompute {
    let _task = crate::data_interface::batch_worker::lock_dbnum_task(dbnum).await;
    recompute_dbnum_room_edges_tracked(dbnum, trigger).await
}

/// 调用方已持有 `dbnum` 的 `lock_dbnum_task` 时使用的整库房间重算入口（登记任务表 + 重算）。
async fn recompute_dbnum_room_edges_now_locked(dbnum: u32, trigger: &'static str) -> bool {
    recompute_dbnum_room_edges_tracked(dbnum, trigger)
        .await
        .stamped
}

/// 重算一个库并在任务表里记一行，交回这个库的结果。调用方已持有这个库的任务锁。
async fn recompute_dbnum_room_edges_tracked(
    dbnum: u32,
    trigger: &'static str,
) -> LibraryRoomRecompute {
    let project = aios_core::get_db_option().project_name.clone();
    let outcome = recompute_dbnum_room_edges_untracked(dbnum).await;
    record_room_rebuild_task(
        crate::data_interface::task_registry::TaskRegistry::global(),
        &project,
        dbnum,
        trigger,
        &outcome,
    );
    outcome.for_library(dbnum)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DebtSweepScope {
    #[default]
    WholeLibrary,
    Targeted,
}

impl DebtSweepScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::WholeLibrary => "whole_library",
            Self::Targeted => "targeted",
        }
    }

    fn task_scope(self) -> &'static str {
        match self {
            Self::WholeLibrary => "dbnum_full",
            Self::Targeted => "dbnum_targeted",
        }
    }
}

/// 一个库这一轮重算的数字。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LibraryRecomputeNumbers {
    /// 这个库有没有模型行（进程内投影，或库里的 `inst_relate` / `tubi_relate`）。`None` = 没走到这一步就停了，
    /// 或库里那一半查不出来——是不知道，不是没有。
    pub has_model_rows: Option<bool>,
    /// 根清单上的根数（这一轮要覆盖的）。
    pub roots: usize,
    /// 这一轮覆盖到的根数。
    pub covered: usize,
    /// 写入的成员关系数。
    pub relations: usize,
    pub elapsed_ms: u64,
}

impl LibraryRecomputeNumbers {
    fn note_report(&mut self, report: &crate::fast_model::room_edge_recompute::RoomEdgeRecompute) {
        self.covered = report.covered_roots.len();
        self.relations = report.room_edges;
    }
}

/// 一个库这一轮重算的结果：重新初始化回执逐库列的一行；任务表 `room_rebuild` 那行的 `result` 也是这几格。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LibraryRoomRecompute {
    pub dbnum: u32,
    /// 整库算齐并盖上了对齐代号。
    pub stamped: bool,
    /// 一句话结果，与留底账本、stderr 同文。
    pub detail: String,
    #[serde(flatten)]
    pub numbers: LibraryRecomputeNumbers,
}

#[derive(Debug, Clone, Default)]
struct LibraryRoomRecomputeOutcome {
    stamped: bool,
    detail: String,
    scope: DebtSweepScope,
    recomputed_roots: Option<usize>,
    elapsed_ms: Option<u128>,
    numbers: LibraryRecomputeNumbers,
}

impl LibraryRoomRecomputeOutcome {
    fn whole_library(stamped: bool, detail: String) -> Self {
        Self::whole_library_with_numbers(stamped, detail, LibraryRecomputeNumbers::default())
    }

    fn whole_library_with_numbers(
        stamped: bool,
        detail: String,
        numbers: LibraryRecomputeNumbers,
    ) -> Self {
        Self {
            stamped,
            detail,
            scope: DebtSweepScope::WholeLibrary,
            recomputed_roots: None,
            elapsed_ms: None,
            numbers,
        }
    }

    fn targeted(
        stamped: bool,
        detail: String,
        recomputed_roots: Option<usize>,
        elapsed_ms: Option<u128>,
    ) -> Self {
        Self {
            stamped,
            detail,
            scope: DebtSweepScope::Targeted,
            recomputed_roots,
            elapsed_ms,
            numbers: LibraryRecomputeNumbers::default(),
        }
    }

    fn for_library(&self, dbnum: u32) -> LibraryRoomRecompute {
        LibraryRoomRecompute {
            dbnum,
            stamped: self.stamped,
            detail: self.detail.clone(),
            numbers: self.numbers,
        }
    }
}

fn record_room_rebuild_task(
    registry: &crate::data_interface::task_registry::TaskRegistry,
    project: &str,
    dbnum: u32,
    trigger: &'static str,
    outcome: &LibraryRoomRecomputeOutcome,
) {
    use crate::data_interface::task_registry::{TaskRegistry, TaskState};
    let task_id = TaskRegistry::new_task_id("room");
    registry.insert_running_room_rebuild(
        &task_id,
        project,
        dbnum,
        serde_json::json!({ "scope": outcome.scope.task_scope(), "trigger": trigger }),
    );
    // `result` = 回执逐库那一行（库号、盖章、原因、有无模型行、根数、覆盖数、关系数、用时）加 `status`、`scope` 与 `trigger`。
    let mut result =
        serde_json::to_value(outcome.for_library(dbnum)).expect("room recompute row serializes");
    result["status"] = serde_json::json!(if outcome.stamped { "success" } else { "failed" });
    result["scope"] = serde_json::json!(outcome.scope.as_str());
    result["trigger"] = serde_json::json!(trigger);
    registry.finish(
        &task_id,
        if outcome.stamped {
            TaskState::Succeeded
        } else {
            TaskState::Failed
        },
        result,
    );
}

/// 执行单库整库房间重算并返回成败与一句话结果，**不写任务表**（由调用方决定是否登记或去重）。
async fn recompute_dbnum_room_edges_untracked(dbnum: u32) -> LibraryRoomRecomputeOutcome {
    let started_at = chrono::Local::now().to_rfc3339();
    let started = std::time::Instant::now();
    let mut numbers = LibraryRecomputeNumbers::default();
    let stamped = recompute_dbnum_room_edges_now_inner(dbnum, &mut numbers).await;
    numbers.elapsed_ms = started.elapsed().as_millis() as u64;
    // 留底账本里比开工时刻新的那一笔才是这一轮的；没有（房间算不了、整轮跳过）就说没有。
    let detail = recompute_attempt_for(dbnum)
        .filter(|attempt| attempt.at >= started_at)
        .map(|attempt| attempt.detail)
        .unwrap_or_else(|| {
            format!(
                "整库房间重算跳过：{}",
                crate::options::room_membership_off_reason()
            )
        });
    LibraryRoomRecomputeOutcome::whole_library_with_numbers(stamped, detail, numbers)
}

/// 盖章（`Aligned`）并清空「按别代写过」的杂记，同时同步两层进程镜像（`DbnumState` 与逐出镜像）。
async fn stamp_dbnum_room_generation(dbnum: u32, generation: &str, scope_label: &str) -> bool {
    match aios_core::SUL_DB
        .query(format!(
            "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, model_room_generation = '{}', model_room_stray_generations = [];",
            crate::data_interface::dbnum_state::escape_surql_str(generation)
        ))
        .await
        .and_then(|response| response.check())
    {
        Ok(_) => {
            crate::data_interface::dbnum_state::invalidate_mirrored(dbnum);
            crate::fast_model::model_memory_store::ModelMemoryStore::global()
                .note_room_generation_stamped(dbnum, Some(generation));
            true
        }
        Err(error) => {
            eprintln!(
                "dbnum={dbnum} 房间边已{scope_label}重算，但对齐代号没盖上（下个任务会再欠一次）: {error:#}"
            );
            note_recompute_attempt(
                dbnum,
                false,
                format!("房间边已{scope_label}重算，但对齐代号没盖上: {error:#}"),
            );
            false
        }
    }
}

/// 覆盖面判定的纯函数：`expected` 是 `DbSet@T` 上的全部生成根（`None` = 枚举不出来，按不全处理），
/// `covered` 是这一轮算过的根（投影里有回执的 + 点名回读库的）。返回没覆盖到的根（按 `expected` 序）；
/// `None` 表示覆盖面未知。空 `Some` = 整库。
pub(crate) fn room_recompute_uncovered(
    expected: Option<&[RefNo]>,
    covered: &[RefNo],
) -> Option<Vec<RefNo>> {
    let covered: std::collections::HashSet<RefNo> = covered.iter().copied().collect();
    expected.map(|expected| {
        expected
            .iter()
            .copied()
            .filter(|root| !covered.contains(root))
            .collect()
    })
}

/// 折不出根的元素按「在 `DbSet@T` 上还在不在」分两半（审核 M2，2026-09-19）：`gone` 是 `window_root_plan::missing_at_target`
/// 答的「已不存在」的那几个。返回 `(stuck, ignored)`——还在 T 上却折不出根的（反查不可信，调用方退整库）、已不存在的
pub(crate) fn split_unresolved_by_existence(
    candidates: &[aios_core::RefnoEnum],
    gone: &[RefNo],
) -> (Vec<aios_core::RefnoEnum>, Vec<aios_core::RefnoEnum>) {
    let gone: std::collections::HashSet<aios_core::RefnoEnum> = gone
        .iter()
        .map(|refno| crate::data_interface::generation_root::refno_from_e3d(*refno))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut stuck = Vec::new();
    let mut ignored = Vec::new();
    for refno in candidates {
        if !seen.insert(*refno) {
            continue;
        }
        if gone.contains(refno) {
            ignored.push(*refno);
        } else {
            stuck.push(*refno);
        }
    }
    (stuck, ignored)
}

/// 还在 `DbSet@T` 上却折不出根的元素再分一层（M2-S，2026-09-19）：`ancestors` 是反查 / 停放时随元素带来的祖先链
/// （自身之外，近 → 远；`room_reverse::AffectedRoots::unresolved_ancestors` / `fold_parked` 的第二个返回值），`gone_ancestors`
pub(crate) fn split_stuck_by_ancestry(
    stuck: &[aios_core::RefnoEnum],
    ancestors: &std::collections::BTreeMap<aios_core::RefnoEnum, Vec<aios_core::RefnoEnum>>,
    gone_ancestors: &[RefNo],
) -> (Vec<aios_core::RefnoEnum>, Vec<aios_core::RefnoEnum>) {
    let gone: std::collections::HashSet<aios_core::RefnoEnum> = gone_ancestors
        .iter()
        .map(|refno| crate::data_interface::generation_root::refno_from_e3d(*refno))
        .collect();
    let mut still_stuck = Vec::new();
    let mut out_of_scope = Vec::new();
    for refno in stuck {
        match ancestors.get(refno) {
            Some(chain) if !chain.is_empty() && chain.iter().all(|level| !gone.contains(level)) => {
                out_of_scope.push(*refno)
            }
            _ => still_stuck.push(*refno),
        }
    }
    (still_stuck, out_of_scope)
}

/// 共享定向房间重算执行体（[`recompute_targeted_for_library`]）的结果。
#[derive(Debug)]
pub(crate) enum TargetedRecomputeOutcome {
    /// 定向算齐并完成了链上 ACK 对齐；调用方负责盖 `model_room_generation` 与清消费过的停放段。
    Succeeded {
        generation: String,
        recomputed: usize,
        roots: usize,
        room_edges: usize,
        elapsed_ms: u128,
    },
    /// 这一路定不了（计算器代号对不上 / 根清单枚举不出 / 树不就绪 / 仍有卡住的折不出根元素 / 覆盖面对不上），调用方退整库。
    FallbackToWholeLibrary { warning: String },
    /// 反查读库失败 / 写库或回读库失败 / 有算不出的根（按 D2 记失败，不盖章）。
    Failed {
        warnings: Vec<String>,
        failed_roots: Vec<(RefNo, String)>,
    },
}

/// 共享的定向房间重算执行体（方案 S，issue #153）：任务路径（`batch_worker::run_targeted_room_recompute`）与
/// 跨库欠账清扫器（[`recompute_dbnum_room_edges_for_debt_sweep`]）共用这同一套「反查 → 折停放 → 分类折不出根 →
/// 停放他库命中 → `recompute_dbnum_room_edges(RootScope::Targeted)` → 覆盖面校验 → 链上 ACK 对齐」流程。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn recompute_targeted_for_library(
    target: crate::fast_model::model_db_adapter::PersistTarget<'_>,
    dbnum: u32,
    target_sesno: u32,
    reason: &str,
    swaps: &[PanelSwap],
    parked: &[RoomRoots],
    stale_roots: &[RefNo],
    expected_generation: Option<&str>,
    rooms: &crate::fast_model::room_model::MemoryRoomCalculator,
) -> TargetedRecomputeOutcome {
    use crate::data_interface::room_reverse::{
        AffectedRoots, ReverseLookup, affected_roots, fold_parked, park_foreign_hits,
    };
    use crate::fast_model::room_edge_recompute::{
        RootScope, align_room_acks_along_chain, recompute_dbnum_room_edges,
        render_panel_delta_statements, render_recalc_panel_topology_statements,
    };
    // 一台计算器、一段欠账：准入链的终点必须就是这台的代号。
    if expected_generation != Some(rooms.resident_generation()) {
        return TargetedRecomputeOutcome::FallbackToWholeLibrary {
            warning: format!(
                "dbnum={dbnum} 定向房间重算的准入链终点 {} 不是本轮冻的计算器代号 {}（对齐与冻计算器之间常驻又换了代），定不了，退整库",
                expected_generation
                    .map(|generation| generation.chars().take(12).collect::<String>())
                    .unwrap_or_else(|| "（无）".to_string()),
                rooms.resident_generation().chars().take(12).collect::<String>()
            ),
        };
    }
    // 折根要靶着本库的根清单；枚举不出来这一路定不了。
    let library_roots =
        match crate::data_interface::window_root_plan::library_target_roots(dbnum, target_sesno)
            .await
        {
            Ok(roots) => roots,
            Err(error) => {
                return TargetedRecomputeOutcome::FallbackToWholeLibrary {
                    warning: format!(
                        "dbnum={dbnum} 定向房间重算枚举不出 DbSet@{target_sesno} 的根清单，退整库: {error:#}"
                    ),
                };
            }
        };
    let store = ModelMemoryStore::global();
    // 换代段：每一段各反查一次（各自的新盒 + 库上名下的成员），根并起来；别的库的命中按段留着，成功后按段停放。没有换代段
    let mut affected = AffectedRoots::default();
    let mut foreign_by_swap = Vec::with_capacity(swaps.len());
    for swap in swaps {
        let segment = match affected_roots(
            target.db(),
            store,
            dbnum,
            &swap.panels,
            &library_roots,
            rooms.room_panels(),
        )
        .await
        {
            Ok(ReverseLookup::Resolved(affected)) => affected,
            Ok(ReverseLookup::TreeUnavailable(state)) => {
                return TargetedRecomputeOutcome::FallbackToWholeLibrary {
                    warning: format!(
                        "dbnum={dbnum} 定向房间重算的反查用不了空间树（{state}），退整库"
                    ),
                };
            }
            Err(error) => {
                return TargetedRecomputeOutcome::Failed {
                    warnings: vec![format!(
                        "dbnum={dbnum} 定向房间重算的反查读库失败（触发：{reason}），这一版 model_sesno 不盖: {error:#}"
                    )],
                    failed_roots: Vec::new(),
                };
            }
        };
        affected.roots.extend(segment.roots.iter().copied());
        affected.tree_hits += segment.tree_hits;
        affected.tube_hits += segment.tube_hits;
        affected.member_hits += segment.member_hits;
        affected.cross_library += segment.cross_library;
        affected.durable_tube_ms += segment.durable_tube_ms;
        affected.durable_ancestor_lookups += segment.durable_ancestor_lookups;
        affected.durable_ancestor_ms += segment.durable_ancestor_ms;
        affected.durable_member_lookups += segment.durable_member_lookups;
        affected.durable_member_ms += segment.durable_member_ms;
        affected
            .unresolved
            .extend(segment.unresolved.iter().copied());
        for (refno, anc) in &segment.unresolved_ancestors {
            affected
                .unresolved_ancestors
                .entry(*refno)
                .or_insert_with(|| anc.clone());
        }
        for (owner, elements) in &segment.foreign {
            affected.foreign.entry(*owner).or_default().extend(
                elements
                    .iter()
                    .map(|(element, anc)| (*element, anc.clone())),
            );
        }
        foreign_by_swap.push(segment.foreign);
    }
    // 停放链（U3 b 档）：别的库停放给本库的元素连同祖先链，与本库此刻的根清单求交。
    let (parked_roots, parked_unresolved) = fold_parked(parked, &library_roots);
    let unresolved: Vec<aios_core::RefnoEnum> = affected
        .unresolved
        .iter()
        .chain(parked_unresolved.iter().map(|(refno, _)| refno))
        .copied()
        .collect();
    let mut unresolved_ancestors = affected.unresolved_ancestors.clone();
    for (refno, anc) in &parked_unresolved {
        unresolved_ancestors
            .entry(*refno)
            .or_insert_with(|| anc.clone());
    }
    if !unresolved.is_empty() {
        let gone = match crate::data_interface::window_root_plan::missing_at_target(
            dbnum,
            target_sesno,
            unresolved
                .iter()
                .map(|refno| crate::data_interface::generation_root::refno_to_e3d(*refno))
                .collect(),
        )
        .await
        {
            Ok(gone) => gone,
            Err(error) => {
                return TargetedRecomputeOutcome::FallbackToWholeLibrary {
                    warning: format!(
                        "dbnum={dbnum} 定向房间重算有 {} 个元素折不出根、又查不出它们在 DbSet@{target_sesno} 上还在不在，退整库: {error:#}",
                        unresolved.len()
                    ),
                };
            }
        };
        let (stuck, ignored) = split_unresolved_by_existence(&unresolved, &gone);
        if !ignored.is_empty() {
            println!(
                "dbnum={dbnum} 定向房间重算：{} 个命中的元素在 DbSet@{target_sesno} 上已不存在（本窗删掉的，树 / 库上的残留），没有边要维护，忽略；例如 {}",
                ignored.len(),
                ignored
                    .iter()
                    .take(5)
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("、")
            );
        }
        if !stuck.is_empty() {
            let mut seen = BTreeSet::new();
            let ancestor_refnos: Vec<RefNo> = stuck
                .iter()
                .flat_map(|refno| unresolved_ancestors.get(refno).into_iter().flatten())
                .filter(|level| seen.insert(**level))
                .map(|level| crate::data_interface::generation_root::refno_to_e3d(*level))
                .collect();
            let gone_ancestors = match crate::data_interface::window_root_plan::missing_at_target(
                dbnum,
                target_sesno,
                ancestor_refnos,
            )
            .await
            {
                Ok(gone) => gone,
                Err(error) => {
                    return TargetedRecomputeOutcome::FallbackToWholeLibrary {
                        warning: format!(
                            "dbnum={dbnum} 定向房间重算有 {} 个元素还在 DbSet@{target_sesno} 上却折不出根、又查不出它们的祖先还在不在，退整库: {error:#}",
                            stuck.len()
                        ),
                    };
                }
            };
            let (still_stuck, out_of_scope) =
                split_stuck_by_ancestry(&stuck, &unresolved_ancestors, &gone_ancestors);
            if !out_of_scope.is_empty() {
                println!(
                    "dbnum={dbnum} 定向房间重算：{} 个命中的元素还在 DbSet@{target_sesno} 上、祖先链每一级也都在，却没有一级是本库的生成根（生成范围之外 / 历史遗留几何），整库也不算它，忽略；例如 {}",
                    out_of_scope.len(),
                    out_of_scope
                        .iter()
                        .take(5)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("、")
                );
            }
            if !still_stuck.is_empty() {
                return TargetedRecomputeOutcome::FallbackToWholeLibrary {
                    warning: format!(
                        "dbnum={dbnum} 定向房间重算有 {} 个元素还在 DbSet@{target_sesno} 上却折不出本库的根、祖先链空或有一级已不在 T 上（反查命中 {} 个、停放链 {} 个；例如 {}），反查不完整，退整库",
                        still_stuck.len(),
                        affected.unresolved.len(),
                        parked_unresolved.len(),
                        still_stuck
                            .iter()
                            .take(5)
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("、")
                    ),
                };
            }
        }
    }
    let parked_elements: usize = parked.iter().map(|entry| entry.elements.len()).sum();
    // 停放（U3 b 档）在反查完成、分类过关这一刻就做（F1，2026-09-19），不等结论。
    for (swap, foreign) in swaps.iter().zip(&foreign_by_swap) {
        for line in park_foreign_hits(dbnum, &swap.from_generation, &swap.to_generation, foreign) {
            println!("dbnum={dbnum} 定向房间重算：{line}");
        }
    }
    let mut roots: Vec<RefNo> = affected
        .roots
        .iter()
        .chain(parked_roots.iter())
        .chain(stale_roots.iter())
        .copied()
        .collect();
    roots.sort_by_key(|root| packed_refno(*root));
    roots.dedup();
    let mut panel_statements = swaps
        .iter()
        .map(|swap| render_panel_delta_statements(&swap.panels))
        .collect::<String>();
    panel_statements.push_str(&render_recalc_panel_topology_statements(
        rooms,
        swaps
            .iter()
            .flat_map(|swap| swap.panels.recalc.iter().map(|entry| entry.panel)),
    ));
    match recompute_dbnum_room_edges(
        target,
        store,
        dbnum,
        rooms,
        None,
        RootScope::Targeted {
            roots: &roots,
            panel_statements: &panel_statements,
        },
    )
    .await
    {
        Ok(report) => {
            println!(
                "dbnum={dbnum} 定向房间重算完成（触发：{reason}；计算器 {}（本轮冻的）；换代段 {} 段 {}；反查 {}（{}）；停放链 {} 段 {} 个元素 → {} 根；ACK 代号不在链上点名 {} 根）：根 {}/{} 重算（投影里 {}、回读库 {}：读回几何 {} 条、{}ms）、面板级语句 {}、成员边 {}、事务 {}（最大 {} B）、ACK 对齐 {}、算不出 {}，耗时 {}ms",
                rooms
                    .resident_generation()
                    .chars()
                    .take(12)
                    .collect::<String>(),
                swaps.len(),
                if !swaps.is_empty() {
                    swaps
                        .iter()
                        .map(|swap| swap.summary())
                        .collect::<Vec<_>>()
                        .join("、")
                } else if parked.is_empty() {
                    "无（库上已与常驻同代，欠账只有点名的根——空段定向）".to_string()
                } else {
                    "无（欠账全在停放链上）".to_string()
                },
                affected.summary(),
                affected.durable_timing(),
                parked.len(),
                parked_elements,
                parked_roots.len(),
                stale_roots.len(),
                report.recomputed,
                report.roots,
                report.projected_roots,
                report.durable_roots,
                report.durable_records,
                report.durable_read_ms,
                report.panel_statements,
                report.room_edges,
                report.commits,
                report.max_transaction_bytes,
                report.acks_refreshed,
                report.failed.len(),
                report.elapsed_ms
            );
            if !report.failed.is_empty() {
                return TargetedRecomputeOutcome::Failed {
                    warnings: Vec::new(),
                    failed_roots: report.failed,
                };
            }
            let generation = rooms.resident_generation().to_string();
            match room_recompute_uncovered(Some(&roots), &report.covered_roots) {
                Some(uncovered) if uncovered.is_empty() => {
                    let on_chain: BTreeSet<String> = swaps
                        .iter()
                        .flat_map(|swap| [&swap.from_generation, &swap.to_generation])
                        .chain(
                            parked
                                .iter()
                                .flat_map(|entry| [&entry.from_generation, &entry.to_generation]),
                        )
                        .chain(std::iter::once(&generation))
                        .cloned()
                        .collect();
                    let aligned = align_room_acks_along_chain(store, dbnum, &on_chain, &generation);
                    if aligned > 0 {
                        println!(
                            "dbnum={dbnum} 定向房间重算：链上 {} 代、没命中的 {aligned} 根 ACK 房间代号一并对齐到 {}（边没变，与库上那一格同一句话）",
                            on_chain.len(),
                            generation.chars().take(12).collect::<String>()
                        );
                    }
                    TargetedRecomputeOutcome::Succeeded {
                        generation,
                        recomputed: report.recomputed,
                        roots: report.roots,
                        room_edges: report.room_edges,
                        elapsed_ms: report.elapsed_ms,
                    }
                }
                _ => TargetedRecomputeOutcome::FallbackToWholeLibrary {
                    warning: format!(
                        "dbnum={dbnum} 定向房间重算覆盖到 {} 根、命中 {} 根对不上，退整库补齐",
                        report.covered_roots.len(),
                        roots.len()
                    ),
                },
            }
        }
        Err(error) => TargetedRecomputeOutcome::Failed {
            warnings: vec![format!(
                "dbnum={dbnum} 定向房间重算写库 / 回读库失败（触发：{reason}；已提交的事务照样有效、下一次触发重来），这一版 model_sesno 不盖: {error:#}"
            )],
            failed_roots: Vec::new(),
        },
    }
}

/// 欠账清扫器（#153 方案 S）的准入纯函数：复用任务侧 [`scope_for_task`] 准入链与 `unaccounted_stray_generations`
fn plan_debt_sweep_scope(
    alignment: &DurableAlignment,
    swaps: &[PanelSwap],
    parked: &[RoomRoots],
    acked: &[AckedRoot],
) -> RoomRecomputeScope {
    let scope = scope_for_task(
        alignment.library.as_deref(),
        Some(alignment.resident.as_str()),
        swaps,
        parked,
        acked,
    );
    if let RoomRecomputeScope::Targeted {
        swaps: used_swaps,
        parked: used_parked,
        generation,
        ..
    } = &scope
    {
        let mut on_chain: BTreeSet<&str> = BTreeSet::from([generation.as_str()]);
        on_chain.extend(alignment.library.as_deref());
        for swap in used_swaps {
            on_chain.insert(swap.from_generation.as_str());
            on_chain.insert(swap.to_generation.as_str());
        }
        for entry in used_parked {
            on_chain.insert(entry.from_generation.as_str());
            on_chain.insert(entry.to_generation.as_str());
        }
        if !alignment.unaccounted_stray_generations(&on_chain).is_empty() {
            return RoomRecomputeScope::WholeLibrary;
        }
    }
    scope
}

/// 欠账清扫器（#153 方案 S）对单个欠账库的执行体：有模型行的库优先按准入链走定向重算
/// （[`recompute_targeted_for_library`]），定不了或链断时退整库（[`recompute_dbnum_room_edges_untracked`]）；
/// 没有任何模型行的空库直接走整库 0ms 快速盖章。
async fn recompute_dbnum_room_edges_for_debt_sweep(dbnum: u32) -> LibraryRoomRecomputeOutcome {
    use crate::fast_model::model_db_adapter::PersistTarget;
    let rooms = match crate::fast_model::room_edge_recompute::frozen_room_calculator() {
        Ok(Some(rooms)) => rooms,
        Ok(None) => {
            let detail = format!(
                "整库房间重算跳过：{}",
                crate::options::room_membership_off_reason()
            );
            println!("dbnum={dbnum} {detail}");
            return LibraryRoomRecomputeOutcome::whole_library(false, detail);
        }
        Err(error) => {
            eprintln!("dbnum={dbnum} 欠账清扫冻不出计算器: {error:#}");
            let detail = format!("冻不出计算器: {error:#}");
            note_recompute_attempt(dbnum, false, detail.clone());
            return LibraryRoomRecomputeOutcome::whole_library(false, detail);
        }
    };
    let state = match crate::data_interface::dbnum_state::read(dbnum).await {
        Ok(state) => state,
        Err(error) => {
            eprintln!("dbnum={dbnum} 读不出水位行，欠账清扫跳过（欠账仍在）: {error:#}");
            let detail = format!("读不出水位行: {error:#}");
            note_recompute_attempt(dbnum, false, detail.clone());
            return LibraryRoomRecomputeOutcome::whole_library(false, detail);
        }
    };
    let store = ModelMemoryStore::global();
    let has_projected = store
        .roots(ProjectionScope::Current)
        .into_iter()
        .any(|root| root.dbno() == dbnum);
    let has_durable = match aios_core::SUL_DB
        .query(format!(
            "SELECT VALUE record::id(id) FROM inst_relate WHERE dbnum = {dbnum} LIMIT 1; \
             SELECT VALUE record::id(id) FROM tubi_relate WHERE dbnum = {dbnum} LIMIT 1;"
        ))
        .await
        .and_then(|r| r.check())
    {
        Ok(mut resp) => {
            let insts: Vec<String> = resp.take(0).unwrap_or_default();
            let tubis: Vec<String> = resp.take(1).unwrap_or_default();
            !insts.is_empty() || !tubis.is_empty()
        }
        Err(_) => true,
    };
    if !has_projected && !has_durable {
        return recompute_dbnum_room_edges_untracked(dbnum).await;
    }
    let (target_sesno, library, stray) = match state {
        Some(state) => (
            state.file_latest_sesno.max(state.applied_sesno).max(0) as u32,
            state.model_room_generation,
            state.model_room_stray_generations,
        ),
        None => (0, None, Vec::new()),
    };
    let alignment = DurableAlignment {
        library,
        resident: rooms.resident_generation().to_owned(),
        stray,
        stray_written_here: store.stray_generations_written(dbnum),
    };
    let swaps = swaps_for_task(Some(&alignment));
    let parked = parked_for_task(dbnum, Some(&alignment));
    let acked = acked_roots_for_task(dbnum, Some(&alignment));
    match plan_debt_sweep_scope(&alignment, &swaps, &parked, &acked) {
        RoomRecomputeScope::Targeted {
            swaps: used_swaps,
            parked: used_parked,
            stale_roots,
            generation,
        } => {
            match recompute_targeted_for_library(
                PersistTarget::process(),
                dbnum,
                target_sesno,
                "欠账清扫（debt_sweep）",
                &used_swaps,
                &used_parked,
                &stale_roots,
                Some(&generation),
                &rooms,
            )
            .await
            {
                TargetedRecomputeOutcome::Succeeded {
                    generation,
                    recomputed,
                    roots,
                    room_edges,
                    elapsed_ms,
                } => {
                    let stamped = stamp_dbnum_room_generation(dbnum, &generation, "定向").await;
                    if stamped {
                        let (consumed, left) =
                            crate::data_interface::room_reverse::clear_consumed(dbnum, &used_parked);
                        if consumed > 0 || left > 0 {
                            println!(
                                "dbnum={dbnum} 欠账清扫定向重算盖章后清理消费过的停放记录 {consumed} 段（并发新停 {left} 段保留）"
                            );
                        }
                        let detail = format!(
                            "定向重算完成并盖章：根 {recomputed}/{roots}、成员边 {room_edges}，耗时 {elapsed_ms}ms"
                        );
                        note_recompute_attempt(dbnum, true, detail.clone());
                        LibraryRoomRecomputeOutcome::targeted(
                            true,
                            detail,
                            Some(recomputed),
                            Some(elapsed_ms),
                        )
                    } else {
                        let detail = recompute_attempt_for(dbnum)
                            .map(|attempt| attempt.detail)
                            .unwrap_or_else(|| "房间边已定向重算，但对齐代号没盖上".to_string());
                        LibraryRoomRecomputeOutcome::targeted(
                            false,
                            detail,
                            Some(recomputed),
                            Some(elapsed_ms),
                        )
                    }
                }
                TargetedRecomputeOutcome::FallbackToWholeLibrary { warning } => {
                    eprintln!("dbnum={dbnum} 欠账清扫定向定不了，退整库: {warning}");
                    recompute_dbnum_room_edges_untracked(dbnum).await
                }
                TargetedRecomputeOutcome::Failed {
                    warnings,
                    failed_roots,
                } => {
                    let detail = if !failed_roots.is_empty() {
                        let sample = failed_roots
                            .iter()
                            .take(3)
                            .map(|(root, err)| format!("{root}: {err}"))
                            .collect::<Vec<_>>()
                            .join("；");
                        format!(
                            "定向重算有 {} 根失败（例如 {}）：对齐代号不盖",
                            failed_roots.len(),
                            sample
                        )
                    } else if !warnings.is_empty() {
                        warnings.join("；")
                    } else {
                        "定向重算失败：对齐代号不盖".to_string()
                    };
                    eprintln!("dbnum={dbnum} 欠账清扫{detail}");
                    note_recompute_attempt(dbnum, false, detail.clone());
                    LibraryRoomRecomputeOutcome::targeted(false, detail, None, None)
                }
            }
        }
        RoomRecomputeScope::WholeLibrary => recompute_dbnum_room_edges_untracked(dbnum).await,
    }
}

async fn recompute_dbnum_room_edges_now_inner(
    dbnum: u32,
    numbers: &mut LibraryRecomputeNumbers,
) -> bool {
    use crate::fast_model::model_db_adapter::PersistTarget;
    use crate::fast_model::room_edge_recompute::{
        RootScope, frozen_room_calculator, recompute_dbnum_room_edges,
    };
    let parked_before = crate::data_interface::room_reverse::pending(dbnum);
    let rooms = match frozen_room_calculator() {
        Ok(Some(rooms)) => rooms,
        Ok(None) => {
            println!(
                "dbnum={dbnum} 整库房间重算跳过：{}",
                crate::options::room_membership_off_reason()
            );
            return false;
        }
        Err(error) => {
            eprintln!("dbnum={dbnum} 整库房间重算冻不出计算器: {error:#}");
            note_recompute_attempt(dbnum, false, format!("冻不出计算器: {error:#}"));
            return false;
        }
    };
    let state = match crate::data_interface::dbnum_state::read(dbnum).await {
        Ok(state) => state,
        Err(error) => {
            eprintln!("dbnum={dbnum} 读不出水位行，整库房间重算跳过（欠账仍在）: {error:#}");
            note_recompute_attempt(dbnum, false, format!("读不出水位行: {error:#}"));
            return false;
        }
    };
    let target_sesno = state
        .map(|state| state.file_latest_sesno.max(state.applied_sesno))
        .unwrap_or_default()
        .max(0) as u32;
    let store = crate::fast_model::model_memory_store::ModelMemoryStore::global();
    let has_projected = store
        .roots(crate::fast_model::model_memory_store::ProjectionScope::Current)
        .into_iter()
        .any(|root| root.dbno() == dbnum);
    let has_durable = match aios_core::SUL_DB
        .query(format!(
            "SELECT VALUE record::id(id) FROM inst_relate WHERE dbnum = {dbnum} LIMIT 1; \
             SELECT VALUE record::id(id) FROM tubi_relate WHERE dbnum = {dbnum} LIMIT 1;"
        ))
        .await
        .and_then(|r| r.check())
    {
        Ok(mut resp) => {
            let insts: Vec<String> = resp.take(0).unwrap_or_default();
            let tubis: Vec<String> = resp.take(1).unwrap_or_default();
            let has_rows = !insts.is_empty() || !tubis.is_empty();
            numbers.has_model_rows = Some(has_projected || has_rows);
            has_rows
        }
        Err(_) => {
            // 库里那一半查不出来：下面按「有」走（宁可多算），对外只在投影里确实有时才说「有」。
            numbers.has_model_rows = has_projected.then_some(true);
            true
        }
    };
    let roots = if !has_projected && !has_durable {
        // 库上确实没有任何模型行（投影没有、持久层也没有）：本来就没有边要算，空清单是如实。
        Vec::new()
    } else {
        // 覆盖面分母 = 文件侧 DbSet@T ∪ 持久层 pe 的同口径并集（issue #56）：部署包不带
        match crate::data_interface::window_root_plan::library_target_roots(dbnum, target_sesno)
            .await
        {
            Ok(roots) => roots,
            Err(error) => {
                eprintln!("dbnum={dbnum} 根清单取不出，整库房间重算跳过: {error:#}");
                note_recompute_attempt(dbnum, false, format!("根清单取不出: {error:#}"));
                return false;
            }
        }
    };
    numbers.roots = roots.len();
    // 库上有模型行（投影或持久层），根清单却一根都折不出来：这不是「算齐了」，是「不知道要算什么」。
    // 而「重新初始化房间模型」刚把它的边整表删过——那批边就永久消失了（2026-11-17）。
    if roots.is_empty() && (has_projected || has_durable) {
        let detail = "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章";
        eprintln!("dbnum={dbnum} 整库房间重算跳过：{detail}");
        note_recompute_attempt(dbnum, false, detail.to_string());
        return false;
    }
    match recompute_dbnum_room_edges(
        PersistTarget::process(),
        store,
        dbnum,
        &rooms,
        Some(&roots),
        RootScope::All,
    )
    .await
    {
        Ok(report)
            if report.failed.is_empty() && {
                // 覆盖面自证（与 `batch_worker::n` 同义）：
                let covered: std::collections::HashSet<_> =
                    report.covered_roots.iter().copied().collect();
                roots.iter().all(|root| covered.contains(root))
            } =>
        {
            numbers.note_report(&report);
            // 整库算齐：盖章（`Aligned`）并把「按别代写过」的杂记清空，与 task_end 同一笔纪律。
            // UPSERT 不是 UPDATE（issue #57 副案）：期望集里的库在这台节点可能从没入库过
            // （纯数据节点不跑摄入），水位行不存在——UPDATE 对它静默空转，账面上「盖了章」、
            // `dbnum` 字段必须一起写——登记表按行内 `dbnum` 列认库，光有 record id 的行会被
            let stamped =
                stamp_dbnum_room_generation(dbnum, rooms.resident_generation(), "整库").await;
            if stamped {
                let (cleared, _) = crate::data_interface::room_reverse::clear_covered_by_stamp(
                    dbnum,
                    &parked_before,
                    rooms.resident_generation(),
                );
                if cleared > 0 {
                    println!(
                        "dbnum={dbnum} 整库房间重算盖章后清理已被覆盖的停放记录 {cleared} 段"
                    );
                }
            }
            println!(
                "dbnum={dbnum} 整库房间重算完成：根 {}、成员边 {}、算不出 {}，耗时 {}ms",
                report.recomputed,
                report.room_edges,
                report.failed.len(),
                report.elapsed_ms
            );
            if stamped {
                note_recompute_attempt(
                    dbnum,
                    true,
                    format!(
                        "整库重算完成并盖章：根 {}、成员边 {}",
                        report.recomputed, report.room_edges
                    ),
                );
            }
            stamped
        }
        Ok(report) => {
            numbers.note_report(&report);
            let detail = if !report.failed.is_empty() {
                let sample = report
                    .failed
                    .iter()
                    .take(3)
                    .map(|(root, err)| format!("{root}: {err}"))
                    .collect::<Vec<_>>()
                    .join("；");
                format!(
                    "有 {} 根失败（覆盖 {}/{} 根，重算 {}、成员边 {}；例如 {}）：对齐代号不盖",
                    report.failed.len(),
                    report.covered_roots.len(),
                    roots.len(),
                    report.recomputed,
                    report.room_edges,
                    sample
                )
            } else {
                format!(
                    "覆盖面不齐（{}/{} 根）：对齐代号不盖",
                    report.covered_roots.len(),
                    roots.len()
                )
            };
            eprintln!("dbnum={dbnum} 整库房间重算{detail}，欠账留给下个任务");
            note_recompute_attempt(dbnum, false, detail);
            false
        }
        Err(error) => {
            eprintln!("dbnum={dbnum} 整库房间重算失败（欠账仍在）: {error:#}");
            note_recompute_attempt(dbnum, false, format!("重算失败: {error:#}"));
            false
        }
    }
}

// 房间欠账清扫器（issue #153）
//   * 电平型：A 的常驻重建让 `input_version` 变，**全 MDB** 每个库的 `model_room_generation`
//   * 边沿型：A 的定向重算把 B 命中的元素连同祖先链停进 B 的停放槽（`room_reverse::park`）。

/// 清扫器每 tick 之间的间隔（秒）。缺省 60 s；`AIOS_ROOM_DEBT_SWEEP_SECS` 可覆盖。
fn debt_sweep_interval() -> std::time::Duration {
    debt_sweep_interval_from(std::env::var("AIOS_ROOM_DEBT_SWEEP_SECS").ok().as_deref())
}

fn debt_sweep_interval_from(raw: Option<&str>) -> std::time::Duration {
    let secs = raw
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(60);
    std::time::Duration::from_secs(secs)
}

/// 每个 tick 最多补几个库。缺省 2；`AIOS_ROOM_DEBT_SWEEP_DBNUMS_PER_TICK` 可覆盖。
/// 一次面板变化最坏 N 个库同时欠账（N = 期望集大小）。每 tick 2 个 = 不把整机 CPU 占满，
fn debt_sweep_dbnums_per_tick() -> usize {
    debt_sweep_dbnums_per_tick_from(
        std::env::var("AIOS_ROOM_DEBT_SWEEP_DBNUMS_PER_TICK")
            .ok()
            .as_deref(),
    )
}

fn debt_sweep_dbnums_per_tick_from(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or(2)
}

/// 连续补失败的退避上限（跳过的拍数）：连续失败 1 次后只靠轮转游标往后排（跳过 0 拍，
const DEBT_SWEEP_MAX_SKIP_TICKS: u32 = 10;

/// 单库在清扫器里的连续失败与退避状态（进程内，补齐或从欠账名单消失即清零）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DebtSweepLibraryFailure {
    /// 连续补失败次数（≥ 1）。
    failures: u32,
    /// 最近一次失败时对应的欠账原因（`DurableAlignment::owed()`）。
    owed_reason: String,
    /// 最近一次失败的一句话原因（`LibraryRoomRecomputeOutcome::detail`）。
    last_detail: String,
    /// 下一次允许清扫器再试的拍号（`tick_seq >= retry_at_tick` 放行）。
    retry_at_tick: u64,
}

impl DebtSweepLibraryFailure {
    /// 第 `failures` 次失败后要**跳过**几个后续 tick。
    fn skip_ticks(failures: u32) -> u32 {
        if failures <= 1 {
            0
        } else {
            let shift = (failures - 2).min(4);
            (1u32 << shift).min(DEBT_SWEEP_MAX_SKIP_TICKS)
        }
    }

    /// 距离下一次允许重试还要跳过几个即将到来的 tick（在 `tick_seq` 刚跑完时看，下一拍是 `tick_seq + 1`）。
    fn remaining_skip_ticks(&self, next_tick_seq: u64) -> u64 {
        self.retry_at_tick.saturating_sub(next_tick_seq)
    }
}

/// 清扫器跨拍状态：轮转游标 + 单库失败退避与任务表去重账。
#[derive(Debug, Default)]
struct DebtSweepState {
    tick_seq: u64,
    /// 上一拍最后一个真正动手重算的库号；下一拍从排在它后面的库绕一圈取。
    last_cursor_dbnum: Option<u32>,
    failures: std::collections::BTreeMap<u32, DebtSweepLibraryFailure>,
}

impl DebtSweepState {
    /// 按 dbnum 升序去重后，从 `last_cursor_dbnum` 之后绕一圈排列本拍候选顺序。
    fn ordered_candidates(&self, owed: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let sorted: Vec<u32> = owed
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let Some(cursor) = self.last_cursor_dbnum else {
            return sorted;
        };
        let split = sorted.partition_point(|&dbnum| dbnum <= cursor);
        let mut rotated = Vec::with_capacity(sorted.len());
        rotated.extend_from_slice(&sorted[split..]);
        rotated.extend_from_slice(&sorted[..split]);
        rotated
    }

    /// 记下一次重算结果，返回「本次是否需要往任务表写一行 `room_rebuild`」以及当前连续失败次数。
    /// 去重口径（仅针对 `debt_sweep` 来源，不改启动对齐与手工 `POST /rooms/rebuild`）：
    /// - 第一次失败写任务行；
    /// - 恢复成功盖章时清掉失败账，并写一行成功任务行。
    fn record_attempt(
        &mut self,
        dbnum: u32,
        owed_reason: &str,
        outcome: &LibraryRoomRecomputeOutcome,
        tick_seq: u64,
    ) -> (bool, u32) {
        if outcome.stamped {
            self.failures.remove(&dbnum);
            return (true, 0);
        }
        match self.failures.get_mut(&dbnum) {
            Some(prev) => {
                let same_failure =
                    prev.owed_reason == owed_reason && prev.last_detail == outcome.detail;
                prev.failures = prev.failures.saturating_add(1);
                prev.owed_reason = owed_reason.to_owned();
                prev.last_detail = outcome.detail.clone();
                let skip = DebtSweepLibraryFailure::skip_ticks(prev.failures);
                prev.retry_at_tick = tick_seq.saturating_add(1).saturating_add(u64::from(skip));
                (!same_failure, prev.failures)
            }
            None => {
                let skip = DebtSweepLibraryFailure::skip_ticks(1);
                self.failures.insert(
                    dbnum,
                    DebtSweepLibraryFailure {
                        failures: 1,
                        owed_reason: owed_reason.to_owned(),
                        last_detail: outcome.detail.clone(),
                        retry_at_tick: tick_seq.saturating_add(1).saturating_add(u64::from(skip)),
                    },
                );
                (true, 1)
            }
        }
    }

    fn failures_health(&self) -> serde_json::Value {
        let next_tick_seq = self.tick_seq.saturating_add(1);
        let mut map = serde_json::Map::new();
        for (&dbnum, entry) in &self.failures {
            map.insert(
                dbnum.to_string(),
                serde_json::json!({
                    "consecutive_failures": entry.failures,
                    "backoff_remaining_ticks": entry.remaining_skip_ticks(next_tick_seq),
                    "owed": entry.owed_reason,
                    "last_detail": entry.last_detail,
                }),
            );
        }
        serde_json::Value::Object(map)
    }
}

static DEBT_SWEEP_STATE: std::sync::LazyLock<std::sync::Mutex<DebtSweepState>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(DebtSweepState::default()));

/// 一个 tick 的核心调度逻辑（参数化依赖，单测可直接喂假重算与独立任务表）：
/// 3. 退避冷却中或 `try_lock_dbnum_task` 拿不到的库跳过且**不占 `limit` 名额**；
async fn sweep_candidates_with<F, Fut>(
    state: &std::sync::Mutex<DebtSweepState>,
    registry: &crate::data_interface::task_registry::TaskRegistry,
    project: &str,
    owed: Option<Vec<(u32, String)>>,
    limit: usize,
    recompute: F,
) -> SweepOutcome
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = LibraryRoomRecomputeOutcome>,
{
    sweep_candidates_prioritized(state, registry, project, owed, limit, |_| false, recompute).await
}

/// 同 [`sweep_candidates_with`]，另按 `has_parked` 把 `room_reverse` 已有跨库停放命中的库提到本拍最前
/// （组内仍保持轮转顺序）；本拍用满名额后若还有未冷却的候选，`continue_immediately` 置真，免等整拍间隔。
async fn sweep_candidates_prioritized<F, Fut>(
    state: &std::sync::Mutex<DebtSweepState>,
    registry: &crate::data_interface::task_registry::TaskRegistry,
    project: &str,
    owed: Option<Vec<(u32, String)>>,
    limit: usize,
    has_parked: impl Fn(u32) -> bool,
    recompute: F,
) -> SweepOutcome
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = LibraryRoomRecomputeOutcome>,
{
    sweep_candidates_prioritized_until(state, registry, project, owed, limit, has_parked, || false, recompute).await
}

/// 可在库间早停的清扫调度（如整库重建在 tick 中途起步时，不再开下一间库，免得打进 `loading:clear` 写虚假失败）。
async fn sweep_candidates_prioritized_until<F, Fut>(
    state: &std::sync::Mutex<DebtSweepState>,
    registry: &crate::data_interface::task_registry::TaskRegistry,
    project: &str,
    owed: Option<Vec<(u32, String)>>,
    limit: usize,
    has_parked: impl Fn(u32) -> bool,
    should_stop: impl Fn() -> bool,
    mut recompute: F,
) -> SweepOutcome
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = LibraryRoomRecomputeOutcome>,
{
    let Some(owed) = owed else {
        return SweepOutcome::skipped("不作数（开关关着 / 非落盘 / 常驻参照没装上）");
    };
    let owed_reasons: std::collections::BTreeMap<u32, String> = owed.into_iter().collect();
    if owed_reasons.is_empty() {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .clear();
        return SweepOutcome::skipped("零欠账");
    }

    let (tick_seq, ordered, cooling) = {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.tick_seq = guard.tick_seq.saturating_add(1);
        let tick_seq = guard.tick_seq;
        guard
            .failures
            .retain(|dbnum, _| owed_reasons.contains_key(dbnum));
        let ordered = guard.ordered_candidates(owed_reasons.keys().copied());
        let mut cooling = std::collections::BTreeMap::new();
        for &dbnum in &ordered {
            if let Some(entry) = guard.failures.get(&dbnum) {
                if tick_seq < entry.retry_at_tick {
                    let remaining_inclusive = entry.retry_at_tick - tick_seq;
                    cooling.insert(dbnum, (entry.failures, remaining_inclusive));
                }
            }
        }
        (tick_seq, ordered, cooling)
    };
    let (mut ordered, rest): (Vec<u32>, Vec<u32>) =
        ordered.into_iter().partition(|&dbnum| has_parked(dbnum));
    ordered.extend(rest);

    let mut swept = Vec::new();
    let mut attempted = 0usize;
    let mut last_attempted_dbnum = None;
    let mut processed = 0usize;
    let mut stopped_early = false;

    for &dbnum in &ordered {
        if should_stop() {
            stopped_early = true;
            break;
        }
        if attempted >= limit {
            break;
        }
        processed += 1;
        if let Some(&(failures, remaining_ticks)) = cooling.get(&dbnum) {
            swept.push(serde_json::json!({
                "dbnum": dbnum,
                "scope": "backoff",
                "consecutive_failures": failures,
                "backoff_remaining_ticks": remaining_ticks,
                "verdict": format!("连续失败 {failures} 次，退避冷却还剩 {remaining_ticks} 拍"),
            }));
            continue;
        }
        // 有任务在飞的库跳过且不占每拍名额：那个任务自己会按任务路径处理，两边不抢。
        let Ok(_guard) = crate::data_interface::batch_worker::try_lock_dbnum_task(dbnum) else {
            swept.push(serde_json::json!({
                "dbnum": dbnum,
                "scope": "skipped",
                "verdict": "这个库有任务在飞，交给它自己",
            }));
            continue;
        };

        attempted += 1;
        last_attempted_dbnum = Some(dbnum);
        let outcome = recompute(dbnum).await;
        let owed_reason = owed_reasons
            .get(&dbnum)
            .map(String::as_str)
            .unwrap_or_default();
        let (should_log_task, consecutive_failures) = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_attempt(dbnum, owed_reason, &outcome, tick_seq);
        if should_log_task {
            record_room_rebuild_task(registry, project, dbnum, "debt_sweep", &outcome);
        }
        let mut entry = serde_json::json!({
            "dbnum": dbnum,
            "scope": outcome.scope.as_str(),
            "consecutive_failures": consecutive_failures,
            "task_logged": should_log_task,
            "verdict": if outcome.stamped { "盖上了" } else { "没盖上（欠账仍在）" },
        });
        if let Some(recomputed_roots) = outcome.recomputed_roots {
            entry["recomputed_roots"] = serde_json::json!(recomputed_roots);
        }
        if let Some(elapsed_ms) = outcome.elapsed_ms {
            entry["elapsed_ms"] = serde_json::json!(elapsed_ms);
        }
        swept.push(entry);
    }

    if let Some(cursor) = last_attempted_dbnum {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_cursor_dbnum = Some(cursor);
    }
    let continue_immediately = !stopped_early
        && attempted > 0
        && ordered[processed..]
            .iter()
            .any(|dbnum| !cooling.contains_key(dbnum));

    SweepOutcome {
        skipped_reason: None,
        swept,
        continue_immediately,
    }
}

fn sweep_guard_skip_reason(
    paused: bool,
    edge_recompute_in_flight: bool,
    rebuild_in_progress: bool,
) -> Option<&'static str> {
    if paused {
        return Some("队列处于暂停状态");
    }
    if edge_recompute_in_flight || rebuild_in_progress {
        return Some("整库房间重建在飞");
    }
    None
}

/// 一个 tick 做的事：取欠账名单 → 逐个库补 → 记下这一 tick 的结果。
/// * 队列暂停或整库重建 `edge_recompute_in_flight` / `rebuild_in_progress` 时让位跳过；
/// * `collect_alignment_debt()` 回 `None` = 这一面不作数（开关关着 / 非落盘 / 常驻参照没装上），直接跳过；
/// * 单库的 `try_lock_dbnum_task` 拿不到 = 那个库有任务在飞，跳过它且不占每拍名额。
/// 单库失败不中断整轮：记进 `note_recompute_attempt`，按指数退避 + 轮转推进，连续同因失败不刷任务表。
/// 有跨库停放命中的库排在本拍最前，有模型行的库优先沿准入链走定向重算（#153 方案 S），链断或定不了时退整库。
async fn sweep_once(
    increment: &crate::data_interface::increment_host::IncrementHost,
) -> SweepOutcome {
    if let Some(reason) = sweep_guard_skip_reason(
        increment.is_paused(),
        crate::fast_model::room_resident::progress().edge_recompute_in_flight,
        crate::fast_model::room_resident::rebuild_in_progress(),
    ) {
        return SweepOutcome::skipped(reason);
    }
    let owed = collect_alignment_debt().await.map(|snapshot| {
        snapshot
            .owed_in_scope
            .into_iter()
            .map(|item| (item.dbnum, item.reason))
            .collect()
    });
    let limit = debt_sweep_dbnums_per_tick();
    let project = aios_core::get_db_option().project_name.clone();
    sweep_candidates_prioritized_until(
        &DEBT_SWEEP_STATE,
        crate::data_interface::task_registry::TaskRegistry::global(),
        &project,
        owed,
        limit,
        |dbnum| !crate::data_interface::room_reverse::pending(dbnum).is_empty(),
        || {
            crate::fast_model::room_resident::rebuild_in_progress()
                || crate::fast_model::room_resident::progress().edge_recompute_in_flight
        },
        recompute_dbnum_room_edges_for_debt_sweep,
    )
    .await
}

/// 一次 tick 的结果，给 `/health.room_build.debt_sweep.last_swept` 用。
/// 这是验收的唯一读数面：不能只看「边变了」，要看「是清扫器变的、走的是哪种范围」。
struct SweepOutcome {
    skipped_reason: Option<&'static str>,
    swept: Vec<serde_json::Value>,
    continue_immediately: bool,
}

impl SweepOutcome {
    fn skipped(reason: &'static str) -> Self {
        Self {
            skipped_reason: Some(reason),
            swept: Vec::new(),
            continue_immediately: false,
        }
    }
}

fn default_debt_sweep_book() -> serde_json::Value {
    serde_json::json!({
        "in_flight": false,
        "last_tick_at": serde_json::Value::Null,
        "last_swept": [],
        "skipped": "还没跑过",
        "last_panic": serde_json::Value::Null,
        "failures": {},
    })
}

/// 最近一次 tick 的留底（进程内，重启清零）。
static LAST_SWEEP: std::sync::LazyLock<std::sync::Mutex<serde_json::Value>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(default_debt_sweep_book()));

/// 单拍 `in_flight` 守卫：开工立起，正常返回与 panic 展开都由 `Drop` 复位成 `false`，
/// 防止单拍 panic 后 `/health.room_build.debt_sweep.in_flight` 永远卡在 `true`。
struct DebtSweepFlightGuard<'a> {
    book: &'a std::sync::Mutex<serde_json::Value>,
}

impl<'a> DebtSweepFlightGuard<'a> {
    fn enter(book: &'a std::sync::Mutex<serde_json::Value>) -> Self {
        book.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)["in_flight"] =
            serde_json::json!(true);
        Self { book }
    }
}

impl Drop for DebtSweepFlightGuard<'_> {
    fn drop(&mut self) {
        self.book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)["in_flight"] =
            serde_json::json!(false);
    }
}

/// 执行一拍并把结果或 panic 留痕写进 `book`（接住 unwind，单拍炸掉不带走整个清扫循环）。
async fn run_sweep_tick_in(
    book: &std::sync::Mutex<serde_json::Value>,
    state: &std::sync::Mutex<DebtSweepState>,
    work: impl std::future::Future<Output = SweepOutcome>,
) -> bool {
    use futures::FutureExt as _;
    let outcome = {
        let _flight = DebtSweepFlightGuard::enter(book);
        std::panic::AssertUnwindSafe(work).catch_unwind().await
    };
    let now = chrono::Local::now().to_rfc3339();
    let failures = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .failures_health();
    let mut slot = book
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot["in_flight"] = serde_json::json!(false);
    slot["last_tick_at"] = serde_json::json!(now);
    slot["failures"] = failures;
    match outcome {
        Ok(outcome) => {
            slot["last_swept"] = serde_json::json!(outcome.swept);
            slot["skipped"] = match outcome.skipped_reason {
                Some(reason) => serde_json::json!(reason),
                None => serde_json::Value::Null,
            };
            outcome.continue_immediately
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<&'static str>()
                .map(|text| (*text).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic 载荷不是字符串，详见 stderr".to_owned());
            log::error!("[房间欠账清扫] 单拍执行发生 panic，已接住并等待下一拍继续: {message}");
            eprintln!("[房间欠账清扫] 单拍执行发生 panic，已接住并等待下一拍继续: {message}");
            slot["last_swept"] = serde_json::json!([]);
            slot["skipped"] = serde_json::json!(format!("单拍 panic：{message}"));
            slot["last_panic"] = serde_json::json!({
                "at": now,
                "message": message,
            });
            false
        }
    }
}

static DEBT_SWEEP_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

static DEBT_SWEEP_TICK_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// 等待正在执行的那一拍欠账清扫完全落定，避免与整库重建 `clear_room_rebuild_edges_on` 并发抢写 `room_relate` / 水位行。
/// 不持 `refresh_lock`，而清扫单库侧用 `try_lock_dbnum_task`，因此与 `run_rooms_rebuild` 之间无死锁环。
pub async fn wait_for_debt_sweep_idle() {
    let _guard = DEBT_SWEEP_TICK_LOCK.lock().await;
}

/// `/health.room_build.debt_sweep` 那一格。
pub fn debt_sweep_health() -> serde_json::Value {
    let failures = DEBT_SWEEP_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .failures_health();
    let mut book = LAST_SWEEP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    book["failures"] = failures;
    book
}

/// 模型任务结束或常驻换代后立即唤醒跨库欠账清扫器，免等 60s 周期轮询。
pub(crate) fn trigger_immediate_debt_sweep() {
    if !crate::options::room_membership()
        || !crate::options::store_mode().is_durable()
        || crate::fast_model::room_resident::current_for_calculation().is_err()
    {
        return;
    }
    DEBT_SWEEP_NOTIFY.notify_one();
}

/// 起清扫器（只起一次）。形状照 `native_runtime` 的 `OnceLock` 那套。
pub fn ensure_debt_sweep_started(
    increment: std::sync::Arc<crate::data_interface::increment_host::IncrementHost>,
) {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| {
        tokio::spawn(async move {
            let mut immediate_followup = false;
            loop {
                if immediate_followup {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                } else {
                    tokio::select! {
                        _ = tokio::time::sleep(debt_sweep_interval()) => {}
                        _ = DEBT_SWEEP_NOTIFY.notified() => {}
                    }
                }
                immediate_followup = {
                    let _tick_guard = DEBT_SWEEP_TICK_LOCK.lock().await;
                    run_sweep_tick_in(
                        &LAST_SWEEP,
                        &DEBT_SWEEP_STATE,
                        sweep_once(&increment),
                    )
                    .await
                };
            }
        });
    });
}

#[cfg(test)]
mod tests;
