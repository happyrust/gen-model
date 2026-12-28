//! 三维模型规则校验引擎骨架（GitHub #175）。
//! 一条规则 = 物项识别集（noun 白名单 ± 隐式管身并集盒）+ 度量（最近净距）+ 阈值 + 排除项，
//! - `layout-001` 布置#1：管道与墙、柱、梁、下方楼板顶（装修层）净距 ≥100mm
//! - `layout-005` 布置#5：两管道净空距离 ≥50mm（不含法兰与阀门）
//! 入口 `GET /api/v1/rule-check/run`（handler 仿 `spatial_nearest_clearance`）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, SUL_DB};
use parry3d::bounding_volume::Aabb;
use parry3d::math::{Point, Vector};

pub mod coverage;
pub mod insulation;
pub mod host;
pub mod types;

pub use types::{
    AabbJson, DbnumWatermarkSnapshot, ElementAttributes, PointJson, ReadinessStatus,
    RoomPanelMap, RoomPanels, SPEC_VALUE_OTHER, UnitRoot, aabb_min_distance, walk_ispe_spec_tree,
};

/// BRAN 拓扑原语（GitHub #176）：成员序列/流向/焊缝定位/前后直管段测量，
pub mod bran;

/// 表驱动 BRAN 拓扑校验规则（S3 族，GitHub #320 / #314）。
pub mod bran_rules;

/// 房间/区域语义原语（GitHub #177）：room_no、房间块、`:Firezone`、区域 SITE 发现，
/// 电气房间矩阵、火灾分区、室内无关管道类规则（S6 族）共用。
pub mod room;

/// 表驱动房间语义校验规则（S6 族，配电室通道矩阵、蓄电池通道与出口数，GitHub #250–#262 / #265–#266 / #271–#273）。
pub mod room_rules;

/// 属性 / 命名 / 人员通道 / 桥架分层序列 / 火灾分区规则（S4/S5/S6/S8 族，GitHub #191–#284）。
pub mod attr_rules;

/// 净距类规则的精确外表面距复核（`run?precise=1`）：AABB 口径不过阈值的候选再按真实网格求距。
pub mod precise;

/// 统一 CheckRun 与归一化违规项 SurrealDB 持久化层（GitHub #513）。
pub mod store;

/// 规则校验豁免库（Waiver DB，#513 M2-2）与 BCF 3D 视点构造（M2-4）。
pub mod waiver;

/// 项目级版本化规则包治理（#513 M2-3：`enabled` / `threshold_mm` / `severity` + CAS 回滚）。
pub mod governance;

/// 规则校验数据就绪度自检（#513 M3-1）。
pub mod readiness;

/// 规则校验增量局部重算（#513 M3-2）。
pub mod delta;

/// 统一异步规则校验编排器（#513）。
pub mod orchestrator;


mod geometry;
mod spec;

pub use spec::{
    CabinetFace, CmpOp, ConeExpansionRadii, InsulationFilter, ItemJson, MeasureMode,
    NamePredicate, PairExclusion, PreciseStatsJson, RULES, RuleCatalogRow, RuleCheckResponse,
    RuleRelationJson, RuleResultJson, RuleSpec, SetSpec, TargetSpec, ViolationJson, WitnessJson,
    rules_catalog,
};
pub(crate) use spec::{
    FLOOR_NOUNS, expand_anisotropic, rule_cone_radii_mm, rule_relation_of,
    rule_supports_dirty_cone_filter, rule_supports_threshold_override,
    rule_uses_insulation_expansion, select_rules,
};
pub use geometry::{
    ScopeNamingConfig, is_instrument_tubing_refno_with_config, load_scope_naming_config_with_warning,
};
pub(crate) use geometry::{
    JUNCTION_TOUCH_MAX_MM, all_nouns, attr_f64_of, bran_of, brans_linked, build_probe,
    directed_clearance_along, equipment_unions, equipment_unions_from, has_token_code,
    insulation_mm_of, is_equipment_set, is_inst_or_small_box_item, is_same_equipment_member,
    is_same_owner_branch_fitting_pair, margin_for, matches_name_predicate, measure_clearance,
    parse_cardinal_or_pdms_z_dir, parse_dir_vec3, parse_point_vec3, passes,
    resolve_fluid_medium, resolve_item_direction,
    resolve_rule_check_config_path, rule_needs_equipment, target_bran_of,
};
#[cfg(test)]
pub(crate) use spec::CABINET_DIR_ATTR_KEYS;
#[cfg(test)]
pub(crate) use geometry::{
    is_instrument_tubing_bran, load_scope_naming_config_from_path, parse_insulation_mm,
    resolve_cabinet_front_xy, resolve_rule_check_config_path_from, resolve_yksx_tag,
};

pub const UNIT: &str = "mm";
/// 每条规则最多回报多少条违规（再多的截断，由 `truncated` 标记说明）。
pub const MAX_VIOLATIONS_PER_RULE: usize = 500;
/// `ViolationJson::accuracy`：AABB 盒距（真实外表面距的下界）。
pub const ACCURACY_AABB: &str = "aabb";
/// `ViolationJson::accuracy`：真实三角网格外表面距（已扣隔热层外扩）。
pub const ACCURACY_EXACT_SURFACE: &str = aios_surface_clearance::ACCURACY_EXACT_SURFACE;
/// 精确复核上界的余量（mm）：落在阈值附近的候选也拿到精确值再比。
const PRECISE_BOUND_SLACK_MM: f32 = 1.0;
/// 一次 `run` 最多精确复核的候选对数；超过时整批按 AABB 口径出结果并在 warnings 说明。
pub const MAX_PRECISE_PAIRS: usize = 300_000;
/// 全量枚举条目用的世界探针：够大就行，树条目都落在 E3D 模型毫米坐标里。
pub const WORLD_EXTENT: f32 = 1.0e9;

/// 空间规则与 `bran/run-all` 共用的 `SITE` / `ZONE` 范围解析结果（#415、#420）。
#[derive(Debug, Clone, Default)]
pub struct SiteZoneScope {
    pub sites: HashSet<RefU64>,
    pub zones: HashSet<RefU64>,
    pub applied: Vec<String>,
    pub warnings: Vec<String>,
}

/// 解析 query 里的 `scope=refno1,refno2`（支持 `a_b` 与 `a/b`）；空串返回 `Ok(None)`，非法格式返回 `Err`。
pub fn parse_scope_refnos(raw: Option<&str>) -> Result<Option<Vec<RefU64>>, String> {
    use std::str::FromStr;
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for token in raw
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = token.replace('_', "/");
        let parsed = RefU64::from_str(&normalized)
            .or_else(|_| RefU64::from_str(token))
            .ok()
            .filter(RefU64::is_valid)
            .ok_or_else(|| format!("scope 含非法 refno（应为 a_b 或 a/b）: {token}"))?;
        if !out.contains(&parsed) {
            out.push(parsed);
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

/// 校验并归类 `SITE` / `ZONE` 范围 refno；非 `SITE`/`ZONE` 的条目记入 `warnings` 并跳过。
pub fn resolve_site_zone_scope(requested: &[RefU64], attrs: &dyn ElementAttributes) -> SiteZoneScope {
    let mut out = SiteZoneScope::default();
    for &refno in requested {
        let noun = attrs
            .noun_of(refno)
            .map(|n| n.trim().to_ascii_uppercase())
            .or_else(|| {
                if attrs
                    .ancestor_of_noun(refno, "SITE")
                    .is_some_and(|(r, _)| r == refno)
                {
                    Some("SITE".to_string())
                } else if attrs
                    .ancestor_of_noun(refno, "ZONE")
                    .is_some_and(|(r, _)| r == refno)
                {
                    Some("ZONE".to_string())
                } else {
                    None
                }
            });
        match noun.as_deref() {
            Some("SITE") => {
                if out.sites.insert(refno) {
                    out.applied.push(refno.to_pdms_str());
                }
            }
            Some("ZONE") => {
                if out.zones.insert(refno) {
                    out.applied.push(refno.to_pdms_str());
                }
            }
            Some(other) => {
                out.warnings.push(format!(
                    "范围节点 {} 类型为 {other}（仅支持 SITE / ZONE），已忽略",
                    refno.to_pdms_str()
                ));
            }
            None => {
                out.warnings.push(format!(
                    "范围节点 {} 不存在或读不出类型（仅支持 SITE / ZONE），已忽略",
                    refno.to_pdms_str()
                ));
            }
        }
    }
    out
}

/// 判断物项（或 BRAN）是否落在已解析的 `SITE` / `ZONE` 范围内。
pub fn in_site_zone_scope(refno: RefU64, scope: &SiteZoneScope, attrs: &dyn ElementAttributes) -> bool {
    if scope.sites.is_empty() && scope.zones.is_empty() {
        return false;
    }
    if scope.sites.contains(&refno) || scope.zones.contains(&refno) {
        return true;
    }
    if !scope.zones.is_empty()
        && attrs
            .ancestor_of_noun(refno, "ZONE")
            .is_some_and(|(z, _)| scope.zones.contains(&z))
    {
        return true;
    }
    if !scope.sites.is_empty()
        && attrs
            .ancestor_of_noun(refno, "SITE")
            .is_some_and(|(s, _)| scope.sites.contains(&s))
    {
        return true;
    }
    false
}

// 执行器

/// 一条待测物项：树上的条目或隐式管身并集盒。
#[derive(Debug, Clone)]
pub struct Item {
    pub refno: RefU64,
    pub noun: String,
    pub aabb: Aabb,
    /// 隐式管身并集盒自带 BRAN refno；树条目为 None（走 attrs 解）。
    pub bran_hint: Option<RefU64>,
}

pub(crate) fn expand(aabb: &Aabb, d: f32) -> Aabb {
    Aabb::new(aabb.mins - Vector::repeat(d), aabb.maxs + Vector::repeat(d))
}

pub(crate) fn collect_tree_entries(tree: &AccelerationTree, nouns: Option<&HashSet<String>>) -> Vec<Item> {
    let probe = Aabb::new(
        Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
        Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
    );
    tree.locate_intersecting_bounds(&probe)
        .filter(|e| nouns.is_none_or(|set| set.contains(e.noun.as_str())))
        .map(|e| Item {
            refno: e.refno,
            noun: e.noun.clone(),
            aabb: e.aabb,
            bran_hint: None,
        })
        .collect()
}

#[cfg(test)]
fn collect_set_items(
    spec: &SetSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope_cfg: &ScopeNamingConfig,
) -> Vec<Item> {
    let items: Vec<Item> = entries
        .iter()
        .filter(|i| spec.nouns.contains(&i.noun.as_str()))
        .cloned().collect();
    finalize_collected_set_items(spec, items, tubes, equipment, attrs, scope_cfg)
}

fn finalize_collected_set_items(
    spec: &SetSpec,
    mut items: Vec<Item>,
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope_cfg: &ScopeNamingConfig,
) -> Vec<Item> {
    if spec.include_tube_union {
        items.extend(tubes.iter().map(|(&refno, &aabb)| Item {
            refno,
            noun: "TUBI".to_string(),
            aabb,
            bran_hint: Some(refno),
        }));
    }
    if is_equipment_set(spec) && !equipment.is_empty() {
        let present: HashSet<RefU64> = items.iter().map(|i| i.refno).collect();
        let mut merged: Vec<Item> = equipment
            .iter()
            .filter(|(refno, _)| !present.contains(refno))
            .map(|(&refno, &aabb)| Item {
                refno,
                noun: "EQUI".to_string(),
                aabb,
                bran_hint: None,
            })
            .collect();
        merged.sort_by_key(|item| item.refno.0);
        items.extend(merged);
    }
    if spec.insulation_filter == InsulationFilter::Any
        && !spec.expand_by_insulation
        && spec.name_predicate == NamePredicate::Any
        && spec.min_attr_f64.is_none()
    {
        return items;
    }
    let mut filtered = Vec::with_capacity(items.len());
    for mut item in items {
        if !matches_name_predicate(&item, spec.name_predicate, attrs, scope_cfg) {
            continue;
        }
        if let Some((key, min_val)) = spec.min_attr_f64 {
            let Some(val) = attr_f64_of(&item, key, attrs) else {
                continue;
            };
            if val < min_val {
                continue;
            }
        }
        if spec.insulation_filter != InsulationFilter::Any || spec.expand_by_insulation {
            let insu_mm = insulation_mm_of(&item, attrs);
            let keep = match spec.insulation_filter {
                InsulationFilter::Any => true,
                InsulationFilter::BareOnly => geometry::resolved_layer(item.refno,item.bran_hint,attrs) == Some(0.0),
                InsulationFilter::InsulatedOnly => insu_mm > 0.0,
            };
            if !keep {
                continue;
            }
            if spec.expand_by_insulation && insu_mm > 0.0 {
                item.aabb = expand(&item.aabb, insu_mm);
            }
        }
        filtered.push(item);
    }
    filtered
}

/// 一条源物项的未定稿违规：AABB 口径下不过阈值的目标候选（按实测升序）。缺省口径只留最近的
#[derive(Debug, Clone)]
struct Finding {
    source_refno: RefU64,
    source_noun: String,
    /// 源集按 `INSU` 外扩的厚度（mm）；规则不外扩或无隔热层时为 0。
    source_pad_mm: f32,
    /// 生效阈值（动态阈值规则已叠加基准值）。
    threshold_mm: f64,
    candidates: Vec<Candidate>,
}

#[derive(Debug, Clone)]
struct Candidate {
    refno: RefU64,
    noun: String,
    /// AABB 口径实测（mm）。
    measured: f32,
    /// 目标集按 `INSU` 外扩的厚度（mm）。
    pad_mm: f32,
    /// 同 PIPE / HVAC 属主下的两根不同 BRAN 且一侧为分支件（`precise=1` 时按精算距离 ≤1 mm 免报，#412）。
    same_owner_branch_junction: bool,
}

/// [`evaluate_raw`] 的产物：候选已圈定，复核、同对去重、排序、截断都在 [`finalize`]。
#[derive(Debug, Clone)]
struct RawRuleResult {
    unknown_layers: usize,
    measured_sources: usize,
    reused_sources: usize,
    unmeasured: usize,
    rule: RuleSpec,
    source_items: usize,
    target_items: usize,
    findings: Vec<Finding>,
}

/// 定稿时为一条源物项挑出的违规。
struct Verdict<'a> {
    cand: &'a Candidate,
    measured: f32,
    accuracy: &'static str,
    exact_surface_mm: Option<f32>,
    witness: Option<precise::ExactWitness>,
}

impl<'a> Verdict<'a> {
    fn aabb(cand: &'a Candidate) -> Self {
        Self { cand, measured: cand.measured, accuracy: ACCURACY_AABB, exact_surface_mm: None, witness: None, }
    }
}

/// 规则能否用精确外表面距复核：阈值是「实测越大越合规」的下限，且度量恒不小于两物项的外表面
pub(crate) fn precise_refinable(rule: &RuleSpec) -> bool {
    matches!(
        rule.op,
        CmpOp::Gt | CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. }
    ) && !matches!(
        rule.measure,
        MeasureMode::VerticalAboveExpandedXY { .. } | MeasureMode::BelowExpandedXYNonElec { .. }
    )
}

