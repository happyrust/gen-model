use super::*;
use std::collections::HashMap;

const DB: u32 = 8000;

pub(crate) fn k(n: u32) -> Key {
    (DB, n)
}

/// 构造的一侧：元素头、成员表（原序）、属性、可选缺失的反向引用属性名（模拟无索引的 UDA 引用）。
#[derive(Debug, Clone, Default)]
pub(crate) struct World {
    pub(crate) headers: BTreeMap<Key, Header>,
    pub(crate) members: HashMap<Key, Vec<Key>>,
    pub(crate) attrs: HashMap<Key, Vec<(String, AttrValue)>>,
    pub(crate) missing_reverse_attrs: BTreeSet<String>,
}

impl World {
    pub(crate) fn add(&mut self, n: u32, noun: &str, owner: Option<u32>, name: Option<&str>, attrs: &[(&str, &str)]) -> &mut Self {
        self.headers.insert(
            k(n),
            Header {
                noun: noun.to_string(),
                owner: owner.map(k),
                name: name.map(str::to_string),
            },
        );
        if let Some(owner) = owner {
            self.members.entry(k(owner)).or_default().push(k(n));
        }
        self.attrs.insert(
            k(n),
            attrs
                .iter()
                .map(|(name, value)| (name.to_string(), AttrValue::Text(value.to_string())))
                .collect(),
        );
        self
    }

    pub(crate) fn set(&mut self, n: u32, attr: &str, value: &str) -> &mut Self {
        let list = self.attrs.entry(k(n)).or_default();
        list.retain(|(name, _)| name != attr);
        list.push((attr.to_string(), AttrValue::Text(value.to_string())));
        self
    }

    pub(crate) fn set_ref(&mut self, n: u32, attr: &str, target: u32) -> &mut Self {
        let list = self.attrs.entry(k(n)).or_default();
        list.retain(|(name, _)| name != attr);
        list.push((attr.to_string(), AttrValue::Refs(vec![k(target)])));
        self
    }

    pub(crate) fn rename(&mut self, n: u32, name: Option<&str>) -> &mut Self {
        self.headers.get_mut(&k(n)).expect("element").name = name.map(str::to_string);
        self
    }

    pub(crate) fn remove(&mut self, n: u32) -> &mut Self {
        let doomed: Vec<Key> = {
            let mut stack = vec![k(n)];
            let mut out = Vec::new();
            while let Some(at) = stack.pop() {
                out.push(at);
                stack.extend(self.members.get(&at).cloned().unwrap_or_default());
            }
            out
        };
        if let Some(owner) = self.headers.get(&k(n)).and_then(|header| header.owner) {
            self.members.get_mut(&owner).expect("owner").retain(|key| *key != k(n));
        }
        for key in doomed {
            self.headers.remove(&key);
            self.members.remove(&key);
            self.attrs.remove(&key);
        }
        self
    }

    pub(crate) fn move_to(&mut self, n: u32, owner: u32) -> &mut Self {
        let old = self.headers[&k(n)].owner.expect("owner");
        self.members.get_mut(&old).expect("old owner").retain(|key| *key != k(n));
        self.members.entry(k(owner)).or_default().push(k(n));
        self.headers.get_mut(&k(n)).expect("element").owner = Some(k(owner));
        self
    }

    pub(crate) fn reorder(&mut self, owner: u32, order: &[u32]) -> &mut Self {
        self.members.insert(k(owner), order.iter().map(|n| k(*n)).collect());
        self
    }

    pub(crate) fn index(&self, sesno: u32) -> SideIndex {
        SideIndex::new(sesno, self.headers.iter().map(|(key, header)| (*key, header.clone())))
    }
}

impl ContentSource for World {
    fn members(&self, key: Key) -> Result<Vec<Key>, String> {
        Ok(self.members.get(&key).cloned().unwrap_or_default())
    }

    fn attributes(&self, key: Key) -> Result<Vec<(String, AttrValue)>, String> {
        self.attrs
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("{} 读不出", key_text(key)))
    }

    fn referrers(&self, key: Key) -> Result<Vec<Key>, String> {
        let mut out: Vec<Key> = self
            .attrs
            .iter()
            .filter(|(_, attrs)| {
                attrs.iter().any(|(name, value)| {
                    !self.missing_reverse_attrs.contains(name.trim())
                        && matches!(value, AttrValue::Refs(targets) if targets.contains(&key))
                })
            })
            .map(|(referrer, _)| *referrer)
            .collect();
        out.sort_unstable();
        Ok(out)
    }

    fn has_reverse_table_for(&self, ref_attr: &str) -> bool {
        let target = ref_attr.trim();
        !self
            .missing_reverse_attrs
            .iter()
            .any(|missing| missing.eq_ignore_ascii_case(target))
    }
}

/// 别的库现在的名称表。
struct Foreign(BTreeMap<Key, String>);

impl ForeignNames for Foreign {
    fn current_name(&self, key: Key) -> Option<String> {
        self.0.get(&key).cloned()
    }
}

pub(crate) fn unit_types() -> Vec<String> {
    ["BRAN", "HANG", "SUPPO", "EQUI"].iter().map(|s| s.to_string()).collect()
}

/// 套件 8000 库的缩影：SITE / ZONE 下两台设备、一条管线。
pub(crate) fn suite() -> World {
    let mut w = World::default();
    w.add(1, "SITE", None, Some("/AIOS-SUITE-SITE"), &[])
        .add(2, "ZONE", Some(1), Some("/AIOS-SUITE-ZONE"), &[("POS", "0 0 0")])
        .add(10, "EQUI", Some(2), Some("/AIOS-SUITE-EQ-A"), &[("POS", "1000 0 0")])
        .add(11, "BOX", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "100"), ("YLEN", "200")])
        .add(20, "EQUI", Some(2), Some("/AIOS-SUITE-EQ-B"), &[("POS", "2000 0 0")])
        .add(21, "BOX", Some(20), None, &[("XLEN", "50")])
        .add(30, "PIPE", Some(2), Some("/AIOS-SUITE-PIPE"), &[])
        .add(31, "BRAN", Some(30), Some("/AIOS-SUITE-BRAN-S"), &[("HBOR", "100")])
        .add(32, "ELBO", Some(31), None, &[("ANGL", "90")])
        .add(33, "VALV", Some(31), Some("/AIOS-SUITE-V1"), &[("SPRE", "/YBS2")])
        .add(34, "TEE", Some(31), None, &[("ANGL", "0")]);
    w
}

fn run_with(a: &World, b: &World, candidates: Option<&[Key]>, scope: &[Key]) -> DiffOutcome {
    run_full(a, b, candidates, scope, &NoForeignNames)
}

fn run_full(
    a: &World,
    b: &World,
    candidates: Option<&[Key]>,
    scope: &[Key],
    foreign: &dyn ForeignNames,
) -> DiffOutcome {
    let (ia, ib) = (a.index(100), b.index(101));
    let types = unit_types();
    let rules = NameRules::default();
    let metadata = PureMetadata::default();
    diff_by_name(&DiffInput {
        dbnum: DB,
        a: Side { index: &ia, source: a },
        b: Side { index: &ib, source: b },
        scope,
        candidates,
        unit_types: &types,
        rules: &rules,
        metadata: &metadata,
        foreign,
    })
}

fn run(a: &World, b: &World) -> DiffOutcome {
    run_with(a, b, None, &[])
}

/// 两侧逐元素比出来的「动过的元素」：只在一侧、头不同、成员表不同、属性不同。
fn naive_candidates(a: &World, b: &World) -> Vec<Key> {
    let keys: BTreeSet<Key> = a.headers.keys().chain(b.headers.keys()).copied().collect();
    keys.into_iter()
        .filter(|key| {
            a.headers.get(key) != b.headers.get(key)
                || a.members.get(key) != b.members.get(key)
                || a.attrs.get(key) != b.attrs.get(key)
        })
        .collect()
}

fn row<'o>(outcome: &'o DiffOutcome, name: &str) -> &'o NameRow {
    let found: Vec<&NameRow> = outcome.rows.iter().filter(|row| row.name == name).collect();
    assert_eq!(found.len(), 1, "{name} 应当正好一行：{:#?}", outcome.rows);
    found[0]
}

