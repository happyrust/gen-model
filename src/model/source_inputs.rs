//! Read-only E3D source discovery, element index scanning, generation input caches,
//! and pinned session resolution.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use chrono::{DateTime, FixedOffset};
use e3d_io::ReadOnlyEngine;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use e3d_io::session::DbView;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::e3d_direct::direct_store::DbPin;
use crate::e3d_direct::mdb_membership;
use crate::model::historical_input::{HistoricalInputLru, HistoricalInputStats};
use crate::history::time_resolve::{SelectAt, select_latest_at};
use crate::model_domain::cata_closure::{CataDbLocator, InMemoryCataLocator};

#[derive(Debug, Clone)]
pub(crate) struct SourceIndex {
    pub(crate) dbnum: u32,
    pub(crate) db_type: String,
    pub(crate) roots: Vec<RefNo>,
    pub(crate) owners: Arc<BTreeMap<(u32, u32), RefNo>>,
    pub(crate) locations: Arc<BTreeMap<(u32, u32), (u32, u32)>>,
    pub(crate) noun_hashes: Arc<HashMap<(u32, u32), u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotSourceError {
    RootNotInSession { root: RefNo, dbnum: u32, sesno: u32 },
}

impl std::fmt::Display for SnapshotSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RootNotInSession { root, dbnum, sesno } => write!(
                f,
                "refno {root} is not in the element index of dbnum {dbnum} at session {sesno}"
            ),
        }
    }
}

impl std::error::Error for SnapshotSourceError {}

