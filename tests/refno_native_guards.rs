//! 源码护栏：跨库属性只经 RefNo 位解码路由（切片 `2026-09-12-cross-db-attribute-refno-routing-dev-plan.md` §5.2）。
//! 文本断言扫的是源码，不跑任何库：它们守的是「不得回到全局 ref0 反查表 / 逐库试查」这条线，
//! 一旦有人把老路接回去，这里先红。每条都指向母计划 `2026-09-12-refno-native-routing-and-lazy-mdb-plan.md`

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use aios_database::e3d_direct::direct_store::DbPin;
use aios_database::fast_model::model_source::{RootDbError, dbnum_of_root_in};
use e3d_io::{RefNo, read_stats};

const DIRECT_STORE: &str = include_str!("../src/e3d_direct/direct_store.rs");
const MODEL_SOURCE: &str = include_str!("../src/fast_model/model_source.rs");
const INCREMENT_RECONCILE: &str = include_str!("../crates/aios-increment/src/reconcile.rs");
const ELEMENT_ATTRIBUTES: &str = include_str!("../src/e3d_direct/element_attributes.rs");
const DIRECT_TREE: &str = include_str!("../src/model_domain/direct_tree.rs");
const REFNO_ROUTE: &str = include_str!("../crates/aios-e3d-record/src/refno_route.rs");
const ROUTE_DIRECTORY: &str = include_str!("../src/e3d_direct/mdb_route_directory.rs");
const MDB_READ_STORE: &str = include_str!("../src/e3d_direct/mdb_read_store.rs");
const BOOTSTRAP: &str = include_str!("../src/bootstrap.rs");

/// 去掉 `#[cfg(test)]` 之后的测试模块，只留生产代码；换行统一成 `\n`，Windows 检出的
fn production(source: &str) -> String {
    source
        .split("#[cfg(test)]")
        .next()
        .expect("split always yields at least one part")
        .replace("\r\n", "\n")
}

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .match_indices(signature)
        .map(|(at, _)| at)
        .find(|at| {
            let line_start = source[..*at].rfind('\n').map_or(0, |i| i + 1);
            source[line_start..*at].chars().all(char::is_whitespace)
        })
        .unwrap_or_else(|| panic!("missing function: {signature}"));
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &source[line_start..start];
    assert!(indent.chars().all(char::is_whitespace), "signature must start a line: {signature}");
    let rest = &source[start..];
    let end = rest
        .find(&format!("\n{indent}}}\n"))
        .unwrap_or_else(|| panic!("function end not found: {signature}"));
    &rest[..end]
}

/// rustfmt 把 `self.reader.view()` 拆成三行之后，逐字匹配就红了（`direct_tree::is_current` 实测）。
fn without_space(source: &str) -> String { source.chars().filter(|c| !c.is_whitespace()).collect() }

