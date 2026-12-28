//! `e3d-model` 生产持久化使用的稳定身份和内容寻址 mesh 文件存储。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::{Context, bail};
use dashmap::DashMap;
use e3d_io::refno::RefNo;
use e3d_model::elmodl::{GeneratedElement, GeometryId};
use e3d_model::primitive_instance::{PrimitiveMeshKey, canonical_primitive_mesh};
use e3d_model::transform::dmat4_to_affine4x3;
use sha2::{Digest, Sha256};

const BAKED_MESH_DOMAIN: &[u8] = b"e3d-model/baked-mesh/v2\0";
const TESSELLATION_POLICY_VERSION: &[u8] = b"e3d-model-tessellation/v1\0";
static TEMP_MESH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 环境变量名：`0` / `false` 关闭进程内已验网格文件元数据轻检短路径，退回每次全量读盘校验。
pub const MESH_VERIFY_CACHE_ENV: &str = "AIOS_MESH_VERIFY_CACHE";
const DEFAULT_VERIFIED_MESH_CACHE_LIMIT: usize = 32_768;
/// 防止同一文件系统时间戳刻度内原地等长覆写漏检（racy-clean 保护窗）。
const RACY_CLEAN_WINDOW: Duration = Duration::from_millis(100);

/// 只保存已过 [`RACY_CLEAN_WINDOW`] 的干净元数据戳，避免未过窗的 racy 写入污染缓存或挤占有效条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VerifiedFileStamp {
    len: u64,
    modified: SystemTime,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct VerifiedMeshCacheStats {
    pub enabled: bool,
    pub entries: usize,
    pub max_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub invalidated: u64,
    pub evicted: u64,
}

struct VerifiedMeshFileCache {
    entries: DashMap<PathBuf, VerifiedFileStamp>,
    approx_entries: AtomicIsize,
    hits: AtomicU64,
    misses: AtomicU64,
    invalidated: AtomicU64,
    evicted: AtomicU64,
}