#[derive(Debug, Clone)]
pub enum SessionSelector {
    Latest,
    Sesno(u32),
    At(DateTime<FixedOffset>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSession {
    pub requested: String,
    pub sesno: u32,
    pub session_time: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoricalModelError {
    pub code: &'static str,
    pub message: String,
}

impl HistoricalModelError {
    pub fn new(code: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl std::fmt::Display for HistoricalModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for HistoricalModelError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChainTime {
    pub(crate) sesno: u32,
    pub(crate) time: String,
}

pub(crate) fn time_of(chain: &[ChainTime], sesno: u32) -> Option<String> {
    chain
        .iter()
        .find(|entry| entry.sesno == sesno)
        .map(|entry| entry.time.clone())
}

fn session_chain_times(path: &Path) -> Result<Vec<ChainTime>, HistoricalModelError> {
    let chain = aios_e3d_record::db_file_header::session_chain(path)
        .map_err(|e| HistoricalModelError::new("SESSION_TIME_UNAVAILABLE", e))?;
    Ok(chain
        .iter()
        .filter_map(|stamp| {
            stamp.rfc3339().map(|time| ChainTime {
                sesno: stamp.sesno,
                time,
            })
        })
        .collect())
}

pub(crate) fn select_session_at(
    chain: &[ChainTime],
    requested: &DateTime<FixedOffset>,
) -> Result<(u32, String), HistoricalModelError> {
    match select_latest_at(
        chain,
        |entry| DateTime::parse_from_rfc3339(&entry.time).ok(),
        *requested,
    ) {
        SelectAt::Found(entry) => Ok((entry.sesno, entry.time.clone())),
        SelectAt::BeforeOldest => Err(HistoricalModelError::new(
            "TIME_BEFORE_OLDEST_SESSION",
            requested.to_rfc3339(),
        )),
        SelectAt::NoTimed => Err(HistoricalModelError::new(
            "SESSION_TIME_UNAVAILABLE",
            "source has no decodable session timestamps",
        )),
    }
}

pub(crate) fn resolve_session(
    path: &Path,
    selector: &SessionSelector,
) -> Result<ResolvedSession, HistoricalModelError> {
    match selector {
        SessionSelector::Latest => {
            let engine = ReadOnlyEngine::open(path)
                .map_err(|e| HistoricalModelError::new("SESSION_NOT_FOUND", e))?;
            let sesno = engine.session().sesno;
            Ok(ResolvedSession {
                requested: "latest".to_string(),
                sesno,
                session_time: session_chain_times(path)
                    .ok()
                    .and_then(|chain| time_of(&chain, sesno)),
            })
        }
        SessionSelector::Sesno(sesno) => {
            ReadOnlyEngine::open_at(path, *sesno)
                .map_err(|e| HistoricalModelError::new("SESSION_NOT_FOUND", e))?;
            Ok(ResolvedSession {
                requested: format!("sesno:{sesno}"),
                sesno: *sesno,
                session_time: session_chain_times(path)
                    .ok()
                    .and_then(|chain| time_of(&chain, *sesno)),
            })
        }
        SessionSelector::At(requested) => {
            let chain = session_chain_times(path)?;
            let (sesno, time) = select_session_at(&chain, requested)?;
            Ok(ResolvedSession {
                requested: format!("time:{}", requested.to_rfc3339()),
                sesno,
                session_time: Some(time),
            })
        }
    }
}

pub fn parse_selector(
    sesno: Option<u32>,
    time: Option<&str>,
) -> Result<SessionSelector, HistoricalModelError> {
    match (sesno, time) {
        (Some(_), Some(_)) => Err(HistoricalModelError::new(
            "INVALID_SELECTOR",
            "sesno and time are mutually exclusive",
        )),
        (Some(value), None) => Ok(SessionSelector::Sesno(value)),
        (None, Some(value)) => DateTime::parse_from_rfc3339(value)
            .map(SessionSelector::At)
            .map_err(|e| HistoricalModelError::new("INVALID_SELECTOR", e)),
        (None, None) => Ok(SessionSelector::Latest),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectDbFile {
    pub(crate) db_type: String,
    pub(crate) project: String,
    pub(crate) path: PathBuf,
}

pub(crate) type ProjectDbFiles = Arc<HashMap<(String, u32), ProjectDbFile>>;
pub(crate) type DependencySessions = Arc<std::sync::Mutex<BTreeMap<(u32, u32), u32>>>;
pub(crate) type PeerSessions = Arc<BTreeMap<u32, u32>>;
pub(crate) type MdbMemberDbnums = Option<Arc<BTreeSet<u32>>>;

pub(crate) fn empty_peer_sessions() -> PeerSessions {
    Arc::new(BTreeMap::new())
}

pub(crate) fn project_db_key(project: &str, dbnum: u32) -> (String, u32) {
    (project.trim().to_ascii_lowercase(), dbnum)
}

pub(crate) fn select_dependency_file(
    locator: &InMemoryCataLocator,
    project_files: &ProjectDbFiles,
    preferred_project: Option<&str>,
    dbnum: u32,
) -> Option<ProjectDbFile> {
    let selected_type = locator.db_type_of(dbnum)?;
    if let Some(candidate) = preferred_project
        .and_then(|project| project_files.get(&project_db_key(project, dbnum)))
        .filter(|candidate| candidate.db_type.eq_ignore_ascii_case(&selected_type))
    {
        return Some(candidate.clone());
    }
    let (project, path) = locator.file_of(dbnum)?;
    Some(ProjectDbFile {
        db_type: selected_type,
        project,
        path,
    })
}

pub(crate) fn styp_name(value: i64) -> Option<&'static str> {
    match value {
        1 => Some("DESI"),
        2 => Some("CATA"),
        4 => Some("PROP"),
        6 => Some("ISOD"),
        7 => Some("PADD"),
        8 => Some("DICT"),
        9 => Some("ENGI"),
        14 => Some("SCHE"),
        _ => None,
    }
}

pub(crate) fn mdb_member_dbnums(
    membership: &mdb_membership::MdbMembership,
    configured_extras: &[u32],
) -> MdbMemberDbnums {
    membership.declaration_complete().then(|| {
        Arc::new(
            membership
                .model_databases()
                .map(|db| db.dbnum)
                .chain(configured_extras.iter().copied())
                .collect(),
        )
    })
}

pub(crate) static SHADOWED_HEADER_CACHE: once_cell::sync::Lazy<
    dashmap::DashMap<
        PathBuf,
        (
            u64,
            Option<std::time::SystemTime>,
            Option<aios_e3d_record::db_file_header::DbFileHeader>,
        ),
    >,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);

pub(crate) fn shadowed_header_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("AIOS_REMOTE_IO_PERMITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(16)
            .clamp(1, 32);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("shadowed-hdr-{index}"))
            .build()
            .expect("build shadowed header thread pool")
    })
}

pub(crate) fn read_shadowed_header_cached_with_hit(
    shadowed: &Path,
) -> (
    Option<aios_e3d_record::db_file_header::DbFileHeader>,
    bool,
) {
    let Ok(meta) = std::fs::metadata(shadowed) else {
        SHADOWED_HEADER_CACHE.remove(shadowed);
        return (None, false);
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Some(hit) = SHADOWED_HEADER_CACHE.get(shadowed)
        && hit.0 == len
        && hit.1 == modified
    {
        return (hit.2.clone(), true);
    }
    let header = aios_e3d_record::db_file_header::DbFileHeader::read(shadowed).ok();
    SHADOWED_HEADER_CACHE.insert(shadowed.to_path_buf(), (len, modified, header.clone()));
    (header, false)
}

pub(crate) fn read_shadowed_headers_parallel(
    paths: &[PathBuf],
) -> HashMap<PathBuf, Option<aios_e3d_record::db_file_header::DbFileHeader>> {
    if paths.is_empty() {
        return HashMap::new();
    }
    use rayon::prelude::*;
    shadowed_header_pool().install(|| {
        paths
            .par_iter()
            .map(|path| (path.clone(), read_shadowed_header_cached_with_hit(path).0))
            .collect()
    })
}

pub(crate) fn build_base_mdb_sources_from_membership(
    option: &aios_core::options::DbOption,
) -> anyhow::Result<(
    Vec<DbPin>,
    HashMap<u32, (String, String, PathBuf)>,
    HashMap<(String, u32), ProjectDbFile>,
    MdbMemberDbnums,
    Arc<mdb_membership::MdbMembership>,
)> {
    let project = option.project_name.clone();
    let mdb = option.mdb_name.clone();
    let membership = mdb_membership::get(&project, &mdb)
        .map(Ok)
        .unwrap_or_else(|| {
            mdb_membership::resolve(option, &project, &mdb).map(std::sync::Arc::new)
        })?;
    let mdb_dbnums = mdb_member_dbnums(&membership, &crate::options::extra_element_dbnums());
    if mdb_dbnums.is_none() {
        log::warn!(
            "MDB {mdb} 的声明没读全（有条目没能落成成员），分不出哪些库号不在 MDB 里：\
             模型生成里引用到解析不出的库照旧一律报错"
        );
    }
    let mut files = HashMap::new();
    let mut project_files = HashMap::new();
    let mut pins = Vec::new();
    for item in membership.model_databases() {
        let Some(path) = item.path.clone() else {
            continue;
        };
        let Some(db_type) = styp_name(item.styp) else {
            continue;
        };
        let source_project = item.project.clone().unwrap_or_else(|| project.clone());
        project_files
            .entry(project_db_key(&source_project, item.dbnum))
            .or_insert_with(|| ProjectDbFile {
                db_type: db_type.to_string(),
                project: source_project.clone(),
                path: path.clone(),
            });
        files.insert(
            item.dbnum,
            (db_type.to_string(), source_project, path.clone()),
        );
        pins.push(DbPin {
            dbnum: item.dbnum as i32,
            db_type: db_type.to_string(),
            file: path,
            sesno: None,
        });
    }
    Ok((pins, files, project_files, mdb_dbnums, membership))
}

pub(crate) fn build_base_mdb_sources(
    option: &aios_core::options::DbOption,
) -> anyhow::Result<(
    Vec<DbPin>,
    HashMap<u32, (String, String, PathBuf)>,
    HashMap<(String, u32), ProjectDbFile>,
    MdbMemberDbnums,
    Arc<mdb_membership::MdbMembership>,
)> {
    let watch_dirs = crate::e3d_direct::mdb_closure::latest_for(option).watch_dir_plan();
    crate::e3d_direct::project_paths::record_watch_dir_owners(&watch_dirs);
    build_base_mdb_sources_from_membership(option)
}

pub(crate) fn merge_shadowed_project_files(
    project_files: &mut HashMap<(String, u32), ProjectDbFile>,
    membership: &mdb_membership::MdbMembership,
    shadowed_headers: &HashMap<
        PathBuf,
        Option<aios_e3d_record::db_file_header::DbFileHeader>,
    >,
    mut project_of: impl FnMut(&Path) -> Option<String>,
) {
    for item in membership.model_databases() {
        if item.path.is_none() {
            continue;
        }
        let Some(db_type) = styp_name(item.styp) else {
            continue;
        };
        for shadowed in &item.shadowed {
            let Some(Some(header)) = shadowed_headers.get(shadowed) else {
                continue;
            };
            if header.dbnum != item.dbnum as i32 || !header.db_type.eq_ignore_ascii_case(db_type) {
                continue;
            }
            let Some(shadowed_project) = project_of(shadowed) else {
                continue;
            };
            project_files
                .entry(project_db_key(&shadowed_project, item.dbnum))
                .or_insert_with(|| ProjectDbFile {
                    db_type: header.db_type.clone(),
                    project: shadowed_project,
                    path: shadowed.clone(),
                });
        }
    }
}

pub(crate) fn current_mdb_source_inventory() -> anyhow::Result<(
    Vec<DbPin>,
    InMemoryCataLocator,
    ProjectDbFiles,
    MdbMemberDbnums,
)> {
    let option = aios_core::get_db_option();
    let watch_dirs = crate::e3d_direct::mdb_closure::latest_for(option).watch_dir_plan();
    crate::e3d_direct::project_paths::record_watch_dir_owners(&watch_dirs);
    let (pins, files, mut project_files, mdb_dbnums, membership) =
        build_base_mdb_sources_from_membership(option)?;

    let mut seen_shadowed = std::collections::HashSet::new();
    let unique_shadowed: Vec<PathBuf> = membership
        .model_databases()
        .filter(|item| item.path.is_some() && styp_name(item.styp).is_some())
        .flat_map(|item| item.shadowed.iter())
        .filter(|path| seen_shadowed.insert((*path).clone()))
        .cloned()
        .collect();
    let shadowed_headers = read_shadowed_headers_parallel(&unique_shadowed);
    merge_shadowed_project_files(
        &mut project_files,
        &membership,
        &shadowed_headers,
        crate::e3d_direct::project_paths::project_of_path,
    );

    Ok((
        pins,
        InMemoryCataLocator::from_parts(HashMap::new(), files),
        Arc::new(project_files),
        mdb_dbnums,
    ))
}

pub(crate) fn current_mdb_sources() -> anyhow::Result<(Vec<DbPin>, InMemoryCataLocator)> {
    let (pins, files, _, _, _) = build_base_mdb_sources(aios_core::get_db_option())?;
    Ok((pins, InMemoryCataLocator::from_parts(HashMap::new(), files)))
}

pub(crate) fn scan_index(path: &Path, sesno: Option<u32>) -> anyhow::Result<SourceIndex> {
    use e3d_io::engine::ScanTier;
    let mut engine = match sesno {
        Some(value) => ReadOnlyEngine::open_at(path, value),
        None => ReadOnlyEngine::open(path),
    }?;
    // ElementScan 已按 RefNo 排序。批量构建两张有序表，避免逐元素重复查找插入位置。
    let scan = engine.scan_elements(ScanTier::Header)?;
    let count = scan.remaining();
    let mut owners = Vec::with_capacity(count);
    let mut locations = Vec::with_capacity(count);
    let mut noun_hashes = HashMap::with_capacity(count);
    for element in scan {
        let element = element?;
        let key = (element.refno.word0, element.refno.word1);
        owners.push((key, element.owner));
        locations.push((key, (element.page_no, element.offset_words)));
        noun_hashes.insert(key, element.noun_hash);
    }
    let owners: BTreeMap<_, _> = owners.into_iter().collect();
    let locations = locations.into_iter().collect();
    let roots = owners
        .iter()
        .filter_map(|(&(word0, word1), &owner)| {
            let refno = RefNo::new(word0, word1);
            // 每个元素都已写入 noun_hashes，只用键判断父件存在性，仍按 owners 有序输出。
            (owner == refno || !owner.is_valid() || !noun_hashes.contains_key(&(owner.word0, owner.word1)))
                .then_some(refno)
        })
        .collect();
    Ok(SourceIndex {
        dbnum: engine.descriptor().db_mark,
        db_type: engine.descriptor().db_type_name().unwrap_or_default(),
        roots,
        owners: Arc::new(owners),
        locations: Arc::new(locations),
        noun_hashes: Arc::new(noun_hashes),
    })
}

#[test]
fn recorded_index_matches_pinned_headers_and_root_order() -> anyhow::Result<()> {
    use e3d_io::engine::ScanTier;

    let archive = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions/ams7997-plan-chain/db7997-sesno443-447.zip");
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ams7997_0001");
    std::io::copy(
        &mut zip.by_name("final/ams7997_0001")?,
        &mut std::fs::File::create_new(&file)?,
    )?;

    // 在终稿里读历史会话。独立按文件头和属主关系校验全部字段和有序根，不能读到最新会话。
    let index = scan_index(&file, Some(444))?;
    let mut engine = ReadOnlyEngine::open_at(&file, 444)?;
    let headers = engine.scan_elements(ScanTier::Header)?;
    let count = headers.remaining();
    assert_eq!(count, 170_085);
    assert_eq!(index.owners.len(), count);
    assert_eq!(index.locations.len(), count);
    assert_eq!(index.noun_hashes.len(), count);
    let mut roots = Vec::new();
    for header in headers {
        let element = header?;
        let key = (element.refno.word0, element.refno.word1);
        let owner = element.owner;
        assert_eq!(index.owners[&key], owner);
        assert_eq!(index.locations[&key], (element.page_no, element.offset_words));
        assert_eq!(index.noun_hashes[&key], element.noun_hash);
        if owner == element.refno
            || !owner.is_valid()
            || !index.owners.contains_key(&(owner.word0, owner.word1))
        {
            roots.push(element.refno);
        }
    }
    roots.sort_unstable_by_key(|r| (r.word0, r.word1));
    assert_eq!(index.roots, roots);
    Ok(())
}

pub(crate) fn scan_index_cached(path: &Path, sesno: Option<u32>) -> anyhow::Result<SourceIndex> {
    use std::sync::Mutex;

    #[derive(Clone, PartialEq)]
    struct ScanStamp {
        file_index: u64,
        volume_serial: u32,
        len: u64,
        modified: Option<std::time::SystemTime>,
    }

    #[derive(Clone, PartialEq, Eq)]
    struct PinnedIndexAnchor {
        session_page: (u16, u32),
        index_root: (u16, u32),
        session_page_sha256: [u8; 32],
        index_root_sha256: [u8; 32],
    }

    struct CachedScan {
        path: PathBuf,
        stamp: ScanStamp,
        sesno: Option<u32>,
        anchor: Option<PinnedIndexAnchor>,
        index: SourceIndex,
    }

    fn pinned_index_anchor(path: &Path, sesno: u32) -> anyhow::Result<PinnedIndexAnchor> {
        let mut view = DbView::open_at(path, e3d_io::session::SessionSelector::Exact(sesno))
            .with_context(|| format!("读取 {} 会话 {sesno} 索引锚点失败", path.display()))?;
        let session_page = view.session().page;
        let index_root = view.session().index_root;
        let session_sha: [u8; 32] = {
            let bytes = view
                .pages_mut()
                .get(session_page)
                .with_context(|| format!("读取 {} 会话 {sesno} 会话页失败", path.display()))?;
            Sha256::digest(bytes).into()
        };
        let index_sha: [u8; 32] = {
            let bytes = view
                .pages_mut()
                .get(index_root)
                .with_context(|| format!("读取 {} 会话 {sesno} 索引根页失败", path.display()))?;
            Sha256::digest(bytes).into()
        };
        Ok(PinnedIndexAnchor {
            session_page: (session_page.ext, session_page.page),
            index_root: (index_root.ext, index_root.page),
            session_page_sha256: session_sha,
            index_root_sha256: index_sha,
        })
    }

    static CACHE: OnceLock<Mutex<VecDeque<CachedScan>>> = OnceLock::new();

    #[cfg(unix)]
    let stamp = {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("盖戳索引扫描 {}", path.display()))?;
        use std::os::unix::fs::MetadataExt;
        ScanStamp {
            file_index: metadata.ino(),
            volume_serial: metadata.dev() as u32,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    };
    #[cfg(windows)]
    let stamp = {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("盖戳索引扫描 {}", path.display()))?;
        use std::os::windows::fs::MetadataExt;
        ScanStamp {
            file_index: metadata.file_index().unwrap_or_default(),
            volume_serial: metadata.volume_serial_number().unwrap_or_default(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    };
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    let append_candidate: Option<(PinnedIndexAnchor, SourceIndex)> = {
        let guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = guard
            .iter()
            .find(|entry| entry.path == canonical && entry.stamp == stamp && entry.sesno == sesno)
        {
            return Ok(hit.index.clone());
        }
        sesno.and(
            guard
                .iter()
                .find(|entry| {
                    entry.path == canonical
                        && entry.sesno == sesno
                        && entry.stamp.file_index == stamp.file_index
                        && entry.stamp.volume_serial == stamp.volume_serial
                        && stamp.len > entry.stamp.len
                        && entry.anchor.is_some()
                })
                .and_then(|entry| {
                    entry
                        .anchor
                        .as_ref()
                        .map(|anchor| (anchor.clone(), entry.index.clone()))
                }),
        )
    };
    if let (Some(pinned_sesno), Some((expected_anchor, cached_index))) = (sesno, append_candidate)
        && pinned_index_anchor(path, pinned_sesno).ok().as_ref() == Some(&expected_anchor)
    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.iter_mut().find(|entry| {
            entry.path == canonical
                && entry.sesno == sesno
                && entry.anchor.as_ref() == Some(&expected_anchor)
        }) {
            entry.stamp = stamp;
        }
        return Ok(cached_index);
    }
    let scanned = scan_index(path, sesno)?;
    let anchor = sesno.and_then(|s| pinned_index_anchor(path, s).ok());
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|entry| !(entry.path == canonical && entry.sesno == sesno));
    guard.push_back(CachedScan {
        path: canonical,
        stamp,
        sesno,
        anchor,
        index: scanned.clone(),
    });
    while guard.len() > 6 {
        guard.pop_front();
    }
    Ok(scanned)
}

pub(crate) struct PanelSignatureIndex {
    pub(crate) locations: Arc<BTreeMap<(u32, u32), (u32, u32)>>,
    pub(crate) children: HashMap<(u32, u32), Vec<(u32, u32)>>,
}

pub(crate) const PANEL_SIGNATURE_MAX_SUBTREE: usize = 8192;
pub(crate) const PANEL_SIGNATURE_SCHEME: &str = "panelsig-v1";

impl PanelSignatureIndex {
    pub(crate) fn from_index(index: &SourceIndex) -> Self {
        let mut children: HashMap<(u32, u32), Vec<(u32, u32)>> =
            HashMap::with_capacity(index.owners.len());
        for (&key, &owner) in index.owners.iter() {
            let parent = (owner.word0, owner.word1);
            if parent != key && owner.is_valid() {
                children.entry(parent).or_default().push(key);
            }
        }
        Self {
            locations: Arc::clone(&index.locations),
            children,
        }
    }

    pub(crate) fn subtree_with_signature(
        &self,
        root: RefNo,
    ) -> Option<(BTreeSet<(u32, u32)>, String)> {
        let mut subtree = BTreeSet::new();
        let mut stack = vec![(root.word0, root.word1)];
        while let Some(key) = stack.pop() {
            if !subtree.insert(key) {
                continue;
            }
            if subtree.len() > PANEL_SIGNATURE_MAX_SUBTREE {
                return None;
            }
            if let Some(kids) = self.children.get(&key) {
                stack.extend(kids.iter().copied());
            }
        }
        let mut digest = Sha256::new();
        for &key in &subtree {
            let (page, offset) = *self.locations.get(&key)?;
            digest.update(key.0.to_le_bytes());
            digest.update(key.1.to_le_bytes());
            digest.update(page.to_le_bytes());
            digest.update(offset.to_le_bytes());
        }
        Some((subtree, hex::encode(digest.finalize())))
    }
}

pub(crate) fn panel_signature_input(deps_digest: &str, subtree_signature: &str) -> String {
    format!("{PANEL_SIGNATURE_SCHEME}:{deps_digest}:{subtree_signature}")
}

pub(crate) fn panel_deps_digest(
    dep_tokens: &[String],
    dict_identities: &std::collections::HashMap<u32, String>,
    own_dbnum: u32,
) -> String {
    let mut deps: Vec<&String> = dep_tokens
        .iter()
        .filter(|token| {
            aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)
                .map(|source| source.dbnum() as u32 != own_dbnum)
                .unwrap_or(true)
        })
        .collect();
    deps.sort();
    // 版本键失效时，二次查找也必须区分生成器。否则会把旧网格重新写到新版本键。
    let mut digest = Sha256::new();
    digest.update(crate::model::generator_identity::generator_fingerprint().as_bytes());
    digest.update(b"\0");
    for token in deps {
        digest.update(token.as_bytes());
        digest.update(b"\n");
    }
    let mut dict: Vec<_> = dict_identities.iter().collect();
    dict.sort();
    for (dbnum, identity) in dict {
        digest.update(dbnum.to_le_bytes());
        digest.update(identity.as_bytes());
        digest.update(b"\n");
    }
    hex::encode(digest.finalize())
}

pub(crate) static DB_GENERATION_LOCKS: OnceLock<dashmap::DashMap<u32, Arc<Mutex<()>>>> =
    OnceLock::new();

#[derive(Clone)]
pub(crate) struct GenerationInput {
    pub(crate) set: Arc<DbSet>,
    pub(crate) index: Arc<SourceIndex>,
    pub(crate) dependency_sessions: DependencySessions,
    pub(crate) peer_sessions: PeerSessions,
}

pub(crate) type GenerationInputKey = (u32, u32, String);

pub(crate) struct DbnumLru<V> {
    pub(crate) entries: HashMap<GenerationInputKey, (V, u64)>,
    pub(crate) next_tick: u64,
    pub(crate) evicted_dbnums: u64,
}

impl<V: Clone> DbnumLru<V> {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_tick: 0,
            evicted_dbnums: 0,
        }
    }

    pub(crate) fn tick(&mut self) -> u64 {
        self.next_tick += 1;
        self.next_tick
    }

    pub(crate) fn get_touch(&mut self, key: &GenerationInputKey) -> Option<V> {
        let tick = self.tick();
        let (value, last_used) = self.entries.get_mut(key)?;
        *last_used = tick;
        Some(value.clone())
    }

    fn remove_exact(&mut self, key: &GenerationInputKey) -> Option<V> {
        self.entries.remove(key).map(|(input, _)| input)
    }

    pub(crate) fn insert(&mut self, key: GenerationInputKey, value: V, max_dbnums: usize) -> Vec<V> {
        let dbnum = key.0;
        let mut displaced: Vec<V> = Vec::new();
        let same_dbnum: Vec<GenerationInputKey> = self
            .entries
            .keys()
            .filter(|(cached, _, _)| *cached == dbnum)
            .cloned()
            .collect();
        for stale in same_dbnum {
            if let Some((old, _)) = self.entries.remove(&stale) {
                displaced.push(old);
            }
        }
        let tick = self.tick();
        self.entries.insert(key, (value, tick));
        if max_dbnums > 0 {
            while self.dbnum_count() > max_dbnums {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .filter(|((cached, _, _), _)| *cached != dbnum)
                    .min_by_key(|(_, (_, last_used))| *last_used)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                if let Some((old, _)) = self.entries.remove(&oldest) {
                    displaced.push(old);
                }
                self.evicted_dbnums += 1;
            }
        }
        displaced
    }

    pub(crate) fn forget_dbnum(&mut self, dbnum: u32) -> Vec<V> {
        let keys: Vec<GenerationInputKey> = self
            .entries
            .keys()
            .filter(|(cached, _, _)| *cached == dbnum)
            .cloned()
            .collect();
        keys.iter()
            .filter_map(|key| self.entries.remove(key).map(|(value, _)| value))
            .collect()
    }

    pub(crate) fn forget_all(&mut self) -> Vec<V> {
        self.entries.drain().map(|(_, (value, _))| value).collect()
    }

    pub(crate) fn remove_key(&mut self, key: &GenerationInputKey) -> Option<V> {
        self.entries.remove(key).map(|(value, _)| value)
    }

    pub(crate) fn forget_where(&mut self, mut predicate: impl FnMut(&V) -> bool) -> Vec<V> {
        let keys: Vec<GenerationInputKey> = self
            .entries
            .iter()
            .filter_map(|(key, (value, _))| predicate(value).then(|| key.clone()))
            .collect();
        keys.into_iter()
            .filter_map(|key| self.entries.remove(&key).map(|(value, _)| value))
            .collect()
    }

    pub(crate) fn dbnum_count(&self) -> usize {
        self.entries
            .keys()
            .map(|(dbnum, _, _)| *dbnum)
            .collect::<BTreeSet<_>>()
            .len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&GenerationInputKey, &V, u64)> {
        self.entries
            .iter()
            .map(|(key, (value, last_used))| (key, value, *last_used))
    }
}

