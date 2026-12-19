//! 增量查看专用。只隐藏整行都能由坐标末位差异解释的修改，不改精确对比或提资。
use super::{Category, DiffOutcome};
use crate::history::name_diff::{Change, ChangeKind, summarize_units};

// 把差值限制在相邻 f64 且至多 10⁻⁹ 个坐标单位，避免大坐标的一个步长掩盖实际位移。
fn adjacent(a: &str, b: &str) -> bool {
    let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) else {
        return false;
    };
    x.is_finite()
        && y.is_finite()
        && (x - y).abs() <= 1e-9
        && (x == y || x.next_up() == y || y.next_up() == x)
}

fn coordinate_change(change: &Change) -> bool {
    if change.kind != ChangeKind::Attr
        || !matches!(change.attr.as_deref(), Some("POS" | "HPOS" | "TPOS"))
    {
        return false;
    }
    let (Some(old), Some(new)) = (&change.from, &change.to) else {
        return false;
    };
    let mut a = old.split_ascii_whitespace();
    let mut b = new.split_ascii_whitespace();
    (0..3).all(|_| matches!((a.next(), b.next()), (Some(x), Some(y)) if adjacent(x, y)))
        && a.next().is_none()
        && b.next().is_none()
}

/// 先按完整的构件行过滤，再使用原有单元汇总规则。摘要有长度上限，不能从中判断
/// 单元是否只改了坐标。重名、移出成员和有实际变化的构件都会保留其原因。
pub(super) fn filter(outcome: &mut DiffOutcome, unit_types: &[String]) -> (usize, usize) {
    let mut hidden_rows = 0;
    let mut affected = false;
    for row in &mut outcome.rows {
        if row.category != Category::Modified || row.changes_truncated || row.local_changes == 0 {
            continue;
        }
        // 上级清单属性也可能是 Attr + HPOS，只有本地变化可以参与筛选。
        let before = row.changes.len();
        let mut index = 0;
        row.changes.retain(|change| {
            index += 1;
            index > row.local_changes || !coordinate_change(change)
        });
        let removed = before - row.changes.len();
        if removed == 0 {
            continue;
        }
        affected = true;
        row.local_changes -= removed;
        if row.changes.is_empty() && row.moved_from.is_none() && row.moved_from_unit.is_none() {
            row.category = Category::Unchanged;
            hidden_rows += 1;
        }
    }
    if !affected {
        return (0, 0);
    }
    let units = summarize_units(&outcome.rows, &outcome.duplicate_units, unit_types);
    let hidden_units = outcome
        .units
        .iter()
        .zip(&units)
        .filter(|(before, after)| {
            before.category == Category::Modified && after.category == Category::Unchanged
        })
        .count();
    outcome.units = units;
    (hidden_rows, hidden_units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::name_diff::tests::{k, run_with, run_with_metadata, suite, unit_types};
    use crate::history::name_diff::{AncestorReadRule, PureMetadata};

    const BEFORE: &str = "4086.31 15916.17 2700";
    const AFTER: &str = "4086.3099999999995 15916.17 2700";

    #[test]
    fn only_finite_three_component_positions_within_one_step_and_absolute_cap() {
        let mut change = Change {
            kind: ChangeKind::Attr,
            attr: Some("POS".into()),
            member_index: None,
            from: Some(BEFORE.into()),
            to: Some(AFTER.into()),
            text: String::new(),
        };
        for attr in ["POS", "HPOS", "TPOS"] {
            change.attr = Some(attr.into());
            assert!(coordinate_change(&change));
        }
        for attr in ["ORI", "XLEN", "DESC", ":POS", "POSS"] {
            change.attr = Some(attr.into());
            assert!(!coordinate_change(&change));
        }
        change.attr = Some("POS".into());
        for kind in [ChangeKind::Ref, ChangeKind::ParentMoved, ChangeKind::Moved] {
            change.kind = kind;
            assert!(!coordinate_change(&change));
        }
        change.kind = ChangeKind::Attr;
        for value in [
            "4086.309999999999 15916.17 2700",
            "4086.31 15916.17 2700.0000000001",
            "4086.31 15916.17",
            "4086.31 15916.17 2700 0",
            "NaN 15916.17 2700",
            "inf 15916.17 2700",
            "… 15916.17 2700",
        ] {
            change.to = Some(value.into());
            assert!(!coordinate_change(&change), "{value}");
        }
        change.to = None;
        assert!(!coordinate_change(&change));
        assert!(adjacent("-4086.31", "-4086.3099999999995"));
        assert!(adjacent("-0", "0"));
        let large = 1e12_f64;
        assert!(!adjacent(&large.to_string(), &large.next_up().to_string()));
    }

    #[test]
    fn unit_with_other_changes_survives_even_if_the_unit_summary_is_truncated() {
        let mut a = suite();
        a.set(31, "HPOS", BEFORE).set(32, "POS", BEFORE);
        for i in 40..47 {
            a.add(
                i,
                "ELBO",
                Some(31),
                Some(&format!("/P{i}")),
                &[("POS", BEFORE)],
            );
        }
        let mut b = a.clone();
        b.set(31, "HPOS", AFTER).set(32, "POS", AFTER);
        for i in 40..47 {
            b.set(i, "POS", AFTER);
        }
        let mut result = run_with(&a, &b, None, &[]);
        assert_eq!(filter(&mut result, &unit_types()), (8, 1));
        b.set(46, "XLEN", "0.00000001");
        let mut result = run_with(&a, &b, None, &[]);
        assert_eq!(filter(&mut result, &unit_types()), (7, 0));
        let branch = result.units.iter().find(|u| u.noun == "BRAN").unwrap();
        assert_eq!(branch.changes.len(), 1);
        assert!(branch.changes[0].contains("/P46") && branch.changes[0].contains("XLEN"));
        assert!(
            result
                .units
                .iter()
                .any(|u| u.noun == "BRAN" && u.category == Category::Modified)
        );
        assert!(result.rows.iter().any(|r| r.name == "/P46"
            && r.changes.len() == 1
            && r.changes[0].attr.as_deref() == Some("XLEN")));
    }

    #[test]
    fn local_and_inherited_coordinates_are_distinct_even_with_the_same_attribute() {
        let mut a = suite();
        a.set(30, "HPOS", BEFORE).set(31, "HPOS", BEFORE);
        let mut b = a.clone();
        b.set(30, "HPOS", AFTER).set(31, "HPOS", AFTER);
        let mut metadata = PureMetadata::default();
        metadata.ancestor_reads.push(AncestorReadRule {
            ancestor_noun: "PIPE".into(),
            attr: "HPOS".into(),
        });
        let mut result = run_with_metadata(&a, &b, None, &metadata);
        assert_eq!(filter(&mut result, &unit_types()), (1, 0));
        let unit = result.units.iter().find(|u| u.noun == "BRAN").unwrap();
        assert_eq!(unit.category, Category::Modified);
        assert_eq!(unit.changes.len(), 1);
        assert!(unit.changes[0].contains("上级"));
    }

    #[test]
    fn identical_read_errors_cannot_mask_real_changes_alongside_member_roundoff() {
        let mut a = suite();
        a.attrs.remove(&k(34));
        a.set(32, "POS", BEFORE);
        let mut b = a.clone();
        b.set(32, "POS", AFTER);
        let mut result = run_with(&a, &b, None, &[]);
        assert!(result.incomplete);
        assert_eq!(filter(&mut result, &unit_types()), (0, 0));
        assert!(
            result
                .units
                .iter()
                .any(|u| u.noun == "BRAN" && u.category == Category::Modified)
        );
    }

    #[test]
    fn ambiguous_incomplete_or_moved_elements_cannot_disappear_as_roundoff() {
        let mut a = suite();
        a.set(31, "HPOS", BEFORE);
        let mut b = a.clone();
        b.set(31, "HPOS", AFTER);
        let mut result = run_with(&a, &b, None, &[]);
        result
            .rows
            .iter_mut()
            .find(|r| r.noun == "BRAN")
            .unwrap()
            .changes_truncated = true;
        assert_eq!(filter(&mut result, &unit_types()), (0, 0));
        let mut moved = b.clone();
        moved.move_to(33, 10);
        let mut result = run_with(&a, &moved, None, &[]);
        filter(&mut result, &unit_types());
        assert_eq!(
            result
                .units
                .iter()
                .filter(|u| u.category == Category::Modified)
                .count(),
            2
        );
        for w in [&mut a, &mut b] {
            w.add(40, "VALV", Some(31), Some("/DUP"), &[]).add(
                41,
                "VALV",
                Some(31),
                Some("/DUP"),
                &[],
            );
        }
        let mut result = run_with(&a, &b, None, &[]);
        assert_eq!(filter(&mut result, &unit_types()), (1, 0));
        assert!(
            result
                .units
                .iter()
                .any(|u| u.noun == "BRAN" && u.category == Category::Modified)
        );
    }
}
