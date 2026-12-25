//! db_index — 扫描工程里 E3D db 文件的 `dbnum / db_type / latest_sesno / 指纹` 与区段号（ref0），
//! 经 [`RelayStore`] 写入 `relay.sqlite`，并维护内存索引 [`LocalFileIndex`]。

use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::UNIX_EPOCH;

use super::config::RelayPaths;
use super::store::RelayStore;

#[derive(Debug, Clone)]
pub struct DbFileRecord {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub project: String,
    pub latest_sesno: u32,
    pub fingerprint: String,
}

#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub scanned: usize,
    pub skipped: usize,
    pub db_files: usize,
    pub ref0_total: usize,
    pub errors: Vec<String>,
}

pub fn file_fingerprint(path: &Path) -> Result<String> {
    let md = std::fs::metadata(path)?;
    let size = md.len();
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(format!("{mtime}:{size}"))
}

fn inactive_db_path(path: &Path) -> bool {
    if path.components().any(|component| {
        matches!(
            component.as_os_str().to_string_lossy().to_ascii_lowercase().as_str(),
            "back" | "backup" | "cbas"
        )
    }) {
        return true;
    }

    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with("_old")
        || name.ends_with("-old")
        || name.ends_with(".old")
        || name.contains("_old.")
        || name.contains("-old.")
        || name.contains(" copy")
        || name.contains("_copy")
        || name.contains("-copy")
        || name.ends_with("_new")
        || name.ends_with("-new")
        || name.ends_with(".new")
        || name.contains("_new.")
        || name.contains("-new.")
        || name.ends_with("_test")
        || name.ends_with("-test")
        || name.ends_with(".test")
        || name.contains("_test.")
        || name.contains("-test.")
        || name.contains(".bak.")
        || name.ends_with(".bak")
        || name.ends_with(".incoming")
        || name.ends_with(".cba")
        || name.ends_with(".tmp")
}

fn db_candidate_rank(path: &Path) -> (u8, usize, String) {
    let parent = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let parent_rank = if parent.ends_with("000") { 0 } else { 1 };
    let depth = path.components().count();
    (parent_rank, usize::MAX.saturating_sub(depth), path.to_string_lossy().to_string())
}

#[derive(Debug, Clone)]
struct DbProbe {
    dbnum: u32,
    db_type: String,
    latest_sesno: u32,
    extent_ref0s: Vec<u32>,
}

enum Probe {
    Db(DbProbe),
    NotADb(String),
    Unreadable(String),
}

fn probe_db_file(path: &Path) -> Probe {
    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        e3d_io::ReadOnlyEngine::open(path)
    }));
    match opened {
        Ok(Ok(engine)) => {
            let descriptor = engine.descriptor();
            if descriptor.db_mark == 0 {
                return Probe::NotADb("库号为 0".to_string());
            }
            Probe::Db(DbProbe {
                dbnum: descriptor.db_mark,
                db_type: descriptor.db_type_name().unwrap_or_default(),
                latest_sesno: engine.session().sesno,
                extent_ref0s: engine
                    .file_info()
                    .extent_refs(descriptor)
                    .into_iter()
                    .filter(|&ref0| ref0 != 0)
                    .collect(),
            })
        }
        Ok(Err(error)) => {
            let transient = match &error {
                e3d_io::E3dReaderError::Io { source, .. }
                | e3d_io::E3dReaderError::Page(e3d_io::error::PageIoError::Io { source, .. }) => {
                    source.kind() != std::io::ErrorKind::UnexpectedEof
                }
                _ => false,
            };
            if transient {
                Probe::Unreadable(error.to_string())
            } else {
                Probe::NotADb(error.to_string())
            }
        }
        Err(_) => Probe::Unreadable("e3d-io 打开时 panic".to_string()),
    }
}

type ProbeCache = HashMap<PathBuf, (String, Option<DbProbe>)>;

#[derive(Debug, Clone, Default)]
pub struct ProbeCacheHandle(Arc<Mutex<ProbeCache>>);

