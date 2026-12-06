//! Extract-tree file identity (ADR-028).
//! Same-project `ams7355` + `ams7355_0001` are one logical dbnum: the highest
//! `_NNNN` leaf is the working file, the unsuffixed master is the parent layer.
//! Sibling extracts (`_0001` + `_0002`) and hand copies stay Duplicate.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub use aios_increment::phase::{
    CollapseResult, DbnumMismatch, ExtractFileName, SelectedFamily, collapse_extract_families,
    parse_extract_file_name,
};

/// Directory sibling of an extract leaf: strip `_NNNN` → unsuffixed master name.
/// Does not check that the file exists.
pub fn parent_path_of(leaf: &Path) -> Option<PathBuf> {
    let name = crate::data_interface::project_paths::logical_file_name(leaf)?;
    let parsed = parse_extract_file_name(&name)?;
    parsed.extract?;
    Some(
        crate::data_interface::project_paths::logical_with_file_name(
            leaf,
            &format!("{}{}", parsed.prefix, parsed.dbnum),
        ),
    )
}

/// Every refno the file's latest session indexes (e3d-io walks the one live
/// refno tree). The legacy `parse_file_db_index_data` scan this replaced took
/// the leaf entries of every index page in the file, live or not — on the
/// 429-database corpus 16% of what it returned belonged to trees no session
fn indexed_refno_set(path: &Path) -> anyhow::Result<HashSet<e3d_io::RefNo>> {
    let mut engine = e3d_io::ReadOnlyEngine::open(path)
        .map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
    Ok(engine
        .indexed_refnos()
        .map_err(|error| anyhow::anyhow!("walk refno index of {}: {error}", path.display()))?
        .into_iter()
        .map(|(refno, _page, _offset)| refno)
        .collect())
}

