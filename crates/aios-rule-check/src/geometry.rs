//! 空间规则几何度量、方位角解析、设备并集与命名/范围谓词辅助（从 crate 根拆分）。

use std::collections::{HashMap, HashSet};

use aios_core::RefU64;
use aios_core::accel_tree::acceleration_tree::RStarBoundingBox;
use parry3d::bounding_volume::Aabb;
use parry3d::math::{Point, Vector};
use serde::{Deserialize, Serialize};

use crate::spec::{
    CABLE_TRAY_NOUNS, CabinetFace, CmpOp, DUCT_NOUNS, ELEC_SPEC_VALUES, EQUI_NOUNS, FLOOR_NOUNS,
    FUNCTION_ATTR_KEYS, MeasureMode, NamePredicate, PIPE_NOUNS, PairExclusion, RuleSpec,
    STRUCTURE_NOUNS, SetSpec, TargetSpec, YKSX_ATTR_KEYS,
};
use crate::{ElementAttributes, Item, aabb_min_distance, expand, precise, room_rules};

/// 返回本批规则需要捞取的 noun 白名单；任一规则含 `TargetSpec::AnyOther`、或要按设备合并名下基本体时
/// 返回 `None`（全量捞取）。
pub(crate) fn all_nouns(rules: &[&'static RuleSpec]) -> Option<HashSet<String>> {
    if rules.iter().any(|rule| rule_needs_equipment(rule)) {
        return None;
    }
    let mut set = HashSet::new();
    for rule in rules {
        set.extend(rule.source.nouns.iter().map(|s| s.to_string()));
        match rule.target {
            TargetSpec::Set(target) => {
                set.extend(target.nouns.iter().map(|s| s.to_string()));
            }
            TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_) => return None,
            TargetSpec::SameAsSource => {}
        }
    }
    Some(set)
}

pub(crate) fn is_equipment_set(spec: &SetSpec) -> bool { spec.nouns.iter().any(|noun| EQUI_NOUNS.contains(noun)) }

/// 规则的源集或目标集含设备（EQUI / EQUIP）。设备在空间树上没有自己的条目，几何挂在名下的基本体
/// （BOX / CYLI / NOZZ…）上，要按设备合并（[`equipment_unions`]）。
pub(crate) fn rule_needs_equipment(rule: &RuleSpec) -> bool {
    is_equipment_set(&rule.source)
        || matches!(rule.target, TargetSpec::Set(spec) if is_equipment_set(&spec))
}

pub(crate) fn aabb_union(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(
        Point::new(a.mins.x.min(b.mins.x), a.mins.y.min(b.mins.y), a.mins.z.min(b.mins.z)),
        Point::new(a.maxs.x.max(b.maxs.x), a.maxs.y.max(b.maxs.y), a.maxs.z.max(b.maxs.z)),
    )
}

/// 按所属设备合并树条目的盒：键是最近的 EQUI 祖先，值是名下全部条目盒的并集。管道、风管、桥架与
pub(crate) fn equipment_unions(entries: &[Item], attrs: &dyn ElementAttributes) -> HashMap<RefU64, Aabb> {
    equipment_unions_from(
        entries.iter().map(|e| (e.refno, e.noun.as_str(), e.aabb)),
        attrs,
    )
}

pub(crate) fn is_non_equipment_child_noun(noun: &str) -> bool {
    EQUI_NOUNS.contains(&noun)
        || noun == precise::TUBE_UNION_NOUN
        || PIPE_NOUNS.contains(&noun)
        || DUCT_NOUNS.contains(&noun)
        || CABLE_TRAY_NOUNS.contains(&noun)
        || STRUCTURE_NOUNS.contains(&noun)
}

/// 判断空间条目 `cand` 是否与合并后的设备 `item`（或反向）属于同一台 `EQUI`。
/// 设备在 `TargetSpec::AnyOther` / 全库树里会遇到自己名下的 `BOX`/`CYLI`/`NOZZ` 等基本体，
pub(crate) fn is_same_equipment_member(item: &Item, cand: &RStarBoundingBox, attrs: &dyn ElementAttributes) -> bool {
    if EQUI_NOUNS.contains(&item.noun.as_str()) && !is_non_equipment_child_noun(&cand.noun) {
        return attrs
            .ancestor_of_noun(cand.refno, "EQUI")
            .is_some_and(|(eq, _)| eq == item.refno);
    }
    if EQUI_NOUNS.contains(&cand.noun.as_str()) && !is_non_equipment_child_noun(&item.noun) {
        return attrs
            .ancestor_of_noun(item.refno, "EQUI")
            .is_some_and(|(eq, _)| eq == cand.refno);
    }
    false
}

/// [`equipment_unions`] 的通用形：房间规则的条目类型不同，也走这一份。
pub(crate) fn equipment_unions_from<'a>(
    entries: impl Iterator<Item = (RefU64, &'a str, Aabb)>,
    attrs: &dyn ElementAttributes,
) -> HashMap<RefU64, Aabb> {
    let mut unions: HashMap<RefU64, Aabb> = HashMap::new();
    for (refno, noun, aabb) in entries {
        if is_non_equipment_child_noun(noun) {
            continue;
        }
        let Some((equipment, _)) = attrs.ancestor_of_noun(refno, "EQUI") else {
            continue;
        };
        unions
            .entry(equipment)
            .and_modify(|merged| *merged = aabb_union(merged, &aabb))
            .or_insert(aabb);
    }
    unions
}

pub(crate) fn bran_of(item: &Item, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    item.bran_hint.or_else(|| attrs.branch_root_of(item.refno))
}

/// 目标侧树条目的所属 BRAN：隐式管身并集盒的 `refno` 本身就是 BRAN refno，避免与同 BRAN 成员误判跨管违规。
pub(crate) fn target_bran_of(cand: &RStarBoundingBox, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    if cand.noun == "TUBI" {
        Some(cand.refno)
    } else {
        attrs.branch_root_of(cand.refno)
    }
}

pub(crate) fn passes(op: CmpOp, measured: f32, threshold: f64) -> bool {
    let m = measured as f64;
    match op {
        CmpOp::Gt => m > threshold,
        CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. } => m >= threshold,
        CmpOp::Lte => m <= threshold,
        CmpOp::Eq { tol_mm } => (m - threshold).abs() <= tol_mm,
        CmpOp::Range { min_mm, max_mm } => m >= min_mm && m <= max_mm,
        CmpOp::OneOf { values_mm, tol_mm } => values_mm.iter().any(|&v| (m - v).abs() <= tol_mm),
        CmpOp::OutsideForbiddenRange {
            min_exclusive_mm,
            max_exclusive_mm,
        } => m <= min_exclusive_mm || m >= max_exclusive_mm,
    }
}

pub(crate) fn margin_for(op: CmpOp, measured: f32, threshold: f64) -> f32 {
    match op {
        CmpOp::Range { min_mm, max_mm } => {
            if (measured as f64) < min_mm {
                measured - min_mm as f32
            } else if (measured as f64) > max_mm {
                measured - max_mm as f32
            } else {
                0.0
            }
        }
        CmpOp::OneOf { values_mm, .. } => {
            let nearest = values_mm
                .iter()
                .copied()
                .min_by(|a, b| {
                    ((measured as f64) - *a)
                        .abs()
                        .total_cmp(&((measured as f64) - *b).abs())
                })
                .unwrap_or(threshold);
            measured - nearest as f32
        }
        CmpOp::OutsideForbiddenRange {
            max_exclusive_mm, ..
        } => measured - max_exclusive_mm as f32,
        _ => measured - threshold as f32,
    }
}

pub(crate) fn xy_overlaps(a: &Aabb, b: &Aabb) -> bool {
    a.mins.x <= b.maxs.x && a.maxs.x >= b.mins.x && a.mins.y <= b.maxs.y && a.maxs.y >= b.mins.y
}

pub(crate) fn xy_min_distance(a: &Aabb, b: &Aabb) -> f32 {
    let dx = (a.mins.x - b.maxs.x).max(b.mins.x - a.maxs.x).max(0.0);
    let dy = (a.mins.y - b.maxs.y).max(b.mins.y - a.maxs.y).max(0.0);
    dx.hypot(dy)
}