pub fn prescan_roots(
    store: &RelayStore,
    cache_handle: &ProbeCacheHandle,
    roots: &[(String, PathBuf)],
    force: bool,
    owned: &[u32],
) -> ScanReport {
    let mut report = ScanReport::default();
    let mut candidates: Vec<(String, PathBuf, String, DbProbe)> = Vec::new();
    let mut walked: HashSet<PathBuf> = HashSet::new();
    let mut cache = cache_handle.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    for (project, root) in roots {
        if !root.exists() {
            report.errors.push(format!("工程根不存在: {}", root.display()));
            continue;
        }
        for entry in walkdir::WalkDir::new(root)
            .max_depth(8)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() || inactive_db_path(entry.path()) {
                continue;
            }
            let path = entry.path().to_path_buf();
            let Ok(fingerprint) = file_fingerprint(&path) else {
                continue;
            };
            walked.insert(path.clone());
            let cached = cache
                .get(&path)
                .filter(|(stored, probe)| {
                    if force || *stored != fingerprint {
                        return false;
                    }
                    // E3D 可先追加数据页，再切换会话头。两次观察的长度和修改时间可能完全相同。
                    probe.as_ref().is_none_or(|db| {
                        !owned.contains(&db.dbnum) || super::verify::latest_sesno_of(&path) == Some(db.latest_sesno)
                    })
                })
                .map(|(_, probe)| probe.clone());
            let probe = match cached {
                Some(probe) => probe,
                None => match probe_db_file(&path) {
                    Probe::Db(db) => {
                        cache.insert(path.clone(), (fingerprint.clone(), Some(db.clone())));
                        Some(db)
                    }
                    Probe::NotADb(reason) => {
                        if matches!(cache.get(&path), Some((_, Some(_)))) {
                            report.errors.push(format!("{}: 暂时打不开（{reason}）", path.display()));
                        } else {
                            cache.insert(path.clone(), (fingerprint.clone(), None));
                        }
                        None
                    }
                    Probe::Unreadable(reason) => {
                        report.errors.push(format!("{}: {reason}", path.display()));
                        None
                    }
                },
            };
            if let Some(db) = probe {
                candidates.push((project.clone(), path, fingerprint, db));
            }
        }
    }
    cache.retain(|path, _| walked.contains(path));
    drop(cache);

    candidates.sort_by_key(|(_, path, _, db)| (db.dbnum, db_candidate_rank(path)));
    let mut seen_dbnums = BTreeSet::new();
    let mut items: Vec<(DbFileRecord, Vec<u32>)> = Vec::new();
    for (project, path, fingerprint, db) in candidates {
        if !seen_dbnums.insert(db.dbnum) {
            continue;
        }
        let file_path = path.to_string_lossy().to_string();
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        items.push((
            DbFileRecord {
                dbnum: db.dbnum,
                db_type: db.db_type,
                file_name,
                file_path,
                project,
                latest_sesno: db.latest_sesno,
                fingerprint,
            },
            db.extent_ref0s,
        ));
    }

    let refs: Vec<(&DbFileRecord, &[u32])> = items
        .iter()
        .map(|(rec, ref0s)| (rec, ref0s.as_slice()))
        .collect();
    match store.sync_db_index_batch(&refs, force) {
        Ok((scanned, skipped, db_files, ref0_total, mut errors)) => {
            report.scanned = scanned;
            report.skipped = skipped;
            report.db_files = db_files;
            report.ref0_total = ref0_total;
            report.errors.append(&mut errors);
        }
        Err(error) => {
            report.errors.push(format!("同步文件索引失败: {error}"));
        }
    }
    report
}

#[derive(Debug, Default)]
pub struct LocalFileIndex {
    paths: RwLock<HashMap<String, PathBuf>>,
    dbnums: RwLock<HashMap<PathBuf, u32>>,
}

impl LocalFileIndex {
    pub fn from_records(records: &[DbFileRecord]) -> Self {
        let index = Self::default();
        index.merge_records(records);
        index
    }

    pub fn merge_records(&self, records: &[DbFileRecord]) {
        for record in records {
            self.insert(&record.file_name, Path::new(&record.file_path), Some(record.dbnum));
        }
    }

    pub fn insert(&self, file_name: &str, path: &Path, dbnum: Option<u32>) {
        write_lock(&self.paths).insert(file_name.to_string(), path.to_path_buf());
        if let Some(dbnum) = dbnum {
            write_lock(&self.dbnums).insert(path.to_path_buf(), dbnum);
        }
    }

