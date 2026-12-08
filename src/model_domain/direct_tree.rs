//! e3d-io backed model-tree reads for the Web API.
//! This module deliberately does not query `pe`, `pe_owner`, or any other
//! SurrealDB element table.  MDB membership comes from the SYS file, and every
//! displayed node is decoded from the selected DESI database by [`DirectStore`].
//! 库级元数据来自文件头；OWNER、TYPE 和成员仅按请求点查。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use aios_core::pdms_types::EleTreeNode;
use aios_core::{RefU64, RefnoEnum};
use anyhow::Context;

use aios_e3d_record::direct_index::DbIndexes;
use crate::e3d_direct::direct_store::{DirectStore, DirectStoreError};
use crate::model_domain::generation_root::{
    GenerationNode, GenerationRoot, SubtreeElement, enumerate_generation_roots_in_subtree,
    resolve_element_generation_root,
};
use crate::model_domain::group_membership::{
    GroupIndex, GroupMembers, GroupScope, ResolvedMember, SecondaryParent, UnresolvedSlot,
    expand_group_with_rules_on, is_group_noun, resolved_members_with_rules,
};
use crate::e3d_direct::mdb_membership::MdbMembership;
use crate::e3d_direct::mdb_read_store::{MdbReadProvider, MdbReadStore};
use aios_scosel::scosel_eval::ScoselScope;

/// One element database of the frozen tree view: its identity and the session it is
/// pinned to, read from the file header through the shared read view. No element count —
#[derive(Debug, Clone)]
pub struct TreeDatabase {
    pub dbnum: u32,
    pub db_type: String,
    pub file: PathBuf,
    pub sesno: u32,
}

/// Frozen database metadata; no per-element census.
pub struct TreeMetadata {
    databases: Vec<TreeDatabase>,
    worlds: HashMap<u32, RefU64>,
    ref0s: HashMap<u32, Vec<u32>>,
    file_sizes: HashMap<u32, u64>,
    problems: Vec<String>,
    epoch: u64,
}

fn tree_metadata_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("AIOS_REMOTE_IO_PERMITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(16)
            .clamp(1, 32);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("tree-meta-{index}"))
            .build()
            .expect("build tree metadata thread pool")
    })
}

