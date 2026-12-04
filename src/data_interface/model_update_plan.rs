//! Shared, deterministic model work plan for incremental updates.

use std::collections::{BTreeMap, HashMap, HashSet};

use aios_core::RefnoEnum;
use aios_core::options::DbOption;
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement};
use crate::data_interface::manual_update::{
    DeliveryUnitSummary, NetChangeDetail, NetOp, OwnerNode, merge_net_change_details,
    resolve_unit_rollup_on,
};
use crate::data_interface::model_impact::{
    OperationImpact, classify_operation_impact, normalize_attribute_name,
    noun_is_no_geometry_model_entry, owner_change,
};
use crate::data_interface::rigid_motion::TransformUnit;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelWorkAction {
    RegenRoot,
    Transform,
    DeleteCleanup,
    CascadeExpand,
    /// BRAN/HANG 根生成成功后，把被改判的原始位姿目标送回统一 AABB 变更链。
    PostRegenAabb,
    /// 一个构件的几何动了 → 反向定位它落在哪些面板里（ADR-010 §2）。
    RoomRecalcElement,
    /// 一块 PANE 或房间节点本身动了 → 整块面板重算（面板一动，成员全变，
    /// 元素级表达不了）。
    RoomRecalcPanel,
    /// 本窗变更集碰到房间定义族（PANE / FRMW / SBFR / CWALL / CFLOOR）→ 用本库全部根的**现有几何**
    /// 重算两张房间边，不重生几何（d-819 / ADR-073 D13）。`target_refno` 是 `dbnum=<n>`，一窗最多一条；
    /// 由 dbnum 任务在本批根刷盘之后、收尾之前就地跑（`batch_worker`），不是对外契约、不入队。
    RoomOnly,
}

impl ModelWorkAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RegenRoot => "regen_root",
            Self::Transform => "transform",
            Self::DeleteCleanup => "delete_cleanup",
            Self::CascadeExpand => "cascade_expand",
            Self::PostRegenAabb => "post_regen_aabb",
            Self::RoomRecalcElement => "room_recalc_element",
            Self::RoomRecalcPanel => "room_recalc_panel",
            Self::RoomOnly => "room_only",
        }
    }

    /// 房间任务与其余任务在队列层有两处不同：队列行的 id 不带 dbnum，且它们排在
    /// `drain` 的第三阶段（ADR-010 §7）。两处判断都走这里，免得只改一处。
    pub const fn is_room_recalc(self) -> bool {
        matches!(self, Self::RoomRecalcElement | Self::RoomRecalcPanel)
    }

    /// [`Self::as_str`] 的逆（HTTP 层解析 `pending-units/retry` 的请求体用）。
    /// 新增变体时这里的 `match` 缺一条也能编译，靠 `action_names_roundtrip` 钉住。
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "regen_root" => Self::RegenRoot,
            "transform" => Self::Transform,
            "delete_cleanup" => Self::DeleteCleanup,
            "cascade_expand" => Self::CascadeExpand,
            "post_regen_aabb" => Self::PostRegenAabb,
            "room_recalc_element" => Self::RoomRecalcElement,
            "room_recalc_panel" => Self::RoomRecalcPanel,
            "room_only" => Self::RoomOnly,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelWorkItem {
    pub dbnum: u32,
    pub db_type: String,
    pub source_end_sesno: i32,
    pub action: ModelWorkAction,
    /// PDMS `a/b` reference string; a generation root for `RegenRoot`.
    pub target_refno: String,
    #[serde(default)]
    pub noun: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUpdatePlan {
    pub work_items: Vec<ModelWorkItem>,
    pub warnings: Vec<String>,
    /// 窗口规划器在 T 端观察到、S 端却不存在、又没被波及的根数（`lazy` 去向）。
    /// `None` 表示旧记录或尚未开过窗口，不能解释成零（ADR-060 M5）。
    #[serde(default)]
    pub lazy_roots: Option<u32>,
    /// 窗口左端 `DbSet@S` 上枚举出的根数（`roots_S`，ADR-079）。`None` = 没开过窗。
    #[serde(default)]
    pub base_roots: Option<u32>,
    /// Live design elements touched by the window.  Staged ATT rows are sparse;
    /// these ids are file-parsed before model work to restore unchanged fields.
    #[serde(default)]
    pub design_refnos: Vec<String>,
    /// The delivery-unit rollup `work_items`' `RegenRoot` entries came from.
    ///
    /// Resolving it costs a reverse-index closure plus an owner-graph load, and
    /// it can only be resolved BEFORE the window persists — so it is carried
    /// here rather than recomputed by whoever needs the per-unit detail (root
    /// counts, pre/post OWNER for the client's tree refresh). Riding along in
    /// the durable attempt also means a crash replay keeps that detail instead
    /// of silently degrading to bare root ids.
    ///
    /// Empty for windows that have no unit rollup at all (CATA / SYS meta).
    #[serde(default)]
    pub units: Vec<DeliveryUnitSummary>,
    /// 结构面板枚举失败后留下的持久全量重建要求（ADR-040）。
    ///
    /// 旧恢复记录没有该字段，反序列化时必须保持 `false`。
    #[serde(default)]
    pub room_rebuild_required: bool,
    #[serde(default)]
    pub room_rebuild_reason: Option<String>,
    /// 这一窗免了重生成的生成根（`a/b`）：两端都是根、且 e3d-model 的祖先闭包判它子树这一窗
    /// 没被波及（ADR-056 P2-2 的 `advance` 去向）。库里没有任何一行要为它改（ADR-079：逐根凭证
    /// 随 `gen_root` 退役，「到 T 仍有效」由任务收尾盖到 T 的 `model_sesno` 承诺）；名单只进回执。
    #[serde(default)]
    pub credential_advance: Vec<String>,
    /// 规划器不信闭包的原因（`credential_advance_degraded`：候选占比超阈、`unresolved`
    /// 非空一类护栏）。此时 `credential_advance` 为空、全部持久根按过期重排；回执
    /// （`DataBatchResult.credential_advance.degraded`）从这里取，不再从 warnings 文本反解析。
    /// 旧恢复记录没有该字段。
    #[serde(default)]
    pub credential_advance_degraded: Option<String>,
    /// 这份计划出自 `window_root_plan` 的 DESI 窗口规划器，
    /// 根集来自 `enumerate_generation_roots(DbSet@T)`。
    ///
    /// 它决定要不要跑 old-pdms-io 的「计划目标 T 端存活复核」
    /// （`reconcile_plan_final_presence`，spec 035 T412）：文件枚举出来的根**本身就是
    /// T 端存活证明**，再拿老读法复核一遍是多余的。老规划器的根从 Surreal `pe_owner`
    /// 图上溯而来，那张图是窗口之前的，所以仍要复核。
    ///
    /// 旧恢复记录没有该字段——反序列化成 `false`，正是老规划器的行为。
    #[serde(default)]
    pub window_planned: bool,
    /// 刚体前移提示（ADR-066，S4b）：`work_items` 里哪些 `RegenRoot` 可以按「投影记录左乘 `Δ` +
    /// 一次根级发布」便宜地做，连同各根的锚点与 `Δ`（规划期在文件侧算好）。它是 `regen` 的
    /// **子集加提示**，不是另一个去向——不认识它的执行体（pending drain、B6 之前的 Task）照旧
    /// 整根重算，一字不差。开关 `model_transform_cheap_path` 关着时恒空；旧恢复记录没有该字段。
    #[serde(default)]
    pub transform_units: Vec<TransformUnit>,
    /// 单元级发布（ADR-080 D9）的窗口基线 S：开关 `model_unit_level_publish` 开着、且本窗的根规划
    /// 没有退化时是 `Some(S)`。执行体拿它给 `work_items` 里的每个 `RegenRoot` 切 `plan_update(S→T)`
    /// 的子计划、拿闸对回执；`None` = 这一窗不走单元级发布（开关关 / 规划退化 / 旧恢复记录），
    /// 一切照旧整根重算。它与刚体前移提示一样只是**提示**，`work_items` / `units` 一字不改。
    #[serde(default)]
    pub unit_publish_base_sesno: Option<u32>,
    /// 单元级发布 D10 的提示（`a/b`）：`work_items` 里哪些 `RegenRoot` 这一窗**只被账本去向 `no_model` 的
    /// 候选碰到**（闭包直接命中、非级联扩进来、S 端安定、名下候选全是两票门放行的）——单元路对它们切出的
    /// 空子计划许当「没有一件几何要变」发一份空 `Partial`、只推回执；不在名单上的空子计划照旧回退整根
    /// regen。`unit_publish_base_sesno` 为 `None` 时恒空。`regen` 的子集加提示，`work_items` / `units`
    /// 一字不改；旧恢复记录没有该字段。
    #[serde(default)]
    pub unit_publish_no_model_only_roots: Vec<String>,
    /// 单元级发布要避开的根（`a/b`，GitHub #144，2026-11-11）：`work_items` 里哪些 `RegenRoot` 是本窗某条级联
    /// （结构连接 C2 / 电缆端点 C8 / 设计引用 P4）的**目标**——别处变了、它名下另一件的几何要跟。这种根不带单元级
    /// 提示、整根重算：它自己这一窗若也有改动，`plan_update(S→T)` 切给它的子计划不空，执行体只重建子计划里那几件，
    /// 级联要它重算的那一件（被改动的关节切的梁、引用了被改动元素的件）不在其中——`plan_update` 不认识这条跨元素
    /// 的依赖。与刚体前移（ADR-066 D1 规则 5）、D10 条件 3 同一条规则。只收**开着**的级联的目标集；单元级发布的
    /// 窗口基线为 `None` 时恒空。`regen` 的子集加提示，`work_items` / `units` 一字不改；旧恢复记录没有该字段
    /// （读成空名单，与修之前逐位相同）。
    #[serde(default)]
    pub unit_publish_cascade_target_roots: Vec<String>,
    /// 跨库交接（GitHub #34 前置 2 / #35，2026-10-01）：本窗的级联命中、却落在**别的设计库**里的元素，按那个库分组
    /// （`dbnum → a/b`，去重升序）——结构连接的跨库对端（`StructuralConnectionCascade::far_end_cross_db`）、电缆端点的
    /// 跨库引用者（`CableEndpointCascade::foreign`），以及被支撑的管件换了规格时别的库里经 `COMPRE` 指着它的支撑件
    /// （`DesignReferenceCascade::handoff_referrers`，GitHub #143）。它们的生成根属于那个库的任务，本窗的计划装不下：
    /// 执行体在本窗落地之后交给 [`crate::data_interface::cross_db_handoff::hand_off`]，在那个库的文件最新会话上折根、
    /// 排一条只带名单的 `ModelOnly`（与目录级联同一条路）。预览只展示、不排。三条级联开关都关着时恒空；旧恢复记录
    /// 没有该字段。
    #[serde(default)]
    pub cross_db_elements: BTreeMap<u32, Vec<String>>,
}

impl ModelUpdatePlan {
    /// 本计划要重生成的根（`RegenRoot` 工作项的目标）。
    ///
    /// 供缓存失效按根补齐（ADR-010 残余关闭）：`QUERY_DEEP_CHILDREN_REFNOS`
    /// 按子树根为键，而增量失效集此前只到「变更元素 + 属主」。深层后代变更时，
    /// 高层生成根（ZONE 级正常颗粒）的子树快照不会被命中——同根下一次重生成
    /// 拿旧成员表跑，新构件 mesh 不生成、aabb 不落库、房间不触发且无报错。
    /// 计划层是唯一算得出生成根的地方，失效按根在这里补。
    pub fn regen_root_refnos(&self) -> Vec<RefnoEnum> {
        use std::str::FromStr;
        self.work_items
            .iter()
            .filter(|item| item.action == ModelWorkAction::RegenRoot)
            .filter_map(|item| aios_core::RefU64::from_str(&item.target_refno).ok())
            .map(RefnoEnum::from)
            .collect()
    }
}

fn insert_item(
    items: &mut BTreeMap<(ModelWorkAction, String), ModelWorkItem>,
    item: ModelWorkItem,
) {
    items.insert((item.action, item.target_refno.clone()), item);
}

fn work_items_from_units(
    dbnum: u32,
    end_sesno: i32,
    db_type: &str,
    units: &[DeliveryUnitSummary],
    transform_refnos: &HashSet<RefnoEnum>,
    deleted_refnos: &HashSet<RefnoEnum>,
) -> Vec<ModelWorkItem> {
    let mut items = BTreeMap::new();
    for unit in units.iter().filter(|unit| unit.will_generate) {
        insert_item(
            &mut items,
            ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::RegenRoot,
                target_refno: unit.root_refno.clone(),
                noun: unit.noun.clone(),
            },
        );
    }
    for &refno in transform_refnos {
        insert_item(
            &mut items,
            ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::Transform,
                target_refno: refno.to_pdms_str(),
                noun: String::new(),
            },
        );
    }
    for &refno in deleted_refnos {
        insert_item(
            &mut items,
            ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::DeleteCleanup,
                target_refno: refno.to_pdms_str(),
                noun: String::new(),
            },
        );
    }
    // 注：删除集在调用方已按「最顶端那个」收敛过（见 `topmost_deleted_refnos`）。
    // 执行侧 `delete_model_subtree` 按顶端节点收整棵子树（`pe_owner` 边加几何行的
    // `anc`），子节点再单排一条只是把同一棵子树走两遍。
    items.into_values().collect()
}

/// 删除集收敛到每棵子树最顶端的那一个。
///
/// 执行侧 `delete_model_subtree` 按顶端节点收整棵子树，所以父子同时被删时，子的那条
/// `DeleteCleanup` 是纯重复劳动——同一棵子树被收集、级联、清房间边两遍。一起删的子件
/// 已经没有 `pe_owner` 边（数据窗口写墓碑时拆掉了），执行侧靠几何行的 `anc` 把它们收回来；
/// 只沿 `pe_owner` 走的话，子件的房间边会留成孤儿。
/// 一次删掉一个几百件的 EQUI，队列里就会多出几百条互相覆盖的行。
///
/// owner 解不出来时保留该项：宁可多排一条幂等的清理，也不能因为链断了把它漏掉。
fn topmost_deleted_refnos(
    deleted: &HashSet<RefnoEnum>,
    owner_of: impl Fn(RefnoEnum) -> Option<RefnoEnum>,
) -> HashSet<RefnoEnum> {
    const HOP_CAP: usize = 32;
    deleted
        .iter()
        .copied()
        .filter(|&refno| {
            let mut cursor = refno;
            for _ in 0..HOP_CAP {
                let Some(owner) = owner_of(cursor) else {
                    return true;
                };
                if deleted.contains(&owner) {
                    return false;
                }
                cursor = owner;
            }
            true
        })
        .collect()
}

fn discard_cancelled(refnos: &mut HashSet<RefnoEnum>, details: &[NetChangeDetail]) {
    let cancelled: HashSet<RefnoEnum> = details
        .iter()
        .filter(|detail| detail.net == NetOp::Cancelled)
        .map(|detail| detail.refno)
        .collect();
    refnos.retain(|refno| !cancelled.contains(refno));
}