/// 度量本身就是外表面最近距的口径：复核后直接报精确值。其余可复核口径（竖向 / 定向 / 侧向等）
fn measures_surface_distance(mode: MeasureMode, target_noun: &str) -> bool {
    match mode {
        MeasureMode::Surface3D
        | MeasureMode::AlongWallNonPenetrating
        | MeasureMode::Surface3DWithPairFilter(_)
        | MeasureMode::ParallelSurface3D { .. } => true,
        MeasureMode::WallOrUpperSlab { .. } => !FLOOR_NOUNS.contains(&target_noun),
        _ => false,
    }
}

/// 单条规则（AABB 口径）：源集逐个探针找最近目标，实测不过阈值即违规。
#[cfg(test)]
fn evaluate(
    rule: &'static RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
) -> RuleResultJson {
    let equipment = if rule_needs_equipment(rule) {
        equipment_unions(entries, attrs)
    } else {
        HashMap::new()
    };
    finalize(evaluate_raw(rule, entries, tubes, &equipment, attrs, false), None)
}

/// 圈定候选：源集逐个探针找目标，AABB 口径实测不过阈值的记成 [`Finding`]。`precise_mode` 且规则
#[cfg(test)]
fn evaluate_raw(
    rule: &RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
) -> RawRuleResult {
    evaluate_raw_scoped(rule, entries, tubes, equipment, attrs, precise_mode, None, &ScopeNamingConfig::default())
}

const NEGATIVE_OPENING_NOUNS: &[&str] = &["NBOX", "NCYL", "NXTR"];

pub(crate) fn rules_need_negative_openings(rules: &[&RuleSpec]) -> bool {
    let contains_neg = |nouns: &[&str]| nouns.iter().any(|n| NEGATIVE_OPENING_NOUNS.contains(n));
    rules.iter().any(|rule| {
        contains_neg(rule.source.nouns)
            || matches!(rule.target, TargetSpec::Set(spec) if contains_neg(spec.nouns))
    })
}

#[cfg(test)]
fn evaluate_raw_scoped(
    rule: &RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
    scope: Option<&SiteZoneScope>,
    scope_cfg: &ScopeNamingConfig,
) -> RawRuleResult {
    let mut unknown=HashSet::new();
    let mut inspect = |spec:&SetSpec, scoped:bool| {
        if spec.insulation_filter==InsulationFilter::Any && !spec.expand_by_insulation {return;}
        let mut plain=*spec;
        plain.insulation_filter=InsulationFilter::Any;
        plain.expand_by_insulation=false;
        for item in collect_set_items(&plain, entries,tubes,equipment,attrs,scope_cfg) {
            if (!scoped || scope.is_none_or(|scope|in_site_zone_scope(item.refno,scope,attrs)))
                && geometry::resolved_layer(item.refno,item.bran_hint,attrs).is_none() {
                unknown.insert(item.refno);
            }
        }
    };
    inspect(&rule.source,!matches!(rule.target,TargetSpec::SameAsSource));
    if let TargetSpec::Set(spec)=&rule.target {inspect(spec,false);}
    let unknown_layers=unknown.len();
    let all_source = collect_set_items(&rule.source, entries, tubes, equipment, attrs, scope_cfg);
    let target_items = match &rule.target {
        TargetSpec::Set(spec) => {
            collect_set_items(spec, entries, tubes, equipment, attrs, scope_cfg)
        }
        TargetSpec::SameAsSource => all_source.clone(),
        TargetSpec::AnyOther => {
            let mut all: Vec<Item> = entries
                .iter()
                .filter(|i| !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str()))
                .cloned().collect();
            all.extend(tubes.iter().map(|(&refno, &aabb)| Item {
                refno,
                noun: "TUBI".to_string(),
                aabb,
                bran_hint: Some(refno),
            }));
            all
        }
        TargetSpec::AnyOtherExcept(excluded) => {
            let mut all: Vec<Item> = entries
                .iter()
                .filter(|i| {
                    !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str())
                        && !excluded.contains(&i.noun.as_str())
                })
                .cloned().collect();
            if !excluded.contains(&"TUBI") {
                all.extend(tubes.iter().map(|(&refno, &aabb)| Item {
                    refno,
                    noun: "TUBI".to_string(),
                    aabb,
                    bran_hint: Some(refno),
                }));
            }
            all
        }
    };
    let source = match scope {
        Some(scope) => all_source
            .into_iter()
            .filter(|item| in_site_zone_scope(item.refno, scope, attrs))
            .collect(),
        None => all_source,
    };
    let target_len = target_items.len();
    if source.is_empty() {
        return RawRuleResult { unknown_layers, reused_sources: 0, measured_sources: 0, unmeasured: 0, rule: *rule, source_items: 0, target_items: target_len, findings: Vec::new(), };
    }
    let target_tree = AccelerationTree::load(
        target_items
            .iter()
            .map(|i| RStarBoundingBox {
                aabb: i.aabb,
                refno: i.refno,
                noun: i.noun.clone(),
            })
            .collect(),
    );
    let mut link_cache: HashMap<RefU64, [Option<String>; 2]> = HashMap::new();
    let mut owner_cache: HashMap<RefU64, Option<RefU64>> = HashMap::new();
    let mut raw = evaluate_pairs_with_caches(
        rule,
        &source,
        target_len,
        &target_tree,
        attrs,
        precise_mode,
        &mut link_cache,
        &mut owner_cache,
    );
    raw.unknown_layers=unknown_layers;
    raw
}

