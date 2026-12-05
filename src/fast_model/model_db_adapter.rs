//! 把进程内模型投影搬进库里的落库适配器。
//!
//! 生成侧（[`crate::fast_model::e3d_model_service`]）现在只写
//! [`crate::fast_model::model_memory_store`]，全程不认识数据库。本模块是另一头：从存储里
//! 读结构化记录，拼回 Plant UI 一直在消费的那套库行——`inst_relate` / `tubi_relate` /
//! `inst_info` / `aabb` / `trans`，外加共享网格的 `inst_geo` 与 `geo_relate`。
//!
//! **行的内容与旧发布事务逐字一致**，一条 [`ProjectedGeometry`] 携带的就是当年拼进 SQL 的
//! 同一份内容（几何身份、来源 PE、祖先链、世界盒与世界变换、mesh 身份、图元共享信息），
//! 所以这里只渲染，不回头重算几何、也不重新读盘。**变的只有行 id**，见下。
//!
//! # 行 id：一律就是记录 id，不带任何前缀（2026-09-04）
//!
//! | 行 | id |
//! | --- | --- |
//! | `inst_relate` / `inst_info` / `aabb` 世界盒 / `trans` 世界变换 | `<记录 id>` |
//! | `aabb` 共享本地盒 / `inst_geo` | `<mesh id>`——按网格做键，多个元素共用一行 |
//! | `tubi_relate` | `[pe:⟨branch⟩, 分支全局槽位]`（旧 TUBI 协议的数组 id） |
//!
//! 记录 id 本身就是身份：真实元素是 `<word0>_<word1>`，隐式管身是身份的 64 位十六进制摘要
//! （见 [`crate::fast_model::e3d_mesh_store::geometry_record_id`]），两种形状天生分得开。
//! 旧版在这之上还叠过三层前缀，本轮全撤：
//!
//! - `direct_` / `direct_world_` / `direct_shared_`：防旧生成器同表撞 id 的。今天这几张表只剩
//!   本模块一个生产写口（旧生成器的入口在非默认的 `legacy_model` feature 后面）。
//! - `direct_local_`：共享图元的**本地变换不再单开一行 `trans`**，直接以 `transform` 字段写在
//!   `geo_relate` 边上（对象形状与旧 `trans.d` 逐字相同）。`trans` 表因此回到「一个元素一行」，
//!   读侧还少一次解引用。读侧认 `transform ?? trans.d`（见 `rs-core::rs_surreal::inst`），
//!   旧行照旧能读。
//! - `derived_`：派生几何的摘要 id 不需要自证身份。**更新一律先删后插**，没有「靠 id 形状
//!   猜出还有哪些行要删」这回事。
//!
//! 因此本模块只服务**当前投影**一种命名空间：历史快照过去靠 `hist_<key>_` 前缀与
//! `snapshot_key` 字段跟当前投影挤在同一批表里，没有前缀就没法共存——而它本来也不进生产库
//! （按需快照由 [`crate::fast_model::historical_model`] 直接从存储回包 JSON）。
//!
//! 旧命名空间的悬空行由 [`render_legacy_prefix_sweep_once`] 收走：**每个库一次**，跟着这个
//! 库的第一块落库一起发出去，扫完在库上盖标记，之后不再扫。其余读口不受影响：Plant UI 走的
//! 是记录链接（`aabb.d` / `world_trans.d` / `booled_id`）与 `in` 反查，从不解析 id 形状。
//!
//! # 拼 SQL 的两条纪律
//!
//! 数据里来的文本一律走 [`sql_string`]（`noun` 是 PDMS 读回来的，摘要是上游给的）；
//! `表:⟨…⟩` 那种位置没有转义序列可用，所以走 [`bracketed_id`] **拒绝**超出机器 id 字母表的
//! 东西。裸插值一处都不留——留一处，下一个往行上加字段的人就会照抄它。
//!
//! # 回执不落库（ADR-079）
//!
//! `gen_root` 表退役：一根落库成功之后没有任何一行章要盖，「这根这一版成了」记进进程内账本
//! （`model_root_ledger`），库里模型面唯一的持久事实是 `dbnum_watermark.model_sesno`。
//! 「同一根不许被两个源会话混着发布」由同一 dbnum 只有本任务一个写者与 `generation_root_lock` 守着。
//!
//! **两种落库介质，一套行。** 库可以是进程内嵌的 kv-mem（内存模式，`in_memory_db=true`），
//! 也可以是 rocksdb（默认那台 ws 连的 SurrealDB，rocksdb 在服务器侧；不带 `ws` 的 `local`
//! 构建则是进程内嵌的 `rocksdb://<project>.rdb`）。换掉的只是介质：渲染那一半拿不到介质，
//! 两种模式下写出去的行逐字相同。[`PersistTarget`] 把句柄与介质绑在一起，回执因此说得出
//! 这一批落在哪——内存模式的行随进程一起消失，那不是「落库了」。
//!
//! # 几何之外还要落的三件
//!
//! 旧发布事务除了几何行还挂着三样，这里一并接回来（P3）：
//!
//! - **房间派生面**（[`room_edges_to_clear`]）。被对账掉的来源两个方向的
//!   房间边跟着**删除那一块**走；拿到新几何的来源排一次房间重算，跟着**回执那一块**走。
//!   两笔不能对调：清边落在删除后面的块，中途失败就留下一批指着已删几何的悬空边，而下一轮
//!   对账再也看不见那些几何；排重算落在前面的块，任务一被消费就在照着只写了一半的几何算
//!   房间归属。全库落库（[`persist_dbnum`]）只清边不排重算。
//! - **空间版本号**。动过几何的每一块在同一条事务里把 `spatial_epoch` +1——它与各库水位数对
//!   一起组成快照的启动指纹，少这一下，崩溃重启会按快照复用一棵停在旧盒上的树。
//! - **进程内空间树**。提交之后**就地**收敛（ADR-072 D4）：盒直接取投影记录的
//!   `world_bounds`（[`crate::fast_model::aabb_tree::projected_tree_entry`]），交给
//!   [`crate::fast_model::aabb_tree::converge_tree_after_persist`] 换新 / 摘旧，不回读库；
//!   只有写全局库的目标才做——树镜像的是那个库。此前这一步曾按数据窗口在不在
//!   （`file_round`）分两条路：窗口内寄进 `spatial_reconcile` 意图行等 publish 阶段重放，
//!   窗口外按已提交指针回读——publish 阶段退役，两条路收成一条。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use aios_core::RefnoEnum;
use anyhow::Context;
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::sql::{
    Array as SurArray, Id as SurId, Number as SurNumber, Object as SurObject, Thing as SurThing,
    Value as SurValue,
};

use crate::data_interface::dbnum_state::escape_surql_str;
use crate::data_interface::generation_root::refno_from_e3d;
use crate::fast_model::e3d_mesh_store::geometry_record_id;
use crate::fast_model::e3d_model_service::{f32_values, geometry_source_refno, transform_value};
use crate::fast_model::model_memory_store::{
    ModelMemoryStore, ProjectedGeometry, ProjectedShape, ProjectionScope, RootReceipt, packed_refno,
};
/// 一条 `DELETE … <->room_relate` 最多点名多少个来源（与 `delete_inst_relate_subtree` 的
/// 分块同一量级）。
const ROOM_EDGE_DELETE_CHUNK: usize = 300;

/// 这一批落库要清掉房间边的来源元素（按 refno 排序去重）。
///
/// 从 `room_publication.rs` 搬过来的（房间流程退役，t-678）：那个模块整体退了，可「删掉一条
/// 几何就要清掉它的房间边」是数据面行为——两张房间边表留着（d-757），不清就是悬空边。
/// 原来那份还带一个 `recalc` 名单去排房间待办，随房间队列一起没了，所以只剩这一个名单；
/// `RoomEffectPolicy` / `room_incremental` 两个形参在退役前就已经是空壳（渲染器里一句
/// `let _ = (policy, room_incremental);`），一并去掉。
///
/// 拿到新几何的来源不清边——重算自己先清后写，两个名单互不相交。
///
/// `slice_sources` 是这一片**删之前**库里有过的来源（[`slice_sources_on`]）。整片删掉之后
/// 它们的边一律清，本次投影里还在的那些由 `upserts` 挑回来（重算先清后写，用不着这里再清
/// 一遍）。差集正好是「这一轮不再有几何的来源」。
fn room_edges_to_clear<'a>(
    upserts: impl IntoIterator<Item = (&'a GeometryId, RefNo, &'a str)>,
    slice_sources: &[RefnoEnum],
    legacy_sources: &BTreeSet<RefnoEnum>,
) -> Vec<RefnoEnum> {
    let mut kept: BTreeSet<RefnoEnum> = BTreeSet::new();
    for (geometry_id, refno, _noun) in upserts {
        if matches!(geometry_id, GeometryId::Element { .. }) {
            kept.insert(refno_from_e3d(refno));
        }
    }
    let mut cleared: BTreeSet<RefnoEnum> = legacy_sources.clone();
    cleared.extend(slice_sources.iter().cloned());
    cleared.retain(|refno| !kept.contains(refno));
    cleared.into_iter().collect()
}

/// 渲染成落库事务里的清边语句。名单为空时渲染成空串。
fn render_room_edge_clear(cleared: &[RefnoEnum]) -> String {
    let mut out = String::new();
    for chunk in cleared.chunks(ROOM_EDGE_DELETE_CHUNK) {
        let keys: Vec<String> = chunk.iter().map(RefnoEnum::to_pe_key).collect();
        out.push_str(&crate::data_interface::helper::render_room_membership_delete(&keys));
        out.push('\n');
    }
    out
}

/// 落库介质。**换掉的只是介质**：两种模式下渲染出来的行逐字相同，本模块也不因此分叉——
/// 渲染那一半根本拿不到介质（看 [`render_records`] 的签名），所以它想分叉也分不出来。
/// 介质只进回执，让调用方说得出这一批落在哪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistMedium {
    /// rocksdb。`external` 形态是 ws 连的那台外置 SurrealDB——rocksdb 在服务器那一侧；
    /// 不带 `ws` 的 `local` 构建走进程内嵌的 `rocksdb://<project>.rdb`。
    /// 两者的共同点、也是这一档唯一要紧的性质：**行活得过进程重启**。
    RocksDb,
    /// 进程内嵌 kv-mem（`store_mode = "mem"`）。行落在进程里：
    /// 进程一退整库就没了，外面也没有端口可连。
    Mem,
}

impl PersistMedium {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RocksDb => "rocksdb",
            Self::Mem => "mem",
        }
    }

    /// 这一批行能不能活过进程重启。内存介质活不过——回执里点名它，免得把
    /// 「落库了」当成「留下来了」。
    ///
    /// 它同时也回答「别的进程读不读得到」。原来那是两个问题（`spawned-mem` 不 durable
    /// 但读得到），自带存储两档退役之后两个问题合一，`is_reachable()` 跟着删了。
    pub fn is_durable(self) -> bool {
        matches!(self, Self::RocksDb)
    }
}

/// 落库目标：一个库句柄，外加它是什么介质。
///
/// 两样绑在一起是有意的：句柄自己说不出它连的是 kv-mem 还是 rocksdb（`Surreal<Any>` 就是
/// 为了让引擎对上层不可见），拆开传迟早会出现一份说错介质的回执。
#[derive(Debug, Clone, Copy)]
pub struct PersistTarget<'a> {
    db: &'a Surreal<Any>,
    medium: PersistMedium,
    /// 提交之后要不要把进程内空间树收敛到这批新指针上。
    ///
    /// 树（`GLOBAL_AABB_TREE`）镜像的是**全局那个库**，所以只有写全局库的目标才该动它：
    /// 自带句柄的目标写的是别处，让它去收敛全局树，就是拿另一个库的指针污染这棵树。
    converge_spatial: bool,
    /// 提交之后要不要把逐根成败记进进程内的生成根账本（ADR-079）。
    ///
    /// 账本与空间树同一条纪律：它镜像的是**全局那个库**的模型面，只有写全局库的目标才该记；
    /// 自带句柄的目标（测试、旁路库）写的是别处，记进账本就是拿别的库的成败冒充本进程的。
    record_ledger: bool,
}

impl PersistTarget<'_> {
    /// 本进程配置指定的那个目标：全局 `SUL_DB`，介质按 `options::store_mode()` 判。
    ///
    /// 判法与 `lib.rs` 的连库分派逐档对齐：`ws` 在场时由 `store_mode` 说了算，
    /// 只有不带 `ws` 的 `local` 构建才落在进程内嵌 rocksdb 上。
    pub fn process() -> PersistTarget<'static> {
        let medium = if cfg!(feature = "ws") {
            match crate::options::store_mode() {
                crate::options::StoreMode::RocksDb => PersistMedium::RocksDb,
                crate::options::StoreMode::Mem => PersistMedium::Mem,
            }
        } else {
            PersistMedium::RocksDb
        };
        PersistTarget {
            db: &aios_core::SUL_DB,
            medium,
            converge_spatial: true,
            record_ledger: true,
        }
    }

    /// 自带句柄的目标，介质由调用方说明。测试与将来独立开库的落库路径走这条。
    pub fn new(db: &Surreal<Any>, medium: PersistMedium) -> PersistTarget<'_> {
        PersistTarget {
            db,
            medium,
            converge_spatial: false,
            record_ledger: false,
        }
    }

    /// 测试专用：自带句柄**且**提交后收敛全局空间树——给「落库后树 = 投影盒」的 `mem://`
    /// 用例用。生产上只有 [`Self::process`] 才该动树，所以不对外。
    #[cfg(test)]
    pub(crate) fn converging_for_test(
        db: &Surreal<Any>,
        medium: PersistMedium,
    ) -> PersistTarget<'_> {
        PersistTarget {
            converge_spatial: true,
            ..Self::new(db, medium)
        }
    }

    pub fn medium(&self) -> PersistMedium {
        self.medium
    }

    /// 这个目标写的那个库的句柄（反向传播的反查要拿它读 `tubi_relate` / `inst_relate.anc`，与随后写边的是同一个库）。
    pub fn db(&self) -> &Surreal<Any> {
        self.db
    }
}

/// 一次落库落了多少行、落在哪。行数口径与旧 `E3dPersistReport` 的 `upserted` 相同：
/// 数的是几何记录，不是语句条数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistedRows {
    pub medium: PersistMedium,
    pub upserted: usize,
    /// **这一轮掉了几何的来源数**，不是删掉的行数。整片删走谓词，库不回报删了几行
    /// （[`render_slice_delete`]）；能数的只有「整片删之前有、这一轮投影里没有」的那些来源
    /// ——房间边与空间树条目也正是按它们摘的。
    pub removed: usize,
    pub receipts: usize,
    /// 真正发出去的事务笔数（切块之后一根不再等于一笔）。空块不发也不计。
    pub commits: usize,
}

impl PersistedRows {
    fn none(medium: PersistMedium) -> Self {
        Self {
            medium,
            upserted: 0,
            removed: 0,
            receipts: 0,
            commits: 0,
        }
    }
}

/// 让一个生成根在库里与当前投影逐条对齐，一个事务落地。
///
/// 存储是快照而不是流水，所以这里走对账：库里这根名下由 e3d-model 写过、而存储里已经没有
/// 的几何，就是要删的陈旧行。只服务当前投影——历史快照从来不进生产库，它的记录由
/// [`crate::fast_model::historical_model`] 直接回包。
pub async fn persist_root(root: RefNo) -> anyhow::Result<PersistedRows> {
    persist_root_on(PersistTarget::process(), ModelMemoryStore::global(), root).await
}

/// 跑一次旧 `direct_*` 命名空间的清扫（[`render_legacy_prefix_sweep_once`]）。
///
/// [`persist_dbnum`] 的收尾自己会调它，这条另外露出来是给运维口：一个库已经整库重生成过
/// 了、想单独把旧行收掉，不必再整库落一遍。两道守卫在语句里，什么时候调都不会误删。
pub async fn sweep_legacy_prefixes(target: PersistTarget<'_>) -> anyhow::Result<()> {
    target
        .db
        .query(publication_transaction(&render_legacy_prefix_sweep_once()))
        .await
        .and_then(|response| response.check())
        .context("清扫旧 direct_* 命名空间")?;
    Ok(())
}

/// 把一个库当前投影里的每一根都对齐进库，一根一笔事务。
///
/// 整库生成之后用它收尾：生成侧只写进程内投影，这一步才让 Plant UI 看得见。逐根落而不是
/// 一整批落，是为了让一根的失败只赔掉那一根。
///
/// **持久介质上别直接调它。** 那一档 durable 行只过 write-behind 那道缝（ADR-071），后台
/// worker 一拿到根就开始刷；这时再调本函数就是第二个写者，跟它抢同一批行，热库上实测会撞
/// `read or write conflict` 把整笔推掉。要等行落下来用
/// [`wait_until_model_rows_are_durable`]，它自己会挑对那一档该走哪边。
pub async fn persist_dbnum(dbnum: u32) -> anyhow::Result<PersistedRows> {
    let target = PersistTarget::process();
    let store = ModelMemoryStore::global();
    let mut total = PersistedRows::none(target.medium);
    for root in store.roots(ProjectionScope::Current) {
        if root.dbno() != dbnum {
            continue;
        }
        // 全库生成只清房间边、不逐元素排重算（ADR-010 §4 收窄 1：整库以启动全量房间
        // 重建收尾，给每个元素排一次重算等于把那件事做两遍）。
        let rows = persist_root_on(target, store, root).await?;
        total.upserted += rows.upserted;
        total.removed += rows.removed;
        total.receipts += rows.receipts;
        total.commits += rows.commits;
    }
    // 整库重写完了才轮到旧命名空间：这一刻它才真的悬空。自带两道守卫（这个库扫过没有、
    // 旧命名空间还有没有活引用），所以放在这里不需要调用方判断什么时候该扫。
    sweep_legacy_prefixes(target).await?;
    Ok(total)
}

/// [`wait_until_model_rows_are_durable`] 的结局。
#[derive(Debug, Clone, Copy)]
pub struct DurableFlush {
    pub medium: PersistMedium,
    /// 持久介质：开始等的时候还有几根没落。内存介质：本函数自己落了几根。
    pub roots: usize,
    pub waited: Duration,
}

/// 一次性工具的收尾：等这个库的模型行**真的**落进库。
///
/// 生产任务不用它——任务在收尾前用 [`model_write_behind::await_roots_durable`] 等**自己那批根**
/// （ADR-076 D2），这里等的是该库此刻压在队列里的**全部**根：一次性命令（烟测、运维口）跑完就退，
/// 进程一没后台 worker 跟着没，行只落了一半。
///
/// **持久介质上它一行都不写**，只是等那道缝把已经交出去的根刷完。别改成在这里调
/// [`persist_dbnum`]：那是第二个写者，跟后台 worker 抢同一批行，热库上实测会撞
/// `read or write conflict` 把整笔推掉。
///
/// 两档内存介质走的是另一半：`publish` 在非持久 store 上只提交内存投影、根本不登记
/// write-behind（那里没有「后来会落」这回事），所以这一档由本函数补一次 [`persist_dbnum`]
/// ——此时没有第二个写者，抢不起来。
///
/// 被判死（`Blocked`）的根不会自己好；等到没有一根还能往前走才收工，报出来的是完整名单。
/// 重试次数不设上限——工具等的是「落完」，期限只有 `timeout` 一道。
///
/// [`model_write_behind::await_roots_durable`]: crate::fast_model::model_write_behind::await_roots_durable
pub async fn wait_until_model_rows_are_durable(
    dbnum: u32,
    timeout: Duration,
) -> anyhow::Result<DurableFlush> {
    use crate::fast_model::model_write_behind::{FlushBudget, await_roots_durable, pending_roots};

    let started = Instant::now();
    let medium = PersistTarget::process().medium;
    if !crate::options::store_mode().is_durable() {
        let rows = persist_dbnum(dbnum).await?;
        return Ok(DurableFlush {
            medium,
            roots: rows.commits,
            waited: started.elapsed(),
        });
    }
    let roots = pending_roots(dbnum);
    let outcome = await_roots_durable(
        dbnum,
        &roots,
        FlushBudget {
            max_attempts_per_root: u32::MAX,
            deadline: timeout,
        },
    )
    .await;
    if !outcome.blocked.is_empty() {
        anyhow::bail!(
            "dbnum {dbnum} 有 {} 根被 write-behind 判死：{}",
            outcome.blocked.len(),
            outcome
                .blocked
                .iter()
                .map(|(root, error)| format!("{root} {error}"))
                .collect::<Vec<_>>()
                .join("；")
        );
    }
    anyhow::ensure!(
        outcome.exhausted.is_empty(),
        "等 dbnum {dbnum} 的模型行落库超过 {timeout:?}，还剩 {} 根",
        outcome.exhausted.len()
    );
    Ok(DurableFlush {
        medium,
        roots: roots.len(),
        waited: started.elapsed(),
    })
}

/// [`persist_root`] 的可注入形态：落库目标与存储都由调用方给。一根一笔事务。
pub async fn persist_root_on(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    root: RefNo,
) -> anyhow::Result<PersistedRows> {
    persist_root_impl(target, store, root).await
}