pub(crate) static GENERATION_INPUT_CACHE: OnceLock<std::sync::Mutex<DbnumLru<GenerationInput>>> =
    OnceLock::new();

pub(crate) fn generation_input_cache() -> &'static std::sync::Mutex<DbnumLru<GenerationInput>> {
    GENERATION_INPUT_CACHE.get_or_init(|| std::sync::Mutex::new(DbnumLru::new()))
}

pub(crate) static HISTORICAL_INPUT_CACHE: OnceLock<HistoricalInputLru<GenerationInput>> =
    OnceLock::new();

pub(crate) fn historical_input_cache() -> &'static HistoricalInputLru<GenerationInput> {
    HISTORICAL_INPUT_CACHE.get_or_init(HistoricalInputLru::with_configured_capacity)
}

pub(crate) enum WindowPlanInvalidation<'a> {
    Catalogues(&'a [u32]),
    PeerDb(u32),
    All,
}

static WINDOW_PLAN_INVALIDATOR: OnceLock<fn(WindowPlanInvalidation<'_>) -> usize> =
    OnceLock::new();

pub(crate) fn register_window_plan_invalidator(
    hook: fn(WindowPlanInvalidation<'_>) -> usize,
) {
    let _ = WINDOW_PLAN_INVALIDATOR.set(hook);
}

pub(crate) fn dependency_sessions_reference_any(
    dependency_sessions: &DependencySessions,
    dbnums: &BTreeSet<u32>,
) -> bool {
    if dbnums.is_empty() {
        return false;
    }
    dependency_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .any(|(_, dep_dbnum)| dbnums.contains(dep_dbnum))
}

pub fn historical_input_stats() -> HistoricalInputStats {
    historical_input_cache().stats()
}

pub(crate) fn lookup_current_cached<V: Clone>(
    cache: &std::sync::Mutex<DbnumLru<V>>,
    key: &GenerationInputKey,
    is_current: impl FnOnce(&V) -> bool,
) -> Option<V> {
    let cached = {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_touch(key)
    };
    let value = cached?;
    if is_current(&value) {
        return Some(value);
    }
    let stale = {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_key(key)
    };
    drop(stale);
    drop(value);
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GenerationInputCacheLimits {
    pub max_dbnums: usize,
    pub resident_dbnums: usize,
    pub evicted_dbnums_total: u64,
}

pub fn generation_input_cache_limits() -> GenerationInputCacheLimits {
    let max_dbnums = crate::options::model_generation_input_max_dbnums();
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return GenerationInputCacheLimits {
            max_dbnums,
            resident_dbnums: 0,
            evicted_dbnums_total: 0,
        };
    };
    let guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    GenerationInputCacheLimits {
        max_dbnums,
        resident_dbnums: guard.dbnum_count(),
        evicted_dbnums_total: guard.evicted_dbnums,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GenerationInputFootprint {
    pub dbnum: u32,
    pub source_sesno: u32,
    pub parsed_entries: usize,
    pub extraction_entries: usize,
    pub approx_bytes: usize,
    pub max_entries: usize,
    pub last_used_tick: u64,
}

pub fn generation_input_cache_footprint() -> Vec<GenerationInputFootprint> {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return Vec::new();
    };
    let sets: Vec<(u32, u32, Arc<DbSet>, u64)> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|((dbnum, sesno, _), input, last_used)| (*dbnum, *sesno, input.set.clone(), last_used))
        .collect();
    let mut out: Vec<GenerationInputFootprint> = sets
        .into_iter()
        .map(|(dbnum, source_sesno, set, last_used_tick)| {
            let stats = set.element_cache_stats();
            GenerationInputFootprint {
                dbnum,
                source_sesno,
                parsed_entries: stats.parsed_entries,
                extraction_entries: stats.extraction_entries,
                approx_bytes: stats.approx_bytes,
                max_entries: stats.limit,
                last_used_tick,
            }
        })
        .collect();
    out.sort_by_key(|footprint| (footprint.dbnum, footprint.source_sesno));
    out
}

#[cfg(test)]
#[test]
fn frozen_input_cleanup_preserves_a_newer_source_and_active_readers() {
    let mut cache = DbnumLru::new();
    let frozen = (8000, 42, String::from("frozen"));
    let other = (8000, 42, String::from("live"));
    cache.insert(frozen.clone(), Arc::new(1), 2);
    let active = cache.get_touch(&frozen).unwrap();
    drop(cache.insert(other.clone(), Arc::new(2), 2));
    assert!(cache.remove_exact(&frozen).is_none());
    assert_eq!(*cache.get_touch(&other).unwrap(), 2);
    assert_eq!(*active, 1);
    assert_eq!(*cache.remove_exact(&other).unwrap(), 2);
    assert_eq!(cache.dbnum_count(), 0);
}

type ReleasedInput = (u32, std::sync::Weak<DbSet>, std::sync::Weak<SourceIndex>, std::time::Instant);
static RELEASED_INPUTS: std::sync::Mutex<std::collections::VecDeque<ReleasedInput>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

pub(crate) fn forget_frozen_input(key: &GenerationInputKey) -> usize {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else { return 0 };
    let removed = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove_exact(key);
    let Some(input) = removed else { return 0 };
    let released = (key.0, Arc::downgrade(&input.set), Arc::downgrade(&input.index), std::time::Instant::now());
    drop(input);
    let mut recent = RELEASED_INPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if recent.len() == 32 { recent.pop_front(); }
    recent.push_back(released);
    1
}

pub(crate) fn input_liveness() -> serde_json::Value {
    let recent = RELEASED_INPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    serde_json::Value::Array(recent.iter().filter_map(|(dbnum, set, index, time)| {
        let (a, b) = (set.strong_count(), index.strong_count());
        (a + b > 0).then(|| serde_json::json!({"dbnum":dbnum,"dbset_refs":a,"index_refs":b,"age_ms":time.elapsed().as_millis()}))
    }).collect())
}

pub(crate) fn forget_generation_input(dbnum: u32) -> usize {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return 0;
    };
    let removed: Vec<GenerationInput> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_dbnum(dbnum);
    removed.len()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GenerationInputsReleased {
    pub inputs: usize,
    pub parsed_entries: usize,
    pub approx_bytes: usize,
}

pub(crate) fn forget_all_generation_inputs() -> GenerationInputsReleased {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return GenerationInputsReleased::default();
    };
    let footprint = generation_input_cache_footprint();
    let removed: Vec<GenerationInput> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_all();
    GenerationInputsReleased {
        inputs: removed.len(),
        parsed_entries: footprint.iter().map(|db| db.parsed_entries).sum(),
        approx_bytes: footprint.iter().map(|db| db.approx_bytes).sum(),
    }
}

pub(crate) fn forget_generation_inputs_for_catalogues(stale_catalogues: &[u32]) -> usize {
    if stale_catalogues.is_empty() {
        return 0;
    }
    let stale: BTreeSet<u32> = stale_catalogues.iter().copied().collect();
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|input| {
                dependency_sessions_reference_any(&input.dependency_sessions, &stale)
            });
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total += cache.forget_where(|input| {
            dependency_sessions_reference_any(&input.dependency_sessions, &stale)
        });
    }
    if let Some(hook) = WINDOW_PLAN_INVALIDATOR.get() {
        dropped_total += hook(WindowPlanInvalidation::Catalogues(stale_catalogues));
    }
    dropped_total
}

