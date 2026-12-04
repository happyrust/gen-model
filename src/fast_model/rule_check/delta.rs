//! 规则校验增量局部重算（GitHub #513 M3-2：`POST /api/v1/rule-check/run-delta`）。
//!
//! 设计原则：
//! - 脏锥（dirty cone）计算与补丁合并均为纯函数，可直接在内存快照上与全量重算逐指纹对拍；
//! - 空间引擎对固定上限探针的单调下界规则（`Gt` / `Gte`）按脏锥裁剪源集，目标树保持全量；
//!   对非单调或动态尺寸规则（`Lte` / `Range` / `OneOf` / `Eq` / `OutsideForbiddenRange` / `GteSourceAttrOrSpanPlus`）
//!   仍跑完整 scope 并按规则 ID 整规则替换；
//! - 脏锥扩张包含三步闭包与安全回退：
//!   1. 变更种子 + 所属 `BRAN` / `EQUI` 祖先 + 容器节点递归子孙展开（`SITE`/`ZONE`/`PIPE`/`HVAC`/`SUBE`/`EQUI`/`BRAN`/宿主墙板等，带占比短路）+ 基线违规历史邻居；
//!   2. 若存在既不在当前空间快照、也不在基线违规、也查不到 `noun_of` 的不可解析删除子件（可能收缩了 `EQUI`/`TUBI` 并集盒或孔洞），安全回退全量；
//!   3. R-tree 以各向异性半径（分离水平 `xy` 与竖向 `z`，叠加实测最大隔热层双倍余量）外扩一跳邻居 + 基线单调空间违规图不动点闭包；
//! - 任一前提不满足（基线非 `Completed`、`(project, mdb, namespace)` 不一致、规则包校验和变化、引擎/规则/范围/精确模式不一致、
//!   脏锥占比超阈值或合并后单规则触顶 500 条上限）均自动回退全量重算并记录 `fallback_reason`。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::str::FromStr;

use aios_core::RefU64;
use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use parry3d::bounding_volume::Aabb;
use serde::{Deserialize, Serialize};

use crate::data_interface::increment_pipeline::IncrResult;
use crate::fast_model::spatial_query::ElementAttributes;

use super::governance::RulePackRecord;
use super::orchestrator::{
    CreateRunParams, ENGINE_ATTRS, ENGINE_BRAN, ENGINE_ROOMS, ENGINE_SPATIAL, ValidatedRunPlan,
    validate_create_run_params,
};
use super::store::{CheckRunFinding, CheckRunRecord, CheckRunStatus};
use super::{
    ConeExpansionRadii, Item, MAX_VIOLATIONS_PER_RULE, RuleSpec, expand_anisotropic,
    resolve_effective_insulation_mm, rule_cone_radii_mm, rule_supports_dirty_cone_filter,
    rule_uses_insulation_expansion,
};

/// 默认脏锥占比回退阈值：脏锥内空间物项超过全量 30% 时直接回退全量重算。
pub const DEFAULT_MAX_DIRTY_RATIO: f64 = 0.30;

/// 需要递归展开子孙的容器/宿主 noun 白名单（覆盖容器属性变更与孔洞宿主变更）。
const CONTAINER_NOUNS: &[&str] = &[
    "SITE", "ZONE", "PIPE", "HVAC", "BRAN", "EQUI", "EQUIP", "SUBE", "STRU", "FRMW", "SBFR",
    "WALL", "GWALL", "CWALL", "STWALL", "FLOOR", "CFLOOR", "PANE", "SBFI", "CMPF", "TMPL",
    "PFIT", "FIXING", "FITT",
];

/// 增量规则校验入参（`POST /api/v1/rule-check/run-delta`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateDeltaRunParams {
    /// 基线 `CheckRunRecord.run_id`；缺省时自动取当前 `(project, mdb, namespace)` 最近一次 `completed` 任务。
    #[serde(default)]
    pub baseline_run_id: Option<String>,
    /// 本次增量变更的构件 refno 列表（支持 `a_b` 或 `a/b`），必填且非空。
    #[serde(default)]
    pub changed_refnos: Vec<String>,
    /// 脏锥占比回退上限 `(0.0, 1.0]`，缺省 `0.30`。
    #[serde(default)]
    pub max_dirty_ratio: Option<f64>,
    #[serde(flatten)]
    pub run: CreateRunParams,
}

/// 边界校验通过后的增量重算计划。
#[derive(Debug, Clone)]
pub struct ValidatedDeltaRunPlan {
    pub baseline_run_id: Option<String>,
    pub changed_refnos: Vec<RefU64>,
    pub max_dirty_ratio: f64,
    pub run_plan: ValidatedRunPlan,
    pub requested_rules: Option<Vec<String>>,
}

/// O(N) 解析并去重 `changed_refnos`（支持 `a_b` 与 `a/b`，明确拦截空白项与非法格式）。
pub fn parse_changed_refnos(raw_list: &[String]) -> Result<Vec<RefU64>, String> {
    if raw_list.is_empty() {
        return Err("changed_refnos 不能为空，至少需要传入 1 个变更构件 refno".to_string());
    }
    let mut seen = HashSet::with_capacity(raw_list.len());
    let mut out = Vec::with_capacity(raw_list.len());
    for entry in raw_list {
        let mut entry_had_token = false;
        for token in entry
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            entry_had_token = true;
            let parsed = parse_refno_token(token).ok_or_else(|| {
                format!("changed_refnos 含非法 refno（应为 a_b 或 a/b）: {token}")
            })?;
            if seen.insert(parsed) {
                out.push(parsed);
            }
        }
        if !entry_had_token {
            return Err("changed_refnos 不能包含空白条目".to_string());
        }
    }
    if out.is_empty() {
        return Err("changed_refnos 不能为空，至少需要传入 1 个变更构件 refno".to_string());
    }
    Ok(out)
}

/// 边界校验增量入参：O(N) 解析 `changed_refnos`、校核 `max_dirty_ratio` 与底层 `CreateRunParams`。
pub fn validate_delta_run_params(
    params: &CreateDeltaRunParams,
) -> Result<ValidatedDeltaRunPlan, String> {
    let changed_refnos = parse_changed_refnos(&params.changed_refnos)?;

    let max_dirty_ratio = match params.max_dirty_ratio {
        Some(r) => {
            if !r.is_finite() || !(r > 0.0 && r <= 1.0) {
                return Err(format!(
                    "max_dirty_ratio={r} 非法，必须为 (0.0, 1.0] 范围内的有限数值"
                ));
            }
            r
        }
        None => DEFAULT_MAX_DIRTY_RATIO,
    };

    let baseline_run_id = params
        .baseline_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let run_plan = validate_create_run_params(&params.run)?;
    Ok(ValidatedDeltaRunPlan {
        baseline_run_id,
        changed_refnos,
        max_dirty_ratio,
        run_plan,
        requested_rules: params.run.rules.clone(),
    })
}

