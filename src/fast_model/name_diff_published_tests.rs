use super::*;
use crate::fast_model::name_diff::tests::{World, k, suite, unit_types};
use crate::fast_model::name_diff::{NameRules, PureMetadata};

const CHAIN: [u32; 5] = [100, 101, 102, 103, 104];
const TARGET: u32 = 104;

fn unit(n: u32, noun: &str, name: &str) -> CurrentUnit {
    CurrentUnit {
        key: k(n),
        noun: noun.to_string(),
        name: name.to_string(),
    }
}

fn version(n: u32, published: Option<u32>, fingerprint: Option<u32>) -> (Key, VersionRecord) {
    (
        k(n),
        VersionRecord {
            refno: k(n),
            status: Some("Insert".to_string()),
            published_sesno: published,
            fingerprint_sesno: fingerprint,
        },
    )
}

fn deleted(n: u32, name: &str, noun: &str, reason: &str) -> DeleteRef {
    DeleteRef {
        refno: k(n),
        name: name.to_string(),
        noun: noun.to_string(),
        reason: reason.to_string(),
    }
}

/// #137 验收第一条：六种基准情形各一条。
#[test]
fn six_baseline_situations() {
    let ledger = PublishedLedger {
        versions: HashMap::from([
            version(1, Some(102), Some(101)),
            version(2, None, Some(101)),
            version(3, None, None),
            version(4, Some(7), None),
            version(50, Some(103), None),
            version(60, None, Some(100)),
            version(70, Some(105), None),
        ]),
        deletes: vec![
            deleted(50, "/E-SUCC", "EQUI", "deleted"),
            deleted(60, "/E-RENAMED-AWAY", "EQUI", "renamed"),
            deleted(80, "/E-NEVER", "EQUI", "deleted"),
        ],
    };
    let units = [
        unit(1, "EQUI", "/E-PUB"),
        unit(2, "EQUI", "/E-FP"),
        unit(3, "EQUI", "/E-NONE"),
        unit(4, "EQUI", "/E-GONE-SESSION"),
        unit(51, "EQUI", "/E-SUCC"),
        unit(61, "EQUI", "/E-RENAMED-AWAY"),
        unit(81, "EQUI", "/E-NEVER"),
        unit(9, "EQUI", "/E-FRESH"),
        unit(70, "EQUI", "/E-AHEAD"),
    ];
    let plans: Vec<Plan> = plan_units(&units, &ledger, &CHAIN, TARGET)
        .into_iter()
        .map(|(_, plan)| plan)
        .collect();
    assert_eq!(
        plans,
        vec![
            Plan::Compare { sesno: 102, source: SOURCE_PUBLISHED_SESNO, superseded: None },
            Plan::Compare { sesno: 101, source: SOURCE_FINGERPRINT_SESNO, superseded: None },
            Plan::Problem { problem: PROBLEM_NO_BASELINE, sesno: None, source: None, superseded: None },
            Plan::Problem {
                problem: PROBLEM_NOT_ON_CHAIN,
                sesno: Some(7),
                source: Some(SOURCE_PUBLISHED_SESNO),
                superseded: None
            },
            Plan::Compare { sesno: 103, source: SOURCE_SUPERSEDED_RECORD, superseded: Some(k(50)) },
            Plan::Compare { sesno: 100, source: SOURCE_SUPERSEDED_RECORD, superseded: Some(k(60)) },
            Plan::NeverPublished,
            Plan::NeverPublished,
            Plan::Problem {
                problem: PROBLEM_NOT_ON_CHAIN,
                sesno: Some(105),
                source: Some(SOURCE_PUBLISHED_SESNO),
                superseded: None
            },
        ],
        "有提资会话号 / 只有指纹 / 两个都没有 / 不在链上 / 接替（删除、改名两种原因）/ \
         删除记录的旧参考号没有版本记录不算接替 / 从未提资 / 基准晚于目标"
    );
}