#[allow(clippy::too_many_arguments)]
fn evaluate_pairs_with_caches(
    rule: &RuleSpec,
    source: &[Item],
    target_items_len: usize,
    target_tree: &AccelerationTree,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
    link_cache: &mut HashMap<RefU64, [Option<String>; 2]>,
    owner_cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> RawRuleResult {
    let need_pads = precise_mode && precise_refinable(rule);
    let keep_all = rule.dedup_pairs || need_pads;
    let exclude_connected = rule.exclude_same_bran
        && matches!(
            rule.op,
            CmpOp::Gt | CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. }
        );
    let target_expands = match &rule.target {
        TargetSpec::Set(spec) => spec.expand_by_insulation,
        TargetSpec::SameAsSource => rule.source.expand_by_insulation,
        TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_) => false,
    };
    let mut findings: Vec<Finding> = Vec::new();
    let mut measured_sources = 0;
    let mut unmeasured = 0;
    for item in source {
        let effective_threshold = match rule.op {
            CmpOp::GteSourceAttrOrSpanPlus { attr } => {
                let depth = attr_f64_of(item, attr, attrs)
                    .or_else(|| {
                        (!attr.starts_with(':'))
                            .then(|| attr_f64_of(item, &format!(":{attr}"), attrs))
                            .flatten()
                    })
                    .or_else(|| {
                        (attr == "INSDEPTH")
                            .then(|| {
                                attr_f64_of(item, "L1", attrs)
                                    .or_else(|| attr_f64_of(item, ":L1", attrs))
                            })
                            .flatten()
                    })
                    .or_else(|| {
                        (attr == "DOORWIDTH")
                            .then(|| {
                                attr_f64_of(item, "DOOR_WIDTH", attrs)
                                    .or_else(|| attr_f64_of(item, ":DOOR_WIDTH", attrs))
                            })
                            .flatten()
                    })
                    .unwrap_or_else(|| {
                        let ext = item.aabb.extents();
                        if attr == "DOORWIDTH" {
                            ext.x.max(ext.y) as f64
                        } else {
                            ext.x.max(ext.y).max(ext.z) as f64
                        }
                    });
                depth + rule.threshold_mm
            }
            _ => rule.threshold_mm,
        };
        let item_dir = match rule.measure {
            MeasureMode::DirectedClearance {
                dir_attrs,
                default_dir,
            } => Some(resolve_item_direction(item, dir_attrs, default_dir, attrs)),
            _ => None,
        };
        // 严格大于（`Gt`）时探针外扩微量余量；`Lte` 规则外扩至至少 500 mm（避免超上限对象漏出探针）；
        let threshold_f32 = effective_threshold as f32;
        let probe_r = match rule.op {
            CmpOp::Gt => threshold_f32 + 1.0e-3,
            CmpOp::Lte => threshold_f32 + 500.0,
            CmpOp::Range { max_mm, .. } => max_mm as f32 + 1.0e-3,
            CmpOp::OneOf { values_mm, .. } => {
                values_mm.iter().copied().fold(0.0f64, f64::max) as f32 + 500.0
            }
            CmpOp::OutsideForbiddenRange {
                max_exclusive_mm, ..
            } => max_exclusive_mm as f32,
            _ => threshold_f32,
        };
        let need_brans = rule.exclude_same_bran
            || matches!(
                rule.measure,
                MeasureMode::AlongWallNonPenetrating | MeasureMode::Surface3DWithPairFilter(_)
            );
        let source_bran = if need_brans {
            bran_of(item, attrs)
        } else {
            None
        };
        let requires_target = matches!(rule.op, CmpOp::OneOf { .. } | CmpOp::Eq { .. } | CmpOp::Range { .. } | CmpOp::Lte);
        let mut measured_any = false;
        let mut radius = probe_r.max(1.0);
        let mut nearest: Option<(f32, &RStarBoundingBox, bool)> = None;
        let mut failing: Vec<(f32, &RStarBoundingBox, bool)> = Vec::new();
        // 必须有参照物的测距逐步扩大检索范围。未命中的墙或同投影楼板不可能更近时停止。
        loop {
            let probe = build_probe(&item.aabb, rule.measure, radius, item_dir);
            for cand in target_tree.locate_intersecting_bounds(&probe) {
                if cand.refno == item.refno || is_same_equipment_member(item, cand, attrs) {
                    continue;
                }
                let target_bran = if need_brans {
                    target_bran_of(cand, attrs)
                } else {
                    None
                };
                // 同 BRAN 排除必须在挑最近目标之前做：相连的同管邻件间距为 0，
                if rule.exclude_same_bran && source_bran.is_some() && source_bran == target_bran {
                    continue;
                }
                let Some(d) = measure_clearance(
                    rule.measure,
                    item.refno,
                    source_bran,
                    &item.aabb,
                    cand.refno,
                    target_bran,
                    &cand.noun,
                    &cand.aabb,
                    item_dir,
                    attrs,
                ) else {
                    continue;
                };
                // 禁区开区间规则（如电气#B35：≤200 mm 视作同排并柜）须在挑最近目标之前过滤掉豁免项，
                if let CmpOp::OutsideForbiddenRange {
                    min_exclusive_mm, ..
                } = rule.op
                    && (d as f64) <= min_exclusive_mm
                {
                    continue;
                }
                // 头尾相连的两根管在接口处贴合：与同 BRAN 排除一样要在挑最近目标之前做；只查不过阈值的候选，
                if exclude_connected
                    && !passes(rule.op, d, effective_threshold)
                    && brans_linked(item.refno, source_bran, cand.refno, target_bran, attrs, link_cache)
                {
                    continue;
                }
                let same_owner_junction = exclude_connected
                    && !passes(rule.op, d, effective_threshold)
                    && is_same_owner_branch_fitting_pair(
                        &item.noun,
                        source_bran,
                        &cand.noun,
                        target_bran,
                        attrs,
                        owner_cache,
                    );
                if same_owner_junction && !need_pads && d <= JUNCTION_TOUCH_MAX_MM {
                    continue;
                }
                measured_any = true;
                if keep_all {
                    if !passes(rule.op, d, effective_threshold) {
                        failing.push((d, cand, same_owner_junction));
                    }
                } else if nearest.is_none_or(|(best, prev, _)| d < best || (d == best && cand.refno < prev.refno)) {
                    nearest = Some((d, cand, same_owner_junction));
                }
            }
            if !requires_target || target_items_len == 0 || keep_all
                || nearest.is_some_and(|(d, _, _)| d <= radius) || radius >= WORLD_EXTENT * 2.0 {
                break;
            }
            radius = nearest.map_or(radius * 2.0, |(d, _, _)| d.max(radius * 2.0));
        }
        if measured_any {
            measured_sources += 1;
        } else if requires_target {
            unmeasured += 1;
        }
        let picked = if keep_all {
            // 等距候选不能依赖 R 树的遍历顺序，互检去重需要稳定的第二选择。
            failing.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.refno.cmp(&b.1.refno)));
            failing
        } else {
            match nearest {
                Some((measured, cand, junc)) if !passes(rule.op, measured, effective_threshold) => {
                    vec![(measured, cand, junc)]
                }
                _ => Vec::new(),
            }
        };
        if picked.is_empty() {
            continue;
        }
        let source_pad_mm = if need_pads && rule.source.expand_by_insulation {
            insulation_mm_of(item, attrs)
        } else {
            0.0
        };
        let candidates = picked
            .into_iter()
            .map(|(measured, cand, same_owner_branch_junction)| Candidate {
                refno: cand.refno,
                noun: cand.noun.clone(),
                measured,
                pad_mm: if need_pads && target_expands {
                    let target = Item {
                        refno: cand.refno,
                        noun: cand.noun.clone(),
                        aabb: cand.aabb,
                        bran_hint: (cand.noun == precise::TUBE_UNION_NOUN).then_some(cand.refno),
                    };
                    insulation_mm_of(&target, attrs)
                } else {
                    0.0
                },
                same_owner_branch_junction,
            })
            .collect();
        findings.push(Finding {
            source_refno: item.refno,
            source_noun: item.noun.clone(),
            source_pad_mm,
            threshold_mm: effective_threshold,
            candidates,
        });
    }
    RawRuleResult { unknown_layers: 0,
        reused_sources: 0,
        measured_sources,
        unmeasured,
        rule: *rule,
        source_items: source.len(),
        target_items: target_items_len,
        findings,
    }
}

/// 单次规则批跑内的属性记忆包装器：把对底层 `ElementAttributes` 的重复点查收敛为最多一次，
/// 同时保持 `Send + Sync` 可安全跨 `spawn_blocking` 复用（例如 `copy_named_refnos` 二阶段直取缓存）。
pub struct MemoizedElementAttributes {
    inner: Arc<dyn ElementAttributes>,
    dbnum: dashmap::DashMap<RefU64, Option<u32>>,
    name: dashmap::DashMap<RefU64, Option<String>>,
    noun: dashmap::DashMap<RefU64, Option<String>>,
    branch_root: dashmap::DashMap<RefU64, Option<RefU64>>,
    unit_root: dashmap::DashMap<RefU64, Option<crate::types::UnitRoot>>,
    spec_value: dashmap::DashMap<RefU64, i64>,
    attr_str: dashmap::DashMap<(RefU64, String), Option<String>>,
    ancestor: dashmap::DashMap<(RefU64, String), Option<(RefU64, String)>>,
    owner: dashmap::DashMap<RefU64, Option<RefU64>>,
    children: dashmap::DashMap<RefU64, Vec<(RefU64, String)>>,
    ispe: dashmap::DashMap<(RefU64, i32, i32), Option<f32>>,
}

impl MemoizedElementAttributes {
    pub fn new(inner: Arc<dyn ElementAttributes>) -> Self {
        Self {
            inner,
            dbnum: dashmap::DashMap::new(),
            name: dashmap::DashMap::new(),
            noun: dashmap::DashMap::new(),
            branch_root: dashmap::DashMap::new(),
            unit_root: dashmap::DashMap::new(),
            spec_value: dashmap::DashMap::new(),
            attr_str: dashmap::DashMap::new(),
            ancestor: dashmap::DashMap::new(),
            owner: dashmap::DashMap::new(),
            children: dashmap::DashMap::new(),
            ispe: dashmap::DashMap::new(),
        }
    }
}

impl ElementAttributes for MemoizedElementAttributes {
    fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
        if let Some(hit) = self.branch_root.get(&refno) {
            return *hit;
        }
        let val = self.inner.branch_root_of(refno);
        self.branch_root.insert(refno, val);
        val
    }

    fn dbnum_of(&self, refno: RefU64) -> Option<u32> {
        if let Some(hit) = self.dbnum.get(&refno) {
            return *hit;
        }
        let val = self.inner.dbnum_of(refno);
        self.dbnum.insert(refno, val);
        val
    }

    fn name_of(&self, refno: RefU64) -> Option<String> {
        if let Some(hit) = self.name.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.name_of(refno);
        self.name.insert(refno, val.clone());
        val
    }

    fn spec_value_of(&self, refno: RefU64) -> i64 {
        if let Some(hit) = self.spec_value.get(&refno) {
            return *hit;
        }
        let val = self.inner.spec_value_of(refno);
        self.spec_value.insert(refno, val);
        val
    }

    fn unit_root_of(&self, refno: RefU64) -> Option<crate::types::UnitRoot> {
        if let Some(hit) = self.unit_root.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.unit_root_of(refno);
        self.unit_root.insert(refno, val.clone());
        val
    }

    fn noun_of(&self, refno: RefU64) -> Option<String> {
        if let Some(hit) = self.noun.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.noun_of(refno);
        self.noun.insert(refno, val.clone());
        val
    }

    fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
        let lookup_key = (refno, key.to_string());
        if let Some(hit) = self.attr_str.get(&lookup_key) {
            return hit.clone();
        }
        let val = self.inner.attr_string_of(refno, key);
        self.attr_str.insert(lookup_key, val.clone());
        val
    }

    fn ancestor_of_noun(&self, refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
        let lookup_key = (refno, noun.trim().to_ascii_uppercase());
        if let Some(hit) = self.ancestor.get(&lookup_key) {
            return hit.clone();
        }
        let val = self.inner.ancestor_of_noun(refno, &lookup_key.1);
        self.ancestor.insert(lookup_key, val.clone());
        val
    }

    fn owner_of(&self, refno: RefU64) -> Option<RefU64> {
        if let Some(hit) = self.owner.get(&refno) {
            return *hit;
        }
        let val = self.inner.owner_of(refno);
        self.owner.insert(refno, val);
        val
    }

    fn children_of(&self, parent: RefU64) -> Vec<(RefU64, String)> {
        self.try_children_of(parent).unwrap_or_default()
    }

    fn try_children_of(&self, parent: RefU64) -> anyhow::Result<Vec<(RefU64, String)>> {
        if let Some(hit) = self.children.get(&parent) {
            return Ok(hit.clone());
        }
        let val = self.inner.try_children_of(parent)?;
        self.children.insert(parent, val.clone());
        Ok(val)
    }

    fn resolve_ispe_mm(&self, ispe: RefU64, temp_c: Option<f64>, bore_mm: Option<f64>) -> Option<f32> {
        let t_key = temp_c.map(|t| (t * 10.0).round() as i32).unwrap_or(i32::MIN);
        let b_key = bore_mm.map(|b| (b * 10.0).round() as i32).unwrap_or(0);
        let key = (ispe, t_key, b_key);
        if let Some(hit) = self.ispe.get(&key) {
            return *hit;
        }
        let val = self.inner.resolve_ispe_mm(ispe, temp_c, bore_mm);
        self.ispe.insert(key, val);
        val
    }

    fn lineage_epoch(&self) -> u64 { self.inner.lineage_epoch() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, std::hash::Hash)]