impl VerifiedMeshFileCache {
    fn new() -> Self {
        Self {
            entries: DashMap::new(),
            approx_entries: AtomicIsize::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            invalidated: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    fn clean_stamp_for(path: &Path, now: SystemTime) -> Option<VerifiedFileStamp> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        let age = now.duration_since(modified).ok()?;
        if age < RACY_CLEAN_WINDOW {
            return None;
        }
        Some(VerifiedFileStamp {
            len: meta.len(),
            modified,
        })
    }

    fn try_clean_hit(&self, path: &Path, enabled: bool) -> bool {
        if !enabled {
            return false;
        }
        let cached = match self.entries.get(path) {
            Some(entry) => *entry,
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return false;
            }
        };
        let matches = std::fs::metadata(path).ok().is_some_and(|meta| {
            meta.len() == cached.len && meta.modified().ok() == Some(cached.modified)
        });
        if matches {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        self.invalidate_path(path);
        false
    }

    fn record_verified(&self, path: &Path, enabled: bool, max_entries: usize, now: SystemTime) {
        if !enabled || max_entries == 0 {
            return;
        }
        let Some(stamp) = Self::clean_stamp_for(path, now) else {
            if self.entries.contains_key(path) {
                self.invalidate_path(path);
            }
            return;
        };
        if let Some(mut existing) = self.entries.get_mut(path) {
            *existing = stamp;
            return;
        }
        if self.approx_entries.load(Ordering::Relaxed) >= max_entries as isize {
            let actual = self.entries.len();
            self.approx_entries.store(actual as isize, Ordering::Relaxed);
            if actual >= max_entries {
                let drop_count = (max_entries / 8).max(1);
                let victims: Vec<PathBuf> = self
                    .entries
                    .iter()
                    .take(drop_count)
                    .map(|entry| entry.key().clone())
                    .collect();
                let mut removed = 0usize;
                for victim in victims {
                    if self.entries.remove(&victim).is_some() {
                        removed += 1;
                    }
                }
                if removed > 0 {
                    self.approx_entries
                        .fetch_sub(removed as isize, Ordering::Relaxed);
                    self.evicted.fetch_add(removed as u64, Ordering::Relaxed);
                }
            }
        }
        if self.entries.insert(path.to_path_buf(), stamp).is_none() {
            self.approx_entries.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn invalidate_path(&self, path: &Path) {
        if self.entries.remove(path).is_some() {
            self.approx_entries.fetch_sub(1, Ordering::Relaxed);
            self.invalidated.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn clear(&self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        self.approx_entries.store(0, Ordering::Relaxed);
        if count > 0 {
            self.invalidated.fetch_add(count as u64, Ordering::Relaxed);
        }
        count
    }

    fn stats(&self, enabled: bool, max_entries: usize) -> VerifiedMeshCacheStats {
        VerifiedMeshCacheStats {
            enabled,
            entries: self.entries.len(),
            max_entries,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            invalidated: self.invalidated.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
        }
    }
}

fn mesh_verify_cache_enabled_from(raw: Option<&str>) -> bool {
    match raw.map(str::trim).filter(|raw| !raw.is_empty()) {
        Some(val) if val == "0" || val.eq_ignore_ascii_case("false") || val.eq_ignore_ascii_case("off") || val.eq_ignore_ascii_case("no") => false,
        _ => true,
    }
}

fn mesh_verify_cache_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        mesh_verify_cache_enabled_from(std::env::var(MESH_VERIFY_CACHE_ENV).ok().as_deref())
    })
}

fn verified_mesh_cache() -> &'static VerifiedMeshFileCache {
    static CACHE: OnceLock<VerifiedMeshFileCache> = OnceLock::new();
    CACHE.get_or_init(VerifiedMeshFileCache::new)
}

pub fn invalidate_verified_mesh_path(path: &Path) {
    verified_mesh_cache().invalidate_path(path);
}

pub fn invalidate_verified_mesh_cache() -> usize {
    verified_mesh_cache().clear()
}

pub fn verified_mesh_cache_stats() -> VerifiedMeshCacheStats {
    verified_mesh_cache().stats(mesh_verify_cache_enabled(), DEFAULT_VERIFIED_MESH_CACHE_LIMIT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshWrite {
    Written,
    Reused,
    /// 盘上已有同名文件，但读不出或与这份网格不符，已原子重写（ADR-087 D3）。
    Repaired,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct E3dPersistReport {
    #[serde(skip)]
    pub(crate) catalogue: crate::model::types::CatalogueEvidence,
    pub generation_report: serde_json::Value,
    pub upserted: usize,
    pub removed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub shared_instances: usize,
    pub baked_instances: usize,
    pub unique_meshes: usize,
    pub mesh_reused: usize,
    pub mesh_written: usize,
    /// 盘上内容与身份不符、本次原子重写了的 mesh 数；每一个都另有一行 warn 点名。
    pub mesh_repaired: usize,
    /// 显示用粗网格（`mesh_lod1`，`AIOS_MESH_LOD1`）的账：新写 / 盘上已有 / 不值得（含此前判过的）/
    pub lod1_written: usize,
    pub lod1_reused: usize,
    pub lod1_skipped: usize,
    pub lod1_unmatched: usize,
    pub lod1_failed: usize,
    #[serde(skip)]
    pub(crate) mesh_ids: std::collections::BTreeSet<String>,
    /// 本次生成读的是哪一版设计文件（一次调用一个 dbnum、一个会话）。读透写行时钉的
    /// 就是它——写透与生成必须看同一版文件。
    pub source_sesno: Option<u32>,
    /// 这一跑被两道门（共轴 / 通径）或缺件判**不画**的隐式管身，点名一行；没有就 `None`。
    /// 它不是失败：E3D 自己在同一份数据上也不画（2026-09-18 原生 RVM 对拍）。但少一根管
    /// 这一行就是给日志与任务回执用的线索，来源是 e3d-model 的
    pub tubes_not_drawn: Option<String>,
    /// 失败根的稳定身份与原因。`failed` 保留历史的元素/根计数，这一格让上层只扣真正失败的根，
    #[serde(skip)]
    pub failed_roots: Vec<(RefNo, String)>,
    /// **部分发布**的根：有元素没算出来，但这个根此前什么都没发布过，所以能画的那些照发。
    #[serde(skip)]
    pub partial_roots: Vec<(RefNo, String)>,
    /// 每个**新生成**（非缓存命中）的根：e3d-model DFS 访问到的子树元素名单
    /// （`GenerationOutcome::visited`）。生成服务只报名单、不写库（ADR-057）；把它们写透进
    #[serde(skip)]
    pub visited_by_root: std::collections::HashMap<RefNo, Vec<RefNo>>,
}

impl E3dPersistReport {
    /// 把一根的粗网格账并进来。`known_skipped`（此前判过不值得）与 `skipped`（这次判的）对报表
    pub(crate) fn note_lod1(&mut self, bake: crate::model::types::Lod1Bake) {
        self.lod1_written += bake.written;
        self.lod1_reused += bake.reused;
        self.lod1_skipped += bake.skipped + bake.known_skipped;
        self.lod1_unmatched += bake.unmatched;
        self.lod1_failed += bake.failed;
    }
}

/// 网格键（`geo_hash`）的合法字符集：内容寻址键只由数字、字母与下划线组成，长度有上限。
/// 这道门同时挡目录穿越——键要用来拼 `.mesh` 路径，只放行这一个字符集，`..`、`/`、`\`
pub fn is_valid_mesh_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn baked_mesh_id(mesh: &PlantMesh) -> String {
    let mut hash = Sha256::new();
    hash.update(BAKED_MESH_DOMAIN);
    hash.update(TESSELLATION_POLICY_VERSION);
    update_mesh_digest(&mut hash, mesh);
    format!("e3d_baked_v2_{}", hex::encode(hash.finalize()))
}

pub fn canonical_mesh_id(key: PrimitiveMeshKey, mesh: &PlantMesh) -> String {
    let mut hash = Sha256::new();
    hash.update(b"e3d-model/primitive-inst-geo/v1\0");
    hash.update(serde_json::to_vec(&key).expect("PrimitiveMeshKey JSON"));
    update_mesh_digest(&mut hash, mesh);
    let bytes: [u8; 8] = hash.finalize()[..8].try_into().expect("sha256 prefix");
    u64::from_be_bytes(bytes).max(1).to_string()
}

/// 一件几何在库里的记录 id：真实元素用它自己的 refno，运行时派生的隐式管身没有 refno，
pub fn geometry_record_id(geometry_id: &GeometryId, source_refno: RefNo) -> String {
    match geometry_id {
        GeometryId::Element { .. } => format!("{}_{}", source_refno.word0, source_refno.word1),
        GeometryId::ImpliedTube { .. } => hex::encode(Sha256::digest(
            serde_json::to_vec(geometry_id).expect("GeometryId JSON"),
        )),
    }
}

pub fn ensure_mesh_file(path: &Path, mesh: &PlantMesh) -> anyhow::Result<MeshWrite> {
    let cache = verified_mesh_cache();
    let cache_enabled = mesh_verify_cache_enabled();
    if cache.try_clean_hit(path, cache_enabled) {
        return Ok(MeshWrite::Reused);
    }
    if path.exists() {
        let _probe = crate::bench_probe::span("mesh.verify_existing");
        return match verify_mesh_file(path, mesh) {
            Ok(()) => {
                cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                Ok(MeshWrite::Reused)
            }
            Err(mismatch) => {
                cache.invalidate_path(path);
                let outcome = repair_mesh_file(path, mesh, &mismatch)?;
                cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                Ok(outcome)
            }
        };
    }

    let parent = path.parent().context("mesh 路径没有父目录")?;
    // The directory almost always exists, and every request on the directory itself (create_dir_all,
    // even a stat) queues behind the creates and renames other workers are doing in it. Only touch it
    // when staging failed and the directory turns out to be missing.
    let temp = match stage_mesh_file(parent, path, mesh) {
        Ok(temp) => temp,
        Err(_) if !parent.is_dir() => {
            std::fs::create_dir_all(parent)?;
            stage_mesh_file(parent, path, mesh)?
        }
        Err(error) => return Err(error),
    };
    let _publish_probe = crate::bench_probe::span("mesh.publish");
    match publish_staged_file(&temp, path) {
        Ok(published) => {
            if published == Published::Linked {
                std::fs::remove_file(&temp)?;
            }
            // POSIX 下文件 fsync 不带上它的目录项：不刷目录，掉电后可能只剩一个
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
            Ok(MeshWrite::Written)
        }
        Err(error) if path.exists() => {
            let _ = std::fs::remove_file(&temp);
            match verify_mesh_file(path, mesh) {
                Ok(()) => {
                    cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                    Ok(MeshWrite::Reused)
                }
                Err(mismatch) => {
                    cache.invalidate_path(path);
                    let outcome = repair_mesh_file(
                        path,
                        mesh,
                        &mismatch.context(format!("并发写入胜者校验失败: {error}")),
                    )?;
                    cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                    Ok(outcome)
                }
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error).with_context(|| format!("发布 {}", path.display()))
        }
    }
}

/// 写 `.mesh` 的后台线程数。共享的 `meshes` 目录锁让 16 路并发写把总耗时放大 9 倍；同一目录 19,071 个
/// 5 KB 文件（创建 + 写 + fsync + 不覆盖改名）实测 1 / 2 / 4 / 8 路墙钟 12.3 / 7.9 / 6.4 / 6.4 s——4 路到顶。
const MESH_WRITER_THREADS: usize = 4;

/// 交给写盘池的一份 `.mesh`：[`await_mesh_tickets`] 等到它可以被引用了才放行——盘上已有的，等写盘池
/// 校验（或修复）完；盘上没有的新网格，等它进了 [`mesh_journal`](crate::model::mesh_journal) 的组提交，
/// 并且写盘池已把单文件刷盘、发布到正式名。放行之后，库里引用的 id 在盘上一定有 `{id}.mesh`。
/// 同一路径同一时刻只有一个写盘任务；后到的票据共享它的结果，领头的报实况，跟随的报 `Reused`。
pub struct MeshTicket {
    completion: Arc<MeshCompletion>,
    leader: bool,
    journaled: Option<Journaled>,
}

/// 一份新网格在日志里的位置。
#[derive(Clone)]
struct Journaled {
    journal: Arc<crate::model::mesh_journal::MeshJournal>,
    seq: u64,
}

impl MeshTicket {
    pub(crate) fn resolved(write: MeshWrite) -> Self {
        let completion = MeshCompletion::default();
        completion.finish(Ok(write));
        Self {
            completion: Arc::new(completion),
            leader: true,
            journaled: None,
        }
    }

    fn wait(&self) -> anyhow::Result<MeshWrite> {
        if let Some(Journaled { journal, seq }) = &self.journaled {
            journal.wait_durable(*seq)?;
        }
        // 直接读目录的使用方（plant-ui 桌面端）没有 `pending_mesh` 兜底：库里一旦引用了这个 id，
        // 盘上必须已经有 `{id}.mesh`，所以放行前也要等单文件发布。
        match self.completion.wait() {
            Ok(write) if self.leader => Ok(write),
            Ok(_) => Ok(MeshWrite::Reused),
            Err(error) => Err(anyhow::anyhow!("{error}")),
        }
    }
}

#[derive(Default)]
struct MeshCompletion {
    result: std::sync::Mutex<Option<Result<MeshWrite, Arc<str>>>>,
    ready: std::sync::Condvar,
}

impl MeshCompletion {
    fn finish(&self, result: Result<MeshWrite, Arc<str>>) {
        *self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        self.ready.notify_all();
    }

    fn wait(&self) -> Result<MeshWrite, Arc<str>> {
        let mut slot = self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while slot.is_none() {
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        slot.clone().expect("checked above")
    }
}

struct MeshJob {
    path: PathBuf,
    mesh: Arc<PlantMesh>,
    completion: Arc<MeshCompletion>,
    journaled: Option<Journaled>,
}

/// 在途的一次写：网格本身也挂着，单文件发布前进程内的读取方从这里取。
struct InFlight {
    completion: Arc<MeshCompletion>,
    mesh: Arc<PlantMesh>,
    journaled: Option<Journaled>,
}

fn mesh_writes_in_flight() -> &'static DashMap<PathBuf, InFlight> {
    static IN_FLIGHT: OnceLock<DashMap<PathBuf, InFlight>> = OnceLock::new();
    IN_FLIGHT.get_or_init(DashMap::new)
}

/// 已经放行（可能已被提交引用）、单文件还没发布的网格。读 `{id}.mesh` 遇到 `NotFound` 的进程内读取方
/// 拿它兜底；发布之后就从这里消失，再读盘一定读得到。
pub fn pending_mesh(path: &Path) -> Option<Arc<PlantMesh>> {
    mesh_writes_in_flight().get(path).map(|entry| entry.mesh.clone())
}

/// 读一份 `.mesh` 的原始字节：盘上没有就取在途的那份现场序列化（与写盘池将要写下的字节相同）。
pub fn read_mesh_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match pending_mesh(path) {
            Some(mesh) => Ok(mesh.ser_to_bytes()),
            // 查表前一刻刚发布完。
            None => std::fs::read(path),
        },
        other => other,
    }
}

/// 等到此刻在途的每一份写都把单文件发布了。票据放行前已经各自等过，流程收尾的这一次通常没有可等的，
/// 只兜住没经票据就派发的写。
pub(crate) fn drain_mesh_writes() -> anyhow::Result<()> {
    let _probe = crate::bench_probe::span("mesh.drain");
    let pending: Vec<_> = mesh_writes_in_flight()
        .iter()
        .map(|entry| entry.completion.clone())
        .collect();
    let failures: Vec<_> = pending
        .iter()
        .filter_map(|completion| completion.wait().err())
        .collect();
    match failures.first() {
        None => Ok(()),
        Some(first) => anyhow::bail!(
            "{} 份网格单文件没写成（日志段留着，下次打开目录时重放）；首个: {first}",
            failures.len()
        ),
    }
}

fn mesh_writer_pool() -> &'static std::sync::mpsc::Sender<MeshJob> {
    static POOL: OnceLock<std::sync::mpsc::Sender<MeshJob>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<MeshJob>();
        let receiver = Arc::new(std::sync::Mutex::new(receiver));
        for index in 0..MESH_WRITER_THREADS {
            let receiver = receiver.clone();
            std::thread::Builder::new()
                .name(format!("mesh-writer-{index}"))
                .spawn(move || loop {
                    let job = receiver
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                    match job {
                        Ok(job) => run_mesh_job(job),
                        Err(_) => return,
                    }
                })
                .expect("spawn mesh writer thread");
        }
        sender
    })
}

fn run_mesh_job(job: MeshJob) {
    let MeshJob {
        path,
        mesh,
        completion,
        journaled,
    } = job;
    // 一次 panic 不许让等着这张票的根永远挂住，也不许带走写盘线程。
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ensure_mesh_file(&path, &mesh)
    }))
    .unwrap_or_else(|_| Err(anyhow::anyhow!("写盘线程 panic")))
    .map_err(|error| Arc::<str>::from(format!("写 {}: {error:#}", path.display())));
    if journaled.is_some()
        && let Err(error) = &outcome
    {
        // 票据早已凭日志放行，这里没人在等：点名，段留给重放，收尾的 drain 会报出来。
        log::error!("[mesh] 已入日志的网格单文件没写成: {error}");
    }
    // `ensure_mesh_file` 成功返回时单文件已经刷盘、发布：先报回日志（段可能就此删掉），等 drain 的人
    // 醒来时看到的就是收拾干净的目录。
    if let Some(Journaled { journal, .. }) = journaled {
        journal.materialized(outcome.is_ok());
    }
    // 先给结果再撤登记：撤之前到的跟随者拿到这份结果，撤之后到的走缓存或重新校验盘上文件。
    completion.finish(outcome);
    mesh_writes_in_flight().remove(&path);
}