impl TreeMetadata {
    fn open(membership: &MdbMembership, store: &MdbReadStore) -> anyhow::Result<Self> {
        use rayon::prelude::*;

        let mut result = Self {
            databases: Vec::new(),
            worlds: HashMap::new(),
            ref0s: HashMap::new(),
            file_sizes: HashMap::new(),
            problems: membership.problems().to_vec(),
            epoch: 0,
        };
        let targets: Vec<u32> = membership
            .element_databases()
            .filter(|db| db.path.is_some())
            .map(|db| db.dbnum)
            .collect();
        let opened: Vec<(u32, e3d_io::db_element::DbMetadata)> = if targets.len() <= 1 {
            targets
                .into_iter()
                .map(|dbnum| Ok((dbnum, store.metadata(dbnum)?)))
                .collect::<anyhow::Result<Vec<_>>>()?
        } else {
            tree_metadata_pool().install(|| {
                targets
                    .par_iter()
                    .map(|&dbnum| Ok((dbnum, store.metadata(dbnum)?)))
                    .collect::<anyhow::Result<Vec<_>>>()
            })?
        };
        for (dbnum, metadata) in opened {
            result.worlds.insert(
                dbnum,
                RefU64::from_two_nums(metadata.world.word0, metadata.world.word1),
            );
            result.ref0s.insert(dbnum, metadata.extent_ref0s);
            result.file_sizes.insert(dbnum, metadata.source.len);
            result.databases.push(TreeDatabase {
                dbnum,
                db_type: metadata.db_type,
                file: metadata.source.file,
                sesno: metadata.source.sesno,
            });
        }
        result.epoch = result.compute_epoch();
        Ok(result)
    }
    fn compute_epoch(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        for db in &self.databases {
            db.dbnum.hash(&mut hash);
            db.file.hash(&mut hash);
            db.sesno.hash(&mut hash);
        }
        hash.finish()
    }
    pub fn databases(&self) -> &[TreeDatabase] {
        &self.databases
    }
    pub fn ref0s_of(&self, dbnum: u32) -> Vec<u32> {
        self.ref0s.get(&dbnum).cloned().unwrap_or_default()
    }
    pub fn file_size_of(&self, dbnum: u32) -> Option<u64> {
        self.file_sizes.get(&dbnum).copied()
    }
    /// 这个库的 WORLD 元素；库不在 MDB 里或没有文件时 `None`。
    pub fn world_of(&self, dbnum: u32) -> Option<RefU64> {
        self.worlds.get(&dbnum).copied()
    }
    pub fn problems(&self) -> &[String] {
        &self.problems
    }
    pub fn session_fingerprint(&self) -> Vec<(u32, std::path::PathBuf, u32)> {
        self.databases
            .iter()
            .map(|db| (db.dbnum, db.file.clone(), db.sesno))
            .collect()
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

type UdaBucket = HashMap<String, Vec<e3d_io::uda_catalog::UdaDefinition>>;

/// One process-local, immutable view of the current MDB model tree.
/// Each DESI file is opened once at the latest session visible when first read.
/// `DirectStore` then freezes that session for the lifetime of this service, so
/// roots, children, and ancestor requests cannot accidentally mix sessions.
pub struct DirectTreeService {
    project: String,
    mdb: String,
    membership: Arc<MdbMembership>,
    store: Arc<MdbReadStore>,
    reader: Arc<MdbReadProvider>,
    metadata: std::sync::Mutex<Option<Arc<TreeMetadata>>>,
    /// `children()` 的整层记忆。成员表与树行都钉在本服务那只冻结会话上——文件
    children_memo: std::sync::Mutex<HashMap<RefU64, Arc<Vec<EleTreeNode>>>>,
    /// `resolved_children()` 的整层记忆，与 `children_memo` 分开存、同一寿命理由。
    resolved_memo: std::sync::Mutex<HashMap<RefU64, Arc<ResolvedChildren>>>,
    /// 分组二级收录的反查表（[`GroupIndex`]），首次要用时建；钩在冻结会话上，换会话即换服务。
    group_index: std::sync::Mutex<Option<Arc<GroupIndex>>>,
    /// 规则组 `SCOSEL` 求值域（MDB 全量跨库），首次要用时建，理由同 `group_index`：
    scosel_scope: std::sync::Mutex<Option<Arc<MdbScoselScope>>>,
    /// 当前冻结会话内按 `(ispe, temp, bore)` 记忆的保温层厚度；随服务实例一同释放。
    ispe_memo: std::sync::Mutex<HashMap<(RefU64, i32, i32), Option<f32>>>,
    /// 当前服务实例上按短 TTL 缓存的 UDA 大写名称索引桶，避免逐属性调用重扫 DICT 文件。
    uda_bucket: std::sync::Mutex<Option<(std::time::Instant, Arc<UdaBucket>)>>,
}

impl DirectTreeService {
    /// Resolve the MDB from its SYS file and build the service on the current
    /// sessions of its files.  No element row is read from SurrealDB.
    pub fn open(project: &str, mdb: &str) -> anyhow::Result<Self> {
        let reader = MdbReadProvider::shared(project, mdb)?;
        let store = reader.view()?;
        Ok(Self {
            project: project.to_string(),
            mdb: format!("/{}", mdb.trim_start_matches('/')),
            membership: reader.membership.clone(),
            store,
            reader,
            metadata: std::sync::Mutex::new(None),
            children_memo: std::sync::Mutex::new(HashMap::new()),
            resolved_memo: std::sync::Mutex::new(HashMap::new()),
            group_index: std::sync::Mutex::new(None),
            scosel_scope: std::sync::Mutex::new(None),
            ispe_memo: std::sync::Mutex::new(HashMap::new()),
            uda_bucket: std::sync::Mutex::new(None),
        })
    }

    pub fn metadata(&self) -> anyhow::Result<Arc<TreeMetadata>> {
        let mut slot = self
            .metadata
            .lock()
            .map_err(|_| anyhow::anyhow!("tree metadata lock poisoned"))?;
        if let Some(metadata) = slot.as_ref() {
            return Ok(metadata.clone());
        }
        let metadata = Arc::new(TreeMetadata::open(&self.membership, &self.store)?);
        *slot = Some(metadata.clone());
        Ok(metadata)
    }

    pub(crate) fn is_current(&self) -> bool {
        self.reader
            .view()
            .is_ok_and(|view| Arc::ptr_eq(&self.store, &view))
    }

    pub(crate) fn source_metadata(
        &self,
        dbnum: u32,
    ) -> anyhow::Result<e3d_io::db_element::DbMetadata> {
        Ok(self.store.metadata(dbnum)?)
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn mdb(&self) -> &str {
        &self.mdb
    }

    /// SITE rows in MDB CURD order, then in each WORL's stored member order.
    /// Enumerating every SITE explicitly needs each library WORLD; ancestors/children do not.
    pub fn roots(&self) -> anyhow::Result<Vec<EleTreeNode>> {
        self.roots_of_nouns(&["SITE"])
    }

    /// 与 [`Self::roots`] 同一条枚举路，按 noun 过滤；`nouns` 为空等价于不过滤。
    /// `23710_1`（SITE）与 `23710_22444`（APPLDW）各自 `anc CONTAINS` 14328 行，`refno` 交集为 0，
    pub fn roots_of_nouns(&self, nouns: &[&str]) -> anyhow::Result<Vec<EleTreeNode>> {
        let metadata = self.metadata()?;

        let mut out = Vec::new();
        for db in self.membership.element_databases() {
            if db.path.is_none() {
                continue;
            }
            for world in metadata.worlds.get(&db.dbnum).copied() {
                for (order, child) in self.store.members(world)?.into_iter().enumerate() {
                    let node = self.node(child, Some(world), order)?;
                    if nouns.is_empty()
                        || nouns
                            .iter()
                            .any(|noun| node.noun.eq_ignore_ascii_case(noun))
                    {
                        out.push(node);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Direct members in the exact order stored in the element record.
    /// 整层结果记进 `children_memo`：同一冻结会话下成员表不变，重复展开、祖先
    /// 侧查（`node()` 经属主拿兄弟）与 `subtree_refnos` 的 BFS 都不必重付。
    pub fn children(&self, parent: RefU64) -> anyhow::Result<Vec<EleTreeNode>> {
        if let Some(hit) = self
            .children_memo
            .lock()
            .map_err(|_| anyhow::anyhow!("tree children memo lock poisoned"))?
            .get(&parent)
        {
            return Ok((**hit).clone());
        }
        let nodes = self
            .store
            .members(parent)?
            .into_iter()
            .enumerate()
            .map(|(order, child)| self.node(child, Some(parent), order))
            .collect::<anyhow::Result<Vec<EleTreeNode>>>()?;
        self.children_memo
            .lock()
            .map_err(|_| anyhow::anyhow!("tree children memo lock poisoned"))?
            .insert(parent, Arc::new(nodes.clone()));
        Ok(nodes)
    }

    /// Root plus its complete member subtree, read from e3d-io in stored order.
    /// This is the direct-mode scope source for on-demand model generation; it
    /// avoids rebuilding the same hierarchy through SurrealDB before every
    pub fn subtree_refnos(&self, root: RefU64) -> anyhow::Result<Vec<RefnoEnum>> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            out.push(RefnoEnum::from(current));
            let members = self.store.members(current)?;
            stack.extend(members.into_iter().rev());
        }
        Ok(out)
    }

    /// Resolve every generation root in a subtree directly from stored member
    /// order and noun attributes. Delivery units win; outside a delivery unit,
    /// Core3D-significant nodes are the fallback generation roots.
    /// and is shared with the increment planner's e3d-io enumeration (ADR-056 N7);
    /// this service only supplies the `DirectStore` reads.
    pub fn generation_roots_in_subtree(
        &self,
        root: RefU64,
        unit_types: &[String],
    ) -> anyhow::Result<Vec<GenerationRoot>> {
        let requested = RefnoEnum::from(root);
        if let Some(ancestor) = self.generation_root_of(root, unit_types)?
            && ancestor.root != requested
        {
            return Ok(vec![ancestor]);
        }
        generation_roots_in_subtree_on(self.store.as_ref(), root, unit_types)
    }

    /// Resolve the requested element's owning generation root by OWNER point reads.
    /// Unlike subtree enumeration, a container never selects its first descendant.
    pub fn generation_root_of(
        &self,
        root: RefU64,
        unit_types: &[String],
    ) -> anyhow::Result<Option<GenerationRoot>> {
        self.store.element_snapshot(root)?;
        let requested = RefnoEnum::from(root);
        let nodes = self
            .ancestors(root)?
            .into_iter()
            .map(|refno| {
                let attrs = self.store.named_attmap(refno.refno())?;
                let owner = attrs
                    .get_refu64("OWNER")
                    .filter(|owner| owner.0 != 0 && *owner != refno.refno())
                    .map(RefnoEnum::from);
                Ok((
                    refno,
                    GenerationNode {
                        owner,
                        noun: attrs.get_as_string("TYPE").unwrap_or_default(),
                        name: attrs.get_as_string("NAME").unwrap_or_default(),
                    },
                ))
            })
            .collect::<anyhow::Result<HashMap<_, _>>>()?;
        Ok(resolve_element_generation_root(
            requested,
            unit_types,
            |refno| nodes.get(&refno).cloned(),
        ))
    }

    /// Self -> OWNER -> ... chain, matching Plant UI's existing contract.
    pub fn ancestors(&self, start: RefU64) -> anyhow::Result<Vec<RefnoEnum>> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut current = start;
        while current.0 != 0 {
            anyhow::ensure!(seen.insert(current), "OWNER cycle at {current}");
            anyhow::ensure!(chain.len() < 4096, "OWNER depth exceeded at {current}");
            let attrs = self.store.named_attmap(current)?;
            chain.push(RefnoEnum::from(current));
            match attrs.get_refu64("OWNER") {
                Some(owner) if owner.0 != 0 => current = owner,
                _ => break,
            }
        }
        Ok(chain)
    }

    /// RefNo 原生库号，并验证当前路由目录是否包含该库。
    pub fn dbnum_of(&self, refno: RefU64) -> Option<u32> {
        self.store.dbnum_of(refno).ok().map(|dbnum| dbnum as u32)
    }

    /// 本服务钉住的只读视图，供需要 [`TreeStore`] 的写前校验用（`group_write::validate_ops`）。
    /// 数据，调用方可以放心搬进 `spawn_blocking`。
    pub fn tree_store(&self) -> Arc<MdbReadStore> {
        self.store.clone()
    }

    /// 这个元素的 noun（`TYPE`），与 [`Self::children`] 节点上的 `noun` 同一来源。
    pub fn noun_of(&self, refno: RefU64) -> anyhow::Result<String> {
        let attrs = self.store.named_attmap(refno)?;
        Ok(attrs
            .get_as_string("TYPE")
            .unwrap_or_default()
            .trim()
            .to_string())
    }

    /// Search the NAME indexes of every DESI/ISOD member in this snapshot.
    pub fn search_names(&self, query: &str) -> anyhow::Result<Vec<(String, RefnoEnum, u32)>> {
        let mut out = Vec::new();
        for db in self.membership.element_databases() {
            if db.path.is_none() {
                continue;
            }
            out.extend(
                self.store
                    .indexes(db.dbnum as i32)?
                    .search_names(query)
                    .into_iter()
                    .map(|(name, refno)| (name, RefnoEnum::from(refno), db.dbnum)),
            );
        }
        out.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then(left.1.to_pdms_str().cmp(&right.1.to_pdms_str()))
        });
        Ok(out)
    }

    fn node(
        &self,
        refno: RefU64,
        expected_owner: Option<RefU64>,
        order: usize,
    ) -> anyhow::Result<EleTreeNode> {
        // 树行四格（TYPE / NAME / OWNER / 成员数）全在已解析记录里：`tree_node_parts`
        // 一份 `parsed` 取齐，跳过整张属性表与描述符抽取——那才是展开一层的主要开销。
        let parts = self.store.tree_node_parts(refno)?;
        anyhow::ensure!(!parts.noun.is_empty(), "{refno} 的 direct TYPE 为空");
        let mut name = parts.name.trim().to_string();
        if name.is_empty() {
            name.clone_from(&parts.noun);
        }
        let owner = parts.owner;
        if let Some(expected) = expected_owner {
            anyhow::ensure!(
                owner == expected,
                "{refno} 的成员表 OWNER={expected}，元素记录 OWNER={owner}"
            );
        }
        let children_count = parts.members.len();
        Ok(EleTreeNode {
            refno: RefnoEnum::from(refno),
            noun: parts.noun,
            name,
            owner: RefnoEnum::from(owner),
            order: u16::try_from(order).unwrap_or(u16::MAX),
            children_count: u16::try_from(children_count).unwrap_or(u16::MAX),
            op: Default::default(),
            mod_cnt: None,
            children_updated: None,
            status_code: None,
        })
    }

    /// 解析 Dictionary 注册的 `:UDA` 属性（不走逐元素全量 `materialize`）：
    pub(crate) fn uda_attr_value(
        &self,
        refno: RefU64,
        bare_uda_name: &str,
    ) -> Option<aios_core::types::NamedAttrValue> {
        const UDA_BUCKET_TTL: std::time::Duration = std::time::Duration::from_secs(10);

        let target = bare_uda_name.trim().to_ascii_uppercase();
        if target.is_empty() {
            return None;
        }

        let cached_bucket = {
            let guard = self.uda_bucket.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .filter(|(checked_at, _)| checked_at.elapsed() < UDA_BUCKET_TTL)
                .map(|(_, bucket)| Arc::clone(bucket))
        };

        let bucket = match cached_bucket {
            Some(bucket) => bucket,
            None => {
                let (_, catalog) = crate::e3d_direct::uda_catalog_provider::UdaCatalogProvider::shared(
                    &self.membership,
                    self.reader.schema.clone(),
                )
                .snapshot()
                .ok()?;
                let mut by_name: UdaBucket = HashMap::new();
                for def in catalog.definitions() {
                    if def.name.is_empty() {
                        continue;
                    }
                    by_name
                        .entry(def.name.to_ascii_uppercase())
                        .or_default()
                        .push(def.clone());
                }
                let built = Arc::new(by_name);
                let mut guard = self.uda_bucket.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some((std::time::Instant::now(), Arc::clone(&built)));
                built
            }
        };

        let defs = bucket.get(&target)?;
        let element = self.store.element(refno).ok()?;
        let parsed = element.parsed().ok()?;
        let def = defs.iter().find(|def| def.applies_to(parsed.noun_hash))?;
        let (_, desc_val) = def.value_for(&parsed.explicit_attributes);
        aios_e3d_record::direct_attmap::natural_value(&desc_val)
    }

    pub(crate) fn cached_ispe_mm(&self, key: &(RefU64, i32, i32)) -> Option<Option<f32>> {
        self.ispe_memo
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).copied())
    }

    pub(crate) fn store_cached_ispe_mm(&self, key: (RefU64, i32, i32), value: Option<f32>) {
        if let Ok(mut guard) = self.ispe_memo.lock() {
            guard.insert(key, value);
        }
    }
}

/// `SCOSEL` 求值域：MDB 声明范围内**所有**有文件的元素库的索引，跨库聚合。
/// 为什么必须跨库（实测，`library/scosel-semantics.md` §3、`library/g3-rule-members.md` §5）：
/// APS 装 27 个规则组的库 `aps250204` 里 **0 个 ZONE**，2622 个 ZONE 分布在 68 个库。
/// 求值域按 MDB 收窄（`membership.element_databases()` 里 `path.is_some()` 的库），不是全盘
/// 建不成的库（文件打不开 / 索引失败）不静默：进 `problems` 并 `log::warn!`，逐库点名。
pub struct MdbScoselScope {
    /// 参与求值的库索引，按 MDB 声明序（命中集合本身与序无关，这里只为可复现的日志）。
    indexes: Vec<(u32, Arc<DbIndexes>)>,
    /// 建不成的库：`(dbnum, 原因)`。非空表示求值域缺了一块。
    problems: Vec<(u32, String)>,
}

impl MdbScoselScope {
    fn build(membership: &MdbMembership, store: &MdbReadStore) -> anyhow::Result<Self> {
        let mut indexes = Vec::new();
        let mut problems = Vec::new();
        for db in membership.element_databases() {
            if db.path.is_none() {
                continue;
            }
            match store.indexes(db.dbnum as i32) {
                Ok(index) => indexes.push((db.dbnum, index)),
                Err(error) => {
                    log::warn!(
                        "SCOSEL 求值域缺少库 {}（{}）：{error}",
                        db.dbnum,
                        db.name
                    );
                    problems.push((db.dbnum, error.to_string()));
                }
            }
        }
        Ok(Self { indexes, problems })
    }