#[test]
fn watcher_and_health_do_not_rebuild_or_require_an_element_skeleton() {
    let watcher = include_str!("../src/runtime_exec/increment_manager.rs");
    let sweep = function_body(watcher, "async fn sweep_watch_dirs(");
    for forbidden in [
        "mdb_memory_store::",
        "scan_elements(",
        "refresh_cached(",
        "reconcile_model_coverage_at_startup(",
    ] {
        assert!(!sweep.contains(forbidden), "watcher reintroduced {forbidden}");
    }
    let handlers = include_str!("../crates/aios-server/src/handlers/health.rs");
    let health = function_body(handlers, "pub async fn health(");
    assert!(health.contains("runtime_status::collect_health("));
    let runtime_health = include_str!("../src/runtime_exec/runtime_status/health.rs");
    let collect = function_body(runtime_health, "pub async fn collect_health<F>(");
    let core = function_body(runtime_health, "fn core_health_snapshot(");
    for body in [health, collect, core] {
        for forbidden in ["mdb_memory_store::", "skeleton_elements", ".get().await"] {
            assert!(!body.contains(forbidden), "health reintroduced {forbidden}");
        }
    }
    assert!(core.contains("mdb_route_directory::active("));
    // 缓存统计从共享读视图模块的观测口取，不经任何 provider 的 `.get().await`（那会开服务）。
    assert!(core.contains("mdb_read_store::cache_stats("));
    let web = include_str!("../crates/aios-server/src/lib.rs");
    let serve = function_body(web, "async fn serve_with_ready(");
    assert!(!serve.contains(".get().await"));
    assert!(serve.find("bind_with_handoff(addr).await?").unwrap() < serve.find("ready.send(())").unwrap());
    let run_server = function_body(web, "pub async fn run_server(");
    assert!(
        run_server.find("start_configured(prepared.manager())").unwrap()
            < run_server.find("prepared.run(").unwrap()
    );
    let prepare_rt = function_body(BOOTSTRAP, "async fn prepare_read_through_runtime(");
    assert!(!prepare_rt.contains("startup_route_directory("));
    let core = function_body(BOOTSTRAP, "async fn run_read_through_runtime(");
    assert!(core.contains("startup_route_directory(&db_option)"));
    for source in [ELEMENT_ATTRIBUTES, DIRECT_TREE] {
        let code = production(source);
        let signature = if source == DIRECT_TREE {
            "pub(crate) fn is_current("
        } else {
            "fn is_current("
        };
        let current = function_body(&code, signature);
        // 去空白比对：链式调用被 rustfmt 拆成多行不该让护栏红（见 `without_space` 的说明）。
        let flat = without_space(current);
        assert!(flat.contains("self.reader.view()"), "is_current 不再经共享读视图比 Arc 身份：{signature}");
        assert!(flat.contains("Arc::ptr_eq("), "is_current 不再比 Arc 身份：{signature}");
        for forbidden in [
            "DbFileHeader::read(",
            "ReadOnlyEngine::open(",
            "mdb_memory_store::",
        ] {
            assert!(!current.contains(forbidden), "is_current reintroduced {forbidden}");
        }
    }
}

#[test]
fn uda_catalogue_and_spool_do_not_depend_on_the_element_skeleton() {
    let legacy = production(include_str!("../src/e3d_direct/mdb_memory_store.rs"));
    assert!(!legacy.contains("uda_catalog"));
    let read_through = include_str!("../src/e3d_direct/read_through.rs");
    let spool = function_body(read_through, "pub(crate) fn spool_write_through(");
    assert!(!spool.contains("mdb_memory_store::"));
    assert!(spool.contains("UdaCatalogProvider::shared("));
    // 旧形状里这条意图写在 `membership_fingerprint` 的 `db.styp != DICT_STYP`：字典不进属性服务的
    // （`opened_sources()`），而字典由 `UdaCatalogProvider` 独立持有、从不经共享 `DbSet` 打开——
    let attributes = production(ELEMENT_ATTRIBUTES);
    let current = function_body(&attributes, "fn is_current(");
    assert!(without_space(current).contains("self.reader.view()"));
    for forbidden in [
        "catalog",
        "DICT",
        "dictionary_paths(",
        "DbFileHeader::read(",
    ] {
        assert!(!current.contains(forbidden), "is_current must not fingerprint the dictionary: {forbidden}");
    }
    assert!(
        !attributes.contains("DICT_STYP") && !attributes.contains("dictionary_paths("),
        "the attribute service does not track DICT files itself; UdaCatalogProvider owns them"
    );
    let store = production(MDB_READ_STORE);
    let view = function_body(&store, "pub fn view(&self)");
    assert!(view.contains("opened_sources()"), "freshness comes from already-open sources only");
    assert!(!store.contains("DICT_STYP") && !store.contains("dictionary_paths("));
    let render = function_body(&attributes, "fn render(");
    assert_eq!(render.matches("self.catalog.get()?").count(), 1);
    let read = function_body(&attributes, "pub fn read(&self, refno: RefU64)");
    assert!(read.contains("self.render(snapshot, true)"));
    assert_eq!(read.matches("self.catalog.get()?").count(), 0);
}