/// 把 [`ensure_mesh_file`] 挪出烘焙线程：已验缓存干净命中就地给一张 `Reused` 票，否则按路径并进
/// 在途的同一次写，或交给写盘池。盘上还没有的新网格同时追加进日志，票据凭日志的组提交放行。
/// 引用这份网格的任何提交之前都必须经 [`await_mesh_tickets`]。
pub(crate) fn enqueue_mesh_file(path: PathBuf, mesh: Arc<PlantMesh>) -> MeshTicket {
    if verified_mesh_cache().try_clean_hit(&path, mesh_verify_cache_enabled()) {
        return MeshTicket::resolved(MeshWrite::Reused);
    }
    let mut leader = false;
    let (completion, journaled) = {
        let entry = mesh_writes_in_flight().entry(path.clone()).or_insert_with(|| {
            leader = true;
            InFlight {
                completion: Arc::new(MeshCompletion::default()),
                journaled: journal_new_mesh(&path, &mesh),
                mesh: mesh.clone(),
            }
        });
        (entry.completion.clone(), entry.journaled.clone())
    };
    if leader {
        let job = MeshJob {
            path,
            mesh,
            completion: completion.clone(),
            journaled: journaled.clone(),
        };
        if let Err(unsent) = mesh_writer_pool().send(job) {
            run_mesh_job(unsent.0);
        }
    }
    MeshTicket {
        completion,
        leader,
        journaled,
    }
}

/// 盘上已有同名文件的（热跑、别的进程写过）不进日志：它要的是校验或修复，票据等写盘池的实况。
/// “已有”查日志打开时的目录快照，不在烘焙线程上 stat（见 `MeshJournal::listed`）。
fn journal_new_mesh(path: &Path, mesh: &PlantMesh) -> Option<Journaled> {
    let (parent, name) = (path.parent()?, path.file_name()?.to_str()?);
    let journal = crate::model::mesh_journal::journal_for(parent);
    if journal.was_listed(name) {
        return None;
    }
    let _probe = crate::bench_probe::span("mesh.journal_append");
    let seq = journal.append(name, &mesh.ser_to_bytes());
    Some(Journaled { journal, seq })
}

/// 等票据全部落定：每份网格的单文件都已在盘上（校验过，或新写、刷盘并发布），可以被提交引用。
/// 任何一张失败就是整批失败。
pub(crate) fn await_mesh_tickets<'a>(
    tickets: impl IntoIterator<Item = &'a MeshTicket>,
) -> anyhow::Result<Vec<MeshWrite>> {
    let _probe = crate::bench_probe::span("mesh.await_durable");
    tickets.into_iter().map(MeshTicket::wait).collect()
}

/// 把一个写好、刷过盘的临时文件发布成**同目录下**的正式名。目标已经存在就失败，不顶掉并发的胜者；
///   文件、每个都刷盘：硬链接每个文件 0.93 ms，与单线程一样快；不覆盖的改名 0.39 ms。AMS 7997 整库初始化里
fn publish_staged_file(temp: &Path, path: &Path) -> std::io::Result<Published> {
    #[cfg(windows)]
    match rename_without_replacing(temp, path) {
        Ok(()) => return Ok(Published::Renamed),
        Err(error) if path.exists() => return Err(error),
        Err(error) => log::debug!(
            "[mesh] 不覆盖的改名没成，退回硬链接发布 {}: {error}",
            path.display()
        ),
    }
    // 同目录硬链接把一个已经关闭、内容完整的文件原子地挂到正式名上，不替换已有目标；
    std::fs::hard_link(temp, path)?;
    Ok(Published::Linked)
}

/// [`publish_staged_file`] 是用哪种办法把临时文件挂到正式名上的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Published {
    /// 改名：临时名已经不在了。
    Renamed,
    /// 硬链接：临时名还在，调用方接着删。
    Linked,
}

/// 不覆盖的改名：`MoveFileExW` 不带 `MOVEFILE_REPLACE_EXISTING`，目标已存在时以 `ERROR_ALREADY_EXISTS` 失败。
#[cfg(windows)]
fn rename_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    /// 原生调用不像标准库那样替长路径补 `\\?\` 前缀，接近 `MAX_PATH` 的要自己补。
    fn wide(path: &Path) -> std::io::Result<Vec<u16>> {
        let absolute = std::path::absolute(path)?;
        let text = absolute.as_os_str();
        let mut wide = Vec::with_capacity(text.len() + 8);
        if text.len() >= 240 && !text.to_string_lossy().starts_with(r"\\") {
            wide.extend(r"\\?\".encode_utf16());
        }
        wide.extend(text.encode_wide());
        wide.push(0);
        Ok(wide)
    }
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: 两个指针各指向一段以 NUL 结尾、在这次调用期间一直活着的 UTF-16 缓冲区；flags = 0。
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// 在目标同目录写一份校验过、刷过盘的临时文件，返回它的路径。
fn stage_mesh_file(parent: &Path, path: &Path, mesh: &PlantMesh) -> anyhow::Result<std::path::PathBuf> {
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("mesh"),
        std::process::id(),
        TEMP_MESH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    // Serialize once, check the archive round-trips bit-exactly in memory, then create, write and
    // fsync through one handle (was: write, reopen to read back, reopen to sync).
    let staged = (|| -> anyhow::Result<()> {
        let bytes = mesh.ser_to_bytes();
        {
            let _probe = crate::bench_probe::span("mesh.stage_verify");
            let decoded = PlantMesh::des_from_bytes(&bytes)?;
            ensure_mesh_bits_equal(&decoded, mesh)
                .with_context(|| format!("{} 序列化回读不一致", temp.display()))?;
        }
        let mut file = {
            let _probe = crate::bench_probe::span("mesh.stage_write");
            let mut file = std::fs::File::create(&temp)?;
            std::io::Write::write_all(&mut file, &bytes)?;
            file
        };
        // 不落盘等于没写：发布队列的 Result 帧 fsync 过、引用着这个文件。
        let _probe = crate::bench_probe::span("mesh.stage_sync");
        file.sync_all().with_context(|| format!("落盘 {}", temp.display()))?;
        Ok(())
    })();
    if let Err(error) = staged {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

/// 盘上的同名文件读不出、或与这份网格逐位不符：原子重写（ADR-087 D3）。
/// 名字就是内容摘要，这个名字下只可能该是这一份内容，所以覆盖永远安全——别的引用者指着同一个
fn repair_mesh_file(path: &Path, mesh: &PlantMesh, mismatch: &anyhow::Error) -> anyhow::Result<MeshWrite> {
    // 一份共享网格常被同一批里的许多元素同时烘焙：进程内的重写排成一队，后到的先复核，
    static REPAIRS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = REPAIRS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if verify_mesh_file(path, mesh).is_ok() {
        return Ok(MeshWrite::Reused);
    }
    log::warn!("[mesh] {} 与它的身份不符，原子重写: {mismatch:#}", path.display());
    let parent = path.parent().context("mesh 路径没有父目录")?;
    let temp = stage_mesh_file(parent, path, mesh)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        // 另一个进程抢先把它修好了。
        if verify_mesh_file(path, mesh).is_ok() {
            return Ok(MeshWrite::Reused);
        }
        return Err(error)
            .with_context(|| format!("重写 {}（原文件: {mismatch:#}）", path.display()));
    }
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    verify_mesh_file(path, mesh).with_context(|| format!("{} 重写后校验失败", path.display()))?;
    Ok(MeshWrite::Repaired)
}

fn update_mesh_digest(hash: &mut Sha256, mesh: &PlantMesh) {
    hash.update((mesh.vertices.len() as u64).to_le_bytes());
    for vertex in &mesh.vertices {
        for value in vertex.to_array() {
            hash.update(value.to_le_bytes());
        }
    }
    hash.update((mesh.normals.len() as u64).to_le_bytes());
    for normal in &mesh.normals {
        for value in normal.to_array() {
            hash.update(value.to_le_bytes());
        }
    }
    hash.update((mesh.indices.len() as u64).to_le_bytes());
    for index in &mesh.indices {
        hash.update(index.to_le_bytes());
    }
}

/// 读回一份落盘的 mesh。老的 rkyv 读取器在某些截断输入上会 panic：损坏的缓存文件是普通的
pub(crate) fn read_mesh_file(path: &Path) -> anyhow::Result<PlantMesh> {
    // 在途的那份就是要写下的内容，单文件可能还没发布。
    if let Some(mesh) = pending_mesh(path) {
        return Ok((*mesh).clone());
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))?
    .with_context(|| format!("read mesh {}", path.display()))
}

/// 把落盘的 mesh 拿回它自己的内容 id 上对一遍：`e3d_baked_v2_<sha256>` 的那一档，id
pub fn verify_content_addressed_mesh(path: &Path, mesh_id: &str) -> anyhow::Result<()> {
    let Some(expected) = mesh_id.strip_prefix("e3d_baked_v2_") else {
        return Ok(());
    };
    let mesh = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))??;
    let actual = baked_mesh_id(&mesh);
    if actual.strip_prefix("e3d_baked_v2_") != Some(expected) {
        bail!("{} 的内容摘要与它的 id 不符（算出来是 {actual}）", path.display());
    }
    Ok(())
}

