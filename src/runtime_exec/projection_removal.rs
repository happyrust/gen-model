//! 投影删除的入口（`.planning/2026-11-08-projection-store-root-only`）。按子树删走 [`remove_subtree`]：
//! 「只写内存」与读透删请求的子树、墓碑进 spool 或不留；摄入形态按覆盖请求的生成根整根删、墓碑
//! 直接写库。整库清理（`fast_delete`）的投影那一半走 [`clear_dbnum`]。
//! [`remove_subtree`] 的锁序在这里定死：先对覆盖范围的生成根逐个 try-lock（排序去重；被占回「正在后台
//! 生成」、一行不删），再按库号升序拿生成锁、发布独占锁，拿齐之后才结算受影响的根、落墓碑、发删除。
//! [`clear_dbnum`] 不拿锁：整库清理各入口的锁序与「收键 → 删库行 → 删几何」都在 `fast_delete` 里。

use aios_core::RefnoEnum;
use e3d_io::RefNo;
use tokio::sync::OwnedMutexGuard;

use crate::model_domain::generation_root::refno_to_e3d;
use super::batch_types::try_generation_root;
use crate::model::memory_store::{
    ModelMemoryStore, ProjectedGeometry, ProjectionCommit, ProjectionScope, RemovalAuthority,
    packed_refno,
};

/// 删掉的投影要不要、往哪里留墓碑。留的都是同一份正文（`render_spooled_scope_deletion`，每个子树根一笔事务）；
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TombstoneSink {
    /// 进 mirror spool，由 durable 镜像那条线落到库里（读透形态的持久面）。
    Spool,
    /// 直接写进权威库（摄入形态）。
    Database,
    /// 没有持久面（「只写内存」的库）。
    None,
}