/// 一组最多装这么多根（[`persist_roots_batched`]）：ADR-071 D2 的跨根合块（d-932 保留），
/// 7997 六千多根不再是六千多笔事务。组的大小只是这一个常量：组内按 `tx_limits` 的字节上限合块、
/// 一组一批事务；每根的房间边紧跟它自己的模型行、同一块同一事务（ADR-073 D1 / W2），一根一组
/// 还是几百根一组都是同一条路。房间算不出来的根在写库**之前**就剔出组、单独记失败（ADR-073 D2）；
/// 写库失败的赔付边界是根：同组其它根继续独立提交。
pub const BATCHED_PERSIST_ROOTS_PER_GROUP: usize = 512;

/// 一笔发布事务最多装这么多条几何记录。
///
/// **按条数装块，不按字节。** 字节量随几何复杂度浮动，同一个数字在不同库上差一个量级，
/// 调的人没有参照；条数是调用方数得出来的那个量。一根装不下就发好几笔——2026-09-14 之前
/// 这里是「一根一笔、装不下整根失败」，AMS 7997 的 `16189/0` 一个人装着全部 52,373 件、
/// 渲成 66 MB，于是那个库根本初始化不了。
pub const PERSIST_CHUNK: usize = 2_000;

/// 一笔事务渲成语句之后的硬上限。**不是装块的判据**（那是 [`PERSIST_CHUNK`]），是兜底：
/// 按条数切出来的块仍然超过它，就对半劈开重渲；劈到单条还超，那一条本身有问题，报错。
pub(crate) const PUBLICATION_STATEMENT_HARD_CAP: usize = 8 * 1024 * 1024;

/// 同时在飞的根级写者数。**定死为 1**（512 根合块、单写者）；环境变量 `AIOS_MODEL_PERSIST_WRITERS`
/// 只是实验开关，> 1 时出声告警。
///
/// 2026-09-14 实测（AMS 7997，142 个 ZONE 根，52,373 件，`e3d_persist_smoke --batched`，每轮全新空库）：
///
/// | 介质 | 1 写者 | 4 写者 | 8 写者 |
/// | --- | --- | --- | --- |
/// | kv-mem 内嵌 | 16.3 s | 17.4 s | 21.9 s |
/// | RocksDB（fork surreal，ws） | 19.6 s | 47.5 s | 85.2 s |
///
/// 提交耗时合计随写者数线性放大（kv-mem 15.7 → 60.8 → 118 s；RocksDB 18.6 → 166 → 626 s）：
/// 一台 SurrealDB 的提交本来就是串行的——kv-mem 一把全局写锁，RocksDB 乐观事务在提交点互撞、
/// 再被逐笔冲突重试放大（单笔最长 27–55 s）。多写者抢不到并行，只多付锁等待与重试。
/// 并发该花在生成侧（ZONE 根让几何闸利用率 6% → 39%）和生成与落库的重叠上，不在写者数上。
/// 想让多写者有落点，得是多个 datastore / 分片，那不是这个开关能给的。
///
/// > 1 时 [`persist_roots_batched_unacked_impl`] 不再把根合成一组，而是每根自己一串事务、最多这么多根
/// 同时提交（见 [`persist_shares_concurrently`]）。根之间的行按 `anc` 天然不相交，会撞的只有
/// 每笔都带的 `spatial_epoch:current` 与内容寻址的共享 `inst_geo` / 共享本地盒——那是乐观事务的
/// 「read or write conflict」，由 [`commit_publication_transaction`] 逐笔重试吸收，不升级成整根失败。
pub fn persist_writers() -> usize {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let writers = std::env::var("AIOS_MODEL_PERSIST_WRITERS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 64);
    if writers > 1 {
        WARNED.call_once(|| {
            log::warn!(
                "AIOS_MODEL_PERSIST_WRITERS={writers}：多写者是实验开关，2026-09-14 实测在 kv-mem 与 RocksDB 上都比单写者慢（RocksDB 4 写者 2.4×、8 写者 4.4×），生产请留默认 1"
            );
        });
    }
    writers
}

/// 提交一笔发布事务（`BEGIN … COMMIT`），只对写冲突按指数退避重试。
///
/// 整笔原子：冲突时一行都没落，原样重发是安全的。别的错误（语句错、超上限、传输断）原样返回，
/// 由调用方按根归因。多写者并发时这里是唯一的撞点处理，不要在外面再包一层整根重试。
async fn commit_publication_transaction(
    db: &Surreal<Any>,
    statements: &str,
    context: &str,
) -> anyhow::Result<()> {
    let sql = publication_transaction(statements);
    crate::surreal_retry::retry_surreal_write_operation(context, || {
        // 每次尝试拷一份 `String` 进 future：借 `&str` 进去会让整条 async 链的 `Send` 推断卡在
        // 「对某个具体生命周期才成立」上（写库进程里这段跑在 spawn 出去的任务上）。
        // 一笔 2–3 MB、提交本身几百毫秒，这一拷不值一提。
        let sql = sql.clone();
        async move {
            db.query(sql)
                .await
                .map_err(anyhow::Error::from)
                .and_then(check_publication_response)
        }
    })
    .await
}

/// 把一批记录按 [`PERSIST_CHUNK`] 条切开渲染，返回 `(条数, SQL)`。
///
/// 管身槽位的发号表（`tube_slots`）跨块延续，所以劈开之后 id 不会撞；劈半重渲时先在副本上
/// 试，成了才写回去，不然半次失败的渲染会把号段吃掉。
fn render_record_chunks(
    records: &[ProjectedGeometry],
    mode: WriteMode,
    tube_slots: &mut BTreeMap<(u32, u32), usize>,
) -> anyhow::Result<Vec<(usize, String)>> {
    let mut rendered = Vec::new();
    let mut pending = VecDeque::from_iter(records.chunks(PERSIST_CHUNK.max(1)));
    while let Some(chunk) = pending.pop_front() {
        let mut slots = tube_slots.clone();
        let sql = render_chunk(chunk, mode, &mut slots)?;
        if sql.len() > PUBLICATION_STATEMENT_HARD_CAP && chunk.len() > 1 {
            let (left, right) = chunk.split_at(chunk.len() / 2);
            pending.push_front(right);
            pending.push_front(left);
            continue;
        }
        anyhow::ensure!(
            sql.len() <= PUBLICATION_STATEMENT_HARD_CAP,
            "single geometry record renders to {} bytes, over the {PUBLICATION_STATEMENT_HARD_CAP} byte transaction cap",
            sql.len()
        );
        *tube_slots = slots;
        rendered.push((chunk.len(), sql));
    }
    Ok(rendered)
}

/// 把渲好的块按条数装进一串事务：`prelude`（分支重置 / 整片删 / 清边）进第一笔，
/// `epilogue`（回执）进最后一笔。
///
/// **顺序是这套切块敢成立的全部理由**：删在第一笔、章在最后一笔，中途崩就是「有行没回执」
/// ——那根不是 [`RootShare::reconciliation_ready`]，下一轮不敢整片删、只 upsert，直到重新
/// 盖上章；而窗口规划器眼里它仍未发布，会重生成。空事务不发。
fn pack_publication_transactions(
    prelude: &str,
    pieces: &[(usize, String)],
    epilogue: &str,
    bump_spatial_epoch: bool,
) -> Vec<String> {
    let mut transactions = Vec::new();
    let mut current = String::from(prelude);
    let mut packed = 0usize;
    for (records, sql) in pieces {
        if packed > 0 && packed + records > PERSIST_CHUNK {
            transactions.push(std::mem::take(&mut current));
            packed = 0;
        }
        current.push_str(sql);
        packed += records;
    }
    current.push_str(epilogue);
    transactions.push(current);
    transactions.retain(|statements| !statements.is_empty());
    if bump_spatial_epoch {
        // 「凡是改变了树应有内容的已提交变更，都在同一事务内把 epoch +1」——落库改的正是树
        // 镜像的那些 `inst_relate.aabb` 指针，所以每一笔都要带，不能只带最后一笔。多 bump
        // 几次无害：这个号只与 sidecar 比相等，至多让下次启动多做一次指针重建。
        for statements in &mut transactions {
            statements.push_str(&crate::fast_model::aabb_tree::render_spatial_epoch_bump());
            statements.push('\n');
        }
    }
    transactions
}

/// 一次合块落库的账（ADR-071 / ADR-073 D1）。
#[derive(Debug, Clone, Default)]
pub struct BatchedPersist {
    /// 成功提交的行数账（介质随目标）。
    pub rows: Option<PersistedRows>,
    /// 没落进去的根与原因：房间算不出来（写前剔出组，原因带「room membership」）、或所在组
    /// 任一块写库失败，整根都在这里。
    pub failed: Vec<(RefNo, String)>,
    /// Typed form consumed by the write-behind state machine.  `failed` stays
    /// as the compatibility view for synchronous callers.
    pub(crate) failures: Vec<RootPersistFailure>,
    /// Durable transaction results which have not yet been accepted as a
    /// process-local ACK.  The write-behind coordinator performs that exact
    /// identity check after the adapter returns.
    pub(crate) acknowledged: Vec<ExactAckCandidate>,
    /// 实际发出的组数（≤ [`BATCHED_PERSIST_ROOTS_PER_GROUP`] 根一组）。
    pub groups: usize,
    /// 随模型行同事务写下的房间归属边数（ADR-073 D1）。
    pub room_edges: usize,
    /// 房间边直接用回执带来的（bake 时算好，B/T4）的根数。
    pub room_carried: usize,
    /// 房间边在 flush 时用投影记录现算（回读 `.mesh`）的根数——回执没带 / 代号不等 / 构件集不等。
    pub room_recomputed: usize,
    /// 本批真正提交过的最大一笔 SurrealQL 事务字节数。
    pub max_transaction_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistFailureKind {
    Retryable,
    Blocked,
}

#[derive(Debug, Clone)]
pub(crate) struct RootPersistFailure {
    pub root: RefNo,
    pub kind: PersistFailureKind,
    pub error: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ExactAckCandidate {
    pub root: RefNo,
    pub ack: crate::fast_model::model_memory_store::RootPublicationAck,
}

impl BatchedPersist {
    fn push_failure(&mut self, root: RefNo, kind: PersistFailureKind, error: String) {
        self.failed.push((root, error.clone()));
        self.failures.push(RootPersistFailure { root, kind, error });
    }
}

/// 一根在合块里的份：记录、回执、能不能拿它做对账。
struct RootShare {
    root: RefNo,
    records: Vec<ProjectedGeometry>,
    receipt: Option<RootReceipt>,
    /// 这根路由成员的目录 P 点集（`pe_ptset` 行，[`crate::fast_model::ptset_rows`]）。`None` = 内存投影里没有这根的条目
    /// （这一世没带着点集提交过），库里的 `pe_ptset` 行一个不动；`Some` 才清旧行、写新行。
    point_sets: Option<Vec<crate::fast_model::ptset_rows::ProjectedPointSet>>,
    /// 这根的 3D 线框投影（`model_line` 独立分表，绝不进入 `inst_relate` / 空间树 / 房间 / 体积）。
    lines: Option<Vec<crate::fast_model::model_memory_store::ProjectedLine>>,
}

impl RootShare {
    fn load(store: &ModelMemoryStore, root: RefNo) -> anyhow::Result<Self> {
        let scope = ProjectionScope::Current;
        let records = store.records_of_root(scope, root);
        let receipt = store.receipt(scope, root);
        let point_sets = store.point_sets_of_root(scope, root);
        let lines = store.lines_of_exact_root_opt(scope, root);
        if let Some(receipt) = receipt.as_ref() {
            anyhow::ensure!(
                receipt.geometry_count == records.len(),
                "root {root} projection is incomplete: receipt expects {} geometries, store has {}",
                receipt.geometry_count,
                records.len()
            );
            let packed_root = packed_refno(root);
            // ADR-080 D3：记录上的 `source_sesno` 是「这条记录最后一次真正生成的会话」，
            // 「这根推进到哪了」由回执单独表达。单元级发布只重建变了的那几件，没动的记录仍停在
            // 更早的会话上——所以是 `<=` 不是 `==`。比回执**新**的记录仍然是错：那意味着有人把
            // 几何投进来却没盖章，这根的全集就不是回执说的那一份。
            anyhow::ensure!(
                records.iter().all(|record| {
                    record.source_sesno <= receipt.source_sesno
                        && record.ancestors.contains(&packed_root)
                }),
                "root {root} projection contains records outside its receipt scope"
            );
        }
        Ok(Self {
            root,
            records,
            receipt,
            point_sets,
            lines,
        })
    }

    /// 有回执才能拿投影当「全集」去对账；没有回执的根可能只是半份或刚恢复的视图
    /// （与 [`persist_root_chunks_impl`] 的 `reconciliation_ready` 同一条规矩）。
    fn reconciliation_ready(&self) -> bool {
        self.receipt.is_some()
    }
}

/// 过了房间关卡、要进本组事务的一根（[`room_stage`] 的产物）。
///
/// 渲染用的记录是该根自己的全集。嵌套根与祖先根共有记录会重复发送、由幂等写收敛；
/// 事务成功前不得把“认领”传播给下一根。
struct LiveShare<'a> {
    share: &'a RootShare,
    /// 本根自己的完整记录，保持投影顺序。跨根重复依靠幂等写收敛；事务成功前不传播认领。
    claimed: Vec<ProjectedGeometry>,
    /// 这一根两张房间边的语句（`;\n` 收尾；没有计算器或没有几何时为空）。
    room_statements: String,
    /// 算出来的成员边数（`room_relate`）。
    room_edges: usize,
    /// 这一根的边是从哪来的（回执带来的 / 这里现算的 / 没算）。
    room_source: RoomEdgeSource,
}

/// 一根在 [`room_stage`] 里房间边的来源（B/T4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoomEdgeSource {
    /// bake 时算好、随回执带来的（`RootReceipt::room`），三道闸都过了，这里只渲染。
    Carried,
    /// 这里用投影记录现算（回执没带 / 代号不等 / 构件集不等）——回读 `.mesh` 取点。
    Recomputed,
    /// 没有计算器（房间开关关 / 底层适配器直调）或这一根没有几何：不算也不写新边。
    NotComputed,
}

/// 回执带来的边能不能直接用（B/T4 三道闸，纯函数）：`carried.generation` 与此刻计算器代号相等；
/// `carried.elements` 与本根记录的构件集**相等**（少一个多一个都不行——渲染对 `claimed` 的每个构件先删后插，
/// 拿只覆盖部分构件的边去渲，没动的构件的边会被删掉而不补；嵌套根共享记录、局部发布后的整根形状都在
/// 这里被挡下）；都过了 → `Some(边)`，否则 `None`，调用方现算。
fn carried_edges_for<G: crate::fast_model::room_model::RoomInput>(
    carried: Option<&crate::fast_model::model_memory_store::CarriedRoomEdges>,
    resident_generation: &str,
    claimed: &[G],
) -> Option<Vec<crate::fast_model::room_model::ElementRoomEdge>> {
    let carried = carried?;
    if carried.generation != resident_generation {
        return None;
    }
    let elements: BTreeSet<String> = claimed
        .iter()
        .map(|record| record.element().to_string())
        .collect();
    let listed: BTreeSet<&str> = carried.elements.iter().map(String::as_str).collect();
    if elements.len() != listed.len() || !elements.iter().all(|e| listed.contains(e.as_str())) {
        return None;
    }
    Some(
        carried
            .edges
            .iter()
            .map(crate::fast_model::room_model::ElementRoomEdge::from_carried)
            .collect(),
    )
}

/// 房间关卡（ADR-073 D1 / D2）：写库**之前**逐根拿到房间归属——输入只有该根的内存投影、任务开工时
/// 冻住的计算器与回执带来的边，一句库不读。回执带了边且三道闸都过（[`carried_edges_for`]）就只渲染
/// （B/T4：bake 时已算，不再回读 `.mesh`）；否则用投影记录现算。算不出来（盒子不可用、面板网格不全）的
/// 根在这里就剔出本组、带原因记进失败名单，房间失败 = 该根失败；其余根照常往下走。与组大小无关：
/// 一组一根或一组几百根都是同一条路。`rooms` 为 `None`（房间开关关闭，或显式的底层适配器调用）时不算
/// 也不写新边，模型根仍往下持久化，只由对账那一半清掉被删来源的旧边。
fn room_stage<'a>(
    group: &'a [RootShare],
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> (Vec<LiveShare<'a>>, Vec<(RefNo, String)>) {
    let mut live = Vec::with_capacity(group.len());
    let mut failed = Vec::new();
    for share in group {
        // 每根事务携带自己的全集。祖先根失败后，随后嵌套根仍能独立写下共享记录与房间边。
        let claimed = share.records.clone();
        let (room_statements, room_edges, room_source) = match rooms {
            Some(calculator) if !claimed.is_empty() => {
                let carried = carried_edges_for(
                    share
                        .receipt
                        .as_ref()
                        .and_then(|receipt| receipt.room.as_ref()),
                    calculator.resident_generation(),
                    &claimed,
                );
                let (edges, source) = match carried {
                    Some(edges) => (edges, RoomEdgeSource::Carried),
                    None => match calculator.calculate_for_root(&claimed) {
                        Ok(edges) => (edges, RoomEdgeSource::Recomputed),
                        Err(error) => {
                            // 这一根一行都不落；同组更晚的根始终携带自己的完整记录。
                            failed.push((
                                share.root,
                                format!(
                                    "room membership of root {} could not be computed: {error:#}",
                                    share.root
                                ),
                            ));
                            continue;
                        }
                    },
                };
                (
                    calculator.render_root_room_edges(&claimed, &edges),
                    edges.len(),
                    source,
                )
            }
            _ => (String::new(), 0, RoomEdgeSource::NotComputed),
        };
        live.push(LiveShare {
            share,
            claimed,
            room_statements,
            room_edges,
            room_source,
        });
    }
    (live, failed)
}

/// 一批生成根名下、模型面已经落过的来源元素（去重、按 refno 排序）。
///
/// 这**不是**对账：它不取几何身份、不与投影比身份、也不缓存。它只回答一个问题——
/// 「这一片里有哪些来源元素」，因为两件下游拿不到谓词：房间边要按来源清
/// （[`room_edges_to_clear`]），进程内空间树要按来源摘
/// （[`crate::fast_model::aabb_tree::converge_tree_after_persist`]）。**行本身不靠它删**，
/// 删整片走 [`render_slice_delete`] 的谓词，一个 id 都不用点名。
///
/// 读的大小由**这一批根**决定，不再由「库里至今攒了多少」决定。旧的整库基线读在 7997 上
/// 68 组累计约 180 万行、单笔事务从 400 ms 涨到 1,280 ms，就是因为它读的是自己刚写进去的
/// 东西——那是 O(N²)。走 `idx_inst_relate_anc`。
///
/// 管身不在其中：隐式管身的来源是 BRAN，房间边与树条目都不按它记
/// （[`room_edges_to_clear`] 同样只认 `GeometryId::Element`）。
async fn slice_sources_on(
    db: &Surreal<Any>,
    packed_roots: &[i64],
) -> anyhow::Result<Vec<RefnoEnum>> {
    if packed_roots.is_empty() {
        return Ok(Vec::new());
    }
    // 两路分开读、各走 `idx_inst_relate_anc`，不写成一条 `… OR …`（见 [`durable_records_sql`] 的说明）：模型面写的行，
    // 加上老生成链留下的带几何指针的同根老行——整片删（[`render_slice_delete`]）两种都删，它们的来源都要进清边 /
    // 摘树的名单。
    //
    // [`durable_records_sql`]: crate::fast_model::model_record_reader
    let mut response = db
        .query(
            "SELECT VALUE record::id(in) FROM inst_relate \
             WHERE anc CONTAINSANY $roots AND model_sesno != NONE;\n\
             SELECT VALUE record::id(in) FROM inst_relate \
             WHERE anc CONTAINSANY $roots AND model_sesno = NONE \
             AND aabb != NONE AND world_trans != NONE;",
        )
        .bind(("roots", packed_roots.to_vec()))
        .await
        .context("read model slice sources")?
        .check()?;
    let mut keys: Vec<String> = response.take(0)?;
    keys.extend(response.take::<Vec<String>>(1)?);
    let mut sources = BTreeSet::new();
    for key in keys {
        let refno = crate::fast_model::e3d_model_service::parse_refno(&key)
            .with_context(|| format!("model slice source {key}"))?;
        sources.insert(refno_from_e3d(refno));
    }
    Ok(sources.into_iter().collect())
}

/// 一批生成根名下模型面**整片**的删除：不先读、不点名 id，谓词直接圈。
///
/// 谓词与 [`collect_record`] 写行时的作用域同构（`anc` 里有这个打包根、且这行是模型面写下
/// 的），所以「删整片 + 插整片」写的行数与旧的「对账出陈旧行再删」完全一样——存活的行反正
/// 要被重插一遍。换来的是那条整库对账读整个消失。
///
/// `model_sesno != NONE` 是护栏：属性面独有的行（`pdms_inst` 写的、从没被模型碰过的）不带
/// 这一列，谓词碰不到它们。
///
/// **护栏有一个例外（2026-10-24，ADR-088）：带几何指针的同根老行一并删。** 老生成链（`pdms_inst`）写的 `inst_relate` 行与模型面
/// 同 id（`inst_relate:<a>_<b>`）、不带 `model_sesno`；有回执的根是模型面对这根的全集，投影在时这些老行本来就不对外，可
/// 插入是 `INSERT IGNORE`——不删，模型面的新行就一次也落不进库，冷读（重启后、逻出后）答的永远是第一次生成的几何
/// （夹具 8023 真机：BRAN `24384/23257` 的 FTUBE 在 E3D 里抬到 U3400、库上永远 2900，`docs/plans/2026-10-24-increment-records-server-gaps-plan.md`
/// W4 落地记录）。老行的键并进 `$slice_keys`，与模型面的键同一套点删：关系行本身，加上**同键**的 `inst_info` / `aabb` / `trans`——
/// 那是模型面自己的槽位，老行在时模型面每一轮的 `INSERT IGNORE` 都把盒 / 变换插进了槽位、关系行却被老行挡在外面，槽位里
/// 留的是第一轮的几何（同一根真机：老行删掉、关系行落进来了，FTUBE 却指着 2900 那一套孤儿盒），不连着删就是把它们认成新行。
/// 老行自己指着的 `aabb` / `trans` / `inst_info` 按摘要另键、可能被别的实例共用，**不顺指针删**，留给可达性 GC。没有几何指针的
/// 属性面行照旧碰不到（模型冷读 `aabb.d != NONE AND world_trans.d != NONE` 本来也看不见它们）。不按本批要写的 id 点删：
/// 一根两千件就是两千项的 `type::thing()` 数组，正是 [`persist_group`] 给有回执的根改走 `Initial` 要省掉的那笔账；谓词走
/// `idx_inst_relate_anc`，与上面两句同价。
///
/// 形状上照着 [`render_spooled_scope_cleanup`]，但**删的那几句一律点名记录、不下谓词**：
/// 先把关系行的 id 与 `out` 捞进变量，再把 `aabb` / `trans` 的记录 id 直接拼出来
/// （它们与关系行同名），`DELETE $数组` 是逐条点删，不扫表。
///
/// 谓词形态在这里是个陷阱，AMS 8000 实测过：`DELETE aabb WHERE record::id(id) IN $ids`
/// 里 `record::id(id)` 是**列上的函数**，优化器整条放弃索引退回 `Iterate Table`，然后对
/// 扫到的每一行再去 2,500 项的数组里线性找一遍——两张表两句 OR，一次发布两千多件就是
/// 上千万次数组比较。同一类坑 `fast_delete` 的文档里写过（列上套 `<int>` 也会丢索引）。
fn render_slice_delete(packed_roots: &[i64]) -> String {
    if packed_roots.is_empty() {
        return String::new();
    }
    let roots = packed_roots
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // `inst_info` / `aabb` / `trans` 与关系行**同键**（`collect_record` 就是这么写的，
    // `append_geometry_removal` 也是这么删的），所以直接拼记录，不从 `out` 上取——
    // 烘焙实体那一行根本没有 `out`（网格挂在 `booled_id` 上），取出来是一串 NONE，
    // `DELETE` 见到 NONE 会整笔事务失败。
    //
    // 管身**不同键**：`tubi_relate` 的 id 是分支槽位数组 `[pe:⟨branch⟩, n]`，而它的盒与变换
    // 按几何记录 id（摘要）落在 `aabb:⟨digest⟩` / `trans:⟨digest⟩`（`collect_record` 的管身
    // 那一行）——从槽位 id 拼 `aabb:[pe, n]` 拼出来的是一个不存在的记录，删了等于没删，
    // 管身一消失盒与变换就成了孤儿行。只能顺着行上的 `aabb` / `world_trans` 指针删；护栏
    // 保证圈到的都是模型面写的行，两个指针恒在，不会出 NONE。
    //
    // `geo_relate` 是唯一一句带谓词的：它的 id 是 `[inst_info, inst_geo]` 数组、从 `inst_info`
    // 一侧拼不出来，只能按 `in` 找——走 `idx_geo_relate_in`，且照 [`append_geometry_removal`]
    // 的路子先 `SELECT` 出 id 再 `DELETE`（部署引擎上 `DELETE … WHERE` 不走索引）。
    format!(
        "LET $slice_model_keys = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINSANY [{roots}] AND model_sesno != NONE;\n\
         LET $slice_legacy_keys = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINSANY [{roots}] AND model_sesno = NONE \
         AND aabb != NONE AND world_trans != NONE;\n\
         LET $slice_keys = array::union($slice_model_keys, $slice_legacy_keys);\n\
         LET $slice_tubes = SELECT id, aabb, world_trans FROM tubi_relate \
         WHERE anc CONTAINSANY [{roots}] AND model_sesno != NONE;\n\
         LET $slice_infos = $slice_keys.map(|$key| type::thing('inst_info', $key));\n\
         DELETE (SELECT VALUE id FROM geo_relate WHERE in IN $slice_infos);\n\
         DELETE $slice_infos;\n\
         DELETE $slice_keys.map(|$key| type::thing('inst_relate', $key));\n\
         DELETE $slice_tubes.map(|$row| $row.id);\n\
         DELETE $slice_keys.map(|$key| type::thing('aabb', $key));\n\
         DELETE $slice_tubes.map(|$row| $row.aabb);\n\
         DELETE $slice_keys.map(|$key| type::thing('trans', $key));\n\
         DELETE $slice_tubes.map(|$row| $row.world_trans);\n"
    )
}

/// ADR-071 D1 / D11 × ADR-073 D1：一个 dbnum 任务把本轮全部成功根的模型行合块、同步写进库，
/// 每根紧跟着它自己的两张房间归属边，同一块、同一笔事务、模型在前。
///
/// 与 [`persist_root_on`] 同一套行与同一套纪律——按记录 id 先删后插、分支重置与对账删除在首块、
/// 回执在末块（之前的块用栅栏标出中间态）、`spatial_epoch` 随动几何的块 +1、被对账掉的来源清边、
/// 混源守卫在写之前与盖章同事务各发一次——区别有三处：
///
/// 1. 一组 ≤ [`BATCHED_PERSIST_ROOTS_PER_GROUP`] 根，共享对账读取与房间预计算；持久化时每根的
///    几何行、房间边和回执合成一笔事务。软字节上限不得拆根，超过数据库硬上限则整根失败；
/// 2. 对账身份分页读取：窗口内复用库级基线；窗口外只查询本批 root，各根按祖先链分摊；
/// 3. 没有 durable per-root queue。事务成功后返回精确 ACK 候选；同步调用方立即接受，
///    write-behind 调用方则在自己的 submission epoch 栅栏后接受，进程退出即丢。
///
/// `rooms` 是任务开工时冻出来的房间计算器（[`frozen_room_calculator`]），`None` = 房间归属开关
/// 已关闭或显式底层调用不要求房间；模型根仍照常持久化，只清被
/// 对账掉来源的旧边、不写新边。有计算器时一根的边由
/// [`MemoryRoomCalculator::calculate_for_root`] 按该根的内存投影算——**不回读库**——
/// 算不出来（盒子不可用、面板网格不全）这一根在写库之前就剔出组、整根不落库（[`room_stage`]），
/// 房间失败 = 该根失败（ADR-073 D2），同组其余根照常。
///
/// 一根事务失败只记该根失败；同组其它根照常。嵌套根与祖先根各自携带完整记录，
/// 重复 `record_id` 由先删后插的幂等语义收敛。
///
/// [`MemoryRoomCalculator::calculate_for_root`]: crate::fast_model::room_model::MemoryRoomCalculator::calculate_for_root
pub async fn persist_roots_batched(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    roots: &[RefNo],
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<BatchedPersist> {
    let result = persist_roots_batched_unacked(target, store, dbnum, roots, rooms).await?;
    for candidate in &result.acknowledged {
        let _ = store.record_publication_ack(
            ProjectionScope::Current,
            candidate.root,
            candidate.ack.clone(),
        );
    }
    Ok(result)
}

/// Persist roots without mutating process-local publication ACK state.
///
/// This is the durability seam used by write-behind: a process can disappear
/// after RocksDB commits but before the coordinator accepts these candidates.
pub(crate) async fn persist_roots_batched_unacked(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    roots: &[RefNo],
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<BatchedPersist> {
    persist_roots_batched_unacked_impl(target, store, dbnum, roots, rooms).await
}

/// 任务开工时冻一份房间计算器（ADR-073 D1，硬约束：预加载房间模型只能是开工时冻结的不可变引用，
/// 任务期间不换代）。`Ok(None)` 只表示房间归属开关已关闭；开关开启但常驻模型
/// 在建（`Loading`）或建模本体失败（`Blocked`）时是 `Err`——这一轮的根都算不出房间，调用方按
/// 「房间失败 = 该根失败」记进 `failed`，下一次任务重生成。
///
/// **`Degraded` 照常冻**（ADR-073 D8–D10，2026-09-16）：模型在、带着已点名的缺口——缺几何的在册
/// 面板不进索引、逐根写边时是保护集（[`MemoryRoomCalculator::missing_panels`]），缺文件的 DESI 不在册；
/// 计算器里没有整体性的「输入齐不齐」判定。此前一块面板缺几何 / 一个 DESI 缺文件就在这里 `Err`，
/// 整批根「room calculator unavailable」判死（0.1.25 现场）。
///
/// 这里不回读库、不建模型、不换代：[`current_for_calculation`] 只取启动段装好的那份 `Arc`，
/// 计算器把面板索引建在内存里；任务期间常驻模型换代与否与这份引用无关。
///
/// [`MemoryRoomCalculator::missing_panels`]: crate::fast_model::room_model::MemoryRoomCalculator::missing_panels
///
/// [`current_for_calculation`]: crate::fast_model::room_resident::current_for_calculation
pub fn frozen_room_calculator()
-> anyhow::Result<Option<crate::fast_model::room_model::MemoryRoomCalculator>> {
    if !crate::options::room_membership() {
        return Ok(None);
    }
    let model = crate::fast_model::room_resident::current_for_calculation()?;
    let mesh_dir = crate::options::meshes_dir();
    crate::fast_model::room_model::MemoryRoomCalculator::new(model, mesh_dir).map(Some)
}

/// **一任务一台**（ADR-073 D1「任务期间不换代」的字面形态，2026-09-17 B/T1）：dbnum 任务的执行体在
/// 开工前对齐（D12）之后冻**一次**，显式传给单元工作单 → 生成 → bake，整个任务的每一根都用它；
/// 此前是 write-behind 每次 flush 各冻一台，任务中途常驻换代（`/model/ensure` 并发对齐）就会让同一任务
/// 各批根的边不是同一代算的（P2-3 为此打的补丁从此只是富余安全网）。三态各自的处置：
///
/// - [`Self::Disabled`]：房间开关关着——模型照常生成、不写新边（与 [`frozen_room_calculator`] 的 `Ok(None)` 同义）。
/// - [`Self::Frozen`]：冻好的那台，`Arc` 让并行 bake 只读共享；`resident_generation()` 就是本任务的房间代号。
/// - [`Self::Unavailable`]：冻不出（常驻 `Loading` / `Blocked`）——本任务每一根的房间都算不出来，
///   D2「房间失败 = 该根失败」在**开工时**就定了：单元工作单入口把全部单元记 Failed、账本记同一句原因，
///   不再白跑几何等到 flush 才判死。
#[derive(Clone)]
pub enum TaskRoomCalculator {
    Disabled,
    Frozen(std::sync::Arc<crate::fast_model::room_model::MemoryRoomCalculator>),
    Unavailable(String),
}

impl TaskRoomCalculator {
    /// 冻本任务那一台：[`frozen_room_calculator`] 的三态形。开工前对齐**之后**调（钉 15）。
    pub fn freeze() -> Self {
        match frozen_room_calculator() {
            Ok(None) => Self::Disabled,
            Ok(Some(calculator)) => Self::Frozen(std::sync::Arc::new(calculator)),
            Err(error) => Self::Unavailable(format!(
                "room calculator unavailable for this task: {error:#}"
            )),
        }
    }

    /// 冻好的那台（`Disabled` / `Unavailable` 都是 `None`）。
    pub fn frozen(
        &self,
    ) -> Option<&std::sync::Arc<crate::fast_model::room_model::MemoryRoomCalculator>> {
        match self {
            Self::Frozen(calculator) => Some(calculator),
            Self::Disabled | Self::Unavailable(_) => None,
        }
    }

    /// 冻不出时的那句原因；能算（或不用算）是 `None`。
    pub fn unavailable(&self) -> Option<&str> {
        match self {
            Self::Unavailable(reason) => Some(reason),
            Self::Disabled | Self::Frozen(_) => None,
        }
    }

    /// 本任务的房间代号 = 冻好的那台的 `resident_generation()`；`Disabled` / `Unavailable` 没有代号。
    /// 第三条触发（D13 ③）与定向准入（`room_recompute::durable_alignment` / `scope_for_task`）的「此刻常驻代号」从
    /// 这里取，不再另读一次生命周期（2026-09-19 H1）：准入链的终点与收尾定向重算用的计算器必须是同一台。
    pub fn generation(&self) -> Option<&str> {
        self.frozen().map(|rooms| rooms.resident_generation())
    }
}

impl std::fmt::Debug for TaskRoomCalculator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("Disabled"),
            Self::Frozen(calculator) => f
                .debug_tuple("Frozen")
                .field(&calculator.resident_generation())
                .finish(),
            Self::Unavailable(reason) => f.debug_tuple("Unavailable").field(reason).finish(),
        }
    }
}

