//! Shared, deterministic model work plan for incremental updates.

use std::collections::{BTreeMap, HashMap, HashSet};

use aios_core::RefnoEnum;
use aios_core::options::DbOption;
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::e3d_direct::ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement};
use crate::model_domain::unit_rollup::{
    DeliveryUnitSummary, NetChangeDetail, NetOp, OwnerNode, merge_net_change_details,
    resolve_unit_rollup_on,
};
use crate::model_domain::model_impact::{
    OperationImpact, classify_operation_impact, normalize_attribute_name,
    noun_is_no_geometry_model_entry, owner_change,
};
use crate::model_domain::rigid_motion::TransformUnit;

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
    /// 只随冻结工作单传递；旧身份必须等目标根确认后才能退役。
    #[serde(skip)]
    pub(crate) transfers: RootTransfers,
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
    /// of silently degrading to bare root ids.
    /// Empty for windows that have no unit rollup at all (CATA / SYS meta).
    #[serde(default)]
    pub units: Vec<DeliveryUnitSummary>,
    /// 结构面板枚举失败后留下的持久全量重建要求（ADR-040）。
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
    #[serde(default)]
    pub credential_advance_degraded: Option<String>,
    /// 这份计划出自 `window_root_plan` 的 DESI 窗口规划器，
    /// 根集来自 `enumerate_generation_roots(DbSet@T)`。
    /// 它决定要不要跑 old-pdms-io 的「计划目标 T 端存活复核」
    /// T 端存活证明**，再拿老读法复核一遍是多余的。老规划器的根从 Surreal `pe_owner`
    #[serde(default)]
    pub window_planned: bool,
    /// 刚体前移提示（ADR-066，S4b）：`work_items` 里哪些 `RegenRoot` 可以按「投影记录左乘 `Δ` +
    #[serde(default)]
    pub transform_units: Vec<TransformUnit>,
    /// 单元级发布（ADR-080 D9）的窗口基线 S：开关 `model_unit_level_publish` 开着、且本窗的根规划
    /// 的子计划、拿闸对回执；`None` = 这一窗不走单元级发布（开关关 / 规划退化 / 旧恢复记录），
    #[serde(default)]
    pub unit_publish_base_sesno: Option<u32>,
    /// 单元级发布 D10 的提示（`a/b`）：`work_items` 里哪些 `RegenRoot` 这一窗**只被账本去向 `no_model` 的
    /// regen。`unit_publish_base_sesno` 为 `None` 时恒空。`regen` 的子集加提示，`work_items` / `units`
    #[serde(default)]
    pub unit_publish_no_model_only_roots: Vec<String>,
    /// 单元级发布要避开的根（`a/b`，GitHub #144，2026-11-11）：`work_items` 里哪些 `RegenRoot` 是本窗某条级联
    /// 窗口基线为 `None` 时恒空。`regen` 的子集加提示，`work_items` / `units` 一字不改；旧恢复记录没有该字段
    #[serde(default)]
    pub unit_publish_cascade_target_roots: Vec<String>,
    /// 跨库交接（GitHub #34 前置 2 / #35，2026-10-01）：本窗的级联命中、却落在**别的设计库**里的元素，按那个库分组
    /// （`dbnum → a/b`，去重升序）——结构连接的跨库对端（`StructuralConnectionCascade::far_end_cross_db`）、电缆端点的
    /// 跨库引用者（`CableEndpointCascade::foreign`），以及被支撑的管件换了规格时别的库里经 `COMPRE` 指着它的支撑件
    #[serde(default)]
    pub cross_db_elements: BTreeMap<u32, Vec<String>>,
}

impl ModelUpdatePlan {
    /// 本计划要重生成的根（`RegenRoot` 工作项的目标）。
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
    items.into_values().collect()
}

