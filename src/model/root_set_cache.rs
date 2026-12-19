//! In-memory and persisted cache of per-(dbnum, file, session) delivery unit root sets.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};

use crate::model::source_inputs::SourceIndex;
use crate::model_domain::generation_root::{
    GenerationRoot, GenerationRootKind, refno_from_e3d, refno_to_e3d,
};

struct CachedRootSet {
    sesno: u32,
    unit_types: Vec<String>,
    index: RootIndexKey,
    roots: Arc<Vec<GenerationRoot>>,
}

// 同一个不可变索引在每次查找或写入中只计算一次摘要，内存与磁盘校验使用同一份键。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RootIndexKey {
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    index_digest: u64,
}

impl From<&SourceIndex> for RootIndexKey {
    fn from(index: &SourceIndex) -> Self {
        Self {
            owners_len: index.owners.len(),
            worl_roots: worl_keys(index),
            index_digest: source_index_digest(index),
        }
    }
}

const ROOT_SET_CACHE_PER_FILE_CAP: usize = 4;
const ROOT_SET_CACHE_DISK_FORMAT_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedCachedRoot {
    w0: u32,
    w1: u32,
    noun: String,
    name: String,
    is_delivery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedRootSetEnvelope {
    format_version: u32,
    dbnum: u32,
    file_name: String,
    min_file_len: u64,
    sesno: u32,
    unit_types: Vec<String>,
    #[serde(flatten)]
    index: RootIndexKey,
    roots: Vec<PersistedCachedRoot>,
}

fn source_index_digest(index: &SourceIndex) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    let mix_u32 = |h: &mut u64, v: u32| {
        for b in v.to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    let mix_usize = |h: &mut u64, v: usize| {
        for b in (v as u64).to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    mix_u32(&mut hash, index.dbnum);
    for &b in index.db_type.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    mix_usize(&mut hash, index.roots.len());
    for root in &index.roots {
        mix_u32(&mut hash, root.word0);
        mix_u32(&mut hash, root.word1);
    }
    mix_usize(&mut hash, index.owners.len());
    for (&(k0, k1), owner) in index.owners.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, owner.word0);
        mix_u32(&mut hash, owner.word1);
        mix_u32(
            &mut hash,
            index.noun_hashes.get(&(k0, k1)).copied().unwrap_or(0),
        );
    }
    mix_usize(&mut hash, index.locations.len());
    for (&(k0, k1), &(page_no, offset_words)) in index.locations.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, page_no);
        mix_u32(&mut hash, offset_words);
    }
    hash
}

struct Entry {
    dbnum: u32,
    file: PathBuf,
    value: CachedRootSet,
    bytes: usize,
}

impl Entry {
    fn new(dbnum: u32, file: PathBuf, value: CachedRootSet) -> Self {
        let bytes = size_of::<Self>()
            + file.capacity()
            + value.index.worl_roots.capacity() * size_of::<(u32, u32)>()
            + value.unit_types.capacity() * size_of::<String>()
            + value.unit_types.iter().map(String::capacity).sum::<usize>()
            + size_of::<Vec<GenerationRoot>>()
            + 2 * size_of::<usize>()
            + value.roots.capacity() * size_of::<GenerationRoot>()
            + value
                .roots
                .iter()
                .map(|r| r.name.capacity() + r.noun.capacity())
                .sum::<usize>();
        Self {
            dbnum,
            file,
            value,
            bytes,
        }
    }
}

#[derive(Default, Clone, Copy, Serialize)]
pub(crate) struct RootCacheStats {
    pub max_dbnums: usize,
    pub max_bytes: usize,
    pub resident_dbnums: usize,
    pub versions: usize,
    pub files: usize,
    pub roots: usize,
    pub approx_bytes: usize,
    pub evictions: u64,
    pub skipped: u64,
    pub disk_queue_skipped: u64,
}

struct RootCache {
    entries: VecDeque<Entry>,
    stats: RootCacheStats,
}

impl RootCache {
    fn new((max_dbnums, max_bytes): (usize, usize)) -> Self {
        Self {
            entries: VecDeque::new(),
            stats: RootCacheStats {
                max_dbnums,
                max_bytes,
                ..Default::default()
            },
        }
    }