struct SetSpecKey {
    nouns: &'static [&'static str],
    include_tube_union: bool,
    insulation_filter: InsulationFilter,
    expand_by_insulation: bool,
    name_predicate: NamePredicate,
    min_attr_bits: Option<(&'static str, u64)>,
}

impl SetSpecKey {
    fn of(spec: &SetSpec) -> Self {
        Self {
            nouns: spec.nouns,
            include_tube_union: spec.include_tube_union,
            insulation_filter: spec.insulation_filter,
            expand_by_insulation: spec.expand_by_insulation,
            name_predicate: spec.name_predicate,
            min_attr_bits: spec.min_attr_f64.map(|(k, v)| (k, v.to_bits())),
        }
    }
}

struct CachedSet {
    items: Arc<Vec<Item>>,
    tree: std::sync::OnceLock<Arc<AccelerationTree>>,
}

impl CachedSet {
    fn new(items: Vec<Item>) -> Self {
        Self { items: Arc::new(items), tree: std::sync::OnceLock::new(), }
    }

    fn tree(&self) -> Arc<AccelerationTree> {
        Arc::clone(self.tree.get_or_init(|| {
            Arc::new(AccelerationTree::load(
                self.items
                    .iter()
                    .map(|i| RStarBoundingBox {
                        aabb: i.aabb,
                        refno: i.refno,
                        noun: i.noun.clone(),
                    })
                    .collect(),
            ))
        }))
    }
}

struct ScopedPartition {
    entries: Vec<Item>,
    by_noun: HashMap<String, Vec<usize>>,
    tubes: HashMap<RefU64, Aabb>,
    equipment: HashMap<RefU64, Aabb>,
}

/// 批量规则评测缓存：按 `noun` 分桶避免每条规则全扫 37 万条目，跨规则共享相同 `SetSpec` 的物项集与 `R*` 树，
/// 并在传入 `?scope=SITE/ZONE` 时前置切出源分区、对空源规则跳过目标 `R*` 树构建。
struct BatchEvalCache<'a> {
    entries: &'a [Item],
    by_noun: HashMap<&'a str, Vec<usize>>,
    tubes: &'a HashMap<RefU64, Aabb>,
    equipment: &'a HashMap<RefU64, Aabb>,
    attrs: &'a dyn ElementAttributes,
    scope: Option<&'a SiteZoneScope>,
    scope_cfg: &'a ScopeNamingConfig,
    scope_memo: HashMap<RefU64, bool>,
    scoped_partition: Option<ScopedPartition>,
    full_sets: HashMap<SetSpecKey, CachedSet>,
    scoped_sets: HashMap<SetSpecKey, Arc<Vec<Item>>>,
    any_other: Option<CachedSet>,
    any_other_except: HashMap<&'static [&'static str], CachedSet>,
    link_cache: HashMap<RefU64, [Option<String>; 2]>,
    owner_cache: HashMap<RefU64, Option<RefU64>>,
}

impl<'a> BatchEvalCache<'a> {
    fn new(
        entries: &'a [Item],
        tubes: &'a HashMap<RefU64, Aabb>,
        equipment: &'a HashMap<RefU64, Aabb>,
        attrs: &'a dyn ElementAttributes,
        scope: Option<&'a SiteZoneScope>,
        scope_cfg: &'a ScopeNamingConfig,
    ) -> Self {
        let mut by_noun: HashMap<&'a str, Vec<usize>> = HashMap::new();
        for (idx, item) in entries.iter().enumerate() {
            by_noun.entry(item.noun.as_str()).or_default().push(idx);
        }
        Self {
            entries,
            by_noun,
            tubes,
            equipment,
            attrs,
            scope,
            scope_cfg,
            scope_memo: HashMap::new(),
            scoped_partition: None,
            full_sets: HashMap::new(),
            scoped_sets: HashMap::new(),
            any_other: None,
            any_other_except: HashMap::new(),
            link_cache: HashMap::new(),
            owner_cache: HashMap::new(),
        }
    }

    fn is_in_scope(&mut self, refno: RefU64) -> bool {
        let Some(scope) = self.scope else {
            return true;
        };
        if let Some(&hit) = self.scope_memo.get(&refno) {
            return hit;
        }
        let val = in_site_zone_scope(refno, scope, self.attrs);
        self.scope_memo.insert(refno, val);
        val
    }

    fn ensure_scoped_partition(&mut self) {
        if self.scoped_partition.is_some() || self.scope.is_none() {
            return;
        }
        let mut s_entries = Vec::new();
        let mut s_by_noun: HashMap<String, Vec<usize>> = HashMap::new();
        for item in self.entries {
            if self.is_in_scope(item.refno) {
                let idx = s_entries.len();
                s_by_noun.entry(item.noun.clone()).or_default().push(idx);
                s_entries.push(item.clone());
            }
        }
        let mut s_tubes = HashMap::new();
        for (&refno, &aabb) in self.tubes {
            if self.is_in_scope(refno) {
                s_tubes.insert(refno, aabb);
            }
        }
        let mut s_equip = HashMap::new();
        for (&refno, &aabb) in self.equipment {
            if self.is_in_scope(refno) {
                s_equip.insert(refno, aabb);
            }
        }
        self.scoped_partition = Some(ScopedPartition {
            entries: s_entries,
            by_noun: s_by_noun,
            tubes: s_tubes,
            equipment: s_equip,
        });
    }

    fn collect_from_full_buckets(&self, spec: &SetSpec) -> Vec<Item> {
        let base_items = select_items_by_nouns(self.entries, &self.by_noun, spec.nouns);
        finalize_collected_set_items(spec, base_items, self.tubes, self.equipment, self.attrs, self.scope_cfg)
    }

    fn ensure_full_set(&mut self, spec: &SetSpec) -> SetSpecKey {
        let key = SetSpecKey::of(spec);
        if !self.full_sets.contains_key(&key) {
            let items = self.collect_from_full_buckets(spec);
            self.full_sets.insert(key, CachedSet::new(items));
        }
        key
    }

    fn get_source_items(&mut self, rule: &RuleSpec) -> Arc<Vec<Item>> {
        let key = SetSpecKey::of(&rule.source);
        if self.scope.is_none() {
            self.ensure_full_set(&rule.source);
            return Arc::clone(&self.full_sets[&key].items);
        }
        if let Some(hit) = self.scoped_sets.get(&key) {
            return Arc::clone(hit);
        }
        let scoped_vec = if matches!(rule.target, TargetSpec::SameAsSource)
            || self.full_sets.contains_key(&key)
        {
            self.ensure_full_set(&rule.source);
            let all = Arc::clone(&self.full_sets[&key].items);
            all.iter()
                .filter(|item| self.is_in_scope(item.refno))
                .cloned()
                .collect()
        } else {
            self.ensure_scoped_partition();
            let part = self.scoped_partition.as_ref().expect("scoped_partition initialized");
            let base_items = select_scoped_items_by_nouns(&part.entries, &part.by_noun, rule.source.nouns);
            finalize_collected_set_items(
                &rule.source,
                base_items,
                &part.tubes,
                &part.equipment,
                self.attrs,
                self.scope_cfg,
            )
        };
        let arc = Arc::new(scoped_vec);
        self.scoped_sets.insert(key, Arc::clone(&arc));
        arc
    }

