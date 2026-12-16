//! A scan owns both selected CATA paths and the rest of the file identities.
//! Use private projects and a fresh process: no workstation DB or global cache leaks into this test.
use super::*;
use crate::runtime_exec::increment_manager::{IncrementWatcher, offline_manager_for_tests};
use std::sync::Arc;
use tokio::sync::Notify;

tokio::task_local! {
    static DURING_WATERMARK: (Arc<Notify>, Arc<Notify>);
}

pub(super) async fn pause_after_watermark_read() {
    let Ok((arrived, resume)) = DURING_WATERMARK.try_with(Clone::clone) else {
        return;
    };
    arrived.notify_one();
    resume.notified().await;
}

const CHILD: &str = "GEN_MODEL_C1_CATALOGUE_CHILD";
#[test]
fn a_closure_reads_one_scanned_catalogue_generation() {
    isolated(exercise());
}

fn isolated(exercise: impl std::future::Future<Output = ()>) {
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(40), exercise)
                    .await
                    .unwrap();
            });
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut opt = DbOption::default();
    opt.project_path = root.join("projects").to_string_lossy().into_owned();
    opt.project_name = "C1".into();
    opt.project_code = "C1".into();
    opt.mdb_name = "ALL".into();
    opt.ip = "127.0.0.1".into();
    opt.v_ip = opt.ip.clone();
    opt.port = "1".into();
    opt.v_port = 1;
    std::fs::create_dir_all(&opt.project_path).unwrap();
    let cfg = root.join("DbOption.toml");
    std::fs::write(&cfg, toml::to_string(&opt).unwrap()).unwrap();
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let self_name = std::thread::current().name().unwrap().to_owned();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &self_name, "--nocapture", "--test-threads=1"])
        .current_dir(&root)
        .env(CHILD, "1")
        .env("PLANT_ASSET_ROOT", &root)
        .env("TMPDIR", &root)
        .env("TMP", &root)
        .env("TEMP", &root)
        .env("HOME", &root)
        .env("USERPROFILE", &root)
        .env("DB_OPTION_FILE", &cfg)
        .env("AIOS_E3D_TEMPLATE_DIR", fixture_root.join("e3d-templates"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&result.stdout);
    println!("{out}");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn member(archive: &str, entry: &str) -> Vec<u8> {
    use std::io::Read;
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(archive);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
    let mut v = Vec::new();
    zip.by_name(entry).unwrap().read_to_end(&mut v).unwrap();
    v
}

async fn publish(dir: &Path) {
    // Both sides take the production initialization scan/priority/publication path.
    let mut manager = offline_manager_for_tests();
    manager.db_option = (*get_db_option()).clone();
    Arc::make_mut(&mut manager.watcher).watch_dirs = vec![dir.to_owned()];
    IncrementWatcher::new(&manager)
        .prepare_dependency_manifests_for_initialization()
        .await
        .unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    selected: PathBuf,
    design: Option<PathBuf>,
    missing: usize,
}

async fn observe(db: &Surreal<Any>) -> Observed {
    let scoped = aios_increment::WatchPolicy::new(vec![8000], aios_increment::Origin::Config);
    let locator = InMemoryCataLocator::build_for_project_on(db, get_db_option(), "C1", &scoped)
        .await
        .unwrap();
    let selected = locator
        .file_of(101)
        .expect("scanner selected the catalogue")
        .1;
    let design = locator.file_of(8000).map(|x| x.1);
    // The existing EQUI in the DESI is recognized as non-CATA by the real dependency closure,
    // or reported missing if that DESI is not part of this scan.
    let mut resolver = CataClosureResolver::new(&locator, CataClosureConfig::default()).with_db(db);
    resolver.seed([RefU64::from_two_nums(24384, 24776)]);
    let m = resolver.resolve().await.unwrap();
    Observed {
        selected,
        design,
        missing: m.missing,
    }
}

fn paired_catalogue_dirs() -> (PathBuf, PathBuf) {
    let root = std::env::current_dir().unwrap();
    let a = root.join("projects/C1/aps000");
    let b = root.join("projects/C1/aps001");
    let mut catalogue = member(
        "e3d-blank-project/PortableBlank.zip",
        "PortableBlank/aps000/aps0101_0001",
    );
    // The locator only looks at the on-disk descriptor and real B+ tree; no fake keys, watermark
    // rows or cached locators. Keep the original, complete WORL/MNUM index; no catalogue attributes
    // of a proprietary project are needed to exercise file selection.
    catalogue[0x20..0x24].copy_from_slice(&e3d_attlib::db1_hash("CATA").to_be_bytes());
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("aps0101_0001");
        std::fs::write(&path, &catalogue).unwrap();
        let mut eng = e3d_io::ReadOnlyEngine::open(&path).unwrap();
        assert_eq!(eng.descriptor().db_type_name().as_deref(), Some("CATA"));
        assert!(!eng.indexed_refnos().unwrap().is_empty());
    }
    crate::e3d_direct::mdb_closure::seed_declaration("C1", "ALL", &[(None, 8000, "TEST/DESI")]);
    use crate::e3d_direct::project_paths::{
        ProjectWatchDirs, WatchDirPlan, record_watch_dir_owners,
    };
    record_watch_dir_owners(&WatchDirPlan {
        projects: vec![ProjectWatchDirs {
            project: "C1".into(),
            root: Some(root.join("projects/C1")),
            db_dirs: vec![a.clone(), b.clone()],
            problem: None,
        }],
    });
    (a, b)
}