fn verify_mesh_file(path: &Path, expected: &PlantMesh) -> anyhow::Result<()> {
    // The legacy rkyv reader panics on some truncated inputs. A damaged cache
    let actual = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PlantMesh::des_mesh_file(&path)
    }))
    .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))??;
    ensure_mesh_bits_equal(&actual, expected)
        .with_context(|| format!("{} 内容 ID 对应文件", path.display()))
}

fn ensure_mesh_bits_equal(actual: &PlantMesh, expected: &PlantMesh) -> anyhow::Result<()> {
    if !vec3_buffers_bit_equal(&actual.vertices, &expected.vertices)
        || !vec3_buffers_bit_equal(&actual.normals, &expected.normals)
        || actual.indices != expected.indices
    {
        bail!("vertices/normals/indices 不一致");
    }
    Ok(())
}

fn vec3_buffers_bit_equal(actual: &[glam::Vec3], expected: &[glam::Vec3]) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(left, right)| {
            left.to_array().map(f32::to_bits) == right.to_array().map(f32::to_bits)
        })
}

const BAKED_LINES_DOMAIN: &[u8] = b"e3d-model/baked-lines/v1\0";
const LINES_FILE_MAGIC: &[u8; 4] = b"E3DL";
const LINES_FILE_VERSION: u16 = 1;
const LINES_HEADER_BYTES: usize = 16;

pub use crate::model::types::LineKind;

/// 线框二进制文件内容寻址键：覆盖独立域标签、`LineKind` 与全部端点浮点位模式。
pub fn baked_lines_id(kind: LineKind, points: &[f32]) -> String {
    let mut hash = Sha256::new();
    hash.update(BAKED_LINES_DOMAIN);
    hash.update([kind.code()]);
    hash.update((points.len() as u64).to_le_bytes());
    for value in points {
        hash.update(value.to_bits().to_le_bytes());
    }
    format!("e3d_lines_v1_{}", hex::encode(hash.finalize()))
}

/// 编码 `.lines` 二进制内容：16 字节定长头（`E3DL` + v1 + kind + segment_count + reserved）+ `segment_count * 6` 小端 `f32`。
pub fn encode_lines_bytes(kind: LineKind, points: &[f32]) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(points.len() % 6 == 0, "线段端点浮点长度 {} 不是 6 的倍数", points.len());
    let segment_count = u32::try_from(points.len() / 6).context("线段数超出 u32 上限")?;
    let mut bytes = Vec::with_capacity(LINES_HEADER_BYTES + points.len() * 4);
    bytes.extend_from_slice(LINES_FILE_MAGIC);
    bytes.extend_from_slice(&LINES_FILE_VERSION.to_le_bytes());
    bytes.push(kind.code());
    bytes.push(0);
    bytes.extend_from_slice(&segment_count.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for value in points {
        bytes.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    Ok(bytes)
}

/// 解码 `.lines` 二进制内容，严格校验魔数、版本、分类码与字节长度。
pub fn decode_lines_bytes(bytes: &[u8]) -> anyhow::Result<(LineKind, Vec<f32>)> {
    if bytes.len() < LINES_HEADER_BYTES {
        bail!("lines 文件头不完整（仅 {} 字节）", bytes.len());
    }
    if &bytes[0..4] != LINES_FILE_MAGIC {
        bail!("lines 文件魔数非法");
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != LINES_FILE_VERSION {
        bail!("不支持的 lines 文件版本 {version}");
    }
    let kind = LineKind::from_code(bytes[6])
        .ok_or_else(|| anyhow::anyhow!("lines 文件 LineKind 码 {} 非法", bytes[6]))?;
    let segment_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let expected_payload = segment_count.checked_mul(24).context("lines 线段数溢出")?;
    let expected_len = LINES_HEADER_BYTES.checked_add(expected_payload).context("lines 文件长度溢出")?;
    if bytes.len() != expected_len {
        bail!("lines 文件字节数不符：实际 {}，期望 {}（{} 段）", bytes.len(), expected_len, segment_count);
    }
    let mut points = Vec::with_capacity(segment_count * 6);
    for chunk in bytes[LINES_HEADER_BYTES..].chunks_exact(4) {
        points.push(f32::from_bits(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3],])));
    }
    Ok((kind, points))
}

pub fn read_lines_file(path: &Path) -> anyhow::Result<(LineKind, Vec<f32>)> {
    let bytes = std::fs::read(path).with_context(|| format!("read lines {}", path.display()))?;
    decode_lines_bytes(&bytes).with_context(|| format!("decode lines {}", path.display()))
}

pub fn verify_content_addressed_lines(path: &Path, line_id: &str) -> anyhow::Result<()> {
    let Some(expected) = line_id.strip_prefix("e3d_lines_v1_") else {
        bail!("非法内容寻址 line_id: {line_id}");
    };
    let (kind, points) = read_lines_file(path)?;
    let actual = baked_lines_id(kind, &points);
    if actual.strip_prefix("e3d_lines_v1_") != Some(expected) {
        bail!("{} 的内容摘要与它的 id 不符（算出来是 {actual}）", path.display());
    }
    Ok(())
}

/// 原子写-校-修 `<meshes_dir>/<line_id>.lines`，与 [`ensure_mesh_file`] 同一条并发与损坏自愈纪律。
pub fn ensure_lines_file(path: &Path, kind: LineKind, points: &[f32]) -> anyhow::Result<MeshWrite> {
    let expected_bytes = encode_lines_bytes(kind, points)?;
    let cache = verified_mesh_cache();
    let cache_enabled = mesh_verify_cache_enabled();
    if cache.try_clean_hit(path, cache_enabled) {
        return Ok(MeshWrite::Reused);
    }
    if path.exists() {
        return match verify_lines_file(path, &expected_bytes) {
            Ok(()) => {
                cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                Ok(MeshWrite::Reused)
            }
            Err(mismatch) => {
                cache.invalidate_path(path);
                let outcome = repair_lines_file(path, &expected_bytes, &mismatch)?;
                cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                Ok(outcome)
            }
        };
    }
    let parent = path.parent().context("lines 路径没有父目录")?;
    std::fs::create_dir_all(parent)?;
    let temp = stage_lines_file(parent, path, &expected_bytes)?;
    match publish_staged_file(&temp, path) {
        Ok(published) => {
            if published == Published::Linked {
                std::fs::remove_file(&temp)?;
            }
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
            Ok(MeshWrite::Written)
        }
        Err(error) if path.exists() => {
            let _ = std::fs::remove_file(&temp);
            match verify_lines_file(path, &expected_bytes) {
                Ok(()) => {
                    cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                    Ok(MeshWrite::Reused)
                }
                Err(mismatch) => {
                    cache.invalidate_path(path);
                    let outcome = repair_lines_file(
                        path,
                        &expected_bytes,
                        &mismatch.context(format!("并发写入胜者校验失败: {error}")),
                    )?;
                    cache.record_verified(path, cache_enabled, DEFAULT_VERIFIED_MESH_CACHE_LIMIT, SystemTime::now());
                    Ok(outcome)
                }
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error).with_context(|| format!("发布 {}", path.display()))
        }
    }
}

fn verify_lines_file(path: &Path, expected_bytes: &[u8]) -> anyhow::Result<()> {
    let actual = std::fs::read(path).with_context(|| format!("read lines {}", path.display()))?;
    if actual != expected_bytes {
        bail!("{} 内容字节与内容寻址载荷不一致", path.display());
    }
    Ok(())
}