    fn get_target_len_and_tree(&mut self, rule: &RuleSpec, need_tree: bool) -> (usize, Option<Arc<AccelerationTree>>) {
        match &rule.target {
            TargetSpec::Set(spec) => {
                let key = self.ensure_full_set(spec);
                let cached = &self.full_sets[&key];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::SameAsSource => {
                let key = self.ensure_full_set(&rule.source);
                let cached = &self.full_sets[&key];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::AnyOther => {
                if self.any_other.is_none() {
                    let mut all: Vec<Item> = self
                        .entries
                        .iter()
                        .filter(|i| !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str()))
                        .cloned().collect();
                    all.extend(self.tubes.iter().map(|(&refno, &aabb)| Item {
                        refno,
                        noun: "TUBI".to_string(),
                        aabb,
                        bran_hint: Some(refno),
                    }));
                    self.any_other = Some(CachedSet::new(all));
                }
                let cached = self.any_other.as_ref().expect("any_other initialized");
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::AnyOtherExcept(excluded) => {
                if !self.any_other_except.contains_key(excluded) {
                    let mut all: Vec<Item> = self
                        .entries
                        .iter()
                        .filter(|i| {
                            !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str())
                                && !excluded.contains(&i.noun.as_str())
                        })
                        .cloned().collect();
                    if !excluded.contains(&"TUBI") {
                        all.extend(self.tubes.iter().map(|(&refno, &aabb)| Item {
                            refno,
                            noun: "TUBI".to_string(),
                            aabb,
                            bran_hint: Some(refno),
                        }));
                    }
                    self.any_other_except.insert(*excluded, CachedSet::new(all));
                }
                let cached = &self.any_other_except[excluded];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
        }
    }

    #[cfg(test)]
    fn evaluate_rule(&mut self, rule: &RuleSpec, precise_mode: bool) -> RawRuleResult {
        self.evaluate_rule_with_source_filter(rule, precise_mode, None)
    }

    fn unknown_layers(&mut self, rule:&RuleSpec) -> usize {
        let mut missing=HashSet::new();
        let mut check=|spec:&SetSpec, scoped:bool| {
            if spec.insulation_filter == InsulationFilter::Any && !spec.expand_by_insulation { return; }
            let mut all=*spec;
            all.insulation_filter=InsulationFilter::Any;
            all.expand_by_insulation=false;
            let key=self.ensure_full_set(&all);
            let rows=Arc::clone(&self.full_sets[&key].items);
            for row in rows.iter() {
                if (!scoped || self.is_in_scope(row.refno)) && geometry::resolved_layer(row.refno,row.bran_hint,self.attrs).is_none() {
                    missing.insert(row.refno);
                }
            }
        };
        check(&rule.source,!matches!(rule.target, TargetSpec::SameAsSource));
        if let TargetSpec::Set(spec)=&rule.target {check(spec,false);}
        missing.len()
    }

    fn evaluate_rule_with_source_filter(
        &mut self,
        rule: &RuleSpec,
        precise_mode: bool,
        source_filter: Option<&HashSet<RefU64>>,
    ) -> RawRuleResult {
        let unknown_layers = self.unknown_layers(rule);
        let source = self.get_source_items(rule);
        let filtered_owned: Vec<Item>;
        let source_slice: &[Item] = match source_filter {
            Some(dirty) if rule_supports_dirty_cone_filter(rule) => {
                filtered_owned = source
                    .iter()
                    .filter(|item| dirty.contains(&item.refno))
                    .cloned().collect();
                &filtered_owned
            }
            _ => &source,
        };
        let (target_len, maybe_tree) = self.get_target_len_and_tree(rule, !source_slice.is_empty());
        let Some(target_tree) = maybe_tree else {
            return RawRuleResult { unknown_layers, reused_sources: source.len(), measured_sources: 0, unmeasured: 0, rule: *rule, source_items: source.len(), target_items: target_len, findings: Vec::new(), };
        };
        let mut raw = evaluate_pairs_with_caches(
            rule,
            source_slice,
            target_len,
            &target_tree,
            self.attrs,
            precise_mode,
            &mut self.link_cache,
            &mut self.owner_cache,
        );
        // Compatible baseline covers the unchanged sources of monotone rules.
        raw.unknown_layers=unknown_layers;
        raw.reused_sources = source.len() - source_slice.len();
        raw.source_items = source.len();
        raw
    }
}

/// 在给定内存空间快照上执行指定空间规则（供 `delta.rs` 单测与等价对拍共用真实 `BatchEvalCache` 路径）。
#[cfg(test)]
pub(crate) fn evaluate_spatial_snapshot_for_test(
    rules: &[&'static RuleSpec],
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope: Option<&SiteZoneScope>,
    threshold_overrides: &std::collections::BTreeMap<String, f64>,
    source_filter: Option<&HashSet<RefU64>>,
) -> Vec<RuleResultJson> {
    let equipment = if rules.iter().any(|rule| rule_needs_equipment(rule)) {
        equipment_unions(entries, attrs)
    } else {
        HashMap::new()
    };
    let scope_cfg = ScopeNamingConfig::default();
    let mut batch_cache = BatchEvalCache::new(entries, tubes, &equipment, attrs, scope, &scope_cfg);
    rules
        .iter()
        .map(|rule| {
            let mut effective = **rule;
            if let Some(&ov) = threshold_overrides.get(rule.id) {
                effective.threshold_mm = ov;
            }
            let raw = batch_cache.evaluate_rule_with_source_filter(&effective, false, source_filter);
            finalize(raw, None)
        })
        .collect()
}

fn select_items_by_nouns<'a>(
    entries: &'a [Item],
    by_noun: &HashMap<&'a str, Vec<usize>>,
    nouns: &[&str],
) -> Vec<Item> {
    if nouns.is_empty() {
        return Vec::new();
    }
    if nouns.len() == 1 {
        return by_noun
            .get(nouns[0])
            .map(|idxs| idxs.iter().map(|&idx| entries[idx].clone()).collect())
            .unwrap_or_default();
    }
    let mut idxs: Vec<usize> = nouns
        .iter()
        .filter_map(|n| by_noun.get(n))
        .flat_map(|v| v.iter().copied())
        .collect();
    idxs.sort_unstable();
    idxs.dedup();
    idxs.into_iter().map(|idx| entries[idx].clone()).collect()
}

fn select_scoped_items_by_nouns(
    entries: &[Item],
    by_noun: &HashMap<String, Vec<usize>>,
    nouns: &[&str],
) -> Vec<Item> {
    if nouns.is_empty() {
        return Vec::new();
    }
    if nouns.len() == 1 {
        return by_noun
            .get(nouns[0])
            .map(|idxs| idxs.iter().map(|&idx| entries[idx].clone()).collect())
            .unwrap_or_default();
    }
    let mut idxs: Vec<usize> = nouns
        .iter()
        .filter_map(|n| by_noun.get(*n))
        .flat_map(|v| v.iter().copied())
        .collect();
    idxs.sort_unstable();
    idxs.dedup();
    idxs.into_iter().map(|idx| entries[idx].clone()).collect()
}

/// 定稿：可选的精确复核 → 同对去重（顺延检查同一源剩余违规候选，不吞次近真违规）→ 按实测升序 → 截断。
/// `exact` 为 None 即缺省 AABB 口径。
#[cfg(test)]
fn finalize(raw: RawRuleResult, exact: Option<&precise::ExactMap>) -> RuleResultJson {
    finalize_with_limit(raw, exact, MAX_VIOLATIONS_PER_RULE)
}

fn effective_requirement(rule: &RuleSpec) -> String {
    if let CmpOp::OneOf { values_mm, tol_mm } = rule.op {
        return format!(
            "{} mm（容差 ±{tol_mm} mm）",
            values_mm.iter().map(f64::to_string).collect::<Vec<_>>().join(" 或 ")
        );
    }
    if RULES
        .iter()
        .find(|r| r.id == rule.id)
        .is_none_or(|r| r.threshold_mm == rule.threshold_mm)
    {
        return rule.requirement.into();
    }
    let v = rule.threshold_mm;
    match rule.op {
        CmpOp::Gt => format!(">{v} mm"),
        CmpOp::Gte => format!("≥{v} mm"),
        CmpOp::Lte => format!("≤{v} mm"),
        CmpOp::Eq { tol_mm } => format!("={v} mm（容差 ±{tol_mm} mm）"),
        CmpOp::GteSourceAttrOrSpanPlus { attr } => format!("≥{attr} + {v} mm"),
        _ => rule.requirement.into(),
    }
}

fn finalize_with_limit(mut raw: RawRuleResult, exact: Option<&precise::ExactMap>, limit: usize) -> RuleResultJson {
    let rule = &raw.rule;
    let refine = exact.filter(|_| precise_refinable(rule));
    let mut stats = exact.map(|_| PreciseStatsJson {
        refinable: refine.is_some(),
        aabb_findings: raw.findings.len(),
        ..PreciseStatsJson::default()
    });
    let mut violations: Vec<ViolationJson> = Vec::new();
    let mut pending_reviews = Vec::new();
    let mut pending_sources = HashSet::new();
    let mut seen_pairs: HashSet<(RefU64, RefU64)> = HashSet::new();
    // 隐式管身来自 HashMap，先固定源顺序再为每个源挑选尚未报告的构件对。
    raw.findings.sort_by_key(|f| f.source_refno);
    for finding in &raw.findings {
        let mut surviving = match (refine, stats.as_mut()) {
            (Some(map), Some(stats)) => {
                let count = pending_reviews.len();
                let kept = refine_finding_candidates(rule, finding, map, stats, &mut pending_reviews);
                if pending_reviews.len() != count { pending_sources.insert(finding.source_refno); }
                kept
            },
            _ => finding.candidates.iter().map(Verdict::aabb).collect(),
        };
        if surviving.is_empty() {
            continue;
        }
        surviving.sort_by(|a, b| a.measured.total_cmp(&b.measured)
            .then_with(|| a.cand.refno.cmp(&b.cand.refno)));
        let chosen = if rule.dedup_pairs {
            let mut picked: Option<Verdict<'_>> = None;
            for verdict in surviving {
                let pair = if finding.source_refno < verdict.cand.refno {
                    (finding.source_refno, verdict.cand.refno)
                } else {
                    (verdict.cand.refno, finding.source_refno)
                };
                if seen_pairs.insert(pair) {
                    picked = Some(verdict);
                    break;
                }
            }
            if picked.is_none()
                && let Some(stats) = stats.as_mut()
            {
                stats.dedup_merged += 1;
            }
            picked
        } else {
            surviving.into_iter().next()
        };
        let Some(verdict) = chosen else {
            continue;
        };
        let target = verdict.cand;
        violations.push(ViolationJson {
            source: ItemJson {
                refno: finding.source_refno,
                noun: finding.source_noun.clone(),
            },
            target: ItemJson { refno: target.refno, noun: target.noun.clone(), },
            measured_mm: verdict.measured,
            threshold_mm: match rule.op {
                CmpOp::OneOf { values_mm, .. } => values_mm.iter().copied().min_by(|a, b|
                    (verdict.measured as f64 - a).abs().total_cmp(&(verdict.measured as f64 - b).abs())).unwrap_or(finding.threshold_mm),
                _ => finding.threshold_mm,
            },
            margin_mm: margin_for(rule.op, verdict.measured, finding.threshold_mm),
            highlight_refnos: vec![
                finding.source_refno.to_pdms_str(),
                target.refno.to_pdms_str(),
            ],
            accuracy: verdict.accuracy,
            exact_surface_mm: verdict.exact_surface_mm,
            witness: verdict.witness.map(Into::into),
            copy_named: false,
        });
    }
    violations.sort_by(|a, b| {
        a.measured_mm
            .partial_cmp(&b.measured_mm)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let violation_total = violations.len();
    if let Some(stats) = stats.as_mut() {
        stats.kept = violation_total;
    }
    let mut coverage = coverage::Coverage::checked(
        "source",
        raw.source_items.saturating_sub(raw.unmeasured + pending_sources.len()),
    );
    coverage.measured = raw.measured_sources.saturating_sub(pending_sources.len());
    coverage.from_baseline = raw.reused_sources;
    coverage.proven_safe = coverage
        .checked
        .saturating_sub(coverage.measured + coverage.from_baseline);
    coverage.miss("missing_reference", raw.unmeasured);
    coverage.miss("pending_geometry", pending_sources.len());
    if rule.dedup_pairs {
        let mut seen = HashSet::new();
        pending_reviews.retain(|v| {
            let pair = if v.source_refno < v.target_refno {
                (&v.source_refno, &v.target_refno)
            } else {
                (&v.target_refno, &v.source_refno)
            };
            seen.insert((pair.0.clone(), pair.1.clone()))
        });
    }
    if raw.unknown_layers>0 {
        coverage.reason("insulation_unknown",raw.unknown_layers);
        coverage.unchecked+=coverage.checked;
        coverage.checked=0;
        coverage.from_baseline=0;
        coverage.proven_safe=0;
        coverage.measured=0;
        if coverage.applicable==0 {
            coverage.applicable=raw.unknown_layers;
            coverage.unchecked=raw.unknown_layers;
        }
    }
    coverage.pending = pending_reviews.len();
    if let Some(s) = stats.as_ref() {
        coverage.reason("mesh_unavailable", s.unavailable);
        coverage.reason("precise_capped", s.capped);
    }
    let truncated = violation_total.saturating_add(pending_reviews.len()) > limit;
    violations.truncate(limit);
    pending_reviews.truncate(limit.saturating_sub(violations.len()));
    RuleResultJson {
        assessment: coverage::Assessment::new(coverage, &effective_requirement(rule), violation_total, violations.len()),
        pending_reviews,
        id: rule.id,
        issue: rule.issue,
        discipline: rule.discipline,
        title: rule.title,
        requirement: rule.requirement,
        unit: UNIT,
        source_items: raw.source_items,
        target_items: raw.target_items,
        violation_total,
        violations,
        truncated,
        precise: stats,
        relation: rule_relation_of(rule.id),
    }
}

/// 逐个候选看精确结论，返回全部仍不过阈值的候选（按实测距离升序）；全部过了阈值则记 `cleared` 并返回空。
fn refine_finding_candidates<'a>(
    rule: &RuleSpec,
    finding: &'a Finding,
    exact: &precise::ExactMap,
    stats: &mut PreciseStatsJson,
    pending: &mut Vec<coverage::PendingReview>,
) -> Vec<Verdict<'a>> {
    let pending_before = pending.len();
    let source = precise::Side::of(finding.source_refno, &finding.source_noun);
    let mut kept: Vec<Verdict<'a>> = Vec::new();
    for cand in &finding.candidates {
        stats.candidates += 1;
        let target = precise::Side::of(cand.refno, &cand.noun);
        let outcome = precise::lookup(exact, source, target).unwrap_or(precise::ExactOutcome::Unavailable);
        let verdict = match outcome {
            precise::ExactOutcome::Unavailable | precise::ExactOutcome::Capped => {
                let capped = matches!(outcome, precise::ExactOutcome::Capped);
                if capped { stats.capped += 1; } else { stats.unavailable += 1; }
                if cand.same_owner_branch_junction && cand.measured <= JUNCTION_TOUCH_MAX_MM {
                    pending.push(coverage::PendingReview {
                        source_refno: finding.source_refno.to_pdms_str(),
                        target_refno: cand.refno.to_pdms_str(),
                        measured_mm: cand.measured,
                        reason: if capped { "precise_capped" } else { "mesh_unavailable" },
                    });
                    None
                } else {
                    Some(Verdict::aabb(cand))
                }
            }
            precise::ExactOutcome::Beyond(_) => {
                stats.exact += 1;
                None
            }
            precise::ExactOutcome::Distance(hit) => {
                stats.exact += 1;
                let distance = hit.distance_mm;
                let clearance = (distance - finding.source_pad_mm - cand.pad_mm).max(0.0);
                if cand.same_owner_branch_junction && distance <= JUNCTION_TOUCH_MAX_MM {
                    None
                } else if passes(rule.op, clearance, finding.threshold_mm) {
                    None
                } else if measures_surface_distance(rule.measure, &cand.noun) {
                    Some(Verdict {
                        cand,
                        measured: clearance,
                        accuracy: ACCURACY_EXACT_SURFACE,
                        exact_surface_mm: Some(distance),
                        witness: hit.witness,
                    })
                } else {
                    Some(Verdict { exact_surface_mm: Some(distance),..Verdict::aabb(cand) })
                }
            }
        };
        if let Some(verdict) = verdict {
            kept.push(verdict);
        }
    }
    if kept.is_empty() {
        if pending_before == pending.len() { stats.cleared += 1; }
    }
    kept
}

/// E3D 复制元素时给的缺省名：`Copy-of-…` 或 `Copy-(n)-of-…`（名前可带 `/`）。
fn is_copy_name(name: &str) -> bool {
    let Some(rest) = name.trim_start_matches('/').strip_prefix("Copy-") else {
        return false;
    };
    if rest.starts_with("of-") {
        return true;
    }
    rest.strip_prefix('(')
        .and_then(|r| r.split_once(")-of-"))
        .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// 元素自身、所在 BRAN 或所在 PIPE 的名字是复制名的那些 refno。
fn copy_named_refnos(refnos: &[RefU64], attrs: &dyn ElementAttributes) -> HashSet<RefU64> {
    refnos
        .iter()
        .copied()
        .filter(|&refno| {
            attrs.name_of(refno).is_some_and(|name| is_copy_name(&name))
                || ["BRAN", "PIPE"].iter().any(|noun| {
                    attrs
                        .ancestor_of_noun(refno, noun)
                        .is_some_and(|(_, name)| is_copy_name(&name))
                })
        })
        .collect()
}

fn tag_copy_named(results: &mut [RuleResultJson], copies: &HashSet<RefU64>) {
    for violation in results.iter_mut().flat_map(|r| r.violations.iter_mut()) {
        violation.copy_named =
            copies.contains(&violation.source.refno) || copies.contains(&violation.target.refno);
    }
}

/// `run` 的可选项。
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub keep_all_findings: bool,
    /// 对可复核的净距类规则做精确外表面距复核（见 [`precise`]）。
    pub precise: bool,
    /// 可选的 `SITE` / `ZONE` 范围 refno 列表：仅收窄源物项，目标集保持全量（#420）。
    pub scope: Option<Vec<RefU64>>,
    /// 项目级规则包覆盖阈值（`rule_id -> threshold_mm`，#513 M2-3）。
    pub threshold_overrides: std::collections::BTreeMap<String, f64>,
    /// 增量重算脏源白名单：仅对单调净距规则收窄源物项，目标集保留全量以保证与全量 100% 等价（#513 M3-2）。
    pub source_filter: Option<Arc<HashSet<RefU64>>>,
}

#[derive(Default)]
struct OpeningSnapshot {
    entries: Arc<Vec<(RefU64, String, Aabb)>>,
    gaps: std::collections::BTreeMap<&'static str, usize>,
}

impl OpeningSnapshot {
    fn failed(reason: &'static str) -> Self {
        Self { gaps: [(reason, 1)].into(), ..Default::default() }
    }
}

/// 采集墙/板构件名下的负几何孔洞（`NBOX` / `NCYL` / `NXTR`，#428）。
/// `GLOBAL_AABB_TREE` 只收录正实体构件，孔洞类规则通过本入口补齐负几何的世界包围盒。
async fn load_negative_openings_with_host(
    host: &dyn crate::host::RuleCheckHost,
    attrs: Arc<dyn ElementAttributes>,
) -> OpeningSnapshot {
    const HOST_NOUNS: &[&str] = &[
        "FLOOR", "CFLOOR", "WALL", "GWALL", "CWALL", "STWALL", "PANE", "PFIT", "FIXING", "FITT",
        "SBFI",
    ];
    let mut hosts: Vec<(RefU64, Aabb)> = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let (_state_label, ready) = host.spatial_tree_state();
        if !ready {
            return OpeningSnapshot::failed("tree_not_ready");
        }
        let probe = Aabb::new(
            Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
            Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
        );
        tree.locate_intersecting_bounds(&probe)
            .filter(|e| HOST_NOUNS.contains(&e.noun.as_str()))
            .map(|e| (e.refno, e.aabb))
            .collect()
    };
    if hosts.is_empty() {
        return OpeningSnapshot::default();
    }
    hosts.sort_unstable_by_key(|(r, _)| *r);
    let epoch = attrs.lineage_epoch();
    let hosts_hash = if epoch != 0 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for (refno, aabb) in &hosts {
            refno.hash(&mut hasher);
            for c in aabb.mins.coords.iter().chain(aabb.maxs.coords.iter()) {
                c.to_bits().hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    } else {
        None
    };
    static NEG_MEMO: std::sync::OnceLock<
        std::sync::RwLock<Vec<(u64, u64, Arc<Vec<(RefU64, String, Aabb)>>)>>,
    > = std::sync::OnceLock::new();
    if let Some(h) = hosts_hash {
        let lock = NEG_MEMO.get_or_init(|| std::sync::RwLock::new(Vec::new()));
        if let Ok(guard) = lock.read()
            && let Some((_, _, cached)) = guard.iter().find(|(e, hh, _)| *e == epoch && *hh == h)
        {
            return OpeningSnapshot { entries: Arc::clone(cached), ..Default::default() };
        }
    }

    let result = resolve_openings(host, attrs, hosts).await;
    // Never publish a failed or partial enumeration as a clean empty cache hit.
    if !result.gaps.is_empty() {
        return result;
    }
    let arc = &result.entries;
    if let Some(h) = hosts_hash {
        let lock = NEG_MEMO.get_or_init(|| std::sync::RwLock::new(Vec::new()));
        if let Ok(mut guard) = lock.write() {
            guard.retain(|(e, hh, _)| !(*e == epoch && *hh == h));
            if guard.len() >= 4 {
                guard.remove(0);
            }
            guard.push((epoch, h, Arc::clone(arc)));
        }
    }
    result
}

type OpeningTarget = (RefU64, String, Aabb);

async fn resolve_openings(
    host: &dyn crate::host::RuleCheckHost,
    attrs: Arc<dyn ElementAttributes>,
    hosts: Vec<(RefU64, Aabb)>,
) -> OpeningSnapshot {
    let collected = tokio::task::spawn_blocking(move || {
        const SUB_CONTAINERS: &[&str] = &["SBFI", "CMPF", "TMPL", "PFIT", "FIXING", "FITT", "FLOOR", "CFLOOR"];
        let mut result = OpeningSnapshot::default();
        let mut groups = std::collections::BTreeMap::<u32, Vec<OpeningTarget>>::new();
        let mut seen = HashSet::new();
        for (parent, bounds) in hosts {
            let mut pending = vec![parent];
            while let Some(node) = pending.pop() {
                let Ok(children) = attrs.try_children_of(node) else {
                    *result.gaps.entry("opening_children_failed").or_default() += 1;
                    continue;
                };
                for (id, noun) in children {
                    if node == parent && id != node && SUB_CONTAINERS.contains(&noun.as_str()) {
                        pending.push(id);
                    } else if NEGATIVE_OPENING_NOUNS.contains(&noun.as_str()) && seen.insert(id) {
                        if let Some(dbnum) = attrs.dbnum_of(id) {
                            groups.entry(dbnum).or_default().push((id, noun, bounds));
                        } else {
                            *result.gaps.entry("opening_db_unavailable").or_default() += 1;
                        }
                    }
                }
            }
        }
        (result, groups)
    }).await;
    let Ok((mut result, groups)) = collected else {
        return OpeningSnapshot::failed("opening_load_failed");
    };
    let mut entries = Vec::new();
    for (dbnum, targets) in groups {
        let count = targets.len();
        let Ok(set) = host.build_db_set(dbnum).await else {
            *result.gaps.entry("opening_db_unavailable").or_default() += count;
            continue;
        };
        let computed = tokio::task::spawn_blocking(move || {
            let mut items = Vec::new();
            let mut errors = Vec::new();
            for (id, noun, bounds) in targets {
                let el = set.element(e3d_io::refno::RefNo::new(id.get_0(), id.get_1()));
                let (lo, hi) = match negative_local_bounds(&el, &noun) {
                    Ok(Some(bounds)) => bounds,
                    Ok(None) => continue, // deliberately excluded large structural cut-out
                    Err(()) => {
                        errors.push("opening_geometry_failed");
                        continue;
                    }
                };
                let Some(raw) = e3d_model::transform::world_matrix(&el).ok()
                    .and_then(|world| transform_local_bounds(&world, lo, hi)) else {
                    errors.push("opening_transform_failed");
                    continue;
                };
                if let Some(clipped) = clip_negative_to_host(&raw, &bounds) {
                    items.push((id, noun, clipped));
                }
            }
            (items, errors)
        }).await;
        match computed {
            Ok((items, errors)) => {
                entries.extend(items);
                for reason in errors {
                    *result.gaps.entry(reason).or_default() += 1;
                }
            }
            Err(_) => *result.gaps.entry("opening_load_failed").or_default() += count,
        }
    }
    result.entries = Arc::new(entries);
    result
}

type LocalBounds = ([f64; 3], [f64; 3]);

// Ok(None) is reserved for known, intentional size exclusions.
fn negative_local_bounds(el: &e3d_io::db_element::DbElement, noun: &str) -> Result<Option<LocalBounds>, ()> {
    const MAX_OPENING_SPAN_MM: f64 = 8000.0;
    const MAX_CYL_DIAM_MM: f64 = 6000.0;
    const MAX_PUNCH_DEPTH_MM: f64 = 20000.0;
    let dimension = |key: &str| {
        el.get_double(key).map_err(|_| ())?.filter(|v| v.is_finite()).ok_or(())
    };
    let bounds = match noun {
        "NBOX" => {
            let (x, y, z) = (dimension("XLEN")?, dimension("YLEN")?, dimension("ZLEN")?);
            if x <= 0. || y <= 0. || z <= 0. { return Err(()); }
            if x > MAX_OPENING_SPAN_MM && y > MAX_OPENING_SPAN_MM { return Ok(None); }
            let half = [x, y, z].map(|v| v.min(MAX_PUNCH_DEPTH_MM) * 0.5);
            (half.map(|v| -v), half)
        }
        "NCYL" => {
            let (d, h) = (dimension("DIAM")?, dimension("HEIG")?.abs());
            if d <= 0. || h <= 0. { return Err(()); }
            if d > MAX_CYL_DIAM_MM { return Ok(None); }
            let half = [d * 0.5, d * 0.5, h.min(MAX_PUNCH_DEPTH_MM) * 0.5];
            (half.map(|v| -v), half)
        }
        "NXTR" => {
            let h = dimension("HEIG")?.clamp(-MAX_PUNCH_DEPTH_MM, MAX_PUNCH_DEPTH_MM);
            if h == 0. { return Err(()); }
            let (mut x0, mut x1) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for lp in el.members().map_err(|_| ())? {
                for vert in lp.members().map_err(|_| ())? {
                    let [x, y, _] = vert.get_position("POS").map_err(|_| ())?.ok_or(())?;
                    if !x.is_finite() || !y.is_finite() { return Err(()); }
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                    y0 = y0.min(y);
                    y1 = y1.max(y);
                }
            }
            if x1 <= x0 || y1 <= y0 { return Err(()); }
            if x1 - x0 > MAX_OPENING_SPAN_MM || y1 - y0 > MAX_OPENING_SPAN_MM { return Ok(None); }
            ([x0, y0, 0.0f64.min(h)], [x1, y1, 0.0f64.max(h)])
        }
        _ => return Err(()),
    };
    Ok(Some(bounds))
}

fn clip_negative_to_host(neg: &Aabb, host: &Aabb) -> Option<Aabb> {
    let mins = Point::new(neg.mins.x.max(host.mins.x), neg.mins.y.max(host.mins.y), neg.mins.z.max(host.mins.z));
    let maxs = Point::new(neg.maxs.x.min(host.maxs.x), neg.maxs.y.min(host.maxs.y), neg.maxs.z.min(host.maxs.z));
    (mins.x <= maxs.x && mins.y <= maxs.y && mins.z <= maxs.z).then(|| Aabb::new(mins, maxs))
}

fn transform_local_bounds(world: &glam::DMat4, lmin: [f64; 3], lmax: [f64; 3]) -> Option<Aabb> {
    let mut mins = [f32::INFINITY; 3];
    let mut maxs = [f32::NEG_INFINITY; 3];
    for &x in &[lmin[0], lmax[0]] {
        for &y in &[lmin[1], lmax[1]] {
            for &z in &[lmin[2], lmax[2]] {
                let p = world.transform_point3(glam::DVec3::new(x, y, z));
                if !p.is_finite() || !p.as_vec3().is_finite() {
                    return None;
                }
                mins[0] = mins[0].min(p.x as f32);
                mins[1] = mins[1].min(p.y as f32);
                mins[2] = mins[2].min(p.z as f32);
                maxs[0] = maxs[0].max(p.x as f32);
                maxs[1] = maxs[1].max(p.y as f32);
                maxs[2] = maxs[2].max(p.z as f32);
            }
        }
    }
    Some(Aabb::new(mins.into(), maxs.into()))
}

/// 单次空间校验/增量重算共享的不可变空间快照（避免脏锥扩圈与规则评测之间发生 TOCTOU 快照分裂或重复读树/读管身库）。
pub(crate) struct SpatialSnapshot {
    pub entries: Vec<Item>,
    pub tubes: HashMap<RefU64, Aabb>,
    pub equipment: HashMap<RefU64, Aabb>,
    pub tree_state: String,
    pub ready: bool,
    pub warnings: Vec<String>,
    pub tube_read_failed: bool,
    pub opening_gaps: std::collections::BTreeMap<&'static str, usize>,
}

/// 读取一次完整的空间快照（`GLOBAL_AABB_TREE` + 负几何孔洞 + 隐式管身并集盒 + 设备并集盒）。
pub(crate) async fn load_spatial_snapshot_with_host(
    host: &dyn crate::host::RuleCheckHost,
    rules: &[&'static RuleSpec],
    attrs: Arc<dyn ElementAttributes>,
    load_all_nouns: bool,
) -> Arc<SpatialSnapshot> {
    let mut warnings = Vec::new();
    let mut opening_gaps = Default::default();
    let wanted_nouns = if load_all_nouns { None } else { all_nouns(rules) };
    let (mut entries, tree_state, ready) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let (state_label, ready) = host.spatial_tree_state();
        let entries = if ready {
            collect_tree_entries(&tree, wanted_nouns.as_ref())
        } else {
            Vec::new()
        };
        (entries, state_label, ready)
    };
    if !ready {
        warnings.push(format!("空间树未就绪（{tree_state}），结果为空"));
    } else if rules_need_negative_openings(rules) {
        let existing: HashSet<RefU64> = entries.iter().map(|e| e.refno).collect();
        let neg_openings = load_negative_openings_with_host(host, Arc::clone(&attrs)).await;
        opening_gaps = neg_openings.gaps;
        for (refno, noun, aabb) in neg_openings.entries.iter() {
            if !existing.contains(refno)
                && wanted_nouns.as_ref().is_none_or(|set| set.contains(noun))
            {
                entries.push(Item { refno: *refno, noun: noun.clone(), aabb: *aabb, bran_hint: None, });
            }
        }
    }

    let need_tube = load_all_nouns
        || rules.iter().any(|r| {
            r.source.include_tube_union
                || matches!(r.target, TargetSpec::Set(spec) if spec.include_tube_union)
                || matches!(
                    r.target,
                    TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_)
                )
        });
    let mut tube_read_failed = false;
    let tubes = if need_tube {
        match host.read_tube_index().await {
            Ok(map) => map,
            Err(error) => {
                tube_read_failed = true;
                warnings.push(format!("隐式管身索引读取失败，管身口径缺省: {error}"));
                HashMap::new()
            }
        }
    } else {
        HashMap::new()
    };

    let need_equipment = load_all_nouns || rules.iter().any(|rule| rule_needs_equipment(rule));
    let (entries, equipment) = if need_equipment && !entries.is_empty() {
        let eq_attrs = Arc::clone(&attrs);
        tokio::task::spawn_blocking(move || {
            let eq = equipment_unions(&entries, eq_attrs.as_ref());
            (entries, eq)
        })
        .await
        .unwrap_or_else(|_| (Vec::new(), HashMap::new()))
    } else {
        (entries, HashMap::new())
    };

    Arc::new(SpatialSnapshot { entries, tubes, equipment, tree_state, ready, warnings, tube_read_failed, opening_gaps })
}

/// 全量跑规则。`ids` 为 None/空时跑全部内置规则；未知 id 进 `warnings`。
/// 树未 Ready 时结果为空（`tree_state` 与 `warnings` 说明），由上层决定要不要重试。
pub async fn run_with(
    ids: Option<Vec<String>>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    run_with_host(crate::host::host().as_ref(), ids, attrs, options).await
}

/// 显式注入 [`crate::host::RuleCheckHost`] 全量跑规则。
pub async fn run_with_host(
    host: &dyn crate::host::RuleCheckHost,
    ids: Option<Vec<String>>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    let (rules, warnings) = {
        let (rules, unknown) = select_rules(ids.as_deref());
        let warnings: Vec<String> = unknown
            .iter()
            .map(|id| format!("未知规则 id: {id}"))
            .collect();
        (rules, warnings)
    };
    let memo_attrs: Arc<dyn ElementAttributes> = Arc::new(MemoizedElementAttributes::new(attrs));
    let snapshot = load_spatial_snapshot_with_host(host, &rules, Arc::clone(&memo_attrs), false).await;
    run_with_snapshot_with_host(host, rules, warnings, snapshot, memo_attrs, options).await
}

/// 在已冻结的 [`SpatialSnapshot`] 上执行空间规则（供增量脏锥评测与全量回退共用同一快照，杜绝 TOCTOU 与重复读树）。
pub(crate) async fn run_with_snapshot_with_host(
    host: &dyn crate::host::RuleCheckHost,
    rules: Vec<&'static RuleSpec>,
    mut warnings: Vec<String>,
    snapshot: Arc<SpatialSnapshot>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    let t0 = Instant::now();
    let (scope_cfg, scope_cfg_warn) = load_scope_naming_config_with_warning();
    if let Some(warn) = scope_cfg_warn {
        warnings.push(warn);
    }
    warnings.extend(snapshot.warnings.iter().cloned());
    let tree_state = snapshot.tree_state.clone();
    let ready = snapshot.ready;
    let tube_failed = snapshot.tube_read_failed;
    let opening_gaps = snapshot.opening_gaps.clone();

    // 评测里 same-BRAN 排除会走 attrs 同步读库，挪到阻塞线程，不占 worker。
    let tag_attrs = Arc::clone(&attrs);
    let precise_mode = options.precise;
    let requested_scope = options.scope;
    let threshold_overrides = options.threshold_overrides;
    let source_filter = options.source_filter;
    let (raws, scope_applied, scope_warnings) = tokio::task::spawn_blocking(move || {
        let resolved_scope = requested_scope
            .as_deref()
            .map(|req| resolve_site_zone_scope(req, attrs.as_ref()));
        let mut batch_cache = BatchEvalCache::new(
            &snapshot.entries,
            &snapshot.tubes,
            &snapshot.equipment,
            attrs.as_ref(),
            resolved_scope.as_ref(),
            &scope_cfg,
        );
        let raws: Vec<RawRuleResult> = rules
            .iter()
            .map(|rule| {
                let mut effective = **rule;
                if let Some(&ov) = threshold_overrides.get(rule.id) {
                    effective.threshold_mm = ov;
                }
                batch_cache.evaluate_rule_with_source_filter(&effective, precise_mode, source_filter.as_deref())
            })
            .collect();
        let (applied, warns) = match resolved_scope {
            Some(s) => (Some(s.applied), s.warnings),
            None => (None, Vec::new()),
        };
        (raws, applied, warns)
    })
    .await
    .unwrap_or_else(|join| {
        warnings.push(format!("规则评测任务异常结束: {join}"));
        (Vec::new(), None, Vec::new())
    });
    warnings.extend(scope_warnings);

    let (exact, precise_status, precise_pairs_total, precise_pairs_capped) = if precise_mode {
        match refine_exact_with_host(host, &raws, &mut warnings).await {
            Some(run) => {
                let status = if run.pairs_capped > 0 { "partial" } else { "full" };
                (Some(run.map), Some(status), run.pairs_total, run.pairs_capped)
            }
            None => (None, Some("failed"), 0, 0),
        }
    } else {
        (None, None, 0, 0)
    };
    let mut results: Vec<RuleResultJson> = raws
        .into_iter()
        .map(|raw| {
            let fallback = precise::ExactMap::new();
            let map = if precise_mode { Some(exact.as_ref().unwrap_or(&fallback)) } else { None };
            let needs_openings = rules_need_negative_openings(&[&raw.rule]);
            let needs_tube = raw.rule.source.include_tube_union
                || matches!(raw.rule.target, TargetSpec::Set(spec) if spec.include_tube_union)
                || matches!(raw.rule.target, TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_));
            let mut row = finalize_with_limit(raw, map, if options.keep_all_findings { usize::MAX } else { MAX_VIOLATIONS_PER_RULE });
            if !ready { row.assessment.unavailable("tree_not_ready", row.violation_total); }
            if needs_openings {
                row.assessment.mark_opening_gaps(&opening_gaps, row.violation_total);
            }
            if tube_failed && needs_tube {
                row.assessment.unavailable("tube_read_failed", row.violation_total);
            }
            row
        })
        .collect();

