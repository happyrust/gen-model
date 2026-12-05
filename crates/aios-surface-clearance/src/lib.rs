//! `GET /api/v1/spatial/surface-clearance`（plant3d-web
//! `docs/plans/2026-09-17-component-to-wall-surface-clearance-plan.md` §4–§5，决策 d-428）：
//! 给两个构件（典型是「选中的构件 × 选中的墙」），用**两侧真实三角网格**算外表面到外表面的
//! 最近距离与两侧最近点；命中墙主面时再沿命中三角的法向补一条**垂距**射线。
//!
//! **与 `spatial_clearance` 的分工**：那条是 AABB / 中心线粗算、一对多、走
//! `GLOBAL_AABB_TREE`；这条是一对一精算、走磁盘网格，不碰空间树、不取空间串行锁。
//!
//! **网格从哪来**：只读磁盘（用户 2026-09-17 拍板「mesh 都是提前生成的」）——
//! `inst_relate` 行的 `insts_flat[{geo_hash, transform}]` × `world_trans`，或布尔后整块
//! `{booled_id}.mesh` × `world_trans`；隐式管身在 `tubi_relate`（`out` 就是网格键）。叶子集合
//! 用 `anc CONTAINS <packed refno>` 一次取齐（自身 + 全部后代，`idx_*_anc` 索引）。
//! **不走** `tessellate_libgm_param`：缺网格文件的叶子记 warning 跳过，一个都没有 → `NoModelMesh`。
//! 源与目标有祖先关系时两侧叶子会重合（FIXING × 它所在的 WALL），重合叶子从祖先那一侧剔掉再算
//! （[`split_shared_leaves`]），否则自对必回 0；剔完一侧空了 → `SharedLeavesOnly`（422）。
//!
//! **算法**（§4.2–§4.4）：叶子对按 AABB 距离升序，有命中后 `aabb_distance >= best` 剪枝；每对调
//! parry `closest_points`（TriMesh × TriMesh 走 composite 嵌套 BVH，精确三角对）；
//! 命中三角法向给面分类（顶 / 底 / 端 / 侧；弧墙内 / 外），再从源侧最近点沿 −n 打 `cast_ray`
//! 得垂距。顶点是 f32：世界 mm 量级 1e5 下 ~1e-2 mm 误差，低于弦高容差 0.5 mm。

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use aios_core::RefU64;
use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::{Context, Result};
use dashmap::DashMap;
use glam::{Mat4, Quat, Vec3};
use once_cell::sync::Lazy;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Isometry, Point, Real, Vector};
use parry3d::query::{self, ClosestPoints, PointQuery, Ray, RayCast};
use parry3d::shape::{FeatureId, TriMesh, TriMeshFlags, Triangle};
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

pub fn aabb_min_distance(a: &Aabb, b: &Aabb) -> f32 {
    let mut sum = 0.0f32;
    for axis in 0..3 {
        let gap = (a.mins[axis] - b.maxs[axis])
            .max(b.mins[axis] - a.maxs[axis])
            .max(0.0);
        sum += gap * gap;
    }
    sum.sqrt()
}

pub fn parse_flag(name: &str, raw: Option<&str>, default: bool) -> Result<bool, String> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(default);
    };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!("{name} 只接受 true/false（收到 {other}）")),
    }
}

pub fn parse_f32(name: &str, raw: &str) -> Result<f32, String> {
    let value: f32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("{name} 必须是数字（收到 {raw}）"))?;
    if !value.is_finite() {
        return Err(format!("{name} 必须是有限数（收到 {raw}）"));
    }
    Ok(value)
}

/// 两个 Z 区间的垂直净距：不重叠回（正 gap、对脸 z），重叠回（0、两端点同标高的退化标注）。
/// 返回 `(gap, 区间重叠, 源侧面 z, 目标侧面 z)`。
pub fn vertical_z_gap(a_lo: f32, a_hi: f32, b_lo: f32, b_hi: f32) -> (f32, bool, f32, f32) {
    if a_lo > b_hi {
        (a_lo - b_hi, false, a_lo, b_hi)
    } else if a_hi < b_lo {
        (b_lo - a_hi, false, a_hi, b_lo)
    } else {
        let a_face = if (a_lo + a_hi) * 0.5 <= (b_lo + b_hi) * 0.5 {
            a_hi
        } else {
            a_lo
        };
        (0.0, true, a_face, a_face)
    }
}

/// 响应里 `unit` / `method` / `accuracy_class` 的字面值（09-11 计划 D2 的命名）。
pub const UNIT: &str = "mm";
pub const METHOD: &str = "surface_to_surface";
pub const ACCURACY_EXACT_SURFACE: &str = "exact-surface";
/// 曲面离散的弦高容差（`aios_core::prim_geo::libgm_discretise::FACET_TOL_MM`，全库唯一一份）：
/// 网格与真实曲面的最大偏差，直接作为结果的误差上界报出去。直墙也照报——一期不判目标是否含曲面。
pub const ERROR_BOUND_MM: f32 = 0.5;
/// `max_distance_mm` 缺省与上限。
pub const DEFAULT_MAX_DISTANCE_MM: f32 = 50_000.0;
pub const MAX_MAX_DISTANCE_MM: f32 = 1_000_000.0;
/// 墙族：CWALL 是 owner，其余四个与 `/nearest-clearance` 的预置组 `wall` 逐字相同。
pub const WALL_NOUNS: [&str; 5] = ["CWALL", "WALL", "PANE", "GWALL", "STWALL"];

/// 单位网格缓存上限（按 geo_hash 内容寻址，永不过期；达上限时按 LRU 淘汰最久未用的 25%）。
const UNIT_MESH_CACHE_CAP: usize = 8_192;
/// 世界网格缓存上限（键 = 叶子行 key + model_sesno + 摆放指纹：换版换 sesno，`model/ensure force=true`
/// 重算不换 sesno 只换摆放——两种都要自然失效）。
const LEAF_MESH_CACHE_CAP: usize = 1_024;

pub fn is_wall_noun(noun: &str) -> bool {
    let upper = noun.trim().to_ascii_uppercase();
    WALL_NOUNS.iter().any(|w| *w == upper)
}

// ───────────────────────────── 参数 ─────────────────────────────

/// query 串原文：全部按字串收，理由同 `spatial_query::RawSpatialQuery`。
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct RawSurfaceClearanceQuery {
    pub source_refno: Option<String>,
    pub target_refno: Option<String>,
    /// `wall`（缺省）：目标必须是墙族，否则 422；`any`：任何有网格的构件都收（抽屉复用）。
    pub target_kind: Option<String>,
    /// `1`（缺省）：命中墙主面时附垂距射线。
    pub perpendicular: Option<String>,
    /// mm；缺省 50000，上限 1e6。超出即 `result: null` + warning。
    pub max_distance_mm: Option<String>,
    /// `1` = 垂直距口径（楼板类）：不量三维最近点，量同一 XY 处两侧网格的 Z 向高差；
    /// 目标在该 XY 打不到（板边旁）按目标整体面标高照标高差。
    pub vertical: Option<String>,
    pub debug: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Wall,
    Any,
}

impl TargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wall => "wall",
            Self::Any => "any",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SurfaceClearanceParams {
    pub source: RefU64,
    pub target: RefU64,
    pub target_kind: TargetKind,
    pub perpendicular: bool,
    pub max_distance_mm: f32,
    /// 垂直距口径（楼板类）：同一 XY 处两侧网格的 Z 区间净距。
    pub vertical: bool,
    pub debug: bool,
}

fn parse_refno(name: &str, raw: Option<&str>) -> Result<RefU64, String> {
    let raw = raw
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{name} 必填：构件 refno（a_b / a/b）"))?;
    raw.parse::<RefU64>()
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| format!("{name} 格式非法（应为 a/b 或 a_b）: {raw}"))
}

impl SurfaceClearanceParams {
    /// 解析并校验 query 串。错误信息直接作为 400 `bad_request` 的 `message`。
    pub fn parse(raw: &RawSurfaceClearanceQuery) -> Result<Self, String> {
        let source = parse_refno("source_refno", raw.source_refno.as_deref())?;
        let target = parse_refno("target_refno", raw.target_refno.as_deref())?;
        if source == target {
            return Err("source_refno 与 target_refno 不能是同一个构件".to_string());
        }
        let target_kind = match raw
            .target_kind
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("wall") => TargetKind::Wall,
            Some("any") => TargetKind::Any,
            Some(other) => return Err(format!("target_kind 只接受 wall/any（收到 {other}）")),
        };
        let perpendicular = parse_flag("perpendicular", raw.perpendicular.as_deref(), true)?;
        let max_distance_mm = parse_max_distance(raw.max_distance_mm.as_deref())?;
        let debug = parse_flag("debug", raw.debug.as_deref(), false)?;
        Ok(Self {
            source,
            target,
            target_kind,
            perpendicular,
            max_distance_mm,
            vertical: parse_flag("vertical", raw.vertical.as_deref(), false)?,
            debug,
        })
    }
}

/// `GET /api/v1/spatial/point-to-surface` 的 query 串原文。
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct RawPointToSurfaceQuery {
    pub target_refno: Option<String>,
    /// 世界坐标（E3D 世界 mm，与 `surface-clearance` 的结果点同一坐标系）。
    pub x: Option<String>,
    pub y: Option<String>,
    pub z: Option<String>,
    pub max_distance_mm: Option<String>,
    pub debug: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PointToSurfaceParams {
    pub target: RefU64,
    pub point: [f32; 3],
    pub max_distance_mm: f32,
    pub debug: bool,
}

fn parse_max_distance(raw: Option<&str>) -> Result<f32, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(DEFAULT_MAX_DISTANCE_MM),
        Some(text) => {
            let value = parse_f32("max_distance_mm", text)?;
            if value <= 0.0 || value > MAX_MAX_DISTANCE_MM {
                return Err(format!(
                    "max_distance_mm 必须在 (0, {MAX_MAX_DISTANCE_MM}] 内（收到 {text}）"
                ));
            }
            Ok(value)
        }
    }
}

impl PointToSurfaceParams {
    pub fn parse(raw: &RawPointToSurfaceQuery) -> Result<Self, String> {
        let target = parse_refno("target_refno", raw.target_refno.as_deref())?;
        let coordinate = |name: &str, value: Option<&str>| -> Result<f32, String> {
            let text = value
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| format!("{name} 必填：查询点的世界坐标（mm）"))?;
            parse_f32(name, text)
        };
        Ok(Self {
            target,
            point: [
                coordinate("x", raw.x.as_deref())?,
                coordinate("y", raw.y.as_deref())?,
                coordinate("z", raw.z.as_deref())?,
            ],
            max_distance_mm: parse_max_distance(raw.max_distance_mm.as_deref())?,
            debug: parse_flag("debug", raw.debug.as_deref(), false)?,
        })
    }
}

// ───────────────────────────── 几何内核（不碰库） ─────────────────────────────

/// 一片参与计算的叶子网格（世界 mm）。
pub struct LeafMesh {
    /// `a/b`；隐式管身是它所属 BRAN 的 refno（`tubi_relate.in`）。
    pub refno: String,
    /// 行 key（`inst_relate` 的 record id，或 `tubi_relate:[pe:⟨…⟩, n]` 原文），只进 debug。
    pub key: String,
    pub noun: String,
    pub mesh: Arc<TriMesh>,
    pub model_sesno: Option<i64>,
}

impl LeafMesh {
    pub fn aabb(&self) -> &Aabb {
        self.mesh.local_aabb()
    }

    pub fn triangle_count(&self) -> usize {
        self.mesh.num_triangles()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SurfaceClearanceOptions {
    pub perpendicular: bool,
    pub max_distance: f32,
}

/// 命中墙面的分类。直墙两侧对称，只分得出 `side`；弧墙分内（凹）/ 外（凸）；`opening` 是洞壁
/// （门窗 / 套管孔等布尔掏出来的面，构件在洞里时命中的就是它，2026-09-18 定的口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FaceKind {
    Inner,
    Outer,
    Side,
    Opening,
    Top,
    Bottom,
    End,
    Unknown,
}

impl FaceKind {
    /// 主面：可以从源侧最近点沿法向打垂距的那几种面。洞壁也算——构件在洞里时要的就是到洞壁的垂距。
    fn is_main_face(self) -> bool {
        matches!(self, Self::Inner | Self::Outer | Self::Side | Self::Opening)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FaceInfo {
    pub kind: FaceKind,
    /// 命中三角的法向，已翻成指向源侧。
    pub normal: Vector<Real>,
    /// `pca`：按墙的水平主轴分端 / 侧；`geometric`：按拟合出的弧轴分内 / 外；`normal-only`：只有法向。
    pub confidence: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Perpendicular {
    pub distance: f32,
    pub from: Point<Real>,
    pub to: Point<Real>,
    /// 垂距怎么来的：`ray` 从源侧最近点沿命中主面法向打到墙面；`contact` 贴合（距离 ≤ 容差），取最近点
    /// 连线；`edge` 最近点在棱 / 角上、垂足落在面外，但连线与面法向几乎平行（差在容差内），取连线本身。
    pub method: &'static str,
}

#[derive(Debug, Clone)]
pub struct ClearanceHit {
    pub distance: f32,
    pub intersects: bool,
    pub source_point: Point<Real>,
    pub target_point: Point<Real>,
    pub source_leaf: usize,
    pub target_leaf: usize,
    pub target_face: Option<FaceInfo>,
    pub perpendicular: Option<Perpendicular>,
    /// `closest-points`：两点是 parry 给的精确最近点对；`aabb-overlap-center`：相交时 parry 不给点，
    /// 取两叶子 AABB 交集中心占位。
    pub witness: &'static str,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PairStats {
    pub total: usize,
    pub evaluated: usize,
    pub pruned: usize,
}

pub struct ClearanceOutcome {
    pub hit: Option<ClearanceHit>,
    pub stats: PairStats,
    pub warnings: Vec<String>,
}

/// 两组叶子网格之间的外表面最近距离（§4.2–§4.4）。纯几何、同步、可单测。
pub fn surface_clearance(
    source: &[LeafMesh],
    target: &[LeafMesh],
    opts: SurfaceClearanceOptions,
) -> ClearanceOutcome {
    let mut warnings = Vec::new();
    let mut stats = PairStats::default();
    if source.is_empty() || target.is_empty() {
        return ClearanceOutcome {
            hit: None,
            stats,
            warnings,
        };
    }

    // 叶子对按 AABB 下界升序；下界 ≥ 当前最优就整体停下。
    let mut pairs: Vec<(f32, usize, usize)> = Vec::with_capacity(source.len() * target.len());
    for (i, s) in source.iter().enumerate() {
        for (j, t) in target.iter().enumerate() {
            pairs.push((aabb_min_distance(s.aabb(), t.aabb()), i, j));
        }
    }
    pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    stats.total = pairs.len();

    let identity = Isometry::identity();
    let mut best: Option<ClearanceHit> = None;
    let mut best_distance = opts.max_distance;
    for (lower_bound, i, j) in pairs {
        // max_distance is inclusive. Only prune an equal bound after a hit exists.
        if lower_bound > best_distance || (best.is_some() && lower_bound >= best_distance) {
            stats.pruned += 1;
            continue;
        }
        stats.evaluated += 1;
        let s = &source[i];
        let t = &target[j];
        // margin 一律给无穷大：这版 parry 的 composite × composite 在「外层三角进了 margin、内层
        // 一个三角都不在 margin 内」时不回 Disjoint 而是 panic（`closest_points_composite_shape_shape.rs`
        // 27 的 expect）。剪枝由上面的 AABB 下界做，这里只要精确值。panic 再兜一层，当 Disjoint 记 warning。
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            query::closest_points(&identity, &*s.mesh, &identity, &*t.mesh, Real::MAX)
        }));
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(_) => {
                warnings.push(format!(
                    "closest_points 在源叶子 {} × 目标叶子 {} 上 panic，已按 Disjoint 跳过",
                    s.refno, t.refno
                ));
                continue;
            }
        };
        match outcome {
            Ok(ClosestPoints::Intersecting) => {
                let overlap_center = s
                    .aabb()
                    .intersection(t.aabb())
                    .map(|box_| box_.center())
                    .unwrap_or_else(|| s.aabb().center());
                return ClearanceOutcome {
                    hit: Some(ClearanceHit {
                        distance: 0.0,
                        intersects: true,
                        source_point: overlap_center,
                        target_point: overlap_center,
                        source_leaf: i,
                        target_leaf: j,
                        target_face: None,
                        perpendicular: None,
                        witness: "aabb-overlap-center",
                    }),
                    stats,
                    warnings,
                };
            }
            Ok(ClosestPoints::WithinMargin(p, q)) => {
                let distance = (p - q).norm();
                if distance < best_distance || (best.is_none() && distance <= best_distance) {
                    best_distance = distance;
                    best = Some(ClearanceHit {
                        distance,
                        intersects: false,
                        source_point: p,
                        target_point: q,
                        source_leaf: i,
                        target_leaf: j,
                        target_face: None,
                        perpendicular: None,
                        witness: "closest-points",
                    });
                }
            }
            Ok(ClosestPoints::Disjoint) => {}
            Err(_) => warnings.push(format!(
                "closest_points 不支持这对形状（源叶子 {} × 目标叶子 {}），已跳过",
                s.refno, t.refno
            )),
        }
    }

    let Some(mut hit) = best else {
        return ClearanceOutcome {
            hit: None,
            stats,
            warnings,
        };
    };

    let target_leaf = &target[hit.target_leaf];
    let (face, perpendicular) = resolve_target_face(
        target_leaf,
        hit.target_point,
        hit.source_point,
        hit.distance,
        opts.perpendicular,
    );
    hit.perpendicular = perpendicular;
    hit.target_face = Some(face);

    ClearanceOutcome {
        hit: Some(hit),
        stats,
        warnings,
    }
}

/// 一个世界点到目标网格外表面的最近点（`/point-to-surface`）。
#[derive(Debug, Clone)]
pub struct PointSurfaceHit {
    pub distance: f32,
    pub target_point: Point<Real>,
    pub target_leaf: usize,
    /// 命中三角的法向，翻成指向查询点；点正落在面上时取网格自身法向。取不到三角为 `None`。
    pub normal: Option<Vector<Real>>,
    /// `face`：最近点是查询点在命中面上的垂足；`edge`：最近点落在棱 / 角上（连线不沿面法向）。
    pub feature: &'static str,
}

/// 点到面（#61）：与 [`surface_clearance`] 同一批叶子网格、同一把弦高误差。叶子按 AABB 到点的下界升序，
/// 下界超过当前最优就停。`max_distance` 内没有任何面 → `None`。不判点在实体内外：网格未必闭合。
pub fn point_to_surface(
    point: Point<Real>,
    target: &[LeafMesh],
    max_distance: f32,
) -> Option<PointSurfaceHit> {
    let mut order: Vec<(f32, usize)> = target
        .iter()
        .enumerate()
        .map(|(index, leaf)| (leaf.aabb().distance_to_local_point(&point, true), index))
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut best: Option<(f32, Point<Real>, usize)> = None;
    for (lower_bound, index) in order {
        let bound = best.map_or(max_distance, |(distance, _, _)| distance);
        if lower_bound > bound {
            break;
        }
        let projected = target[index].mesh.project_local_point(&point, false).point;
        let distance = (projected - point).norm();
        if distance <= max_distance
            && best.is_none_or(|(best_distance, _, _)| distance < best_distance)
        {
            best = Some((distance, projected, index));
        }
    }
    let (distance, target_point, target_leaf) = best?;

    let toward_point = unit_or_none(point - target_point);
    let triangle = hit_candidates(&target[target_leaf].mesh, target_point, toward_point)
        .into_iter()
        .next();
    let normal = match (
        triangle
            .and_then(|tri| tri.normal())
            .map(|n| n.into_inner()),
        toward_point,
    ) {
        (Some(n), Some(dir)) => Some(if n.dot(&dir) < 0.0 { -n } else { n }),
        (Some(n), None) => Some(n),
        (None, dir) => dir,
    };
    let tolerance = perpendicular_tolerance(distance);
    let on_face = distance <= tolerance
        || normal.is_some_and(|n| distance - (point - target_point).dot(&n) <= tolerance);
    Some(PointSurfaceHit {
        distance,
        target_point,
        target_leaf,
        normal,
        feature: if on_face { "face" } else { "edge" },
    })
}

// ───────────────────────────── 垂直距（楼板类，§vertical=1） ─────────────────────────────

