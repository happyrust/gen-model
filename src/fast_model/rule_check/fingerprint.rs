//! 规范校验违规项的确定性身份指纹（`v1:`）与无状态基线差分（M2-1，#513）。
//!
//! 设计原则：
//! - **测量脱敏**：仅纳入规则 ID、引擎维度与规范化后的涉事主体标识（refno / room_num /
//!   焊口序号等），不纳入 `measured_mm`、`margin_mm`、`exact_surface_mm` 与文案 `detail`，
//!   因此微小的模型坐标漂移或精算开关切换不会破坏同一违规项的身份连续性。
//! - **边界无歧义**：所有字段均采用长度前缀写入 SHA-256，截断为 96 位小写十六进制，
//!   格式固定为 `v1:<24 hex>`。
//! - **批内碰撞消解**：若同一条规则结果内出现相同基底键的多条违规，按确定性平手键排序，
//!   第 0 条保持原哈希，第 1 条起按 `occ=<index>` 二次加盐区分。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::attr_rules::{AttrRuleResultJson, AttrViolationJson};
use super::bran_rules::{BranRuleResultJson, BranRunAllRuleJson, BranViolationJson};
use super::room_rules::{RoomRuleResultJson, RoomViolationJson};
use super::{RuleResultJson, ViolationJson};

/// `POST /api/v1/rule-check/diff` 单侧允许的最大条目数，防止畸形大包耗尽内存。
pub const MAX_DIFF_ITEMS: usize = 500_000;
const MAX_FINGERPRINT_LEN: usize = 128;

/// 将 E3D refno 统一规范化为 `a_b`（保留隐式管身前缀 `~`），去除首尾空白。
pub fn normalize_refno_key(raw: &str) -> String {
    raw.trim().replace('/', "_")
}

fn canonical_sorted_refnos(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .map(|s| normalize_refno_key(s))
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn update_len_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn update_len_str(hasher: &mut Sha256, s: &str) {
    update_len_bytes(hasher, s.as_bytes());
}

fn update_len_slice(hasher: &mut Sha256, items: &[String]) {
    hasher.update((items.len() as u64).to_le_bytes());
    for item in items {
        update_len_str(hasher, item);
    }
}

fn format_v1_digest(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(3 + 24);
    out.push_str("v1:");
    for b in &digest[..12] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hash_collision_salt(base: &[u8; 32], occ: usize) -> [u8; 32] {
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1-occ");
    h.update(base);
    h.update((occ as u64).to_le_bytes());
    h.finalize().into()
}

fn stamp_items<T>(
    items: &mut [T],
    mut base_hash_fn: impl FnMut(&T) -> [u8; 32],
    mut tie_fn: impl FnMut(&T) -> String,
    mut set_fp: impl FnMut(&mut T, String),
) {
    let mut groups: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
    for (idx, item) in items.iter().enumerate() {
        groups.entry(base_hash_fn(item)).or_default().push(idx);
    }
    for (base, mut indices) in groups {
        if indices.len() == 1 {
            let idx = indices[0];
            set_fp(&mut items[idx], format_v1_digest(&base));
            continue;
        }
        let mut keyed: Vec<(String, usize)> = indices
            .drain(..)
            .map(|idx| (tie_fn(&items[idx]), idx))
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (occ, (_, idx)) in keyed.into_iter().enumerate() {
            let fp = if occ == 0 {
                format_v1_digest(&base)
            } else {
                format_v1_digest(&hash_collision_salt(&base, occ))
            };
            set_fp(&mut items[idx], fp);
        }
    }
}

fn spatial_base_digest(rule_id: &str, v: &ViolationJson) -> [u8; 32] {
    let a = normalize_refno_key(&v.source.refno.to_pdms_str());
    let b = normalize_refno_key(&v.target.refno.to_pdms_str());
    let (p1, p2) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "spatial");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &p1);
    update_len_str(&mut h, &p2);
    h.finalize().into()
}