#[derive(Debug, Clone)]
pub(crate) struct RemovalRequest {
    /// 删这几个节点的子树，投影记录按祖先链取：投影两路是请求节点，摄入形态是覆盖请求的生成根。
    pub subtrees: Vec<RefnoEnum>,
    /// 覆盖这片范围的生成根（`to_pdms_str` 形态）；为空就对 `subtrees` 自己拿根锁。
    pub lock_roots: Vec<String>,
    pub tombstone: TombstoneSink,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RemovalReport {
    pub removed_records: usize,
    /// 整根落在删除范围里的根：退役，回执、记录、点集、包围盒、提交序号一起摘。
    pub retired_roots: Vec<RefNo>,
    /// 删除范围头上、与被删记录共有记录的根：只少了一部分，回执作废，等下一次整根重新发布。
    pub invalidated_roots: Vec<RefNo>,
}

/// 删完的结算，连同删除时拿的锁：这个值活着，根锁与生成锁就都还攥着。摄入形态要在同一把锁下删完
/// `inst_relate`、摘完账本再放——中途放锁，同根的新一次生成刚写下的行与账本会被这些收尾删掉；投影两路拿到就放。
#[derive(Debug)]
pub(crate) struct Removal {
    pub report: RemovalReport,
    _generation_guards: Vec<OwnedMutexGuard<()>>,
    _root_guards: Vec<OwnedMutexGuard<()>>,
}

/// 删掉 `subtrees` 子树下已发布的产物：记录按祖先链取、隐式管身所在的分支一并重置；整根落在里面的根退役，
pub(crate) async fn remove_subtree(request: RemovalRequest) -> anyhow::Result<Removal> {
    let mut lock_roots = request.lock_roots;
    if lock_roots.is_empty() {
        lock_roots.extend(request.subtrees.iter().map(RefnoEnum::to_pdms_str));
    }
    lock_roots.sort_unstable();
    lock_roots.dedup();
    let locks_probe = crate::bench_probe::stage("remove.root_locks");
    let root_guards = lock_roots
        .iter()
        .map(|root| try_generation_root(root))
        .collect::<Result<Vec<_>, _>>()?;
    drop(locks_probe);

    let mut nodes = request
        .subtrees
        .into_iter()
        .map(refno_to_e3d)
        .collect::<Vec<_>>();
    nodes.sort_unstable_by_key(|node| packed_refno(*node));
    nodes.dedup();
    let mut dbnums = nodes.iter().map(|node| node.dbno()).collect::<Vec<_>>();
    dbnums.sort_unstable();
    dbnums.dedup();
    let mut generation_guards = Vec::with_capacity(dbnums.len());
    let generation_probe = crate::bench_probe::stage("remove.db_generation_lock");
    for &dbnum in &dbnums {
        generation_guards
            .push(crate::model::service::lock_db_generation(dbnum).await);
    }
    drop(generation_probe);

    let store = ModelMemoryStore::global();
    // 旧写先落完再删；排在墓碑后面的写入只能读到退役后的投影。
    // write-behind 不拿根锁和生成锁，空间串行锁在发布锁之后拿。
    let mut publication_guards = Vec::with_capacity(dbnums.len());
    for dbnum in dbnums {
        publication_guards.push(store.publication_lock(dbnum).write_owned().await);
    }
    let scope = ProjectionScope::Current;
    let closure_probe = crate::bench_probe::stage("remove.subtree_closure");
    let closure = store.subtree_closure(scope, &nodes);
    drop(closure_probe);
    let mut affected_roots = closure.removed_roots.clone();
    affected_roots.extend(closure.outer_roots.iter().copied());
    crate::bench_probe::note(|| {
        format!(
            "remove_subtree nodes={} records={} removed_roots={} outer_roots={}",
            nodes.len(),
            closure.records.len(),
            closure.removed_roots.len(),
            closure.outer_roots.len()
        )
    });
    let tombstone_probe = crate::bench_probe::stage("remove.tombstone");
    match request.tombstone {
        TombstoneSink::Spool => {
            for node in &nodes {
                let records = records_under(&closure.records, *node).collect::<Vec<_>>();
                persist_spooled_tombstone(store, *node, &records, &affected_roots)?;
            }
        }
        TombstoneSink::Database => {
            write_database_tombstone(&nodes, &closure.records, &affected_roots).await?;
        }
        TombstoneSink::None => {}
    }
    drop(tombstone_probe);

    let commit = ProjectionCommit {
        tube_branch_resets: tube_branches(closure.records.iter()),
        removals: closure
            .records
            .iter()
            .map(|record| record.record_id.clone())
            .collect(),
        ..Default::default()
    };
    // 投影里本来就没有这片就不发：写后台停收之后连空提交也回绝。
    let publish_probe = crate::bench_probe::stage("remove.publish");
    if !commit.is_empty() {
        crate::model::write_behind::publish(vec![commit])?;
    }
    drop(publish_probe);
    let retire_probe = crate::bench_probe::stage("remove.retire_roots");
    store.retire_roots(
        &RemovalAuthority::issue(),
        scope,
        &closure.removed_roots,
        &closure.outer_roots,
    );
    drop(retire_probe);
    Ok(Removal {
        report: RemovalReport {
            removed_records: closure.records.len(),
            retired_roots: closure.removed_roots,
            invalidated_roots: closure.outer_roots,
        },
        _generation_guards: generation_guards,
        _root_guards: root_guards,
    })
}


/// 不删子树：成员已经由新根发布，仅清旧身份独占的线框、点集及回执。
pub(crate) async fn retire_transferred_roots(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
    transfers: &crate::model_domain::model_update_plan::RootTransfers,
    acked: &[RefNo],
) -> anyhow::Result<()> {
    if transfers.moved.is_empty() {
        return Ok(());
    }
    let acknowledged: std::collections::BTreeSet<_> = acked.iter().copied()
        .map(crate::model_domain::generation_root::refno_from_e3d).collect();
    let mut roots = Vec::new();
    for (&old, &new) in &transfers.moved {
        anyhow::ensure!(
            aios_e3d_record::refno_route::refno_dbnum(old.refno()) == Some(dbnum)
                && aios_e3d_record::refno_route::refno_dbnum(new.refno()) == Some(dbnum)
                && old != new && acknowledged.contains(&new),
            "新归属根未确认：{old:?} -> {new:?}"
        );
        roots.push(crate::model_domain::generation_root::refno_to_e3d(old));
    }
    let mut lock_names: Vec<_> = transfers.moved.iter()
        .flat_map(|(old,new)| [old.to_pdms_str(), new.to_pdms_str()]).collect();
    lock_names.sort_unstable();
    lock_names.dedup();
    let _guards = lock_names.iter()
        .map(|name| try_generation_root(name))
        .collect::<Result<Vec<_>, _>>()?;
    let _generation = crate::model::service::lock_db_generation(dbnum).await;
    let store = ModelMemoryStore::global();
    let _publication = store.publication_lock(dbnum).write_owned().await;
    for slice in roots.chunks(64) {
        let points = crate::model::ptset_rows::render_roots_clear(slice);
        let lines = crate::model::line_rows::render_roots_clear(slice);
        db.query(format!("BEGIN TRANSACTION;\n{points}{lines}COMMIT TRANSACTION;"))
            .await?.check()?;
        for root in slice {
            store.forget_retired_root(ProjectionScope::Current, *root);
        }
    }
    Ok(())
}

/// 整库清理的投影那一半：`spool_tombstones`（读透形态）时先把这个库在投影里的每个根渲成 spool 墓碑，
pub(crate) fn clear_dbnum(dbnum: u32, spool_tombstones: bool) -> anyhow::Result<()> {
    let store = ModelMemoryStore::global();
    if spool_tombstones {
        spool_dbnum_tombstones(store, dbnum)?;
    }
    store.clear_dbnum(&RemovalAuthority::issue(), dbnum);
    Ok(())
}

/// `node` 子树下的那几条：几个子树根各落各的墓碑。
fn records_under(
    records: &[ProjectedGeometry],
    node: RefNo,
) -> impl Iterator<Item = &ProjectedGeometry> {
    let packed = packed_refno(node);
    records
        .iter()
        .filter(move |record| record.ancestors.contains(&packed))
}

/// 隐式管身所在的分支（容器 BRAN）：整段重置，与按 id 摘记录一起发。
fn tube_branches<'a>(records: impl Iterator<Item = &'a ProjectedGeometry>) -> Vec<RefNo> {
    records
        .filter(|record| record.tube.is_some())
        .map(|record| record.source_refno)
        .collect()
}

fn persist_spooled_tombstone(
    store: &ModelMemoryStore,
    node: RefNo,
    records: &[&ProjectedGeometry],
    affected_roots: &[RefNo],
) -> anyhow::Result<()> {
    let option = aios_core::get_db_option();
    let mut sessions = records
        .iter()
        .map(|record| (record.dbnum, record.source_sesno))
        .collect::<Vec<_>>();
    sessions.extend(affected_roots.iter().filter_map(|affected| {
        store
            .receipt(ProjectionScope::Current, *affected)
            .map(|receipt| (affected.dbno(), receipt.source_sesno))
    }));
    if sessions.is_empty() {
        sessions.extend(
            crate::e3d_direct::mdb_memory_store::get(&option.project_name, &option.mdb_name)
                .into_iter()
                .flat_map(|snapshot| snapshot.session_fingerprint())
                .map(|(dbnum, _, sesno)| (dbnum, sesno)),
        );
    }
    sessions.sort_unstable();
    sessions.dedup();
    let source_sesno_epoch = sessions
        .iter()
        .map(|(_, sesno)| u64::from(*sesno))
        .max()
        .unwrap_or_default();
    let epoch = crate::e3d_direct::mdb_memory_store::get(&option.project_name, &option.mdb_name)
        .map(|snapshot| snapshot.epoch())
        .unwrap_or(source_sesno_epoch);
    let transaction = crate::model::db_adapter::render_spooled_scope_deletion(
        node,
        affected_roots,
        &tube_branches(records.iter().copied()),
    );
    crate::e3d_direct::mirror_spool::MirrorSpool::for_process(
        &option.surreal_ns,
        &option.project_name,
        &option.mdb_name,
    )?
    .persist(
        epoch,
        sessions,
        format!("model-tombstone:{node}"),
        vec![transaction],
    )?;
    Ok(())
}

