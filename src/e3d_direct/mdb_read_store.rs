//! Shared, immutable HTTP read views. Refresh replaces only changed DbSet slots.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use aios_core::{NamedAttrMap, RefU64};
use e3d_io::db_element::{DbElement, DbElementError, DbMetadata, DbSet};
use e3d_io::record::explicit::ExplicitValue;

use super::direct_store::{
    DbPin, DirectElementSnapshot, DirectSchema, DirectStore, DirectStoreError,
};
use super::mdb_membership::MdbMembership;
use super::mdb_route_directory::MdbRouteDirectory;
use aios_e3d_record::refno_route::{refno_dbnum, to_refno};

pub struct MdbReadStore {
    set: Arc<DbSet>,
    directory: Arc<MdbRouteDirectory>,
    pub epoch: u64,
    // Existing explicit global-name index, outside point/attribute/tree navigation.
    indexes: DirectStore,
}

/// 树行一次取齐的字段：noun、存的名字、属主、成员原序——**不走描述符抽取**。
/// 展开一层只对每个成员要这四样，而它们都在已解析记录里（noun_hash / 显式 NAME /
/// members 等价：`generation_root` 的 P2-1 对拍在真库上逐条比过 `element_type` /
/// `stored_name` / `member_refnos` 与 attmap 输出。
pub struct TreeNodeParts {
    pub noun: String,
    /// 显式 NAME 原文（未 trim）；没存名字是空串——回落到 noun 是调用方的事。
    pub name: String,
    pub owner: RefU64,
    /// 成员 refno，文件原序，空槽已滤——与 [`MdbReadStore::members`] 同一口径。
    pub members: Vec<RefU64>,
}

impl MdbReadStore {
    fn new(
        schema: Arc<DirectSchema>,
        directory: Arc<MdbRouteDirectory>,
        set: Arc<DbSet>,
        epoch: u64,
    ) -> Self {
        Self {
            set,
            epoch,
            indexes: DirectStore::new(schema, directory.clone()),
            directory,
        }
    }

    pub fn dbnum_of(&self, refno: RefU64) -> Result<i32, DirectStoreError> {
        let dbnum = refno_dbnum(refno).ok_or_else(|| DirectStoreError::InvalidRefNo {
            refno: refno.to_string(),
        })?;
        if !self.directory.contains(dbnum)
            && !self
                .directory
                .declared_without_file()
                .any(|(id, _)| id == dbnum)
        {
            return Err(DirectStoreError::DbNotInMdb {
                dbnum: dbnum as i32,
                refno: refno.to_string(),
            });
        }
        Ok(dbnum as i32)
    }

    /// Membership validation and handle construction do not perform file I/O.
    pub fn element(&self, refno: RefU64) -> Result<DbElement, DirectStoreError> {
        let dbnum = self.dbnum_of(refno)?;
        self.directory
            .route_dbno(dbnum as u32)
            .map_err(|_| DirectStoreError::NoFileForDbnum { dbnum })?;
        Ok(self.set.element(to_refno(refno)))
    }

    pub fn element_snapshot(
        &self,
        refno: RefU64,
    ) -> Result<DirectElementSnapshot, DirectStoreError> {
        let element = self.element(refno)?;
        let dbnum = element.db_no();
        let extraction = element
            .extraction()
            .map_err(|error| domain_error(dbnum, error))?;
        let parsed = element
            .parsed()
            .map_err(|error| domain_error(dbnum, error))?;
        let metadata = self.metadata(dbnum)?;
        Ok(DirectElementSnapshot {
            dbnum: dbnum as i32,
            db_type: metadata.db_type,
            file: metadata.source.file,
            sesno: metadata.source.sesno,
            extraction: (*extraction).clone(),
            explicit_attributes: parsed.explicit_attributes.clone(),
        })
    }

    pub fn named_attmap(&self, refno: RefU64) -> Result<NamedAttrMap, DirectStoreError> {
        let element = self.element(refno)?;
        let extraction = element
            .extraction()
            .map_err(|error| domain_error(element.db_no(), error))?;
        aios_e3d_record::direct_attmap::to_named_attmap(&extraction, self.set.attlib())
            .map(|attrs| attrs.map)
            .map_err(|source| DirectStoreError::Convert {
                refno: refno.to_string(),
                source,
            })
    }

