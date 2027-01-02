//! Complete element attributes read directly from E3D database files.
//! This module is deliberately the public boundary: HTTP callers do not see a
//! `DirectStore`, descriptor layouts, or the backup database.  A file snapshot
//! is rendered first; DESI/read-through snapshots are then offered to a bounded
//! best-effort queue.  Queue or database failure never changes the file result.

use std::collections::HashSet;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use anyhow::Context;
use e3d_io::db_element::DbSet;
use e3d_io::noun_catalog::NounCatalog;
use e3d_io::record::descriptor::{
    AttributeExtractionStatus, DescriptorValue, ElementExtraction, ExtractedAttribute,
};
use e3d_io::record::explicit::{ExplicitAttribute, ExplicitValue};
use e3d_io::refno::RefNo;
use e3d_io::uda_catalog::UdaCatalog;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, mpsc};

use super::direct_store::{DirectElementSnapshot, DirectSchema, DirectStoreError};
use super::e3d_collector::open_pinned_set;
use super::mdb_membership::MdbMembership;
use super::mdb_read_store::{MdbReadProvider, MdbReadStore};
use crate::e3d_direct::mirror_spool::MirrorSpool;
use super::read_through::{
    ReadThroughSource, render_rows_with_catalog, rendered_transaction_batches,
    write_through_on_with_catalog_and_prerequisites,
};
use super::uda_keys::UdaKeyMap;

const BACKUP_QUEUE_CAPACITY: usize = 256;

type EnsureResult = Result<EnsureReceipt, String>;

struct EnsureFlight {
    result: Mutex<Option<EnsureResult>>,
    notify: tokio::sync::Notify,
}

fn ensure_flights() -> &'static dashmap::DashMap<String, Arc<EnsureFlight>> {
    static FLIGHTS: std::sync::OnceLock<dashmap::DashMap<String, Arc<EnsureFlight>>> =
        std::sync::OnceLock::new();
    FLIGHTS.get_or_init(dashmap::DashMap::new)
}

#[derive(Debug, Clone, Serialize)]
pub struct AttributeValue {
    pub name: String,
    pub value_type: String,
    pub value: Value,
    pub display: String,
    pub origin: &'static str,
    pub is_uda: bool,
    pub is_unset: bool,
    pub editable: bool,
}