fn bran_base_digest(rule_id: &str, branch_refno: &str, v: &BranViolationJson) -> [u8; 32] {
    let branch = normalize_refno_key(branch_refno);
    let src = normalize_refno_key(&v.source.refno);
    let tgt = normalize_refno_key(&v.target.refno);
    let sw = v.source.weld_number.as_deref().unwrap_or("").trim();
    let tw = v.target.weld_number.as_deref().unwrap_or("").trim();
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "bran");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &branch);
    update_len_str(&mut h, &src);
    update_len_str(&mut h, &tgt);
    update_len_str(&mut h, sw);
    update_len_str(&mut h, tw);
    h.finalize().into()
}

fn room_base_digest(rule_id: &str, v: &RoomViolationJson) -> [u8; 32] {
    let room = v.room_num.trim().to_ascii_uppercase();
    let src = canonical_sorted_refnos(&v.source_refnos);
    let tgt = canonical_sorted_refnos(&v.target_refnos);
    let (s1, s2) = if src <= tgt { (&src, &tgt) } else { (&tgt, &src) };
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "rooms");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &room);
    update_len_slice(&mut h, s1);
    update_len_slice(&mut h, s2);
    h.finalize().into()
}

fn attr_base_digest(rule_id: &str, v: &AttrViolationJson) -> [u8; 32] {
    let src = normalize_refno_key(&v.source_refno);
    // `elec-013` 的 `target_refno` 仅记录当时自由端间距最大的 box（测量 argmax），不参与稳定标识。
    let tgt = if rule_id == "elec-013" {
        String::new()
    } else {
        v.target_refno
            .as_deref()
            .map(normalize_refno_key)
            .unwrap_or_default()
    };
    let room = v
        .room_num
        .as_deref()
        .map(|r| r.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let color = v.highlight_color.unwrap_or("");
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "attrs");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &src);
    update_len_str(&mut h, &tgt);
    update_len_str(&mut h, &room);
    update_len_str(&mut h, color);
    h.finalize().into()
}

/// 为单条空间规则的违规列表写入确定性指纹。
pub fn stamp_spatial_violations(rule_id: &str, violations: &mut [ViolationJson]) {
    stamp_items(
        violations,
        |v| spatial_base_digest(rule_id, v),
        |v| {
            format!(
                "{}:{}:{:016x}:{}",
                normalize_refno_key(&v.source.refno.to_pdms_str()),
                normalize_refno_key(&v.target.refno.to_pdms_str()),
                v.threshold_mm.to_bits(),
                v.accuracy
            )
        },
        |v, fp| v.fingerprint = fp,
    );
}

/// 为单根 BRAN 的多条规则结果写入确定性指纹（与全项目 `bran/run-all` 同口径）。
pub fn stamp_bran_results(branch_refno: &str, results: &mut [BranRuleResultJson]) {
    for result in results {
        let rule_id = result.id;
        stamp_items(
            &mut result.violations,
            |v| bran_base_digest(rule_id, branch_refno, v),
            |v| {
                format!(
                    "{}:{}:{}:{}:{}:{:016x}",
                    normalize_refno_key(&v.source.refno),
                    v.source.order,
                    normalize_refno_key(&v.target.refno),
                    v.target.order,
                    v.severity.unwrap_or(""),
                    v.threshold_mm.to_bits()
                )
            },
            |v, fp| v.fingerprint = fp,
        );
    }
}