/// 删除集收敛到每棵子树最顶端的那一个。
/// 已经没有 `pe_owner` 边（数据窗口写墓碑时拆掉了），执行侧靠几何行的 `anc` 把它们收回来；
/// 只沿 `pe_owner` 走的话，子件的房间边会留成孤儿。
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
/// （`manual_update::preview_one_dbnum`）共用的唯一分类事实源。** 两边曾经口径
/// 分歧：预览把容器（ZONE/SITE）位姿变更计进 `no_generation` 并告警「跳过模型
/// 归属（2026-08-04 AMS 会话 35 实测）。预览必须与计划取同一分区，才不会把
#[derive(Debug, Clone, Default)]
pub(crate) struct OperationImpactPartition {
    /// 几何重建类变更：驱动交付单元 rollup（`RegenRoot` 工作项）。
    pub regen_refnos: HashSet<RefnoEnum>,
    /// 纯位姿（`POS`/`ORI`）变更：走 `Transform` 便宜路径，不进 rollup。
    pub transform_refnos: HashSet<RefnoEnum>,
}

/// 按 [`classify_operation_impact`] 把窗口内操作分区，并剔除已取消的净变更。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelPlanPolicy {
    pub entry_drop_no_geometry: bool,
    pub xgeometry_gate: bool,
}

impl ModelPlanPolicy {
    pub(crate) fn from_options() -> Self {
        Self {
            entry_drop_no_geometry: crate::options::model_entry_drop_no_geometry(),
            xgeometry_gate: crate::options::model_xgeometry_gate(),
        }
    }
}

pub(crate) fn partition_operation_impacts(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
) -> OperationImpactPartition {
    partition_operation_impacts_with_policy(
        range_eles,
        details,
        crate::options::model_entry_drop_no_geometry(),
    )
}