/// 这一份属性读得完整不完整，答案分两层：**只有前三格算「不完整」**，后三格是
/// `Unsupported` / `OutOfBounds` 反倒淹在里头看不见。
#[derive(Debug, Clone, Default, Serialize)]
pub struct AttributeDiagnostics {
    /// 文件里有值、任何表示都落不下去。真读丢了。
    pub shape_conflicts: Vec<Value>,
    /// 该有值却没解出来（`Unsupported` / `OutOfBounds` 这类）。
    /// `NonImplicit`（描述符里压根没有隐式槽位）与 `DefaultRequired`（槽位是未设
    /// [`aios_e3d_record::direct_attmap::undecoded_reason`] 同一处，不另立一套。
    pub undecoded: Vec<Value>,
    /// **本元素**的 UDA 问题（字典里查无此定义，只能按哈希名显示）。
    pub uda_issues: Vec<String>,
    /// 应用 schema 不认识的键。值照样按文件自然形状给出，面板显示是对的。
    pub outside_schema: Vec<String>,
    /// schema 声明与文件形状对不上，但 DB 读侧拿同一份声明同样读不出（`TYPEX` /
    /// `SPAMAP` / `UNIPAR` 这些簿记键）。两侧同样读不出就谈不上直读读错，
    /// 见 [`aios_e3d_record::direct_attmap::DirectAttrs::view_divergence`]。
    pub view_divergence: Vec<Value>,
    /// 整个项目 Dictionary 的定义问题，与当前元素无关——一条坏定义不该让全项目
    pub catalog_issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupStatus {
    pub status: &'static str,
}

/// 一个会话钉死的读取点：[`ElementAttributeService::read_pinned`] 往回执里写的库身份，
/// （`DESI` → `desvir.dat`），从库文件头反哈希得来。
#[derive(Debug, Clone)]
pub struct PinnedRead {
    pub dbnum: i32,
    pub db_type: String,
    pub file: PathBuf,
    pub sesno: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ElementAttributesResponse {
    pub source: &'static str,
    pub refno: String,
    pub dbnum: i32,
    pub db_type: String,
    pub sesno: u32,
    pub noun: String,
    pub complete: bool,
    pub attributes: Vec<AttributeValue>,
    pub diagnostics: AttributeDiagnostics,
    pub backup: BackupStatus,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EnsureReceipt {
    pub status: String,
    pub requested: usize,
    pub written: usize,
    pub skipped_stale: usize,
    pub missing: Vec<String>,
    pub sesno: u32,
    pub cache_epoch: u64,
    pub elapsed_ms: u128,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReadThroughHealth {
    pub queue_depth: usize,
    pub queued: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub degraded_reason: Option<String>,
    pub last_success_unix_ms: Option<u64>,
    pub spool_depth: usize,
    pub spool_bytes: u64,
    pub spool_oldest_age_ms: Option<u64>,
    pub spool_capacity_bytes: u64,
}

#[derive(Default)]
struct QueueStats {
    depth: AtomicUsize,
    queued: AtomicU64,
    succeeded: AtomicU64,
    failed: AtomicU64,
    last_success_ms: AtomicU64,
    degraded: std::sync::RwLock<Option<String>>,
}

impl QueueStats {
    fn snapshot(&self) -> ReadThroughHealth {
        let last = self.last_success_ms.load(Ordering::Relaxed);
        ReadThroughHealth {
            queue_depth: self.depth.load(Ordering::Relaxed),
            queued: self.queued.load(Ordering::Relaxed),
            succeeded: self.succeeded.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            degraded_reason: self.degraded.read().ok().and_then(|value| value.clone()),
            last_success_unix_ms: (last != 0).then_some(last),
            ..ReadThroughHealth::default()
        }
    }
}

pub struct ElementAttributeService {
    project: String,
    mdb: String,
    store: Arc<MdbReadStore>,
    reader: Arc<MdbReadProvider>,
    catalog: Arc<super::uda_catalog_provider::UdaCatalogProvider>,
    membership: Arc<MdbMembership>,
    backup_tx: mpsc::Sender<()>,
    spool: Arc<MirrorSpool>,
    stats: Arc<QueueStats>,
    /// Process-local read-view epoch.
    snapshot_epoch: u64,
}

impl ElementAttributeService {
    /// 打开属性服务：接上 `(project, mdb)` 的共享读视图（`MdbReadProvider::shared`），
    /// 与树服务共用同一份路由目录、`DbSet` 与元素缓存。
    /// **不读任何元素**（切片 W5，母计划阶段 3A）：库文件由 CURD 声明定，refno 属于哪个库
    /// 由 `RefNo::dbno()` 位解码定（`MdbReadStore::dbnum_of`），所以这里不等任何逐元素
    /// `ref0 → dbnum` 骨架——JEU 现场那 68 秒 / 1,221,858 个元素就是它。依赖项目的目录库
    /// （CATA / PROP）按文件头并进目录，同号跨项目副本留作 `preferred_project` 候选。
    fn open(project: &str, mdb: &str) -> anyhow::Result<(Self, mpsc::Receiver<()>)> {
        let option = aios_core::get_db_option();
        let reader = MdbReadProvider::shared(project, mdb)?;
        let membership = reader.membership.clone();
        let schema = reader.schema.clone();
        let store = reader.view()?;
        let snapshot_epoch = store.epoch;
        let catalog =
            super::uda_catalog_provider::UdaCatalogProvider::shared(&membership, schema.clone());
        let spool = Arc::new(MirrorSpool::for_process(&option.surreal_ns, project, mdb)?);
        let (backup_tx, backup_rx) = mpsc::channel(BACKUP_QUEUE_CAPACITY);
        Ok((
            Self {
                project: project.to_owned(),
                mdb: format!("/{}", mdb.trim_start_matches('/')),
                store,
                reader,
                catalog,
                membership,
                backup_tx,
                spool,
                stats: Arc::new(QueueStats::default()),
                snapshot_epoch,
            },
            backup_rx,
        ))
    }

    pub fn health(&self) -> ReadThroughHealth {
        let mut health = self.stats.snapshot();
        match self.spool.health() {
            Ok(spool) => {
                health.spool_depth = spool.depth;
                health.spool_bytes = spool.bytes;
                health.spool_oldest_age_ms = spool.oldest_age_ms;
                health.spool_capacity_bytes = spool.capacity_bytes;
                health.queue_depth = spool.depth;
            }
            Err(error) => {
                health.degraded_reason = Some(format!("mirror spool unreadable: {error:#}"))
            }
        }
        health
    }

    fn is_current(&self) -> anyhow::Result<bool> {
        Ok(Arc::ptr_eq(&self.store, &self.reader.view()?))
    }

    pub fn read(&self, refno: RefU64) -> anyhow::Result<ElementAttributesResponse> {
        let snapshot = self.store.element_snapshot(refno)?;
        self.render(snapshot, true)
    }

    /// 打开一个会话钉死的单库 `DbSet`，给 [`Self::read_pinned`] 用；调用方在同一个池上先做
    pub fn open_pinned(&self, pin: &PinnedRead) -> anyhow::Result<Arc<DbSet>> {
        open_pinned_set(&self.reader.schema, &pin.file, &pin.db_type, pin.sesno)
    }

    /// Pinned reads never offer backups. In particular the diagnostic child
    /// must not start a worker that drains an existing service mirror spool.
    pub(crate) fn for_verification(project: &str, mdb: &str) -> anyhow::Result<Self> {
        Self::open(project, mdb).map(|(service, _)| service)
    }

    /// Use exactly the same dictionaries as the pinned response. A pinned
    /// DbSet by itself only contains the design file and its template.
    pub(crate) fn verification_catalogs(&self) -> anyhow::Result<(
        Arc<UdaCatalog>,
        Option<Arc<NounCatalog>>,
        Arc<e3d_io::attlib_metadata::AttributeMetadataCatalog>,
    )> {
        let schema = &self.reader.schema;
        Ok((self.catalog.get()?, schema.noun_catalog(), schema.attribute_metadata()?))
    }

    /// 某构件在**指定会话**下的属性——属性历史对比（`model/history/query tool=attributes`，
    /// `DirectStore` 那个钉在当前时点的会话，而是在调用方给的、按 `pin.sesno` 钉死的池上
    /// 除 mesh 外一律不进库）。该 refno 在那个会话的索引里不存在（还没建 / 已删）→ `Ok(None)`，
    pub fn read_pinned(
        &self,
        set: &Arc<DbSet>,
        pin: &PinnedRead,
        refno: RefNo,
    ) -> anyhow::Result<Option<ElementAttributesResponse>> {
        let element = set.element(refno);
        let exists = element.exists().map_err(|error| {
            anyhow::anyhow!(
                "会话 {} 的索引查 {}/{} 失败: {error}",
                pin.sesno,
                refno.word0,
                refno.word1
            )
        })?;
        if !exists {
            return Ok(None);
        }
        let extraction = (*element.extraction().map_err(|error| {
            anyhow::anyhow!(
                "会话 {} 下抽取 {}/{} 失败: {error}",
                pin.sesno,
                refno.word0,
                refno.word1
            )
        })?)
        .clone();
        let explicit_attributes = element
            .parsed()
            .map_err(|error| {
                anyhow::anyhow!(
                    "会话 {} 下解析 {}/{} 失败: {error}",
                    pin.sesno,
                    refno.word0,
                    refno.word1
                )
            })?
            .explicit_attributes
            .clone();
        let snapshot = DirectElementSnapshot {
            dbnum: pin.dbnum,
            db_type: pin.db_type.clone(),
            file: pin.file.clone(),
            sesno: pin.sesno,
            extraction,
            explicit_attributes,
        };
        if let Some(catalog)=set.uda_catalog() {
            return self.render_with_catalog(snapshot, false, catalog.clone()).map(Some);
        }
        self.render(snapshot, false).map(Some)
    }

    /// 把一份文件快照渲染成公开的属性行。`read` / `read_pinned` 共用这一条：诊断按文件原样记、
    /// 再补 E3D 会印的类型默认值、UDA 字典 materialize、identity 三行、按名排序去重。
    fn render(
        &self,
        snapshot: DirectElementSnapshot,
        offer_backup: bool,
    ) -> anyhow::Result<ElementAttributesResponse> {
        self.render_with_catalog(snapshot,offer_backup,self.catalog.get()?)
    }

    fn render_with_catalog(&self,mut snapshot:DirectElementSnapshot,offer_backup:bool,catalog:Arc<UdaCatalog>) -> anyhow::Result<ElementAttributesResponse> {
        let mut diagnostics = AttributeDiagnostics {
            catalog_issues: catalog
                .issues()
                .iter()
                .map(|issue| format!("{}: {}", issue.refno, issue.detail))
                .collect(),
            ..AttributeDiagnostics::default()
        };
        if let Ok(projected) = aios_e3d_record::direct_attmap::to_named_attmap(&snapshot.extraction, self.reader.schema.attlib()) {
            diagnostics.outside_schema = projected.outside_schema;
            diagnostics.shape_conflicts = projected
                .shape_conflicts
                .into_iter()
                .map(shape_conflict_json)
                .collect();
            diagnostics.view_divergence = projected
                .view_divergence
                .into_iter()
                .map(shape_conflict_json)
                .collect();
            // `projected.undecoded` 与下面那轮渲染同源同判据，取一处即可——两处都记
            // 会把同一个失败的键数成两笔。留渲染那一轮：它按面板实际画不出来的行记。
        }
        // 诊断已按文件原样记完，这之后才补 E3D 的类型默认值：它们是 E3D 会印的行，
        if let Some(noun_catalog) = self.reader.schema.noun_catalog() {
            materialize_type_defaults(&noun_catalog, &mut snapshot.extraction);
        }
        let known_uda_keys = catalog
            .definitions()
            .iter()
            .flat_map(|definition| [Some(definition.key), definition.old_key])
            .flatten()
            .collect::<HashSet<_>>();
        catalog.materialize_for_element(&mut snapshot.extraction, &snapshot.explicit_attributes);

        let noun = snapshot
            .extraction
            .noun_name
            .clone()
            .unwrap_or_else(|| format!("NOUN:{:08x}", snapshot.extraction.noun_hash));
        let mut attributes = vec![
            identity_attribute("REFNO", json!(pdms(snapshot.extraction.refno))),
            identity_attribute("OWNER", json!(pdms(snapshot.extraction.owner))),
            identity_attribute("TYPE", json!(noun.clone())),
        ];
        for attribute in &snapshot.extraction.attributes {
            if is_unnamed_placeholder(attribute) {
                continue;
            }
            match render_attribute(attribute) {
                Some(value) => attributes.push(value),
                // 没渲染出来不等于读坏了：`NonImplicit` / `DefaultRequired` 是
                None => diagnostics
                    .undecoded
                    .extend(undecoded_diagnostic(attribute)),
            }
        }
        for explicit in snapshot
            .explicit_attributes
            .iter()
            .filter(|attribute| attribute.is_uda && !known_uda_keys.contains(&attribute.hash))
        {
            let name = format!("UDA:{:08x}", explicit.hash);
            let (value_type, value, display, editable) = explicit_json(&explicit.value);
            attributes.push(AttributeValue {
                name: name.clone(),
                value_type,
                value,
                display,
                origin: "uda-stored",
                is_uda: true,
                is_unset: false,
                editable,
            });
            diagnostics
                .uda_issues
                .push(format!("{name}: no DICT definition (value preserved)"));
        }
        sort_unique_attributes(&mut attributes);

        let backup = if offer_backup {
            self.offer_backup(&snapshot, &catalog)
        } else {
            "skipped-pinned"
        };
        let complete = diagnostics.shape_conflicts.is_empty()
            && diagnostics.undecoded.is_empty()
            && diagnostics.uda_issues.is_empty();
        Ok(ElementAttributesResponse {
            source: "e3d-io",
            refno: pdms(snapshot.extraction.refno),
            dbnum: snapshot.dbnum,
            db_type: snapshot.db_type,
            sesno: snapshot.sesno,
            noun,
            complete,
            attributes,
            diagnostics,
            backup: BackupStatus { status: backup },
        })
    }

    /// Persist an explicit element scope.  Discovery is entirely file-side;
    /// writes are grouped by their frozen `(dbnum, sesno)` source so an owner
    /// in another DESI database cannot be written with the root database pin.
    pub async fn ensure(&self, root: RefU64, depth: usize) -> anyhow::Result<EnsureReceipt> {
        anyhow::ensure!(
            crate::options::data_face().is_read_through(),
            "DATA_FACE_INGEST_OWNS_CACHE"
        );
        let snapshot = self.store.element_snapshot(root)?;
        anyhow::ensure!(
            !snapshot.db_type.eq_ignore_ascii_case("CATA"),
            "CATALOGUE_NOT_PERSISTED"
        );
        let key = format!("{}:{}:{}:{depth}", snapshot.dbnum, root, snapshot.sesno);
        let (flight, owner) = match ensure_flights().entry(key.clone()) {
            dashmap::mapref::entry::Entry::Occupied(entry) => (entry.get().clone(), false),
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                let flight = Arc::new(EnsureFlight {
                    result: Mutex::new(None),
                    notify: tokio::sync::Notify::new(),
                });
                entry.insert(flight.clone());
                (flight, true)
            }
        };
        if owner {
            let result = self
                .ensure_uncollapsed(root, depth)
                .await
                .map_err(|error| format!("{error:#}"));
            *flight.result.lock().await = Some(result.clone());
            flight.notify.notify_waiters();
            ensure_flights().remove(&key);
            return result.map_err(anyhow::Error::msg);
        }
        loop {
            let notified = flight.notify.notified();
            if let Some(result) = flight.result.lock().await.clone() {
                return result.map_err(anyhow::Error::msg);
            }
            notified.await;
        }
    }

    async fn ensure_uncollapsed(
        &self,
        root: RefU64,
        depth: usize,
    ) -> anyhow::Result<EnsureReceipt> {
        anyhow::ensure!(
            crate::options::data_face().is_read_through(),
            "DATA_FACE_INGEST_OWNS_CACHE"
        );
        let started = Instant::now();
        let root_snapshot = self.store.element_snapshot(root)?;
        let catalog = self.catalog.get()?;
        if !crate::options::store_mode().is_durable() {
            return Ok(EnsureReceipt {
                status: "skipped-memory".into(),
                requested: 1,
                sesno: root_snapshot.sesno,
                elapsed_ms: started.elapsed().as_millis(),
                ..EnsureReceipt::default()
            });
        }
        anyhow::ensure!(
            !root_snapshot.db_type.eq_ignore_ascii_case("CATA"),
            "CATALOGUE_NOT_PERSISTED"
        );

        let mut ordered = Vec::new();
        let mut seen = HashSet::new();
        push_limited(&mut ordered, &mut seen, root)?;

        let mut owner = root_snapshot.extraction.owner;
        while owner.is_valid() {
            let value = RefU64::from_two_nums(owner.word0, owner.word1);
            if !seen.insert(value) {
                break;
            }
            if ordered.len() >= 5_000 {
                anyhow::bail!("ENSURE_SCOPE_TOO_LARGE: scope exceeds 5000 elements");
            }
            ordered.push(value);
            owner = self.store.element_snapshot(value)?.extraction.owner;
        }

        let mut queue = VecDeque::from([(root, 0usize)]);
        while let Some((parent, level)) = queue.pop_front() {
            if level >= depth {
                continue;
            }
            for child in self.store.members(parent)? {
                if seen.contains(&child) {
                    continue;
                }
                if ordered.len() >= 5_000 {
                    anyhow::bail!("ENSURE_SCOPE_TOO_LARGE: scope exceeds 5000 elements");
                }
                seen.insert(child);
                ordered.push(child);
                queue.push_back((child, level + 1));
            }
        }

        let mut groups: BTreeMap<
            (i32, String, PathBuf, u32),
            (
                Vec<e3d_io::refno::RefNo>,
                Vec<e3d_io::uda_catalog::UdaDefinition>,
            ),
        > = BTreeMap::new();
        for refno in &ordered {
            let snapshot = self.store.element_snapshot(*refno)?;
            if snapshot.db_type.eq_ignore_ascii_case("CATA") {
                continue;
            }
            let entry = groups
                .entry((
                    snapshot.dbnum,
                    snapshot.db_type,
                    snapshot.file,
                    snapshot.sesno,
                ))
                .or_default();
            entry.0.push(snapshot.extraction.refno);
            entry.1.extend(
                snapshot
                    .explicit_attributes
                    .iter()
                    .filter(|attribute| attribute.is_uda)
                    .filter_map(|attribute| catalog.by_key(attribute.hash).cloned()),
            );
        }

        let mut result = EnsureReceipt {
            status: "queued".into(),
            requested: ordered.len(),
            sesno: root_snapshot.sesno,
            ..EnsureReceipt::default()
        };
        for ((dbnum, db_type, file, sesno), (refnos, mut definitions)) in groups {
            let source = ReadThroughSource {
                dbnum: dbnum as u32,
                file,
                sesno,
            };
            let open_source = source.clone();
            let (set, source) = tokio::task::spawn_blocking(move || {
                let schema = DirectSchema::shared()?;
                let set = open_pinned_set(
                    schema.as_ref(),
                    &open_source.file,
                    &db_type,
                    open_source.sesno,
                )?;
                Ok::<_, anyhow::Error>((set, open_source))
            })
            .await
            .context("ensure file-open task failed")??;
            let uda_keys = UdaKeyMap::from_catalog(&catalog);
            definitions.sort_by_key(|definition| definition.key);
            definitions.dedup_by_key(|definition| definition.key);
            let prerequisites = definitions
                .iter()
                .map(uda_definition_upsert)
                .collect::<Vec<_>>();
            let rendered =
                render_rows_with_catalog(&set, &source, &refnos, &uda_keys, Some(&catalog))?;
            self.spool.persist(
                self.snapshot_epoch,
                vec![(source.dbnum, source.sesno)],
                "element-ensure",
                rendered_transaction_batches(&rendered, &source, &prerequisites)?,
            )?;
            result.written += rendered.elements.len();
            result.cache_epoch = result.cache_epoch.max(u64::from(source.sesno));
            result.missing.extend(
                rendered
                    .missing
                    .iter()
                    .copied()
                    .map(|value| RefnoEnum::from(value).to_pdms_str()),
            );
        }
        if matches!(
            tokio::time::timeout(Duration::from_secs(2), self.spool.replay(&SUL_DB)).await,
            Ok(Ok(_))
        ) {
            result.status = "committed".into();
        }
        result.elapsed_ms = started.elapsed().as_millis();
        Ok(result)
    }

    /// Refresh only rows that are already present in the read-through cache.
    /// Missing elements become session-guarded tombstones; uncached elements
    pub async fn refresh_cached(&self) -> anyhow::Result<EnsureReceipt> {
        if !crate::options::store_mode().is_durable() {
            return Ok(EnsureReceipt {
                status: "skipped-memory".into(),
                ..EnsureReceipt::default()
            });
        }
        #[derive(serde::Deserialize)]
        struct CachedRow {
            id: Value,
            dbnum: i32,
        }
        let catalog = self.catalog.get()?;
        let started = Instant::now();
        let dbnums = self
            .membership
            .element_databases()
            .map(|db| db.dbnum)
            .collect::<Vec<_>>();
        if dbnums.is_empty() {
            return Ok(EnsureReceipt::default());
        }
        let mut response = SUL_DB
            .query(format!(
                "SELECT record::id(id) AS id, dbnum FROM pe WHERE dbnum IN {:?} AND !deleted;",
                dbnums
            ))
            .await?
            .check()?;
        let rows: Vec<CachedRow> = response.take(0)?;
        let mut groups: BTreeMap<(i32, String, PathBuf, u32), Vec<e3d_io::refno::RefNo>> =
            BTreeMap::new();
        let mut missing: BTreeMap<i32, Vec<String>> = BTreeMap::new();
        let mut definitions = Vec::new();
        for row in &rows {
            let Some((refno, id)) = value_as_refno_id(&row.id) else {
                continue;
            };
            match self.store.element_snapshot(refno) {
                Ok(snapshot)
                    if snapshot.db_type.eq_ignore_ascii_case("DESI")
                        || snapshot.db_type.eq_ignore_ascii_case("ISOD") =>
                {
                    definitions.extend(
                        snapshot
                            .explicit_attributes
                            .iter()
                            .filter(|attribute| attribute.is_uda)
                            .filter_map(|attribute| catalog.by_key(attribute.hash).cloned()),
                    );
                    groups
                        .entry((
                            snapshot.dbnum,
                            snapshot.db_type,
                            snapshot.file,
                            snapshot.sesno,
                        ))
                        .or_default()
                        .push(snapshot.extraction.refno);
                }
                Err(
                    DirectStoreError::NoSuchElement { .. }
                    | DirectStoreError::InvalidRefNo { .. }
                    | DirectStoreError::DbNotInMdb { .. },
                ) => {
                    missing.entry(row.dbnum).or_default().push(id);
                }
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "refresh-if-present could not read cached element {} safely: {error}",
                        refno
                    ));
                }
                Ok(_) => {}
            }
        }
        definitions.sort_by_key(|definition| definition.key);
        definitions.dedup_by_key(|definition| definition.key);
        let prerequisites = definitions
            .iter()
            .map(uda_definition_upsert)
            .collect::<Vec<_>>();