/// 接替不认：类型不同、旧参考号就是它自己（改回原名）。
#[test]
fn succession_needs_same_noun_and_another_refno() {
    let ledger = PublishedLedger {
        versions: HashMap::from([version(50, Some(103), None), version(51, Some(102), None)]),
        deletes: vec![
            deleted(50, "/X", "BRAN", "deleted"),
            deleted(51, "/Y", "EQUI", "renamed"),
        ],
    };
    assert_eq!(successor_record(&unit(52, "EQUI", "/X"), &ledger, &CHAIN), None, "类型不同");
    assert_eq!(
        plan_units(&[unit(51, "EQUI", "/Y")], &ledger, &CHAIN, TARGET)[0].1,
        Plan::Compare { sesno: 102, source: SOURCE_PUBLISHED_SESNO, superseded: None },
        "改回原名：用自己的版本记录，不算接替"
    );
}

/// 接替有多条旧记录（同一个位号删了建、建了又删，前一代的删除没推）：取最近一次提资的那条，不取参考号最小的。
#[test]
fn succession_takes_the_most_recently_published_record() {
    let ledger = PublishedLedger {
        versions: HashMap::from([
            version(50, None, Some(101)),
            version(55, Some(103), None),
            version(58, None, None),
            version(59, Some(7), None),
        ]),
        deletes: vec![
            deleted(50, "/X", "EQUI", "deleted"),
            deleted(55, "/X", "EQUI", "deleted"),
            deleted(58, "/X", "EQUI", "deleted"),
            deleted(59, "/X", "EQUI", "renamed"),
        ],
    };
    let current = unit(60, "EQUI", "/X");
    assert_eq!(
        successor_record(&current, &ledger, &CHAIN).map(|record| record.refno),
        Some(k(55)),
        "基准在链上最晚的那条；不在链上的（59）、没有基准的（58）排在后面"
    );
    assert_eq!(
        plan_units(&[current], &ledger, &CHAIN, TARGET)[0].1,
        Plan::Compare { sesno: 103, source: SOURCE_SUPERSEDED_RECORD, superseded: Some(k(55)) }
    );

    let no_baseline = PublishedLedger {
        versions: HashMap::from([version(50, None, None), version(55, None, None)]),
        deletes: vec![deleted(50, "/X", "EQUI", "deleted"), deleted(55, "/X", "EQUI", "deleted")],
    };
    assert_eq!(
        successor_record(&unit(60, "EQUI", "/X"), &no_baseline, &CHAIN).map(|record| record.refno),
        Some(k(55)),
        "分不出先后时取参考号大的"
    );
}

/// 消失的单元：有版本记录、还在待删除列表里、目标一侧不再是有真实名字的单元、没被接替。删除已经推过
/// （交付删除记录清掉了）的不算。
#[test]
fn gone_records_need_a_pending_delete_and_skip_current_and_taken_over_units() {
    let ledger = PublishedLedger {
        versions: HashMap::from([
            version(1, Some(100), None),
            version(2, Some(100), None),
            version(3, Some(100), None),
            version(4, Some(100), None),
        ]),
        deletes: vec![
            deleted(1, "/A", "EQUI", "renamed"),
            deleted(2, "/B", "EQUI", "deleted"),
            deleted(3, "/C", "EQUI", "deleted"),
        ],
    };
    let current = BTreeSet::from([k(1)]);
    let taken = BTreeSet::from([k(2)]);
    let gone: Vec<Key> = gone_records(&ledger, &current, &taken)
        .into_iter()
        .map(|record| record.refno)
        .collect();
    assert_eq!(gone, vec![k(3)], "4 的删除已经推过，交付删除记录不在了");
}

/// 目标一侧选单元：范围里有真实名字的单元；没有真实名字的只计数；重名的不进来、报出来。
#[test]
fn select_units_counts_unnamed_and_reports_duplicates() {
    let mut w = suite();
    w.add(70, "BRAN", Some(30), None, &[])
        .add(71, "EQUI", Some(2), Some("/Copy-of-AIOS-SUITE-EQ-B"), &[])
        .add(72, "EQUI", Some(2), Some("/DUP"), &[])
        .add(73, "EQUI", Some(2), Some("/DUP"), &[]);
    let index = w.index(TARGET);
    let selection = select_units(&index, &[], &NameRules::default(), &unit_types());
    let names: Vec<&str> = selection.in_scope.iter().map(|unit| unit.name.as_str()).collect();
    assert_eq!(names, vec!["/AIOS-SUITE-BRAN-S", "/AIOS-SUITE-EQ-A", "/AIOS-SUITE-EQ-B"]);
    assert_eq!(selection.unnamed_units, 2, "无名 BRAN + 自动命名的 EQUI");
    assert_eq!(selection.duplicates.len(), 1);
    assert!(selection.all_keys.contains(&k(72)), "重名的单元不算消失");

    let scoped = select_units(&index, &[k(30)], &NameRules::default(), &unit_types());
    assert_eq!(scoped.in_scope.len(), 1);
    assert_eq!(scoped.unnamed_units, 1);
}