    /// 读一个元素的显式 int 数组属性（按属性名），没写就 `None`。
    /// `element.parsed()` 已经调过 `engine.resolve_hunks`（`e3d_io::db_element` 的
    /// [`super::direct_store::DirectStore::explicit_int_array`] 逐字相同，两处必须一起改。
    pub fn explicit_int_array(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<Vec<i32>>, DirectStoreError> {
        let element = self.element(refno)?;
        let parsed = element
            .parsed()
            .map_err(|error| domain_error(element.db_no(), error))?;
        let hash = e3d_attlib::db1_hash(attr);
        parsed
            .explicit_attributes
            .iter()
            .find(|attribute| attribute.hash == hash)
            .map(|attribute| match &attribute.value {
                ExplicitValue::IntArray(words) => Ok(words.clone()),
                ExplicitValue::RawWords(words) => {
                    Ok(words.iter().map(|word| *word as i32).collect())
                }
                // 属性存在但不是数组：显式报错让上层记 `ScoselEvalFailed`，不交空数组以免被
                // `words.is_empty()` 当成「空规则组」吞掉。
                other => Err(DirectStoreError::Extract {
                    refno: refno.to_string(),
                    detail: format!("属性 {attr} 存在但不是整数数组（实际为 {other:?}）"),
                }),
            })
            .transpose()
    }

    pub fn members(&self, refno: RefU64) -> Result<Vec<RefU64>, DirectStoreError> {
        let element = self.element(refno)?;
        Ok(element
            .member_refnos()
            .map_err(|error| domain_error(element.db_no(), error))?
            .into_iter()
            .filter(|member| member.is_valid())
            .map(|member| RefU64::from_two_nums(member.word0, member.word1))
            .collect())
    }

    /// 一个元素的树行字段，一份记录解析全出——零描述符抽取。
    pub fn tree_node_parts(&self, refno: RefU64) -> Result<TreeNodeParts, DirectStoreError> {
        let element = self.element(refno)?;
        let parsed = element
            .parsed()
            .map_err(|error| domain_error(element.db_no(), error))?;
        let noun = element
            .element_type()
            .map_err(|error| domain_error(element.db_no(), error))?;
        let name = element
            .stored_name()
            .map_err(|error| domain_error(element.db_no(), error))?
            .unwrap_or_default();
        Ok(TreeNodeParts {
            noun,
            name,
            owner: RefU64::from_two_nums(parsed.owner.word0, parsed.owner.word1),
            members: parsed
                .members
                .iter()
                .filter(|member| member.is_valid())
                .map(|member| RefU64::from_two_nums(member.word0, member.word1))
                .collect(),
        })
    }

    pub fn metadata(&self, dbnum: u32) -> Result<DbMetadata, DirectStoreError> {
        self.directory
            .route_dbno(dbnum)
            .map_err(|_| DirectStoreError::NoFileForDbnum {
                dbnum: dbnum as i32,
            })?;
        self.set
            .metadata(dbnum)
            .map_err(|error| domain_error(dbnum, error))
    }

    pub fn opened_dbnums(&self) -> Vec<i32> {
        self.set
            .db_numbers()
            .into_iter()
            .map(|dbnum| dbnum as i32)
            .collect()
    }
    pub fn cached_elements(&self) -> usize {
        self.set.cached_element_count()
    }

    pub fn indexes(
        &self,
        dbnum: i32,
    ) -> Result<Arc<aios_e3d_record::direct_index::DbIndexes>, DirectStoreError> {
        let metadata = self.metadata(dbnum as u32)?;
        self.indexes.pin(DbPin {
            dbnum,
            db_type: metadata.db_type,
            file: metadata.source.file,
            sesno: Some(metadata.source.sesno),
        });
        self.indexes.indexes(dbnum)
    }
}

fn domain_error(dbnum: u32, error: DbElementError) -> DirectStoreError {
    match error {
        DbElementError::NotFound { refno, dbno, sesno } => DirectStoreError::NoSuchElement {
            refno: format!("{}/{}", refno.word0, refno.word1),
            dbnum: dbno as i32,
            sesno: Some(sesno),
        },
        DbElementError::DbNumberMismatch {
            file,
            expected,
            actual,
        } => DirectStoreError::DbNumberMismatch {
            file,
            dbnum: expected as i32,
            actual: actual as i32,
        },
        DbElementError::DbNotRegistered { dbno } => {
            DirectStoreError::NoFileForDbnum { dbnum: dbno as i32 }
        }
        error => DirectStoreError::Session {
            dbnum: dbnum as i32,
            detail: error.to_string(),
        },
    }
}

pub struct MdbReadProvider {
    pub membership: Arc<MdbMembership>,
    pub schema: Arc<DirectSchema>,
    directory: Arc<MdbRouteDirectory>,
    current: Mutex<Arc<MdbReadStore>>,
}

type Providers = HashMap<(String, String), Arc<MdbReadProvider>>;
fn providers() -> &'static Mutex<Providers> {
    static PROVIDERS: OnceLock<Mutex<Providers>> = OnceLock::new();
    PROVIDERS.get_or_init(Default::default)
}