        let mut receipt = EnsureReceipt {
            requested: rows.len(),
            ..EnsureReceipt::default()
        };
        let uda_keys = UdaKeyMap::from_catalog(&catalog);
        for ((dbnum, db_type, file, sesno), refnos) in groups {
            let source = ReadThroughSource {
                dbnum: dbnum as u32,
                file,
                sesno,
            };
            let opened = source.clone();
            let (set, source) = tokio::task::spawn_blocking(move || {
                let schema = DirectSchema::shared()?;
                let set = open_pinned_set(schema.as_ref(), &opened.file, &db_type, opened.sesno)?;
                Ok::<_, anyhow::Error>((set, opened))
            })
            .await
            .context("refresh-if-present file-open task failed")??;
            let written = write_through_on_with_catalog_and_prerequisites(
                &SUL_DB,
                &set,
                &source,
                &refnos,
                &uda_keys,
                Some(catalog.clone()),
                &prerequisites,
            )
            .await?;
            receipt.written += written.written;
            receipt.skipped_stale += written.skipped_stale;
            receipt.cache_epoch = receipt.cache_epoch.max(written.cache_epoch);
            receipt.sesno = receipt.sesno.max(sesno);
            receipt.missing.extend(written.missing);
        }
        for (dbnum, ids) in missing {
            let deletion_sesno = self
                .membership
                .element_databases()
                .find(|db| db.dbnum == dbnum as u32)
                .and_then(|db| db.path.as_ref())
                .and_then(|path| aios_e3d_record::db_file_header::DbFileHeader::read(path).ok())
                .map(|header| header.latest_sesno())
                .unwrap_or_default();
            let (deleted, epoch) = super::read_through::ReadThroughCommitCoordinator::global()
                .soft_delete_missing(&SUL_DB, dbnum as u32, deletion_sesno, &ids)
                .await?;
            receipt.written += deleted;
            receipt.cache_epoch = receipt.cache_epoch.max(epoch);
            receipt.sesno = receipt.sesno.max(deletion_sesno);
        }
        receipt.elapsed_ms = started.elapsed().as_millis();
        Ok(receipt)
    }