fn add_real_design(dir: &Path) -> PathBuf {
    let desi = dir.join("ams8000_0001");
    std::fs::write(
        &desi,
        member(
            "sessions/ams8000-equi-room-cross/db8000-sesno731-735.zip",
            "final/ams8000_0001",
        ),
    )
    .unwrap();
    desi
}

async fn exercise() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("c1").use_db("isolate").await.unwrap();
    crate::store_ops::embedded_surql::define_test_tables(&db).await;
    let (a, b) = paired_catalogue_dirs();
    let desi = add_real_design(&b);
    publish(&a).await;
    let before = observe(&db).await;
    assert_eq!(
        before,
        Observed {
            selected: a.join("aps0101_0001"),
            design: None,
            missing: 1
        }
    );
    publish(&b).await;
    let after = observe(&db).await;
    assert_eq!(
        after,
        Observed {
            selected: b.join("aps0101_0001"),
            design: Some(desi),
            missing: 0
        }
    );
    publish(&a).await;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let read = DURING_WATERMARK.scope((arrived.clone(), resume.clone()), observe(&db));
    let change = async {
        arrived.notified().await;
        publish(&b).await;
        resume.notify_one();
    };
    let (raced, ()) = tokio::join!(read, change);
    println!("A={before:?}, B={after:?}, raced={raced:?}");
    assert!(
        raced == before || raced == after,
        "CATA path, DESI identity and real closure result must describe one published scan"
    );

    // An empty scan is allowed to clear the old selection. Restricted work with real seeds must
    // then reject it; zero dependency seeds still require neither a locator nor an authoritative list.
    std::fs::remove_file(a.join("aps0101_0001")).unwrap();
    publish(&a).await;
    let scoped = aios_increment::WatchPolicy::new(vec![8000], aios_increment::Origin::Config);
    let empty = std::collections::BTreeSet::new();
    let rows = crate::model_domain::cata_dependency::resolve_dependency_rows_on(
        &db,
        get_db_option(),
        "C1",
        8000,
        &empty,
        &scoped,
    )
    .await
    .unwrap();
    assert_eq!(rows.manifest.missing, 0);
    assert!(rows.manifest.by_dbnum.is_empty());
    let seeds = std::collections::BTreeSet::from([RefU64::from_two_nums(24384, 24776)]);
    let error = crate::model_domain::cata_dependency::resolve_dependency_rows_on(
        &db,
        get_db_option(),
        "C1",
        8000,
        &seeds,
        &scoped,
    )
    .await
    .err()
    .expect("scoped nonempty reads need an authoritative selection");
    assert!(format!("{error:#}").contains("监听限定模式缺少经优先级裁决的 CATA 依赖清单"));
}

async fn observes_watermark<F: std::future::Future>(f: F) -> (F::Output, bool) {
    let reached = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    resume.notify_one();
    let result = DURING_WATERMARK.scope((reached.clone(), resume), f).await;
    let read = tokio::select! {
        biased;
        _ = reached.notified() => true,
        _ = std::future::ready(()) => false,
    };
    (result, read)
}