/// 兜底回填全项目 BRAN 汇总中的空指纹（正常路径已由 `evaluate_chain` 逐根打标）。
pub fn stamp_bran_run_all_results(results: &mut [BranRunAllRuleJson]) {
    for result in results {
        if result
            .violations
            .iter()
            .all(|v| !v.violation.fingerprint.is_empty())
        {
            continue;
        }
        let rule_id = result.id;
        let mut by_branch: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (idx, item) in result.violations.iter().enumerate() {
            by_branch
                .entry(normalize_refno_key(&item.branch_refno))
                .or_default()
                .push(idx);
        }
        for (_, idxs) in by_branch {
            let mut groups: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
            for idx in idxs {
                let item = &result.violations[idx];
                groups
                    .entry(bran_base_digest(rule_id, &item.branch_refno, &item.violation))
                    .or_default()
                    .push(idx);
            }
            for (base, mut colliding) in groups {
                if colliding.len() == 1 {
                    let idx = colliding[0];
                    if result.violations[idx].violation.fingerprint.is_empty() {
                        result.violations[idx].violation.fingerprint = format_v1_digest(&base);
                    }
                    continue;
                }
                let mut keyed: Vec<(String, usize)> = colliding
                    .drain(..)
                    .map(|idx| {
                        let v = &result.violations[idx].violation;
                        (
                            format!(
                                "{}:{}:{}:{}:{}:{:016x}",
                                normalize_refno_key(&v.source.refno),
                                v.source.order,
                                normalize_refno_key(&v.target.refno),
                                v.target.order,
                                v.severity.unwrap_or(""),
                                v.threshold_mm.to_bits()
                            ),
                            idx,
                        )
                    })
                    .collect();
                keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                for (occ, (_, idx)) in keyed.into_iter().enumerate() {
                    if result.violations[idx].violation.fingerprint.is_empty() {
                        let fp = if occ == 0 {
                            format_v1_digest(&base)
                        } else {
                            format_v1_digest(&hash_collision_salt(&base, occ))
                        };
                        result.violations[idx].violation.fingerprint = fp;
                    }
                }
            }
        }
    }
}

/// 为单条房间语义规则的违规列表写入确定性指纹。
pub fn stamp_room_violations(rule_id: &str, violations: &mut [RoomViolationJson]) {
    stamp_items(
        violations,
        |v| room_base_digest(rule_id, v),
        |v| {
            let src = canonical_sorted_refnos(&v.source_refnos).join(",");
            let tgt = canonical_sorted_refnos(&v.target_refnos).join(",");
            format!(
                "{}:{src}:{tgt}:{:016x}:{}",
                v.room_num.trim().to_ascii_uppercase(),
                v.threshold_mm.to_bits(),
                v.has_column
            )
        },
        |v, fp| v.fingerprint = fp,
    );
}

/// 为单条属性/火灾分区规则的违规列表写入确定性指纹。
pub fn stamp_attr_violations(rule_id: &str, violations: &mut [AttrViolationJson]) {
    stamp_items(
        violations,
        |v| attr_base_digest(rule_id, v),
        |v| {
            let tgt = if rule_id == "elec-013" {
                String::new()
            } else {
                v.target_refno
                    .as_deref()
                    .map(normalize_refno_key)
                    .unwrap_or_default()
            };
            format!(
                "{}:{}:{}:{}:{}:{:016x}",
                normalize_refno_key(&v.source_refno),
                tgt,
                v.room_num
                    .as_deref()
                    .map(|r| r.trim().to_ascii_uppercase())
                    .unwrap_or_default(),
                v.highlight_color.unwrap_or(""),
                v.source_noun,
                v.threshold_mm.unwrap_or(0.0).to_bits()
            )
        },
        |v, fp| v.fingerprint = fp,
    );
}

/// 批量入口：为空间/房间/属性引擎整批结果集中打标（供测试与内部工具复用）。
pub fn stamp_spatial_results(results: &mut [RuleResultJson]) {
    for result in results {
        stamp_spatial_violations(result.id, &mut result.violations);
    }
}

pub fn stamp_room_results(results: &mut [RoomRuleResultJson]) {
    for result in results {
        stamp_room_violations(result.id, &mut result.violations);
    }
}

pub fn stamp_attr_results(results: &mut [AttrRuleResultJson]) {
    for result in results {
        stamp_attr_violations(result.id, &mut result.violations);
    }
}

// ---------------------------------------------------------------------------
// 无状态基线差分（POST /api/v1/rule-check/diff）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaselineViolationRef {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BaselineDiffRequest {
    #[serde(default)]
    pub baseline: Vec<BaselineViolationRef>,
    #[serde(default)]
    pub current: Vec<BaselineViolationRef>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BaselineDiffResponse {
    pub baseline_total: usize,
    pub current_total: usize,
    pub added_count: usize,
    pub unchanged_count: usize,
    pub resolved_count: usize,
    pub added: Vec<BaselineViolationRef>,
    pub unchanged: Vec<BaselineViolationRef>,
    pub resolved: Vec<BaselineViolationRef>,
}