    fn lookup(
        &mut self,
        dbnum: u32,
        file: &Path,
        matches: impl Fn(&CachedRootSet) -> bool,
    ) -> Option<Arc<Vec<GenerationRoot>>> {
        let i = self
            .entries
            .iter()
            .rposition(|e| e.dbnum == dbnum && e.file == file && matches(&e.value))?;
        let hit = self.entries.remove(i)?;
        let roots = hit.value.roots.clone();
        self.entries.push_back(hit);
        Some(roots)
    }

    fn remove(&mut self, i: usize, retired: &mut Vec<Entry>) {
        let e = self.entries.remove(i).unwrap();
        self.stats.approx_bytes -= e.bytes;
        self.stats.roots -= e.value.roots.len();
        self.stats.evictions += 1;
        retired.push(e);
    }

    // 先在锁内摘除，最后一个 Arc 在锁外释放。
    fn push(&mut self, entry: Entry) -> Vec<Entry> {
        let mut retired = Vec::new();
        if self.stats.max_dbnums == 0 || entry.bytes > self.stats.max_bytes {
            self.stats.skipped += 1;
            return vec![entry];
        }
        let same = |e: &Entry| e.dbnum == entry.dbnum && e.file == entry.file;
        if let Some(i) = self.entries.iter().position(|e| {
            same(e)
                && e.value.sesno == entry.value.sesno
                && e.value.unit_types == entry.value.unit_types
        }) {
            self.remove(i, &mut retired);
        }
        if self.entries.iter().filter(|e| same(e)).count() >= ROOT_SET_CACHE_PER_FILE_CAP {
            self.remove(self.entries.iter().position(same).unwrap(), &mut retired);
        }
        self.stats.approx_bytes += entry.bytes;
        self.stats.roots += entry.value.roots.len();
        self.entries.push_back(entry);
        let mut dbs = HashSet::new();
        for i in (0..self.entries.len()).rev() {
            let db = self.entries[i].dbnum;
            if !dbs.contains(&db) && dbs.len() == self.stats.max_dbnums {
                self.remove(i, &mut retired);
            } else {
                dbs.insert(db);
            }
        }
        while self.stats.approx_bytes > self.stats.max_bytes {
            self.remove(0, &mut retired);
        }
        self.stats.versions = self.entries.len();
        self.stats.files = self
            .entries
            .iter()
            .map(|e| (e.dbnum, &e.file))
            .collect::<HashSet<_>>()
            .len();
        self.stats.resident_dbnums = self
            .entries
            .iter()
            .map(|e| e.dbnum)
            .collect::<HashSet<_>>()
            .len();
        retired
    }
}

fn root_set_cache() -> &'static Mutex<RootCache> {
    static CACHE: OnceLock<Mutex<RootCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RootCache::new(crate::options::root_cache_limits())))
}
pub(crate) fn stats() -> RootCacheStats {
    root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .stats
}
pub(crate) fn trim() {
    let retired = {
        let mut cache = root_set_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut retired = Vec::new();
        while !cache.entries.is_empty() {
            cache.remove(0, &mut retired);
        }
        cache.stats.versions = 0;
        cache.stats.files = 0;
        cache.stats.resident_dbnums = 0;
        retired
    };
    drop(retired);
}
fn root_set_file_key(file: &Path) -> PathBuf {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf())
}

fn root_set_file_name(file: &Path) -> String {
    file.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

fn root_set_file_len(file: &Path) -> u64 {
    std::fs::metadata(file).map(|m| m.len()).unwrap_or(0)
}

fn runtime_root_set_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AIOS_ROOT_SET_CACHE_DIR") {
        let trimmed = dir.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    if cfg!(test) {
        return None;
    }
    let exe_is_server = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().starts_with("aios-database"))
        })
        .unwrap_or(false);
    if !exe_is_server {
        return None;
    }
    Some(PathBuf::from("assets").join("root_set_cache"))
}

pub(crate) fn root_set_disk_path(dir: &Path, dbnum: u32, sesno: u32) -> PathBuf {
    dir.join(format!("db_{dbnum}_s{sesno}.json"))
}