fn init_locks() -> &'static Mutex<HashMap<(String, String), Arc<Mutex<()>>>> {
    static INIT_LOCKS: OnceLock<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>> =
        OnceLock::new();
    INIT_LOCKS.get_or_init(Default::default)
}

impl MdbReadProvider {
    pub fn shared(project: &str, mdb: &str) -> anyhow::Result<Arc<Self>> {
        let key = (project.to_string(), mdb.trim_start_matches('/').to_string());
        if let Some(provider) = providers()
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?
            .get(&key)
            .cloned()
        {
            return Ok(provider);
        }

        let key_lock = {
            let mut locks = init_locks()
                .lock()
                .map_err(|_| anyhow::anyhow!("MDB provider init lock map poisoned"))?;
            locks.entry(key.clone()).or_default().clone()
        };
        let _init_guard = key_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB provider init lock poisoned"))?;

        if let Some(provider) = providers()
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?
            .get(&key)
            .cloned()
        {
            return Ok(provider);
        }

        let option = aios_core::get_db_option();
        let membership = super::mdb_membership::get(project, mdb)
            .map(Ok)
            .unwrap_or_else(|| {
                super::mdb_membership::resolve(option, project, mdb).map(Arc::new)
            })?;
        let schema = DirectSchema::shared()?;
        let mut directory = MdbRouteDirectory::from_membership(&membership, schema.template_dir());
        // 依赖目录来自 MDB 闭包里的每个项目（ADR-078 D4），不再是 `included_projects`。
        for project in super::project_paths::project_names(option) {
            if let Some(root) = super::project_paths::resolve_project_root(option, &project) {
                directory.add_dependency_dir(&project, &root);
            }
        }
        anyhow::ensure!(!directory.is_empty(), "MDB {mdb} has no readable routes");
        let provider = Self::assemble(membership, schema, Arc::new(directory));
        let mut providers = providers()
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?;
        Ok(providers.entry(key).or_insert(provider).clone())
    }

    /// Test seam: a provider over an explicit route directory, registered under `(project, mdb)`
    /// so `shared` / `invalidate_cached` / `cache_stats` resolve to it. Reads no SYS database and
    /// no `DbOption`, scans no dependency directory. Replaces an earlier provider under the same
    /// key; callers own the key. `tests/shared_read_view_invalidation.rs` is the consumer.
    #[doc(hidden)]
    pub fn install_for_tests(
        project: &str,
        mdb: &str,
        membership: Arc<MdbMembership>,
        schema: Arc<DirectSchema>,
        directory: MdbRouteDirectory,
    ) -> anyhow::Result<Arc<Self>> {
        anyhow::ensure!(!directory.is_empty(), "MDB {mdb} has no readable routes");
        let provider = Self::assemble(membership, schema, Arc::new(directory));
        providers()
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?
            .insert(
                (project.to_string(), mdb.trim_start_matches('/').to_string()),
                provider.clone(),
            );
        Ok(provider)
    }

    /// Epoch 1 over an empty pooled set: the first `view()` opens nothing until an element is read.
    fn assemble(
        membership: Arc<MdbMembership>,
        schema: Arc<DirectSchema>,
        directory: Arc<MdbRouteDirectory>,
    ) -> Arc<Self> {
        let set = Arc::new(
            DbSet::with_resolver(
                schema.shared_attlib(),
                Box::new(directory.as_ref().clone()),
            )
            .with_element_cache_limit(crate::options::mdb_read_cache_max_entries()),
        );
        let current = Arc::new(MdbReadStore::new(schema.clone(), directory.clone(), set, 1));
        Arc::new(Self {
            membership,
            schema,
            directory,
            current: Mutex::new(current),
        })
    }