    pub fn path_of(&self, file_name: &str) -> Option<PathBuf> { read_lock(&self.paths).get(file_name).cloned() }

    pub fn dbnum_of(&self, path: &Path) -> Option<u32> { read_lock(&self.dbnums).get(path).copied() }

    pub fn snapshot(&self) -> BTreeMap<String, PathBuf> {
        read_lock(&self.paths)
            .iter()
            .map(|(name, path)| (name.clone(), path.clone()))
            .collect()
    }

    pub fn len(&self) -> usize { read_lock(&self.paths).len() }
}

fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn read_all_db_files_ro(sqlite_path: &Path) -> Option<Vec<DbFileRecord>> {
    RelayStore::new(sqlite_path).all_db_files_ro()
}

pub async fn load_all_db_files_ro(sqlite_path: PathBuf) -> Option<Vec<DbFileRecord>> {
    tokio::task::spawn_blocking(move || read_all_db_files_ro(&sqlite_path))
        .await
        .ok()
        .flatten()
}

pub fn load_file_index(paths: &RelayPaths) -> Result<LocalFileIndex> {
    let Some(records) = read_all_db_files_ro(&paths.sqlite) else {
        return Ok(LocalFileIndex::default());
    };
    Ok(LocalFileIndex::from_records(&records))
}