pub(crate) fn load_persisted_root_set_from_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &RootIndexKey,
) -> Option<Arc<Vec<GenerationRoot>>> {
    let path = root_set_disk_path(dir, dbnum, sesno);
    let raw = std::fs::read(&path).ok()?;
    let env: PersistedRootSetEnvelope = serde_json::from_slice(&raw).ok()?;
    let file_len = root_set_file_len(file);
    if env.format_version != ROOT_SET_CACHE_DISK_FORMAT_VERSION
        || env.dbnum != dbnum
        || env.sesno != sesno
        || env.file_name != root_set_file_name(file)
        || (env.min_file_len > 0 && file_len < env.min_file_len)
        || env.unit_types != unit_types
        || env.index != *index
    {
        return None;
    }
    let roots = env
        .roots
        .into_iter()
        .map(|r| GenerationRoot {
            root: refno_from_e3d(RefNo::new(r.w0, r.w1)),
            noun: r.noun,
            name: r.name,
            kind: if r.is_delivery {
                GenerationRootKind::DeliveryUnit
            } else {
                GenerationRootKind::Normal
            },
        })
        .collect();
    Some(Arc::new(roots))
}

// 冻结会话、文件长度和索引时就生成 v2 字节。后台只拿字节，不持有生成输入或根集，
// 也不能在文件已经回退/增长后重读它的长度来给旧根集盖章。
struct RootSetWrite {
    dir: PathBuf,
    dbnum: u32,
    sesno: u32,
    bytes: Vec<u8>,
}

impl RootSetWrite {
    fn prepare(
        dir: &Path,
        dbnum: u32,
        file: &Path,
        sesno: u32,
        unit_types: &[String],
        index: &RootIndexKey,
        roots: &[GenerationRoot],
    ) -> Option<Self> {
        let env = PersistedRootSetEnvelope {
            format_version: ROOT_SET_CACHE_DISK_FORMAT_VERSION,
            dbnum,
            file_name: root_set_file_name(file),
            min_file_len: std::fs::metadata(file).ok()?.len(),
            sesno,
            unit_types: unit_types.to_vec(),
            index: index.clone(),
            roots: roots
                .iter()
                .map(|r| {
                    let e = refno_to_e3d(r.root);
                    PersistedCachedRoot {
                        w0: e.word0,
                        w1: e.word1,
                        noun: r.noun.clone(),
                        name: r.name.clone(),
                        is_delivery: matches!(r.kind, GenerationRootKind::DeliveryUnit),
                    }
                })
                .collect(),
        };
        Some(Self {
            dir: dir.to_owned(),
            dbnum,
            sesno,
            bytes: serde_json::to_vec(&env).ok()?,
        })
    }

    fn persist(self) {
        self.persist_with(|tmp, dst| std::fs::rename(tmp, dst));
    }

    fn persist_with(self, replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>) {
        let Self {
            dir,
            dbnum,
            sesno,
            bytes,
        } = self;
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let dst = root_set_disk_path(&dir, dbnum, sesno);
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(
            "db_{dbnum}_s{sesno}.tmp-{}-{seq}",
            std::process::id()
        ));
        // 同目录原子替换。失败只丢这次写入，不能先删除有效的旧副本，也不应提前淘汰。
        if std::fs::write(&tmp, &bytes)
            .and_then(|_| replace(&tmp, &dst))
            .is_err()
        {
            let _ = std::fs::remove_file(&tmp);
            return;
        }

        let prefix = format!("db_{dbnum}_s");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut sessions: Vec<(u32, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let rest = name.strip_prefix(&prefix)?.strip_suffix(".json")?;
                Some((rest.parse().ok()?, e.path()))
            })
            .collect();
        if sessions.len() > ROOT_SET_CACHE_PER_FILE_CAP {
            sessions.sort_unstable_by_key(|(s, _)| std::cmp::Reverse(*s));
            for (_, old_path) in sessions.into_iter().skip(ROOT_SET_CACHE_PER_FILE_CAP) {
                let _ = std::fs::remove_file(old_path);
            }
        }
    }
}

// 同一个写线程按入队顺序发布。最多一份在写、一份排队。初始化依赖首窗能冷读，
// 增量则已发布到内存：队列满或进程退出时可以放弃磁盘副本，未命中时从源文件全枚举。
type DiskRequest = (RootSetWrite, Option<mpsc::Sender<()>>);
struct RootSetWriter(mpsc::SyncSender<DiskRequest>);

