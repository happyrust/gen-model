//! T 端增量根枚举（GitHub #68 第 2 步）在真库会话链上的回归。
//! 用的是 #462 复现用例 `ams7997-plan-chain` 的同一份随仓夹具，不需要 E3D 装机。
use super::*;
use crate::data_interface::direct_store::DirectSchema;
use crate::data_interface::generation_root::resolve_delivery_unit_types;

/// 夹具 zip 里只有终稿 `final/ams7997_0001`，会话 443 到 447 都在这一个文件里。
fn unpack_ams7997(dir: &Path) -> PathBuf {
    let archive = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions/ams7997-plan-chain/db7997-sesno443-447.zip");
    let file = std::fs::File::open(&archive).expect("open the ams7997 session fixture");
    let mut zip = zip::ZipArchive::new(file).expect("read the ams7997 session fixture");
    let mut entry = zip.by_index(0).expect("the fixture holds one file");
    assert_eq!(entry.name(), "final/ams7997_0001");
    let path = dir.join("ams7997_0001");
    let mut out = std::fs::File::create(&path).expect("create the unpacked copy");
    std::io::copy(&mut entry, &mut out).expect("unpack the ams7997 session fixture");
    path
}

/// 真库窗口上 T 端根集必须走增量枚举，结果和全枚举逐位相同。
///
/// 增量枚举每窗都退回全枚举时，`plan_ms` 就多出一整遍全枚举（GitHub #462）。
/// 失败信息里带着每窗的走法和顶层索引根，红了直接看得出是哪个出口。
#[test]
fn ams7997_plan_chain_enumerates_target_roots_incrementally() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = unpack_ams7997(dir.path());
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let unit_types = resolve_delivery_unit_types(&[]);
    let mut windows: Vec<(String, &'static str)> = Vec::new();
    for (base_sesno, target_sesno) in [(443, 444), (444, 445), (445, 446), (446, 447)] {
        let base = open_pinned_set(&schema, &file, "DESI", base_sesno).expect("pin S");
        let target = open_pinned_set(&schema, &file, "DESI", target_sesno).expect("pin T");
        let sources = WindowRootSources::collect(
            &file,
            base_sesno,
            target_sesno,
            &base,
            &target,
            &unit_types,
            &[],
        )
        .unwrap_or_else(|error| panic!("{base_sesno}→{target_sesno}: {error:#}"));
        let index = scan_index(&file, Some(target_sesno)).expect("scan T index");
        let tops: Vec<String> = index
            .roots
            .iter()
            .map(|top| {
                let noun = subtree_element_from_set(&target, refno_from_e3d(*top))
                    .map(|element| element.noun)
                    .unwrap_or_else(|error| format!("?{error:#}"));
                format!("{noun} {}/{}", top.word0, top.word1)
            })
            .collect();
        let full = enumerate_generation_roots(&target, &index.roots, &unit_types)
            .expect("enumerate T roots in full");
        assert_eq!(
            sources.roots_t, full,
            "{base_sesno}→{target_sesno}: T 端根集必须和全枚举逐位相同"
        );
        windows.push((
            format!(
                "{base_sesno}→{target_sesno} roots_T[{}] roots_S[{}] roots={} ledger={} unresolved={} \
                 full_rebuild={:?} tops={tops:?}",
                sources.timings.roots_t_mode,
                sources.timings.roots_s_mode,
                full.len(),
                sources.plan.ledger.entries().len(),
                sources.plan.report.unresolved.len(),
                sources.plan.full_rebuild,
            ),
            sources.timings.roots_t_mode,
        ));
    }
    let report = windows
        .iter()
        .map(|(line, _)| line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    println!("{report}");
    assert!(
        windows
            .iter()
            .all(|(_, mode)| matches!(*mode, "incremental" | "incremental+parity")),
        "T 端根集没走增量枚举：\n{report}"
    );
}

/// 顶层单元：WORL 之下停在它的直接成员；不是 WORL 的顶层根之下上卷到根自己。
#[test]
fn top_level_unit_is_the_worl_member_or_the_non_worl_root() {
    let worl = RefNo::new(1, 1);
    let site = RefNo::new(1, 10);
    let equi = RefNo::new(1, 30);
    let meta = RefNo::new(2, 1);
    let mdat = RefNo::new(2, 2);
    let none = RefNo::new(0, 0);
    let owners: BTreeMap<(u32, u32), RefNo> = BTreeMap::from([
        ((1, 1), none),
        ((1, 10), worl),
        ((1, 30), site),
        ((2, 1), none),
        ((2, 2), meta),
    ]);
    let tops: BTreeSet<(u32, u32)> = BTreeSet::from([(1, 1), (2, 1)]);
    let worls: BTreeSet<(u32, u32)> = BTreeSet::from([(1, 1)]);
    assert_eq!(top_level_unit(&owners, &tops, &worls, equi), site);
    assert_eq!(top_level_unit(&owners, &tops, &worls, site), site);
    assert_eq!(top_level_unit(&owners, &tops, &worls, worl), worl);
    assert_eq!(
        top_level_unit(&owners, &tops, &worls, mdat),
        meta,
        "簿记根之下的元素归到根自己"
    );
    assert_eq!(top_level_unit(&owners, &tops, &worls, meta), meta);
}

/// 顶层根里只有 noun 是 WORL 的按直接成员切单元，簿记根不算。
#[test]
fn only_worl_nouns_count_as_worl_roots() {
    let index = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum: 68_000_462,
        roots: vec![RefNo::new(1, 1), RefNo::new(2, 1)],
        owners: Arc::new(BTreeMap::new()),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::from([
            ((1, 1), e3d_attlib::db1_hash("WORL")),
            ((2, 1), e3d_attlib::db1_hash("DBMETA")),
        ])),
    };
    assert_eq!(worl_root_keys(&index), BTreeSet::from([(1, 1)]));
}