fn unit<'o>(outcome: &'o DiffOutcome, name: &str) -> &'o UnitSummary {
    outcome
        .units
        .iter()
        .find(|unit| unit.name == name)
        .unwrap_or_else(|| panic!("没有 {name} 的单元汇总：{:#?}", outcome.units))
}

fn changed(outcome: &DiffOutcome) -> Vec<(String, Category)> {
    outcome
        .rows
        .iter()
        .filter(|row| row.category != Category::Unchanged)
        .map(|row| (row.name.clone(), row.category))
        .collect()
}

/// 两种算法（全比 / 只比候选）结论相同。
fn assert_modes_agree(a: &World, b: &World) {
    let full = run(a, b);
    let candidates = naive_candidates(a, b);
    let narrowed = run_with(a, b, Some(&candidates), &[]);
    assert_eq!(full.rows, narrowed.rows, "全比与只比候选的行不同");
    assert_eq!(full.units, narrowed.units, "全比与只比候选的单元汇总不同");
}

#[test]
fn auto_name_prefixes_match_copy_of_and_numbered_copy() {
    let rules = NameRules::default();
    assert_eq!(rules.kind(Some("/Copy-of-AIOS-SUITE-EQ-B")), NameKind::Auto);
    assert_eq!(rules.kind(Some("/Copy-(2)-of-X")), NameKind::Auto);
    assert_eq!(rules.kind(Some("/Copy-(12)-of-X")), NameKind::Auto);
    assert_eq!(rules.kind(Some("/Copy-()-of-X")), NameKind::Real, "{{n}} 至少一个数字");
    assert_eq!(rules.kind(Some("/-Copy-of--RX-CSV-S2018-BAR-3")), NameKind::Real, "不在开头的不算（D28）");
    assert_eq!(rules.kind(Some("/CODEX_DB8000_BR_COPY")), NameKind::Real);
    assert_eq!(rules.kind(Some("/COPY-OF-X")), NameKind::Real, "区分大小写");
    assert_eq!(rules.kind(Some("   ")), NameKind::Unnamed);
    assert_eq!(rules.kind(None), NameKind::Unnamed);
    assert_eq!(rules.real_name(Some("  /A  ")).as_deref(), Some("/A"), "只去首尾空白");

    let custom = NameRules::from_config(Some(&["/-Copy-of-".to_string(), " ".to_string()]));
    assert_eq!(custom.auto_name_prefixes, vec!["/-Copy-of-".to_string()]);
    assert!(custom.is_auto("/-Copy-of--RX-CSV-S2018-BAR-3"));
    assert_eq!(NameRules::from_config(Some(&[])), NameRules::default(), "空清单按缺省");
}

#[test]
fn identical_sides_are_all_unchanged_and_every_named_unit_has_a_summary() {
    let w = suite();
    let outcome = run(&w, &w);
    assert!(changed(&outcome).is_empty());
    assert_eq!(outcome.rows.len(), 8, "8 个有名构件各一行");
    let units: Vec<&str> = outcome.units.iter().map(|unit| unit.name.as_str()).collect();
    assert_eq!(units, vec!["/AIOS-SUITE-BRAN-S", "/AIOS-SUITE-EQ-A", "/AIOS-SUITE-EQ-B"]);
    assert!(outcome.units.iter().all(|unit| unit.category == Category::Unchanged));
    assert_eq!(unit(&outcome, "/AIOS-SUITE-BRAN-S").row_counts.unchanged, 2, "BRAN 自己 + 阀门");
    assert_eq!(outcome.skipped.unnamed, 3);
    assert_eq!(row(&outcome, "/AIOS-SUITE-SITE").unit_scope, Some(UnitScope::NoUnit));
}

/// 验收：`attr/rename_apply.mac`——旧名一行删除、新名一行新增，参考号相同，两行互相指明。
#[test]
fn rename_is_one_deleted_and_one_added_row_pointing_at_each_other() {
    let a = suite();
    let mut b = suite();
    b.rename(20, Some("/AIOS-SUITE-EQ-B-RENAMED"));
    let outcome = run(&a, &b);
    let old = row(&outcome, "/AIOS-SUITE-EQ-B");
    let new = row(&outcome, "/AIOS-SUITE-EQ-B-RENAMED");
    assert_eq!(old.category, Category::Deleted);
    assert_eq!(new.category, Category::Added);
    assert_eq!(old.renamed_to.as_deref(), Some("/AIOS-SUITE-EQ-B-RENAMED"));
    assert_eq!(new.renamed_from.as_deref(), Some("/AIOS-SUITE-EQ-B"));
    assert_eq!(old.old_refno, new.new_refno, "参考号相同");
    assert_eq!(old.old_refno.as_deref(), Some("8000/20"));
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-B").category, Category::Deleted);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-B-RENAMED").category, Category::Added);
    assert_eq!(
        unit(&outcome, "/AIOS-SUITE-EQ-B-RENAMED").renamed_from.as_deref(),
        Some("/AIOS-SUITE-EQ-B")
    );
    assert_modes_agree(&a, &b);
}

/// 改名之后旧名称被别的新构件占用：旧名称两侧都有（换号），新名称只是新增，不互相指明。
#[test]
fn renamed_away_and_reused_name_is_paired_by_name() {
    let a = suite();
    let mut b = suite();
    b.rename(20, Some("/AIOS-SUITE-EQ-B-OLD"));
    b.add(40, "EQUI", Some(2), Some("/AIOS-SUITE-EQ-B"), &[("POS", "2000 0 0")])
        .add(41, "BOX", Some(40), None, &[("XLEN", "50")]);
    let outcome = run(&a, &b);
    let reused = row(&outcome, "/AIOS-SUITE-EQ-B");
    assert_eq!(reused.category, Category::Unchanged);
    assert!(reused.renumbered);
    assert_eq!(reused.old_refno.as_deref(), Some("8000/20"));
    assert_eq!(reused.new_refno.as_deref(), Some("8000/40"));
    let moved_name = row(&outcome, "/AIOS-SUITE-EQ-B-OLD");
    assert_eq!(moved_name.category, Category::Added);
    assert_eq!(moved_name.renamed_from, None, "旧名称还在，不算改名");
    assert_modes_agree(&a, &b);
}

/// 验收：`delete/recreate_same_name_apply.mac`——成员同名同尺寸重建：它自己「未修改，换号」，单元未修改。
#[test]
fn member_recreated_with_same_name_and_content_is_unchanged_but_renumbered() {
    let a = suite();
    let mut b = suite();
    b.remove(11)
        .add(12, "BOX", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "100"), ("YLEN", "200")]);
    let outcome = run(&a, &b);
    let boxed = row(&outcome, "/AIOS-SUITE-BOX-A1");
    assert_eq!(boxed.category, Category::Unchanged);
    assert!(boxed.renumbered);
    assert_eq!(boxed.old_refno.as_deref(), Some("8000/11"));
    assert_eq!(boxed.new_refno.as_deref(), Some("8000/12"));
    assert_eq!(row(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Unchanged);
    assert!(!row(&outcome, "/AIOS-SUITE-EQ-A").renumbered);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Unchanged);
    assert!(changed(&outcome).is_empty());
    assert_modes_agree(&a, &b);
}

/// 用例 4：重建时改了尺寸——「修改，换号」，摘要指出尺寸；单元判修改。
#[test]
fn recreated_with_changed_dimension_is_modified_and_renumbered() {
    let a = suite();
    let mut b = suite();
    b.remove(11)
        .add(12, "BOX", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "150"), ("YLEN", "200")]);
    let outcome = run(&a, &b);
    let boxed = row(&outcome, "/AIOS-SUITE-BOX-A1");
    assert_eq!(boxed.category, Category::Modified);
    assert!(boxed.renumbered);
    assert_eq!(boxed.changes.len(), 1);
    assert_eq!(boxed.changes[0].kind, ChangeKind::Attr);
    assert_eq!(boxed.changes[0].attr.as_deref(), Some("XLEN"));
    assert_eq!(boxed.changes[0].text, "XLEN 从 100 改成 150");
    assert_eq!(row(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Unchanged, "有名成员的内容只记在它自己那一行");
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Modified, "单元汇总它下面的行");
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").row_counts.modified, 1);
    assert_modes_agree(&a, &b);
}