/// 一次整库房间边重算的账（[`recompute_dbnum_room_edges`]）。
#[derive(Debug, Clone, Default)]
pub struct RoomEdgeRecompute {
    /// 这一轮覆盖到的根数（= `covered_roots.len()` = `projected_roots + durable_roots`）。
    pub roots: usize,
    /// 这一轮**覆盖到**的根，按 refno 序：投影里有回执的根 + 调用方点名、不在投影里而从库上读回几何的根。
    /// 投影只装本进程生成过的根（初始化的模型行不进投影，ADR-077 D5；落盘形态冷重启后是空的），
    /// 不在投影里的那些由调用方拿 `DbSet@T` 的根清单点名（`library_roots`），这里回读库上的模型行补算；
    /// 调用方再拿它对 `DbSet@T` 自证覆盖面（`RoomRecomputeVerdict`）。
    pub covered_roots: Vec<RefNo>,
    /// 投影里有回执的根数。
    pub projected_roots: usize,
    /// 点名了、不在投影里、从库上读回几何的根数（含读回来一行几何都没有的）。
    pub durable_roots: usize,
    /// 从库上读回的几何条数（`inst_relate` / `tubi_relate` 行里的实例）。
    pub durable_records: usize,
    /// 回读库上几何花的时间（含在 `elapsed_ms` 里）。
    pub durable_read_ms: u128,
    /// 真重算并重写了边的根数（有几何的、算得出的；两种来源合计）。
    pub recomputed: usize,
    /// 重写出的成员边数（`room_relate`）。
    pub room_edges: usize,
    pub commits: usize,
    pub max_transaction_bytes: usize,
    /// 算不出归属的根与原因：边原样留着（陈旧可恢复），调用方按 D2 记失败。
    pub failed: Vec<(RefNo, String)>,
    /// 房间代号对齐到本台计算器的 ACK 数：重算了的根 + 投影里一条几何都没有的根（没有边可陈旧，代号照样对齐——
    /// 否则它永远挂着旧代号，F3 每个任务都会再点名一次、读侧一票否决它）。
    pub acks_refreshed: usize,
    /// 面板级处置语句数（[`RootScope::Targeted`] 的 `panel_statements`：不在册清边 / 只改号改列），进第一笔。
    pub panel_statements: usize,
    pub elapsed_ms: u128,
}

/// [`recompute_dbnum_room_edges`] 的根范围（ADR-073 D13）。
#[derive(Debug, Clone, Copy)]
pub enum RootScope<'a> {
    /// 整库：投影里本库有回执的根 + `library_roots` 里不在投影里的根（回读库上几何）。
    All,
    /// 反向传播命中的根（`room_reverse::AffectedRoots::roots`，2026-09-17；加上停放链折出的、准入时点名的 ACK 代号不在
    /// 链上的——F3 2026-09-19）：投影里的按集合筛、集合里不在投影里的
    /// 回读库；`library_roots` 不看（命中的根本就来自它）。`panel_statements` 是面板级的处置
    /// （[`render_panel_delta_statements`]：不在册清边 / 只改号改列；[`render_recalc_panel_topology_statements`]：
    /// 要反查的面板自己的 `room_panel_relate`），作 **epilogue 进最后一笔**事务（2026-09-19 F1）：命中的每一根都重写
    /// 之后才删面板级的边——不在册面板名下的成员边正是下一个任务重走同一段时 `room_reverse::durable_panel_members`
    /// 要取的证据，装在第一笔的话中途一笔写库失败（`Failed`、不盖、下一个任务沿账本**仍是定向**）就把证据先销毁了，
    /// 那些成员该落到别的房间也没人算。三类语句与逐根块的先后无关：重算的根不会插向不在册面板的边、改号 UPDATE
    /// 幂等、面板拓扑边按面板先删后插。
    Targeted {
        roots: &'a [RefNo],
        panel_statements: &'a str,
    },
}

/// 面板级的两类处置渲成语句（ADR-073 D13 反查，2026-09-17）：不在册的面板清它全部出边（它名下的成员，
/// `{panel}->room_relate`）与指向它的 `room_panel_relate` 入边；只改房间号的房间对交集里的面板改列
/// （`room_resident::render_renumber_statements`）。**不查空间、不算几何**——这两类与成员的几何无关。
/// 每句以 `;\n` 收尾，直接当 [`RootScope::Targeted::panel_statements`]。要反查的那一类（`recalc`）不在这里：
/// 它们的处置是命中根的逐根重算。
pub(crate) fn render_panel_delta_statements(
    delta: &crate::fast_model::room_resident::PanelDelta,
) -> String {
    let mut out = String::new();
    // 两个渲染器一个带句尾分号一个不带；这里统一成「一句一个 `;\n`」。
    let mut push = |statement: &str| {
        out.push_str(statement.trim_end().trim_end_matches(';'));
        out.push_str(";\n");
    };
    for panel in &delta.removed {
        for statement in crate::fast_model::room_model::render_unregistered_panel_statements(*panel)
        {
            push(&statement);
        }
    }
    for renumber in &delta.renumbered {
        for statement in crate::fast_model::room_resident::render_renumber_statements(renumber) {
            push(&statement);
        }
    }
    out
}

/// 要反查的那一类面板（`PanelDelta::recalc`：新在册 / 换了房 / 几何变了）**自己的** `room_panel_relate`
/// （F2，2026-09-19）。逐根路径只在面板所在的根被重算时写这一句（[`MemoryRoomCalculator::render_root_room_edges`]
/// 对面板元素），而定向命中的是**成员**的根——面板自己的根多半不在集合里（PANE 从树命中里剔掉、它的兄弟元素也不一定
/// 在盒里）：FRMW / SBFR 改名进关键字（NAME 是元数据、根不重生成）→ 面板新在册 → 成员的 `room_relate` 齐了，
/// 「房间 → 面板」那一半却一条没有；换了房同理（旧边留着、新边没有）。整库路与从零初始化都写，「两张边 == 从零初始化」
/// 在第二张表上就此不成立。按本任务计算器的在册视图（= 准入链尾那一代）渲：在册 = 先删后插，不在册 = 只删；链上多段
/// 点到同一块只渲一次（面板 refno 序、去重）。每句 `;\n` 收尾，拼在 [`render_panel_delta_statements`] 之后同进最后一笔。
///
/// [`MemoryRoomCalculator::render_root_room_edges`]: crate::fast_model::room_model::MemoryRoomCalculator::render_root_room_edges
pub(crate) fn render_recalc_panel_topology_statements(
    rooms: &crate::fast_model::room_model::MemoryRoomCalculator,
    recalc_panels: impl IntoIterator<Item = aios_core::RefnoEnum>,
) -> String {
    let mut panels: Vec<aios_core::RefnoEnum> = recalc_panels.into_iter().collect();
    panels.sort();
    panels.dedup();
    let mut out = String::new();
    for panel in panels {
        for statement in rooms.render_panel_topology_statements(panel) {
            out.push_str(statement.trim_end().trim_end_matches(';'));
            out.push_str(";\n");
        }
    }
    out
}