/// 一个窗口内操作的「重生成 / 纯位姿」分区。
///
/// **执行计划（[`build_model_update_plan`]）与手动更新预览
/// （`manual_update::preview_one_dbnum`）共用的唯一分类事实源。** 两边曾经口径
/// 分歧：预览把容器（ZONE/SITE）位姿变更计进 `no_generation` 并告警「跳过模型
/// 生成」，而执行计划实际会为它建 [`ModelWorkAction::Transform`] 工作项——
/// `update_world_transforms` 对整棵子树刷新世界变换 + 包围盒 + 空间树 + 房间
/// 归属（2026-08-04 AMS 会话 35 实测）。预览必须与计划取同一分区，才不会把
/// 「会被便宜路径处理的变更」报告成「被丢弃的变更」。
#[derive(Debug, Clone, Default)]
pub(crate) struct OperationImpactPartition {
    /// 几何重建类变更：驱动交付单元 rollup（`RegenRoot` 工作项）。
    pub regen_refnos: HashSet<RefnoEnum>,
    /// 纯位姿（`POS`/`ORI`）变更：走 `Transform` 便宜路径，不进 rollup。
    /// 同一元素同窗若还有重建类变更，重建吞并位姿（transform 集不含它）。
    pub transform_refnos: HashSet<RefnoEnum>,
}

/// 按 [`classify_operation_impact`] 把窗口内操作分区，并剔除已取消的净变更。
pub(crate) fn partition_operation_impacts(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
) -> OperationImpactPartition {
    let mut regen_refnos = HashSet::new();
    let mut transform_refnos = HashSet::new();
    for op in range_eles.values().flatten() {
        // T2c 只剪模型分区输入；`details` 与后续 `design_refnos` 仍保留完整数据窗口。
        // Deleted 没有可靠 noun，`get_noun_type()` 为空，因而天然保守保留。
        if crate::options::model_entry_drop_no_geometry()
            && noun_is_no_geometry_model_entry(&op.get_noun_type())
        {
            continue;
        }
        match classify_operation_impact(op) {
            OperationImpact::Regen => {
                regen_refnos.insert(RefnoEnum::from(op.refno));
            }
            OperationImpact::TransformOnly => {
                transform_refnos.insert(RefnoEnum::from(op.refno));
            }
            OperationImpact::Skip => {}
        }
    }

    discard_cancelled(&mut regen_refnos, details);
    discard_cancelled(&mut transform_refnos, details);

    // A geometry/root rebuild subsumes a transform-only update for the same
    // element. Cancelled changes are excluded above by the net-change fold.
    transform_refnos.retain(|refno| !regen_refnos.contains(refno));
    OperationImpactPartition {
        regen_refnos,
        transform_refnos,
    }
}

/// 生成根是这些类型时，成员的纯位姿变更也必须整根重生成，不能走便宜路径。
///
/// 隐含直管段（TUBI/BOXI）的几何是**分支成员位置的函数**，不是任何单个元素的实例
/// 变换：它的 `inst_relate` 行挂在 BRAN/HANG 名下、`out` 指向共享单位几何，
/// `world_trans` 由 `cata_model::insert_tubi` 按成员的 arrive/leave 点现场推导。位姿
/// 层够不着它——`update_world_transforms` 只会算「这个 pe 的世界变换」，拿它去覆盖
/// 管段行会把管段画成分支原点处的单位圆柱，所以那里显式排除了管段行（2026-07-28）。
/// 排除的代价就是「挪一个管件，管件动了而管段停在旧位置」，滞后到该分支下次重生成
/// 才追上（issue #5）。
///
/// 修法不是回到位姿层重推管段变换——那一层手里没有邻居的 arrive/leave 点——而是让
/// 这类变更别走便宜路径。这与 `is_loop_container_noun` 是同一条道理：点容器的 POS 是
/// 属主网格的**输入**，所以它直接判 `Regen`；管件位置是隐含直管段的输入，同理。区别
/// 只在判据落在属主链上，而 `classify_operation_impact` 只看得到元素自己的 noun，
/// 所以这一步必须在计划层做。
///
/// 同一条判据要落在**两个**位置上，缺一半就还是 issue #5：
///
/// 1. 目标自己的生成根是这类单元（挪一个管件、挪整条 BRAN）→ 改判整根重生成；
/// 2. 目标**在这类单元之上**（挪 PIPE / STRU / ZONE / SITE）→ 保留便宜路径刷子树，
///    另外把子树里的每个这类单元排进重生成。
///
/// 第 2 条不是假想：ZONE 位姿变更走 `Transform` 刷整棵子树是实测路径
/// （2026-08-04 AMS 会话 35，见 `docs/2026-08-04_container-transform-cascade-gap.md`），
/// 而子树收集恰恰排除管段行——容器一动，脚下每条分支的管段全部停在旧位置。
/// 这个交付单元的几何是否由成员位置派生。
fn unit_derives_geometry_from_member_positions(noun: &str) -> bool {
    e3d_model::category::is_derived_unit(noun)
}

/// 一次位姿改判的产出。
///
/// 「目标自己就落在派生几何单元里」的那半已经写回 `partition`（从 transform 集移进
/// regen 集，由既有的交付单元 rollup 排出 `RegenRoot`）。这里带出的是**目标之上**
/// 的那半：容器留在便宜路径上，但它脚下的派生几何单元得单独排重生成。
#[derive(Debug, Default)]
pub(crate) struct DerivedGeometryReroute {
    /// 子树里必须整根重生成的派生几何单元：`a/b` → noun，按 refno 串有序。
    pub(crate) descendant_units: BTreeMap<String, String>,
    /// 从便宜位姿路径摘走的原始目标。根生成成功后必须再走统一 AABB 刷新，不能只刷根。
    pub(crate) rerouted_refnos: Vec<RefnoEnum>,
    pub(crate) warnings: Vec<String>,
}

/// 纯裁决：哪些位姿目标自己就该整根重生成（派生单元判据第 1 条）。
///
/// 生成根解析失败时保持原判并告警：那只让该分支的管段滞后到下次重生成，而让整个
/// 数据窗口失败是数据缺口——与本文件里房间面板枚举失败的处置同一口径。粗层级容器
/// （WORL/SITE/ZONE）解析不出生成根是**设计如此**，不是失败，不告警：它们脚下的
/// 派生几何单元由第 2 条兜住。
fn pose_targets_regenerating_themselves(
    targets: &[RefnoEnum],
    graph: &HashMap<RefnoEnum, OwnerNode>,
    unit_types: &[String],
) -> (Vec<RefnoEnum>, Vec<String>) {
    use crate::data_interface::generation_root::{
        GenerationNode, is_coarse_hierarchy_noun, resolve_element_generation_root,
    };

    let mut rerouted = Vec::new();
    let mut warnings = Vec::new();
    for &refno in targets {
        let root = resolve_element_generation_root(refno, unit_types, |candidate| {
            graph.get(&candidate).map(|node| GenerationNode {
                owner: node.owner,
                noun: node.noun.clone(),
                name: node.name.clone(),
            })
        });
        match root {
            Some(root) if unit_derives_geometry_from_member_positions(&root.noun) => {
                rerouted.push(refno);
            }
            Some(_) => {}
            None => {
                let is_container = graph
                    .get(&refno)
                    .is_some_and(|node| is_coarse_hierarchy_noun(&node.noun));
                if !is_container {
                    warnings.push(format!(
                        "{refno} 的生成根解析失败，位姿变更按便宜路径处理\
                         （若它是管件，该分支的隐含直管段会滞后到下次重生成）"
                    ));
                }
            }
        }
    }
    (rerouted, warnings)
}

/// 纯裁决：一棵子树快照里，哪些节点是几何由成员位置派生的交付单元
/// （派生单元判据第 2 条）。
fn select_derived_geometry_units<'a>(
    nodes: impl IntoIterator<Item = (RefnoEnum, &'a str)>,
) -> BTreeMap<String, String> {
    nodes
        .into_iter()
        .filter(|(_, noun)| unit_derives_geometry_from_member_positions(noun))
        .map(|(refno, noun)| (refno.to_pdms_str(), noun.trim().to_ascii_uppercase()))
        .collect()
}

/// 位姿目标子树里那些几何由成员位置派生的交付单元。
///
/// 子树遍历不是新增开销：执行阶段的 `update_world_transforms` 对同一批目标走的就是
/// 同一棵 `collect_pe_subtree_refnos`。计划层跑在持久化之前，读到的是**前态**层级
/// ——纯位姿变更不动 OWNER，前后态子树相同，正是这里要的。
async fn derived_geometry_units_under(
    db: &Surreal<Any>,
    targets: &[RefnoEnum],
) -> anyhow::Result<BTreeMap<String, String>> {
    use crate::data_interface::helper::{collect_pe_subtree_refnos_from, pe_thing_to_refno};
    use surrealdb::sql::Thing;

    #[derive(serde::Deserialize)]
    struct UnitRow {
        id: Thing,
        noun: String,
    }

    let noun_list = e3d_model::category::DERIVED_ROUTE_CONTAINER_NOUNS
        .iter()
        .map(|noun| format!("'{noun}'"))
        .collect::<Vec<_>>()
        .join(",");
    let subtree: Vec<RefnoEnum> = collect_pe_subtree_refnos_from(db, targets)
        .await?
        .into_iter()
        .collect();

    let mut rows = Vec::new();
    for chunk in subtree.chunks(500) {
        let keys = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut response = db
            .query(format!(
                "SELECT id, noun FROM [{keys}] WHERE record::exists(id) AND deleted != true \
                 AND string::uppercase(string::trim(noun)) IN [{noun_list}];"
            ))
            .await?
            .check()?;
        for row in response.take::<Vec<UnitRow>>(0)? {
            rows.push((pe_thing_to_refno(row.id)?, row.noun));
        }
    }
    Ok(select_derived_geometry_units(
        rows.iter().map(|(refno, noun)| (*refno, noun.as_str())),
    ))
}

/// 把生成根会派生几何的位姿变更从便宜路径上摘出来（issue #5）。
///
/// 执行计划与手动更新预览（`manual_update::preview_one_dbnum`）共用这一个入口。预览
/// 少走一步就会重现 2026-08-04 那种口径分歧：管件移动在预览里显示为「便宜路径」，
/// 执行阶段却整根重生成，而容器移动牵出的那一批分支预览里根本不出现。
pub(crate) async fn reroute_derived_geometry_units(
    db: &Surreal<Any>,
    partition: &mut OperationImpactPartition,
) -> DerivedGeometryReroute {
    use crate::data_interface::generation_root::configured_delivery_unit_types;

    let mut out = DerivedGeometryReroute::default();
    let targets: Vec<RefnoEnum> = partition.transform_refnos.iter().copied().collect();
    if targets.is_empty() {
        return out;
    }
    let unit_types = configured_delivery_unit_types();
    match crate::data_interface::manual_update::load_base_graph_on(
        db,
        targets.iter().copied().collect(),
    )
    .await
    {
        Ok(graph) => {
            let (rerouted, warnings) =
                pose_targets_regenerating_themselves(&targets, &graph, &unit_types);
            out.warnings = warnings;
            for refno in rerouted {
                partition.transform_refnos.remove(&refno);
                partition.regen_refnos.insert(refno);
                out.rerouted_refnos.push(refno);
            }
            out.rerouted_refnos.sort_unstable();
            out.rerouted_refnos.dedup();
        }
        Err(error) => out.warnings.push(format!(
            "位姿目标的持久前态 owner 图读取失败，保持便宜路径: {error:#}"
        )),
    }

    // 扫的是**改判前**的整份目标，不是剩下那些：自己已经改判的目标，其子树里再嵌一个
    // 派生几何单元的话，重生成外层那根并不会重推内层的管段。多扫出来的那条与 rollup
    // 撞车时由 `append_derived_geometry_units` 去重，代价只是一次子树遍历——而漏扫
    // 之后没有任何东西会红。
    match derived_geometry_units_under(db, &targets).await {
        Ok(units) => out.descendant_units = units,
        Err(error) => out.warnings.push(format!(
            "位姿目标的子树派生几何单元枚举失败，容器移动后其隐含直管段会滞后到\
             下次重生成: {error:#}"
        )),
    }
    out
}

/// 把容器移动牵出的派生几何单元并进 rollup 单元表。
///
/// 并进 `units` 而不是直接追加 `RegenRoot` 工作项：`units` 同时是执行阶段的生成
/// 工作单（`manual_update::collect_unit_tasks`）与 `work_items` 里 `RegenRoot` 的
/// 唯一来源，只补一边等于只做一半。rollup 已经排到的根不重复登记——那一条带着
/// 真实的变更计数，比这里合成的更有信息量。
pub(crate) fn append_derived_geometry_units(
    units: &mut Vec<DeliveryUnitSummary>,
    descendant_units: &BTreeMap<String, String>,
) {
    let known: HashSet<String> = units.iter().map(|unit| unit.root_refno.clone()).collect();
    units.extend(
        descendant_units
            .iter()
            .filter(|(refno, _)| !known.contains(*refno))
            .map(|(refno, noun)| DeliveryUnitSummary {
                root_refno: refno.clone(),
                noun: noun.clone(),
                will_generate: true,
                owner_moved: true,
                ..Default::default()
            }),
    );
}