/// 验收：`create/equi_copy_apply.mac`——只有复制出来的设备一行新增，成员没有名字不出行，计入跳过。
#[test]
fn copied_equipment_with_unnamed_members_is_one_added_row() {
    let a = suite();
    let mut b = suite();
    b.add(50, "EQUI", Some(2), Some("/AIOS-SUITE-EQ-COPY"), &[("POS", "3000 0 0")])
        .add(51, "BOX", Some(50), None, &[("XLEN", "100")])
        .add(52, "CYLI", Some(50), None, &[("DIAM", "10")]);
    let before = run(&a, &a);
    let outcome = run(&a, &b);
    assert_eq!(
        changed(&outcome),
        vec![
            ("/AIOS-SUITE-EQ-COPY".to_string(), Category::Added),
            ("/AIOS-SUITE-ZONE".to_string(), Category::Modified),
        ],
        "新增的只有设备这一行；ZONE 下多了一个有名成员，ZONE 自己那一行判修改（D18、P2）"
    );
    assert_eq!(outcome.skipped.unnamed, before.skipped.unnamed + 2);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-COPY").category, Category::Added);
    assert_modes_agree(&a, &b);
}

/// 无名成员的增、删、改、换顺序让所属的有名构件判修改；只换参考号不算。
#[test]
fn unnamed_members_roll_up_to_the_named_owner() {
    let a = suite();

    let mut modified = suite();
    modified.set(32, "ANGL", "45");
    let outcome = run(&a, &modified);
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.category, Category::Modified);
    assert_eq!(bran.changes[0].member_index, Some(0));
    assert_eq!(bran.changes[0].text, "第 1 个成员（ELBO）的 ANGL 从 90 改成 45");
    assert_eq!(row(&outcome, "/AIOS-SUITE-V1").category, Category::Unchanged);
    assert_modes_agree(&a, &modified);

    let mut added = suite();
    added.add(35, "ELBO", Some(31), None, &[("ANGL", "30")]);
    let outcome = run(&a, &added);
    assert_eq!(row(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_eq!(row(&outcome, "/AIOS-SUITE-BRAN-S").changes[0].text, "新增第 4 个成员 无名 ELBO");
    assert_modes_agree(&a, &added);

    let mut deleted = suite();
    deleted.remove(34);
    let outcome = run(&a, &deleted);
    assert_eq!(row(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_modes_agree(&a, &deleted);

    let mut reordered = suite();
    reordered.reorder(31, &[34, 33, 32]);
    let outcome = run(&a, &reordered);
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.category, Category::Modified);
    assert_eq!(bran.changes[0].kind, ChangeKind::Order);
    assert_modes_agree(&a, &reordered);

    let mut renumbered = suite();
    renumbered
        .remove(32)
        .remove(33)
        .remove(34)
        .add(62, "ELBO", Some(31), None, &[("ANGL", "90")])
        .add(33, "VALV", Some(31), Some("/AIOS-SUITE-V1"), &[("SPRE", "/YBS2")])
        .add(64, "TEE", Some(31), None, &[("ANGL", "0")]);
    let outcome = run(&a, &renumbered);
    assert!(changed(&outcome).is_empty(), "无名成员只换参考号，内容顺序不变：{:#?}", changed(&outcome));
    assert_modes_agree(&a, &renumbered);
}

/// 自动命名的成员与无名成员一样上卷，它的名称不参与比较；它自己不出行。
#[test]
fn auto_named_members_roll_up_and_their_names_do_not_count() {
    let mut a = suite();
    a.add(13, "BOX", Some(10), Some("/Copy-of-AIOS-SUITE-BOX-A1"), &[("XLEN", "100")]);
    let mut renamed = a.clone();
    renamed.rename(13, Some("/Copy-(2)-of-AIOS-SUITE-BOX-A1"));
    let outcome = run(&a, &renamed);
    assert!(changed(&outcome).is_empty(), "自动命名成员的名称不参与");
    assert!(outcome.rows.iter().all(|row| !row.name.starts_with("/Copy")));

    let mut resized = a.clone();
    resized.set(13, "XLEN", "120");
    let outcome = run(&a, &resized);
    assert_eq!(changed(&outcome), vec![("/AIOS-SUITE-EQ-A".to_string(), Category::Modified)]);
    assert_modes_agree(&a, &resized);

    let base = suite();
    let outcome = run(&base, &a);
    assert_eq!(
        changed(&outcome),
        vec![("/AIOS-SUITE-EQ-A".to_string(), Category::Modified)],
        "用例 8a：多了一个 Copy-of 成员，所属设备判修改，成员不出行"
    );
    assert_eq!(outcome.skipped.auto_named, 1);
}

/// 只有 `CACHID` 或 `SPAMAP` 不同：未修改；`DESC` 不同：修改（两票都过，但本片只认两个戳）。
#[test]
fn stamps_alone_do_not_count_but_desc_does() {
    let a = suite();
    let mut stamped = suite();
    stamped.set(10, "CACHID", "7").set(11, "SPAMAP", "1 2");
    let outcome = run(&a, &stamped);
    assert!(changed(&outcome).is_empty());
    assert_modes_agree(&a, &stamped);

    let mut described = suite();
    described.set(10, "DESC", "pump");
    let outcome = run(&a, &described);
    assert_eq!(changed(&outcome), vec![("/AIOS-SUITE-EQ-A".to_string(), Category::Modified)]);
}

/// 重名不配对、报出来，所在单元判修改；同名不同类型不配对。
#[test]
fn duplicates_and_noun_changes_are_not_paired() {
    let a = suite();
    let mut dup = suite();
    dup.add(14, "BOX", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "100")]);
    let outcome = run(&a, &dup);
    assert!(outcome.rows.iter().all(|row| row.name != "/AIOS-SUITE-BOX-A1"), "重名的不出行");
    assert_eq!(outcome.duplicates.len(), 1);
    assert_eq!(outcome.duplicates[0].noun, "BOX");
    assert_eq!(outcome.duplicates[0].side, "target");
    assert_eq!(outcome.duplicates[0].refnos, vec!["8000/11", "8000/14"]);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Modified);

    let mut retyped = suite();
    retyped.remove(11).add(12, "CYLI", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("DIAM", "100")]);
    let outcome = run(&a, &retyped);
    let rows: Vec<(&str, Category, bool)> = outcome
        .rows
        .iter()
        .filter(|row| row.name == "/AIOS-SUITE-BOX-A1")
        .map(|row| (row.noun.as_str(), row.category, row.noun_changed))
        .collect();
    assert_eq!(rows, vec![("BOX", Category::Deleted, true), ("CYLI", Category::Added, true)]);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Modified);
    assert_modes_agree(&a, &retyped);
}

/// 没有真实名字的单元：没有汇总；它下面没有真实名字的成员怎么变都不影响任何一行；挂在它下面的有名构件
/// 照样出行，所属单元为空并标明原因（P1）。增删这样一个单元不算上级的修改（P2）。
#[test]
fn units_without_real_names_are_invisible() {
    let mut a = suite();
    a.add(70, "BRAN", Some(30), None, &[("HBOR", "50")])
        .add(71, "ELBO", Some(70), None, &[("ANGL", "90")])
        .add(72, "VALV", Some(70), Some("/AIOS-SUITE-V9"), &[]);
    let mut b = a.clone();
    b.set(71, "ANGL", "10").set(70, "HBOR", "65");
    let outcome = run(&a, &b);
    assert!(changed(&outcome).is_empty(), "{:#?}", changed(&outcome));
    assert!(outcome.units.iter().all(|unit| unit.noun != "BRAN" || unit.name == "/AIOS-SUITE-BRAN-S"));
    let valve = row(&outcome, "/AIOS-SUITE-V9");
    assert_eq!(valve.unit, None);
    assert_eq!(valve.unit_scope, Some(UnitScope::UnitUnnamed));
    assert_modes_agree(&a, &b);

    let base = suite();
    let mut without = a.clone();
    without.remove(70);
    let outcome = run(&a, &without);
    assert_eq!(
        changed(&outcome),
        vec![("/AIOS-SUITE-V9".to_string(), Category::Deleted)],
        "PIPE 不因无名单元被删而判修改"
    );
    assert_eq!(run(&base, &a).skipped.unnamed_units, 1);
}