/// Count refnos present in the parent index but missing from the leaf.
pub fn parent_gap_refno_count(leaf: &Path, parent: &Path) -> anyhow::Result<usize> {
    let leaf_index = indexed_refno_set(leaf)?;
    let parent_index = indexed_refno_set(parent)?;
    Ok(parent_index
        .iter()
        .filter(|refno| !leaf_index.contains(refno))
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::dbnum_state::{FileAnomaly, check_file_against_state};

    fn p(name: &str) -> PathBuf { PathBuf::from(name) }

    #[test]
    fn parse_master_extract_and_sys() {
        let master = parse_extract_file_name("ams7355").expect("master");
        assert_eq!(master.prefix, "ams");
        assert_eq!(master.dbnum, 7355);
        assert_eq!(master.extract, None);
        let leaf = parse_extract_file_name("ams7355_0001").expect("leaf");
        assert_eq!(leaf.dbnum, 7355);
        assert_eq!(leaf.extract, Some(1));
        let wide = parse_extract_file_name("acp250705_0001").expect("six-digit");
        assert_eq!(wide.dbnum, 250705);
        assert_eq!(wide.extract, Some(1));
        assert!(parse_extract_file_name("amssys").is_none());
        assert!(parse_extract_file_name("jeuglb").is_none());
        assert!(parse_extract_file_name("ams1112_0001 copy").is_none());
    }

    #[test]
    fn parent_path_strips_extract_suffix() {
        assert_eq!(
            parent_path_of(Path::new(r"D:\ams000\ams7355_0001")),
            Some(PathBuf::from(r"D:\ams000\ams7355"))
        );
        assert_eq!(parent_path_of(Path::new(r"D:\ams000\ams7355")), None);
    }

    #[test]
    fn ams7355_parent_and_leaf_collapse_to_the_leaf() {
        let result = collapse_extract_families([
            ("AMS".into(), 7355, p("ams000/ams7355")),
            ("AMS".into(), 7355, p("ams000/ams7355_0001")),
        ]);
        assert!(result.duplicate_keys.is_empty(), "{:?}", result.duplicate_keys);
        assert_eq!(result.selected.len(), 1);
        assert_eq!(result.selected[0].leaf_path, p("ams000/ams7355_0001"));
        assert_eq!(result.selected[0].parent_path, Some(p("ams000/ams7355")));
        assert_eq!(result.shadowed_parents, vec![p("ams000/ams7355")]);
    }

    #[test]
    fn leaf_only_stays_the_candidate() {
        let result = collapse_extract_families([("AMS".into(), 7322, p("ams000/ams7322_0001"))]);
        assert!(result.duplicate_keys.is_empty());
        assert_eq!(result.selected[0].leaf_path, p("ams000/ams7322_0001"));
        assert_eq!(result.selected[0].parent_path, None);
        assert!(result.shadowed_parents.is_empty());
    }

    #[test]
    fn sibling_extracts_are_duplicate() {
        let result = collapse_extract_families([
            ("AMS".into(), 9990, p("ams000/ams9990_0001")),
            ("AMS".into(), 9990, p("ams000/ams9990_0002")),
        ]);
        assert_eq!(result.duplicate_keys, HashSet::from([("AMS".into(), 9990)]));
        assert!(result.selected.is_empty());
    }

    #[test]
    fn collapse_output_is_sorted_by_project_then_dbnum() {
        let result = collapse_extract_families([
            ("ZDJ".into(), 12, p("zdj000/zdj12")),
            ("AMS".into(), 9, p("ams000/ams9_0001")),
            ("AMS".into(), 9, p("ams000/ams9")),
            ("AMS".into(), 2, p("ams000/ams2")),
        ]);
        let keys: Vec<(String, u32)> = result
            .selected
            .iter()
            .map(|family| (family.project.clone(), family.dbnum))
            .collect();
        assert_eq!(keys, vec![("AMS".to_string(), 2), ("AMS".to_string(), 9), ("ZDJ".to_string(), 12)]);
        assert_eq!(result.shadowed_parents, vec![p("ams000/ams9")]);
    }

    #[test]
    fn a_copy_name_next_to_a_legal_extract_is_still_duplicate() {
        let result = collapse_extract_families([
            ("AMS".into(), 1112, p("ams000/ams1112_0001")),
            ("AMS".into(), 1112, p("ams000/ams1112_0001 copy")),
        ]);
        assert_eq!(result.duplicate_keys, HashSet::from([("AMS".into(), 1112)]));
    }

    #[test]
    fn filename_dbnum_mismatch_blocks() {
        let result = collapse_extract_families([("AMS".into(), 8000, p("ams000/ams7355_0001"))]);
        assert_eq!(result.mismatches.len(), 1);
        assert_eq!(result.mismatches[0].filename_dbnum, 7355);
        assert_eq!(result.mismatches[0].header_dbnum, 8000);
        assert_eq!(result.duplicate_keys, HashSet::from([("AMS".into(), 8000)]));
        assert!(result.selected.is_empty());
    }

    #[test]
    fn switching_master_to_leaf_with_sesno_regression_is_reinit() {
        let anomaly = check_file_against_state(
            Some("CATA"),
            Some(r"D:\ams000\ams7355"),
            13,
            "CATA",
            r"D:\ams000\ams7355_0001",
            12,
        );
        assert!(
            matches!(anomaly, Some(FileAnomaly::Rollback { .. })),
            "{anomaly:?}"
        );
    }

    #[test]
    fn switching_master_to_leaf_without_sesno_regression_is_path_migrated() {
        let anomaly = check_file_against_state(
            Some("CATA"),
            Some(r"D:\ams000\ams7355"),
            13,
            "CATA",
            r"D:\ams000\ams7355_0001",
            15,
        );
        assert_eq!(
            anomaly,
            Some(FileAnomaly::PathMigrated {
                old_path: r"D:\ams000\ams7355".into(),
                new_path: r"D:\ams000\ams7355_0001".into(),
            })
        );
    }

}