/// 两组叶子合并盒 XY 矩形上的最近点对：返回值是 `(源侧 x, 源侧 y, 目标侧 x, 目标侧 y)`。
/// 与 `aabb_aabb_nearest` 同规则（重叠轴取重叠区间中点），只看 x/y 两轴。
fn aabb_xy_nearest(source: &Aabb, target: &Aabb) -> (f32, f32, f32, f32) {
    let pick = |axis: usize| -> (f32, f32) {
        let (source_min, source_max) = (source.mins[axis], source.maxs[axis]);
        let (target_min, target_max) = (target.mins[axis], target.maxs[axis]);
        if source_max < target_min {
            (source_max, target_min)
        } else if target_max < source_min {
            (source_min, target_max)
        } else {
            let mid = (source_min.max(target_min) + source_max.min(target_max)) * 0.5;
            (mid, mid)
        }
    };
    let (fx, tx) = pick(0);
    let (fy, ty) = pick(1);
    (fx, fy, tx, ty)
}

fn combined_aabb(leaves: &[LeafMesh]) -> Option<Aabb> {
    leaves
        .iter()
        .map(LeafMesh::aabb)
        .copied()
        .reduce(|mut acc, aabb| {
            acc.merge(&aabb);
            acc
        })
}

/// 在 `(x, y)` 处对一组叶子打竖直射线，合出整组网格在该列上的 z 区间 `[lo, hi]`。
/// 每片叶子向下首命中 = 顶面 z、向上首命中 = 底面 z（命中不到的叶子不算）；
/// `lo_leaf`/`hi_leaf` 记录给出区间端的那两片，结果要报 refno。
fn vertical_span(
    leaves: &[LeafMesh],
    x: f32,
    y: f32,
    ray_hi: f32,
    ray_lo: f32,
) -> Option<(f32, f32, usize, usize)> {
    let down = Vector::new(0.0, 0.0, -1.0);
    let up = Vector::new(0.0, 0.0, 1.0);
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    let mut lo_leaf = 0usize;
    let mut hi_leaf = 0usize;
    let mut any = false;
    for (index, leaf) in leaves.iter().enumerate() {
        if let Some(hit) = leaf.mesh.cast_local_ray_and_get_normal(
            &Ray::new(Point::new(x, y, ray_hi), down),
            f32::MAX,
            false,
        ) {
            let z = ray_hi - hit.time_of_impact;
            if z > hi {
                hi = z;
                hi_leaf = index;
            }
            any = true;
        }
        if let Some(hit) = leaf.mesh.cast_local_ray_and_get_normal(
            &Ray::new(Point::new(x, y, ray_lo), up),
            f32::MAX,
            false,
        ) {
            let z = ray_lo + hit.time_of_impact;
            if z < lo {
                lo = z;
                lo_leaf = index;
            }
            any = true;
        }
    }
    any.then_some((lo.min(hi), hi, lo_leaf, hi_leaf))
}

#[derive(Debug, Clone, Copy)]
struct Tri2dZ {
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    /// 平面方程 nx*x + ny*y + nz*z + d = 0，保证 |nz| > 1e-6。
    nx: f64,
    ny: f64,
    nz: f64,
    d: f64,
}

impl Tri2dZ {
    fn from_triangle(tri: &Triangle) -> Option<Self> {
        let a = [tri.a.x as f64, tri.a.y as f64, tri.a.z as f64];
        let b = [tri.b.x as f64, tri.b.y as f64, tri.b.z as f64];
        let c = [tri.c.x as f64, tri.c.y as f64, tri.c.z as f64];
        let ux = b[0] - a[0];
        let uy = b[1] - a[1];
        let uz = b[2] - a[2];
        let vx = c[0] - a[0];
        let vy = c[1] - a[1];
        let vz = c[2] - a[2];
        let nx = uy * vz - uz * vy;
        let ny = uz * vx - ux * vz;
        let nz = ux * vy - uy * vx;
        let norm = (nx * nx + ny * ny + nz * nz).sqrt();
        if norm <= 1e-12 || (nz / norm).abs() <= 1e-6 {
            return None;
        }
        let d = -(nx * a[0] + ny * a[1] + nz * a[2]);
        Some(Self {
            a,
            b,
            c,
            min_x: a[0].min(b[0]).min(c[0]),
            max_x: a[0].max(b[0]).max(c[0]),
            min_y: a[1].min(b[1]).min(c[1]),
            max_y: a[1].max(b[1]).max(c[1]),
            nx,
            ny,
            nz,
            d,
        })
    }

    fn z_at(&self, x: f64, y: f64) -> f64 {
        -(self.nx * x + self.ny * y + self.d) / self.nz
    }

    fn overlaps_xy(&self, other: &Self) -> bool {
        !(self.max_x < other.min_x
            || other.max_x < self.min_x
            || self.max_y < other.min_y
            || other.max_y < self.min_y)
    }
}

fn leaf_horizontal_tris(leaf: &LeafMesh) -> Vec<Tri2dZ> {
    leaf.mesh
        .triangles()
        .filter_map(|t| Tri2dZ::from_triangle(&t))
        .collect()
}

fn clip_poly_halfplane(poly: &[[f64; 2]], p0: [f64; 2], p1: [f64; 2]) -> Vec<[f64; 2]> {
    if poly.is_empty() {
        return Vec::new();
    }
    let ex = p1[0] - p0[0];
    let ey = p1[1] - p0[1];
    let cross = |p: [f64; 2]| ex * (p[1] - p0[1]) - ey * (p[0] - p0[0]);
    let mut out = Vec::with_capacity(poly.len() + 1);
    for i in 0..poly.len() {
        let cur = poly[i];
        let prev = poly[(i + poly.len() - 1) % poly.len()];
        let dc = cross(cur);
        let dp = cross(prev);
        let cur_in = dc >= -1e-9;
        let prev_in = dp >= -1e-9;
        if cur_in != prev_in {
            let denom = dp - dc;
            if denom.abs() > 1e-15 {
                let t = (dp / denom).clamp(0.0, 1.0);
                out.push([prev[0] + (cur[0] - prev[0]) * t, prev[1] + (cur[1] - prev[1]) * t]);
            }
        }
        if cur_in {
            out.push(cur);
        }
    }
    out
}

fn intersect_triangles_xy(ta: &Tri2dZ, tb: &Tri2dZ) -> Vec<[f64; 2]> {
    let mut poly = vec![[ta.a[0], ta.a[1]], [ta.b[0], ta.b[1]], [ta.c[0], ta.c[1]]];
    let b0 = [tb.a[0], tb.a[1]];
    let mut b1 = [tb.b[0], tb.b[1]];
    let mut b2 = [tb.c[0], tb.c[1]];
    let area2 = (b1[0] - b0[0]) * (b2[1] - b0[1]) - (b1[1] - b0[1]) * (b2[0] - b0[0]);
    if area2.abs() <= 1e-9 {
        return Vec::new();
    }
    if area2 < 0.0 {
        std::mem::swap(&mut b1, &mut b2);
    }
    for (p0, p1) in [(b0, b1), (b1, b2), (b2, b0)] {
        poly = clip_poly_halfplane(&poly, p0, p1);
        if poly.len() < 3 {
            return Vec::new();
        }
    }
    poly
}

fn poly_area_and_centroid(poly: &[[f64; 2]]) -> (f64, [f64; 2]) {
    let mut area2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..poly.len() {
        let p0 = poly[i];
        let p1 = poly[(i + 1) % poly.len()];
        let cross = p0[0] * p1[1] - p1[0] * p0[1];
        area2 += cross;
        cx += (p0[0] + p1[0]) * cross;
        cy += (p0[1] + p1[1]) * cross;
    }
    if area2.abs() <= 1e-9 {
        return (0.0, poly[0]);
    }
    (area2.abs() * 0.5, [cx / (3.0 * area2), cy / (3.0 * area2)])
}