/// 有名构件挪到另一个单元：一行修改，新旧两个单元都判修改。
#[test]
fn moving_a_named_member_to_another_unit_marks_both_units() {
    let a = suite();
    let mut b = suite();
    b.move_to(11, 20);
    let outcome = run(&a, &b);
    let boxed = row(&outcome, "/AIOS-SUITE-BOX-A1");
    assert_eq!(boxed.category, Category::Modified);
    assert_eq!(boxed.changes.last().map(|change| change.kind), Some(ChangeKind::Moved));
    let moved = boxed.moved_from.as_ref().expect("moved_from");
    assert_eq!(moved.owner.as_deref(), Some("/AIOS-SUITE-EQ-A"));
    assert_eq!(moved.unit.as_ref().map(|unit| unit.name.as_str()), Some("/AIOS-SUITE-EQ-A"));
    assert_eq!(boxed.unit.as_ref().map(|unit| unit.name.as_str()), Some("/AIOS-SUITE-EQ-B"));
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Modified);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-B").category, Category::Modified);
    assert_modes_agree(&a, &b);
}

/// #133 补充验收：上级只是改名（所属 PIPE 改名，下面的支管没有动），下面的有名构件不判修改、不出现
/// 旧属主新属主；改名的 PIPE 自己旧名一行删除、新名一行新增。
#[test]
fn renaming_an_ancestor_is_not_a_move_for_anything_below() {
    let a = suite();
    let mut b = suite();
    b.rename(30, Some("/AIOS-SUITE-PIPE-RENAMED"));
    let outcome = run(&a, &b);
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.category, Category::Unchanged);
    assert_eq!(bran.moved_from, None);
    assert_eq!(row(&outcome, "/AIOS-SUITE-PIPE").category, Category::Deleted);
    assert_eq!(row(&outcome, "/AIOS-SUITE-PIPE-RENAMED").category, Category::Added);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Unchanged);
    assert_modes_agree(&a, &b);
}

/// 单元删后同名重建、内容不变（引用按参考号比之前的情形：成员都没有对外引用）：单元与有名成员都是
/// 「未修改，换号」。
#[test]
fn whole_unit_recreated_identically_is_unchanged_and_renumbered() {
    let a = suite();
    let mut b = suite();
    b.remove(31)
        .add(81, "BRAN", Some(30), Some("/AIOS-SUITE-BRAN-S"), &[("HBOR", "100")])
        .add(82, "ELBO", Some(81), None, &[("ANGL", "90")])
        .add(83, "VALV", Some(81), Some("/AIOS-SUITE-V1"), &[("SPRE", "/YBS2")])
        .add(84, "TEE", Some(81), None, &[("ANGL", "0")]);
    let outcome = run(&a, &b);
    assert!(changed(&outcome).is_empty(), "{:#?}", changed(&outcome));
    let summary = unit(&outcome, "/AIOS-SUITE-BRAN-S");
    assert!(summary.renumbered);
    assert_eq!(summary.old_refno.as_deref(), Some("8000/31"));
    assert_eq!(summary.new_refno.as_deref(), Some("8000/81"));
    assert!(row(&outcome, "/AIOS-SUITE-V1").renumbered);
    assert_modes_agree(&a, &b);
}

/// #134：被引用的对象删后同名重建（参考号变、名称不变），引用方未修改。
#[test]
fn reference_to_a_recreated_same_name_target_is_unchanged() {
    let mut a = suite();
    a.set_ref(33, "CREF", 11);
    let mut b = a.clone();
    b.remove(11)
        .add(12, "BOX", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[("XLEN", "100"), ("YLEN", "200")])
        .set_ref(33, "CREF", 12);
    let outcome = run(&a, &b);
    assert!(changed(&outcome).is_empty(), "{:#?}", changed(&outcome));
    assert!(row(&outcome, "/AIOS-SUITE-BOX-A1").renumbered);
    assert_modes_agree(&a, &b);
}

/// #134：引用换到另一个名称的对象——引用方修改，摘要给出属性名和新旧目标的名称。
#[test]
fn reference_switched_to_another_name_is_modified_with_both_names() {
    let mut a = suite();
    a.set_ref(33, "CREF", 11);
    let mut b = a.clone();
    b.set_ref(33, "CREF", 20);
    let outcome = run(&a, &b);
    let valve = row(&outcome, "/AIOS-SUITE-V1");
    assert_eq!(valve.category, Category::Modified);
    let change = &valve.changes[0];
    assert_eq!(change.kind, ChangeKind::Ref);
    assert_eq!(change.attr.as_deref(), Some("CREF"));
    assert_eq!(change.from.as_deref(), Some("/AIOS-SUITE-BOX-A1"));
    assert_eq!(change.to.as_deref(), Some("/AIOS-SUITE-EQ-B"));
    assert_eq!(change.text, "CREF 的引用从 /AIOS-SUITE-BOX-A1 换成 /AIOS-SUITE-EQ-B");
    assert_modes_agree(&a, &b);
}

/// #134：目标没有真实名字、随所在单元一起重建而且位置没变——引用方未修改。描述是「最近的有名祖先 + 逐级类型[同类序号]」。
#[test]
fn reference_to_an_unnamed_member_rebuilt_with_its_unit_is_unchanged() {
    let mut a = suite();
    a.set_ref(10, "LINK", 34);
    let mut b = a.clone();
    b.remove(31)
        .add(81, "BRAN", Some(30), Some("/AIOS-SUITE-BRAN-S"), &[("HBOR", "100")])
        .add(82, "ELBO", Some(81), None, &[("ANGL", "90")])
        .add(83, "VALV", Some(81), Some("/AIOS-SUITE-V1"), &[("SPRE", "/YBS2")])
        .add(84, "TEE", Some(81), None, &[("ANGL", "0")])
        .set_ref(10, "LINK", 84);
    let outcome = run(&a, &b);
    assert!(changed(&outcome).is_empty(), "{:#?}", changed(&outcome));
    assert_modes_agree(&a, &b);

    let mut moved = a.clone();
    moved.reorder(31, &[34, 32, 33]).add(35, "TEE", Some(31), None, &[("ANGL", "0")]);
    moved.reorder(31, &[35, 32, 33, 34]);
    let outcome = run(&a, &moved);
    let equi = row(&outcome, "/AIOS-SUITE-EQ-A");
    assert_eq!(equi.category, Category::Modified, "同类序号变了：TEE[1] → TEE[2]");
    assert_eq!(equi.changes[0].from.as_deref(), Some("/AIOS-SUITE-BRAN-S/TEE[1]"));
    assert_eq!(equi.changes[0].to.as_deref(), Some("/AIOS-SUITE-BRAN-S/TEE[2]"));
    assert_modes_agree(&a, &moved);
}

/// #134：同一个库里被引用的对象改名（参考号没变）——引用方修改；引用方自己的记录没动，靠反向引用找到它。
#[test]
fn renaming_a_referenced_element_in_the_same_db_modifies_the_referrer() {
    let mut a = suite();
    a.set_ref(33, "CREF", 11);
    let mut b = a.clone();
    b.rename(11, Some("/AIOS-SUITE-BOX-A1-NEW"));
    let candidates = naive_candidates(&a, &b);
    assert_eq!(candidates, vec![k(11)], "引用方的记录没动");
    let outcome = run_with(&a, &b, Some(&candidates), &[]);
    let valve = row(&outcome, "/AIOS-SUITE-V1");
    assert_eq!(valve.category, Category::Modified);
    assert_eq!(valve.changes[0].to.as_deref(), Some("/AIOS-SUITE-BOX-A1-NEW"));
    assert_modes_agree(&a, &b);
}