    let precise_status = if precise_status == Some("full")
        && results
            .iter()
            .any(|r| r.precise.as_ref().is_some_and(|s| s.unavailable > 0))
    {
        Some("partial")
    } else {
        precise_status
    };
    let reported: Vec<RefU64> = results
        .iter()
        .flat_map(|r| r.violations.iter())
        .flat_map(|v| [v.source.refno, v.target.refno])
        .collect::<HashSet<_>>().into_iter().collect();
    if !reported.is_empty() {
        match tokio::task::spawn_blocking(move || copy_named_refnos(&reported, tag_attrs.as_ref()))
            .await
        {
            Ok(copies) => tag_copy_named(&mut results, &copies),
            Err(join) => warnings.push(format!("复制名标记任务异常结束: {join}")),
        }
    }

    RuleCheckResponse {
        tree_state,
        precise: exact.is_some(),
        precise_status,
        precise_pairs_total,
        precise_pairs_capped,
        rules_run: results.len(),
        scope_applied,
        results,
        elapsed_ms: t0.elapsed().as_millis(),
        warnings,
    }
}

struct RefineExactRun {
    map: precise::ExactMap,
    pairs_total: usize,
    pairs_capped: usize,
}

/// 按无序规范对归并全部可复核规则的候选对（上界取最大、优先按最小 AABB 实测距排序），并按 `cap` 切分
fn collect_precise_requests(
    raws: &[RawRuleResult],
    cap: usize,
) -> (Vec<precise::PairRequest>, Vec<(precise::Side, precise::Side)>) {
    let mut bounds: HashMap<(precise::Side, precise::Side), (f32, f32)> = HashMap::new();
    for raw in raws.iter().filter(|raw| precise_refinable(&raw.rule)) {
        for finding in &raw.findings {
            let source = precise::Side::of(finding.source_refno, &finding.source_noun);
            for cand in &finding.candidates {
                let target = precise::Side::of(cand.refno, &cand.noun);
                let key = precise::canonical_pair(source, target);
                let bound = finding.threshold_mm as f32
                    + finding.source_pad_mm
                    + cand.pad_mm
                    + PRECISE_BOUND_SLACK_MM;
                let aabb_mm = cand.measured as f32;
                bounds
                    .entry(key)
                    .and_modify(|(kept_bound, min_aabb)| {
                        *kept_bound = kept_bound.max(bound);
                        *min_aabb = min_aabb.min(aabb_mm);
                    })
                    .or_insert((bound, aabb_mm));
            }
        }
    }
    if bounds.len() <= cap {
        let requests = bounds
            .into_iter()
            .map(|((source, target), (bound_mm, _))| precise::PairRequest {
                source,
                target,
                bound_mm,
            })
            .collect();
        return (requests, Vec::new());
    }
    let mut ordered: Vec<((precise::Side, precise::Side), f32, f32)> = bounds
        .into_iter()
        .map(|(pair, (bound_mm, min_aabb))| (pair, bound_mm, min_aabb))
        .collect();
    ordered.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    let mut requests = Vec::with_capacity(cap);
    let mut capped = Vec::with_capacity(ordered.len().saturating_sub(cap));
    for (idx, ((source, target), bound_mm, _)) in ordered.into_iter().enumerate() {
        if idx < cap {
            requests.push(precise::PairRequest { source, target, bound_mm, });
        } else {
            capped.push((source, target));
        }
    }
    (requests, capped)
}