/// 成员水平主轴单位向量（XY 平面）：优先读 `AXIS`/`DIR`/`ORI` 属性，缺省取包围盒水平较长边。
pub(crate) fn horizontal_axis_xy(aabb: &Aabb, refno: RefU64, attrs: &dyn ElementAttributes) -> [f32; 2] {
    for key in ["AXIS", "DIR", "ORI"] {
        if let Some(raw) = attrs.attr_string_of(refno, key)
            && let Some(v) = if key.eq_ignore_ascii_case("ORI") {
                parse_cardinal_or_pdms_z_dir(&raw)
            } else {
                parse_dir_vec3(&raw)
            }
        {
            let h = v[0].hypot(v[1]);
            if h > 1.0e-4 {
                return [v[0] / h, v[1] / h];
            }
        }
    }
    let ext = aabb.extents();
    if ext.x >= ext.y {
        [1.0, 0.0]
    } else {
        [0.0, 1.0]
    }
}

/// 两水平无向轴线之间的锐夹角（度，落在 `[0, 90]`）。
pub(crate) fn xy_angle_deg(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dot = (a[0] * b[0] + a[1] * b[1]).abs().clamp(0.0, 1.0);
    dot.acos().to_degrees()
}

/// 两个 AABB 在给定水平单位轴 `axis` 上的投影区间是否重叠（区分并排平行与首尾串联）。
pub(crate) fn proj_overlaps_along_xy(a: &Aabb, b: &Aabb, axis: [f32; 2]) -> bool {
    let proj = |box_: &Aabb| -> (f32, f32) {
        let min_x = if axis[0] >= 0.0 {
            box_.mins.x
        } else {
            box_.maxs.x
        };
        let max_x = if axis[0] >= 0.0 {
            box_.maxs.x
        } else {
            box_.mins.x
        };
        let min_y = if axis[1] >= 0.0 {
            box_.mins.y
        } else {
            box_.maxs.y
        };
        let max_y = if axis[1] >= 0.0 {
            box_.maxs.y
        } else {
            box_.mins.y
        };
        (min_x * axis[0] + min_y * axis[1], max_x * axis[0] + max_y * axis[1])
    };
    let (a0, a1) = proj(a);
    let (b0, b1) = proj(b);
    a0 <= b1 && a1 >= b0
}

/// 机柜正面朝向（水平单位向量）：优先读 `dir_attrs`（如 `FRONT_DIR`/`DIR`/`ORI`），
pub(crate) fn resolve_cabinet_front_xy(
    aabb: &Aabb,
    refno: RefU64,
    dir_attrs: &[&str],
    attrs: &dyn ElementAttributes,
) -> [f32; 2] {
    for &key in dir_attrs {
        if let Some(raw) = attrs.attr_string_of(refno, key)
            && let Some(v) = if key.eq_ignore_ascii_case("ORI") {
                parse_cardinal_or_pdms_z_dir(&raw)
            } else {
                parse_dir_vec3(&raw)
            }
        {
            let h = v[0].hypot(v[1]);
            if h > 1.0e-4 {
                return [v[0] / h, v[1] / h];
            }
        }
    }
    let ext = aabb.extents();
    if ext.x >= ext.y {
        [0.0, -1.0]
    } else {
        [-1.0, 0.0]
    }
}

/// 解析 3D 坐标/向量字符串（支持 `x,y,z`、`x y z`、`[x, y, z]`、`(x, y, z)`）。
pub(crate) fn parse_point_vec3(raw: &str) -> Option<[f32; 3]> {
    let trimmed = raw.trim().trim_start_matches(['[', '(']).trim_end_matches([']', ')']).trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }
    let x: f32 = parts[0].parse().ok()?;
    let y: f32 = parts[1].parse().ok()?;
    let z: f32 = parts[2].parse().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

pub(crate) fn normalize_dir3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len <= 1.0e-6 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