/// #134：上级 ZONE 移动——它下面有真实名字的单元都判修改，摘要指出是哪一级上级动了；单元里其它有名构件不因此变成修改。
#[test]
fn moving_the_zone_modifies_every_named_unit_below_it() {
    let a = suite();
    let mut b = suite();
    b.set(2, "POS", "0 0 3000");
    let outcome = run(&a, &b);
    let mut names: Vec<String> = changed(&outcome).into_iter().map(|(name, _)| name).collect();
    names.sort();
    assert_eq!(
        names,
        vec!["/AIOS-SUITE-BRAN-S", "/AIOS-SUITE-EQ-A", "/AIOS-SUITE-EQ-B", "/AIOS-SUITE-ZONE"]
    );
    let equi = row(&outcome, "/AIOS-SUITE-EQ-A");
    assert_eq!(equi.changes.len(), 1);
    assert_eq!(equi.changes[0].kind, ChangeKind::ParentMoved);
    assert_eq!(equi.changes[0].text, "上级第 1 级 ZONE /AIOS-SUITE-ZONE 的 POS 从 0 0 0 改成 0 0 3000");
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.changes[0].text, "上级第 2 级 ZONE /AIOS-SUITE-ZONE 的 POS 从 0 0 0 改成 0 0 3000");
    assert_eq!(row(&outcome, "/AIOS-SUITE-BOX-A1").category, Category::Unchanged);
    assert_eq!(row(&outcome, "/AIOS-SUITE-V1").category, Category::Unchanged);
    assert_eq!(row(&outcome, "/AIOS-SUITE-PIPE").category, Category::Unchanged);
    assert!(outcome.units.iter().all(|unit| unit.category == Category::Modified));
    assert_modes_agree(&a, &b);
}

/// #134：别的库里的目标两侧都用它现在的名称；空引用、目标不存在各用固定记号；一直到库顶都没有有名祖先的退回参考号（P8）。
#[test]
fn foreign_null_missing_and_orphan_targets() {
    let foreign = Foreign(BTreeMap::from([
        ((7351, 5), "/YBS2-SPCO".to_string()),
        ((7351, 9), "/YBS2-SPCO".to_string()),
        ((7351, 7), "/YBS3-SPCO".to_string()),
    ]));
    let mut a = suite();
    a.attrs.get_mut(&k(33)).unwrap().push(("SPRE".into(), AttrValue::Refs(vec![(7351, 5)])));
    let mut rebuilt = a.clone();
    rebuilt.attrs.get_mut(&k(33)).unwrap().retain(|(name, _)| name != "SPRE");
    rebuilt.attrs.get_mut(&k(33)).unwrap().push(("SPRE".into(), AttrValue::Refs(vec![(7351, 9)])));
    let outcome = run_full(&a, &rebuilt, None, &[], &foreign);
    assert!(changed(&outcome).is_empty(), "外库目标换了参考号、名称没变：两侧相同");
    let unknown = run_full(&a, &rebuilt, None, &[], &NoForeignNames);
    assert_eq!(row(&unknown, "/AIOS-SUITE-V1").category, Category::Modified, "查不到外库名称时退回参考号，偏保守");

    let mut switched = a.clone();
    switched.attrs.get_mut(&k(33)).unwrap().retain(|(name, _)| name != "SPRE");
    switched.attrs.get_mut(&k(33)).unwrap().push(("SPRE".into(), AttrValue::Refs(vec![(7351, 7)])));
    let outcome = run_full(&a, &switched, None, &[], &foreign);
    let valve = row(&outcome, "/AIOS-SUITE-V1");
    assert_eq!(valve.changes[0].text, "SPRE 的引用从 /YBS2-SPCO 换成 /YBS3-SPCO", "规格换了名称：实质变化");

    let mut nulled = a.clone();
    nulled.set_ref(33, "CREF", 0);
    nulled.attrs.get_mut(&k(33)).unwrap().retain(|(name, _)| name != "CREF");
    nulled.attrs.get_mut(&k(33)).unwrap().push(("CREF".into(), AttrValue::Refs(vec![(0, 0)])));
    let mut dangling = a.clone();
    dangling.set_ref(33, "CREF", 999);
    let outcome = run(&nulled, &dangling);
    let change = &row(&outcome, "/AIOS-SUITE-V1").changes[0];
    assert_eq!(
        (change.from.as_deref(), change.to.as_deref()),
        (Some("<空引用>"), Some("<目标不存在>"))
    );

    let mut orphan_a = suite();
    orphan_a.add(90, "STRU", None, None, &[]).add(91, "FRMW", Some(90), None, &[]).set_ref(10, "LINK", 91);
    let mut orphan_b = orphan_a.clone();
    orphan_b.add(92, "FRMW", Some(90), None, &[]).set_ref(10, "LINK", 92);
    let outcome = run(&orphan_a, &orphan_b);
    let change = &row(&outcome, "/AIOS-SUITE-EQ-A").changes[0];
    assert_eq!(
        (change.from.as_deref(), change.to.as_deref()),
        (Some("8000/91"), Some("8000/92")),
        "没有有名祖先：退回参考号"
    );
}

/// 读不出来的一律判修改。
#[test]
fn unreadable_content_is_modified() {
    let a = suite();
    let mut b = suite();
    b.attrs.remove(&k(32));
    let outcome = run(&a, &b);
    assert_eq!(row(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
}

/// 范围：只看给定节点子树里的名称；同样的入参调两次结果相同。
#[test]
fn scope_limits_names_and_results_are_deterministic() {
    let a = suite();
    let mut b = suite();
    b.set(32, "ANGL", "45").set(11, "XLEN", "1");
    let scoped = run_with(&a, &b, None, &[k(30)]);
    let names: Vec<&str> = scoped.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, vec!["/AIOS-SUITE-BRAN-S", "/AIOS-SUITE-PIPE", "/AIOS-SUITE-V1"]);
    assert_eq!(scoped.units.len(), 1);
    let again = run_with(&a, &b, None, &[k(30)]);
    assert_eq!(scoped.rows, again.rows);
    assert_eq!(scoped.units, again.units);
}

/// 变化摘要有条数上限，超出标截断。
#[test]
fn change_summaries_are_capped() {
    let mut a = suite();
    let mut b = suite();
    for n in 0..(MAX_CHANGES as u32 + 5) {
        a.set(10, &format!("ATT{n:02}"), "1");
        b.set(10, &format!("ATT{n:02}"), "2");
    }
    let outcome = run(&a, &b);
    let equi = row(&outcome, "/AIOS-SUITE-EQ-A");
    assert_eq!(equi.changes.len(), MAX_CHANGES);
    assert!(equi.changes_truncated);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").changes.len(), MAX_UNIT_CHANGES);
}

/// 找引用方这一步做不了的一侧：成员、属性照读；`available = false` 是反向引用表没挂上，否则是点查报错。
struct NoReferrers<'w> {
    world: &'w World,
    available: bool,
}

impl ContentSource for NoReferrers<'_> {
    fn members(&self, key: Key) -> Result<Vec<Key>, String> {
        self.world.members(key)
    }

    fn attributes(&self, key: Key) -> Result<Vec<(String, AttrValue)>, String> {
        self.world.attributes(key)
    }

    fn referrers(&self, _key: Key) -> Result<Vec<Key>, String> {
        if self.available {
            Err("反向引用表读坏了".to_string())
        } else {
            Ok(Vec::new())
        }
    }

    fn referrers_available(&self) -> bool {
        self.available
    }
}

/// 找引用方做不完（表没挂上、点查失败、要查的元素超过上限）时，不留下没比过就记未修改的引用方：范围里每个名称都
/// 比内容，被改名对象的引用方照样判修改，并记一条告警。
#[test]
fn incomplete_referrer_lookup_falls_back_to_comparing_every_name() {
    let mut a = suite();
    a.set_ref(33, "CREF", 11);
    let mut b = a.clone();
    b.rename(11, Some("/AIOS-SUITE-BOX-A1-NEW"));
    let candidates = naive_candidates(&a, &b);
    let (ia, ib) = (a.index(100), b.index(101));
    let types = unit_types();
    let rules = NameRules::default();
    let metadata = PureMetadata::default();
    let judge = |source_a: &dyn ContentSource, source_b: &dyn ContentSource, cap: usize| {
        diff_by_name_capped(
            &DiffInput {
                dbnum: DB,
                a: Side { index: &ia, source: source_a },
                b: Side { index: &ib, source: source_b },
                scope: &[],
                candidates: Some(&candidates),
                unit_types: &types,
                rules: &rules,
                metadata: &metadata,
                foreign: &NoForeignNames,
            },
            cap,
        )
    };
    let full = run(&a, &b);
    let unattached = NoReferrers { world: &a, available: false };
    let failing = NoReferrers { world: &b, available: true };
    for (label, outcome) in [
        ("反向引用表没挂上", judge(&unattached, &b, MAX_REFERRER_LOOKUPS)),
        ("点查失败", judge(&a, &failing, MAX_REFERRER_LOOKUPS)),
        ("超过上限", judge(&a, &b, 0)),
    ] {
        assert_eq!(row(&outcome, "/AIOS-SUITE-V1").category, Category::Modified, "{label}");
        assert_eq!(outcome.rows, full.rows, "{label}：与每个名称都比的结论相同");
        assert_eq!(outcome.warnings.len(), 1, "{label}：{:?}", outcome.warnings);
    }
    assert!(
        judge(&a, &b, MAX_REFERRER_LOOKUPS).warnings.is_empty(),
        "做得完时不告警"
    );
}

