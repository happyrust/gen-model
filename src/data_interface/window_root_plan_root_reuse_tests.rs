//! T 端增量根枚举（GitHub #68 第 2 步）在真库会话链上的回归。
//! 用的是 L2 回放用例 `ams7997-plan-chain`、`ams8000-equi-move-chain` 的同一份随仓夹具，不需要 E3D 装机。
use super::*;
use crate::data_interface::direct_store::DirectSchema;
use crate::data_interface::generation_root::resolve_delivery_unit_types;

/// 会话夹具的 zip 里只有终稿一个文件 `final/<库文件名>`，整条会话链都在里面。
fn unpack_session_fixture(dir: &Path, case: &str, archive: &str, db_file: &str) -> PathBuf {
    let archive = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions")
        .join(case)
        .join(archive);
    let file = std::fs::File::open(&archive).expect("open the session fixture");
    let mut zip = zip::ZipArchive::new(file).expect("read the session fixture");
    let mut entry = zip.by_index(0).expect("the fixture holds one file");
    assert_eq!(entry.name(), format!("final/{db_file}"));
    let path = dir.join(db_file);
    let mut out = std::fs::File::create(&path).expect("create the unpacked copy");
    std::io::copy(&mut entry, &mut out).expect("unpack the session fixture");
    path
}

/// 真库窗口上 T 端根集必须走增量枚举，结果和全枚举逐位相同。
///
/// 增量枚举每窗都退回全枚举时，`plan_ms` 就多出一整遍全枚举（GitHub #462）。
/// 失败信息里带着每窗的走法和顶层索引根，红了直接看得出是哪个出口。
fn assert_windows_enumerate_incrementally(file: &Path, windows: &[(u32, u32)]) {
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let unit_types = resolve_delivery_unit_types(&[]);
    let mut seen: Vec<(String, &'static str)> = Vec::new();
    for &(base_sesno, target_sesno) in windows {
        let base = open_pinned_set(&schema, file, "DESI", base_sesno).expect("pin S");
        let target = open_pinned_set(&schema, file, "DESI", target_sesno).expect("pin T");
        let sources = WindowRootSources::collect(
            file,
            base_sesno,
            target_sesno,
            &base,
            &target,
            &unit_types,
            &[],
        )
        .unwrap_or_else(|error| panic!("{base_sesno}→{target_sesno}: {error:#}"));
        let index = scan_index(file, Some(target_sesno)).expect("scan T index");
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
        // 对拍开着时（debug 默认）`collect` 已经拿增量结果和全枚举比过。关着时这里自己比一遍。
        if sources.timings.roots_t_mode == "incremental" {
            let full = enumerate_generation_roots(&target, &index.roots, &unit_types)
                .expect("enumerate T roots in full");
            assert_eq!(
                sources.roots_t, full,
                "{base_sesno}→{target_sesno}: T 端根集必须和全枚举逐位相同"
            );
        }
        seen.push((
            format!(
                "{base_sesno}→{target_sesno} roots_T[{}] roots_S[{}] roots={} ledger={} unresolved={} \
                 full_rebuild={:?} tops={tops:?}",
                sources.timings.roots_t_mode,
                sources.timings.roots_s_mode,
                sources.roots_t.len(),
                sources.plan.ledger.entries().len(),
                sources.plan.report.unresolved.len(),
                sources.plan.full_rebuild,
            ),
            sources.timings.roots_t_mode,
        ));
    }
    let report = seen
        .iter()
        .map(|(line, _)| line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    println!("{report}");
    assert!(
        seen.iter()
            .all(|(_, mode)| matches!(*mode, "incremental" | "incremental+parity")),
        "T 端根集没走增量枚举：\n{report}"
    );
}

/// `ams7997-plan-chain`：每窗改一个 STRU。前一窗 S 端全枚举，后一窗 S 端命中上一窗的根集缓存。
#[test]
fn ams7997_plan_chain_enumerates_target_roots_incrementally() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = unpack_session_fixture(
        dir.path(),
        "ams7997-plan-chain",
        "db7997-sesno443-447.zip",
        "ams7997_0001",
    );
    assert_windows_enumerate_incrementally(&file, &[(443, 444), (444, 445)]);
}

/// `ams8000-equi-move-chain`：726→727 移动一台设备，726→728 跨两个会话。
#[test]
fn ams8000_equi_move_chain_enumerates_target_roots_incrementally() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = unpack_session_fixture(
        dir.path(),
        "ams8000-equi-move-chain",
        "db8000-sesno725-731.zip",
        "ams8000_0001",
    );
    assert_windows_enumerate_incrementally(&file, &[(726, 727), (726, 728)]);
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

/// 临时探针，不进主线（GitHub #462 的第 2 件事）：同一个库、同一个会话上串行全枚举和并行全枚举各跑几遍，
/// 记耗时和并行版开库的次数。名字里带着 CI 那一步的过滤词，好让它在几乎空闲的进程里跑。
/// 结果靠 panic 交出来，这条分支上红是预期的。
#[test]
fn probe_child_delete_then_parent_delete_across_sessions_schedules_only_the_parent() {
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let unit_types = resolve_delivery_unit_types(&[]);
    let mut report = Vec::new();
    for (case, archive, db_file, sesno, rounds) in [
        (
            "ams8000-equi-move-chain",
            "db8000-sesno725-731.zip",
            "ams8000_0001",
            727u32,
            5usize,
        ),
        (
            "ams7997-plan-chain",
            "db7997-sesno443-447.zip",
            "ams7997_0001",
            444u32,
            3usize,
        ),
    ] {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = unpack_session_fixture(dir.path(), case, archive, db_file);
        let started = Instant::now();
        let index = scan_index(&file, Some(sesno)).expect("scan index");
        let scan_ms = started.elapsed().as_millis();
        let (mut pin_ms, mut serial_ms, mut parallel_ms, mut opens) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut roots = 0;
        for _ in 0..rounds {
            let started = Instant::now();
            let set = open_pinned_set(&schema, &file, "DESI", sesno).expect("pin");
            pin_ms.push(started.elapsed().as_millis());
            let started = Instant::now();
            let serial =
                enumerate_generation_roots(&set, &index.roots, &unit_types).expect("serial");
            serial_ms.push(started.elapsed().as_millis());
            let before = e3d_io::read_stats::snapshot();
            let started = Instant::now();
            let parallel = enumerate_generation_roots_parallel(
                &file,
                sesno,
                &index.db_type,
                &index.roots,
                &unit_types,
            )
            .expect("parallel");
            parallel_ms.push(started.elapsed().as_millis());
            opens.push(
                e3d_io::read_stats::snapshot()
                    .delta_from(before)
                    .database_opens,
            );
            assert_eq!(serial, parallel, "{case}: 串行和并行的根集必须逐位相同");
            roots = serial.len();
        }
        report.push(format!(
            "{case}@{sesno}: elements={} roots={roots} scan_index={scan_ms}ms pin={pin_ms:?}ms \
             serial={serial_ms:?}ms parallel={parallel_ms:?}ms parallel_opens={opens:?} \
             rayon_threads={}",
            index.owners.len(),
            rayon::current_num_threads()
        ));
    }
    panic!("探针结果（不是失败）：\n{}", report.join("\n"));
}