fn durable_post_regen_aabb_refnos(rerouted: &[RefnoEnum]) -> Vec<String> {
    let mut targets = rerouted
        .iter()
        .map(RefnoEnum::to_pdms_str)
        .collect::<Vec<_>>();
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// 交付单元 rollup 眼中的净变更：只有重建类变更保留 `model_affecting`。
/// 纯位姿目标属于 `Transform` 工作项，不参与单元重生成，也不该被 rollup
/// 计进 `no_generation`。
pub(crate) fn mask_details_to_regen(
    details: &[NetChangeDetail],
    regen_refnos: &HashSet<RefnoEnum>,
) -> Vec<NetChangeDetail> {
    details
        .iter()
        .copied()
        .map(|mut detail| {
            detail.model_affecting &= regen_refnos.contains(&detail.refno);
            detail
        })
        .collect()
}

fn restore_baseline_deletes(
    details: &mut [NetChangeDetail],
    baseline_existing: &HashSet<RefnoEnum>,
) {
    for detail in details.iter_mut().filter(|detail| {
        detail.net == NetOp::Cancelled && baseline_existing.contains(&detail.refno)
    }) {
        detail.net = NetOp::Deleted;
        detail.model_affecting = true;
    }
}

async fn baseline_existing_cancelled(
    db: &Surreal<Any>,
    details: &[NetChangeDetail],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    use crate::data_interface::helper::pe_thing_to_refno;
    use surrealdb::sql::Thing;

    let cancelled = details
        .iter()
        .filter(|detail| detail.net == NetOp::Cancelled)
        .map(|detail| detail.refno)
        .collect::<Vec<_>>();
    let mut existing = HashSet::new();
    for chunk in cancelled.chunks(500) {
        let keys = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut response = db
            .query(format!(
                "SELECT VALUE id FROM [{keys}] WHERE record::exists(id);"
            ))
            .await?
            .check()?;
        for thing in response.take::<Vec<Thing>>(0)? {
            existing.insert(pe_thing_to_refno(thing)?);
        }
    }
    Ok(existing)
}

/// D12（ADR-010 已知缺口）触发器：非几何的房间结构变更。
///
/// 房间节点改名与 PANE 挂靠变更都不改任何 AABB，第 4 条的差异触发源不点火，
/// `room_relate.room_num` / `room_panel_relate` 会一直陈旧到下次启动的全量重建
/// ——而 20+ 材料表 surql 经 `fn::room_code` 直接读 room_num。
#[derive(Debug, Default)]
pub(crate) struct RoomStructuralTriggers {
    /// NAME 变更且新旧任一名字命中房间关键字的 FRMW/SBFR。
    pub renamed_rooms: Vec<RefnoEnum>,
    /// OWNER 变更（搬迁，ADR-009 口径）的 PANE。
    pub moved_panels: Vec<RefnoEnum>,
    /// `project_hd` 固定层级里的中间容器；其直接 PANE 子元素继承房间归属。
    #[cfg(feature = "project_hd")]
    pub moved_panel_containers: Vec<RefnoEnum>,
}

impl RoomStructuralTriggers {
    pub fn is_empty(&self) -> bool {
        self.renamed_rooms.is_empty() && self.moved_panels.is_empty() && {
            #[cfg(feature = "project_hd")]
            {
                self.moved_panel_containers.is_empty()
            }
            #[cfg(not(feature = "project_hd"))]
            {
                true
            }
        }
    }
}

/// NAME 变更是否触及房间语义：**旧名或新名任一**命中房间关键字即算。
///
/// 只看新名会漏「改出房间」（房间名改成普通框架名，旧边该清）；只看旧名会漏
/// 「改成房间」（普通框架改成房间名，成员该建）。关键字未配置时判不了房间性，
/// 不触发——房间功能本身（`build_room_relations`）也依赖同一份关键字。
fn name_change_hits_room_keyword(modified: &ModifiedElement, keywords: &[String]) -> bool {
    let hits = |value: &aios_core::NamedAttrValue| -> bool {
        use aios_core::NamedAttrValue;
        let name = match value {
            NamedAttrValue::StringType(s)
            | NamedAttrValue::ElementType(s)
            | NamedAttrValue::WordType(s) => s,
            _ => return false,
        };
        keywords
            .iter()
            .any(|keyword| !keyword.is_empty() && name.contains(keyword.as_str()))
    };
    for (attr, (old, new)) in modified
        .modified_attrs
        .iter()
        .chain(&modified.modified_explicit_attrs)
    {
        if normalize_attribute_name(attr) == "NAME" && (hits(old) || hits(new)) {
            return true;
        }
    }
    for (attr, value) in modified
        .added_attrs
        .iter()
        .chain(&modified.added_explicit_attrs)
    {
        if normalize_attribute_name(attr) == "NAME" && hits(value) {
            return true;
        }
    }
    for (attr, value) in modified
        .deleted_attrs
        .iter()
        .chain(&modified.deleted_explicit_attrs)
    {
        if normalize_attribute_name(attr) == "NAME" && hits(value) {
            return true;
        }
    }
    false
}

/// 从窗口操作里收集房间结构触发器（纯函数）。
///
/// 只看 `Modified`：新建的房间/面板会经几何生成 → AABB 差异触发链路；删除走
/// `DeleteCleanup` 的房间边清理（ADR-010 第 4 条的删除例外）。
pub(crate) fn collect_room_structural_triggers(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    room_keywords: &[String],
) -> RoomStructuralTriggers {
    let mut triggers = RoomStructuralTriggers::default();
    let mut seen_rooms = HashSet::new();
    let mut seen_panels = HashSet::new();
    for op in range_eles.values().flatten() {
        let EleOperationDetail::Modified(modified) = &op.detail else {
            continue;
        };
        let refno = RefnoEnum::from(op.refno);
        match modified.noun.trim().to_ascii_uppercase().as_str() {
            "PANE" => {
                let (old_owner, new_owner) = owner_change(op);
                let moved = (old_owner.is_some() || new_owner.is_some()) && old_owner != new_owner;
                if moved && seen_panels.insert(refno) {
                    triggers.moved_panels.push(refno);
                }
            }
            "FRMW" | "SBFR" => {
                if name_change_hits_room_keyword(modified, room_keywords)
                    && seen_rooms.insert(refno)
                {
                    triggers.renamed_rooms.push(refno);
                }
            }
            #[cfg(feature = "project_hd")]
            "CWALL" | "CFLOOR" => {
                let (old_owner, new_owner) = owner_change(op);
                let moved = (old_owner.is_some() || new_owner.is_some()) && old_owner != new_owner;
                if moved && seen_rooms.insert(refno) {
                    triggers.moved_panel_containers.push(refno);
                }
            }
            _ => {}
        }
    }
    triggers
}

/// 改名房间名下的全部 PANE（子 + 孙两层，与房间归属计算的层级覆盖同口径：
/// `FRMW → CWALL/CFLOOR → PANE`）。
async fn panels_under_rooms(
    db: &Surreal<Any>,
    rooms: &[RefnoEnum],
) -> anyhow::Result<Vec<RefnoEnum>> {
    use crate::data_interface::helper::pe_thing_to_refno;
    use surrealdb::sql::Thing;

    let mut panels = Vec::new();
    let mut by_scan = Vec::new();
    if rooms.len() <= INDEX_PANEL_ROOMS {
        for room in rooms {
            match panels_under_room_by_index(db, *room).await {
                Some(found) => panels.extend(found),
                None => by_scan.push(*room),
            }
        }
    } else {
        by_scan.extend_from_slice(rooms);
    }
    for chunk in by_scan.chunks(200) {
        let keys = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut response = db
            .query(format!(
                "SELECT VALUE id FROM pe WHERE noun = 'PANE' AND deleted != true \
                 AND (owner IN [{keys}] OR owner.owner IN [{keys}]);"
            ))
            .await?
            .check()?;
        for thing in response.take::<Vec<Thing>>(0)? {
            panels.push(pe_thing_to_refno(thing)?);
        }
    }
    Ok(panels)
}

/// 改名的房间不多时逐个走层级索引：一个房间是一段主键区间。房间多了，一句 `pe` 扫描比逐个问索引省。
const INDEX_PANEL_ROOMS: usize = 32;

/// 一个房间名下子 + 孙两层的 PANE，走层级索引。索引不能用、或者索引里没有这个房间时回 `None`。
async fn panels_under_room_by_index(db: &Surreal<Any>, room: RefnoEnum) -> Option<Vec<RefnoEnum>> {
    if !(room.is_valid() && room.is_latest()) {
        return None;
    }
    let root = room.refno();
    let rows = match crate::data_interface::tree_idx::subtree_rows_on(db, root, Some(&["PANE"])).await {
        Ok(rows) => rows?,
        Err(error) => {
            log::warn!("[tree_idx] 按索引取房间 {room} 的 PANE 出错，改扫 pe: {error:#}");
            return None;
        }
    };
    let segment = root.0 as i64;
    Some(
        rows.into_iter()
            .filter(|(key, ..)| {
                key.iter()
                    .position(|at| *at == segment)
                    .is_some_and(|at| (1..=2).contains(&(key.len() - 1 - at)))
            })
            .map(|(_, panel, _)| RefnoEnum::from(panel))
            .collect(),
    )
}

fn merge_structural_panel_enumeration(
    result: anyhow::Result<Vec<RefnoEnum>>,
    context: &str,
    panel_targets: &mut std::collections::BTreeSet<String>,
    rebuild_reasons: &mut Vec<String>,
) {
    match result {
        Ok(panels) => panel_targets.extend(panels.iter().map(RefnoEnum::to_pdms_str)),
        Err(error) => rebuild_reasons.push(format!("{context}: {error:#}")),
    }
}

/// `project_hd` 的中间容器只接纳直接 PANE；不要把这条查询扩成递归遍历，
/// 否则会和房间构建的固定两层拓扑产生两套语义。
#[cfg(feature = "project_hd")]
async fn panels_under_containers(
    db: &Surreal<Any>,
    containers: &[RefnoEnum],
) -> anyhow::Result<Vec<RefnoEnum>> {
    use crate::data_interface::helper::pe_thing_to_refno;
    use surrealdb::sql::Thing;

    let mut panels = Vec::new();
    for chunk in containers.chunks(200) {
        let keys = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut response = db
            .query(format!(
                "SELECT VALUE id FROM pe WHERE noun = 'PANE' AND deleted != true \
                 AND owner IN [{keys}];"
            ))
            .await?
            .check()?;
        for thing in response.take::<Vec<Thing>>(0)? {
            panels.push(pe_thing_to_refno(thing)?);
        }
    }
    Ok(panels)
}

/// CATA windows seed only deferred reverse-cascade expansion (ADR-008 / F8):
/// an edited shared catalogue/spec element must regenerate the design
/// instances that reference it, yet the element itself is never a generation
/// root — so no unit rollup, no transform and no delete-cleanup work here.
/// The `CascadeExpand` executor re-queries `ref_rev` live and enqueues the
/// derived `RegenRoot` items idempotently.
///
/// `Added` 也必须成为种子：设计侧可能早已保存了一个当时无法解析的目录 refno，
/// `ref_rev` 仍保留这条引用。目录元素后来出现时，live 反查会唤醒这些 unresolved 根。
fn build_cata_cascade_plan(
    dbnum: u32,
    end_sesno: i32,
    db_type: &str,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
) -> ModelUpdatePlan {
    let mut items = BTreeMap::new();
    for detail in merge_net_change_details(range_eles) {
        if !detail.model_affecting
            || !matches!(detail.net, NetOp::Added | NetOp::Modified | NetOp::Deleted)
        {
            continue;
        }
        insert_item(
            &mut items,
            ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::CascadeExpand,
                target_refno: detail.refno.to_pdms_str(),
                noun: String::new(),
            },
        );
    }
    ModelUpdatePlan {
        work_items: items.into_values().collect(),
        warnings: Vec::new(),
        lazy_roots: None,
        base_roots: None,
        design_refnos: Vec::new(),
        units: Vec::new(),
        room_rebuild_required: false,
        room_rebuild_reason: None,
        credential_advance: Vec::new(),
        credential_advance_degraded: None,
        // CATA 反向级联计划走 `ref_rev` 反查，不是文件窗口枚举——存活复核照旧（T412）。
        window_planned: false,
        transform_units: Vec::new(),
        unit_publish_base_sesno: None,
        unit_publish_no_model_only_roots: Vec::new(),
        unit_publish_cascade_target_roots: Vec::new(),
        cross_db_elements: BTreeMap::new(),
    }
}