fn group_outcome(a: &World, b: &World, scope: &[Key]) -> DiffOutcome {
    let (ia, ib) = (a.index(102), b.index(TARGET));
    let types = unit_types();
    let rules = NameRules::default();
    let metadata = PureMetadata::default();
    diff_by_name(&DiffInput {
        dbnum: 8000,
        a: Side { index: &ia, source: a },
        b: Side { index: &ib, source: b },
        scope,
        candidates: None,
        unit_types: &types,
        rules: &rules,
        metadata: &metadata,
        foreign: &NoForeignNames,
    })
}

/// 接替：旧单元删后同名重建、内容不变——新单元「未修改，换号」，旧、新参考号都对；容器行不出。
#[test]
fn succeeded_unit_is_unchanged_and_renumbered() {
    let a = suite();
    let mut b = suite();
    b.remove(10)
        .add(40, "EQUI", Some(2), Some("/AIOS-SUITE-EQ-A"), &[("POS", "1000 0 0")])
        .add(41, "BOX", Some(40), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "100"), ("YLEN", "200")]);
    let scope = BTreeSet::from([k(40), k(10)]);
    let outcome = group_outcome(&a, &b, &scope.iter().copied().collect::<Vec<_>>());
    let (rows, mut units) = keep_group(outcome, &scope);
    fill_baselines(
        &mut units,
        &HashMap::from([(k(40), Baseline { sesno: 102, source: SOURCE_SUPERSEDED_RECORD, superseded: Some(k(10)) })]),
    );
    assert_eq!(units.len(), 1);
    let summary = &units[0];
    assert_eq!(summary.category, Category::Unchanged);
    assert!(summary.renumbered);
    assert_eq!(summary.old_refno.as_deref(), Some("8000/10"));
    assert_eq!(summary.new_refno.as_deref(), Some("8000/40"));
    assert_eq!(summary.superseded_refno.as_deref(), Some("8000/10"));
    assert_eq!(summary.baseline_source.as_deref(), Some(SOURCE_SUPERSEDED_RECORD));
    assert!(rows.iter().all(|row| row.unit.is_some()), "容器行不出");
    assert!(rows.iter().all(|row| row.category == Category::Unchanged));
}