/// 摄入形态的墓碑：与 spool 同一份正文，一个子树根一笔事务，直接写进权威库。整个入口只有这里碰权威库。
async fn write_database_tombstone(
    nodes: &[RefNo],
    records: &[ProjectedGeometry],
    affected_roots: &[RefNo],
) -> anyhow::Result<()> {
    if nodes.len() >= TOMBSTONE_LANES_AT
        && let Some(lanes) = crate::store_ops::model_write_lanes::lanes().await
    {
        // 节点自己的祖先链，分层用（[`tombstone_levels`]）。读不到就只凭投影里的记录分层：分层只是排次序，
        let chains_probe = crate::bench_probe::span("remove.tombstone.chains");
        let chains = node_ancestor_chains(crate::runtime_exec::delete_helper::ReadVia::Durable, nodes)
            .await
            .unwrap_or_else(|error| {
                log::debug!("[模型墓碑] 节点的祖先链没读到，只凭投影里的记录分层: {error:#}");
                Vec::new()
            });
        drop(chains_probe);
        let landed =
            write_tombstones_bracketed(nodes, records, &chains, affected_roots, |statements| {
                lanes.run_all(statements, "model tombstone")
            })
            .await;
        match landed {
            Ok(()) => return Ok(()),
            Err(error) => {
                crate::store_ops::model_write_lanes::retire(&lanes, &error);
                log::warn!("[模型墓碑] 写道上没落完，改在共享连接上逐根写: {error:#}");
            }
        }
    }
    let started = std::time::Instant::now();
    for (done, node) in nodes.iter().enumerate() {
        let render_probe = crate::bench_probe::span("remove.tombstone.render");
        let tombstone = crate::model::db_adapter::render_spooled_scope_deletion(
            *node,
            affected_roots,
            &tube_branches(records_under(records, *node)),
        );
        drop(render_probe);
        let query_probe = crate::bench_probe::span("remove.tombstone.query");
        aios_core::SUL_DB.query(tombstone).await?.check()?;
        drop(query_probe);
        // 每 50 笔报一次进度：卡住时看得出跑到第几个根。
        if (done + 1) % 50 == 0 {
            crate::bench_probe::note(|| {
                format!(
                    "tombstone progress {}/{} elapsed_ms={}",
                    done + 1,
                    nodes.len(),
                    started.elapsed().as_millis()
                )
            });
        }
    }
    Ok(())
}

/// 一次要落的墓碑到这个数才走写道。增量窗口的删除清理一次只有一两个根，照旧逐根写：那条路不值得为省几毫秒
const TOMBSTONE_LANES_AT: usize = 8;

/// 写道上落墓碑时一片最多多少个根。同层合并小根后每笔事务约 8–16 个根，128 根约 8–16 笔（1–2 轮），
const TOMBSTONE_SLICE_ROOTS: usize = 128;

/// 热路径（投影里能看到每个根下的记录数）：单个小根事务最多合几个根、最多覆盖多少条投影记录。
const TOMBSTONE_TX_ROOTS: usize = 16;
/// 冷启动（投影里尚无记录）：保守合批上限，避免把未知大根挤进同一笔大事务。
const TOMBSTONE_COLD_TX_ROOTS: usize = 8;
/// 超过该记录数的重根单独成笔并发，避免拖累同批小根或形成长尾。
const TOMBSTONE_BIG_ROOT_RECORDS: usize = 150;
const TOMBSTONE_TX_MAX_RECORDS: usize = 200;

/// 一片一片并发落墓碑（ADR-111）：片内每个根一笔事务，由 `run_slice` 分到各条写道上同时跑。
/// **事务里不带空间版本号递增**。每笔都带，几笔同时在飞就必然撞在 `spatial_epoch:current` 那一行上
async fn write_tombstones_bracketed<F, Fut>(
    nodes: &[RefNo],
    records: &[ProjectedGeometry],
    node_chains: &[Vec<i64>],
    affected_roots: &[RefNo],
    run_slice: F,
) -> anyhow::Result<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    // 分层的依据有两份：投影里这批记录的祖先链，和库里读来的节点自己的祖先链（`node_chains`）。
    let mut levels = tombstone_levels(
        nodes,
        records
            .iter()
            .map(|record| record.ancestors.as_slice())
            .chain(node_chains.iter().map(Vec::as_slice)),
    );
    let tubes = tube_branches_by_node(
        nodes,
        records
            .iter()
            .filter(|record| record.tube.is_some())
            .map(|record| (record.ancestors.as_slice(), record.source_refno)),
    );
    let has_projection_counts = !records.is_empty();
    let record_counts = if has_projection_counts {
        let node_set: std::collections::HashSet<i64> =
            nodes.iter().map(|node| packed_refno(*node)).collect();
        let mut counts = std::collections::HashMap::<i64, usize>::with_capacity(nodes.len());
        for record in records {
            for &anc in &record.ancestors {
                if node_set.contains(&anc) {
                    *counts.entry(anc).or_default() += 1;
                }
            }
        }
        // LPT：同层按投影记录数降序排，避免多个重根扎堆在末尾切片拖长尾。
        for level in &mut levels {
            level.sort_by(|a, b| {
                let ca = counts.get(&packed_refno(*a)).copied().unwrap_or(0);
                let cb = counts.get(&packed_refno(*b)).copied().unwrap_or(0);
                cb.cmp(&ca)
            });
        }
        counts
    } else {
        std::collections::HashMap::new()
    };
    write_tombstone_levels(
        &levels,
        &tubes,
        &record_counts,
        has_projection_counts,
        affected_roots,
        run_slice,
    )
    .await
}

