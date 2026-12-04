//! 净距类规则的精确外表面距复核（`GET /api/v1/rule-check/run?precise=1`）。
//!
//! 表驱动执行器的度量走 AABB：弧墙、异形板、按 BRAN 合并的隐式管身盒动辄几十米，盒内物项
//! 一律量成 0 mm。物项的真实网格落在自己的 AABB 里，AABB 盒距因此是真实外表面距的**下界**；
//! 对「实测越大越合规」且度量不小于外表面距的规则（[`super::precise_refinable`]），对 AABB 口径下
//! 不过阈值的候选逐个求精确外表面距：真实距离过了阈值的候选剔掉，只会去掉误报，不会多报。
//!
//! 叶子行与网格和 `/api/v1/spatial/surface-clearance` 同源同缓存：[`surface_clearance::fetch_leaf_rows`]
//! 读库，[`surface_clearance::build_leaf_meshes`] 读盘拼网格。任一侧缺网格（或有叶子读不到）记
//! [`ExactOutcome::Unavailable`]，调用方按 AABB 口径保留原违规。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use aios_core::RefU64;
use futures::stream::{self, StreamExt};
use rayon::prelude::*;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::fast_model::surface_clearance::{self, LeafMesh, LeafRow, SurfaceClearanceOptions};

/// 隐式管身并集盒的 noun：这类条目的 refno 是所属 BRAN，网格只取它的 `tubi_relate` 叶子。
pub const TUBE_UNION_NOUN: &str = "TUBI";

/// 读叶子行的并发度：每个 refno 一句三段 `SELECT`。
pub const FETCH_CONCURRENCY: usize = 8;

/// 同一目标下一次并行任务处理的候选对数：大墙名下几千根管时切开，免得单线程拖尾。
const PAIRS_PER_TASK: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExactWitness {
    pub source_point: [f32; 3],
    pub target_point: [f32; 3],
    pub intersects: bool,
    pub method: &'static str,
}