/// 检查大写文本中是否含非字母数字边界的编码（如 `H2` 命中 `ZD_FLUID=H2`/`H2-HYDROGEN`，而不误命中 `H2O`）。
pub(crate) fn has_token_code(text_upper: &str, code_upper: &str) -> bool {
    let bytes = text_upper.as_bytes();
    let code_bytes = code_upper.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }
    for start in 0..=bytes.len() - code_bytes.len() {
        if &bytes[start..start + code_bytes.len()] != code_bytes {
            continue;
        }
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let end = start + code_bytes.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

/// 检查大写文本中是否含非英文字母边界的编码（如 `KD` 命中 `-KD-` / `KD01` 而不误命中 `NOKD`）。
pub(crate) fn has_delimited_code(text_upper: &str, code_upper: &str) -> bool {
    let bytes = text_upper.as_bytes();
    let code_bytes = code_upper.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }
    for start in 0..=bytes.len() - code_bytes.len() {
        if &bytes[start..start + code_bytes.len()] != code_bytes {
            continue;
        }
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
        let end = start + code_bytes.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

/// 从 `KEY=VALUE;KEY2=VALUE2` 格式字符串中提取指定键的值（大小写不敏感）。
pub(crate) fn extract_kv_tag<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    for seg in raw.split([';', ',', '\n', '\r']) {
        for tok in seg.split_whitespace() {
            if let Some((k, v)) = tok.split_once('=')
                && k.trim().eq_ignore_ascii_case(key)
            {
                let cleaned = v.trim().trim_matches(&['\'', '"'][..]);
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

pub(crate) fn parse_cardinal_word(token: &str) -> Option<[f32; 3]> {
    match token.trim().to_ascii_uppercase().as_str() {
        "U" | "UP" | "+Z" | "Z" => Some([0.0, 0.0, 1.0]),
        "D" | "DOWN" | "-Z" => Some([0.0, 0.0, -1.0]),
        "E" | "EAST" | "+X" | "X" => Some([1.0, 0.0, 0.0]),
        "W" | "WEST" | "-X" => Some([-1.0, 0.0, 0.0]),
        "N" | "NORTH" | "+Y" | "Y" => Some([0.0, 1.0, 0.0]),
        "S" | "SOUTH" | "-Y" => Some([0.0, -1.0, 0.0]),
        _ => None,
    }
}

/// 仅从 PDMS 轴向词、`DIR=<轴向>` 或复合朝向串（如 `Y IS E AND Z IS N WRT /*`）解析方向，
/// 绝不把 Dabacon 三元欧拉角 `ORI`（`rx,ry,rz`）误当笛卡尔向量。
pub(crate) fn parse_cardinal_or_pdms_z_dir(raw: &str) -> Option<[f32; 3]> {
    let trimmed = raw.trim();
    if let Some(dir) = parse_cardinal_word(trimmed) {
        return Some(dir);
    }
    if let Some(kv) = extract_kv_tag(trimmed, "DIR")
        && let Some(dir) = parse_cardinal_word(kv)
    {
        return Some(dir);
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(idx) = upper.find("Z IS ") {
        let rest = upper[idx + 5..].trim_start();
        let token = rest.split_whitespace().next()?;
        return parse_cardinal_word(token);
    }
    None
}

/// 解析方向字符串：支持 PDMS 轴向词（`U`/`D`/`E`/`W`/`N`/`S`/`+Z` 等）、`Z IS <dir>` 与显式三维向量。
pub(crate) fn parse_dir_vec3(raw: &str) -> Option<[f32; 3]> {
    if let Some(dir) = parse_cardinal_or_pdms_z_dir(raw) {
        return Some(dir);
    }
    parse_point_vec3(raw).and_then(normalize_dir3)
}

pub(crate) fn ori_rot_mat(ori_deg: [f32; 3]) -> glam::DMat3 {
    glam::DMat3::from_rotation_z((ori_deg[2] as f64).to_radians())
        * glam::DMat3::from_rotation_y((ori_deg[1] as f64).to_radians())
        * glam::DMat3::from_rotation_x((ori_deg[0] as f64).to_radians())
}

pub(crate) fn resolve_world_ori_dir(refno: RefU64, local_dir: [f32; 3], attrs: &dyn ElementAttributes) -> Option<[f32; 3]> {
    let mut chain: Vec<glam::DMat3> = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(refno);
    let mut saw_euler = false;
    while let Some(r) = cur {
        if r.0 == 0 || !seen.insert(r) || chain.len() >= 64 {
            break;
        }
        if let Some(raw) = attrs.attr_string_of(r, "ORI")
            && let Some(ang) = parse_point_vec3(&raw)
        {
            saw_euler = true;
            chain.push(ori_rot_mat(ang));
        }
        cur = attrs.owner_of(r);
    }
    if !saw_euler {
        return None;
    }
    let mut rot = glam::DMat3::IDENTITY;
    for r in chain.iter().rev() {
        rot *= *r;
    }
    let v = rot * glam::DVec3::new(local_dir[0] as f64, local_dir[1] as f64, local_dir[2] as f64);
    normalize_dir3([v.x as f32, v.y as f32, v.z as f32])
}

/// 解析物项安装空间方向：优先 `P1`/`P2` 坐标差 `P1→P2`，其次 `dir_attrs`（区分 PDMS 文本与 Dabacon 欧拉 `ORI`），缺省回退 `default_dir`。
pub(crate) fn resolve_item_direction(
    item: &Item,
    dir_attrs: &[&str],
    default_dir: [f32; 3],
    attrs: &dyn ElementAttributes,
) -> [f32; 3] {
    let p1 = attrs
        .attr_string_of(item.refno, "P1")
        .or_else(|| attrs.attr_string_of(item.refno, ":P1"))
        .and_then(|s| parse_point_vec3(&s));
    let p2 = attrs
        .attr_string_of(item.refno, "P2")
        .or_else(|| attrs.attr_string_of(item.refno, ":P2"))
        .and_then(|s| parse_point_vec3(&s));
    if let (Some(a), Some(b)) = (p1, p2)
        && let Some(dir) = normalize_dir3([b[0] - a[0], b[1] - a[1], b[2] - a[2]])
    {
        return dir;
    }
    let mut wants_ori = false;
    for &key in dir_attrs {
        if key.eq_ignore_ascii_case("ORI") {
            wants_ori = true;
            if let Some(raw) = attrs.attr_string_of(item.refno, key)
                && let Some(dir) = parse_cardinal_or_pdms_z_dir(&raw)
            {
                return dir;
            }
            continue;
        }
        if key.eq_ignore_ascii_case("SPSP") || key.eq_ignore_ascii_case(":MDSComment") {
            if let Some(raw) = attrs.attr_string_of(item.refno, key)
                && let Some(dir_val) = extract_kv_tag(&raw, "DIR")
                && let Some(dir) = parse_dir_vec3(dir_val)
            {
                return dir;
            }
            continue;
        }
        if let Some(raw) = attrs.attr_string_of(item.refno, key)
            && let Some(dir) = parse_dir_vec3(&raw)
        {
            return dir;
        }
    }
    if wants_ori && let Some(dir) = resolve_world_ori_dir(item.refno, default_dir, attrs) {
        return dir;
    }
    normalize_dir3(default_dir).unwrap_or([0.0, 0.0, 1.0])
}

/// Minkowski 差射线–AABB 求交：求 `source` 沿单位方向 `dir` 平移至首次触碰 `target` 的距离 `t ≥ 0`。
/// 目标完全位于背面或侧向走廊外返回 `None`；背面贴靠（`t_exit ≤ 1e-4`）亦自动排除。
pub(crate) fn directed_clearance_along(source: &Aabb, target: &Aabb, dir: [f32; 3]) -> Option<f32> {
    let m_min = [target.mins.x - source.maxs.x, target.mins.y - source.maxs.y, target.mins.z - source.maxs.z,];
    let m_max = [target.maxs.x - source.mins.x, target.maxs.y - source.mins.y, target.maxs.z - source.mins.z,];
    let mut t_enter = f32::NEG_INFINITY;
    let mut t_exit = f32::INFINITY;
    for axis in 0..3 {
        let d = dir[axis];
        if d.abs() < 1.0e-6 {
            if m_min[axis] > 0.0 || m_max[axis] < 0.0 {
                return None;
            }
        } else {
            let t0 = m_min[axis] / d;
            let t1 = m_max[axis] / d;
            t_enter = t_enter.max(t0.min(t1));
            t_exit = t_exit.min(t0.max(t1));
        }
    }
    if t_enter <= t_exit && t_exit > 1.0e-4 {
        Some(t_enter.max(0.0))
    } else {
        None
    }
}

pub(crate) fn build_probe(aabb: &Aabb, mode: MeasureMode, probe_r: f32, dir: Option<[f32; 3]>) -> Aabb {
    match mode {
        MeasureMode::Surface3D
        | MeasureMode::ParallelSurface3D { .. }
        | MeasureMode::AlongWallNonPenetrating
        | MeasureMode::Surface3DWithPairFilter(_) => expand(aabb, probe_r),
        MeasureMode::VerticalAbove { search_mm }
        | MeasureMode::VerticalBottomToAboveBottom { search_mm } => Aabb::new(
            Point::new(aabb.mins.x, aabb.mins.y, aabb.maxs.z - 1.0e-3),
            Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + search_mm.max(probe_r)),
        ),
        MeasureMode::VerticalBelow { search_mm } => Aabb::new(
            Point::new(aabb.mins.x, aabb.mins.y, aabb.mins.z - search_mm.max(probe_r)),
            Point::new(aabb.maxs.x, aabb.maxs.y, aabb.mins.z + 1.0e-3),
        ),
        MeasureMode::WallOrUpperSlab { search_mm } => Aabb::new(
            aabb.mins - Vector::repeat(probe_r),
            Point::new(aabb.maxs.x + probe_r, aabb.maxs.y + probe_r, aabb.maxs.z + search_mm.max(probe_r)),
        ),
        MeasureMode::DirectedClearance { default_dir, .. } => {
            let d = dir.unwrap_or(default_dir);
            let reach = probe_r + 1.0e-3;
            let mut mins = aabb.mins;
            let mut maxs = aabb.maxs;
            for axis in 0..3 {
                let delta = d[axis] * reach;
                if delta >= 0.0 {
                    maxs[axis] += delta;
                } else {
                    mins[axis] += delta;
                }
            }
            Aabb::new(mins, maxs)
        }
        MeasureMode::CrossingVertical { search_mm, .. } => {
            let reach = search_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x, aabb.mins.y, aabb.mins.z - reach),
                Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + reach),
            )
        }
        MeasureMode::ParallelHorizontalSide { .. } => Aabb::new(
            Point::new(aabb.mins.x - probe_r, aabb.mins.y - probe_r, aabb.mins.z),
            Point::new(aabb.maxs.x + probe_r, aabb.maxs.y + probe_r, aabb.maxs.z),
        ),
        MeasureMode::CabinetWallFace {
            max_wall_mounted_mm,
            ..
        } => {
            let reach = max_wall_mounted_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x - reach, aabb.mins.y - reach, aabb.mins.z),
                Point::new(aabb.maxs.x + reach, aabb.maxs.y + reach, aabb.maxs.z),
            )
        }
        MeasureMode::VerticalAboveExpandedXY {
            expand_xy_mm,
            search_mm,
        } => Aabb::new(
            Point::new(aabb.mins.x - expand_xy_mm, aabb.mins.y - expand_xy_mm, aabb.maxs.z - 1.0e-3),
            Point::new(aabb.maxs.x + expand_xy_mm, aabb.maxs.y + expand_xy_mm, aabb.maxs.z + search_mm.max(probe_r)),
        ),
        MeasureMode::BelowExpandedXYNonElec {
            expand_xy_mm,
            search_mm,
        } => Aabb::new(
            Point::new(aabb.mins.x - expand_xy_mm, aabb.mins.y - expand_xy_mm, aabb.mins.z - search_mm.max(probe_r)),
            Point::new(aabb.maxs.x + expand_xy_mm, aabb.maxs.y + expand_xy_mm, aabb.mins.z + 1.0e-3),
        ),
        MeasureMode::VerticalBottomToBottom { search_mm } => {
            let reach = search_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x, aabb.mins.y, aabb.mins.z - reach),
                Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + reach),
            )
        }
    }
}

/// 解析公称直径（支持 `50`、`50mm`、`DN50`、`dn 25`）。
pub(crate) fn parse_bore_mm(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let without_prefix = upper.strip_prefix("DN").unwrap_or(&upper).trim();
    parse_attr_f64(without_prefix).filter(|v| *v > 0.0)
}

