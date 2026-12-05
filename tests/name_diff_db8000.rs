//! 名称口径（ADR-098，#133 / #134）在真实 8000 库会话链上的回归：issue-019 夹具（会话 24 → 25 删子件 BOX
//! `24384/24779` → 26 删设备 EQUI `24384/24778`）。
//!
//! 断言是数据驱动的，不写死名称：
//! 1. 「只比索引差分候选」与「每个名称都比内容」两种算法逐行、逐单元相同（候选上卷、反向引用找引用方的完备性）；
//! 2. 同一会话对自己比，全部未修改；同样的入参调两次结果相同；
//! 3. 被删的元素：有真实名字的出删除行；没有的，由最近的有名祖先判修改（上卷）；
//! 4. 基准会话上能点查反向引用表（#134 V4）；
//! 5. 只读：库文件前后字节相同。
//!
//! 跑法：`cargo test --test name_diff_db8000 -- --nocapture`

#[path = "../tools/aios-probes/src/bin/db8000_two_delete_fixture/archive.rs"]
#[allow(dead_code)]
mod archive;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aios_database::data_interface::direct_store::DirectSchema;
use aios_database::data_interface::e3d_collector::open_pinned_set;
use aios_database::data_interface::generation_root::resolve_delivery_unit_types;
use aios_database::fast_model::name_diff::{
    AttrValue, Category, ContentSource, DiffInput, DiffOutcome, Key, NameRules, NoForeignNames,
    PureMetadata, Side, SideIndex, diff_by_name,
};
use aios_database::fast_model::name_diff_source::{SetContent, scan_side};
use archive::verify_and_extract;

const EQUI: Key = (24384, 24778);
const BOX: Key = (24384, 24779);

fn fixture_root() -> PathBuf {
    std::env::var_os("AIOS_DB8000_TWO_DELETE_FIXTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete")
        })
}

struct Pinned {
    index: SideIndex,
    content: SetContent,
}

fn pin(schema: &DirectSchema, file: &Path, sesno: u32) -> Pinned {
    let (index, bad) = scan_side(file, sesno).expect("scan the session");
    assert_eq!(bad, 0, "会话 {sesno} 的名称表里不该有读坏的元素");
    let set: Arc<_> = open_pinned_set(schema, file, "DESI", sesno).expect("pin the session");
    let mut content = SetContent::new(set);
    content
        .attach_references(file, sesno)
        .expect("反向引用表在这个会话上打得开");
    Pinned { index, content }
}

fn diff(a: &Pinned, b: &Pinned, candidates: Option<&[Key]>) -> DiffOutcome {
    let types = resolve_delivery_unit_types(&[]);
    let rules = NameRules::default();
    let metadata = PureMetadata::manifest();
    diff_by_name(&DiffInput {
        dbnum: 8000,
        a: Side {
            index: &a.index,
            source: &a.content,
        },
        b: Side {
            index: &b.index,
            source: &b.content,
        },
        scope: &[],
        candidates,
        unit_types: &types,
        rules: &rules,
        metadata: &metadata,
        foreign: &NoForeignNames,
    })
}

/// V4：在基准会话（24）上，按目标参考号点查库文件自带的反向引用表。取会话 24 里同库的引用边当样本，
/// 看被引用的目标能不能点回引用方。反向表只覆盖一部分引用属性，所以只要求点查本身不出错、并打印命中数。
fn probe_reverse_lookup_at_base(pinned: &Pinned) {
    let mut checked = 0usize;
    let mut hits = 0usize;
    for (key, _) in pinned.index.iter() {
        if checked >= 200 {
            break;
        }
        let Ok(attributes) = pinned.content.attributes(*key) else {
            continue;
        };
        for (_, value) in attributes {
            let AttrValue::Refs(targets) = value else {
                continue;
            };
            for target in targets {
                if e3d_io::refno::RefNo::new(target.0, target.1).dbno() != 8000
                    || pinned.index.header(target).is_none()
                {
                    continue;
                }
                checked += 1;
                let referrers = pinned
                    .content
                    .referrers(target)
                    .expect("基准会话上点查反向引用表不出错");
                if referrers.contains(key) {
                    hits += 1;
                }
            }
        }
    }
    println!("V4：会话 24 上点查了 {checked} 条同库引用边的目标，{hits} 条点回了引用方（其余属性不在反向表里）");
    assert!(checked > 0, "会话 24 里应当有同库引用边");
}