impl RootSetWriter {
    fn start(mut publish: impl FnMut(RootSetWrite) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::sync_channel::<DiskRequest>(1);
        // 启动失败时接收端被释放，所有请求直接返回，不能拖住模型任务。
        let _ = std::thread::Builder::new()
            .name("root-set-cache".into())
            .spawn(move || {
                for (job, done) in rx {
                    publish(job);
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                }
            });
        Self(tx)
    }

    fn try_write(&self, job: RootSetWrite) -> bool {
        self.0.try_send((job, None)).is_ok()
    }

    fn write_and_wait(&self, job: RootSetWrite) {
        let (done, result) = mpsc::channel();
        if self.0.send((job, Some(done))).is_ok() {
            let _ = result.recv();
        }
    }
}

fn disk_writer() -> &'static RootSetWriter {
    static WRITER: OnceLock<RootSetWriter> = OnceLock::new();
    WRITER.get_or_init(|| RootSetWriter::start(RootSetWrite::persist))
}

pub(crate) fn save_persisted_root_set_in_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &RootIndexKey,
    roots: &[GenerationRoot],
) {
    if let Some(job) = RootSetWrite::prepare(dir, dbnum, file, sesno, unit_types, index, roots) {
        disk_writer().write_and_wait(job);
    }
}

pub(crate) fn root_set_reuse_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_REUSE").is_none_or(|value| value != "0")
}

pub(crate) fn root_enumeration_parity_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_PARITY")
        .map(|value| value != "0")
        .unwrap_or_else(|| cfg!(debug_assertions))
}

fn refno_key(refno: RefNo) -> (u32, u32) {
    (refno.word0, refno.word1)
}

fn worl_keys(index: &SourceIndex) -> Vec<(u32, u32)> {
    index.roots.iter().map(|refno| refno_key(*refno)).collect()
}

fn push_cached_root_set_in_mem(dbnum: u32, file: &Path, entry: CachedRootSet) {
    let entry = Entry::new(dbnum, root_set_file_key(file), entry);
    let retired = root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(entry);
    drop(retired);
}

pub(crate) fn cached_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
) -> Option<Arc<Vec<GenerationRoot>>> {
    if !root_set_reuse_enabled() {
        return None;
    }
    let index = RootIndexKey::from(index);
    let key = root_set_file_key(file);
    let hit = root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .lookup(dbnum, &key, |cached| {
            cached.sesno == sesno && cached.unit_types == unit_types && cached.index == index
        });
    if hit.is_some() {
        return hit;
    }
    if let Some(dir) = runtime_root_set_cache_dir() {
        if let Some(roots) =
            load_persisted_root_set_from_dir(&dir, dbnum, file, sesno, unit_types, &index)
        {
            push_cached_root_set_in_mem(
                dbnum,
                file,
                CachedRootSet {
                    sesno,
                    unit_types: unit_types.to_vec(),
                    index,
                    roots: roots.clone(),
                },
            );
            return Some(roots);
        }
    }
    None
}

pub(crate) fn remember_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: Arc<Vec<GenerationRoot>>,
) {
    if !root_set_reuse_enabled() {
        return;
    }
    let index = RootIndexKey::from(index);
    push_cached_root_set_in_mem(
        dbnum,
        file,
        CachedRootSet {
            sesno,
            unit_types: unit_types.to_vec(),
            index: index.clone(),
            roots: roots.clone(),
        },
    );
    if let Some(dir) = runtime_root_set_cache_dir()
        && let Some(job) =
            RootSetWrite::prepare(&dir, dbnum, file, sesno, unit_types, &index, &roots)
        && !disk_writer().try_write(job)
    {
        root_set_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
            .disk_queue_skipped += 1;
    }
}