/// 解析压力（统一折算为 MPa，支持 `MPa`、`bar`、`kPa` 或纯数值默认 MPa）。
pub(crate) fn parse_pressure_mpa(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let (num_str, scale) = if let Some(s) = upper.strip_suffix("MPA") {
        (s.trim(), 1.0)
    } else if let Some(s) = upper.strip_suffix("KPA") {
        (s.trim(), 0.001)
    } else if let Some(s) = upper.strip_suffix("BAR") {
        (s.trim(), 0.1)
    } else {
        (upper.as_str(), 1.0)
    };
    let v: f64 = num_str.parse().ok()?;
    v.is_finite().then_some(v * scale)
}

pub(crate) fn ancestor_name_with_bran_fallback(
    refno: RefU64,
    bran: Option<RefU64>,
    noun: &str,
    attrs: &dyn ElementAttributes,
) -> Option<(RefU64, String)> {
    attrs.ancestor_of_noun(refno, noun).or_else(|| {
        bran.filter(|&b| b != refno)
            .and_then(|b| attrs.ancestor_of_noun(b, noun))
    })
}

pub(crate) fn attr_string_with_bran_fallback(
    refno: RefU64,
    bran: Option<RefU64>,
    keys: &[&str],
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    for &key in keys {
        if let Some(v) = attrs.attr_string_of(refno, key)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    if let Some(b) = bran
        && b != refno
    {
        for &key in keys {
            if let Some(v) = attrs.attr_string_of(b, key)
                && !v.trim().is_empty()
            {
                return Some(v);
            }
        }
    }
    None
}

/// 仪控/电气 `SITE` 与 `ZONE` 命名识别配置（`rule_check.toml` 的 `[scope_naming]` 段，#425）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeNamingConfig {
    /// 仪控专业 `SITE` 名称包含关键字（大小写不敏感，缺省兼容 `*INSTHB`、`*INST*`、`仪控*`）。
    #[serde(default = "default_instrument_site_keywords")]
    pub instrument_site_keywords: Vec<String>,
    /// 仪表管线 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `*ITUB`、`*-ITUB-*`、`*-YK-TUBE`）。
    #[serde(default = "default_instrument_tubing_zone_keywords")]
    pub instrument_tubing_zone_keywords: Vec<String>,
    /// 仪控设备 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `INST`、`仪表`、`NPIC-EM`、`传感器`、`温度计`）。
    #[serde(default = "default_instrument_device_zone_keywords")]
    pub instrument_device_zone_keywords: Vec<String>,
    /// 电气专业 `SITE` 名称包含关键字（大小写不敏感，缺省兼容 `ELECHB`、`ELEC`、`电气`）。
    #[serde(default = "default_electrical_site_keywords")]
    pub electrical_site_keywords: Vec<String>,
    /// 小三箱/转接盒 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `YK`、`转接盒`、`JBOX`）。
    #[serde(default = "default_small_box_zone_keywords")]
    pub small_box_zone_keywords: Vec<String>,
}

fn default_instrument_site_keywords() -> Vec<String> { vec!["INSTHB".into(), "INST".into(), "仪控".into()] }
fn default_instrument_tubing_zone_keywords() -> Vec<String> { vec!["ITUB".into(), "YK-TUBE".into()] }
fn default_instrument_device_zone_keywords() -> Vec<String> {
    vec!["INST".into(), "仪表".into(), "NPIC-EM".into(), "传感器".into(), "温度计".into(),]
}
fn default_electrical_site_keywords() -> Vec<String> { vec!["ELECHB".into(), "ELEC".into(), "电气".into()] }
fn default_small_box_zone_keywords() -> Vec<String> { vec!["YK".into(), "转接盒".into(), "JBOX".into()] }

impl Default for ScopeNamingConfig {
    fn default() -> Self {
        Self {
            instrument_site_keywords: default_instrument_site_keywords(),
            instrument_tubing_zone_keywords: default_instrument_tubing_zone_keywords(),
            instrument_device_zone_keywords: default_instrument_device_zone_keywords(),
            electrical_site_keywords: default_electrical_site_keywords(),
            small_box_zone_keywords: default_small_box_zone_keywords(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ScopeNamingFileWrapper {
    #[serde(default)]
    scope_naming: Option<ScopeNamingConfig>,
}

pub(crate) fn load_scope_naming_config_from_path(
    path: &std::path::Path,
    require_exists: bool,
) -> (ScopeNamingConfig, Option<String>) {
    if !path.is_file() {
        if require_exists {
            return (ScopeNamingConfig::default(), Some(format!("规则配置文件 {} 不存在，已退回缺省区域命名识别配置", path.display())));
        }
        return (ScopeNamingConfig::default(), None);
    }
    let built = config::Config::builder()
        .add_source(config::File::from(path).format(config::FileFormat::Toml))
        .build()
        .and_then(|c| c.try_deserialize::<ScopeNamingFileWrapper>());
    match built {
        Ok(file) => (file.scope_naming.unwrap_or_default(), None),
        Err(err) => (
            ScopeNamingConfig::default(),
            Some(format!("规则配置文件 {} 解析失败，已退回缺省区域命名识别配置: {err}", path.display())),
        ),
    }
}

pub(crate) fn resolve_rule_check_config_path_from(
    explicit_env: Option<&std::ffi::OsStr>,
    db_option_file: Option<&std::ffi::OsStr>,
    cwd: &std::path::Path,
) -> (std::path::PathBuf, bool) {
    if let Some(exp) = explicit_env.filter(|v| !v.is_empty()) {
        return (std::path::PathBuf::from(exp), true);
    }
    let mut candidates = Vec::new();
    if let Some(dir) = db_option_file
        .filter(|v| !v.is_empty())
        .and_then(|raw| std::path::Path::new(raw).parent())
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        candidates.push(dir.join("rule_check.toml"));
    }
    candidates.push(cwd.join("rule_check.toml"));
    candidates.push(cwd.join("resource").join("rule_check.toml"));
    let chosen = candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| cwd.join("rule_check.toml"));
    (chosen, false)
}

pub(crate) fn resolve_rule_check_config_path() -> (std::path::PathBuf, bool) {
    let explicit = std::env::var_os(room_rules::RULE_CHECK_CONFIG_ENV);
    let db_option = std::env::var_os("DB_OPTION_FILE");
    resolve_rule_check_config_path_from(explicit.as_deref(), db_option.as_deref(), std::path::Path::new("."))
}

pub fn load_scope_naming_config_with_warning() -> (ScopeNamingConfig, Option<String>) {
    let (path, explicit) = resolve_rule_check_config_path();
    let mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    static CACHE: std::sync::OnceLock<
        std::sync::RwLock<
            Option<(std::path::PathBuf, Option<std::time::SystemTime>, ScopeNamingConfig, Option<String>)>,
        >,
    > = std::sync::OnceLock::new();
    let lock = CACHE.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(guard) = lock.read()
        && let Some((cached_path, cached_mtime, cached_cfg, cached_warn)) = guard.as_ref()
        && *cached_path == path
        && *cached_mtime == mtime
    {
        return (cached_cfg.clone(), cached_warn.clone());
    }
    let (cfg, warn) = load_scope_naming_config_from_path(&path, explicit);
    if let Ok(mut guard) = lock.write() {
        *guard = Some((path, mtime, cfg.clone(), warn.clone()));
    }
    (cfg, warn)
}

#[cfg(test)]
pub(crate) fn current_scope_naming_config() -> ScopeNamingConfig {
    static FAST_CACHE: std::sync::OnceLock<
        std::sync::RwLock<Option<(std::time::Instant, ScopeNamingConfig)>>,
    > = std::sync::OnceLock::new();
    let lock = FAST_CACHE.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(guard) = lock.read()
        && let Some((checked_at, cfg)) = guard.as_ref()
        && checked_at.elapsed() < std::time::Duration::from_secs(2)
    {
        return cfg.clone();
    }
    let (cfg, _) = load_scope_naming_config_with_warning();
    if let Ok(mut guard) = lock.write() {
        *guard = Some((std::time::Instant::now(), cfg.clone()));
    }
    cfg
}

pub(crate) fn name_matches_any_keyword(name: &str, keywords: &[String]) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    keywords.iter().any(|kw| {
        let kw_trim = kw.trim();
        !kw_trim.is_empty() && upper.contains(&kw_trim.to_ascii_uppercase())
    })
}

/// 仪控仪表本体判定（#202 / #425）：仪控 `SITE` 下 `INST`，或仪控设备 `ZONE` 下 `INST`/`EQUI/EQUIP`。
pub(crate) fn is_instrument_device_with_config(item: &Item, attrs: &dyn ElementAttributes, cfg: &ScopeNamingConfig) -> bool {
    let bran = bran_of(item, attrs);
    let site_opt = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs);
    let site_is_inst = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.instrument_site_keywords));
    let zone_opt = ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs);
    let zone_has_ascii_inst = zone_opt
        .as_ref()
        .is_some_and(|(_, zname)| zname.trim().to_ascii_uppercase().contains("INST"));
    let zone_matches_inst = zone_opt.as_ref().is_some_and(|(_, zname)| {
        name_matches_any_keyword(zname, &cfg.instrument_device_zone_keywords)
    });
    if item.noun == "INST" {
        site_is_inst || zone_matches_inst
    } else if EQUI_NOUNS.contains(&item.noun.as_str()) {
        zone_has_ascii_inst || (zone_matches_inst && (site_opt.is_none() || site_is_inst))
    } else {
        false
    }
}