/// 不变量 1：dbnum 只由 `RefNo::dbno()` 给出，且只在 `refno_route` 里出现这一个解码式。
#[test]
fn the_bit_decode_lives_in_refno_route_and_nowhere_else() {
    assert!(production(REFNO_ROUTE).contains("refno.is_valid().then(|| refno.dbno())"));
    for (name, source) in [
        ("direct_store", DIRECT_STORE),
        ("model_source", MODEL_SOURCE),
        ("element_attributes", ELEMENT_ATTRIBUTES),
        ("direct_tree", DIRECT_TREE),
        ("mdb_route_directory", ROUTE_DIRECTORY),
    ] {
        let code = production(source);
        assert!(
            !code.contains("0x3E000") && !code.contains("& 0x1FFF"),
            "{name}: 位公式只许写在 refno_route / e3d-io RefNo::dbno 里"
        );
    }
}

/// `DirectStore` 生产代码不再问 ref0 反查表，也不再用 `word0` 冒充 dbnum。
#[test]
fn direct_store_routes_by_decoding_not_by_ref0_table() {
    let code = production(DIRECT_STORE);
    for needle in [
        "resolve_ref0(",
        "dbnum_of_ref0(",
        ".get_0()",
        "UnresolvedRef0",
    ] {
        assert!(!code.contains(needle), "direct_store.rs 生产代码不得含 `{needle}`");
    }
    let dbnum_of = function_body(&code, "pub fn dbnum_of(&self, refno: RefU64)");
    assert!(dbnum_of.contains("refno_dbnum(refno)"), "dbnum_of 必须经共享解码 helper");
    for variant in ["InvalidRefNo", "DbNotInMdb", "DbNumberMismatch"] {
        assert!(code.contains(variant), "错误变体 {variant} 必须存在");
    }
    let open_session = function_body(&code, "fn open_session(&self, pin: &DbPin)");
    assert!(open_session.contains("descriptor().db_mark"), "开库后必须核文件自报的库号（不变量 3）");
}

/// 生成根定库：位解码 + MDB 成员校验 + 目标库恰好一次 `element_exists` 点查；不遍历全部 DESI，
#[test]
fn dbnum_of_root_never_probes_every_desi() {
    let code = production(MODEL_SOURCE);
    assert!(!code.contains("DBNUM_BY_REF0"));
    let body = function_body(&code, "pub fn dbnum_of_root_in(");
    assert!(body.contains("refno_dbnum_of(root)"));
    assert!(!body.contains("for pin in"), "不得遍历 current_mdb_sources 的全部 pins");
    for needle in ["ReadOnlyEngine::open(", "find_element(", "scan_elements("] {
        assert!(!body.contains(needle), "dbnum_of_root_in 不得含 `{needle}`：开库与点查只在 element_exists 里");
    }
    assert_eq!(body.matches("element_exists(").count(), 1, "恰好一次目标库点查");
    assert_eq!(code.matches("ReadOnlyEngine::open(").count(), 1, "整个 model_source 只在 element_exists 里开库");
    assert!(!code.contains("scan_elements("), "定库不扫元素");
    let element_exists = function_body(&code, "fn element_exists(pin: &DbPin, root: RefNo)");
    assert!(element_exists.contains("descriptor().db_mark"), "开库后必须核文件自报的库号（不变量 3）");
    assert!(element_exists.contains(".search_index(root)"), "点查走索引，不读记录页");
}

/// 分母与「根归哪个库」共用一个类型集（DESI + ISOD）。
#[test]
fn design_dbnums_and_root_resolution_share_one_element_db_predicate() {
    let code = production(MODEL_SOURCE);
    let denominator = function_body(&code, "pub fn mdb_design_dbnums()");
    assert!(denominator.contains("is_element_db(&pin.db_type)"));
    assert!(
        !denominator.contains("\"DESI\""),
        "类型集不得在分母里另写一份"
    );
    let resolution = function_body(&code, "pub fn dbnum_of_root_in(");
    assert!(resolution.contains("is_element_db(&pin.db_type)"));
    assert!(
        code.contains("pub use aios_increment::reconcile::is_element_db;"),
        "model_source.rs 必须重导出 aios_increment::reconcile::is_element_db"
    );
    let reconcile = production(INCREMENT_RECONCILE);
    let predicate = function_body(&reconcile, "pub fn is_element_db(db_type: &str)");
    assert!(predicate.contains("\"DESI\"") && predicate.contains("\"ISOD\""));
}