pub(crate) fn persist_initial_roots(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: &[GenerationRoot],
) {
    if root_set_reuse_enabled()
        && let Some(dir) = runtime_root_set_cache_dir()
    {
        save_persisted_root_set_in_dir(
            &dir,
            dbnum,
            file,
            sesno,
            unit_types,
            &RootIndexKey::from(index),
            roots,
        );
    }
}
#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn stalled_disk_keeps_only_one_pending_window_and_initialization_waits_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let dest = root_set_disk_path(dir.path(), 8, 5);
        let job = |n| RootSetWrite {
            dir: dir.path().to_owned(),
            dbnum: 8,
            sesno: 5,
            bytes: vec![n],
        };
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let timeout = std::time::Duration::from_secs(10);
        let writer = RootSetWriter::start(move |write| {
            started.send(write.bytes[0]).unwrap();
            if write.bytes == [1] {
                gate.recv_timeout(timeout).unwrap();
            }
            write.persist();
        });
        assert!(writer.try_write(job(1)));
        assert_eq!(running.recv_timeout(timeout).unwrap(), 1);
        assert!(writer.try_write(job(2)));
        assert!(!writer.try_write(job(3)));
        assert!(!dest.exists());
        release.send(()).unwrap();
        writer.write_and_wait(job(4));
        assert_eq!(running.try_iter().collect::<Vec<_>>(), [2, 4]);
        assert_eq!(std::fs::read(dest).unwrap(), [4]);
    }

    #[test]
    fn queued_bytes_keep_the_original_file_length_and_reject_a_truncated_source() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("design");
        let index = entry(8, 5).value.index;
        std::fs::write(&file, b"0123456789").unwrap();
        let job = RootSetWrite::prepare(dir.path(), 8, &file, 5, &[], &index, &[]).unwrap();
        std::fs::write(&file, b"012").unwrap();
        job.persist();
        let load = || load_persisted_root_set_from_dir(dir.path(), 8, &file, 5, &[], &index);
        assert!(load().is_none());
        std::fs::write(&file, b"0123456789").unwrap();
        assert!(load().unwrap().is_empty());
    }

    #[test]
    fn failed_replacement_preserves_the_prior_cache_and_skips_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("design");
        std::fs::write(&file, b"source").unwrap();
        let index = entry(8, 5).value.index;
        let job = RootSetWrite::prepare(dir.path(), 8, &file, 5, &[], &index, &[]).unwrap();
        let path = root_set_disk_path(dir.path(), 8, 5);
        std::fs::write(&path, b"previous").unwrap();
        let old = root_set_disk_path(dir.path(), 8, 1);
        for sesno in 1..5 {
            std::fs::write(root_set_disk_path(dir.path(), 8, sesno), b"old").unwrap();
        }
        job.persist_with(|_, _| Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(std::fs::read(path).unwrap(), b"previous");
        assert!(old.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 6);
    }

    fn entry(dbnum: u32, session: u32) -> Entry {
        Entry::new(
            dbnum,
            PathBuf::from("design"),
            CachedRootSet {
                sesno: session,
                unit_types: vec![],
                index: RootIndexKey {
                    owners_len: 0,
                    worl_roots: vec![],
                    index_digest: 0,
                },
                roots: Arc::new(vec![]),
            },
        )
    }
    #[test]
    fn lru_tracks_reads_and_eviction_leaves_active_readers_alive() {
        let mut c = RootCache::new((2, usize::MAX));
        c.push(entry(1, 1));
        c.push(entry(2, 1));
        let file = Path::new("design");
        let reader = c.lookup(1, file, |_| true).unwrap();
        c.push(entry(3, 1));
        assert!(c.lookup(2, file, |_| true).is_none());
        assert_eq!(c.stats.resident_dbnums, 2);
        c.push(entry(4, 1));
        assert_eq!(Arc::strong_count(&reader), 1);
        for i in 1..=500 {
            c.push(entry(i, 1));
        }
        assert_eq!((c.stats.files, c.stats.versions), (2, 2));
    }
    #[test]
    fn byte_budget_and_disabled_cache() {
        let n = entry(1, 1).bytes;
        for limits in [(0, n), (1, 0), (1, n - 1)] {
            let mut c = RootCache::new(limits);
            c.push(entry(1, 1));
            assert_eq!(c.stats.skipped, 1);
            assert_eq!(c.stats.approx_bytes, 0);
        }
        let mut c = RootCache::new((10, n));
        c.push(entry(1, 1));
        c.push(entry(2, 1));
        assert_eq!(c.stats.approx_bytes, n);
        assert_eq!(c.entries.front().unwrap().dbnum, 2);
        let mut c = RootCache::new((1, usize::MAX));
        for i in 0..10 {
            c.push(entry(1, i));
        }
        assert_eq!(c.stats.versions, 4);
        assert_eq!(c.stats.approx_bytes, 4 * n);
    }
}