    /// 参与求值的库号，按声明序——真库测试据此证明「域里有哪些库」。
    pub fn dbnums(&self) -> Vec<u32> {
        self.indexes.iter().map(|(dbnum, _)| *dbnum).collect()
    }

    /// 某一个库的索引；不在求值域里（没文件 / 建索引失败 / 不是元素库）回 `None`。
    /// 给真库测试与诊断用：逐库统计（例如「规则组所在的 `aps250204` 里 0 个 ZONE」）
    pub fn index_of(&self, dbnum: u32) -> Option<&DbIndexes> {
        self.indexes
            .iter()
            .find(|(db, _)| *db == dbnum)
            .map(|(_, index)| index.as_ref())
    }

    /// 建不成的库与原因；空表表示求值域完整。
    pub fn problems(&self) -> &[(u32, String)] {
        &self.problems
    }
}

/// 把懒建的 scope 槽转成 trait 对象引用（`Option<&Arc<T>>` → `Option<&dyn ScoselScope>`）。
/// 与 `dbnums()`）。四个消费者共用这一处转换，省得每处写一遍 `as_ref() as &dyn`。
fn scope_ref(scope: &Option<Arc<MdbScoselScope>>) -> Option<&dyn ScoselScope> {
    scope.as_ref().map(|scope| scope.as_ref() as &dyn ScoselScope)
}

impl ScoselScope for MdbScoselScope {
    fn refnos_with_attr_text(&self, attr_hash: u32, text: &str) -> HashSet<RefU64> {
        self.indexes
            .iter()
            .flat_map(|(_, index)| index.refnos_of_attr_text(attr_hash, text))
            .collect()
    }