/// 改名的单元：旧名删除、新名新增并互相指明，新名那条不标「从未提资」（它有自己的版本记录）。
#[test]
fn renamed_unit_is_deleted_plus_added_and_not_never_published() {
    let a = suite();
    let mut b = suite();
    b.rename(20, Some("/AIOS-SUITE-EQ-B-NEW"));
    let scope = BTreeSet::from([k(20)]);
    let (_, mut units) = keep_group(group_outcome(&a, &b, &[k(20)]), &scope);
    fill_baselines(
        &mut units,
        &HashMap::from([(k(20), Baseline { sesno: 102, source: SOURCE_PUBLISHED_SESNO, superseded: None })]),
    );
    let pairs: Vec<(&str, Category, bool, Option<&str>, Option<&str>)> = units
        .iter()
        .map(|unit| {
            (
                unit.name.as_str(),
                unit.category,
                unit.never_published,
                unit.renamed_from.as_deref(),
                unit.renamed_to.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("/AIOS-SUITE-EQ-B", Category::Deleted, false, None, Some("/AIOS-SUITE-EQ-B-NEW")),
            ("/AIOS-SUITE-EQ-B-NEW", Category::Added, false, Some("/AIOS-SUITE-EQ-B"), None),
        ]
    );
    assert!(units.iter().all(|unit| unit.baseline_sesno == Some(102)));
}

/// 跨单元对账：有名构件从一个单元挪到另一个单元（两个单元基准不同、分在两组里）——并成一行修改，两个单元都判修改。
#[test]
fn moving_between_units_in_different_groups_is_one_modified_row() {
    let a = suite();
    let mut b = suite();
    b.move_to(11, 20);
    let group_a = BTreeSet::from([k(10)]);
    let group_b = BTreeSet::from([k(20)]);
    let (rows_a, units_a) = keep_group(group_outcome(&a, &b, &[k(10)]), &group_a);
    let (rows_b, units_b) = keep_group(group_outcome(&a, &b, &[k(20)]), &group_b);
    let (rows, units) = reconcile(
        rows_a.into_iter().chain(rows_b).collect(),
        units_a.into_iter().chain(units_b).collect(),
    );
    let moved: Vec<&NameRow> = rows.iter().filter(|row| row.name == "/AIOS-SUITE-BOX-A1").collect();
    assert_eq!(moved.len(), 1, "同一个名称只留一行");
    assert_eq!(moved[0].category, Category::Modified);
    assert!(moved[0].moved_from.is_some());
    let categories: Vec<(&str, Category)> = units
        .iter()
        .map(|unit| (unit.name.as_str(), unit.category))
        .collect();
    assert_eq!(
        categories,
        vec![("/AIOS-SUITE-EQ-A", Category::Modified), ("/AIOS-SUITE-EQ-B", Category::Modified)]
    );
}

/// 对账时同一个单元出现在两组里：新增 / 删除优先于修改、修改优先于未修改。
#[test]
fn reconcile_keeps_the_most_significant_summary() {
    let summary = |category: Category| UnitSummary {
        refno: "8000/1".into(),
        noun: "EQUI".into(),
        name: "/E".into(),
        category,
        old_refno: None,
        new_refno: None,
        renumbered: false,
        never_published: false,
        renamed_from: None,
        renamed_to: None,
        baseline_sesno: None,
        baseline_source: None,
        baseline_problem: None,
        superseded_refno: None,
        changes: Vec::new(),
        row_counts: Default::default(),
    };
    let (_, units) = reconcile(
        Vec::new(),
        vec![summary(Category::Unchanged), summary(Category::Modified), summary(Category::Unchanged)],
    );
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].category, Category::Modified);
}

/// 对账时同一个名称在两组里判出不同的类别（基准不同）：只留一行，取更重的那个，与先后无关。
#[test]
fn reconcile_keeps_one_row_per_name_with_the_most_significant_category() {
    let a = suite();
    let mut b = suite();
    b.set(11, "XLEN", "150");
    let box_row = |outcome: DiffOutcome| {
        outcome
            .rows
            .into_iter()
            .find(|row| row.name == "/AIOS-SUITE-BOX-A1")
            .expect("BOX-A1 的行")
    };
    let modified = box_row(group_outcome(&a, &b, &[k(10)]));
    let unchanged = box_row(group_outcome(&b, &b, &[k(10)]));
    assert_eq!((modified.category, unchanged.category), (Category::Modified, Category::Unchanged));
    for rows in [vec![unchanged.clone(), modified.clone()], vec![modified, unchanged]] {
        let (rows, _) = reconcile(rows, Vec::new());
        assert_eq!(rows.len(), 1, "同一个名称只留一行");
        assert_eq!(rows[0].category, Category::Modified);
    }
}

#[test]
fn select_units_separates_same_name_units_by_noun_and_reports_same_noun_duplicate() {
    let mut w = suite();
    w.add(70, "EQUI", Some(2), Some("/SAME-UNIT"), &[])
        .add(71, "BRAN", Some(30), Some("/SAME-UNIT"), &[])
        .add(72, "EQUI", Some(2), Some("/DUP-UNIT"), &[])
        .add(73, "EQUI", Some(2), Some("/DUP-UNIT"), &[]);
    let index = w.index(TARGET);
    let selection = select_units(&index, &[], &NameRules::default(), &unit_types());
    let mut same_name_nouns: Vec<&str> = selection
        .in_scope
        .iter()
        .filter(|unit| unit.name == "/SAME-UNIT")
        .map(|unit| unit.noun.as_str())
        .collect();
    same_name_nouns.sort_unstable();
    assert_eq!(same_name_nouns, vec!["BRAN", "EQUI"]);
    assert_eq!(selection.duplicates.len(), 1);
    assert_eq!(selection.duplicates[0].name, "/DUP-UNIT");
    assert_eq!(selection.duplicates[0].noun, "EQUI");
}
