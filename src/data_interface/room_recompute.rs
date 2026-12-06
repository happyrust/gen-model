//! 面板自身的变化 → 本库整库房间归属重算（`RoomOnly`，d-819 / ADR-073 D13）。
//!
//! 逐根路径（ADR-073 D1）只算「本根在哪些面板里」。面板那一侧变了——PANE 的几何 / 属主、
//! FRMW / SBFR 改名（房间号、进出 `room_key_word`）、`project_hd` 下 CWALL / CFLOOR 搬迁——
//! 它名下**别的根**的成员边与 `room_num` 一个都不会被碰到：这是逐根路径的天然盲区
//! （ADR-073 §未决 U1），原来填它的结构触发账本（ADR-010 D12 / ADR-040 D4）已随房间流程退役。
//!
//! 现行填法（d-819）：三条触发，同一种处置。
//!
//! 1. **规划期**：窗口规划器看本窗变更集（e3d-model 的 `ChangeLedger`），碰到房间定义族的
//!    元素（[`ROOM_DEFINITION_NOUNS`]，增 / 删 / 改属主 / 改成员 / 改属性都算）→ 给本库排一条
//!    `ModelWorkAction::RoomOnly` 工作项（[`room_only_work_item`]）。**不解析 `detail` 散文**
//!    ——DESC 之类只改元数据的面板改动会多触发一次整库重算，接受：那是 O(本库构件) 的内存判定
//!    加一批边的重写，而漏掉一次就是静默陈旧。
//! 2. **执行期**：任务开工前对齐（ADR-073 D12）换了房间代号——别的库的面板 / 房间变了、进了
//!    常驻——本库的成员边同样可能陈旧，一并重算（跨库那一半只覆盖「变了之后第一个开工的库」，
//!    §未决 U3 仍开着）。
//! 3. **电平型再武装**（2026-09-17）：库上 durable 侧的整库对齐代号（`dbnum_watermark.model_room_generation`，
//!    ADR-073 D14）与此刻常驻代号不等 = 这个库欠一次整库重算（[`library_alignment_owed`]）。前两条是
//!    边沿型——原因只活在本任务里，拆窗 / 单元失败 / 刷盘没齐 / 重算写库失败都会把它丢掉，而下一窗的
//!    账本不再含那条 PANE 变更、再探又是 `Unchanged`，边就永久陈旧到下一次不相关的 PANE 变化。这一条
//!    按库上的事实判：直到某个任务把 `Aligned` 盖上（整库重算齐了、初始化、整库重排），每个任务开工
//!    都会再点一次。整库重算对不在投影里的根回读库上几何（下段），落盘形态下也盖得上，所以这一条在每个库上
//!    只多跑一次就安静；没有别的去重。
//!
//! 处置：任务在本批根**刷盘之后、收尾之前**（`batch_worker::execute_frozen_batch`），冻一台计算器，先枚举
//! 本库 `DbSet@T` 的根清单，对**投影里**有回执的根按投影里的几何、对清单里**不在投影里**的根按库上读回的
//! 几何（`model_record_reader::durable_records_of_root`，U1 第二半）重算归属、重写两张边
//! （`model_db_adapter::recompute_dbnum_room_edges`），不重生几何、不动模型行、不动空间树。
//!
//! **定向（反向传播，2026-09-17）**：整库是兜底，不是常路。从库上的对齐代号出发，沿**换代段账本**里的段
//! （`room_resident::SwapLedger`：每一次常驻重建对着被换下的那一代算出的面板变化 `from → to → PanelDelta`，谁重建谁记
//! ——本任务自己那一次、`/model/ensure` / 初始化 lane 那一次都在；M1 2026-09-19）与别的库停放给本库的段接到本任务冻的
//! 计算器代号（[`scope_for_task`]）——那么这几段面板动了什么就是欠账的全部：不在册的面板清边、只改号的改列
//! （不查空间），几何变了 / 换了房的拿新盒反查（`room_reverse`：全局树 + 管身范围查询）谁进来、拿库上名下的成员边查谁离开，命中的根只重算它们
//! （`RootScope::Targeted`）；成功即盖 `Aligned`（命中根算齐 = 库上每条边都与这一代一致）。树不就绪 / 折不出根 /
//! 根清单枚举不出来 → 退整库。此前只认本任务自己那一次 `Rebuilt` 带回的段：ensure 先重建了 / 截断窗口丢了那一段 /
//! 没被命中的库，全 MDB 每个库各整库一次（审核 M1）。
//! **定向重算用的是本任务开工冻的那台计算器**（2026-09-19 H1，一任务一台）：准入链的终点 `resident` 就取自它
//! （[`durable_alignment`] 收它的代号），自己那一段的 `Rebuilt.generation` 不等于它 → 整库；收尾那一步再对一次
//! （`batch_worker::run_targeted_room_recompute`）。此前收尾新冻一台「此刻这一代」——scope 按 g2 定、边按 g3 算、盖 g3，
//! 中途 g2 → g3 动的面板命中的根从此永久陈旧、③ 哑掉；整库那一路不受影响（每一根都算），照旧新冻。
//! **ACK 代号不在链上的根（F3，2026-09-19）**：常驻代号是输入摘要、不单调——一块 PANE 的 `.mesh` 暂时读不出（重建 → g2，进保护集
//! 这一段是空段、不进账本）、期间 `/model/ensure` 按 g2 生成了几根（P 不在索引，进 P 的根拿不到 P 的边）、`.mesh` 恢复（重建 → g1，
//! 摘要同值）：库上 g1 == 常驻 g1，③ 不欠、账本没段，那几根的边却是 g2 算的。投影里本库每一枚 ACK 的房间代号（[`acked_roots_for_task`]）
//! 是这一段的证据：库上已与常驻同代时，代号 ≠ 常驻的根就是欠账本身——点名它们走**空段定向**
//! （`Targeted { swaps: [], parked: [], stale_roots }`，[`scope_for_task`]）；库上欠着、链接得通时，代号不在链上任一代的根一并点名
//! （它那一代与链的差链说不了）。定向成功盖章那一刻把代号在链上的 ACK 一并对齐到链尾（`model_db_adapter::align_room_acks_along_chain`），
//! 此后本库「ACK ≠ 库上代号」只剩一种含义——盖章之后另一代写的，读侧 `query_service::room_edges_ready` 拿它一票否决。
//! 算不出的根按 D2 记失败、`model_sesno` 不盖。**覆盖面要自证**：投影只装本进程生成过的根——
//! 初始化的模型行不进投影（ADR-077 D5），落盘形态冷重启后投影是空的——回读库补的正是这一半；重算完
//! 拿回执里覆盖到的根对一遍清单，每一根都在才说「整库」、durable 侧那一格「整库对齐到这一代」才盖；
//! 清单枚举不出来（覆盖面未知）只算了投影那一半、那一格**不盖**（`batch_worker::RoomRecomputeVerdict::PartialCoverage`），
//! 下一个任务由第三条触发再来。它是任务内部的一步，不入队、没有 HTTP 口（ADR-073 §不做「不给房间开新的
//! HTTP 触发口」）。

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
    let hits: Vec<&e3d_model::ledger::LedgerEntry> = entries
        .iter()
        .filter(|entry| entry.kind != e3d_model::ledger::ChangeKind::Unresolved)
        .filter(|entry| {
            ROOM_DEFINITION_NOUNS
                .iter()
                .any(|noun| noun.eq_ignore_ascii_case(&entry.noun))
        })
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
///
/// `resident` 为 `None`（开关关着 / 常驻还在装 / `Blocked`）= 没有可对齐的目标，不触发——那种局面下
/// 计算器也冻不出，重算无从谈起。`library` 为 `None`（旧行、从没整库对齐过、关着开关生成的）当然不等：
/// 库上没有这句承诺，就欠一次；重算齐了盖上之后这一条就安静了，直到房间 / 面板真变过（代号变）。
/// 没有进程内的去重：整库重算对不在投影里的根回读库上几何（U1 第二半），落盘形态下也盖得上那一格，
/// 「同一代下反复点、每次都覆盖不全」这种局面不再有（此前为它设的 `PARTIAL_COVERAGE_SETTLED` 去重表
/// 2026-09-17 随之退役）。
pub(crate) fn library_alignment_owed(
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
    /// 除非那一代在准入链上，否则定向说不全欠账，[`request_for_task`] 退整库。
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
/// 欠的范围由 [`scope_for_task`] 定——进程内还有 ACK 就点名（空段定向），没有就整库（多算不漏算），盖章即清。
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
/// （`TaskRoomCalculator::generation`，2026-09-19 H1）——不再另读一次生命周期：对齐、冻计算器、读代号是三次独立的读，
/// `/model/ensure` 并发对齐可以插在任意两次之间换代；准入链的终点与收尾定向重算用的计算器必须是同一代，所以终点
/// 从那台计算器上取。冻不出 / 开关关（`None`）= 没有可对齐的目标，直接 `None`；水位行读不出**不**触发（读错不是
/// 「欠着」的证据，只留一句 warn）——那一轮也说不出库上是哪一代，定向准入随之不成立。
pub(crate) async fn durable_alignment(
    dbnum: u32,
    resident: Option<&str>,
) -> Option<DurableAlignment> {
    let resident = resident?;
    let (library, stray) = match crate::data_interface::dbnum_state::DbnumState::read(dbnum).await {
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
///
/// 欠账按常驻模型的期望集（`/rooms/rebuild` 逐库循环那张清单的同源口径）分两格：
///
/// - `owed_dbnums`：期望集内的欠账——下一次整库重建点名会到、还得了的债；`[]` = 收敛。
/// - `owed_outside_scope`：有水位行却不在期望集里的欠账——重建的逐库循环永远不会碰它，
///   挂在这格是告诉操作员「它们欠着，但不在本 MDB 的重建射程内」（多半是本 MDB 之外
///   被读透/别的会话注册的库）；真要有任务轮到它们，增量准入还会按同一判据追账。
///   期望集拿不出来（无常驻参照）时不硬分，全部进 `owed_dbnums`、`expected_dbnums` 给 `null`。
///
/// `None` = 这一面不作数：开关关着（冻不出计算器）、非落盘形态（水位行活不过重启）、常驻参照没装上、
/// 或水位列表读不出来——不作数与「零欠账」是两回事，JSON 里它是 `null`，不是空数组。
///
/// 欠账清扫器（[`sweep_room_alignment_debt`]）的名单源就是这里的 `owed_dbnums`：它要的是
/// 「期望集内还欠着的库」那一段，不是给人看的那份 JSON。所以单独给一个函数，避免从 JSON 反解。
/// 房间欠账评估快照（期望集内 / 期望集外共用同一份判法）：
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
    // 这种第一类欠账从此隐身（2026-10-17 副本库实测：期望集 29 库零水位行，注册行全在集外）。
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
        if crate::data_interface::initialization_phase::DataPhase::of_db_type(&state.db_type)
            == crate::data_interface::initialization_phase::DataPhase::Meta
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
    let rooms = match crate::fast_model::model_db_adapter::frozen_room_calculator() {
        Ok(Some(rooms)) => rooms,
        Ok(None) | Err(_) => return None,
    };
    let resident = rooms.resident_generation().to_owned();
    let expected: Option<BTreeSet<u32>> = rooms
        .expected_dbnums()
        .map(|dbnums| dbnums.iter().copied().collect());
    // 水位列表走 Surreal；共享盘或库抖动时这一读会挂住，把 /health 和欠账清扫一起拖死。
    // 两秒封顶，超时和读失败都不当成「零欠账」，并写明是哪一种。
    let states = match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::data_interface::dbnum_state::DbnumState::list_registered(),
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

pub(crate) async fn owed_dbnums_in_scope() -> Option<Vec<u32>> {
    Some(
        collect_alignment_debt()
            .await?
            .owed_in_scope
            .into_iter()
            .map(|entry| entry.dbnum)
            .collect(),
    )
}

pub(crate) async fn alignment_debt_health() -> Option<serde_json::Value> {
    let snapshot = collect_alignment_debt().await?;
    let render_entry = |item: OwedLibraryDebt| {
        serde_json::json!({
            "dbnum": item.dbnum,
            "library_generation": item.alignment.library,
            "stray_generations": item.alignment.stray,
            "owed": item.reason,
            // 「为什么欠」的最近一次留底：进程内账本（`LAST_RECOMPUTE`），重启清零——
            // `null` = 本进程以来这库还没跑过整库重算，不是没有原因的意思。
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
///
/// `recompute_dbnum_room_edges_now` 的每个出口记一笔：盖上了的 `stamped=true`；没盖上的把
/// 与 stderr 同一句话的原因（含逐根失败样例 / 覆盖计数）留在 `detail`——两边同文，运维对得上。
/// 进程内账本重启清零：水位行是持久真相，这一格只是「最近一次跑成什么样」的回声——重启后
/// 还没跑过的库，health 里这一格是 `null`，不冒充「没跑过」之外的意思。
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
    /// （`swaps`，每段反查命中的根）加上别的库停放给本库的根级工作项（`parked`，U3 b 档），只重算它们；
    /// 面板级的两类（不在册 / 只改号）不查空间直接写。
    Targeted {
        /// 链上要反查的换代段（链序）：本任务自己那一次重建的、`/model/ensure` / 初始化 lane 重建时记的都在账本里
        /// （M1，2026-09-19）；空 = 欠账全在停放链上。
        swaps: Vec<PanelSwap>,
        /// 别的库停放给本库的（链序）。随 U3-3 接进准入链、U3-4 消费。
        parked: Vec<RoomRoots>,
        /// 投影里 ACK 的房间代号**不在准入链上任一代**的根（F3，2026-09-19；打包 refno 序、去重）：它们的边是链外那一代算的
        /// （库上盖章之后中间那一代 `/model/ensure` 生成的，那一段是空段没进账本），链上各段的反查说不了它那一代与链的差，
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
/// 过滤留着当护栏）。打包 refno 序（`roots()` 的序）。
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
/// 本任务自己那一次重建的也在里面；M1 2026-09-19）或别的库停放给本库的一段（`RoomRoots::from → to`，U3 b 档）
/// ——接到 `resident`（本任务冻的计算器代号）就是定向：链上各段的欠账（换代段反查、停放的元素折根）加起来就是
/// 本库欠账的全部，收尾用那一台计算器算每一根、盖它的代号。
///
/// 规则：同一个起点上**停放段优先**（元素是别的库反查时已经找出来的、免一次空间查询；同两代的换代段是同一个问题的
/// 另一种问法，答案等价），再看换代段；深度优先找第一条到得了 `resident` 的路，绕圈（面板挪走又挪回成环）靠已访问集
/// 挡；一条都接不上 = 整库。终点必须**恰是** `resident`：对齐装上 g2、冻计算器时常驻已是 g3（`/model/ensure` 插在两次
/// 读之间）时，账本里若有 g2 → g3 那一段就接上、两段都反查、按 g3 算；没有就整库（H1）——不拿 g2 的段冒充到 g3。
///
/// 其余都整库：库上从没盖过（欠的不止这几段，diff 说不了）、常驻说不出代号、账本与槽都接不出链（重启后都丢了）、
/// 换了代而面板变化为空的那一段没进账本（换代另有原因，例如关键字——这一段接不上）、库上已是这一代却被问到
/// （规划器排了 `RoomOnly`）而投影里没有一枚代号不等的 ACK。
///
/// **`acked` 是投影里本库每一根 ACK 的房间代号（F3，2026-09-19）**：库上已与常驻同代时，代号 ≠ 这一代的根就是欠账本身
/// （盖章之后中间那一代 `/model/ensure` 生成的——那一段是空段没进账本、③ 又不欠），点名它们走空段定向；链接得通时，代号不在
/// 链上任一代的根一并点名——链上各段说的是「这几代之间面板动了什么」，它那一代与链的差链说不了。代号在链上的根不点名：它那一代
/// 到链尾之间面板动了什么各段都反查过，没命中就是边没变。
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
        // 而被问到（规划器排了 `RoomOnly` / 本任务刚换回这一代）按整库办，与今天同。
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
/// 不取。账本是进程一份、不按库清——段说的是常驻换了什么，与哪个库无关。
pub(crate) fn swaps_for_task(alignment: Option<&DurableAlignment>) -> Vec<PanelSwap> {
    match alignment.map(DurableAlignment::owed) {
        Some(Some(_)) => crate::fast_model::room_resident::swap_segments(),
        _ => Vec::new(),
    }
}

/// 停放链（U3 b 档）的取数，两个执行体在开工前对齐、读过库上那一格之后调：库上欠着（③）才拿本库槽里的停放物去接
/// 准入链；库上已与常驻同代——停放物说的都是它已越过的代——顺手清掉（回执一句）；说不出（开关关 / 常驻没就绪 /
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
/// F3——投影里有 ACK 房间代号不在准入链上的根（`acked`，[`acked_roots_for_task`]），库上与常驻同代、前三条都没点亮时
/// 单独也触发（空段定向）。都没有 = `None`。范围由 [`scope_for_task`] 定（账本里的换代段 `swaps` + 停放链 `parked` +
/// 点名的 `stale_roots`）；库上已与常驻同代却被 ①/② 问到仍按整库办——它们说不出欠什么，整库覆盖 F3 点名的那几根。
/// 定向里接了哪几段、点名了几根，原因各多一句。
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
    // 投影里 ACK 代号不在链上的根一并点名（F3）——库上与常驻同代、前三条都没点亮时，它单独就是一条触发。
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
/// 1. 记录缺失、模型代号不匹配或含房库缺少水位 → `NeedsFullInit`（执行完整房间初始化）；
/// 2. 同代且各含房库水位完整，时间戳与会话号均未推进 → `UpToDate`；
/// 3. 存在房间更新时间记录，且部分有房间的 `dbnum` 时间戳超过该记录 → `NeedsIncrementalCheck`，
///    列出需要检查窗口 `(from_sesno, to_sesno]` 是否包含房间数据的 `(dbnum, from_sesno, to_sesno)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupRoomCheckPlan {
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
///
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
/// 先核验凭据再比较时间：跨代时没有持久化旧拓扑可供可靠差分，保守完整初始化；
/// 同代保留原窗口增量检查。含房库缺少水位不能当作「已检查」，即使已有全局完成记录。
pub(crate) fn plan_startup_room_check(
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
///
/// **不看 `watch_scope`**（2026-10-15 口径）：限定域只是增量监测的范围，不许限定房间的初始化——
/// `room_resident` 的源码钉 `room_files_never_consult_the_watch_scope` 说的同一条
/// （「房间是参照系，不是增量的一部分」）。此前这里按 `admits` 过滤（全被滤掉时才退回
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
///
/// 清边是全表删除（`clear_room_rebuild_edges_on` 那一笔把三张房间表整表清空），所以**凡是库上
/// 可能有房间边的库，都必须进这一趟的重算**。只拿 MDB 声明的 DESI 库号（`expected_dbnums`）
/// 会漏掉一批：副本库、只经读透注册过的库、别的会话生成过模型的库——它们的边被删掉以后再也
/// 没人补，`/health.room_build.alignment_debt.owed_outside_scope` 里会一直挂着，而清扫器
/// 只补 `owed_in_scope`（2026-11-17 实测）。
///
/// 五路来源各有不可替代性：
/// - `expected_dbnums`：MDB 声明的设计库，本次初始化枚举到的全集（哪怕库上一行都没有）；
/// - `resident_room_dbnums`：常驻参照模型此刻含房的库（面板来源在哪些文件里）；
/// - `registered`：`dbnum_watermark` 里有行的库 `(dbnum, db_type)`——凡初始化过的库都在这。
///   **Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）在这一路被剔掉**：它们没有模型半边
///   （`batch_worker::room_half_applies` 同一个判据），本来就没有房间边可算，拉进来只会让
///   根清单为空、整轮判失败（2026-11-17 现场 17 个 Meta 库）；
/// - `model_row_dbnums`：`inst_relate` / `tubi_relate` 里有行的库——「已经生成过模型」的持久证据，
///   不依赖声明也不依赖进程内投影；
/// - `previous_record_dbnums`：上一笔 `room_update_record` 记过的含房库，防止「边刚被清、模型行
///   也刚好被清」的库从账面上消失。
///
/// **不看 `watch_scope`**（与 [`startup_full_init_targets`] 同一条口径：限定域只是增量监测的范围）。
pub(crate) fn room_rebuild_targets(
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
                    crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type)
                        != crate::data_interface::initialization_phase::DataPhase::Meta
                })
                .map(|(dbnum, _)| *dbnum),
        )
        .chain(model_row_dbnums.iter().copied())
        .chain(previous_record_dbnums.iter().copied())
        .filter(|dbnum| *dbnum > 0)
        .collect()
}

/// 库上有模型行（`inst_relate` / `tubi_relate`）的 dbnum 清单。
///
/// 这是「这个库已经生成过模型」的持久证据：不读 MDB 声明、不读进程内投影，冷重启后照样有。
/// 「重新初始化房间模型」拿它兜住那些不在 MDB 声明里的库——否则全表清边之后它们的房间边
/// 永远补不回来（[`room_rebuild_targets`] 的注释里那一类）。
///
/// 两句 `GROUP BY` 各走 `idx_inst_relate_dbnum` / `idx_tubi_relate_dbnum`。只在重建入口跑一次，
/// 不进 `/health`。读失败返回 `Err`：调用方降级为「这一路不作数」并打日志，**不**静默当空集——
/// 空集会让那些库从目标清单里消失，正是这个函数要防的事。
pub(crate) async fn dbnums_with_model_rows() -> anyhow::Result<Vec<u32>> {
    dbnums_with_model_rows_on(&aios_core::SUL_DB).await
}

/// 同 [`dbnums_with_model_rows`]，读的是 `db`（隔离测试入口）。
///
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
///
/// 跳掉检查是限定域的本分，但记录不许替它说「已看过最新」：那一格保留上一笔记录里的会话号
/// （上一笔没有就写 `0`），下一个启动仍把它算成「欠一次增量检查」。`room_updated_at` 照旧推进，
/// 别的库照旧写当前水位。「不看，也不替它说已看过」（2026-10-15 口径）。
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
///
/// `unchecked`：这一轮**没看**的库（增量分支里被 `watch_scope` 跳过）——构造之后经
/// [`hold_unchecked_room_sesnos`] 把它们的会话号还原成上一笔记录的值，不推进。整库初始化与整库重建
/// 没有「没看」的库，传空集合与 `None`。
pub(crate) async fn refresh_room_update_record_with_model(
    model: &crate::fast_model::room_resident::ResidentRoomModel,
    unchecked: &BTreeSet<u32>,
    previous: Option<&crate::fast_model::room_resident::RoomUpdateRecord>,
) -> bool {
    let states = match crate::data_interface::dbnum_state::DbnumState::list_registered().await {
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
pub(crate) fn startup_room_fallback_targets(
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
/// false 直接传给启动收尾，禁止把跨库未完成项盖成最新记录。
pub(crate) async fn startup_room_update_after_foreign<F, Fut, L, LocalFut>(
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
/// - 空间树未就绪、反查失败或无细分增量时，完整 MDB 目标集合兜底，不只补定义所在库。
async fn apply_targeted_room_update_for_dbnum(
    dbnum: u32,
    outcome: &crate::fast_model::room_resident::StartupInitOutcome,
    window_delta: Option<&crate::fast_model::room_resident::PanelDelta>,
) -> bool {
    use crate::data_interface::room_reverse::ReverseLookup;
    use crate::fast_model::model_db_adapter::{
        PersistTarget, RootScope, frozen_room_calculator, recompute_dbnum_room_edges,
        render_panel_delta_statements, render_recalc_panel_topology_statements,
    };

    let effective_delta = outcome
        .panels
        .as_ref()
        .filter(|d| !d.is_empty())
        .or_else(|| window_delta.filter(|d| !d.is_empty()));

    if let Some(delta) = effective_delta {
        if let Ok(Some(rooms)) = frozen_room_calculator() {
            let state = crate::data_interface::dbnum_state::DbnumState::read(dbnum)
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
                    // chain: finish foreign libraries before panel deletes consume evidence.
                    let foreign_dbnums = affected.foreign.keys().copied().collect::<Vec<_>>();
                    return startup_room_update_after_foreign(
                        foreign_dbnums,
                        |dbnum| recompute_dbnum_room_edges_now(dbnum, "startup_alignment"),
                        || async {
                            let _task =
                                crate::data_interface::batch_worker::lock_dbnum_task(dbnum).await;
                            let current_state = crate::data_interface::dbnum_state::DbnumState::read(dbnum)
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
/// 1. 先核对初始化记录、当前参照代号和含房库水位：
///    记录缺失、跨代或水位缺失时执行完整初始化；不以时间戳替代模型对齐证明；
/// 2. 若已存在房间更新时间记录，则找出所有有房间的 `dbnum`（`ResidentRoomModel::room_dbnums` 并上上次记录的含房库），
///    用各含房 `dbnum` 的水位时间戳与房间更新时间记录做对比；
/// 3. 若某个含房 `dbnum` 的时间戳超过房间更新时间记录，则检查该 `dbnum` 更新窗口内的数据是否包含
///    房间相关数据（`PANE` / `FRMW` / `SBFR` / `CWALL` / `CFLOOR`），若有则按命中面板执行针对性房间增量更新；
/// 4. 所有含房 `dbnum` 检测（及按需增量更新）完成后，推进并持久化最新房间更新时间记录。
pub(crate) async fn check_and_init_rooms_at_startup(
    outcome: &crate::fast_model::room_resident::StartupInitOutcome,
) {
    // Spec 036 FR-033——启动唯一的新增分支：上一次房间重新初始化在库内清理提交之后没有成功收尾，库里的房间数据是残的，
    // 这一次启动接着把它做完（逐库清单换成与重新初始化相同的五路并集），做过就不再往下走。没有那样的回执时它只看一眼
    // 进程内的回执就回 `false`——不读库、不打日志——往下与原来逐句相同。放在判定之前而不是整库初始化那一臂里：
    // 房间更新记录已经写上、只差回执收尾的那种局面，判定会走「已是最新」，那一臂进不去。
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
    let states = match crate::data_interface::dbnum_state::DbnumState::list_registered().await {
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
                if !crate::data_interface::watch_scope::admits(dbnum) {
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
///
/// 串行化契约：进入前按库拿 [`batch_worker::lock_dbnum_task`]（清扫器在外面已经用
/// `try_lock_dbnum_task` 试过锁，走 [`recompute_dbnum_room_edges_now_locked`]），
/// 避免 `startup_alignment` / `startup_full_init` / `POST /rooms/rebuild` 与欠账清扫器
/// 或数据批次对同一个库并发重写房间边。
///
/// 这一轮在任务表里占一行 `room_rebuild`（计划 2026-10-24 W6）：此前它只在 stdout 有一句
/// 「整库房间重算完成」，增量记录页对启动对齐 / 「重新生成房间」一无所知。`trigger` 是谁叫的
/// （`startup_alignment` / `startup_full_init` / `rooms_rebuild`）；终态按「盖上对齐代号没有」定，
/// `result.detail` 是留底账本（[`note_recompute_attempt`]）里与 stderr 同文的那一句。
pub(crate) async fn recompute_dbnum_room_edges_now(dbnum: u32, trigger: &'static str) -> bool {
    let _task = crate::data_interface::batch_worker::lock_dbnum_task(dbnum).await;
    recompute_dbnum_room_edges_now_locked(dbnum, trigger).await
}

/// 与 [`recompute_dbnum_room_edges_now`] 同一条路（同一把按库的任务锁、任务表里同样的一行），只是把这个库的结果
/// 整份交回去，不只是成没成。「重新初始化房间模型」的回执逐库列的就是它（Spec 036 FR-023 / FR-041）。
pub(crate) async fn recompute_dbnum_room_edges_reporting(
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
pub(crate) struct LibraryRecomputeNumbers {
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
    fn note_report(&mut self, report: &crate::fast_model::model_db_adapter::RoomEdgeRecompute) {
        self.covered = report.covered_roots.len();
        self.relations = report.room_edges;
    }
}

/// 一个库这一轮重算的结果：重新初始化回执逐库列的一行；任务表 `room_rebuild` 那行的 `result` 也是这几格。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LibraryRoomRecompute {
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
/// 整库重算与欠账清扫定向重算共用这一个落库入口。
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
            crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored(dbnum);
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
/// （没有边要维护，忽略）。两半都保持 `candidates` 的顺序、去重。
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
/// 是这些链上已不在 T 上的那几级。链非空且每一级都还在 = 这条链是现行的，它的根本就不在根清单里（`model_type_scope`
/// 之外 / 历史遗留几何）——整库也不算它，忽略；链空（没取到）/ 有一级已不在 T 上（改过属主，链陈旧）= 说不了它现在归
/// 哪个根，仍卡住、调用方退整库。两半都保持 `stuck` 的顺序。返回 `(still_stuck, out_of_scope)`。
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
    use crate::fast_model::model_db_adapter::{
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
    // （欠账全在停放链上）就没有这一路。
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
/// 护栏——链能接通且没有重启前遗留的未记账 stray 代号时走 `Targeted`，否则退 `WholeLibrary`。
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
    let rooms = match crate::fast_model::model_db_adapter::frozen_room_calculator() {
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
    let state = match crate::data_interface::dbnum_state::DbnumState::read(dbnum).await {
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
    use crate::fast_model::model_db_adapter::{
        PersistTarget, RootScope, recompute_dbnum_room_edges,
    };
    let parked_before = crate::data_interface::room_reverse::pending(dbnum);
    let rooms = match crate::fast_model::model_db_adapter::frozen_room_calculator() {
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
    let state = match crate::data_interface::dbnum_state::DbnumState::read(dbnum).await {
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
        // E3D 工程文件的纯数据节点上文件侧枚举必败，持久清单是唯一拿得到的根集。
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
    // 空清单会让下面的覆盖面自证 `roots.iter().all(..)` 恒真、把没算的库盖成「已对齐到这一代」，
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
                // 并集清单（`library_target_roots`，issue #56）上的每一根都被这轮覆盖到——投影里的 + 回读库的。
                let covered: std::collections::HashSet<_> =
                    report.covered_roots.iter().copied().collect();
                roots.iter().all(|root| covered.contains(root))
            } =>
        {
            numbers.note_report(&report);
            // 整库算齐：盖章（`Aligned`）并把「按别代写过」的杂记清空，与 task_end 同一笔纪律。
            // UPSERT 不是 UPDATE（issue #57 副案）：期望集里的库在这台节点可能从没入库过
            // （纯数据节点不跑摄入），水位行不存在——UPDATE 对它静默空转，账面上「盖了章」、
            // 库里什么都没有，欠账永远还不掉（2026-10-17 副本库实测复现）。行缺就建行：
            // 整库零根算齐同样是「对齐到这一代」的真话，StateRow 全 Option 字段容忍稀疏行；
            // `dbnum` 字段必须一起写——登记表按行内 `dbnum` 列认库，光有 record id 的行会被
            // `states_from_rows` 滤掉、等于没注册（同一实测暴露的第二环）。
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

// ---------------------------------------------------------------------------
// 房间欠账清扫器（issue #153）
//
// 票面症状：房间的墙板在一个库（A）里改了，别的库（B）里成员的房间归属要等 B 下一次有任务才更新；
// B 没有新会话时，库上的旧房间边一直留着。
//
// 根因不是「发现不了」——两层证据今天都有：
//   * 电平型：A 的常驻重建让 `input_version` 变，**全 MDB** 每个库的 `model_room_generation`
//     都不再等于此刻常驻代号，每个库同时进入欠账态；
//   * 边沿型：A 的定向重算把 B 命中的元素连同祖先链停进 B 的停放槽（`room_reverse::park`）。
// 两层都只在「目标库有任务」时才被读（`parked_for_task` / `durable_alignment`）。B 没新会话 →
// 没任务 → 没人读 → 旧边留着。
//
// 所以缺的是**一个不依赖会话的驱动**：周期性地看「谁还欠着」，逐个补。这就是这个清扫器。
// ---------------------------------------------------------------------------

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
///
/// 一次面板变化最坏 N 个库同时欠账（N = 期望集大小）。每 tick 2 个 = 不把整机 CPU 占满，
/// 同时 29 库约 15 分钟收敛——足够把「陈旧」压到分钟级，又不至于和正常任务抢资源。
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
/// 若没有别的欠账库则下一拍可再试）；第 2 次起跳过 1 → 2 → 4 → 8 → 10 拍。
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
    ///
    /// 去重口径（仅针对 `debt_sweep` 来源，不改启动对齐与手工 `POST /rooms/rebuild`）：
    /// - 第一次失败写任务行；
    /// - 同一个库在同一个欠账状态且失败原因不变时，后续重算失败只累加计数与退避、不追新任务行；
    /// - 欠账状态或失败原因变化时，再写一行反映新状况；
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
/// 1. 清理已不再欠账的库的失败退避账；
/// 2. 按上一拍游标绕一圈排候选顺序；
/// 3. 退避冷却中或 `try_lock_dbnum_task` 拿不到的库跳过且**不占 `limit` 名额**；
/// 4. 真正动手重算的库计入 `limit`，游标推进到最后一个重算的库，任务表按连续同因失败去重。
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

    for &dbnum in &ordered {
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
    let continue_immediately = attempted > 0
        && ordered[processed..]
            .iter()
            .any(|dbnum| !cooling.contains_key(dbnum));

    SweepOutcome {
        skipped_reason: None,
        swept,
        continue_immediately,
    }
}

fn sweep_guard_skip_reason(paused: bool, edge_recompute_in_flight: bool) -> Option<&'static str> {
    if paused {
        return Some("队列处于暂停状态");
    }
    if edge_recompute_in_flight {
        return Some("整库房间重建在飞");
    }
    None
}

/// 一个 tick 做的事：取欠账名单 → 逐个库补 → 记下这一 tick 的结果。
///
/// 门（与既有各条同源，不新造判据）：
/// * 队列暂停或整库重建 `edge_recompute_in_flight` 时让位跳过；
/// * `collect_alignment_debt()` 回 `None` = 这一面不作数（开关关着 / 非落盘 / 常驻参照没装上），直接跳过；
/// * 单库的 `try_lock_dbnum_task` 拿不到 = 那个库有任务在飞，跳过它且不占每拍名额。
///
/// 单库失败不中断整轮：记进 `note_recompute_attempt`，按指数退避 + 轮转推进，连续同因失败不刷任务表。
/// 有跨库停放命中的库排在本拍最前，有模型行的库优先沿准入链走定向重算（#153 方案 S），链断或定不了时退整库。
async fn sweep_once() -> SweepOutcome {
    if let Some(reason) = sweep_guard_skip_reason(
        crate::data_interface::batch_scheduler::BatchScheduler::global().is_paused(),
        crate::fast_model::room_resident::progress().edge_recompute_in_flight,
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
    sweep_candidates_prioritized(
        &DEBT_SWEEP_STATE,
        crate::data_interface::task_registry::TaskRegistry::global(),
        &project,
        owed,
        limit,
        |dbnum| !crate::data_interface::room_reverse::pending(dbnum).is_empty(),
        recompute_dbnum_room_edges_for_debt_sweep,
    )
    .await
}

/// 一次 tick 的结果，给 `/health.room_build.debt_sweep.last_swept` 用。
///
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
/// 返回这一拍是否要求立即续扫（panic 时为 `false`，回到正常节拍）。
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

/// `/health.room_build.debt_sweep` 那一格。
pub(crate) fn debt_sweep_health() -> serde_json::Value {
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
    if tokio::runtime::Handle::try_current().is_ok() {
        ensure_debt_sweep_started();
    }
    DEBT_SWEEP_NOTIFY.notify_one();
}

/// 起清扫器（只起一次）。形状照 `native_runtime` 的 `OnceLock` 那套。
pub(crate) fn ensure_debt_sweep_started() {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| {
        tokio::spawn(async {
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
                immediate_followup =
                    run_sweep_tick_in(&LAST_SWEEP, &DEBT_SWEEP_STATE, sweep_once()).await;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::room_resident::PanelDelta;
    use e3d_model::ledger::{ChangeKind, LedgerEntry};

    /// 任务表 `room_rebuild` 那行的 `result` 就是回执逐库的那一行，再加 `status` 与 `trigger`
    /// （Spec 036 FR-022 / FR-023）。空根清单那一支照样带数：没盖章、带原因、有模型行、零根。
    #[test]
    fn room_rebuild_task_result_is_the_library_row_plus_status_and_trigger() {
        use crate::data_interface::task_registry::{
            TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState,
        };

        let registry = TaskRegistry::default();
        let done = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
            true,
            "整库重算完成并盖章：根 12、成员边 340".to_string(),
            LibraryRecomputeNumbers {
                has_model_rows: Some(true),
                roots: 12,
                covered: 12,
                relations: 340,
                elapsed_ms: 87,
            },
        );
        let unknown_plan = LibraryRoomRecomputeOutcome::whole_library_with_numbers(
            false,
            "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章"
                .to_string(),
            LibraryRecomputeNumbers {
                has_model_rows: Some(true),
                ..Default::default()
            },
        );
        record_room_rebuild_task(&registry, "P", 7997, "rooms_rebuild", &done);
        record_room_rebuild_task(&registry, "P", 8000, "rooms_rebuild", &unknown_plan);

        let rows = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50);
        let row = |dbnum: u32| {
            rows.iter()
                .find(|row| row.dbnum == Some(dbnum))
                .unwrap_or_else(|| panic!("task row for dbnum {dbnum}"))
        };
        assert_eq!(row(7997).state, TaskState::Succeeded);
        assert_eq!(
            row(7997).result,
            Some(serde_json::json!({
                "status": "success",
                "scope": "whole_library",
                "trigger": "rooms_rebuild",
                "dbnum": 7997,
                "stamped": true,
                "detail": "整库重算完成并盖章：根 12、成员边 340",
                "has_model_rows": true,
                "roots": 12,
                "covered": 12,
                "relations": 340,
                "elapsed_ms": 87,
            }))
        );
        assert_eq!(row(8000).state, TaskState::Failed);
        assert_eq!(
            row(8000).result,
            Some(serde_json::json!({
                "status": "failed",
                "scope": "whole_library",
                "trigger": "rooms_rebuild",
                "dbnum": 8000,
                "stamped": false,
                "detail": "库上有模型行，但文件侧与 pe 侧都折不出根清单（覆盖面未知），本轮不盖章",
                "has_model_rows": true,
                "roots": 0,
                "covered": 0,
                "relations": 0,
                "elapsed_ms": 0,
            }))
        );

        // 没走到「有没有模型行」那一步就停了的库：那一格是 null，不是 false。
        let early = LibraryRoomRecomputeOutcome {
            stamped: false,
            detail: "读不出水位行: timeout".to_string(),
            ..Default::default()
        };
        let row = serde_json::to_value(early.for_library(6920)).unwrap();
        assert!(row["has_model_rows"].is_null(), "{row}");
        assert_eq!(row["roots"], 0);
    }

    /// 源码钉（Spec 036 FR-023）：「有没有模型行」与「根数」在空根清单那一支返回之前就记下。
    ///
    /// 那一支是「库上有模型行、却不知道要算什么」——回执要把它列成「有模型、没重算到」。记数的两行若挨到那一支
    /// 后面，这个库就带着「不知道有没有模型行」悄悄掉出「有模型的库」的分母。两个 `Ok(report)` 分支各记一次
    /// 覆盖数与关系数：盖没盖章，写了多少都如实。
    #[test]
    fn the_empty_root_plan_branch_already_knows_the_library_has_model_rows() {
        let body = function_body(
            include_str!("room_recompute.rs"),
            "async fn recompute_dbnum_room_edges_now_inner(",
        );
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("执行体里找不到 `{needle}`"))
        };
        let unknown_plan = at("if roots.is_empty() && (has_projected || has_durable)");
        assert!(at("numbers.has_model_rows = Some(has_projected || has_rows);") < unknown_plan);
        assert!(at("numbers.has_model_rows = has_projected.then_some(true);") < unknown_plan);
        assert!(at("numbers.roots = roots.len();") < unknown_plan);
        assert_eq!(body.matches("numbers.note_report(&report);").count(), 2);
    }

    /// 「重新初始化房间模型」的逐库清单：五路来源各自都要贡献，去重后按库号升序。
    ///
    /// 只拿 MDB 声明（`expected_dbnums`）会漏掉「已经生成过模型、但不在声明里」的库——清边是全表删除，
    /// 那些库的边被删掉后再也没人补（2026-11-17 实测）。
    #[test]
    fn room_rebuild_targets_is_the_union_of_every_source_that_can_own_room_edges() {
        let expected = vec![8000u32, 8001];
        let resident: BTreeSet<u32> = [8001u32, 8002].into_iter().collect();
        let registered = vec![(8002u32, "DESI".to_string()), (8003u32, "DESI".to_string())];
        let model_rows = vec![8003u32, 9001];
        let previous = vec![9001u32, 9002];

        let targets =
            room_rebuild_targets(&expected, &resident, &registered, &model_rows, &previous);

        assert_eq!(
            targets.into_iter().collect::<Vec<u32>>(),
            vec![8000, 8001, 8002, 8003, 9001, 9002],
            "五路并集、去重、升序；集外库（9001 / 9002）必须在内"
        );
    }

    /// 每一路单独都能把库带进来——少任何一路，那一类库就会在清边之后永久失联。
    #[test]
    fn room_rebuild_targets_admits_each_source_on_its_own() {
        let empty: BTreeSet<u32> = BTreeSet::new();
        let only = |targets: BTreeSet<u32>, dbnum: u32| {
            assert_eq!(
                targets.into_iter().collect::<Vec<u32>>(),
                vec![dbnum],
                "这一路单独也要把库带进来"
            );
        };
        only(room_rebuild_targets(&[7001], &empty, &[], &[], &[]), 7001);
        only(
            room_rebuild_targets(&[], &BTreeSet::from([7002u32]), &[], &[], &[]),
            7002,
        );
        only(
            room_rebuild_targets(&[], &empty, &[(7003, "DESI".to_string())], &[], &[]),
            7003,
        );
        only(room_rebuild_targets(&[], &empty, &[], &[7004], &[]), 7004);
        only(room_rebuild_targets(&[], &empty, &[], &[], &[7005]), 7005);
    }

    /// 五路都空就是空集；`0` 不是合法库号，不许混进清单。
    #[test]
    fn room_rebuild_targets_drops_the_empty_and_invalid_dbnum() {
        let empty: BTreeSet<u32> = BTreeSet::new();
        assert!(room_rebuild_targets(&[], &empty, &[], &[], &[]).is_empty());
        assert_eq!(
            room_rebuild_targets(
                &[0, 7006],
                &BTreeSet::from([0u32]),
                &[(0, "DESI".to_string())],
                &[7006],
                &[0]
            )
            .into_iter()
            .collect::<Vec<u32>>(),
            vec![7006]
        );
    }

    /// Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边、也没有房间边，不许进重建清单。
    ///
    /// 2026-11-17 现场：29 个期望集之外另有 17 个库挂着欠账，全是 Meta 库。把它们拉进逐库重算，
    /// 根清单必为空 → 命中「空清单不盖章」的拦截 → 整轮 `all_ok` 永假、`room_update_record`
    /// 永远写不进去。这一格必须靠 `db_type` 剔掉，而不是靠根清单为空来兜。
    #[test]
    fn room_rebuild_targets_skips_meta_libraries_from_the_watermark_route() {
        let empty: BTreeSet<u32> = BTreeSet::new();
        let registered = vec![
            (5100u32, "DICT".to_string()),
            (8189, "MISC".to_string()),
            (8190, "COMM".to_string()),
            (8191, "SYST".to_string()),
            (9001, "GLB".to_string()),
            (8000, "DESI".to_string()),
        ];
        assert_eq!(
            room_rebuild_targets(&[], &empty, &registered, &[], &[])
                .into_iter()
                .collect::<Vec<u32>>(),
            vec![8000],
            "水位这一路只收有模型半边的库"
        );
        // 别的路点名 Meta 库时照样收（它们是真的有边/有记录，不该被这一格吞掉）。
        assert_eq!(
            room_rebuild_targets(&[8191], &empty, &registered, &[], &[])
                .into_iter()
                .collect::<Vec<u32>>(),
            vec![8000, 8191]
        );
    }

    /// 「已经生成过模型」的持久证据按库去重、两张表取并集、空库行（`dbnum = NONE`）不算。
    ///
    /// 这一路是「重新初始化房间模型」兜住集外库的唯一依据：它读错形状就等于那些库的边被
    /// 全表清掉后再也补不回来。
    #[tokio::test]
    async fn dbnums_with_model_rows_unions_both_tables_and_skips_empty_rows() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("isolated mem database");
        db.use_ns("room_recompute")
            .use_db("model_rows")
            .await
            .expect("fixture ns/db");
        db.query(
            "CREATE inst_relate:a SET dbnum = 8000; \
             CREATE inst_relate:b SET dbnum = 8000; \
             CREATE inst_relate:c SET dbnum = 8001; \
             CREATE inst_relate:empty SET dbnum = NONE; \
             CREATE tubi_relate:t SET dbnum = 8001; \
             CREATE tubi_relate:u SET dbnum = 9002;",
        )
        .await
        .expect("fixture transport")
        .check()
        .expect("fixture statements");

        let dbnums = dbnums_with_model_rows_on(&db)
            .await
            .expect("enumeration succeeds");
        assert_eq!(
            dbnums,
            vec![8000, 8001, 9002],
            "两张表取并集、按库去重、升序；dbnum 为 NONE 的行不算"
        );
    }

    /// 清扫器的两个旋钮：缺省 60 s / 2 库；覆盖值（含首尾空白）；非法值（0、负数、非数字、空串）退回缺省。
    ///
    /// 纯函数接收 `Option<&str>`，不在多线程 `cargo test` 里 `set_var` / `remove_var` 改进程环境变量。
    #[test]
    fn debt_sweep_knobs_default_and_override() {
        assert_eq!(
            debt_sweep_interval_from(None),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(debt_sweep_dbnums_per_tick_from(None), 2);

        assert_eq!(
            debt_sweep_interval_from(Some(" 15 ")),
            std::time::Duration::from_secs(15)
        );
        assert_eq!(debt_sweep_dbnums_per_tick_from(Some(" 5 ")), 5);

        // 0 与非数字都退回缺省：0 会让清扫器空转或一轮不干活，不能照抄。
        for bad in ["", "   ", "0", "-3", "abc"] {
            assert_eq!(
                debt_sweep_interval_from(Some(bad)),
                std::time::Duration::from_secs(60),
                "bad interval={bad:?}"
            );
            assert_eq!(
                debt_sweep_dbnums_per_tick_from(Some(bad)),
                2,
                "bad per_tick={bad:?}"
            );
        }
    }

    /// `debt_sweep_health()` 在没跑过时是「还没跑过」，不是「零欠账」——两者不能混。
    #[test]
    fn debt_sweep_health_reports_never_ran() {
        let health = debt_sweep_health();
        assert_eq!(health["in_flight"], serde_json::json!(false));
        assert_eq!(health["last_tick_at"], serde_json::Value::Null);
        assert_eq!(health["last_swept"], serde_json::json!([]));
        assert_eq!(health["skipped"], serde_json::json!("还没跑过"));
        assert_eq!(health["last_panic"], serde_json::Value::Null);
        assert_eq!(health["failures"], serde_json::json!({}));
    }

    /// 问题 1a：排在前面的库持续补不上时，轮转 + 退避保证后面的欠账好库下一拍就能被扫到。
    #[tokio::test]
    async fn debt_sweep_reaches_trailing_libraries_when_leading_ones_keep_failing() {
        use crate::data_interface::task_registry::TaskRegistry;

        let state = std::sync::Mutex::new(DebtSweepState::default());
        let registry = TaskRegistry::default();
        let mut owed = vec![
            (8880, "欠一次整库重算".to_string()),
            (8881, "欠一次整库重算".to_string()),
            (8882, "欠一次整库重算".to_string()),
            (8883, "欠一次整库重算".to_string()),
        ];

        // 第 1 拍（limit = 2）：尝试 8880、8881，两者持续失败。
        let tick1 = sweep_candidates_with(&state, &registry, "P", Some(owed.clone()), 2, |dbnum| async move {
            LibraryRoomRecomputeOutcome::whole_library(
                dbnum >= 8882,
                format!("dbnum={dbnum} 根清单取不出"),
            )
        })
        .await;
        let attempted1: Vec<u32> = tick1
            .swept
            .iter()
            .filter(|item| item["scope"] == "whole_library")
            .map(|item| item["dbnum"].as_u64().unwrap() as u32)
            .collect();
        assert_eq!(attempted1, vec![8880, 8881]);

        // 第 2 拍（limit = 2）：8880、8881 仍排在欠账名单最前面，但因轮转游标（指在 8881）且处于退避期，
        // 8882、8883 立刻轮到并补齐。
        let tick2 = sweep_candidates_with(&state, &registry, "P", Some(owed.clone()), 2, |dbnum| async move {
            LibraryRoomRecomputeOutcome::whole_library(
                dbnum >= 8882,
                if dbnum >= 8882 {
                    "整库重算完成并盖章".to_string()
                } else {
                    format!("dbnum={dbnum} 根清单取不出")
                },
            )
        })
        .await;
        let attempted2: Vec<(u32, String)> = tick2
            .swept
            .iter()
            .filter(|item| item["scope"] == "whole_library")
            .map(|item| {
                (
                    item["dbnum"].as_u64().unwrap() as u32,
                    item["verdict"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            attempted2,
            vec![(8882, "盖上了".to_string()), (8883, "盖上了".to_string()),],
            "前排坏库不得饿死后排好库: {:?}",
            tick2.swept
        );

        // 8882、8883 已盖章退场，再跑一拍验证 8880、8881 退避到期（1 拍冷却已过）后仍会重试，不是永久放弃。
        owed.retain(|(dbnum, _)| *dbnum < 8882);
        let tick3 = sweep_candidates_with(&state, &registry, "P", Some(owed), 2, |dbnum| async move {
            LibraryRoomRecomputeOutcome::whole_library(
                false,
                format!("dbnum={dbnum} 根清单取不出"),
            )
        })
        .await;
        let attempted3: Vec<u32> = tick3
            .swept
            .iter()
            .filter(|item| item["scope"] == "whole_library")
            .map(|item| item["dbnum"].as_u64().unwrap() as u32)
            .collect();
        assert_eq!(attempted3, vec![8880, 8881], "退避到期后坏库照常重试");
    }

    /// 问题 1b：有任务在飞（`try_lock_dbnum_task` 拿不到）被跳过的库不占每拍的 `limit` 名额。
    #[tokio::test]
    async fn debt_sweep_skipped_in_flight_libraries_do_not_consume_tick_limit() {
        use crate::data_interface::task_registry::TaskRegistry;

        let _held_a = crate::data_interface::batch_worker::lock_dbnum_task(8884).await;
        let _held_b = crate::data_interface::batch_worker::lock_dbnum_task(8885).await;

        let state = std::sync::Mutex::new(DebtSweepState::default());
        let registry = TaskRegistry::default();
        let owed = vec![
            (8884, "欠一次".to_string()),
            (8885, "欠一次".to_string()),
            (8890, "欠一次".to_string()),
            (8891, "欠一次".to_string()),
            (8892, "欠一次".to_string()),
        ];

        let outcome = sweep_candidates_with(&state, &registry, "P", Some(owed), 2, |_dbnum| async {
            LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章".to_string())
        })
        .await;

        let skipped: Vec<u32> = outcome
            .swept
            .iter()
            .filter(|item| item["scope"] == "skipped")
            .map(|item| item["dbnum"].as_u64().unwrap() as u32)
            .collect();
        let whole_lib: Vec<u32> = outcome
            .swept
            .iter()
            .filter(|item| item["scope"] == "whole_library")
            .map(|item| item["dbnum"].as_u64().unwrap() as u32)
            .collect();
        assert_eq!(skipped, vec![8884, 8885], "被锁住的库记 skipped");
        assert_eq!(
            whole_lib,
            vec![8890, 8891],
            "跳过的库不占名额，真正重算满 2 个才停"
        );
    }

    /// 问题 2：持续同因失败不刷爆任务表——只在首次失败、原因/欠账状态变化、或恢复成功时写任务行，
    /// 同时失败次数与退避状态如实反映在 health 的 `failures` 里。
    #[tokio::test]
    async fn debt_sweep_deduplicates_repeated_identical_failures_in_task_registry_and_exposes_health()
     {
        use crate::data_interface::task_registry::{
            TASK_KIND_ROOM_REBUILD, TaskRegistry, TaskState,
        };

        let state = std::sync::Mutex::new(DebtSweepState::default());
        let registry = TaskRegistry::default();
        let book = std::sync::Mutex::new(default_debt_sweep_book());

        // 拍 1：首次失败 -> 写 1 条失败任务行，首次失败仅轮转不额外跳过拍（remaining = 0）。
        run_sweep_tick_in(
            &book,
            &state,
            sweep_candidates_with(
                &state,
                &registry,
                "P",
                Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                2,
                |_| async {
                    LibraryRoomRecomputeOutcome::whole_library(
                        false,
                        "读不出水位行: timeout".to_string(),
                    )
                },
            ),
        )
        .await;
        assert_eq!(
            registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
            1
        );
        {
            let snap = book.lock().unwrap().clone();
            assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 1);
            assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 0);
        }

        // 拍 2：再次尝试仍是同一欠账+同一失败原因 -> 不新增任务行，失败次数涨到 2，接下来跳过 1 拍（拍 3 冷却）。
        run_sweep_tick_in(
            &book,
            &state,
            sweep_candidates_with(
                &state,
                &registry,
                "P",
                Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                2,
                |_| async {
                    LibraryRoomRecomputeOutcome::whole_library(
                        false,
                        "读不出水位行: timeout".to_string(),
                    )
                },
            ),
        )
        .await;
        assert_eq!(
            registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
            1,
            "同一欠账状态下同样原因连续失败不得重复写任务行"
        );
        {
            let snap = book.lock().unwrap().clone();
            assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 2);
            assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 1);
        }

        // 拍 3 跳过冷却，拍 4 到期重试且失败原因变了 -> 写第 2 条失败任务行，失败次数涨到 3，接下来跳过 2 拍（拍 5、6）。
        for _ in 0..2 {
            run_sweep_tick_in(
                &book,
                &state,
                sweep_candidates_with(
                    &state,
                    &registry,
                    "P",
                    Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                    2,
                    |_| async {
                        LibraryRoomRecomputeOutcome::whole_library(
                            false,
                            "根清单取不出: missing file".to_string(),
                        )
                    },
                ),
            )
            .await;
        }
        assert_eq!(
            registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50).len(),
            2,
            "失败原因变化时要补记一条新任务行"
        );
        {
            let snap = book.lock().unwrap().clone();
            assert_eq!(snap["failures"]["6920"]["consecutive_failures"], 3);
            assert_eq!(snap["failures"]["6920"]["backoff_remaining_ticks"], 2);
        }

        // 拍 5、6 跳过冷却，拍 7 重试恢复成功 -> 写第 3 条（成功）任务行，且清空 failures 账。
        for _ in 0..3 {
            run_sweep_tick_in(
                &book,
                &state,
                sweep_candidates_with(
                    &state,
                    &registry,
                    "P",
                    Some(vec![(6920, "代号 g0 ≠ g1".to_string())]),
                    2,
                    |_| async {
                        LibraryRoomRecomputeOutcome::whole_library(
                            true,
                            "整库重算完成并盖章：根 3、成员边 5".to_string(),
                        )
                    },
                ),
            )
            .await;
        }
        let rows = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 50);
        assert_eq!(rows.len(), 3, "恢复成功时写成功任务行");
        assert_eq!(rows[0].state, TaskState::Succeeded);
        let snap = book.lock().unwrap().clone();
        assert_eq!(
            snap["failures"],
            serde_json::json!({}),
            "恢复后失败退避账清零"
        );
    }

    /// 问题 3：单拍 panic 后 `in_flight` 由守卫复位成 `false`，留痕进 health，且下一拍照常执行。
    #[tokio::test]
    async fn debt_sweep_recovers_after_single_tick_panic_and_resets_in_flight() {
        use crate::data_interface::task_registry::TaskRegistry;

        let book = std::sync::Mutex::new(default_debt_sweep_book());
        let state = std::sync::Mutex::new(DebtSweepState::default());
        let registry = TaskRegistry::default();

        // 第一拍在异步体内先确认 in_flight 已被守卫置为 true，随后触发 panic。
        run_sweep_tick_in(&book, &state, async {
            assert_eq!(
                book.lock().unwrap()["in_flight"],
                serde_json::json!(true),
                "进入单拍时守卫应立起 in_flight"
            );
            panic!("模拟单拍意外炸掉");
        })
        .await;

        let after_panic = book.lock().unwrap().clone();
        assert_eq!(
            after_panic["in_flight"],
            serde_json::json!(false),
            "panic 展开后守卫必须复位 in_flight"
        );
        assert!(
            after_panic["skipped"]
                .as_str()
                .is_some_and(|s| s.contains("模拟单拍意外炸掉")),
            "skipped 留痕: {after_panic}"
        );
        assert_eq!(
            after_panic["last_panic"]["message"],
            serde_json::json!("模拟单拍意外炸掉")
        );

        // 第二拍照常继续补账，last_swept 正常更新，last_panic 历史留痕保留备查。
        run_sweep_tick_in(
            &book,
            &state,
            sweep_candidates_with(
                &state,
                &registry,
                "P",
                Some(vec![(6921, "欠一次".to_string())]),
                2,
                |_| async {
                    LibraryRoomRecomputeOutcome::whole_library(
                        true,
                        "整库重算完成并盖章".to_string(),
                    )
                },
            ),
        )
        .await;

        let after_next = book.lock().unwrap().clone();
        assert_eq!(after_next["in_flight"], serde_json::json!(false));
        assert_eq!(after_next["skipped"], serde_json::Value::Null);
        assert_eq!(
            after_next["last_swept"][0]["dbnum"],
            serde_json::json!(6921)
        );
        assert_eq!(
            after_next["last_swept"][0]["verdict"],
            serde_json::json!("盖上了")
        );
        assert_eq!(
            after_next["last_panic"]["message"],
            serde_json::json!("模拟单拍意外炸掉"),
            "曾发生过的 panic 在 last_panic 留痕不静默抹掉"
        );
    }

    /// 顺手第 1 项与第 4 项：共用欠账评估纯函数行为一致，且整库重算入口统一串行拿 `lock_dbnum_task`。
    #[test]
    fn evaluate_alignment_debt_splits_scope_and_recompute_locks_dbnum_task() {
        use crate::data_interface::dbnum_state::DbnumState;

        let snapshot = evaluate_alignment_debt(
            "gen-now",
            Some(BTreeSet::from([7001, 7002, 7003])),
            vec![
                // 已对齐：不欠
                DbnumState {
                    dbnum: 7001,
                    model_room_generation: Some("gen-now".into()),
                    ..Default::default()
                },
                // 代号旧：期望集内欠
                DbnumState {
                    dbnum: 7002,
                    model_room_generation: Some("gen-old".into()),
                    ..Default::default()
                },
                // 期望集外代号旧：进 outside_scope
                DbnumState {
                    dbnum: 7999,
                    model_room_generation: Some("gen-old".into()),
                    ..Default::default()
                },
            ],
            |_| Vec::new(),
        );
        // 7003 在期望集内且缺水位行，也必须被点进 owed_in_scope。
        let in_scope: Vec<u32> = snapshot.owed_in_scope.iter().map(|d| d.dbnum).collect();
        let outside: Vec<u32> = snapshot
            .owed_outside_scope
            .iter()
            .map(|d| d.dbnum)
            .collect();
        assert_eq!(in_scope, vec![7002, 7003]);
        assert_eq!(outside, vec![7999]);

        let source = include_str!("room_recompute.rs");
        let entry_body = function_body(
            source,
            "pub(crate) async fn recompute_dbnum_room_edges_now(",
        );
        assert!(
            entry_body.contains("lock_dbnum_task(dbnum).await"),
            "startup_alignment / startup_full_init / rooms_rebuild 共用的整库重算入口必须持库任务锁: {entry_body}"
        );
        let targeted_startup = source
            .split_once("async fn apply_targeted_room_update_for_dbnum(")
            .expect("startup targeted updater")
            .1
            .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
            .expect("end of startup targeted updater")
            .0;
        let lock_pos = targeted_startup
            .find("lock_dbnum_task(dbnum).await")
            .expect("启动针对性房间增量写本库前也要持库任务锁");
        let write_pos = targeted_startup
            .find("recompute_dbnum_room_edges(")
            .expect("targeted write");
        assert!(lock_pos < write_pos);
    }

    /// Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边、也没有房间边：不许被点名欠账。
    ///
    /// 2026-11-17 现场：29 个期望集之外还挂着 17 个库，全是 DICT / MISC / COMM / SYST，
    /// `owed_outside_scope` 被这些假欠账占满，真正欠账的设计库看不出来。
    #[test]
    fn evaluate_alignment_debt_never_owes_for_meta_libraries() {
        use crate::data_interface::dbnum_state::DbnumState;

        let meta = |dbnum: u32, db_type: &str| DbnumState {
            dbnum,
            db_type: db_type.to_string(),
            model_room_generation: None,
            ..Default::default()
        };
        let snapshot = evaluate_alignment_debt(
            "gen-now",
            Some(BTreeSet::from([8000])),
            vec![
                meta(5100, "DICT"),
                meta(8189, "MISC"),
                meta(8190, "COMM"),
                meta(8191, "SYST"),
                // 设计库代号旧：照常欠
                DbnumState {
                    dbnum: 8000,
                    db_type: "DESI".into(),
                    model_room_generation: Some("gen-old".into()),
                    ..Default::default()
                },
            ],
            |_| Vec::new(),
        );
        let in_scope: Vec<u32> = snapshot.owed_in_scope.iter().map(|d| d.dbnum).collect();
        let outside: Vec<u32> = snapshot
            .owed_outside_scope
            .iter()
            .map(|d| d.dbnum)
            .collect();
        assert_eq!(in_scope, vec![8000], "设计库照常点名");
        assert!(
            outside.is_empty(),
            "Meta 库没有房间边可算，不许进欠账名单: {outside:?}"
        );
    }

    #[test]
    fn debt_sweep_guards_skip_when_paused_or_edge_recompute_in_flight() {
        assert_eq!(sweep_guard_skip_reason(false, false), None);
        assert_eq!(
            sweep_guard_skip_reason(true, false),
            Some("队列处于暂停状态")
        );
        assert_eq!(
            sweep_guard_skip_reason(false, true),
            Some("整库房间重建在飞")
        );
        assert_eq!(
            sweep_guard_skip_reason(true, true),
            Some("队列处于暂停状态")
        );
        // 在未装常驻模型的纯单测进程内调用不会污染 LAST_SWEEP。
        trigger_immediate_debt_sweep();
        assert_eq!(
            debt_sweep_health()["skipped"],
            serde_json::json!("还没跑过")
        );
    }

    #[tokio::test]
    async fn debt_sweep_prioritizes_parked_hits_and_continues_while_candidates_remain() {
        use crate::data_interface::task_registry::TaskRegistry;

        let registry = TaskRegistry::default();
        // dbnum 段与 `debt_sweep_skipped_in_flight_libraries_do_not_consume_tick_limit`（8884/8885/
        // 8890–8892）错开：两条测试并行跑时都会对库加 `try_lock_dbnum_task`，共用一个库号就会
        // 互相把对方当成「有任务在飞」而跳过（2026-11-17 实测）。
        let owed: Vec<(u32, String)> = [8900, 8901, 8902, 8903]
            .into_iter()
            .map(|dbnum| (dbnum, "欠一次整库重算".to_string()))
            .collect();

        // 8903 有跨库停放命中：排到本拍最前；名额用满后还有未冷却候选 → 立即续扫。
        let state = std::sync::Mutex::new(DebtSweepState::default());
        let tick = sweep_candidates_prioritized(
            &state,
            &registry,
            "P",
            Some(owed.clone()),
            2,
            |dbnum| dbnum == 8903,
            |dbnum| async move {
                LibraryRoomRecomputeOutcome::whole_library(
                    false,
                    format!("dbnum={dbnum} 根清单取不出"),
                )
            },
        )
        .await;
        let attempted: Vec<u32> = tick
            .swept
            .iter()
            .filter(|item| item["scope"] == "whole_library")
            .map(|item| item["dbnum"].as_u64().unwrap() as u32)
            .collect();
        assert_eq!(attempted, vec![8903, 8900]);
        assert!(tick.continue_immediately);

        // 名单一拍扫完：没有剩余候选，不立即空转。
        let state = std::sync::Mutex::new(DebtSweepState::default());
        let tick = sweep_candidates_prioritized(
            &state,
            &registry,
            "P",
            Some(owed[..2].to_vec()),
            2,
            |_| false,
            |_dbnum| async {
                LibraryRoomRecomputeOutcome::whole_library(true, "整库重算完成并盖章".to_string())
            },
        )
        .await;
        assert!(!tick.continue_immediately);
    }

    /// 方案 S（issue #153）：清扫器准入纯函数复用 `scope_for_task`（停放优先、换代段次之、ACK 过期点名）
    /// 与 `unaccounted_stray_generations` 护栏（重启前未记账 stray 代号退整库）。
    #[test]
    fn debt_sweep_plans_targeted_from_parked_and_swaps_and_falls_back_on_broken_chain_or_unaccounted_stray()
    {
        let swap_g1_g2 = PanelSwap {
            from_generation: "g1".to_string(),
            to_generation: "g2".to_string(),
            panels: moved_panel(),
        };
        let parked_g1_g2 = parked("g1", "g2", 7998, &[40600]);
        let alignment = DurableAlignment {
            library: Some("g1".to_string()),
            resident: "g2".to_string(),
            stray: Vec::new(),
            stray_written_here: Vec::new(),
        };

        // 停放段与换代段同在时停放优先（免重复反查）。
        match plan_debt_sweep_scope(&alignment, &[swap_g1_g2.clone()], &[parked_g1_g2.clone()], &[])
        {
            RoomRecomputeScope::Targeted {
                swaps,
                parked,
                stale_roots,
                generation,
            } => {
                assert!(swaps.is_empty(), "同两代停放段优先于换代段");
                assert_eq!(parked.len(), 1);
                assert!(stale_roots.is_empty());
                assert_eq!(generation, "g2");
            }
            other => panic!("有停放段应走 Targeted: {other:?}"),
        }

        // 无停放段但换代段账本接得通 → 走换代段定向（典型：未被命中的其它已建库）。
        match plan_debt_sweep_scope(&alignment, &[swap_g1_g2.clone()], &[], &[]) {
            RoomRecomputeScope::Targeted {
                swaps,
                parked,
                generation,
                ..
            } => {
                assert_eq!(swaps.len(), 1);
                assert!(parked.is_empty());
                assert_eq!(generation, "g2");
            }
            other => panic!("账本接得通应走 Targeted: {other:?}"),
        }

        // 重启后账本与停放槽全空 → 退整库。
        assert_eq!(
            plan_debt_sweep_scope(&alignment, &[], &[], &[]),
            RoomRecomputeScope::WholeLibrary
        );

        // 重启前遗留的未记账 stray 代号（既不在链上、也不是本进程写的）→ 退整库。
        let stray_alignment = DurableAlignment {
            library: Some("g1".to_string()),
            resident: "g2".to_string(),
            stray: vec!["g-pre-restart".to_string()],
            stray_written_here: Vec::new(),
        };
        assert_eq!(
            plan_debt_sweep_scope(&stray_alignment, &[swap_g1_g2], &[parked_g1_g2], &[]),
            RoomRecomputeScope::WholeLibrary
        );
    }

    /// 方案 S（issue #153）：清扫器定向结果在 `/health.room_build.debt_sweep.last_swept` 报
    /// `scope: "targeted"`、重算根数与耗时，在任务表 `room_rebuild` 记 `scope: "dbnum_targeted"`。
    #[tokio::test]
    async fn debt_sweep_records_targeted_scope_roots_and_task_payload() {
        use crate::data_interface::task_registry::{TASK_KIND_ROOM_REBUILD, TaskRegistry};

        let state = std::sync::Mutex::new(DebtSweepState::default());
        let registry = TaskRegistry::default();
        let owed = vec![(8910, "代号 g1 ≠ g2".to_string())];

        let outcome = sweep_candidates_prioritized(
            &state,
            &registry,
            "P",
            Some(owed),
            2,
            |dbnum| dbnum == 8910,
            |_dbnum| async {
                LibraryRoomRecomputeOutcome::targeted(
                    true,
                    "定向重算完成并盖章：根 1/1、成员边 0，耗时 12ms".to_string(),
                    Some(1),
                    Some(12),
                )
            },
        )
        .await;

        assert_eq!(outcome.swept.len(), 1);
        assert_eq!(outcome.swept[0]["dbnum"], serde_json::json!(8910));
        assert_eq!(outcome.swept[0]["scope"], serde_json::json!("targeted"));
        assert_eq!(outcome.swept[0]["recomputed_roots"], serde_json::json!(1));
        assert_eq!(outcome.swept[0]["elapsed_ms"], serde_json::json!(12));
        assert_eq!(outcome.swept[0]["verdict"], serde_json::json!("盖上了"));

        let tasks = registry.list(None, Some(TASK_KIND_ROOM_REBUILD), 10);
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            tasks[0].detail.as_ref().and_then(|d| d.get("scope")),
            Some(&serde_json::json!("dbnum_targeted"))
        );
        assert_eq!(
            tasks[0]
                .result
                .as_ref()
                .and_then(|r| r.get("scope")),
            Some(&serde_json::json!("targeted"))
        );
    }

    /// 方案 S 源码钉（issue #153）：`sweep_once` 走 `recompute_dbnum_room_edges_for_debt_sweep`；
    /// 该入口先按 `plan_debt_sweep_scope` 判准入，定向走共享的 `recompute_targeted_for_library`，
    /// 成功盖章后只清消费过的停放段（`clear_consumed`），定不了退 `recompute_dbnum_room_edges_untracked`。
    #[test]
    fn debt_sweep_targeted_execution_shares_core_and_clears_only_consumed_parked_after_stamp() {
        let source = include_str!("room_recompute.rs");
        let sweep = function_body(source, "async fn sweep_once() -> SweepOutcome {");
        assert!(
            sweep.contains("recompute_dbnum_room_edges_for_debt_sweep"),
            "sweep_once 必须接入方案 S 的定向优先执行体: {sweep}"
        );
        let body = function_body(
            source,
            "async fn recompute_dbnum_room_edges_for_debt_sweep(dbnum: u32) -> LibraryRoomRecomputeOutcome {",
        );
        let plan = body
            .find("plan_debt_sweep_scope(&alignment, &swaps, &parked, &acked)")
            .expect("先按共用准入纯函数判范围");
        let targeted = body
            .find("recompute_targeted_for_library(")
            .expect("定向调用共享核心");
        let stamp = body
            .find("stamp_dbnum_room_generation(dbnum, &generation, \"定向\")")
            .expect("定向成功后盖章");
        let clear = body
            .find("room_reverse::clear_consumed(dbnum, &used_parked)")
            .expect("盖章后只清消费过的停放段");
        let fallback = body
            .find("TargetedRecomputeOutcome::FallbackToWholeLibrary")
            .expect("定不了退整库分支");
        assert!(
            plan < targeted && targeted < stamp && stamp < clear && clear < fallback,
            "准入 → 定向核心 → 盖章 → 只清消费过的停放段 → 定不了退整库，顺序不能乱: {body}"
        );
        assert!(
            body[fallback..].contains("recompute_dbnum_room_edges_untracked(dbnum)"),
            "FallbackToWholeLibrary 必须退整库兜底"
        );
        assert!(
            !body.contains("room_reverse::clear("),
            "定向路径不许整槽清停放物（并发新停进来的要留着）"
        );
    }

    fn entry(noun: &str, kind: ChangeKind, id: u32) -> LedgerEntry {
        LedgerEntry {
            refno: RefNo::new(24383, id),
            noun: noun.into(),
            kind,
            detail: String::new(),
            preempted_by: None,
            placement_changed: false,
        }
    }

    /// 房间定义族任一 noun、任一种改动都触发；别的 noun 不触发；读不出的条目不算。
    #[test]
    fn a_change_to_any_room_definition_noun_triggers_and_nothing_else_does() {
        assert!(room_definition_change(&[]).is_none());
        assert!(
            room_definition_change(&[
                entry("BRAN", ChangeKind::AttributesModified, 1),
                entry("EQUI", ChangeKind::Reparented, 2),
                entry("ZONE", ChangeKind::MembersChanged, 3),
            ])
            .is_none(),
            "构件 / 容器变了是逐根路径的事，不是房间定义"
        );
        assert!(
            room_definition_change(&[entry("?", ChangeKind::Unresolved, 4)]).is_none(),
            "连是什么都读不出的条目不算"
        );
        for (noun, kind) in [
            ("PANE", ChangeKind::AttributesModified),
            ("pane", ChangeKind::Created),
            ("FRMW", ChangeKind::AttributesModified),
            ("SBFR", ChangeKind::Reparented),
            ("CWALL", ChangeKind::MembersChanged),
            ("CFLOOR", ChangeKind::Deleted),
        ] {
            let reason = room_definition_change(&[
                entry("BRAN", ChangeKind::AttributesModified, 1),
                entry(noun, kind, 7),
            ])
            .unwrap_or_else(|| panic!("{noun} {kind:?} 必须触发"));
            assert!(
                reason.contains(&noun.to_ascii_uppercase()) && reason.contains("24383/7"),
                "{reason}"
            );
        }
    }

    /// 原因点名前 5 个，多了说总数。
    #[test]
    fn the_reason_names_a_bounded_sample() {
        let entries: Vec<_> = (0..8)
            .map(|id| entry("PANE", ChangeKind::AttributesModified, id))
            .collect();
        let reason = room_definition_change(&entries).unwrap();
        assert!(
            reason.starts_with("8 个房间定义族元素变了，例如 "),
            "{reason}"
        );
        assert_eq!(reason.matches("PANE 24383/").count(), 5, "{reason}");
    }

    /// 工作项：`RoomOnly`，目标是库不是根，一窗一条（同键去重）。
    #[test]
    fn the_room_only_item_targets_the_library_not_a_root() {
        let item = room_only_work_item(7997, "DESI", 163);
        assert_eq!(item.action, ModelWorkAction::RoomOnly);
        assert_eq!(item.target_refno, "dbnum=7997");
        assert_eq!((item.dbnum, item.source_end_sesno), (7997, 163));
        assert!(item.noun.is_empty());
        assert!(
            !item.action.is_room_recalc(),
            "它要随 side_actions 交给任务，不能被 `is_room_recalc` 那道旧过滤拦下"
        );
    }

    /// 源码钉（d-819 / ADR-073 D13 / 源码钉 17）：接线的三处各在其位——规划器从账本判房间定义族并排
    /// `RoomOnly`；执行体把「要不要」交出去；收尾段在**刷盘之后、收尾之前**、`flush.all_acked()` 门内跑，
    /// 跑不齐就扣 `all_roots_ok`。
    /// 从 `start` 起到第一行只有 `}` 的地方（LF / CRLF 都认）。
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("function start").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("function end");
        &body[..end]
    }

    #[test]
    fn the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end() {
        let body = function_body(
            include_str!("window_root_plan.rs"),
            "pub(crate) async fn build_model_update_plan_from_window(",
        );
        assert!(
            body.contains("room_definition_change_excluding_cache_stamps(")
                && body.contains("sources.plan.ledger.entries()")
                && body.contains("&sources.cache_stamp_refnos"),
            "规划器从本窗账本判房间定义族（过滤纯缓存戳属性）: {body}"
        );
        assert!(body.contains("room_only_work_item("), "排 RoomOnly 工作项");

        let worker = include_str!("batch_worker.rs");
        let executor = worker
            .split_once("async fn execute_frozen_batch_body(")
            .expect("执行体")
            .1
            .split_once("fn batch_regen_is_allowed(")
            .expect("执行体边界")
            .0;
        assert!(
            executor.contains("room_recompute::request_for_task("),
            "执行体把「要不要整库重算」交出去: {executor}"
        );
        // 第三条触发（电平型）：两个执行体都在开工前对齐**之后**、冻好本任务的计算器之后读库上那一格、喂给
        // `request_for_task`。顺序要紧——对齐之前读到的常驻代号是上一代，比对会白点一次（或漏点一次）；常驻代号
        // 从冻好的那台取（`rooms.generation()`，H1 2026-09-19），不另读生命周期——准入链的终点与收尾定向重算用的
        // 计算器必须是同一台。
        for (label, body) in [
            ("批次执行体", executor),
            (
                "ModelOnly 执行体",
                function_body(worker, "async fn execute_model_only_body("),
            ),
        ] {
            let refresh = body
                .find("refresh_room_reference_before_task(job.dbnum)")
                .unwrap_or_else(|| panic!("{label}: 开工前对齐"));
            let frozen = body
                .find("TaskRoomCalculator::freeze()")
                .unwrap_or_else(|| panic!("{label}: 一任务一台，对齐之后冻一次"));
            let owed = body
                .find("room_recompute::durable_alignment(job.dbnum, rooms.generation())")
                .unwrap_or_else(|| {
                    panic!("{label}: 要拿本任务冻的计算器代号读库上的整库对齐代号（第三条触发 / 定向准入）: {body}")
                });
            let parked = body
                .find("room_recompute::parked_for_task(job.dbnum, alignment.as_ref())")
                .unwrap_or_else(|| panic!("{label}: 停放链（U3 b 档）按库上那一格取: {body}"));
            let swaps = body
                .find("room_recompute::swaps_for_task(alignment.as_ref())")
                .unwrap_or_else(|| panic!("{label}: 换代段账本（M1）按库上那一格取: {body}"));
            // F3（2026-09-19）：投影里本库每一根 ACK 的房间代号也在读过库上那一格之后取、喂给 `request_for_task`——
            // 库上已与常驻同代时代号不等的根就是欠账本身（空段定向），链接得通时代号不在链上的根一并点名。
            let acked = body
                .find("room_recompute::acked_roots_for_task(job.dbnum, alignment.as_ref())")
                .unwrap_or_else(|| {
                    panic!("{label}: 投影里 ACK 的房间代号（F3）按库上那一格取: {body}")
                });
            let request = body
                .find("room_recompute::request_for_task(")
                .unwrap_or_else(|| panic!("{label}: request_for_task"));
            assert!(
                refresh < frozen
                    && frozen < owed
                    && owed < parked
                    && parked < swaps
                    && swaps < acked
                    && acked < request,
                "{label}: 对齐 → 冻计算器 → 读库上那一格 → 取停放链 → 取账本 → 取 ACK 代号 → 合成触发，顺序不能乱"
            );
            assert!(
                body.contains("alignment.as_ref(),")
                    && body.contains("&swaps,")
                    && body.contains("&parked,")
                    && body.contains("&acked,"),
                "{label}: 库上那一格、账本段、停放链与 ACK 代号要真的传进 request_for_task（三条触发、定向准入与 F3 点名都从它出发）: {body}"
            );
            assert!(
                body.contains("room_calculator: rooms.frozen().cloned(),"),
                "{label}: 冻的那台随回执交给收尾段，定向重算复用它（H1）: {body}"
            );
            assert!(
                !body.contains("resident_room_generation()"),
                "{label}: 常驻代号只从冻好的那台取，不另读生命周期（H1）"
            );
        }
        // ModelOnly 执行体同样：启动追平窗口与稳态窗口共用同一条规划入口，`RoomOnly` 工作项随
        // `side_actions` 进来，这里此前硬编码 `room_recompute: None`，停机期间的 PANE 改动被静默吃掉。
        let model_only = function_body(worker, "async fn execute_model_only_body(");
        assert!(
            model_only.contains("room_recompute::request_for_task(")
                && model_only.contains("Some(&room_reference)"),
            "ModelOnly 执行体也要把「要不要整库重算」交出去（三条触发都带上）: {model_only}"
        );
        // 规划失败的早退（模型半边没跑）仍是 `None`；跑完的那一份回执必须接住上面那句的结果。
        assert_eq!(
            model_only.matches("room_recompute: None").count(),
            1,
            "只有规划失败的早退才硬编码不重算: {model_only}"
        );
        assert!(
            model_only.contains("whole_library_model_only(job)"),
            "整库重排（起点 0）每一根都刚算过，不再空转一遍: {model_only}"
        );
        // 栅栏（等刷盘）自 2026-09-18 起在追平门之外，房间重算与模型收尾判决仍在追平门之内；
        // 三者的先后不变：刷盘之后、判决之前。
        let tail = worker
            .split_once(
                "let flush = if model_half_awaits_durable(initialization_closed_task, &job.db_type)",
            )
            .expect("DESI durable 栅栏")
            .1
            .split_once("registry.set_stage(&job.task_id, \"task_end\")")
            .expect("收尾那一笔")
            .0;
        let flush = tail.find("await_units_durable(").expect("先等刷盘");
        let rooms = tail
            .find("run_room_recompute(")
            .expect("房间重算（定向 / 整库）在收尾段，带着 T 好对 DbSet@T 的根清单自证覆盖面");
        let outcome = tail.find("model_outcome_of(flush").expect("模型收尾判决");
        assert!(
            flush < rooms && rooms < outcome,
            "刷盘之后、模型收尾判决之前: {tail}"
        );
        assert!(
            tail.contains("let task_rooms = result.room_calculator.clone();")
                && tail.contains("task_rooms.as_ref(),")
                && tail.contains("file_latest_sesno,"),
            "分派带着本任务开工冻的那台计算器（定向复用它，H1）与 T: {tail}"
        );
        assert!(
            tail.contains("Some(request) if flush.all_acked()"),
            "刷盘没齐就不跑（那批根已判死）: {tail}"
        );
        assert!(
            tail.contains("outcome.all_roots_ok = false"),
            "算不齐扣 all_roots_ok、水位不盖: {tail}"
        );
        // 覆盖面不全（投影里没有本库全部根）只算「触到的根更新了」：durable 侧「整库对齐到这一代」那一格
        // 不许盖——盖了就是替没算过的根说话，正是 D14 要挡的「拿上一代的边冒充这一版」。
        assert!(
            tail.contains("RoomRecomputeVerdict::library_generation")
                && tail.contains("RoomRecomputeVerdict::rooms_ok"),
            "收尾要分开问两句：算齐了没有（水位）、覆盖整库了没有、对齐到哪一代（对齐代号）: {tail}"
        );

        // 旧过滤（「房间重算项不在内」）不得把 RoomOnly 拦在 side_actions 之外。
        let manual = include_str!("manual_update.rs");
        assert!(
            manual.contains("&& !item.action.is_room_recalc()"),
            "side_actions 的过滤只拦 RoomRecalc*，RoomOnly 经它交给任务"
        );
    }

    fn alignment(library: Option<&str>, resident: &str) -> DurableAlignment {
        DurableAlignment {
            library: library.map(str::to_owned),
            resident: resident.to_owned(),
            stray: Vec::new(),
            stray_written_here: Vec::new(),
        }
    }

    /// 三条触发各自成句，都没有就是 `None`；代号没变的重建不触发。
    #[test]
    fn a_task_recomputes_rooms_on_either_trigger() {
        let item = room_only_work_item(7997, "DESI", 163);
        assert!(request_for_task(&[], None, None, &[], &[], &[]).is_none());
        assert!(
            request_for_task(
                &[],
                Some(&RoomReferenceRefresh::Rebuilt {
                    previous_key: Some("a".into()),
                    key: "b".into(),
                    generation_changed: false,
                    generation: "g".into(),
                    previous_generation: Some("g".into()),
                    diff: None,
                    panels: None,
                    elapsed_ms: 1,
                }),
                None,
                &[],
                &[],
                &[],
            )
            .is_none(),
            "文件前进但房间 / 面板没变：代号不变，不重算"
        );
        assert!(
            request_for_task(
                &[],
                Some(&RoomReferenceRefresh::Unchanged { key: "a".into() }),
                Some(&alignment(Some("g"), "g")),
                &[],
                &[],
                &[],
            )
            .is_none(),
            "库上与常驻同一代：不欠"
        );
        let planned =
            request_for_task(std::slice::from_ref(&item), None, None, &[], &[], &[]).unwrap();
        assert!(planned.reason.contains("房间定义族"), "{planned:?}");
        assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
        let swapped = request_for_task(
            &[],
            Some(&RoomReferenceRefresh::Rebuilt {
                previous_key: None,
                key: "b".into(),
                generation_changed: true,
                generation: "b-gen".into(),
                previous_generation: None,
                diff: Some("removed=1 recalc=0".into()),
                panels: None,
                elapsed_ms: 1,
            }),
            None,
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert!(
            swapped.reason.contains("换了房间代号") && swapped.reason.contains("removed=1"),
            "{swapped:?}"
        );
        // 第三条：库上欠着，原因原样带进来；单独一条也触发。
        let owed = request_for_task(
            &[],
            None,
            Some(&alignment(Some("old"), "new")),
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert!(owed.reason.contains("old ≠ 此刻常驻代号 new"), "{owed:?}");
        assert_eq!(owed.scope, RoomRecomputeScope::WholeLibrary);
        let all = request_for_task(
            std::slice::from_ref(&item),
            Some(&RoomReferenceRefresh::Rebuilt {
                previous_key: None,
                key: "b".into(),
                generation_changed: true,
                generation: "new".into(),
                previous_generation: None,
                diff: None,
                panels: None,
                elapsed_ms: 1,
            }),
            Some(&alignment(None, "new")),
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            all.reason.matches("；").count(),
            2,
            "三条触发合成一句: {all:?}"
        );
    }

    fn swap(from: &str, to: &str, panels: PanelDelta) -> PanelSwap {
        PanelSwap {
            from_generation: from.into(),
            to_generation: to.into(),
            panels,
        }
    }

    fn moved_panel() -> PanelDelta {
        use crate::fast_model::room_resident::{PanelBounds, PanelMove};
        use aios_core::{RefU64, RefnoEnum};
        PanelDelta {
            recalc: vec![PanelMove {
                panel: RefnoEnum::from(RefU64::from_two_nums(24381, 7)),
                old: Some(PanelBounds([[0.0; 3], [1.0; 3]])),
                new: Some(PanelBounds([[5.0; 3], [6.0; 3]])),
            }],
            geometry_changed: 1,
            ..PanelDelta::default()
        }
    }

    /// 定向准入的真值表（ADR-073 D13 反查，2026-09-17；H1 / M1 2026-09-19 改成沿账本接段）：只有「库上盖过 + 本任务冻得出
    /// 计算器 + 换代段账本里从库上那一代到冻的这一代接得通、每一段面板变化非空」才定向；缺任何一条整库——库上更早 /
    /// 从没盖过、常驻说不出代号、账本里那一段面板变化为空（换代另有原因）、账本空（重启后）、对齐与冻计算器之间又换了
    /// 一代而账本没有后一段。定向时把链上各段原样带走，终点就是冻的那一代。
    #[test]
    fn a_task_goes_targeted_only_when_the_ledger_explains_the_librarys_whole_debt() {
        let delta = moved_panel();
        let own = swap("g1", "g2", delta.clone());
        let targeted = RoomRecomputeScope::Targeted {
            swaps: vec![own.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: "g2".into(),
        };
        assert_eq!(
            scope_for_task(Some("g1"), Some("g2"), &[own.clone()], &[], &[]),
            targeted,
            "库上 g1、冻 g2、账本 g1 → g2：定向，带着这一段的面板变化"
        );
        assert_eq!(
            targeted.targeted_generation(),
            Some("g2"),
            "准入链的终点就是冻的那一代"
        );
        assert_eq!(RoomRecomputeScope::WholeLibrary.targeted_generation(), None);
        for (label, library, resident, ledger) in [
            ("库上是更早的代", Some("g0"), Some("g2"), vec![own.clone()]),
            ("库上从没盖过", None, Some("g2"), vec![own.clone()]),
            (
                "常驻说不出代号（冻不出）",
                Some("g1"),
                None,
                vec![own.clone()],
            ),
            (
                "面板变化为空（换代另有原因）",
                Some("g1"),
                Some("g2"),
                vec![swap("g1", "g2", PanelDelta::default())],
            ),
            (
                "账本空（重启后 / 从没换过代）",
                Some("g1"),
                Some("g2"),
                Vec::new(),
            ),
            (
                "账本里的段不从库上那一代起",
                Some("g1"),
                Some("g2"),
                vec![swap("g0", "g2", delta.clone())],
            ),
            (
                // H1（2026-09-19）：对齐装上 g2、冻计算器时常驻已是 g3，账本里没有 g2 → g3——这一段说不了 g2 → g3。
                "对齐与冻计算器之间又换了一代，账本没有后一段",
                Some("g1"),
                Some("g3"),
                vec![own.clone()],
            ),
        ] {
            assert_eq!(
                scope_for_task(library, resident, &ledger, &[], &[]),
                RoomRecomputeScope::WholeLibrary,
                "{label}"
            );
        }
        // M1：账本里有 g2 → g3（ensure 重建时记的）就接上——两段都反查、按冻的 g3 算。
        let ensure = swap("g2", "g3", delta.clone());
        assert_eq!(
            scope_for_task(
                Some("g1"),
                Some("g3"),
                &[own.clone(), ensure.clone()],
                &[],
                &[]
            ),
            RoomRecomputeScope::Targeted {
                swaps: vec![own.clone(), ensure.clone()],
                parked: Vec::new(),
                stale_roots: Vec::new(),
                generation: "g3".into(),
            },
            "对齐与冻之间换的那一代账本里有：两段接起来定向"
        );
        // 账本里的段不分谁记的：本任务 `Unchanged`（ensure 先重建了），库上 g1、冻 g2、账本 g1 → g2 → 定向。
        assert_eq!(
            scope_for_task(
                Some("g1"),
                Some("g2"),
                &[ensure.clone(), own.clone()],
                &[],
                &[]
            ),
            targeted,
            "谁重建谁记，谁来接都接得上（M1）"
        );
        // 库上已是这一代：不欠；问到这里的（规划器排了 `RoomOnly`）按整库办。
        assert_eq!(
            scope_for_task(Some("g2"), Some("g2"), &[own.clone()], &[], &[]),
            RoomRecomputeScope::WholeLibrary
        );
        // `request_for_task` 把范围带上：三条触发同时点亮（规划器 + 换代 + ③）仍是定向，多一句说接了哪几段。
        let item = room_only_work_item(7997, "DESI", 163);
        let request = request_for_task(
            std::slice::from_ref(&item),
            Some(&RoomReferenceRefresh::Rebuilt {
                previous_key: Some("k1".into()),
                key: "k2".into(),
                generation_changed: true,
                generation: "g2".into(),
                previous_generation: Some("g1".into()),
                diff: None,
                panels: Some(delta.clone()),
                elapsed_ms: 1,
            }),
            Some(&alignment(Some("g1"), "g2")),
            &[own.clone()],
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(request.scope, targeted);
        assert_eq!(request.reason.matches("；").count(), 3, "{request:?}");
        assert!(
            request.reason.contains("沿换代段账本接了 1 段：g1 → g2（removed=0 renumbered_rooms=0 recalc=1 (geometry_only 1)）"),
            "{}",
            request.reason
        );
    }

    fn parked(from: &str, to: &str, by: u32, elements: &[i64]) -> RoomRoots {
        RoomRoots {
            from_generation: from.into(),
            to_generation: to.into(),
            elements: elements
                .iter()
                .map(|element| (*element, vec![*element + 1]))
                .collect(),
            parked_by: by,
            parked_at: std::time::Instant::now(),
        }
    }

    /// 准入链的真值表（U3 b 档，2026-09-17；M1 2026-09-19 账本段并入）：从库上那一代出发沿停放物 / 账本段 `from → to`
    /// 逐段接，接到冻的那一代就定向——只停放链 / 停放链 + 账本段 / 两段停放接起来按链序 / 库上已越过的一段不要 /
    /// 同一起点停放段优先于同两代的账本段（免一次反查）/ 一条路断了换另一条；链断 / 绕圈 / 库上从没盖过 / 常驻说不出
    /// 代号 / 账本段面板变化为空而链要靠它 → 整库。`request_for_task` 接了哪几段各多一句原因。
    #[test]
    fn the_admission_walks_the_parked_chain_from_the_library_generation_to_the_resident() {
        let delta = moved_panel();
        let g1_g2 = parked("g1", "g2", 7_997, &[10, 11]);
        let g2_g3 = parked("g2", "g3", 7_999, &[12]);

        // 只停放链：本任务没换代，库上 g1，停放 g1→g2，冻 g2。
        assert_eq!(
            scope_for_task(Some("g1"), Some("g2"), &[], &[g1_g2.clone()], &[]),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![g1_g2.clone()],
                stale_roots: Vec::new(),
                generation: "g2".into(),
            }
        );
        // 停放链 + 账本段：库上 g1，停放 g1→g2，账本 g2→g3（本任务自己那一次重建），冻 g3。
        let chained = scope_for_task(
            Some("g1"),
            Some("g3"),
            &[swap("g2", "g3", delta.clone())],
            &[g1_g2.clone()],
            &[],
        );
        assert_eq!(
            chained,
            RoomRecomputeScope::Targeted {
                swaps: vec![swap("g2", "g3", delta.clone())],
                parked: vec![g1_g2.clone()],
                stale_roots: Vec::new(),
                generation: "g3".into(),
            }
        );
        assert_eq!(chained.targeted_generation(), Some("g3"));
        // 两段停放接起来：库上 g1，停放 g1→g2、g2→g3（先后无关），冻 g3；用到的按链的顺序排。
        assert_eq!(
            scope_for_task(
                Some("g1"),
                Some("g3"),
                &[],
                &[g2_g3.clone(), g1_g2.clone()],
                &[]
            ),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![g1_g2.clone(), g2_g3.clone()],
                stale_roots: Vec::new(),
                generation: "g3".into(),
            }
        );
        // 库上已越过的一段不要：库上 g2，停放 g1→g2、g2→g3，冻 g3。
        assert_eq!(
            scope_for_task(
                Some("g2"),
                Some("g3"),
                &[],
                &[g1_g2.clone(), g2_g3.clone()],
                &[]
            ),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![g2_g3.clone()],
                stale_roots: Vec::new(),
                generation: "g3".into(),
            }
        );
        // 同一起点停放段优先：库上 g1，槽里 g1→g2，账本也有 g1→g2，冻 g2——用停放的（元素已在手，免一次反查）。
        assert_eq!(
            scope_for_task(
                Some("g1"),
                Some("g2"),
                &[swap("g1", "g2", delta.clone())],
                &[g1_g2.clone()],
                &[]
            ),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![g1_g2.clone()],
                stale_roots: Vec::new(),
                generation: "g2".into(),
            }
        );
        // 一条路断了换另一条：库上 g1，停放 g1→g2 到不了 g3，账本有 g1→g3——走账本那条。
        assert_eq!(
            scope_for_task(
                Some("g1"),
                Some("g3"),
                &[swap("g1", "g3", delta.clone())],
                &[g1_g2.clone()],
                &[]
            ),
            RoomRecomputeScope::Targeted {
                swaps: vec![swap("g1", "g3", delta.clone())],
                parked: Vec::new(),
                stale_roots: Vec::new(),
                generation: "g3".into(),
            }
        );
        for (label, library, resident, ledger, slot) in [
            (
                "链断：停放 g2→g3，库上 g1",
                Some("g1"),
                Some("g3"),
                Vec::new(),
                vec![g2_g3.clone()],
            ),
            (
                "链断：停放 g1→g2 到不了冻的 g3",
                Some("g1"),
                Some("g3"),
                Vec::new(),
                vec![g1_g2.clone()],
            ),
            (
                "绕圈：g1→g2、g2→g1，冻 g3",
                Some("g1"),
                Some("g3"),
                Vec::new(),
                vec![g1_g2.clone(), parked("g2", "g1", 7_998, &[13])],
            ),
            (
                "库上从没盖过",
                None,
                Some("g2"),
                Vec::new(),
                vec![g1_g2.clone()],
            ),
            (
                "常驻说不出代号",
                Some("g1"),
                None,
                Vec::new(),
                vec![g1_g2.clone()],
            ),
            (
                "账本段面板变化为空而链要靠它：g1→g2 停放、账本 g2→g3 空 delta",
                Some("g1"),
                Some("g3"),
                vec![swap("g2", "g3", PanelDelta::default())],
                vec![g1_g2.clone()],
            ),
            (
                "账本段不在链上：库上 g1、停放 g1→g2、账本 g5→g3",
                Some("g1"),
                Some("g3"),
                vec![swap("g5", "g3", delta.clone())],
                vec![g1_g2.clone()],
            ),
            (
                "槽空、账本空、却欠着（重启后都丢了）",
                Some("g1"),
                Some("g2"),
                Vec::new(),
                Vec::new(),
            ),
        ] {
            assert_eq!(
                scope_for_task(library, resident, &ledger, &slot, &[]),
                RoomRecomputeScope::WholeLibrary,
                "{label}"
            );
        }
        // 库上已是这一代：不欠；停放物是越过的代（执行体在 `parked_for_task` 里顺手清掉）。
        assert_eq!(
            scope_for_task(Some("g2"), Some("g2"), &[], &[g1_g2.clone()], &[]),
            RoomRecomputeScope::WholeLibrary
        );

        // `request_for_task`：接了停放链的定向多一句原因，点名停的是谁、多少；③ 那一句照旧。
        let unchanged = RoomReferenceRefresh::Unchanged { key: "k2".into() };
        let request = request_for_task(
            &[],
            Some(&unchanged),
            Some(&alignment(Some("g1"), "g3")),
            &[],
            &[g1_g2.clone(), g2_g3.clone()],
            &[],
        )
        .unwrap();
        assert_eq!(
            request.scope,
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![g1_g2, g2_g3],
                stale_roots: Vec::new(),
                generation: "g3".into(),
            }
        );
        assert!(
            request.reason.contains("g1 ≠ 此刻常驻代号 g3")
                && request.reason.contains(
                    "别的库的面板变化停放到本库 2 段：2 个元素（g1 → g2，dbnum=7997 停放）、1 个元素（g2 → g3，dbnum=7999 停放）"
                ),
            "{}",
            request.reason
        );
    }

    /// 第三条触发的真值表（电平型，2026-09-17）：库上那一格与此刻常驻代号不等就欠——包括库上没有那一格；
    /// 相等不欠；常驻说不出代号（开关关 / 还在装 / `Blocked`）没有可对齐的目标，不欠。
    #[test]
    fn the_library_owes_a_recompute_until_its_durable_alignment_matches_the_resident() {
        assert!(library_alignment_owed(Some("efd4ebe1"), Some("efd4ebe1")).is_none());
        let stale =
            library_alignment_owed(Some("00aa11bb22cc33dd"), Some("efd4ebe1ffff0000")).unwrap();
        assert!(
            stale.contains("00aa11bb22cc")
                && stale.contains("efd4ebe1ffff")
                && stale.contains("欠一次整库重算"),
            "{stale}"
        );
        let never = library_alignment_owed(None, Some("efd4ebe1")).unwrap();
        assert!(
            never.contains("没有整库房间对齐代号") && never.contains("efd4ebe1"),
            "{never}"
        );
        assert!(
            library_alignment_owed(Some("efd4ebe1"), None).is_none()
                && library_alignment_owed(None, None).is_none(),
            "常驻说不出代号 = 没有可对齐的目标"
        );
    }

    fn acked(root: u32, generation: Option<&str>) -> AckedRoot {
        AckedRoot {
            root: RefNo::new(24383, root),
            room_generation: generation.map(str::to_owned),
        }
    }

    /// F3（2026-09-19）：常驻代号是输入摘要、不单调——库上 g1、中间一代 g2 是空段（进保护集）没进账本、期间 `/model/ensure`
    /// 按 g2 生成了几根、常驻又回到 g1：库上 g1 == 常驻 g1，③ 不欠、账本没段，那几根的边却是 g2 算的。投影里 ACK 的房间代号
    /// 是唯一证据：库上已与常驻同代时，代号 ≠ 这一代的根（没算房间的 `None` 也算）走空段定向、只算它们；都对得上才是「不欠」；
    /// 链接得通时，代号不在链上任一代的根一并点名，在链上的不点（各段反查过）；链断退整库时不看。`request_for_task`：
    /// F3 单独就是一条触发；库上同代却被 ①/② 问到仍整库（它们说不出欠什么）；说不出常驻代号时 ACK 不看。
    #[test]
    fn a_stale_ack_in_an_aligned_library_is_the_debt_itself_and_goes_targeted_on_its_own() {
        let stale_two = [
            acked(10, Some("g1")),
            acked(30, Some("g2")),
            acked(20, None),
        ];
        let empty_segment = RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![RefNo::new(24383, 20), RefNo::new(24383, 30)],
            generation: "g1".into(),
        };
        assert_eq!(
            scope_for_task(Some("g1"), Some("g1"), &[], &[], &stale_two),
            empty_segment,
            "库上 g1 == 常驻 g1：ACK 不是 g1 的两根（另一代 / 没算房间）就是欠账，打包 refno 序"
        );
        assert_eq!(
            scope_for_task(Some("g1"), Some("g1"), &[], &[], &[acked(10, Some("g1"))]),
            RoomRecomputeScope::WholeLibrary,
            "都对得上：没有可点名的欠账（被 ①/② 问到才会走到这里，按整库办）"
        );
        // 链接得通：库上 g1、冻 g2、账本 g1 → g2；ACK g1 / g2 在链上不点名，gx（中间那一代）与没算房间的点名。
        let own = swap("g1", "g2", moved_panel());
        let mixed = [
            acked(10, Some("g1")),
            acked(30, Some("g2")),
            acked(20, Some("gx")),
            acked(40, None),
        ];
        let off_chain = vec![RefNo::new(24383, 20), RefNo::new(24383, 40)];
        assert_eq!(
            scope_for_task(Some("g1"), Some("g2"), &[own.clone()], &[], &mixed),
            RoomRecomputeScope::Targeted {
                swaps: vec![own.clone()],
                parked: Vec::new(),
                stale_roots: off_chain.clone(),
                generation: "g2".into(),
            }
        );
        // 停放段的两端同样算在链上。
        let slot = parked("g1", "g2", 7_997, &[11]);
        assert_eq!(
            scope_for_task(Some("g1"), Some("g2"), &[], &[slot.clone()], &mixed),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: vec![slot],
                stale_roots: off_chain,
                generation: "g2".into(),
            }
        );
        assert_eq!(
            scope_for_task(Some("g1"), Some("g2"), &[], &[], &mixed),
            RoomRecomputeScope::WholeLibrary,
            "链断退整库：每一根都算，ACK 不看"
        );

        // `request_for_task`：Unchanged + 库上同代 + 有代号不等的 ACK → F3 单独触发、空段定向、原因点名。
        let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
        let current = alignment(Some("g1"), "g1");
        let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &stale_two)
            .expect("F3 alone triggers");
        assert_eq!(request.scope, empty_segment);
        assert!(
            request
                .reason
                .contains("投影里 2 根的 ACK 房间代号不在准入链上")
                && request.reason.contains("24383/20、24383/30"),
            "{}",
            request.reason
        );
        assert_eq!(request.reason.matches("；").count(), 0, "只有这一句");
        assert!(
            request_for_task(
                &[],
                Some(&unchanged),
                Some(&current),
                &[],
                &[],
                &[acked(10, Some("g1"))],
            )
            .is_none(),
            "都对得上：不欠"
        );
        // 库上同代却被 ① 问到：整库（① 说不出欠什么），F3 那一句不加。
        let item = room_only_work_item(7997, "DESI", 163);
        let planned = request_for_task(
            std::slice::from_ref(&item),
            Some(&unchanged),
            Some(&current),
            &[],
            &[],
            &stale_two,
        )
        .unwrap();
        assert_eq!(planned.scope, RoomRecomputeScope::WholeLibrary);
        assert!(!planned.reason.contains("F3"), "{}", planned.reason);
        // ② 同理：本任务刚换回这一代。
        let back = RoomReferenceRefresh::Rebuilt {
            previous_key: Some("k2".into()),
            key: "k1".into(),
            generation_changed: true,
            generation: "g1".into(),
            previous_generation: Some("g2".into()),
            diff: None,
            panels: None,
            elapsed_ms: 1,
        };
        let rebuilt =
            request_for_task(&[], Some(&back), Some(&current), &[], &[], &stale_two).unwrap();
        assert_eq!(rebuilt.scope, RoomRecomputeScope::WholeLibrary);
        // 库上欠着、链接得通：③ 那一句 + F3 一句 + 账本一句，范围带着点名的根。
        let chained = request_for_task(
            &[],
            Some(&unchanged),
            Some(&alignment(Some("g1"), "g2")),
            &[own.clone()],
            &[],
            &mixed,
        )
        .unwrap();
        assert_eq!(
            chained.reason.matches("；").count(),
            2,
            "{}",
            chained.reason
        );
        assert!(
            matches!(&chained.scope, RoomRecomputeScope::Targeted { stale_roots, .. } if stale_roots.len() == 2),
            "{chained:?}"
        );
        // 说不出常驻代号（冻不出 / 开关关）：没有可比对的目标，ACK 不看。
        assert!(request_for_task(&[], Some(&unchanged), None, &[], &[], &stale_two).is_none());
    }

    /// F3 落库（2026-09-19）：库上 == 常驻、③ 不欠、账本没段，而水位行上记着「盖章之后本库有根按另一代写过边」
    /// （`model_room_stray_generations`）——那是刷盘按另一代写边时同事务记下的、重启也不丢的证据：欠一次。范围照 F3：
    /// 进程内还有代号不等的 ACK 就点名（空段定向）；重启后 ACK 丢了就整库（多算不漏算）。与库上同代的记录不算证据；
    /// 库上 ≠ 常驻时 ③ 那一句在前，这一格不另说。
    #[test]
    fn the_library_owes_a_recompute_when_the_watermark_remembers_writes_at_another_generation() {
        assert!(stray_generations_owed(Some("g1"), &[]).is_none());
        assert!(
            stray_generations_owed(Some("g1"), &["g1".to_string()]).is_none(),
            "与库上同代的记录不是证据（那几根的边与盖章一致）"
        );
        let owed =
            stray_generations_owed(Some("g1"), &["g1".to_string(), "g2".to_string()]).unwrap();
        assert!(
            owed.contains("另 1 代写过边（g2）") && owed.contains("F3 落库"),
            "{owed}"
        );
        let mut current = alignment(Some("g1"), "g1");
        assert!(current.owed().is_none());
        current.stray = vec!["g2".to_string()];
        assert!(
            current
                .owed()
                .is_some_and(|reason| reason.contains("F3 落库")),
            "库上 == 常驻却记着另一代写过根：欠"
        );
        let mut behind = alignment(Some("g1"), "g2");
        behind.stray = vec!["gx".to_string()];
        assert!(
            behind
                .owed()
                .is_some_and(|reason| reason.contains("g1 ≠ 此刻常驻代号 g2")),
            "库上 ≠ 常驻：③ 那一句在前"
        );

        // 重启后：进程内没有 ACK → 整库；原因只有 F3 落库那一句。
        let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
        let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &[])
            .expect("the watermark cell alone triggers");
        assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
        assert!(
            request.reason.contains("F3 落库") && request.reason.matches("；").count() == 0,
            "{}",
            request.reason
        );
        // 进程还活着（那一格的 g2 是本进程写的）：投影里 ACK 代号不等的根就是那几根 → 空段定向点名它们（两句原因）。
        current.stray_written_here = vec!["g2".to_string()];
        let request = request_for_task(
            &[],
            Some(&unchanged),
            Some(&current),
            &[],
            &[],
            &[acked(10, Some("g1")), acked(30, Some("g2"))],
        )
        .unwrap();
        assert_eq!(
            request.scope,
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: Vec::new(),
                stale_roots: vec![RefNo::new(24383, 30)],
                generation: "g1".into(),
            }
        );
        assert_eq!(
            request.reason.matches("；").count(),
            1,
            "{}",
            request.reason
        );
    }

    /// F3 落库收口（2026-09-19 晚，ADR-073 D13 收口总表第 11 行）：那一格记的是**代号**不是根。重启前那一世按 g2 写过的根，
    /// ACK 随重启丢了；重启后下一个任务之前若又有根按别的一代（g3）刷了盘、或按同一代 g2 再刷了几根，投影里就有了
    /// 代号不等的 ACK，`scope_for_task` 只点名**它们**、定向盖章把整格清掉——g2 那几根的陈旧边就此无人认领。规则：
    /// `stray` 里既不与库上同代、又不在准入链上、也不是本进程这一世写进去的代号（`stray_written_here`，写过的根 ACK 都在投影里）
    /// → 定向说不全欠账，整库。链上的不算（各段都反查过）。
    #[test]
    fn a_stray_generation_nobody_here_wrote_and_no_chain_explains_forces_the_whole_library() {
        let library_only = BTreeSet::from(["g1"]);
        let mut current = alignment(Some("g1"), "g1");
        current.stray = vec!["g1".to_string()];
        assert!(
            current
                .unaccounted_stray_generations(&library_only)
                .is_empty(),
            "与库上同代的记录不算"
        );
        current.stray = vec!["g2".to_string()];
        assert_eq!(
            current.unaccounted_stray_generations(&library_only),
            vec!["g2".to_string()],
            "没人写过、链也说不了：点不到"
        );
        current.stray_written_here = vec!["g2".to_string()];
        assert!(
            current
                .unaccounted_stray_generations(&library_only)
                .is_empty(),
            "本进程写的：那几根的 ACK 在投影里"
        );
        current.stray_written_here = Vec::new();
        assert!(
            current
                .unaccounted_stray_generations(&BTreeSet::from(["g1", "g2", "g3"]))
                .is_empty(),
            "在准入链上：它那一代到链尾之间各段都反查过"
        );
        current.stray = vec!["g3".to_string(), "g2".to_string(), "g3".to_string()];
        current.stray_written_here = vec!["g3".to_string()];
        assert_eq!(
            current.unaccounted_stray_generations(&library_only),
            vec!["g2".to_string()],
            "字典序、去重，只剩说不了的那一代"
        );

        // 第 11 行原形：库上 g1 == 常驻 g1，格里 [g2, g3]；g3 是这一世写的（A30 的 ACK 是 g3），g2 是重启前写的。
        // 单看 `scope_for_task` 只点名 A30；`request_for_task` 看见 g2 没人认领 → 整库，原因里带这一句。
        let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
        let witnesses = [acked(10, Some("g1")), acked(30, Some("g3"))];
        assert_eq!(
            scope_for_task(Some("g1"), Some("g1"), &[], &[], &witnesses),
            RoomRecomputeScope::Targeted {
                swaps: Vec::new(),
                parked: Vec::new(),
                stale_roots: vec![RefNo::new(24383, 30)],
                generation: "g1".into(),
            },
            "准入本身只看得见 g3 那一根"
        );
        let request = request_for_task(&[], Some(&unchanged), Some(&current), &[], &[], &witnesses)
            .expect("the cell alone triggers");
        assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
        assert!(
            request.reason.contains("F3 落库")
                && request
                    .reason
                    .contains("（g2）既不在准入链上、也不是本进程这一世写的")
                && !request.reason.contains("点名重算"),
            "{}",
            request.reason
        );

        // 同一代再刷：重启后常驻又回到 g2、按 g2 刷了 A30（格里已含 g2，这一世没写），常驻回 g1——A30 作证不了重启前那几根。
        current.stray = vec!["g2".to_string()];
        current.stray_written_here = Vec::new();
        let request = request_for_task(
            &[],
            Some(&unchanged),
            Some(&current),
            &[],
            &[],
            &[acked(10, Some("g1")), acked(30, Some("g2"))],
        )
        .unwrap();
        assert_eq!(
            request.scope,
            RoomRecomputeScope::WholeLibrary,
            "有见证 ≠ 全见证：这一世没写过 g2，格里的 g2 就是别人的"
        );

        // 链接得通也一样：库上 g1、冻 g3、账本 g1 → g3，格里 g2 不在链上、没人写 → 整库；账本 g1 → g2 → g3 时 g2 在链上，照旧定向。
        let mut behind = alignment(Some("g1"), "g3");
        behind.stray = vec!["g2".to_string()];
        let direct = swap("g1", "g3", moved_panel());
        let request =
            request_for_task(&[], None, Some(&behind), &[direct.clone()], &[], &[]).unwrap();
        assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary);
        assert!(
            request.reason.contains("g1 ≠ 此刻常驻代号 g3")
                && request.reason.contains("（g2）既不在准入链上"),
            "{}",
            request.reason
        );
        let via_g2 = [
            swap("g1", "g2", moved_panel()),
            swap("g2", "g3", moved_panel()),
        ];
        let request = request_for_task(&[], None, Some(&behind), &via_g2, &[], &[]).unwrap();
        assert_eq!(
            request.scope,
            RoomRecomputeScope::Targeted {
                swaps: via_g2.to_vec(),
                parked: Vec::new(),
                stale_roots: Vec::new(),
                generation: "g3".into(),
            },
            "g2 在链上：g2 → g3 那一段反查过，没命中的根边没变"
        );
    }

    /// 源码钉（ADR-073 D13 反查，2026-09-17）：收尾段的分派——请求说定向先走 `run_targeted_room_recompute`，它回 `None`
    /// （树不就绪 / 根清单枚举不出来 / 有命中却折不出根 / 停放的元素折不出根 / 覆盖面对不上）就退
    /// `run_room_only_recompute`；定向那一路先枚举根清单、再 `room_reverse::affected_roots`（自己那一段）、再
    /// `room_reverse::fold_parked`（停放链）、两路的根并起来以 `RootScope::Targeted` 调 `recompute_dbnum_room_edges`，
    /// 面板级语句经 `render_panel_delta_statements`（只有自己那一段有）；算不出的根与整库同一处置
    /// （`settle_room_recompute_failures`）；成功的结论是 `Targeted(重算那台计算器的代号)`，与 `WholeLibrary` 同样说得了
    /// 「整库对齐到这一代」。本库的槽只在分派处、按成功的结论清（U3 b 档）。
    #[test]
    fn the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer()
     {
        let worker = include_str!("batch_worker.rs");
        let dispatch = function_body(worker, "async fn run_room_recompute(");
        assert!(
            dispatch.contains("RoomRecomputeScope::WholeLibrary =>")
                && dispatch.contains("RoomRecomputeScope::Targeted {")
                && dispatch.contains("stale_roots,")
                && dispatch.contains("} => {"),
            "两种范围各走一路: {dispatch}"
        );
        assert!(
            dispatch.contains("run_targeted_room_recompute(")
                && dispatch.contains("swaps,")
                && dispatch.contains("parked,")
                && dispatch.contains("stale_roots,")
                && dispatch.contains("None =>")
                && dispatch
                    .matches("run_room_only_recompute(env, job, ")
                    .count()
                    == 2,
            "定向定不了（None）退整库；整库直接整库；点名的根（F3）随范围交给定向那一路: {dispatch}"
        );
        // H1（2026-09-19）：定向那一路拿的是本任务开工冻的那台（`task_rooms`）与准入链的终点代号；没冻出（`None`）
        // 同样退整库，不在收尾新冻。
        assert!(
            dispatch.contains("let targeted = match task_rooms {")
                && dispatch.contains("Some(rooms) => {")
                && dispatch.contains("request.scope.targeted_generation(),")
                && dispatch.contains("rooms,"),
            "定向复用本任务冻的计算器、带上准入链终点: {dispatch}"
        );
        assert!(
            !dispatch.contains("frozen_room_calculator()"),
            "分派处不新冻计算器（整库那一路在 run_room_only_recompute 里自己冻）"
        );
        // 清槽（U3 b 档 / L3）：只在分派处、结论是 `WholeLibrary` / `Targeted` 才动槽；整个执行体别处不清。
        // 定向清的是消费过的那几段（`clear_consumed(job.dbnum, parked)`，parked = 接进准入链的快照，L3 2026-09-19），
        // 整库才整槽清（`clear(job.dbnum)`）。
        let decided = dispatch
            .find("let verdict = match &request.scope {")
            .expect("先定结论");
        let consumed = dispatch
            .find("room_reverse::clear_consumed(job.dbnum, parked)")
            .expect("定向成功后只清消费过的段");
        let cleared = dispatch
            .find("room_reverse::clear(job.dbnum)")
            .expect("整库成功后清本库的槽");
        assert!(
            decided < consumed && decided < cleared,
            "结论定了才动槽: {dispatch}"
        );
        assert!(
            dispatch.contains(
                "(RoomRecomputeVerdict::Targeted(_), RoomRecomputeScope::Targeted { parked, .. }) => {"
            ) && dispatch.contains(
                "(RoomRecomputeVerdict::WholeLibrary(_) | RoomRecomputeVerdict::Targeted(_), _) => {"
            ),
            "定向结论按快照清消费过的段；整库结论整槽清；Failed / PartialCoverage / Disabled 留着: {dispatch}"
        );
        assert_eq!(
            worker.matches("room_reverse::clear(").count(),
            1,
            "执行体里整槽清只此一处（准入处的顺手清在 room_recompute::parked_for_task）"
        );
        assert_eq!(
            worker.matches("room_reverse::clear_consumed(").count(),
            1,
            "执行体里按段清只此一处"
        );
        let targeted_wrapper = function_body(worker, "async fn run_targeted_room_recompute(");
        assert!(
            targeted_wrapper.contains("recompute_targeted_for_library(")
                && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))")
                && targeted_wrapper.contains("TargetedRecomputeOutcome::FallbackToWholeLibrary")
                && targeted_wrapper.contains("settle_room_recompute_failures("),
            "任务侧薄壳必须委托共享的 recompute_targeted_for_library 并保持失败/回退语义: {targeted_wrapper}"
        );
        let recompute_src = include_str!("room_recompute.rs");
        let targeted = function_body(
            recompute_src,
            "pub(crate) async fn recompute_targeted_for_library(",
        );
        // H1（2026-09-19）：定向路**不**新冻——用传进来的那台；入口先对准入链终点与它的代号，不等退整库。
        assert!(
            !targeted.contains("frozen_room_calculator()"),
            "定向路复用调用方冻的计算器，不在收尾新冻「此刻这一代」: {targeted}"
        );
        let guard = targeted
            .find("if expected_generation != Some(rooms.resident_generation()) {")
            .expect("入口对准入链终点与计算器代号");
        assert!(
            guard
                < targeted
                    .find("window_root_plan::library_target_roots(dbnum, target_sesno)")
                    .expect("先枚举根清单"),
            "代号对不上在枚举根清单之前就退整库: {targeted}"
        );
        assert!(
            targeted.contains("&swap.to_generation,"),
            "停放给别的库的那一段以自己这一段的 to 收尾（== 计算器代号，入口对过）: {targeted}"
        );
        // 停放（U3 b 档；F1 2026-09-19 改在反查完成就停）：折不出根的分类过关之后、`recompute_dbnum_room_edges(` 之前，
        // **不以结论为条件**——反查已经完整，本库算没算齐不改变别的库欠什么；此前等结论定为 `Targeted` 才停，`Failed`
        // 一次就把 B 库的欠账连同证据（第一笔已删的成员边）一起丢了。树不就绪 / 反查读库失败 / 仍卡住的回退
        // 都在它之前，反查说不了完整时到不了停放。
        let park = targeted
            .find("park_foreign_hits(")
            .expect("反查完成后把别的库的命中停放给它");
        let classified = targeted
            .find("if !still_stuck.is_empty() {")
            .expect("折不出根的最后一层分类");
        let recompute_at = targeted
            .find("recompute_dbnum_room_edges(")
            .expect("定向重算");
        let decided = targeted
            .find("Some(uncovered) if uncovered.is_empty() => {")
            .expect("覆盖面对上的那一臂");
        assert!(
            classified < park && park < recompute_at && park < decided,
            "停放在分类过关之后、重算之前，不等结论: {targeted}"
        );
        assert_eq!(
            targeted.matches("park_foreign_hits(").count(),
            1,
            "只此一处停放"
        );
        assert!(
            targeted.contains("TargetedRecomputeOutcome::Succeeded {"),
            "定向成功结论"
        );
        assert!(
            !function_body(worker, "async fn run_room_only_recompute(")
                .contains("park_foreign_hits("),
            "整库那一路不停放：反查没跑、说不了别的库欠什么"
        );
        let enumerate = targeted
            .find("window_root_plan::library_target_roots(dbnum, target_sesno)")
            .expect("先枚举 DbSet@T 的根清单（折根的靶子）");
        let lookup = targeted
            .find("affected_roots(")
            .expect("自己那一段：反查命中的根");
        let lookup_call: String = targeted[lookup..]
            .split_once(".await")
            .expect("反查是一句 await")
            .0
            .split_whitespace()
            .collect();
        assert_eq!(
            lookup_call,
            "affected_roots(target.db(),store,dbnum,&swap.panels,&library_roots,rooms.room_panels(),)",
            "反查拿本段的面板变化、本库的根清单，剔的是这台计算器的房间面板（与重算同口径）: {targeted}"
        );
        let parked = targeted
            .find("fold_parked(parked, &library_roots)")
            .expect("停放链：折成本库的根（U3 b 档）");
        let recompute = targeted
            .find("recompute_dbnum_room_edges(")
            .expect("定向重算");
        assert!(
            enumerate < lookup && lookup < parked && parked < recompute,
            "根清单 → 反查 → 折停放 → 重算，顺序不能乱: {targeted}"
        );
        assert!(
            targeted.contains("for swap in swaps {"),
            "链上每一段换代各反查一次（M1：账本里的段不止本任务自己那一次）；没有换代段就没有反查那一路: {targeted}"
        );
        assert!(
            targeted.contains("for (swap, foreign) in swaps.iter().zip(&foreign_by_swap) {"),
            "停放按段：每一段的别的库命中连同**那一段**的 from → to 停出去，别的库的链才接得上: {targeted}"
        );
        assert!(
            targeted.contains(".chain(parked_roots.iter())")
                && targeted.contains(".chain(stale_roots.iter())")
                && targeted.contains("RootScope::Targeted {")
                && targeted.contains("roots: &roots,")
                && targeted.contains("panel_statements: &panel_statements,")
                && targeted.contains("render_panel_delta_statements(&swap.panels)"),
            "三路的根并起来只重算它们（反查命中 + 停放折出 + F3 点名），面板级语句（只有换代段有）随 RootScope::Targeted 交出去: {targeted}"
        );
        // F3（2026-09-19）：盖章那一臂里、结论之前，把链上的 ACK 一并对齐到链尾——链外的代号是下一个任务要点名的证据，不动。
        let stamped = targeted
            .find("Some(uncovered) if uncovered.is_empty() => {")
            .expect("覆盖面对上的那一臂");
        let aligned = targeted
            .find("align_room_acks_along_chain(store, dbnum, &on_chain, &generation)")
            .expect("盖章时对齐链上的 ACK（F3）");
        let verdict_at = targeted
            .find("TargetedRecomputeOutcome::Succeeded {")
            .expect("定向的结论");
        assert!(
            stamped < aligned && aligned < verdict_at,
            "链上的 ACK 在覆盖面对上之后、结论之前对齐: {targeted}"
        );
        assert_eq!(
            targeted.matches("align_room_acks_along_chain(").count(),
            1,
            "只此一处对齐；`Failed` / 退整库都不动 ACK"
        );
        assert!(
            !function_body(worker, "async fn run_room_only_recompute(")
                .contains("align_room_acks_along_chain("),
            "整库那一路每一根都算、ACK 由 recompute_dbnum_room_edges 自己对齐，不走链"
        );
        // F2（2026-09-19）：要反查的面板自己的 `room_panel_relate` 也补在面板级语句里（按本任务计算器的在册视图），
        // 面板级语句整串进最后一笔（F1：`recompute_dbnum_room_edges` 里作 epilogue，不再是 prelude）。
        assert!(
            targeted.contains("render_recalc_panel_topology_statements(")
                && targeted.contains("swap.panels.recalc.iter().map(|entry| entry.panel)"),
            "链上每一块 recalc 面板自己的拓扑边随面板级语句一起写: {targeted}"
        );
        let adapter = function_body(
            include_str!("../fast_model/model_db_adapter.rs"),
            "pub async fn recompute_dbnum_room_edges(",
        );
        assert!(
            adapter
                .contains("pack_publication_transactions(\"\", &pieces, panel_statements, false)"),
            "面板级语句作 epilogue 进最后一笔：命中的根都重写之后才删面板级的边，中途失败不丢 durable_panel_members 的证据: {adapter}"
        );
        assert!(
            targeted.contains("room_recompute_uncovered(Some(&roots), &report.covered_roots)"),
            "覆盖面对的是并起来的根: {targeted}"
        );
        for (fallback, marker) in [
            (
                "计算器不是准入链终点那一代（H1）",
                "if expected_generation != Some(rooms.resident_generation()) {",
            ),
            ("树不就绪", "Ok(ReverseLookup::TreeUnavailable(state)) =>"),
            (
                // M2（2026-09-19）：折不出根的元素（反查命中的 + 停放链上的）只有**还在 DbSet@T 上**的才拦；
                // 已不存在的（本窗删掉的残留）忽略。
                "有命中 / 停放的元素还在 T 上却折不出根",
                "if !stuck.is_empty() {",
            ),
        ] {
            let at = targeted
                .find(marker)
                .unwrap_or_else(|| panic!("{fallback}: {targeted}"));
            let rest = &targeted[at..];
            let ret = rest
                .find("return TargetedRecomputeOutcome::FallbackToWholeLibrary {")
                .expect("退整库");
            assert!(
                ret < rest
                    .find("recompute_dbnum_room_edges(")
                    .unwrap_or(usize::MAX),
                "{fallback} → 在重算之前就退整库（FallbackToWholeLibrary）: {rest}"
            );
        }
        assert!(
            targeted_wrapper.contains("settle_room_recompute_failures(")
                && function_body(worker, "async fn run_room_only_recompute(")
                    .contains("settle_room_recompute_failures("),
            "算不出的根两路同一处置"
        );
        assert!(
            targeted.contains("let generation = rooms.resident_generation().to_string();")
                && targeted_wrapper.contains("Some(RoomRecomputeVerdict::Targeted(generation))"),
            "定向的结论带着重算那台计算器的代号: {targeted}"
        );
        let verdict = function_body(worker, "    fn library_generation(&self) -> Option<&str> {");
        assert!(
            verdict.contains(
                "Self::WholeLibrary(generation) | Self::Targeted(generation) => Some(generation)"
            ),
            "定向与整库同样说得了「整库对齐到这一代」: {verdict}"
        );
    }

    /// 源码钉（ADR-073 D13 / U1 第二半，2026-09-17）：整库重算对不在投影里的根**回读库上几何**——收尾段先枚举
    /// `DbSet@T` 的根清单、再把它交给 `recompute_dbnum_room_edges` 靶着回读；`recompute_dbnum_room_edges` 对点名
    /// 的根经 `durable_records_of_root` 读库、经 `durable_room_inputs` 折成同一形状、走**同一个**
    /// `calculate_for_root` / `render_root_room_edges`；投影里有回执的根不回读。此前为「同一代下反复点、每次都
    /// 覆盖不全」设的去重表（`PARTIAL_COVERAGE_SETTLED` / `settle_partial_coverage` / `rearm_library`）随之退役，
    /// 第三条触发只看库上的事实。
    #[test]
    fn the_library_recompute_reads_back_the_durable_geometry_of_roots_outside_the_projection() {
        let recompute = function_body(
            include_str!("batch_worker.rs"),
            "async fn run_room_only_recompute(",
        );
        let enumerate = recompute
            .find("library_generation_roots(dbnum, target_sesno)")
            .expect("先枚举 DbSet@T 的根清单");
        let call = recompute
            .find("recompute_dbnum_room_edges(")
            .expect("整库重算");
        assert!(
            enumerate < call && recompute.contains("expected.as_deref(),"),
            "根清单在重算之前取、并作为靶子交给 recompute_dbnum_room_edges: {recompute}"
        );
        for retired in ["settle_partial_coverage(", "rearm_library("] {
            assert!(
                !recompute.contains(retired),
                "去重表已退役，收尾段不该再有 {retired}: {recompute}"
            );
        }
        // 只看本模块的生产段——这段测试自己的字面量不算。
        let production = include_str!("room_recompute.rs")
            .split_once("\n#[cfg(test)]")
            .expect("production code precedes the test module")
            .0;
        assert!(
            !production.contains("static PARTIAL_COVERAGE_SETTLED")
                && !production.contains("fn settle_partial_coverage(")
                && !production.contains("fn rearm_library("),
            "去重表已退役，本模块不该再定义它"
        );

        let adapter = include_str!("../fast_model/model_db_adapter.rs");
        let body = adapter
            .split_once("pub async fn recompute_dbnum_room_edges(")
            .expect("recompute_dbnum_room_edges")
            .1;
        let body = &body[..body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("end")];
        assert!(
            body.contains("library_roots: Option<&[RefNo]>"),
            "点名的根清单进签名: {body}"
        );
        assert!(
            body.contains("!projected_set.contains(&packed_refno(*root))"),
            "投影里有回执的根不回读: {body}"
        );
        let read = body
            .find("model_record_reader::durable_records_of_root(")
            .expect("回读库上几何");
        let fold = body
            .find("room_model::durable_room_inputs(&rows)")
            .expect("折成房间判定的输入");
        assert!(read < fold, "先读库、再折形状: {body}");
        assert_eq!(
            body.matches("rooms.calculate_for_root(").count(),
            1,
            "两种来源走同一个判定入口（共用的那一段）: {body}"
        );
        assert_eq!(
            body.matches("rooms.render_root_room_edges(").count(),
            1,
            "两种来源走同一套渲染: {body}"
        );
    }

    #[test]
    fn startup_room_check_plans_full_init_when_room_update_record_is_absent_or_empty() {
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::fast_model::room_resident::RoomUpdateRecord;

        let room_dbnums = BTreeSet::from([7001, 7002]);
        let states = vec![DbnumState {
            dbnum: 7001,
            applied_sesno: 10,
            applied_sesno_time: Some("2026-10-15T10:00:00+08:00".to_string()),
            initialized: true,
            ..Default::default()
        }];
        assert_eq!(
            plan_startup_room_check(&room_dbnums, &states, None, "g1"),
            StartupRoomCheckPlan::NeedsFullInit
        );
        let empty_record = RoomUpdateRecord {
            room_updated_at: String::new(),
            room_dbnum_sesnos: Default::default(),
            generation: "g1".to_string(),
        };
        assert_eq!(
            plan_startup_room_check(&room_dbnums, &states, Some(&empty_record), "g1"),
            StartupRoomCheckPlan::NeedsFullInit
        );
    }

    #[test]
    fn startup_room_check_only_compares_dbnums_that_have_rooms_and_detects_newer_timestamps() {
        use crate::data_interface::dbnum_state::DbnumState;
        use crate::fast_model::room_resident::RoomUpdateRecord;
        use std::collections::BTreeMap;

        // 7001、7002 有房间；7999 无房间（即使 7999 时间戳更新，也不应触发房间增量检查）。
        let room_dbnums = BTreeSet::from([7001, 7002]);
        let record = RoomUpdateRecord {
            room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
            room_dbnum_sesnos: BTreeMap::from([(7001, 10), (7002, 20)]),
            generation: "g1".to_string(),
        };

        let states_up_to_date = vec![
            DbnumState {
                dbnum: 7001,
                applied_sesno: 10,
                applied_sesno_time: Some("2026-10-15T11:30:00+08:00".to_string()),
                initialized: true,
                ..Default::default()
            },
            DbnumState {
                dbnum: 7002,
                applied_sesno: 20,
                applied_sesno_time: Some("2026-10-15T12:00:00+08:00".to_string()),
                initialized: true,
                ..Default::default()
            },
            DbnumState {
                dbnum: 7999,
                applied_sesno: 99,
                applied_sesno_time: Some("2026-10-15T15:00:00+08:00".to_string()),
                initialized: true,
                ..Default::default()
            },
        ];
        assert_eq!(
            plan_startup_room_check(&room_dbnums, &states_up_to_date, Some(&record), "g1"),
            StartupRoomCheckPlan::UpToDate {
                room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
            }
        );

        // 7002 的时间戳推进到 13:00（sesno 20 -> 25），应只点名 7002 的窗口 (20, 25]。
        let mut states_outdated = states_up_to_date.clone();
        states_outdated[1].applied_sesno = 25;
        states_outdated[1].applied_sesno_time = Some("2026-10-15T13:00:00+08:00".to_string());
        assert_eq!(
            plan_startup_room_check(&room_dbnums, &states_outdated, Some(&record), "g1"),
            StartupRoomCheckPlan::NeedsIncrementalCheck {
                room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
                outdated_dbnums: vec![(7002, 20, 25)],
            }
        );

        // 完成检测后构造最新记录：room_updated_at 至少不早于所有含房 dbnum 的最新时刻，且会话号已推进到 25。
        let updated = build_latest_room_update_record(
            &room_dbnums,
            &states_outdated,
            "g2",
            "2026-10-15T12:30:00+08:00",
        );
        assert_eq!(updated.room_updated_at, "2026-10-15T13:00:00+08:00");
        assert_eq!(updated.room_dbnum_sesnos.get(&7001), Some(&10));
        assert_eq!(updated.room_dbnum_sesnos.get(&7002), Some(&25));
        assert_eq!(
            plan_startup_room_check(&room_dbnums, &states_outdated, Some(&updated), "g2"),
            StartupRoomCheckPlan::UpToDate {
                room_updated_at: "2026-10-15T13:00:00+08:00".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn detect_room_data_in_pe_window_and_room_update_record_roundtrip_on_surreal() {
        use crate::fast_model::room_resident::{
            RoomUpdateRecord, clear_room_update_record_on, read_room_update_record_on,
            write_room_update_record_on,
        };
        use std::collections::BTreeMap;

        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem surreal");
        db.use_ns("room_startup_check")
            .use_db("window_and_record")
            .await
            .expect("ns/db");

        // 1. 初始未写 room_update_record 时读取为 None。
        assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);

        // 2. 写入 RoomUpdateRecord 后可读回。
        let record = RoomUpdateRecord {
            room_updated_at: "2026-10-15T12:00:00+08:00".to_string(),
            room_dbnum_sesnos: BTreeMap::from([(7001, 10), (7002, 20)]),
            generation: "gen-v1".to_string(),
        };
        write_room_update_record_on(&db, &record).await.unwrap();
        assert_eq!(
            read_room_update_record_on(&db).await.unwrap(),
            Some(record.clone())
        );

        // 3. 在 pe 表中写入 7001 窗口 (10, 15] 的普通构件（BRAN / EQUI）和 7002 窗口 (20, 25] 的房间元素（PANE）。
        db.query(
            "CREATE pe:7001_100 SET dbnum = 7001, sesno = 12, noun = 'BRAN';              CREATE pe:7001_101 SET dbnum = 7001, sesno = 15, noun = 'EQUI';              CREATE pe:7002_200 SET dbnum = 7002, sesno = 20, noun = 'PANE';              CREATE pe:7002_201 SET dbnum = 7002, sesno = 23, noun = 'PANE';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        assert_eq!(
            detect_room_data_in_pe_window_on(&db, 7001, 10, 15)
                .await
                .unwrap(),
            None,
            "仅包含 BRAN/EQUI 的更新窗口不应触发房间增量"
        );
        let hit = detect_room_data_in_pe_window_on(&db, 7002, 20, 25)
            .await
            .unwrap()
            .expect("窗口 (20, 25] 含 PANE 必须命中");
        assert!(hit.contains("PANE") && hit.contains("7002_201"), "{hit}");

        // 4. 清理后读回为 None。
        clear_room_update_record_on(&db).await.unwrap();
        assert_eq!(read_room_update_record_on(&db).await.unwrap(), None);
    }

    #[test]
    fn window_hits_build_targeted_panel_delta_for_registered_and_removed_panels() {
        use crate::fast_model::room_model::{RoomPanelMap, RoomPanels};
        use crate::fast_model::room_resident::{ResidentForm, ResidentManifest, ResidentRoomModel};
        use crate::fast_model::room_topology::RoomGroup;
        use std::sync::Arc;

        let r1 = aios_core::RefnoEnum::from("24384_26248");
        let p1 = aios_core::RefnoEnum::from("24384_26250");
        let p_removed = aios_core::RefnoEnum::from("24384_99999");

        let groups = vec![RoomGroup {
            room: r1,
            name: "/1RX-RM03-R972".to_string(),
            panels: vec![p1],
        }];
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: r1,
                room_num: "R972".to_string(),
                panels: vec![p1],
            }],
            all_panels: [p1].into_iter().collect(),
        };
        let model = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k1".to_string(),
            },
            groups,
            map,
            vec![],
            Arc::default(),
        )
        .with_room_files(std::collections::BTreeMap::from([(r1, 8000)]));

        let hits = vec![
            RoomWindowHit {
                refno: r1,
                noun: "FRMW".to_string(),
            },
            RoomWindowHit {
                refno: p_removed,
                noun: "PANE".to_string(),
            },
        ];
        let delta = build_panel_delta_from_window_hits(&model, 8000, &hits);
        assert_eq!(delta.recalc.len(), 1);
        assert_eq!(delta.recalc[0].panel, p1);
        assert_eq!(delta.removed, vec![p_removed]);
    }

    /// 口径（2026-10-15）：整库初始化的目标集合是并集，**不看限定域**——watch 只是增量监测的范围。
    #[test]
    fn the_full_init_targets_are_the_union_and_never_the_watch_scope() {
        let rooms: BTreeSet<u32> = [7997, 8000].into_iter().collect();
        let expected = [8000, 8210, 24381];
        assert_eq!(
            startup_full_init_targets(&rooms, &expected),
            BTreeSet::from([7997, 8000, 8210, 24381]),
            "并集：含房的库一个不落 + 本次初始化覆盖到的库"
        );
        assert_eq!(
            startup_full_init_targets(&BTreeSet::new(), &[]),
            BTreeSet::new(),
            "两边都空就是空"
        );
        assert_eq!(
            startup_full_init_targets(&rooms, &[]),
            rooms,
            "初始化覆盖不到任何库时，含房的库也不能被甩掉"
        );
    }

    /// 增量这轮没看的库（限定域外被跳过）在记录里留白：保留上一笔会话号，上一笔没有就 0；
    /// 看过的库照旧写当前水位，整体时间戳照旧推进。
    #[test]
    fn an_unchecked_library_keeps_its_previous_sesno_in_the_record() {
        let mut record = crate::fast_model::room_resident::RoomUpdateRecord {
            room_updated_at: "2026-10-15T22:00:00+08:00".into(),
            room_dbnum_sesnos: std::collections::BTreeMap::from([
                (7997, 401),
                (8000, 77),
                (8210, 12),
            ]),
            generation: "g9".into(),
        };
        let previous = crate::fast_model::room_resident::RoomUpdateRecord {
            room_updated_at: "2026-10-15T20:00:00+08:00".into(),
            room_dbnum_sesnos: std::collections::BTreeMap::from([(7997, 399), (8000, 0)]),
            generation: "g8".into(),
        };
        hold_unchecked_room_sesnos(&mut record, Some(&previous), &BTreeSet::from([7997, 8210]));
        assert_eq!(
            record.room_dbnum_sesnos[&7997], 399,
            "上一笔有基线：留着，不许推进"
        );
        assert_eq!(
            record.room_dbnum_sesnos[&8210], 0,
            "上一笔没有基线：写 0，不替它说看过最新"
        );
        assert_eq!(
            record.room_dbnum_sesnos[&8000], 77,
            "看过的库照旧写当前水位"
        );
        assert_eq!(
            record.room_updated_at, "2026-10-15T22:00:00+08:00",
            "整体时间戳照旧推进"
        );
    }

    #[test]
    fn cache_stamp_only_room_definition_changes_do_not_trigger_room_only_while_real_and_rename_changes_do()
     {
        let pane_key = (24383, 101);
        let frmw_key = (24383, 102);
        let cache_stamps = BTreeSet::from([pane_key, frmw_key]);

        // 纯缓存戳属性修改（PANE / FRMW / SBFR / CWALL / CFLOOR）不触发 RoomOnly。
        for noun in ["PANE", "FRMW", "SBFR", "CWALL", "CFLOOR"] {
            assert_eq!(
                room_definition_change_excluding_cache_stamps(
                    &[entry(noun, ChangeKind::AttributesModified, 101)],
                    &cache_stamps,
                ),
                None,
                "{noun} 纯缓存戳属性修改不应触发 RoomOnly"
            );
        }

        // 房间 NAME 改名（MetadataOnly，不在 cache_stamps 中）仍必须触发 RoomOnly。
        let rename = room_definition_change_excluding_cache_stamps(
            &[entry("FRMW", ChangeKind::AttributesModified, 202)],
            &cache_stamps,
        )
        .expect("FRMW 改名不在 cache_stamps 中必须触发 RoomOnly");
        assert!(rename.contains("FRMW 24383/202"), "{rename}");

        // 所有结构性变更即便 refno 在 cache_stamps 中也绝不允许被过滤。
        for kind in [
            ChangeKind::Created,
            ChangeKind::Deleted,
            ChangeKind::TypeChanged,
            ChangeKind::Reparented,
            ChangeKind::MembersChanged,
            ChangeKind::OpaqueRecordChange,
        ] {
            assert!(
                room_definition_change_excluding_cache_stamps(
                    &[entry("PANE", kind, 101)],
                    &cache_stamps,
                )
                .is_some(),
                "{kind:?} 结构变更不得被 cache_stamp 过滤"
            );
        }

        // 混合窗口：PANE 仅缓存戳 + FRMW 实改，仅报告 FRMW 实改。
        let mixed = room_definition_change_excluding_cache_stamps(
            &[
                entry("PANE", ChangeKind::AttributesModified, 101),
                entry("FRMW", ChangeKind::AttributesModified, 203),
            ],
            &cache_stamps,
        )
        .expect("混合窗口真实 FRMW 修改必须触发 RoomOnly");
        assert!(
            mixed.contains("FRMW 24383/203") && !mixed.contains("24383/101"),
            "{mixed}"
        );
    }

    #[test]
    fn startup_targeted_alignment_guard_rejects_unstamped_mismatched_and_stray_watermarks() {
        use crate::data_interface::dbnum_state::DbnumState;

        assert!(!startup_targeted_dbnum_is_aligned(None, "gen-1"));
        assert!(!startup_targeted_dbnum_is_aligned(
            Some(&DbnumState {
                dbnum: 8000,
                model_room_generation: None,
                ..Default::default()
            }),
            "gen-1"
        ));
        assert!(!startup_targeted_dbnum_is_aligned(
            Some(&DbnumState {
                dbnum: 8000,
                model_room_generation: Some("gen-old".into()),
                ..Default::default()
            }),
            "gen-1"
        ));
        assert!(!startup_targeted_dbnum_is_aligned(
            Some(&DbnumState {
                dbnum: 8000,
                model_room_generation: Some("gen-1".into()),
                model_room_stray_generations: vec!["gen-stray".into()],
                ..Default::default()
            }),
            "gen-1"
        ));
        assert!(startup_targeted_dbnum_is_aligned(
            Some(&DbnumState {
                dbnum: 8000,
                model_room_generation: Some("gen-1".into()),
                model_room_stray_generations: Vec::new(),
                ..Default::default()
            }),
            "gen-1"
        ));

        let source = include_str!("room_recompute.rs");
        let targeted_startup = source
            .split_once("async fn apply_targeted_room_update_for_dbnum(")
            .expect("startup targeted updater")
            .1
            .split_once("pub(crate) async fn check_and_init_rooms_at_startup(")
            .expect("end of startup targeted updater")
            .0;
        let guard_pos = targeted_startup
            .find("startup_targeted_dbnum_is_aligned(")
            .expect("必须检查库上对齐代号");
        let coverage_pos = targeted_startup
            .find("room_recompute_uncovered(")
            .expect("必须检查 targeted 覆盖完整性");
        let fallback_pos = targeted_startup
            .find("recompute_dbnum_room_edges_now_locked(dbnum, \"startup_alignment\").await")
            .expect("必须有单库全量兜底回退");
        assert!(guard_pos < coverage_pos && coverage_pos < fallback_pos);
    }
}