pub(crate) fn partition_operation_impacts_with_policy(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
    entry_drop_no_geometry: bool,
) -> OperationImpactPartition {
    let mut regen_refnos = HashSet::new();
    let mut transform_refnos = HashSet::new();
    for op in range_eles.values().flatten() {
        // T2c 只剪模型分区输入；`details` 与后续 `design_refnos` 仍保留完整数据窗口。
        if entry_drop_no_geometry && noun_is_no_geometry_model_entry(&op.get_noun_type()) {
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
    transform_refnos.retain(|refno| !regen_refnos.contains(refno));
    OperationImpactPartition {
        regen_refnos,
        transform_refnos,
    }
}

/// 生成根是这些类型时，成员的纯位姿变更也必须整根重生成，不能走便宜路径。
/// 隐含直管段（TUBI/BOXI）的几何是**分支成员位置的函数**，不是任何单个元素的实例
/// 变换：它的 `inst_relate` 行挂在 BRAN/HANG 名下、`out` 指向共享单位几何，
/// （2026-08-04 AMS 会话 35，见 `docs/2026-08-04_container-transform-cascade-gap.md`），
fn unit_derives_geometry_from_member_positions(noun: &str) -> bool {
    e3d_model::category::is_derived_unit(noun)
}

/// 一次位姿改判的产出。
#[derive(Debug, Default)]
pub(crate) struct DerivedGeometryReroute {
    /// 子树里必须整根重生成的派生几何单元：`a/b` → noun，按 refno 串有序。
    pub(crate) descendant_units: BTreeMap<String, String>,
    /// 从便宜位姿路径摘走的原始目标。根生成成功后必须再走统一 AABB 刷新，不能只刷根。
    pub(crate) rerouted_refnos: Vec<RefnoEnum>,
    pub(crate) warnings: Vec<String>,
}

/// 纯裁决：哪些位姿目标自己就该整根重生成（派生单元判据第 1 条）。
/// （WORL/SITE/ZONE）解析不出生成根是**设计如此**，不是失败，不告警：它们脚下的
fn pose_targets_regenerating_themselves(
    targets: &[RefnoEnum],
    graph: &HashMap<RefnoEnum, OwnerNode>,
    unit_types: &[String],
) -> (Vec<RefnoEnum>, Vec<String>) {
    use crate::model_domain::generation_root::{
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
async fn derived_geometry_units_under(
    db: &Surreal<Any>,
    targets: &[RefnoEnum],
) -> anyhow::Result<BTreeMap<String, String>> {
    use crate::e3d_direct::primitives::pe_thing_to_refno;
use crate::store_ops::pe_hierarchy::{subtree_refnos_from};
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
    let subtree: Vec<RefnoEnum> = subtree_refnos_from(db, targets)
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
/// 执行计划与手动更新预览（`manual_update::preview_one_dbnum`）共用这一个入口。预览
pub(crate) async fn reroute_derived_geometry_units(
    db: &Surreal<Any>,
    partition: &mut OperationImpactPartition,
) -> DerivedGeometryReroute {
    use crate::model_domain::generation_root::configured_delivery_unit_types;

    let mut out = DerivedGeometryReroute::default();
    let targets: Vec<RefnoEnum> = partition.transform_refnos.iter().copied().collect();
    if targets.is_empty() {
        return out;
    }
    let unit_types = configured_delivery_unit_types();
    match crate::model_domain::unit_rollup::load_base_graph_on(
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
    use crate::e3d_direct::primitives::pe_thing_to_refno;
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
    use crate::e3d_direct::primitives::pe_thing_to_refno;
    use surrealdb::sql::Thing;

    let mut panels = Vec::new();
    let mut by_scan = Vec::new();
    for chunk in rooms.chunks(INDEX_PANEL_ROOMS) {
        match crate::store_ops::pe_hierarchy::subtree_depth_nouns_batch_on(
            db,
            chunk,
            crate::store_ops::pe_hierarchy::SubtreeDepthQuery {
                min_depth: 1,
                max_depth: 2,
                nouns: Some(&["PANE"]),
                max_roots: INDEX_PANEL_ROOMS,
                respect_staging: false,
                require_live_depth1_parent: false,
            },
        )
        .await
        {
            Ok((by_room, rest)) => {
                for found in by_room.into_values() {
                    panels.extend(found.into_iter().map(RefnoEnum::from));
                }
                by_scan.extend(rest);
            }
            Err(error) => {
                log::warn!("[tree_idx] 批量按索引取房间 PANE 出错，改扫 pe: {error:#}");
                by_scan.extend_from_slice(chunk);
            }
        }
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

/// 批量查房间下 PANE 的单批上限（整批共享前后各一次 `Footing` 校验）。
const INDEX_PANEL_ROOMS: usize = 100;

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
    use crate::e3d_direct::primitives::pe_thing_to_refno;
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
        transfers: Default::default(),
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
/// 面板枚举、房间关键字）都读**调用方那个库**，函数内部不再取全局 `SUL_DB` /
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
    build_model_update_plan_with_policy(
        db,
        db_option,
        data_face,
        dbnum,
        end_sesno,
        db_type,
        range_eles,
        ModelPlanPolicy::from_options(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_model_update_plan_with_policy(
    db: &Surreal<Any>,
    db_option: &DbOption,
    data_face: crate::options::DataFace,
    dbnum: u32,
    end_sesno: i32,
    db_type: &str,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    policy: ModelPlanPolicy,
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
    let (post_owners, _) = crate::model_domain::unit_rollup::build_owner_overlay(range_eles);
    let folded = crate::model_domain::unit_rollup::propagate_deletes_to_descendants(
        &mut details,
        |refno| post_owners.get(&refno).and_then(|node| node.owner),
    );
    if folded > 0 {
        baseline_warnings.push(format!(
            "dbnum={dbnum}: {folded} 个变更的 owner 已在本窗口内被删除，随父改判为删除，不再排更新"
        ));
    }
    let mut partition = partition_operation_impacts_with_policy(
        range_eles,
        &details,
        policy.entry_drop_no_geometry,
    );
    // issue #5：生成根从成员位置派生几何（BRAN/HANG 的隐含直管段）时，纯位姿变更也得
    // 整根重生成——便宜路径结构上算不出管段。必须排在 `mask_details_to_regen` 之前，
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
    let (transform_refnos, deleted_refnos) = if policy.xgeometry_gate {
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
        transfers: Default::default(),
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
            assert_eq!(ModelWorkAction::parse(action.as_str()), Some(action), "{} 必须能被 parse 解析回来", action.as_str());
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
                NetChangeDetail { refno: kept, net: NetOp::Modified, model_affecting: true, },
                NetChangeDetail {
                    refno: cancelled,
                    net: NetOp::Cancelled,
                    model_affecting: true,
                },
            ],
        );

        assert_eq!(refnos, HashSet::from([kept]));
    }

    /// `no_generation`「跳过模型生成」，执行计划却会为它建 `Transform` 工作项）。
    #[test]
    fn partition_splits_pose_from_regen_and_respects_cancellation() {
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
            NetChangeDetail { refno: RefnoEnum::from(pose), net: NetOp::Modified, model_affecting: true, },
            NetChangeDetail { refno: RefnoEnum::from(geom), net: NetOp::Modified, model_affecting: true, },
            NetChangeDetail { refno: RefnoEnum::from(both), net: NetOp::Modified, model_affecting: true, },
            NetChangeDetail { refno: RefnoEnum::from(gone), net: NetOp::Cancelled, model_affecting: true, },
        ];
        let partition = partition_operation_impacts_with_policy(&range_eles, &details, false);
        assert_eq!(
            partition.transform_refnos,
            HashSet::from([RefnoEnum::from(pose)]),
            "纯位姿目标独立成集；被取消的（gone）与被重建吞并的（both）都不在"
        );
        assert_eq!(partition.regen_refnos, HashSet::from([RefnoEnum::from(geom), RefnoEnum::from(both)]), "几何变更与「位姿+几何」都归重建");
    }

    #[test]
    fn no_geometry_entry_gate_only_removes_model_work() {
        let refno = aios_core::RefU64((1u64 << 32) | 21);
        let mut op = modified_op(refno, 42, "MYSTERY");
        let EleOperationDetail::Modified(modified) = &mut op.detail else {
            unreachable!()
        };
        modified.noun = "DB".into();
        let range_eles = BTreeMap::from([(42, vec![op])]);
        let details = vec![NetChangeDetail { refno: RefnoEnum::from(refno), net: NetOp::Modified, model_affecting: true, }];
        {
            let partition = partition_operation_impacts_with_policy(&range_eles, &details, false);
            assert_eq!(partition.regen_refnos, HashSet::from([RefnoEnum::from(refno)]));
        }
        {
            let partition = partition_operation_impacts_with_policy(&range_eles, &details, true);
            assert!(partition.regen_refnos.is_empty());
            assert!(partition.transform_refnos.is_empty());
        }
        assert_eq!(range_eles[&42][0].get_noun_type(), "DB");
        assert_eq!(details.len(), 1);
        assert!(details[0].model_affecting, "数据层明细不得被模型门改写");
    }

    #[test]
    fn only_units_with_implicit_tubing_regenerate_on_a_member_move() {
        assert!(unit_derives_geometry_from_member_positions("BRAN"));
        assert!(!unit_derives_geometry_from_member_positions("HANG"));
        assert!(!unit_derives_geometry_from_member_positions("SUPC"));
        for noun in ["LUG", "TRUNNI"] {
            assert!(unit_derives_geometry_from_member_positions(noun));
        }
        assert!(unit_derives_geometry_from_member_positions(" bran "));
        for noun in ["EQUI", "SUPPO", "PANE", "STRU", ""] {
            assert!(
                !unit_derives_geometry_from_member_positions(noun),
                "{noun} 没有由成员位置派生的几何，不该被升级成整根重生成"
            );
        }
    }

    /// U-E3：设备子件位移走便宜路径——EQUI 不带隐含管身，挪它的子件（NOZZ/BOX/CYLI/SUBE）
    #[test]
    fn equipment_sub_element_move_stays_cheap_without_implied_tubing() {
        let graph = sample_hierarchy();
        let unit_types = default_unit_types();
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
        let ftub = node_refno(13);
        assert_eq!(derived_unit_at_or_above(&graph, ftub), Some(node_refno(11).to_pdms_str()), "FTUB 之上的 BRAN 派生管身，挪成员要整根重推");
    }

    #[test]
    fn the_reroute_runs_before_the_rollup_mask() {
        let source = include_str!("model_update_plan.rs");
        let body = source
            .split_once("pub(crate) async fn build_model_update_plan_with_policy(")
            .expect("build_model_update_plan_with_policy 必须存在").1;
        let partition_at = body
            .find("partition_operation_impacts_with_policy(")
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
        assert!(partition_at < reroute_at && reroute_at < mask_at, "改判必须夹在分区与掩码之间: {body}");
        assert!(append_at < work_items_at, "子树派生几何单元必须先并进 units 再排工作项: {body}");
    }

    #[test]
    fn the_subtree_scan_covers_every_pose_target() {
        let source = include_str!("model_update_plan.rs");
        let body = source
            .split_once("async fn reroute_derived_geometry_units(")
            .expect("reroute_derived_geometry_units 必须存在").1;
        let body = body
            .split_once("fn append_derived_geometry_units(")
            .expect("函数体到下一个定义为止").0;
        assert!(
            body.contains("derived_geometry_units_under(db, &targets)"),
            "子树扫描必须吃改判前的整份目标: {body}"
        );
    }

    fn owner_graph(rows: &[(u64, Option<u64>, &str)]) -> HashMap<RefnoEnum, OwnerNode> {
        rows.iter()
            .map(|(id, owner, noun)| {
                (
                    node_refno(*id),
                    OwnerNode { owner: owner.map(node_refno), noun: (*noun).to_string(), name: format!("/{noun}-{id}"), },
                )
            })
            .collect()
    }

    fn node_refno(id: u64) -> RefnoEnum {
        RefnoEnum::from(aios_core::RefU64((1u64 << 32) | id))
    }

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
        crate::model_domain::generation_root::DEFAULT_DELIVERY_UNIT_TYPES
            .iter()
            .map(|noun| noun.to_string())
            .collect()
    }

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

    /// 容器（ZONE/SITE/WORL）解析不出生成根是设计如此，不该告警——它们脚下的管段
    #[test]
    fn pose_target_regenerates_itself_only_inside_a_derived_geometry_unit() {
        let graph = sample_hierarchy();
        let unit_types = default_unit_types();
        let broken = node_refno(99);
        let expect = |id: u64, regen: bool, warn: bool| {
            let refno = node_refno(id);
            let (rerouted, warnings) = pose_targets_regenerating_themselves(&[refno], &graph, &unit_types);
            let noun = graph
                .get(&refno)
                .map_or("<缺失>", |node| node.noun.as_str());
            assert_eq!(rerouted == vec![refno], regen, "移动 {noun}({id}) 是否应改判整根重生成");
            assert_eq!(!warnings.is_empty(), warn, "移动 {noun}({id}) 是否应告警");
        };
        expect(12, true, false); // ELBO：issue #5 报的就是这一条
        expect(13, true, false); // FTUB：不是交付单元，上溯到 BRAN
        expect(11, true, false); // BRAN 自己被整条挪走
        expect(23, false, false); // ATTA：HANG 成员实体只刷新自身变换
        expect(22, false, false); // HANG 不派生跨成员管身
        expect(10, false, false); // PIPE
        expect(20, false, false); // STRU
        expect(3, false, false); // ZONE：容器，解析不出根是设计如此
        expect(2, false, false); // SITE
        expect(1, false, false); // WORL
        expect(30, false, false); // EQUI
        expect(31, false, false); // NOZZ
        expect(40, false, false); // SUPPO
        let (rerouted, warnings) = pose_targets_regenerating_themselves(&[broken], &graph, &unit_types);
        assert!(rerouted.is_empty());
        assert_eq!(warnings.len(), 1, "owner 链断了要喊一声: {warnings:?}");
    }

    #[test]
    fn rerouted_pose_targets_are_kept_as_a_deterministic_post_regen_aabb_set() {
        let first = node_refno(12);
        let second = node_refno(13);
        assert_eq!(durable_post_regen_aabb_refnos(&[second, first, second]), vec![first.to_pdms_str(), second.to_pdms_str()]);
    }

    #[test]
    fn the_subtree_scan_picks_exactly_the_units_with_implied_tubing() {
        let graph = sample_hierarchy();
        let bran = node_refno(11).to_pdms_str();
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(3)).into_keys().collect::<Vec<_>>(),
            vec![bran.clone()],
            "挪 ZONE：只重生成 E3D 确认会派生管身的 BRAN"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(10)).into_keys().collect::<Vec<_>>(),
            vec![bran.clone()],
            "挪 PIPE：只牵动它自己那条分支"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(20)).into_keys().collect::<Vec<_>>(),
            Vec::<String>::new(),
            "挪 STRU：HANG 子件走常规变换，不生成跨成员管身"
        );
        assert!(
            derived_units_in_subtree(&graph, node_refno(30)).is_empty(),
            "挪 EQUI：没有派生几何，便宜路径就够"
        );
        assert_eq!(
            derived_units_in_subtree(&graph, node_refno(11)).into_keys().collect::<Vec<_>>(),
            vec![bran],
            "BRAN 自己在扫描里也认得出来（第 1 条失手时的兜底）"
        );
        assert!(
            derived_units_in_subtree(&graph, node_refno(12)).is_empty(),
            "叶子元件脚下没有任何单元"
        );
    }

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
            assert_eq!(actual, expected, "挪 {}({moved}) 之后，这些单元的隐含直管段没人重推", node.noun);
        }
    }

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
            &BTreeMap::from([(bran.clone(), "BRAN".to_string()), (hang.clone(), "HANG".to_string()),]),
        );
        assert_eq!(units.len(), 2, "rollup 已经排到的根不重复登记");
        let rolled = units.iter().find(|unit| unit.root_refno == bran).unwrap();
        assert_eq!(rolled.modified, 3, "rollup 那条带着真实计数，不能被合成条覆盖");
        assert!(!rolled.owner_moved);
        let pulled = units.iter().find(|unit| unit.root_refno == hang).unwrap();
        assert!(pulled.will_generate, "祖先动了也要真的重生成");
        assert!(pulled.owner_moved, "计数全 0 是语义，靠这个标志说清楚");
        assert_eq!(pulled.model_affecting, 0);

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

    #[test]
    fn mask_details_keeps_only_regen_class_model_affecting() {
        let pose = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 21));
        let geom = RefnoEnum::from(aios_core::RefU64((1u64 << 32) | 22));
        let details = [
            NetChangeDetail { refno: pose, net: NetOp::Modified, model_affecting: true, },
            NetChangeDetail { refno: geom, net: NetOp::Modified, model_affecting: true, },
        ];

        let masked = mask_details_to_regen(&details, &HashSet::from([geom]));
        assert_eq!(masked.len(), 2, "净变更一条不丢，只掩掉调度语义");
        assert!(
            !masked
                .iter()
                .find(|d| d.refno == pose)
                .unwrap().model_affecting,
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
    #[test]
    fn child_delete_then_parent_delete_across_sessions_schedules_only_the_parent() {
        let equi = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24778));
        let child = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24779));
        let zone = RefnoEnum::from(aios_core::RefU64((24384u64 << 32) | 24775));
        let range = BTreeMap::from([
            (25, vec![EleOperationData::new(child.refno(), 25, EleOperationDetail::Deleted)]),
            (26, vec![EleOperationData::new(equi.refno(), 26, EleOperationDetail::Deleted)]),
        ]);
        let merged = crate::model_domain::unit_rollup::merge_net_change_details(&range);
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
                room_modified_op(
                    room,
                    "FRMW",
                    "NAME",
                    NamedAttrValue::StringType("/1RX-FRAME-01".into()),
                    NamedAttrValue::StringType("/1RX-RM03-R301".into()),
                ),
                room_modified_op(
                    plain_frame,
                    "FRMW",
                    "NAME",
                    NamedAttrValue::StringType("/1RX-FRAME-02".into()),
                    NamedAttrValue::StringType("/1RX-FRAME-03".into()),
                ),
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
        assert_eq!(targets, std::collections::BTreeSet::from([preserved.to_pdms_str()]));
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("decode failed"));
    }

    /// CATA Added/Modified/Deleted 都落 `CascadeExpand` 种子；Added 用于唤醒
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
        assert!(targets.contains(&"1/7") && targets.contains(&"1/8") && targets.contains(&"1/9"), "{targets:?}");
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
        let range_eles = BTreeMap::from([(42, vec![EleOperationData::new(changed, 42, EleOperationDetail::Deleted)])]);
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
    /// 库里没有才是真的净零。这一问过去打在全局 `SUL_DB` 上——那样两台库会算出同一份
    /// 后半段走 [`build_model_update_plan`] 本体。DESI 链上的每一处读（基线存活、位姿改判的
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
        let window = || {
            BTreeMap::from([(
                42u32,
                vec![
                    EleOperationData::new(target.refno(), 42, EleOperationDetail::Add(Default::default())),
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
                .expect("有行那台的基线存活查询").contains(&target),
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

    // 这组用例的属主图建在 `mem://` 的 `pe` 表上：`fetch_base_graph_nodes_on` 读的
    // 是每行的 `owner` 列，不查 `pe_owner` 边；整条 `build_model_update_plan` 只读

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
        xgeometry_gate: bool,
    ) -> ModelUpdatePlan {
        let range_eles = BTreeMap::from([(42u32, ops)]);
        build_model_update_plan_with_policy(
            db,
            &DbOption::default(),
            crate::options::data_face(),
            42,
            42,
            "DESI",
            &range_eles,
            ModelPlanPolicy {
                entry_drop_no_geometry: false,
                xgeometry_gate,
            },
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
            let work = work_items_of(&matrix_plan(&db, ops(), true).await);
            assert!(
                !work.contains(&(ModelWorkAction::Transform, xg_pose.to_pdms_str()))
                    && !work.contains(&(ModelWorkAction::DeleteCleanup, xg_del.to_pdms_str())),
                "XGEOMETRY 下的位姿与删除目标不得排任何工作项: {work:?}"
            );
            for expected in [
                (ModelWorkAction::Transform, el_pose.to_pdms_str()),
                (ModelWorkAction::DeleteCleanup, el_del.to_pdms_str()),
                (ModelWorkAction::RegenRoot, equi.to_pdms_str()),
            ] {
                assert!(work.contains(&expected), "对照组缺 {expected:?}: {work:?}");
            }
            assert!(
                work.contains(&(ModelWorkAction::RegenRoot, xgeom.to_pdms_str())),
                "R2 现状明账——XGEOMETRY 下重建类变更仍排出容器根的 RegenRoot: {work:?}"
            );
        }
        {
            let work = work_items_of(&matrix_plan(&db, ops(), false).await);
            assert!(
                work.contains(&(ModelWorkAction::Transform, xg_pose.to_pdms_str()))
                    && work.contains(&(ModelWorkAction::DeleteCleanup, xg_del.to_pdms_str())),
                "门关着时同样的两个目标照常排出——上面的断言钉的是门，不是空计划: {work:?}"
            );
        }
    }

    /// 一个窗口同时改动 `EQUI` 与其下 1000 个 `NOZZ`：每个 `NOZZ` 的变更都沿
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

        let plan = matrix_plan(&db, ops, false).await;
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
        assert_eq!(plan.units.len(), 1, "rollup 侧同样只该有一个交付单元: {:?}", plan.units);
    }

    #[tokio::test]
    async fn dchc_code_does_not_scope_the_regeneration() {
        use crate::model_domain::model_impact::classify_operation_effects;
        let zone = matrix_refno(1);
        let bran = matrix_refno(2);
        let el = matrix_refno(3);
        let db = core3d_mem_db().await;
        seed_pe_row(&db, zone, "ZONE", None).await;
        seed_pe_row(&db, bran, "BRAN", Some(zone)).await;
        seed_pe_row(&db, el, "ELBO", Some(bran)).await;

        for (attr, expect_dchc) in [("HPOS", 1), ("TPOS", 2), ("BORE", 4)] {
            let summary = classify_operation_effects(crate::model_domain::model_impact::fixture_dictionary(), &matrix_modified_op(el, "ELBO", attr));
            assert_eq!(summary.max_dchc, Some(expect_dchc), "{attr} 的 DCHC 码不是 {expect_dchc}——用例不再覆盖「不同 DCHC」");
        }

        let mut scopes = Vec::new();
        for attr in ["HPOS", "TPOS", "BORE"] {
            let plan = matrix_plan(&db, vec![matrix_modified_op(el, "ELBO", attr)], false).await;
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

        crate::store_ops::tree_idx::reconcile_dbnum_on(&db, dbnum)
            .await
            .expect("reconcile");
        assert!(
            crate::store_ops::tree_idx::ready_on(&db, dbnum)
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

/// 目标会话中仍存在、但不再独立生成的旧根。未知归属不能当作删除。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RootTransfers {
    pub(crate) moved: std::collections::BTreeMap<RefnoEnum, RefnoEnum>,
    pub(crate) unresolved: std::collections::BTreeSet<RefnoEnum>,
}

impl RootTransfers {
    pub(crate) fn merge(&mut self, other: Self) {
        self.unresolved.extend(other.unresolved);
        for (old, new) in other.moved {
            if self.moved.insert(old, new).is_some_and(|first| first != new) {
                self.unresolved.insert(old);
            }
        }
    }
}