/// `vertical=1` 口径：同一 XY 处两侧网格的 Z 区间净距（楼板类板面是水平的，
/// 三维最近距会量到板边侧棱，不是设计要的「管底到板面净高」）。
///
/// 1. 在两侧有 XY 投影重叠的区域，用合盒中心先快速求一处采样，再对所有 XY 盒相交的
///    `(源三角, 目标三角)` 对做 Sutherland-Hodgman 2D 投影交集极值扫描，确保斜管与
///    开洞楼板都能取到真正的最小竖直净高与真穿透；
/// 2. 在候选取样点处用 [`vertical_span`] 合出两侧真实 z 区间，不重叠取最小正 gap、
///    任意点重叠即竖直真穿透（`intersects = true`）；
/// 3. 全部区域均无 XY 重叠（管在板边旁）：按目标网格合盒的面标高当板面照标高差，
///    `intersects` 恒 false（射线只穿了空气），`witness = vertical-ray-miss`；
/// 4. 源在候选 XY 也打不到（盒 XY 与网格 XY 偏差大、极反常）：两侧合盒 z 区间 gap 兜底，
///    `witness = vertical-aabb`。
pub fn surface_clearance_vertical(
    source: &[LeafMesh],
    target: &[LeafMesh],
    opts: SurfaceClearanceOptions,
) -> ClearanceOutcome {
    let mut warnings = Vec::new();
    let stats = PairStats::default();
    let (Some(src_aabb), Some(tgt_aabb)) = (combined_aabb(source), combined_aabb(target)) else {
        return ClearanceOutcome {
            hit: None,
            stats,
            warnings,
        };
    };
    let ray_hi = src_aabb.maxs.z.max(tgt_aabb.maxs.z) + 1000.0;
    let ray_lo = src_aabb.mins.z.min(tgt_aabb.mins.z) - 1000.0;
    let (ax, ay, bx, by) = aabb_xy_nearest(&src_aabb, &tgt_aabb);
    let src_face_toward = |span: &(f32, f32, usize, usize), below: bool| {
        if below { span.1 } else { span.0 }
    };
    let src_leaf_toward = |span: &(f32, f32, usize, usize), below: bool| {
        if below { span.3 } else { span.2 }
    };
    let make_hit = |x: f32,
                    y: f32,
                    distance: f32,
                    intersects: bool,
                    src_z: f32,
                    tgt_z: f32,
                    src_leaf: usize,
                    tgt_leaf: usize,
                    tgt_face_kind: FaceKind,
                    normal_up: bool,
                    witness: &'static str|
     -> ClearanceHit {
        let source_point = Point::new(x, y, src_z);
        let target_point = Point::new(x, y, tgt_z);
        ClearanceHit {
            distance,
            intersects,
            source_point,
            target_point,
            source_leaf: src_leaf,
            target_leaf: tgt_leaf,
            target_face: Some(FaceInfo {
                kind: tgt_face_kind,
                normal: Vector::new(0.0, 0.0, if normal_up { 1.0 } else { -1.0 }),
                confidence: "vertical",
            }),
            perpendicular: Some(Perpendicular {
                distance,
                from: source_point,
                to: target_point,
                method: "ray",
            }),
            witness,
        }
    };

    let eval_at_xy = |x: f32, y: f32| -> Option<ClearanceHit> {
        let src = vertical_span(source, x, y, ray_hi, ray_lo)?;
        let tgt = vertical_span(target, x, y, ray_hi, ray_lo)?;
        let (src_lo, src_hi, src_lo_leaf, src_hi_leaf) = src;
        let (tgt_lo, tgt_hi, tgt_lo_leaf, tgt_hi_leaf) = tgt;
        if src_lo > tgt_hi {
            Some(make_hit(
                x,
                y,
                src_lo - tgt_hi,
                false,
                src_lo,
                tgt_hi,
                src_lo_leaf,
                tgt_hi_leaf,
                FaceKind::Top,
                true,
                "vertical-ray",
            ))
        } else if src_hi < tgt_lo {
            Some(make_hit(
                x,
                y,
                tgt_lo - src_hi,
                false,
                src_hi,
                tgt_lo,
                src_hi_leaf,
                tgt_lo_leaf,
                FaceKind::Bottom,
                false,
                "vertical-ray",
            ))
        } else {
            let src_below = (src_lo + src_hi) * 0.5 <= (tgt_lo + tgt_hi) * 0.5;
            let level = src_face_toward(&src, src_below);
            Some(make_hit(
                x,
                y,
                0.0,
                true,
                level,
                level,
                src_leaf_toward(&src, src_below),
                if src_below { tgt_lo_leaf } else { tgt_hi_leaf },
                if src_below {
                    FaceKind::Bottom
                } else {
                    FaceKind::Top
                },
                !src_below,
                "vertical-ray",
            ))
        }
    };

    let mut best_overlap: Option<ClearanceHit> = eval_at_xy(ax, ay);
    if !best_overlap.as_ref().is_some_and(|h| h.intersects) {
        let src_tris: Vec<Vec<Tri2dZ>> = source.iter().map(leaf_horizontal_tris).collect();
        let tgt_tris: Vec<Vec<Tri2dZ>> = target.iter().map(leaf_horizontal_tris).collect();
        let mut probed: HashSet<(i64, i64)> = HashSet::new();
        'outer: for (si, s_leaf) in source.iter().enumerate() {
            for (ti, t_leaf) in target.iter().enumerate() {
                let sa = s_leaf.aabb();
                let ta = t_leaf.aabb();
                if sa.maxs.x < ta.mins.x
                    || ta.maxs.x < sa.mins.x
                    || sa.maxs.y < ta.mins.y
                    || ta.maxs.y < sa.mins.y
                {
                    continue;
                }
                for st in &src_tris[si] {
                    for tt in &tgt_tris[ti] {
                        if !st.overlaps_xy(tt) {
                            continue;
                        }
                        let poly = intersect_triangles_xy(st, tt);
                        if poly.len() < 3 {
                            continue;
                        }
                        let (area, centroid) = poly_area_and_centroid(&poly);
                        if area < 1e-6 {
                            continue;
                        }
                        let mut candidates = Vec::with_capacity(poly.len() * 2 + 1);
                        candidates.push(centroid);
                        for i in 0..poly.len() {
                            let v = poly[i];
                            let dx = centroid[0] - v[0];
                            let dy = centroid[1] - v[1];
                            let dist = (dx * dx + dy * dy).sqrt();
                            let t = if dist > 0.0 { (1e-2 / dist).min(0.05) } else { 0.0 };
                            candidates.push([v[0] + dx * t, v[1] + dy * t]);
                            let nxt = poly[(i + 1) % poly.len()];
                            let dz0 = st.z_at(v[0], v[1]) - tt.z_at(v[0], v[1]);
                            let dz1 = st.z_at(nxt[0], nxt[1]) - tt.z_at(nxt[0], nxt[1]);
                            if (dz0 > 0.0 && dz1 < 0.0) || (dz0 < 0.0 && dz1 > 0.0) {
                                let u = dz0 / (dz0 - dz1);
                                let zx = v[0] + (nxt[0] - v[0]) * u;
                                let zy = v[1] + (nxt[1] - v[1]) * u;
                                let cdx = centroid[0] - zx;
                                let cdy = centroid[1] - zy;
                                let cdist = (cdx * cdx + cdy * cdy).sqrt();
                                let ct = if cdist > 0.0 {
                                    (1e-2 / cdist).min(0.05)
                                } else {
                                    0.0
                                };
                                candidates.push([zx + cdx * ct, zy + cdy * ct]);
                            }
                        }
                        for [px, py] in candidates {
                            let bound = best_overlap.as_ref().map_or(f64::INFINITY, |h| h.distance as f64);
                            let sz = st.z_at(px, py);
                            let tz = tt.z_at(px, py);
                            let local_dz = (sz - tz).abs();
                            let z_suspect = (sz >= tgt_aabb.mins.z as f64 - 1e-3 && sz <= tgt_aabb.maxs.z as f64 + 1e-3)
                                || (tz >= src_aabb.mins.z as f64 - 1e-3 && tz <= src_aabb.maxs.z as f64 + 1e-3);
                            if !z_suspect && local_dz >= bound - 1e-4 {
                                continue;
                            }
                            let key = ((px * 100.0).round() as i64, (py * 100.0).round() as i64);
                            if !probed.insert(key) {
                                continue;
                            }
                            if let Some(hit) = eval_at_xy(px as f32, py as f32) {
                                if hit.intersects {
                                    best_overlap = Some(hit);
                                    break 'outer;
                                }
                                let better = best_overlap
                                    .as_ref()
                                    .is_none_or(|b| hit.distance < b.distance - 1e-4);
                                if better {
                                    best_overlap = Some(hit);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let hit = if let Some(hit) = best_overlap {
        hit
    } else {
        let (x, y, src_span) = match vertical_span(source, ax, ay, ray_hi, ray_lo) {
            Some(span) => (ax, ay, Some(span)),
            None => (bx, by, vertical_span(source, bx, by, ray_hi, ray_lo)),
        };
        if let Some(src) = src_span {
            // 目标在该 XY 打不到（板边旁）：按目标合盒的面标高当板面照标高差
            let tgt_level = if src.0 > tgt_aabb.maxs.z {
                tgt_aabb.maxs.z
            } else if src.1 < tgt_aabb.mins.z {
                tgt_aabb.mins.z
            } else if (tgt_aabb.mins.z + tgt_aabb.maxs.z) * 0.5 <= (src.0 + src.1) * 0.5 {
                tgt_aabb.maxs.z
            } else {
                tgt_aabb.mins.z
            };
            let (gap, _, src_z, tgt_z) = vertical_z_gap(src.0, src.1, tgt_level, tgt_level);
            let tgt_leaf = target
                .iter()
                .enumerate()
                .min_by(|(_, leaf), (_, other)| {
                    let d = |l: &LeafMesh| {
                        (l.aabb().maxs.z - tgt_z)
                            .abs()
                            .min((l.aabb().mins.z - tgt_z).abs())
                    };
                    d(leaf).total_cmp(&d(other))
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            warnings.push(
                "垂直口径：目标在该 XY 射线落空（管在板边旁），按目标整体面标高照标高差"
                    .to_string(),
            );
            make_hit(
                x,
                y,
                gap,
                false,
                src_z,
                tgt_z,
                if src_z == src.0 { src.2 } else { src.3 },
                tgt_leaf,
                if tgt_z == tgt_aabb.maxs.z {
                    FaceKind::Top
                } else {
                    FaceKind::Bottom
                },
                src.0 >= tgt_z,
                "vertical-ray-miss",
            )
        } else {
            // 源在两个候选 XY 都落空（极反常）：合盒 z 区间兜底
            let (gap, z_overlap, src_z, tgt_z) = vertical_z_gap(
                src_aabb.mins.z,
                src_aabb.maxs.z,
                tgt_aabb.mins.z,
                tgt_aabb.maxs.z,
            );
            let xy_overlap = !(src_aabb.maxs.x < tgt_aabb.mins.x
                || tgt_aabb.maxs.x < src_aabb.mins.x
                || src_aabb.maxs.y < tgt_aabb.mins.y
                || tgt_aabb.maxs.y < src_aabb.mins.y);
            warnings.push(
                "垂直口径：源网格在两个候选 XY 射线落空，按两侧合盒的 z 区间兜底".to_string(),
            );
            make_hit(
                ax,
                ay,
                gap,
                xy_overlap && z_overlap,
                src_z,
                tgt_z,
                0,
                0,
                if tgt_z == tgt_aabb.maxs.z {
                    FaceKind::Top
                } else {
                    FaceKind::Bottom
                },
                src_z <= tgt_z,
                "vertical-aabb",
            )
        }
    };

    let hit = if hit.distance > opts.max_distance {
        warnings.push(format!(
            "beyond_max_distance: 垂直净距 {:.0} mm 超过 max_distance_mm {:.0}",
            hit.distance, opts.max_distance
        ));
        None
    } else {
        Some(hit)
    };
    ClearanceOutcome {
        hit,
        stats,
        warnings,
    }
}

fn unit_or_none(v: Vector<Real>) -> Option<Vector<Real>> {
    let n = v.norm();
    (n > 1e-9).then(|| v / n)
}

/// 命中点 q 所在的三角，按「法向与指向源侧方向的贴合度」降序。最近点落在棱 / 角上时 parry 只报其中一片，
/// 这里把所有到 q 距离 ≤ eps 的三角都列出来，第一片就是最贴合的——洞壁与开孔面共棱时先选洞壁而不是外皮，
/// 墙角处先选正对构件的那面；后面几片留给垂距落空时换面读（见 `resolve_target_face`）。
fn hit_candidates(
    mesh: &TriMesh,
    q: Point<Real>,
    toward_source: Option<Vector<Real>>,
) -> Vec<Triangle> {
    let (_, feature) = mesh.project_local_point_and_get_feature(&q);
    let primary = match feature {
        FeatureId::Face(index) if (index as usize) < mesh.num_triangles() => {
            Some(mesh.triangle(index))
        }
        _ => None,
    };
    let Some(dir) = toward_source else {
        return primary.into_iter().collect();
    };
    // 「共点」= 三角到 q 的距离 ≤ eps。f32 在世界坐标（|坐标| ~ 1e4 mm）下 1 ulp 已是 2e-3 mm，邻面三角把 q
    // 投影回来的残差常有几个 ulp——eps 得随坐标量级放大，不然墙角处只剩 parry 报的那一片，棱上另一面永远找不到
    // （live 里 PANE 板角的 FTUB 就是这样只剩 side、没得换面）。
    let scale = mesh.local_aabb().extents().norm().max(q.coords.abs().max());
    let eps = (scale * 4e-6).max(1e-3);
    let mut scored: Vec<(f32, Triangle)> = mesh
        .triangles()
        .filter(|tri| (tri.project_local_point(&q, false).point - q).norm() <= eps)
        .filter_map(|tri| tri.normal().map(|n| (n.dot(&dir).abs(), tri)))
        .collect();
    if scored.is_empty() {
        return primary.into_iter().collect();
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(_, tri)| tri).collect()
}

/// 面分类 + 垂距一起定（2026-09-18 用户口径，按序）。主面且要垂距时：
/// 1. **贴合**（距离 ≤ 垂距容差，型钢坐在板上的 0 mm）不打射线：垂距 = 距离本身（0 mm 就是 0）、
///    垂足 = 目标侧最近点（`contact`）——从贴合点出发的射线打不出 toi，打了只会被当成落空。
/// 2. 从源侧最近点沿 −n 打垂距（`ray`）。
/// 3. **射线落空**（垂足落在面外，最近点在棱 / 角上）：
///    a. 最近点连线与面法向几乎平行——`distance × (1 − cos θ)` ≤ 垂距容差，即连线长度与到面所在平面的
///       垂距在容差内相等——就认这面，垂距 = 距离本身、垂足 = 棱上的最近点（`edge`）。live 里斜过 PANE
///       板角 1–2° 的 FTUB 就是这种，不再是「`side` + 落空」。
///    b. 否则换那条棱上的另一面读：另一面是端 / 顶 / 底这类非主面就直接读它（棱本来也属于它，不用垂距），
///       斜靠墙端竖棱的构件由此读 `end`；另一面也是主面就沿它的法向再打一次。
///    c. 都不成（源在两片主面之间的楔形区里，哪面都没有真垂足）：留第一面、垂距置空，**不报 warning**——
///       主面 + 空垂距本身就说明了这一点。
fn resolve_target_face(
    target: &LeafMesh,
    q: Point<Real>,
    p: Point<Real>,
    distance: f32,
    want_perpendicular: bool,
) -> (FaceInfo, Option<Perpendicular>) {
    let toward_source = unit_or_none(p - q);
    let candidates = hit_candidates(&target.mesh, q, toward_source);
    let face = classify_face(target, q, candidates.first(), toward_source);
    if !(want_perpendicular && face.kind.is_main_face()) {
        return (face, None);
    }
    let tolerance = perpendicular_tolerance(distance);
    let closest_segment = |method: &'static str| Perpendicular {
        distance,
        from: p,
        to: q,
        method,
    };
    if distance <= tolerance {
        return (face, Some(closest_segment("contact")));
    }
    let cast = |face: &FaceInfo, interior: Option<Point<Real>>| {
        perpendicular_ray(&target.mesh, p, face.normal, distance, interior)
    };
    // 连线在面法向上的投影就是到面所在平面的垂距；两者差在容差内 = 连线本身可以当垂距用。
    let hugs_normal = |face: &FaceInfo| distance - (p - q).dot(&face.normal) <= tolerance;
    let Some(first) = candidates.first() else {
        let perpendicular =
            cast(&face, None).or_else(|| hugs_normal(&face).then(|| closest_segment("edge")));
        return (face, perpendicular);
    };
    if let Some(perpendicular) = cast(&face, Some(first.center())) {
        return (face, Some(perpendicular));
    }
    if hugs_normal(&face) {
        return (face, Some(closest_segment("edge")));
    }
    for alt in candidates.iter().skip(1) {
        let alt_face = classify_face(target, q, Some(alt), toward_source);
        if !alt_face.kind.is_main_face() {
            return (alt_face, None);
        }
        if let Some(perpendicular) = cast(&alt_face, Some(alt.center())) {
            return (alt_face, Some(perpendicular));
        }
    }
    (face, None)
}

/// 命中三角的法向，翻成指向源侧；取不到三角时退到「源点 − 命中点」方向。
fn hit_normal(
    tri: Option<&Triangle>,
    toward_source: Option<Vector<Real>>,
) -> (Vector<Real>, &'static str) {
    let tri_normal = tri.and_then(|t| t.normal()).map(|n| n.into_inner());
    match (tri_normal, toward_source) {
        (Some(n), Some(dir)) => (if n.dot(&dir) < 0.0 { -n } else { n }, "triangle"),
        (Some(n), None) => (n, "triangle"),
        (None, Some(dir)) => (dir, "normal-only"),
        (None, None) => (Vector::z(), "normal-only"),
    }
}

/// 一组点沿方向 `dir` 的支撑区间 [min, max]。
fn support_interval<'a>(
    points: impl Iterator<Item = &'a Point<Real>>,
    dir: &Vector<Real>,
) -> (f32, f32) {
    points.fold((f32::MAX, f32::MIN), |(lo, hi), p| {
        let d = p.coords.dot(dir);
        (lo.min(d), hi.max(d))
    })
}

/// 洞壁判定（2026-09-18 口径）：命中三角沿自己法向 n 的位置**严格在墙 AABB 内部**（不在外皮上——外皮
/// 一定贴着 AABB 的某一侧），且从命中点沿 n（指向源侧、朝洞里）再往前会**撞回本墙**（对面还有一片洞壁，
/// 法向与之反向）。两条同时成立才算洞壁：单看第一条，台阶墙低一级的顶面也在内部；单看第二条，
/// U 形叶子的两腿也互相照面。
fn is_opening_face(mesh: &TriMesh, tri: &Triangle, normal: &Vector<Real>, q: Point<Real>) -> bool {
    let aabb = mesh.local_aabb();
    let (wall_min, wall_max) = support_interval(aabb.vertices().iter(), normal);
    let (tri_min, tri_max) = support_interval([tri.a, tri.b, tri.c].iter(), normal);
    let eps = ((wall_max - wall_min) * 1e-3).max(0.05);
    if tri_min <= wall_min + eps || tri_max >= wall_max - eps {
        return false;
    }
    // 起点离开自身三角一点，免得 toi = 0 撞回自己；最远只需走到 AABB 另一侧。
    let step = eps.max(0.01);
    let ray = Ray::new(q + normal * step, *normal);
    let max_toi = (wall_max - q.coords.dot(normal)) + eps;
    mesh.cast_local_ray_and_get_normal(&ray, max_toi, false)
        .is_some_and(|hit| hit.normal.dot(normal).abs() > 0.5)
}

/// 一片墙的水平骨架：主轴（行进方向）、厚度方向、是否弧墙及弧轴（xy）。
#[derive(Debug, Clone, Copy)]
struct WallFrame {
    running: Vector<Real>,
    thickness: Vector<Real>,
    arc_center_xy: Option<(f32, f32)>,
}

fn horizontal_unit(v: Vector<Real>) -> Option<Vector<Real>> {
    unit_or_none(Vector::new(v.x, v.y, 0.0))
}

fn wall_frame(mesh: &TriMesh) -> WallFrame {
    // 水平 PCA：顶点 xy 协方差的主方向 = 行进方向。
    let verts = mesh.vertices();
    let n = verts.len().max(1) as f64;
    let (mut mx, mut my) = (0.0f64, 0.0f64);
    for v in verts {
        mx += v.x as f64;
        my += v.y as f64;
    }
    mx /= n;
    my /= n;
    let (mut sxx, mut sxy, mut syy) = (0.0f64, 0.0f64, 0.0f64);
    for v in verts {
        let dx = v.x as f64 - mx;
        let dy = v.y as f64 - my;
        sxx += dx * dx;
        sxy += dx * dy;
        syy += dy * dy;
    }
    let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let running = Vector::new(theta.cos() as f32, theta.sin() as f32, 0.0);
    let thickness = Vector::new(-running.y, running.x, 0.0);

    // 侧面法向里偏离 ±running / ±thickness 的面积占比过大 → 弧墙；随手用这些法向线拟合弧轴。
    let mut side_area = 0.0f64;
    let mut off_axis_area = 0.0f64;
    let (mut a11, mut a12, mut a22) = (0.0f64, 0.0f64, 0.0f64);
    let (mut b1, mut b2) = (0.0f64, 0.0f64);
    for tri in mesh.triangles() {
        let Some(normal) = tri.normal() else { continue };
        if normal.z.abs() >= 0.5 {
            continue;
        }
        let Some(h) = horizontal_unit(normal.into_inner()) else {
            continue;
        };
        let area = tri.area() as f64;
        side_area += area;
        let align = h.dot(&running).abs().max(h.dot(&thickness).abs());
        if align < 0.966 {
            off_axis_area += area;
        }
        // 最小化 Σ w |(I − h hᵀ)(c − q)|²：法向线 q + λh 都过弧轴。
        let (hx, hy) = (h.x as f64, h.y as f64);
        let c = tri.center();
        let (qx, qy) = (c.x as f64, c.y as f64);
        let (p11, p12, p22) = (1.0 - hx * hx, -hx * hy, 1.0 - hy * hy);
        a11 += area * p11;
        a12 += area * p12;
        a22 += area * p22;
        b1 += area * (p11 * qx + p12 * qy);
        b2 += area * (p12 * qx + p22 * qy);
    }
    let curved = side_area > 0.0 && off_axis_area / side_area > 0.25;
    let det = a11 * a22 - a12 * a12;
    let arc_center_xy = (curved && det.abs() > 1e-6 * (a11 * a22).abs().max(1e-12)).then(|| {
        let cx = (a22 * b1 - a12 * b2) / det;
        let cy = (a11 * b2 - a12 * b1) / det;
        (cx as f32, cy as f32)
    });
    WallFrame {
        running,
        thickness,
        arc_center_xy,
    }
}

/// 命中墙面分类（§4.3）。世界 Up = +Z（E3D 的 U）。`tri` 是 q 处选定的那片三角（见 `hit_candidates`）。
fn classify_face(
    target: &LeafMesh,
    q: Point<Real>,
    tri: Option<&Triangle>,
    toward_source: Option<Vector<Real>>,
) -> FaceInfo {
    let (normal, normal_source) = hit_normal(tri, toward_source);
    let frame = wall_frame(&target.mesh);
    // 洞壁先于顶 / 底 / 端 / 侧判：洞底 / 洞顶的法向也是竖直的，竖洞壁的法向也平行于行进方向。
    // 弧墙上与径向平行的面就是内 / 外弧面本身（凹面对着的也是本墙），不参与洞壁判定。
    if let Some(tri) = tri {
        let radial_like = match (frame.arc_center_xy, horizontal_unit(normal)) {
            (Some((cx, cy)), Some(h)) => horizontal_unit(Vector::new(cx - q.x, cy - q.y, 0.0))
                .is_some_and(|radial| h.dot(&radial).abs() >= 0.707),
            _ => false,
        };
        if !radial_like && is_opening_face(&target.mesh, tri, &normal, q) {
            return FaceInfo {
                kind: FaceKind::Opening,
                normal,
                confidence: "geometric",
            };
        }
    }
    if normal.z.abs() >= 0.7 {
        return FaceInfo {
            kind: if normal.z > 0.0 {
                FaceKind::Top
            } else {
                FaceKind::Bottom
            },
            normal,
            confidence: "normal-only",
        };
    }
    let Some(h) = horizontal_unit(normal) else {
        return FaceInfo {
            kind: FaceKind::Unknown,
            normal,
            confidence: normal_source,
        };
    };
    if let Some((cx, cy)) = frame.arc_center_xy {
        let Some(radial) = horizontal_unit(Vector::new(cx - q.x, cy - q.y, 0.0)) else {
            return FaceInfo {
                kind: FaceKind::Unknown,
                normal,
                confidence: "geometric",
            };
        };
        let along = h.dot(&radial);
        let kind = if along.abs() >= 0.707 {
            // 外法向指向弧轴 = 这面朝着圆心 = 凹的内侧。
            if along > 0.0 {
                FaceKind::Inner
            } else {
                FaceKind::Outer
            }
        } else {
            FaceKind::End
        };
        return FaceInfo {
            kind,
            normal,
            confidence: "geometric",
        };
    }
    let kind = if h.dot(&frame.running).abs() >= 0.707 {
        FaceKind::End
    } else {
        FaceKind::Side
    };
    FaceInfo {
        kind,
        normal,
        confidence: "pca",
    }
}

/// 垂距与最近距离允许差多少：1%，最小 0.05 mm（弦高 0.5 mm 的十分之一）。
fn perpendicular_tolerance(distance: f32) -> f32 {
    (distance * 0.01).max(0.05)
}

/// 从源侧最近点沿 −n 打到墙面（§4.4）。落点与最近距离对不上（差 > 1% 且 > 0.05 mm）视为落空。
/// 最近点正落在命中三角的棱 / 角上时（洞壁与开孔面共棱、构件与墙同宽），射线擦着棱会打空——
/// 给了 `face_interior`（命中三角重心）就把起点朝它在面内挪一丁点再打一次；面垂直于射线，toi 不变，
/// 结果里 `from` / `to` 仍按原起点算。
fn perpendicular_ray(
    wall: &TriMesh,
    from: Point<Real>,
    normal: Vector<Real>,
    distance: f32,
    face_interior: Option<Point<Real>>,
) -> Option<Perpendicular> {
    let dir = unit_or_none(-normal)?;
    let max_toi = distance * 4.0 + 1.0;
    let cast = |origin: Point<Real>| {
        wall.cast_local_ray_and_get_normal(&Ray::new(origin, dir), max_toi, false)
            .map(|hit| hit.time_of_impact)
    };
    let toi = cast(from).or_else(|| {
        let interior = face_interior?;
        let lateral = interior - (from + dir * distance);
        let lateral = unit_or_none(lateral - dir * lateral.dot(&dir))?;
        let nudge = (distance * 1e-3).clamp(0.01, 1.0);
        cast(from + lateral * nudge)
    })?;
    if (toi - distance).abs() > perpendicular_tolerance(distance) {
        return None;
    }
    Some(Perpendicular {
        distance: toi,
        from,
        to: from + dir * toi,
        method: "ray",
    })
}

// ───────────────────────────── 叶子加载（库 + 磁盘） ─────────────────────────────

/// 一片叶子的库行（`inst_relate` 或 `tubi_relate`），只存拼网格要用的那几格。
#[derive(Debug, Clone)]
pub struct LeafRow {
    pub key: String,
    /// `a_b`
    pub refno: String,
    pub noun: String,
    pub world_trans: Option<serde_json::Value>,
    /// `(geo_hash, 本地变换)`；布尔后的行与隐式管身只有一项、无本地变换。
    pub insts: Vec<(String, Option<serde_json::Value>)>,
    pub model_sesno: Option<i64>,
    /// `world_trans` + `insts` 的指纹（[`placement_fingerprint`]）。`model/ensure force=true` 重算一个根
    /// 不换源会话号，`model_sesno` 分不出重算前后的摆放——2026-09-18 `:8022` 上 FIXING `17496/137183`
    /// 重算后 `world_trans` 已对、同进程仍从缓存拿到旧网格；世界网格缓存键里要带上它。
    pub placement_fingerprint: u64,
}

/// 一行叶子「拼网格要用的那几格」的指纹：`world_trans` 与每个实例的 `geo_hash` / 本地变换。
/// 只在进程内当缓存键用，不落库、不进响应，所以用标准库的 hasher 就够。
fn placement_fingerprint(
    world_trans: Option<&serde_json::Value>,
    insts: &[(String, Option<serde_json::Value>)],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    world_trans.map(|v| v.to_string()).hash(&mut hasher);
    insts.len().hash(&mut hasher);
    for (geo_hash, local) in insts {
        geo_hash.hash(&mut hasher);
        local.as_ref().map(|v| v.to_string()).hash(&mut hasher);
    }
    hasher.finish()
}

fn json_str(v: &serde_json::Value) -> Option<String> {
    v.as_str()
        .map(|s| s.trim().trim_matches(|c| c == '⟨' || c == '⟩').to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
}

fn json_i64(v: Option<&serde_json::Value>) -> Option<i64> {
    v.and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
}

fn json_string_any(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => String::new(),
    }
}

/// `pe:⟨a_b⟩` / `pe:a_b` / `a_b` → `a_b`。
fn refno_text(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("pe:")
        .trim_matches(|c| c == '⟨' || c == '⟩')
        .to_string()
}

fn row_to_leaf(row: &serde_json::Value, tube: bool) -> Option<LeafRow> {
    let key = json_string_any(row.get("key"));
    let refno = refno_text(&json_string_any(row.get("refno")));
    if refno.is_empty() {
        return None;
    }
    let noun = if tube {
        "TUBI".to_string()
    } else {
        json_string_any(row.get("noun")).trim().to_ascii_uppercase()
    };
    let world_trans = row.get("wt").cloned().filter(|v| v.is_object());
    let model_sesno = json_i64(row.get("model_sesno"));
    let mut insts = Vec::new();
    if tube {
        if let Some(hash) = row.get("geo_hash").and_then(json_str) {
            insts.push((hash, None));
        }
    } else if let Some(booled) = row.get("booled_id").and_then(json_str) {
        insts.push((booled, None));
    } else if let Some(list) = row.get("insts_flat").and_then(|v| v.as_array()) {
        for inst in list {
            let Some(hash) = inst.get("geo_hash").and_then(json_str) else {
                continue;
            };
            let transform = inst.get("transform").cloned().filter(|v| v.is_object());
            insts.push((hash, transform));
        }
    }
    let placement_fingerprint = placement_fingerprint(world_trans.as_ref(), &insts);
    Some(LeafRow {
        key,
        refno,
        noun,
        world_trans,
        insts,
        model_sesno,
        placement_fingerprint,
    })
}

/// 打包成 `anc` 数组里的那个整数（与 `model_memory_store::packed_refno` 同一口径）。
fn packed(refno: RefU64) -> i64 {
    refno.0 as i64
}

/// 一个构件（含全部后代）在模型面上的叶子行：`inst_relate` + `tubi_relate` 各一句 `anc CONTAINS`，
/// 旧数据没有 `anc` 时再按自身 id 补一行。
pub async fn fetch_leaf_rows(db: &Surreal<Any>, refno: RefU64) -> Result<Vec<LeafRow>> {
    let packed = packed(refno);
    let self_key = refno.to_string();
    let sql = format!(
        "SELECT record::id(id) AS key, type::string(in) AS refno, generic AS noun, \
                world_trans.d AS wt, insts_flat, booled_id, model_sesno \
         FROM inst_relate WHERE anc CONTAINS {packed} AND model_sesno != NONE;\n\
         SELECT type::string(id) AS key, type::string(in) AS refno, record::id(out) AS geo_hash, \
                world_trans.d AS wt, model_sesno \
         FROM tubi_relate WHERE anc CONTAINS {packed} AND model_sesno != NONE;\n\
         SELECT record::id(id) AS key, type::string(in) AS refno, generic AS noun, \
                world_trans.d AS wt, insts_flat, booled_id, model_sesno \
         FROM type::thing('inst_relate', '{self_key}');"
    );
    let mut response = db
        .query(sql)
        .await
        .with_context(|| format!("查询 {refno} 的模型面叶子行失败"))?;
    let insts: Vec<serde_json::Value> = response.take(0).context("解析 inst_relate 叶子行失败")?;
    let tubes: Vec<serde_json::Value> = response.take(1).context("解析 tubi_relate 叶子行失败")?;
    let own: Vec<serde_json::Value> = response.take(2).context("解析自身 inst_relate 行失败")?;

    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for (value, tube) in insts
        .iter()
        .map(|v| (v, false))
        .chain(tubes.iter().map(|v| (v, true)))
        .chain(own.iter().map(|v| (v, false)))
    {
        let Some(row) = row_to_leaf(value, tube) else {
            continue;
        };
        if row.insts.is_empty() {
            continue;
        }
        if seen.insert(leaf_identity(&row)) {
            rows.push(row);
        }
    }
    Ok(rows)
}

/// 一片叶子行的身份：有 record id 用 record id，旧数据没有时退到「refno + 首个网格键」。
/// `fetch_leaf_rows` 去重与两侧重合判定用同一把尺。
fn leaf_identity(row: &LeafRow) -> String {
    if row.key.is_empty() {
        format!("{}:{}", row.refno, row.insts[0].0)
    } else {
        row.key.clone()
    }
}

/// 两侧叶子行有重合时的处置记录（进 warnings / debug）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedLeafReport {
    /// 重合叶子从哪一侧剔掉了：祖先那一侧。
    pub trimmed_side: TrimmedSide,
    /// 剔掉的叶子数。
    pub removed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimmedSide {
    Source,
    Target,
}

impl TrimmedSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Target => "target",
        }
    }
}

/// 两侧叶子都按 `anc CONTAINS` 取，源若是目标的后代（门框 FIXING × 它所在的 WALL），目标集合会含源
/// 自身的行，自对必然回 0 / intersects、把真值盖掉；反过来（源是 owner、目标是它名下的一件）同理。
/// 处置：重合的叶子从**祖先那一侧**剔掉——问「门框到墙」得到的是门框到墙其余部分的距离，问「BRAN 到
/// 自己的弯头」得到的是 BRAN 其余部分到弯头的距离。源全部落在目标里 → 剔目标；目标全部落在源里 →
/// 剔源；两个都不成立的部分重合按 `anc` 的语义不该出现，一律当「源在目标里」剔目标。没有重合原样返回。
pub fn split_shared_leaves(
    source_rows: Vec<LeafRow>,
    target_rows: Vec<LeafRow>,
) -> (Vec<LeafRow>, Vec<LeafRow>, Option<SharedLeafReport>) {
    let source_ids: HashSet<String> = source_rows.iter().map(leaf_identity).collect();
    let target_ids: HashSet<String> = target_rows.iter().map(leaf_identity).collect();
    let shared: HashSet<String> = source_ids.intersection(&target_ids).cloned().collect();
    if shared.is_empty() {
        return (source_rows, target_rows, None);
    }
    let target_within_source =
        target_ids.is_subset(&source_ids) && !source_ids.is_subset(&target_ids);
    let trimmed_side = if target_within_source {
        TrimmedSide::Source
    } else {
        TrimmedSide::Target
    };
    let removed = shared.len();
    let keep = |row: &LeafRow| !shared.contains(&leaf_identity(row));
    let (source_rows, target_rows) = match trimmed_side {
        TrimmedSide::Source => (source_rows.into_iter().filter(keep).collect(), target_rows),
        TrimmedSide::Target => (source_rows, target_rows.into_iter().filter(keep).collect()),
    };
    (
        source_rows,
        target_rows,
        Some(SharedLeafReport {
            trimmed_side,
            removed,
        }),
    )
}

/// 剔除重合叶子那一下写进响应 `warnings` 的那句（`code: 说明` 形状，与其它 warning 同）。
pub fn shared_leaf_warning(report: SharedLeafReport) -> String {
    match report.trimmed_side {
        TrimmedSide::Target => format!(
            "source_within_target: 源是目标的一部分（目标 {} 片叶子与源重合，已从目标侧剔除），结果是源到目标其余部分的距离",
            report.removed
        ),
        TrimmedSide::Source => format!(
            "target_within_source: 目标是源的一部分（源 {} 片叶子与目标重合，已从源侧剔除），结果是源其余部分到目标的距离",
            report.removed
        ),
    }
}

fn f_at(v: &serde_json::Value, idx: usize) -> f32 {
    v.get(idx).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32
}

/// `{translation:[3], rotation:[x,y,z,w], scale:[3]}` → `Mat4`；缺 `scale` 当 1，缺整个对象当单位阵。
fn mat_from_trans(t: Option<&serde_json::Value>) -> Mat4 {
    let Some(t) = t else { return Mat4::IDENTITY };
    let tr = t.get("translation").cloned().unwrap_or_default();
    let ro = t.get("rotation").cloned().unwrap_or_default();
    let sc = t.get("scale").cloned().unwrap_or_default();
    let translation = Vec3::new(f_at(&tr, 0), f_at(&tr, 1), f_at(&tr, 2));
    let rotation = if ro.is_array() {
        Quat::from_xyzw(f_at(&ro, 0), f_at(&ro, 1), f_at(&ro, 2), f_at(&ro, 3)).normalize()
    } else {
        Quat::IDENTITY
    };
    let scale = if sc.is_array() {
        Vec3::new(f_at(&sc, 0), f_at(&sc, 1), f_at(&sc, 2))
    } else {
        Vec3::ONE
    };
    Mat4::from_scale_rotation_translation(scale, rotation, translation)
}

struct EvictGuard<'a>(&'a AtomicBool);

impl Drop for EvictGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct BoundedLruCache<K, V> {
    map: DashMap<K, (V, AtomicU64)>,
    cap: usize,
    tick: AtomicU64,
    evicting: AtomicBool,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl<K, V> BoundedLruCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    fn new(cap: usize) -> Self {
        Self {
            map: DashMap::new(),
            cap: cap.max(1),
            tick: AtomicU64::new(1),
            evicting: AtomicBool::new(false),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if let Some(entry) = self.map.get(key) {
            let stamp = self.tick.fetch_add(1, Ordering::Relaxed);
            entry.value().1.store(stamp, Ordering::Relaxed);
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(entry.value().0.clone());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn insert(&self, key: K, value: V) {
        let stamp = self.tick.fetch_add(1, Ordering::Relaxed);
        if self.map.len() >= self.cap
            && !self.map.contains_key(&key)
            && self
                .evicting
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            let _guard = EvictGuard(&self.evicting);
            self.evict_oldest();
        }
        self.map.insert(key, (value, AtomicU64::new(stamp)));
    }

    fn evict_oldest(&self) {
        let len = self.map.len();
        if len < self.cap {
            return;
        }
        let retain = self.cap.saturating_sub((self.cap / 4).max(1));
        let mut entries: Vec<(K, u64)> = self
            .map
            .iter()
            .map(|r| (r.key().clone(), r.value().1.load(Ordering::Relaxed)))
            .collect();
        let target_evict = entries.len().saturating_sub(retain);
        if target_evict == 0 {
            return;
        }
        if target_evict < entries.len() {
            entries.select_nth_unstable_by_key(target_evict, |&(_, stamp)| stamp);
        }
        let mut removed = 0u64;
        for (k, _) in entries.into_iter().take(target_evict) {
            if self.map.remove(&k).is_some() {
                removed += 1;
            }
        }
        self.evictions.fetch_add(removed, Ordering::Relaxed);
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn stats(&self) -> (u64, u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            self.evictions.load(Ordering::Relaxed),
        )
    }
}

static UNIT_MESHES: Lazy<BoundedLruCache<String, Arc<PlantMesh>>> =
    Lazy::new(|| BoundedLruCache::new(UNIT_MESH_CACHE_CAP));
/// 键 = (叶子行 key, model_sesno, 摆放指纹)。见 [`LeafRow::placement_fingerprint`]。
static LEAF_MESHES: Lazy<BoundedLruCache<(String, i64, u64), Arc<TriMesh>>> =
    Lazy::new(|| BoundedLruCache::new(LEAF_MESH_CACHE_CAP));

/// 世界网格缓存键：没有 `model_sesno`（老数据）或 key 为空的行不进缓存。
fn leaf_cache_key(row: &LeafRow) -> Option<(String, i64, u64)> {
    if row.key.is_empty() {
        return None;
    }
    row.model_sesno
        .map(|sesno| (row.key.clone(), sesno, row.placement_fingerprint))
}

fn load_unit_mesh(meshes_dir: &Path, geo_hash: &str) -> Result<Arc<PlantMesh>> {
    if let Some(hit) = UNIT_MESHES.get(geo_hash) {
        return Ok(hit);
    }
    let path: PathBuf = meshes_dir.join(format!("{geo_hash}.mesh"));
    let mesh = PlantMesh::des_mesh_file(&path)
        .with_context(|| format!("读取网格 {} 失败", path.display()))?;
    let mesh = Arc::new(mesh);
    UNIT_MESHES.insert(geo_hash.to_string(), mesh.clone());
    Ok(mesh)
}

/// 把一行叶子拼成世界 mm 的 `TriMesh`：每个实例 = 单位网格 × (world_trans × 本地变换)。
fn build_leaf_mesh(
    row: &LeafRow,
    meshes_dir: &Path,
    warnings: &mut Vec<String>,
) -> Option<Arc<TriMesh>> {
    let cache_key = leaf_cache_key(row);
    if let Some(key) = cache_key.as_ref()
        && let Some(hit) = LEAF_MESHES.get(key)
    {
        return Some(hit);
    }
    let world = mat_from_trans(row.world_trans.as_ref());
    let mut verts: Vec<Point<Real>> = Vec::new();
    let mut idx: Vec<[u32; 3]> = Vec::new();
    for (geo_hash, local) in &row.insts {
        let unit = match load_unit_mesh(meshes_dir, geo_hash) {
            Ok(mesh) => mesh,
            Err(error) => {
                warnings.push(format!(
                    "叶子 {} 的网格 {geo_hash} 读不到，已跳过: {error:#}",
                    row.refno
                ));
                continue;
            }
        };
        if unit.indices.len() < 3 || unit.vertices.is_empty() {
            continue;
        }
        let matrix = world * mat_from_trans(local.as_ref());
        let base = verts.len() as u32;
        verts.extend(unit.vertices.iter().map(|v| {
            let w = matrix.transform_point3(*v);
            Point::new(w.x, w.y, w.z)
        }));
        idx.extend(
            unit.indices
                .chunks_exact(3)
                .map(|tri| [base + tri[0], base + tri[1], base + tri[2]]),
        );
    }
    if idx.is_empty() || verts.len() < 3 {
        return None;
    }
    let mesh = Arc::new(TriMesh::with_flags(verts, idx, TriMeshFlags::empty()));
    if let Some(key) = cache_key {
        LEAF_MESHES.insert(key, mesh.clone());
    }
    Some(mesh)
}

/// 叶子行 → 叶子网格（同步、会读盘；调用方放进 `spawn_blocking`）。
pub fn build_leaf_meshes(
    rows: &[LeafRow],
    meshes_dir: &Path,
    warnings: &mut Vec<String>,
) -> Vec<LeafMesh> {
    rows.iter()
        .filter_map(|row| {
            let mesh = build_leaf_mesh(row, meshes_dir, warnings)?;
            Some(LeafMesh {
                refno: row.refno.replace('_', "/"),
                key: row.key.clone(),
                noun: row.noun.clone(),
                mesh,
                model_sesno: row.model_sesno,
            })
        })
        .collect()
}

// ───────────────────────────── 响应 ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PointJson {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl From<Point<Real>> for PointJson {
    fn from(p: Point<Real>) -> Self {
        Self {
            x: p.x,
            y: p.y,
            z: p.z,
        }
    }
}

impl From<Vector<Real>> for PointJson {
    fn from(v: Vector<Real>) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DeltaJson {
    pub dx: f32,
    pub dy: f32,
    pub dz: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct EndpointJson {
    /// `a/b`
    pub refno: String,
    pub noun: String,
    pub leaf_count: usize,
    pub triangle_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FaceJson {
    pub kind: FaceKind,
    pub normal: PointJson,
    pub confidence: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct PerpendicularJson {
    pub distance_mm: f32,
    pub from: PointJson,
    pub to: PointJson,
    /// `ray` 沿面法向打到 / `contact` 贴合 / `edge` 棱上最近点连线（见 [`Perpendicular::method`]）。
    pub method: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResultJson {
    pub distance_mm: f32,
    pub intersects: bool,
    pub source_point: PointJson,
    pub target_point: PointJson,
    /// `target_point − source_point`，dx / dy / dz 即 E / N / U。
    pub vector: DeltaJson,
    pub source_leaf_refno: String,
    pub target_leaf_refno: String,
    pub target_leaf_noun: String,
    pub target_face: Option<FaceJson>,
    pub perpendicular: Option<PerpendicularJson>,
    /// `true` = `vertical=1` 请求口径：两端点同 XY、按 Z 区间净距，`witness` 为
    /// `vertical-ray` / `vertical-ray-miss`（目标落空按合盒标高兜底）/ `vertical-aabb`（源也落空按双侧合盒兜底）。
    pub vertical: bool,
    pub witness: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelJson {
    pub source_sesno: Option<i64>,
    pub target_sesno: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimingJson {
    pub load: u128,
    pub query: u128,
    pub total: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct LeafDebugJson {
    pub refno: String,
    pub key: String,
    pub noun: String,
    pub triangles: usize,
    pub model_sesno: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugJson {
    pub pairs_total: usize,
    pub pairs_evaluated: usize,
    pub pairs_pruned: usize,
    pub source_leaves: Vec<LeafDebugJson>,
    pub target_leaves: Vec<LeafDebugJson>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SurfaceClearanceResponse {
    /// 恒为 `true`：失败走 HTTP 状态码 + `ApiError`，不在 200 里报错。
    pub success: bool,
    pub unit: &'static str,
    pub method: &'static str,
    pub accuracy_class: &'static str,
    pub error_bound_mm: f32,
    pub target_kind: &'static str,
    pub source: EndpointJson,
    pub target: EndpointJson,
    /// `None` = `max_distance_mm` 内没有结果（warnings 里有 `beyond_max_distance`）。
    pub result: Option<ResultJson>,
    pub model: ModelJson,
    pub timing_ms: TimingJson,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<DebugJson>,
}

#[derive(Debug)]
pub enum SurfaceClearanceError {
    /// 任一侧没有模型面行 / 网格文件：404。
    NoModelMesh {
        refno: String,
        detail: String,
    },
    /// `target_kind=wall` 而目标不在墙族：422。
    TargetNotWall {
        refno: String,
        noun: String,
    },
    /// 两侧在模型面上是同一批叶子（剔除重合叶子后祖先那一侧空了，如目标名下只有源这一片几何）：422。
    SharedLeavesOnly {
        source: String,
        target: String,
        trimmed_side: TrimmedSide,
    },
    Other(anyhow::Error),
}

impl From<anyhow::Error> for SurfaceClearanceError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

fn leaf_debug(leaves: &[LeafMesh]) -> Vec<LeafDebugJson> {
    leaves
        .iter()
        .map(|leaf| LeafDebugJson {
            refno: leaf.refno.clone(),
            key: leaf.key.clone(),
            noun: leaf.noun.clone(),
            triangles: leaf.triangle_count(),
            model_sesno: leaf.model_sesno,
        })
        .collect()
}

fn endpoint_json(refno: RefU64, noun: &str, leaves: &[LeafMesh]) -> EndpointJson {
    EndpointJson {
        refno: refno.to_string().replace('_', "/"),
        noun: noun.to_string(),
        leaf_count: leaves.len(),
        triangle_count: leaves.iter().map(LeafMesh::triangle_count).sum(),
    }
}

fn max_sesno(leaves: &[LeafMesh]) -> Option<i64> {
    leaves.iter().filter_map(|leaf| leaf.model_sesno).max()
}

/// 端到端：取两侧叶子行 → 拼网格 → 精算 → 组响应。`nouns` 是 handler 从属性面读到的两个 TYPE
/// （读不到给空串，这里再用叶子行上的 `generic` 兜底）。
pub async fn run(
    db: &Surreal<Any>,
    meshes_dir: PathBuf,
    params: &SurfaceClearanceParams,
    nouns: (String, String),
) -> Result<SurfaceClearanceResponse, SurfaceClearanceError> {
    let started = Instant::now();
    let source_rows = fetch_leaf_rows(db, params.source).await?;
    let target_rows = fetch_leaf_rows(db, params.target).await?;
    let own_noun = |rows: &[LeafRow], refno: RefU64, fallback: String| -> String {
        if !fallback.trim().is_empty() {
            return fallback.trim().to_ascii_uppercase();
        }
        let key = refno.to_string();
        rows.iter()
            .find(|row| row.refno == key)
            .map(|row| row.noun.clone())
            .unwrap_or_default()
    };
    let source_noun = own_noun(&source_rows, params.source, nouns.0);
    let mut target_noun = own_noun(&target_rows, params.target, nouns.1);
    let mut pre_warnings = Vec::new();
    if params.target_kind == TargetKind::Wall && !is_wall_noun(&target_noun) {
        // owner（CWALL）自己没有几何行，属性面又答不出 TYPE 时：名下叶子全是墙族就当墙收下。
        let leaves_all_walls =
            !target_rows.is_empty() && target_rows.iter().all(|row| is_wall_noun(&row.noun));
        if target_noun.is_empty() && leaves_all_walls {
            target_noun = "CWALL".to_string();
            pre_warnings.push(
                "目标 TYPE 读不到，按名下叶子全为墙族（WALL / PANE / GWALL / STWALL）当 CWALL 收下"
                    .to_string(),
            );
        } else {
            return Err(SurfaceClearanceError::TargetNotWall {
                refno: params.target.to_string().replace('_', "/"),
                noun: target_noun,
            });
        }
    }
    if source_rows.is_empty() {
        return Err(SurfaceClearanceError::NoModelMesh {
            refno: params.source.to_string().replace('_', "/"),
            detail: "没有模型面行（inst_relate / tubi_relate 里 anc 不含它，或 model_sesno 为空）"
                .to_string(),
        });
    }
    if target_rows.is_empty() {
        return Err(SurfaceClearanceError::NoModelMesh {
            refno: params.target.to_string().replace('_', "/"),
            detail: "没有模型面行（inst_relate / tubi_relate 里 anc 不含它，或 model_sesno 为空）"
                .to_string(),
        });
    }
    // 源是目标的后代（或反过来）时两侧叶子有重合：自对必回 0，先从祖先那一侧剔掉（见 split_shared_leaves）。
    let (source_rows, target_rows, shared) = split_shared_leaves(source_rows, target_rows);
    if let Some(report) = shared {
        pre_warnings.push(shared_leaf_warning(report));
        if source_rows.is_empty() || target_rows.is_empty() {
            return Err(SurfaceClearanceError::SharedLeavesOnly {
                source: params.source.to_string().replace('_', "/"),
                target: params.target.to_string().replace('_', "/"),
                trimmed_side: report.trimmed_side,
            });
        }
    }

    let opts = SurfaceClearanceOptions {
        perpendicular: params.perpendicular,
        max_distance: params.max_distance_mm,
    };
    let debug = params.debug;
    let vertical = params.vertical;
    let (source_refno, target_refno) = (params.source, params.target);
    let computed = tokio::task::spawn_blocking(move || {
        let mut warnings = Vec::new();
        let load_started = Instant::now();
        let source = build_leaf_meshes(&source_rows, &meshes_dir, &mut warnings);
        let target = build_leaf_meshes(&target_rows, &meshes_dir, &mut warnings);
        let load_ms = load_started.elapsed().as_millis();
        if source.is_empty() {
            return Err(SurfaceClearanceError::NoModelMesh {
                refno: source_refno.to_string().replace('_', "/"),
                detail: format!(
                    "{} 行叶子一个网格文件都读不到: {}",
                    source_rows.len(),
                    warnings.join("; ")
                ),
            });
        }
        if target.is_empty() {
            return Err(SurfaceClearanceError::NoModelMesh {
                refno: target_refno.to_string().replace('_', "/"),
                detail: format!(
                    "{} 行叶子一个网格文件都读不到: {}",
                    target_rows.len(),
                    warnings.join("; ")
                ),
            });
        }
        let query_started = Instant::now();
        let outcome = if vertical {
            surface_clearance_vertical(&source, &target, opts)
        } else {
            surface_clearance(&source, &target, opts)
        };
        let query_ms = query_started.elapsed().as_millis();
        warnings.extend(outcome.warnings);
        Ok((
            source,
            target,
            outcome.hit,
            outcome.stats,
            warnings,
            load_ms,
            query_ms,
        ))
    })
    .await
    .map_err(|join| anyhow::anyhow!("surface-clearance 计算任务异常结束: {join}"))??;
    let (source, target, hit, stats, computed_warnings, load_ms, query_ms) = computed;
    let mut warnings = pre_warnings;
    warnings.extend(computed_warnings);

    let source_sesno = max_sesno(&source);
    let target_sesno = max_sesno(&target);
    // 会话号只在同一个库里可比；跨库（dbnum 不同）各有各的计数，不同不算异常。
    if params.source.get_0() == params.target.get_0() {
        if let (Some(a), Some(b)) = (source_sesno, target_sesno) {
            if a != b {
                warnings.push(format!(
                    "两侧模型会话不同（源 {a} / 目标 {b}），结果按各自最新的一版算"
                ));
            }
        }
    }
    let result = match hit {
        Some(hit) => {
            let vector = hit.target_point - hit.source_point;
            Some(ResultJson {
                distance_mm: hit.distance,
                intersects: hit.intersects,
                source_point: hit.source_point.into(),
                target_point: hit.target_point.into(),
                vector: DeltaJson {
                    dx: vector.x,
                    dy: vector.y,
                    dz: vector.z,
                },
                source_leaf_refno: source[hit.source_leaf].refno.clone(),
                target_leaf_refno: target[hit.target_leaf].refno.clone(),
                target_leaf_noun: target[hit.target_leaf].noun.clone(),
                target_face: hit.target_face.map(|face| FaceJson {
                    kind: face.kind,
                    normal: face.normal.into(),
                    confidence: face.confidence,
                }),
                perpendicular: hit.perpendicular.map(|perp| PerpendicularJson {
                    distance_mm: perp.distance,
                    from: perp.from.into(),
                    to: perp.to.into(),
                    method: perp.method,
                }),
                vertical: params.vertical,
                witness: hit.witness,
            })
        }
        None => {
            if !warnings.iter().any(|w| w.starts_with("beyond_max_distance:")) {
                warnings.push(format!(
                    "beyond_max_distance: {} mm 内两侧网格没有靠近到一起",
                    params.max_distance_mm
                ));
            }
            None
        }
    };
    Ok(SurfaceClearanceResponse {
        success: true,
        unit: UNIT,
        method: METHOD,
        accuracy_class: ACCURACY_EXACT_SURFACE,
        error_bound_mm: ERROR_BOUND_MM,
        target_kind: params.target_kind.as_str(),
        source: endpoint_json(params.source, &source_noun, &source),
        target: endpoint_json(params.target, &target_noun, &target),
        result,
        model: ModelJson {
            source_sesno,
            target_sesno,
        },
        timing_ms: TimingJson {
            load: load_ms,
            query: query_ms,
            total: started.elapsed().as_millis(),
        },
        warnings,
        debug: debug.then(|| DebugJson {
            pairs_total: stats.total,
            pairs_evaluated: stats.evaluated,
            pairs_pruned: stats.pruned,
            source_leaves: leaf_debug(&source),
            target_leaves: leaf_debug(&target),
        }),
    })
}

pub const METHOD_POINT_TO_SURFACE: &str = "point_to_surface";

#[derive(Debug, Clone, Serialize)]
pub struct PointSurfaceResultJson {
    pub distance_mm: f32,
    pub target_point: PointJson,
    /// `target_point − query_point`。
    pub vector: DeltaJson,
    /// 单位法向，指向查询点；取不到为 `null`。
    pub normal: Option<PointJson>,
    /// `face` / `edge`（见 [`PointSurfaceHit::feature`]）。
    pub feature: &'static str,
    pub target_leaf_refno: String,
    pub target_leaf_noun: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PointToSurfaceResponse {
    pub success: bool,
    pub unit: &'static str,
    pub method: &'static str,
    pub accuracy_class: &'static str,
    pub error_bound_mm: f32,
    pub query_point: PointJson,
    pub target: EndpointJson,
    /// `None` = `max_distance_mm` 内没有面（warnings 里有 `beyond_max_distance`）。
    pub result: Option<PointSurfaceResultJson>,
    /// 只有目标侧：`source_sesno` 恒为 `null`（查询点不属于任何模型）。
    pub model: ModelJson,
    pub timing_ms: TimingJson,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<Vec<LeafDebugJson>>,
}

/// 把点到面的命中组成响应体（纯函数，便于单测）。
pub fn point_to_surface_response(
    params: &PointToSurfaceParams,
    target_noun: &str,
    target: &[LeafMesh],
    hit: Option<PointSurfaceHit>,
    mut warnings: Vec<String>,
    timing_ms: TimingJson,
) -> PointToSurfaceResponse {
    let query = Point::new(params.point[0], params.point[1], params.point[2]);
    let result = match hit {
        Some(hit) => {
            let vector = hit.target_point - query;
            Some(PointSurfaceResultJson {
                distance_mm: hit.distance,
                target_point: hit.target_point.into(),
                vector: DeltaJson {
                    dx: vector.x,
                    dy: vector.y,
                    dz: vector.z,
                },
                normal: hit.normal.map(Into::into),
                feature: hit.feature,
                target_leaf_refno: target[hit.target_leaf].refno.clone(),
                target_leaf_noun: target[hit.target_leaf].noun.clone(),
            })
        }
        None => {
            warnings.push(format!(
                "beyond_max_distance: {} mm 内目标网格没有面",
                params.max_distance_mm
            ));
            None
        }
    };
    PointToSurfaceResponse {
        success: true,
        unit: UNIT,
        method: METHOD_POINT_TO_SURFACE,
        accuracy_class: ACCURACY_EXACT_SURFACE,
        error_bound_mm: ERROR_BOUND_MM,
        query_point: query.into(),
        target: endpoint_json(params.target, target_noun, target),
        result,
        model: ModelJson {
            source_sesno: None,
            target_sesno: max_sesno(target),
        },
        timing_ms,
        warnings,
        debug: params.debug.then(|| leaf_debug(target)),
    }
}

/// 端到端：取目标叶子行 → 拼网格 → 点到面 → 组响应。目标不限墙族。
pub async fn run_point_to_surface(
    db: &Surreal<Any>,
    meshes_dir: PathBuf,
    params: &PointToSurfaceParams,
    noun: String,
) -> Result<PointToSurfaceResponse, SurfaceClearanceError> {
    let started = Instant::now();
    let rows = fetch_leaf_rows(db, params.target).await?;
    let key = params.target.to_string();
    let target_noun = if noun.trim().is_empty() {
        rows.iter()
            .find(|row| row.refno == key)
            .map(|row| row.noun.clone())
            .unwrap_or_default()
    } else {
        noun.trim().to_ascii_uppercase()
    };
    if rows.is_empty() {
        return Err(SurfaceClearanceError::NoModelMesh {
            refno: params.target.to_string().replace('_', "/"),
            detail: "没有模型面行（inst_relate / tubi_relate 里 anc 不含它，或 model_sesno 为空）"
                .to_string(),
        });
    }
    let target_refno = params.target;
    let point = Point::new(params.point[0], params.point[1], params.point[2]);
    let max_distance = params.max_distance_mm;
    let (target, hit, warnings, load_ms, query_ms) = tokio::task::spawn_blocking(move || {
        let mut warnings = Vec::new();
        let load_started = Instant::now();
        let target = build_leaf_meshes(&rows, &meshes_dir, &mut warnings);
        let load_ms = load_started.elapsed().as_millis();
        if target.is_empty() {
            return Err(SurfaceClearanceError::NoModelMesh {
                refno: target_refno.to_string().replace('_', "/"),
                detail: format!(
                    "{} 行叶子一个网格文件都读不到: {}",
                    rows.len(),
                    warnings.join("; ")
                ),
            });
        }
        let query_started = Instant::now();
        let hit = point_to_surface(point, &target, max_distance);
        Ok((
            target,
            hit,
            warnings,
            load_ms,
            query_started.elapsed().as_millis(),
        ))
    })
    .await
    .map_err(|join| anyhow::anyhow!("point-to-surface 计算任务异常结束: {join}"))??;
    let timing_ms = TimingJson {
        load: load_ms,
        query: query_ms,
        total: started.elapsed().as_millis(),
    };
    Ok(point_to_surface_response(
        params,
        &target_noun,
        &target,
        hit,
        warnings,
        timing_ms,
    ))
}

/// 供 handler 复用的 debug 视图（`HashMap` 只是为了不把 `dashmap` 类型漏到 handler 层）。
pub fn cache_sizes() -> HashMap<&'static str, usize> {
    HashMap::from([
        ("unit_meshes", UNIT_MESHES.len()),
        ("leaf_meshes", LEAF_MESHES.len()),
    ])
}

pub fn cache_stats() -> HashMap<&'static str, u64> {
    let (u_hits, u_misses, u_evictions) = UNIT_MESHES.stats();
    let (l_hits, l_misses, l_evictions) = LEAF_MESHES.stats();
    HashMap::from([
        ("unit_meshes", UNIT_MESHES.len() as u64),
        ("unit_hits", u_hits),
        ("unit_misses", u_misses),
        ("unit_evictions", u_evictions),
        ("leaf_meshes", LEAF_MESHES.len() as u64),
        ("leaf_hits", l_hits),
        ("leaf_misses", l_misses),
        ("leaf_evictions", l_evictions),
    ])
}

// ───────────────────────────── 单测：合成网格 ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(refno: &str, noun: &str, mesh: TriMesh) -> LeafMesh {
        LeafMesh {
            refno: refno.to_string(),
            key: refno.replace('/', "_"),
            noun: noun.to_string(),
            mesh: Arc::new(mesh),
            model_sesno: Some(1),
        }
    }

    /// 轴对齐盒，外法向朝外的 12 个三角。
    fn box_mesh(min: [f32; 3], max: [f32; 3]) -> TriMesh {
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
            [0, 3, 2], // -Z
            [4, 5, 6],
            [4, 6, 7], // +Z
            [0, 1, 5],
            [0, 5, 4], // -Y
            [2, 3, 7],
            [2, 7, 6], // +Y
            [1, 2, 6],
            [1, 6, 5], // +X
            [0, 4, 7],
            [0, 7, 3], // -X
        ];
        TriMesh::with_flags(verts, idx, TriMeshFlags::empty())
    }

    /// 环形扇区实体（弧墙）：内 / 外圆柱面 + 顶 / 底 + 两端盖，法向朝外。
    fn ring_sector_mesh(
        center: [f32; 2],
        r_in: f32,
        r_out: f32,
        z: [f32; 2],
        angle_deg: [f32; 2],
        segments: usize,
    ) -> TriMesh {
        let mut verts = Vec::new();
        let mut idx: Vec<[u32; 3]> = Vec::new();
        let step = (angle_deg[1] - angle_deg[0]).to_radians() / segments as f32;
        let a0 = angle_deg[0].to_radians();
        // 顶点布局：每个角度 k 有 4 个点：内下 内上 外下 外上。
        for k in 0..=segments {
            let a = a0 + step * k as f32;
            let (s, c) = a.sin_cos();
            for (r, zz) in [(r_in, z[0]), (r_in, z[1]), (r_out, z[0]), (r_out, z[1])] {
                verts.push(Point::new(center[0] + r * c, center[1] + r * s, zz));
            }
        }
        let v = |k: usize, which: usize| (k * 4 + which) as u32;
        for k in 0..segments {
            let (il0, il1, ol0, ol1) = (v(k, 0), v(k, 1), v(k, 2), v(k, 3));
            let (il0n, il1n, ol0n, ol1n) = (v(k + 1, 0), v(k + 1, 1), v(k + 1, 2), v(k + 1, 3));
            // 内圆柱面：外法向朝圆心（−r）；角度逆时针递增，(u × t) = −r。
            idx.push([il0, il1, il1n]);
            idx.push([il0, il1n, il0n]);
            // 外圆柱面：外法向朝外（+r）。
            idx.push([ol0, ol1n, ol1]);
            idx.push([ol0, ol0n, ol1n]);
            // 顶（+Z）：(r × t) = +Z。
            idx.push([il1, ol1, ol1n]);
            idx.push([il1, ol1n, il1n]);
            // 底（−Z）
            idx.push([il0, ol0n, ol0]);
            idx.push([il0, il0n, ol0n]);
        }
        // 端盖：起始角（法向朝 −tangent）与终止角。
        let (s0, s1) = (0usize, segments);
        idx.push([v(s0, 0), v(s0, 2), v(s0, 3)]);
        idx.push([v(s0, 0), v(s0, 3), v(s0, 1)]);
        idx.push([v(s1, 0), v(s1, 1), v(s1, 3)]);
        idx.push([v(s1, 0), v(s1, 3), v(s1, 2)]);
        TriMesh::with_flags(verts, idx, TriMeshFlags::empty())
    }

    /// `box_mesh` 再绕过 `pivot`（xy）的竖轴转 `yaw_deg`——顶点坐标不再是整数，世界量级下 f32 会有残差，
    /// 复现 live 里转了 30° 的 PANE 板。
    fn yawed_box_mesh(min: [f32; 3], max: [f32; 3], pivot: [f32; 2], yaw_deg: f32) -> TriMesh {
        let base = box_mesh(min, max);
        let (s, c) = yaw_deg.to_radians().sin_cos();
        let verts = base
            .vertices()
            .iter()
            .map(|v| {
                let (dx, dy) = (v.x - pivot[0], v.y - pivot[1]);
                Point::new(pivot[0] + dx * c - dy * s, pivot[1] + dx * s + dy * c, v.z)
            })
            .collect();
        TriMesh::with_flags(verts, base.indices().to_vec(), TriMeshFlags::empty())
    }

    /// 直墙盒 `[min, max]` 沿 X（厚度方向）开一个矩形通孔 `y ∈ hole_y, z ∈ hole_z`——手搭的「布尔后」
    /// 墙网格：外皮 8 点 + 两张开孔面上各 4 个孔角；±Y / ±Z 外面各 2 三角，−X / +X 开孔面各按
    /// 「外角连最近孔角」切成四条梯形 8 三角，四片洞壁各 2 三角，共 32 三角。法向一律朝实体外
    /// （洞壁的外法向朝洞里）。
    fn box_with_hole_mesh(
        min: [f32; 3],
        max: [f32; 3],
        hole_y: [f32; 2],
        hole_z: [f32; 2],
    ) -> TriMesh {
        let (x0, x1) = (min[0], max[0]);
        let (y0, y1) = (min[1], max[1]);
        let (z0, z1) = (min[2], max[2]);
        let (hy0, hy1) = (hole_y[0], hole_y[1]);
        let (hz0, hz1) = (hole_z[0], hole_z[1]);
        assert!(y0 < hy0 && hy0 < hy1 && hy1 < y1 && z0 < hz0 && hz0 < hz1 && hz1 < z1);
        let verts = vec![
            // 0–7：外皮，与 box_mesh 同序。
            Point::new(x0, y0, z0),
            Point::new(x1, y0, z0),
            Point::new(x1, y1, z0),
            Point::new(x0, y1, z0),
            Point::new(x0, y0, z1),
            Point::new(x1, y0, z1),
            Point::new(x1, y1, z1),
            Point::new(x0, y1, z1),
            // 8–11：−X 面上的孔角（y 小 z 小、y 大 z 小、y 大 z 大、y 小 z 大）。
            Point::new(x0, hy0, hz0),
            Point::new(x0, hy1, hz0),
            Point::new(x0, hy1, hz1),
            Point::new(x0, hy0, hz1),
            // 12–15：+X 面上的孔角，同序。
            Point::new(x1, hy0, hz0),
            Point::new(x1, hy1, hz0),
            Point::new(x1, hy1, hz1),
            Point::new(x1, hy0, hz1),
        ];
        // −Z / +Z / −Y / +Y 四个没开孔的外面，与 box_mesh 相同。
        let mut idx: Vec<[u32; 3]> = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
        ];
        let mut quad = |a: u32, b: u32, c: u32, d: u32| {
            idx.push([a, b, c]);
            idx.push([a, c, d]);
        };
        // −X 开孔面（法向 −X）：孔下 / 孔上 / y 小侧 / y 大侧四条梯形。
        quad(0, 8, 9, 3);
        quad(4, 7, 10, 11);
        quad(0, 4, 11, 8);
        quad(3, 9, 10, 7);
        // +X 开孔面（法向 +X）：同四条，绕向反过来。
        quad(1, 2, 13, 12);
        quad(5, 15, 14, 6);
        quad(1, 12, 15, 5);
        quad(2, 6, 14, 13);
        // 四片洞壁，外法向朝洞里：洞底 +Z、洞顶 −Z、y 小侧 +Y、y 大侧 −Y。
        quad(8, 12, 13, 9);
        quad(11, 10, 14, 15);
        quad(8, 11, 15, 12);
        quad(9, 13, 14, 10);
        TriMesh::with_flags(verts, idx, TriMeshFlags::empty())
    }

    /// 两片网格拼成一片叶子（顶点直接接上、索引偏移），拼接处不缝合——只用来搭台阶墙这类非凸形状。
    fn merged_mesh(a: TriMesh, b: TriMesh) -> TriMesh {
        let mut verts = a.vertices().to_vec();
        let offset = verts.len() as u32;
        verts.extend_from_slice(b.vertices());
        let mut idx = a.indices().to_vec();
        idx.extend(
            b.indices()
                .iter()
                .map(|t| [t[0] + offset, t[1] + offset, t[2] + offset]),
        );
        TriMesh::with_flags(verts, idx, TriMeshFlags::empty())
    }

    fn opts() -> SurfaceClearanceOptions {
        SurfaceClearanceOptions {
            perpendicular: true,
            max_distance: DEFAULT_MAX_DISTANCE_MM,
        }
    }

    fn approx(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn g1_box_facing_straight_wall_gives_gap_side_and_perpendicular() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([500.0, 1000.0, 500.0], [900.0, 1400.0, 900.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.distance, 300.0, 1e-3),
            "distance {}",
            hit.distance
        );
        assert!(!hit.intersects);
        assert!(approx(hit.source_point.x, 500.0, 1e-3) && approx(hit.target_point.x, 200.0, 1e-3));
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Side, "{face:?}");
        assert!(
            face.normal.x > 0.99,
            "normal should point +X toward the source: {:?}",
            face.normal
        );
        let perp = hit.perpendicular.expect("perpendicular");
        assert!(approx(perp.distance, 300.0, 1e-2), "perp {}", perp.distance);
        assert_eq!(perp.method, "ray");
        assert!(approx(perp.to.x, 200.0, 1e-2));
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    #[test]
    fn g2_box_beyond_wall_end_hits_edge_without_perpendicular() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        // 在墙端（y=5000）之外、斜着靠近：最近点是墙的竖棱 (200, 5000, z)。
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([500.0, 5400.0, 500.0], [900.0, 5800.0, 900.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.distance, 500.0, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(
            approx(hit.target_point.x, 200.0, 1e-2) && approx(hit.target_point.y, 5000.0, 1e-2)
        );
        // 竖棱上两面共点：hit_candidates 先选法向更贴合「指向源侧」方向的那面——源在 (0.6, 0.8, 0) 方向，
        // 端面（+Y）胜出读 end（不是主面，不打垂距、无 warning）。
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::End, "{face:?}");
        assert!(
            hit.perpendicular.is_none(),
            "no face here is perpendicular to the closest line"
        );
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// 共棱上先选中的是主面、但垂距射线落空时，退回那条棱上的非主面读法（2026-09-18 口径）：
    /// 源在 (0.95, 0.32, 0) 方向 → 侧面（+X）贴合度高先被选中，可从源点沿 −X 打回去落在墙端之外（y 5100 > 5000）
    /// → 落空（连线偏离法向 18°，也过不了 3a）→ 改读同一条竖棱上的 `end`，无 warning。
    #[test]
    fn edge_hit_falls_back_to_end_when_the_side_ray_misses() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([500.0, 5100.0, 500.0], [900.0, 5500.0, 900.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.target_point.x, 200.0, 1e-2) && approx(hit.target_point.y, 5000.0, 1e-2),
            "{:?}",
            hit.target_point
        );
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::End, "{face:?}");
        assert!(face.normal.y > 0.99, "{:?}", face.normal);
        assert!(hit.perpendicular.is_none());
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// 贴合（2026-09-18 口径）：距离在垂距容差（max(1%, 0.05 mm)）内就不打射线——垂距 = 距离本身、
    /// 垂足 = 目标侧最近点，无 warning。live 里型钢坐在 PANE 板上的 0 mm 对就是这种；这里用离墙面
    /// 0.02 mm 的盒复现（正好贴着的两片三角 parry 可能直接判相交，那是 G4 的事）。
    #[test]
    fn touching_component_gets_a_zero_length_perpendicular_without_a_ray() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "BOX",
            box_mesh([200.02, 1000.0, 500.0], [600.0, 1400.0, 900.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(!hit.intersects, "{hit:?}");
        assert!(hit.distance <= 0.05, "distance {}", hit.distance);
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Side, "{face:?}");
        let perp = hit.perpendicular.expect("贴合也该有垂距");
        assert_eq!(perp.distance, hit.distance);
        assert_eq!(perp.method, "contact");
        assert!((perp.to - hit.target_point).norm() < 1e-6, "{:?}", perp.to);
        assert!(
            (perp.from - hit.source_point).norm() < 1e-6,
            "{:?}",
            perp.from
        );
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// live 里 PANE `17496/135244` 的布局：25 × 300 × 300 的板绕竖轴转了 30°，+n+r 那条竖棱在世界坐标
    /// (−10425, 11746.9)。返回 `(板, 从那条棱沿「法向偏 phi_deg 朝端面方向」退 distance 的 FTUB 条)`，
    /// 两者同一个 30° 朝向、z 都盖住 1000–1045。最近点对就是「条的角 ↔ 板的竖棱」，坐标在 1e4 量级、
    /// 顶点不是整数——跟 live 一样吃 f32 精度。
    fn yawed_pane_and_bar(phi_deg: f32, distance: f32) -> (LeafMesh, LeafMesh) {
        let corner = [-10425.0f32, 11746.9f32];
        let yaw = 30.0f32;
        let pane = yawed_box_mesh(
            [corner[0] - 25.0, corner[1] - 300.0, 970.0],
            [corner[0], corner[1], 1270.0],
            corner,
            yaw,
        );
        let (s, c) = phi_deg.to_radians().sin_cos();
        let tip = [corner[0] + distance * c, corner[1] + distance * s];
        let bar = yawed_box_mesh(
            [tip[0], tip[1], 1000.0],
            [tip[0] + 400.0, tip[1] + 50.0, 1045.0],
            corner,
            yaw,
        );
        (leaf("1/1", "PANE", pane), leaf("2/2", "FTUB", bar))
    }

    /// 棱上落空、但最近点连线与面法向几乎平行（2026-09-18 口径 3a）：FTUB 条的角离 PANE 板的竖棱 46.6 mm、
    /// 方向只偏离侧面法向 1°，沿法向的垂足落在板角外 0.8 mm → 射线落空；`distance × (1 − cos 1°)` = 0.007 mm
    /// ≪ 容差 0.47 mm → 仍读 `side`，垂距 = 距离本身、垂足 = 棱上最近点、`method = edge`、无 warning。
    /// 就是 live 里 FTUB `24384/24671` × PANE `17496/135244` 那 46.6 mm。
    #[test]
    fn edge_hit_nearly_along_the_face_normal_keeps_the_face_and_takes_the_closest_segment() {
        let (pane, bar) = yawed_pane_and_bar(1.0, 46.6);
        let out = surface_clearance(&[bar], &[pane], opts());
        let hit = out.hit.expect("hit");
        assert!(!hit.intersects, "{hit:?}");
        assert!(
            approx(hit.distance, 46.6, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(
            approx(hit.target_point.x, -10425.0, 5e-2) && approx(hit.target_point.y, 11746.9, 5e-2),
            "{:?}",
            hit.target_point
        );
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Side, "{face:?}");
        assert!(
            approx(face.normal.x, 0.866, 1e-3) && approx(face.normal.y, 0.5, 1e-3),
            "{:?}",
            face.normal
        );
        let perp = hit.perpendicular.expect("连线几乎沿法向，该有垂距");
        assert_eq!(perp.method, "edge");
        assert_eq!(perp.distance, hit.distance);
        assert!((perp.to - hit.target_point).norm() < 1e-6, "{:?}", perp.to);
        assert!(
            (perp.from - hit.source_point).norm() < 1e-6,
            "{:?}",
            perp.from
        );
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// 同一块转了 30° 的 PANE，FTUB 条改从偏离法向 18° 的方向斜过板角（G2 的情形）：3a 过不了
    /// （100 × (1 − cos 18°) = 4.9 mm > 1 mm），要换棱上另一面读 `end`。板转过角、坐标又在 1e4 量级，
    /// `end` 三角把 q 投影回来的残差有几个 ulp——`hit_candidates` 的 eps 得随坐标放大才找得到它，
    /// 找不到就只剩 `side`、垂距空。
    #[test]
    fn edge_fallback_to_end_survives_world_scale_yawed_coordinates() {
        let (pane, bar) = yawed_pane_and_bar(18.0, 100.0);
        let out = surface_clearance(&[bar], &[pane], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.distance, 100.0, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(
            approx(hit.target_point.x, -10425.0, 5e-2) && approx(hit.target_point.y, 11746.9, 5e-2),
            "{:?}",
            hit.target_point
        );
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::End, "{face:?}");
        assert!(
            approx(face.normal.x, -0.5, 1e-3) && approx(face.normal.y, 0.866, 1e-3),
            "{:?}",
            face.normal
        );
        assert!(hit.perpendicular.is_none(), "{:?}", hit.perpendicular);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// 真楔形（2026-09-18 口径 3c）：构件在开孔正前方、斜对着洞口的一条竖棱——棱两侧是外皮（`side`）和
    /// 洞壁（`opening`），都是主面；沿外皮法向的射线穿过洞、沿洞壁法向的射线在墙外走，都落空；连线偏离
    /// 外皮法向 39°，3a 也不成。留第一面（外皮）、垂距置空、**不报 warning**。
    #[test]
    fn wedge_between_two_main_faces_leaves_perpendicular_empty_without_warning() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_with_hole_mesh(
                [0.0, 0.0, 0.0],
                [200.0, 5000.0, 3000.0],
                [2000.0, 2400.0],
                [1000.0, 1400.0],
            ),
        );
        let part = leaf(
            "2/2",
            "TUBI",
            box_mesh([-500.0, 2120.0, 1100.0], [-100.0, 2320.0, 1300.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(!hit.intersects, "{hit:?}");
        assert!(
            approx(hit.distance, 128.0625, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(
            approx(hit.target_point.x, 0.0, 1e-2) && approx(hit.target_point.y, 2400.0, 1e-2),
            "{:?}",
            hit.target_point
        );
        let face = hit.target_face.expect("face");
        assert!(face.kind.is_main_face(), "{face:?}");
        assert_eq!(face.kind, FaceKind::Side, "{face:?}");
        assert!(hit.perpendicular.is_none(), "{:?}", hit.perpendicular);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// live 里 FTUB `24384/24671` × PANE `17496/135244` 为什么没能换面读 `end`：把那块板照 live 管线搭出来
    /// （局部盒 ±12.5 / ±150 / ±150 经 30° 旋转 + 平移到 (−10360.825, 11610.75, 1120)），q 用接口回的那个
    /// f32 值——板角处 `end` 三角把 q 投影回来的残差 1.4e-3 mm，比 `hit_candidates` 原来的 eps（1e-3）还大，
    /// 于是候选里只剩 `side` 一片、没得换。eps 随坐标量级放大后两片都在，且 `side` 排前。
    #[test]
    fn hit_candidates_keeps_the_adjacent_face_under_world_scale_rounding() {
        let (s, c) = 30f32.to_radians().sin_cos();
        let t = [-10360.825f32, 11610.75f32, 1120.0f32];
        let local = box_mesh([-12.5, -150.0, -150.0], [12.5, 150.0, 150.0]);
        let verts: Vec<Point<Real>> = local
            .vertices()
            .iter()
            .map(|v| {
                Point::new(
                    t[0] + v.x * c - v.y * s,
                    t[1] + v.x * s + v.y * c,
                    t[2] + v.z,
                )
            })
            .collect();
        let pane = TriMesh::with_flags(verts, local.indices().to_vec(), TriMeshFlags::empty());
        let q = Point::new(-10424.999f32, 11746.903f32, 999.99994f32);
        let dir = Vector::new(0.857f32, 0.515f32, 0.0f32).normalize();

        let end_residual = pane
            .triangles()
            .filter(|tri| tri.normal().is_some_and(|n| n.x < -0.4))
            .map(|tri| (tri.project_local_point(&q, false).point - q).norm())
            .fold(f32::MAX, f32::min);
        assert!(
            end_residual > 1e-3 && end_residual < 1e-2,
            "end 三角到 q 的残差该在 (1e-3, 1e-2) 之间才复现得了 live：{end_residual:e}"
        );

        let candidates = hit_candidates(&pane, q, Some(dir));
        let normals: Vec<_> = candidates
            .iter()
            .filter_map(|tri| tri.normal())
            .map(|n| (n.x, n.y))
            .collect();
        assert_eq!(candidates.len(), 2, "{normals:?}");
        assert!(
            approx(normals[0].0, 0.866, 1e-3) && approx(normals[0].1, 0.5, 1e-3),
            "side 该排前：{normals:?}"
        );
        assert!(
            approx(normals[1].0, -0.5, 1e-3) && approx(normals[1].1, 0.866, 1e-3),
            "end 该在后：{normals:?}"
        );
    }

    #[test]
    fn g3_curved_wall_classifies_inner_and_outer_within_chord_error() {
        // 120° 弧墙，R 5000–5300，48 段 → 步 2.5°，弦高 R(1−cos 1.25°) ≈ 1.2 mm。
        let wall = ring_sector_mesh([0.0, 0.0], 5000.0, 5300.0, [0.0, 3000.0], [0.0, 120.0], 48);
        let wall = leaf("1/1", "WALL", wall);
        let (s60, c60) = 60f32.to_radians().sin_cos();
        let inner_box = {
            let r = 4500.0;
            let (cx, cy) = (r * c60, r * s60);
            leaf(
                "2/2",
                "EQUI",
                box_mesh([cx - 1.0, cy - 1.0, 1000.0], [cx + 1.0, cy + 1.0, 1200.0]),
            )
        };
        let outer_box = {
            let r = 5800.0;
            let (cx, cy) = (r * c60, r * s60);
            leaf(
                "3/3",
                "EQUI",
                box_mesh([cx - 1.0, cy - 1.0, 1000.0], [cx + 1.0, cy + 1.0, 1200.0]),
            )
        };
        let inner = surface_clearance(&[inner_box], std::slice::from_ref(&wall), opts());
        let hit = inner.hit.expect("inner hit");
        assert!(
            approx(hit.distance, 500.0, 3.0),
            "inner distance {}",
            hit.distance
        );
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Inner, "{face:?}");
        assert_eq!(face.confidence, "geometric");
        assert!(
            hit.perpendicular.is_some(),
            "inner face is a main face: {:?}",
            inner.warnings
        );

        let outer = surface_clearance(&[outer_box], &[wall], opts());
        let hit = outer.hit.expect("outer hit");
        assert!(
            approx(hit.distance, 500.0, 3.0),
            "outer distance {}",
            hit.distance
        );
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Outer, "{face:?}");
    }

    #[test]
    fn g4_intersecting_boxes_report_zero_and_intersects() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([100.0, 1000.0, 500.0], [900.0, 1400.0, 900.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert_eq!(hit.distance, 0.0);
        assert!(hit.intersects);
        assert_eq!(hit.witness, "aabb-overlap-center");
        assert!(hit.perpendicular.is_none() && hit.target_face.is_none());
    }

    #[test]
    fn g5_multi_leaf_picks_the_nearest_pair_and_prunes_the_rest() {
        let near_wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let far_wall = leaf(
            "1/2",
            "STWALL",
            box_mesh([-20000.0, 0.0, 0.0], [-19800.0, 5000.0, 3000.0]),
        );
        let near_part = leaf(
            "2/1",
            "BOX",
            box_mesh([500.0, 1000.0, 500.0], [900.0, 1400.0, 900.0]),
        );
        let far_part = leaf(
            "2/2",
            "BOX",
            box_mesh([9000.0, 1000.0, 500.0], [9400.0, 1400.0, 900.0]),
        );
        let out = surface_clearance(&[far_part, near_part], &[far_wall, near_wall], opts());
        let hit = out.hit.expect("hit");
        assert!(approx(hit.distance, 300.0, 1e-3));
        assert_eq!((hit.source_leaf, hit.target_leaf), (1, 1));
        assert_eq!(out.stats.total, 4);
        assert!(out.stats.pruned >= 1, "{:?}", out.stats);
    }

    /// `max_distance` 剪枝：唯一一对的 AABB 下界就超了阈值 → 不算、无命中。（不是计划表的 G 编号。）
    #[test]
    fn beyond_max_distance_gives_no_hit() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([5000.0, 1000.0, 500.0], [5400.0, 1400.0, 900.0]),
        );
        let out = surface_clearance(
            &[part],
            &[wall],
            SurfaceClearanceOptions {
                perpendicular: true,
                max_distance: 1000.0,
            },
        );
        assert!(out.hit.is_none());
        assert_eq!(out.stats.pruned, 1);
    }

    /// 顶面分类：构件骑在墙顶上方 → `top`，顶面不是主面、不打垂距。（不是计划表的 G 编号；
    /// 计划 G7「源为 BRAN owner」要库里的 `tubi_relate` 行，只有 live 用例。）
    #[test]
    fn top_face_is_classified_without_perpendicular() {
        let wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([50.0, 1000.0, 3400.0], [150.0, 1400.0, 3800.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(approx(hit.distance, 400.0, 1e-3));
        assert_eq!(hit.target_face.expect("face").kind, FaceKind::Top);
        assert!(hit.perpendicular.is_none());
    }

    /// 09-17 计划 §7 表的 G6：带洞墙、构件在洞里 → 报到洞壁的距离，不是未开洞墙的 0；命中面是
    /// `opening`（洞壁，主面），垂距 = 距离。墙 = 200 厚直墙沿厚度方向开 400 × 400 方孔；管 = 穿过孔的盒，
    /// 离 y 小侧洞壁 50 mm、离 y 大侧 100 mm、上下各 80 mm。对照：同一根管对没开孔的同尺寸墙就是 G4
    /// （0 + intersects）。
    #[test]
    fn g6_component_in_wall_hole_measures_to_hole_wall_not_zero() {
        let (hole_y, hole_z) = ([2000.0, 2400.0], [1000.0, 1400.0]);
        let wall_with_hole = leaf(
            "1/1",
            "STWALL",
            box_with_hole_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0], hole_y, hole_z),
        );
        assert_eq!(wall_with_hole.triangle_count(), 32);
        let pipe = || {
            leaf(
                "2/2",
                "FTUB",
                box_mesh([-500.0, 2050.0, 1080.0], [700.0, 2300.0, 1320.0]),
            )
        };

        let out = surface_clearance(&[pipe()], &[wall_with_hole], opts());
        let hit = out.hit.expect("hit");
        assert!(!hit.intersects, "洞里的管不该报穿墙：{hit:?}");
        assert_eq!(hit.witness, "closest-points");
        assert!(
            approx(hit.distance, 50.0, 1e-2),
            "distance {}",
            hit.distance
        );
        // 最近点对：墙侧在 y = 2000 那片洞壁上（x 在墙厚内、z 在孔高内），管侧在管的 y = 2050 面上。
        assert!(
            approx(hit.target_point.y, hole_y[0], 1e-2),
            "target {:?}",
            hit.target_point
        );
        assert!(
            hit.target_point.x >= -1e-2
                && hit.target_point.x <= 200.0 + 1e-2
                && hit.target_point.z >= hole_z[0] - 1e-2
                && hit.target_point.z <= hole_z[1] + 1e-2,
            "target point must lie on the hole wall: {:?}",
            hit.target_point
        );
        assert!(
            approx(hit.source_point.y, 2050.0, 1e-2),
            "source {:?}",
            hit.source_point
        );
        // 洞壁 = 主面：分类 opening、法向朝管（+Y），从管侧最近点沿 −Y 打回洞壁的垂距就是 50。
        // 最近点落在洞壁与开孔面共棱处时 hit_triangle 也要选洞壁那片，不能选外皮。
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Opening, "{face:?}");
        assert!(face.normal.y > 0.99, "{:?}", face.normal);
        let perp = hit.perpendicular.expect("洞壁是主面，该有垂距");
        assert!(approx(perp.distance, 50.0, 1e-2), "perp {}", perp.distance);
        assert!(
            approx(perp.to.y, hole_y[0], 1e-2),
            "perp lands on the hole wall: {:?}",
            perp.to
        );
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        assert_eq!((out.stats.total, out.stats.evaluated), (1, 1));

        // 对照：没开孔的同一堵墙，同一根管就是 G4。
        let solid_wall = leaf(
            "1/1",
            "STWALL",
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
        );
        let out = surface_clearance(&[pipe()], &[solid_wall], opts());
        let hit = out.hit.expect("hit");
        assert_eq!(hit.distance, 0.0);
        assert!(hit.intersects, "{hit:?}");
        assert_eq!(hit.witness, "aabb-overlap-center");
    }

    /// 洞壁口径（2026-09-18 定）：四片洞壁——竖洞壁（法向 ±Y，与行进方向平行，以前读 `end`）和洞底 / 洞顶
    /// （法向 ±Z，以前读 `top` / `bottom`）——都是 **`opening`**（geometric），法向指向源侧；洞壁是主面，
    /// 垂距 = 距离、垂足落在那片洞壁上，无 warning。
    /// 构件用不穿墙的短盒（x 50–150）贴近某一片洞壁，让最近点落在那片洞壁内部而不是棱上。
    #[test]
    fn hole_wall_faces_classify_as_opening_with_perpendicular() {
        let (hole_y, hole_z) = ([2000.0, 2400.0], [1000.0, 1400.0]);
        let wall = || {
            leaf(
                "1/1",
                "STWALL",
                box_with_hole_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0], hole_y, hole_z),
            )
        };
        // （短盒 y 范围, z 范围, 期望法向——已翻成指向源侧, 垂足所在洞壁：(坐标轴, 值)）
        let cases: [([f32; 2], [f32; 2], Vector<Real>, (usize, f32)); 4] = [
            // 贴 y 小侧洞壁 50 mm：法向 +Y。
            (
                [2050.0, 2250.0],
                [1100.0, 1300.0],
                Vector::y(),
                (1, hole_y[0]),
            ),
            // 贴 y 大侧洞壁：法向 −Y。
            (
                [2150.0, 2350.0],
                [1100.0, 1300.0],
                -Vector::y(),
                (1, hole_y[1]),
            ),
            // 贴洞底：法向 +Z。
            (
                [2100.0, 2300.0],
                [1050.0, 1250.0],
                Vector::z(),
                (2, hole_z[0]),
            ),
            // 贴洞顶：法向 −Z。
            (
                [2100.0, 2300.0],
                [1150.0, 1350.0],
                -Vector::z(),
                (2, hole_z[1]),
            ),
        ];
        for (ys, zs, normal, (axis, foot)) in cases {
            let stub = leaf(
                "2/2",
                "BOX",
                box_mesh([50.0, ys[0], zs[0]], [150.0, ys[1], zs[1]]),
            );
            let out = surface_clearance(&[stub], &[wall()], opts());
            let hit = out.hit.expect("hit");
            assert!(
                !hit.intersects && approx(hit.distance, 50.0, 1e-2),
                "{ys:?} {zs:?}: {hit:?}"
            );
            let face = hit.target_face.expect("face");
            assert_eq!(face.kind, FaceKind::Opening, "{ys:?} {zs:?}: {face:?}");
            assert_eq!(face.confidence, "geometric", "{ys:?} {zs:?}: {face:?}");
            assert!(
                face.normal.dot(&normal) > 0.99,
                "{ys:?} {zs:?}: normal {:?}",
                face.normal
            );
            let perp = hit
                .perpendicular
                .unwrap_or_else(|| panic!("{ys:?} {zs:?}: 洞壁是主面，该有垂距"));
            assert!(
                approx(perp.distance, 50.0, 1e-2),
                "{ys:?} {zs:?}: perp {}",
                perp.distance
            );
            assert!(
                approx(perp.to[axis], foot, 1e-2),
                "{ys:?} {zs:?}: 垂足该落在那片洞壁上 {:?}",
                perp.to
            );
            assert!(out.warnings.is_empty(), "{ys:?} {zs:?}: {:?}", out.warnings);
        }
    }

    /// 洞壁判定两条都得成立，缺一条就不是洞壁：台阶墙低一级的顶面在墙 AABB 内部、但沿法向对面没有本墙
    /// （仍是 `top`，无垂距）；350° 弧墙的凹面沿法向对面隔着 2R 还是本墙、但它与径向平行（仍是 `inner`）。
    #[test]
    fn opening_needs_both_interior_position_and_a_facing_wall() {
        // 台阶墙：高段 y 0–5000 高 3000 + 低段 y 5000–8000 高 2000，拼成一片叶子；构件骑在低段顶上方 50 mm。
        let stepped = merged_mesh(
            box_mesh([0.0, 0.0, 0.0], [200.0, 5000.0, 3000.0]),
            box_mesh([0.0, 5000.0, 0.0], [200.0, 8000.0, 2000.0]),
        );
        let wall = leaf("1/1", "STWALL", stepped);
        let part = leaf(
            "2/2",
            "BOX",
            box_mesh([50.0, 6000.0, 2050.0], [150.0, 6400.0, 2250.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(approx(hit.distance, 50.0, 1e-2), "{}", hit.distance);
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Top, "{face:?}");
        assert!(hit.perpendicular.is_none());

        // 350° 弧墙 R 5000–5300：构件在 135° 处、半径 4500，贴凹面 500 mm。
        let wall = leaf(
            "1/1",
            "WALL",
            ring_sector_mesh([0.0, 0.0], 5000.0, 5300.0, [0.0, 3000.0], [0.0, 350.0], 140),
        );
        let (s, c) = 135f32.to_radians().sin_cos();
        let (cx, cy) = (4500.0 * c, 4500.0 * s);
        let part = leaf(
            "2/2",
            "EQUI",
            box_mesh([cx - 1.0, cy - 1.0, 1000.0], [cx + 1.0, cy + 1.0, 1200.0]),
        );
        let out = surface_clearance(&[part], &[wall], opts());
        let hit = out.hit.expect("hit");
        assert!(approx(hit.distance, 500.0, 3.0), "{}", hit.distance);
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Inner, "{face:?}");
        assert!(hit.perpendicular.is_some(), "{:?}", out.warnings);
    }

    #[test]
    fn params_default_to_wall_and_reject_same_refno() {
        let raw = RawSurfaceClearanceQuery {
            source_refno: Some("24381/145018".into()),
            target_refno: Some("17496_105812".into()),
            ..Default::default()
        };
        let params = SurfaceClearanceParams::parse(&raw).expect("parse");
        assert_eq!(params.target_kind, TargetKind::Wall);
        assert!(params.perpendicular);
        assert_eq!(params.max_distance_mm, DEFAULT_MAX_DISTANCE_MM);
        assert_eq!(params.target.to_string(), "17496_105812");

        let same = RawSurfaceClearanceQuery {
            source_refno: Some("1/2".into()),
            target_refno: Some("1_2".into()),
            ..Default::default()
        };
        assert!(SurfaceClearanceParams::parse(&same).is_err());

        let bad_kind = RawSurfaceClearanceQuery {
            source_refno: Some("1/2".into()),
            target_refno: Some("1/3".into()),
            target_kind: Some("column".into()),
            ..Default::default()
        };
        assert!(SurfaceClearanceParams::parse(&bad_kind).is_err());
    }

    #[test]
    fn point_to_surface_finds_the_foot_on_the_nearest_face() {
        let near = leaf(
            "1/10",
            "WALL",
            box_mesh([0.0, 500.0, 0.0], [1000.0, 700.0, 300.0]),
        );
        let far = leaf(
            "1/11",
            "PANE",
            box_mesh([0.0, 2000.0, 0.0], [1000.0, 2200.0, 300.0]),
        );
        let hit =
            point_to_surface(Point::new(400.0, 0.0, 150.0), &[far, near], 50_000.0).expect("hit");
        assert!(approx(hit.distance, 500.0, 1e-3), "{}", hit.distance);
        assert_eq!(hit.target_leaf, 1, "近的那片");
        assert!(approx(hit.target_point.y, 500.0, 1e-3));
        assert_eq!(hit.feature, "face");
        let normal = hit.normal.expect("normal");
        assert!(approx(normal.y, -1.0, 1e-5), "法向指向查询点: {normal:?}");
    }

    #[test]
    fn point_to_surface_reports_edges_and_respects_max_distance() {
        let wall = leaf(
            "1/10",
            "WALL",
            box_mesh([0.0, 500.0, 0.0], [1000.0, 700.0, 300.0]),
        );
        // 斜对墙的竖棱：最近点在棱上，连线不沿任一面法向。
        let hit = point_to_surface(
            Point::new(-300.0, 100.0, 150.0),
            std::slice::from_ref(&wall),
            50_000.0,
        )
        .expect("hit");
        assert!(approx(hit.distance, 500.0, 1e-3), "{}", hit.distance);
        assert_eq!(hit.feature, "edge");
        assert!(point_to_surface(Point::new(400.0, 0.0, 150.0), &[wall], 499.0).is_none());
    }

    #[test]
    fn point_on_the_surface_is_zero_distance_with_the_mesh_normal() {
        let wall = leaf(
            "1/10",
            "WALL",
            box_mesh([0.0, 500.0, 0.0], [1000.0, 700.0, 300.0]),
        );
        let hit =
            point_to_surface(Point::new(400.0, 500.0, 150.0), &[wall], 50_000.0).expect("hit");
        assert!(hit.distance <= 1e-3);
        assert_eq!(hit.feature, "face");
        assert!(hit.normal.is_some());
    }

    #[test]
    fn point_to_surface_response_carries_provenance_and_beyond_warning() {
        let params = PointToSurfaceParams::parse(&RawPointToSurfaceQuery {
            target_refno: Some("1/10".into()),
            x: Some("400".into()),
            y: Some("0".into()),
            z: Some("150".into()),
            max_distance_mm: Some("100".into()),
            ..Default::default()
        })
        .expect("parse");
        let wall = leaf(
            "1/10",
            "WALL",
            box_mesh([0.0, 500.0, 0.0], [1000.0, 700.0, 300.0]),
        );
        let target = [wall];
        let timing = || TimingJson {
            load: 0,
            query: 0,
            total: 0,
        };
        let miss = point_to_surface_response(&params, "WALL", &target, None, Vec::new(), timing());
        assert_eq!(miss.method, METHOD_POINT_TO_SURFACE);
        assert_eq!(miss.accuracy_class, ACCURACY_EXACT_SURFACE);
        assert_eq!(miss.error_bound_mm, ERROR_BOUND_MM);
        assert!(miss.result.is_none());
        assert!(
            miss.warnings
                .iter()
                .any(|w| w.starts_with("beyond_max_distance: "))
        );
        assert_eq!(miss.model.target_sesno, Some(1));
        assert_eq!(miss.model.source_sesno, None);

        let hit = point_to_surface(Point::new(400.0, 0.0, 150.0), &target, 50_000.0);
        let found = point_to_surface_response(&params, "WALL", &target, hit, Vec::new(), timing());
        let result = found.result.as_ref().expect("result");
        assert_eq!(result.target_leaf_noun, "WALL");
        assert!(approx(result.vector.dy, 500.0, 1e-3));
        let json = serde_json::to_value(&found).expect("json");
        assert_eq!(json["query_point"]["x"], 400.0);
        assert_eq!(json["result"]["feature"], "face");
    }

    #[test]
    fn point_to_surface_params_require_a_finite_point() {
        let base = RawPointToSurfaceQuery {
            target_refno: Some("1/10".into()),
            x: Some("1".into()),
            y: Some("2".into()),
            z: Some("3".into()),
            ..Default::default()
        };
        let params = PointToSurfaceParams::parse(&base).expect("parse");
        assert_eq!(params.point, [1.0, 2.0, 3.0]);
        assert_eq!(params.max_distance_mm, DEFAULT_MAX_DISTANCE_MM);
        let missing = RawPointToSurfaceQuery {
            z: None,
            ..base.clone()
        };
        assert!(
            PointToSurfaceParams::parse(&missing)
                .unwrap_err()
                .contains("z 必填")
        );
        let infinite = RawPointToSurfaceQuery {
            x: Some("inf".into()),
            ..base.clone()
        };
        assert!(PointToSurfaceParams::parse(&infinite).is_err());
        let too_far = RawPointToSurfaceQuery {
            max_distance_mm: Some("0".into()),
            ..base
        };
        assert!(PointToSurfaceParams::parse(&too_far).is_err());
    }

    #[test]
    fn wall_nouns_cover_owner_and_members() {
        for noun in ["CWALL", "wall", "Pane", "GWALL", "STWALL"] {
            assert!(is_wall_noun(noun), "{noun}");
        }
        assert!(!is_wall_noun("EQUI"));
    }

    #[test]
    fn row_to_leaf_reads_booled_flat_and_tube_rows() {
        let booled = serde_json::json!({
            "key": "17496_105812", "refno": "pe:⟨17496_105812⟩", "noun": "STWALL",
            "wt": {"translation": [1.0, 2.0, 3.0], "rotation": [0.0, 0.0, 0.0, 1.0]},
            "insts_flat": [{"geo_hash": "ignored_when_booled"}],
            "booled_id": "e3d_baked_v2_abc", "model_sesno": 17
        });
        let row = row_to_leaf(&booled, false).expect("row");
        assert_eq!(row.refno, "17496_105812");
        assert_eq!(row.insts, vec![("e3d_baked_v2_abc".to_string(), None)]);
        assert_eq!(row.model_sesno, Some(17));

        let flat = serde_json::json!({
            "key": "1_2", "refno": "pe:1_2", "noun": "BOX", "booled_id": null,
            "insts_flat": [
                {"geo_hash": "h1", "transform": {"translation": [0, 0, 0], "rotation": [0, 0, 0, 1]}},
                {"geo_hash": "h2"}
            ],
            "model_sesno": 3
        });
        let row = row_to_leaf(&flat, false).expect("row");
        assert_eq!(row.insts.len(), 2);
        assert!(row.insts[0].1.is_some() && row.insts[1].1.is_none());

        let tube = serde_json::json!({
            "key": "tubi_relate:[pe:⟨1_2⟩, 0]", "refno": "pe:⟨1_2⟩", "geo_hash": "tube_hash", "model_sesno": 3
        });
        let row = row_to_leaf(&tube, true).expect("row");
        assert_eq!(row.noun, "TUBI");
        assert_eq!(row.insts, vec![("tube_hash".to_string(), None)]);
    }

    fn leaf_row(key: &str, refno: &str, noun: &str) -> LeafRow {
        let insts = vec![(format!("hash_{refno}"), None)];
        LeafRow {
            key: key.to_string(),
            refno: refno.to_string(),
            noun: noun.to_string(),
            world_trans: None,
            placement_fingerprint: placement_fingerprint(None, &insts),
            insts,
            model_sesno: Some(1),
        }
    }

    fn keys(rows: &[LeafRow]) -> Vec<&str> {
        rows.iter().map(|row| row.key.as_str()).collect()
    }

    /// 源是目标的后代（门框 FIXING × 它所在的 WALL）：目标集合含源自身，重合叶子从目标侧剔掉，
    /// warning 以 `source_within_target:` 开头；反过来（BRAN owner × 自己的弯头）从源侧剔掉。
    #[test]
    fn shared_leaves_are_trimmed_from_the_ancestor_side() {
        // FIXING × WALL：目标 = WALL + FIXING（后代），源 = FIXING。
        let fixing = || leaf_row("17496_137183", "17496_137183", "FIXING");
        let wall = || leaf_row("17496_105912", "17496_105912", "WALL");
        let (source, target, report) = split_shared_leaves(vec![fixing()], vec![wall(), fixing()]);
        assert_eq!(keys(&source), vec!["17496_137183"]);
        assert_eq!(
            keys(&target),
            vec!["17496_105912"],
            "重合的 FIXING 该从目标（祖先）侧剔掉"
        );
        let report = report.expect("有重合就该有记录");
        assert_eq!(report.trimmed_side, TrimmedSide::Target);
        assert_eq!(report.removed, 1);
        assert!(shared_leaf_warning(report).starts_with("source_within_target: "));

        // BRAN owner × 自己的弯头：源 = 三片叶子（含隐式管身），目标 = 弯头那一片。
        let elbo = || leaf_row("24384_22582", "24384_22582", "ELBO");
        let tube = || leaf_row("tubi_relate:[pe:⟨24384_22659⟩, 0]", "24384_22659", "TUBI");
        let flan = || leaf_row("24384_22590", "24384_22590", "FLAN");
        let (source, target, report) =
            split_shared_leaves(vec![elbo(), tube(), flan()], vec![elbo()]);
        assert_eq!(
            keys(&source),
            vec!["tubi_relate:[pe:⟨24384_22659⟩, 0]", "24384_22590"]
        );
        assert_eq!(keys(&target), vec!["24384_22582"]);
        let report = report.expect("有重合就该有记录");
        assert_eq!(report.trimmed_side, TrimmedSide::Source);
        assert_eq!(report.removed, 1);
        assert!(shared_leaf_warning(report).starts_with("target_within_source: "));

        // 没有祖先关系：一片不动、不出记录。
        let (source, target, report) = split_shared_leaves(vec![elbo()], vec![wall(), fixing()]);
        assert_eq!(keys(&source), vec!["24384_22582"]);
        assert_eq!(keys(&target), vec!["17496_105912", "17496_137183"]);
        assert!(report.is_none());

        // 两侧就是同一批叶子（目标名下只有源这一片几何）：剔完目标空了，由 run() 报 SharedLeavesOnly。
        let (source, target, report) = split_shared_leaves(vec![fixing()], vec![fixing()]);
        assert_eq!(keys(&source), vec!["17496_137183"]);
        assert!(target.is_empty());
        assert_eq!(report.map(|r| r.trimmed_side), Some(TrimmedSide::Target));

        // 旧数据没有 record id：身份退到 refno + 网格键，同样认得出重合。
        let mut legacy_a = leaf_row("", "1_2", "BOX");
        legacy_a.insts = vec![("h1".to_string(), None)];
        let mut legacy_b = leaf_row("", "1_2", "BOX");
        legacy_b.insts = vec![("h1".to_string(), None)];
        let owner_extra = leaf_row("1_3", "1_3", "CYLI");
        let (source, target, report) =
            split_shared_leaves(vec![legacy_a], vec![owner_extra, legacy_b]);
        assert_eq!(source.len(), 1);
        assert_eq!(keys(&target), vec!["1_3"]);
        assert_eq!(report.map(|r| r.removed), Some(1));
    }

    #[test]
    fn mat_from_trans_applies_scale_rotation_translation() {
        let t = serde_json::json!({"translation": [10.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "scale": [2.0, 2.0, 2.0]});
        let m = mat_from_trans(Some(&t));
        let p = m.transform_point3(Vec3::new(1.0, 0.0, 0.0));
        assert!((p - Vec3::new(12.0, 0.0, 0.0)).length() < 1e-5, "{p:?}");
        assert_eq!(mat_from_trans(None), Mat4::IDENTITY);
    }

    /// 摆放指纹：同一行两次读出来一样；`world_trans`、实例的本地变换、`geo_hash` 任一变了就不一样。
    /// `row_to_leaf` 算出来的就是它，世界网格缓存键的第三格靠它把重算前后分开。
    #[test]
    fn placement_fingerprint_tracks_world_trans_and_instances() {
        let row = |wt: serde_json::Value, insts: serde_json::Value| {
            serde_json::json!({
                "key": "17496_137183", "refno": "pe:17496_137183", "noun": "FIXING",
                "wt": wt, "insts_flat": insts, "booled_id": null, "model_sesno": 729
            })
        };
        let stale = serde_json::json!({"translation": [-2593.8, 12222.1, -5345.0], "rotation": [0.0, 0.0, 0.0, 1.0]});
        let fixed = serde_json::json!({"translation": [-15559.96, -2743.64, 2150.0], "rotation": [0.0, 0.0, 0.0, 1.0]});
        let inst = serde_json::json!([{"geo_hash": "e3d_baked_v2_c3edc9", "transform": {"translation": [0.0, 0.0, 0.0]}}]);
        let inst_moved = serde_json::json!([{"geo_hash": "e3d_baked_v2_c3edc9", "transform": {"translation": [1.0, 0.0, 0.0]}}]);
        let inst_other = serde_json::json!([{"geo_hash": "e3d_baked_v2_other", "transform": {"translation": [0.0, 0.0, 0.0]}}]);

        let a = row_to_leaf(&row(stale.clone(), inst.clone()), false).expect("row");
        let a_again = row_to_leaf(&row(stale.clone(), inst.clone()), false).expect("row");
        let b = row_to_leaf(&row(fixed, inst.clone()), false).expect("row");
        let c = row_to_leaf(&row(stale.clone(), inst_moved), false).expect("row");
        let d = row_to_leaf(&row(stale, inst_other), false).expect("row");
        assert_eq!(
            a.placement_fingerprint, a_again.placement_fingerprint,
            "同一行要稳定"
        );
        assert_eq!(
            a.placement_fingerprint,
            placement_fingerprint(a.world_trans.as_ref(), &a.insts)
        );
        assert_ne!(
            a.placement_fingerprint, b.placement_fingerprint,
            "world_trans 变了"
        );
        assert_ne!(
            a.placement_fingerprint, c.placement_fingerprint,
            "实例本地变换变了"
        );
        assert_ne!(
            a.placement_fingerprint, d.placement_fingerprint,
            "geo_hash 变了"
        );
        // 缓存键三格：key / sesno / 指纹——同 key 同 sesno 摆放不同，键必须不同；老数据没 sesno 不进缓存。
        let ka = leaf_cache_key(&a).expect("key");
        let kb = leaf_cache_key(&b).expect("key");
        assert_eq!((ka.0.as_str(), ka.1), ("17496_137183", 729));
        assert_eq!((ka.0.as_str(), ka.1), (kb.0.as_str(), kb.1));
        assert_ne!(ka.2, kb.2);
        let mut no_sesno = a.clone();
        no_sesno.model_sesno = None;
        assert!(leaf_cache_key(&no_sesno).is_none());
        let mut no_key = a;
        no_key.key.clear();
        assert!(leaf_cache_key(&no_key).is_none());
    }

    /// 2026-09-18 `:8022` 实测的那个坑：`model/ensure force=true` 重算一个根，库里 `world_trans` 已换、
    /// `model_sesno` 仍是 729，旧键 `(key, sesno)` 命中重算前的世界网格，FIXING × WALL 照旧回 10 358 mm。
    /// 现在同 key 同 sesno、只换 `world_trans` 的第二行必须拼出新位置的网格，而不是缓存里的旧网格。
    #[test]
    fn leaf_mesh_cache_misses_when_placement_changes_under_the_same_sesno() {
        let dir = std::env::temp_dir().join(format!(
            "gmmc-surface-clearance-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp meshes dir");
        let geo_hash = "unit_tri_for_cache_test";
        let unit = PlantMesh {
            indices: vec![0, 1, 2],
            vertices: vec![
                Vec3::ZERO,
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 1.0, 0.0),
            ],
            normals: vec![Vec3::Z, Vec3::Z, Vec3::Z],
            ..PlantMesh::default()
        };
        unit.ser_to_file(&dir.join(format!("{geo_hash}.mesh")))
            .expect("write unit mesh");

        let row_at = |x: f64| {
            let json = serde_json::json!({
                "key": "cache_test_17496_137183", "refno": "pe:17496_137183", "noun": "FIXING",
                "wt": {"translation": [x, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0]},
                "insts_flat": [{"geo_hash": geo_hash}], "booled_id": null, "model_sesno": 729
            });
            row_to_leaf(&json, false).expect("row")
        };
        let mut warnings = Vec::new();
        let before = build_leaf_mesh(&row_at(0.0), &dir, &mut warnings).expect("mesh before regen");
        let after =
            build_leaf_mesh(&row_at(1000.0), &dir, &mut warnings).expect("mesh after regen");
        let same_again =
            build_leaf_mesh(&row_at(0.0), &dir, &mut warnings).expect("mesh before regen again");
        assert!(warnings.is_empty(), "{warnings:?}");
        let min_x = |mesh: &TriMesh| {
            mesh.vertices()
                .iter()
                .map(|v| v.x)
                .fold(f32::INFINITY, f32::min)
        };
        assert!(
            (min_x(&before) - 0.0).abs() < 1e-3,
            "重算前的网格在原位: {}",
            min_x(&before)
        );
        assert!(
            (min_x(&after) - 1000.0).abs() < 1e-3,
            "同 key 同 sesno 换了 world_trans，必须拼新网格而不是命中旧缓存: {}",
            min_x(&after)
        );
        assert!(
            Arc::ptr_eq(&before, &same_again),
            "摆放没变的行仍要命中同一份缓存"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ───────────────── 垂直距（vertical=1，楼板类）─────────────────

    /// 沿 X 走的管段（盒代圆柱）：x 400–1400、y ±50、z ±50。
    fn pipe_box() -> LeafMesh {
        leaf(
            "2/2",
            "TUBI",
            box_mesh([400.0, -50.0, -50.0], [1400.0, 50.0, 50.0]),
        )
    }

    /// 管在板下方：同一 XY 处管顶 ↔ 板底，标注两端点同 XY、纯 Z 向；命中 `bottom` 面（法向朝下指向管）。
    #[test]
    fn vertical_pipe_below_floor_reports_top_to_slab_bottom() {
        let floor = leaf(
            "1/1",
            "FLOOR",
            box_mesh([0.0, -500.0, 800.0], [2000.0, 500.0, 900.0]),
        );
        let out = surface_clearance_vertical(&[pipe_box()], &[floor], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.distance, 750.0, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(!hit.intersects);
        assert_eq!(hit.witness, "vertical-ray");
        assert!(
            approx(hit.source_point.z, 50.0, 1e-2),
            "{:?}",
            hit.source_point
        );
        assert!(
            approx(hit.target_point.z, 800.0, 1e-2),
            "{:?}",
            hit.target_point
        );
        assert!(approx(hit.source_point.x, hit.target_point.x, 1e-4));
        assert!(approx(hit.source_point.y, hit.target_point.y, 1e-4));
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Bottom, "{face:?}");
        assert!(face.normal.z < -0.99, "{:?}", face.normal);
        let perp = hit.perpendicular.expect("垂直口径也要给垂距段");
        assert!(approx(perp.distance, hit.distance, 1e-4));
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// 管在板上方：管底 ↔ 板顶，命中 `top` 面（法向朝上指向管）。双向各算一种。
    #[test]
    fn vertical_pipe_above_floor_reports_bottom_to_slab_top() {
        let floor = leaf(
            "1/1",
            "FLOOR",
            box_mesh([0.0, -500.0, -1200.0], [2000.0, 500.0, -1000.0]),
        );
        let out = surface_clearance_vertical(&[pipe_box()], &[floor], opts());
        let hit = out.hit.expect("hit");
        assert!(
            approx(hit.distance, 950.0, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(!hit.intersects);
        assert!(approx(hit.source_point.z, -50.0, 1e-2));
        assert!(approx(hit.target_point.z, -1000.0, 1e-2));
        let face = hit.target_face.expect("face");
        assert_eq!(face.kind, FaceKind::Top, "{face:?}");
        assert!(face.normal.z > 0.99, "{:?}", face.normal);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    }

    /// XY 不相交（板在管侧之外）：目标射线落空 → 按目标合盒面标高兜底，witness `vertical-ray-miss`、
    /// 出声，`intersects` 恒 false。
    #[test]
    fn vertical_ray_miss_falls_back_to_slab_level_elevation() {
        let floor = leaf(
            "1/1",
            "FLOOR",
            box_mesh([3000.0, -500.0, 800.0], [3400.0, 500.0, 900.0]),
        );
        let out = surface_clearance_vertical(&[pipe_box()], &[floor], opts());
        let hit = out.hit.expect("照标高差也要出 hit");
        assert_eq!(hit.witness, "vertical-ray-miss");
        assert!(!hit.intersects);
        assert!(
            approx(hit.distance, 750.0, 1e-2),
            "distance {}",
            hit.distance
        );
        assert!(approx(hit.target_point.z, 800.0, 1e-2), "按板底标高");
        assert!(
            out.warnings.iter().any(|w| w.contains("射线落空")),
            "{:?}",
            out.warnings
        );
    }

    /// z 区间套叠且 XY 罩住 = 竖直真穿透：0 + intersects。
    #[test]
    fn vertical_overlapping_spans_at_covered_xy_intersect() {
        let slab = leaf(
            "1/1",
            "FLOOR",
            box_mesh([0.0, -500.0, -200.0], [2000.0, 500.0, 200.0]),
        );
        let out = surface_clearance_vertical(&[pipe_box()], &[slab], opts());
        let hit = out.hit.expect("hit");
        assert!(hit.intersects, "{hit:?}");
        assert_eq!(hit.distance, 0.0);
        assert_eq!(hit.witness, "vertical-ray");
        // 高差 0 → 零长度点位：两端点同标高，不画对脸面之间的假长线。
        assert_eq!(hit.source_point, hit.target_point, "{hit:?}");
        let perp = hit.perpendicular.expect("perpendicular");
        assert_eq!(perp.from, perp.to, "{perp:?}");
        assert_eq!(perp.distance, 0.0);
    }

    /// 源被目标部分套住（管顶伸进板底）：仍收敛到源的对脸面标高，且该标高落在目标区间内。
    #[test]
    fn vertical_partial_overlap_collapses_to_source_facing_level() {
        let slab = leaf(
            "1/1",
            "FLOOR",
            box_mesh([0.0, -500.0, 20.0], [2000.0, 500.0, 300.0]),
        );
        let out = surface_clearance_vertical(&[pipe_box()], &[slab], opts());
        let hit = out.hit.expect("hit");
        assert!(hit.intersects, "{hit:?}");
        assert_eq!(hit.distance, 0.0);
        assert!(approx(hit.source_point.z, 50.0, 1e-2), "{hit:?}");
        assert_eq!(hit.source_point, hit.target_point, "{hit:?}");
        assert!(hit.target_point.z >= 20.0 - 1e-2 && hit.target_point.z <= 300.0 + 1e-2);
    }

    /// `max_distance` 仍然收口：垂直净距超阈值 → 无命中 + `beyond_max_distance` warning。
    #[test]
    fn vertical_beyond_max_distance_gives_no_hit() {
        let floor = leaf(
            "1/1",
            "FLOOR",
            box_mesh([0.0, -500.0, 800.0], [2000.0, 500.0, 900.0]),
        );
        let out = surface_clearance_vertical(
            &[pipe_box()],
            &[floor],
            SurfaceClearanceOptions {
                perpendicular: true,
                max_distance: 500.0,
            },
        );
        assert!(out.hit.is_none());
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("beyond_max_distance")),
            "{:?}",
            out.warnings
        );
    }

    /// 解析：`vertical=1` 进 params；缺省 false；非法值报错。
    #[test]
    fn params_parse_the_vertical_flag() {
        let base = |vertical: Option<&str>| RawSurfaceClearanceQuery {
            source_refno: Some("1/2".into()),
            target_refno: Some("1/3".into()),
            vertical: vertical.map(str::to_string),
            ..Default::default()
        };
        assert!(!SurfaceClearanceParams::parse(&base(None)).unwrap().vertical);
        assert!(
            SurfaceClearanceParams::parse(&base(Some("1")))
                .unwrap()
                .vertical
        );
        assert!(
            SurfaceClearanceParams::parse(&base(Some("true")))
                .unwrap()
                .vertical
        );
        assert!(SurfaceClearanceParams::parse(&base(Some("maybe"))).is_err());
    }

    /// live 8009（ns 1516 / AvevaMarineSample，与 `_runs/*-8022|8023` 两台服务同一个库）：
    /// 真构件 × 真墙（ams1112 `CWALL /1RS-WF03-W-C-RR001` 的 WALL 1 = 弧墙 `17496/105912`、
    /// STWALL 1 = 直墙 `17496/105812`、CWALL owner `17496/105799`），量 load / query 耗时。
    /// 网格目录取 `PLANT_MESH_DIR`（缺省 `assets/meshes`）。只读库，不写。
    #[tokio::test]
    #[ignore = "live 8009：真构件 × 真墙的 surface-clearance 量耗时（PLANT_MESH_DIR 指向服务的 assets/meshes）"]
    async fn live_component_to_wall_timing() {
        use surrealdb::engine::any::connect;
        use surrealdb::opt::auth::Root;

        let db = connect("ws://127.0.0.1:8009").await.expect("connect 8009");
        db.signin(Root {
            username: "root",
            password: "root",
        })
        .await
        .expect("signin");
        db.use_ns("1516")
            .use_db("AvevaMarineSample")
            .await
            .expect("use ns/db");
        let meshes_dir = std::env::var_os("PLANT_MESH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("assets/meshes"));

        let pairs: [(&str, &str, &str, &str); 7] = [
            (
                "A ELBO × 弧墙 WALL 1",
                "24384/22582",
                "17496/105912",
                "wall",
            ),
            (
                "B BEND × 弧墙 WALL 1",
                "24384/22678",
                "17496/105912",
                "wall",
            ),
            (
                "C SCTN × 弧墙 WALL 1",
                "24383/68484",
                "17496/105912",
                "wall",
            ),
            (
                "D BOX × 直墙 STWALL 1",
                "24384/24830",
                "17496/105812",
                "wall",
            ),
            (
                "E BRAN owner × 弧墙 WALL 1",
                "24384/22659",
                "17496/105912",
                "wall",
            ),
            (
                "F BOX × CWALL owner（约 2200 叶子）",
                "24384/24830",
                "17496/105799",
                "wall",
            ),
            (
                "G ELBO × BEND（target_kind=any）",
                "24384/22582",
                "24384/22678",
                "any",
            ),
        ];
        let mut failures = Vec::new();
        for (label, source, target, kind) in pairs {
            let params = SurfaceClearanceParams::parse(&RawSurfaceClearanceQuery {
                source_refno: Some(source.into()),
                target_refno: Some(target.into()),
                target_kind: Some(kind.into()),
                debug: Some("1".into()),
                ..Default::default()
            })
            .expect("params");
            // handler 会从属性面读 TYPE；这里只给 owner 那对（CWALL 自己没有几何行、叶子里混着 FITT 等
            // 成员，不能靶叶子兜底），其余留空走叶子行 `generic` 兜底那条路。
            let nouns = if target == "17496/105799" {
                ("BOX".to_string(), "CWALL".to_string())
            } else {
                (String::new(), String::new())
            };
            for pass in ["cold", "warm"] {
                match run(&db, meshes_dir.clone(), &params, nouns.clone()).await {
                    Ok(resp) => {
                        let r = resp.result.as_ref();
                        let dbg = resp.debug.as_ref();
                        eprintln!(
                            "[{label}] {pass}: src {} {}×{}tri | tgt {} {}×{}tri | pairs {}/{} eval/pruned={}/{} | {} | timing load={}ms query={}ms total={}ms | warnings={:?}",
                            resp.source.noun,
                            resp.source.leaf_count,
                            resp.source.triangle_count,
                            resp.target.noun,
                            resp.target.leaf_count,
                            resp.target.triangle_count,
                            dbg.map(|d| d.pairs_total).unwrap_or_default(),
                            dbg.map(|d| d.pairs_total).unwrap_or_default(),
                            dbg.map(|d| d.pairs_evaluated).unwrap_or_default(),
                            dbg.map(|d| d.pairs_pruned).unwrap_or_default(),
                            match r {
                                Some(r) => format!(
                                    "distance {:.2} mm intersects={} face={:?}/{} perpendicular={} src_leaf={} tgt_leaf={} {} vector=({:.1},{:.1},{:.1})",
                                    r.distance_mm,
                                    r.intersects,
                                    r.target_face.as_ref().map(|f| f.kind),
                                    r.target_face.as_ref().map(|f| f.confidence).unwrap_or("-"),
                                    r.perpendicular
                                        .as_ref()
                                        .map(|p| format!("{:.2}", p.distance_mm))
                                        .unwrap_or_else(|| "null".into()),
                                    r.source_leaf_refno,
                                    r.target_leaf_refno,
                                    r.target_leaf_noun,
                                    r.vector.dx,
                                    r.vector.dy,
                                    r.vector.dz,
                                ),
                                None => "result=null".to_string(),
                            },
                            resp.timing_ms.load,
                            resp.timing_ms.query,
                            resp.timing_ms.total,
                            resp.warnings,
                        );
                        if let Some(r) = r {
                            assert!(r.distance_mm.is_finite() && r.distance_mm >= 0.0, "{label}");
                        }
                    }
                    Err(error) => {
                        eprintln!("[{label}] {pass}: ERROR {error:?}");
                        failures.push(format!("{label}: {error:?}"));
                        break;
                    }
                }
            }
        }
        assert!(failures.is_empty(), "live pairs failed: {failures:#?}");
    }

    #[test]
    fn bounded_lru_cache_evicts_oldest_without_whole_map_wipe() {
        let cache: BoundedLruCache<u32, u32> = BoundedLruCache::new(8);
        for i in 0..8u32 {
            cache.insert(i, i * 10);
        }
        assert_eq!(cache.len(), 8);
        for hot in 0..4u32 {
            assert_eq!(cache.get(&hot), Some(hot * 10));
        }
        cache.insert(8, 80);
        cache.insert(9, 90);
        assert!(cache.len() <= 8, "cache len must stay bounded at cap: {}", cache.len());
        assert!(cache.len() >= 6, "eviction must drop only the oldest slice, not wipe: {}", cache.len());
        for hot in 0..4u32 {
            assert_eq!(cache.get(&hot), Some(hot * 10), "hot key {hot} must survive eviction");
        }
        assert_eq!(cache.get(&4), None, "coldest key 4 should be evicted");
        assert_eq!(cache.get(&5), None, "second-coldest key 5 should be evicted");
        let (hits, misses, evictions) = cache.stats();
        assert_eq!(hits, 8);
        assert_eq!(misses, 2);
        assert_eq!(evictions, 2);
    }

    #[test]
    fn bounded_lru_cache_handles_cap_one_and_drains_overshoot() {
        let tiny: BoundedLruCache<u32, u32> = BoundedLruCache::new(1);
        tiny.insert(1, 10);
        tiny.insert(2, 20);
        assert_eq!(tiny.len(), 1);
        assert_eq!(tiny.get(&2), Some(20));
        assert_eq!(tiny.get(&1), None);

        let cache: BoundedLruCache<u32, u32> = BoundedLruCache::new(8);
        for i in 0..14u32 {
            cache.map.insert(i, (i * 10, AtomicU64::new(u64::from(i + 1))));
        }
        cache.evict_oldest();
        assert_eq!(cache.len(), 6, "overshoot must drain down to 75% capacity");
        for cold in 0..8u32 {
            assert_eq!(cache.get(&cold), None, "cold key {cold} should be drained");
        }
        for hot in 8..14u32 {
            assert_eq!(cache.get(&hot), Some(hot * 10), "newest key {hot} must survive");
        }
    }

    fn point_triangle_dist_sq_f64(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
        let sub = |u: [f64; 3], v: [f64; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
        let dot = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        let ab = sub(b, a);
        let ac = sub(c, a);
        let ap = sub(p, a);
        let (d1, d2) = (dot(ab, ap), dot(ac, ap));
        if d1 <= 0.0 && d2 <= 0.0 { return dot(ap, ap); }
        let bp = sub(p, b);
        let (d3, d4) = (dot(ab, bp), dot(ac, bp));
        if d3 >= 0.0 && d4 <= d3 { return dot(bp, bp); }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            let q = [a[0] + ab[0] * v, a[1] + ab[1] * v, a[2] + ab[2] * v];
            return dot(sub(p, q), sub(p, q));
        }
        let cp = sub(p, c);
        let (d5, d6) = (dot(ab, cp), dot(ac, cp));
        if d6 >= 0.0 && d5 <= d6 { return dot(cp, cp); }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            let q = [a[0] + ac[0] * w, a[1] + ac[1] * w, a[2] + ac[2] * w];
            return dot(sub(p, q), sub(p, q));
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            let bc = sub(c, b);
            let q = [b[0] + bc[0] * w, b[1] + bc[1] * w, b[2] + bc[2] * w];
            return dot(sub(p, q), sub(p, q));
        }
        let denom = 1.0 / (va + vb + vc);
        let (v, w) = (vb * denom, vc * denom);
        let q = [a[0] + ab[0] * v + ac[0] * w, a[1] + ab[1] * v + ac[1] * w, a[2] + ab[2] * v + ac[2] * w];
        dot(sub(p, q), sub(p, q))
    }

    fn seg_seg_dist_sq_f64(p1: [f64; 3], q1: [f64; 3], p2: [f64; 3], q2: [f64; 3]) -> f64 {
        let sub = |u: [f64; 3], v: [f64; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
        let dot = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        let (d1, d2, r) = (sub(q1, p1), sub(q2, p2), sub(p1, p2));
        let (a, e, f) = (dot(d1, d1), dot(d2, d2), dot(d2, r));
        let (s, t) = if a <= 1e-18 && e <= 1e-18 { (0.0, 0.0) }
        else if a <= 1e-18 { (0.0, (f / e).clamp(0.0, 1.0)) }
        else {
            let c = dot(d1, r);
            if e <= 1e-18 { ((-c / a).clamp(0.0, 1.0), 0.0) }
            else {
                let b = dot(d1, d2);
                let denom = a * e - b * b;
                let mut s = if denom != 0.0 { ((b * f - c * e) / denom).clamp(0.0, 1.0) } else { 0.0 };
                let mut t = (b * s + f) / e;
                if t < 0.0 { t = 0.0; s = (-c / a).clamp(0.0, 1.0); }
                else if t > 1.0 { t = 1.0; s = ((b - c) / a).clamp(0.0, 1.0); }
                (s, t)
            }
        };
        let d = [p1[0] + d1[0] * s - (p2[0] + d2[0] * t), p1[1] + d1[1] * s - (p2[1] + d2[1] * t), p1[2] + d1[2] * s - (p2[2] + d2[2] * t)];
        dot(d, d)
    }

    fn brute_force_tri_mesh_distance_f64(a: &TriMesh, b: &TriMesh) -> f64 {
        let to_f64 = |p: &Point<Real>| [p.x as f64, p.y as f64, p.z as f64];
        let mut best_sq = f64::INFINITY;
        for ta in a.triangles() {
            let va = [to_f64(&ta.a), to_f64(&ta.b), to_f64(&ta.c)];
            for tb in b.triangles() {
                let vb = [to_f64(&tb.a), to_f64(&tb.b), to_f64(&tb.c)];
                for p in va { best_sq = best_sq.min(point_triangle_dist_sq_f64(p, vb[0], vb[1], vb[2])); }
                for p in vb { best_sq = best_sq.min(point_triangle_dist_sq_f64(p, va[0], va[1], va[2])); }
                for i in 0..3 {
                    for j in 0..3 {
                        best_sq = best_sq.min(seg_seg_dist_sq_f64(va[i], va[(i + 1) % 3], vb[j], vb[(j + 1) % 3]));
                    }
                }
            }
        }
        best_sq.sqrt()
    }

    fn sloped_prism_mesh(x0: f32, x1: f32, y0: f32, y1: f32, z0_bot: f32, z1_bot: f32, h: f32) -> TriMesh {
        let verts = vec![
            Point::new(x0, y0, z0_bot), Point::new(x1, y0, z1_bot),
            Point::new(x1, y1, z1_bot), Point::new(x0, y1, z0_bot),
            Point::new(x0, y0, z0_bot + h), Point::new(x1, y0, z1_bot + h),
            Point::new(x1, y1, z1_bot + h), Point::new(x0, y1, z0_bot + h),
        ];
        let idx = vec![
            [0, 2, 1], [0, 3, 2], [4, 5, 6], [4, 6, 7],
            [0, 1, 5], [0, 5, 4], [2, 3, 7], [2, 7, 6],
            [1, 2, 6], [1, 6, 5], [0, 4, 7], [0, 7, 3],
        ];
        TriMesh::with_flags(verts, idx, TriMeshFlags::empty())
    }

    #[test]
    fn repro_vertical_sloped_pipe_finds_minimum_vertical_clearance() {
        let slab = leaf("1_1", "FLOOR", box_mesh([0.0, 0.0, 0.0], [1000.0, 1000.0, 100.0]));
        let sloped = leaf("1_2", "TUBI", sloped_prism_mesh(100.0, 900.0, 450.0, 550.0, 200.0, 800.0, 100.0));
        let outcome = surface_clearance_vertical(&[sloped], &[slab], opts());
        let hit = outcome.hit.expect("must produce vertical hit");
        assert!(!hit.intersects);
        assert!(
            approx(hit.distance, 100.0, 1.0),
            "sloped pipe minimum vertical gap over slab is 100.0 mm, got {} mm (witness={})",
            hit.distance,
            hit.witness,
        );
    }

    #[test]
    fn repro_vertical_perforated_floor_hits_solid_slab_around_center_hole() {
        let hole_slab_mesh = merged_mesh(
            merged_mesh(
                box_mesh([0.0, 0.0, 0.0], [400.0, 1000.0, 100.0]),
                box_mesh([600.0, 0.0, 0.0], [1000.0, 1000.0, 100.0]),
            ),
            merged_mesh(
                box_mesh([400.0, 0.0, 0.0], [600.0, 400.0, 100.0]),
                box_mesh([400.0, 600.0, 0.0], [600.0, 1000.0, 100.0]),
            ),
        );
        let slab = leaf("1_10", "FLOOR", hole_slab_mesh);
        let pipe = leaf("1_11", "TUBI", box_mesh([200.0, 450.0, 250.0], [800.0, 550.0, 300.0]));
        let outcome = surface_clearance_vertical(&[pipe], &[slab], opts());
        let hit = outcome.hit.expect("must produce vertical hit");
        assert!(
            outcome.warnings.is_empty() && hit.witness == "vertical-ray",
            "pipe spans solid floor around center hole, must not miss: witness={} warnings={:?}",
            hit.witness,
            outcome.warnings,
        );
        assert!(approx(hit.distance, 150.0, 0.5), "expected 150 mm, got {}", hit.distance);
    }

    #[test]
    fn repro_large_world_coords_surface_and_point_to_surface_precision() {
        let shift = [1_000_000.0_f32, 1_000_000.0, 50_000.0];
        let yaw_wall = yawed_box_mesh(
            [shift[0] + 100.0, shift[1] - 500.0, shift[2]],
            [shift[0] + 300.0, shift[1] + 500.0, shift[2] + 3000.0],
            [shift[0] + 100.0, shift[1]],
            23.0,
        );
        let src_box = yawed_box_mesh(
            [shift[0] - 212.5, shift[1] - 100.0, shift[2] + 500.0],
            [shift[0] + 87.5, shift[1] + 100.0, shift[2] + 800.0],
            [shift[0] + 100.0, shift[1]],
            23.0,
        );
        let f64_ref = brute_force_tri_mesh_distance_f64(&src_box, &yaw_wall) as f32;
        let outcome = surface_clearance(
            &[leaf("1_20", "BOX", src_box)],
            &[leaf("1_21", "WALL", yaw_wall.clone())],
            opts(),
        );
        let hit = outcome.hit.expect("large coord hit");
        let dist_err = (hit.distance - f64_ref).abs();
        let perp = hit.perpendicular.expect("large coord yawed wall should have perpendicular");
        let perp_err = (perp.distance - f64_ref).abs();
        let p2s = point_to_surface(hit.source_point, &[leaf("1_21", "WALL", yaw_wall)], 50_000.0)
            .expect("point_to_surface hit");
        let p2s_err = (p2s.distance - f64_ref).abs();
        eprintln!(
            "[large-coord-diag] f64_ref={f64_ref:.6} surface_dist={:.6} (err={dist_err:.6}) perp_dist={:.6} (err={perp_err:.6}) p2s_dist={:.6} (err={p2s_err:.6}) face={:?}",
            hit.distance, perp.distance, p2s.distance, hit.target_face.map(|f| f.kind),
        );
        assert!(dist_err <= 0.1, "surface_clearance vs f64_ref err={dist_err}");
        assert!(perp_err <= 0.5, "perpendicular vs f64_ref err={perp_err}");
        assert!(p2s_err <= 0.1, "point_to_surface vs f64_ref err={p2s_err}");
    }

    #[test]
    fn vertical_sloped_pipe_penetrating_away_from_center_reports_intersect() {
        let slab = leaf("1_30", "FLOOR", box_mesh([0.0, 0.0, 0.0], [1000.0, 1000.0, 100.0]));
        let sloped = leaf(
            "1_31",
            "TUBI",
            sloped_prism_mesh(100.0, 900.0, 450.0, 550.0, 50.0, 450.0, 40.0),
        );
        let out = surface_clearance_vertical(&[sloped], &[slab], opts());
        let hit = out.hit.expect("hit");
        assert!(hit.intersects, "end inside [0,100] must intersect: {hit:?}");
        assert_eq!(hit.distance, 0.0);
    }
}