/// 只在共享读视图模块里从 CURD 成员清单造一次，两个服务都不再各造一份，也不从元素骨架抄
/// `ref0 → dbnum`——两个服务的生产源码里连 `mdb_memory_store` 的名字都不再出现。
///（AMS opt-in：同一 `Arc<MdbReadStore>`、二服务首读零开库、同元素再读缓存不长、零扫描）。
#[test]
fn attribute_and_tree_services_take_their_locator_from_the_route_directory() {
    let attributes = production(ELEMENT_ATTRIBUTES);
    assert!(!attributes.contains("mdb_memory_store::ensure("), "属性服务不得再等整份骨架");
    assert!(!attributes.contains("locator_parts()"));
    assert!(!attributes.contains("build_from_dir("), "依赖目录只读文件头，不再逐库扫 ref0");
    let tree = production(DIRECT_TREE);
    assert!(!tree.contains("locator_parts()"));
    for (name, code) in [("element_attributes", &attributes), ("direct_tree", &tree)] {
        assert!(code.contains("MdbReadProvider::shared("), "{name}: 服务必须接共享读视图");
        assert!(!code.contains("MdbRouteDirectory::from_membership("), "{name}: 路由目录只在共享读视图模块里造，服务不得再各造一份");
        assert!(!code.contains("mdb_memory_store"), "{name}: 元素骨架的名字不得再出现在服务生产源码里（注释也算）");
    }
    let store = production(MDB_READ_STORE);
    assert_eq!(store.matches("MdbRouteDirectory::from_membership(").count(), 1, "共享读视图模块从成员清单造路由目录恰好一处");
}

#[test]
fn the_route_directory_holds_no_per_element_maps() {
    let code = production(ROUTE_DIRECTORY);
    for needle in [
        "scan_elements(",
        "find_element(",
        "HashMap<RefNo",
        "HashMap<u32, u32>",
    ] {
        assert!(!code.contains(needle), "mdb_route_directory.rs 不得含 `{needle}`");
    }
    assert!(code.contains("fn dbnum_of_ref0(&self, _ref0: u32) -> Option<u32> {\n        None"));
}

/// 不变量「不写死现场 dbnum」：生产源码里不得出现 JEU 的 8188。
#[test]
fn production_sources_do_not_hardcode_site_dbnums() {
    for (name, source) in [
        ("direct_store", DIRECT_STORE),
        ("model_source", MODEL_SOURCE),
        ("element_attributes", ELEMENT_ATTRIBUTES),
        ("direct_tree", DIRECT_TREE),
        ("refno_route", REFNO_ROUTE),
        ("mdb_route_directory", ROUTE_DIRECTORY),
    ] {
        assert!(
            !production(source).contains("8188") && !production(source).contains("8_188"),
            "{name}: 现场 dbnum 8188 只许出现在测试与基线文件里"
        );
    }
}

/// 从一个签名到一个结束标记之间的源码段。`lib.rs` 的 `#[cfg(test)]` 模块散在函数之间，
fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing section start: {start}"))
        .1
        .split_once(end)
        .unwrap_or_else(|| panic!("missing section end after {start}: {end}"))
        .0
}

