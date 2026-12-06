//! `MdbReadProvider` 的按库失效语义（lazy-startup 阶段 5 / 母计划不变量 7）。
//! 文件变化 / 损坏 / 恢复 / `invalidate_cached` 只刷目标 dbnum：其它库的已开会话与元素缓存按 Arc
//! 原样带进下一个视图，旧视图持有者继续读它冻结那一刻的数据，全程 `read_stats.scan_calls == 0`。
//! * **合成两库**（永远跑）：四页合成库照 `mdb_route_directory.rs::session_db_pages` 写，模板只在
//! * **AMS 副本**（`#[ignore]`，`-- --ignored` 手动跑）：把 `ams8000_0001` / `ams7998_0001` 复制到

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use aios_core::RefU64;
use aios_database::data_interface::direct_store::{ DirectSchema, DirectStoreError, TEMPLATE_DIR_ENV, };
use aios_database::data_interface::mdb_membership::{MdbDatabase, MdbMembership};
use aios_database::data_interface::mdb_read_store::{ MdbReadProvider, MdbReadStore, invalidate_cached, };
use aios_database::data_interface::mdb_route_directory::MdbRouteDirectory;
use e3d_io::db_element::DbElementError;
use e3d_io::read_stats::{self, ReadStats};
use e3d_io::record::element::ParsedElement;
use e3d_io::refno::RefNo;
use sha2::{Digest, Sha256};

fn gate() -> MutexGuard<'static, ()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `attlib.dat` + `*vir.dat` 所在目录：显式 `AIOS_E3D_TEMPLATE_DIR` 优先，否则 e3d-io 随源码携带的
/// e3d31 schema pack（`DbOption.toml` 钉的就是 e3d31）。
fn template_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(TEMPLATE_DIR_ENV) {
        return PathBuf::from(dir);
    }
    let pack = e3d_io::schema::SchemaPack::open_version(e3d_io::bundled_schema_root(), "e3d31")
        .expect("bundled e3d31 schema pack opens");
    pack.attlib()
        .expect("schema pack names attlib.dat")
        .parent()
        .expect("attlib.dat has a parent directory")
        .to_path_buf()
}

fn schema(template_dir: &Path) -> Arc<DirectSchema> {
    Arc::new(DirectSchema::open(template_dir).expect("schema opens from the template directory"))
}

fn declared(dbnum: u32, name: &str, path: &Path) -> MdbDatabase {
    MdbDatabase {
        dbnum,
        styp: aios_database::data_interface::mdb_membership::DESI_STYP,
        proj: 0,
        declared_project_code: None,
        name: name.to_string(),
        path: Some(path.to_path_buf()),
        project: Some("t574".to_string()),
        shadowed: Vec::new(),
    }
}

fn refu64(refno: RefNo) -> RefU64 { RefU64::from_two_nums(refno.word0, refno.word1) }

fn sorted(dbnums: Vec<i32>) -> Vec<i32> {
    let mut dbnums = dbnums;
    dbnums.sort_unstable();
    dbnums
}

fn dropped(older: &MdbReadStore, newer: &MdbReadStore) -> Vec<i32> {
    let kept: BTreeSet<i32> = newer.opened_dbnums().into_iter().collect();
    sorted(
        older
            .opened_dbnums()
            .into_iter()
            .filter(|dbnum| !kept.contains(dbnum))
            .collect(),
    )
}

fn parsed(view: &MdbReadStore, refno: RefU64) -> anyhow::Result<Arc<ParsedElement>> {
    Ok(view.element(refno)?.parsed()?)
}

fn same_record(left: &ParsedElement, right: &ParsedElement) -> bool {
    left.refno == right.refno
        && left.noun_hash == right.noun_hash
        && left.owner == right.owner
        && left.members == right.members
        && left.implicit_data == right.implicit_data
}

struct Lap {
    start: ReadStats,
    last: ReadStats,
}

impl Lap {
    fn start() -> Self {
        let now = read_stats::snapshot();
        Self { start: now, last: now, }
    }

    fn opens(&mut self) -> u64 {
        let now = read_stats::snapshot();
        let delta = now.delta_from(self.last);
        self.last = now;
        delta.database_opens
    }

    fn total(&self) -> ReadStats { read_stats::snapshot().delta_from(self.start) }
}

struct IdentityClock(SystemTime);

impl IdentityClock {
    fn new() -> Self { Self(SystemTime::now() + Duration::from_secs(5)) }