#[test]
fn a_warm_unrestricted_locator_cannot_authorize_scoped_dependency_rows() {
    isolated(async {
        use crate::model_domain::cata_dependency::resolve_dependency_rows_on;
        use aios_increment::WatchPolicy;
        SUL_DB.connect("mem://").await.unwrap();
        SUL_DB.use_ns("scope").use_db("warm").await.unwrap();
        crate::store_ops::embedded_surql::define_test_tables(&SUL_DB).await;
        let opt = get_db_option();
        let scope = WatchPolicy::from_config(vec![8000]);
        let seeds = BTreeSet::from([RefU64::from_two_nums(24384, 24776)]);
        let rows = || resolve_dependency_rows_on(&SUL_DB, opt, "C1", 8000, &seeds, &scope);
        let status = |v: anyhow::Result<
            crate::model_domain::cata_dependency::CataDependencyRows,
        >| match v {
            Ok(r) => format!("success(missing={})", r.manifest.missing),
            Err(e) if format!("{e:#}").contains("监听限定模式缺少经优先级裁决的 CATA 依赖清单") => {
                String::from("authority-required")
            }
            Err(e) => format!("unexpected: {e:#}"),
        };
        let cold = status(rows().await);
        let open = InMemoryCataLocator::build_for_project_on(
            &SUL_DB,
            opt,
            "C1",
            &WatchPolicy::unrestricted(),
        )
        .await
        .unwrap();
        let warm = status(rows().await);
        let empty = resolve_dependency_rows_on(&SUL_DB, opt, "C1", 8000, &BTreeSet::new(), &scope)
            .await
            .unwrap();
        invalidate_project_locator_on(&SUL_DB, "C1").await;
        let reset = status(rows().await);
        println!(
            "cold={cold} unrestricted_dbnums={} warm={warm} reset={reset}",
            open.dbnum_count()
        );
        assert_eq!(open.dbnum_count(), 0);
        assert!(empty.manifest.by_dbnum.is_empty());
        assert_eq!(empty.manifest.missing, 0);
        assert_eq!(cold, "authority-required");
        assert_eq!(reset, cold);
        assert_eq!(warm, cold);
    });
}

#[test]
fn a_process_locator_hit_needs_the_same_effective_watch_set_project_and_scan() {
    isolated(async {
        use aios_increment::WatchPolicy;
        SUL_DB.connect("mem://").await.unwrap();
        SUL_DB.use_ns("scope").use_db("covered").await.unwrap();
        crate::store_ops::embedded_surql::define_test_tables(&SUL_DB).await;
        let opt = get_db_option();
        let (a, b) = paired_catalogue_dirs();
        add_real_design(&a);
        add_real_design(&b);
        publish(&a).await;
        let narrow = WatchPolicy::from_config(vec![7000, 7050]);
        let equal = WatchPolicy::from_cli(vec![7050, 7000, 7000]);
        let target = WatchPolicy::from_config(vec![8000]);
        let open = WatchPolicy::unrestricted();
        let find = async |project: &str, policy: &WatchPolicy| {
            let (r, read) = observes_watermark(InMemoryCataLocator::build_for_project_on(
                &SUL_DB, opt, project, policy,
            ))
            .await;
            (r.unwrap(), read)
        };
        let (first, read) = find("C1", &narrow).await;
        assert!(read);
        assert_eq!(first.dbnum_of_ref0(24384), None);
        assert!(
            !find("C1", &equal).await.1,
            "equivalent watch sets share a warm locator"
        );
        let (with_design, read) = find("C1", &target).await;
        println!(
            "target 8000 after narrow: dbnum={:?}, watermark_read={read}",
            with_design.dbnum_of_ref0(24384)
        );
        assert_eq!(with_design.dbnum_of_ref0(24384), Some(8000));
        assert!(read, "another restricted set needs a fresh locator");
        assert!(find("C1", &open).await.1, "restricted to unrestricted");
        assert!(find("C1", &narrow).await.1, "unrestricted to restricted");
        assert!(
            find("OTHER", &narrow).await.1,
            "another project cannot match C1"
        );
        assert!(
            !find("C1", &equal).await.1,
            "warming another project preserves C1"
        );
        publish(&a).await;
        assert!(
            !find("C1", &narrow).await.1,
            "an unchanged complete scan is idempotent"
        );
        publish(&b).await;
        let (new, read) = find("C1", &narrow).await;
        assert!(read, "a changed generation invalidates the effective scope");
        assert_eq!(new.file_of(101).unwrap().1, b.join("aps0101_0001"));

        // Alternate in-flight callers on the actual watermark await. Finishing after the other
        // scope cannot make that other's locator a hit for the next caller.
        invalidate_project_locator_on(&SUL_DB, "C1").await;
        let arrived = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let pending = DURING_WATERMARK.scope(
            (arrived.clone(), resume.clone()),
            InMemoryCataLocator::build_for_project_on(&SUL_DB, opt, "C1", &target),
        );
        let peer = async {
            arrived.notified().await;
            let (_, read) = find("C1", &narrow).await;
            resume.notify_one();
            read
        };
        let (late, peer_read) = tokio::join!(pending, peer);
        assert!(peer_read);
        assert_eq!(late.unwrap().dbnum_of_ref0(24384), Some(8000));
        assert!(
            find("C1", &narrow).await.1,
            "no cross-scope hit after interleaving"
        );
    });
}