impl ExactWitness {
    pub fn flipped(self) -> Self {
        Self {
            source_point: self.target_point,
            target_point: self.source_point,
            intersects: self.intersects,
            method: self.method,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExactHit {
    pub distance_mm: f32,
    pub witness: Option<ExactWitness>,
}

impl ExactHit {
    pub const fn distance_only(distance_mm: f32) -> Self {
        Self {
            distance_mm,
            witness: None,
        }
    }

    pub fn flipped(self) -> Self {
        Self {
            distance_mm: self.distance_mm,
            witness: self.witness.map(ExactWitness::flipped),
        }
    }
}

/// 一对物项的精确外表面距结论。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExactOutcome {
    /// 精确外表面距（mm）与两侧几何见证点，不超过请求的上界。
    Distance(ExactHit),
    /// 上界（mm）内两侧网格没有靠近：真实外表面距大于它。
    Beyond(f32),
    /// 任一侧没有完整网格（无模型面行、有叶子网格读不到、剔除重合叶子后为空），或几何查询失败。
    Unavailable,
    /// 超过单次 `MAX_PRECISE_PAIRS` 配额未精算，调用方按 AABB 口径保留并在统计中记入 `capped`。
    Capped,
}

impl ExactOutcome {
    pub const fn distance(distance_mm: f32) -> Self {
        Self::Distance(ExactHit::distance_only(distance_mm))
    }

    pub fn flipped(self) -> Self {
        match self {
            Self::Distance(hit) => Self::Distance(hit.flipped()),
            other => other,
        }
    }
}

/// 复核的一侧：物项 refno，及是否只取隐式管身叶子（[`TUBE_UNION_NOUN`] 条目）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Side {
    pub refno: RefU64,
    pub tube_only: bool,
}

impl Side {
    pub fn of(refno: RefU64, noun: &str) -> Self {
        Self {
            refno,
            tube_only: noun == TUBE_UNION_NOUN,
        }
    }
}

/// 无序规范对：外表面距与祖先重合叶剔除对两侧对称，归并后同一对构件正反向只算一次。
pub fn canonical_pair(a: Side, b: Side) -> (Side, Side) {
    if a <= b { (a, b) } else { (b, a) }
}

/// 在 `ExactMap` 中按调用方 `(source, target)` 方向取结论；命中反向键时翻转见证点坐标，
/// 保证 `witness.source_point` 恒落在 `source` 一侧、`target_point` 恒落在 `target` 一侧。
pub fn lookup(map: &ExactMap, source: Side, target: Side) -> Option<ExactOutcome> {
    if let Some(outcome) = map.get(&(source, target)) {
        return Some(*outcome);
    }
    map.get(&(target, source)).map(|outcome| outcome.flipped())
}

/// 一对待复核的候选；`bound_mm` 是它需要分辨的上界（阈值 + 两侧隔热层外扩 + 余量）。
#[derive(Debug, Clone, Copy)]
pub struct PairRequest {
    pub source: Side,
    pub target: Side,
    pub bound_mm: f32,
}

pub type ExactMap = HashMap<(Side, Side), ExactOutcome>;

/// 并发读叶子行。读失败的 refno 记空（复核时按无网格处理），失败数进 warnings。
pub async fn fetch_rows(
    db: &Surreal<Any>,
    refnos: impl IntoIterator<Item = RefU64>,
    concurrency: usize,
) -> (HashMap<RefU64, Vec<LeafRow>>, Vec<String>) {
    let fetched: Vec<(RefU64, anyhow::Result<Vec<LeafRow>>)> = stream::iter(refnos)
        .map(|refno| async move { (refno, surface_clearance::fetch_leaf_rows(db, refno).await) })
        .buffer_unordered(concurrency.max(1))
        .collect()
        .await;
    let mut rows = HashMap::with_capacity(fetched.len());
    let mut failed = 0usize;
    let mut first_error: Option<String> = None;
    for (refno, result) in fetched {
        let leaf_rows = match result {
            Ok(leaf_rows) => leaf_rows,
            Err(error) => {
                failed += 1;
                first_error.get_or_insert_with(|| format!("{refno}: {error:#}"));
                Vec::new()
            }
        };
        rows.insert(refno, leaf_rows);
    }
    let mut warnings = Vec::new();
    if let Some(first) = first_error {
        warnings.push(format!(
            "精确复核读叶子行失败 {failed} 个（按无网格处理），首个 {first}"
        ));
    }
    (rows, warnings)
}

/// 逐对复核（同步、会读盘；调用方放进 `spawn_blocking`）。候选按目标分组，每个任务目标网格拼一次，
/// 大组按 [`PAIRS_PER_TASK`] 切块交给 rayon；网格走 `surface_clearance` 的全局缓存。
pub fn compute(
    requests: &[PairRequest],
    rows: &HashMap<RefU64, Vec<LeafRow>>,
    meshes_dir: &Path,
) -> ExactMap {
    let mut by_target: HashMap<Side, Vec<&PairRequest>> = HashMap::new();
    for request in requests {
        by_target.entry(request.target).or_default().push(request);
    }
    let tasks: Vec<(Side, &[&PairRequest])> = by_target
        .iter()
        .flat_map(|(target, group)| {
            group
                .chunks(PAIRS_PER_TASK)
                .map(move |chunk| (*target, chunk))
        })
        .collect();
    tasks
        .par_iter()
        .flat_map_iter(|&(target, chunk)| {
            let target_leaves = side_leaves(target, rows, meshes_dir);
            chunk
                .iter()
                .map(|request| {
                    let outcome = match &target_leaves {
                        Some(target_leaves) => match side_leaves(request.source, rows, meshes_dir) {
                            Some(source_leaves) => {
                                exact_between(&source_leaves, target_leaves, request.bound_mm)
                            }
                            None => ExactOutcome::Unavailable,
                        },
                        None => ExactOutcome::Unavailable,
                    };
                    ((request.source, request.target), outcome)
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// 一侧的完整叶子网格。没有模型面行、或有任一叶子网格读不到时给 None：只拼出一部分会高估距离，
/// 把真违规当误报清掉。
fn side_leaves(
    side: Side,
    rows: &HashMap<RefU64, Vec<LeafRow>>,
    meshes_dir: &Path,
) -> Option<Vec<LeafMesh>> {
    let rows = rows.get(&side.refno)?;
    let mut warnings = Vec::new();
    let leaves = if side.tube_only {
        let tubes: Vec<LeafRow> = rows
            .iter()
            .filter(|row| row.noun == TUBE_UNION_NOUN)
            .cloned()
            .collect();
        surface_clearance::build_leaf_meshes(&tubes, meshes_dir, &mut warnings)
    } else {
        surface_clearance::build_leaf_meshes(rows, meshes_dir, &mut warnings)
    };
    (warnings.is_empty() && !leaves.is_empty()).then_some(leaves)
}

/// 两组叶子网格在 `bound_mm` 内的精确外表面距（纯几何，可单测）。两侧有重合叶子（一侧是另一侧的
/// 祖先）时同 [`surface_clearance::split_shared_leaves`] 的口径从祖先那一侧剔掉，否则自对必回 0。
pub fn exact_between(source: &[LeafMesh], target: &[LeafMesh], bound_mm: f32) -> ExactOutcome {
    let source_ids: HashSet<&str> = source.iter().map(leaf_identity).collect();
    let shared: HashSet<&str> = target
        .iter()
        .map(leaf_identity)
        .filter(|id| source_ids.contains(id))
        .collect();
    if shared.is_empty() {
        return measure(source, target, bound_mm);
    }
    let target_ids: HashSet<&str> = target.iter().map(leaf_identity).collect();
    let target_within_source =
        target_ids.is_subset(&source_ids) && !source_ids.is_subset(&target_ids);
    let source_within_target =
        source_ids.is_subset(&target_ids) && !target_ids.is_subset(&source_ids);
    let keep = |leaf: &&LeafMesh| !shared.contains(leaf_identity(leaf));
    if target_within_source {
        let source: Vec<LeafMesh> = source.iter().filter(keep).map(clone_leaf).collect();
        measure(&source, target, bound_mm)
    } else if source_within_target {
        let target: Vec<LeafMesh> = target.iter().filter(keep).map(clone_leaf).collect();
        measure(source, &target, bound_mm)
    } else {
        let source: Vec<LeafMesh> = source.iter().filter(keep).map(clone_leaf).collect();
        let target: Vec<LeafMesh> = target.iter().filter(keep).map(clone_leaf).collect();
        measure(&source, &target, bound_mm)
    }
}

fn measure(source: &[LeafMesh], target: &[LeafMesh], bound_mm: f32) -> ExactOutcome {
    if source.is_empty() || target.is_empty() {
        return ExactOutcome::Unavailable;
    }
    let outcome = surface_clearance::surface_clearance(
        source,
        target,
        SurfaceClearanceOptions {
            perpendicular: false,
            max_distance: bound_mm,
        },
    );
    // 有叶子对算不出（parry panic / 不支持的形状）时最近点可能就在跳过的那对里，不确定就不剔。
    if !outcome.warnings.is_empty() {
        return ExactOutcome::Unavailable;
    }
    match outcome.hit {
        Some(hit) => ExactOutcome::Distance(ExactHit {
            distance_mm: hit.distance,
            witness: Some(ExactWitness {
                source_point: [hit.source_point.x, hit.source_point.y, hit.source_point.z],
                target_point: [hit.target_point.x, hit.target_point.y, hit.target_point.z],
                intersects: hit.intersects,
                method: hit.witness,
            }),
        }),
        None => ExactOutcome::Beyond(bound_mm),
    }
}

/// 与 `surface_clearance` 里叶子行的身份同一把尺：有 record id 用 record id，老数据退到 refno。
fn leaf_identity(leaf: &LeafMesh) -> &str {
    if leaf.key.is_empty() {
        &leaf.refno
    } else {
        &leaf.key
    }
}

fn clone_leaf(leaf: &LeafMesh) -> LeafMesh {
    LeafMesh {
        refno: leaf.refno.clone(),
        key: leaf.key.clone(),
        noun: leaf.noun.clone(),
        mesh: leaf.mesh.clone(),
        model_sesno: leaf.model_sesno,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parry3d::math::Point;
    use parry3d::shape::{TriMesh, TriMeshFlags};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn box_leaf(key: &str, refno: &str, min: [f32; 3], max: [f32; 3]) -> LeafMesh {
        let p = |x: usize, y: usize, z: usize| {
            Point::new(
                if x == 0 { min[0] } else { max[0] },
                if y == 0 { min[1] } else { max[1] },
                if z == 0 { min[2] } else { max[2] },
            )
        };
        let verts = vec![
            p(0, 0, 0),
            p(1, 0, 0),
            p(1, 1, 0),
            p(0, 1, 0),
            p(0, 0, 1),
            p(1, 0, 1),
            p(1, 1, 1),
            p(0, 1, 1),
        ];
        let idx = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
            [1, 2, 6],
            [1, 6, 5],
            [0, 4, 7],
            [0, 7, 3],
        ];
        LeafMesh {
            refno: refno.to_string(),
            key: key.to_string(),
            noun: "BOX".to_string(),
            mesh: Arc::new(TriMesh::with_flags(verts, idx, TriMeshFlags::empty())),
            model_sesno: Some(1),
        }
    }

    /// L 形墙两片叶子：并集 AABB 是 10 m × 10 m × 3 m，把墙角对面的管件整个包进去。
    fn l_shaped_wall() -> Vec<LeafMesh> {
        vec![
            box_leaf("wall:1", "1/10", [0.0, 0.0, 0.0], [10_000.0, 200.0, 3_000.0]),
            box_leaf("wall:2", "1/10", [0.0, 0.0, 0.0], [200.0, 10_000.0, 3_000.0]),
        ]
    }

    #[test]
    fn component_inside_l_wall_aabb_is_beyond_a_100mm_bound() {
        let pipe = vec![box_leaf("pipe:1", "1/1", [5_000.0, 5_000.0, 1_000.0], [5_100.0, 5_100.0, 1_100.0])];
        assert_eq!(exact_between(&pipe, &l_shaped_wall(), 101.0), ExactOutcome::Beyond(101.0));
        match exact_between(&pipe, &l_shaped_wall(), 10_000.0) {
            ExactOutcome::Distance(hit) => {
                assert!((hit.distance_mm - 4_800.0).abs() < 0.5, "{}", hit.distance_mm);
                let witness = hit.witness.expect("exact hit must include witness points");
                assert!(!witness.intersects);
                assert_eq!(witness.method, "closest-points");
                assert!((witness.source_point[0] - 5_000.0).abs() < 1.0);
                assert!((witness.target_point[0] - 200.0).abs() < 1.0 || (witness.target_point[1] - 200.0).abs() < 1.0);
            }
            other => panic!("expected distance, got {other:?}"),
        }
    }

    #[test]
    fn intersecting_leaves_measure_zero() {
        let pipe = vec![box_leaf("pipe:1", "1/1", [100.0, 100.0, 100.0], [300.0, 300.0, 300.0])];
        match exact_between(&pipe, &l_shaped_wall(), 101.0) {
            ExactOutcome::Distance(hit) => {
                assert_eq!(hit.distance_mm, 0.0);
                let witness = hit.witness.expect("intersecting hit includes witness");
                assert!(witness.intersects);
            }
            other => panic!("expected zero distance, got {other:?}"),
        }
    }

    #[test]
    fn shared_leaves_are_trimmed_from_the_ancestor_side() {
        let member = box_leaf("inst:1", "1/1", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]);
        let source = vec![clone_leaf(&member)];
        let owner = vec![
            member,
            box_leaf("inst:2", "1/2", [400.0, 0.0, 0.0], [500.0, 100.0, 100.0]),
        ];
        match exact_between(&source, &owner, 1_000.0) {
            ExactOutcome::Distance(hit) => {
                assert!((hit.distance_mm - 300.0).abs() < 0.5, "{}", hit.distance_mm);
            }
            other => panic!("expected distance, got {other:?}"),
        }
        assert_eq!(
            exact_between(&source, &source, 1_000.0),
            ExactOutcome::Unavailable,
            "两侧是同一批叶子时没有可比的第二个表面"
        );
    }

    #[test]
    fn lookup_flips_witness_points_when_queried_in_reverse_order() {
        let a = Side::of(RefU64(1), "TUBI");
        let b = Side::of(RefU64(2), "WALL");
        let hit = ExactHit {
            distance_mm: 40.0,
            witness: Some(ExactWitness {
                source_point: [10.0, 20.0, 30.0],
                target_point: [50.0, 20.0, 30.0],
                intersects: false,
                method: "closest-points",
            }),
        };
        let mut map = ExactMap::new();
        map.insert(canonical_pair(a, b), ExactOutcome::Distance(hit));

        let forward = lookup(&map, a, b).expect("forward lookup");
        let reverse = lookup(&map, b, a).expect("reverse lookup");
        match (forward, reverse) {
            (ExactOutcome::Distance(fh), ExactOutcome::Distance(rh)) => {
                let fw = fh.witness.expect("forward witness");
                let rw = rh.witness.expect("reverse witness");
                assert_eq!(fw.source_point, [10.0, 20.0, 30.0]);
                assert_eq!(fw.target_point, [50.0, 20.0, 30.0]);
                assert_eq!(rw.source_point, [50.0, 20.0, 30.0]);
                assert_eq!(rw.target_point, [10.0, 20.0, 30.0]);
            }
            other => panic!("unexpected outcomes: {other:?}"),
        }
    }

    #[test]
    fn empty_side_is_unavailable() {
        assert_eq!(exact_between(&[], &l_shaped_wall(), 101.0), ExactOutcome::Unavailable);
    }

    #[test]
    fn tube_union_side_only_takes_tube_leaves() {
        assert!(Side::of(RefU64(7), TUBE_UNION_NOUN).tube_only);
        assert!(!Side::of(RefU64(7), "BEND").tube_only);
    }

    /// live：对一份 `GET /api/v1/rule-check/run` 输出里的违规逐对做精确复核，打印每条规则清掉 / 保留 /
    /// 缺网格的数目与读库、计算耗时。只读库，不写。
    /// - `RULE_CHECK_LIVE_RUN_JSON`：run 输出 JSON 文件；
    /// - `RULE_CHECK_LIVE_DB_URL` / `_NS` / `_DB` / `_USER` / `_PASS`：SurrealDB 连接；
    /// - `PLANT_MESH_DIR`：网格目录（服务的 `assets/meshes`）。
    /// 只看表驱动规则里可复核的（[`super::super::precise_refinable`]），其余跳过。隔热层外扩不在 run 输出里，
    /// 这里按 0 计，外扩隔热层的规则标上 `pads-ignored`：它们的清掉数是上界。
    #[tokio::test]
    #[ignore = "live：需要真实库、网格目录与一份 rule-check/run 输出 JSON"]
    async fn live_refine_saved_run_violations() {
        use std::str::FromStr;
        use std::time::Instant;
        use surrealdb::engine::any::connect;
        use surrealdb::opt::auth::Root;

        let env = |key: &str| std::env::var(key).unwrap_or_else(|_| panic!("缺环境变量 {key}"));
        let run_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(env("RULE_CHECK_LIVE_RUN_JSON")).expect("read run json"),
        )
        .expect("parse run json");
        let db = connect(env("RULE_CHECK_LIVE_DB_URL")).await.expect("connect");
        db.signin(Root {
            username: &env("RULE_CHECK_LIVE_DB_USER"),
            password: &env("RULE_CHECK_LIVE_DB_PASS"),
        })
        .await
        .expect("signin");
        db.use_ns(env("RULE_CHECK_LIVE_DB_NS"))
            .use_db(env("RULE_CHECK_LIVE_DB_DB"))
            .await
            .expect("use ns/db");
        let meshes_dir = PathBuf::from(env("PLANT_MESH_DIR"));

        use crate::fast_model::rule_check::{RULES, TargetSpec, precise_refinable};

        let refno_of = |v: &serde_json::Value| RefU64::from_str(v.as_str().unwrap_or_default()).ok();
        let mut per_rule: Vec<(String, Vec<((Side, Side), f64)>)> = Vec::new();
        let mut bounds: HashMap<(Side, Side), f32> = HashMap::new();
        let mut skipped: Vec<String> = Vec::new();
        for result in run_json["results"].as_array().into_iter().flatten() {
            let id = result["id"].as_str().unwrap_or_default();
            let Some(rule) = RULES.iter().find(|r| r.id == id) else {
                continue;
            };
            if !precise_refinable(rule) {
                skipped.push(id.to_string());
                continue;
            }
            let pads = rule.source.expand_by_insulation
                || matches!(rule.target, TargetSpec::Set(spec) if spec.expand_by_insulation);
            let mut pairs = Vec::new();
            for v in result["violations"].as_array().into_iter().flatten() {
                let (Some(s), Some(t)) = (refno_of(&v["source"]["refno"]), refno_of(&v["target"]["refno"]))
                else {
                    continue;
                };
                let key = canonical_pair(
                    Side::of(s, v["source"]["noun"].as_str().unwrap_or_default()),
                    Side::of(t, v["target"]["noun"].as_str().unwrap_or_default()),
                );
                let threshold = v["threshold_mm"].as_f64().unwrap_or_default();
                let bound = threshold as f32 + 1.0;
                bounds.entry(key).and_modify(|b| *b = b.max(bound)).or_insert(bound);
                pairs.push((key, threshold));
            }
            let label = if pads { format!("{id} pads-ignored") } else { id.to_string() };
            per_rule.push((label, pairs));
        }
        eprintln!("not refinable, skipped: {skipped:?}");
        let requests: Vec<PairRequest> = bounds
            .into_iter()
            .map(|((source, target), bound_mm)| PairRequest {
                source,
                target,
                bound_mm,
            })
            .collect();
        assert!(!requests.is_empty(), "run 输出里没有违规");
        let refnos: HashSet<RefU64> = requests
            .iter()
            .flat_map(|r| [r.source.refno, r.target.refno])
            .collect();
        let started = Instant::now();
        let (rows, warnings) = fetch_rows(&db, refnos.iter().copied(), FETCH_CONCURRENCY).await;
        let fetch_ms = started.elapsed().as_millis();
        let started = Instant::now();
        let exact = compute(&requests, &rows, &meshes_dir);
        let compute_ms = started.elapsed().as_millis();
        eprintln!(
            "refnos={} pairs={} fetch={fetch_ms}ms compute={compute_ms}ms warnings={warnings:?}",
            refnos.len(),
            requests.len()
        );
        for (id, pairs) in per_rule.iter().filter(|(_, pairs)| !pairs.is_empty()) {
            let (mut cleared, mut kept, mut unavailable) = (0usize, 0usize, 0usize);
            for (key, threshold) in pairs {
                match exact.get(key) {
                    Some(ExactOutcome::Beyond(_)) => cleared += 1,
                    Some(ExactOutcome::Distance(hit)) if f64::from(hit.distance_mm) >= *threshold => {
                        cleared += 1
                    }
                    Some(ExactOutcome::Distance(_)) => kept += 1,
                    _ => unavailable += 1,
                }
            }
            eprintln!(
                "[{id}] violations={} cleared={cleared} kept={kept} unavailable={unavailable}",
                pairs.len()
            );
        }
    }
}