fn stage_lines_file(parent: &Path, path: &Path, bytes: &[u8]) -> anyhow::Result<std::path::PathBuf> {
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("lines"),
        std::process::id(),
        TEMP_MESH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write_res = (|| -> anyhow::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()
            .with_context(|| format!("落盘 {}", temp.display()))?;
        verify_lines_file(&temp, bytes)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

fn repair_lines_file(path: &Path, expected_bytes: &[u8], mismatch: &anyhow::Error) -> anyhow::Result<MeshWrite> {
    static LINE_REPAIRS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = LINE_REPAIRS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if verify_lines_file(path, expected_bytes).is_ok() {
        return Ok(MeshWrite::Reused);
    }
    log::warn!("[lines] {} 与它的身份不符，原子重写: {mismatch:#}", path.display());
    let parent = path.parent().context("lines 路径没有父目录")?;
    let temp = stage_lines_file(parent, path, expected_bytes)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        if verify_lines_file(path, expected_bytes).is_ok() {
            return Ok(MeshWrite::Reused);
        }
        return Err(error)
            .with_context(|| format!("重写 {}（原文件: {mismatch:#}）", path.display()));
    }
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    verify_lines_file(path, expected_bytes)
        .with_context(|| format!("{} 重写后校验失败", path.display()))?;
    Ok(MeshWrite::Repaired)
}

pub const CANONICAL_MESH_CACHE_LIMIT_ENV: &str = "AIOS_CANONICAL_MESH_CACHE_LIMIT";
const DEFAULT_CANONICAL_MESH_CACHE_LIMIT: usize = 4_096;

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct CanonicalMeshCacheStats {
    pub entries: usize,
    pub max_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub evicted: u64,
}

/// 规范图元的 `PlantMesh` 与 mesh_id 缓存，键只有 [`PrimitiveMeshKey`]。
///
/// 不变量：`canonical_primitive_mesh(key)` 只依赖 `key`，细分容差 `RES_TOL_MM` 是编译期常量，
/// 所以同一个键在进程内总是得到同一份网格和 mesh_id。以后细分结果若受运行时选项影响，
/// 必须把该选项并进缓存键，否则会把旧选项下的网格当作新选项的结果发布。
struct CanonicalPlantMeshCache {
    entries: DashMap<PrimitiveMeshKey, (Arc<PlantMesh>, String)>,
    approx_entries: AtomicIsize,
    hits: AtomicU64,
    misses: AtomicU64,
    evicted: AtomicU64,
}

impl CanonicalPlantMeshCache {
    fn new() -> Self {
        Self {
            entries: DashMap::new(),
            approx_entries: AtomicIsize::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    fn get_or_build(
        &self,
        key: PrimitiveMeshKey,
        max_entries: usize,
    ) -> anyhow::Result<(Arc<PlantMesh>, String)> {
        if max_entries == 0 {
            let canonical = canonical_primitive_mesh(key)?;
            let mesh = aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(&*canonical);
            let mesh_id = canonical_mesh_id(key, &mesh);
            return Ok((Arc::new(mesh), mesh_id));
        }
        if let Some(hit) = self.entries.get(&key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok((Arc::clone(&hit.0), hit.1.clone()));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let canonical = canonical_primitive_mesh(key)?;
        let mesh = Arc::new(aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(
            &*canonical,
        ));
        let mesh_id = canonical_mesh_id(key, &mesh);
        if self.approx_entries.load(Ordering::Relaxed) >= max_entries as isize
            && !self.entries.contains_key(&key)
        {
            let actual = self.entries.len();
            self.approx_entries.store(actual as isize, Ordering::Relaxed);
            if actual >= max_entries {
                let drop_count = (max_entries / 8).max(1);
                let victims: Vec<PrimitiveMeshKey> = self
                    .entries
                    .iter()
                    .take(drop_count)
                    .map(|entry| *entry.key())
                    .collect();
                let mut removed = 0usize;
                for victim in victims {
                    if self.entries.remove(&victim).is_some() {
                        removed += 1;
                    }
                }
                if removed > 0 {
                    self.approx_entries
                        .fetch_sub(removed as isize, Ordering::Relaxed);
                    self.evicted.fetch_add(removed as u64, Ordering::Relaxed);
                }
            }
        }
        if self
            .entries
            .insert(key, (Arc::clone(&mesh), mesh_id.clone()))
            .is_none()
        {
            self.approx_entries.fetch_add(1, Ordering::Relaxed);
        }
        Ok((mesh, mesh_id))
    }

    fn forget_all(&self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        self.approx_entries.store(0, Ordering::Relaxed);
        count
    }

    fn stats(&self, max_entries: usize) -> CanonicalMeshCacheStats {
        CanonicalMeshCacheStats {
            entries: self.entries.len(),
            max_entries,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
        }
    }
}

fn canonical_mesh_cache_limit_from(raw: Option<&str>) -> usize {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(DEFAULT_CANONICAL_MESH_CACHE_LIMIT)
}

fn canonical_mesh_cache_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        canonical_mesh_cache_limit_from(
            std::env::var(CANONICAL_MESH_CACHE_LIMIT_ENV)
                .ok()
                .as_deref(),
        )
    })
}

fn canonical_plant_mesh_cache() -> &'static CanonicalPlantMeshCache {
    static CACHE: OnceLock<CanonicalPlantMeshCache> = OnceLock::new();
    CACHE.get_or_init(CanonicalPlantMeshCache::new)
}

pub fn canonical_plant_mesh_cache_stats() -> CanonicalMeshCacheStats {
    canonical_plant_mesh_cache().stats(canonical_mesh_cache_limit())
}

pub fn forget_canonical_plant_mesh_cache() -> usize {
    canonical_plant_mesh_cache().forget_all()
}

pub(crate) fn element_mesh(element: &GeneratedElement) -> anyhow::Result<(Arc<PlantMesh>, String)> {
    match element.primitive_instance.as_ref() {
        Some(instance) => {
            canonical_plant_mesh_cache().get_or_build(instance.key, canonical_mesh_cache_limit())
        }
        None => {
            let mesh = localized_mesh(element);
            let raw_id = baked_mesh_id(&mesh);
            let (mesh, mesh_id) = baked_solid_mesh(element, mesh, raw_id);
            Ok((Arc::new(mesh), mesh_id))
        }
    }
}

/// 共面清理按清理前网格的 `baked_mesh_id` 记忆：`None` 表示原样保留（最终 id 就是清理前 id），
/// 否则是删除掩码与清理后 id。掩码只取决于顶点/索引，清理后的顶点/法线/索引只取决于输入这三项与掩码，
/// 而 `baked_mesh_id` 正好覆盖这三项，所以命中结果与重算逐位相同。
type CoplanarMemo = DashMap<String, Option<(Arc<[bool]>, String)>>;
/// 每条只有 id 字符串（少数带掩码），满了整表清空。
const COPLANAR_MEMO_LIMIT: usize = 65_536;

fn coplanar_memo() -> &'static CoplanarMemo {
    static MEMO: OnceLock<CoplanarMemo> = OnceLock::new();
    MEMO.get_or_init(DashMap::new)
}

fn coplanar_cleaned(mesh: PlantMesh, raw_id: String) -> (PlantMesh, String) {
    use aios_mesh_tessellate::mesh_coplanar_clean::{
        apply_coplanar_clean_mask, coplanar_clean_enabled, coplanar_clean_mask,
    };
    if !coplanar_clean_enabled() {
        return (mesh, raw_id);
    }
    let memo = coplanar_memo();
    if let Some(plan) = memo.get(&raw_id).map(|entry| entry.value().clone()) {
        return match plan {
            None => (mesh, raw_id),
            Some((removed, id)) => (apply_coplanar_clean_mask(&mesh, &removed), id),
        };
    }
    let (mesh, id, plan) = match coplanar_clean_mask(&mesh) {
        None => (mesh, raw_id.clone(), None),
        Some(removed) => {
            let cleaned = apply_coplanar_clean_mask(&mesh, &removed);
            let id = baked_mesh_id(&cleaned);
            (cleaned, id.clone(), Some((Arc::from(removed), id)))
        }
    };
    if memo.len() >= COPLANAR_MEMO_LIMIT {
        memo.clear();
    }
    memo.insert(raw_id, plan);
    (mesh, id)
}

pub(crate) fn local_generated_mesh(element: &GeneratedElement) -> PlantMesh {
    let mesh = localized_mesh(element);
    let id = baked_mesh_id(&mesh);
    baked_solid_mesh(element, mesh, id).0
}

/// 指向同一空间位置的渲染顶点可以分属不同法线组。按坐标检查每条边的两侧。
fn closed_surface(mesh: &PlantMesh) -> bool {
    use std::collections::HashMap;
    if mesh.indices.len() < 12 || mesh.indices.len() % 3 != 0 {
        return false;
    }
    let mut ids = HashMap::new();
    let mut edges = HashMap::new();
    for tri in mesh.indices.chunks_exact(3) {
        let mut face = [0; 3];
        for (i, &index) in tri.iter().enumerate() {
            let Some(v) = mesh.vertices.get(index as usize) else {
                return false;
            };
            if !v.is_finite() {
                return false;
            }
            let key = v.to_array().map(|n| if n == 0. { 0 } else { n.to_bits() });
            let next = ids.len();
            face[i] = *ids.entry(key).or_insert(next);
        }
        for i in 0..3 {
            let (a, b) = (face[i], face[(i + 1) % 3]);
            if a == b {
                return false;
            }
            let edge = edges.entry((a.min(b), a.max(b))).or_insert([0usize; 2]);
            edge[usize::from(a < b)] += 1;
        }
    }
    edges.values().all(|&e| e == [1, 1])
}

mod seams;

/// 显示用目录分片拼接或共面消除可能打穿原实体。此时只从同一件的布尔实体
/// 重新输出，保留闭合和体积检查，不凭开边猜测补面。
fn baked_solid_mesh(
    element: &GeneratedElement,
    mesh: PlantMesh,
    raw_id: String,
) -> (PlantMesh, String) {
    let (display, id) = coplanar_cleaned(mesh, raw_id);
    if closed_surface(&display) || element.solid.status().is_err() {
        return (display, id);
    }
    let inverse = element.world.inverse();
    let volume = element.solid.volume() * inverse.determinant().abs();
    if !volume.is_finite() || volume <= 0. {
        return (display, id);
    }
    let solid = element.solid.transform(&dmat4_to_affine4x3(inverse));
    let mut original = aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(&solid);
    // 两面在转换到单精度后完全重合时，只消掉绕序相反的同一片。
    cancel_collapsed_faces(&mut original);
    if !closed_surface(&original) {
        let Some(rebuilt) = seams::retriangulate(&solid) else {
            return (display, id);
        };
        original = rebuilt;
    }
    let origin = original.vertices[0].as_dvec3();
    let actual = original
        .indices
        .chunks_exact(3)
        .map(|tri| {
            let [a, b, c] =
                [tri[0], tri[1], tri[2]].map(|i| original.vertices[i as usize].as_dvec3() - origin);
            a.dot(b.cross(c)) / 6.
        })
        .sum::<f64>();
    if (actual - volume).abs() > volume * 1e-5 || !actual.is_finite() {
        return (display, id);
    }
    snap_local_normals(&mut original);
    let id = baked_mesh_id(&original);
    (original, id)
}

fn cancel_collapsed_faces(mesh: &mut PlantMesh) {
    let mut faces = std::collections::HashMap::new();
    let mut keep = vec![true; mesh.indices.len() / 3];
    for (i, tri) in mesh.indices.chunks_exact(3).enumerate() {
        let mut keys = [tri[0], tri[1], tri[2]].map(|id| {
            mesh.vertices[id as usize]
                .to_array()
                .map(|v| if v == 0. { 0 } else { v.to_bits() })
        });
        let start = (0..3).min_by_key(|&n| keys[n]).unwrap();
        keys.rotate_left(start);
        if let Some(j) = faces.remove(&[keys[0], keys[2], keys[1]]) {
            keep[i] = false;
            keep[j] = false;
        } else {
            faces.insert(keys, i);
        }
    }
    if keep.contains(&false) {
        mesh.indices = mesh
            .indices
            .chunks_exact(3)
            .zip(keep)
            .filter(|(_, k)| *k)
            .flat_map(|(t, _)| t.iter().copied())
            .collect();
    }
}