/// 仪控#20（#220 / #425）：仪表或小三箱检修空间受检对象判定，供 `attr_rules` 共用。
pub(crate) fn is_inst_or_small_box_item(
    refno: RefU64,
    noun: &str,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let site_opt = attrs.ancestor_of_noun(refno, "SITE");
    let zone_opt = attrs.ancestor_of_noun(refno, "ZONE");
    let site_is_inst = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.instrument_site_keywords));
    let site_is_elec = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.electrical_site_keywords));
    let zone_has_ascii_inst = zone_opt
        .as_ref()
        .is_some_and(|(_, zname)| zname.trim().to_ascii_uppercase().contains("INST"));
    let zone_matches_inst = zone_opt.as_ref().is_some_and(|(_, zname)| {
        name_matches_any_keyword(zname, &cfg.instrument_device_zone_keywords)
    });
    if noun == "INST" {
        site_is_inst || zone_matches_inst
    } else if EQUI_NOUNS.contains(&noun) {
        let inst_equi = zone_has_ascii_inst || (zone_matches_inst && (site_opt.is_none() || site_is_inst));
        let small_box = (site_is_elec || site_is_inst)
            && zone_opt.as_ref().is_some_and(|(_, zname)| {
                name_matches_any_keyword(zname, &cfg.small_box_zone_keywords)
            });
        inst_equi || small_box
    } else {
        false
    }
}

/// 仪表管 `ITUB` 判定（#204/#205/#207–#210/#212/#221 / #425）：
/// 按 `ScopeNamingConfig` 匹配仪表管 `ZONE`（缺省含 `ITUB` / `YK-TUBE`）且所属 `SITE`（若有）匹配仪控站点。
pub(crate) fn is_instrument_tubing_with_config(item: &Item, attrs: &dyn ElementAttributes, cfg: &ScopeNamingConfig) -> bool {
    is_instrument_tubing_refno_with_config(item.refno, bran_of(item, attrs), attrs, cfg)
}

/// BRAN 是否在仪表管线区里（口径同 [`is_instrument_tubing_with_config`]）。BRAN 拓扑规则里仪表管专用的几条按它
#[cfg(test)]
pub(crate) fn is_instrument_tubing_bran(bran: RefU64, attrs: &dyn ElementAttributes) -> bool {
    let cfg = current_scope_naming_config();
    is_instrument_tubing_refno_with_config(bran, Some(bran), attrs, &cfg)
}

pub fn is_instrument_tubing_refno_with_config(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let Some((_, zone_name)) = ancestor_name_with_bran_fallback(refno, bran, "ZONE", attrs) else {
        return false;
    };
    if !name_matches_any_keyword(&zone_name, &cfg.instrument_tubing_zone_keywords) {
        return false;
    }
    match ancestor_name_with_bran_fallback(refno, bran, "SITE", attrs) {
        Some((_, site_name)) => {
            name_matches_any_keyword(&site_name, &cfg.instrument_site_keywords)
        }
        None => true,
    }
}

/// 高能管道判定（#202/#205）：非仪表管，`DN > 25 mm` 且（`press > 2 MPa` 或 `TEMP > 100℃`）。
pub(crate) fn is_high_energy_pipe_with_config(item: &Item, attrs: &dyn ElementAttributes, cfg: &ScopeNamingConfig) -> bool {
    if is_instrument_tubing_with_config(item, attrs, cfg) {
        return false;
    }
    let bran = bran_of(item, attrs);
    let bore_mm = attr_string_with_bran_fallback(
        item.refno,
        bran,
        &["BORE", "HBOR", "TBOR", "ABORE", "LBORE", "DN"],
        attrs,
    )
    .and_then(|raw| parse_bore_mm(&raw));
    let Some(dn) = bore_mm else {
        return false;
    };
    if dn <= 25.0 {
        return false;
    }
    let press_mpa = attr_string_with_bran_fallback(item.refno, bran, &["press", "PRESS", "PRES", ":PRESS"], attrs)
    .and_then(|raw| parse_pressure_mpa(&raw));
    let temp_c = attr_string_with_bran_fallback(item.refno, bran, &["TEMP", "temp", "DTEMP", ":TEMP"], attrs)
    .and_then(|raw| parse_attr_f64(&raw));
    press_mpa.is_some_and(|p| p > 2.0) || temp_c.is_some_and(|t| t > 100.0)
}

/// 提取 `PIPE` 名称后缀（安全列/保护组标识，如 `/1RCP-ITUB-1A` → `1A`）。
pub(crate) fn pipe_name_suffix(name: &str) -> Option<String> {
    let trimmed = name.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let suffix = trimmed.rsplit(['-', '_']).next().unwrap_or(trimmed).trim().to_ascii_uppercase();
    (!suffix.is_empty()).then_some(suffix)
}

