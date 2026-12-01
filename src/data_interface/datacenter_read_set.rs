//! 名称口径（ADR-098，happyrust/gen-model#135 / #136）：嵌入 rs-server 扫出的「提资读取清单」，
//! 并按 #92 定稿的三条计算纯元数据属性名单。
//!
//! 判定纯元数据的三条（缺一不可）：
//! 1. 属性字典的变化类 DCHC == 0（[`model_impact::raw_dchc_code`] == `Some(0)`）；
//! 2. 模型生成器不读它（[`model_impact::generation_reads_attribute`] == `false`）；
//! 3. 提资不读它（[`datacenter_reads_attribute`] == `false`）。
//!
//! 例外：`CACHID`、`SPAMAP` 两个戳由 `name_diff::STAMP_ATTRIBUTES` 直接算纯元数据；
//! `NAME`、`DESC`、全部 `:` 开头的 UDA、以及字典里查不到变化类的属性一律算实质。

use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use serde::Deserialize;

use crate::data_interface::model_impact::{
    dchc_change_classes_snapshot, generation_read_set, generation_reads_attribute,
    normalize_attribute_name, raw_dchc_code,
};

#[derive(Debug, Deserialize)]
pub struct DatacenterReadSetFile {
    pub schema_version: u32,
    pub source_repo: String,
    pub source_path: String,
    pub source_commit: String,
    pub aios_core_rev: String,
    pub generator: String,
    pub names: Vec<String>,
    pub udas: Vec<String>,
    pub entries: Vec<DatacenterReadEntry>,
}

#[derive(Debug, Deserialize)]
pub struct DatacenterReadEntry {
    pub attribute: String,
    pub nouns: Vec<String>,
    pub access: Vec<DatacenterReadAccess>,
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DatacenterReadAccess {
    Direct,
    FromAncestor {
        ancestor_noun: String,
    },
    ViaRef {
        ref_attr: String,
    },
    ViaRefAncestor {
        ref_attr: String,
        ancestor_noun: String,
    },
}

/// 嵌入的 `datacenter_read_set.json`（来自 rs-server），懒解析一次。
pub fn datacenter_read_set_file() -> &'static DatacenterReadSetFile {
    static FILE: OnceLock<DatacenterReadSetFile> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!("datacenter_read_set.json"))
            .expect("datacenter_read_set.json 随源码入库，必须是合法 JSON")
    })
}

/// 提资读取的标准属性名集合（已归一化为大写）。
pub fn datacenter_read_set() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        datacenter_read_set_file()
            .names
            .iter()
            .map(|name| normalize_attribute_name(name))
            .collect()
    })
}

/// 提资是否读这个属性（标准属性看 `names`，`:` 开头的 UDA 看 `udas`）。
pub fn datacenter_reads_attribute(raw_name: &str) -> bool {
    let trimmed = raw_name.trim();
    if trimmed.starts_with(':') {
        return datacenter_read_set_file()
            .udas
            .iter()
            .any(|uda| uda.eq_ignore_ascii_case(trimmed));
    }
    datacenter_read_set().contains(&normalize_attribute_name(trimmed))
}

/// 按 #92 / #136 三条规则从三份输入算出的纯元数据标准属性名单（不含两个戳 `CACHID` / `SPAMAP`）。
pub fn name_diff_pure_metadata_names() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (name, &code) in dchc_change_classes_snapshot() {
        let upper = normalize_attribute_name(name);
        if upper.is_empty() || upper.starts_with(':') || upper == "NAME" || upper == "DESC" {
            continue;
        }
        if code != 0 || raw_dchc_code(&upper) != Some(0) {
            continue;
        }
        if generation_reads_attribute(&upper) || datacenter_reads_attribute(&upper) {
            continue;
        }
        out.insert(upper);
    }
    out
}