/// 按片内根大小打包成写事务批次：冷启动均分小批；有投影记录数时 LPT 降序、重根独跑、小根装箱合批。
fn pack_tombstone_tx_batches(
    slice: &[RefNo],
    record_counts: &std::collections::HashMap<i64, usize>,
    has_projection_counts: bool,
) -> Vec<Vec<RefNo>> {
    if slice.is_empty() {
        return Vec::new();
    }
    if !has_projection_counts {
        return slice
            .chunks(TOMBSTONE_COLD_TX_ROOTS)
            .map(|chunk| chunk.to_vec())
            .collect();
    }
    let mut ordered = slice.to_vec();
    ordered.sort_by(|a, b| {
        let ca = record_counts.get(&packed_refno(*a)).copied().unwrap_or(0);
        let cb = record_counts.get(&packed_refno(*b)).copied().unwrap_or(0);
        cb.cmp(&ca)
    });
    let mut batches = Vec::new();
    let mut cur = Vec::with_capacity(TOMBSTONE_TX_ROOTS);
    let mut cur_records = 0usize;
    for node in ordered {
        let count = record_counts.get(&packed_refno(node)).copied().unwrap_or(0);
        if count >= TOMBSTONE_BIG_ROOT_RECORDS {
            batches.push(vec![node]);
            continue;
        }
        if !cur.is_empty()
            && (cur.len() >= TOMBSTONE_TX_ROOTS || cur_records + count > TOMBSTONE_TX_MAX_RECORDS)
        {
            batches.push(std::mem::take(&mut cur));
            cur_records = 0;
        }
        cur.push(node);
        cur_records += count;
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

/// [`write_tombstones_bracketed`] 的本体：一层一层落，层内 [`TOMBSTONE_SLICE_ROOTS`] 个节点一片，片不跨层。
async fn write_tombstone_levels<F, Fut>(
    levels: &[Vec<RefNo>],
    tubes: &std::collections::HashMap<i64, Vec<RefNo>>,
    record_counts: &std::collections::HashMap<i64, usize>,
    has_projection_counts: bool,
    affected_roots: &[RefNo],
    run_slice: F,
) -> anyhow::Result<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let bump = crate::spatial::aabb_tree::render_spatial_epoch_bump();
    let started = std::time::Instant::now();
    let total = levels.iter().map(Vec::len).sum::<usize>();
    let mut done = 0;
    for level in levels {
        for slice in level.chunks(TOMBSTONE_SLICE_ROOTS) {
            // 锁序：根锁 → 库级生成锁（`remove_subtree` 里已经拿了）→ 空间串行锁，
            // 与随后清房间归属（`delete_helper::delete_room_membership`）取这把锁的位置同序。
            let _serial = crate::spatial::state::lock_spatial_serial().await;
            let _probe = crate::bench_probe::span("remove.tombstone.slice");
            run_slice(vec![bump.clone()]).await?;
            let tx_batches = pack_tombstone_tx_batches(slice, record_counts, has_projection_counts);
            let tombstones = tx_batches
                .into_iter()
                .map(|batch_roots| {
                    let mut batch_tubes = Vec::new();
                    let mut seen_tubes = std::collections::HashSet::new();
                    for node in &batch_roots {
                        if let Some(list) = tubes.get(&packed_refno(*node)) {
                            for &branch in list {
                                if seen_tubes.insert(branch) {
                                    batch_tubes.push(branch);
                                }
                            }
                        }
                    }
                    crate::model::db_adapter::render_bracketed_roots_deletion(
                        &batch_roots,
                        affected_roots,
                        &batch_tubes,
                    )
                })
                .collect::<Vec<_>>();
            let landed = run_slice(tombstones).await;
            let closed = run_slice(vec![bump.clone()]).await;
            landed?;
            closed?;
            done += slice.len();
            // 每片报一次进度：卡住时看得出跑到第几个根。
            crate::bench_probe::note(|| {
                format!(
                    "tombstone progress {done}/{total} elapsed_ms={}",
                    started.elapsed().as_millis()
                )
            });
        }
    }
    Ok(())
}

/// 往上读属主时一句问几个节点。
const OWNER_QUERY_NODES: usize = 256;

/// 属主链最多往上读几层。真实的层级是十层上下，读到这个数还没到顶就当链坏了，不再往上。
const OWNER_CHAIN_MAX_DEPTH: usize = 64;

#[derive(serde::Deserialize)]
struct OwnerRow {
    id: surrealdb::sql::Thing,
    #[serde(default)]
    owner: Option<surrealdb::sql::Thing>,
}

/// `pe` 记录号的打包编号；不是合法的元素号（比如空哨兵 `pe:0_0`）回 `None`。
fn pe_packed(thing: surrealdb::sql::Thing) -> Option<i64> {
    let refno = RefnoEnum::from(thing);
    refno.is_valid().then(|| refno.refno().0 as i64)
}

/// 要落墓碑的节点各自的祖先链（「自身 → 顶层」的打包编号），按 `nodes` 的顺序。库里没有的节点，链上只有它自己。
/// 逐个节点调 `fn::anc_u64` 是每个节点十几次记录解引用，1849 个节点要 0.7 s（2026-12-01 实测）。
/// 进程刚起来、投影里还没有这片范围的记录时，[`tombstone_levels`] 只能靠它分层：7997 最大的 SITE 启动后
async fn node_ancestor_chains(
    via: crate::runtime_exec::delete_helper::ReadVia<'_>,
    nodes: &[RefNo],
) -> anyhow::Result<Vec<Vec<i64>>> {
    // 问过的节点 → 它的属主；`None` = 库里没有这一行，或者它没有属主。
    let mut owner_of = std::collections::HashMap::<i64, Option<i64>>::new();
    let mut frontier = Vec::new();
    for node in nodes {
        let packed = packed_refno(*node);
        if owner_of.insert(packed, None).is_none() {
            frontier.push(packed);
        }
    }
    for _ in 0..OWNER_CHAIN_MAX_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let statements = frontier
            .chunks(OWNER_QUERY_NODES)
            .map(|chunk| {
                let keys = chunk
                    .iter()
                    .map(|packed| format!("pe:{}_{}", packed >> 32, packed & 0xFFFF_FFFF))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("SELECT id, owner FROM [{keys}];")
            })
            .collect::<Vec<_>>();
        let mut next = Vec::new();
        crate::runtime_exec::delete_helper::read_in_order(via, statements, |_, response| {
            let mut response = response?.check()?;
            for row in response.take::<Vec<OwnerRow>>(0)? {
                let (Some(node), Some(owner)) = (pe_packed(row.id), row.owner.and_then(pe_packed))
                else {
                    continue;
                };
                if owner == node {
                    continue;
                }
                owner_of.insert(node, Some(owner));
                if let std::collections::hash_map::Entry::Vacant(unasked) = owner_of.entry(owner) {
                    unasked.insert(None);
                    next.push(owner);
                }
            }
            Ok(())
        })
        .await?;
        frontier = next;
    }
    Ok(nodes
        .iter()
        .map(|node| {
            let mut chain = vec![packed_refno(*node)];
            loop {
                let last = chain[chain.len() - 1];
                match owner_of.get(&last) {
                    Some(Some(owner))
                        if chain.len() < OWNER_CHAIN_MAX_DEPTH && !chain.contains(owner) =>
                    {
                        chain.push(*owner)
                    }
                    _ => break,
                }
            }
            chain
        })
        .collect())
}