/// 世界坐标回到局部坐标时，f64 面法线会留下近零分量，平移后这些尾数
/// 也会变化。仅处理新生成的单位法线，存盘和内容寻址仍使用同一份精确字节。
fn snap_local_normals(mesh: &mut PlantMesh) {
    const NORMAL_ZERO: f32 = 1e-12;
    for normal in &mut mesh.normals {
        for axis in 0..3 {
            if normal[axis].abs() < NORMAL_ZERO {
                normal[axis] = 0.0;
            }
        }
    }
}

/// 细分并转回本地坐标、归零残差、重算 aabb；不做共面清理。
fn localized_mesh(element: &GeneratedElement) -> PlantMesh {
    let inverse_world = element.world.inverse();
    let mut mesh = element.parts.as_deref().map_or_else(
        || {
            let local = element.solid.transform(&dmat4_to_affine4x3(inverse_world));
            aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(&local)
        },
        |parts| {
            aios_mesh_tessellate::manifold_csg::manifolds_to_transformed_plant_mesh(
                parts,
                inverse_world,
            )
        },
    );
    // Catalogue parts are evaluated in world coordinates and localized here.
    for vertex in &mut mesh.vertices {
        if vertex.x.abs() < 1e-10 {
            vertex.x = 0.0;
        }
        if vertex.y.abs() < 1e-10 {
            vertex.y = 0.0;
        }
        if vertex.z.abs() < 1e-10 {
            vertex.z = 0.0;
        }
    }
    snap_local_normals(&mut mesh);
    // mesh_id 只覆盖 vertices/normals/indices。归零改了顶点，aabb 必须按归零后的顶点重算，
    // 否则同一 id 的文件里留下的是先落盘那个元素的本地化残差。
    mesh.aabb = aios_mesh_tessellate::mesh_primitives::compute_aabb(&mesh.vertices);
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_mesh_reader_preserves_legacy_archive_bytes_and_rejects_corruption() {
        #[derive(rkyv::Archive, rkyv::Serialize)]
        struct LegacyMesh {
            indices: Vec<u32>,
            vertices: Vec<[f32; 3]>,
            normals: Vec<[f32; 3]>,
            wire_vertices: Vec<Vec<[f32; 3]>>,
            aabb: Option<parry3d::bounding_volume::Aabb>,
        }
        let arrays = |points: &[glam::Vec3]| -> Vec<[f32; 3]> {
            points.iter().map(|point| point.to_array()).collect()
        };
        let mut mesh = box_mesh();
        mesh.wire_vertices = vec![vec![glam::Vec3::new(-0.0, 2.5, -3.0)], vec![]];
        for with_aabb in [false, true] {
            let legacy = LegacyMesh {
                indices: mesh.indices.clone(),
                vertices: arrays(&mesh.vertices),
                normals: arrays(&mesh.normals),
                wire_vertices: mesh.wire_vertices.iter().map(|wire| arrays(wire)).collect(),
                aabb: if with_aabb { mesh.aabb.clone() } else { None },
            };
            let mut current = mesh.clone();
            current.aabb = legacy.aabb.clone();
            let bytes = rkyv::to_bytes::<_, 1024>(&legacy).unwrap();
            assert_eq!(bytes.as_slice(), current.ser_to_bytes(), "existing .mesh byte format must not change");
            let loaded = PlantMesh::des_from_bytes(&bytes).unwrap();
            assert_eq!(loaded.indices, current.indices);
            assert!(vec3_buffers_bit_equal(&loaded.vertices, &current.vertices));
            assert_eq!(loaded.wire_vertices, current.wire_vertices);
            for end in 0..bytes.len() {
                // validation may accept it, but must never read outside input.
                let _ = PlantMesh::des_from_bytes(&bytes[..end]);
            }
            let mut unaligned = vec![0u8];
            unaligned.extend_from_slice(&bytes);
            assert_eq!(PlantMesh::des_from_bytes(&unaligned[1..]).unwrap().indices, current.indices);
        }
        for bytes in [b"".as_slice(), b"damaged", &[255u8; 256]] {
            assert!(PlantMesh::des_from_bytes(bytes).is_err());
        }
        let mut invalid_index = mesh.clone();
        invalid_index.indices[0] = u32::MAX;
        assert!(PlantMesh::des_from_bytes(&invalid_index.ser_to_bytes()).is_err());
        let mut invalid_offsets = mesh.ser_to_bytes();
        let root_start = invalid_offsets.len()
            - std::mem::size_of::<aios_core::shape::pdms_shape::ArchivedPlantMesh>();
        invalid_offsets[root_start..].fill(255);
        assert!(PlantMesh::des_from_bytes(&invalid_offsets).is_err());
    }

    fn box_mesh() -> PlantMesh {
        let solid = e3d_model::primitive_instance::canonical_primitive_mesh(PrimitiveMeshKey::BoxV1).unwrap();
        aios_mesh_tessellate::manifold_csg::manifold_to_plant_mesh(&*solid)
    }

    #[test]
    fn mesh_recovery_only_cancels_opposite_coincident_faces() {
        let mut mesh = box_mesh();
        assert!(closed_surface(&mesh));
        let original = mesh.indices.clone();
        let [a, b, c] = [original[0], original[1], original[2]];
        mesh.indices.extend([a, b, c]);
        assert!(!closed_surface(&mesh));
        cancel_collapsed_faces(&mut mesh);
        assert!(!closed_surface(&mesh));
        mesh.indices.extend([c, b, a]);
        cancel_collapsed_faces(&mut mesh);
        assert!(closed_surface(&mesh));
        mesh.indices.truncate(original.len() - 3);
        assert!(!closed_surface(&mesh));
    }

    #[test]
    fn coplanar_memo_hits_match_a_fresh_clean_bit_for_bit() {
        use aios_mesh_tessellate::mesh_coplanar_clean::{
            clean_coplanar_mesh_if_enabled, coplanar_clean_enabled, coplanar_clean_mask,
        };
        if !coplanar_clean_enabled() {
            return;
        }
        let clean = box_mesh();
        let mut duplicated = box_mesh();
        let first: Vec<u32> = duplicated.indices[..3].to_vec();
        duplicated.indices.extend(first);
        assert!(coplanar_clean_mask(&clean).is_none());
        assert!(coplanar_clean_mask(&duplicated).is_some());
        for input in [clean, duplicated] {
            let expected = clean_coplanar_mesh_if_enabled(input.clone());
            let expected_id = baked_mesh_id(&expected);
            // first call fills the memo, second call is served from it
            for _ in 0..2 {
                let (mesh, id) = coplanar_cleaned(input.clone(), baked_mesh_id(&input));
                assert_eq!(id, expected_id);
                assert_eq!(baked_mesh_id(&mesh), expected_id);
                assert_eq!(mesh.aabb, expected.aabb);
                assert_eq!(mesh.wire_vertices, expected.wire_vertices);
            }
        }
    }

    #[test]
    fn translated_local_normals_have_one_encoding_without_rounding_real_slopes() {
        // AMS 7998, RTOR 24382/26 before and after the 500 mm EQUI move.
        let mut a = box_mesh();
        let mut b = a.clone();
        a.normals[0] = glam::Vec3::new(-3.851005e-17, -8.856433e-16, -1.0);
        b.normals[0] = glam::Vec3::new(-0.0, -1.2869321e-15, -1.0);
        let slope = glam::Vec3::new(-1e-12, 1e-8, 1.0);
        a.normals[1] = slope;
        b.normals[1] = slope;
        let original = a.clone();
        assert_ne!(baked_mesh_id(&a), baked_mesh_id(&b));
        snap_local_normals(&mut a);
        snap_local_normals(&mut b);
        assert_eq!(a.normals[0].to_array().map(f32::to_bits), [0, 0, (-1.0f32).to_bits()]);
        assert_eq!(baked_mesh_id(&a), baked_mesh_id(&b));
        assert_eq!(a.normals[1], slope);
        assert_eq!(a.vertices, original.vertices);
        assert_eq!(a.indices, original.indices);
        assert_eq!(a.aabb, original.aabb);
        let dir = tempfile::tempdir().unwrap();
        for mesh in [&original, &a] {
            let id = baked_mesh_id(mesh);
            let path = dir.path().join(format!("{id}.mesh"));
            ensure_mesh_file(&path, mesh).unwrap();
            verify_content_addressed_mesh(&path, &id).unwrap();
        }
    }

    #[test]
    fn baked_id_covers_vertices_normals_and_indices_exactly() {
        let mesh = box_mesh();
        let original = baked_mesh_id(&mesh);
        let mut vertex = mesh.clone();
        vertex.vertices[0].x = f32::from_bits(vertex.vertices[0].x.to_bits() ^ 1);
        assert_ne!(original, baked_mesh_id(&vertex));
        let mut normal = mesh.clone();
        normal.normals[0].x = f32::from_bits(normal.normals[0].x.to_bits() ^ 1);
        assert_ne!(original, baked_mesh_id(&normal));
        let mut index = mesh.clone();
        index.indices.swap(0, 1);
        assert_ne!(original, baked_mesh_id(&index));
    }

    #[test]
    fn a_baked_mesh_must_still_hash_to_its_own_id() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let id = baked_mesh_id(&mesh);
        let path = dir.path().join(format!("{id}.mesh"));
        assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Written);
        verify_content_addressed_mesh(&path, &id).unwrap();
        let mut tampered = mesh.clone();
        tampered.vertices[0].x = f32::from_bits(tampered.vertices[0].x.to_bits() ^ 1);
        std::fs::remove_file(&path).unwrap();
        tampered.ser_to_file(&path).unwrap();
        let error = format!("{:#}", verify_content_addressed_mesh(&path, &id).unwrap_err());
        assert!(error.contains("内容摘要与它的 id 不符"), "{error}");
        verify_content_addressed_mesh(&path, &canonical_mesh_id(PrimitiveMeshKey::BoxV1, &mesh)).unwrap();
    }

    #[test]
    fn concurrent_publish_writes_once_and_every_writer_verifies_the_winner() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let path = path.clone();
                let mesh = mesh.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_mesh_file(&path, &mesh).unwrap()
                })
            })
            .collect::<Vec<_>>();
        let outcomes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == MeshWrite::Written)
                .count(),
            1
        );
        assert_eq!(PlantMesh::des_mesh_file(&path).unwrap().indices, mesh.indices);
        assert!(dir.path().read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn publishing_a_staged_file_never_replaces_an_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("winner.mesh");
        let temp = dir.path().join(".winner.mesh.1.0.tmp");
        std::fs::write(&temp, b"first").unwrap();
        let published = publish_staged_file(&temp, &target).unwrap();
        assert_eq!(
            published,
            if cfg!(windows) {
                Published::Renamed
            } else {
                Published::Linked
            }
        );
        assert_eq!(temp.exists(), published == Published::Linked);
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        let late = dir.path().join(".winner.mesh.1.1.tmp");
        std::fs::write(&late, b"second").unwrap();
        publish_staged_file(&late, &target).expect_err("目标已存在，发布必须失败");
        assert_eq!(std::fs::read(&target).unwrap(), b"first", "先到的那一份原样留着");
        assert_eq!(std::fs::read(&late).unwrap(), b"second", "后到的临时文件没被动过，留给调用方删");
    }

    #[test]
    fn many_threads_publishing_distinct_and_shared_meshes_all_succeed() {
        const THREADS: usize = 16;
        const DISTINCT: usize = 24;
        let dir = tempfile::tempdir().unwrap();
        let meshes = (0..DISTINCT)
            .map(|index| {
                let mut mesh = box_mesh();
                mesh.vertices[0].x += index as f32;
                mesh
            })
            .collect::<Vec<_>>();
        let meshes = std::sync::Arc::new(meshes);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let handles = (0..THREADS)
            .map(|_| {
                let (barrier, meshes) = (barrier.clone(), meshes.clone());
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    barrier.wait();
                    meshes
                        .iter()
                        .map(|mesh| {
                            let path = dir.join(format!("{}.mesh", baked_mesh_id(mesh)));
                            ensure_mesh_file(&path, mesh).unwrap()
                        })
                        .filter(|outcome| *outcome == MeshWrite::Written)
                        .count()
                })
            })
            .collect::<Vec<_>>();
        let written = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .sum::<usize>();
        assert_eq!(written, DISTINCT, "每份网格恰好被写一次");
        let mut names = dir
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names.len(), DISTINCT, "目录里只有正式文件: {names:?}");
        for mesh in meshes.iter() {
            let path = dir.path().join(format!("{}.mesh", baked_mesh_id(mesh)));
            verify_content_addressed_mesh(&path, &baked_mesh_id(mesh)).unwrap();
        }
    }

    /// 名字就是内容：同名文件读不出、被截断、或换成了另一份合法网格，都原样重写回这一份，
    #[test]
    fn a_damaged_content_addressed_file_is_rewritten_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Written);
        let good = std::fs::read(&path).unwrap();
        let mut other = mesh.clone();
        other.vertices[0].x += 1.0;
        let damages: [(&str, Vec<u8>); 3] = [
            ("garbage", b"damaged".to_vec()),
            ("truncated", good[..good.len() / 2].to_vec()),
            ("another valid mesh", other.ser_to_bytes().to_vec()),
        ];
        for (label, bytes) in damages {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Repaired, "{label}");
            verify_mesh_file(&path, &mesh).unwrap();
            assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Reused, "{label}: 修好之后就是普通复用");
        }
        assert!(dir.path().read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn concurrent_repairs_rewrite_once_and_nobody_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        std::fs::write(&path, b"damaged").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let outcomes = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let path = path.clone();
                let mesh = mesh.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_mesh_file(&path, &mesh).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == MeshWrite::Repaired)
                .count(),
            1,
            "{outcomes:?}"
        );
        verify_mesh_file(&path, &mesh).unwrap();
    }

    #[test]
    fn cache_verification_uses_the_same_float_bit_identity_as_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let mut expected = box_mesh();
        expected.vertices[0].x = -0.0;
        let mut wrong_zero = expected.clone();
        wrong_zero.vertices[0].x = 0.0;
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&expected)));
        wrong_zero.ser_to_file(&path).unwrap();
        assert_eq!(ensure_mesh_file(&path, &expected).unwrap(), MeshWrite::Repaired, "+0.0 与 -0.0 按位不同，不能当同一份复用");
        assert_eq!(PlantMesh::des_mesh_file(&path).unwrap().vertices[0].x.to_bits(), (-0.0f32).to_bits());
        let mut nan_mesh = box_mesh();
        nan_mesh.normals[0].x = f32::from_bits(0x7fc0_0123);
        let nan_path = dir.path().join(format!("{}.mesh", baked_mesh_id(&nan_mesh)));
        assert_eq!(ensure_mesh_file(&nan_path, &nan_mesh).unwrap(), MeshWrite::Written);
        assert_eq!(ensure_mesh_file(&nan_path, &nan_mesh).unwrap(), MeshWrite::Reused);
    }

    #[test]
    fn line_kind_classification_and_wire_codes_round_trip() {
        assert_eq!(LineKind::from_noun("REFGLN"), LineKind::Grid);
        assert_eq!(LineKind::from_noun("REFGAR"), LineKind::Grid);
        assert_eq!(LineKind::from_noun("AIDLIN"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("AIDCIR"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("AIDARC"), LineKind::DraftingAid);
        assert_eq!(LineKind::from_noun("TRNCUR"), LineKind::Terrain);
        assert_eq!(LineKind::from_noun("SNOD"), LineKind::Node);
        assert_eq!(LineKind::from_noun("RNODE"), LineKind::Node);
        assert_eq!(LineKind::from_noun("CNODE"), LineKind::Node);
        assert_eq!(LineKind::from_noun("ELBO"), LineKind::Centreline);
        for kind in LineKind::ALL {
            assert_eq!(LineKind::from_code(kind.code()), Some(kind));
            assert_eq!(LineKind::from_str_name(kind.as_str()), Some(kind));
        }
        assert_eq!(LineKind::from_code(99), None);
    }

    #[test]
    fn lines_file_round_trips_repairs_corruption_and_handles_concurrent_writes() {
        let dir = tempfile::tempdir().unwrap();
        let pts = vec![0.0f32, 1.0, 2.0, 100.0, 200.0, 300.0, -5.0, 0.0, 0.0, 5.0, 0.0, 0.0,];
        let id_grid = baked_lines_id(LineKind::Grid, &pts);
        let id_terrain = baked_lines_id(LineKind::Terrain, &pts);
        assert!(is_valid_mesh_key(&id_grid));
        assert_ne!(id_grid, id_terrain, "摘要必须覆盖 LineKind");
        let path = dir.path().join(format!("{id_grid}.lines"));
        assert_eq!(ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(), MeshWrite::Written);
        assert_eq!(ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(), MeshWrite::Reused);
        verify_content_addressed_lines(&path, &id_grid).unwrap();
        let (kind, decoded) = read_lines_file(&path).unwrap();
        assert_eq!(kind, LineKind::Grid);
        assert_eq!(decoded, pts);
        std::fs::write(&path, b"corrupted").unwrap();
        assert!(verify_content_addressed_lines(&path, &id_grid).is_err());
        assert_eq!(ensure_lines_file(&path, LineKind::Grid, &pts).unwrap(), MeshWrite::Repaired);
        verify_content_addressed_lines(&path, &id_grid).unwrap();
        let c_pts = vec![1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
        let c_id = baked_lines_id(LineKind::DraftingAid, &c_pts);
        let c_path = dir.path().join(format!("{c_id}.lines"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let outcomes: Vec<_> = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let c_path = c_path.clone();
                let c_pts = c_pts.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_lines_file(&c_path, LineKind::DraftingAid, &c_pts).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        assert_eq!(
            outcomes.iter().filter(|o| **o == MeshWrite::Written).count(),
            1
        );
        verify_content_addressed_lines(&c_path, &c_id).unwrap();
    }

    // 用真实文件戳构造验证时刻，避免繁忙的 CI 在两次调用之间跨过保护窗。
    fn mesh_modified(path: &std::path::Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn verified_mesh_cache_short_circuits_non_racy_files_and_invalidates_on_change_or_purge() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        mesh.ser_to_file(&path).unwrap();

        let cache = VerifiedMeshFileCache::new();
        let now = mesh_modified(&path);
        // Recorded immediately after write: within racy window -> must NOT cache or short-circuit.
        cache.record_verified(&path, true, 16, now);
        assert_eq!(cache.stats(true, 16).entries, 0, "racy write must not pollute cache entries");
        assert!(!cache.try_clean_hit(&path, true), "within racy window must still verify");

        // Recorded past the racy window -> clean hit with metadata match.
        let later = now + RACY_CLEAN_WINDOW + Duration::from_secs(1);
        cache.record_verified(&path, true, 16, later);
        assert_eq!(cache.stats(true, 16).entries, 1);
        assert!(cache.try_clean_hit(&path, true), "non-racy matching file must short-circuit");
        assert!(!cache.try_clean_hit(&path, false), "disabled cache must never hit");

        // External truncation invalidates cache automatically.
        std::fs::write(&path, b"short").unwrap();
        assert!(!cache.try_clean_hit(&path, true), "size change must invalidate cache");
        assert_eq!(cache.stats(true, 16).entries, 0);

        // Explicit invalidation (mesh_purge hook) clears path entry.
        mesh.ser_to_file(&path).unwrap();
        cache.record_verified(&path, true, 16, mesh_modified(&path) + RACY_CLEAN_WINDOW);
        assert!(cache.try_clean_hit(&path, true));
        cache.invalidate_path(&path);
        assert!(!cache.try_clean_hit(&path, true));
    }

    #[test]
    fn verified_mesh_cache_racy_writes_do_not_evict_clean_entries_and_invalidate_stale() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let clean_a = dir.path().join("clean_a.mesh");
        let clean_b = dir.path().join("clean_b.mesh");
        let racy_c = dir.path().join("racy_c.mesh");
        mesh.ser_to_file(&clean_a).unwrap();
        mesh.ser_to_file(&clean_b).unwrap();

        let cache = VerifiedMeshFileCache::new();
        let later = mesh_modified(&clean_a).max(mesh_modified(&clean_b)) + RACY_CLEAN_WINDOW;
        cache.record_verified(&clean_a, true, 2, later);
        cache.record_verified(&clean_b, true, 2, later);
        assert_eq!(cache.stats(true, 2).entries, 2);
        assert_eq!(cache.stats(true, 2).evicted, 0);

        // Recording a newly-written racy file when the cache is full must not evict clean entries.
        mesh.ser_to_file(&racy_c).unwrap();
        cache.record_verified(&racy_c, true, 2, mesh_modified(&racy_c));
        let stats = cache.stats(true, 2);
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.evicted, 0);
        assert!(cache.try_clean_hit(&clean_a, true));
        assert!(cache.try_clean_hit(&clean_b, true));
        assert!(!cache.try_clean_hit(&racy_c, true));

        // Re-recording an existing clean path while racy must invalidate its stale clean entry.
        cache.record_verified(&clean_a, true, 2, mesh_modified(&clean_a));
        assert_eq!(cache.stats(true, 2).entries, 1);
        assert!(!cache.try_clean_hit(&clean_a, true));
        assert!(cache.try_clean_hit(&clean_b, true));

        // Clean insert over capacity evicts cleanly and clear() resets approx_entries.
        let clean_d = dir.path().join("clean_d.mesh");
        mesh.ser_to_file(&clean_d).unwrap();
        let far_later = later.max(mesh_modified(&racy_c).max(mesh_modified(&clean_d)) + RACY_CLEAN_WINDOW);
        cache.record_verified(&racy_c, true, 2, far_later);
        cache.record_verified(&clean_d, true, 2, far_later);
        let after_evict = cache.stats(true, 2);
        assert!(after_evict.entries <= 2, "{after_evict:?}");
        assert!(after_evict.evicted >= 1, "{after_evict:?}");

        assert!(cache.clear() > 0);
        assert_eq!(cache.stats(true, 2).entries, 0);
        cache.record_verified(&clean_a, true, 2, far_later);
        cache.record_verified(&clean_b, true, 2, far_later);
        assert_eq!(cache.stats(true, 2).entries, 2);
    }

    #[test]
    fn verified_mesh_cache_env_parser_defaults_enabled_and_respects_false_flags() {
        assert!(mesh_verify_cache_enabled_from(None));
        assert!(mesh_verify_cache_enabled_from(Some("")));
        assert!(mesh_verify_cache_enabled_from(Some("1")));
        assert!(mesh_verify_cache_enabled_from(Some("true")));
        for off in ["0", "false", "FALSE", "off", "no", " 0 "] {
            assert!(!mesh_verify_cache_enabled_from(Some(off)), "{off}");
        }
    }

    #[test]
    fn enqueued_writes_of_one_mesh_share_one_durable_file() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = Arc::new(box_mesh());
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let tickets: Vec<MeshTicket> = (0..16)
            .map(|_| {
                let barrier = barrier.clone();
                let path = path.clone();
                let mesh = mesh.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    enqueue_mesh_file(path, mesh)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let writes = await_mesh_tickets(&tickets).unwrap();
        assert_eq!(
            writes.iter().filter(|write| **write == MeshWrite::Written).count(),
            1,
            "{writes:?}"
        );
        assert_eq!(
            writes.iter().filter(|write| **write == MeshWrite::Reused).count(),
            15,
            "{writes:?}"
        );
        // 直接读盘、不走 `read_mesh_bytes` 兜底的读取方，放行时就要能读到。
        std::fs::metadata(&path).unwrap();
        ensure_mesh_bits_equal(&read_mesh_file(&path).unwrap(), &mesh).unwrap();
        assert_eq!(read_mesh_bytes(&path).unwrap(), mesh.ser_to_bytes());
        drain_mesh_writes().unwrap();
        verify_mesh_file(&path, &mesh).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != crate::model::mesh_journal::JOURNAL_DIR)
            .collect();
        assert_eq!(names, vec![path.file_name().unwrap().to_os_string()], "只剩正式名，没有残留临时文件");
        let segments = std::fs::read_dir(dir.path().join(crate::model::mesh_journal::JOURNAL_DIR))
            .map_or(0, |entries| entries.count());
        assert_eq!(segments, 0, "全部展开之后日志段删掉");
    }

    #[test]
    fn an_abandoned_journal_segment_is_replayed_into_mesh_files_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let name = format!("{}.mesh", baked_mesh_id(&mesh));
        let bytes = mesh.ser_to_bytes();
        let segment = crate::model::mesh_journal::write_abandoned_segment(
            dir.path(),
            &[(name.as_str(), bytes.as_slice())],
            true,
        );
        crate::model::mesh_journal::recover(dir.path());
        verify_mesh_file(&dir.path().join(&name), &mesh).unwrap();
        assert!(!segment.exists(), "重放完的段删掉");
        assert!(!dir.path().join("torn.mesh").exists(), "截断的尾巴从没被确认过，不重放");
    }

    #[test]
    fn startup_recovery_replays_an_abandoned_segment_without_any_generation() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = box_mesh();
        let name = format!("{}.mesh", baked_mesh_id(&mesh));
        let bytes = mesh.ser_to_bytes();
        let segment = crate::model::mesh_journal::write_abandoned_segment(
            dir.path(),
            &[(name.as_str(), bytes.as_slice())],
            false,
        );
        crate::model::mesh_journal::recover_at_startup(dir.path());
        verify_mesh_file(&dir.path().join(&name), &mesh).unwrap();
        assert!(!segment.exists());
    }

    #[test]
    fn a_mesh_already_on_disk_is_verified_not_journaled() {
        let dir = tempfile::tempdir().unwrap();
        let mesh = Arc::new(box_mesh());
        let path = dir.path().join(format!("{}.mesh", baked_mesh_id(&mesh)));
        assert_eq!(ensure_mesh_file(&path, &mesh).unwrap(), MeshWrite::Written);
        invalidate_verified_mesh_path(&path);
        let ticket = enqueue_mesh_file(path.clone(), mesh.clone());
        assert!(ticket.journaled.is_none());
        assert_eq!(await_mesh_tickets([&ticket]).unwrap(), vec![MeshWrite::Reused]);
        assert!(!dir.path().join(crate::model::mesh_journal::JOURNAL_DIR).exists());
    }
}