/// 从 `IncrementPipeline` 增量结果提取去重后的变更 refno 集合，供增量重算直接衔接。
pub fn changed_refnos_from_incr_result(incr: &IncrResult) -> Vec<RefU64> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for refno in incr.all_changed_refnos() {
        if refno.is_valid() && seen.insert(refno) {
            out.push(refno);
        }
    }
    out
}

fn normalized_string_set(items: Option<&[String]>) -> BTreeSet<String> {
    items
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 校验基线 `CheckRunRecord` 是否满足增量补丁前提（含完整 `(project, mdb, namespace)` 身份核对）；
/// 不满足时返回明确回退原因码。
pub fn check_baseline_compatibility(
    baseline: &CheckRunRecord,
    project: &str,
    mdb: &str,
    namespace: &str,
    plan: &ValidatedRunPlan,
    requested_rules: Option<&[String]>,
    active_pack: &RulePackRecord,
) -> Result<(), String> {
    if baseline.project.trim() != project.trim() {
        return Err("baseline_project_mismatch".to_string());
    }
    if baseline.mdb.trim() != mdb.trim() {
        return Err("baseline_mdb_mismatch".to_string());
    }
    if baseline.namespace.trim() != namespace.trim() {
        return Err("baseline_namespace_mismatch".to_string());
    }
    if baseline.status != CheckRunStatus::Completed {
        return Err(format!(
            "baseline_status_not_completed:{}",
            baseline.status.as_str()
        ));
    }
    if baseline.rule_pack_checksum.as_deref() != Some(active_pack.checksum.as_str()) {
        return Err("rule_pack_checksum_changed".to_string());
    }
    let base_engines: BTreeSet<String> = baseline.engines.iter().cloned().collect();
    let cur_engines: BTreeSet<String> = plan.engines.iter().cloned().collect();
    if base_engines != cur_engines {
        return Err("engines_mismatch".to_string());
    }
    if normalized_string_set(baseline.rules.as_deref()) != normalized_string_set(requested_rules) {
        return Err("rules_mismatch".to_string());
    }
    if normalized_string_set(baseline.scope.as_deref())
        != normalized_string_set(plan.scope_raw.as_deref())
    {
        return Err("scope_mismatch".to_string());
    }
    if baseline.precise != plan.precise {
        return Err("precise_mode_mismatch".to_string());
    }
    if baseline.respect_scope != plan.respect_scope {
        return Err("respect_scope_mismatch".to_string());
    }
    Ok(())
}

/// 计算本批单调空间规则在规则包阈值覆盖下的各向异性最大半径，并注明是否需要叠加隔热层外扩。
pub fn max_monotone_spatial_radii_mm(
    rules: &[&'static RuleSpec],
    threshold_overrides: &BTreeMap<String, f64>,
) -> (ConeExpansionRadii, bool) {
    let mut radii = ConeExpansionRadii::default();
    let mut uses_insulation = false;
    for rule in rules
        .iter()
        .filter(|rule| rule_supports_dirty_cone_filter(rule))
    {
        let eff = threshold_overrides
            .get(rule.id)
            .copied()
            .unwrap_or(rule.threshold_mm);
        radii = radii.merge_max(rule_cone_radii_mm(rule, eff));
        if rule_uses_insulation_expansion(rule) {
            uses_insulation = true;
        }
    }
    (radii, uses_insulation)
}

/// 扫描当前快照内所有物项与管身的实测最大单侧隔热层厚度（mm）；未保温模型返回 `0.0`，
/// 超过 500mm 的特厚保温也能准确覆盖（双侧取 `2.0 * max`）。
pub(crate) fn max_observed_insulation_mm(
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
) -> f32 {
    let mut max_mm = 0.0f32;
    for item in entries {
        let mm = resolve_effective_insulation_mm(item.refno, item.bran_hint, attrs);
        if mm.is_finite() && mm > max_mm {
            max_mm = mm;
        }
    }
    for &bran in tubes.keys() {
        let mm = resolve_effective_insulation_mm(bran, Some(bran), attrs);
        if mm.is_finite() && mm > max_mm {
            max_mm = mm;
        }
    }
    max_mm
}

fn parse_refno_token(raw: &str) -> Option<RefU64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('_', "/");
    RefU64::from_str(&normalized)
        .or_else(|_| RefU64::from_str(trimmed))
        .ok()
        .filter(RefU64::is_valid)
}

/// 提取一条违规记录关联的全部有效构件 refno（source / target / branch / highlight）。
pub fn finding_refnos(finding: &CheckRunFinding) -> Vec<RefU64> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Some(r) = parse_refno_token(raw)
            && !out.contains(&r)
        {
            out.push(r);
        }
    };
    push(&finding.source_refno);
    if let Some(ref t) = finding.target_refno {
        push(t);
    }
    if let Some(ref b) = finding.branch_refno {
        push(b);
    }
    for h in &finding.highlight_refnos {
        push(h);
    }
    out
}

/// 脏锥扩张计划产物。
#[derive(Debug, Clone)]
pub struct DirtyConePlan {
    pub seeds: HashSet<RefU64>,
    pub dirty_cone: HashSet<RefU64>,
    pub total_spatial_items: usize,
    pub dirty_ratio: f64,
    pub expansion_radii: ConeExpansionRadii,
    pub max_search_radius_mm: f32,
    pub exceeds_threshold: bool,
    /// 存在既不在当前快照、也不在基线违规、也无法解析 noun 的已删除子件（可能影响 `EQUI`/`TUBI` 并集盒或孔洞）时置 `true`，须回退全量。
    pub has_unresolvable_deletion: bool,
}

fn union_aabb(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(
        parry3d::math::Point::new(
            a.mins.x.min(b.mins.x),
            a.mins.y.min(b.mins.y),
            a.mins.z.min(b.mins.z),
        ),
        parry3d::math::Point::new(
            a.maxs.x.max(b.maxs.x),
            a.maxs.y.max(b.maxs.y),
            a.maxs.z.max(b.maxs.z),
        ),
    )
}

fn is_container_noun(noun: &str) -> bool {
    CONTAINER_NOUNS.contains(&noun)
}