    fn refnos_of_noun(&self, noun_hash: u32) -> HashSet<RefU64> {
        self.indexes
            .iter()
            .flat_map(|(_, index)| index.refnos_of_noun_hash(noun_hash, None))
            .collect()
    }
}

/// `DirectStore` adapter of the shared generation-root traversal: `TYPE` / `NAME`
/// come from the direct attmap, members from the element record in stored order.
/// Free function so a single pinned store (no MDB, no `DirectTreeService`) can
/// compares this read path with the e3d-io `DbSet` read path.
pub trait TreeStore {
    fn named_attmap(&self, refno: RefU64) -> Result<aios_core::NamedAttrMap, DirectStoreError>;
    fn members(&self, refno: RefU64) -> Result<Vec<RefU64>, DirectStoreError>;

    /// 读一个元素的**显式 int 数组属性**（`SCOSEL` 就是这种），按属性名。
    /// 默认 `Ok(None)`：只走树 / 成员两条路的实现（`group_membership` 的测试替身、
    /// 写侧的只读视图）不需要为它多写一份。真实现见 `DirectStore` / `MdbReadStore`。
    fn explicit_int_array(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<Vec<i32>>, DirectStoreError> {
        let _ = (refno, attr);
        Ok(None)
    }

    /// 读一个元素的**显式标量整数**（`GPRFTY` 就是这种），按属性名。没写就 `None`。
    /// 与 [`Self::explicit_int_array`] 分开：`GPRFTY` 是 type `0x0C00` 的一个整数，不是数组。
    /// `named_attmap`。默认 `Ok(None)`，真实现见下面两个适配。
    fn explicit_int(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<i32>, DirectStoreError> {
        let _ = (refno, attr);
        Ok(None)
    }
}

fn explicit_integer(
    attributes: &[e3d_io::record::explicit::ExplicitAttribute],
    refno: RefU64,
    attr: &str,
) -> Result<Option<i32>, DirectStoreError> {
    use e3d_io::record::explicit::ExplicitValue;
    let hash = e3d_attlib::db1_hash(attr);
    match attributes.iter().find(|attribute| attribute.hash == hash) {
        None => Ok(None),
        Some(attribute) => match &attribute.value {
            ExplicitValue::Integer(value) => Ok(Some(*value)),
            other => Err(DirectStoreError::Extract {
                refno: refno.to_string(),
                detail: format!("属性 {attr} 存在但不是整数（实际为 {other:?}）"),
            }),
        },
    }
}
impl TreeStore for DirectStore {
    fn named_attmap(&self, refno: RefU64) -> Result<aios_core::NamedAttrMap, DirectStoreError> {
        DirectStore::named_attmap(self, refno)
    }
    fn members(&self, refno: RefU64) -> Result<Vec<RefU64>, DirectStoreError> {
        DirectStore::members(self, refno)
    }
    fn explicit_int_array(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<Vec<i32>>, DirectStoreError> {
        DirectStore::explicit_int_array(self, refno, attr)
    }
    fn explicit_int(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<i32>, DirectStoreError> {
        let snapshot = DirectStore::element_snapshot(self, refno)?;
        explicit_integer(&snapshot.explicit_attributes, refno, attr)
    }
}
impl TreeStore for MdbReadStore {
    fn named_attmap(&self, refno: RefU64) -> Result<aios_core::NamedAttrMap, DirectStoreError> {
        MdbReadStore::named_attmap(self, refno)
    }
    fn members(&self, refno: RefU64) -> Result<Vec<RefU64>, DirectStoreError> {
        MdbReadStore::members(self, refno)
    }
    fn explicit_int_array(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<Vec<i32>>, DirectStoreError> {
        MdbReadStore::explicit_int_array(self, refno, attr)
    }
    fn explicit_int(
        &self,
        refno: RefU64,
        attr: &str,
    ) -> Result<Option<i32>, DirectStoreError> {
        let snapshot = MdbReadStore::element_snapshot(self, refno)?;
        explicit_integer(&snapshot.explicit_attributes, refno, attr)
    }
}

pub fn generation_roots_in_subtree_on(
    store: &dyn TreeStore,
    root: RefU64,
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    enumerate_generation_roots_in_subtree(RefnoEnum::from(root), unit_types, |refno| {
        let refno = refno.refno();
        let attrs = store.named_attmap(refno)?;
        Ok(SubtreeElement {
            noun: attrs.get_as_string("TYPE").unwrap_or_default(),
            name: attrs.get_as_string("NAME").unwrap_or_default(),
            members: store
                .members(refno)?
                .into_iter()
                .map(RefnoEnum::from)
                .collect(),
        })
    })
}

/// Lazy wrapper so enabling the HTTP server does not scan project files until
/// a direct-tree endpoint is actually requested.
#[derive(Clone)]
pub struct DirectTreeProvider {
    project: String,
    mdb: String,
    service: Arc<tokio::sync::RwLock<Option<Arc<DirectTreeService>>>>,
    reload: Arc<tokio::sync::Mutex<()>>,
}

type DirectTreeSlotWeak = std::sync::Weak<tokio::sync::RwLock<Option<Arc<DirectTreeService>>>>;

fn registered_tree_slots() -> &'static std::sync::Mutex<Vec<DirectTreeSlotWeak>> {
    static SLOTS: std::sync::OnceLock<std::sync::Mutex<Vec<DirectTreeSlotWeak>>> =
        std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

static TREE_INVALIDATION_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub async fn invalidate_all() -> usize {
    TREE_INVALIDATION_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let slots: Vec<Arc<tokio::sync::RwLock<Option<Arc<DirectTreeService>>>>> = {
        let mut guard = registered_tree_slots()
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

impl DirectTreeProvider {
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

    pub fn new(project: impl Into<String>, mdb: impl Into<String>) -> Self {
        let service = Arc::new(tokio::sync::RwLock::new(None));
        {
            let mut slots = registered_tree_slots()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots.retain(|weak| weak.strong_count() > 0);
            slots.push(Arc::downgrade(&service));
        }
        Self {
            project: project.into(),
            mdb: mdb.into(),
            service,
            reload: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub async fn get(&self) -> anyhow::Result<Arc<DirectTreeService>> {
        if let Some(service) = self.service.read().await.clone()
            && service.is_current()
        {
            return Ok(service);
        }
        let _reload = self.reload.lock().await;
        if let Some(service) = self.service.read().await.clone()
            && service.is_current()
        {
            return Ok(service);
        }
        // Drop the stale service (and its DbSet File handles) before opening new handles.
        let stale = self.service.write().await.take();
        drop(stale);
        let gen_before = TREE_INVALIDATION_GEN.load(std::sync::atomic::Ordering::Acquire);
        let project = self.project.clone();
        let mdb = self.mdb.clone();
        let service = tokio::task::spawn_blocking(move || DirectTreeService::open(&project, &mdb))
            .await
            .context("direct tree 初始化任务异常结束")?
            .map(Arc::new)?;
        // 代际必须在写锁里再读一次。invalidate_all 先 fetch_add，再抢同一把写锁 take()；
        let mut slot = self.service.write().await;
        if TREE_INVALIDATION_GEN.load(std::sync::atomic::Ordering::Acquire) == gen_before {
            *slot = Some(service.clone());
        }
        Ok(service)
    }
}

/// 属主链上的一级：这一级的 noun / NAME 与它的 OWNER。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageStep {
    pub noun: String,
    pub name: String,
    /// `None` = 到顶了（WORL 之上没有 OWNER，或 OWNER 指向自己 / 非法）。
    pub owner: Option<RefU64>,
}

impl DirectTreeService {
    /// 这个元素的 `NAME`（去掉首尾空白）；没有名字、或读不出记录都回 `None`。
    /// 与 [`Self::noun_of`] 同一来源、同一代价（回元素记录读一次），所以同样**只按页调**：
    /// `/api/v1/spatial/nearby` 只给本页（≤ 1000 条）补名字（spec §4.13；计划 §5-2 按 (a)）。
    pub fn name_of(&self, refno: RefU64) -> Option<String> {
        let attrs = self.store.named_attmap(refno).ok()?;
        let name = attrs.get_as_string("NAME")?.trim().to_string();
        (!name.is_empty()).then_some(name)
    }

    /// 属主链上的一级：这个元素的 `TYPE` / `NAME` 与 `OWNER`，一次记录读（与 [`Self::name_of`] 同代价）。
    /// 读不出记录回 `None`；`OWNER` 为 0 / 指向自己按到顶处理（`owner: None`）。
    pub fn lineage_step(
        &self,
        refno: RefU64,
    ) -> Option<LineageStep> {
        let attrs = self.store.named_attmap(refno).ok()?;
        let owner = attrs
            .get_refu64("OWNER")
            .filter(|owner| owner.0 != 0 && *owner != refno);
        Some(LineageStep {
            noun: attrs
                .get_as_string("TYPE")
                .unwrap_or_default()
                .trim()
                .to_string(),
            name: attrs
                .get_as_string("NAME")
                .unwrap_or_default()
                .trim()
                .to_string(),
            owner,
        })
    }

    /// 这份服务钉住的会话指纹的哈希：`spatial_discipline` 的共享记忆按它换代（会话前进 = 属主链可能变了）。
    /// 元数据读不出时回 0——记忆键退化成常数，语义是「不换代」，宁可多命中一次记忆也别每次查询都清空。
    pub fn lineage_epoch(&self) -> u64 {
        self.metadata()
            .map(|metadata| metadata.epoch())
            .unwrap_or(0)
    }
}

/// 解析视图里的一行：树行本身，加上它经由哪个 GPITEM 解出（`None` = 成员链上的元素本身），
/// 以及这一行是不是 `SCOSEL` 规则算出来的成员。
/// 为什么需要 `rule`：`via == None` 有两种完全不同的行——主链子节点（分组里没写成员，就是
#[derive(Debug, Clone)]
pub struct ResolvedChild {
    pub node: EleTreeNode,
    pub via: Option<RefU64>,
    /// 由 `ResolvedMember::Rule` 解出的成员。主链子节点与 GPITEM 解析成员都是 `false`。
    pub rule: bool,
}

/// [`DirectTreeService::resolved_children`] 的一层：解析出的行，与解析不出的 GPITEM 槽。
#[derive(Debug, Clone, Default)]
pub struct ResolvedChildren {
    pub nodes: Vec<ResolvedChild>,
    pub unresolved: Vec<UnresolvedSlot>,
}

/// [`DirectTreeService::group_generation_scope`] 的结果：分组管到的设计元素、它们去重后的生成根（按成员
#[derive(Debug, Clone, Default)]
pub struct GroupGenerationScope {
    pub members: Vec<RefU64>,
    pub roots: Vec<GenerationRoot>,
    pub unresolved: Vec<UnresolvedSlot>,
}

impl DirectTreeService {
    /// 解析视图的一层：分组（GPWL / GPSET）父节点的 GPITEM 换成 `GPREF` 指向的设计元素；
    pub fn resolved_children(&self, parent: RefU64) -> anyhow::Result<Arc<ResolvedChildren>> {
        if let Some(layer) = self
            .resolved_memo
            .lock()
            .map_err(|_| anyhow::anyhow!("resolved children memo lock poisoned"))?
            .get(&parent)
            .cloned()
        {
            return Ok(layer);
        }
        let layer = Arc::new(self.read_resolved_children(parent)?);
        self.resolved_memo
            .lock()
            .map_err(|_| anyhow::anyhow!("resolved children memo lock poisoned"))?
            .insert(parent, layer.clone());
        Ok(layer)
    }

    fn read_resolved_children(&self, parent: RefU64) -> anyhow::Result<ResolvedChildren> {
        if !is_group_noun(&self.noun_of(parent)?) {
            let nodes = self
                .children(parent)?
                .into_iter()
                // 非分组父节点的行就是主链子节点本身：没有经由的 GPITEM，也不是规则算出来的。
                .map(|node| ResolvedChild {
                    node,
                    via: None,
                    rule: false,
                })
                .collect();
            return Ok(ResolvedChildren {
                nodes,
                unresolved: Vec::new(),
            });
        }
        // 规则组的成员要按 `SCOSEL` 求值补上（G3）。`resolved_scope()` 在开关关着时给
        // `None`，于是这条路径与 G3 引入前逐字相同——这是契约快照「开关关」那一份的底座。
        let scope = self.resolved_scope()?;
        let GroupMembers {
            members,
            unresolved,
        } = resolved_members_with_rules(self.store.as_ref(), parent, scope_ref(&scope))?;
        let mut nodes = Vec::with_capacity(members.len());
        for (order, member) in members.into_iter().enumerate() {
            let expected_owner = match member {
                ResolvedMember::Owned(_) => Some(parent),
                // 规则成员与 GPREF 引用成员一样：它的属主是自己主链上的属主，不是这个分组。
                ResolvedMember::Reference { .. } | ResolvedMember::Rule { .. } => None,
            };
            let mut node = self.node(member.element(), expected_owner, order)?;
            if is_group_noun(&node.noun) {
                let count = resolved_members_with_rules(
                    self.store.as_ref(),
                    member.element(),
                    scope_ref(&scope),
                )?
                .members
                .len();
                node.children_count = u16::try_from(count).unwrap_or(u16::MAX);
            }
            nodes.push(ResolvedChild {
                node,
                via: member.via(),
                // 规则成员的行要在响应里发 `rule: true`；其余两种都是 `false`。
                rule: member.is_rule(),
            });
        }
        Ok(ResolvedChildren { nodes, unresolved })
    }

    /// 收录 `refno` 的分组。显式收录带 GPITEM（`via`）；开关开着时规则命中也在表里
    /// 开关开着时求值域用已经懒建的 [`Self::scosel_scope`]，不在每次调用上重扫。
    pub fn secondary_parents(&self, refno: RefU64) -> anyhow::Result<Vec<SecondaryParent>> {
        Ok(self.group_index()?.parents_of(refno).to_vec())
    }

    /// `SCOSEL` 求值域（MDB 全量跨库），懒建、与冻结会话同寿命。
    /// 开关关着时调用方不该碰它（`resolved_members_with_rules` 的第二层判据在 scope
    pub fn scosel_scope(&self) -> anyhow::Result<Arc<MdbScoselScope>> {
        let mut slot = self
            .scosel_scope
            .lock()
            .map_err(|_| anyhow::anyhow!("scosel scope lock poisoned"))?;
        if let Some(scope) = slot.as_ref() {
            return Ok(scope.clone());
        }
        let scope = Arc::new(MdbScoselScope::build(&self.membership, &self.store)?);
        if !scope.problems().is_empty() {
            log::warn!(
                "SCOSEL 求值域不完整：{} 个库建索引失败 {:?}",
                scope.problems().len(),
                scope.problems()
            );
        }
        *slot = Some(scope.clone());
        Ok(scope)
    }

    /// 交给成员解析的 scope：开关关着时 `None`（一个字节都不多读、一次索引都不建）。
    /// 开关判据放在这里而不是 `resolved_members_with_rules` 里再判一次，是因为建索引
    /// 有真实代价（APS 1.3 秒）：关着时连 scope 都不该建。`resolved_members_with_rules`
    /// 内部仍有同一道判据（它不假定调用方看过开关），两层都不成立才逐字不变。
    fn resolved_scope(&self) -> anyhow::Result<Option<Arc<MdbScoselScope>>> {
        if !crate::options::group_scosel() {
            return Ok(None);
        }
        Ok(Some(self.scosel_scope()?))
    }

    fn group_index(&self) -> anyhow::Result<Arc<GroupIndex>> {
        let mut slot = self
            .group_index
            .lock()
            .map_err(|_| anyhow::anyhow!("group index lock poisoned"))?;
        if let Some(index) = slot.as_ref() {
            return Ok(index.clone());
        }
        let metadata = self.metadata()?;
        let mut worlds = Vec::new();
        for db in self.membership.element_databases() {
            if db.path.is_none() {
                continue;
            }
            worlds.extend(metadata.worlds.get(&db.dbnum).copied());
        }
        // 开关关着时 `resolved_scope` 是 `None`：不建 SCOSEL 索引，反查表只有显式 GPITEM。
        // 开关开着时复用已经懒建的 `scosel_scope`（与服务同寿命，不是每次 ancestors 重扫），
        // 规则命中写进同一张表。表本身也只建一次。
        let scope = self.resolved_scope()?;
        let index = Arc::new(GroupIndex::build_with_scope(
            self.store.as_ref(),
            &worlds,
            scope_ref(&scope),
        )?);
        *slot = Some(index.clone());
        Ok(index)
    }

    /// `root` 是分组（GPWL / GPSET）时展开到的设计元素（口径见 [`expand_group_on`]）；不是分组回 `None`。
    pub fn group_scope(&self, root: RefU64) -> anyhow::Result<Option<GroupScope>> {
        if !is_group_noun(&self.noun_of(root)?) {
            return Ok(None);
        }
        expand_group_with_rules_on(self.store.as_ref(), root, scope_ref(&self.resolved_scope()?))
            .map(Some)
    }

    /// 分组的生成范围：成员逐个走 [`Self::generation_roots_in_subtree`]，按生成根去重、保留成员先后。
    /// `root` 不是分组回 `None`。
    pub fn group_generation_scope(
        &self,
        root: RefU64,
        unit_types: &[String],
    ) -> anyhow::Result<Option<GroupGenerationScope>> {
        let Some(GroupScope {
            members,
            unresolved,
        }) = self.group_scope(root)?
        else {
            return Ok(None);
        };
        let mut roots = Vec::new();
        let mut seen = HashSet::new();
        for &member in &members {
            for generation_root in self.generation_roots_in_subtree(member, unit_types)? {
                if seen.insert(generation_root.root) {
                    roots.push(generation_root);
                }
            }
        }
        Ok(Some(GroupGenerationScope {
            members,
            roots,
            unresolved,
        }))
    }

    /// [`Self::generation_roots_in_subtree`] 的分组感知版：分组换成它成员的生成根，其余逐字相同。
    pub fn resolved_generation_roots_in_subtree(
        &self,
        root: RefU64,
        unit_types: &[String],
    ) -> anyhow::Result<Vec<GenerationRoot>> {
        match self.group_generation_scope(root, unit_types)? {
            Some(scope) => Ok(scope.roots),
            None => self.generation_roots_in_subtree(root, unit_types),
        }
    }
}

#[cfg(test)]
mod lazy_live_tests {
    use super::*;

    impl DirectTreeService {
    }

    #[test]
    fn tree_metadata_open_preserves_declaration_order_and_file_sizes() {
        use crate::e3d_direct::direct_store::DirectSchema;
        use crate::e3d_direct::mdb_membership::MdbDatabase;
        use crate::e3d_direct::mdb_route_directory::MdbRouteDirectory;

        let tmp = tempfile::tempdir().expect("tempdir");
        let order = [9204_u32, 9201, 9203, 9202];
        let mut dbs = Vec::new();
        let mut expected_sizes = HashMap::new();
        for (idx, &dbnum) in order.iter().enumerate() {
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
            put(&mut pages[1], 0x0C, 10 + idx as u32);
            put(&mut pages[1], 0x1C, 2);
            put(&mut pages[1], 0x20, 1);
            put(&mut pages[2], 0x00, 5);
            let mut bytes = pages.concat();
            bytes.extend(std::iter::repeat_n(0_u8, (idx + 1) * 128));
            let path = tmp.path().join(format!("tst{dbnum}_0001"));
            std::fs::write(&path, &bytes).expect("write synthetic db");
            expected_sizes.insert(dbnum, bytes.len() as u64);
            dbs.push(MdbDatabase {
                dbnum,
                styp: 1,
                proj: 0,
                declared_project_code: None,
                name: format!("/TST/D{dbnum}"),
                path: Some(path),
                project: Some("tree-meta-order-test".into()),
                shadowed: Vec::new(),
            });
        }
        let pack = e3d_io::schema::SchemaPack::open_version(
            e3d_io::bundled_schema_root(),
            "e3d31",
        )
        .expect("bundled schema pack");
        let templates = pack.attlib().expect("attlib").parent().expect("template dir").to_path_buf();
        let schema = Arc::new(DirectSchema::open(&templates).expect("schema opens"));
        let directory = MdbRouteDirectory::from_databases(
            "tree-meta-order-test",
            "ALL",
            &dbs,
            &templates,
        );
        let membership = Arc::new(MdbMembership::test_with_databases(
            "tree-meta-order-test",
            "ALL",
            dbs,
        ));
        let provider = MdbReadProvider::install_for_tests(
            "tree-meta-order-test",
            "ALL",
            membership.clone(),
            schema,
            directory,
        )
        .expect("install test provider");
        let store = provider.view().expect("view");
        let metadata = TreeMetadata::open(&membership, &store).expect("open metadata");

        let got_order: Vec<u32> = metadata.databases().iter().map(|db| db.dbnum).collect();
        assert_eq!(got_order, order);
        for &dbnum in &order {
            assert_eq!(metadata.file_size_of(dbnum), Some(expected_sizes[&dbnum]));
        }
        assert_eq!(metadata.file_size_of(99999), None);
    }

    #[tokio::test]
    async fn direct_tree_provider_drops_stale_service_when_is_current_false_and_invalidate_all_clears_slot() {
        use crate::e3d_direct::direct_store::DirectSchema;
        use crate::e3d_direct::mdb_membership::MdbDatabase;
        use crate::e3d_direct::mdb_route_directory::MdbRouteDirectory;

        let _invalidate_all_tests =
            crate::e3d_direct::mdb_read_store::invalidate_all_test_guard();
        let _remove_test_provider = crate::e3d_direct::mdb_read_store::RemoveTestProvider::new(
            "tree-provider-drop-test",
            "ALL",
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let dbnum = 9211_u32;
        const WORDS_PER_PAGE: u32 = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
        let write_db = |path: &std::path::Path, sesno: u32| {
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
            std::fs::write(path, pages.concat()).expect("write synthetic db");
        };

        let db_path = tmp.path().join(format!("tst{dbnum}_0001"));
        write_db(&db_path, 10);
        let pack = e3d_io::schema::SchemaPack::open_version(
            e3d_io::bundled_schema_root(),
            "e3d31",
        )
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
            project: Some("tree-provider-drop-test".into()),
            shadowed: Vec::new(),
        }];
        let directory = MdbRouteDirectory::from_databases(
            "tree-provider-drop-test",
            "ALL",
            &dbs,
            &templates,
        );
        let membership = Arc::new(MdbMembership::test_with_databases(
            "tree-provider-drop-test",
            "ALL",
            dbs,
        ));
        let reader = MdbReadProvider::install_for_tests(
            "tree-provider-drop-test",
            "ALL",
            membership.clone(),
            schema,
            directory,
        )
        .expect("install test provider");
        let store = reader.view().expect("view");
        let word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
        let refno = RefU64::from_two_nums(word0, 42);
        store.element(refno).expect("element").parsed().expect("warm open");
        assert_eq!(store.opened_dbnums(), vec![9211]);

        let svc = Arc::new(DirectTreeService {
            project: "tree-provider-drop-test".into(),
            mdb: "/ALL".into(),
            membership,
            store,
            reader: reader.clone(),
            metadata: std::sync::Mutex::new(None),
            children_memo: std::sync::Mutex::new(HashMap::new()),
            resolved_memo: std::sync::Mutex::new(HashMap::new()),
            ispe_memo: std::sync::Mutex::new(HashMap::new()),
            uda_bucket: std::sync::Mutex::new(None),
            group_index: std::sync::Mutex::new(None),
            scosel_scope: std::sync::Mutex::new(None),
        });
        let provider = DirectTreeProvider::new("tree-provider-drop-test", "ALL");
        *provider.service.write().await = Some(svc.clone());
        let weak_svc = Arc::downgrade(&svc);
        drop(svc);
        assert_eq!(weak_svc.strong_count(), 1);

        std::fs::remove_file(&db_path).expect("remove db file to simulate share disconnect");
        assert!(!weak_svc.upgrade().unwrap().is_current(), "removed file makes is_current() false");
        let mut provider = provider;
        provider.project = "nonexistent-share-offline-project".into();
        let err = provider.get().await.err().expect("open must fail when file/project unavailable");
        let _ = err;
        assert!(provider.service.read().await.is_none(), "stale service slot must be cleared on failed open");
        assert_eq!(weak_svc.strong_count(), 0, "stale DirectTreeService (and its DbSet File handles) must be dropped immediately");
        let _ = crate::e3d_direct::mdb_read_store::invalidate_all();

        let store2 = reader.view().expect("view2");
        let svc2 = Arc::new(DirectTreeService {
            project: "tree-provider-drop-test".into(),
            mdb: "/ALL".into(),
            membership: reader.membership.clone(),
            store: store2,
            reader: reader.clone(),
            metadata: std::sync::Mutex::new(None),
            children_memo: std::sync::Mutex::new(HashMap::new()),
            resolved_memo: std::sync::Mutex::new(HashMap::new()),
            ispe_memo: std::sync::Mutex::new(HashMap::new()),
            uda_bucket: std::sync::Mutex::new(None),
            group_index: std::sync::Mutex::new(None),
            scosel_scope: std::sync::Mutex::new(None),
        });
        *provider.service.write().await = Some(svc2.clone());
        let weak_svc2 = Arc::downgrade(&svc2);
        drop(svc2);
        assert!(invalidate_all().await >= 1);
        assert!(provider.service.read().await.is_none());
        assert_eq!(weak_svc2.strong_count(), 0);
    }
}