pub async fn rebuild_file_index(
    paths: &RelayPaths,
    cache: &ProbeCacheHandle,
    roots: &[(String, PathBuf)],
    force: bool,
    owned: &[u32],
) -> anyhow::Result<ScanReport> {
    let sqlite = paths.sqlite.clone();
    let cache = cache.clone();
    let roots = roots.to_vec();
    let owned = owned.to_vec();
    let report = tokio::task::spawn_blocking(move || -> anyhow::Result<ScanReport> {
        let store = RelayStore::new(&sqlite);
        store.ensure_schema_blocking()?;
        let report = prescan_roots(&store, &cache, &roots, force, &owned);
        if report.scanned > 0 || !report.errors.is_empty() {
            log::info!(
                "db_index 文件索引: scanned={} skipped={} db_files={} errors={} → {}{}",
                report.scanned,
                report.skipped,
                report.db_files,
                report.errors.len(),
                sqlite.display(),
                report
                    .errors
                    .first()
                    .map(|e| format!("；首条错误: {e}"))
                    .unwrap_or_default()
            );
        }
        Ok(report)
    })
    .await
    .context("db_index 文件索引任务异常退出")??;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_roundtrip() {
        let store = RelayStore::in_memory().unwrap();
        store
            .upsert_db_file(&DbFileRecord {
                dbnum: 17496,
                db_type: "DESI".to_string(),
                file_name: "aps250132_0001".to_string(),
                file_path: "/x/aps250132_0001".to_string(),
                project: "AvevaPlantSample".to_string(),
                latest_sesno: 12,
                fingerprint: "111:222".to_string(),
            })
            .unwrap();
        store.replace_ref0_owners(17496, "aps250132_0001", &[2013286676, 100, 100]).unwrap();
        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.dbnum_by_ref0(100), Some(17496));
        assert_eq!(store.dbnum_by_ref0(999), None);
        assert_eq!(store.resolve_dbnums(&[2013286676, 100, 999]), vec![17496]);
        assert_eq!(store.dbnums_by_type("desi"), vec![17496]);
        assert_eq!(store.fingerprint_of(17496).as_deref(), Some("111:222"));
        assert_eq!(store.db_file_count(), 1);

        assert_eq!(store.ref0s_by_dbnum(17496), vec![100, 2013286676]);
        assert_eq!(store.dbfile_of(17496).as_deref(), Some("aps250132_0001"));
        store.replace_ref0_owners(17496, "aps250132_0001", &[2013286676]).unwrap();
        assert_eq!(store.dbnum_by_ref0(100), None);
        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.ref0s_by_dbnum(17496), vec![2013286676]);

        let conflict = store.replace_ref0_owners(17497, "aps250133_0001", &[7, 2013286676]);
        assert!(conflict.is_err(), "跨 dbnum 的 ref0 冲突必须报错");
        assert_eq!(store.dbnum_by_ref0(2013286676), Some(17496));
        assert_eq!(store.dbnum_by_ref0(7), None);
        assert!(store.ref0s_by_dbnum(17497).is_empty());
    }

    #[test]
    fn scan_ignores_text_files_without_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("SCB");
        std::fs::create_dir_all(root.join("scbdflts")).unwrap();
        std::fs::write(root.join("custom_evars.bat"), "@echo off\r\nset SCB000=%~dp0scb000\r\n").unwrap();
        std::fs::write(
            root.join("scbdflts").join("TemplateSpecialPageConfig.xml"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Config/>\n",
        )
        .unwrap();
        std::fs::write(root.join("scbdflts").join("baseEngineeringData"), "Engineering data\n").unwrap();
        std::fs::write(root.join("empty_0001"), b"").unwrap();
        let store = RelayStore::new(dir.path().join("relay.sqlite"));
        store.ensure_schema_blocking().unwrap();
        let cache = ProbeCacheHandle::default();
        let roots = vec![("SCB".to_string(), root)];
        let first = prescan_roots(&store, &cache, &roots, false, &[]);
        assert_eq!(first.db_files, 0);
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        let second = prescan_roots(&store, &cache, &roots, false, &[]);
        assert_eq!((second.scanned, second.db_files), (0, 0));
        assert!(second.errors.is_empty(), "{:?}", second.errors);
    }

    #[test]
    fn relay_intermediate_files_are_inactive() {
        for name in [
            "scb6000_0001.bak.s33",
            "scb6000_0001.bak.1762500000",
            "scb6000_0001.bak",
            "scb6000_0001.incoming",
            "scb6000_0001.s33.cba",
            "scb6000_0001.cba.tmp",
            "scb6000_0001_old",
        ] {
            assert!(inactive_db_path(&Path::new("SCB").join("scb000").join(name)), "{name}");
        }
        assert!(inactive_db_path(Path::new("SCB/back/scb6000_0001")));
        assert!(!inactive_db_path(Path::new("SCB/scb000/scb6000_0001")));
    }

    #[test]
    fn local_file_index_merges_and_maps() {
        let record = |dbnum: u32, name: &str| DbFileRecord {
            dbnum,
            db_type: "DESI".to_string(),
            file_name: name.to_string(),
            file_path: format!("/p/scb000/{name}"),
            project: "SCB".to_string(),
            latest_sesno: 1,
            fingerprint: "1:1".to_string(),
        };
        let index = LocalFileIndex::from_records(&[record(6000, "scb6000_0001")]);
        assert_eq!(index.len(), 1);
        assert_eq!(index.path_of("scb6000_0001"), Some(PathBuf::from("/p/scb000/scb6000_0001")));
        assert_eq!(index.dbnum_of(Path::new("/p/scb000/scb6000_0001")), Some(6000));
        index.insert("scb6004_0001", Path::new("/p/scb000/scb6004_0001"), Some(6004));
        index.merge_records(&[record(6001, "scb6001_0001")]);
        assert_eq!(
            index.snapshot().keys().cloned().collect::<Vec<_>>(),
            vec!["scb6000_0001", "scb6001_0001", "scb6004_0001"]
        );
        assert_eq!(index.dbnum_of(Path::new("/p/scb000/scb6004_0001")), Some(6004));
        assert_eq!(index.path_of("nope"), None);
    }

    #[test]
    fn load_file_index_reads_the_relay_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path());
        paths.ensure_dirs().unwrap();
        assert_eq!(load_file_index(&paths).unwrap().len(), 0);
        {
            let store = RelayStore::new(&paths.sqlite);
            store
                .upsert_db_file(&DbFileRecord {
                    dbnum: 6000,
                    db_type: "DESI".into(),
                    file_name: "scb6000_0001".into(),
                    file_path: "/p/scb6000_0001".into(),
                    project: "SCB".into(),
                    latest_sesno: 4,
                    fingerprint: "9:9".into(),
                })
                .unwrap();
        }
        let index = load_file_index(&paths).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index.dbnum_of(Path::new("/p/scb6000_0001")), Some(6000));
    }
}