/// 展开变更 refno 的 `BRAN`/`EQUI` 祖先与递归容器子孙树（含多级 `SITE/ZONE/PIPE/EQUI/SUBE/BRAN`/墙板孔洞宿主），
/// 若已触及的空间条目占比超过 `max_dirty_ratio` 立即短路返回 `true`。
fn expand_seed_hierarchy_bounded(
    changed_refnos: &[RefU64],
    aabb_by_refno: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    max_dirty_ratio: f64,
    seeds: &mut HashSet<RefU64>,
) -> bool {
    let total_spatial = aabb_by_refno.len();
    let spatial_budget = if total_spatial == 0 {
        usize::MAX
    } else {
        ((total_spatial as f64) * max_dirty_ratio).floor() as usize
    };
    let mut spatial_hits = 0usize;
    let mut visited_desc: HashSet<RefU64> = HashSet::new();
    let mut queue: VecDeque<RefU64> = VecDeque::new();

    let mut insert_seed = |r: RefU64, spatial_hits: &mut usize| -> bool {
        if seeds.insert(r) && aabb_by_refno.contains_key(&r) {
            *spatial_hits += 1;
        }
        total_spatial > 0 && *spatial_hits > spatial_budget
    };

    for &r in changed_refnos {
        if insert_seed(r, &mut spatial_hits) {
            return true;
        }
        if visited_desc.insert(r) {
            queue.push_back(r);
        }
        if let Some(bran) = attrs.branch_root_of(r) {
            if insert_seed(bran, &mut spatial_hits) {
                return true;
            }
            if visited_desc.insert(bran) {
                queue.push_back(bran);
            }
        }
        if let Some((equi, _)) = attrs.ancestor_of_noun(r, "EQUI") {
            if insert_seed(equi, &mut spatial_hits) {
                return true;
            }
            if visited_desc.insert(equi) {
                queue.push_back(equi);
            }
        }
    }

    while let Some(node) = queue.pop_front() {
        let noun_upper = attrs
            .noun_of(node)
            .map(|n| n.trim().to_ascii_uppercase());
        let should_descend = noun_upper
            .as_deref()
            .is_some_and(is_container_noun);
        if !should_descend {
            continue;
        }
        for (child, child_noun) in attrs.children_of(node) {
            if insert_seed(child, &mut spatial_hits) {
                return true;
            }
            let cn = child_noun.trim().to_ascii_uppercase();
            if is_container_noun(&cn) && visited_desc.insert(child) {
                queue.push_back(child);
            }
        }
    }

    false
}

/// 纯函数：根据变更 refno、当前空间快照（条目/隐式管身/设备合并盒）、属性接口与基线违规，
/// 构造保证全量指纹等价的脏锥集合并判定是否需要回退全量。
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_dirty_cone(
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    baseline_findings: &[CheckRunFinding],
    monotone_spatial_rule_ids: &HashSet<String>,
    changed_refnos: &[RefU64],
    base_radii: ConeExpansionRadii,
    uses_insulation_expansion: bool,
    max_dirty_ratio: f64,
) -> DirtyConePlan {
    // 1. 先建当前空间包围盒索引（供容器展开短路与不可解析删除判定共用）
    let mut aabb_by_refno: HashMap<RefU64, Aabb> =
        HashMap::with_capacity(entries.len() + tubes.len() + equipment.len());
    let mut boxes: Vec<RStarBoundingBox> =
        Vec::with_capacity(entries.len() + tubes.len() + equipment.len());

    let mut add_box = |refno: RefU64, noun: String, aabb: Aabb| {
        aabb_by_refno
            .entry(refno)
            .and_modify(|prev| *prev = union_aabb(prev, &aabb))
            .or_insert(aabb);
        boxes.push(RStarBoundingBox { aabb, refno, noun });
    };
    for item in entries {
        add_box(item.refno, item.noun.clone(), item.aabb);
    }
    for (&refno, &aabb) in tubes {
        add_box(refno, "TUBI".to_string(), aabb);
    }
    for (&refno, &aabb) in equipment {
        add_box(refno, "EQUI".to_string(), aabb);
    }
    let total_spatial_items = aabb_by_refno.len();

    let monotone_baseline_refs: Vec<Vec<RefU64>> = baseline_findings
        .iter()
        .filter(|f| f.engine == ENGINE_SPATIAL && monotone_spatial_rule_ids.contains(&f.rule_id))
        .map(finding_refnos)
        .collect();
    let baseline_ref_set: HashSet<RefU64> = monotone_baseline_refs
        .iter()
        .flat_map(|v| v.iter().copied())
        .collect();

    // 2. 检测不可解析的已删除子件：若某 changed_refno 既不在当前空间快照、也不在基线违规、
    //    也读不出 noun_of（已从属性库消失），它可能是被删的 EQUI 子基本体 / BRAN 子件 / NBOX 孔洞，
    //    局部脏锥无法反查其原属容器，必须安全回退全量。
    let has_unresolvable_deletion = changed_refnos.iter().any(|r| {
        !aabb_by_refno.contains_key(r)
            && !baseline_ref_set.contains(r)
            && attrs.noun_of(*r).is_none()
            && attrs.branch_root_of(*r).is_none()
            && attrs.ancestor_of_noun(*r, "EQUI").is_none()
    });
    if has_unresolvable_deletion {
        return DirtyConePlan {
            seeds: changed_refnos.iter().copied().collect(),
            dirty_cone: HashSet::new(),
            total_spatial_items,
            dirty_ratio: 1.0,
            expansion_radii: base_radii,
            max_search_radius_mm: base_radii.max_axis_mm(),
            exceeds_threshold: true,
            has_unresolvable_deletion: true,
        };
    }

    // 3. 构造种子集：递归展开容器/属主子孙树（占比超阈值即短路）+ 基线违规中触及种子的历史邻居
    let mut seeds = HashSet::new();
    let hierarchy_overflow = expand_seed_hierarchy_bounded(
        changed_refnos,
        &aabb_by_refno,
        attrs,
        max_dirty_ratio,
        &mut seeds,
    );
    if hierarchy_overflow {
        let dirty_in_tree = seeds
            .iter()
            .filter(|r| aabb_by_refno.contains_key(r))
            .count();
        let dirty_ratio = if total_spatial_items == 0 {
            0.0
        } else {
            (dirty_in_tree as f64) / (total_spatial_items as f64)
        };
        return DirtyConePlan {
            seeds,
            dirty_cone: HashSet::new(),
            total_spatial_items,
            dirty_ratio,
            expansion_radii: base_radii,
            max_search_radius_mm: base_radii.max_axis_mm(),
            exceeds_threshold: true,
            has_unresolvable_deletion: false,
        };
    }

    let mut seed_expanded = true;
    while seed_expanded {
        seed_expanded = false;
        for refs in &monotone_baseline_refs {
            if refs.iter().any(|r| seeds.contains(r)) {
                for &r in refs {
                    if seeds.insert(r) {
                        seed_expanded = true;
                    }
                }
            }
        }
    }

    // 4. 各向异性 R-tree 扩张（按需叠加双侧实测最大隔热层厚度，既不漏厚保温也不给裸管平白膨胀）
    let effective_radii = if uses_insulation_expansion {
        let max_insu = max_observed_insulation_mm(entries, tubes, attrs);
        base_radii.add_isotropic(2.0 * max_insu)
    } else {
        base_radii
    };
    let tree = AccelerationTree::load(boxes);

    let mut dirty_cone = seeds.clone();
    for &seed in &seeds {
        if let Some(aabb) = aabb_by_refno.get(&seed) {
            let probe = expand_anisotropic(aabb, effective_radii);
            for hit in tree.locate_intersecting_bounds(&probe) {
                dirty_cone.insert(hit.refno);
                if let Some(bran) = attrs.branch_root_of(hit.refno) {
                    dirty_cone.insert(bran);
                }
                if let Some((equi, _)) = attrs.ancestor_of_noun(hit.refno, "EQUI") {
                    dirty_cone.insert(equi);
                }
            }
        }
    }

    // 5. 基线违规图不动点闭包：若任一基线单调空间违规触及脏锥，把其全部关联构件拉入脏锥，
    //    避免互检规则（如 layout-005 两跳链 X-A-B）因单边丢弃导致漏报。
    let mut closure_changed = true;
    while closure_changed {
        closure_changed = false;
        for refs in &monotone_baseline_refs {
            if refs.iter().any(|r| dirty_cone.contains(r)) {
                for &r in refs {
                    if dirty_cone.insert(r) {
                        closure_changed = true;
                    }
                }
            }
        }
    }

    let dirty_in_tree = dirty_cone
        .iter()
        .filter(|r| aabb_by_refno.contains_key(r))
        .count();
    let dirty_ratio = if total_spatial_items == 0 {
        0.0
    } else {
        (dirty_in_tree as f64) / (total_spatial_items as f64)
    };
    let exceeds_threshold = total_spatial_items > 0 && dirty_ratio > max_dirty_ratio;

    DirtyConePlan {
        seeds,
        dirty_cone,
        total_spatial_items,
        dirty_ratio,
        expansion_radii: effective_radii,
        max_search_radius_mm: effective_radii.max_axis_mm(),
        exceeds_threshold,
        has_unresolvable_deletion: false,
    }
}