/// Prepare model work before PE persistence, while the pre-update owner graph
/// and reverse-reference index are still available.
///
/// `db` / `db_option` / `data_face` 由调用方传入：这条规划链上的每一处读（子树、基线存活、
/// 面板枚举、房间关键字）都读**调用方那个库**，函数内部不再取全局 `SUL_DB` /
/// `get_db_option()` / `options::data_face()`。生产包装层在 `window_root_plan` 那边传全局。
///
/// `data_face` 是那个库的形态：形态决定它维不维护 `ref_rev`（ADR-063 D3），反查闭包要靠它。
pub(crate) async fn build_model_update_plan(
    db: &Surreal<Any>,
    db_option: &DbOption,
    data_face: crate::options::DataFace,
    dbnum: u32,
    end_sesno: i32,
    db_type: &str,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
) -> anyhow::Result<ModelUpdatePlan> {
    if db_type == "CATA" {
        return Ok(build_cata_cascade_plan(
            dbnum, end_sesno, db_type, range_eles,
        ));
    }
    if db_type != "DESI" {
        return Ok(ModelUpdatePlan::default());
    }

    let mut details = merge_net_change_details(range_eles);
    let mut baseline_warnings = Vec::new();
    match baseline_existing_cancelled(db, &details).await {
        Ok(existing) => restore_baseline_deletes(&mut details, &existing),
        Err(error) => {
            let cancelled = details
                .iter()
                .filter(|detail| detail.net == NetOp::Cancelled)
                .map(|detail| detail.refno)
                .collect::<HashSet<_>>();
            restore_baseline_deletes(&mut details, &cancelled);
            baseline_warnings.push(format!(
                "dbnum={dbnum}: baseline existence lookup failed; treating cancelled changes as deletes: {error:#}"
            ));
        }
    }
    // 删除往下传（见 `propagate_deletes_to_descendants`）。放在基线删除还原之后：
    // 「窗口内建了又删、而基线里本来就有」那种会先被还原成 `Deleted`，它名下的子孙
    // 同样要跟着走。放在 `partition_operation_impacts` 之前：分区读的就是这里的 net，
    // 晚一步的话被改判的子节点已经进了 regen/transform 集合。
    //
    // 后态 owner 取自窗口操作自己的 overlay；`build_owner_overlay` 是纯函数，不打库。
    let (post_owners, _) = crate::data_interface::manual_update::build_owner_overlay(range_eles);
    let folded = crate::data_interface::manual_update::propagate_deletes_to_descendants(
        &mut details,
        |refno| post_owners.get(&refno).and_then(|node| node.owner),
    );
    if folded > 0 {
        baseline_warnings.push(format!(
            "dbnum={dbnum}: {folded} 个变更的 owner 已在本窗口内被删除，随父改判为删除，不再排更新"
        ));
    }
    let mut partition = partition_operation_impacts(range_eles, &details);
    // issue #5：生成根从成员位置派生几何（BRAN/HANG 的隐含直管段）时，纯位姿变更也得
    // 整根重生成——便宜路径结构上算不出管段。必须排在 `mask_details_to_regen` 之前，
    // 否则改判过去的目标会被掩成非 model_affecting，rollup 看不到它，既不重生成也不再
    // 有 Transform 工作项，这一次移动就凭空消失了。
    let reroute = reroute_derived_geometry_units(db, &mut partition).await;
    let post_regen_aabb_refnos = durable_post_regen_aabb_refnos(&reroute.rerouted_refnos);
    baseline_warnings.extend(reroute.warnings);
    let OperationImpactPartition {
        regen_refnos,
        transform_refnos,
    } = partition;
    let deleted_refnos: HashSet<RefnoEnum> = details
        .iter()
        .filter(|detail| detail.net == NetOp::Deleted)
        .map(|detail| detail.refno)
        .collect();
    let deleted_refnos = topmost_deleted_refnos(&deleted_refnos, |refno| {
        post_owners.get(&refno).and_then(|node| node.owner)
    });
    let regen_details = mask_details_to_regen(&details, &regen_refnos);

    // XGEOMETRY 门（核对表 R2）的候选：位姿目标与删除目标。它们不在 `regen_details` 里
    // （已被掩掉），所以要单独交给 rollup——那里的 `OwnershipSnapshot` 是唯一不额外打库
    // 就有完整 pre/post owner 链的地方。**门只筛模型工作项，不碰 `details`**：`details`
    // 还驱动 `design_refnos`（生成前的文件补参），那是数据层不是模型层。
    let gate_candidates: HashSet<RefnoEnum> = transform_refnos
        .iter()
        .chain(deleted_refnos.iter())
        .copied()
        .collect();
    let rollup = resolve_unit_rollup_on(
        db,
        data_face,
        dbnum,
        range_eles,
        &regen_details,
        &gate_candidates,
    )
    .await?;
    let (transform_refnos, deleted_refnos) = if crate::options::model_xgeometry_gate() {
        let gated = &rollup.xgeometry_gated;
        if !gated.is_empty() {
            baseline_warnings.push(format!(
                "dbnum={dbnum}: XGEOMETRY 门挡下 {} 个模型工作目标（显式几何走另一条路，核对表 R2）",
                gated.len()
            ));
        }
        (
            transform_refnos
                .into_iter()
                .filter(|refno| !gated.contains(refno))
                .collect::<HashSet<_>>(),
            deleted_refnos
                .into_iter()
                .filter(|refno| !gated.contains(refno))
                .collect::<HashSet<_>>(),
        )
    } else {
        (transform_refnos, deleted_refnos)
    };
    let mut units = rollup.units;
    // 容器动了 → 它脚下的派生几何单元跟着重生成。必须在 `work_items_from_units`
    // 之前并进来：`units` 是 `RegenRoot` 工作项与执行阶段生成工作单的共同来源。
    append_derived_geometry_units(&mut units, &reroute.descendant_units);
    let units = units;
    let mut warnings = rollup.warnings;
    warnings.extend(baseline_warnings);
    let mut work_items = work_items_from_units(
        dbnum,
        end_sesno,
        db_type,
        &units,
        &transform_refnos,
        &deleted_refnos,
    );
    work_items.extend(
        post_regen_aabb_refnos
            .iter()
            .map(|target_refno| ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::PostRegenAabb,
                target_refno: target_refno.clone(),
                noun: String::new(),
            }),
    );
    work_items.sort_by_key(|item| (item.action, item.target_refno.clone()));
    work_items.dedup_by(|a, b| a.action == b.action && a.target_refno == b.target_refno);
    if rollup.cascade_deferred {
        let mut deferred: BTreeMap<String, ModelWorkItem> = BTreeMap::new();
        for detail in regen_details.iter().filter(|detail| detail.model_affecting) {
            deferred.insert(
                detail.refno.to_pdms_str(),
                ModelWorkItem {
                    dbnum,
                    db_type: db_type.to_string(),
                    source_end_sesno: end_sesno,
                    action: ModelWorkAction::CascadeExpand,
                    target_refno: detail.refno.to_pdms_str(),
                    noun: String::new(),
                },
            );
        }
        work_items.extend(deferred.into_values());
        work_items.sort_by_key(|item| (item.action, item.target_refno.clone()));
    }

    // D12（ADR-010 已知缺口的触发规则落地）：房间改名 → 名下全部 PANE 入队整间
    // 重算；PANE 搬迁 → 自身入队（新旧属主对应的房间都经它的整间分支收敛）。
    // 面板枚举失败降级为告警，并在尾事务持久标记全量重建要求。不能只打一行 warning：
    // 水位推进后必须留下与它共命运的恢复信号（ADR-040）。
    let room_triggers = collect_room_structural_triggers(
        range_eles,
        &crate::options::effective_room_key_words(db_option),
    );
    let mut room_rebuild_reasons = Vec::new();
    if !room_triggers.is_empty() {
        let mut panel_targets: std::collections::BTreeSet<String> = room_triggers
            .moved_panels
            .iter()
            .map(|refno| refno.to_pdms_str())
            .collect();
        if !room_triggers.renamed_rooms.is_empty() {
            merge_structural_panel_enumeration(
                panels_under_rooms(db, &room_triggers.renamed_rooms).await,
                &format!("dbnum={dbnum}: 房间改名的面板枚举失败"),
                &mut panel_targets,
                &mut room_rebuild_reasons,
            );
        }
        #[cfg(feature = "project_hd")]
        if !room_triggers.moved_panel_containers.is_empty() {
            merge_structural_panel_enumeration(
                panels_under_containers(db, &room_triggers.moved_panel_containers).await,
                &format!("dbnum={dbnum}: CWALL/CFLOOR 搬迁的 PANE 枚举失败"),
                &mut panel_targets,
                &mut room_rebuild_reasons,
            );
        }
        if !room_rebuild_reasons.is_empty() {
            warnings.extend(room_rebuild_reasons.iter().cloned());
        }
        // 面板目标从持久层拓扑枚举并随尾事务落 durable pending。房间拓扑、关系和
        // 面板产物不复制进 kv-mem；提交后的 scoped drain 读取 RocksDB 新终态。
        if !panel_targets.is_empty() {
            work_items.extend(panel_targets.into_iter().map(|target| ModelWorkItem {
                dbnum,
                db_type: db_type.to_string(),
                source_end_sesno: end_sesno,
                action: ModelWorkAction::RoomRecalcPanel,
                target_refno: target,
                noun: "PANE".to_string(),
            }));
            work_items.sort_by_key(|item| (item.action, item.target_refno.clone()));
            work_items.dedup_by(|a, b| a.action == b.action && a.target_refno == b.target_refno);
        }
    }
    let mut design_refnos = details
        .iter()
        .filter(|detail| matches!(detail.net, NetOp::Added | NetOp::Modified))
        .map(|detail| detail.refno.to_pdms_str())
        .collect::<Vec<_>>();
    design_refnos.sort_unstable();
    design_refnos.dedup();
    let room_rebuild_reason =
        (!room_rebuild_reasons.is_empty()).then(|| room_rebuild_reasons.join("; "));
    Ok(ModelUpdatePlan {
        work_items,
        warnings,
        lazy_roots: None,
        base_roots: None,
        design_refnos,
        units,
        room_rebuild_required: room_rebuild_reason.is_some(),
        room_rebuild_reason,
        credential_advance: Vec::new(),
        credential_advance_degraded: None,
        // 这是 PE 图上溯的老规划器：它的根来自窗口**之前**的 `pe_owner`，所以
        // `apply_one` 仍要对它跑 T 端存活复核（T412）。
        window_planned: false,
        transform_units: Vec::new(),
        unit_publish_base_sesno: None,
        unit_publish_no_model_only_roots: Vec::new(),
        unit_publish_cascade_target_roots: Vec::new(),
        cross_db_elements: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use aios_core::SUL_DB;

    use super::*;

    /// `parse` 是 `as_str` 的逆。漏一条的话，那种 action 的死信从 HTTP 复活端点
    /// 送进来会被当成非法参数拒绝——表里躺着行，接口却说没有这种东西。
    #[test]
    fn action_names_roundtrip_through_parse() {
        const ALL_ACTIONS: [ModelWorkAction; 8] = [
            ModelWorkAction::RegenRoot,
            ModelWorkAction::Transform,
            ModelWorkAction::DeleteCleanup,
            ModelWorkAction::CascadeExpand,
            ModelWorkAction::PostRegenAabb,
            ModelWorkAction::RoomRecalcElement,
            ModelWorkAction::RoomRecalcPanel,
            ModelWorkAction::RoomOnly,
        ];
        for action in ALL_ACTIONS {
            assert_eq!(
                ModelWorkAction::parse(action.as_str()),
                Some(action),
                "{} 必须能被 parse 解析回来",
                action.as_str()
            );
        }
        assert_eq!(ModelWorkAction::parse("no_such_action"), None);
    }

    #[test]
    fn work_items_are_deduped_and_sorted_by_action_and_target() {
        let root = DeliveryUnitSummary {
            root_refno: "1/5".into(),
            noun: "BRAN".into(),
            will_generate: true,
            ..Default::default()
        };
        let duplicate = root.clone();
        let transform = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 9));
        let deleted = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 7));

        let items = work_items_from_units(
            1,
            42,
            "DESI",
            &[root, duplicate],
            &HashSet::from([transform]),
            &HashSet::from([deleted]),
        );

        assert_eq!(items.len(), 3);
        assert_eq!(items[0].action, ModelWorkAction::RegenRoot);
        assert_eq!(items[1].action, ModelWorkAction::Transform);
        assert_eq!(items[2].action, ModelWorkAction::DeleteCleanup);
    }

    /// 缓存失效按根补齐（ADR-010 残余）：只取 `RegenRoot` 的目标，其余 action
    /// 的目标要么本来就在「变更元素 + 属主」失效集里，要么与子树快照无关；
    /// 解析不了的根字符串跳过而不是拖垮整批。
    #[test]
    fn regen_root_refnos_extract_only_parseable_regen_targets() {
        let item = |action: ModelWorkAction, target: &str| ModelWorkItem {
            dbnum: 1,
            db_type: "DESI".into(),
            source_end_sesno: 42,
            action,
            target_refno: target.into(),
            noun: "ZONE".into(),
        };
        let plan = ModelUpdatePlan {
            work_items: vec![
                item(ModelWorkAction::RegenRoot, "1/5"),
                item(ModelWorkAction::Transform, "1/9"),
                item(ModelWorkAction::RoomRecalcPanel, "1/7"),
                item(ModelWorkAction::RegenRoot, "not-a-refno"),
            ],
            ..Default::default()
        };

        assert_eq!(
            plan.regen_root_refnos(),
            vec![RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 5))]
        );
    }

    #[test]
    fn cancelled_net_change_removes_its_work_target() {
        let kept = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 3));
        let cancelled = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 4));
        let mut refnos = HashSet::from([kept, cancelled]);

        discard_cancelled(
            &mut refnos,
            &[
                NetChangeDetail {
                    refno: kept,
                    net: NetOp::Modified,
                    model_affecting: true,
                },
                NetChangeDetail {
                    refno: cancelled,
                    net: NetOp::Cancelled,
                    model_affecting: true,
                },
            ],
        );

        assert_eq!(refnos, HashSet::from([kept]));
    }

    /// 分区是预览与执行计划共用的唯一事实源（预览曾把容器位姿变更错报成
    /// `no_generation`「跳过模型生成」，执行计划却会为它建 `Transform` 工作项）。
    /// 位姿/重建归属、取消剔除、同元素重建吞并位姿，都钉在这里。
    #[test]
    fn partition_splits_pose_from_regen_and_respects_cancellation() {
        // 入口丢弃门的测试覆盖是进程级的，只有 `set` 一侧拿锁，读的一侧不拿：别的测试
        // （同模块的 `no_geometry_entry_gate_only_removes_model_work`、`options` 的开关测试）
        // 把门按开的那一窗里，这里的 `SCOM` 会被当无几何入口整个丢掉。持着覆盖才与它们互斥，
        // 所以把门钉在关。
        let _gate_off = crate::options::ModelEntryDropNoGeometryOverride::set(false);
        let pose = aios_core::RefU64((1u64 << 32) | 11);
        let geom = aios_core::RefU64((1u64 << 32) | 12);
        let both = aios_core::RefU64((1u64 << 32) | 13);
        let gone = aios_core::RefU64((1u64 << 32) | 14);

        let range_eles = BTreeMap::from([
            (
                41,
                vec![modified_op(pose, 41, "POS"), modified_op(geom, 41, "DIAM")],
            ),
            (
                42,
                vec![
                    modified_op(both, 42, "POS"),
                    modified_op(both, 42, "DIAM"),
                    modified_op(gone, 42, "POS"),
                ],
            ),
        ]);
        let details = [
            NetChangeDetail {
                refno: RefnoEnum::from(pose),
                net: NetOp::Modified,
                model_affecting: true,
            },
            NetChangeDetail {
                refno: RefnoEnum::from(geom),
                net: NetOp::Modified,
                model_affecting: true,
            },
            NetChangeDetail {
                refno: RefnoEnum::from(both),
                net: NetOp::Modified,
                model_affecting: true,
            },
            NetChangeDetail {
                refno: RefnoEnum::from(gone),
                net: NetOp::Cancelled,
                model_affecting: true,
            },
        ];

        let partition = partition_operation_impacts(&range_eles, &details);
        assert_eq!(
            partition.transform_refnos,
            HashSet::from([RefnoEnum::from(pose)]),
            "纯位姿目标独立成集；被取消的（gone）与被重建吞并的（both）都不在"
        );
        assert_eq!(
            partition.regen_refnos,
            HashSet::from([RefnoEnum::from(geom), RefnoEnum::from(both)]),
            "几何变更与「位姿+几何」都归重建"
        );
    }

    /// C1-6 后半条：同一条已知无几何变化，关门保持历史 Regen；开门后模型分区为空。
    /// 原始操作与数据层 details 不被改写。
    #[test]
    fn no_geometry_entry_gate_only_removes_model_work() {
        let refno = aios_core::RefU64((1u64 << 32) | 21);
        let mut op = modified_op(refno, 42, "MYSTERY");
        let EleOperationDetail::Modified(modified) = &mut op.detail else {
            unreachable!()
        };
        modified.noun = "DB".into();
        let range_eles = BTreeMap::from([(42, vec![op])]);
        let details = vec![NetChangeDetail {
            refno: RefnoEnum::from(refno),
            net: NetOp::Modified,
            model_affecting: true,
        }];

        {
            let _off = crate::options::ModelEntryDropNoGeometryOverride::set(false);
            let partition = partition_operation_impacts(&range_eles, &details);
            assert_eq!(
                partition.regen_refnos,
                HashSet::from([RefnoEnum::from(refno)])
            );
        }
        {
            let _on = crate::options::ModelEntryDropNoGeometryOverride::set(true);
            let partition = partition_operation_impacts(&range_eles, &details);
            assert!(partition.regen_refnos.is_empty());
            assert!(partition.transform_refnos.is_empty());
        }
        assert_eq!(range_eles[&42][0].get_noun_type(), "DB");
        assert_eq!(details.len(), 1);
        assert!(details[0].model_affecting, "数据层明细不得被模型门改写");
    }

    /// 哪些交付单元的几何由成员位置派生（issue #5）。
    ///
    /// 写宽一条的后果是把大量本可以走便宜路径的移动升级成整根重生成；写窄一条的后果
    /// 是管段继续停在旧位置，而且没有任何测试会红。
    #[test]
    fn only_units_with_implicit_tubing_regenerate_on_a_member_move() {
        // 隐含直管段挂在 E3D 确认的路由容器名下，几何由成员的 arrive/leave 点推导。
        assert!(unit_derives_geometry_from_member_positions("BRAN"));
        assert!(!unit_derives_geometry_from_member_positions("HANG"));
        assert!(!unit_derives_geometry_from_member_positions("SUPC"));
        for noun in ["LUG", "TRUNNI"] {
            assert!(unit_derives_geometry_from_member_positions(noun));
        }
        assert!(unit_derives_geometry_from_member_positions(" bran "));
        // 这些单元没有派生几何，移动它们只需刷新实例变换。
        for noun in ["EQUI", "SUPPO", "PANE", "STRU", ""] {
            assert!(
                !unit_derives_geometry_from_member_positions(noun),
                "{noun} 没有由成员位置派生的几何，不该被升级成整根重生成"
            );
        }
    }

    /// U-E3：设备子件位移走便宜路径——EQUI 不带隐含管身，挪它的子件（NOZZ/BOX/CYLI/SUBE）
    /// 既不改判整根重生成（第 1 条：子件的生成根 EQUI 不是派生几何单元），也不牵出任何
    /// 子树派生单元（第 2 条），因此只留 `TransformOnly` + 其 `PostRegenAabb` 伴随项。
    /// 与管道对照：BRAN 是派生几何单元，挪它的 FTUB 会把 BRAN 拉进整根重生成。
    #[test]
    fn equipment_sub_element_move_stays_cheap_without_implied_tubing() {
        let graph = sample_hierarchy();
        let unit_types = default_unit_types();

        // 设备侧：NOZZ 是 EQUI 的子件；两条判据都判「无派生几何」。
        let nozz = node_refno(31);
        assert_eq!(
            derived_unit_at_or_above(&graph, nozz),
            None,
            "NOZZ 之上没有派生几何单元（EQUI 不派生管身），便宜路径足够"
        );
        assert!(
            derived_units_in_subtree(&graph, nozz).is_empty(),
            "NOZZ 脚下也没有派生几何单元"
        );
        let (rerouted, _) = pose_targets_regenerating_themselves(&[nozz], &graph, &unit_types);
        assert!(
            rerouted.is_empty(),
            "挪 NOZZ 不该把自己（或 EQUI 根）改判成整根重生成：{rerouted:?}"
        );

        // 管道侧对照：FTUB 之上就是派生几何单元 BRAN，挪它必须把 BRAN 拉进重生成。
        let ftub = node_refno(13);
        assert_eq!(
            derived_unit_at_or_above(&graph, ftub),
            Some(node_refno(11).to_pdms_str()),
            "FTUB 之上的 BRAN 派生管身，挪成员要整根重推"
        );
    }

    /// 改判必须排在 `mask_details_to_regen` 之前。
    ///
    /// 顺序反了不是「少改一点」而是**把这次移动整个弄丢**：改判过去的目标会被掩成
    /// 非 `model_affecting`，rollup 看不到它、不建 `RegenRoot`，而它同时已经从
    /// transform 集里被摘走、也不再有 `Transform` 工作项。
    ///
    /// 子树那半（`append_derived_geometry_units`）则必须排在 `work_items_from_units`
    /// **之前**：`units` 是 `RegenRoot` 工作项的唯一来源，晚一步并进去等于只改了报告
    /// 不改工作。
    #[test]
    fn the_reroute_runs_before_the_rollup_mask() {
        let source = include_str!("model_update_plan.rs");
        let body = source
            .split_once("pub(crate) async fn build_model_update_plan(")
            .expect("build_model_update_plan 必须存在")
            .1;

        let partition_at = body
            .find("partition_operation_impacts(range_eles, &details)")
            .expect("先分区");
        let reroute_at = body
            .find("reroute_derived_geometry_units(db, &mut partition)")
            .expect("再按生成根改判");
        let mask_at = body
            .find("mask_details_to_regen(&details, &regen_refnos)")
            .expect("最后才掩码给 rollup");
        let append_at = body
            .find("append_derived_geometry_units(&mut units,")
            .expect("子树里的派生几何单元要并进 units");
        let work_items_at = body
            .find("work_items_from_units(")
            .expect("再由 units 排工作项");

        assert!(
            partition_at < reroute_at && reroute_at < mask_at,
            "改判必须夹在分区与掩码之间: {body}"
        );
        assert!(
            append_at < work_items_at,
            "子树派生几何单元必须先并进 units 再排工作项: {body}"
        );
    }

    /// 改判要对**改判前**的整份位姿目标扫子树。
    ///
    /// 只扫剩下那些的话，自己已经改判的目标其子树里再嵌一个派生几何单元就会漏——
    /// 重生成外层那根不会重推内层的管段。这条与 `no_pose_change_anywhere_…` 配对：
    /// 那条钉判据，这条钉判据真的被接在了生产路径上。
    #[test]
    fn the_subtree_scan_covers_every_pose_target() {
        let source = include_str!("model_update_plan.rs");
        let body = source
            .split_once("async fn reroute_derived_geometry_units(")
            .expect("reroute_derived_geometry_units 必须存在")
            .1;
        let body = body
            .split_once("fn append_derived_geometry_units(")
            .expect("函数体到下一个定义为止")
            .0;

        assert!(
            body.contains("derived_geometry_units_under(db, &targets)"),
            "子树扫描必须吃改判前的整份目标: {body}"
        );
    }

    /// 造一棵前态 owner 图：`(id, owner, noun)`。
    fn owner_graph(rows: &[(u64, Option<u64>, &str)]) -> HashMap<RefnoEnum, OwnerNode> {
        rows.iter()
            .map(|(id, owner, noun)| {
                (
                    node_refno(*id),
                    OwnerNode {
                        owner: owner.map(node_refno),
                        noun: (*noun).to_string(),
                        name: format!("/{noun}-{id}"),
                    },
                )
            })
            .collect()
    }

    fn node_refno(id: u64) -> RefnoEnum {
        RefnoEnum::from(aios_core::RefU64((1u64 << 32) | id))
    }

    /// 一棵覆盖真实形态的层级：管道（PIPE→BRAN→元件）、支吊架（STRU→FRMW→HANG→
    /// 成员）、设备（EQUI→NOZZ）、独立支撑（SUPPO）各一支，全挂在同一个 ZONE 下。
    fn sample_hierarchy() -> HashMap<RefnoEnum, OwnerNode> {
        owner_graph(&[
            (1, None, "WORL"),
            (2, Some(1), "SITE"),
            (3, Some(2), "ZONE"),
            (10, Some(3), "PIPE"),
            (11, Some(10), "BRAN"),
            (12, Some(11), "ELBO"),
            (13, Some(11), "FTUB"),
            (20, Some(3), "STRU"),
            (21, Some(20), "FRMW"),
            (22, Some(21), "HANG"),
            (23, Some(22), "ATTA"),
            (30, Some(3), "EQUI"),
            (31, Some(30), "NOZZ"),
            (40, Some(3), "SUPPO"),
        ])
    }

    fn default_unit_types() -> Vec<String> {
        crate::data_interface::generation_root::DEFAULT_DELIVERY_UNIT_TYPES
            .iter()
            .map(|noun| noun.to_string())
            .collect()
    }

    /// `refno` 自己 + 它在 `graph` 里的全部后代。
    fn subtree_of(graph: &HashMap<RefnoEnum, OwnerNode>, refno: RefnoEnum) -> Vec<RefnoEnum> {
        let mut out = vec![refno];
        let mut cursor = 0;
        while cursor < out.len() {
            let parent = out[cursor];
            cursor += 1;
            out.extend(
                graph
                    .iter()
                    .filter(|(_, node)| node.owner == Some(parent))
                    .map(|(child, _)| *child),
            );
        }
        out
    }

    /// 子树扫描在 `graph` 上的等价物（真库里由 `derived_geometry_units_under` 查 pe）。
    fn derived_units_in_subtree(
        graph: &HashMap<RefnoEnum, OwnerNode>,
        refno: RefnoEnum,
    ) -> BTreeMap<String, String> {
        let nodes = subtree_of(graph, refno);
        select_derived_geometry_units(
            nodes
                .iter()
                .filter_map(|node| graph.get(node).map(|entry| (*node, entry.noun.as_str()))),
        )
    }

    /// 自身或最近祖先里的派生几何单元。
    fn derived_unit_at_or_above(
        graph: &HashMap<RefnoEnum, OwnerNode>,
        refno: RefnoEnum,
    ) -> Option<String> {
        let mut current = Some(refno);
        while let Some(node_refno) = current {
            let node = graph.get(&node_refno)?;
            if unit_derives_geometry_from_member_positions(&node.noun) {
                return Some(node_refno.to_pdms_str());
            }
            current = node.owner;
        }
        None
    }

    /// 第 1 条判据的真值表：**目标自己**该不该改判整根重生成。
    ///
    /// 容器（ZONE/SITE/WORL）解析不出生成根是设计如此，不该告警——它们脚下的管段
    /// 由第 2 条兜住。只有真正断链的目标才值得喊一声。
    #[test]
    fn pose_target_regenerates_itself_only_inside_a_derived_geometry_unit() {
        let graph = sample_hierarchy();
        let unit_types = default_unit_types();
        let broken = node_refno(99);

        let expect = |id: u64, regen: bool, warn: bool| {
            let refno = node_refno(id);
            let (rerouted, warnings) =
                pose_targets_regenerating_themselves(&[refno], &graph, &unit_types);
            let noun = graph
                .get(&refno)
                .map_or("<缺失>", |node| node.noun.as_str());
            assert_eq!(
                rerouted == vec![refno],
                regen,
                "移动 {noun}({id}) 是否应改判整根重生成"
            );
            assert_eq!(!warnings.is_empty(), warn, "移动 {noun}({id}) 是否应告警");
        };

        // 落在派生几何单元里 → 整根重生成（管段是成员位置的函数）。
        expect(12, true, false); // ELBO：issue #5 报的就是这一条
        expect(13, true, false); // FTUB：不是交付单元，上溯到 BRAN
        expect(11, true, false); // BRAN 自己被整条挪走
        expect(23, false, false); // ATTA：HANG 成员实体只刷新自身变换
        expect(22, false, false); // HANG 不派生跨成员管身
        // 在派生几何单元**之上** → 保留便宜路径，由子树扫描兜底，不告警。
        expect(10, false, false); // PIPE
        expect(20, false, false); // STRU
        expect(3, false, false); // ZONE：容器，解析不出根是设计如此
        expect(2, false, false); // SITE
        expect(1, false, false); // WORL
        // 与派生几何无关的单元 → 原判，便宜路径就够。
        expect(30, false, false); // EQUI
        expect(31, false, false); // NOZZ
        expect(40, false, false); // SUPPO
        // 真正断链的目标才告警。
        let (rerouted, warnings) =
            pose_targets_regenerating_themselves(&[broken], &graph, &unit_types);
        assert!(rerouted.is_empty());
        assert_eq!(warnings.len(), 1, "owner 链断了要喊一声: {warnings:?}");
    }

    #[test]
    fn rerouted_pose_targets_are_kept_as_a_deterministic_post_regen_aabb_set() {
        let first = node_refno(12);
        let second = node_refno(13);
        assert_eq!(
            durable_post_regen_aabb_refnos(&[second, first, second]),
            vec![first.to_pdms_str(), second.to_pdms_str()]
        );
    }

    /// 第 2 条判据：子树扫描只挑派生几何单元，一个不多一个不少。
    #[test]
    fn the_subtree_scan_picks_exactly_the_units_with_implied_tubing() {
        let graph = sample_hierarchy();
        let bran = node_refno(11).to_pdms_str();

        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(3))
                .into_keys()
                .collect::<Vec<_>>(),
            vec![bran.clone()],
            "挪 ZONE：只重生成 E3D 确认会派生管身的 BRAN"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(10))
                .into_keys()
                .collect::<Vec<_>>(),
            vec![bran.clone()],
            "挪 PIPE：只牵动它自己那条分支"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(20))
                .into_keys()
                .collect::<Vec<_>>(),
            Vec::<String>::new(),
            "挪 STRU：HANG 子件走常规变换，不生成跨成员管身"
        );
        assert!(
            derived_units_in_subtree(&graph, node_refno(30)).is_empty(),
            "挪 EQUI：没有派生几何，便宜路径就够"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(11))
                .into_keys()
                .collect::<Vec<_>>(),
            vec![bran],
            "BRAN 自己在扫描里也认得出来（第 1 条失手时的兜底）"
        );
        assert!(
            derived_units_in_subtree(&graph, node_refno(12)).is_empty(),
            "叶子元件脚下没有任何单元"
        );
    }

    /// issue #5 的完整口径：树上**任何**一个位置发生纯位姿变更，所有几何依赖它的
    /// 隐含直管段都必须有人重推。
    ///
    /// 依赖关系只有两个方向：管段所在的单元包着这个目标（祖先链上最近的那个），或者
    /// 管段所在的单元被这个目标包着（子树里的全部）。两条判据各管一头，合起来必须
    /// 严丝合缝。只修元素那半的话，`PIPE`/`STRU`/`ZONE`/`SITE`/`WORL` 五行会红——
    /// 那正是 issue #5 留下的口子。
    #[test]
    fn no_pose_change_anywhere_leaves_implied_tubing_behind() {
        let graph = sample_hierarchy();
        let unit_types = default_unit_types();

        for (&moved, node) in &graph {
            let mut expected: BTreeSet<String> = derived_units_in_subtree(&graph, moved)
                .into_keys()
                .collect();
            expected.extend(derived_unit_at_or_above(&graph, moved));

            let (rerouted, _) = pose_targets_regenerating_themselves(&[moved], &graph, &unit_types);
            let mut actual: BTreeSet<String> = derived_units_in_subtree(&graph, moved)
                .into_keys()
                .collect();
            if !rerouted.is_empty() {
                actual.extend(derived_unit_at_or_above(&graph, moved));
            }

            assert_eq!(
                actual, expected,
                "挪 {}({moved}) 之后，这些单元的隐含直管段没人重推",
                node.noun
            );
        }
    }

    /// 子树牵出来的单元要真的变成生成工作，且不覆盖 rollup 自己排到的那一条。
    #[test]
    fn derived_units_join_the_worklist_without_shadowing_the_rollup() {
        let bran = node_refno(11).to_pdms_str();
        let hang = node_refno(22).to_pdms_str();
        let mut units = vec![DeliveryUnitSummary {
            root_refno: bran.clone(),
            noun: "BRAN".into(),
            modified: 3,
            model_affecting: 3,
            will_generate: true,
            ..Default::default()
        }];

        append_derived_geometry_units(
            &mut units,
            &BTreeMap::from([
                (bran.clone(), "BRAN".to_string()),
                (hang.clone(), "HANG".to_string()),
            ]),
        );

        assert_eq!(units.len(), 2, "rollup 已经排到的根不重复登记");
        let rolled = units.iter().find(|unit| unit.root_refno == bran).unwrap();
        assert_eq!(
            rolled.modified, 3,
            "rollup 那条带着真实计数，不能被合成条覆盖"
        );
        assert!(!rolled.owner_moved);

        let pulled = units.iter().find(|unit| unit.root_refno == hang).unwrap();
        assert!(pulled.will_generate, "祖先动了也要真的重生成");
        assert!(pulled.owner_moved, "计数全 0 是语义，靠这个标志说清楚");
        assert_eq!(pulled.model_affecting, 0);

        // 并进 units 之后才算数：RegenRoot 工作项只从 units 来。
        let items = work_items_from_units(1, 42, "DESI", &units, &HashSet::new(), &HashSet::new());
        assert_eq!(
            items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ModelWorkAction::RegenRoot, bran.as_str()),
                (ModelWorkAction::RegenRoot, hang.as_str()),
            ]
        );
    }

    /// rollup 的输入必须只保留重建类 model_affecting：纯位姿目标不参与单元重
    /// 生成，也绝不能被 rollup 计进 `no_generation`（那是预览误报的根源）。
    #[test]
    fn mask_details_keeps_only_regen_class_model_affecting() {
        let pose = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 21));
        let geom = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 22));
        let details = [
            NetChangeDetail {
                refno: pose,
                net: NetOp::Modified,
                model_affecting: true,
            },
            NetChangeDetail {
                refno: geom,
                net: NetOp::Modified,
                model_affecting: true,
            },
        ];

        let masked = mask_details_to_regen(&details, &HashSet::from([geom]));
        assert_eq!(masked.len(), 2, "净变更一条不丢，只掩掉调度语义");
        assert!(
            !masked
                .iter()
                .find(|d| d.refno == pose)
                .unwrap()
                .model_affecting,
            "纯位姿目标在 rollup 眼中不再 model_affecting"
        );
        assert!(
            masked
                .iter()
                .find(|d| d.refno == geom)
                .unwrap()
                .model_affecting
        );
    }

    /// 父被删时，子不该再单排一条 `DeleteCleanup`：执行侧本来就递归整棵子树。
    ///
    /// 一次删掉一个几百件的 EQUI，不收敛的话队列里会多出几百条互相覆盖的行，
    /// 每一条都把同一棵子树重新收集、级联、清一遍房间边。
    #[test]
    fn a_deleted_subtree_collapses_to_its_topmost_element() {
        let equi = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24778));
        let child = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24779));
        let grandchild = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24780));
        let zone = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24775));
        let owners = HashMap::from([(equi, zone), (child, equi), (grandchild, child)]);

        let topmost = topmost_deleted_refnos(&HashSet::from([equi, child, grandchild]), |refno| {
            owners.get(&refno).copied()
        });

        assert_eq!(topmost, HashSet::from([equi]));
    }

    /// dbnum=8000 的可重复夹具口径：sesno 25 先删 EQUI 下的节点，sesno 26 再删
    /// EQUI。会话合并必须保留两个墓碑，而调度收敛只留下父 EQUI 的一条递归清理。
    #[test]
    fn child_delete_then_parent_delete_across_sessions_schedules_only_the_parent() {
        let equi = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24778));
        let child = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24779));
        let zone = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24775));
        let range = BTreeMap::from([
            (
                25,
                vec![EleOperationData::new(
                    child.refno(),
                    25,
                    EleOperationDetail::Deleted,
                )],
            ),
            (
                26,
                vec![EleOperationData::new(
                    equi.refno(),
                    26,
                    EleOperationDetail::Deleted,
                )],
            ),
        ]);

        let merged = crate::data_interface::manual_update::merge_net_change_details(&range);
        let deleted = merged
            .iter()
            .filter(|detail| detail.net == NetOp::Deleted)
            .map(|detail| detail.refno)
            .collect::<HashSet<_>>();
        assert_eq!(deleted, HashSet::from([child, equi]));

        let owners = HashMap::from([(child, equi), (equi, zone)]);
        let topmost = topmost_deleted_refnos(&deleted, |refno| owners.get(&refno).copied());
        assert_eq!(topmost, HashSet::from([equi]));

        let work = work_items_from_units(8000, 26, "DESI", &[], &HashSet::new(), &topmost);
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].action, ModelWorkAction::DeleteCleanup);
        assert_eq!(work[0].target_refno, equi.to_pdms_str());
        assert_eq!(work[0].source_end_sesno, 26);
    }

    /// owner 解不出来时保留：宁可多排一条幂等的清理，也不能因为链断了漏掉它。
    #[test]
    fn a_delete_with_an_unresolvable_owner_is_kept() {
        let orphan = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 9));
        let topmost = topmost_deleted_refnos(&HashSet::from([orphan]), |_| None);
        assert_eq!(topmost, HashSet::from([orphan]));
    }

    #[test]
    fn add_then_delete_of_a_baseline_element_remains_a_delete() {
        let refno = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 4));
        let mut details = vec![NetChangeDetail {
            refno,
            net: NetOp::Cancelled,
            model_affecting: false,
        }];

        restore_baseline_deletes(&mut details, &HashSet::from([refno]));

        assert_eq!(details[0].net, NetOp::Deleted);
        assert!(details[0].model_affecting);
    }

    fn modified_op(refno: aios_core::RefU64, sesno: u32, attr: &str) -> EleOperationData {
        use aios_core::NamedAttrValue;
        let mut modified_attrs = std::collections::HashMap::new();
        modified_attrs.insert(
            attr.to_string(),
            (
                NamedAttrValue::StringType("old".into()),
                NamedAttrValue::StringType("new".into()),
            ),
        );
        EleOperationData::new(
            refno,
            sesno,
            EleOperationDetail::Modified(ModifiedElement {
                current_data: Default::default(),
                added_attrs: Default::default(),
                deleted_attrs: Default::default(),
                modified_attrs,
                added_explicit_attrs: Default::default(),
                deleted_explicit_attrs: Default::default(),
                modified_explicit_attrs: Default::default(),
                added_uda_attrs: Default::default(),
                deleted_uda_attrs: Default::default(),
                modified_uda_attrs: Default::default(),
                noun: "SCOM".to_string(),
                children_changed: None,
            }),
        )
    }

    /// 指定 noun 与某个属性 (旧值, 新值) 的修改操作，D12 触发器测试用。
    fn room_modified_op(
        refno: aios_core::RefU64,
        noun: &str,
        attr: &str,
        old_value: aios_core::NamedAttrValue,
        new_value: aios_core::NamedAttrValue,
    ) -> EleOperationData {
        let mut op = modified_op(refno, 42, attr);
        let EleOperationDetail::Modified(modified) = &mut op.detail else {
            unreachable!()
        };
        modified.noun = noun.to_string();
        modified
            .modified_attrs
            .insert(attr.to_string(), (old_value, new_value));
        op
    }

    /// D12：房间改名（新旧任一名字命中关键字）触发 renamed_rooms；PANE 搬迁
    /// （OWNER 变更）触发 moved_panels；普通 FRMW 改名与 PANE 的普通属性变更
    /// 都不触发——触发面失控的话，一次结构库批量改名会给每个 FRMW 名下的
    /// 面板都排整间重算。
    #[test]
    fn room_renames_and_panel_moves_trigger_panel_recalc() {
        use aios_core::NamedAttrValue;

        let room = aios_core::RefU64((1u64 << 32) | 11);
        let plain_frame = aios_core::RefU64((1u64 << 32) | 12);
        let renamed_out = aios_core::RefU64((1u64 << 32) | 13);
        let panel = aios_core::RefU64((1u64 << 32) | 14);
        let idle_panel = aios_core::RefU64((1u64 << 32) | 15);
        #[cfg(feature = "project_hd")]
        let cwall = aios_core::RefU64((1u64 << 32) | 16);
        #[cfg(feature = "project_hd")]
        let cfloor = aios_core::RefU64((1u64 << 32) | 17);

        let ops = BTreeMap::from([(
            42u32,
            vec![
                // 普通框架名 → 房间名：改成房间，要触发。
                room_modified_op(
                    room,
                    "FRMW",
                    "NAME",
                    NamedAttrValue::StringType("/1RX-FRAME-01".into()),
                    NamedAttrValue::StringType("/1RX-RM03-R301".into()),
                ),
                // 与房间无关的框架改名：不触发。
                room_modified_op(
                    plain_frame,
                    "FRMW",
                    "NAME",
                    NamedAttrValue::StringType("/1RX-FRAME-02".into()),
                    NamedAttrValue::StringType("/1RX-FRAME-03".into()),
                ),
                // 房间名 → 普通名：改出房间，旧边要清，同样触发。
                room_modified_op(
                    renamed_out,
                    "SBFR",
                    "NAME",
                    NamedAttrValue::StringType("/1RX-RM07-R701".into()),
                    NamedAttrValue::StringType("/1RX-FRAME-07".into()),
                ),
                // PANE 搬迁（OWNER 变更）：触发整间重算。
                room_modified_op(
                    panel,
                    "PANE",
                    "OWNER",
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 21)),
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 22)),
                ),
                // PANE 的普通属性变更：不触发（几何类变更走 AABB 差异链路）。
                room_modified_op(
                    idle_panel,
                    "PANE",
                    "DESC",
                    NamedAttrValue::StringType("old".into()),
                    NamedAttrValue::StringType("new".into()),
                ),
                #[cfg(feature = "project_hd")]
                room_modified_op(
                    cwall,
                    "CWALL",
                    "OWNER",
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 21)),
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 22)),
                ),
                #[cfg(feature = "project_hd")]
                room_modified_op(
                    cfloor,
                    "CFLOOR",
                    "OWNER",
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 21)),
                    NamedAttrValue::RefU64Type(aios_core::RefU64((1u64 << 32) | 23)),
                ),
            ],
        )]);

        let triggers = collect_room_structural_triggers(&ops, &["-RM".to_string()]);
        assert_eq!(
            triggers.renamed_rooms,
            vec![RefnoEnum::from(room), RefnoEnum::from(renamed_out)],
            "改成房间与改出房间都要触发"
        );
        assert_eq!(triggers.moved_panels, vec![RefnoEnum::from(panel)]);
        #[cfg(feature = "project_hd")]
        assert_eq!(
            triggers.moved_panel_containers,
            vec![RefnoEnum::from(cwall), RefnoEnum::from(cfloor)],
            "中间容器搬迁必须把直接 PANE 子元素送入结构枚举"
        );
    }

    /// 关键字未配置时判不了房间性：一个都不触发（与房间功能本身的依赖一致），
    /// 而不是退化成「所有 FRMW 改名都排任务」。
    #[test]
    fn room_triggers_stay_silent_without_keywords() {
        use aios_core::NamedAttrValue;

        let ops = BTreeMap::from([(
            42u32,
            vec![room_modified_op(
                aios_core::RefU64((1u64 << 32) | 11),
                "FRMW",
                "NAME",
                NamedAttrValue::StringType("/1RX-RM03-R301".into()),
                NamedAttrValue::StringType("/1RX-RM03-R302".into()),
            )],
        )]);

        let triggers = collect_room_structural_triggers(&ops, &[]);
        assert!(triggers.is_empty(), "{triggers:?}");
    }

    #[test]
    fn structural_panel_enumeration_failure_keeps_valid_targets_and_requests_rebuild() {
        let preserved = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 14));
        let mut targets = std::collections::BTreeSet::from([preserved.to_pdms_str()]);
        let mut reasons = Vec::new();
        merge_structural_panel_enumeration(
            Err(anyhow::anyhow!("decode failed")),
            "dbnum=8000: 房间改名的面板枚举失败",
            &mut targets,
            &mut reasons,
        );
        assert_eq!(
            targets,
            std::collections::BTreeSet::from([preserved.to_pdms_str()])
        );
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("decode failed"));
    }

    fn live_modified_op(
        refno: RefnoEnum,
        owner: RefnoEnum,
        noun: &str,
        attr: &str,
    ) -> EleOperationData {
        let mut op = modified_op(refno.refno(), 42, attr);
        let EleOperationDetail::Modified(modified) = &mut op.detail else {
            unreachable!()
        };
        modified.current_data.owner = owner.refno();
        modified.noun = noun.to_string();
        op
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "manual live: plans and executes attribute effects on one ProjAMS EQUI"]
    async fn live_projams_direct_transform_and_data_only_actions_are_distinct() {
        use crate::data_interface::model_refresh::ModelRefreshPolicy;
        use crate::data_interface::tidb_manager::AiosDBManager;

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let equi = RefnoEnum::from("24384/24776");
        let box_ = RefnoEnum::from("24384/24777");

        let direct = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            8000,
            42,
            "DESI",
            &BTreeMap::from([(42, vec![live_modified_op(box_, equi, "BOX", "XLEN")])]),
        )
        .await
        .expect("build direct model plan");
        assert_eq!(
            direct
                .work_items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str()))
                .collect::<Vec<_>>(),
            vec![(ModelWorkAction::RegenRoot, "24384/24776")]
        );
        ModelRefreshPolicy::generate_roots(&manager, &["24384/24776".into()])
            .await
            .expect("regenerate EQUI for BOX.XLEN");

        let transform = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            8000,
            42,
            "DESI",
            &BTreeMap::from([(42, vec![live_modified_op(box_, equi, "BOX", "POS")])]),
        )
        .await
        .expect("build transform model plan");
        assert_eq!(
            transform
                .work_items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str()))
                .collect::<Vec<_>>(),
            vec![(ModelWorkAction::Transform, "24384/24777")]
        );
        manager
            .update_world_transforms(&HashSet::from([box_]))
            .await
            .expect("refresh BOX.POS transform");

        let data_only = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            8000,
            42,
            "DESI",
            &BTreeMap::from([(42, vec![live_modified_op(equi, equi, "EQUI", "NAME")])]),
        )
        .await
        .expect("build data-only model plan");
        assert!(
            data_only.work_items.is_empty(),
            "NAME must not schedule model work: {data_only:?}"
        );
    }

    /// issue #5 复测——用报告人截图里的**那条**分支，不是随便找一个管件。
    ///
    /// 截图里的元素是 PIPE `/1WCC1135`（`24383/66458`）名下的 BRAN `/1WCC1135/B1`
    /// （`24383/66459`），只有一个成员 CAP（`24383/66460`）；`24383` 前缀属 dbnum 7999
    /// （`refno_route::refno_dbnum`：24383 = 7999 + 2×8192）。隐含直管段挂在 BRAN 名下（`inst_relate:24383_66459`）,
    /// 几何由 HPOS→TPOS 与成员的 arrive/leave 点推导，`update_world_transforms` 够不着。
    ///
    /// 这里只验计划层这一跳——issue #5 的修法就在这一跳上：挪这个 CAP 必须排出该 BRAN 的
    /// `RegenRoot`，而不是 CAP 自己的 `Transform`。**只读**：不重生成、不写库。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "manual live: reads the real /1WCC1135/B1 owner chain from the configured project"]
    async fn live_issue5_moving_the_reported_cap_plans_a_branch_regeneration() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");

        let bran = RefnoEnum::from("24383/66459");
        let cap = RefnoEnum::from("24383/66460");

        let plan = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            7999,
            42,
            "DESI",
            &BTreeMap::from([(42, vec![live_modified_op(cap, bran, "CAP", "POS")])]),
        )
        .await
        .expect("build the reported CAP's move plan");

        assert_eq!(
            plan.work_items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str(), item.noun.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ModelWorkAction::RegenRoot, "24383/66459", "BRAN"),
                // 被改判整根重生成的位姿目标（CAP 自己）在根生成后送回统一
                // AABB 变更链——PostRegenAabb 伴随项，晚于本用例首写。
                (ModelWorkAction::PostRegenAabb, "24383/66460", ""),
            ],
            "挪 /1WCC1135/B1 的 CAP 必须整根重生成——便宜路径算不出隐含直管段: {:#?}",
            plan.work_items
        );
    }

    /// issue #5 的容器侧：挪**分支之上**的东西，脚下的隐含直管段同样得重推。
    ///
    /// 管件那半修好之后，`PIPE`/`ZONE` 仍然落在便宜路径上——`update_world_transforms`
    /// 刷整棵子树却按 `out=inst_info:⟨1⟩/⟨2⟩` 排除管段行，于是容器动了、脚下每条分支
    /// 的管段全部停在旧位置。这条用真库的 `/1WCC1135`（1 条分支）与
    /// `/1WCC-PIPE-RX`（117 条 PIPE）验证两件事：容器自己保留 `Transform`
    /// 刷子树，脚下的每条 BRAN 各排一条 `RegenRoot`。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "manual live: reads the real /1WCC-PIPE-RX zone from the configured project"]
    async fn live_issue5_moving_a_container_regenerates_the_branches_beneath_it() {
        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");

        let site = RefnoEnum::from("24383/66456");
        let zone = RefnoEnum::from("24383/66457");
        let pipe = RefnoEnum::from("24383/66458");
        let bran = "24383/66459";

        let plan_for = async |target: RefnoEnum, owner: RefnoEnum, noun: &str| {
            build_model_update_plan(
                &SUL_DB,
                aios_core::get_db_option(),
                crate::options::data_face(),
                7999,
                42,
                "DESI",
                &BTreeMap::from([(42, vec![live_modified_op(target, owner, noun, "POS")])]),
            )
            .await
            .unwrap_or_else(|error| panic!("build {noun} move plan: {error:#}"))
        };

        // 挪一整条 PIPE：会话 120 基线下它名下有两条分支（/1WCC1135/B1 与
        // 24383/101287，后者是首写本用例之后的会话里加的）。
        let moved_pipe = plan_for(pipe, zone, "PIPE").await;
        assert_eq!(
            moved_pipe
                .work_items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str(), item.noun.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ModelWorkAction::RegenRoot, "24383/101287", "BRAN"),
                (ModelWorkAction::RegenRoot, bran, "BRAN"),
                (ModelWorkAction::Transform, "24383/66458", ""),
            ],
            "挪 PIPE：脚下每条分支重生成推管段，PIPE 自己仍走便宜路径刷子树: {:#?}",
            moved_pipe.work_items
        );

        // 挪一整个 ZONE：脚下 117 条 PIPE 的分支全部要重生成。
        let moved_zone = plan_for(zone, site, "ZONE").await;
        let regen_roots = moved_zone
            .work_items
            .iter()
            .filter(|item| item.action == ModelWorkAction::RegenRoot)
            .map(|item| item.target_refno.as_str())
            .collect::<Vec<_>>();
        assert!(
            regen_roots.contains(&bran),
            "挪 ZONE 必须带上它脚下的每条分支: {regen_roots:?}"
        );
        assert!(
            regen_roots.len() > 100,
            "/1WCC-PIPE-RX 名下有 117 条 PIPE，重生成根不该只有 {} 条",
            regen_roots.len()
        );
        assert!(
            moved_zone.work_items.iter().any(|item| {
                item.action == ModelWorkAction::Transform && item.target_refno == "24383/66457"
            }),
            "容器自己保留便宜路径：子树里非管段的那些实例靠它刷: {:#?}",
            moved_zone.work_items
        );
        assert!(
            moved_zone
                .units
                .iter()
                .filter(|unit| unit.owner_moved)
                .all(|unit| unit.will_generate && unit.model_affecting == 0),
            "祖先动了牵进来的单元：计数为 0 但照样生成"
        );
    }

    /// 会话 21 由 E3D TTY 宏产生（真实嵌套 GENSEC 新建）；TTY 做过的事就是判据。
    /// 2026-09-04：收集改走生产入口 `collect_window`（单会话窗口，净口径与逐会话回放同解）；
    /// old-pdms-io 回放臂已删。改口径后**未在 live 现场复跑**。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "manual live: verifies real nested Created operations regenerate their SUPPO roots (collect_window 口径 2026-09-04 起，未复跑)"]
    async fn live_projams_nested_created_routes_and_generates_delivery_roots() {
        use crate::data_interface::generation_root::{
            configured_delivery_unit_types, resolve_live_element_generation_root,
        };
        use crate::data_interface::increment_pipeline::IncrementPipeline;
        use crate::data_interface::model_refresh::ModelRefreshPolicy;
        use crate::data_interface::tidb_manager::AiosDBManager;
        use std::path::PathBuf;

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let design_file = PathBuf::from(
            std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(|_| {
                r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into()
            }),
        );
        let session = IncrementPipeline::collect_window(&design_file, 21..=21)
            .expect("collect real nested GENSEC Add session")
            .range_eles;
        let operations = session.get(&21).expect("sesno 21 exists");
        let expected = [
            ("24384/25743", "24384/25742", "24384/25725"),
            ("24384/25923", "24384/25887", "24384/25872"),
        ];
        // 这两个 refno 来自 2026-09-04 那版设计文件里的 sesno 21。设计文件随建模推进，
        // sesno 21 的内容会变——语料漂移后这批 Add 就找不到了。前提不满足即跳过，
        // 不改成「找不到就跳过断言」（那样这条测试只剩一个空壳）。
        let missing: Vec<&str> = expected
            .iter()
            .filter(|(element, _, _)| {
                let refno = RefnoEnum::from(*element);
                !operations
                    .iter()
                    .any(|operation| RefnoEnum::from(operation.refno) == refno)
            })
            .map(|(element, _, _)| *element)
            .collect();
        if !missing.is_empty() {
            eprintln!(
                "skip live_projams_nested_created_routes_and_generates_delivery_roots: \
                 设计文件当前的 sesno 21 里没有 {missing:?}（语料漂移，用例要的是 2026-09-04 那版）"
            );
            return;
        }
        let mut selected = Vec::new();
        for (element, direct_owner, delivery_root) in expected {
            let refno = RefnoEnum::from(element);
            let operation = operations
                .iter()
                .find(|operation| RefnoEnum::from(operation.refno) == refno)
                .unwrap_or_else(|| panic!("sesno 21 missing real Add {element}"));
            let EleOperationDetail::Add(added) = &operation.detail else {
                panic!("{element} must be a real Add: {operation:?}");
            };
            assert_eq!(operation.get_noun_type(), "GENSEC");
            assert_eq!(
                RefnoEnum::from(added.owner),
                RefnoEnum::from(direct_owner),
                "GENSEC direct owner must be the non-delivery FRMW"
            );
            let root =
                resolve_live_element_generation_root(refno, &configured_delivery_unit_types())
                    .await
                    .expect("resolve nested Created generation root")
                    .expect("nested GENSEC must have a delivery root");
            assert_eq!(
                (root.root.to_pdms_str(), root.noun.as_str()),
                (delivery_root.to_string(), "SUPPO")
            );
            selected.push(operation.clone());
        }

        let plan = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            8000,
            21,
            "DESI",
            &BTreeMap::from([(21, selected)]),
        )
        .await
        .expect("build nested-created model plan");
        let roots = plan
            .work_items
            .iter()
            .filter(|item| item.action == ModelWorkAction::RegenRoot)
            .map(|item| item.target_refno.clone())
            .collect::<Vec<_>>();
        assert_eq!(roots, vec!["24384/25725", "24384/25872"], "{plan:?}");

        ModelRefreshPolicy::generate_roots(&manager, &roots)
            .await
            .expect("generate SUPPO roots for real nested Created operations");
        let mut response = SUL_DB
            .query(
                "RETURN [
                    inst_relate:24384_25743.id != none,
                    inst_relate:24384_25923.id != none
                ];",
            )
            .await
            .expect("query generated nested elements")
            .check()
            .expect("valid nested-element query");
        let generated: Vec<bool> = response.take(0).expect("decode nested-element state");
        assert_eq!(generated, vec![true, true]);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "manual live: regenerates a real ProjAMS EQUI containing NCYL negative geometry"]
    async fn live_projams_negative_geometry_change_regenerates_owning_equi() {
        use crate::data_interface::model_refresh::ModelRefreshPolicy;
        use crate::data_interface::tidb_manager::AiosDBManager;

        crate::test_support::init_test_db()
            .await
            .expect("connect surreal");
        // 前提：真库里这条 NCYL 负几何已经被生成过（`pe:24381_100680->neg_relate` 有边）。
        // 负几何边由 `pdms_inst::build_save_sql` 写入，构件没生成过就一条都没有——
        // 那时本用例测的「改 DIAM 后重生成所属 EQUI」根本无从谈起。前提不满足即跳过，
        // 不改成「空就当作通过」（那样它连一次生成都没验过）。
        let mut probe = SUL_DB
            .query("RETURN count(SELECT * FROM pe:24381_100680->neg_relate);")
            .await
            .expect("probe existing negative geometry")
            .check()
            .expect("valid negative-geometry probe");
        let existing_neg: Option<usize> = probe.take(0).expect("decode negative-geometry probe");
        if existing_neg.unwrap_or(0) == 0 {
            eprintln!(
                "skip live_projams_negative_geometry_change_regenerates_owning_equi: \
                 pe:24381_100680 还没有 neg_relate 边（NCYL 负几何未生成过）"
            );
            return;
        }
        let manager = AiosDBManager::init_form_config()
            .await
            .expect("init manager");
        let negative = RefnoEnum::from("24381/100680");
        let parent_box = RefnoEnum::from("24381/100679");
        let equi = "24381/100677";
        let plan = build_model_update_plan(
            &SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            7997,
            84,
            "DESI",
            &BTreeMap::from([(
                84,
                vec![live_modified_op(negative, parent_box, "NCYL", "DIAM")],
            )]),
        )
        .await
        .expect("build negative-geometry model plan");
        assert_eq!(
            plan.work_items
                .iter()
                .map(|item| (item.action, item.target_refno.as_str()))
                .collect::<Vec<_>>(),
            vec![(ModelWorkAction::RegenRoot, equi)]
        );

        ModelRefreshPolicy::generate_roots(&manager, &[equi.into()])
            .await
            .expect("regenerate EQUI containing NCYL");
        let mut response = SUL_DB
            .query(
                "RETURN [
                    count(SELECT * FROM pe:24381_100680->neg_relate
                          WHERE out = pe:24381_100679),
                    inst_relate:24381_100680.id != none
                ];",
            )
            .await
            .expect("query regenerated negative geometry")
            .check()
            .expect("valid negative-geometry query");
        let state: Vec<serde_json::Value> = response.take(0).expect("decode negative geometry");
        assert_eq!(state, vec![serde_json::json!(1), serde_json::json!(true)]);
    }

    /// CATA Added/Modified/Deleted 都落 `CascadeExpand` 种子；Added 用于唤醒
    /// 设计侧已经存在、此前因为目录缺失而生成失败的 unresolved 根。
    #[tokio::test]
    async fn the_cata_planner_seeds_deferred_cascade_expansion() {
        let deleted = aios_core::RefU64((1u64 << 32) | 7);
        let modified = aios_core::RefU64((1u64 << 32) | 8);
        let added = aios_core::RefU64((1u64 << 32) | 9);
        let range_eles = BTreeMap::from([(
            42,
            vec![
                EleOperationData::new(deleted, 42, EleOperationDetail::Deleted),
                modified_op(modified, 42, "PARA"),
                EleOperationData::new(added, 42, EleOperationDetail::Add(Default::default())),
            ],
        )]);

        let plan = build_model_update_plan(
            &SUL_DB,
            &DbOption::default(),
            crate::options::data_face(),
            1,
            42,
            "CATA",
            &range_eles,
        )
        .await
        .expect("build CATA cascade plan");
        assert_eq!(plan.work_items.len(), 3, "{:?}", plan.work_items);
        assert!(
            plan.work_items
                .iter()
                .all(|item| item.action == ModelWorkAction::CascadeExpand),
            "CATA windows must never plan rollup/transform/cleanup work: {:?}",
            plan.work_items
        );
        let targets: Vec<&str> = plan
            .work_items
            .iter()
            .map(|item| item.target_refno.as_str())
            .collect();
        assert!(
            targets.contains(&"1/7") && targets.contains(&"1/8") && targets.contains(&"1/9"),
            "{targets:?}"
        );
    }

    /// CATA 净新增会唤醒 unresolved 引用；窗口内加删抵消与纯业务元数据修改仍无工作。
    #[tokio::test]
    async fn the_cata_planner_seeds_nothing_for_added_neutral_and_cancelled_changes() {
        let added = aios_core::RefU64((1u64 << 32) | 3);
        let renamed = aios_core::RefU64((1u64 << 32) | 4);
        let cancelled = aios_core::RefU64((1u64 << 32) | 5);
        let range_eles = BTreeMap::from([
            (
                41,
                vec![
                    EleOperationData::new(added, 41, EleOperationDetail::Add(Default::default())),
                    EleOperationData::new(
                        cancelled,
                        41,
                        EleOperationDetail::Add(Default::default()),
                    ),
                ],
            ),
            (
                42,
                vec![
                    modified_op(renamed, 42, "NAME"),
                    EleOperationData::new(cancelled, 42, EleOperationDetail::Deleted),
                ],
            ),
        ]);

        let plan = build_model_update_plan(
            &SUL_DB,
            &DbOption::default(),
            crate::options::data_face(),
            1,
            42,
            "CATA",
            &range_eles,
        )
        .await
        .expect("build neutral CATA plan");
        assert_eq!(plan.work_items.len(), 1, "{:?}", plan.work_items);
        assert_eq!(plan.work_items[0].target_refno, "1/3");
        assert_eq!(plan.work_items[0].action, ModelWorkAction::CascadeExpand);
    }

    #[tokio::test]
    async fn sys_meta_changes_never_create_model_work() {
        let changed = aios_core::RefU64((1u64 << 32) | 7);
        let range_eles = BTreeMap::from([(
            42,
            vec![EleOperationData::new(
                changed,
                42,
                EleOperationDetail::Deleted,
            )],
        )]);

        let plan = build_model_update_plan(
            &SUL_DB,
            &DbOption::default(),
            crate::options::data_face(),
            1,
            42,
            "SYST",
            &range_eles,
        )
        .await
        .expect("build SYST plan");
        assert!(plan.work_items.is_empty(), "{:?}", plan.work_items);
    }

    /// 收 `db` 的行为证据：同一个窗口、两台 `mem://` 库，基线里有没有那一行决定计划不同。
    ///
    /// 窗口是「先建后删」（净 `Cancelled`）。规划器在排任何模型工作之前先问基线：
    /// `Cancelled` 的元素若库里本来就有，就得还原成 `Deleted` 并排 `DeleteCleanup`；
    /// 库里没有才是真的净零。这一问过去打在全局 `SUL_DB` 上——那样两台库会算出同一份
    /// 计划（都是空计划），这条测试就红。
    ///
    /// 后半段走 [`build_model_update_plan`] 本体。DESI 链上的每一处读（基线存活、位姿改判的
    /// owner 图、`ref_rev` 反查闭包、属主图）现在都读传入的 `db`，所以这条测试要求成功：
    /// 有行那台必须排得出 `DeleteCleanup`。任何读全局的残留都会在这里红，而不是被兜底放过。
    #[tokio::test]
    async fn the_plan_reads_the_passed_db_not_the_global_one() {
        use surrealdb::engine::any::connect;

        let target = RefnoEnum::from(aios_core::RefU64::from_two_nums(4_000_000_001, 987_654_321));
        let key = target.to_pe_key();

        let with_row = connect("mem://").await.expect("有行那台 mem 库");
        with_row
            .use_ns("model_update_plan")
            .use_db("with_row")
            .await
            .expect("with_row ns/db");
        // `name` 必须给值：PE/OWNER 图的行解码要求它是字符串（`BaselineNodeRow::name` 的
        // `#[serde(default)]` 只在字段缺席时生效，显式 NONE 会解码失败）。真实 `pe` 行总有名字。
        with_row
            .query(format!(
                "CREATE {key} SET noun = 'BOX', name = '', deleted = false;"
            ))
            .await
            .expect("create baseline row")
            .check()
            .expect("valid baseline row");

        let without_row = connect("mem://").await.expect("空那台 mem 库");
        without_row
            .use_ns("model_update_plan")
            .use_db("without_row")
            .await
            .expect("without_row ns/db");

        // 同一份窗口：先建后删，净 Cancelled。
        let window = || {
            BTreeMap::from([(
                42u32,
                vec![
                    EleOperationData::new(
                        target.refno(),
                        42,
                        EleOperationDetail::Add(Default::default()),
                    ),
                    EleOperationData::new(target.refno(), 42, EleOperationDetail::Deleted),
                ],
            )])
        };

        let details = vec![NetChangeDetail {
            refno: target,
            net: NetOp::Cancelled,
            model_affecting: false,
        }];
        assert!(
            baseline_existing_cancelled(&with_row, &details)
                .await
                .expect("有行那台的基线存活查询")
                .contains(&target),
            "基线存在性必须读传入的那台库"
        );
        assert!(
            baseline_existing_cancelled(&without_row, &details)
                .await
                .expect("空那台的基线存活查询")
                .is_empty(),
            "另一台库里没有这一行，就不该报存在"
        );

        let option = DbOption::default();
        let face = crate::options::data_face();
        let without_plan =
            build_model_update_plan(&without_row, &option, face, 1, 42, "DESI", &window())
                .await
                .expect("空库窗口应当成计划");
        assert!(
            without_plan.work_items.is_empty(),
            "库里没有这一行 → 先建后删是净零，不该排任何工作: {:?}",
            without_plan.work_items
        );

        let plan = build_model_update_plan(&with_row, &option, face, 1, 42, "DESI", &window())
            .await
            .expect("有行那台的计划必须成功：DESI 链上的读全走传入库");
        assert!(
            plan.work_items.iter().any(|item| {
                item.action == ModelWorkAction::DeleteCleanup
                    && item.target_refno == target.to_pdms_str()
            }),
            "基线里本来就有这一行 → 先建后删要还原成删除并排清理: {:?}",
            plan.work_items
        );
    }

    #[test]
    fn old_model_plan_defaults_room_rebuild_requirement_to_false() {
        let plan: ModelUpdatePlan = serde_json::from_str(
            r#"{"work_items":[],"warnings":[],"design_refnos":[],"units":[]}"#,
        )
        .expect("old plan shape must remain readable");
        assert!(!plan.room_rebuild_required);
        assert!(plan.room_rebuild_reason.is_none());
    }

    // ---- core3d 一致性矩阵 C2/C3 组（`docs/specs/core3d-partial-update-test-cases.md`）----
    //
    // 这组用例的属主图建在 `mem://` 的 `pe` 表上：`fetch_base_graph_nodes_on` 读的
    // 是每行的 `owner` 列，不查 `pe_owner` 边；整条 `build_model_update_plan` 只读
    // 传入的这台库（`the_plan_reads_the_passed_db_not_the_global_one` 钉过这一点）。

    async fn core3d_mem_db() -> Surreal<surrealdb::engine::any::Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("core3d mem db");
        db.use_ns("core3d_matrix")
            .use_db("plan")
            .await
            .expect("core3d mem ns/db");
        db
    }

    /// 在 `pe` 表里种一行：`owner` 列就是 rollup 读的属主链。
    async fn seed_pe_row(
        db: &Surreal<surrealdb::engine::any::Any>,
        refno: RefnoEnum,
        noun: &str,
        owner: Option<RefnoEnum>,
    ) {
        let owner_clause = owner
            .map(|owner| format!(", owner = {}", owner.to_pe_key()))
            .unwrap_or_default();
        db.query(format!(
            "CREATE {} SET noun = '{noun}', name = ''{owner_clause};",
            refno.to_pe_key()
        ))
        .await
        .expect("seed pe row")
        .check()
        .expect("valid seed pe row");
    }

    fn matrix_refno(n: u64) -> RefnoEnum {
        RefnoEnum::from(aios_core::RefU64((42u64 << 32) | n))
    }

    /// 指定 noun 的属性修改操作：值不重要，分类只读属性名。
    fn matrix_modified_op(refno: RefnoEnum, noun: &str, attr: &str) -> EleOperationData {
        room_modified_op(
            refno.refno(),
            noun,
            attr,
            aios_core::NamedAttrValue::StringType("old".into()),
            aios_core::NamedAttrValue::StringType("new".into()),
        )
    }

    async fn matrix_plan(
        db: &Surreal<surrealdb::engine::any::Any>,
        ops: Vec<EleOperationData>,
    ) -> ModelUpdatePlan {
        let range_eles = BTreeMap::from([(42u32, ops)]);
        build_model_update_plan(
            db,
            &DbOption::default(),
            crate::options::data_face(),
            42,
            42,
            "DESI",
            &range_eles,
        )
        .await
        .expect("matrix plan")
    }

    fn work_items_of(plan: &ModelUpdatePlan) -> Vec<(ModelWorkAction, String)> {
        plan.work_items
            .iter()
            .map(|item| (item.action, item.target_refno.clone()))
            .collect()
    }

    /// C2-1 / 核对表 R2：XGEOMETRY 子树的位姿与删除变更不产生任何工作项（门打开时）。
    ///
    /// 执行门只筛「位姿与删除」两类候选（`gate_candidates`）：XGEOMETRY 下的 `POS`
    /// 不排 `Transform`、删除不排 `DeleteCleanup`；同一个变更挪到 `EQUI` 下照常排——
    /// 对照组里 `RegenRoot` 必须出现，证明不是绿在「压根没排上」。
    ///
    /// **重建腿不在门内**：XGEOMETRY 下的重建类变更仍经单元 rollup 排出
    /// `RegenRoot`（容器自身解成 Normal 根）——ADR-090 把这条腿挂起观察、正样本
    /// 到了再升级；这里把它钉成明账，升级时把这条断言翻成「不排」即可。
    #[tokio::test]
    async fn xgeometry_subtree_changes_produce_no_work_items() {
        let xgeom = matrix_refno(1);
        let xg_pose = matrix_refno(2);
        let xg_del = matrix_refno(3);
        let zone = matrix_refno(11);
        let equi = matrix_refno(12);
        let el_pose = matrix_refno(13);
        let el_del = matrix_refno(14);
        let el_regen = matrix_refno(15);

        let db = core3d_mem_db().await;
        seed_pe_row(&db, xgeom, "XGEOM", None).await;
        seed_pe_row(&db, xg_pose, "NOZZ", Some(xgeom)).await;
        seed_pe_row(&db, xg_del, "BOX", Some(xgeom)).await;
        seed_pe_row(&db, zone, "ZONE", None).await;
        seed_pe_row(&db, equi, "EQUI", Some(zone)).await;
        seed_pe_row(&db, el_pose, "NOZZ", Some(equi)).await;
        seed_pe_row(&db, el_del, "BOX", Some(equi)).await;
        seed_pe_row(&db, el_regen, "NOZZ", Some(equi)).await;

        let ops = || {
            vec![
                matrix_modified_op(xg_pose, "NOZZ", "POS"),
                EleOperationData::new(xg_del.refno(), 42, EleOperationDetail::Deleted),
                matrix_modified_op(el_pose, "NOZZ", "POS"),
                EleOperationData::new(el_del.refno(), 42, EleOperationDetail::Deleted),
                matrix_modified_op(el_regen, "NOZZ", "PARA"),
            ]
        };

        {
            let _gate = crate::options::XgeometryGateOverride::set(true);
            let work = work_items_of(&matrix_plan(&db, ops()).await);
            assert!(
                !work.contains(&(ModelWorkAction::Transform, xg_pose.to_pdms_str()))
                    && !work.contains(&(ModelWorkAction::DeleteCleanup, xg_del.to_pdms_str())),
                "XGEOMETRY 下的位姿与删除目标不得排任何工作项: {work:?}"
            );
            // 对照组：同样的变更离开 XGEOMETRY 就照常排——位姿给 Transform，删除给
            // DeleteCleanup，重建给 RegenRoot。少任何一条都说明断言是空转。
            for expected in [
                (ModelWorkAction::Transform, el_pose.to_pdms_str()),
                (ModelWorkAction::DeleteCleanup, el_del.to_pdms_str()),
                (ModelWorkAction::RegenRoot, equi.to_pdms_str()),
            ] {
                assert!(work.contains(&expected), "对照组缺 {expected:?}: {work:?}");
            }
            // 明账：重建腿不被门覆盖，XGEOMETRY 容器本身被 rollup 解成 Normal 根。
            assert!(
                work.contains(&(ModelWorkAction::RegenRoot, xgeom.to_pdms_str())),
                "R2 现状明账——XGEOMETRY 下重建类变更仍排出容器根的 RegenRoot: {work:?}"
            );
        }

        {
            let _gate = crate::options::XgeometryGateOverride::set(false);
            let work = work_items_of(&matrix_plan(&db, ops()).await);
            assert!(
                work.contains(&(ModelWorkAction::Transform, xg_pose.to_pdms_str()))
                    && work.contains(&(ModelWorkAction::DeleteCleanup, xg_del.to_pdms_str())),
                "门关着时同样的两个目标照常排出——上面的断言钉的是门，不是空计划: {work:?}"
            );
        }
    }

    /// C2-2 / 核对表 R17–R20：祖先抢占去重把 N 条压成 1 条。
    ///
    /// 一个窗口同时改动 `EQUI` 与其下 1000 个 `NOZZ`：每个 `NOZZ` 的变更都沿
    /// 属主链解到同一个交付单元，rollup 按根聚合后 `work_items` 里**只有一条**
    /// `RegenRoot`，目标是 `EQUI`。
    #[tokio::test]
    async fn ancestor_regen_absorbs_descendant_work_items() {
        const NOZZ_COUNT: u64 = 1000;
        let zone = matrix_refno(1);
        let equi = matrix_refno(2);

        let db = core3d_mem_db().await;
        seed_pe_row(&db, zone, "ZONE", None).await;
        seed_pe_row(&db, equi, "EQUI", Some(zone)).await;
        let mut ops = vec![matrix_modified_op(equi, "EQUI", "PARA")];
        for n in 1..=NOZZ_COUNT {
            let child = matrix_refno(100 + n);
            seed_pe_row(&db, child, "NOZZ", Some(equi)).await;
            ops.push(matrix_modified_op(child, "NOZZ", "PARA"));
        }

        let plan = matrix_plan(&db, ops).await;
        let work = work_items_of(&plan);
        let regen_roots: Vec<&(ModelWorkAction, String)> = work
            .iter()
            .filter(|(action, _)| *action == ModelWorkAction::RegenRoot)
            .collect();
        assert_eq!(
            regen_roots.len(),
            1,
            "1 个 EQUI + {NOZZ_COUNT} 个 NOZZ 的变更必须收敛成一条 RegenRoot: {work:?}"
        );
        assert_eq!(regen_roots[0].1, equi.to_pdms_str());
        assert_eq!(
            plan.units.len(),
            1,
            "rollup 侧同样只该有一个交付单元: {:?}",
            plan.units
        );
    }

    /// C3-5 / 核对表 R5：DCHC 码不参与重生成范围。
    ///
    /// 同一个元素分别改 `HPOS`（DCHC 1）、`TPOS`（DCHC 2）、`BORE`（DCHC 4）——
    /// 三个事件的 DCHC 确实不同（用 [`classify_operation_effects`] 顺手钉住），
    /// 但规划出的 `RegenRoot` 集合逐位相同：范围由属主链/名词位决定，不读 DCHC。
    /// `TransformOnly`（`POS`/`ORI`，DCHC 3）是有意保留的便宜路径，不在检查范围。
    #[tokio::test]
    async fn dchc_code_does_not_scope_the_regeneration() {
        use crate::data_interface::model_impact::classify_operation_effects;

        let zone = matrix_refno(1);
        let bran = matrix_refno(2);
        let el = matrix_refno(3);
        let db = core3d_mem_db().await;
        seed_pe_row(&db, zone, "ZONE", None).await;
        seed_pe_row(&db, bran, "BRAN", Some(zone)).await;
        seed_pe_row(&db, el, "ELBO", Some(bran)).await;

        for (attr, expect_dchc) in [("HPOS", 1), ("TPOS", 2), ("BORE", 4)] {
            let summary = classify_operation_effects(&matrix_modified_op(el, "ELBO", attr));
            assert_eq!(
                summary.max_dchc,
                Some(expect_dchc),
                "{attr} 的 DCHC 码不是 {expect_dchc}——用例不再覆盖「不同 DCHC」"
            );
        }

        let mut scopes = Vec::new();
        for attr in ["HPOS", "TPOS", "BORE"] {
            let plan = matrix_plan(&db, vec![matrix_modified_op(el, "ELBO", attr)]).await;
            let roots: BTreeSet<String> = plan
                .work_items
                .iter()
                .filter(|item| item.action == ModelWorkAction::RegenRoot)
                .map(|item| item.target_refno.clone())
                .collect();
            scopes.push(roots);
        }
        assert_eq!(
            scopes,
            vec![
                BTreeSet::from([bran.to_pdms_str()]),
                BTreeSet::from([bran.to_pdms_str()]),
                BTreeSet::from([bran.to_pdms_str()])
            ],
            "DCHC 1/2/4 三类变更的重生成范围必须逐位相同: {scopes:?}"
        );
    }

    #[tokio::test]
    async fn panels_under_rooms_matches_between_index_and_fallback() {
        let db = core3d_mem_db().await;
        let dbnum = 7997u32;
        let at = |extent: u32, ref1: u32| {
            RefnoEnum::from(aios_core::RefU64::from_two_nums(
                dbnum | (extent << 13),
                ref1,
            ))
        };
        let world = at(1, 0);
        let room = at(2, 10);
        let pane_d1 = at(2, 11);
        let cwall = at(2, 12);
        let pane_d2 = at(2, 13);
        let sbfr = at(2, 14);
        let pane_d3 = at(2, 15);
        let box_d1 = at(2, 16);
        let pane_deleted = at(2, 17);

        db.query(format!(
            "
            DEFINE TABLE tree_idx SCHEMALESS;
            DEFINE TABLE tree_idx_state SCHEMALESS;
            DEFINE TABLE dbnum_watermark SCHEMALESS;
            DEFINE TABLE dbnum_write_state SCHEMALESS;
            UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = 'DESI', applied_sesno = 5, sesno = 5;
            CREATE {} SET dbnum = {dbnum}, noun = 'WORL', owner = NONE, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'FRMW', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'PANE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'CWALL', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'PANE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'SBFR', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'PANE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'BOX', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'PANE', owner = {}, deleted = true;
            ",
            world.to_pe_key(),
            room.to_pe_key(),
            world.to_pe_key(),
            pane_d1.to_pe_key(),
            room.to_pe_key(),
            cwall.to_pe_key(),
            room.to_pe_key(),
            pane_d2.to_pe_key(),
            cwall.to_pe_key(),
            sbfr.to_pe_key(),
            cwall.to_pe_key(),
            pane_d3.to_pe_key(),
            sbfr.to_pe_key(),
            box_d1.to_pe_key(),
            room.to_pe_key(),
            pane_deleted.to_pe_key(),
            room.to_pe_key(),
        ))
        .await
        .expect("seed room panels")
        .check()
        .expect("seed room panels check");

        let fallback: HashSet<RefnoEnum> = panels_under_rooms(&db, &[room])
            .await
            .expect("fallback panels")
            .into_iter()
            .collect();
        assert_eq!(fallback, HashSet::from([pane_d1, pane_d2]));

        crate::data_interface::tree_idx::reconcile_dbnum_on(&db, dbnum)
            .await
            .expect("reconcile");
        assert!(
            crate::data_interface::tree_idx::ready_on(&db, dbnum)
                .await
                .expect("ready")
        );

        let indexed: HashSet<RefnoEnum> = panels_under_rooms(&db, &[room])
            .await
            .expect("indexed panels")
            .into_iter()
            .collect();
        assert_eq!(indexed, fallback);

        // 断掉 depth-2 PANE 在 pe 上的 owner，证明走的是 tree_idx 而不是 pe 扫描。
        db.query(format!(
            "UPDATE {} SET owner = pe:0_0;",
            pane_d2.to_pe_key()
        ))
        .await
        .expect("break pe owner")
        .check()
        .expect("break pe owner check");
        let still_via_index: HashSet<RefnoEnum> = panels_under_rooms(&db, &[room])
            .await
            .expect("panels via index")
            .into_iter()
            .collect();
        assert_eq!(still_via_index, fallback);
    }
}