/// `run_cli` / `run_read_through_core` / `prepare_and_settle_startup_rooms` /
/// `prepare_room_resident_at_startup` 四段里没有 `mdb_memory_store::ensure(`、没有 `scan_elements(`、
/// 没有 `MdbMemoryStore`。两条启动链都调用 `prepare_and_settle_startup_rooms`，该函数内部立刻调用
/// `prepare_room_resident_at_startup(db_option).await`（去空白比对，换行不放行少一环的调用）。
/// 两条启动链都经 `startup_route_directory` 打路由目录横幅（零元素 I/O + 核头），房间屏障的
/// dbnum 清单来自路由目录而不是元素表。2 s 循环的 `refresh_if_stale` / `get` 是 L4 的活，这里不禁。
#[test]
fn startup_chain_does_not_prewarm_the_element_skeleton() {
    let code = BOOTSTRAP.replace("\r\n", "\n");
    let prepare_ingest = function_body(&code, "async fn prepare_ingest_runtime(");
    let run_ingest = function_body(&code, "async fn run_ingest_runtime(");
    let core = function_body(&code, "async fn run_read_through_runtime(");
    let settle = function_body(&code, "async fn prepare_and_settle_startup_rooms(");
    let rooms = function_body(&code, "async fn prepare_room_resident_at_startup(");
    for (name, body) in [
        ("prepare_ingest", prepare_ingest),
        ("run_ingest", run_ingest),
        ("run_read_through_runtime", core),
        ("prepare_and_settle_startup_rooms", settle),
        ("prepare_room_resident_at_startup", rooms),
    ] {
        assert!(!body.contains("mdb_memory_store::ensure("), "{name}: 启动链不得预热元素骨架");
        assert!(!body.contains("scan_elements("), "{name}: 启动链不得扫元素");
        assert!(!body.contains("MdbMemoryStore"), "{name}: 启动链不得再持元素骨架");
    }
    assert!(prepare_ingest.contains("startup_route_directory(&db_option)"));
    assert!(core.contains("startup_route_directory(&db_option)"));
    // 收口调用可能被 rustfmt 拆行；去空白只忽略空白，参数与 `.await` 少一环仍然失败。
    let run_ingest_flat = without_space(run_ingest);
    let core_flat = without_space(core);
    let settle_call = "prepare_and_settle_startup_rooms(&db_option,&increment,rooms_required).await";
    assert!(
        run_ingest_flat.contains(settle_call),
        "run_ingest_runtime 必须调用 prepare_and_settle_startup_rooms(&db_option, &increment, rooms_required).await"
    );
    assert!(
        core_flat.contains(settle_call),
        "run_read_through_runtime 必须调用 prepare_and_settle_startup_rooms(&db_option, &increment, rooms_required).await"
    );
    assert!(
        without_space(settle).contains("prepare_room_resident_at_startup(db_option,increment).await"),
        "prepare_and_settle_startup_rooms 必须调用 prepare_room_resident_at_startup(db_option, increment).await"
    );
    let directory = function_body(&code, "fn startup_route_directory(");
    assert!(directory.contains("MdbRouteDirectory::from_membership("));
    let banner = function_body(&code, "fn print_route_directory_banner(");
    assert!(banner.contains("read_stats::snapshot().summary()"), "横幅要带读计数器：启动期 scans=0 是「没扫元素」的证据");
    assert!(banner.contains(".verify_all_headers()"), "横幅要核每个成员文件的头（不变量 3）");
}