/// 被跳过的数量按目标一侧、范围内数：没有名字的元素、自动命名的元素、没有真实名字的单元。两个入口用同一个数法。
#[test]
fn skipped_counts_cover_unnamed_auto_named_and_nameless_units() {
    let mut w = suite();
    w.add(70, "BRAN", Some(30), None, &[])
        .add(71, "EQUI", Some(2), Some("/Copy-of-AIOS-SUITE-EQ-B"), &[]);
    let index = w.index(101);
    let rules = NameRules::default();
    let all = skipped_in_scope(&index, &[], &rules, &unit_types());
    assert_eq!((all.unnamed, all.auto_named, all.unnamed_units), (4, 1, 2));
    let scoped = skipped_in_scope(&index, &[k(30)], &rules, &unit_types());
    assert_eq!((scoped.unnamed, scoped.auto_named, scoped.unnamed_units), (3, 0, 1));
    assert_eq!(run(&w, &w).skipped, all, "对比结果里带的就是这个数");
}

/// 库自带的元数据元素（类型 `DBMETA`，实际的名字是 `/*METABLOB HASH`）：E3D 每次存盘都改它名下 `DBMDAT` 的 `DBMVAL`。
/// 它有名字，但不出行；上级（WORL）的成员表里它照常占一个位置，上级那一行不受它的内容影响。全比和只比候选结论相同。
#[test]
fn db_metadata_elements_make_no_rows() {
    let mut a = suite();
    a.add(900, "WORL", None, Some("/*"), &[])
        .add(901, "DBMETA", Some(900), Some("/*METABLOB HASH"), &[])
        .add(902, "DBMDAT", Some(901), None, &[("DBMVAL", "57 49 99 50")]);
    let mut b = a.clone();
    b.set(902, "DBMVAL", "57 49 99 51");

    let outcome = run(&a, &b);
    assert!(
        outcome.rows.iter().all(|row| row.noun != "DBMETA"),
        "库元数据元素不出行：{:#?}",
        outcome.rows
    );
    assert!(changed(&outcome).is_empty(), "只有库元数据变了，不该有任何一行不是未修改：{:?}", changed(&outcome));
    assert_eq!(row(&outcome, "/*").category, Category::Unchanged, "上级的成员表里它只占位置");
    assert_modes_agree(&a, &b);

    // 它被删掉（或新建）时，上级的成员表少了（多了）一个位置，上级判修改；它自己仍不出行。
    let mut gone = a.clone();
    gone.remove(901);
    let outcome = run(&a, &gone);
    assert_eq!(changed(&outcome), vec![("/*".to_string(), Category::Modified)]);

    assert!(is_db_metadata_noun("DBMETA") && is_db_metadata_noun(" dbmeta "));
    assert!(!is_db_metadata_noun("DBMDAT") && !is_db_metadata_noun("EQUI"));
}

/// 摘要里的长值截断并注明总长；两个长值开头相同的，从第一处不同附近截，看得出差在哪。短值原样。
#[test]
fn long_values_in_change_summaries_are_clipped() {
    let mut a = suite();
    let mut b = suite();
    let long = |tail: &str| format!("{}{tail}", "0123456789".repeat(100));
    let filler = "x".repeat(MAX_CHANGE_VALUE_CHARS + 40);
    a.set(10, "BLOB", &long("-OLD")).set(10, "NOTE", "short");
    b.set(10, "BLOB", &long("-NEW")).set(10, "NOTE", &filler);

    let outcome = run(&a, &b);
    let equi = row(&outcome, "/AIOS-SUITE-EQ-A");
    let change = |attr: &str| {
        equi.changes
            .iter()
            .find(|change| change.attr.as_deref() == Some(attr))
            .unwrap_or_else(|| panic!("没有 {attr} 的摘要：{:#?}", equi.changes))
    };

    let blob = change("BLOB");
    let (from, to) = (blob.from.as_deref().expect("from"), blob.to.as_deref().expect("to"));
    assert_eq!(from, "…78901234567890123456789-OLD（共 1004 个字符）");
    assert_eq!(to, "…78901234567890123456789-NEW（共 1004 个字符）");
    assert_eq!(blob.text, format!("BLOB 从 {from} 改成 {to}"));

    let note = change("NOTE");
    assert_eq!(note.from.as_deref(), Some("short"), "短的那一个原样");
    assert_eq!(
        note.to.as_deref(),
        Some(format!("{}…（共 {} 个字符）", "x".repeat(MAX_CHANGE_VALUE_CHARS), MAX_CHANGE_VALUE_CHARS + 40).as_str())
    );

    // 两个值都不超过上限：一个字也不动。
    let edge = "y".repeat(MAX_CHANGE_VALUE_CHARS);
    let mut c = suite();
    c.set(10, "EDGE", &edge);
    let outcome = run(&suite(), &c);
    let equi = row(&outcome, "/AIOS-SUITE-EQ-A");
    assert_eq!(equi.changes[0].to.as_deref(), Some(edge.as_str()));
    assert_eq!(equi.changes[0].from, None);
}

fn run_with_metadata(
    a: &World,
    b: &World,
    candidates: Option<&[Key]>,
    metadata: &PureMetadata,
) -> DiffOutcome {
    let (ia, ib) = (a.index(100), b.index(101));
    let types = unit_types();
    let rules = NameRules::default();
    diff_by_name(&DiffInput {
        dbnum: DB,
        a: Side { index: &ia, source: a },
        b: Side { index: &ib, source: b },
        scope: &[],
        candidates,
        unit_types: &types,
        rules: &rules,
        metadata,
        foreign: &NoForeignNames,
    })
}

fn assert_manifest_modes_agree(a: &World, b: &World, metadata: &PureMetadata) {
    let full = run_with_metadata(a, b, None, metadata);
    let candidates = naive_candidates(a, b);
    let narrowed = run_with_metadata(a, b, Some(&candidates), metadata);
    assert_eq!(full.rows, narrowed.rows, "清单模式下全比与只比候选的行不同");
    assert_eq!(full.units, narrowed.units, "清单模式下全比与只比候选的单元汇总不同");
}

/// #136 用例 6（接清单后）：只改 FUNC / PURP / 戳在 name_diff 下判为 unchanged；
/// 改 DESC、TSPE、UDA 或字典无票属性判为 modified。
#[test]
fn case6_func_only_is_unchanged_and_desc_tspe_uda_are_modified_under_manifest() {
    let metadata = PureMetadata::manifest();
    let a = suite();

    for (attr, val) in [
        ("FUNC", "AIOS name-keyed func changed"),
        ("PURP", "PROCESS"),
        ("CACHID", "42"),
        ("SPAMAP", "1 2"),
    ] {
        let mut b = a.clone();
        b.set(10, attr, val);
        let outcome = run_with_metadata(&a, &b, None, &metadata);
        assert!(changed(&outcome).is_empty(), "{attr} only should be unchanged: {:?}", changed(&outcome));
        assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Unchanged);
        assert_manifest_modes_agree(&a, &b, &metadata);
    }

    for (target_key, unit_name, attr, val) in [
        (10, "/AIOS-SUITE-EQ-A", "DESC", "pump updated"),
        (31, "/AIOS-SUITE-BRAN-S", "TSPE", "/TRACE-1"),
        (10, "/AIOS-SUITE-EQ-A", ":ZD_WJBM", "DOC-001"),
        (10, "/AIOS-SUITE-EQ-A", ":ANY_CUSTOM_UDA", "VAL"),
        (10, "/AIOS-SUITE-EQ-A", "UNKNOWN_ATTR", "123"),
    ] {
        let mut b = a.clone();
        b.set(target_key, attr, val);
        let outcome = run_with_metadata(&a, &b, None, &metadata);
        assert_eq!(
            row(&outcome, unit_name).category,
            Category::Modified,
            "{attr} change must mark {unit_name} modified"
        );
        assert_eq!(unit(&outcome, unit_name).category, Category::Modified);
        assert_manifest_modes_agree(&a, &b, &metadata);
    }
}