/// 用本库全部根的**现有几何**重算两张房间边（`RoomOnly`，d-819 / ADR-073 D13）。
///
/// 不重生几何、不动模型行、不动空间树：每个有回执的根拿它在投影里的记录
/// → [`MemoryRoomCalculator::calculate_for_root`] → [`MemoryRoomCalculator::render_root_room_edges`]
/// （按构件先删后插，缺几何面板的边受保护，D9），按 [`PERSIST_CHUNK`] 装块、一串事务提交
/// ——与逐根路径同一套渲染，所以「整库重算 == 从零初始化」逐边相等的硬验收（ADR-010 §9）
/// 不多一条口径。没有几何的根跳过（它的边由对账删除那一半清过了）；算不出的根边原样留、
/// 进 `failed`，同批其余根照常。提交全过后把这些根 ACK 的 `room_generation` 对齐到本台计算器
/// （只改这一格，几何身份不动），`e3d.room.lookup` 对它们重新回 `ready`。
///
/// **不在投影里的根回读库上几何**（U1 第二半，2026-09-17）：投影只装本进程生成过的根——初始化的模型行
/// 不进投影（ADR-077 D5）、落盘形态冷重启后投影是空的——`library_roots` 是调用方拿 `DbSet@T` 枚举出的
/// 本库全部根（`None` = 枚举不出来，只算投影）；其中投影里没有回执的，逐根经
/// `model_record_reader::durable_records_of_root` 读回库上的 `inst_relate` / `tubi_relate` 行、折成
/// `room_model::durable_room_inputs`，走**同一个** `calculate_for_root` / `render_root_room_edges`：
/// 语句形状与逐根落库逐字相同。读回一行几何都没有的根（从没生成过 / 没有几何）与投影里没记录的根同一
/// 处置——跳过、算覆盖到（它没有边可陈旧）。这些根没有进程内 ACK，它们的就绪由 durable 侧 D14 那一格
/// 作答（调用方按 `WholeLibrary` 盖上）。回读一根失败（库读不出）整轮 `Err`，与写库失败同一处置。
///
/// 调用时机归调用方守：本批根**刷盘之后**（durable ACK 齐了）、任务收尾之前——本任务的根都已
/// 落库；同库别的根（`/model/ensure` 按需生成的）可能仍在 write-behind 队列里，两边对同一构件都是
/// 先删后插、同一台计算器下幂等，后写的那份与先写的逐字相同。回读库上几何的那些根同理：读的是
/// 此刻已落库的行。
///
/// 回执里的 [`RoomEdgeRecompute::covered_roots`] 就是这一轮算过的全部根（投影里的 + 点名回读的）；它是不是
/// 本库的全部根，仍由调用方对 `library_target_roots`（文件侧 `DbSet@T` ∪ 持久层 `pe`，issue #56）的根清单判——这里不枚举。
///
/// **定向**（[`RootScope::Targeted`]，反向传播，2026-09-17）：根集换成反查命中的那几根——投影里的按集合筛、
/// 集合里不在投影里的回读库——其余一字不改：同一个判定入口、同一套渲染、同一种装块，多的只是最后一笔事务末尾
/// 的面板级处置语句（不在册清边 / 只改号改列 / 要反查的面板自己的拓扑边；F1 2026-09-19 从第一笔挪到最后一笔）。
///
/// [`MemoryRoomCalculator::calculate_for_root`]: crate::fast_model::room_model::MemoryRoomCalculator::calculate_for_root
/// [`MemoryRoomCalculator::render_root_room_edges`]: crate::fast_model::room_model::MemoryRoomCalculator::render_root_room_edges
pub async fn recompute_dbnum_room_edges(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    rooms: &crate::fast_model::room_model::MemoryRoomCalculator,
    library_roots: Option<&[RefNo]>,
    root_scope: RootScope<'_>,
) -> anyhow::Result<RoomEdgeRecompute> {
    let started = std::time::Instant::now();
    let scope = ProjectionScope::Current;
    // 定向：命中集合（打包 refno）+ 面板级语句（进最后一笔）；整库：`None`、空。
    let (targeted, panel_statements): (Option<BTreeSet<i64>>, &str) = match root_scope {
        RootScope::All => (None, ""),
        RootScope::Targeted {
            roots,
            panel_statements,
        } => (
            Some(roots.iter().map(|root| packed_refno(*root)).collect()),
            panel_statements,
        ),
    };
    let projected: Vec<RefNo> = store
        .roots(scope)
        .into_iter()
        .filter(|root| root.dbno() == dbnum && store.receipt(scope, *root).is_some())
        .filter(|root| {
            targeted
                .as_ref()
                .is_none_or(|targeted| targeted.contains(&packed_refno(*root)))
        })
        .collect();
    let projected_set: BTreeSet<i64> = projected.iter().map(|root| packed_refno(*root)).collect();
    // 点名的、不在投影里的根：去重、只认本库的、按 refno 序。整库点名的是 `library_target_roots` 的并集清单，定向点名的是命中集合。
    let named_roots: &[RefNo] = match root_scope {
        RootScope::All => library_roots.unwrap_or_default(),
        RootScope::Targeted { roots, .. } => roots,
    };
    let mut durable: Vec<RefNo> = Vec::new();
    let mut named = BTreeSet::new();
    for root in named_roots {
        if root.dbno() == dbnum
            && !projected_set.contains(&packed_refno(*root))
            && named.insert(packed_refno(*root))
        {
            durable.push(*root);
        }
    }
    durable.sort_by_key(|root| packed_refno(*root));
    let mut covered_roots: Vec<RefNo> = projected.iter().chain(durable.iter()).copied().collect();
    covered_roots.sort_by_key(|root| packed_refno(*root));
    let mut out = RoomEdgeRecompute {
        roots: covered_roots.len(),
        covered_roots,
        projected_roots: projected.len(),
        durable_roots: durable.len(),
        panel_statements: panel_statements.matches(";\n").count(),
        ..Default::default()
    };
    let mut pieces: Vec<(usize, String)> = Vec::new();
    let mut recomputed = Vec::new();
    // 投影里一条几何都没有的根（空根 / 几何全删了）：没有边可陈旧、什么都不写，ACK 的房间代号照样对齐到本台——
    // 否则它永远挂着旧代号，F3 每个任务都会再点名一次、读侧一票否决它（2026-09-19）。
    let mut empty_projected = Vec::new();
    // 两种来源共用一段：算得出 → 渲成这一根的语句块（装块按构件数：一构件一句 DELETE、成员边一句
    // INSERT，不按几何条数）；算不出 → 进 `failed`，边原样留。
    fn recompute_root<G: crate::fast_model::room_model::RoomInput>(
        rooms: &crate::fast_model::room_model::MemoryRoomCalculator,
        root: RefNo,
        records: &[G],
        out: &mut RoomEdgeRecompute,
        pieces: &mut Vec<(usize, String)>,
        recomputed: &mut Vec<RefNo>,
    ) {
        match rooms.calculate_for_root(records) {
            Ok(edges) => {
                out.room_edges += edges.len();
                pieces.push((records.len(), rooms.render_root_room_edges(records, &edges)));
                recomputed.push(root);
            }
            Err(error) => out.failed.push((
                root,
                format!("room membership of root {root} could not be recomputed: {error:#}"),
            )),
        }
    }
    for root in &projected {
        let records = store.records_of_root(scope, *root);
        if records.is_empty() {
            empty_projected.push(*root);
            continue;
        }
        recompute_root(
            rooms,
            *root,
            &records,
            &mut out,
            &mut pieces,
            &mut recomputed,
        );
    }
    let mut durable_read = Duration::ZERO;
    for root in &durable {
        let read_started = Instant::now();
        let rows = crate::fast_model::model_record_reader::durable_records_of_root(
            target.db,
            refno_from_e3d(*root),
        )
        .await
        .with_context(|| {
            format!("reading the durable geometry of root {root} for the room recompute")
        })?;
        durable_read += read_started.elapsed();
        let records = crate::fast_model::room_model::durable_room_inputs(&rows);
        out.durable_records += records.len();
        if records.is_empty() {
            continue;
        }
        recompute_root(
            rooms,
            *root,
            &records,
            &mut out,
            &mut pieces,
            &mut recomputed,
        );
    }
    out.durable_read_ms = durable_read.as_millis();
    // 面板级处置（定向才有）作 epilogue 进**最后一笔**（F1，2026-09-19）：命中的每一根都重写之后才删面板级的边。
    // 中途一笔写库失败留下的是「重算了、面板级还没删」的多算形状，不在册面板名下的成员边（下一个任务重走同一段时
    // `durable_panel_members` 的证据）还在；装第一笔的话失败之后那些成员就没人找得到了（`Failed` 不盖，
    // 下一个任务沿账本仍是定向，不是整库）。
    let transactions = pack_publication_transactions("", &pieces, panel_statements, false);
    for statements in &transactions {
        out.max_transaction_bytes = out.max_transaction_bytes.max(statements.len());
        commit_publication_transaction(target.db, statements, "room membership recompute").await?;
        out.commits += 1;
    }
    // 只有投影里的根有进程内 ACK 可对齐；回读库的那些根没有 ACK，就绪由 D14 那一格作答。空根一并对齐（见上）。
    for root in recomputed.iter().chain(&empty_projected) {
        if let Some(mut ack) = store.publication_ack(scope, *root) {
            ack.room_membership = true;
            ack.room_generation = Some(rooms.resident_generation().to_string());
            if store.record_publication_ack(scope, *root, ack) {
                out.acks_refreshed += 1;
            }
        }
    }
    out.recomputed = recomputed.len();
    out.elapsed_ms = started.elapsed().as_millis();
    Ok(out)
}

/// 库上 D14 那一格与 F3 落库那一格（`dbnum_watermark.model_room_generation` / `model_room_stray_generations`）：
/// 生产库走水位镜像（`DbnumState::read`，与 `model_coverage::library_credential_on` 同一条路），旁路连接 / 测试夹具
/// 直接点读那一行。`None` = 没有水位行。
async fn room_alignment_row_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Option<(Option<String>, Vec<String>)>> {
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        return Ok(crate::data_interface::dbnum_state::DbnumState::read(dbnum)
            .await?
            .map(|state| {
                (
                    state.model_room_generation,
                    state.model_room_stray_generations,
                )
            }));
    }
    #[derive(serde::Deserialize)]
    struct Row {
        #[serde(default)]
        model_room_generation: Option<String>,
        #[serde(default)]
        model_room_stray_generations: Option<Vec<String>>,
    }
    let row: Option<Row> = db
        .query(format!(
            "SELECT model_room_generation, model_room_stray_generations FROM ONLY dbnum_watermark:{dbnum};"
        ))
        .await?
        .check()?
        .take(0)?;
    Ok(row.map(|row| {
        (
            row.model_room_generation,
            row.model_room_stray_generations.unwrap_or_default(),
        )
    }))
}

/// F3 落库（ADR-073 D14 追记，2026-09-19）：本批按 `generation` 这一代写边，库上盖章的却是另一代——把这一代记进水位行的
/// `model_room_stray_generations`，随本组的行**同一笔事务**提交（[`persist_group`] 的 epilogue）。它替**重启后丢了进程内 ACK**
/// 的那几根说话：库上 == 常驻、③ 不欠、账本没段，而这一格非空 = 有根的边是另一代算的，下一个任务欠一次
/// （`room_recompute::DurableAlignment::owed`）；盖章（`Aligned` / `Cleared`）时清空。
///
/// 不写的几种：没有水位行、库上从没盖过（`None`——③ 本来就欠着、整库一次就盖上）、与盖章同代（稳态）、这一格已含这一代
/// （每 (库, 代) 只写一次，不靠进程内去重——那一格被盖章清掉之后再按这一代写就得再记）。读不出水位行只 warn、不写：
/// 读错不是「没欠」的证据，但也不能凭它写一格说不清的东西。
async fn stray_room_generation_statement(
    db: &Surreal<Any>,
    dbnum: u32,
    generation: &str,
) -> String {
    let (library, stray) = match room_alignment_row_on(db, dbnum).await {
        Ok(Some(row)) => row,
        Ok(None) => return String::new(),
        Err(error) => {
            log::warn!(
                "dbnum={dbnum} 读不出水位行上的房间对齐代号，这一批按 {} 写的边不记进 model_room_stray_generations: {error:#}",
                generation.chars().take(12).collect::<String>()
            );
            return String::new();
        }
    };
    let Some(library) = library else {
        return String::new();
    };
    if library == generation || stray.iter().any(|recorded| recorded == generation) {
        return String::new();
    }
    // `array::union` 而不是 `+`：这一版 SurrealDB 不给数组做加法（"Cannot perform addition with '[]' and '[…]'"）。
    format!(
        "UPDATE dbnum_watermark:{dbnum} SET model_room_stray_generations = \
         array::union(model_room_stray_generations ?? [], ['{}']);\n",
        escape_surql_str(generation)
    )
}

/// 带着 [`stray_room_generation_statement`] 的那一组提交成功之后：水位镜像那一格作废，下一次读回填（生产库才有镜像；
/// 旁路连接 / 测试夹具不影响主库镜像——`invalidate_mirrored_on` 自己判）。空 epilogue = 这一批没写那一格，不动镜像。
/// 那一句随本组提交成功之后的两件事：作废水位镜像（那一格变了）；在投影上记下「本进程这一世按这一代写过这一格」
/// （`ModelMemoryStore::note_stray_generation_written`，F3 落库收口 2026-09-19 晚）——准入据此分辨那一格里哪些代号的根
/// 在投影里有 ACK 可点名、哪些是重启前那一世写的（点不到，整库）。这不是 ACK 状态：`persist_roots_batched_unacked`
/// 那道缝「不动进程内 ACK」照旧成立；这一笔说的是那一格写过什么，与那一句 UPDATE 同时成立、同时随重启消失。
fn note_stray_generation_written(
    db: &Surreal<Any>,
    store: &ModelMemoryStore,
    dbnum: u32,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
    stray_epilogue: &str,
) {
    if stray_epilogue.is_empty() {
        return;
    }
    crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored_on(db, dbnum);
    if let Some(rooms) = rooms {
        store.note_stray_generation_written(dbnum, rooms.resident_generation());
    }
}

/// 定向重算成功盖章那一刻（`batch_worker::run_targeted_room_recompute`，F3 2026-09-19）：投影里本库 ACK 房间代号在准入链上
/// 任一代（`on_chain`）、又不是链尾那一代的根，代号一并对齐到链尾 `generation`——它那一代到链尾之间面板动了什么链上各段都
/// 反查过、没命中就是边没变，与库上那一格「整库对齐到这一代」是同一句话的逐根形态。链外的代号**不动**：那是盖章之后中间
/// 那一代写的（`/model/ensure` 在空段那一代生成的根），正是下一个任务要点名、读侧要一票否决的证据；没算房间的
/// （算不了房间的进程，`room_membership()` 为 false）同样不动。候选前移了的（回执与 ACK 对不上）`record_publication_ack` 拒收，由它自己的刷盘另记。
/// 只改代号那一格，几何身份不动。返回对齐了几根。
pub fn align_room_acks_along_chain(
    store: &ModelMemoryStore,
    dbnum: u32,
    on_chain: &BTreeSet<String>,
    generation: &str,
) -> usize {
    let scope = ProjectionScope::Current;
    let mut aligned = 0;
    for root in store.roots(scope) {
        if root.dbno() != dbnum {
            continue;
        }
        let Some(mut ack) = store.publication_ack(scope, root) else {
            continue;
        };
        if ack.dbnum != dbnum || !ack.room_membership {
            continue;
        }
        let Some(current) = ack.room_generation.as_deref() else {
            continue;
        };
        if current == generation || !on_chain.contains(current) {
            continue;
        }
        ack.room_generation = Some(generation.to_owned());
        if store.record_publication_ack(scope, root, ack) {
            aligned += 1;
        }
    }
    aligned
}

/// 任务准入时冻结的 resident generation；房间开关关闭时没有这道完成要求。
///
/// 代号是**计算输入的摘要**（`ResidentRoomModel::input_version`，与
/// [`MemoryRoomCalculator::resident_generation`] 同一个字串），不是文件版本 composite（ADR-073 D12）：
/// 一个 DESI 前进却没动房间 / 面板时代号不变，此前的根 ACK 照旧有效。
///
/// [`MemoryRoomCalculator::resident_generation`]: crate::fast_model::room_model::MemoryRoomCalculator::resident_generation
pub fn required_room_generation() -> anyhow::Result<Option<String>> {
    if !crate::options::room_membership() {
        return Ok(None);
    }
    Ok(Some(
        crate::fast_model::room_resident::current_for_calculation()?.input_version(),
    ))
}

/// 任务开工前把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）——**冻计算器之前**调一次。
///
/// 是探针不是重建：文件版本 composite 与装好的那份相同就原样返回；变了才按文件重建
/// （两层缓存让没变的文件只付重开校验的钱）。重建失败不让任务失败：留旧代继续算、
/// `/health.features.room` 记 `stage=refresh` 缺口。回执里 `Rebuilt` / `Failed` 打一行任务日志，
/// `Unchanged` / `NotApplicable` 不出声。任务执行体（`execute_frozen_batch_body` 的模型半边、
/// 初始化双 lane、读透侧 ensure 准入）经这里调，不直接摸 `room_resident`。
pub async fn refresh_room_reference_before_task(
    dbnum: u32,
) -> crate::fast_model::room_resident::RoomReferenceRefresh {
    let refresh = crate::fast_model::room_resident::refresh_before_task().await;
    if let Some(line) = refresh.log_line() {
        println!("dbnum={dbnum} {line}");
    }
    refresh
}