/// lazy-startup L4（§3.4）：2 s 循环按 dbnum 轮询会话号，只动变了的那个库。`run_read_through_runtime`
/// 段落里没有 `refresh_if_stale(`、没有 `invalidate_all_receipts(`、不再碰 `mdb_memory_store::`，有
#[test]
fn the_two_second_loop_refreshes_by_dbnum() {
    let code = BOOTSTRAP.replace("\r\n", "\n");
    let loops = include_str!("../src/runtime_exec/runtime_loops.rs").replace("\r\n", "\n");
    let core = section(
        &code,
        "async fn run_read_through_runtime(",
        "\npub async fn run_cli(",
    );
    assert!(
        core.contains("spawn_read_through_route_poller("),
        "run_read_through_runtime 必须经 runtime_loops::spawn_read_through_route_poller 启动轮询"
    );
    let poller = function_body(&loops, "pub fn spawn_read_through_route_poller(");
    assert!(poller.contains(".poll_generations()"), "循环要经路由目录轮询世代");
    for needle in [
        "refresh_if_stale(",
        "invalidate_all_receipts(",
        "mdb_memory_store::",
    ] {
        assert!(!core.contains(needle), "run_read_through_runtime 不得含 `{needle}`：文件变化只失效对应 dbnum");
        assert!(!poller.contains(needle), "spawn_read_through_route_poller 不得含 `{needle}`：文件变化只失效对应 dbnum");
    }

    let refresh = function_body(&loops, "async fn targeted_model_refresh(");
    for needle in [
        "invalidate_receipts_of_dbnum(",
        "snapshot_presence(",
        "record_targeted_refresh(",
        "is_element_db(",
    ] {
        assert!(refresh.contains(needle), "targeted_model_refresh 要含 `{needle}`");
    }
    for needle in [
        "invalidate_all_receipts(",
        "mdb_memory_store::",
        "scan_elements(",
    ] {
        assert!(!refresh.contains(needle), "targeted_model_refresh 不得含 `{needle}`");
    }

    let directory = production(ROUTE_DIRECTORY);
    let poll = function_body(&directory, "pub fn poll_generations(&self)");
    for needle in [
        "FileIdentity::of(",
        "DbView::open(",
        ".walk_sessions()",
        ".observe_session(",
        "base_sesno",
    ] {
        assert!(poll.contains(needle), "poll_generations 要含 `{needle}`");
    }
    for needle in ["scan_elements(", "find_element(", "search_index("] {
        assert!(!poll.contains(needle), "poll_generations 只 stat + 读头，不得含 `{needle}`");
    }
}

const WORDS_PER_PAGE: u32 = 64;
const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
const INDEX_NOUN: u32 = 13_387_743;
const INDEX_HEADER_DWORDS: usize = 7;

fn word0(dbno: u32, extent: u32) -> u32 { (dbno & 0x1FFF) | ((extent & 0x1FFF) << 13) | ((dbno & 0x3E000) << 13) }

fn put(page: &mut [u8], offset: usize, value: u32) {
    page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

/// 照 `vendor/e3d-io/tests/refno_native_stage0.rs::write_counter_fixture` 写一个四页的合成库：
fn write_synthetic_db(directory: &Path, dbno: u32) -> (PathBuf, RefNo) {
    let element = RefNo::new(word0(dbno, 1), 42);
    let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
    put(&mut pages[0], 0x08, dbno);
    put(&mut pages[0], 0x28, 1);
    put(&mut pages[0], 0x2C, 1);
    put(&mut pages[0], 0x30, 1);
    put(&mut pages[0], 0x34, WORDS_PER_PAGE);
    put(&mut pages[0], 0x38, element.word0);
    put(&mut pages[1], 0x00, 3);
    put(&mut pages[1], 0x04, u32::MAX);
    put(&mut pages[1], 0x0C, 7);
    put(&mut pages[1], 0x1C, 2);
    put(&mut pages[1], 0x20, 1);
    put(&mut pages[2], 0x00, 5);
    for (index, value) in [INDEX_NOUN, 0, 2, 2, 0, 53].into_iter().enumerate() {
        put(&mut pages[2], (index + 1) * 4, value);
    }
    let entry = [element.word0, element.word1, 3, (20_u32 << 12) | 1];
    for (index, value) in entry.into_iter().enumerate() {
        put(&mut pages[2], (INDEX_HEADER_DWORDS + index) * 4, value);
    }

    put(&mut pages[3], 0x00, 7);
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
        put(&mut pages[3], 40 + index * 4, value);
    }

    let path = directory.join(format!("tst{dbno}_0001"));
    let mut file = File::create(&path).expect("create synthetic E3D database");
    for page in pages {
        file.write_all(&page).expect("write synthetic page");
    }
    file.flush().expect("flush synthetic database");
    (path, element)
}

fn root_error(result: anyhow::Result<u32>) -> RootDbError {
    let error = result.expect_err("root resolution must fail");
    error
        .downcast_ref::<RootDbError>()
        .unwrap_or_else(|| panic!("not a RootDbError: {error:#}"))
        .clone()
}