/// 把要落墓碑的节点按「头上还有几个要落墓碑的节点」分层，里层在前；层内保持传进来的顺序。
/// 一笔墓碑按 `anc CONTAINS 节点` 删行，而 `anc` 是整条祖先链：节点 A 底下还有节点 B 时，A 的墓碑把 B 名下的行
/// 也删了。两笔同时在飞就撞在同一批行上，后提交的那笔退避 50 ms 重发，前一遍白删。7997 最大的 SITE 一次落
fn tombstone_levels<'a>(
    nodes: &[RefNo],
    chains: impl Iterator<Item = &'a [i64]>,
) -> Vec<Vec<RefNo>> {
    let index = nodes
        .iter()
        .enumerate()
        .map(|(at, node)| (packed_refno(*node), at))
        .collect::<std::collections::HashMap<_, _>>();
    let mut depth = vec![0usize; nodes.len()];
    for chain in chains {
        // 链是「自身 → 顶层」：从顶层往下数，先数到的节点在外。
        let mut above = 0;
        for packed in chain.iter().rev() {
            if let Some(&at) = index.get(packed) {
                depth[at] = depth[at].max(above);
                above += 1;
            }
        }
    }
    let deepest = depth.iter().copied().max().unwrap_or(0);
    let mut levels = vec![Vec::new(); deepest + 1];
    for (node, depth) in nodes.iter().zip(depth) {
        levels[depth].push(*node);
    }
    levels.retain(|level| !level.is_empty());
    levels.reverse();
    levels
}

/// 每个节点（按打包编号）底下隐式管身所在的分支，与逐个节点 `tube_branches(records_under(..))` 同一份、同一个次序。
fn tube_branches_by_node<'a>(
    nodes: &[RefNo],
    tubes: impl Iterator<Item = (&'a [i64], RefNo)>,
) -> std::collections::HashMap<i64, Vec<RefNo>> {
    let wanted = nodes
        .iter()
        .map(|node| packed_refno(*node))
        .collect::<std::collections::HashSet<_>>();
    let mut branches = std::collections::HashMap::<i64, Vec<RefNo>>::new();
    for (chain, branch) in tubes {
        for packed in chain {
            if wanted.contains(packed) {
                branches.entry(*packed).or_default().push(branch);
            }
        }
    }
    branches
}

/// 投影里属于 `dbnum` 的根：回执的模型目标是这个库，或名下有这个库的记录。
fn projected_roots_of_dbnum(store: &ModelMemoryStore, dbnum: u32) -> Vec<RefNo> {
    let scope = ProjectionScope::Current;
    store
        .roots(scope)
        .into_iter()
        .filter(|root| {
            store.receipt(scope, *root).is_some_and(|receipt| {
                receipt
                    .model_target
                    .as_ref()
                    .is_some_and(|target| target.design.dbnum == dbnum)
            }) || store
                .records_of_root(scope, *root)
                .iter()
                .any(|record| record.dbnum == dbnum)
        })
        .collect()
}

