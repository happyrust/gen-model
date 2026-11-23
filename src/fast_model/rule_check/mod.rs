//! 三维模型规则校验引擎骨架（GitHub #175）。
//!
//! 一条规则 = 物项识别集（noun 白名单 ± 隐式管身并集盒）+ 度量（最近净距）+ 阈值 + 排除项，
//! 全部落在 [`RuleSpec`] 数据表里，加规则不改执行器。识别谓词后续按工单扩展
//! （NAME 模式 / attmap 属性谓词），度量后续接 `surface_clearance` 精确表面距。
//! 本骨架带两条样板规则端到端走通：
//!
//! - `layout-001` 布置#1：管道与墙、柱、梁、下方楼板顶（装修层）净距 ≥100mm
//! - `layout-005` 布置#5：两管道净空距离 ≥50mm（不含法兰与阀门）
//!
//! 入口 `GET /api/v1/rule-check/run`（handler 仿 `spatial_nearest_clearance`）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, SUL_DB};
use parry3d::bounding_volume::Aabb;
use parry3d::math::{Point, Vector};
use serde::Serialize;

use crate::fast_model::spatial_query::{self, ElementAttributes};
use crate::fast_model::{spatial_state, spatial_tube_index};

/// BRAN 拓扑原语（GitHub #176）：成员序列/流向/焊缝定位/前后直管段测量，
/// 直管段、坡度、流向、焊缝间距类规则（S3 族）共用。
pub mod bran;

/// 表驱动 BRAN 拓扑校验规则（S3 族，GitHub #320 / #314）。
pub mod bran_rules;

/// 房间/区域语义原语（GitHub #177）：room_no、房间块、`:Firezone`、区域 SITE 发现，
/// 电气房间矩阵、火灾分区、室内无关管道类规则（S6 族）共用。
pub mod room;

pub const UNIT: &str = "mm";
/// 每条规则最多回报多少条违规（再多的截断，由 `truncated` 标记说明）。
pub const MAX_VIOLATIONS_PER_RULE: usize = 500;
/// 全量枚举条目用的世界探针：够大就行，树条目都落在 E3D 模型毫米坐标里。
const WORLD_EXTENT: f32 = 1.0e9;

// ---------------------------------------------------------------------------
// 规则定义（表驱动）
// ---------------------------------------------------------------------------

/// 一侧物项集的识别式。骨架期只有「noun 白名单」一种；
/// `include_tube_union` 把 `tubi_relate` 的按 BRAN 合并盒并进集合（隐式管身不在空间树上，
/// 用它近似管身口径——后续按工单换成按直管段逐段盒）。
#[derive(Debug, Clone, Copy)]
pub struct SetSpec {
    pub nouns: &'static [&'static str],
    pub include_tube_union: bool,
}

/// 目标物项集：独立识别式，或与源集相同（物项互检类规则）。
#[derive(Debug, Clone, Copy)]
pub enum TargetSpec {
    Set(SetSpec),
    SameAsSource,
}

/// 阈值比较方向：净距规则全是 `Gte`（实测 < 阈值即违规）。
#[derive(Debug, Clone, Copy)]
pub enum CmpOp {
    Gte,
    Lte,
    Eq { tol_mm: f64 },
}

#[derive(Debug, Clone, Copy)]
pub struct RuleSpec {
    /// 规则 id：对外接口与追踪表用。
    pub id: &'static str,
    /// 专业（布置 / 仪控 / 电气 / 通风 / 水工）。
    pub discipline: &'static str,
    /// 源表规范条目原文（缩写）。
    pub title: &'static str,
    /// 源表规范要求原文。
    pub requirement: &'static str,
    pub source: SetSpec,
    pub target: TargetSpec,
    pub threshold_mm: f64,
    pub op: CmpOp,
    /// 排除与源同一 BRAN 的目标（管-管净空类：同一根管道不算）。
    pub exclude_same_bran: bool,
    /// 物项互检时把 (a,b) 与 (b,a) 折成一条。
    pub dedup_pairs: bool,
}