/// 按指纹多重集合比对两次校验结果的增删变统计：`(added, resolved, unchanged)`。
pub fn diff_finding_fingerprints(
    baseline: &[CheckRunFinding],
    current: &[CheckRunFinding],
) -> (usize, usize, usize) {
    let mut base_counts: HashMap<&str, usize> = HashMap::with_capacity(baseline.len());
    for f in baseline {
        *base_counts.entry(f.fingerprint.as_str()).or_default() += 1;
    }
    let mut cur_counts: HashMap<&str, usize> = HashMap::with_capacity(current.len());
    for f in current {
        *cur_counts.entry(f.fingerprint.as_str()).or_default() += 1;
    }

    let mut unchanged = 0usize;
    let mut added = 0usize;
    for (&fp, &cur_n) in &cur_counts {
        let base_n = base_counts.get(fp).copied().unwrap_or(0);
        unchanged += cur_n.min(base_n);
        if cur_n > base_n {
            added += cur_n - base_n;
        }
    }
    let mut resolved = 0usize;
    for (&fp, &base_n) in &base_counts {
        let cur_n = cur_counts.get(fp).copied().unwrap_or(0);
        if base_n > cur_n {
            resolved += base_n - cur_n;
        }
    }
    (added, resolved, unchanged)
}

fn engine_sort_rank(engine: &str) -> u8 {
    match engine {
        ENGINE_SPATIAL => 0,
        ENGINE_BRAN => 1,
        ENGINE_ROOMS => 2,
        ENGINE_ATTRS => 3,
        _ => 4,
    }
}

/// 增量补丁合并结果。
#[derive(Debug, Clone)]
pub struct DeltaMergeOutcome {
    pub findings: Vec<CheckRunFinding>,
    pub added: usize,
    pub resolved: usize,
    pub unchanged: usize,
    /// 若合并后任一空间规则违规数超过 `MAX_VIOLATIONS_PER_RULE`，上层应回退全量重算。
    pub merged_rule_cap_exceeded: bool,
}

/// 纯函数：把基线未受脏锥影响的违规与增量新算违规合并，重排 `seq` 并计算 `(added, resolved, unchanged)`。
pub fn merge_delta_findings(
    new_run_id: &str,
    baseline_findings: &[CheckRunFinding],
    fresh_findings: &[CheckRunFinding],
    dirty_cone: &HashSet<RefU64>,
    monotone_spatial_rule_ids: &HashSet<String>,
    full_replaced_spatial_rule_ids: &HashSet<String>,
    full_replaced_engines: &HashSet<String>,
) -> DeltaMergeOutcome {
    let mut merged: Vec<CheckRunFinding> =
        Vec::with_capacity(baseline_findings.len().max(fresh_findings.len()));

    for f in baseline_findings {
        if full_replaced_engines.contains(&f.engine) {
            continue;
        }
        if f.engine == ENGINE_SPATIAL {
            if full_replaced_spatial_rule_ids.contains(&f.rule_id) {
                continue;
            }
            if monotone_spatial_rule_ids.contains(&f.rule_id) {
                let touches_dirty = finding_refnos(f).iter().any(|r| dirty_cone.contains(r));
                if touches_dirty {
                    continue;
                }
            }
        }
        let mut kept = f.clone();
        kept.run_id = new_run_id.to_string();
        merged.push(kept);
    }

    for f in fresh_findings {
        let mut fresh = f.clone();
        fresh.run_id = new_run_id.to_string();
        merged.push(fresh);
    }

    merged.sort_by(|a, b| {
        engine_sort_rank(&a.engine)
            .cmp(&engine_sort_rank(&b.engine))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
            .then_with(|| a.source_refno.cmp(&b.source_refno))
            .then_with(|| a.target_refno.cmp(&b.target_refno))
    });
    for (idx, f) in merged.iter_mut().enumerate() {
        f.seq = idx as i64;
    }

    let mut spatial_rule_counts: HashMap<&str, usize> = HashMap::new();
    for f in &merged {
        if f.engine == ENGINE_SPATIAL {
            *spatial_rule_counts.entry(f.rule_id.as_str()).or_default() += 1;
        }
    }
    let merged_rule_cap_exceeded = spatial_rule_counts
        .values()
        .any(|&c| c > MAX_VIOLATIONS_PER_RULE);

    let (added, resolved, unchanged) = diff_finding_fingerprints(baseline_findings, &merged);
    DeltaMergeOutcome {
        findings: merged,
        added,
        resolved,
        unchanged,
        merged_rule_cap_exceeded,
    }
}