pub(crate) fn forget_generation_inputs_for_peer_db(peer_dbnum: u32) -> usize {
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|input| input.peer_sessions.contains_key(&peer_dbnum));
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total +=
            cache.forget_where(|input| input.peer_sessions.contains_key(&peer_dbnum));
    }
    if let Some(hook) = WINDOW_PLAN_INVALIDATOR.get() {
        dropped_total += hook(WindowPlanInvalidation::PeerDb(peer_dbnum));
    }
    dropped_total
}

pub fn forget_all_cached_db_handles() -> usize {
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.drain().map(|(_, (value, _))| value).collect()
        };
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total += cache.clear();
    }
    if let Some(hook) = WINDOW_PLAN_INVALIDATOR.get() {
        dropped_total += hook(WindowPlanInvalidation::All);
    }
    dropped_total
}

pub(crate) fn db_generation_lock(dbnum: u32) -> Arc<Mutex<()>> {
    DB_GENERATION_LOCKS
        .get_or_init(dashmap::DashMap::new)
        .entry(dbnum)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub(crate) async fn lock_db_generation(dbnum: u32) -> tokio::sync::OwnedMutexGuard<()> {
    db_generation_lock(dbnum).lock_owned().await
}

pub(crate) fn try_lock_db_generation(
    dbnum: u32,
) -> Result<tokio::sync::OwnedMutexGuard<()>, tokio::sync::TryLockError> {
    db_generation_lock(dbnum).try_lock_owned()
}

pub(crate) fn run_blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}