    pub fn view(&self) -> anyhow::Result<Arc<MdbReadStore>> {
        let mut snapshot = self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB view lock poisoned"))?
            .clone();
        for _ in 0..4 {
            let sources = snapshot.set.opened_sources()?;
            let changed = changed_source_dbnums(&sources);
            if changed.is_empty() {
                return Ok(snapshot);
            }
            let mut current = self
                .current
                .lock()
                .map_err(|_| anyhow::anyhow!("MDB view lock poisoned"))?;
            if current.epoch == snapshot.epoch {
                self.replace_changed(&mut current, &changed)?;
                return Ok(current.clone());
            }
            snapshot = current.clone();
        }
        let mut current = self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB view lock poisoned"))?;
        let sources = current.set.opened_sources()?;
        let changed = changed_source_dbnums(&sources);
        self.replace_changed(&mut current, &changed)?;
        Ok(current.clone())
    }

    fn replace_changed(
        &self,
        current: &mut Arc<MdbReadStore>,
        changed: &HashSet<u32>,
    ) -> anyhow::Result<()> {
        if changed.is_empty() {
            return Ok(());
        }
        let set = Arc::new(
            current
                .set
                .fork_without(changed, Box::new(self.directory.as_ref().clone()))?,
        );
        *current = Arc::new(MdbReadStore::new(
            self.schema.clone(),
            self.directory.clone(),
            set,
            current.epoch + 1,
        ));
        Ok(())
    }
}

pub(crate) fn view_check_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("AIOS_REMOTE_IO_PERMITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(16)
            .clamp(1, 32);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("mdb-view-chk-{index}"))
            .build()
            .expect("build mdb view check thread pool")
    })
}

fn changed_source_dbnums(sources: &[(u32, e3d_io::db_element::DbSource)]) -> HashSet<u32> {
    use rayon::prelude::*;

    if sources.len() <= 2 {
        sources
            .iter()
            .filter(|(_, source)| !source.is_current().unwrap_or(false))
            .map(|(dbnum, _)| *dbnum)
            .collect()
    } else {
        view_check_pool().install(|| {
            sources
                .par_iter()
                .filter(|(_, source)| !source.is_current().unwrap_or(false))
                .map(|(dbnum, _)| *dbnum)
                .collect()
        })
    }
}

pub fn invalidate_cached(project: &str, mdb: &str, dbnum: u32) -> anyhow::Result<()> {
    let provider = providers()
        .lock()
        .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?
        .get(&(project.to_string(), mdb.trim_start_matches('/').to_string()))
        .cloned();
    if let Some(provider) = provider {
        let mut current = provider
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB view lock poisoned"))?;
        provider.replace_changed(&mut current, &HashSet::from([dbnum]))?;
    }
    Ok(())
}

/// 释放进程内所有共享读视图已打开的库文件句柄（在共享盘失联 / 重挂时调用，
pub fn invalidate_all() -> anyhow::Result<usize> {
    let snapshot: Vec<Arc<MdbReadProvider>> = providers()
        .lock()
        .map_err(|_| anyhow::anyhow!("MDB provider lock poisoned"))?
        .values()
        .cloned()
        .collect();
    let mut dropped = 0usize;
    let mut old_stores = Vec::new();
    for provider in snapshot {
        let mut current = provider
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("MDB view lock poisoned"))?;
        let opened: HashSet<u32> = current.set.db_numbers().into_iter().collect();
        if !opened.is_empty() {
            dropped += opened.len();
            old_stores.push(current.clone());
            provider.replace_changed(&mut current, &opened)?;
        }
    }
    drop(old_stores);
    Ok(dropped)
}

/// `/health.model_cache.mdb_read_store` 的非阻塞聚合快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct MdbReadCacheHealth {
    pub providers: usize,
    pub opened_dbnums: usize,
    pub cached_elements: usize,
    pub max_entries: usize,
}