/// 收集可复核规则的无序候选对，读叶子行、拼网格、求精确外表面距。同一无序对在多条规则或双向互检里
/// 只算一次；超过 [`MAX_PRECISE_PAIRS`] 时优先精算最紧的前 `MAX_PRECISE_PAIRS` 对，其余记 `Capped` 保留估算。
async fn refine_exact_with_host(
    host: &dyn crate::host::RuleCheckHost,
    raws: &[RawRuleResult],
    warnings: &mut Vec<String>,
) -> Option<RefineExactRun> {
    let (requests, capped_pairs) = collect_precise_requests(raws, MAX_PRECISE_PAIRS);
    let pairs_capped = capped_pairs.len();
    let pairs_total = requests.len() + pairs_capped;
    if pairs_total == 0 {
        return Some(RefineExactRun { map: precise::ExactMap::new(), pairs_total: 0, pairs_capped: 0, });
    }
    if pairs_capped > 0 {
        warnings.push(format!(
            "精确复核无序候选 {pairs_total} 对超过上限 {MAX_PRECISE_PAIRS}，已优先精算前 {} 对，其余 {pairs_capped} 对按 AABB 口径保留",
            requests.len()
        ));
    }
    let refnos: HashSet<RefU64> = requests
        .iter()
        .flat_map(|request| [request.source.refno, request.target.refno])
        .collect();
    let (rows, fetch_warnings) = if refnos.is_empty() {
        (HashMap::new(), Vec::new())
    } else {
        precise::fetch_rows(&SUL_DB, refnos, precise::FETCH_CONCURRENCY).await
    };
    warnings.extend(fetch_warnings);
    let meshes_dir = host.meshes_dir();
    let pair_count = requests.len();
    match tokio::task::spawn_blocking(move || precise::compute(&requests, &rows, &meshes_dir)).await
    {
        Ok(mut exact) => {
            let unavailable = exact
                .values()
                .filter(|outcome| matches!(outcome, precise::ExactOutcome::Unavailable))
                .count();
            if unavailable > 0 {
                warnings.push(format!(
                    "精确复核 {pair_count} 对候选中 {unavailable} 对缺网格，按 AABB 口径保留"
                ));
            }
            for pair in capped_pairs {
                exact.insert(pair, precise::ExactOutcome::Capped);
            }
            Some(RefineExactRun { map: exact, pairs_total, pairs_capped, })
        }
        Err(join) => {
            warnings.push(format!("精确复核任务异常结束，本次按 AABB 口径出结果: {join}"));
            None
        }
    }
}