/// 增量重算与全量重算的指纹等价对拍报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaParityReport {
    pub is_exact_match: bool,
    pub delta_count: usize,
    pub full_count: usize,
    pub missing_from_delta: Vec<String>,
    pub extra_in_delta: Vec<String>,
}

/// 纯函数：逐指纹对拍增量重算结果与全量重算结果是否严格一致。
pub fn compare_delta_vs_full_findings(
    delta: &[CheckRunFinding],
    full: &[CheckRunFinding],
) -> DeltaParityReport {
    let mut delta_counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in delta {
        *delta_counts.entry(f.fingerprint.clone()).or_default() += 1;
    }
    let mut full_counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in full {
        *full_counts.entry(f.fingerprint.clone()).or_default() += 1;
    }

    let mut missing_from_delta = Vec::new();
    for (fp, &full_n) in &full_counts {
        let delta_n = delta_counts.get(fp).copied().unwrap_or(0);
        for _ in delta_n..full_n {
            missing_from_delta.push(fp.clone());
        }
    }
    let mut extra_in_delta = Vec::new();
    for (fp, &delta_n) in &delta_counts {
        let full_n = full_counts.get(fp).copied().unwrap_or(0);
        for _ in full_n..delta_n {
            extra_in_delta.push(fp.clone());
        }
    }

    DeltaParityReport {
        is_exact_match: missing_from_delta.is_empty() && extra_in_delta.is_empty(),
        delta_count: delta.len(),
        full_count: full.len(),
        missing_from_delta,
        extra_in_delta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::rule_check::governance::RulePackRecord;
    use crate::fast_model::rule_check::readiness::ReadinessStatus;
    use crate::fast_model::rule_check::store::{
        CheckRunSummary, DeltaRunStats, apply_rule_check_schema_on, create_run_on, get_run_on,
        latest_completed_run_for_identity_on, normalize_spatial_results, update_run_if_active_on,
    };
    use crate::fast_model::rule_check::{
        equipment_unions, evaluate_spatial_snapshot_for_test, select_rules,
    };
    use crate::fast_model::spatial_tree_view::UnitRoot;
    use parry3d::math::Point;
    use surrealdb::engine::any::connect;

    #[derive(Default)]
    struct MockAttrs {
        nouns: HashMap<RefU64, String>,
        brans: HashMap<RefU64, RefU64>,
        children: HashMap<RefU64, Vec<(RefU64, String)>>,
        attrs_str: HashMap<(RefU64, String), String>,
    }

    impl MockAttrs {
        fn add_pipe(&mut self, bran: RefU64, member: RefU64, noun: &str) {
            self.nouns.insert(bran, "BRAN".to_string());
            self.nouns.insert(member, noun.to_string());
            self.brans.insert(member, bran);
            self.children
                .entry(bran)
                .or_default()
                .push((member, noun.to_string()));
        }

        fn add_container(&mut self, parent: RefU64, parent_noun: &str, child: RefU64, child_noun: &str) {
            self.nouns.insert(parent, parent_noun.to_string());
            self.nouns.insert(child, child_noun.to_string());
            self.children
                .entry(parent)
                .or_default()
                .push((child, child_noun.to_string()));
        }

        fn add_wall(&mut self, refno: RefU64) {
            self.nouns.insert(refno, "WALL".to_string());
        }
    }

    impl ElementAttributes for MockAttrs {
        fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
            self.brans.get(&refno).copied()
        }
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> {
            Some(7997)
        }
        fn name_of(&self, _refno: RefU64) -> Option<String> {
            None
        }
        fn spec_value_of(&self, _refno: RefU64) -> i64 {
            0
        }
        fn unit_root_of(&self, _refno: RefU64) -> Option<UnitRoot> {
            None
        }
        fn noun_of(&self, refno: RefU64) -> Option<String> {
            self.nouns.get(&refno).cloned()
        }
        fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
            self.attrs_str.get(&(refno, key.to_string())).cloned()
        }
        fn ancestor_of_noun(&self, _refno: RefU64, _noun: &str) -> Option<(RefU64, String)> {
            None
        }
        fn owner_of(&self, refno: RefU64) -> Option<RefU64> {
            self.brans.get(&refno).copied()
        }
        fn children_of(&self, parent: RefU64) -> Vec<(RefU64, String)> {
            self.children.get(&parent).cloned().unwrap_or_default()
        }
    }

    fn box_item(refno: RefU64, noun: &str, mins: [f32; 3], maxs: [f32; 3]) -> Item {
        Item {
            refno,
            noun: noun.to_string(),
            aabb: Aabb::new(
                Point::new(mins[0], mins[1], mins[2]),
                Point::new(maxs[0], maxs[1], maxs[2]),
            ),
            bran_hint: None,
        }
    }

    fn run_full_spatial_findings(
        run_id: &str,
        rule_ids: &[String],
        entries: &[Item],
        attrs: &dyn ElementAttributes,
        source_filter: Option<&HashSet<RefU64>>,
    ) -> Vec<CheckRunFinding> {
        let (rules, unknown) = select_rules(Some(rule_ids));
        assert!(unknown.is_empty());
        let tubes = HashMap::new();
        let overrides = BTreeMap::new();
        let results = evaluate_spatial_snapshot_for_test(
            &rules,
            entries,
            &tubes,
            attrs,
            None,
            &overrides,
            source_filter,
        );
        let mut seq = 0i64;
        normalize_spatial_results(run_id, &results, &mut seq)
    }

    fn run_delta_and_assert_parity(
        rule_ids: &[String],
        before_entries: &[Item],
        after_entries: &[Item],
        attrs: &dyn ElementAttributes,
        changed_refnos: &[RefU64],
    ) -> (DeltaMergeOutcome, DirtyConePlan) {
        let (rules, _) = select_rules(Some(rule_ids));
        let monotone_ids: HashSet<String> = rules
            .iter()
            .filter(|r| rule_supports_dirty_cone_filter(r))
            .map(|r| r.id.to_string())
            .collect();
        let non_monotone_ids: HashSet<String> = rules
            .iter()
            .filter(|r| !rule_supports_dirty_cone_filter(r))
            .map(|r| r.id.to_string())
            .collect();

        let baseline = run_full_spatial_findings("rc-base", rule_ids, before_entries, attrs, None);
        let full_after = run_full_spatial_findings("rc-full", rule_ids, after_entries, attrs, None);

        let tubes = HashMap::new();
        let equip = equipment_unions(after_entries, attrs);
        let (base_radii, uses_insu) = max_monotone_spatial_radii_mm(&rules, &BTreeMap::new());
        let cone = compute_dirty_cone(
            after_entries,
            &tubes,
            &equip,
            attrs,
            &baseline,
            &monotone_ids,
            changed_refnos,
            base_radii,
            uses_insu,
            1.0,
        );
        assert!(!cone.has_unresolvable_deletion);

        let fresh = run_full_spatial_findings(
            "rc-delta",
            rule_ids,
            after_entries,
            attrs,
            Some(&cone.dirty_cone),
        );
        let merged = merge_delta_findings(
            "rc-delta",
            &baseline,
            &fresh,
            &cone.dirty_cone,
            &monotone_ids,
            &non_monotone_ids,
            &HashSet::new(),
        );

        let parity = compare_delta_vs_full_findings(&merged.findings, &full_after);
        assert!(
            parity.is_exact_match,
            "delta vs full parity mismatch: {parity:?}\ndirty_cone={:?}\nbaseline={:?}\nfull={:?}\nmerged={:?}",
            cone.dirty_cone, baseline, full_after, merged.findings
        );
        (merged, cone)
    }

    #[test]
    fn delta_move_element_matches_full_recomputation_including_unmasked_neighbor() {
        let mut attrs = MockAttrs::default();
        let p_a = RefU64::from_two_nums(100, 1);
        let p_b = RefU64::from_two_nums(100, 2);
        let p_c = RefU64::from_two_nums(100, 3);
        let w_new = RefU64::from_two_nums(200, 1);
        let p_far = RefU64::from_two_nums(300, 1);
        let w_far = RefU64::from_two_nums(300, 2);
        attrs.add_pipe(RefU64::from_two_nums(10, 1), p_a, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(10, 2), p_b, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(10, 3), p_c, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(10, 4), p_far, "ELBO");
        attrs.add_wall(w_new);
        attrs.add_wall(w_far);

        let before = vec![
            box_item(p_a, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(p_b, "ELBO", [120.0, 0.0, 0.0], [220.0, 100.0, 100.0]),
            box_item(p_c, "ELBO", [260.0, 0.0, 0.0], [360.0, 100.0, 100.0]),
            box_item(w_new, "WALL", [20120.0, 0.0, 0.0], [20220.0, 100.0, 100.0]),
            box_item(p_far, "ELBO", [50000.0, 0.0, 0.0], [50100.0, 100.0, 100.0]),
            box_item(w_far, "WALL", [50130.0, 0.0, 0.0], [50230.0, 100.0, 100.0]),
        ];
        let after = vec![
            box_item(p_a, "ELBO", [20000.0, 0.0, 0.0], [20100.0, 100.0, 100.0]),
            box_item(p_b, "ELBO", [120.0, 0.0, 0.0], [220.0, 100.0, 100.0]),
            box_item(p_c, "ELBO", [260.0, 0.0, 0.0], [360.0, 100.0, 100.0]),
            box_item(w_new, "WALL", [20120.0, 0.0, 0.0], [20220.0, 100.0, 100.0]),
            box_item(p_far, "ELBO", [50000.0, 0.0, 0.0], [50100.0, 100.0, 100.0]),
            box_item(w_far, "WALL", [50130.0, 0.0, 0.0], [50230.0, 100.0, 100.0]),
        ];

        let rule_ids = vec!["layout-001".to_string(), "layout-005".to_string()];
        let (merged, cone) =
            run_delta_and_assert_parity(&rule_ids, &before, &after, &attrs, &[p_a]);
        assert!(!cone.dirty_cone.contains(&p_far), "远端无关管道不应进入脏锥");
        assert!(merged.unchanged >= 1);
        assert!(merged.added >= 1);
        assert!(merged.resolved >= 1);
    }

    #[test]
    fn delta_add_element_matches_full_for_mutual_and_directed_rules() {
        let mut attrs = MockAttrs::default();
        let p_1 = RefU64::from_two_nums(101, 1);
        let p_new = RefU64::from_two_nums(101, 2);
        let w_1 = RefU64::from_two_nums(201, 1);
        attrs.add_pipe(RefU64::from_two_nums(11, 1), p_1, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(11, 2), p_new, "ELBO");
        attrs.add_wall(w_1);

        let before = vec![
            box_item(p_1, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(w_1, "WALL", [500.0, 0.0, 0.0], [600.0, 100.0, 100.0]),
        ];
        let after = vec![
            box_item(p_1, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(p_new, "ELBO", [120.0, 0.0, 0.0], [450.0, 100.0, 100.0]),
            box_item(w_1, "WALL", [500.0, 0.0, 0.0], [600.0, 100.0, 100.0]),
        ];

        let rule_ids = vec!["layout-001".to_string(), "layout-005".to_string()];
        let (merged, _) = run_delta_and_assert_parity(&rule_ids, &before, &after, &attrs, &[p_new]);
        assert_eq!(merged.findings.len(), 2);
        assert_eq!(merged.added, 2);
        assert_eq!(merged.resolved, 0);
    }

    #[test]
    fn delta_delete_element_unmasks_neighbor_and_matches_full() {
        let mut attrs = MockAttrs::default();
        let w_del = RefU64::from_two_nums(202, 1);
        let w_keep = RefU64::from_two_nums(202, 2);
        let p_1 = RefU64::from_two_nums(102, 1);
        attrs.add_pipe(RefU64::from_two_nums(12, 1), p_1, "ELBO");
        attrs.add_wall(w_del);
        attrs.add_wall(w_keep);

        let before = vec![
            box_item(p_1, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(w_del, "WALL", [120.0, 0.0, 0.0], [220.0, 100.0, 100.0]),
            box_item(w_keep, "WALL", [160.0, 0.0, 0.0], [260.0, 100.0, 100.0]),
        ];
        let after = vec![
            box_item(p_1, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(w_keep, "WALL", [160.0, 0.0, 0.0], [260.0, 100.0, 100.0]),
        ];

        let rule_ids = vec!["layout-001".to_string()];
        let (merged, _) = run_delta_and_assert_parity(&rule_ids, &before, &after, &attrs, &[w_del]);
        assert_eq!(merged.findings.len(), 1);
        assert_eq!(merged.findings[0].target_refno.as_deref(), Some("202/2"));
        assert_eq!(merged.added, 1);
        assert_eq!(merged.resolved, 1);
    }

    #[test]
    fn delta_two_hop_mutual_chain_closure_matches_full() {
        let mut attrs = MockAttrs::default();
        let p_x = RefU64::from_two_nums(103, 1);
        let p_a = RefU64::from_two_nums(103, 2);
        let p_b = RefU64::from_two_nums(103, 3);
        attrs.add_pipe(RefU64::from_two_nums(13, 1), p_x, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(13, 2), p_a, "ELBO");
        attrs.add_pipe(RefU64::from_two_nums(13, 3), p_b, "ELBO");

        let before = vec![
            box_item(p_x, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(p_a, "ELBO", [130.0, 0.0, 0.0], [230.0, 100.0, 100.0]),
            box_item(p_b, "ELBO", [260.0, 0.0, 0.0], [360.0, 100.0, 100.0]),
        ];
        let after = vec![
            box_item(p_x, "ELBO", [5.0, 0.0, 0.0], [105.0, 100.0, 100.0]),
            box_item(p_a, "ELBO", [130.0, 0.0, 0.0], [230.0, 100.0, 100.0]),
            box_item(p_b, "ELBO", [260.0, 0.0, 0.0], [360.0, 100.0, 100.0]),
        ];

        let rule_ids = vec!["layout-005".to_string()];
        let (_merged, cone) =
            run_delta_and_assert_parity(&rule_ids, &before, &after, &attrs, &[p_x]);
        assert!(cone.dirty_cone.contains(&p_b));
    }

    #[test]
    fn delta_container_pipe_edit_expands_descendants_and_deleted_child_triggers_fallback() {
        // P0-1 Repro A: 仅传 PIPE 容器 refno（无几何盒），递归展开 PIPE -> BRAN -> ELBO 后必须命中脏锥
        let mut attrs = MockAttrs::default();
        let pipe = RefU64::from_two_nums(50, 1);
        let bran = RefU64::from_two_nums(50, 2);
        let elbo = RefU64::from_two_nums(50, 3);
        let wall = RefU64::from_two_nums(50, 4);
        attrs.add_container(pipe, "PIPE", bran, "BRAN");
        attrs.add_pipe(bran, elbo, "ELBO");
        attrs.add_wall(wall);

        let before = vec![
            box_item(elbo, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(wall, "WALL", [140.0, 0.0, 0.0], [240.0, 100.0, 100.0]),
        ];
        let after = vec![
            box_item(elbo, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(wall, "WALL", [500.0, 0.0, 0.0], [600.0, 100.0, 100.0]),
        ];
        let rule_ids = vec!["layout-001".to_string()];
        let (merged, cone) =
            run_delta_and_assert_parity(&rule_ids, &before, &after, &attrs, &[pipe]);
        assert!(cone.dirty_cone.contains(&elbo));
        assert_eq!(merged.findings.len(), 0);
        assert_eq!(merged.resolved, 1);

        // P0-1 Repro B: 已从属性库与空间树彻底消失的子基本体（未在基线违规出现），必须判 has_unresolvable_deletion=true
        let ghost_nozz = RefU64::from_two_nums(999, 88);
        let cone_deleted = compute_dirty_cone(
            &after,
            &HashMap::new(),
            &HashMap::new(),
            &attrs,
            &[],
            &HashSet::from(["layout-001".to_string()]),
            &[ghost_nozz],
            ConeExpansionRadii {
                xy_mm: 101.0,
                z_pos_mm: 101.0,
                z_neg_mm: 101.0,
            },
            false,
            0.30,
        );
        assert!(cone_deleted.has_unresolvable_deletion);
        assert!(cone_deleted.exceeds_threshold);
    }

    #[test]
    fn delta_anisotropic_vertical_cone_does_not_bloat_xy() {
        // P2-6: layout-004（VerticalAbove search_mm=5000）的水平 xy 半径只应为 1mm，不把 2m 外水平邻居卷进脏锥
        let (rules, _) = select_rules(Some(&["layout-004".to_string()]));
        let (radii, _) = max_monotone_spatial_radii_mm(&rules, &BTreeMap::new());
        assert!(radii.xy_mm <= 2.0, "vertical rule should not bloat xy_mm: {radii:?}");
        assert!(radii.z_pos_mm >= 5000.0);

        let attrs = MockAttrs::default();
        let seed = RefU64::from_two_nums(70, 1);
        let xy_far = RefU64::from_two_nums(70, 2);
        let z_above = RefU64::from_two_nums(70, 3);
        let entries = vec![
            box_item(seed, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            box_item(xy_far, "ELBO", [2000.0, 0.0, 0.0], [2100.0, 100.0, 100.0]),
            box_item(z_above, "ELBO", [0.0, 0.0, 2000.0], [100.0, 100.0, 2100.0]),
        ];
        let cone = compute_dirty_cone(
            &entries,
            &HashMap::new(),
            &HashMap::new(),
            &attrs,
            &[],
            &HashSet::from(["layout-004".to_string()]),
            &[seed],
            radii,
            false,
            1.0,
        );
        assert!(cone.dirty_cone.contains(&z_above));
        assert!(!cone.dirty_cone.contains(&xy_far));
    }

    #[test]
    fn delta_fallback_triggers_on_identity_pack_status_dirty_ratio_and_validates_inputs() {
        let pack = RulePackRecord::builtin_default("AMS");
        let plan = validate_create_run_params(&CreateRunParams {
            engines: Some(vec![ENGINE_SPATIAL.to_string()]),
            ..Default::default()
        })
        .unwrap();

        let mut baseline = CheckRunRecord {
            run_id: "rc-base-1".to_string(),
            project: "AMS".to_string(),
            mdb: "/ALL".to_string(),
            namespace: "1516".to_string(),
            status: CheckRunStatus::Completed,
            durable: true,
            engines: vec![ENGINE_SPATIAL.to_string()],
            rules: None,
            scope: None,
            precise: false,
            respect_scope: false,
            readiness_status: ReadinessStatus::Passed,
            watermarks: Vec::new(),
            summary: CheckRunSummary::default(),
            warnings: Vec::new(),
            error: None,
            rule_pack_revision: 0,
            rule_pack_checksum: Some(pack.checksum.clone()),
            parent_run_id: None,
            delta_stats: None,
            created_at: "2026-12-04T09:00:00Z".to_string(),
            started_at: None,
            finished_at: None,
            elapsed_ms: 10,
        };
        assert!(
            check_baseline_compatibility(&baseline, "AMS", "/ALL", "1516", &plan, None, &pack)
                .is_ok()
        );
        assert_eq!(
            check_baseline_compatibility(&baseline, "AMS", "/PIPING", "1516", &plan, None, &pack)
                .unwrap_err(),
            "baseline_mdb_mismatch"
        );
        assert_eq!(
            check_baseline_compatibility(&baseline, "AMS", "/ALL", "9999", &plan, None, &pack)
                .unwrap_err(),
            "baseline_namespace_mismatch"
        );
        assert_eq!(
            check_baseline_compatibility(&baseline, "OTHER", "/ALL", "1516", &plan, None, &pack)
                .unwrap_err(),
            "baseline_project_mismatch"
        );

        let mut pack_changed = pack.clone();
        pack_changed.checksum = "sha256:different".to_string();
        assert_eq!(
            check_baseline_compatibility(
                &baseline,
                "AMS",
                "/ALL",
                "1516",
                &plan,
                None,
                &pack_changed
            )
            .unwrap_err(),
            "rule_pack_checksum_changed"
        );

        baseline.status = CheckRunStatus::Degraded;
        assert!(
            check_baseline_compatibility(&baseline, "AMS", "/ALL", "1516", &plan, None, &pack)
                .unwrap_err()
                .starts_with("baseline_status_not_completed")
        );

        // O(N) changed_refnos 解析错误必须指向 changed_refnos 而非 scope
        let bad_err = parse_changed_refnos(&["not-a-refno".to_string()]).unwrap_err();
        assert!(bad_err.contains("changed_refnos"), "{bad_err}");
        assert!(parse_changed_refnos(&["  ".to_string()]).is_err());
        let deduped = parse_changed_refnos(&[
            "100_1".to_string(),
            "100/1".to_string(),
            "100_2".to_string(),
        ])
        .unwrap();
        assert_eq!(
            deduped,
            vec![
                RefU64::from_two_nums(100, 1),
                RefU64::from_two_nums(100, 2)
            ]
        );
        assert!(
            validate_delta_run_params(&CreateDeltaRunParams {
                changed_refnos: vec!["100_1".to_string()],
                max_dirty_ratio: Some(1.5),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn delta_run_record_update_and_identity_latest_work_on_mem_surreal() {
        let db = connect("mem://").await.expect("mem surreal");
        db.use_ns("rule_check_delta_test")
            .use_db("identity_and_update")
            .await
            .unwrap();
        apply_rule_check_schema_on(&db).await.unwrap();

        let make_run = |id: &str, proj: &str, mdb: &str, ns: &str, status: CheckRunStatus, ts: &str| {
            CheckRunRecord {
                run_id: id.to_string(),
                project: proj.to_string(),
                mdb: mdb.to_string(),
                namespace: ns.to_string(),
                status,
                durable: true,
                engines: vec![ENGINE_SPATIAL.to_string()],
                rules: None,
                scope: None,
                precise: false,
                respect_scope: false,
                readiness_status: ReadinessStatus::Passed,
                watermarks: Vec::new(),
                summary: CheckRunSummary::default(),
                warnings: Vec::new(),
                error: None,
                rule_pack_revision: 1,
                rule_pack_checksum: Some("sha256:abc".to_string()),
                parent_run_id: None,
                delta_stats: None,
                created_at: ts.to_string(),
                started_at: None,
                finished_at: None,
                elapsed_ms: 0,
            }
        };

        // 同项目不同 MDB、不同 namespace、以及 Degraded 任务都不得串入 /ALL + 1516 基线
        create_run_on(
            &db,
            &make_run("rc-other-mdb", "AMS", "/PIPING", "1516", CheckRunStatus::Completed, "2026-12-04T09:10:00Z"),
        )
        .await
        .unwrap();
        create_run_on(
            &db,
            &make_run("rc-other-ns", "AMS", "/ALL", "9999", CheckRunStatus::Completed, "2026-12-04T09:11:00Z"),
        )
        .await
        .unwrap();
        create_run_on(
            &db,
            &make_run("rc-degraded", "AMS", "/ALL", "1516", CheckRunStatus::Degraded, "2026-12-04T09:12:00Z"),
        )
        .await
        .unwrap();
        // 相同 created_at 时间戳的两个 Completed 任务，检验 SurrealDB 2.1.4 内层子查询 + id 平手键可稳定返回
        create_run_on(
            &db,
            &make_run("rc-tie-1", "AMS", "/ALL", "1516", CheckRunStatus::Completed, "2026-12-04T09:05:00Z"),
        )
        .await
        .unwrap();
        create_run_on(
            &db,
            &make_run("rc-tie-2", "AMS", "/ALL", "1516", CheckRunStatus::Completed, "2026-12-04T09:05:00Z"),
        )
        .await
        .unwrap();

        let latest = latest_completed_run_for_identity_on(&db, "AMS", "/ALL", "1516")
            .await
            .unwrap()
            .expect("latest completed for AMS /ALL 1516");
        assert!(
            latest.run_id == "rc-tie-1" || latest.run_id == "rc-tie-2",
            "must stay within (AMS, /ALL, 1516) Completed runs, got {}",
            latest.run_id
        );

        // 验证生产写路径：Queued -> Running (delta_stats=None) -> Completed (delta_stats=Some)
        let mut delta = make_run(
            "rc-delta-prod",
            "AMS",
            "/ALL",
            "1516",
            CheckRunStatus::Queued,
            "2026-12-04T09:20:00Z",
        );
        create_run_on(&db, &delta).await.unwrap();

        delta.status = CheckRunStatus::Running;
        delta.started_at = Some("2026-12-04T09:20:01Z".to_string());
        assert!(update_run_if_active_on(&db, &delta).await.unwrap());
        let mid = get_run_on(&db, "rc-delta-prod").await.unwrap().unwrap();
        assert_eq!(mid.status, CheckRunStatus::Running);
        assert!(mid.delta_stats.is_none());

        delta.status = CheckRunStatus::Completed;
        delta.parent_run_id = Some(latest.run_id.clone());
        delta.delta_stats = Some(DeltaRunStats {
            baseline_run_id: Some(latest.run_id.clone()),
            changed_count: 2,
            seed_count: 4,
            dirty_cone_count: 11,
            total_spatial_items: 500,
            dirty_ratio: 0.022,
            max_search_radius_mm: 1500.0,
            fallback_full: false,
            fallback_reason: None,
            added: 1,
            resolved: 2,
            unchanged: 17,
        });
        delta.finished_at = Some("2026-12-04T09:20:02Z".to_string());
        delta.elapsed_ms = 1000;
        assert!(update_run_if_active_on(&db, &delta).await.unwrap());

        let done = get_run_on(&db, "rc-delta-prod").await.unwrap().unwrap();
        assert_eq!(done.status, CheckRunStatus::Completed);
        assert_eq!(done.parent_run_id.as_deref(), Some(latest.run_id.as_str()));
        let stats = done.delta_stats.expect("delta_stats persisted via update_run_if_active_on");
        assert_eq!(stats.dirty_cone_count, 11);
        assert_eq!(stats.added, 1);
        assert_eq!(stats.resolved, 2);
        assert_eq!(stats.unchanged, 17);
    }
}