/// 汇总进程内所有已装载 `MdbReadProvider` 的打开库数与缓存元素数；任何锁争用时返回 `None`。
pub fn all_cache_stats() -> Option<MdbReadCacheHealth> {
    let snapshot: Vec<Arc<MdbReadProvider>> = {
        let guard = providers().try_lock().ok()?;
        guard.values().cloned().collect()
    };
    let mut health = MdbReadCacheHealth {
        providers: snapshot.len(),
        max_entries: crate::options::mdb_read_cache_max_entries(),
        ..Default::default()
    };
    for provider in snapshot {
        let view = provider.current.try_lock().ok()?;
        health.opened_dbnums += view.set.db_numbers().len();
        health.cached_elements += view.cached_elements();
    }
    Some(health)
}

/// Observability only. Health must not create a provider, check source files,
/// or block while a provider is initializing or refreshing its view.
pub fn cache_stats(project: &str, mdb: &str) -> (Vec<i32>, usize) {
    let Ok(providers) = providers().try_lock() else {
        return Default::default();
    };
    let Some(provider) = providers
        .get(&(project.to_string(), mdb.trim_start_matches('/').to_string()))
        .cloned()
    else {
        return Default::default();
    };
    drop(providers);
    provider
        .current
        .try_lock()
        .ok()
        .map(|view| (view.opened_dbnums(), view.cached_elements()))
        .unwrap_or_default()
}

/// 串行化会调用进程级 `invalidate_all` 的测试。
/// 守卫本身不包着 `MutexGuard`：`#[tokio::test]` 的 future 必须是 `Send`，
/// 标准库的锁守卫不是。临界区只在改标志时拿锁，测试体里可以跨 `.await` 拿着这个守卫。
#[cfg(test)]
#[must_use]
pub(crate) struct InvalidateAllTestGuard;

#[cfg(test)]
struct InvalidateAllTestLock {
    held: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
}

#[cfg(test)]
static INVALIDATE_ALL_TEST_LOCK: InvalidateAllTestLock = InvalidateAllTestLock {
    held: std::sync::Mutex::new(false),
    wake: std::sync::Condvar::new(),
};