fn dedup_refs(
    side: &str,
    items: Vec<BaselineViolationRef>,
) -> Result<(Vec<BaselineViolationRef>, HashMap<String, BaselineViolationRef>), String> {
    if items.len() > MAX_DIFF_ITEMS {
        return Err(format!(
            "{side} 条目数 {} 超过单次差分上限 {MAX_DIFF_ITEMS}",
            items.len()
        ));
    }
    let mut order = Vec::with_capacity(items.len());
    let mut map: HashMap<String, BaselineViolationRef> = HashMap::with_capacity(items.len());
    for (idx, mut item) in items.into_iter().enumerate() {
        let fp = item.fingerprint.trim().to_string();
        if fp.is_empty() {
            return Err(format!("{side}[{idx}] 缺少非空 fingerprint"));
        }
        if fp.len() > MAX_FINGERPRINT_LEN {
            return Err(format!(
                "{side}[{idx}] fingerprint 长度超出限制（> {MAX_FINGERPRINT_LEN}）"
            ));
        }
        item.fingerprint = fp;
        if !map.contains_key(&item.fingerprint) {
            order.push(item.clone());
            map.insert(item.fingerprint.clone(), item);
        }
    }
    Ok((order, map))
}

/// 计算 `current` 相对 `baseline` 的精确集合差分（按去重后的 `fingerprint` 判定）。
pub fn diff_fingerprints(req: BaselineDiffRequest) -> Result<BaselineDiffResponse, String> {
    let (baseline_order, baseline_map) = dedup_refs("baseline", req.baseline)?;
    let (current_order, current_map) = dedup_refs("current", req.current)?;

    let mut added = Vec::new();
    let mut unchanged = Vec::new();
    for item in current_order {
        if baseline_map.contains_key(&item.fingerprint) {
            unchanged.push(item);
        } else {
            added.push(item);
        }
    }

    let mut resolved = Vec::new();
    for item in baseline_order {
        if !current_map.contains_key(&item.fingerprint) {
            resolved.push(item);
        }
    }

    let baseline_total = baseline_map.len();
    let current_total = current_map.len();
    let added_count = added.len();
    let unchanged_count = unchanged.len();
    let resolved_count = resolved.len();

    Ok(BaselineDiffResponse {
        baseline_total,
        current_total,
        added_count,
        unchanged_count,
        resolved_count,
        added,
        unchanged,
        resolved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::rule_check::ItemJson;
    use crate::fast_model::rule_check::bran_rules::BranElemRefJson;
    use aios_core::RefU64;

    fn sample_spatial(a: u64, b: u64, measured: f32) -> ViolationJson {
        ViolationJson {
            fingerprint: String::new(),
            source: ItemJson {
                refno: RefU64(a),
                noun: "TUBI".to_string(),
            },
            target: ItemJson {
                refno: RefU64(b),
                noun: "WALL".to_string(),
            },
            measured_mm: measured,
            threshold_mm: 100.0,
            margin_mm: measured - 100.0,
            highlight_refnos: vec![RefU64(a).to_pdms_str(), RefU64(b).to_pdms_str()],
            accuracy: "aabb",
            exact_surface_mm: None,
            copy_named: false,
        }
    }

    fn is_v1_hex(fp: &str) -> bool {
        fp.len() == 27
            && fp.starts_with("v1:")
            && fp[3..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn spatial_fingerprint_is_format_valid_symmetric_and_measurement_invariant() {
        let mut forward = vec![sample_spatial(1001, 2002, 12.5)];
        let mut reversed_drifted = vec![sample_spatial(2002, 1001, 18.25)];
        stamp_spatial_violations("layout-005", &mut forward);
        stamp_spatial_violations("layout-005", &mut reversed_drifted);

        assert!(is_v1_hex(&forward[0].fingerprint));
        assert_eq!(forward[0].fingerprint, reversed_drifted[0].fingerprint);

        let mut other_rule = vec![sample_spatial(1001, 2002, 12.5)];
        stamp_spatial_violations("layout-001", &mut other_rule);
        assert_ne!(forward[0].fingerprint, other_rule[0].fingerprint);
    }

    #[test]
    fn bran_fingerprint_matches_across_slash_and_underscore_and_single_vs_run_all() {
        let mk_viol = |s: &str, t: &str| BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson {
                refno: s.to_string(),
                noun: "ELBO".to_string(),
                order: 2,
                weld_number: Some("W-01".to_string()),
                weld_kind: None,
            },
            target: BranElemRefJson {
                refno: t.to_string(),
                noun: "VALV".to_string(),
                order: 4,
                weld_number: None,
                weld_kind: None,
            },
            measured_mm: 80.0,
            threshold_mm: 150.0,
            margin_mm: -70.0,
            outside_diameter_mm: Some(114.3),
            severity: None,
            highlight_refnos: vec![s.to_string(), t.to_string()],
            detail: "straight run too short".to_string(),
        };

        let mut single_res = vec![BranRuleResultJson {
            id: "hyd-007",
            issue: 320,
            discipline: "水工",
            title: "t",
            requirement: "r",
            unit: "mm",
            checked_pairs: 1,
            violation_total: 1,
            violations: vec![mk_viol("~24381/145171", "24381/145172")],
            truncated: false,
            warnings: vec![],
        }];
        stamp_bran_results("24381/145170", &mut single_res);

        let mut run_all_res = vec![BranRunAllRuleJson {
            id: "hyd-007",
            issue: 320,
            discipline: "水工",
            title: "t",
            requirement: "r",
            unit: "mm",
            brans_checked: 1,
            checked_pairs: 1,
            violation_total: 1,
            violations: vec![super::super::bran_rules::BranRunAllViolationJson {
                branch_refno: "24381_145170".to_string(),
                violation: mk_viol("~24381_145171", "24381_145172"),
            }],
            truncated: false,
        }];
        stamp_bran_run_all_results(&mut run_all_res);

        let fp1 = &single_res[0].violations[0].fingerprint;
        let fp2 = &run_all_res[0].violations[0].violation.fingerprint;
        assert!(is_v1_hex(fp1));
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn room_and_attr_fingerprints_disambiguate_collisions_deterministically() {
        let mk_room = |room_num: &str, a: &str, b: &str, detail: &str| RoomViolationJson {
            fingerprint: String::new(),
            room_num: room_num.to_string(),
            source_refnos: vec![a.to_string()],
            target_refnos: vec![b.to_string()],
            measured_mm: 500.0,
            threshold_mm: 1800.0,
            margin_mm: -1300.0,
            has_column: false,
            highlight_refnos: vec![a.to_string(), b.to_string()],
            detail: detail.to_string(),
        };

        let mut r1 = vec![mk_room("r112", "24381/10", "24381/20", "pair")];
        let mut r2 = vec![mk_room("R112", "24381_20", "24381_10", "pair")];
        stamp_room_violations("elec-b25", &mut r1);
        stamp_room_violations("elec-b25", &mut r2);
        assert!(is_v1_hex(&r1[0].fingerprint));
        assert_eq!(r1[0].fingerprint, r2[0].fingerprint);

        let mut attrs = vec![
            AttrViolationJson {
                fingerprint: String::new(),
                source_refno: "24381/50".to_string(),
                source_noun: "ELCONN".to_string(),
                target_refno: None,
                room_num: Some("R100".to_string()),
                measured_mm: None,
                threshold_mm: None,
                highlight_color: Some("red"),
                highlight_refnos: vec!["24381/50".to_string()],
                detail: "dup A".to_string(),
            },
            AttrViolationJson {
                fingerprint: String::new(),
                source_refno: "24381_50".to_string(),
                source_noun: "ELCONN".to_string(),
                target_refno: None,
                room_num: Some("r100".to_string()),
                measured_mm: None,
                threshold_mm: None,
                highlight_color: Some("red"),
                highlight_refnos: vec!["24381_50".to_string()],
                detail: "dup B".to_string(),
            },
        ];
        stamp_attr_violations("elec-026", &mut attrs);
        assert!(is_v1_hex(&attrs[0].fingerprint));
        assert!(is_v1_hex(&attrs[1].fingerprint));
        assert_ne!(attrs[0].fingerprint, attrs[1].fingerprint);
    }

    #[test]
    fn diff_fingerprints_computes_added_unchanged_resolved_and_rejects_empty() {
        let r = |fp: &str| BaselineViolationRef {
            fingerprint: fp.to_string(),
            engine: Some("spatial".to_string()),
            rule_id: Some("layout-001".to_string()),
            label: None,
        };
        let out = diff_fingerprints(BaselineDiffRequest {
            baseline: vec![r("v1:aaa"), r("v1:bbb"), r("v1:aaa")],
            current: vec![r("v1:bbb"), r("v1:ccc")],
        })
        .expect("valid diff");
        assert_eq!(out.baseline_total, 2);
        assert_eq!(out.current_total, 2);
        assert_eq!(out.added_count, 1);
        assert_eq!(out.unchanged_count, 1);
        assert_eq!(out.resolved_count, 1);
        assert_eq!(out.added[0].fingerprint, "v1:ccc");
        assert_eq!(out.unchanged[0].fingerprint, "v1:bbb");
        assert_eq!(out.resolved[0].fingerprint, "v1:aaa");

        let err = diff_fingerprints(BaselineDiffRequest {
            baseline: vec![r("   ")],
            current: vec![],
        })
        .unwrap_err();
        assert!(err.contains("baseline[0]"));
    }

    #[test]
    fn collision_tie_breakers_and_attr_digests_remain_invariant_under_measurement_drift() {
        // Spatial & room collisions preserve indices when measured_mm / detail text drift
        let mut s_a = vec![sample_spatial(1001, 2002, 5.0), sample_spatial(1001, 2002, 12.0)];
        let mut s_b = vec![sample_spatial(1001, 2002, 20.0), sample_spatial(1001, 2002, 2.0)];
        stamp_spatial_violations("layout-005", &mut s_a);
        stamp_spatial_violations("layout-005", &mut s_b);
        assert_ne!(s_a[0].fingerprint, s_a[1].fingerprint);
        assert_eq!(s_a[0].fingerprint, s_b[0].fingerprint);
        assert_eq!(s_a[1].fingerprint, s_b[1].fingerprint);

        let mk_end = |measured: f64| RoomViolationJson {
            fingerprint: String::new(),
            room_num: "R201".to_string(),
            source_refnos: vec!["24381/1".to_string()],
            target_refnos: vec![],
            measured_mm: measured,
            threshold_mm: 100.0,
            margin_mm: measured - 100.0,
            has_column: false,
            highlight_refnos: vec!["24381_1".to_string()],
            detail: format!("实测 {measured:.1} mm"),
        };
        let mut rm_a = vec![mk_end(40.0), mk_end(80.0)];
        let mut rm_b = vec![mk_end(85.0), mk_end(35.0)];
        stamp_room_violations("elec-022", &mut rm_a);
        stamp_room_violations("elec-022", &mut rm_b);
        assert_ne!(rm_a[0].fingerprint, rm_a[1].fingerprint);
        assert_eq!(rm_a[0].fingerprint, rm_b[0].fingerprint);
        assert_eq!(rm_a[1].fingerprint, rm_b[1].fingerprint);

        // elec-013 ignores worst_box argmax & elec-026 ignores highlight_refnos member list changes
        let mut s2_a = vec![AttrViolationJson {
            fingerprint: String::new(),
            source_refno: "24381_700".to_string(),
            source_noun: "STRU".to_string(),
            target_refno: Some("24381_701".to_string()),
            room_num: None,
            measured_mm: Some(120.0),
            threshold_mm: Some(100.0),
            highlight_color: None,
            highlight_refnos: vec!["24381_700".to_string(), "24381_701".to_string()],
            detail: "box 701".to_string(),
        }];
        let mut s2_b = vec![AttrViolationJson {
            fingerprint: String::new(),
            source_refno: "24381_700".to_string(),
            source_noun: "STRU".to_string(),
            target_refno: Some("24381_702".to_string()),
            room_num: None,
            measured_mm: Some(150.0),
            threshold_mm: Some(100.0),
            highlight_color: None,
            highlight_refnos: vec![
                "24381_700".to_string(),
                "24381_701".to_string(),
                "24381_702".to_string(),
            ],
            detail: "box 702".to_string(),
        }];
        stamp_attr_violations("elec-013", &mut s2_a);
        stamp_attr_violations("elec-013", &mut s2_b);
        assert_eq!(s2_a[0].fingerprint, s2_b[0].fingerprint);
    }
}