/// 读透形态整库清理的墓碑：这个库在投影里的每个根一笔，只带根下属于这个库的记录与它们的会话。
fn spool_dbnum_tombstones(store: &ModelMemoryStore, dbnum: u32) -> anyhow::Result<()> {
    let scope = ProjectionScope::Current;
    let roots = projected_roots_of_dbnum(store, dbnum);
    if roots.is_empty() {
        return Ok(());
    }
    let option = aios_core::get_db_option();
    let spool = crate::e3d_direct::mirror_spool::MirrorSpool::for_process(
        &option.surreal_ns,
        &option.project_name,
        &option.mdb_name,
    )?;
    for root in roots {
        let records = store
            .records_of_root(scope, root)
            .into_iter()
            .filter(|record| record.dbnum == dbnum)
            .collect::<Vec<_>>();
        let transaction = crate::model::db_adapter::render_spooled_scope_deletion(
            root,
            &[root],
            &tube_branches(records.iter()),
        );
        let sessions = records
            .iter()
            .map(|record| (record.dbnum, record.source_sesno))
            .collect::<Vec<_>>();
        let source_sesno_epoch = sessions
            .iter()
            .map(|(_, sesno)| u64::from(*sesno))
            .max()
            .unwrap_or_default();
        let epoch = crate::e3d_direct::mdb_memory_store::get(&option.project_name, &option.mdb_name)
            .map(|snapshot| snapshot.epoch())
            .unwrap_or(source_sesno_epoch);
        spool.persist(
            epoch,
            sessions,
            format!("model-tombstone-dbnum:{dbnum}:{root}"),
            vec![transaction],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn subtree_retirement_waits_for_ongoing_publication() {
        let root = RefNo::new(24380, 981321);
        let store = ModelMemoryStore::global();
        let lock = store.publication_lock(root.dbno());
        let writer = lock.read().await;
        let removal = remove_subtree(RemovalRequest {
            subtrees: vec![crate::model_domain::generation_root::refno_from_e3d(root)],
            lock_roots: vec![],
            tombstone: TombstoneSink::None,
        });
        tokio::pin!(removal);
        assert!(futures::poll!(&mut removal).is_pending());
        // 独占请求已入队，同库后来的发布也要等退役完成。
        assert!(lock.try_read().is_err());
        drop(writer);
        let removed = removal.await.unwrap();
        assert_eq!(removed.report.removed_records, 0);
        assert!(lock.try_read().is_ok());
    }

    async fn mem_db() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("projection_removal")
            .use_db("tombstone")
            .await
            .unwrap();
        db
    }

    #[tokio::test]
    async fn bracketed_tombstones_delete_every_named_root_and_bump_the_epoch_around_each_slice() {
        let db = mem_db().await;
        let roots = (1..=TOMBSTONE_SLICE_ROOTS as u32 + 3)
            .map(|index| RefNo::new(7997, index * 10))
            .collect::<Vec<_>>();
        let neighbour = RefNo::new(7997, 5);
        let mut setup = String::new();
        for root in roots.iter().chain([&neighbour]) {
            let packed = packed_refno(*root);
            for part in 1..=2 {
                let key = format!("r{}_{}_{part}", root.word0, root.word1);
                setup.push_str(&format!(
                    "CREATE inst_info:{key} SET model_sesno = 5;\n\
                     CREATE inst_relate:{key} SET in = pe:{key}, out = inst_info:{key}, \
                     anc = [{packed}], aabb_d = 1, world_trans_d = 1, model_sesno = 5;\n"
                ));
            }
        }
        db.query(setup).await.unwrap().check().unwrap();

        let lanes = [db.clone(), db.clone(), db.clone()];
        let slices = std::sync::atomic::AtomicUsize::new(0);
        write_tombstones_bracketed(&roots, &[], &[], &roots, |statements| {
            if statements[0].starts_with("BEGIN TRANSACTION;") {
                slices.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                assert!(
                    statements.iter().all(|sql| !sql.contains("spatial_epoch")),
                    "片内的事务不带递增，否则几笔同时在飞必然互撞"
                );
            } else {
                assert_eq!(statements.len(), 1, "递增单独一句");
                assert!(statements[0].contains("spatial_epoch:current"));
            }
            crate::store_ops::model_write_lanes::run_on(&lanes, statements, "tombstone test")
        })
        .await
        .unwrap();
        assert_eq!(slices.into_inner(), 2, "67 个根，64 根一片");

        let mut response = db
            .query(
                "RETURN array::len((SELECT VALUE id FROM inst_relate));\n\
                 RETURN array::len((SELECT VALUE id FROM inst_info));\n\
                 SELECT VALUE record::id(id) FROM inst_relate;\n\
                 SELECT VALUE `value` FROM ONLY spatial_epoch:current;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        for index in 0..2 {
            assert_eq!(response.take::<Option<i64>>(index).unwrap(), Some(2), "只剩邻根的两条（第 {index} 张表）");
        }
        let mut left = response.take::<Vec<String>>(2).unwrap();
        left.sort();
        assert_eq!(left, vec!["r7997_5_1".to_owned(), "r7997_5_2".to_owned()]);
        assert_eq!(response.take::<Option<i64>>(3).unwrap(), Some(4), "两片，每片前后各递增一次");
    }

    #[test]
    fn tombstone_nodes_are_levelled_by_how_many_other_nodes_sit_above_them() {
        let node = |index: u32| RefNo::new(7997, index);
        let packed = |index: u32| packed_refno(node(index));
        let nodes = [node(40), node(10), node(20), node(30), node(50), node(60)];
        let chains: Vec<Vec<i64>> = vec![
            vec![packed(1), packed(20), packed(10), packed(900)],
            vec![packed(2), packed(901), packed(30), packed(10), packed(900)],
            vec![packed(3), packed(40), packed(20), packed(10), packed(900)],
            vec![packed(4), packed(50)],
            vec![packed(10), packed(900)],
        ];
        let levels = tombstone_levels(&nodes, chains.iter().map(Vec::as_slice));
        assert_eq!(levels, vec![vec![node(40)], vec![node(20), node(30)], vec![node(10), node(50), node(60)],]);
        assert_eq!(tombstone_levels(&nodes, std::iter::empty::<&[i64]>()), vec![nodes.to_vec()]);
        assert!(tombstone_levels(&[], chains.iter().map(Vec::as_slice)).is_empty());
    }

    #[tokio::test]
    async fn node_chains_are_read_in_node_order_and_level_the_tombstones() {
        let db = mem_db().await;
        let node = |index: u32| RefNo::new(7997, index);
        let packed = |index: u32| packed_refno(node(index));
        db.query(
            "CREATE pe:7997_900 SET owner = pe:7997_901;\n\
             CREATE pe:7997_10 SET owner = pe:7997_900;\n\
             CREATE pe:7997_20 SET owner = pe:7997_10;\n\
             CREATE pe:7997_25 SET owner = pe:7997_20;\n\
             CREATE pe:7997_40 SET owner = pe:0_0;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let via = crate::runtime_exec::delete_helper::ReadVia::Connection(&db);
        let nodes = [node(25), node(10), node(30), node(40), node(20)];
        let chains = node_ancestor_chains(via, &nodes).await.unwrap();
        assert_eq!(
            chains,
            vec![
                vec![packed(25), packed(20), packed(10), packed(900), packed(901)],
                vec![packed(10), packed(900), packed(901)],
                vec![packed(30)],
                vec![packed(40)],
                vec![packed(20), packed(10), packed(900), packed(901)],
            ]
        );
        assert_eq!(
            tombstone_levels(&nodes, chains.iter().map(Vec::as_slice)),
            vec![vec![node(25)], vec![node(20)], vec![node(10), node(30), node(40)]]
        );
        let mut many = (0..OWNER_QUERY_NODES as u32 + 3)
            .map(|index| node(1000 + index))
            .collect::<Vec<_>>();
        many.push(node(20));
        let chains = node_ancestor_chains(via, &many).await.unwrap();
        assert_eq!(chains.len(), many.len());
        assert!(
            chains[..many.len() - 1]
                .iter()
                .all(|chain| chain.len() == 1)
        );
        assert_eq!(chains[many.len() - 1].len(), 4);
    }

    #[test]
    fn tube_branches_are_grouped_under_every_node_on_their_chain() {
        let node = |index: u32| RefNo::new(7997, index);
        let packed = |index: u32| packed_refno(node(index));
        let nodes = [node(10), node(20), node(50)];
        let chains: Vec<(Vec<i64>, RefNo)> = vec![
            (vec![packed(71), packed(20), packed(10)], node(71)),
            (vec![packed(72), packed(10)], node(72)),
            (vec![packed(73), packed(900)], node(73)),
            (vec![packed(74), packed(20), packed(10)], node(74)),
        ];
        let branches = tube_branches_by_node(
            &nodes,
            chains
                .iter()
                .map(|(chain, branch)| (chain.as_slice(), *branch)),
        );
        assert_eq!(branches.len(), 2, "50 底下没有管身，900 不是要落的节点");
        assert_eq!(branches[&packed(10)], vec![node(71), node(72), node(74)]);
        assert_eq!(branches[&packed(20)], vec![node(71), node(74)]);
    }

    /// 一层落完再落下一层，片不跨层：先落的一层 2 个节点、后落的一层 `TOMBSTONE_SLICE_ROOTS + 2` 个，
    #[tokio::test]
    async fn tombstone_slices_follow_the_levels_and_never_span_two() {
        let db = mem_db().await;
        let outer = vec![RefNo::new(7997, 1), RefNo::new(7997, 2)];
        let inner = (0..TOMBSTONE_SLICE_ROOTS as u32 + 2)
            .map(|index| RefNo::new(7997, 100 + index))
            .collect::<Vec<_>>();
        let lanes = [db.clone(), db.clone()];
        let batches = std::sync::Mutex::new(Vec::new());
        write_tombstone_levels(
            &[outer.clone(), inner.clone()],
            &std::collections::HashMap::new(),
            &std::collections::HashMap::new(),
            false,
            &[],
            |statements| {
                if statements[0].starts_with("BEGIN TRANSACTION;") {
                    batches.lock().unwrap().push(statements.clone());
                }
                crate::store_ops::model_write_lanes::run_on(&lanes, statements, "tombstone test")
            },
        )
        .await
        .unwrap();
        let batches = batches.into_inner().unwrap();
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1, TOMBSTONE_SLICE_ROOTS.div_ceil(TOMBSTONE_COLD_TX_ROOTS), 1]
        );
        let owner = |node: &RefNo| format!("'{}_{}'", node.word0, node.word1);
        assert!(
            outer.iter().all(|node| batches[0][0].contains(&owner(node))),
            "第一片合并了外层两个节点"
        );
        assert!(batches[1][0].contains(&owner(&inner[0])));
        assert!(batches[2][0].contains(&owner(inner.last().unwrap())));
        let mut response = db
            .query("SELECT VALUE `value` FROM ONLY spatial_epoch:current;")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(response.take::<Option<i64>>(0).unwrap(), Some(6), "三片，每片前后各递增一次");
    }

    #[test]
    fn pack_tombstone_tx_batches_isolates_large_roots_orders_lpt_and_packs_small_roots() {
        let n = |id: u32| RefNo::new(7997, id);
        let cold: Vec<RefNo> = (1..=10).map(n).collect();
        let cold_batches = pack_tombstone_tx_batches(&cold, &std::collections::HashMap::new(), false);
        assert_eq!(cold_batches.iter().map(Vec::len).collect::<Vec<_>>(), vec![TOMBSTONE_COLD_TX_ROOTS, 2]);
        let r_small_a = n(1);
        let r_mid = n(2);
        let r_big = n(3);
        let r_small_b = n(4);
        let mut counts = std::collections::HashMap::new();
        counts.insert(packed_refno(r_small_a), 20);
        counts.insert(packed_refno(r_mid), 110);
        counts.insert(packed_refno(r_big), TOMBSTONE_BIG_ROOT_RECORDS + 50);
        counts.insert(packed_refno(r_small_b), 100);
        let warm = pack_tombstone_tx_batches(&[r_small_a, r_mid, r_big, r_small_b], &counts, true);
        assert_eq!(warm[0], vec![r_big], "重根须排最前并独跑");
        assert_eq!(warm[1], vec![r_mid], "110 + 100 超过软上限 200 时拆开");
        assert_eq!(warm[2], vec![r_small_b, r_small_a], "降序装箱合并小根");
    }

    #[tokio::test]
    async fn a_failed_slice_still_closes_its_bracket_before_the_error_surfaces() {
        let db = mem_db().await;
        let roots = [RefNo::new(7997, 10), RefNo::new(7997, 20)];
        let lanes = [db.clone()];
        let error = write_tombstones_bracketed(&roots, &[], &[], &roots, |statements| {
            let lanes = &lanes;
            async move {
                if statements[0].starts_with("BEGIN TRANSACTION;") {
                    anyhow::bail!("lane down");
                }
                crate::store_ops::model_write_lanes::run_on(lanes, statements, "tombstone test")
                    .await
            }
        })
        .await
        .expect_err("片内失败要上抛");
        assert!(format!("{error:#}").contains("lane down"), "{error:#}");
        let mut response = db
            .query("SELECT VALUE `value` FROM ONLY spatial_epoch:current;")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(response.take::<Option<i64>>(0).unwrap(), Some(2), "先递增与后递增都提交了");
    }

    #[test]
    fn database_tombstones_are_bracketed_by_epoch_bumps_under_the_spatial_serial_lock() {
        let source = include_str!("projection_removal.rs");
        let bracketed = source
            .split_once("async fn write_tombstones_bracketed<")
            .expect("write_tombstones_bracketed exists")
            .1
            .split_once("\n}")
            .expect("write_tombstones_bracketed ends").0;
        let levels_at = bracketed
            .find("let mut levels = tombstone_levels(")
            .expect("先分层");
        let write_at = bracketed
            .find("write_tombstone_levels(")
            .expect("再一层一层落");
        assert!(levels_at < write_at, "{bracketed}");
        let body = source
            .split_once("async fn write_tombstone_levels<")
            .expect("write_tombstone_levels exists")
            .1
            .split_once("\n}")
            .expect("write_tombstone_levels ends").0;
        assert!(
            body.contains("for level in levels {")
                && body.contains("for slice in level.chunks(TOMBSTONE_SLICE_ROOTS) {"),
            "片不跨层: {body}"
        );
        let lock_at = body
            .find("lock_spatial_serial().await")
            .expect("整片在空间串行锁下");
        let before_at = body
            .find("run_slice(vec![bump.clone()]).await?;")
            .expect("先递增，提交不了就不开这一片");
        let render_at = body
            .find("render_bracketed_roots_deletion(")
            .expect("片内的事务不带递增");
        let lanes_at = body.find("run_slice(tombstones).await").expect("片内并发");
        let after_at = body
            .find("let closed = run_slice(vec![bump.clone()]).await;")
            .expect("后递增");
        let landed_at = body.find("landed?;").expect("片内失败在后递增之后上抛");
        assert!(
            lock_at < before_at
                && before_at < render_at
                && render_at < lanes_at
                && lanes_at < after_at
                && after_at < landed_at,
            "{body}"
        );
        assert_eq!(
            body.matches("lock_spatial_serial().await").count(),
            1,
            "{body}"
        );
        assert!(
            !body.contains("render_spooled_scope_deletion("),
            "自带递增的那一份不进写道: {body}"
        );
        let entry = source
            .split_once("async fn write_database_tombstone(")
            .expect("write_database_tombstone exists")
            .1
            .split_once("\n}")
            .expect("write_database_tombstone ends").0;
        let few_at = entry
            .find("nodes.len() >= TOMBSTONE_LANES_AT")
            .expect("根少不走写道");
        let lanes_at = entry
            .find("model_write_lanes::lanes().await")
            .expect("再问有没有写道");
        let retire_at = entry
            .find("model_write_lanes::retire(&lanes, &error)")
            .expect("写道上出错就收掉");
        let fallback_at = entry
            .find("render_spooled_scope_deletion(")
            .expect("退回共享连接逐根写，每笔自带递增");
        assert!(few_at < lanes_at && lanes_at < retire_at && retire_at < fallback_at, "{entry}");
    }
}