#[cfg(test)]
pub(crate) fn invalidate_all_test_guard() -> InvalidateAllTestGuard {
    let mut held = INVALIDATE_ALL_TEST_LOCK
        .held
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *held {
        held = INVALIDATE_ALL_TEST_LOCK
            .wake
            .wait(held)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    *held = true;
    InvalidateAllTestGuard
}

#[cfg(test)]
impl Drop for InvalidateAllTestGuard {
    fn drop(&mut self) {
        let mut held = INVALIDATE_ALL_TEST_LOCK
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *held = false;
        INVALIDATE_ALL_TEST_LOCK.wake.notify_one();
    }
}

/// 测试结束（含断言失败）时从进程级 provider 表摘掉自己的键。
#[cfg(test)]
#[must_use]
pub(crate) struct RemoveTestProvider {
    key: (String, String),
}

#[cfg(test)]
impl RemoveTestProvider {
    pub(crate) fn new(project: &str, mdb: &str) -> Self {
        Self {
            key: (
                project.to_string(),
                mdb.trim_start_matches('/').to_string(),
            ),
        }
    }
}

#[cfg(test)]
impl Drop for RemoveTestProvider {
    fn drop(&mut self) {
        providers()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e3d_direct::mdb_membership::MdbDatabase;

    fn write_minimal_db_header(dir: &std::path::Path, name: &str, dbnum: u32) -> std::path::PathBuf {
        let mut page = [0_u8; 64];
        let put = |buf: &mut [u8; 64], off: usize, val: u32| {
            buf[off..off + 4].copy_from_slice(&val.to_be_bytes());
        };
        put(&mut page, 0x04, 2);
        put(&mut page, 0x08, dbnum);
        put(&mut page, 0x20, e3d_attlib::db1_hash("DESI"));
        put(&mut page, 0x24, u32::MAX);
        put(&mut page, 0x28, 4);
        put(&mut page, 0x2C, 1);
        put(&mut page, 0x30, 4);
        put(&mut page, 0x34, 512);
        put(&mut page, 0x38, (dbnum & 0x1FFF) | (1 << 13));
        let path = dir.join(name);
        std::fs::write(&path, page).expect("write fake header");
        path
    }

    #[test]
    fn cache_stats_never_blocks_when_providers_or_view_lock_is_held() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = write_minimal_db_header(tmp.path(), "tst9001_0001", 9001);
        let pack = e3d_io::schema::SchemaPack::open_version(
            e3d_io::bundled_schema_root(),
            "e3d31",
        )
        .expect("bundled schema pack");
        let templates = pack.attlib().expect("attlib").parent().expect("template dir").to_path_buf();
        let schema = Arc::new(DirectSchema::open(&templates).expect("schema opens"));
        let directory = MdbRouteDirectory::from_databases(
            "cache-stats-test",
            "ALL",
            &[MdbDatabase {
                dbnum: 9001,
                styp: 1,
                proj: 0,
                declared_project_code: None,
                name: "/TST/DESI".into(),
                path: Some(db_path),
                project: Some("cache-stats-test".into()),
                shadowed: Vec::new(),
            }],
            &templates,
        );
        let provider = MdbReadProvider::install_for_tests(
            "cache-stats-test",
            "ALL",
            Arc::new(MdbMembership::default()),
            schema,
            directory,
        )
        .expect("install test provider");

        assert_eq!(cache_stats("cache-stats-test", "ALL"), (Vec::new(), 0));

        // 1. Hold provider.current lock: cache_stats must return immediately without blocking.
        let view_guard = provider.current.lock().expect("lock view");
        assert_eq!(cache_stats("cache-stats-test", "ALL"), (Vec::new(), 0));
        drop(view_guard);

        // 2. Hold global providers() lock: cache_stats must return immediately without blocking.
        let mut providers_guard = providers().lock().expect("lock providers");
        assert_eq!(cache_stats("cache-stats-test", "ALL"), (Vec::new(), 0));
        providers_guard.remove(&("cache-stats-test".to_string(), "ALL".to_string()));
    }

    fn write_synthetic_session_db(
        dir: &std::path::Path,
        name: &str,
        dbnum: u32,
        sesno: u32,
        extra_pages: usize,
    ) -> std::path::PathBuf {
        const WORDS_PER_PAGE: u32 = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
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
        put(&mut pages[1], 0x0C, sesno);
        put(&mut pages[1], 0x1C, 2);
        put(&mut pages[1], 0x20, 1);
        put(&mut pages[2], 0x00, 5);
        for (index, value) in [13_387_743_u32, 0, 2, 2, 0, 53].into_iter().enumerate() {
            put(&mut pages[2], (index + 1) * 4, value);
        }
        for (index, value) in [word0, 42_u32, 3, (20_u32 << 12) | 1].into_iter().enumerate() {
            put(&mut pages[2], (7 + index) * 4, value);
        }
        put(&mut pages[3], 0x00, 7);
        for (index, value) in [11_u32, word0, 42, 0x000A_AA01, 0, 0, 0, 0, 0, 0, 0]
            .into_iter()
            .enumerate()
        {
            put(&mut pages[3], 40 + index * 4, value);
        }
        let mut bytes = pages.concat();
        bytes.extend(std::iter::repeat_n(0_u8, PAGE_BYTES * extra_pages));
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write synthetic session db");
        path
    }

    #[test]
    fn parallel_view_invalidation_updates_only_changed_dbnum_across_concurrent_callers() {
        // 本条的 `v1` 在断言之前清掉，`Arc::ptr_eq` 与 `opened_dbnums` 一起失真
        let _invalidate_all_tests = invalidate_all_test_guard();
        let tmp = tempfile::tempdir().expect("tempdir");
        let dbnums = [9101_u32, 9102, 9103, 9104];
        let mut paths = HashMap::new();
        let mut mdb_dbs = Vec::new();
        for &dbnum in &dbnums {
            let path = write_synthetic_session_db(tmp.path(), &format!("tst{dbnum}_0001"), dbnum, 10, 0);
            mdb_dbs.push(MdbDatabase {
                dbnum,
                styp: 1,
                proj: 0,
                declared_project_code: None,
                name: format!("/TST/D{dbnum}"),
                path: Some(path.clone()),
                project: Some("parallel-view-test".into()),
                shadowed: Vec::new(),
            });
            paths.insert(dbnum, path);
        }
        let pack = e3d_io::schema::SchemaPack::open_version(
            e3d_io::bundled_schema_root(),
            "e3d31",
        )
        .expect("bundled schema pack");
        let templates = pack.attlib().expect("attlib").parent().expect("template dir").to_path_buf();
        let schema = Arc::new(DirectSchema::open(&templates).expect("schema opens"));
        let directory = MdbRouteDirectory::from_databases(
            "parallel-view-test",
            "ALL",
            &mdb_dbs,
            &templates,
        );
        let provider = MdbReadProvider::install_for_tests(
            "parallel-view-test",
            "ALL",
            Arc::new(MdbMembership::default()),
            schema,
            directory,
        )
        .expect("install test provider");

        let v1 = provider.view().expect("v1");
        assert_eq!(v1.epoch, 1);
        for &dbnum in &dbnums {
            let word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
            let refno = RefU64::from_two_nums(word0, 42);
            v1.element(refno).expect("element").parsed().expect("parsed");
        }
        assert_eq!(v1.opened_dbnums().len(), 4);

        let unchanged = provider.view().expect("unchanged");
        assert!(Arc::ptr_eq(&v1, &unchanged));

        // Mutate only 9102 (extra page + bumped mtime) -> sources.len() == 4 exercises parallel pool.
        let p9102 = write_synthetic_session_db(tmp.path(), "tst9102_0001", 9102, 11, 2);
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::OpenOptions::new()
            .write(true).open(&p9102).expect("open").set_modified(future).expect("set mtime");

        let views: Vec<Arc<MdbReadStore>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| provider.view().expect("concurrent view")))
                .collect();
            handles.into_iter().map(|h| h.join().expect("join")).collect()
        });
        for v in &views {
            assert_eq!(v.epoch, 2, "concurrent callers must advance epoch once");
            let mut opened = v.opened_dbnums();
            opened.sort_unstable();
            assert_eq!(opened, vec![9101, 9103, 9104]);
        }

        let mut providers_guard = providers().lock().expect("lock providers");
        providers_guard.remove(&("parallel-view-test".to_string(), "ALL".to_string()));
    }

    #[test]
    fn invalidate_all_drops_opened_db_slots_across_providers() {
        let _invalidate_all_tests = invalidate_all_test_guard();
        let _remove_test_provider = RemoveTestProvider::new("invalidate-all-test", "ALL");
        let tmp = tempfile::tempdir().expect("tempdir");
        let dbnum = 9191_u32;
        let path = write_synthetic_session_db(tmp.path(), &format!("tst{dbnum}_0001"), dbnum, 10, 0);
        let mdb_dbs = vec![MdbDatabase {
            dbnum,
            styp: 1,
            proj: 0,
            declared_project_code: None,
            name: format!("/TST/D{dbnum}"),
            path: Some(path),
            project: Some("invalidate-all-test".into()),
            shadowed: Vec::new(),
        }];
        let pack = e3d_io::schema::SchemaPack::open_version(
            e3d_io::bundled_schema_root(),
            "e3d31",
        )
        .expect("bundled schema pack");
        let templates = pack.attlib().expect("attlib").parent().expect("template dir").to_path_buf();
        let schema = Arc::new(DirectSchema::open(&templates).expect("schema opens"));
        let directory = MdbRouteDirectory::from_databases(
            "invalidate-all-test",
            "ALL",
            &mdb_dbs,
            &templates,
        );
        let provider = MdbReadProvider::install_for_tests(
            "invalidate-all-test",
            "ALL",
            Arc::new(MdbMembership::default()),
            schema,
            directory,
        )
        .expect("install test provider");

        let v1 = provider.view().expect("v1");
        let word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
        let refno = RefU64::from_two_nums(word0, 42);
        v1.element(refno).expect("element").parsed().expect("parsed");

        let opened = provider.view().expect("view after read");
        assert_eq!(opened.opened_dbnums(), vec![9191]);
        let agg = all_cache_stats().expect("all_cache_stats readable");
        assert!(agg.providers >= 1);
        assert!(agg.opened_dbnums >= 1);
        assert!(agg.cached_elements >= 1);
        assert_eq!(agg.max_entries, crate::options::mdb_read_cache_max_entries());

        let _lock = providers().lock().expect("lock providers");
        assert!(
            all_cache_stats().is_none(),
            "all_cache_stats must return None without blocking when providers lock is held"
        );
        drop(_lock);

        let dropped = invalidate_all().expect("invalidate_all");
        assert!(dropped >= 1, "invalidate_all must drop the opened dbnum");
        let after = provider.view().expect("view after invalidate_all");
        assert!(after.opened_dbnums().is_empty(), "all opened File slots must be cleared");
        assert_eq!(after.epoch, opened.epoch + 1);
    }
}