pub(crate) fn safety_group_key(refno: RefU64, bran: Option<RefU64>, attrs: &dyn ElementAttributes) -> Option<String> {
    let func = attr_string_with_bran_fallback(refno, bran, FUNCTION_ATTR_KEYS, attrs)
        .map(|s| s.trim().to_ascii_uppercase());
    let pipe_suffix = ancestor_name_with_bran_fallback(refno, bran, "PIPE", attrs)
        .and_then(|(_, name)| pipe_name_suffix(&name));
    match (func, pipe_suffix) {
        (Some(f), Some(p)) => Some(format!("{f}|{p}")),
        (Some(f), None) => Some(f),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

pub(crate) fn support_tag_of(refno: RefU64, bran: Option<RefU64>, attrs: &dyn ElementAttributes) -> Option<String> {
    attr_string_with_bran_fallback(refno, bran, &[":NPHSASR", ":NPHSasr", "NPHSASR", "NPHSasr"], attrs)
    .map(|s| s.trim().to_ascii_uppercase())
}

pub(crate) fn is_wall_penetrating(
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    source: &Aabb,
    wall: &Aabb,
    attrs: &dyn ElementAttributes,
) -> bool {
    if let Some(flag) = attr_string_with_bran_fallback(
        source_refno,
        source_bran,
        &["THRUWALL", ":THRUWALL", "WALL_PENETRATION"],
        attrs,
    ) {
        let u = flag.trim().to_ascii_uppercase();
        if matches!(u.as_str(), "TRUE" | "1" | "Y" | "YES") {
            return true;
        }
    }
    let wall_ext = wall.extents();
    let (thin_axis, long_axis) = if wall_ext.x <= wall_ext.y {
        (0usize, 1usize)
    } else {
        (1usize, 0usize)
    };
    let crosses_thin = source.mins[thin_axis] < wall.mins[thin_axis]
        && source.maxs[thin_axis] > wall.maxs[thin_axis];
    let overlaps_long = source.mins[long_axis] <= wall.maxs[long_axis]
        && source.maxs[long_axis] >= wall.mins[long_axis];
    let overlaps_z = source.mins.z <= wall.maxs.z && source.maxs.z >= wall.mins.z;
    crosses_thin && overlaps_long && overlaps_z
}

/// 解析仪控位号标记（优先 `:YKSX`/`YKSX`，其次 `SPSP`/`:MDSComment` 中的 `YKSX=` 键值）。
pub(crate) fn resolve_yksx_tag(refno: RefU64, bran: Option<RefU64>, attrs: &dyn ElementAttributes) -> Option<String> {
    for &key in YKSX_ATTR_KEYS {
        if let Some(v) = attrs.attr_string_of(refno, key)
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    for owner in std::iter::once(refno).chain(bran) {
        for key in ["SPSP", ":MDSComment"] {
            if let Some(raw) = attrs.attr_string_of(owner, key)
                && let Some(val) = extract_kv_tag(&raw, "YKSX")
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// 解析管线流体介质（优先 `:ZD_FLUID`/`ZD_FLUID`/`FLUID`，其次 `SPSP`/`DESC`/`:MDSComment` 中 `ZD_FLUID=`，再回退 `BRAN`/`PIPE` 的 `FUNC`/`DUTY`）。
pub(crate) fn resolve_fluid_medium(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    let pipe = ancestor_name_with_bran_fallback(refno, bran, "PIPE", attrs).map(|(r, _)| r);
    let chain: Vec<RefU64> = std::iter::once(refno).chain(bran).chain(pipe).collect();
    for &r in &chain {
        for key in [":ZD_FLUID", "ZD_FLUID", "FLUID"] {
            if let Some(v) = attrs.attr_string_of(r, key)
                && !v.trim().is_empty()
            {
                return Some(v.trim().to_string());
            }
        }
    }
    for &r in &chain {
        for key in ["SPSP", "DESC", ":MDSComment"] {
            if let Some(raw) = attrs.attr_string_of(r, key)
                && let Some(val) = extract_kv_tag(&raw, "ZD_FLUID")
            {
                return Some(val.to_string());
            }
        }
    }
    for r_opt in [bran, pipe] {
        if let Some(r) = r_opt {
            for key in ["FUNC", "DUTY"] {
                if let Some(v) = attrs.attr_string_of(r, key)
                    && !v.trim().is_empty()
                {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

pub(crate) fn is_gas_fluid_str(fluid: &str) -> bool {
    let u = fluid.to_ascii_uppercase();
    u.contains("GAS")
        || u.contains("AIR")
        || u.contains("STEAM")
        || has_token_code(&u, "H2")
        || has_token_code(&u, "N2")
        || fluid.contains('气')
        || fluid.contains('汽')
}

pub(crate) fn is_liquid_root_valve(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    if resolve_yksx_tag(item.refno, bran, attrs).is_none() {
        return false;
    }
    let Some(fluid) = resolve_fluid_medium(item.refno, bran, attrs) else {
        return false;
    };
    if is_gas_fluid_str(&fluid) {
        return false;
    }
    let u = fluid.to_ascii_uppercase();
    u.contains("WATER")
        || has_token_code(&u, "H2O")
        || u.contains("LIQ")
        || u.contains("OIL")
        || u.contains("COND")
        || u.contains("FEED")
        || fluid.contains('水')
        || fluid.contains('液')
        || fluid.contains('油')
}

pub(crate) fn is_elec_or_inst_cabinet_zone(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    let site_elec = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("ELEC"));
    if !site_elec {
        return false;
    }
    ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs).is_some_and(|(_, name)| {
        let u = name.trim().to_ascii_uppercase();
        u.rsplit('-').next().is_some_and(|tail| tail == "EQUI")
    })
}

pub(crate) fn is_gas_root_valve(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    if resolve_yksx_tag(item.refno, bran, attrs).is_none() {
        return false;
    }
    let Some(fluid) = resolve_fluid_medium(item.refno, bran, attrs) else {
        return false;
    };
    is_gas_fluid_str(&fluid)
}

/// 桥架电压/类型等级识别（电气#3 MV/LV 或 BXT 二位 W/X；电气#4 C/M 或 BXT 二位 Y/Z）。
pub(crate) fn tray_matches_voltage_class(
    item: &Item,
    prefixes: &[&str],
    bxt_second_chars: &[char],
    attrs: &dyn ElementAttributes,
) -> bool {
    let bran = bran_of(item, attrs);
    let candidates = [
        attrs.name_of(item.refno),
        bran.and_then(|b| attrs.name_of(b)),
        attr_string_with_bran_fallback(item.refno, bran, &["BXT", ":BXT", "SPREF"], attrs),
    ];
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim().trim_start_matches('/').to_ascii_uppercase();
        if let Some(first) = trimmed.split('-').next()
            && prefixes.contains(&first)
        {
            return true;
        }
        // BXT 编码第二位（如 `1W...` / `BW...` 识别 W/X/Y/Z）
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() >= 2 && bxt_second_chars.contains(&chars[1]) {
            return true;
        }
    }
    false
}

pub(crate) fn is_under_path_site(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("PATH"))
}

pub(crate) fn is_embedded_plate(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let text = [
        attrs.name_of(item.refno),
        attrs.attr_string_of(item.refno, "SPREF"),
        attrs.attr_string_of(item.refno, "STEXT"),
        attrs.attr_string_of(item.refno, "DESC"),
    ]
    .into_iter().flatten().collect::<Vec<_>>().join(" ");
    let u = text.to_ascii_uppercase();
    text.contains("埋件")
        || text.contains("预埋")
        || u.contains("EMBED")
        || u.contains("YMJ")
        || u.contains("-EP")
        || u.contains("/EP")
}

pub(crate) fn is_wall_mounted_case_box(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    let site_elec = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("ELEC"));
    let zone_case = ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("CASE"));
    if !(site_elec && zone_case) {
        return false;
    }
    let text = [
        attrs.name_of(item.refno),
        attrs.attr_string_of(item.refno, "SPREF"),
        attrs.attr_string_of(item.refno, "STEXT"),
        attrs.attr_string_of(item.refno, "DESC"),
    ]
    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    ["CR", "AR", "BE"].iter().any(|code| text.contains(code))
}

/// 同属主（PIPE / HVAC）下两根不同 BRAN 在分支件接头处相碰免报的分支件类型与最大贴合距（#412）。
pub(crate) const JUNCTION_BRANCH_FITTING_NOUNS: &[&str] = &["BRCO", "TEE", "OLET", "THRE", "CROS"];
pub(crate) const JUNCTION_TOUCH_MAX_MM: f32 = 1.0;

pub(crate) fn is_junction_branch_fitting(noun: &str) -> bool {
    JUNCTION_BRANCH_FITTING_NOUNS
        .iter()
        .any(|n| n.eq_ignore_ascii_case(noun))
}

pub(crate) fn bran_route_owner(
    bran: RefU64,
    attrs: &dyn ElementAttributes,
    cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> Option<RefU64> {
    *cache.entry(bran).or_insert_with(|| {
        attrs
            .ancestor_of_noun(bran, "PIPE")
            .or_else(|| attrs.ancestor_of_noun(bran, "HVAC"))
            .map(|(r, _)| r)
    })
}

pub(crate) fn is_same_owner_branch_fitting_pair(
    source_noun: &str,
    source_bran: Option<RefU64>,
    target_noun: &str,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    owner_cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> bool {
    if !is_junction_branch_fitting(source_noun) && !is_junction_branch_fitting(target_noun) {
        return false;
    }
    let (Some(sb), Some(tb)) = (source_bran, target_bran) else {
        return false;
    };
    if sb == tb {
        return false;
    }
    let Some(so) = bran_route_owner(sb, attrs, owner_cache) else {
        return false;
    };
    Some(so) == bran_route_owner(tb, attrs, owner_cache)
}

/// 一根 BRAN 的 `HREF` / `TREF` 原文，按 BRAN 缓存：同一根管的成员会反复问到它。
pub(crate) fn bran_links<'c>(
    bran: RefU64,
    attrs: &dyn ElementAttributes,
    cache: &'c mut HashMap<RefU64, [Option<String>; 2]>,
) -> &'c [Option<String>; 2] {
    cache
        .entry(bran)
        .or_insert_with(|| [attrs.attr_string_of(bran, "HREF"), attrs.attr_string_of(bran, "TREF")])
}

/// 两物项所属 BRAN 头尾相连：一侧 BRAN 的 `HREF` / `TREF` 指向另一侧物项或它的 BRAN（支管接主管、
pub(crate) fn brans_linked(
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    cache: &mut HashMap<RefU64, [Option<String>; 2]>,
) -> bool {
    let mut links_to = |bran: Option<RefU64>, other: RefU64, other_bran: Option<RefU64>| {
        bran.is_some_and(|bran| {
            bran_links(bran, attrs, cache)
                .iter()
                .flatten()
                .any(|raw| refno_matches_attr_link(raw, other, other_bran))
        })
    };
    links_to(source_bran, target_refno, target_bran)
        || links_to(target_bran, source_refno, source_bran)
}

pub(crate) fn refno_matches_attr_link(raw: &str, target: RefU64, target_bran: Option<RefU64>) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == target.to_pdms_str() {
        return true;
    }
    if let Some(tb) = target_bran
        && trimmed == tb.to_pdms_str()
    {
        return true;
    }
    if let Ok(parsed) = <RefU64 as std::str::FromStr>::from_str(trimmed) {
        return parsed == target || target_bran == Some(parsed);
    }
    false
}

pub(crate) fn passes_pair_exclusion(
    policy: PairExclusion,
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> bool {
    match policy {
        PairExclusion::RequireDifferentSafetyGroup => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            let ga = safety_group_key(source_refno, source_bran, attrs);
            let gb = safety_group_key(target_refno, target_bran, attrs);
            matches!((ga, gb), (Some(a), Some(b)) if a != b)
        }
        PairExclusion::ExcludeSharedSupport => {
            let sa = support_tag_of(source_refno, source_bran, attrs);
            let sb = support_tag_of(target_refno, target_bran, attrs);
            !(sa.is_some() && sa == sb)
        }
        PairExclusion::ExcludeSamePipeAndSharedSupport => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            let sa = support_tag_of(source_refno, source_bran, attrs);
            let sb = support_tag_of(target_refno, target_bran, attrs);
            !(sa.is_some() && sa == sb)
        }
        PairExclusion::ExcludeInstrumentOwnRelated => {
            // 排除同 PIPE、HREF/CREF 所连被测管道、TREF 所连仪表/根阀以及自身支架（:NPHSasr 指向该目标）
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            for key in ["HREF", "CREF", "TREF"] {
                if let Some(raw) =
                    attr_string_with_bran_fallback(source_refno, source_bran, &[key], attrs)
                    && refno_matches_attr_link(&raw, target_refno, target_bran)
                {
                    return false;
                }
            }
            if let Some(own_sup) = support_tag_of(source_refno, source_bran, attrs) {
                if refno_matches_attr_link(&own_sup, target_refno, target_bran) {
                    return false;
                }
                if attrs
                    .name_of(target_refno)
                    .is_some_and(|n| n.trim().to_ascii_uppercase() == own_sup)
                {
                    return false;
                }
            }
            true
        }
        PairExclusion::RequirePairedItubSamePipeWithHref => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_none() || pipe_a != pipe_b {
                return false;
            }
            let href_a =
                attr_string_with_bran_fallback(source_refno, source_bran, &["HREF", "CREF"], attrs);
            let href_b = attr_string_with_bran_fallback(target_refno, target_bran, &["HREF", "CREF"], attrs);
            href_a.is_some() && href_b.is_some()
        }
    }
}

pub(crate) fn xy_overlaps_expanded(a: &Aabb, b: &Aabb, pad_xy: f32) -> bool {
    a.mins.x - pad_xy <= b.maxs.x
        && a.maxs.x + pad_xy >= b.mins.x
        && a.mins.y - pad_xy <= b.maxs.y
        && a.maxs.y + pad_xy >= b.mins.y
}

pub(crate) fn measure_clearance(
    mode: MeasureMode,
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    source: &Aabb,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    target_noun: &str,
    target: &Aabb,
    dir: Option<[f32; 3]>,
    attrs: &dyn ElementAttributes,
) -> Option<f32> {
    match mode {
        MeasureMode::Surface3D => Some(aabb_min_distance(source, target)),
        MeasureMode::AlongWallNonPenetrating => {
            if is_wall_penetrating(source_refno, source_bran, source, target, attrs) {
                return None;
            }
            Some(aabb_min_distance(source, target))
        }
        MeasureMode::Surface3DWithPairFilter(policy) => {
            if !passes_pair_exclusion(
                policy,
                source_refno,
                source_bran,
                target_refno,
                target_bran,
                attrs,
            ) {
                return None;
            }
            Some(aabb_min_distance(source, target))
        }
        MeasureMode::VerticalAbove { .. } => {
            if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                return None;
            }
            Some((target.mins.z - source.maxs.z).max(0.0))
        }
        MeasureMode::VerticalAboveExpandedXY { expand_xy_mm, .. } => {
            if !xy_overlaps_expanded(source, target, expand_xy_mm) || target.maxs.z <= source.maxs.z
            {
                return None;
            }
            Some((target.mins.z - source.maxs.z).max(0.0))
        }
        MeasureMode::VerticalBottomToAboveBottom { .. } => {
            if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                return None;
            }
            Some((target.mins.z - source.mins.z).max(0.0))
        }
        MeasureMode::VerticalBottomToBottom { .. } => {
            if !xy_overlaps(source, target) {
                return None;
            }
            let dz = (target.mins.z - source.mins.z).abs();
            (dz > 1.0).then_some(dz)
        }
        MeasureMode::VerticalBelow { .. } => {
            if !xy_overlaps(source, target) || target.mins.z >= source.mins.z {
                return None;
            }
            Some((source.mins.z - target.maxs.z).max(0.0))
        }
        MeasureMode::BelowExpandedXYNonElec { expand_xy_mm, .. } => {
            if ELEC_SPEC_VALUES.contains(&attrs.spec_value_of(target_refno)) {
                return None;
            }
            if !xy_overlaps_expanded(source, target, expand_xy_mm) || target.mins.z >= source.mins.z
            {
                return None;
            }
            Some((source.mins.z - target.maxs.z).max(0.0))
        }
        MeasureMode::WallOrUpperSlab { .. } => {
            if FLOOR_NOUNS.contains(&target_noun) {
                if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                    return None;
                }
                Some((target.mins.z - source.maxs.z).max(0.0))
            } else {
                Some(aabb_min_distance(source, target))
            }
        }
        MeasureMode::DirectedClearance { default_dir, .. } => {
            directed_clearance_along(source, target, dir.unwrap_or(default_dir))
        }
        MeasureMode::ParallelSurface3D { max_angle_deg } => {
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) > max_angle_deg {
                return None;
            }
            Some(aabb_min_distance(source, target))
        }
        MeasureMode::CrossingVertical { min_angle_deg, .. } => {
            if !xy_overlaps(source, target) {
                return None;
            }
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) <= min_angle_deg {
                return None;
            }
            if target.mins.z >= source.maxs.z {
                Some(target.mins.z - source.maxs.z)
            } else if source.mins.z >= target.maxs.z {
                Some(source.mins.z - target.maxs.z)
            } else if (source.center().z - target.center().z).abs() > 1.0e-3 {
                Some(0.0)
            } else {
                None
            }
        }
        MeasureMode::ParallelHorizontalSide { max_angle_deg } => {
            if source.mins.z > target.maxs.z || source.maxs.z < target.mins.z {
                return None;
            }
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) > max_angle_deg {
                return None;
            }
            if !proj_overlaps_along_xy(source, target, a) {
                return None;
            }
            Some(xy_min_distance(source, target))
        }
        MeasureMode::CabinetWallFace {
            face,
            dir_attrs,
            max_wall_mounted_mm,
        } => {
            let front = resolve_cabinet_front_xy(source, source_refno, dir_attrs, attrs);
            let dist = match face {
                CabinetFace::Back => {
                    directed_clearance_along(source, target, [-front[0], -front[1], 0.0])
                }
                CabinetFace::Side => {
                    let left = directed_clearance_along(source, target, [-front[1], front[0], 0.0]);
                    let right = directed_clearance_along(source, target, [front[1], -front[0], 0.0]);
                    match (left, right) {
                        (Some(l), Some(r)) => Some(l.min(r)),
                        (Some(l), None) => Some(l),
                        (None, Some(r)) => Some(r),
                        (None, None) => None,
                    }
                }
            }?;
            (dist < max_wall_mounted_mm).then_some(dist)
        }
    }
}