/// 结构目标集（布置#1 源表口径：墙 WALL/GWALL/Cwall/STWALL，楼板 FLOOR；梁柱按常用结构 noun 补充）。
const STRUCTURE_NOUNS: &[&str] = &[
    "WALL", "GWALL", "CWALL", "STWALL", "PANE", "FLOOR", "COLU", "SCTN", "GENSEC", "BEAM",
];

/// 管道全部件（布置#1 的「管道」口径：BRAN 下所有带几何的元件）。
const PIPE_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN", "FLANGE",
    "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM",
];

/// 管身口径（布置#5 源表：不考虑法兰和阀门，考虑保温和伴热——保温外扩留待属性谓词接入）。
const PIPE_BODY_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "SEAM", "SCOM",
];

/// 内置规则表：新规则在这里加一行，执行器不用动。
pub static RULES: &[RuleSpec] = &[
    RuleSpec {
        id: "layout-001",
        discipline: "布置",
        title: "管道与墙、柱、梁、下方楼板顶净距",
        requirement: "≥100mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: STRUCTURE_NOUNS,
            include_tube_union: false,
        }),
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-005",
        discipline: "布置",
        title: "两管道净空距离（不考虑法兰和阀门，需考虑保温和伴热）",
        requirement: "≥50mm",
        source: SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
        },
        target: TargetSpec::SameAsSource,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
];

/// `GET /api/v1/rule-check/rules` 的目录行。
#[derive(Debug, Serialize)]
pub struct RuleCatalogRow {
    pub id: &'static str,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub threshold_mm: f64,
    pub unit: &'static str,
}

/// 规则目录（对外可见的表驱动清单本身）。
pub fn rules_catalog() -> Vec<RuleCatalogRow> {
    RULES
        .iter()
        .map(|r| RuleCatalogRow {
            id: r.id,
            discipline: r.discipline,
            title: r.title,
            requirement: r.requirement,
            threshold_mm: r.threshold_mm,
            unit: UNIT,
        })
        .collect()
}

/// 按 id 选规则；`None`/空列表 = 全部内置规则。未知 id 单独返回交给上层报 400。
pub fn select_rules(ids: Option<&[String]>) -> (Vec<&'static RuleSpec>, Vec<String>) {
    let Some(ids) = ids.filter(|ids| !ids.is_empty()) else {
        return (RULES.iter().collect(), Vec::new());
    };
    let mut rules = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match RULES.iter().find(|r| r.id == id) {
            Some(rule) => rules.push(rule),
            None => unknown.push(id.clone()),
        }
    }
    (rules, unknown)
}

// ---------------------------------------------------------------------------
// 响应 JSON
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ItemJson {
    pub refno: RefU64,
    pub noun: String,
}

#[derive(Debug, Serialize)]
pub struct ViolationJson {
    pub source: ItemJson,
    pub target: ItemJson,
    /// 实测最近净距（AABB 表面距，mm）。
    pub measured_mm: f32,
    pub threshold_mm: f64,
    /// `measured - threshold`：负值即缺口量。
    pub margin_mm: f32,
}