    fn bump(&mut self, path: &Path) {
        self.0 += Duration::from_secs(2);
        std::fs::OpenOptions::new()
            .write(true).open(path).expect("open for touching mtime").set_modified(self.0).expect("set mtime");
    }
}

fn assert_zero_scans(total: &ReadStats) {
    assert_eq!((total.scan_calls, total.scanned_elements), (0, 0), "the whole run must not scan: {}", total.summary());
}

const WORDS_PER_PAGE: u32 = 64;
const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;

fn word0(dbno: u32, extent: u32) -> u32 { (dbno & 0x1FFF) | ((extent & 0x1FFF) << 13) | ((dbno & 0x3E000) << 13) }

fn put_be(page: &mut [u8], offset: usize, value: u32) {
    page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

/// `DbSet` 开得起来、`parsed()` 读得出来的最小库（照 `mdb_route_directory.rs::session_db_pages`）：
/// 第 0 页描述符（自报 dbnum / DESI 类型哈希 / 会话页在第 1 页）、第 1 页会话页（`+0x0C` 会话号）、
/// 第 2 页一条索引叶、第 3 页一条十一字记录。唯一的元素是 `word0(dbnum, 1) / 42`。
fn session_db_pages(dbnum: u32, sesno: u32) -> Vec<u8> {
    let element = RefNo::new(word0(dbnum, 1), 42);
    let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
    put_be(&mut pages[0], 0x04, 2);
    put_be(&mut pages[0], 0x08, dbnum);
    put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash("DESI"));
    put_be(&mut pages[0], 0x28, 1);
    put_be(&mut pages[0], 0x2C, 1);
    put_be(&mut pages[0], 0x30, 1);
    put_be(&mut pages[0], 0x34, WORDS_PER_PAGE);
    put_be(&mut pages[0], 0x38, element.word0);
    put_be(&mut pages[1], 0x00, 3);
    put_be(&mut pages[1], 0x04, u32::MAX);
    put_be(&mut pages[1], 0x0C, sesno);
    put_be(&mut pages[1], 0x1C, 2);
    put_be(&mut pages[1], 0x20, 1);
    put_be(&mut pages[2], 0x00, 5);
    for (index, value) in [13_387_743_u32, 0, 2, 2, 0, 53].into_iter().enumerate() {
        put_be(&mut pages[2], (index + 1) * 4, value);
    }
    for (index, value) in [element.word0, element.word1, 3, (20_u32 << 12) | 1]
        .into_iter()
        .enumerate()
    {
        put_be(&mut pages[2], (7 + index) * 4, value);
    }
    put_be(&mut pages[3], 0x00, 7);
    for (index, value) in [
        11,
        element.word0,
        element.word1,
        0x000A_AA01,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        put_be(&mut pages[3], 40 + index * 4, value);
    }
    pages.concat()
}

/// 写一个库；`extra_pages` 模拟追加写过的尾巴（E3D 的保存是追加写，长度随会话一起变）。
fn write_session_db(dir: &Path, name: &str, dbnum: u32, sesno: u32, extra_pages: usize) -> PathBuf {
    let mut bytes = session_db_pages(dbnum, sesno);
    bytes.extend(std::iter::repeat_n(0_u8, PAGE_BYTES * extra_pages));
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write synthetic session db");
    path
}

