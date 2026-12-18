use std::collections::HashSet;

use aios_core::{RefU64, RefnoEnum};
use glam::Vec3;
use parry3d::bounding_volume::Aabb;
use serde::{Deserialize, Serialize};

pub const SPEC_VALUE_OTHER: i64 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitRoot {
    pub refno: RefU64,
    pub noun: String,
    pub name: String,
}

pub trait ElementAttributes: Send + Sync {
    fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
        self.unit_root_of(refno)
            .filter(|unit| unit.noun == "BRAN")
            .map(|unit| unit.refno)
    }
    fn dbnum_of(&self, refno: RefU64) -> Option<u32>;
    fn name_of(&self, refno: RefU64) -> Option<String>;
    fn spec_value_of(&self, _refno: RefU64) -> i64 { SPEC_VALUE_OTHER }
    fn unit_root_of(&self, _refno: RefU64) -> Option<UnitRoot> { None }
    fn noun_of(&self, _refno: RefU64) -> Option<String> { None }
    fn attr_string_of(&self, _refno: RefU64, _key: &str) -> Option<String> { None }
    /// 属主链上首个指定 `noun`（如 `"SITE"` / `"ZONE"` / `"PIPE"`）祖先的 `(refno, name)`。
    fn ancestor_of_noun(&self, _refno: RefU64, _noun: &str) -> Option<(RefU64, String)> { None }
    /// 直接属主（`OWNER`），用于沿父级链折叠方向矩阵。
    fn owner_of(&self, _refno: RefU64) -> Option<RefU64> { None }
    /// 直接子元素 `(refno, uppercase_noun)` 列表；用于采集墙板名下未入正体空间树的负几何孔洞（#428）与遍历 `ISPE` 选型树（#426）。
    fn children_of(&self, _parent: RefU64) -> Vec<(RefU64, String)> { Vec::new() }
    /// 孔洞校验需要区分空子集与读取失败。
    fn try_children_of(&self, parent: RefU64) -> anyhow::Result<Vec<(RefU64, String)>> {
        Ok(self.children_of(parent))
    }
    /// 按 E3D 保温等级规范 `ISPE`（`SPEC -> SELE -> SPCO -> CATR.PARA[1]`，径向厚度 = `0.5 * PARA[1]`）
    /// 解析保温层径向厚度（mm，#426）。缺省直接遍历 `children_of` + `attr_string_of`；生产实现带按会话换代的记忆缓存。
    fn resolve_ispe_mm(&self, ispe: RefU64, temp_c: Option<f64>, bore_mm: Option<f64>) -> Option<f32> {
        walk_ispe_spec_tree(self, ispe, temp_c, bore_mm, 0)
    }
    /// 当前数据源会话代次（生产实现返回 >0；单测桩缺省为 0）。
    fn lineage_epoch(&self) -> u64 { 0 }
}

/// 遍历 E3D `ISPE` 规范树（`SPEC -> SELE* -> SPCO -> CATR(SCOM).PARA[0]`），返回径向保温层厚度 `0.5 * PARA[0]`（mm）。
pub fn walk_ispe_spec_tree<A: ElementAttributes + ?Sized>(
    attrs: &A,
    node_ref: RefU64,
    temp_c: Option<f64>,
    bore_mm: Option<f64>,
    depth: usize,
) -> Option<f32> {
    if depth > 8 || node_ref == RefU64(0) {
        return None;
    }
    let ques = attrs
        .attr_string_of(node_ref, "QUES")
        .unwrap_or_default()
        .trim().to_ascii_uppercase();
    let raw_children: Vec<(RefU64, String)> = attrs
        .children_of(node_ref)
        .into_iter()
        .filter(|(_, noun)| matches!(noun.as_str(), "SELE" | "SPCO"))
        .collect();
    if raw_children.is_empty() {
        return None;
    }

    let parse_num = |r: RefU64, k: &str| -> Option<f64> {
        attrs
            .attr_string_of(r, k)?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
    };
    let range_dist = |val: f64, lo: f64, hi: f64| -> f64 {
        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        if val < a {
            a - val
        } else if val > b {
            val - b
        } else {
            0.0
        }
    };

    let ordered_candidates: Vec<(RefU64, String)> = if ques == "TYPE" {
        let matched: Vec<_> = raw_children
            .iter()
            .filter(|(r, _)| {
                let tans = attrs
                    .attr_string_of(*r, "TANS")
                    .unwrap_or_default()
                    .trim().to_ascii_uppercase();
                tans.is_empty() || tans == "ANY" || tans == "INSU"
            })
            .cloned().collect();
        if matched.is_empty() {
            raw_children
        } else {
            matched
        }
    } else if ques == "TEMP" {
        let probe_t = temp_c.unwrap_or(0.0);
        let mut scored: Vec<(f64, usize, (RefU64, String))> = raw_children
            .into_iter()
            .enumerate()
            .map(|(idx, (r, n))| {
                let answ = parse_num(r, "ANSW").unwrap_or(f64::NEG_INFINITY);
                let maxa = parse_num(r, "MAXA").unwrap_or(f64::INFINITY);
                let d = range_dist(probe_t, answ, maxa);
                (d, idx, (r, n))
            })
            .collect();
        scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, item)| item).collect()
    } else if ques.contains("BOR") {
        let probe_b = bore_mm.unwrap_or(0.0);
        let mut scored: Vec<(f64, usize, (RefU64, String))> = raw_children
            .into_iter()
            .enumerate()
            .map(|(idx, (r, n))| {
                let answ = parse_num(r, "ANSW").unwrap_or(0.0);
                let maxa = parse_num(r, "MAXA").unwrap_or(f64::INFINITY);
                let d = if probe_b > 0.0 {
                    range_dist(probe_b, answ, maxa)
                } else {
                    0.0
                };
                (d, idx, (r, n))
            })
            .collect();
        scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, item)| item).collect()
    } else {
        raw_children
    };

    for (child_ref, child_noun) in ordered_candidates {
        if child_noun == "SPCO" {
            let Some(catr_str) = attrs.attr_string_of(child_ref, "CATR") else {
                continue;
            };
            let Ok(catr_ref) = std::str::FromStr::from_str(catr_str.trim()) else {
                continue;
            };
            if catr_ref == RefU64(0) {
                continue;
            }
            if let Some(para_str) = attrs.attr_string_of(catr_ref, "PARA")
                && let Some(first_tok) = para_str
                    .split([',', ' '])
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                && let Ok(diam_add) = first_tok.parse::<f32>()
            {
                let radial = 0.5 * diam_add;
                if radial.is_finite() && radial > 0.0 {
                    return Some(radial);
                }
            }
        } else if let Some(mm) = walk_ispe_spec_tree(attrs, child_ref, temp_c, bore_mm, depth + 1) {
            return Some(mm);
        }
    }
    None
}