fn window_candidates(file: &Path, a: u32, b: u32) -> Vec<Key> {
    e3d_model::increment::collect_window(file, a, b)
        .expect("index diff")
        .diff
        .changes
        .iter()
        .map(|candidate| {
            let refno = candidate.refno();
            (refno.word0, refno.word1)
        })
        .collect()
}

fn changed(outcome: &DiffOutcome) -> Vec<(String, String, Category)> {
    outcome
        .rows
        .iter()
        .filter(|row| row.category != Category::Unchanged)
        .map(|row| (row.name.clone(), row.noun.clone(), row.category))
        .collect()
}

/// 被删元素该落在哪一行：有真实名字就是它自己（删除）；否则是 A 侧最近的有名祖先（修改）。
fn expected_row(a: &Pinned, key: Key) -> (String, Category) {
    let rules = NameRules::default();
    let header = a.index.header(key).expect("present at base");
    if let Some(name) = rules.real_name(header.name.as_deref()) {
        return (name, Category::Deleted);
    }
    for at in a.index.chain(key).into_iter().skip(1) {
        let header = a.index.header(at).expect("ancestor");
        if let Some(name) = rules.real_name(header.name.as_deref()) {
            return (name, Category::Modified);
        }
    }
    panic!("{key:?} 一直到库顶都没有有名祖先");
}

#[test]
fn name_diff_on_the_issue019_session_chain() {
    let extracted = verify_and_extract(&fixture_root()).expect("verify and extract the fixture");
    let file = extracted.path_for_role("parent_deleted").expect("final snapshot");
    let before_bytes = std::fs::read(&file).expect("read the file");
    let schema = DirectSchema::open_from_env().expect("open the e3d template schema");
    let s24 = pin(&schema, &file, 24);
    let s25 = pin(&schema, &file, 25);
    let s26 = pin(&schema, &file, 26);
    probe_reverse_lookup_at_base(&s24);

    let same = diff(&s24, &s24, None);
    assert!(changed(&same).is_empty(), "同一会话对自己比：{:#?}", changed(&same));
    assert!(same.units.iter().all(|unit| unit.category == Category::Unchanged));
    println!(
        "会话 24：{} 个元素，{} 个有名构件行，{} 个有真实名字的单元，跳过 {:?}",
        s24.index.len(),
        same.rows.len(),
        same.units.len(),
        same.skipped
    );

    for (a, b, sa, sb) in [(&s24, &s25, 24, 25), (&s25, &s26, 25, 26), (&s24, &s26, 24, 26)] {
        let candidates = window_candidates(&file, sa, sb);
        let full = diff(a, b, None);
        let narrowed = diff(a, b, Some(&candidates));
        println!(
            "{sa}→{sb}：候选 {} 个，变化 {:?}，只比候选时逐个比了 {} 个名称（全比 {} 个）",
            candidates.len(),
            changed(&full),
            narrowed.compared,
            full.compared
        );
        assert_eq!(full.rows, narrowed.rows, "{sa}→{sb}：两种算法的行不同");
        assert_eq!(full.units, narrowed.units, "{sa}→{sb}：两种算法的单元汇总不同");
        assert_eq!(diff(a, b, Some(&candidates)).rows, narrowed.rows, "同样的入参两次结果相同");
        assert!(full.duplicates.is_empty(), "同一侧不该有重名：{:?}", full.duplicates);
    }

    let child = diff(&s24, &s25, None);
    let (name, category) = expected_row(&s24, BOX);
    assert!(
        changed(&child).iter().any(|(n, _, c)| *n == name && *c == category),
        "24→25 删了 BOX：{name} 应当是 {category:?}，实际 {:#?}",
        changed(&child)
    );

    let parent = diff(&s25, &s26, None);
    let (name, category) = expected_row(&s25, EQUI);
    assert!(
        changed(&parent).iter().any(|(n, _, c)| *n == name && *c == category),
        "25→26 删了 EQUI：{name} 应当是 {category:?}，实际 {:#?}",
        changed(&parent)
    );
    if category == Category::Deleted {
        let unit = parent
            .units
            .iter()
            .find(|unit| unit.name == name)
            .expect("删掉的有名设备有单元汇总");
        assert_eq!(unit.category, Category::Deleted);
    }

    assert_eq!(
        std::fs::read(&file).expect("re-read the file"),
        before_bytes,
        "只读：库文件一个字节都没变"
    );
}