#[test]
fn a_session_advance_forks_only_that_database() {
    let _gate = gate();
    let tmp = tempfile::tempdir().expect("tempdir");
    let file_a = write_session_db(tmp.path(), "syn1000_0001", 1_000, 37, 0);
    let file_b = write_session_db(tmp.path(), "syn1001_0001", 1_001, 5, 0);
    let templates = template_dir();
    let directory = MdbRouteDirectory::from_databases(
        "t574-synthetic",
        "ALL",
        &[declared(1_000, "/A", &file_a), declared(1_001, "/B", &file_b),],
        &templates,
    );
    let provider = MdbReadProvider::install_for_tests(
        "t574-synthetic",
        "ALL",
        Arc::new(MdbMembership::default()),
        schema(&templates),
        directory,
    )
    .expect("provider over the synthetic directory");
    let element_a = refu64(RefNo::new(word0(1_000, 1), 42));
    let element_b = refu64(RefNo::new(word0(1_001, 1), 42));
    let mut lap = Lap::start();
    let v1 = provider.view().expect("view 1");
    assert_eq!(v1.epoch, 1);
    assert!(v1.opened_dbnums().is_empty(), "view() itself opens nothing");
    assert_eq!(lap.opens(), 0);
    let a1 = parsed(&v1, element_a).expect("A reads");
    let b1 = parsed(&v1, element_b).expect("B reads");
    assert_eq!(lap.opens(), 2);
    assert_eq!(sorted(v1.opened_dbnums()), vec![1_000, 1_001]);
    assert_eq!(v1.cached_elements(), 2);
    assert_eq!(v1.metadata(1_000).unwrap().source.sesno, 37);
    assert_eq!(v1.metadata(1_001).unwrap().source.sesno, 5);
    let unchanged = provider.view().expect("view unchanged");
    assert!(Arc::ptr_eq(&unchanged, &v1));
    assert_eq!(lap.opens(), 0);

    // A SAVEWORK：会话 37 → 38，文件长了一页。fork 只丢 A 的槽，本身不开库。
    write_session_db(tmp.path(), "syn1000_0001", 1_000, 38, 1);
    let v2 = provider.view().expect("view 2");
    assert_eq!(v2.epoch, 2, "one changed database advances the epoch by one");
    assert!(!Arc::ptr_eq(&v2, &v1));
    assert_eq!(dropped(&v1, &v2), vec![1_000], "only A's slot is dropped");
    assert_eq!(sorted(v2.opened_dbnums()), vec![1_001]);
    assert_eq!(v2.cached_elements(), 1, "B's cache entry is carried over, A's is gone");
    assert_eq!(sorted(v1.opened_dbnums()), vec![1_000, 1_001], "the old view keeps its pins");
    assert_eq!(lap.opens(), 0);
    let a2 = parsed(&v2, element_a).expect("A rereads after the save");
    assert_eq!(lap.opens(), 1, "rereading A reopens exactly A");
    assert_eq!(v2.metadata(1_000).unwrap().source.sesno, 38);
    assert!(!Arc::ptr_eq(&a1, &a2), "A was parsed again from the new session");
    assert!(same_record(&a1, &a2));
    let b2 = parsed(&v2, element_b).expect("B rereads");
    assert_eq!(lap.opens(), 0, "rereading B opens nothing");
    assert!(Arc::ptr_eq(&b1, &b2), "B's parsed record is the very same Arc");
    assert_eq!(v2.metadata(1_001).unwrap().source.sesno, 5);
    assert_eq!(v2.cached_elements(), 2);
    let a1_again = parsed(&v1, element_a).expect("old view still reads A");
    assert!(Arc::ptr_eq(&a1, &a1_again));
    assert_eq!(v1.metadata(1_000).unwrap().source.sesno, 37);
    assert_eq!(lap.opens(), 0);
    invalidate_cached("t574-synthetic", "ALL", 1_001).expect("invalidate B");
    let v3 = provider.view().expect("view 3");
    assert_eq!(v3.epoch, 3);
    assert_eq!(dropped(&v2, &v3), vec![1_001]);
    assert_eq!(v3.cached_elements(), 1);
    assert_eq!(lap.opens(), 0);
    let a3 = parsed(&v3, element_a).expect("A after invalidating B");
    assert!(Arc::ptr_eq(&a2, &a3), "A is untouched by B's invalidation");
    assert_eq!(lap.opens(), 0);
    let b3 = parsed(&v3, element_b).expect("B after invalidation");
    assert_eq!(lap.opens(), 1, "rereading B reopens exactly B");
    assert!(!Arc::ptr_eq(&b2, &b3));
    assert!(same_record(&b2, &b3));
    assert!(Arc::ptr_eq(&b2, &parsed(&v2, element_b).unwrap()), "the older view keeps its B");
    invalidate_cached("t574-synthetic", "ALL", 4_242).expect("unknown dbnum is harmless");
    let v4 = provider.view().expect("view 4");
    assert_eq!(sorted(v4.opened_dbnums()), vec![1_000, 1_001]);
    assert_eq!(v4.cached_elements(), 2);
    invalidate_cached("t574-nobody", "ALL", 1_000).expect("unregistered provider is a no-op");
    assert_eq!(lap.opens(), 0);
    let total = lap.total();
    assert_eq!(total.database_opens, 4, "{}", total.summary());
    assert_zero_scans(&total);
    println!("[synthetic] {}", total.summary());
}