pub(crate) fn matches_name_predicate(
    item: &Item,
    predicate: NamePredicate,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let refno = item.refno;
    match predicate {
        NamePredicate::Any => true,
        NamePredicate::NameContains(needle) => {
            let upper = needle.to_ascii_uppercase();
            attrs
                .name_of(refno)
                .is_some_and(|n| n.to_ascii_uppercase().contains(&upper))
        }
        NamePredicate::NameContainsWhenNoun { nouns, needle } => {
            if !nouns.contains(&item.noun.as_str()) {
                return true;
            }
            let upper = needle.to_ascii_uppercase();
            attrs.name_of(refno).is_some_and(|n| {
                let nu = n.to_ascii_uppercase();
                if upper.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    has_delimited_code(&nu, &upper)
                } else {
                    nu.contains(&upper)
                }
            })
        }
        NamePredicate::NameOrSpecContains(needle) => {
            let upper = needle.to_ascii_uppercase();
            if attrs
                .name_of(refno)
                .is_some_and(|n| n.to_ascii_uppercase().contains(&upper))
            {
                return true;
            }
            for key in ["SPREF", "STEXT", "DESC"] {
                if attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper))
                {
                    return true;
                }
            }
            false
        }
        NamePredicate::NameOrSpecContainsAny(needles) => needles.iter().any(|needle| {
            let upper = needle.to_ascii_uppercase();
            if attrs
                .name_of(refno)
                .is_some_and(|n| n.contains(needle) || n.to_ascii_uppercase().contains(&upper))
            {
                return true;
            }
            ["SPREF", "STEXT", "DESC"].iter().any(|key| {
                attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.contains(needle) || v.to_ascii_uppercase().contains(&upper))
            })
        }),
        NamePredicate::AttrContains { keys, needle } => {
            let upper = needle.to_ascii_uppercase();
            let direct = keys.iter().any(|key| {
                attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper))
            });
            if direct {
                return true;
            }
            if *keys == *YKSX_ATTR_KEYS {
                return resolve_yksx_tag(refno, bran_of(item, attrs), attrs)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper));
            }
            false
        }
        NamePredicate::NameEndsWithAny(suffixes) => attrs.name_of(refno).is_some_and(|n| {
            let upper = n.trim().to_ascii_uppercase();
            suffixes
                .iter()
                .any(|s| upper.ends_with(&s.to_ascii_uppercase()))
        }),
        NamePredicate::ExcludeSpecValues(excluded) => {
            !excluded.contains(&attrs.spec_value_of(refno))
        }
        NamePredicate::InstrumentDevice => is_instrument_device_with_config(item, attrs, cfg),
        NamePredicate::InstrumentTubing => is_instrument_tubing_with_config(item, attrs, cfg),
        NamePredicate::NonInstrumentTubing => !is_instrument_tubing_with_config(item, attrs, cfg),
        NamePredicate::HighEnergyPipe => is_high_energy_pipe_with_config(item, attrs, cfg),
        NamePredicate::LiquidRootValve => is_liquid_root_valve(item, attrs),
        NamePredicate::ElecOrInstCabinetZone => is_elec_or_inst_cabinet_zone(item, attrs),
        NamePredicate::WallMountedCaseBox => is_wall_mounted_case_box(item, attrs),
        NamePredicate::GasRootValve => is_gas_root_valve(item, attrs),
        NamePredicate::TrayVoltageClassMvLv => {
            tray_matches_voltage_class(item, &["MV", "LV"], &['W', 'X'], attrs)
        }
        NamePredicate::TrayVoltageClassCm => {
            tray_matches_voltage_class(item, &["C", "M"], &['Y', 'Z'], attrs)
        }
        NamePredicate::UnderPathSite => is_under_path_site(item, attrs),
        NamePredicate::EmbeddedPlate => is_embedded_plate(item, attrs),
        NamePredicate::PipeFlange => {
            ancestor_name_with_bran_fallback(item.refno, bran_of(item, attrs), "HVAC", attrs)
                .is_none()
        }
        NamePredicate::HvacFlange => {
            ancestor_name_with_bran_fallback(item.refno, bran_of(item, attrs), "PIPE", attrs)
                .is_none()
        }
    }
}