    fn offer_backup(&self, snapshot: &DirectElementSnapshot, catalog: &UdaCatalog) -> &'static str {
        if !crate::options::store_mode().is_durable() {
            return "skipped-memory";
        }
        if snapshot.db_type.eq_ignore_ascii_case("CATA") {
            return "skipped-cata";
        }
        if crate::options::data_face() == crate::options::DataFace::Ingest {
            return "skipped-ingest";
        }
        let source = ReadThroughSource {
            dbnum: snapshot.dbnum as u32,
            file: snapshot.file.clone(),
            sesno: snapshot.sesno,
        };
        let durable = (|| -> anyhow::Result<()> {
            let schema = DirectSchema::shared()?;
            let set = open_pinned_set(
                schema.as_ref(),
                &source.file,
                &snapshot.db_type,
                source.sesno,
            )?;
            let prerequisites = snapshot
                .explicit_attributes
                .iter()
                .filter(|attribute| attribute.is_uda)
                .filter_map(|attribute| catalog.by_key(attribute.hash))
                .map(uda_definition_upsert)
                .collect::<Vec<_>>();
            let keys = UdaKeyMap::from_catalog(&catalog);
            let rendered = render_rows_with_catalog(
                &set,
                &source,
                &[snapshot.extraction.refno],
                &keys,
                Some(&catalog),
            )?;
            self.spool.persist(
                self.snapshot_epoch,
                vec![(source.dbnum, source.sesno)],
                "element",
                rendered_transaction_batches(&rendered, &source, &prerequisites)?,
            )?;
            Ok(())
        })();
        if let Err(error) = durable {
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut degraded) = self.stats.degraded.write() {
                *degraded = Some(format!("mirror spool persist failed: {error:#}"));
            }
            return "degraded";
        }
        match self.backup_tx.try_send(()) {
            Ok(()) => {
                self.stats.queued.fetch_add(1, Ordering::Relaxed);
                "queued"
            }
            Err(error) => {
                if let Ok(mut degraded) = self.stats.degraded.write() {
                    *degraded = Some(format!("mirror replay wake unavailable: {error}"));
                }
                "queued"
            }
        }
    }

    async fn run_backup_worker(
        stats: Arc<QueueStats>,
        spool: Arc<MirrorSpool>,
        mut rx: mpsc::Receiver<()>,
    ) {
        if !crate::options::store_mode().is_durable() {
            return;
        }
        while rx.recv().await.is_some() {
            let result = tokio::time::timeout(Duration::from_secs(2), spool.replay(&SUL_DB)).await;
            match result {
                Ok(Ok(_)) => {
                    stats.succeeded.fetch_add(1, Ordering::Relaxed);
                    stats.last_success_ms.store(now_ms(), Ordering::Relaxed);
                    if let Ok(mut degraded) = stats.degraded.write() {
                        *degraded = None;
                    }
                }
                Ok(Err(error)) => {
                    stats.failed.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut degraded) = stats.degraded.write() {
                        *degraded = Some(format!("{error:#}"));
                    }
                    log::warn!("element attribute backup degraded: {error:#}");
                }
                Err(_) => {
                    stats.failed.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut degraded) = stats.degraded.write() {
                        *degraded = Some("mirror replay exceeded 2 seconds".into());
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct ElementAttributeProvider {
    project: String,
    mdb: String,
    service: Arc<RwLock<Option<Arc<ElementAttributeService>>>>,
    reload: Arc<Mutex<()>>,
}

type ElementAttributeSlotWeak = std::sync::Weak<RwLock<Option<Arc<ElementAttributeService>>>>;

fn registered_attribute_slots() -> &'static std::sync::Mutex<Vec<ElementAttributeSlotWeak>> {
    static SLOTS: std::sync::OnceLock<std::sync::Mutex<Vec<ElementAttributeSlotWeak>>> =
        std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

static ATTR_INVALIDATION_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub async fn invalidate_all() -> usize {
    ATTR_INVALIDATION_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let slots: Vec<Arc<RwLock<Option<Arc<ElementAttributeService>>>>> = {
        let mut guard = registered_attribute_slots()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|weak| weak.strong_count() > 0);
        guard.iter().filter_map(|weak| weak.upgrade()).collect()
    };
    let mut cleared = 0usize;
    for slot in slots {
        let old = slot.write().await.take();
        if old.is_some() {
            cleared += 1;
        }
        drop(old);
    }
    cleared
}

impl ElementAttributeProvider {
    pub fn new(project: impl Into<String>, mdb: impl Into<String>) -> Self {
        let service = Arc::new(RwLock::new(None));
        {
            let mut slots = registered_attribute_slots()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots.retain(|weak| weak.strong_count() > 0);
            slots.push(Arc::downgrade(&service));
        }
        Self {
            project: project.into(),
            mdb: mdb.into(),
            service,
            reload: Arc::new(Mutex::new(())),
        }
    }

    pub async fn get(&self) -> anyhow::Result<Arc<ElementAttributeService>> {
        let cached = self.service.read().await.clone();
        if let Some(service) = cached {
            let probe = service.clone();
            if tokio::task::spawn_blocking(move || probe.is_current())
                .await
                .context("element attribute freshness probe failed")??
            {
                return Ok(service);
            }
        }
        let _reload = self.reload.lock().await;
        let cached = self.service.read().await.clone();
        if let Some(service) = cached {
            let probe = service.clone();
            if tokio::task::spawn_blocking(move || probe.is_current())
                .await
                .context("element attribute freshness recheck failed")??
            {
                return Ok(service);
            }
        }
        let stale = self.service.write().await.take();
        drop(stale);
        let gen_before = ATTR_INVALIDATION_GEN.load(std::sync::atomic::Ordering::Acquire);
        let project = self.project.clone();
        let mdb = self.mdb.clone();
        let (service, rx) =
            tokio::task::spawn_blocking(move || ElementAttributeService::open(&project, &mdb))
                .await
                .context("element attribute service initialization task failed")??;
        let service = Arc::new(service);
        // 代际在写锁里再比对，变了就不入槽。回放任务也只在入槽成功后启动：
        let mut slot = self.service.write().await;
        if ATTR_INVALIDATION_GEN.load(std::sync::atomic::Ordering::Acquire) == gen_before {
            tokio::spawn(ElementAttributeService::run_backup_worker(
                service.stats.clone(),
                service.spool.clone(),
                rx,
            ));
            *slot = Some(service.clone());
        }
        Ok(service)
    }

    pub async fn health(&self) -> ReadThroughHealth {
        match self.service.read().await.as_ref() {
            Some(service) => service.health(),
            None => ReadThroughHealth::default(),
        }
    }

    pub async fn cache_stats(&self) -> (Vec<i32>, usize) {
        self.service
            .read()
            .await
            .as_ref()
            .map(|service| {
                (
                    service.store.opened_dbnums(),
                    service.store.cached_elements(),
                )
            })
            .unwrap_or_default()
    }

    pub async fn refresh_cached(&self) -> anyhow::Result<EnsureReceipt> {
        self.get().await?.refresh_cached().await
    }
}

pub async fn refresh_cached(project: &str, mdb: &str) -> anyhow::Result<EnsureReceipt> {
    let (service, _rx) = tokio::task::spawn_blocking({
        let project = project.to_owned();
        let mdb = mdb.to_owned();
        move || ElementAttributeService::open(&project, &mdb)
    })
    .await
    .context("refresh-if-present service task failed")??;
    service.refresh_cached().await
}

fn value_as_refno_id(value: &Value) -> Option<(RefU64, String)> {
    if let Some(value) = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
    {
        let refno = RefU64::from(value);
        return Some((refno, refno.to_string()));
    }
    let raw = value.as_str()?;
    if let Some((word0, word1)) = raw.split_once('_') {
        let refno = RefU64::from_two_nums(word0.parse().ok()?, word1.parse().ok()?);
        return Some((refno, refno.to_string()));
    }
    let refno = RefU64::from(raw.parse::<u64>().ok()?);
    Some((refno, refno.to_string()))
}

// E3D distinguishes AREA and :AREA. The public name omits the leading
// colon, so a UDA and a system attribute can have identical display names.
fn sort_unique_attributes(attributes: &mut Vec<AttributeValue>) {
    attributes.sort_by(|a, b| (&a.name, a.is_uda).cmp(&(&b.name, b.is_uda)));
    attributes.dedup_by(|a, b| a.name == b.name && a.is_uda == b.is_uda);
}

fn identity_attribute(name: &str, value: Value) -> AttributeValue {
    let display = value.as_str().unwrap_or_default().to_owned();
    AttributeValue {
        name: name.to_owned(),
        value_type: "text".to_owned(),
        value,
        display,
        origin: "stored",
        is_uda: false,
        is_unset: false,
        editable: false,
    }
}

/// 把 E3D 会印出来的类型默认值补进抽取件。
/// `Tsfbreak false`、`Orrf Nulref`、`Duty unset`。文件直读只拿得到「这里没有值」
/// 三步与 e3d-io `e3d-descriptor describe` 同序：静态类型零 → 有已知运行时规则的
fn materialize_type_defaults(catalog: &NounCatalog, extraction: &mut ElementExtraction) {
    catalog.apply_static_defaults(extraction);
    catalog.apply_runtime_derived(extraction);
    catalog.apply_pseudo_defaults(extraction);
    catalog.apply_storage_aliases(extraction);
}

/// 没起过名的元素，`NAME` 的类型默认是 `unset`——但 E3D 从不印 `Name unset`，它当场
/// 编一个 `FTUBE 4 of BRANCH /C-OR-1R345-C`。那个全名要走属主链与兄弟序号，是 `FLNM`
fn is_unnamed_placeholder(attribute: &ExtractedAttribute) -> bool {
    attribute.name == "NAME" && attribute.status == AttributeExtractionStatus::CatalogDefault
}

/// 一个画不出行的属性，值不值得报一笔诊断。
/// 判据借 [`aios_e3d_record::direct_attmap::undecoded_reason`]，不在这里另写一份：同一个
fn undecoded_diagnostic(attribute: &ExtractedAttribute) -> Option<Value> {
    aios_e3d_record::direct_attmap::undecoded_reason(&attribute.status)
        .map(|reason| json!({ "name": attribute.name, "reason": reason }))
}

fn shape_conflict_json(conflict: aios_e3d_record::direct_attmap::ShapeConflict) -> Value {
    json!({
        "name": conflict.name,
        "found": conflict.found,
        "declared": conflict.declared,
    })
}

fn render_attribute(attribute: &ExtractedAttribute) -> Option<AttributeValue> {
    let is_uda = attribute.name.starts_with(':');
    let value = attribute.value.as_ref()?;
    let is_unset = descriptor_is_unset(value);
    let (value_type, value, display, editable) = descriptor_json(value);
    // E3D 运行时按规则算出来的伪属性值（圆口支路 HEADW=0、INCO 空串）：没有存储槽位，
    let derived = matches!(
        attribute.status,
        AttributeExtractionStatus::RuntimeDerived { .. }
    );
    let origin = match attribute.status {
        AttributeExtractionStatus::TemplateDefault => "schema-default",
        AttributeExtractionStatus::CatalogDefault if is_unset => "unset",
        AttributeExtractionStatus::CatalogDefault if is_uda => "uda-default",
        // noun 目录给的类型零：E3D 对没存过值的属性印的那个 `0` / `false` / `Nulref`。
        // 与 `schema-default`（noun 默认记录里存着的值）不同，这里文件与模板都没有值。
        AttributeExtractionStatus::CatalogDefault => "type-default",
        AttributeExtractionStatus::RuntimeDerived { .. } => "derived",
        AttributeExtractionStatus::DecodedExplicit if is_uda => "uda-stored",
        AttributeExtractionStatus::DecodedExplicit => "explicit",
        _ => "stored",
    };
    Some(AttributeValue {
        name: attribute.name.trim_start_matches(':').to_owned(),
        value_type,
        value,
        display,
        origin,
        is_uda,
        is_unset,
        editable: editable && !is_unset && !derived,
    })
}

fn descriptor_is_unset(value: &DescriptorValue) -> bool {
    matches!(value, DescriptorValue::Unset)
        || matches!(value, DescriptorValue::Word { raw: 0, text } if text.as_deref().is_none_or(str::is_empty))
}

fn descriptor_json(value: &DescriptorValue) -> (String, Value, String, bool) {
    use DescriptorValue as D;
    match value {
        D::Unset => ("unset".into(), Value::Null, "unset".into(), false),
        D::Bool(value) => ("bool".into(), json!(value), value.to_string(), true),
        D::Int(value) => ("int".into(), json!(value), value.to_string(), true),
        D::Real(value) => ("real".into(), json!(value), value.to_string(), true),
        D::Text(value) => ("text".into(), json!(value), value.clone(), true),
        D::RefNo(value) => ("ref".into(), json!(pdms(*value)), pdms(*value), true),
        // A stored zero WORD is native UNSET. Preserve the durable empty string
        D::Word { .. } if descriptor_is_unset(value) => {
            ("word".into(), json!(""), "unset".into(), false)
        }
        D::Word { raw, text } => {
            let value = text
                .clone()
                .or_else(|| e3d_attlib::db1_dehash(*raw))
                .unwrap_or_else(|| raw.to_string());
            ("word".into(), json!(value), value, true)
        }
        D::IntArray(value) => ("int-array".into(), json!(value), display_array(value), true),
        D::RealArray(value) if value.len() == 3 => {
            ("vec3".into(), json!(value), display_array(value), true)
        }
        D::RealArray(value) => (
            "real-array".into(),
            json!(value),
            display_array(value),
            true,
        ),
        D::RefNoArray(value) => {
            let values = value.iter().copied().map(pdms).collect::<Vec<_>>();
            ("ref-array".into(), json!(values), values.join(", "), true)
        }
        D::WordArray(value) => (
            "word-array".into(),
            json!(value),
            display_array(value),
            false,
        ),
        D::BoolArray(value) => (
            "bool-array".into(),
            json!(value),
            display_array(value),
            true,
        ),
        D::TextList(value) => (
            "text-array".into(),
            json!(value),
            display_array(value),
            true,
        ),
        D::RawWords(value) => (
            "raw-words".into(),
            json!(value),
            display_array(value),
            false,
        ),
    }
}

fn explicit_json(value: &ExplicitValue) -> (String, Value, String, bool) {
    match value {
        ExplicitValue::Integer(value) => ("int".into(), json!(value), value.to_string(), true),
        ExplicitValue::Real(value) => ("real".into(), json!(value), value.to_string(), true),
        ExplicitValue::Bool(value) => ("bool".into(), json!(value), value.to_string(), true),
        ExplicitValue::Text(value) => ("text".into(), json!(value), value.clone(), true),
        ExplicitValue::RefNo(value) => ("ref".into(), json!(pdms(*value)), pdms(*value), true),
        ExplicitValue::IntArray(value) => {
            ("int-array".into(), json!(value), display_array(value), true)
        }
        ExplicitValue::RealArray(value) => (
            "real-array".into(),
            json!(value),
            display_array(value),
            true,
        ),
        ExplicitValue::RefNoArray(value) => {
            let values = value.iter().copied().map(pdms).collect::<Vec<_>>();
            ("ref-array".into(), json!(values), values.join(", "), true)
        }
        ExplicitValue::TextList(value) => (
            "text-array".into(),
            json!(value),
            display_array(value),
            true,
        ),
        ExplicitValue::RawWords(value) => (
            "raw-words".into(),
            json!(value),
            display_array(value),
            false,
        ),
    }
}

fn display_array<T: std::fmt::Display>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn pdms(refno: e3d_io::refno::RefNo) -> String {
    format!("{}/{}", refno.word0, refno.word1)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(crate) fn uda_definition_upsert(definition: &e3d_io::uda_catalog::UdaDefinition) -> String {
    let id = RefU64::from_two_nums(definition.refno.word0, definition.refno.word1);
    let name =
        serde_json::to_string(&format!(":{}", definition.name)).unwrap_or_else(|_| "\"\"".into());
    let value_type = serde_json::to_string(definition.value_type.as_deref().unwrap_or(""))
        .unwrap_or_else(|_| "\"\"".into());
    format!(
        "UPSERT UDA:{id} MERGE {{ UKEY: {}, UDNA: {name}, DYUDNA: {name}, UTYP: {value_type} }};",
        definition.key as i32
    )
}

fn push_limited(
    ordered: &mut Vec<RefU64>,
    seen: &mut HashSet<RefU64>,
    refno: RefU64,
) -> anyhow::Result<()> {
    if seen.insert(refno) {
        anyhow::ensure!(
            ordered.len() < 5_000,
            "ENSURE_SCOPE_TOO_LARGE: scope exceeds 5000 elements"
        );
        ordered.push(refno);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_values_keep_json_shape_and_reference_spelling() {
        let (_, value, display, editable) = descriptor_json(&DescriptorValue::RefNoArray(vec![
            e3d_io::refno::RefNo::new(12, 34),
            e3d_io::refno::RefNo::new(56, 78),
        ]));
        assert_eq!(value, json!(["12/34", "56/78"]));
        assert_eq!(display, "12/34, 56/78");
        assert!(editable);
    }

    #[test]
    fn unset_is_null_and_not_editable() {
        let (kind, value, display, editable) = descriptor_json(&DescriptorValue::Unset);
        assert_eq!(kind, "unset");
        assert_eq!(value, Value::Null);
        assert_eq!(display, "unset");
        assert!(!editable);
    }

    #[test]
    fn pinned_reads_share_the_renderer_and_never_offer_backup() {
        let source = include_str!("element_attributes.rs");
        let read = source
            .split_once("pub fn read(&self, refno: RefU64)")
            .expect("read exists")
            .1
            .split_once("pub fn open_pinned(")
            .expect("open_pinned follows read").0;
        assert!(read.contains("self.render(snapshot, true)"), "{read}");

        let pinned = source
            .split_once("pub fn read_pinned(")
            .expect("read_pinned exists")
            .1
            .split_once("/// 把一份文件快照渲染成公开的属性行")
            .expect("render's doc follows read_pinned").0;
        assert!(pinned.contains("self.render(snapshot, false)"), "{pinned}");
        assert!(
            pinned.contains("return Ok(None);"),
            "不存在 → None，不是错误"
        );
        for forbidden in ["offer_backup", "spool", "SUL_DB", "store.element_snapshot"] {
            assert!(!pinned.contains(forbidden), "read_pinned 不得走当前时点会话或备份库: {forbidden}");
        }
        let render = source
            .split_once("fn render(")
            .expect("render exists")
            .1
            .split_once("pub async fn ensure(")
            .expect("ensure follows render").0;
        let call = format!("self.{}(", "offer_backup");
        assert_eq!(render.matches(call.as_str()).count(), 1, "offer_backup 只在 render 里出现一次");
        assert!(render.contains("if offer_backup {"));
    }

    #[test]
    fn empty_word_keeps_durable_empty_value_and_unset_display() {
        for text in [None, Some(String::new())] {
            let word = DescriptorValue::Word { raw: 0, text };
            assert!(descriptor_is_unset(&word));
            let (kind, value, display, editable) = descriptor_json(&word);
            assert_eq!(kind, "word");
            assert_eq!(value, json!(""));
            assert_eq!(display, "unset");
            assert!(!editable);
        }
        let (_, value, _, _) = descriptor_json(&DescriptorValue::Word {
            raw: 0,
            text: Some("OPEN".into()),
        });
        assert_eq!(value, json!("OPEN"));
    }

    fn valueless(name: &str, status: AttributeExtractionStatus) -> ExtractedAttribute {
        use e3d_io::record::template::{EncodedLocation, StorageDescriptor, StorageLayout};
        ExtractedAttribute {
            hash: 0,
            name: name.to_string(),
            storage_type_code: 0,
            semantic_type_code: None,
            semantic_size: None,
            semantics: None,
            layout: StorageLayout::Compact,
            storage: StorageDescriptor { storage_words: 0, location: EncodedLocation { raw: 0 }, flags: 0, },
            status,
            value: None,
        }
    }

    #[test]
    fn e3d_unset_never_becomes_a_diagnostic() {
        for status in [
            AttributeExtractionStatus::NonImplicit,
            AttributeExtractionStatus::DefaultRequired,
        ] {
            let attribute = valueless("DUTY", status);
            assert!(render_attribute(&attribute).is_none());
            assert_eq!(undecoded_diagnostic(&attribute), None);
        }
    }

    /// 真读不出来的照记，且带上原因——这一类才是 `complete=false` 要说的事。
    #[test]
    fn a_real_decode_failure_still_reports_its_reason() {
        let attribute = valueless(
            "SPREF",
            AttributeExtractionStatus::OutOfBounds {
                detail: "offset 12 + storage 4 exceeds implicit words 8".into(),
            },
        );
        assert!(render_attribute(&attribute).is_none());
        let diagnostic = undecoded_diagnostic(&attribute).expect("a real failure must be reported");
        assert_eq!(diagnostic["name"], "SPREF");
        assert!(
            diagnostic["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("OutOfBounds")),
            "{diagnostic}"
        );
    }

    fn valued(
        name: &str,
        status: AttributeExtractionStatus,
        value: DescriptorValue,
    ) -> ExtractedAttribute {
        ExtractedAttribute {
            hash: e3d_attlib::db1_hash(name.trim_start_matches(':')),
            value: Some(value),
            ..valueless(name, status)
        }
    }

    /// 拼作 `Nulref`），`origin` 记 `type-default`，界面由此知道它不是文件里的值；字与
    #[test]
    fn type_defaults_render_as_rows_e3d_would_print() {
        use AttributeExtractionStatus::CatalogDefault;
        let nulref = DescriptorValue::RefNo(e3d_io::refno::RefNo::new(0, 0));
        let empty_word = DescriptorValue::Word { raw: 0, text: None };
        let cases = [
            (
                "HEADW",
                DescriptorValue::Real(0.0),
                "real",
                "0",
                "type-default",
                false,
                true,
            ),
            (
                "BSTA",
                DescriptorValue::Int(0),
                "int",
                "0",
                "type-default",
                false,
                true,
            ),
            (
                "TSFBR",
                DescriptorValue::Bool(false),
                "bool",
                "false",
                "type-default",
                false,
                true,
            ),
            ("ORRF", nulref, "ref", "0/0", "type-default", false, true),
            ("HDMT", empty_word, "word", "unset", "unset", true, false),
            (
                "DESC",
                DescriptorValue::Unset,
                "unset",
                "unset",
                "unset",
                true,
                false,
            ),
        ];
        for (name, value, value_type, display, origin, is_unset, editable) in cases {
            let row = render_attribute(&valued(name, CatalogDefault, value))
                .unwrap_or_else(|| panic!("{name} 必须成行"));
            assert_eq!(
                (row.value_type.as_str(), row.display.as_str(), row.origin, row.is_unset, row.editable),
                (value_type, display, origin, is_unset, editable),
                "{name}"
            );
            assert!(!row.is_uda, "{name}");
        }
    }

    /// 字典 UDA 自带的默认值仍记 `uda-default`：那是 Dictionary 里声明的值，不是类型的零。
    #[test]
    fn a_uda_dictionary_default_keeps_its_own_origin() {
        let row = render_attribute(&valued(
            ":AREA",
            AttributeExtractionStatus::CatalogDefault,
            DescriptorValue::Int(100),
        ))
        .unwrap();
        assert_eq!(
            (row.name.as_str(), row.origin, row.is_uda, row.editable),
            ("AREA", "uda-default", true, true)
        );
        let mut rows = vec![row.clone(), identity_attribute("AREA", json!(0)), row];
        sort_unique_attributes(&mut rows);
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].is_uda);
        assert!(rows[1].is_uda);
        assert_eq!((rows[0].value.as_i64(), rows[1].value.as_i64()), (Some(0), Some(100)));
    }

    #[test]
    fn runtime_derived_rows_are_shown_but_not_editable() {
        let derived = |evaluator: &str| AttributeExtractionStatus::RuntimeDerived {
            evaluator: evaluator.into(),
        };
        let width = render_attribute(&valued("HEADW", derived("bran_circular_end_dimensions"), DescriptorValue::Real(0.0)))
        .unwrap();
        assert_eq!(
            (width.origin, width.display.as_str(), width.is_unset, width.editable),
            ("derived", "0", false, false)
        );
        let inco = render_attribute(&valued(
            "INCO",
            derived("design_qrofcn_absent_internal_points"),
            DescriptorValue::Text(String::new()),
        ))
        .unwrap();
        assert_eq!((inco.origin, inco.display.as_str(), inco.editable), ("derived", "", false));
    }

    #[test]
    fn an_unnamed_element_gets_no_name_row_until_flnm_lands() {
        use AttributeExtractionStatus::{CatalogDefault, Decoded};
        assert!(is_unnamed_placeholder(&valued(
            "NAME",
            CatalogDefault,
            DescriptorValue::Unset
        )));
        assert!(!is_unnamed_placeholder(&valued(
            "NAME",
            Decoded,
            DescriptorValue::Text("/1WCC1135/B1".into())
        )));
        assert!(!is_unnamed_placeholder(&valued(
            "DESC",
            CatalogDefault,
            DescriptorValue::Unset
        )));
    }

    fn tiny_bran_catalog() -> NounCatalog {
        let attribute = |name: &str, type_name: &str, is_pseudo: bool| {
            format!(
                r#"{{"name":"{name}","hash":{hash},"type":0,"typeName":"{type_name}","isArray":false,"maxSize":1,"trueSize":0,"isUda":false,"isPseudo":{is_pseudo},"hidden":false,"noClaim":false,"def":"e2/153"}}"#,
                hash = e3d_attlib::db1_hash(name)
            )
        };
        let attrs = [
            attribute("NAME", "STRING", true),
            attribute("DESC", "STRING", false),
            attribute("HBOR", "DOUBLE", false),
            attribute("HEADW", "DOUBLE", true),
            attribute("BSTA", "INTEGER", false),
            attribute("ORRF", "ELEMENT", false),
        ];
        let layout = format!(
            r#"[{{"noun":"BRANCH","short":"BRAN","hash":{hash},"base":"BRANCH","hard":"BRANCH","isUdet":false,"isPseudo":false,"isWorld":false,"isPrimary":true,"visible":true,"dbTypes":[1],"attrs":[{attrs}]}}]"#,
            hash = e3d_attlib::db1_hash("BRAN"),
            attrs = attrs.join(",")
        );
        let fields = format!(
            "{{{}}}",
            ["NAME", "DESC", "HBOR", "HEADW", "BSTA", "ORRF"]
                .iter()
                .map(|name| format!(
                    r#""{}":{{"name":"{name}","f":{{}}}}"#,
                    e3d_attlib::db1_hash(name)
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        NounCatalog::parse(&layout, &fields).unwrap()
    }

    /// 补类型默认值的三步与 e3d-io 同序，且只补目录里有的属性。
    /// 抢先成 `type-default`；没起过名的 NAME 拿到的是伪属性的类型零；描述符里有、
    #[test]
    fn type_defaults_follow_the_catalog_and_leave_descriptor_only_rows_alone() {
        use AttributeExtractionStatus::{CatalogDefault, Decoded, NonImplicit};
        let stored = |name: &str, value: DescriptorValue| valued(name, Decoded, value);
        let absent = |name: &str| ExtractedAttribute {
            hash: e3d_attlib::db1_hash(name),
            ..valueless(name, NonImplicit)
        };
        let refno = e3d_io::refno::RefNo::new(24383, 66459);
        let owner = e3d_io::refno::RefNo::new(24383, 1);
        let noun_hash = e3d_attlib::db1_hash("BRAN");
        let attributes = vec![
            absent("NAME"),
            absent("DESC"),
            stored("HBOR", DescriptorValue::Real(15.0)),
            absent("HEADW"),
            absent("BSTA"),
            absent("ORRF"),
            absent("UDTYPE"),
        ];
        let zero_loc = e3d_io::record::template::StorageDescriptor {
            storage_words: 0,
            location: e3d_io::record::template::EncodedLocation { raw: 0 },
            flags: 0,
        };
        let mut template = e3d_io::record::template::NounTemplate::new(noun_hash);
        template.attrs = attributes
            .iter()
            .map(|attr| e3d_io::record::template::TemplateAttr {
                hash: attr.hash,
                stride: 0,
                aux: 0,
                storage_type_code: 0,
                logical_count: 1,
                compact: zero_loc,
                wide: zero_loc,
                tail: Vec::new(),
                authoritative: true,
            })
            .collect();
        let parsed = e3d_io::record::element::ParsedElement {
            impl_len_words: 0,
            refno,
            noun_hash,
            owner,
            prefix_offset: 0,
            implicit_data: Vec::new(),
            members: Vec::new(),
            explicit_attributes: Vec::new(),
            record_end: 0,
            total_size: 0,
            text_format: e3d_io::record::text::TextFormat::Utf8,
        };
        let attlib = e3d_attlib::AttlibData {
            attributes: Vec::new(),
            atgtix_entries: Vec::new(),
            name_map: Default::default(),
            noun_attr_map: Default::default(),
            noun_attr_entries: Vec::new(),
            attr_defs: Vec::new(),
            attr_def_map: Default::default(),
            attr_semantics: Default::default(),
            catalogue_value_lists: Vec::new(),
        };
        let mut extraction = e3d_io::engine::extract_parsed_element_with_descriptors(refno, &parsed, &attlib, &template)
        .unwrap();
        extraction.owner = owner;
        extraction.noun_name = Some("BRAN".into());
        extraction.attributes = attributes;
        materialize_type_defaults(&tiny_bran_catalog(), &mut extraction);
        let status_and_value = |name: &str| {
            let attribute = extraction.find_attribute(name).unwrap();
            (attribute.status.clone(), attribute.value.clone())
        };
        assert_eq!(
            status_and_value("HEADW"),
            (
                AttributeExtractionStatus::RuntimeDerived {
                    evaluator: "bran_circular_end_dimensions".into(),
                },
                Some(DescriptorValue::Real(0.0))
            )
        );
        assert_eq!(status_and_value("BSTA"), (CatalogDefault, Some(DescriptorValue::Int(0))));
        assert_eq!(status_and_value("ORRF"), (CatalogDefault, Some(DescriptorValue::RefNo(e3d_io::refno::RefNo::new(0, 0)))));
        assert_eq!(status_and_value("DESC"), (CatalogDefault, Some(DescriptorValue::Unset)));
        assert_eq!(status_and_value("NAME"), (CatalogDefault, Some(DescriptorValue::Unset)));
        assert!(is_unnamed_placeholder(
            extraction.find_attribute("NAME").unwrap()
        ));
        assert_eq!(status_and_value("HBOR"), (Decoded, Some(DescriptorValue::Real(15.0))));
        assert_eq!(status_and_value("UDTYPE"), (NonImplicit, None));
    }

    /// E3D 印 `<长名> <值>`；值那一截按面板的拼法归一——`Nulref` 面板拼作 `0/0`，带单位
    fn panel_matches_e3d(display: &str, answer: &str) -> bool {
        if answer == "ZZE" {
            return false;
        }
        let value = answer
            .split_once(char::is_whitespace)
            .map_or("", |(_, tail)| tail.trim());
        let value = if value.eq_ignore_ascii_case("nulref") {
            "0/0"
        } else {
            value
        };
        let unitless = value.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        if let (Ok(ours), Ok(theirs)) = (display.trim().parse::<f64>(), unitless.parse::<f64>()) {
            return ours == theirs;
        }
        display.trim().eq_ignore_ascii_case(value)
    }

    #[test]
    fn panel_and_e3d_agree_on_type_defaults_however_e3d_spells_them() {
        assert!(panel_matches_e3d("0", "HeadWidth 0mm"));
        assert!(panel_matches_e3d("0", "TPressure 0pascal"));
        assert!(panel_matches_e3d("0", "Bstatus 0"));
        assert!(panel_matches_e3d("false", "Tsfbreak false"));
        assert!(panel_matches_e3d("0/0", "Orrf Nulref"));
        assert!(panel_matches_e3d("unset", "Duty unset"));
        assert!(panel_matches_e3d("", "Inco"));
        assert!(!panel_matches_e3d("0", "HeadWidth 100mm"));
        assert!(!panel_matches_e3d("unset", "Bstatus 0"));
        assert!(!panel_matches_e3d("0", "ZZE"));
    }

    #[tokio::test]
    async fn element_attribute_provider_drops_stale_service_when_is_current_false_and_invalidate_all_clears_slot()
     {
        use crate::e3d_direct::direct_store::DirectSchema;
        use crate::e3d_direct::mdb_membership::MdbDatabase;
        use crate::e3d_direct::mdb_route_directory::MdbRouteDirectory;

        let _invalidate_all_tests =
            crate::e3d_direct::mdb_read_store::invalidate_all_test_guard();
        let _remove_test_provider = crate::e3d_direct::mdb_read_store::RemoveTestProvider::new(
            "attr-provider-drop-test",
            "ALL",
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let dbnum = 9221_u32;
        const WORDS_PER_PAGE: u32 = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
        let db_path = tmp.path().join(format!("tst{dbnum}_0001"));
        {
            let put = |page: &mut [u8], off: usize, val: u32| {
                page[off..off + 4].copy_from_slice(&val.to_be_bytes());
            };
            let word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
            let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
            put(&mut pages[0], 0x04, 2);
            put(&mut pages[0], 0x08, dbnum);
            put(&mut pages[0], 0x20, e3d_attlib::db1_hash("DESI"));
            put(&mut pages[0], 0x28, 1);
            put(&mut pages[0], 0x2C, 1);
            put(&mut pages[0], 0x30, 1);
            put(&mut pages[0], 0x34, WORDS_PER_PAGE);
            put(&mut pages[0], 0x38, word0);
            put(&mut pages[1], 0x00, 3);
            put(&mut pages[1], 0x04, u32::MAX);
            put(&mut pages[1], 0x0C, 10);
            put(&mut pages[1], 0x1C, 2);
            put(&mut pages[1], 0x20, 1);
            put(&mut pages[2], 0x00, 5);
            for (index, value) in [13_387_743_u32, 0, 2, 2, 0, 53].into_iter().enumerate() {
                put(&mut pages[2], (index + 1) * 4, value);
            }
            for (index, value) in [word0, 42_u32, 3, (20_u32 << 12) | 1]
                .into_iter()
                .enumerate()
            {
                put(&mut pages[2], (7 + index) * 4, value);
            }
            put(&mut pages[3], 0x00, 7);
            for (index, value) in [11_u32, word0, 42, 0x000A_AA01, 0, 0, 0, 0, 0, 0, 0]
                .into_iter()
                .enumerate()
            {
                put(&mut pages[3], 40 + index * 4, value);
            }
            std::fs::write(&db_path, pages.concat()).expect("write synthetic db");
        }

        let pack = e3d_io::schema::SchemaPack::open_version(e3d_io::bundled_schema_root(), "e3d31")
            .expect("bundled schema pack");
        let templates = pack.attlib().expect("attlib").parent().expect("template dir").to_path_buf();
        let schema = Arc::new(DirectSchema::open(&templates).expect("schema opens"));
        let dbs = vec![MdbDatabase {
            dbnum,
            styp: 1,
            proj: 0,
            declared_project_code: None,
            name: format!("/TST/D{dbnum}"),
            path: Some(db_path.clone()),
            project: Some("attr-provider-drop-test".into()),
            shadowed: Vec::new(),
        }];
        let directory =
            MdbRouteDirectory::from_databases("attr-provider-drop-test", "ALL", &dbs, &templates);
        let membership = Arc::new(MdbMembership::test_with_databases(
            "attr-provider-drop-test",
            "ALL",
            dbs,
        ));
        let reader = MdbReadProvider::install_for_tests(
            "attr-provider-drop-test",
            "ALL",
            membership.clone(),
            schema.clone(),
            directory,
        )
        .expect("install test provider");
        let store = reader.view().expect("view");
        let word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
        let refno = RefU64::from_two_nums(word0, 42);
        store.element(refno).expect("element").parsed().expect("warm open");
        assert_eq!(store.opened_dbnums(), vec![9221]);

        let catalog =
            super::super::uda_catalog_provider::UdaCatalogProvider::shared(&membership, schema);
        let spool =
            Arc::new(MirrorSpool::open(tmp.path().join("spool"), 1024 * 1024).expect("spool"));
        let (backup_tx, _backup_rx) = mpsc::channel(4);
        let snapshot_epoch = store.epoch;
        let svc = Arc::new(ElementAttributeService {
            project: "attr-provider-drop-test".into(),
            mdb: "/ALL".into(),
            store,
            reader: reader.clone(),
            catalog: catalog.clone(),
            membership: membership.clone(),
            backup_tx: backup_tx.clone(),
            spool: spool.clone(),
            stats: Arc::new(QueueStats::default()),
            snapshot_epoch,
        });
        let provider = ElementAttributeProvider::new("attr-provider-drop-test", "ALL");
        *provider.service.write().await = Some(svc.clone());
        let weak_svc = Arc::downgrade(&svc);
        drop(svc);
        assert_eq!(weak_svc.strong_count(), 1);

        std::fs::remove_file(&db_path).expect("remove db file to simulate share disconnect");
        assert!(!weak_svc.upgrade().unwrap().is_current().unwrap_or(false), "removed file makes is_current() false");
        let mut provider = provider;
        provider.project = "nonexistent-share-offline-project".into();
        let err = provider
            .get()
            .await
            .err()
            .expect("open must fail when file/project unavailable");
        let _ = err;
        assert!(
            provider.service.read().await.is_none(),
            "stale attribute service slot must be cleared on failed open"
        );
        assert_eq!(
            weak_svc.strong_count(),
            0,
            "stale ElementAttributeService (and its DbSet File handles) must be dropped immediately"
        );
        let _ = crate::e3d_direct::mdb_read_store::invalidate_all();

        let store2 = reader.view().expect("view2");
        let svc2 = Arc::new(ElementAttributeService {
            project: "attr-provider-drop-test".into(),
            mdb: "/ALL".into(),
            store: store2,
            reader: reader.clone(),
            catalog,
            membership,
            backup_tx,
            spool,
            stats: Arc::new(QueueStats::default()),
            snapshot_epoch,
        });
        *provider.service.write().await = Some(svc2.clone());
        let weak_svc2 = Arc::downgrade(&svc2);
        drop(svc2);
        assert!(invalidate_all().await >= 1);
        assert!(provider.service.read().await.is_none());
        assert_eq!(weak_svc2.strong_count(), 0);
    }
}

#[path = "colour_facts.rs"]
mod colour_facts;
pub use colour_facts::colour_facts;