async fn persist_roots_batched_unacked_impl(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    roots: &[RefNo],
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<BatchedPersist> {
    let mut out = BatchedPersist::default();
    if roots.is_empty() {
        return Ok(out);
    }
    for root in roots {
        anyhow::ensure!(
            root.dbno() == dbnum,
            "root {root} belongs to dbnum {}, not the batch's dbnum {dbnum}",
            root.dbno()
        );
    }
    let db = target.db;
    // 提交成功的根记进进程内账本（ADR-079）——只对全局库的目标（[`PersistTarget::record_ledger`]）：
    // 账本说的是「库里有了」，旁路连接 / 测试夹具上的落库不是。
    let record_ledger = target.record_ledger;

    // 去重后的根序（同一根点两次只落一次）。
    let mut seen = BTreeSet::new();
    let roots = roots
        .iter()
        .copied()
        .filter(|root| seen.insert(packed_refno(*root)))
        .collect::<Vec<_>>();
    let mut shares = Vec::with_capacity(roots.len());
    for root in roots {
        match RootShare::load(store, root) {
            Ok(share) => shares.push(share),
            Err(error) => out.push_failure(root, PersistFailureKind::Blocked, format!("{error:#}")),
        }
    }
    if shares.is_empty() {
        return Ok(out);
    }

    let mut total = PersistedRows::none(target.medium);
    let mut refresh_all = Vec::<aios_core::RefnoEnum>::new();
    let mut boxes_all = Vec::<aios_core::accel_tree::acceleration_tree::RStarBoundingBox>::new();
    let mut cleared_all = Vec::<aios_core::RefnoEnum>::new();

    // F3 落库（ADR-073 D14 追记，2026-09-19）：本批按 `rooms` 这一代写边，而库上盖章的是另一代——这一代记进
    // `dbnum_watermark.model_room_stray_generations`，与各组的行同一笔事务；库上已含这一代 / 与盖章同代 / 从没盖过
    // （③ 本来就欠着）都不写。稳态一个字都不写。
    let stray_epilogue = match rooms {
        Some(rooms) => {
            stray_room_generation_statement(db, dbnum, rooms.resident_generation()).await
        }
        None => String::new(),
    };

    // 多写者（`AIOS_MODEL_PERSIST_WRITERS` > 1）：每根一个写者、并发提交，不合块、不二分。
    // 单写者走下面原来的 512 根合块 + 二分重试那一路，行为不变。
    let writers = persist_writers();
    let concurrent_groups = if writers > 1 {
        persist_shares_concurrently(
            db,
            store,
            dbnum,
            target.medium,
            rooms,
            record_ledger,
            &shares,
            writers,
            &stray_epilogue,
            &mut total,
            &mut out,
            &mut refresh_all,
            &mut boxes_all,
            &mut cleared_all,
        )
        .await;
        &shares[shares.len()..]
    } else {
        &shares[..]
    };

    for group in concurrent_groups.chunks(BATCHED_PERSIST_ROOTS_PER_GROUP) {
        out.groups += 1;
        // 房间关卡在写库之前、按根（ADR-073 D1 / D2）：算不出来的根就地记失败，
        // 剩下的根才进本组的事务。
        let room_probe = crate::bench_probe::span("wb.room_stage");
        let (live, room_failed) = room_stage(group, rooms);
        drop(room_probe);
        for (root, error) in room_failed {
            out.push_failure(root, PersistFailureKind::Blocked, error);
        }
        if live.is_empty() {
            continue;
        }
        // 正常路径把最多 512 根合进同一笔原子事务，避免大库退化成几万次网络往返。
        // 若 SQL 硬上限、数据事件或传输错误让整组失败，事务本身零提交；随后二分重试，
        // 直到定位到单根。于是成功路径保留合块吞吐，异常路径仍以根为赔付边界。
        match persist_group(db, &live, &stray_epilogue).await {
            Ok(outcome) => {
                accept_group_outcome(
                    &live,
                    dbnum,
                    target.medium,
                    rooms,
                    record_ledger,
                    outcome,
                    &mut total,
                    &mut out,
                    &mut refresh_all,
                    &mut boxes_all,
                    &mut cleared_all,
                );
                note_stray_generation_written(db, store, dbnum, rooms, &stray_epilogue);
            }
            Err(error) if live.len() == 1 => {
                out.push_failure(
                    live[0].share.root,
                    publication_failure_kind(&error),
                    format!("{error:#}"),
                );
            }
            Err(error) => {
                log::warn!(
                    "model publication group of {} roots failed; bisecting to preserve the per-root failure boundary: {error:#}",
                    live.len()
                );
                let mut retries = VecDeque::new();
                let middle = live.len() >> 1;
                retries.push_back((0usize, middle));
                retries.push_back((middle, live.len()));
                while let Some((start, end)) = retries.pop_front() {
                    let retry = &live[start..end];
                    match persist_group(db, retry, &stray_epilogue).await {
                        Ok(outcome) => {
                            accept_group_outcome(
                                retry,
                                dbnum,
                                target.medium,
                                rooms,
                                record_ledger,
                                outcome,
                                &mut total,
                                &mut out,
                                &mut refresh_all,
                                &mut boxes_all,
                                &mut cleared_all,
                            );
                            note_stray_generation_written(db, store, dbnum, rooms, &stray_epilogue);
                        }
                        Err(error) if retry.len() == 1 => {
                            out.push_failure(
                                retry[0].share.root,
                                publication_failure_kind(&error),
                                format!("{error:#}"),
                            );
                        }
                        Err(error) => {
                            log::warn!(
                                "model publication subgroup of {} roots failed; bisecting again: {error:#}",
                                retry.len()
                            );
                            let middle = start + (retry.len() >> 1);
                            retries.push_back((start, middle));
                            retries.push_back((middle, end));
                        }
                    }
                }
            }
        }
    }

    // 行已经提交，进程内空间树还停在旧盒上——就地收敛：盒是刚落库那批记录的 `world_bounds`
    // （ADR-072 D4），不回读库，也不看在不在数据窗口里。
    if target.converge_spatial && total.commits > 0 {
        crate::fast_model::aabb_tree::converge_tree_after_persist(
            &refresh_all,
            boxes_all,
            &cleared_all,
        )
        .await;
    }
    out.rows = Some(total);
    Ok(out)
}

/// 一组落完的账：行数 + 提交之后要收敛进空间树的名单与盒。
struct GroupOutcome {
    upserted: usize,
    removed: usize,
    receipts: usize,
    commits: usize,
    /// 随模型行同事务写下的房间归属边数。
    room_edges: usize,
    /// 边直接用回执带来的根数 / flush 现算的根数（B/T4）。
    room_carried: usize,
    room_recomputed: usize,
    max_transaction_bytes: usize,
    /// 写了新几何的来源（隐式管身不算）。
    refresh: Vec<aios_core::RefnoEnum>,
    /// `refresh` 的投影世界盒（[`crate::fast_model::aabb_tree::projected_tree_entry`]）。
    boxes: Vec<aios_core::accel_tree::acceleration_tree::RStarBoundingBox>,
    /// 整片删掉之后这一轮不再有几何的来源：房间边清掉、树条目摘掉。
    cleared: Vec<aios_core::RefnoEnum>,
}

/// 多写者那一路：**一根一个写者**，最多 `writers` 根同时在飞，每根自己一串事务（整片删进第一笔、
/// 回执进最后一笔，见 [`persist_group`]）。
///
/// 根之间按 `anc` 不相交，所以不需要合块也不需要二分——一根失败就是这一根的失败，赔付边界天然
/// 是根。房间关卡仍在写库之前、按根过（ADR-073 D1 / D2）。账（`out` / `total` / 收敛名单）在
/// 本任务里按完成顺序收，不跨任务共享可变状态。
///
/// 并发是同一个 tokio 任务上的 `buffer_unordered`：提交（IO）互相重叠，渲染（CPU）仍是串行
/// 穿插——写者的瓶颈在库那一侧，这一版先不把渲染搬去阻塞池。
#[allow(clippy::too_many_arguments)]
async fn persist_shares_concurrently(
    db: &Surreal<Any>,
    store: &ModelMemoryStore,
    dbnum: u32,
    medium: PersistMedium,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
    record_ledger: bool,
    shares: &[RootShare],
    writers: usize,
    stray_epilogue: &str,
    total: &mut PersistedRows,
    out: &mut BatchedPersist,
    refresh_all: &mut Vec<aios_core::RefnoEnum>,
    boxes_all: &mut Vec<aios_core::accel_tree::acceleration_tree::RStarBoundingBox>,
    cleared_all: &mut Vec<aios_core::RefnoEnum>,
) {
    use futures::StreamExt as _;

    let (live, room_failed) = room_stage(shares, rooms);
    for (root, error) in room_failed {
        out.push_failure(root, PersistFailureKind::Blocked, error);
    }
    if live.is_empty() {
        return;
    }
    log::info!(
        "model publication fan-out: roots={} writers={} dbnum={dbnum}",
        live.len(),
        writers.min(live.len())
    );
    // 用 for 循环把每根的 future 先攒成 Vec，而不是 `iter().map(|one| async move …)`：
    // 闭包参数是引用时，返回的 async 块会带上高阶生命周期，整条链的 `Send` 就推不出来
    // （「implementation of Send is not general enough」）。
    let mut pending = Vec::with_capacity(live.len());
    for (index, one) in live.iter().enumerate() {
        pending.push(async move {
            let outcome = persist_group(db, std::slice::from_ref(one), stray_epilogue).await;
            (index, outcome)
        });
    }
    let mut settled = futures::stream::iter(pending).buffer_unordered(writers);
    while let Some((index, outcome)) = settled.next().await {
        out.groups += 1;
        let one = &live[index..index + 1];
        match outcome {
            Ok(outcome) => {
                accept_group_outcome(
                    one,
                    dbnum,
                    medium,
                    rooms,
                    record_ledger,
                    outcome,
                    total,
                    out,
                    refresh_all,
                    boxes_all,
                    cleared_all,
                );
                note_stray_generation_written(db, store, dbnum, rooms, stray_epilogue);
            }
            Err(error) => out.push_failure(
                one[0].share.root,
                publication_failure_kind(&error),
                format!("{error:#}"),
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn accept_group_outcome(
    group: &[LiveShare<'_>],
    dbnum: u32,
    medium: PersistMedium,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
    record_ledger: bool,
    outcome: GroupOutcome,
    total: &mut PersistedRows,
    out: &mut BatchedPersist,
    refresh_all: &mut Vec<aios_core::RefnoEnum>,
    boxes_all: &mut Vec<aios_core::accel_tree::acceleration_tree::RStarBoundingBox>,
    cleared_all: &mut Vec<aios_core::RefnoEnum>,
) {
    for root in group {
        if let Some(receipt) = root.share.receipt.as_ref() {
            // 这一组的每一笔都提交了：这根这一版成了，进程内账本记一条（ADR-079，`gen_root`
            // 回执的替身）。
            if record_ledger {
                record_root_generated(root.share.root, &root.share.records, receipt);
            }
            out.acknowledged.push(ExactAckCandidate {
                root: root.share.root,
                ack: crate::fast_model::model_memory_store::RootPublicationAck {
                    dbnum,
                    source_sesno: receipt.source_sesno,
                    geometry_count: receipt.geometry_count,
                    manifest_hash: receipt.manifest_hash.clone(),
                    model_target: receipt.model_target.clone(),
                    room_membership: rooms.is_some(),
                    room_generation: rooms
                        .map(|calculator| calculator.resident_generation().to_string()),
                    medium,
                },
            });
        }
    }
    total.upserted += outcome.upserted;
    total.removed += outcome.removed;
    total.receipts += outcome.receipts;
    total.commits += outcome.commits;
    out.room_edges += outcome.room_edges;
    out.room_carried += outcome.room_carried;
    out.room_recomputed += outcome.room_recomputed;
    out.max_transaction_bytes = out.max_transaction_bytes.max(outcome.max_transaction_bytes);
    refresh_all.extend(outcome.refresh);
    boxes_all.extend(outcome.boxes);
    cleared_all.extend(outcome.cleared);
}

/// Typed context for failures that retrying the same local payload cannot fix.
#[derive(Debug)]
struct DeterministicPublicationFailure;

impl std::fmt::Display for DeterministicPublicationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid local publication payload")
    }
}

impl std::error::Error for DeterministicPublicationFailure {}

fn publication_failure_kind(error: &anyhow::Error) -> PersistFailureKind {
    if error
        .downcast_ref::<DeterministicPublicationFailure>()
        .is_some()
    {
        PersistFailureKind::Blocked
    } else {
        PersistFailureKind::Retryable
    }
}

/// 一组过了房间关卡的根：渲一笔、发一笔。失败即返回 Err，调用方把这一组记成失败。
/// 每根的顺序：最终几何 → 房间归属 → 同事务写模型行与房间边（回执不落库，ADR-079）。
/// `epilogue` 是调用方要随本组**最后一笔**一起提交的语句（[`stray_room_generation_statement`]：本组按另一代写边时
/// 在水位行上记一笔，F3 落库）；本组一条几何都没有（只有回执没有几何的根）时不带——没有边可陈旧，不必记。
async fn persist_group(
    db: &Surreal<Any>,
    group: &[LiveShare<'_>],
    epilogue: &str,
) -> anyhow::Result<GroupOutcome> {
    // 本根要渲的完整记录；跨根重复由数据库幂等语义收敛。
    let records = group
        .iter()
        .flat_map(|live| live.claimed.iter().cloned())
        .collect::<Vec<_>>();

    // 有回执的根才拿得起自己的全集，也才敢把它名下整片推掉（[`RootShare::reconciliation_ready`]）。
    // 没回执的根只 upsert 自己那几行，库里既有的不动。
    let sliced_roots = group
        .iter()
        .map(|live| live.share)
        .filter(|share| share.reconciliation_ready())
        .map(|share| packed_refno(share.root))
        .collect::<Vec<_>>();

    // 一个 BRAN 的隐式管身是整段重写的：这一轮碰到的分支先清空，再插存储里的那几段。
    // 整片删已经覆盖了带 `anc` 且 `model_sesno != NONE` 的管身行。这一条兜两类整片删
    // 够不着的：`anc` 缺失的历史行，以及普通 `INSERT` 没登记成图边的行（按 `in` 走
    // `idx_tubi_relate_in` 点删，不走 `->tubi_relate`）。
    let branches = group
        .iter()
        .map(|live| live.share)
        .filter(|share| share.reconciliation_ready())
        .flat_map(|share| share.records.iter())
        .filter(|record| record.tube.is_some())
        .map(|record| (record.source_refno.word0, record.source_refno.word1))
        .collect::<BTreeSet<_>>();

    let deferred_refresh = records
        .iter()
        .filter(|record| record.tube.is_none())
        .map(|record| refno_from_e3d(record.source_refno))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // 树条目就是这批记录的世界盒——落库那一侧写进 `aabb.d` 的同一份值，提交后直接进树。
    let tree_boxes = records
        .iter()
        .filter_map(crate::fast_model::aabb_tree::projected_tree_entry)
        .collect::<Vec<_>>();

    // 几何段：**逐根**渲染，每根再按 [`PERSIST_CHUNK`] 条切块。这一根的两张房间边紧跟在
    // 它**最后一块**几何后面（ADR-073 D1 / W2：模型在前、房间在后；根跨多笔时边跟着它的
    // 末块走，中途崩就是没章的半截，下一轮重来）；只有回执没有几何的根（删干净了）没有边
    // 可写，它的旧边由上面的清边那一半处理。
    let mut pieces: Vec<(usize, String)> = Vec::new();
    let mut tube_slots = BTreeMap::<(u32, u32), usize>::new();
    // 本组随模型行同事务写的 `pe_ptset` 行数（观测用）。
    let mut ptset_rows = 0usize;
    let render_probe = crate::bench_probe::span("wb.render_group");
    for live in group {
        // 整片删已经把这一根名下的行清干净了，`Incremental` 那组按 id 的删除就是纯重复——
        // 而它不便宜：一根两千多件时那是四个各两千多项的 `type::thing()` 数组，AMS 8000
        // 实测整条落库从 16.7 s 涨到 50.3 s，涨的全是这一段。没被整片删覆盖的根（没有回执，
        // 不敢推整片）照旧走 `Incremental`。
        let mode = if live.share.reconciliation_ready() {
            WriteMode::Initial
        } else {
            WriteMode::Incremental
        };
        // 渲染是本地的：这一根切不开、单条记录就超上限，后面拼什么都救不回来。这里就判掉，
        // 一次库都不碰——本地载荷有问题不该先去读一遍再发现
        // （`oversized_local_publication_is_blocked_before_database_io`）。
        let mut rendered = render_record_chunks(&live.claimed, mode, &mut tube_slots)
            .with_context(|| format!("render root {}", live.share.root))
            .context(DeterministicPublicationFailure)?;
        if !live.room_statements.is_empty() {
            match rendered.last_mut() {
                Some((_, sql)) => sql.push_str(&live.room_statements),
                None => rendered.push((0, live.room_statements.clone())),
            }
        }
        // `pe_ptset` 行与房间边同一个位置：这一根最后一块几何之后、同一笔事务（ptset 分表计划 D1 (a)：进事务、不进
        // 块字节）。只有带回执的根才渲（有回执 = 整根全集，前面整片删也只对它们清了旧行）；没有点集条目的根
        // 一行不动（见 [`RootShare::point_sets`]）。
        if let (Some(point_sets), Some(receipt)) =
            (live.share.point_sets.as_ref(), live.share.receipt.as_ref())
        {
            let rows = crate::fast_model::ptset_rows::render_rows(receipt.source_sesno, point_sets);
            ptset_rows += point_sets.len();
            if !rows.is_empty() {
                match rendered.last_mut() {
                    Some((_, sql)) => sql.push_str(&rows),
                    None => rendered.push((0, rows)),
                }
            }
        }
        // `model_line` 独立分表行：绝不写入 `inst_relate` / `tubi_relate` / `aabb` / `room_relate`。
        if let (Some(lines), Some(receipt)) =
            (live.share.lines.as_ref(), live.share.receipt.as_ref())
        {
            let rows = crate::fast_model::line_rows::render_rows(
                live.share.root,
                receipt.source_sesno,
                lines,
            );
            if !rows.is_empty() {
                match rendered.last_mut() {
                    Some((_, sql)) => sql.push_str(&rows),
                    None => rendered.push((0, rows)),
                }
            }
        }
        pieces.extend(rendered);
    }
    drop(render_probe);

    // 本地载荷到这里已经全部过关，才轮到碰库。整片删之前库里有过的来源：行不靠它删
    // （谓词删，见 [`render_slice_delete`]），它只喂房间清边与空间树摘条目。
    let slice_read_started = std::time::Instant::now();
    let slice_sources = slice_sources_on(db, &sliced_roots).await?;
    let slice_read_elapsed = slice_read_started.elapsed();
    crate::bench_probe::add("wb.slice_sources", slice_read_elapsed.as_micros());
    let cleared_room_edges = room_edges_to_clear(
        records.iter().map(|record| {
            (
                &record.geometry_id,
                record.source_refno,
                record.noun.as_str(),
            )
        }),
        &slice_sources,
        &BTreeSet::new(),
    );

    // 有回执的根数：库里不再有逐根的章可盖（`gen_root` 退役，ADR-079），回执只用来在提交之后
    // 进进程内账本与 ACK（[`accept_group_outcome`]）。
    let receipted = group
        .iter()
        .filter(|live| live.share.receipt.is_some())
        .count();

    // 本组随模型行同事务写下的房间边数（各根在 [`room_stage`] 里算好的那份），以及边是带来的还是现算的。
    let room_edge_count = group.iter().map(|live| live.room_edges).sum::<usize>();
    let room_carried = group
        .iter()
        .filter(|live| live.room_source == RoomEdgeSource::Carried)
        .count();
    let room_recomputed = group
        .iter()
        .filter(|live| live.room_source == RoomEdgeSource::Recomputed)
        .count();

    // **一组一串事务，按条数装块。** 删整片与清边进第一笔；中途崩就是「有行没账」，那几根
    // 下一轮重新生成、重新整片删，自愈。完成与否不看某一笔，看水位（任务收尾只在这个库一根
    // 不剩时才推进 `dbnum_watermark.model_sesno`）。
    let mut prelude = String::new();
    // 整片删排在分支重置**之前**：它靠 `tubi_relate` 行上的 `aabb` / `world_trans` 指针去删
    // 管身的盒与变换，重置先把关系行删光的话，它读到的就是空集（管身的盒与变换按身份做键、
    // 插入又是 `INSERT IGNORE`，没删掉就等于把第一次发布的几何永久钉在那条槽位上）。
    prelude.push_str(&render_slice_delete(&sliced_roots));
    // 整片删也清这些根名下的 `pe_ptset` 旧行（成员删了、换了目录件的那几行靠它走）——只清带点集条目的根，
    // 没条目的根是「这一世没带过」，库里那份不动。新行跟在各根最后一块几何后面。
    for live in group {
        if live.share.reconciliation_ready() && live.share.point_sets.is_some() {
            prelude.push_str(&crate::fast_model::ptset_rows::render_root_clear(
                live.share.root,
            ));
        }
        if live.share.reconciliation_ready() && live.share.lines.is_some() {
            prelude.push_str(&crate::fast_model::line_rows::render_root_clear(
                live.share.root,
            ));
        }
    }
    for &(word0, word1) in &branches {
        append_tube_branch_reset(&mut prelude, RefNo::new(word0, word1));
    }
    // 本轮要插的管身按身份再删一遍盒 / 变换：重置只捞得到还有关系行指着的，没人指着的
    // 孤儿（身份消失过又建回来）只有这一句够得着（见 [`render_tube_identity_sweep`]）。
    prelude.push_str(&render_tube_identity_sweep(&records)?);
    // 清边跟着删几何走，任务内外一律如此（ADR-072 D4：没有 publish 阶段替它补做）。
    prelude.push_str(&render_room_edge_clear(&cleared_room_edges));
    let touches_geometry = !pieces.is_empty() || !sliced_roots.is_empty() || !branches.is_empty();
    // F3 落库那一句（调用方给的 epilogue）随本组最后一笔；一条几何都没有的组不带——没有边可陈旧。
    let epilogue = if pieces.is_empty() { "" } else { epilogue };
    let transactions = pack_publication_transactions(&prelude, &pieces, epilogue, touches_geometry);
    if transactions.is_empty() {
        return Ok(GroupOutcome {
            upserted: 0,
            removed: 0,
            receipts: receipted,
            commits: 0,
            room_edges: 0,
            room_carried: 0,
            room_recomputed: 0,
            max_transaction_bytes: 0,
            refresh: Vec::new(),
            boxes: Vec::new(),
            cleared: Vec::new(),
        });
    }
    let mut max_transaction_bytes = 0usize;
    let mut commits = 0usize;
    for (index, statements) in transactions.iter().enumerate() {
        max_transaction_bytes = max_transaction_bytes.max(statements.len());
        let commit_started = std::time::Instant::now();
        let committed =
            commit_publication_transaction(db, statements, "model publication group").await;
        crate::bench_probe::add("wb.commit", commit_started.elapsed().as_micros());
        // 一笔一行的落库账：验收第二条（「读与单笔事务耗时都不随已落库量增长」）就靠连续
        // 落 N 组之后比这几列的头尾。读与提交分开计时——整片删的谓词收不收敛，看的是 `read`
        // 那一列随 `n` 平不平；`read` 只在第一笔算数，后面几笔是同一次读摊下来的。
        log::info!(
            "model publication group settled: roots={} records={} ptset_rows={ptset_rows} sliced_roots={} slice_sources={} read={:.1}ms tx={}/{} sql_bytes={} commit={:.1}ms ok={}",
            group.len(),
            records.len(),
            sliced_roots.len(),
            slice_sources.len(),
            if index == 0 {
                slice_read_elapsed.as_secs_f64() * 1000.0
            } else {
                0.0
            },
            index + 1,
            transactions.len(),
            statements.len(),
            commit_started.elapsed().as_secs_f64() * 1000.0,
            committed.is_ok(),
        );
        committed.with_context(|| {
            format!(
                "persist {} projected root(s)（第 {} / {} 笔）",
                group.len(),
                index + 1,
                transactions.len()
            )
        })?;
        commits += 1;
    }

    Ok(GroupOutcome {
        upserted: records.len(),
        removed: cleared_room_edges.len(),
        receipts: receipted,
        commits,
        room_edges: room_edge_count,
        room_carried,
        room_recomputed,
        max_transaction_bytes,
        refresh: deferred_refresh,
        boxes: tree_boxes,
        cleared: cleared_room_edges,
    })
}

/// The WS router can retain a pending response until reconnection. A deadline
/// bounds that uncertain wait; callers hold the job and inspect durable ACKs
/// before any replay. Each chunk gets its own deadline so a large root is not
/// limited by the total time of all its successful chunks.
pub(crate) async fn publication_request<T>(
    request: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    publication_request_with_timeout(request, PUBLICATION_BASE_TIMEOUT).await
}

/// 单根单块请求的期限；批量请求按根数与字节数往上加，见 [`publication_timeout_for`]。
const PUBLICATION_BASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const PUBLICATION_TIMEOUT_CAP: std::time::Duration = std::time::Duration::from_secs(180);

/// 一次数据库请求的期限随它的体量走：30 s 是单根的口径，32 根 / 4 MiB 的批量请求在
/// 库端排在一轮空间发布后面时，同一个 30 s 会把整批一起判成不确定（2026-09-06 run-ad
/// 16:38 就是这样停下的）。每多一根加 1 s，每 MiB SQL 加 8 s，上限 180 s。
pub(crate) fn publication_timeout_for(roots: usize, sql_bytes: usize) -> std::time::Duration {
    let per_root = std::time::Duration::from_secs(roots.saturating_sub(1) as u64);
    let per_mib = std::time::Duration::from_secs(8 * (sql_bytes / (1024 * 1024)) as u64);
    (PUBLICATION_BASE_TIMEOUT + per_root + per_mib).min(PUBLICATION_TIMEOUT_CAP)
}

pub(crate) async fn publication_request_with_timeout<T>(
    request: impl std::future::Future<Output = anyhow::Result<T>>,
    timeout: std::time::Duration,
) -> anyhow::Result<T> {
    tokio::time::timeout(timeout, request).await
        .map_err(|_| anyhow::anyhow!("model publication database request timed out; retain result and reconcile database ACK before replay"))?
}

/// Check whether a root is available in either layer without hydrating kv-mem.
/// A memory receipt means an incremental overlay exists; otherwise RocksDB is
/// queried only for availability and remains the cold-data provider.
pub async fn ensure_root_cached(root: RefNo) -> anyhow::Result<bool> {
    if !crate::options::store_mode().is_durable() {
        return Ok(ModelMemoryStore::global()
            .receipt(ProjectionScope::Current, root)
            .is_some());
    }
    ensure_root_cached_on(&aios_core::SUL_DB, ModelMemoryStore::global(), root).await
}

pub async fn ensure_root_cached_on(
    db: &Surreal<Any>,
    store: &ModelMemoryStore,
    root: RefNo,
) -> anyhow::Result<bool> {
    if store.receipt(ProjectionScope::Current, root).is_some() {
        return Ok(true);
    }
    // 库里没有逐根凭证行可问（`gen_root` 退役，ADR-079）：「可用」就是这根名下落了几何行。
    // 只问存在性、不取行（`LIMIT 1`），不往投影里灌任何东西。
    let mut response = db
        .query("SELECT VALUE id FROM inst_relate WHERE anc CONTAINS $root LIMIT 1;")
        .bind(("root", packed_refno(root)))
        .await
        .and_then(|response| response.check())?;
    Ok(!response.take::<Vec<SurThing>>(0)?.is_empty())
}

async fn persist_root_impl(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    root: RefNo,
) -> anyhow::Result<PersistedRows> {
    let db = target.db;
    let scope = ProjectionScope::Current;
    let records = store.records_of_root(scope, root);
    let receipt = store.receipt(scope, root);
    let point_sets = store.point_sets_of_root(scope, root);
    let lines = store.lines_of_exact_root_opt(scope, root);
    let reconciliation_ready = if let Some(receipt) = receipt.as_ref() {
        anyhow::ensure!(
            receipt.geometry_count == records.len(),
            "root {root} projection is incomplete: receipt expects {} geometries, store has {}",
            receipt.geometry_count,
            records.len()
        );
        let packed_root = packed_refno(root);
        // ADR-080 D3：同 [`RootShare::load`] 的那一条——记录带的是自己最后一次生成的会话，
        // 根推进到哪了看回执。单元级发布之后没动的记录会落在回执之前，比回执新的仍是错。
        anyhow::ensure!(
            records.iter().all(|record| {
                record.source_sesno <= receipt.source_sesno
                    && record.ancestors.contains(&packed_root)
            }),
            "root {root} projection contains records outside its receipt scope"
        );
        true
    } else {
        false
    };
    // 一个 BRAN 的隐式管身是整段重写的：这一轮碰到的分支先清空，再插存储里的那几段。
    let mut branches = records
        .iter()
        .filter(|record| record.tube.is_some())
        .map(|record| (record.source_refno.word0, record.source_refno.word1))
        .collect::<BTreeSet<_>>();
    if !reconciliation_ready {
        // No receipt means the store may be a partial or freshly restored view.
        // Upserts are safe, but absence is not evidence: do not reset tube
        // branches or derive database deletions from this projection.
        branches.clear();
    }
    // 有回执才敢把这根名下整片推掉；没回执只 upsert 自己那几行。
    let sliced_roots = if reconciliation_ready {
        vec![packed_refno(root)]
    } else {
        Vec::new()
    };

    // 房间派生面（ADR-010 §4 / ADR-040 §3）。旧发布事务把这两笔挂在同一条事务上，
    // e3d-model 接管生成之后断了一段时间；现在从投影记录上重新折出来：
    // 拿到新几何的来源排一次房间重算，整片删掉之后不再有几何的来源两个方向的房间边一并清掉。
    // `legacy_sources` 空着——那是 pre-e3d 清理路径才有的名单，落库这一侧没有。
    let slice_read_started = std::time::Instant::now();
    let slice_sources = slice_sources_on(db, &sliced_roots).await?;
    let slice_read_elapsed = slice_read_started.elapsed();
    let cleared_room_edges = room_edges_to_clear(
        records.iter().map(|record| {
            (
                &record.geometry_id,
                record.source_refno,
                record.noun.as_str(),
            )
        }),
        &slice_sources,
        &BTreeSet::new(),
    );
    // 清边跟着删除走、排重算跟着回执走，两笔不能对调：
    //
    // - 清边排在**删几何那一块**。删了行却把清边留到后面的块，中途失败就留下一批指着
    //   已删几何的房间边，而下一轮对账再也看不见那些几何（行已经没了），悬空边永远
    //   不会被清——`fn::room_relate_of` 照样把它们取出来。
    // - 排重算排在**盖章那一块**。任务一进队列就可能被消费，排在前面等于让房间重算
    //   照着只写了一半的几何算归属；排在最后，中途失败就整个不排，下一轮重新走一遍。

    let deferred_refresh = records
        .iter()
        .filter(|record| record.tube.is_none())
        .map(|record| refno_from_e3d(record.source_refno))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // 树条目就是这批记录的世界盒——落库那一侧写进 `aabb.d` 的同一份值，提交后直接进树。
    let tree_boxes = records
        .iter()
        .filter_map(crate::fast_model::aabb_tree::projected_tree_entry)
        .collect::<Vec<_>>();

    // **一根一串事务，按 [`PERSIST_CHUNK`] 条装块。** 删整片与清边进第一笔；库里不再有逐根的章
    // 可盖（`gen_root` 退役，ADR-079），「这根这一版成了」在全部笔提交之后记进进程内账本
    // （`model_root_ledger`）。半途而废照样自愈：一笔失败账本就没有这一条，这根在窗口规划器眼里
    // 仍欠着（或重启后随 `model_sesno → T` 那一窗）重生成，下一轮的整片删把这一轮留下的半截行收干净。
    let mode = if reconciliation_ready {
        // 整片删覆盖得到的根不必再按 id 删一遍（见 `persist_group` 里同一处的说明）。
        WriteMode::Initial
    } else {
        WriteMode::Incremental
    };
    let mut tube_slots = BTreeMap::<(u32, u32), usize>::new();
    let mut pieces = render_record_chunks(&records, mode, &mut tube_slots)?;
    // `pe_ptset` 行跟在最后一块几何后面、同一笔事务（与 `persist_group` 同一条规矩）：只有带回执、且内存里有点集条目的根才渲。
    let ptset_live = match (reconciliation_ready, point_sets.as_ref(), receipt.as_ref()) {
        (true, Some(point_sets), Some(receipt)) => Some((receipt.source_sesno, point_sets)),
        _ => None,
    };
    if let Some((sesno, point_sets)) = ptset_live {
        let rows = crate::fast_model::ptset_rows::render_rows(sesno, point_sets);
        if !rows.is_empty() {
            match pieces.last_mut() {
                Some((_, sql)) => sql.push_str(&rows),
                None => pieces.push((0, rows)),
            }
        }
    }
    let lines_live = match (reconciliation_ready, lines.as_ref(), receipt.as_ref()) {
        (true, Some(lines), Some(receipt)) => Some((receipt.source_sesno, lines)),
        _ => None,
    };
    if let Some((sesno, lines)) = lines_live {
        let rows = crate::fast_model::line_rows::render_rows(root, sesno, lines);
        if !rows.is_empty() {
            match pieces.last_mut() {
                Some((_, sql)) => sql.push_str(&rows),
                None => pieces.push((0, rows)),
            }
        }
    }

    let mut prelude = String::new();
    // 整片删排在分支重置**之前**：它靠 `tubi_relate` 行上的 `aabb` / `world_trans` 指针去删
    // 管身的盒与变换，重置先把关系行删光的话，它读到的就是空集（管身的盒与变换按身份做键、
    // 插入又是 `INSERT IGNORE`，没删掉就等于把第一次发布的几何永久钉在那条槽位上）。
    prelude.push_str(&render_slice_delete(&sliced_roots));
    if ptset_live.is_some() {
        prelude.push_str(&crate::fast_model::ptset_rows::render_root_clear(root));
    }
    if lines_live.is_some() {
        prelude.push_str(&crate::fast_model::line_rows::render_root_clear(root));
    }
    for &(word0, word1) in &branches {
        append_tube_branch_reset(&mut prelude, RefNo::new(word0, word1));
    }
    // 本轮要插的管身按身份再删一遍盒 / 变换：重置只捞得到还有关系行指着的，没人指着的
    // 孤儿（身份消失过又建回来）只有这一句够得着（见 [`render_tube_identity_sweep`]）。
    prelude.push_str(&render_tube_identity_sweep(&records)?);
    // 清边跟着删几何走，任务内外一律如此（ADR-072 D4：没有 publish 阶段替它补做）。
    prelude.push_str(&render_room_edge_clear(&cleared_room_edges));
    let touches_geometry = !pieces.is_empty() || !sliced_roots.is_empty() || !branches.is_empty();
    let transactions = pack_publication_transactions(&prelude, &pieces, "", touches_geometry);
    let mut commits = 0usize;
    for (index, statements) in transactions.iter().enumerate() {
        let commit_started = std::time::Instant::now();
        let committed =
            commit_publication_transaction(db, statements, "model publication root").await;
        // 与 `persist_group` 同一张账（那里是合块那一路，这里是逐根那一路）。
        log::info!(
            "model publication group settled: roots=1 records={} sliced_roots={} slice_sources={} read={:.1}ms tx={}/{} sql_bytes={} commit={:.1}ms ok={}",
            records.len(),
            sliced_roots.len(),
            slice_sources.len(),
            if index == 0 {
                slice_read_elapsed.as_secs_f64() * 1000.0
            } else {
                0.0
            },
            index + 1,
            transactions.len(),
            statements.len(),
            commit_started.elapsed().as_secs_f64() * 1000.0,
            committed.is_ok(),
        );
        committed.with_context(|| {
            format!(
                "persist projected root {root}（第 {} / {} 笔）",
                index + 1,
                transactions.len()
            )
        })?;
        commits += 1;
    }

    // 行已经提交，进程内空间树还停在旧盒上——就地收敛：盒是刚落库那批记录的 `world_bounds`
    // （ADR-072 D4），不回读库，也不看在不在数据窗口里。只渲不发（`preparing`）的那条路
    // 没有提交，`commits == 0`，树不动。
    if target.converge_spatial && commits > 0 {
        crate::fast_model::aabb_tree::converge_tree_after_persist(
            &deferred_refresh,
            tree_boxes,
            &cleared_room_edges,
        )
        .await;
    }
    // 全部笔都提交了：这根这一版成了，记进进程内账本（ADR-079）。写全局库的目标才记
    // （[`PersistTarget::record_ledger`]）——账本说的是「库里有了」，旁路连接 / 测试夹具上的落库不是。
    if let Some(receipt) = receipt.as_ref()
        && target.record_ledger
    {
        record_root_generated(root, &records, receipt);
    }

    Ok(PersistedRows {
        medium: target.medium,
        upserted: records.len(),
        removed: cleared_room_edges.len(),
        receipts: usize::from(receipt.is_some()),
        commits,
    })
}

/// 一根落库成功后进账本的那一笔（ADR-079，`gen_root` 回执的替身）：`noun` 取根元素自己那条记录
/// 的 noun（容器根 / 只有管身的分支没有这样一条时留空——账本里 `Generated` 的 noun 只作展示）。
fn record_root_generated(root: RefNo, records: &[ProjectedGeometry], receipt: &RootReceipt) {
    let noun = records
        .iter()
        .find(|record| record.source_refno == root)
        .map(|record| record.noun.as_str())
        .unwrap_or_default();
    crate::data_interface::model_root_ledger::record_generated(
        root.dbno(),
        refno_from_e3d(root),
        noun,
        receipt.source_sesno as i32,
    );
}

/// 写入口径：**没有 UPDATE，也没有 UPSERT**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    /// 初始化：库里还没有这一批，不必考虑更新，直接批量插，撞上已有 id 就跳过。
    Initial,
    /// 增量：先按 id 把这些记录的整组表示删干净，再批量插。
    ///
    /// 删这一步不是保险而是必需：`INSERT IGNORE` 撞上已有 id 会**保留旧行**，不删就等于
    /// 把上一轮的几何留在库里。
    Incremental,
}

/// 一批投影记录的库行：先删后插，每张表一条批量 `INSERT IGNORE`。
///
/// 管身的关系 id 是**分支全局**连号的（`tubi_relate:[pe:⟨branch⟩,n]`），所以同一分支的几段
/// 必须一起渲染，且渲染前要先发一条分支重置——否则上一轮的高号段留在库里。
/// [`persist_root_on`] 就是这么串的。
pub fn render_records(records: &[ProjectedGeometry], mode: WriteMode) -> anyhow::Result<String> {
    let mut tube_slots = BTreeMap::<(u32, u32), usize>::new();
    render_chunk(records, mode, &mut tube_slots)
}

/// A rolled-back transaction reports generic failures before the statement that
/// caused it. Preserve every indexed error so the original cause is actionable.
fn check_publication_response(mut response: surrealdb::Response) -> anyhow::Result<()> {
    let mut errors = response.take_errors().into_iter().collect::<Vec<_>>();
    errors.sort_by_key(|(index, _)| *index);
    if !errors.is_empty() {
        anyhow::bail!(
            "publication statements failed: {}",
            errors
                .into_iter()
                .map(|(index, error)| format!("statement {index}: {error}"))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(())
}

/// 批量请求失败时的**逐根**错误归因。
///
/// 一次批量请求 = 每根一段独立 `BEGIN … COMMIT`，而每段的顶层语句数相同：plan 里的效果
/// 语句全嵌在 `render_frozen_plan_chunk` 的 `IF $ack = NONE { … }` 块内，不改变顶层计数。
/// 所以响应里第 `i` 条语句属于批内第 `i / per_root` 根。归因不成立（响应条数不能被根数
/// 整除）时全部错误落进 `unattributed`，调用方按「不知道是谁的错」处理——绝不拿邻居的
/// `model_publish_superseded` 给本根判终态（2026-09-07 审核 H2）。
#[derive(Debug, Default, Clone)]
pub(crate) struct BatchPublicationError {
    /// 按批内序号归因到各根的语句错误，statement index 升序。
    pub per_root: Vec<Vec<String>>,
    /// 无法归因的错误；归因不成立时是全部。
    pub unattributed: Vec<String>,
    pub statements: usize,
    pub roots: usize,
}

impl BatchPublicationError {
    /// 归因到批内第 `index` 根的语句错误；`None` = 这一根的事务没有报任何错。
    pub fn root_errors(&self, index: usize) -> Option<&[String]> {
        self.per_root
            .get(index)
            .filter(|errors| !errors.is_empty())
            .map(Vec::as_slice)
    }

    /// 每条错误都落到了某一根名下。
    pub fn attributed(&self) -> bool {
        self.unattributed.is_empty() && self.per_root.len() == self.roots
    }
}

impl std::fmt::Display for BatchPublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        for (root, errors) in self.per_root.iter().enumerate() {
            parts.extend(errors.iter().map(|error| format!("root {root}: {error}")));
        }
        parts.extend(
            self.unattributed
                .iter()
                .map(|error| format!("unattributed: {error}")),
        );
        write!(
            f,
            "publication statements failed ({} statements over {} roots): {}",
            self.statements,
            self.roots,
            parts.join("; ")
        )
    }
}

impl std::error::Error for BatchPublicationError {}

/// 批量请求的响应检查：有错就按 [`BatchPublicationError`] 逐根归因返回。
/// 单根请求继续用 [`check_publication_response`]——那里整条错误天然属于唯一的那一根。
fn check_batch_publication_response(
    mut response: surrealdb::Response,
    roots: usize,
) -> anyhow::Result<()> {
    // 先数再取：`take_errors` 会把出错的条目从响应里摘走。
    let statements = response.num_statements();
    let mut errors = response.take_errors().into_iter().collect::<Vec<_>>();
    if errors.is_empty() {
        return Ok(());
    }
    errors.sort_by_key(|(index, _)| *index);
    let per_root = if roots > 0 && statements % roots == 0 {
        statements / roots
    } else {
        0
    };
    let mut error = BatchPublicationError {
        per_root: vec![Vec::new(); roots],
        unattributed: Vec::new(),
        statements,
        roots,
    };
    for (index, cause) in errors {
        let text = format!("statement {index}: {cause}");
        match per_root
            .checked_sub(1)
            .map(|_| index / per_root)
            .filter(|root| *root < roots)
        {
            Some(root) => error.per_root[root].push(text),
            None => error.unattributed.push(text),
        }
    }
    Err(anyhow::Error::new(error))
}

/// Render one complete, idempotent root replacement for the durable mirror spool.
///
/// Unlike [`persist_root_on`], this path cannot inspect the live database while
/// the source epoch is being published.  It therefore freezes both the current
/// rows and a database-side scoped delete into the job.  Replay may happen much
/// later, but it never needs to reopen an E3D file or consult the then-current
/// memory projection.
pub fn render_spooled_root(store: &ModelMemoryStore, root: RefNo) -> anyhow::Result<String> {
    let records = store.records_of_root(ProjectionScope::Current, root);
    // 回执只作前置校验（没回执的根不是一份完整投影，不许渲成整根替换）；库里没有逐根的章
    // 可盖（`gen_root` 退役，ADR-079）。
    let receipt = store
        .receipt(ProjectionScope::Current, root)
        .with_context(|| format!("model root {root} has no publication receipt"))?;
    let mut statements = render_spooled_scope_cleanup(root);
    let branches = records
        .iter()
        .filter(|record| record.tube.is_some())
        .map(|record| record.source_refno)
        .collect::<Vec<_>>();
    statements.push_str(&render_tube_branch_resets(&branches));
    statements.push_str(&render_tube_identity_sweep(&records)?);
    statements.push_str(&render_records(&records, WriteMode::Initial)?);
    // `pe_ptset` 行随整根替换走镜像：内存里有这根的点集条目才清旧写新（没条目 = 这一世没带过，镜像上那份不动）。
    if let Some(point_sets) = store.point_sets_of_root(ProjectionScope::Current, root) {
        statements.push_str(&crate::fast_model::ptset_rows::render_root_clear(root));
        statements.push_str(&crate::fast_model::ptset_rows::render_rows(
            receipt.source_sesno,
            &point_sets,
        ));
    }
    if let Some(lines) = store.lines_of_exact_root_opt(ProjectionScope::Current, root) {
        statements.push_str(&crate::fast_model::line_rows::render_root_clear(root));
        statements.push_str(&crate::fast_model::line_rows::render_rows(
            root,
            receipt.source_sesno,
            &lines,
        ));
    }
    statements.push_str(&crate::fast_model::aabb_tree::render_spatial_epoch_bump());
    statements.push('\n');
    Ok(publication_transaction(&statements))
}

/// Render a durable tombstone for a model scope.  `affected_roots` and
/// `tube_branches` are captured from the in-memory projection before it is
/// removed, so replay cannot skip vanished rows or cross the tombstone.
pub fn render_spooled_scope_deletion(
    root: RefNo,
    affected_roots: &[RefNo],
    tube_branches: &[RefNo],
) -> String {
    let mut statements = render_scope_deletion_statements(root, affected_roots, tube_branches);
    statements.push_str(&crate::fast_model::aabb_tree::render_spatial_epoch_bump());
    statements.push('\n');
    publication_transaction(&statements)
}

/// 同一份墓碑、**不带**空间版本号递增，给摄入形态并发直写库用（`projection_removal` 的写库墓碑）。
///
/// 每笔都带递增的话，几笔同时在飞就必然撞在 `spatial_epoch:current` 那一行上（乐观事务「read or write
/// conflict」），并发等于没有。递增改由调用方在**同一段空间串行锁内**前后各提交一次（ADR-110）；
/// 进 spool 的那一份回放时一笔一笔独立执行，照旧自带递增（[`render_spooled_scope_deletion`]）。
pub(crate) fn render_bracketed_scope_deletion(
    root: RefNo,
    affected_roots: &[RefNo],
    tube_branches: &[RefNo],
) -> String {
    publication_transaction(&render_scope_deletion_statements(
        root,
        affected_roots,
        tube_branches,
    ))
}

/// [`render_bracketed_scope_deletion`] 的多根合批版：同层多个小生成根共用同一笔事务、各自独立的索引查询
/// （`CONTAINSANY` + `in IN` 分路，无 `OR`），并通过 `IF array::len(...) > 0` 跳过空表 `DELETE`。
pub(crate) fn render_bracketed_roots_deletion(
    roots: &[RefNo],
    affected_roots: &[RefNo],
    tube_branches: &[RefNo],
) -> String {
    match roots {
        [] => String::new(),
        [root] => render_bracketed_scope_deletion(*root, affected_roots, tube_branches),
        many => {
            let mut statements = render_spooled_roots_cleanup(many);
            statements.push_str(&render_tube_branch_resets(tube_branches));
            statements.push_str(&crate::fast_model::ptset_rows::render_roots_clear(many));
            statements.push_str(&crate::fast_model::line_rows::render_roots_clear(many));
            let _ = affected_roots;
            publication_transaction(&statements)
        }
    }
}

/// 一根的墓碑正文：整片删 + 管身分支重置 + 点集与线行，不含事务头尾，也不含空间版本号递增。
fn render_scope_deletion_statements(
    root: RefNo,
    affected_roots: &[RefNo],
    tube_branches: &[RefNo],
) -> String {
    let mut statements = render_spooled_scope_cleanup(root);
    statements.push_str(&render_tube_branch_resets(tube_branches));
    // 根没了，它名下的 `pe_ptset` 与 `model_line` 行也跟着墓碑走。
    statements.push_str(&crate::fast_model::ptset_rows::render_root_clear(root));
    statements.push_str(&crate::fast_model::line_rows::render_root_clear(root));
    // 被波及的根不再有库里的凭证行要删（`gen_root` 退役，ADR-079）：它们在进程内账本上的那一条
    // 由调用方 `model_root_ledger::forget_root` 摘掉。
    let _ = affected_roots;
    statements
}

/// 镜像 spool / 墓碑那一路的整片删：一根名下模型面的全部行。
///
/// 作用域比 [`render_slice_delete`] 多一路 `in = $mirror_owner`——兜的是 `anc` 缺失的历史行
/// （根自己的几何 `in` 就是根）。两路**分开读、再 `array::union`**，不写成一条 `… OR …`：
/// 优化器碰到 `anc CONTAINS … OR in = $参数` 整条放弃索引退回 `Iterate Table`（mem 引擎
/// EXPLAIN 实测，`spooled_cleanup_predicates_are_planned_through_indexes` 钉住），拆开之后
/// 各自是一次单索引查（`idx_*_anc` / `idx_*_in`），并集在库端算、体量由这一根决定。
/// 回放时谓词由 SurrealDB 现算，替换行早在源纪元就渲好了。
///
/// **删的那几句与 [`render_slice_delete`] 同一套纪律**：一律 `DELETE $数组` 直接点名、不下谓词
/// （部署引擎上 `DELETE … WHERE` 不走索引，列上套函数更是任何引擎都扫表）；`inst_info` /
/// `aabb` / `trans` 与关系行同键直接拼；管身的盒与变换按几何摘要另键、只能顺行上的
/// `aabb` / `world_trans` 指针删——从槽位 id 拼出来的是不存在的记录，删了等于没删。
/// `geo_relate` 是唯一一句带谓词的删：先按 `in` 走 `idx_geo_relate_in` 选出 id 再删。
///
/// 老生成链的同根老行（`model_sesno = NONE`、带几何指针）与 [`render_slice_delete`] 同一个例外（2026-10-24，ADR-088 D5）：键并进
/// `$mirror_keys` 同一套点删，不顺它们自己的摘要键指针删。同样两路分开读、不写 OR。
fn render_spooled_scope_cleanup(root: RefNo) -> String {
    let packed = packed_refno(root);
    let owner = sql_string(&refno_key(root));
    format!(
        "LET $mirror_owner = type::thing('pe',{owner});\n\
         LET $mirror_keys_by_anc = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINS {packed} AND model_sesno != NONE;\n\
         LET $mirror_keys_by_owner = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE in = $mirror_owner AND model_sesno != NONE;\n\
         LET $mirror_legacy_by_anc = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINS {packed} AND model_sesno = NONE AND aabb != NONE AND world_trans != NONE;\n\
         LET $mirror_legacy_by_owner = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE in = $mirror_owner AND model_sesno = NONE AND aabb != NONE AND world_trans != NONE;\n\
         LET $mirror_keys = array::union(array::union($mirror_keys_by_anc, $mirror_keys_by_owner), \
         array::union($mirror_legacy_by_anc, $mirror_legacy_by_owner));\n\
         LET $mirror_tubes_by_anc = SELECT id, aabb, world_trans FROM tubi_relate \
         WHERE anc CONTAINS {packed} AND model_sesno != NONE;\n\
         LET $mirror_tubes_by_owner = SELECT id, aabb, world_trans FROM tubi_relate \
         WHERE in = $mirror_owner AND model_sesno != NONE;\n\
         LET $mirror_tubes = array::union($mirror_tubes_by_anc, $mirror_tubes_by_owner);\n\
         LET $mirror_infos = $mirror_keys.map(|$key| type::thing('inst_info', $key));\n\
         DELETE (SELECT VALUE id FROM geo_relate WHERE in IN $mirror_infos);\n\
         DELETE $mirror_infos;\n\
         DELETE $mirror_keys.map(|$key| type::thing('inst_relate', $key));\n\
         DELETE $mirror_tubes.map(|$row| $row.id);\n\
         DELETE $mirror_keys.map(|$key| type::thing('aabb', $key));\n\
         DELETE $mirror_tubes.map(|$row| $row.aabb);\n\
         DELETE $mirror_keys.map(|$key| type::thing('trans', $key));\n\
         DELETE $mirror_tubes.map(|$row| $row.world_trans);\n"
    )
}

/// [`render_spooled_scope_cleanup`] 的多根合批版：按 `anc CONTAINSANY [...]` 与 `in IN $mirror_owners`
/// 四路（`inst_relate` 含老行两路 + `tubi_relate`）分开查索引，再用 `IF array::len(...) > 0` 跳过空删。
fn render_spooled_roots_cleanup(roots: &[RefNo]) -> String {
    if roots.is_empty() {
        return String::new();
    }
    if roots.len() == 1 {
        return render_spooled_scope_cleanup(roots[0]);
    }
    let packed = roots
        .iter()
        .map(|root| packed_refno(*root).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let owners = roots
        .iter()
        .map(|root| format!("type::thing('pe',{})", sql_string(&refno_key(*root))))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "LET $mirror_owners = [{owners}];\n\
         LET $mirror_keys_by_anc = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINSANY [{packed}] AND model_sesno != NONE;\n\
         LET $mirror_keys_by_owner = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE in IN $mirror_owners AND model_sesno != NONE;\n\
         LET $mirror_legacy_by_anc = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE anc CONTAINSANY [{packed}] AND model_sesno = NONE AND aabb != NONE AND world_trans != NONE;\n\
         LET $mirror_legacy_by_owner = SELECT VALUE record::id(id) FROM inst_relate \
         WHERE in IN $mirror_owners AND model_sesno = NONE AND aabb != NONE AND world_trans != NONE;\n\
         LET $mirror_keys = array::union(array::union($mirror_keys_by_anc, $mirror_keys_by_owner), \
         array::union($mirror_legacy_by_anc, $mirror_legacy_by_owner));\n\
         LET $mirror_tubes_by_anc = SELECT id, aabb, world_trans FROM tubi_relate \
         WHERE anc CONTAINSANY [{packed}] AND model_sesno != NONE;\n\
         LET $mirror_tubes_by_owner = SELECT id, aabb, world_trans FROM tubi_relate \
         WHERE in IN $mirror_owners AND model_sesno != NONE;\n\
         LET $mirror_tubes = array::union($mirror_tubes_by_anc, $mirror_tubes_by_owner);\n\
         IF array::len($mirror_keys) > 0 {{\n\
             LET $mirror_infos = $mirror_keys.map(|$key| type::thing('inst_info', $key));\n\
             DELETE (SELECT VALUE id FROM geo_relate WHERE in IN $mirror_infos);\n\
             DELETE $mirror_infos;\n\
             DELETE $mirror_keys.map(|$key| type::thing('inst_relate', $key));\n\
             DELETE $mirror_keys.map(|$key| type::thing('aabb', $key));\n\
             DELETE $mirror_keys.map(|$key| type::thing('trans', $key));\n\
         }};\n\
         IF array::len($mirror_tubes) > 0 {{\n\
             DELETE $mirror_tubes.map(|$row| $row.id);\n\
             DELETE $mirror_tubes.map(|$row| $row.aabb);\n\
             DELETE $mirror_tubes.map(|$row| $row.world_trans);\n\
         }};\n"
    )
}

/// 一块记录的语句。管身槽位的表由调用方持有并跨块延续——一根切成几块提交时，
/// 每块各从 0 发号会让同一分支的后一块盖掉前一块。
fn render_chunk(
    records: &[ProjectedGeometry],
    mode: WriteMode,
    tube_slots: &mut BTreeMap<(u32, u32), usize>,
) -> anyhow::Result<String> {
    let mut statements = String::new();
    if mode == WriteMode::Incremental {
        append_geometry_removals(
            &mut statements,
            &records
                .iter()
                .map(|r| r.record_id.as_str())
                .collect::<Vec<_>>(),
        );
    }
    let mut batch = RowBatch::default();
    for record in records {
        collect_record(&mut batch, record, tube_slots)?;
    }
    statements.push_str(&batch.render());
    Ok(statements)
}

/// 按表攒好的行对象。一张表一条 `INSERT IGNORE INTO <表> [ … ]`，被引用的行（盒、变换、
/// 网格、实例信息）排在引用它们的关系之前。
#[derive(Debug, Default)]
struct RowBatch {
    aabb: Vec<String>,
    trans: Vec<String>,
    inst_geo: BTreeMap<String, String>,
    inst_info: Vec<String>,
    geo_relate: Vec<String>,
    inst_relate: Vec<String>,
    tubi_relate: Vec<String>,
}

impl RowBatch {
    fn render(&self) -> String {
        let mut statements = String::new();
        // `geo_relate` 与 `tubi_relate` 必须带 `RELATION`：普通 `INSERT` 只把 `in` / `out` 当
        // 两个字段写下去，不登记成图上的边，`out->geo_relate` 与 `pe:⟨…⟩->tubi_relate` 就都
        // 走不通。关键字顺序是 `INSERT RELATION IGNORE INTO`（语法上 RELATION 在 IGNORE 前）。
        // `inst_relate` 反过来**不能**带：烘焙实体那一行只有 `in` 没有 `out`（网格直接挂在
        // `booled_id` 上），而关系插入两端都是必填；读侧也从来是按 id 点查，不走图跳。
        let shared_meshes = self.inst_geo.values().cloned().collect::<Vec<_>>();
        for (table, rows, relation) in [
            ("aabb", &self.aabb, false),
            ("trans", &self.trans, false),
            ("inst_geo", &shared_meshes, false),
            ("inst_info", &self.inst_info, false),
            ("geo_relate", &self.geo_relate, true),
            ("inst_relate", &self.inst_relate, false),
            ("tubi_relate", &self.tubi_relate, true),
        ] {
            if rows.is_empty() {
                continue;
            }
            // `inst_geo` 与别的表一样走 `INSERT IGNORE`（plan 2026-09-06 Q4，2026-09-06 降级）：它是内容寻址的，
            // 同 id 必同内容（ADR-060 N3 的第一种前提）。此前那条 `ON DUPLICATE KEY UPDATE` 是为
            // 「修正旧渲染器留下的描述符」而设，而 `aabb` 只在标准图元行上有、同一 mesh id 不会既是
            // 烘焙又是标准图元，所以它实际改不了任何读者看得见的东西。模型面从此零 UPDATE。
            // 旧行照旧留着，与 `inst_geo` 只增不删（ADR-060 D2）同一口径。
            let keyword = if relation {
                "INSERT RELATION IGNORE INTO"
            } else {
                "INSERT IGNORE INTO"
            };
            statements.push_str(&format!(
                "{keyword} {table} [{}] RETURN NONE;\n",
                rows.join(",")
            ));
        }
        statements
    }
}

/// 把一条投影记录摊进各表的行对象里。
fn collect_record(
    batch: &mut RowBatch,
    record: &ProjectedGeometry,
    tube_slots: &mut BTreeMap<(u32, u32), usize>,
) -> anyhow::Result<()> {
    let id = record.record_id.as_str();
    let id_sql = sql_string(bracketed_id(id)?);
    let source_id = refno_key(record.source_refno);
    let source_id_sql = sql_string(&source_id);
    let anc = sql_value(&json!(record.ancestors));
    let world_transform = sql_value(&transform_value(record.world_transform));
    let mesh_id = bracketed_id(record.mesh_id.as_str())?;
    let mesh_id_sql = sql_string(mesh_id);
    let noun = sql_string(&record.noun);
    let dbnum = record.dbnum;
    let source_sesno = record.source_sesno;

    let world_bounds = format!(
        "{{mins:{},maxs:{}}}",
        sql_value(&f32_values(record.world_bounds[0])),
        sql_value(&f32_values(record.world_bounds[1])),
    );
    batch.aabb.push(format!(
        "{{id:type::thing('aabb',{id_sql}),d:{world_bounds}}}"
    ));
    batch.trans.push(format!(
        "{{id:type::thing('trans',{id_sql}),d:{world_transform}}}"
    ));
    // Plant UI 的平表快路（`query_insts_flat`）读的是 `inst_relate` 行上的这两个副本：
    // 三件（`aabb_d` / `world_trans_d` / `insts_flat`）齐活的行零解引用零子查询直接成型，
    // 缺任一件就整行退回 `query_insts_slim` 现值兜底。**只买速度，不影响正确性**——
    // 实库 53,582 行上那两档解引用与子查询约 10.7s，平表读约 0.7s。
    // 管身不需要：`query_tubi_insts_by_brans` 走的是 `aabb.d` / `world_trans.d` 解引用。
    let flat_copies = format!("aabb_d:{world_bounds},world_trans_d:{world_transform}");

    if let ProjectedShape::Canonical { local_bounds, .. } = &record.shape {
        batch.aabb.push(format!(
            "{{id:type::thing('aabb',{mesh_id_sql}),d:{{mins:{},maxs:{}}}}}",
            sql_value(&f32_values(local_bounds[0])),
            sql_value(&f32_values(local_bounds[1])),
        ));
        batch.inst_geo.insert(mesh_id.to_owned(), format!(
            "{{id:inst_geo:⟨{mesh_id}⟩,meshed:true,visible:true,bad:false,aabb:type::thing('aabb',{mesh_id_sql})}}"
        ));
    }

    if let Some(tube) = record.tube.as_ref() {
        // 隐式管身只向 Plant UI 暴露一个变换，标准图元的本地摆放在投影时就折进世界变换里
        // 了，所以这里既不写本地变换，也不写 `inst_info` / `inst_relate`。
        let slot = next_tube_relation_slot(tube_slots, record.source_refno);
        if matches!(record.shape, ProjectedShape::Baked) {
            batch.inst_geo.insert(
                mesh_id.to_owned(),
                format!("{{id:inst_geo:⟨{mesh_id}⟩,meshed:true,visible:true,bad:false}}"),
            );
        }
        // `route_ordinal`（2026-09-22，方案 B T2）：同 `(leave, arrive)` 站点对内的序号，与投影 `ProjectedTube::route_ordinal` /
        // `GeometryId::ImpliedTube` 同一份——`/model/records` 与房间层级树 `tubes=1` 的直段身份四元组 `(BRAN, from, to, ordinal)`
        // 在冷读路上从此不必再按出现序补号。老行没有这一格，读侧 `Option`。
        batch.tubi_relate.push(format!(
            "{{id:tubi_relate:[pe:⟨{source_id}⟩,{slot}],in:pe:⟨{source_id}⟩,out:inst_geo:⟨{mesh_id}⟩,leave:pe:⟨{}_{}⟩,arrive:pe:⟨{}_{}⟩,route_ordinal:{},aabb:aabb:⟨{id}⟩,world_trans:trans:⟨{id}⟩,bore_size:0,invalid:{},anc:{anc},dbnum:{dbnum},model_sesno:{source_sesno}}}",
            tube.from.word0, tube.from.word1, tube.to.word0, tube.to.word1,
            tube.route_ordinal,
            tube.invalid,
        ));
        return Ok(());
    }

    match &record.shape {
        ProjectedShape::Canonical {
            local_transform, ..
        } => {
            let local_transform = sql_value(&transform_value(*local_transform));

            batch.inst_info.push(format!(
                "{{id:type::thing('inst_info',{id_sql}),dbnum:{dbnum},noun:{noun},model_sesno:{source_sesno}}}"
            ));
            batch.geo_relate.push(format!(
                "{{id:geo_relate:[type::thing('inst_info',{id_sql}),inst_geo:⟨{mesh_id}⟩],in:type::thing('inst_info',{id_sql}),out:inst_geo:⟨{mesh_id}⟩,geom_refno:type::thing('pe',{source_id_sql}),transform:{local_transform},visible:true,geo_type:'Pos'}}"
            ));
            batch.inst_relate.push(format!(
                "{{id:type::thing('inst_relate',{id_sql}),in:type::thing('pe',{source_id_sql}),out:type::thing('inst_info',{id_sql}),booled_id:NONE,booled:false,bad_bool:false,solid:true,generic:{noun},dbnum:{dbnum},anc:{anc},aabb:type::thing('aabb',{id_sql}),world_trans:type::thing('trans',{id_sql}),{flat_copies},insts_flat:[{{geo_hash:{mesh_id_sql},transform:{local_transform}}}],model_sesno:{source_sesno}}}"
            ));
        }
        ProjectedShape::Baked => {
            batch.inst_relate.push(format!(
                "{{id:type::thing('inst_relate',{id_sql}),in:type::thing('pe',{source_id_sql}),booled_id:{mesh_id_sql},booled:true,bad_bool:false,solid:true,generic:{noun},dbnum:{dbnum},anc:{anc},aabb:type::thing('aabb',{id_sql}),world_trans:type::thing('trans',{id_sql}),{flat_copies},insts_flat:[{{geo_hash:{mesh_id_sql}}}],model_sesno:{source_sesno}}}"
            ));
        }
    }
    Ok(())
}

/// 同一批行的**参数形态**：不渲成 SurrealQL 文本，直接铸成 SurrealDB 的值，由调用方
/// `.bind()` 挂到 `INSERT [RELATION] IGNORE INTO <表> $rows` 上。
///
/// 表、顺序、字段与 [`render_records`] 逐项对齐，差别只有一处：**谁来解析**。文本那条路
/// 客户端先把整串 `syn::parse` 解析成 AST（`db.query(String)` 内部就做这一下）、再
/// `Display` 回字符串发出去，服务端第三次解析；参数这条路两头都不解析，值以二进制过线。
///
/// 今天只服务基准（`e3d_persist_smoke --bindbench`）。生产写入仍走 [`render_records`]：
/// 发布事务里还有整片删、回执、盖章那些语句，换形态是整条路一起换的事，不是换一个渲染器。
pub fn bind_records(records: &[ProjectedGeometry]) -> anyhow::Result<Vec<BoundTable>> {
    let mut tube_slots = BTreeMap::<(u32, u32), usize>::new();
    let mut batch = BoundBatch::default();
    for record in records {
        collect_bound_record(&mut batch, record, &mut tube_slots)?;
    }
    Ok(batch.finish())
}

/// 一张表的一批行，对应文本那条路的一条 `INSERT … INTO <表> [ … ]`。
#[derive(Debug, Clone)]
pub struct BoundTable {
    pub table: &'static str,
    /// 要不要 `RELATION` 关键字；与 [`RowBatch::render`] 里同一张表的答案相同。
    pub relation: bool,
    pub rows: Vec<SurValue>,
}

impl BoundTable {
    /// 这一张表的那条语句（行本身走 `$<param>` 参数，不进文本）。
    pub fn statement(&self, param: &str) -> String {
        let keyword = if self.relation {
            "INSERT RELATION IGNORE INTO"
        } else {
            "INSERT IGNORE INTO"
        };
        format!("{keyword} {} ${param} RETURN NONE;\n", self.table)
    }
}

/// [`RowBatch`] 的值版：同样按表攒行，同样的表间顺序。
#[derive(Debug, Default)]
struct BoundBatch {
    aabb: Vec<SurValue>,
    trans: Vec<SurValue>,
    inst_geo: BTreeMap<String, SurValue>,
    inst_info: Vec<SurValue>,
    geo_relate: Vec<SurValue>,
    inst_relate: Vec<SurValue>,
    tubi_relate: Vec<SurValue>,
}

impl BoundBatch {
    fn finish(self) -> Vec<BoundTable> {
        let shared_meshes = self.inst_geo.into_values().collect::<Vec<_>>();
        [
            ("aabb", self.aabb, false),
            ("trans", self.trans, false),
            ("inst_geo", shared_meshes, false),
            ("inst_info", self.inst_info, false),
            ("geo_relate", self.geo_relate, true),
            ("inst_relate", self.inst_relate, false),
            ("tubi_relate", self.tubi_relate, true),
        ]
        .into_iter()
        .filter(|(_, rows, _)| !rows.is_empty())
        .map(|(table, rows, relation)| BoundTable {
            table,
            relation,
            rows,
        })
        .collect()
    }
}

/// `<表>:<id>`，id 段是字符串——与文本那条路的 `type::thing('<表>','<id>')` 同一个记录。
fn sur_thing(table: &str, id: &str) -> SurValue {
    SurValue::Thing(SurThing::from((
        table.to_owned(),
        SurId::String(id.to_owned()),
    )))
}

/// 复合键那两张表的 id（`geo_relate:[…,…]` / `tubi_relate:[…,…]`）。
fn sur_keyed_thing(table: &str, key: Vec<SurValue>) -> SurValue {
    SurValue::Thing(SurThing::from((
        table.to_owned(),
        SurId::Array(SurArray::from(key)),
    )))
}

fn sur_int(value: u32) -> SurValue {
    SurValue::Number(SurNumber::Int(i64::from(value)))
}

/// 一个 JSON 值搬进 SurrealDB 的值域。
///
/// 数值一律落 `Number::Float`。文本那条路是把同一个字面量交给 SurrealQL 词法器，**两边
/// 未必判成同一个类型**——正是基准要对出来的东西，所以这里不迁就，照 f64 直落。
fn sur_json(value: Value) -> anyhow::Result<SurValue> {
    surrealdb::sql::to_value(value).context("JSON 值搬进 SurrealDB 值域")
}

fn sur_object<const N: usize>(fields: [(&str, SurValue); N]) -> SurValue {
    SurValue::Object(SurObject::from(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect::<BTreeMap<String, SurValue>>(),
    ))
}

/// [`collect_record`] 的值版。改那边就得改这边——两边渲的是同一批行，基准靠逐行比对
/// 两个库的内容把跑偏的字段抓出来（`--bindbench` 的 `BINDBENCH-VERIFY` 那一行）。
fn collect_bound_record(
    batch: &mut BoundBatch,
    record: &ProjectedGeometry,
    tube_slots: &mut BTreeMap<(u32, u32), usize>,
) -> anyhow::Result<()> {
    let id = bracketed_id(record.record_id.as_str())?;
    let source_id = refno_key(record.source_refno);
    let mesh_id = bracketed_id(record.mesh_id.as_str())?;
    let noun = SurValue::from(record.noun.clone());
    let dbnum = sur_int(record.dbnum);
    let source_sesno = sur_int(record.source_sesno);
    let anc = sur_json(json!(record.ancestors))?;
    let world_transform = sur_json(transform_value(record.world_transform))?;
    let world_bounds = sur_json(json!({
        "mins": f32_values(record.world_bounds[0]),
        "maxs": f32_values(record.world_bounds[1]),
    }))?;

    batch.aabb.push(sur_object([
        ("id", sur_thing("aabb", id)),
        ("d", world_bounds.clone()),
    ]));
    batch.trans.push(sur_object([
        ("id", sur_thing("trans", id)),
        ("d", world_transform.clone()),
    ]));

    if let ProjectedShape::Canonical { local_bounds, .. } = &record.shape {
        batch.aabb.push(sur_object([
            ("id", sur_thing("aabb", mesh_id)),
            (
                "d",
                sur_json(json!({
                    "mins": f32_values(local_bounds[0]),
                    "maxs": f32_values(local_bounds[1]),
                }))?,
            ),
        ]));
        batch.inst_geo.insert(
            mesh_id.to_owned(),
            sur_object([
                ("id", sur_thing("inst_geo", mesh_id)),
                ("meshed", SurValue::Bool(true)),
                ("visible", SurValue::Bool(true)),
                ("bad", SurValue::Bool(false)),
                ("aabb", sur_thing("aabb", mesh_id)),
            ]),
        );
    }

    if let Some(tube) = record.tube.as_ref() {
        let slot = next_tube_relation_slot(tube_slots, record.source_refno);
        if matches!(record.shape, ProjectedShape::Baked) {
            batch.inst_geo.insert(
                mesh_id.to_owned(),
                sur_object([
                    ("id", sur_thing("inst_geo", mesh_id)),
                    ("meshed", SurValue::Bool(true)),
                    ("visible", SurValue::Bool(true)),
                    ("bad", SurValue::Bool(false)),
                ]),
            );
        }
        batch.tubi_relate.push(sur_object([
            (
                "id",
                sur_keyed_thing(
                    "tubi_relate",
                    vec![
                        sur_thing("pe", &source_id),
                        SurValue::Number(SurNumber::Int(slot as i64)),
                    ],
                ),
            ),
            ("in", sur_thing("pe", &source_id)),
            ("out", sur_thing("inst_geo", mesh_id)),
            ("leave", sur_thing("pe", &refno_key(tube.from))),
            ("arrive", sur_thing("pe", &refno_key(tube.to))),
            (
                "route_ordinal",
                SurValue::Number(SurNumber::Int(i64::from(tube.route_ordinal))),
            ),
            ("aabb", sur_thing("aabb", id)),
            ("world_trans", sur_thing("trans", id)),
            ("bore_size", SurValue::Number(SurNumber::Int(0))),
            ("invalid", SurValue::Bool(tube.invalid)),
            ("anc", anc),
            ("dbnum", dbnum),
            ("model_sesno", source_sesno),
        ]));
        return Ok(());
    }

    match &record.shape {
        ProjectedShape::Canonical {
            local_transform, ..
        } => {
            let local_transform = sur_json(transform_value(*local_transform))?;
            batch.inst_info.push(sur_object([
                ("id", sur_thing("inst_info", id)),
                ("dbnum", dbnum.clone()),
                ("noun", noun.clone()),
                ("model_sesno", source_sesno.clone()),
            ]));
            batch.geo_relate.push(sur_object([
                (
                    "id",
                    sur_keyed_thing(
                        "geo_relate",
                        vec![sur_thing("inst_info", id), sur_thing("inst_geo", mesh_id)],
                    ),
                ),
                ("in", sur_thing("inst_info", id)),
                ("out", sur_thing("inst_geo", mesh_id)),
                ("geom_refno", sur_thing("pe", &source_id)),
                ("transform", local_transform.clone()),
                ("visible", SurValue::Bool(true)),
                ("geo_type", SurValue::from("Pos")),
            ]));
            batch.inst_relate.push(sur_object([
                ("id", sur_thing("inst_relate", id)),
                ("in", sur_thing("pe", &source_id)),
                ("out", sur_thing("inst_info", id)),
                ("booled_id", SurValue::None),
                ("booled", SurValue::Bool(false)),
                ("bad_bool", SurValue::Bool(false)),
                ("solid", SurValue::Bool(true)),
                ("generic", noun),
                ("dbnum", dbnum),
                ("anc", anc),
                ("aabb", sur_thing("aabb", id)),
                ("world_trans", sur_thing("trans", id)),
                ("aabb_d", world_bounds),
                ("world_trans_d", world_transform),
                (
                    "insts_flat",
                    SurValue::Array(SurArray::from(vec![sur_object([
                        ("geo_hash", SurValue::from(mesh_id.to_owned())),
                        ("transform", local_transform),
                    ])])),
                ),
                ("model_sesno", source_sesno),
            ]));
        }
        ProjectedShape::Baked => {
            batch.inst_relate.push(sur_object([
                ("id", sur_thing("inst_relate", id)),
                ("in", sur_thing("pe", &source_id)),
                ("booled_id", SurValue::from(mesh_id.to_owned())),
                ("booled", SurValue::Bool(true)),
                ("bad_bool", SurValue::Bool(false)),
                ("solid", SurValue::Bool(true)),
                ("generic", noun),
                ("dbnum", dbnum),
                ("anc", anc),
                ("aabb", sur_thing("aabb", id)),
                ("world_trans", sur_thing("trans", id)),
                ("aabb_d", world_bounds),
                ("world_trans_d", world_transform),
                (
                    "insts_flat",
                    SurValue::Array(SurArray::from(vec![sur_object([(
                        "geo_hash",
                        SurValue::from(mesh_id.to_owned()),
                    )])])),
                ),
                ("model_sesno", source_sesno),
            ]));
        }
    }
    Ok(())
}

/// 一个 BRAN 的隐式管身整段清空。旧发布事务在插新段之前发的就是这一条。
///
/// **关系行与它的盒 / 变换要一起删**：管身的 `aabb` / `trans` 按**身份**做键
/// （`geometry_record_id` = `GeometryId::ImpliedTube` 的 SHA-256，不是内容摘要），
/// 而插入一律是 `INSERT IGNORE`。只删关系行的话，同一条槽位下一轮重新插出来的关系
/// 仍指向那条**没被覆盖的旧**变换——槽位还在，几何却永远停在第一次发布的那个值。
///
/// 这一条以前指望 [`render_slice_delete`] 顺着行上的指针去删，但那条整片删是
/// `SELECT … FROM tubi_relate WHERE anc CONTAINSANY …`，而**它排在本重置之后**：
/// 关系行已经被这里删光，整片删读到的是空集，三句 `DELETE $slice_tubes.map(…)`
/// 删的都是空数组。所以重置自己把指针捞出来删，不依赖语句顺序。
pub fn render_tube_branch_resets(branches: &[RefNo]) -> String {
    let mut statements = String::new();
    let unique = branches
        .iter()
        .map(|branch| (branch.word0, branch.word1))
        .collect::<BTreeSet<_>>();
    for (word0, word1) in unique {
        append_tube_branch_reset(&mut statements, RefNo::new(word0, word1));
    }
    statements
}

fn append_tube_branch_reset(statements: &mut String, branch: RefNo) {
    let key = format!("{}_{}", branch.word0, branch.word1);
    // 冷读已经证明 `WHERE in = pe:⟨…⟩` 走 `idx_tubi_relate_in`
    // （`durable_tube_rows_are_planned_through_the_in_index`）。图遍历 `pe:⟨…⟩->tubi_relate`
    // 只看见 `INSERT RELATION` 登记成边的行；普通 `INSERT` 写下的历史行 `in` 只是字段，
    // 边索引够不着，后面的 `INSERT RELATION IGNORE` 会把旧槽位（旧 mesh、旧变换指针）留在库里。
    // 与 [`append_geometry_removal`] 同一纪律：先 `SELECT` 出 id（吃索引，也含非边行），再按 id 点删。
    // 指针那一笔仍要 `aabb != NONE AND world_trans != NONE`，否则 `DELETE` 见到 NONE 整笔事务失败。
    // 关系行本身按 id 全删，不再靠图遍历。
    statements.push_str(&format!(
        "LET $tube_reset_{key} = SELECT aabb, world_trans FROM tubi_relate \
         WHERE in = pe:⟨{key}⟩ AND aabb != NONE AND world_trans != NONE;\n\
         DELETE $tube_reset_{key}.map(|$row| $row.aabb);\n\
         DELETE $tube_reset_{key}.map(|$row| $row.world_trans);\n\
         DELETE (SELECT VALUE id FROM tubi_relate WHERE in = pe:⟨{key}⟩);\n"
    ));
}

/// 本轮要插的管身，按**身份**先把同 id 的盒与变换删一遍（`aabb:⟨id⟩` / `trans:⟨id⟩`，
/// id 就是它的记录 id）。
///
/// 分支重置只删得到**当前关系行还指着的**那些盒 / 变换。此前只删关系行的版本留下过一批
/// 没人指着的孤儿——身份消失过一轮（缝退化成 0、成员被删）、之后又建回来的那种；重置
/// 沿指针捞不到它们，`INSERT IGNORE` 撞上同 id 新几何就整行落空，而管身的身份键在几何变了
/// 之后也**不变**（e3d-model 故意如此，键的局部性）。所以「这条身份马上要插」就是
/// 「库里同 id 的旧行必须先走」的充分条件；不存在的 id `DELETE` 是空操作。
///
/// 只管管身：元素行的盒 / 变换与 `inst_relate` 同键，整片删 / 按 id 删都顺手带走。
/// 这一句进 prelude（第一笔），`render_records` 的 `Initial` 形态照旧只插不删。
fn render_tube_identity_sweep(records: &[ProjectedGeometry]) -> anyhow::Result<String> {
    let ids = records
        .iter()
        .filter(|record| record.tube.is_some())
        .map(|record| bracketed_id(record.record_id.as_str()))
        .collect::<anyhow::Result<BTreeSet<_>>>()?;
    if ids.is_empty() {
        return Ok(String::new());
    }
    let mut statements = String::new();
    for table in ["aabb", "trans"] {
        let refs = ids
            .iter()
            .map(|id| format!("{table}:⟨{id}⟩"))
            .collect::<Vec<_>>()
            .join(",");
        statements.push_str(&format!(
            "LET $tube_sweep_{table} = [{refs}];\nDELETE $tube_sweep_{table};\n"
        ));
    }
    Ok(statements)
}

/// 从库里删掉这些记录 id 的全部表示。
pub fn render_removals(record_ids: &[String]) -> String {
    let mut statements = String::new();
    for record_id in record_ids {
        append_geometry_removal(&mut statements, record_id);
    }
    statements
}

/// 删掉一条记录在库里的**全部表示**：两种形状（烘焙 / 共享图元）的行一起删，因为一次
/// 重投影可能把同一个元素从一种换成另一种。
///
/// `inst_geo` 与共享本地盒不在其中——它们按 mesh 做键、内容寻址，别的元素可能正指着
/// 同一份，留给可达性 GC。管身的 `tubi_relate` 也不在：那是按分支整段重置的
/// （[`render_tube_branch_resets`]）。
fn append_geometry_removal(statements: &mut String, id: &str) {
    let id = sql_string(id);
    // The deployed engine scans DELETE ... WHERE even with an equality index.
    // SELECT resolves the indexed IDs first and also includes historical rows
    // inserted without RELATION, which graph traversal alone would miss.
    statements.push_str(&format!(
        "DELETE (SELECT VALUE id FROM geo_relate WHERE in=type::thing('inst_info',{id}));\n\
         DELETE type::thing('inst_info',{id});\n\
         DELETE type::thing('inst_relate',{id});\n\
         DELETE type::thing('aabb',{id});\n\
         DELETE type::thing('trans',{id});\n"
    ));
}

fn append_geometry_removals(statements: &mut String, ids: &[&str]) {
    if ids.len() <= 1 {
        if let Some(id) = ids.first() {
            append_geometry_removal(statements, id);
        }
        return;
    }
    for table in ["inst_info", "inst_relate", "aabb", "trans"] {
        let refs = ids
            .iter()
            .map(|id| format!("type::thing('{table}',{})", sql_string(id)))
            .collect::<Vec<_>>()
            .join(",");
        statements.push_str(&format!("LET $delete_{table}_ids = [{refs}];\n"));
        if table == "inst_info" {
            statements.push_str(
                "DELETE (SELECT VALUE id FROM geo_relate WHERE in IN $delete_inst_info_ids);\n",
            );
        }
        statements.push_str(&format!("DELETE $delete_{table}_ids;\n"));
    }
}

/// `route_ordinal` 只在同一对 `(from, to)` 里唯一，无关的两段常常都带 0；而旧关系 id 是
/// 分支全局的，所以每段各发一个槽位。
fn next_tube_relation_slot(slots: &mut BTreeMap<(u32, u32), usize>, source_refno: RefNo) -> usize {
    let next = slots
        .entry((source_refno.word0, source_refno.word1))
        .or_default();
    let current = *next;
    *next += 1;
    current
}

// 逐根回执（`gen_root` 行上的 status / publication / revision / 目标那一组列，与它旁边那张
// 目录依赖表）随 `gen_root` 表退役（ADR-079）：库里模型面唯一的持久事实是
// `dbnum_watermark.model_sesno`（任务收尾一笔盖）；「这根这一版成了」在提交之后记进进程内账本
// （[`record_root_generated`] → `model_root_ledger`）。「同一根不许被两个源会话混着发布」由同一
// dbnum 只有本任务一个写者（ADR-071 D5）与 `generation_root_lock` 守着，没有对手。

pub fn publication_transaction(statements: &str) -> String {
    format!("BEGIN TRANSACTION;\n{statements}COMMIT TRANSACTION;\n")
}

/// 一次性清掉旧 `direct_*` 命名空间（2026-09-04 去前缀之前写下的那批行）。
///
/// 新 id 不再带前缀，所以逐条删除的语句**够不着旧行**：`inst_relate` 会被同 id UPSERT 盖掉，
/// 但它原先指向的 `inst_info:direct_<id>` / `aabb:direct_world_<id>` / `trans:direct_world_<id>`
/// 会变成没人引用的悬空行。切换之后对每个库跑一次这条即可；模型本来就是从文件重生成的，
/// 删干净不丢东西。共享网格 `inst_geo` 与盘上的 `.mesh` 不在其中——它们从来就没带过前缀，
/// 也是内容寻址的。
pub fn render_legacy_prefix_cleanup() -> String {
    let mut statements = String::new();
    statements.push_str(
        "DELETE geo_relate WHERE type::is::string(record::id(in)) \
         AND string::starts_with(<string>record::id(in), 'direct_');\n",
    );
    for table in ["inst_info", "trans"] {
        statements.push_str(&format!(
            "DELETE {table} WHERE type::is::string(record::id(id)) \
             AND string::starts_with(<string>record::id(id), 'direct_');\n"
        ));
    }
    // `aabb` 单列一条：旧共享本地盒（`aabb:direct_shared_<mesh>`）还被活着的 `inst_geo` 行
    // 指着，而 `inst_geo` 按 N2 只增不删——新一轮生成铸的是新 mesh id，旧那几行永远留在库里，
    // 它们的本地盒也就得跟着留。AMS 7997 现场是 22 个。
    statements.push_str(
        "LET $shared_boxes = (SELECT VALUE aabb FROM inst_geo WHERE aabb != NONE);\n\
         DELETE aabb WHERE type::is::string(record::id(id)) \
         AND string::starts_with(<string>record::id(id), 'direct_') \
         AND id NOTINSIDE $shared_boxes;\n",
    );
    statements
}

/// 「这个库已经扫过旧前缀了」的标记行。与 `dbnum_state` 的播种标记同表不同行。
const LEGACY_SWEEP_MARKER: &str = "queue_control:model_legacy_prefix_sweep";

/// 还指着旧命名空间的**活引用**：`(表, 字段)`。旧行只有在这五处一个不剩时才叫悬空。
///
/// 名单里**没有**另外两处指进旧命名空间的链接，各有理由，都是 2026-09-04 真库跑完之后核出来的：
///
/// - `geo_relate.in`：`in` 指着旧 `inst_info` 的那些 `geo_relate` 行**自己就是旧行**，
///   [`render_legacy_prefix_cleanup`] 第一条语句删的就是它们。把它们算成「活引用」，
///   守卫就永远拦住自己（7997 现场 7,908 行）。
/// - `inst_geo.aabb`：旧共享本地盒确实还被活着的 `inst_geo` 行指着，但 `inst_geo` 按 N2 只增
///   不删，这一条永远为真。处置不是拦住整次清扫，而是**把那几个盒子从删除里排除掉**——
///   见 [`render_legacy_prefix_cleanup`]。
const LEGACY_PREFIX_REFERENCES: [(&str, &str); 5] = [
    ("inst_relate", "out"),
    ("inst_relate", "aabb"),
    ("inst_relate", "world_trans"),
    ("tubi_relate", "aabb"),
    ("tubi_relate", "world_trans"),
];

/// [`render_legacy_prefix_cleanup`] 的自带守卫形态：**每个库一次，且只在旧命名空间真的
/// 悬空之后**。
///
/// 两道守卫，缺一不可：
///
/// 1. **标记行**。「一次」的作用域是**库**不是进程：进程里记一个 `OnceCell`，换个进程连同
///    一个库又要全表扫一遍。扫描与盖标记在同一条事务里，扫到一半崩掉就两样都不算数。
/// 2. **没有活引用**。这一条是 2026-09-04 在真库上撞出来的，不是防御性代码：切换之前写下的
///    `inst_relate` 行**用的就是不带前缀的 id**（`direct_` 只戴在 `inst_info` / `aabb` /
///    `trans` 上），所以它们还活着，而且 `out` / `aabb` / `world_trans` 三个指针一直指着旧
///    命名空间。AMS 7997 现场：22,040 行 `inst_relate` 全部指着 `aabb:direct_world_*`。那时候
///    扫，等于把整库的包围盒与世界变换连根删掉。
///
/// 旧行是**重生成一根、悬空一根**的，所以「悬空」只有整库口径才判得准。判据是
/// [`LEGACY_PREFIX_REFERENCES`] 五处引用一个不剩；判不准就不扫，下次再看——失败方向朝着
/// 「多留一批只占空间的死行」，不是「删掉还有人指着的行」。
///
/// 调用点因此挂在 [`persist_dbnum`] 的**收尾**，不在单根落库上：整库重写完那一刻才是旧命名
/// 空间真正悬空的那一刻，而单根落库顺手扫会把这一轮没轮到的根的指针一起带走。
fn render_legacy_prefix_sweep_once() -> String {
    let probes = LEGACY_PREFIX_REFERENCES
        .iter()
        .map(|(table, field)| {
            format!(
                "(SELECT VALUE id FROM {table} WHERE {field} != NONE \
                 AND type::is::string(record::id({field})) \
                 AND string::starts_with(<string>record::id({field}), 'direct_') LIMIT 1)"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "LET $legacy_live = array::len(array::flatten([{probes}]));\n\
         IF ({LEGACY_SWEEP_MARKER}.done ?: false) != true AND $legacy_live == 0 {{ {}\
         UPSERT {LEGACY_SWEEP_MARKER} SET done=true, swept_at=time::now(); }};\n",
        render_legacy_prefix_cleanup()
    )
}

fn refno_key(refno: RefNo) -> String {
    format!("{}_{}", refno.word0, refno.word1)
}

fn sql_value(value: &Value) -> String {
    serde_json::to_string(value).expect("JSON value")
}

/// 一个 SurrealQL 字符串字面量，外层单引号一并补上。
///
/// **数据里来的文本一律走这里**，不许再写 `'{value}'`。`noun` 是从 PDMS 读出来的四字母
/// 代码，`manifest_hash` / `dependency_digest` 是上游摘要——今天它们撞上引号的概率约等于
/// 零，但这是口径不是概率：拼 SQL 的地方只要留一处裸插值，下一个往行上加字段的人就会
/// 照着它抄。转义与 [`escape_surql_str`] 同一套（反斜杠、单引号）。
fn sql_string(text: &str) -> String {
    format!("'{}'", escape_surql_str(text))
}

/// `表:⟨…⟩` 那种记录 id 里的 id 段。这里**不转义而是拒绝**：`⟨⟩` 之间没有转义序列可用，
/// 唯一能做的就是不让不合法的东西进去。
///
/// 这些 id 全是机器铸的——`<word0>_<word1>`、64 位十六进制摘要、`e3d_baked_v2_<hex>`、
/// 十进制 u64——字母表就是 `[0-9A-Za-z_]`。真出现别的字符，说明上游铸 id 的地方变了；
/// 那时早失败远好过写出一条能被从中间拆开的语句。
fn bracketed_id(id: &str) -> anyhow::Result<&str> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        anyhow::bail!("记录 id `{id}` 超出 `⟨⟩` 能安全承载的字母表（只允许字母、数字与下划线）");
    }
    Ok(id)
}


#[cfg(test)]
mod tests;