#[cfg(test)]
mod canonical_cache_tests {
    use super::*;

    #[test]
    fn canonical_cache_reuses_arc_and_matches_uncached_mesh_and_id() {
        let cache = CanonicalPlantMeshCache::new();
        let key = PrimitiveMeshKey::CylinderV3 { segments: 16 };
        let (uncached_mesh, uncached_id) = cache.get_or_build(key, 0).unwrap();
        let (first_mesh, first_id) = cache.get_or_build(key, 8).unwrap();
        let (second_mesh, second_id) = cache.get_or_build(key, 8).unwrap();

        assert_eq!(first_id, uncached_id);
        assert_eq!(second_id, uncached_id);
        assert!(Arc::ptr_eq(&first_mesh, &second_mesh));
        assert_eq!(first_mesh.vertices.len(), uncached_mesh.vertices.len());
        assert_eq!(first_mesh.indices, uncached_mesh.indices);
        assert_eq!(first_mesh.ser_to_bytes(), uncached_mesh.ser_to_bytes());

        let stats = cache.stats(8);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.evicted, 0);

        assert_eq!(cache.forget_all(), 1);
        assert_eq!(cache.stats(8).entries, 0);
    }

    #[test]
    fn canonical_cache_evicts_when_limit_reached() {
        let cache = CanonicalPlantMeshCache::new();
        let _ = cache.get_or_build(PrimitiveMeshKey::BoxV1, 2).unwrap();
        let _ = cache
            .get_or_build(PrimitiveMeshKey::CylinderV3 { segments: 8 }, 2)
            .unwrap();
        let _ = cache
            .get_or_build(PrimitiveMeshKey::CylinderV3 { segments: 12 }, 2)
            .unwrap();

        let stats = cache.stats(2);
        assert!(stats.entries <= 2, "{stats:?}");
        assert!(stats.evicted >= 1, "{stats:?}");
    }

    #[test]
    fn canonical_cache_limit_parser_handles_defaults_and_zero() {
        assert_eq!(
            canonical_mesh_cache_limit_from(None),
            DEFAULT_CANONICAL_MESH_CACHE_LIMIT
        );
        assert_eq!(
            canonical_mesh_cache_limit_from(Some("")),
            DEFAULT_CANONICAL_MESH_CACHE_LIMIT
        );
        assert_eq!(
            canonical_mesh_cache_limit_from(Some("bad")),
            DEFAULT_CANONICAL_MESH_CACHE_LIMIT
        );
        assert_eq!(canonical_mesh_cache_limit_from(Some("0")), 0);
        assert_eq!(canonical_mesh_cache_limit_from(Some(" 256 ")), 256);
    }
}