#[derive(Debug, Serialize)]
pub struct RuleResultJson {
    pub id: &'static str,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
    /// 参与校验的源/目标物项数。
    pub source_items: usize,
    pub target_items: usize,
    /// 全量违规数（不受返回截断影响）。
    pub violation_total: usize,
    pub violations: Vec<ViolationJson>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct RuleCheckResponse {
    /// 全局空间树状态（非 Ready 时结果为空并在 warnings 说明）。
    pub tree_state: String,
    pub rules_run: usize,
    pub results: Vec<RuleResultJson>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// 执行器
// ---------------------------------------------------------------------------

/// 一条待测物项：树上的条目或隐式管身并集盒。
#[derive(Debug, Clone)]
struct Item {
    refno: RefU64,
    noun: String,
    aabb: Aabb,
    /// 隐式管身并集盒自带 BRAN refno；树条目为 None（走 attrs 解）。
    bran_hint: Option<RefU64>,
}

fn expand(aabb: &Aabb, d: f32) -> Aabb {
    Aabb::new(aabb.mins - Vector::repeat(d), aabb.maxs + Vector::repeat(d))
}

fn collect_tree_entries(tree: &AccelerationTree, nouns: &HashSet<String>) -> Vec<Item> {
    let probe = Aabb::new(
        Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
        Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
    );
    tree.locate_intersecting_bounds(&probe)
        .filter(|e| nouns.contains(e.noun.as_str()))
        .map(|e| Item {
            refno: e.refno,
            noun: e.noun.clone(),
            aabb: e.aabb,
            bran_hint: None,
        })
        .collect()
}

fn all_nouns(rules: &[&'static RuleSpec]) -> HashSet<String> {
    let mut set = HashSet::new();
    for rule in rules {
        set.extend(rule.source.nouns.iter().map(|s| s.to_string()));
        if let TargetSpec::Set(target) = rule.target {
            set.extend(target.nouns.iter().map(|s| s.to_string()));
        }
    }
    set
}

fn bran_of(item: &Item, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    item.bran_hint.or_else(|| attrs.branch_root_of(item.refno))
}

/// 目标侧树条目的所属 BRAN：隐式管身并集盒的 `refno` 本身就是 BRAN refno，避免与同 BRAN 成员误判跨管违规。
fn target_bran_of(cand: &RStarBoundingBox, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    if cand.noun == "TUBI" {
        Some(cand.refno)
    } else {
        attrs.branch_root_of(cand.refno)
    }
}

fn passes(op: CmpOp, measured: f32, threshold: f64) -> bool {
    match op {
        CmpOp::Gte => (measured as f64) >= threshold,
        CmpOp::Lte => (measured as f64) <= threshold,
        CmpOp::Eq { tol_mm } => ((measured as f64) - threshold).abs() <= tol_mm,
    }
}

/// 单条规则：源集逐个探针找最近目标，实测不过阈值即违规。
fn evaluate(
    rule: &'static RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
) -> RuleResultJson {
    let mut source: Vec<Item> = entries
        .iter()
        .filter(|i| rule.source.nouns.contains(&i.noun.as_str()))
        .cloned()
        .collect();
    if rule.source.include_tube_union {
        source.extend(tubes.iter().map(|(&refno, &aabb)| Item {
            refno,
            noun: "TUBI".to_string(),
            aabb,
            bran_hint: Some(refno),
        }));
    }

    let target_items: Vec<Item> = match &rule.target {
        TargetSpec::Set(spec) => {
            let mut items: Vec<Item> = entries
                .iter()
                .filter(|i| spec.nouns.contains(&i.noun.as_str()))
                .cloned()
                .collect();
            if spec.include_tube_union {
                items.extend(tubes.iter().map(|(&refno, &aabb)| Item {
                    refno,
                    noun: "TUBI".to_string(),
                    aabb,
                    bran_hint: Some(refno),
                }));
            }
            items
        }
        TargetSpec::SameAsSource => source.clone(),
    };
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

    let probe_r = rule.threshold_mm as f32;
    let mut violations: Vec<ViolationJson> = Vec::new();
    let mut seen_pairs: HashSet<(RefU64, RefU64)> = HashSet::new();
    for item in &source {
        let source_bran = if rule.exclude_same_bran {
            bran_of(item, attrs)
        } else {
            None
        };
        let probe = expand(&item.aabb, probe_r);
        let mut nearest: Option<(f32, &RStarBoundingBox)> = None;
        for cand in target_tree.locate_intersecting_bounds(&probe) {
            if cand.refno == item.refno {
                continue;
            }
            // 同 BRAN 排除必须在挑最近目标之前做：相连的同管邻件间距为 0，
            // 若先挑最近再排除，会把远处但仍超阈值的跨 BRAN 真违规静默盖掉。
            if rule.exclude_same_bran && source_bran.is_some() {
                let target_bran = target_bran_of(cand, attrs);
                if source_bran == target_bran {
                    continue;
                }
            }
            let d = spatial_query::aabb_min_distance(&item.aabb, &cand.aabb);
            if nearest.map_or(true, |(best, _)| d < best) {
                nearest = Some((d, cand));
            }
        }
        let Some((measured, cand)) = nearest else {
            continue;
        };
        if passes(rule.op, measured, rule.threshold_mm) {
            continue;
        }
        if rule.dedup_pairs {
            let pair = if item.refno < cand.refno {
                (item.refno, cand.refno)
            } else {
                (cand.refno, item.refno)
            };
            if !seen_pairs.insert(pair) {
                continue;
            }
        }
        violations.push(ViolationJson {
            source: ItemJson {
                refno: item.refno,
                noun: item.noun.clone(),
            },
            target: ItemJson {
                refno: cand.refno,
                noun: cand.noun.clone(),
            },
            measured_mm: measured,
            threshold_mm: rule.threshold_mm,
            margin_mm: measured - probe_r,
        });
    }
    violations.sort_by(|a, b| {
        a.measured_mm
            .partial_cmp(&b.measured_mm)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let violation_total = violations.len();
    let truncated = violation_total > MAX_VIOLATIONS_PER_RULE;
    violations.truncate(MAX_VIOLATIONS_PER_RULE);
    RuleResultJson {
        id: rule.id,
        discipline: rule.discipline,
        title: rule.title,
        requirement: rule.requirement,
        unit: UNIT,
        source_items: source.len(),
        target_items: target_items.len(),
        violation_total,
        violations,
        truncated,
    }
}

/// 全量跑规则。`ids` 为 None/空时跑全部内置规则；未知 id 进 `warnings`。
/// 树未 Ready 时结果为空（`tree_state` 与 `warnings` 说明），由上层决定要不要重试。
pub async fn run(ids: Option<Vec<String>>, attrs: Arc<dyn ElementAttributes>) -> RuleCheckResponse {
    let t0 = Instant::now();
    let (rules, mut warnings) = {
        let (rules, unknown) = select_rules(ids.as_deref());
        let warnings: Vec<String> = unknown
            .iter()
            .map(|id| format!("未知规则 id: {id}"))
            .collect();
        (rules, warnings)
    };

    // 树上只读一次：把本批规则用到的 noun 条目全捞出来，树的读锁随即释放。
    let (entries, tree_state, ready) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let state = spatial_state::current_state();
        let entries = if state.is_ready() {
            collect_tree_entries(&tree, &all_nouns(&rules))
        } else {
            Vec::new()
        };
        (entries, format!("{state:?}"), state.is_ready())
    };
    if !ready {
        warnings.push(format!("空间树未就绪（{tree_state}），结果为空"));
    }

    // 隐式管身并集盒：仅当本批规则任一侧需要时读库。
    let need_tube = rules.iter().any(|r| {
        r.source.include_tube_union
            || matches!(r.target, TargetSpec::Set(spec) if spec.include_tube_union)
    });
    let tubes = if need_tube {
        match spatial_tube_index::read_from(&SUL_DB).await {
            Ok(map) => map,
            Err(error) => {
                warnings.push(format!("隐式管身索引读取失败，管身口径缺省: {error}"));
                HashMap::new()
            }
        }
    } else {
        HashMap::new()
    };

    // 评测里 same-BRAN 排除会走 attrs 同步读库，挪到阻塞线程，不占 worker。
    let results = tokio::task::spawn_blocking(move || {
        rules
            .iter()
            .map(|rule| evaluate(rule, &entries, &tubes, attrs.as_ref()))
            .collect()
    })
    .await
    .unwrap_or_else(|join| {
        warnings.push(format!("规则评测任务异常结束: {join}"));
        Vec::new()
    });

    RuleCheckResponse {
        tree_state,
        rules_run: results.len(),
        results,
        elapsed_ms: t0.elapsed().as_millis(),
        warnings,
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use std::collections::HashMap;

    fn bbox(refno: u64, noun: &str, min: [f32; 3], max: [f32; 3]) -> Item {
        Item {
            refno: RefU64(refno),
            noun: noun.to_string(),
            aabb: Aabb::new(min.into(), max.into()),
            bran_hint: None,
        }
    }

    struct StubAttrs {
        brans: HashMap<RefU64, RefU64>,
    }

    impl ElementAttributes for StubAttrs {
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> {
            Some(1)
        }
        fn name_of(&self, _refno: RefU64) -> Option<String> {
            None
        }
        fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
            self.brans.get(&refno).copied()
        }
    }

    fn attrs() -> StubAttrs {
        StubAttrs {
            brans: HashMap::new(),
        }
    }

    fn entries_of(items: &[Item]) -> Vec<Item> {
        items.to_vec()
    }

    #[test]
    fn pipe_too_close_to_wall_is_violation() {
        let rules = select_rules(Some(&["layout-001".to_string()])).0;
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
        assert_eq!(result.violation_total, 1);
        assert!((result.violations[0].measured_mm - 80.0).abs() < 1e-3);
    }

    #[test]
    fn pipe_far_from_wall_passes() {
        let rules = select_rules(Some(&["layout-001".to_string()])).0;
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [200.0, 0.0, 0.0], [210.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
        assert_eq!(result.violation_total, 0);
    }

    #[test]
    fn pipe_pipe_excludes_same_bran_and_dedups() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let bran_b = RefU64(9001);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        stub.brans.insert(RefU64(2), bran_a);
        stub.brans.insert(RefU64(3), bran_b);
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
            bbox(3, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
        // 1-2 同 BRAN 排除；1-3、2-3 跨 BRAN 净空 10mm < 50 → 两条违规
        assert_eq!(result.violation_total, 2);
    }

    #[test]
    fn unknown_rule_id_is_reported() {
        let (rules, unknown) = select_rules(Some(&["nope".to_string()]));
        assert!(rules.is_empty());
        assert_eq!(unknown, vec!["nope".to_string()]);
    }

    #[test]
    fn empty_selection_runs_all_builtin() {
        let (rules, unknown) = select_rules(None);
        assert_eq!(rules.len(), RULES.len());
        assert!(unknown.is_empty());
    }

    #[test]
    fn same_bran_touching_neighbor_does_not_mask_cross_bran_violation() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let bran_b = RefU64(9001);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        stub.brans.insert(RefU64(2), bran_a);
        stub.brans.insert(RefU64(3), bran_b);
        let entries = entries_of(&[
            bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            // 同 BRAN 紧挨着的邻居（0 mm），不应掩盖 20 mm 外的跨 BRAN 违规
            bbox(2, "TUBE", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
            bbox(3, "TUBE", [0.0, 30.0, 0.0], [10.0, 40.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
        assert!(
            result.violations.iter().any(|v| {
                (v.source.refno == RefU64(1) && v.target.refno == RefU64(3))
                    || (v.source.refno == RefU64(3) && v.target.refno == RefU64(1))
            }),
            "item 1 与跨 BRAN item 3（20mm < 50mm）必须检出，不能被 0mm 的同 BRAN 邻件 2 掩盖"
        );
    }

    #[test]
    fn tube_union_target_excludes_its_own_bran_members() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        let entries = entries_of(&[bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0])]);
        let mut tubes = HashMap::new();
        tubes.insert(
            bran_a,
            Aabb::new([0.0, 0.0, 0.0].into(), [50.0, 10.0, 10.0].into()),
        );
        let result = evaluate(rules[0], &entries, &tubes, &stub);
        assert_eq!(
            result.violation_total, 0,
            "成员与其所属 BRAN 的 TUBI 并集盒属于同一管道，不应误报违规"
        );
    }
}