#[test]
fn dbnum_of_root_opens_only_the_target_database_once() {
    let directory = tempfile::tempdir().expect("temporary fixture directory");
    let (desi_file, element) = write_synthetic_db(directory.path(), 1_000);
    // 头里写的是 1002，成员清单却把它登记成 1001：核头必须拦下来。
    let (lying_file, _) = write_synthetic_db(directory.path(), 1_002);
    let members = vec![
        DbPin { dbnum: 1_000, db_type: "DESI".into(), file: desi_file.clone(), sesno: None, },
        DbPin { dbnum: 1_001, db_type: "ISOD".into(), file: lying_file.clone(), sesno: None, },
        DbPin {
            dbnum: 2_000,
            db_type: "DESI".into(),
            file: directory.path().join("declared-but-never-written"),
            sesno: None,
        },
        DbPin { dbnum: 5_052, db_type: "CATA".into(), file: directory.path().join("catalogue-never-opened"), sesno: None, },
    ];
    let mdb = || Ok(members.clone());
    read_stats::reset();
    assert_eq!(dbnum_of_root_in(element, mdb).expect("root lives in DESI 1000"), 1_000);
    let one_root = read_stats::snapshot();
    assert_eq!(
        (one_root.database_opens, one_root.scan_calls, one_root.scanned_elements, one_root.index_point_lookups),
        (1, 0, 0, 1),
        "{}",
        one_root.summary()
    );
    let missing = RefNo::new(element.word0, element.word1 + 1);
    let error = dbnum_of_root_in(missing, mdb).unwrap_err();
    assert!(error.to_string().contains("1000"), "{error}");
    match root_error(Err(error)) {
        RootDbError::ElementMissing {
            root,
            dbnum: 1_000,
            file,
            sesno,
        } => {
            assert_eq!(root, missing);
            assert_eq!(file, desi_file);
            assert!(sesno > 0, "会话号来自会话页，不是 0");
        }
        other => panic!("expected ElementMissing, got {other:?}"),
    }

    let in_lying_file = RefNo::new(word0(1_001, 1), 7);
    match root_error(dbnum_of_root_in(in_lying_file, mdb)) {
        RootDbError::DbNumberMismatch {
            dbnum: 1_001,
            actual: 1_002,
            file,
        } => assert_eq!(file, lying_file),
        other => panic!("expected DbNumberMismatch, got {other:?}"),
    }
    let probed = read_stats::snapshot();
    assert_eq!((probed.database_opens, probed.scan_calls, probed.index_point_lookups), (3, 0, 2), "{}", probed.summary());
    match root_error(dbnum_of_root_in(RefNo::new(word0(3_000, 1), 1), mdb)) {
        RootDbError::DbNotInMdb { dbnum: 3_000, .. } => {}
        other => panic!("expected DbNotInMdb, got {other:?}"),
    }
    match root_error(dbnum_of_root_in(RefNo::new(word0(5_052, 1), 1), mdb)) {
        RootDbError::NotAnElementDb {
            dbnum: 5_052,
            db_type,
            ..
        } => assert_eq!(db_type, "CATA"),
        other => panic!("expected NotAnElementDb, got {other:?}"),
    }
    match root_error(dbnum_of_root_in(RefNo::new(0, 0), mdb)) {
        RootDbError::InvalidRefNo { .. } => {}
        other => panic!("expected InvalidRefNo, got {other:?}"),
    }
    match root_error(dbnum_of_root_in(RefNo::new(word0(2_000, 1), 1), mdb)) {
        RootDbError::Open { dbnum: 2_000, .. } => {}
        other => panic!("expected Open, got {other:?}"),
    }
    let refused = read_stats::snapshot();
    assert_eq!(
        (refused.database_opens, refused.scan_calls, refused.scanned_elements, refused.index_point_lookups),
        (3, 0, 0, 2),
        "{}",
        refused.summary()
    );
}