#[cfg(test)]
#[tokio::test]
async fn transferred_root_requires_ack_and_preserves_reparented_geometry_and_edges() {
    use crate::model_domain::generation_root::refno_from_e3d;
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("transfer").use_db("retire").await.unwrap();
    let old = RefNo::new(24384, 987654);
    let new = RefNo::new(24384, 987655);
    let mut transfers = crate::model_domain::model_update_plan::RootTransfers::default();
    transfers.moved.insert(refno_from_e3d(old), refno_from_e3d(new));
    db.query("CREATE inst_relate:a SET in=pe:⟨24384_987654⟩, owner=pe:⟨24384_987655⟩;
              CREATE room_relate:a SET out=pe:⟨24384_987654⟩;
              CREATE model_line:old SET root=pe:⟨24384_987654⟩;
              CREATE model_line:new SET root=pe:⟨24384_987655⟩;
              CREATE pe_ptset:old SET root=pe:⟨24384_987654⟩;
              CREATE pe_ptset:new SET root=pe:⟨24384_987655⟩;").await.unwrap().check().unwrap();
    let rows = |name: &'static str| {
        let conn = &db;
        async move {
            conn.query(format!("SELECT VALUE <string>id FROM {name};"))
                .await.unwrap().check().unwrap().take::<Vec<String>>(0).unwrap()
        }
    };
    assert!(retire_transferred_roots(&db, 8000, &transfers, &[]).await.is_err());
    assert!(retire_transferred_roots(&db, 7997, &transfers, &[new]).await.is_err());
    assert_eq!(rows("model_line").await.len(), 2);
    assert_eq!(rows("pe_ptset").await.len(), 2);
    for _ in 0..2 {
        retire_transferred_roots(&db, 8000, &transfers, &[new]).await.unwrap();
        assert_eq!(rows("model_line").await, ["model_line:new"]);
        assert_eq!(rows("pe_ptset").await, ["pe_ptset:new"]);
        assert_eq!(rows("inst_relate").await, ["inst_relate:a"]);
        assert_eq!(rows("room_relate").await, ["room_relate:a"]);
    }
}