/// #136 清单声明「从上级读」的属性变了（例如所属 PIPE 改名、SITE 改 DESC），读它的单元判修改并记在单元行上。
#[test]
fn manifest_ancestor_reads_mark_unit_modified_on_pipe_rename_and_site_desc() {
    let metadata = PureMetadata::manifest();
    let a = suite();

    let mut pipe_renamed = a.clone();
    pipe_renamed.rename(30, Some("/AIOS-SUITE-PIPE-RENAMED"));
    let outcome = run_with_metadata(&a, &pipe_renamed, None, &metadata);
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.category, Category::Modified);
    assert_eq!(bran.moved_from, None, "上级改名不算构件换属主（P9）");
    assert!(
        bran.changes.iter().any(|c| c.attr.as_deref() == Some("NAME")),
        "应记录上级 NAME 变化：{:?}",
        bran.changes
    );
    assert_eq!(unit(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_eq!(unit(&outcome, "/AIOS-SUITE-EQ-A").category, Category::Unchanged);
    assert_manifest_modes_agree(&a, &pipe_renamed, &metadata);

    let mut site_desc = a.clone();
    site_desc.set(1, "DESC", "site-desc-v2");
    let outcome = run_with_metadata(&a, &site_desc, None, &metadata);
    for unit_name in ["/AIOS-SUITE-BRAN-S", "/AIOS-SUITE-EQ-A", "/AIOS-SUITE-EQ-B"] {
        assert_eq!(row(&outcome, unit_name).category, Category::Modified);
        assert_eq!(unit(&outcome, unit_name).category, Category::Modified);
    }
    assert_manifest_modes_agree(&a, &site_desc, &metadata);
}

/// #136 清单声明「经引用读」的同库目标属性变了（例如经 HREF 引用的另一条 BRAN 改了 HSTU），引用方判修改。
#[test]
fn manifest_via_ref_same_db_attr_change_marks_referrer_modified() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(40, "PIPE", Some(2), Some("/AIOS-SUITE-PIPE-2"), &[])
        .add(41, "BRAN", Some(40), Some("/AIOS-SUITE-BRAN-2"), &[("HSTU", "/SPEC-A")])
        .set_ref(31, "HREF", 41);
    let mut b = a.clone();
    b.set(41, "HSTU", "/SPEC-B");

    let outcome = run_with_metadata(&a, &b, None, &metadata);
    let bran = row(&outcome, "/AIOS-SUITE-BRAN-S");
    assert_eq!(bran.category, Category::Modified);
    assert!(
        bran.changes
            .iter()
            .any(|c| c.kind == ChangeKind::Ref && c.attr.as_deref() == Some("HREF") && c.text.contains("HSTU")),
        "应记录经 HREF 引用的目标 HSTU 变化：{:?}",
        bran.changes
    );
    assert_eq!(unit(&outcome, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &b, &metadata);
}

/// #135 / #136：经 ATTA.CREF 找到支架 STRU 再上溯 ZONE，ZONE 改 :ZD_BZBM 或 NAME 时，
/// 所属仪表 BRAN 在全比与只比候选下都判修改。
#[test]
fn manifest_via_ref_ancestor_cref_zone_change_marks_unit_modified() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(50, "ZONE", None, Some("/SUPP-ZONE-1"), &[(":ZD_BZBM", "BZ-01")])
        .add(51, "SUPPO", Some(50), Some("/SUPP-1"), &[])
        .add(52, "STRU", Some(51), None, &[])
        .add(35, "ATTA", Some(31), None, &[])
        .set_ref(35, "CREF", 52);

    let mut bzbm_changed = a.clone();
    bzbm_changed.set(50, ":ZD_BZBM", "BZ-02");
    let out1 = run_with_metadata(&a, &bzbm_changed, None, &metadata);
    assert_eq!(row(&out1, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_eq!(unit(&out1, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &bzbm_changed, &metadata);

    let mut zone_renamed = a.clone();
    zone_renamed.rename(50, Some("/SUPP-ZONE-2"));
    let out2 = run_with_metadata(&a, &zone_renamed, None, &metadata);
    assert_eq!(row(&out2, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_eq!(unit(&out2, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &zone_renamed, &metadata);
}

/// #135 / #136：经 UDA 引用 :NphsAsr 找到支架 STRU 的 ZONE，哪怕反向表不含 :NphsAsr，
/// 在 ZONE 改 :ZD_BZBM、目标 STRU 改名/被删、或无名 STRU 上级 ZONE 改名时，只比候选也能安全退回并判仪表 BRAN 修改。
#[test]
fn manifest_uda_via_ref_nphsasr_zone_bzbm_falls_back_safely() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(50, "ZONE", None, Some("/SUPP-ZONE-N"), &[(":ZD_BZBM", "N-01")])
        .add(51, "STRU", Some(50), Some("/NPHS-STRU-1"), &[])
        .add(52, "STRU", Some(50), None, &[])
        .add(35, "ATTA", Some(31), None, &[])
        .set_ref(35, ":NphsAsr", 51);
    a.missing_reverse_attrs.insert(":NphsAsr".to_string());

    let mut bzbm = a.clone();
    bzbm.set(50, ":ZD_BZBM", "N-02");
    let out = run_with_metadata(&a, &bzbm, None, &metadata);
    assert_eq!(row(&out, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_eq!(unit(&out, "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &bzbm, &metadata);

    let mut target_renamed = a.clone();
    target_renamed.rename(51, Some("/NPHS-STRU-2"));
    assert_eq!(
        row(&run_with_metadata(&a, &target_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category,
        Category::Modified
    );
    assert_manifest_modes_agree(&a, &target_renamed, &metadata);

    let mut target_deleted = a.clone();
    target_deleted.remove(51);
    assert_eq!(
        row(&run_with_metadata(&a, &target_deleted, None, &metadata), "/AIOS-SUITE-BRAN-S").category,
        Category::Modified
    );
    assert_manifest_modes_agree(&a, &target_deleted, &metadata);

    let mut unnamed_base = a.clone();
    unnamed_base.set_ref(35, ":NphsAsr", 52);
    let mut zone_renamed = unnamed_base.clone();
    zone_renamed.rename(50, Some("/SUPP-ZONE-N2"));
    assert_eq!(
        row(&run_with_metadata(&unnamed_base, &zone_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category,
        Category::Modified
    );
    assert_manifest_modes_agree(&unnamed_base, &zone_renamed, &metadata);
}

/// #135 / #136：TREF -> NOZZ -> EQUI.NAME 与 HREF -> 子件 -> BRAN.NAME 在全比与只比候选下都判修改。
#[test]
fn manifest_via_ref_ancestor_tref_equi_and_href_bran_modes_agree() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(60, "SITE", None, Some("/M-SITE"), &[])
        .add(61, "ZONE", Some(60), Some("/M-ZONE"), &[])
        .add(62, "EQUI", Some(61), Some("/TARGET-EQ-1"), &[])
        .add(63, "NOZZ", Some(62), Some("/TARGET-NOZZ-1"), &[])
        .add(64, "PIPE", Some(61), Some("/M-PIPE"), &[])
        .add(65, "BRAN", Some(64), Some("/TARGET-BRAN-1"), &[])
        .add(66, "TEE", Some(65), Some("/TARGET-TEE-1"), &[])
        .set_ref(31, "TREF", 63)
        .set_ref(31, "HREF", 66);

    let mut equi_renamed = a.clone();
    equi_renamed.rename(62, Some("/TARGET-EQ-2"));
    assert_eq!(
        row(&run_with_metadata(&a, &equi_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category,
        Category::Modified
    );
    assert_manifest_modes_agree(&a, &equi_renamed, &metadata);

    let mut bran_renamed = a.clone();
    bran_renamed.rename(65, Some("/TARGET-BRAN-2"));
    assert_eq!(
        row(&run_with_metadata(&a, &bran_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category,
        Category::Modified
    );
    assert_manifest_modes_agree(&a, &bran_renamed, &metadata);
}

/// #135 / #136：两跳 via_ref（BRAN-1 -> HREF -> BRAN-2 -> HSTU -> SPCO）与多跳 HREF（含 SITE.:CNPEspco、child VALV）
/// 在全比与只比候选下都判修改。
#[test]
fn manifest_multi_hop_via_ref_and_href_valv_modes_agree() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(60, "SITE", None, Some("/PROC-SITE-1"), &[(":CNPEspco", "T")])
        .add(61, "ZONE", Some(60), Some("/PROC-ZONE-1"), &[(":CNPEdivco", "D1")])
        .add(62, "PIPE", Some(61), Some("/PROC-PIPE-1"), &[])
        .add(63, "BRAN", Some(62), Some("/PROC-BRAN-2"), &[])
        .add(64, "BRAN", Some(62), Some("/PROC-BRAN-3"), &[])
        .add(65, "VALV", Some(64), Some("/PROC-VALV-1"), &[])
        .add(70, "SPCO", Some(61), Some("/SPCO-A"), &[])
        .set_ref(31, "HREF", 63)
        .set_ref(63, "HREF", 64)
        .set_ref(63, "HSTU", 70);

    // 2-hop HSTU target SPCO 改名
    let mut spco_renamed = a.clone();
    spco_renamed.rename(70, Some("/SPCO-B"));
    assert_eq!(row(&run_with_metadata(&a, &spco_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &spco_renamed, &metadata);

    // 第 2 跳 BRAN-3 所属 SITE 改 :CNPEspco
    let mut site_uda = a.clone();
    site_uda.set(60, ":CNPEspco", "P");
    assert_eq!(row(&run_with_metadata(&a, &site_uda, None, &metadata), "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &site_uda, &metadata);

    // 第 2 跳 BRAN-3 名下子 VALV 改名
    let mut valv_renamed = a.clone();
    valv_renamed.rename(65, Some("/PROC-VALV-2"));
    assert_eq!(row(&run_with_metadata(&a, &valv_renamed, None, &metadata), "/AIOS-SUITE-BRAN-S").category, Category::Modified);
    assert_manifest_modes_agree(&a, &valv_renamed, &metadata);
}

/// #136 嵌套交付单元（SUPPO -> STRU -> HANG）：改内嵌 STRU.DESC 或外层 SUPPO.POS 时，
/// 内层 HANG 在全比与只比候选下都判修改。
#[test]
fn nested_delivery_unit_ancestor_reads_and_placement_modes_agree() {
    let metadata = PureMetadata::manifest();
    let mut a = suite();
    a.add(80, "SUPPO", Some(2), Some("/SUPPO-OUTER"), &[("POS", "0 0 0")])
        .add(81, "STRU", Some(80), None, &[("DESC", "stru-v1")])
        .add(82, "HANG", Some(81), Some("/HANG-INNER"), &[]);

    let mut stru_desc = a.clone();
    stru_desc.set(81, "DESC", "stru-v2");
    let out1 = run_with_metadata(&a, &stru_desc, None, &metadata);
    assert_eq!(row(&out1, "/HANG-INNER").category, Category::Modified);
    assert_eq!(unit(&out1, "/HANG-INNER").category, Category::Modified);
    assert_manifest_modes_agree(&a, &stru_desc, &metadata);

    let mut suppo_pos = a.clone();
    suppo_pos.set(80, "POS", "10 0 0");
    let out2 = run_with_metadata(&a, &suppo_pos, None, &metadata);
    assert_eq!(row(&out2, "/HANG-INNER").category, Category::Modified);
    assert_eq!(unit(&out2, "/HANG-INNER").category, Category::Modified);
    assert_manifest_modes_agree(&a, &suppo_pos, &metadata);
}

/// 同名不同类型不是同一个节点：不判重名、各自独立配对、修改互不影响、单独删一个时 `noun_changed` 为 false。
#[test]
fn same_name_different_noun_are_distinct_nodes() {
    let mut a = suite();
    a.add(90, "EQUI", Some(2), Some("/SAME-NODE"), &[("DESC", "equi-1")])
        .add(91, "BOX", Some(20), Some("/SAME-NODE"), &[("XLEN", "100")])
        .add(92, "BRAN", Some(30), Some("/SAME-UNIT"), &[("HBOR", "50")])
        .add(93, "EQUI", Some(2), Some("/SAME-UNIT"), &[("DESC", "u-1")]);

    let mut modified_one = a.clone();
    modified_one.set(91, "XLEN", "200").set(92, "HBOR", "80");
    let out = run(&a, &modified_one);
    assert!(out.duplicates.is_empty(), "同名不同类型不算重名：{:?}", out.duplicates);
    let rows_for_node: Vec<(&str, Category)> = out
        .rows
        .iter()
        .filter(|row| row.name == "/SAME-NODE")
        .map(|row| (row.noun.as_str(), row.category))
        .collect();
    assert_eq!(
        rows_for_node,
        vec![("BOX", Category::Modified), ("EQUI", Category::Unchanged)]
    );
    let mut unit_states: Vec<(&str, Category)> = out
        .units
        .iter()
        .filter(|unit| unit.name == "/SAME-UNIT")
        .map(|unit| (unit.noun.as_str(), unit.category))
        .collect();
    unit_states.sort_by_key(|(noun, _)| *noun);
    assert_eq!(
        unit_states,
        vec![("BRAN", Category::Modified), ("EQUI", Category::Unchanged)]
    );
    assert_modes_agree(&a, &modified_one);

    // 删掉其中一种类型时，保留下来的另一类型不动，且被删行的 noun_changed 为 false
    let mut deleted_one = a.clone();
    deleted_one.remove(91);
    let del_out = run(&a, &deleted_one);
    let box_del = del_out
        .rows
        .iter()
        .find(|row| row.name == "/SAME-NODE" && row.noun == "BOX")
        .expect("deleted BOX");
    assert_eq!(box_del.category, Category::Deleted);
    assert!(!box_del.noun_changed);
    let equi_kept = del_out
        .rows
        .iter()
        .find(|row| row.name == "/SAME-NODE" && row.noun == "EQUI")
        .expect("kept EQUI");
    assert_eq!(equi_kept.category, Category::Unchanged);
    assert_modes_agree(&a, &deleted_one);
}

/// 属主/所属单元名称相同但类型不同时，算挪动；引用目标名称相同但类型不同时，引用方判修改。
#[test]
fn same_name_different_noun_anchor_and_ref_target_detect_changes() {
    let mut a = suite();
    a.add(90, "ZONE", Some(1), Some("/SHARED-OWNER"), &[])
        .add(91, "SITE", None, Some("/SHARED-OWNER"), &[])
        .add(92, "BOX", Some(90), Some("/MOVING-BOX"), &[("XLEN", "50")])
        .add(93, "CYLI", Some(10), Some("/SHARED-REF"), &[("DIAM", "100")]);
    a.set_ref(33, "CREF", 11); // BOX /AIOS-SUITE-BOX-A1

    // 从 ZONE /SHARED-OWNER 挪到 SITE /SHARED-OWNER
    let mut moved_anchor = a.clone();
    moved_anchor.move_to(92, 91);
    let moved_out = run(&a, &moved_anchor);
    let box_row = row(&moved_out, "/MOVING-BOX");
    assert_eq!(box_row.category, Category::Modified);
    assert!(box_row.changes.iter().any(|c| c.kind == ChangeKind::Moved));
    assert_modes_agree(&a, &moved_anchor);

    // CREF 从 BOX /SHARED-REF-SAME 切换到同名不同类型的 CYLI /SHARED-REF-SAME
    let mut base_ref = a.clone();
    base_ref
        .add(94, "BOX", Some(10), Some("/SAME-TARGET"), &[("XLEN", "10")])
        .add(95, "CYLI", Some(10), Some("/SAME-TARGET"), &[("DIAM", "20")])
        .set_ref(33, "CREF", 94);
    let mut switched_ref = base_ref.clone();
    switched_ref.set_ref(33, "CREF", 95);
    let ref_out = run(&base_ref, &switched_ref);
    let valve = row(&ref_out, "/AIOS-SUITE-V1");
    assert_eq!(valve.category, Category::Modified);
    assert!(valve
        .changes
        .iter()
        .any(|c| c.kind == ChangeKind::Ref && c.attr.as_deref() == Some("CREF")));
    assert_modes_agree(&base_ref, &switched_ref);
}