/// 生成可评审的快照文本：三份输入任何一份变化时，快照测试精确报出增减的属性名。
pub fn pure_metadata_snapshot_text() -> String {
    let file = datacenter_read_set_file();
    let dchc = dchc_change_classes_snapshot();
    let dchc_zero_count = dchc
        .iter()
        .filter(|(name, code)| **code == 0 && raw_dchc_code(name) == Some(0))
        .count();
    let blocked_by_datacenter_only: Vec<String> = dchc
        .iter()
        .filter_map(|(name, code)| {
            let upper = normalize_attribute_name(name);
            (*code == 0
                && raw_dchc_code(&upper) == Some(0)
                && !generation_reads_attribute(&upper)
                && datacenter_reads_attribute(&upper))
            .then_some(upper)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let pure = name_diff_pure_metadata_names();

    let mut lines = vec![
        format!("# source_repo: {}", file.source_repo),
        format!("# source_path: {}", file.source_path),
        format!("# source_commit: {}", file.source_commit),
        format!("# dchc_zero_count: {dchc_zero_count}"),
        format!("# generation_read_set_count: {}", generation_read_set().len()),
        format!("# datacenter_read_set_names_count: {}", file.names.len()),
        format!("# datacenter_read_set_udas_count: {}", file.udas.len()),
        format!(
            "# blocked_by_datacenter_only ({}): {}",
            blocked_by_datacenter_only.len(),
            blocked_by_datacenter_only.join(", ")
        ),
        format!("# pure_metadata_count: {}", pure.len()),
    ];
    lines.extend(pure);
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_metadata_snapshot_matches_three_votes() {
        let actual = pure_metadata_snapshot_text();
        let expected = include_str!("name_diff_pure_metadata_snapshot.txt").replace("\r\n", "\n");
        if actual != expected {
            let actual_lines: BTreeSet<&str> = actual.lines().filter(|l| !l.starts_with('#')).collect();
            let expected_lines: BTreeSet<&str> =
                expected.lines().filter(|l| !l.starts_with('#')).collect();
            let added: Vec<&str> = actual_lines.difference(&expected_lines).copied().collect();
            let removed: Vec<&str> = expected_lines.difference(&actual_lines).copied().collect();
            panic!(
                "pure metadata snapshot drifted (update src/data_interface/name_diff_pure_metadata_snapshot.txt if intentional).\n  added: {added:?}\n  removed: {removed:?}\n  actual header:\n{}",
                actual.lines().take(10).collect::<Vec<_>>().join("\n")
            );
        }
    }

    #[test]
    fn three_vote_invariants_for_issue_136() {
        let file = datacenter_read_set_file();
        assert_eq!(file.schema_version, 1);
        assert_eq!(file.source_repo, "happyrust/rs-server");
        assert_eq!(file.source_commit.len(), 40);
        assert!(file.source_commit.bytes().all(|b| b.is_ascii_hexdigit()));

        let pure = name_diff_pure_metadata_names();

        // #136 实施验证（V7）：FUNC、PURP 三票均满足，在纯元数据名单里。
        assert!(pure.contains("FUNC"), "FUNC must be pure metadata");
        assert!(pure.contains("PURP"), "PURP must be pure metadata");

        // DESC 与 TSPE 前两票均过（DCHC=0、生成器不读），靠提资读取清单第三票拦下。
        for attr in ["DESC", "TSPE"] {
            assert_eq!(raw_dchc_code(attr), Some(0));
            assert!(!generation_reads_attribute(attr));
            assert!(datacenter_reads_attribute(attr));
            assert!(!pure.contains(attr), "{attr} must stay substantive");
        }

        // NAME 与 #92 问题 4 全部 9 个引用属性均不在纯元数据名单里。
        for attr in [
            "NAME", "SPRE", "LSTU", "HSTU", "ISPE", "TSPE", "CATR", "CREF", "HREF", "TREF",
        ] {
            assert!(!pure.contains(attr), "{attr} must stay substantive");
        }

        let bzbm = file
            .entries
            .iter()
            .find(|entry| entry.attribute == ":ZD_BZBM")
            .expect(":ZD_BZBM entry");
        for expected_ref in ["CREF", ":NphsAsr"] {
            assert!(
                bzbm.access.iter().any(|acc| matches!(
                    acc,
                    DatacenterReadAccess::ViaRefAncestor { ref_attr, ancestor_noun }
                    if ref_attr == expected_ref && ancestor_noun == "ZONE"
                )),
                ":ZD_BZBM must record via_ref_ancestor({expected_ref}, ZONE): {:?}",
                bzbm.access
            );
        }
    }
}