pub use aios_surface_clearance::aabb_min_distance;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PointJson {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl From<Vec3> for PointJson {
    fn from(point: Vec3) -> Self {
        Self { x: point.x, y: point.y, z: point.z, }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AabbJson {
    pub min: PointJson,
    pub max: PointJson,
}

impl From<&Aabb> for AabbJson {
    fn from(aabb: &Aabb) -> Self {
        Self {
            min: PointJson { x: aabb.mins.x, y: aabb.mins.y, z: aabb.mins.z, },
            max: PointJson { x: aabb.maxs.x, y: aabb.maxs.y, z: aabb.maxs.z, },
        }
    }
}

#[derive(Debug, Clone)]
pub struct RoomPanels {
    pub room: RefnoEnum,
    pub room_num: String,
    pub panels: Vec<RefnoEnum>,
}

#[derive(Debug, Clone, Default)]
pub struct RoomPanelMap {
    pub rooms: Vec<RoomPanels>,
    pub all_panels: HashSet<RefnoEnum>,
}

impl RoomPanelMap {
    pub fn room_num_of(&self, panel: RefnoEnum) -> Option<&str> {
        self.rooms
            .iter()
            .find(|room| room.panels.contains(&panel))
            .map(|room| room.room_num.as_str())
    }

    pub fn room_of_panel(&self, panel: RefnoEnum) -> Option<&RoomPanels> {
        self.rooms.iter().find(|room| room.panels.contains(&panel))
    }
}

/// 规则校验数据就绪四态结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    /// 前置数据完整，可执行全量规则校验。
    Passed,
    /// 可执行校验，但存在部分覆盖缺失或滞后（如水位落后、缺网格、部分命名/UDA 未命中）。
    Degraded,
    /// 关键前置条件缺失（如空间树未就绪、存在写库中的 dbnum、无已注册设计库），不建议直接评判。
    Uncheckable,
    /// 探针执行失败或水位不变量损坏（如 `model_sesno > applied_sesno`）。
    Failed,
}

impl ReadinessStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Degraded => "degraded",
            Self::Uncheckable => "uncheckable",
            Self::Failed => "failed",
        }
    }

    pub fn worst(self, other: Self) -> Self {
        if other > self { other } else { self }
    }
}

/// 单个 `dbnum` 的双水位与写入状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbnumWatermarkSnapshot {
    pub dbnum: u32,
    pub owner_project: String,
    pub db_type: String,
    pub initialized: bool,
    pub applied_sesno: i32,
    pub model_sesno: i32,
    pub file_latest_sesno: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_status: Option<String>,
}

impl DbnumWatermarkSnapshot {
    pub fn is_design_db(&self) -> bool { self.db_type.is_empty() || self.db_type.eq_ignore_ascii_case("DESI") }

    pub fn is_writing(&self) -> bool { self.write_status.as_deref() == Some("writing") }

    pub fn has_invalid_watermark(&self) -> bool {
        self.model_sesno > self.applied_sesno
    }

    pub fn has_model_debt(&self) -> bool {
        self.is_design_db() && self.initialized && self.applied_sesno > self.model_sesno
    }
}

/// BRAN / 房间 / 属性三族共用的规则目录行结构。
#[derive(Debug, serde::Serialize)]
pub struct SimpleRuleCatalogRow {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
}

/// 按规则 id 子集筛选内置规则表；`None` 或空切片返回全部规则，未知 id 单独归集进 warnings。
pub(crate) fn select_rules_by_id<'a, R: 'static>(
    all: &'a [R],
    ids: Option<&[String]>,
    get_id: fn(&R) -> &'static str,
) -> (Vec<&'a R>, Vec<String>) {
    let Some(ids) = ids.filter(|ids| !ids.is_empty()) else {
        return (all.iter().collect(), Vec::new());
    };
    let mut rules = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match all.iter().find(|r| get_id(r) == id) {
            Some(rule) => rules.push(rule),
            None => unknown.push(id.clone()),
        }
    }
    (rules, unknown)
}