// 测试

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::room::Item as RoomItem;
    use crate::types::{RoomPanelMap, RoomPanels};
    use aios_core::{RefU64, RefnoEnum};
    use std::collections::HashMap;

    #[derive(Default)]
    pub(crate) struct StubAttrs {
        pub(crate) brans: HashMap<RefU64, RefU64>,
        pub(crate) owners: HashMap<RefU64, RefU64>,
        pub(crate) names: HashMap<RefU64, String>,
        pub(crate) nouns: HashMap<RefU64, String>,
        pub(crate) attrs: HashMap<(RefU64, &'static str), String>,
        pub(crate) specs: HashMap<RefU64, i64>,
        pub(crate) ancestors: HashMap<(RefU64, &'static str), (RefU64, String)>,
        pub(crate) children: HashMap<RefU64, Vec<(RefU64, String)>>,
    }

    impl ElementAttributes for StubAttrs {
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> { Some(1) }
        fn name_of(&self, refno: RefU64) -> Option<String> { self.names.get(&refno).cloned() }
        fn noun_of(&self, refno: RefU64) -> Option<String> { self.nouns.get(&refno).cloned() }
        fn spec_value_of(&self, refno: RefU64) -> i64 { self.specs.get(&refno).copied().unwrap_or(crate::types::SPEC_VALUE_OTHER) }
        fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> { self.brans.get(&refno).copied() }
        fn owner_of(&self, refno: RefU64) -> Option<RefU64> { self.owners.get(&refno).copied() }
        fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
            self.attrs.iter().find_map(|((r, k), v)| (*r == refno && *k == key).then(|| v.clone()))
        }
        fn ancestor_of_noun(&self, refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
            let target = noun.trim().to_ascii_uppercase();
            self.ancestors.iter().find_map(|((r, n), v)| (*r == refno && n.eq_ignore_ascii_case(&target)).then(|| v.clone()))
        }
        fn children_of(&self, parent: RefU64) -> Vec<(RefU64, String)> { self.children.get(&parent).cloned().unwrap_or_default() }
    }

    pub(crate) fn item(refno: u64, noun: &str, min: [f32; 3], max: [f32; 3]) -> RoomItem {
        RoomItem { refno: RefU64(refno), noun: noun.to_string(), aabb: Aabb::new(min.into(), max.into()) }
    }

    pub(crate) fn single_room(room_num: &str, room_id: u64, min: [f32; 3], max: [f32; 3]) -> crate::room::RoomSemantics {
        let mut map = RoomPanelMap::default();
        let panel_ref = RefnoEnum::from(RefU64(room_id * 100 + 1));
        map.rooms.push(RoomPanels { room: RefnoEnum::from(RefU64(room_id)), room_num: room_num.to_string(), panels: vec![panel_ref] });
        map.all_panels.insert(panel_ref);
        let mut boxes = HashMap::new();
        boxes.insert(panel_ref.refno(), Aabb::new(min.into(), max.into()));
        crate::room::RoomSemantics::build(&map, &boxes)
    }
}

#[cfg(test)]
mod tests;