/// 解析 `INSU` 属性里的隔热层厚度（mm）；空串、0、非数值（如 `NONE`）返回 `None`。
pub(crate) fn parse_insulation_mm(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let numeric = trimmed
        .strip_suffix("mm")
        .or_else(|| trimmed.strip_suffix("MM"))
        .unwrap_or(trimmed).trim();
    let v: f32 = numeric.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

/// 物项或 `BRAN` 的有效隔热层径向厚度（mm，#426）：
pub(crate) fn resolve_effective_insulation_mm(
    refno: RefU64,
    bran_hint: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> f32 {
    if let Some(raw) = attrs.attr_string_of(refno, "INSU")
        && let Some(mm) = parse_insulation_mm(&raw)
    {
        return mm;
    }
    let bran = bran_hint.or_else(|| attrs.branch_root_of(refno));
    if let Some(b) = bran
        && b != refno
        && let Some(raw) = attrs.attr_string_of(b, "INSU")
        && let Some(mm) = parse_insulation_mm(&raw)
    {
        return mm;
    }

    let parse_ref = |s: String| -> Option<RefU64> {
        std::str::FromStr::from_str(s.trim())
            .ok()
            .filter(|r: &RefU64| *r != RefU64(0))
    };
    let ispe = attrs
        .attr_string_of(refno, "ISPE")
        .and_then(parse_ref)
        .or_else(|| bran.and_then(|b| attrs.attr_string_of(b, "ISPE")).and_then(parse_ref));
    let Some(ispe_ref) = ispe else {
        return 0.0;
    };

    let temp_c = attrs
        .attr_string_of(refno, "TEMP")
        .and_then(|s| parse_attr_f64(&s))
        .filter(|v| *v > -9999.0)
        .or_else(|| {
            bran.and_then(|b| attrs.attr_string_of(b, "TEMP"))
                .and_then(|s| parse_attr_f64(&s))
                .filter(|v| *v > -9999.0)
        });
    let first_pos_bore = |r: RefU64, keys: &[&str]| -> Option<f64> {
        keys.iter().find_map(|k| {
            let raw = attrs.attr_string_of(r, k)?;
            raw.split([',', ' '])
                .map(str::trim)
                .find(|t| !t.is_empty())
                .and_then(parse_attr_f64)
                .filter(|v| *v > 0.0)
        })
    };
    let bore_mm = first_pos_bore(refno, &["PBOR", "ABORE", "LBORE", "HBOR", "TBOR"])
        .or_else(|| bran.and_then(|b| first_pos_bore(b, &["HBOR", "TBOR", "PBOR"])));

    attrs.resolve_ispe_mm(ispe_ref, temp_c, bore_mm).unwrap_or(0.0)
}

/// 物项的有效隔热层厚度（mm）：先读 `INSU`，回退解析 `ISPE`（#426）。
pub(crate) fn insulation_mm_of(item: &Item, attrs: &dyn ElementAttributes) -> f32 {
    resolve_effective_insulation_mm(item.refno, item.bran_hint, attrs)
}

/// 解析属性里的数值（支持 `60`、`85.5C`、`85℃`、`120 degC`、`250mm` 等常见后缀）。
pub(crate) fn parse_attr_f64(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let numeric = trimmed
        .strip_suffix("mm")
        .or_else(|| trimmed.strip_suffix("MM"))
        .unwrap_or(trimmed).trim().trim_end_matches(['℃', '°', 'C', 'c', ' ']).trim_end_matches("deg").trim();
    let v: f64 = numeric.parse().ok()?;
    v.is_finite().then_some(v)
}

/// 读取物项数值属性（先读自身，缺省回退至所属 `BRAN`）。
pub(crate) fn attr_f64_of(item: &Item, key: &str, attrs: &dyn ElementAttributes) -> Option<f64> {
    if let Some(raw) = attrs.attr_string_of(item.refno, key)
        && let Some(v) = parse_attr_f64(&raw)
    {
        return Some(v);
    }
    if let Some(bran) = bran_of(item, attrs)
        && bran != item.refno
        && let Some(raw) = attrs.attr_string_of(bran, key)
        && let Some(v) = parse_attr_f64(&raw)
    {
        return Some(v);
    }
    None
}

