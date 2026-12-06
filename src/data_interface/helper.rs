use std::collections::HashSet;

use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefnoEnum, SUL_DB};
use anyhow::anyhow;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::sql::Thing;

use crate::surreal_retry::{execute_model_write, execute_surreal_checked};

/// 图端点查询只拼 record id；256 个仍远低于 ws 消息上限，同时避免大子树产生数百次往返。
pub(crate) const SUBTREE_QUERY_BATCH: usize = 256;

/// 互不依赖的只读查询在一条连接上同时在飞几条。库端一条连接默认同时处理 24 条请求，这里只占一小半。
/// 只是不再一条等一条：7997 最大的 SITE（75,969 个元素）展开子树串行 5.5 s（2026-12-01 实测）。
const READ_QUERY_CONCURRENCY: usize = 8;

/// 语句到这个数才借写道。少的时候共享连接上几十毫秒就读完，不值得为它占一组写道——进程里第一次借还要现开连接。
const LANE_READS_AT: usize = 32;

/// 一批互不依赖的只读语句往哪儿发。
#[derive(Clone, Copy)]
pub(crate) enum ReadVia<'a> {
    /// 只在这条连接上发，[`READ_QUERY_CONCURRENCY`] 句同时在飞（单测的一次性实例、调用方指定的库）。
    Connection(&'a Surreal<Any>),
    /// 持久层（`SUL_DB`）。语句多（[`LANE_READS_AT`] 句起）而且有写道（`model_write_lanes`）就分到写道上：
    /// 库端一条连接只用得上一个核，几句挤在共享连接上省的只是往返，库那一头还是一句一句算。
    /// 7997 最大的 SITE 先删开头那四步只读查询在共享连接上合计约 10 s（2026-12-01 实测）。
    Durable,
}

impl<'a> ReadVia<'a> {
    /// 一句一句读、或者没借写道时用的那条连接。
    pub(crate) fn connection(self) -> &'a Surreal<Any> {
        match self {
            Self::Connection(db) => db,
            Self::Durable => &SUL_DB,
        }
    }
}

/// 把 `statements` 发出去，回应按发出的顺序逐个交给 `absorb`，每句恰好一次。
/// 回应没过 `check()`——语句级的错与连接级的错都原样交给 `absorb`，容不容忍由它定。
pub(crate) async fn read_in_order(
    via: ReadVia<'_>,
    statements: Vec<String>,
    mut absorb: impl FnMut(usize, Result<surrealdb::Response, surrealdb::Error>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let lanes = match via {
        ReadVia::Durable if statements.len() >= LANE_READS_AT => {
            crate::fast_model::model_write_lanes::lanes().await
        }
        _ => None,
    };
    let lane_error =
        read_in_order_on(via.connection(), lanes.as_deref(), &statements, &mut absorb).await?;
    if let (Some(lanes), Some(error)) = (&lanes, lane_error) {
        crate::fast_model::model_write_lanes::retire(lanes, &error);
        log::warn!("[只读查询] 写道上没读完，剩下的改在共享连接上读了: {error:#}");
    }
    Ok(())
}

/// [`read_in_order`] 的本体：连接与写道由调用方给（单测对一次性实例跑）。
async fn read_in_order_on(
    db: &Surreal<Any>,
    lanes: Option<&crate::fast_model::model_write_lanes::WriteLanes>,
    statements: &[String],
    absorb: &mut impl FnMut(usize, Result<surrealdb::Response, surrealdb::Error>) -> anyhow::Result<()>,
) -> anyhow::Result<Option<anyhow::Error>> {
    use futures::StreamExt as _;

    let mut done = 0;
    let mut lane_error = None;
    if let Some(lanes) = lanes {
        for batch in statements.chunks(lanes.read_batch_len()) {
            match lanes.read_batch(batch).await {
                Ok(responses) => {
                    for response in responses {
                        absorb(done, Ok(response))?;
                        done += 1;
                    }
                }
                Err(error) => {
                    lane_error = Some(error);
                    break;
                }
            }
        }
    }
    // 每句的 future 先攒进 `Vec` 再交给 `buffered`：惰性的 `map(闭包)` 会让调用方那些要 `Send` 的 future
    // 过不了编译（rust-lang/rust#100013）。
    let mut pending = Vec::with_capacity(statements.len() - done);
    for sql in &statements[done..] {
        pending.push(async move { db.query(sql.as_str()).await });
    }
    let mut answered = futures::stream::iter(pending).buffered(READ_QUERY_CONCURRENCY);
    while let Some(response) = answered.next().await {
        absorb(done, response)?;
        done += 1;
    }
    Ok(lane_error)
}

use super::pe_hierarchy::{pe_thing_to_refno, subtree_refnos};

/// 渲染单个 refno 的级联删除，模型关系与该 refno 的直管出边共一个事务。
/// 读的正是刚被删掉的那条 `inst_relate`。若边已删而 `if` 块没跑（语句报错、连接
/// **`geo_relate` 的 `out` 端（`inst_geo`）不删。** 它是内容寻址的——id 就是单位几何的
/// （`<-inst_relate`），数不到还有谁指着那块几何。跟着删的后果是**跨生成根的数据损坏**：
/// 一个根的清理把另一个根正在用的 `inst_geo` 抹掉，两边都不会报错。最极端的是隐含直管段
/// ——`TUBI_GEO_HASH` / `BOXI_GEO_HASH` 是全局常量，全项目所有管段共用那一个单位圆柱。
/// 把这片范围引用过的 `inst_geo` 行与 `.mesh` 一起清、靠重生成写回（不做跨范围引用计数，用户定）；
/// 单位几何 `1` / `2` / `3` 在那里硬排除。这条级联删本身照旧不碰 `inst_geo`。
/// 投影保留 `[..]` + `array::flatten` 的原形、只摘掉 `out`：`DELETE` 的入参形状不变，
fn render_cascade_delete(inst_relate_key: &str, pe_key: &str) -> String {
    format!(
        r#"BEGIN TRANSACTION;
let $old_inst = (select value out from {inst_relate_key})[0];
delete from {inst_relate_key};
delete {pe_key}->tubi_relate;
if $old_inst != none and array::len($old_inst<-inst_relate) = 0 {{
    delete array::flatten(select value [id] from $old_inst->geo_relate);
    delete $old_inst;
}};
COMMIT TRANSACTION;"#
    )
}

/// 级联删除 inst_relate 及其关联的 geo_relate / inst_info
/// 当 replace_mesh 开启时，需要删除之前生成的数据：
/// - inst_relate: 实例关系边（目标元素自己的那条）
/// - inst_info: 实例信息节点（仅在已无其他 inst_relate 引用时）
/// **不含 `inst_geo`**：它是内容寻址的共享节点，写入路径上不做单边回收，理由见
/// * `chunk_size` - 分批处理的大小
/// 1. inst_relate（仅删除目标元素的关系）
/// 2. 若 inst_info 已无其他 inst_relate 引用，再删除其 geo_relate 边与 inst_info 自身
/// SurrealDB 的乐观事务会让后提交的那个报「read or write conflict」。整段 SQL 幂等
pub async fn delete_inst_relate_cascade(
    refnos: &[RefnoEnum],
    chunk_size: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        chunk_size > 0,
        "delete chunk_size must be greater than zero"
    );

    let started = std::time::Instant::now();
    let total_chunks = refnos.len().div_ceil(chunk_size);
    for (done, chunk) in refnos.chunks(chunk_size).enumerate() {
        let mut delete_sql_vec = vec![];

        for refno in chunk {
            delete_sql_vec.push(render_cascade_delete(
                &refno.to_inst_relate_key(),
                &refno.to_pe_key(),
            ));
        }
        if !delete_sql_vec.is_empty() {
            let _probe = crate::bench_probe::span("relate.cascade.batch");
            execute_surreal_checked(&delete_sql_vec.join("\n"), "delete model relations").await?;
        }
        // 每 10 批报一次进度。
        if (done + 1) % 10 == 0 {
            crate::bench_probe::note(|| {
                format!(
                    "cascade progress {}/{} batches elapsed_ms={}",
                    done + 1,
                    total_chunks,
                    started.elapsed().as_millis()
                )
            });
        }
    }

    Ok(())
}

/// 收集给定 refno 及其**子树（含已软删节点）**的全部节点，级联删除它们的
/// `inst_relate / geo_relate / inst_info` 几何数据（F1：删除元素几何孤儿清理）。
/// 背景：被删元素只做软删（`pe.deleted = true`），几何重生成时被 `!deleted` 过滤，
/// 其旧 `inst_relate` 等会成为孤儿。这里按 `pe_owner` 子树（**不**过滤 deleted）收集
/// self + 全部后代，再交给幂等的 [`delete_inst_relate_cascade`]（对无 inst_relate 的
/// `pe_owner` 只走得到还在的边：父件连同子件一起删时子件的边已被数据窗口拆掉，只传父件
/// 进来，子件的房间边就清不掉。这种删法调用方要先用 [`deleted_geometry_members_under_on`]
pub async fn delete_inst_relate_subtree(
    refnos: &[RefnoEnum],
    chunk_size: usize,
) -> anyhow::Result<()> {
    if refnos.is_empty() {
        return Ok(());
    }

    // 自身 + 全部后代（沿 pe_owner 向下），刻意不加 `!in.deleted`：
    // 我们要清理的正是已软删节点。
    let collect_probe = crate::bench_probe::stage("relate.collect_pe_subtree");
    let all = subtree_refnos(refnos)
        .await
        .map_err(|e| anyhow!("collect deleted PE subtree failed: {e}"))?;
    drop(collect_probe);

    crate::bench_probe::note(|| {
        format!(
            "delete_inst_relate_subtree seeds={} elements={} chunk_size={chunk_size}",
            refnos.len(),
            all.len()
        )
    });
    delete_inst_relate_elements(all.into_iter().collect(), chunk_size).await
}

/// [`delete_inst_relate_subtree`] 的后一半：`elements` 是**已经展开好**的构件名单（自身 + 后代），
/// 级联删它们的几何行，再清房间归属与空间树。
/// 调用方手里已经有这份名单时直接进这里，不再沿 `pe_owner` 重收一遍：`AiosDBManager::delete_model_subtree`
/// 解生成根之前就把请求节点的子树收过了，7997 最大的 SITE 重收一遍是 5.6 s（2026-12-01 实测）。
/// 名单里绝大多数构件既没有 `inst_relate` 行也没有管身出边，对它们发那笔事务是空操作，一样要付一笔事务的钱
pub(crate) async fn delete_inst_relate_elements(
    elements: Vec<RefnoEnum>,
    chunk_size: usize,
) -> anyhow::Result<()> {
    if elements.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        chunk_size > 0,
        "delete chunk_size must be greater than zero"
    );
    let cascade_probe = crate::bench_probe::stage("relate.cascade");
    // 问的与删的是同一个库：级联删除（`execute_surreal_checked`）直写 `SUL_DB`，构件多时这一问分到写道上，
    // 写道连的也是它。
    let targets = cascade_delete_targets(ReadVia::Durable, &elements).await?;
    crate::bench_probe::note(|| {
        format!(
            "delete_inst_relate_elements elements={} cascade_targets={} chunk_size={chunk_size}",
            elements.len(),
            targets.len()
        )
    });
    delete_inst_relate_cascade(&targets, chunk_size).await?;
    drop(cascade_probe);
    let _room_probe = crate::bench_probe::stage("relate.room_membership");
    delete_room_membership(&elements, chunk_size).await
}

/// 级联目标批量探测单批构件数：7.6 万节点约 149 批（>= LANE_READS_AT=32），可走 8 路写道并发。
const CASCADE_PROBE_BATCH: usize = 512;

/// `refnos` 里 [`render_cascade_delete`] **有东西可删**的那些，保持传入的顺序。
/// 那笔事务只动两样东西：这个构件自己的 `inst_relate` 行（连带按引用计数回收 `inst_info`），和它名下的
/// `tubi_relate` 出边。两样都没有，事务从头到尾是空操作——所以按 `CASCADE_PROBE_BATCH` 批量发
/// 两条查询（`inst_relate` 主键点名存在性 + `tubi_relate` 走 `idx_tubi_relate_in`），只对命中的发事务，
/// 结果与逐个都发完全一样，同时省掉 7.6 万次逐个 `->tubi_relate` 子查询。
async fn cascade_delete_targets(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<Vec<RefnoEnum>> {
    if refnos.is_empty() {
        return Ok(Vec::new());
    }
    let statements = refnos
        .chunks(CASCADE_PROBE_BATCH)
        .map(render_cascade_target_probe)
        .collect::<Vec<_>>();
    let mut targets = Vec::new();
    let mut chunks = refnos.chunks(CASCADE_PROBE_BATCH);
    read_in_order(via, statements, |_, response| {
        let chunk = chunks.next().expect("一块提问对应一块答案");
        let mut response = response
            .map_err(|error| anyhow!("查询待清模型关系失败: {error}"))?
            .check()
            .map_err(|error| anyhow!("查询待清模型关系语句失败: {error}"))?;
        let inst_hits: Vec<Thing> = response
            .take(0)
            .map_err(|error| anyhow!("解析待清 inst_relate 关系失败: {error}"))?;
        let tube_hits: Vec<Thing> = response
            .take(1)
            .map_err(|error| anyhow!("解析待清 tubi_relate 关系失败: {error}"))?;
        if inst_hits.is_empty() && tube_hits.is_empty() {
            return Ok(());
        }
        let mut present = HashSet::with_capacity(inst_hits.len() + tube_hits.len());
        for inst_id in inst_hits {
            present.insert(pe_thing_to_refno(Thing::from(("pe", inst_id.id)))?);
        }
        for pe_id in tube_hits {
            present.insert(pe_thing_to_refno(pe_id)?);
        }
        targets.extend(chunk.iter().copied().filter(|refno| present.contains(refno)));
        Ok(())
    })
    .await?;
    Ok(targets)
}

/// 批量探测一批构件的 `inst_relate`（主表点名多读）与 `tubi_relate`（`idx_tubi_relate_in` 索引）。
fn render_cascade_target_probe(refnos: &[RefnoEnum]) -> String {
    if refnos.is_empty() {
        return "RETURN []; RETURN [];".to_owned();
    }
    let inst_keys = refnos
        .iter()
        .map(RefnoEnum::to_inst_relate_key)
        .collect::<Vec<_>>()
        .join(",");
    let pe_keys = refnos
        .iter()
        .map(RefnoEnum::to_pe_key)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "SELECT VALUE id FROM [{inst_keys}] WHERE record::exists(id);\n\
         SELECT VALUE in FROM tubi_relate WHERE in IN [{pe_keys}];"
    )
}

/// 这些 refno 里，当前**确实还有** `inst_relate` 行的那些。
/// 只是为了让清理的数量与日志说的是同一件事：候选集来自 pe 子树，其中绝大多数元素
async fn existing_inst_relate_refnos(
    refnos: &[RefnoEnum],
    chunk_size: usize,
) -> anyhow::Result<Vec<RefnoEnum>> {
    let mut existing = Vec::new();
    for chunk in refnos.chunks(chunk_size) {
        let keys = chunk
            .iter()
            .map(RefnoEnum::to_inst_relate_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut response = aios_core::SUL_DB
            .query(format!(
                "SELECT VALUE in FROM [{keys}] WHERE record::exists(id);"
            ))
            .await
            .map_err(|error| anyhow!("查询现存模型关系失败: {error}"))?
            .check()
            .map_err(|error| anyhow!("查询现存模型关系语句失败: {error}"))?;
        for thing in response
            .take::<Vec<Thing>>(0)
            .map_err(|error| anyhow!("解析现存模型关系失败: {error}"))?
        {
            existing.push(pe_thing_to_refno(thing)?);
        }
    }
    Ok(existing)
}

/// 重生成收尾：清掉这些生成根名下**本轮没有产出任何几何**的旧模型行。
/// 归 [`delete_inst_relate_subtree`]。
/// 任何一步失败都上抛，让生成根保留 pending 并重试。尤其是 `inst_relate` 已删、房间边或
/// 空间树清理失败时，下一轮仍须按原始候选补完收尾，不能因 stale 已空提前返回成功。
pub async fn prune_roots_stale_model_rows(
    roots: &[RefnoEnum],
    produced: &HashSet<RefnoEnum>,
    chunk_size: usize,
) -> anyhow::Result<usize> {
    let mut candidates: HashSet<RefnoEnum> = HashSet::new();
    for &root in roots {
        let subtree = match super::tree_idx::visible_inst_refnos_on(&SUL_DB, root).await {
            Ok(Some(items)) => items,
            Ok(None) => aios_core::query_deep_visible_inst_refnos(root)
                .await
                .map_err(|error| anyhow!("生成根 {root} 的子树查询失败: {error}"))?,
            Err(error) => {
                log::warn!("[tree_idx] prune_roots_stale_model_rows 按索引查询 {root} 失败，改走 pe_owner: {error:#}");
                aios_core::query_deep_visible_inst_refnos(root)
                    .await
                    .map_err(|error| anyhow!("生成根 {root} 的子树查询失败: {error}"))?
            }
        };
        candidates.extend(
            subtree
                .into_iter()
                .filter(|refno| !produced.contains(refno)),
        );
    }
    if candidates.is_empty() {
        return Ok(0);
    }

    // 原始候选是整套收尾的权威目标；排序固定，日志、分块和重放才对得上。
    let mut candidates: Vec<RefnoEnum> = candidates.into_iter().collect();
    candidates.sort_by_key(RefnoEnum::to_string);
    let mut stale = existing_inst_relate_refnos(&candidates, chunk_size).await?;
    // 顺序固定，日志与重放才对得上。
    stale.sort_by_key(RefnoEnum::to_string);

    if !stale.is_empty() {
        println!(
            "重生成收尾：清理 {} 行本轮未产出几何的旧模型关系（例如 {}）",
            stale.len(),
            stale
                .iter()
                .take(5)
                .map(RefnoEnum::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        delete_inst_relate_cascade(&stale, chunk_size).await?;
    }
    // 元素还在，只是不再有几何——那它也不再属于任何房间，空间树上同样不该留着它。
    // 始终按原始候选清：若上次已删 inst_relate、却在这里失败，本轮 stale 会是空集，仍要
    delete_room_membership(&candidates, chunk_size).await?;
    Ok(stale.len())
}

/// 渲染一批被删元素的房间归属清理。
/// **两个方向都要删。** 作为成员，元素有 `room_relate` 入边；如果它本身是一块 PANE，
/// 它还是某间房的面板，另有 `room_relate` 出边与 `room_panel_relate` 入边。这里不按
/// noun 分情况：`pe.noun` 此刻可能已随软删一起不可靠，而对非面板元素那两条子句本来
/// 走图遍历，**不要**写成 `WHERE in IN [..] OR out IN [..]`：那个 `OR` 会让
/// 558.8ms，图遍历 2.1ms（`room_relate` 现有 6.6 万条边，全扫成本还随边数线性涨）。
/// 图遍历要写成 DELETE 的**边目标**（`{pe_key}<->{table}`），不能塞进目标表达式
/// （`DELETE array::flatten(SELECT ... FROM [..])`）：后者的目标由执行时刻的查询结果
pub(crate) fn render_room_membership_delete(pe_keys: &[String]) -> String {
    let targets = |table: &str| {
        pe_keys
            .iter()
            .map(|key| format!("{key}<->{table}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "DELETE {};\nDELETE {};",
        targets("room_relate"),
        targets("room_panel_relate")
    )
}

/// 同上，但把 spatial epoch 的递增并进同一个事务——本块确实要从空间树上摘条目时用。
/// `room_relate`——ADR-010 D4 修掉的缺陷借崩溃复活，而 `DeleteCleanup` 任务早已 done，
fn render_room_membership_delete_transaction(pe_keys: &[String]) -> String {
    crate::data_interface::increment_pipeline::wrap_in_transaction(&[
        render_room_membership_delete(pe_keys),
        crate::fast_model::aabb_tree::render_spatial_epoch_bump(),
    ])
    .expect("删除事务至少包含边删除与 epoch bump")
}

/// 清掉被删元素在房间归属里留下的一切，并把它们从空间树上摘掉（ADR-010 §4）。
/// `room_relate`——全仓只有夹具清理里有一条删除语句，于是房间归属只增不减。
/// 刻意不与 [`delete_inst_relate_cascade`] 合成一个事务：那个函数同时服务于重生成时的
/// （[`delete_room_membership_on_lanes`]）。只有一块、没开写道、或者写道上没删完，就在共享连接上按块删
/// （[`delete_room_membership_in_transactions`]），与原来一样——增量窗口的删除清理、重生成收尾一次只有几个构件，
async fn delete_room_membership(refnos: &[RefnoEnum], chunk_size: usize) -> anyhow::Result<()> {
    if refnos.len() > chunk_size
        && let Some(lanes) = crate::fast_model::model_write_lanes::lanes().await
    {
        match delete_room_membership_on_lanes(refnos, chunk_size, &lanes).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                crate::fast_model::model_write_lanes::retire(&lanes, &error);
                log::warn!("[房间归属] 写道上没删完，改在共享连接上按块删: {error:#}");
            }
        }
    }
    delete_room_membership_in_transactions(refnos, chunk_size).await
}

/// 按片并发删房间边（ADR-111）：一片是「写道数 × `chunk_size`」个构件，片内每块一句、分到各条写道上同时跑。
/// 次序是「锁下探测 → epoch bump 先提交 → 片内各块并发删边 → 摘树 → 标脏」。
/// 只能一条一条来：7997 最大的 SITE（75,969 个构件，其中 29,725 个带边、共 75,604 条）254 块串行 15.1 s
/// （见 [`render_room_membership_delete_transaction`] 的说明：少 bump 一次，「摘完树、落盘前崩溃」的重启会按
async fn delete_room_membership_on_lanes(
    refnos: &[RefnoEnum],
    chunk_size: usize,
    lanes: &crate::fast_model::model_write_lanes::WriteLanes,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        chunk_size > 0,
        "delete chunk_size must be greater than zero"
    );
    for slice in refnos.chunks(chunk_size.saturating_mul(lanes.width().max(1))) {
        let stale: HashSet<aios_core::RefU64> = slice.iter().map(RefnoEnum::refno).collect();

        // 锁序与探测的纪律同按块那条路：SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE，写锁跨「探测 → 提交 → 摘除」。
        let lock_probe = crate::bench_probe::span("relate.room.lock_wait");
        let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
        let mut tree = GLOBAL_AABB_TREE.write().await;
        drop(lock_probe);
        let scan_probe = crate::bench_probe::span("relate.room.tree_scan");
        let present = tree.iter().any(|bbox| stale.contains(&bbox.refno));
        drop(scan_probe);
        if present {
            // 树上本来就没有这些条目时不 bump：删边不改变「树应有内容」，不作废别人的树文件。
            let _probe = crate::bench_probe::span("relate.room.epoch_bump");
            lanes
                .run_all(
                    vec![crate::fast_model::aabb_tree::render_spatial_epoch_bump()],
                    "bump spatial epoch before deleting room membership",
                )
                .await?;
        }
        let query_probe = crate::bench_probe::span("relate.room.edge_delete");
        let statements = slice
            .chunks(chunk_size)
            .map(|chunk| {
                let pe_keys = chunk.iter().map(RefnoEnum::to_pe_key).collect::<Vec<_>>();
                render_room_membership_delete(&pe_keys)
            })
            .collect::<Vec<_>>();
        lanes.run_all(statements, "delete room membership").await?;
        drop(query_probe);
        if present {
            // 崩溃窗口 ①（direct 删除侧，一致性闭环方案 §8）：库侧都已提交
            // （epoch 已 bump）、树未摘除——重启判据必然认出失配并重建。
            crate::fast_model::spatial_state::failpoint("spatial_direct_after_db_commit");
        }
        let _remove_probe = crate::bench_probe::span("relate.room.tree_remove");
        if tree.remove_by_refnos(&stale) > 0 {
            // 摘除同样是「内存树相对项目树文件的未持久化变更」：不标脏的话，
            crate::fast_model::aabb_tree::mark_aabb_tree_dirty();
        }
    }
    Ok(())
}

/// 在共享连接上按块删房间边：没开写道时的路，也是写道上出错之后的退路。
/// （见 [`render_room_membership_delete_transaction`]）：直写路径的变更必须在库里留下
async fn delete_room_membership_in_transactions(
    refnos: &[RefnoEnum],
    chunk_size: usize,
) -> anyhow::Result<()> {
    // 树上留着已删元素的包围盒，`locate_intersecting_bounds` 会继续把它当候选返回，
    for chunk in refnos.chunks(chunk_size) {
        let pe_keys = chunk.iter().map(RefnoEnum::to_pe_key).collect::<Vec<_>>();
        let stale: HashSet<aios_core::RefU64> = chunk.iter().map(RefnoEnum::refno).collect();

        // 锁序（一致性闭环方案 D6）：SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE，
        // 与 staged 提交后收敛、指针重建换树段、快照发布同一条串行线。
        let lock_probe = crate::bench_probe::span("relate.room.lock_wait");
        let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
        let mut tree = GLOBAL_AABB_TREE.write().await;
        drop(lock_probe);
        let scan_probe = crate::bench_probe::span("relate.room.tree_scan");
        let present = tree.iter().any(|bbox| stale.contains(&bbox.refno));
        drop(scan_probe);
        let query_probe = crate::bench_probe::span(if present {
            "relate.room.query_with_epoch"
        } else {
            "relate.room.query_plain"
        });
        if present {
            execute_surreal_checked(
                &render_room_membership_delete_transaction(&pe_keys),
                "delete room membership with spatial epoch bump",
            )
            .await?;
            // 崩溃窗口 ①（direct 删除侧，一致性闭环方案 §8）：事务已提交
            // （epoch 已 bump）、树未摘除——重启判据必然认出失配并重建。
            crate::fast_model::spatial_state::failpoint("spatial_direct_after_db_commit");
        } else {
            // 树上本来就没有这些条目，删边不改变「树应有内容」，不作废别人的树文件。
            execute_model_write(
                &render_room_membership_delete(&pe_keys),
                "delete room membership",
            )
            .await?;
        }
        drop(query_probe);
        let _remove_probe = crate::bench_probe::span("relate.room.tree_remove");
        if tree.remove_by_refnos(&stale) > 0 {
            // 摘除同样是「内存树相对项目树文件的未持久化变更」：不标脏的话，
            crate::fast_model::aabb_tree::mark_aabb_tree_dirty();
        }
    }
    Ok(())
}

/// 查询可参与几何计算的实例。
/// `owner` 先取 `in.owner`（解析进库的 `pe` 行），取不到就退到本行 `anc[1]`（见
pub async fn query_valid_insts(
    refnos: &[aios_core::RefnoEnum],
) -> anyhow::Result<Vec<aios_core::GeomInstQuery>> {
    query_valid_insts_on(&SUL_DB.clone(), refnos).await
}

/// [`query_valid_insts`] 的显式句柄版：同一份投影与过滤口径，测试对一次性
/// `mem://` 实例执行时用。
pub(crate) async fn query_valid_insts_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refnos: &[aios_core::RefnoEnum],
) -> anyhow::Result<Vec<aios_core::GeomInstQuery>> {
    if refnos.is_empty() {
        return Ok(Vec::new());
    }
    let keys = aios_core::get_inst_relate_keys(refnos);
    let derived_inputs = refnos
        .iter()
        .map(|refno| refno.to_pe_key().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut response = db
        .query(format!(
            r#"SELECT
                   in AS refno, in.old_pe AS old_refno, {owner} AS owner,
                   generic, aabb.d AS world_aabb, world_trans.d AS world_trans,
                   out.ptset.d.pt AS pts,
                   IF booled_id != NONE {{ [{{ "geo_hash": booled_id }}] }}
                   ELSE {{ (SELECT trans.d AS transform, record::id(out) AS geo_hash
                            FROM out->geo_relate
                            WHERE visible && out.meshed && trans.d != NONE && geo_type = 'Pos') }}
                   AS insts,
                   booled_id != NONE AS has_neg
               FROM {keys}
               WHERE aabb.d != NONE AND world_trans.d != NONE;
               SELECT
                   in AS refno, in.old_pe AS old_refno, {owner} AS owner,
                   generic, aabb.d AS world_aabb, world_trans.d AS world_trans,
                   out.ptset.d.pt AS pts,
                   IF booled_id != NONE {{ [{{ "geo_hash": booled_id }}] }}
                   ELSE {{ (SELECT trans.d AS transform, record::id(out) AS geo_hash
                            FROM out->geo_relate
                            WHERE visible && out.meshed && trans.d != NONE && geo_type = 'Pos') }}
                   AS insts,
                   booled_id != NONE AS has_neg
               FROM inst_relate
               WHERE in IN [{derived_inputs}] AND id NOT IN [{keys}]
                 AND aabb.d != NONE AND world_trans.d != NONE"#,
            owner = OWNER_PROJECTION,
        ))
        .await?
        .check()?;
    let mut rows: Vec<aios_core::GeomInstQuery> = response.take(0)?;
    rows.extend(response.take::<Vec<aios_core::GeomInstQuery>>(1)?);
    Ok(rows)
}

/// 实例行 `owner` 的投影：`in.owner` 取不到时，用本行 `anc[1]` 还原成 `pe` 记录链接。
/// `anc` 是「自身 → 顶层」的打包祖先链（`fn::anc_u64` 与 `e3d_model_service::ancestor_chain`
/// 同口径：`[0]` 自身、`[1]` 属主），生成期就写进了产物行，不依赖解析进库的 `pe`。
/// SurrealDB 的整数是 i64，裸给会照样报「RefnoEnum parse error」。
const OWNER_PROJECTION: &str = "(in.owner ?? type::thing('pe', string::concat(\
    <string><int>math::floor(anc[1] / 4294967296), '_', <string>(anc[1] % 4294967296))))";

/// `query_valid_insts` 的口径验收，对一次性 `mem://` 实例执行。随函数从 `staging/mod.rs` 搬来。
#[cfg(test)]
mod valid_inst_tests {
    use aios_core::RefnoEnum;
    use surrealdb::engine::any::connect;

    #[tokio::test(flavor = "multi_thread")]
    async fn valid_inst_query_skips_dangling_world_transform() {
        let staging = connect("mem://").await.expect("mem boots");
        staging
            .use_ns("staging")
            .use_db("valid_insts")
            .await
            .expect("use staging db");
        staging
            .query(
                "CREATE pe:⟨4000000001_1⟩ SET owner = pe:⟨4000000001_1⟩;\
                 CREATE pe:⟨4000000001_2⟩ SET owner = pe:⟨4000000001_1⟩;\
                 CREATE aabb:valid SET d = { mins: [0, 0, 0], maxs: [1, 1, 1] };\
                 CREATE trans:identity SET d = { translation: [0, 0, 0], \
                     rotation: [0, 0, 0, 1], scale: [1, 1, 1] };\
                 CREATE inst_info:valid; CREATE inst_info:dangling;\
                 RELATE pe:⟨4000000001_1⟩->inst_relate:⟨4000000001_1⟩->inst_info:valid \
                     SET aabb = aabb:valid, world_trans = trans:identity, generic = 'PANE';\
                 UPSERT inst_relate:derived_tube SET in = pe:⟨4000000001_1⟩, \
                     out = inst_info:valid, aabb = aabb:valid, world_trans = trans:identity, \
                     generic = 'TUBI', booled_id = 'tube_mesh';\
                 RELATE pe:⟨4000000001_2⟩->inst_relate:⟨4000000001_2⟩->inst_info:dangling \
                     SET aabb = aabb:valid, world_trans = trans:missing, generic = 'PANE';",
            )
            .await
            .expect("plant inst rows")
            .check()
            .expect("planted");

        let good: RefnoEnum = "4000000001_1".into();
        let dangling: RefnoEnum = "4000000001_2".into();
        let rows = super::query_valid_insts_on(&staging, &[good, dangling])
            .await
            .expect("dangling transform must not poison the batch");
        assert_eq!(
            rows.len(),
            2,
            "direct instance and derived TUBI must both load"
        );
        assert!(rows.iter().all(|row| row.refno == good));
        assert!(rows.iter().any(|row| row.generic == "TUBI"));
    }

    /// `in.owner` 是 NONE。`owner` 必须退到本行 `anc[1]`（打包祖先链，`[0]` 是自身），
    /// 「Serialization error: RefnoEnum parse error」把已生成好的模型拦在 ensure 回执之外。
    #[tokio::test(flavor = "multi_thread")]
    async fn valid_inst_query_takes_the_owner_from_anc_when_pe_has_no_rows() {
        let staging = connect("mem://").await.expect("mem boots");
        staging
            .use_ns("staging")
            .use_db("zero_parse_insts")
            .await
            .expect("use staging db");
        let self_packed: i64 = ((24384u64 << 32) | 24829u64) as i64;
        let owner_packed: i64 = ((24384u64 << 32) | 24828u64) as i64;
        staging
            .query(format!(
                "CREATE aabb:valid SET d = {{ mins: [0, 0, 0], maxs: [1, 1, 1] }};\
                 CREATE trans:identity SET d = {{ translation: [0, 0, 0], \
                     rotation: [0, 0, 0, 1], scale: [1, 1, 1] }};\
                 CREATE inst_info:valid;\
                 UPSERT inst_relate:⟨24384_24829⟩ SET in = pe:⟨24384_24829⟩, out = inst_info:valid, \
                     aabb = aabb:valid, world_trans = trans:identity, generic = 'BOX', \
                     anc = [{self_packed}, {owner_packed}];"
            ))
            .await
            .expect("plant a product row without any pe row")
            .check()
            .expect("planted");

        let refno: RefnoEnum = "24384_24829".into();
        let rows = super::query_valid_insts_on(&staging, &[refno])
            .await
            .expect("a missing pe row must not poison the batch");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].refno, refno);
        assert_eq!(
            rows[0].owner,
            RefnoEnum::from("24384_24828"),
            "owner 退到 anc[1]"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 第一次尝试可能已经删掉 inst_relate、随后才在房间/空间树收尾失败。重试时 stale
    #[test]
    fn stale_empty_retry_still_cleans_room_and_tree_for_original_candidates() {
        let source = include_str!("helper.rs");
        let body = source
            .split_once("pub async fn prune_roots_stale_model_rows(")
            .expect("prune function")
            .1
            .split_once("/// 渲染一批被删元素的房间归属清理")
            .expect("prune tail").0;
        assert!(
            !body.contains("if stale.is_empty()"),
            "stale 空集不得跳过补偿收尾: {body}"
        );
        assert!(
            body.contains("delete_room_membership(&candidates, chunk_size).await?"),
            "房间/空间树必须始终按原始候选补完: {body}"
        );
    }

    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("helper").use_db("delete").await.unwrap();
        db
    }

    #[test]
    fn index_reads_are_on_unless_switched_off_in_so_many_words() {
        for raw in [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("on"),
            Some("yes"),
        ] {
            assert!(crate::data_interface::tree_idx::index_reads_enabled_from(raw), "{raw:?}");
        }
        for raw in ["0", "false", "OFF", " no "] {
            assert!(!crate::data_interface::tree_idx::index_reads_enabled_from(Some(raw)), "{raw:?}");
        }
    }

    #[test]
    fn direct_delete_pairs_the_room_edge_removal_with_the_spatial_epoch_bump() {
        let sql = render_room_membership_delete_transaction(&["pe:7997_1".to_string()]);

        assert!(sql.starts_with("BEGIN TRANSACTION;"), "{sql}");
        assert!(sql.ends_with("COMMIT TRANSACTION;"), "{sql}");
        let member_at = sql
            .find("pe:7997_1<->room_relate")
            .expect("成员边（两个方向）必须删");
        let panel_at = sql
            .find("pe:7997_1<->room_panel_relate")
            .expect("面板边必须删");
        let bump_at = sql.find("spatial_epoch:current").expect("epoch bump 缺失");
        assert!(
            member_at < bump_at && panel_at < bump_at,
            "bump 必须与两个方向的边删除同处一个事务: {sql}"
        );
    }

    /// `remove_by_refnos`，崩溃时才只会多做一次指针重建而不是静默漂移。暂存分支反过来
    #[test]
    fn direct_delete_bumps_under_the_tree_lock_before_it_evicts() {
        let source = include_str!("helper.rs");
        let body = source
            .split_once("async fn delete_room_membership_in_transactions(")
            .expect("delete_room_membership_in_transactions must exist")
            .1
            .split_once("\n#[cfg(test)]")
            .map(|(body, _)| body)
            .unwrap_or(source);

        // ADR-056 P1：暂存分支（`defer_spatial_remove` 把摘除寄存进窗口尾事务）已退役，
        assert!(
            !body.contains("defer_spatial_remove") && !body.contains("active_staging_writes"),
            "delete_room_membership 不得再有暂存寄存分支: {body}"
        );
        let serial_at = body
            .find("lock_spatial_serial().await")
            .expect("窗口外分支必须先取空间串行锁（锁序 D6）");
        let lock_at = body
            .find("GLOBAL_AABB_TREE.write().await")
            .expect("窗口外分支必须持写锁");
        let probe_at = body
            .find("tree.iter().any(")
            .expect("present 探测必须在锁下进行");
        let bump_at = body
            .find("render_room_membership_delete_transaction")
            .expect("确有条目时必须走带 bump 的事务");
        let evict_at = body.find("remove_by_refnos").expect("摘树缺失");
        let dirty_at = body.find("mark_aabb_tree_dirty").expect("标脏缺失");

        assert!(
            serial_at < lock_at,
            "锁序必须 SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE: {body}"
        );
        assert!(lock_at < probe_at, "探测必须在锁下: {body}");
        assert!(probe_at < bump_at, "bump 与否由锁下那一个快照裁决: {body}");
        assert!(bump_at < evict_at, "bump 必须先于摘树，否则崩溃即静默漂移: {body}");
        assert!(evict_at < dirty_at, "标脏在摘树之后: {body}");
    }

    /// 与按块那条路守的是同一件事：bump 必须先于 `remove_by_refnos` 提交，崩溃时才只会多做一次指针重建而不是
    #[test]
    fn lane_delete_bumps_first_under_the_tree_lock_then_deletes_edges_and_evicts() {
        let source = include_str!("helper.rs");
        let body = source
            .split_once("async fn delete_room_membership_on_lanes(")
            .expect("delete_room_membership_on_lanes must exist")
            .1
            .split_once("async fn delete_room_membership_in_transactions(")
            .expect("the per-chunk path follows").0;
        let serial_at = body
            .find("lock_spatial_serial().await")
            .expect("先取空间串行锁（锁序 D6）");
        let lock_at = body
            .find("GLOBAL_AABB_TREE.write().await")
            .expect("必须持树写锁");
        let probe_at = body
            .find("tree.iter().any(")
            .expect("present 探测必须在锁下进行");
        let gate_at = body.find("if present {").expect("树上确有条目才 bump");
        let bump_at = body
            .find("render_spatial_epoch_bump()")
            .expect("确有条目时必须先提交 epoch bump");
        let edges_at = body
            .find("lanes.run_all(statements, \"delete room membership\").await?")
            .expect("边分到各条写道上删");
        let evict_at = body.find("remove_by_refnos").expect("摘树缺失");
        let dirty_at = body.find("mark_aabb_tree_dirty").expect("标脏缺失");
        assert!(
            serial_at < lock_at && lock_at < probe_at,
            "锁序 SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE，探测在锁下: {body}"
        );
        assert!(probe_at < gate_at && gate_at < bump_at, "bump 与否由锁下那一个快照裁决: {body}");
        assert!(bump_at < edges_at && edges_at < evict_at && evict_at < dirty_at, "bump 先提交，再删边，然后摘树、标脏: {body}");
        assert_eq!(
            body.matches("lock_spatial_serial().await").count(),
            1,
            "{body}"
        );
        assert_eq!(
            body.matches("GLOBAL_AABB_TREE.write().await").count(),
            1,
            "{body}"
        );
        assert!(
            body.contains("render_room_membership_delete(&pe_keys)")
                && !body.contains("render_room_membership_delete_transaction(&"),
            "写道上发的是不带 bump 的那一份: {body}"
        );
        let entry = source
            .split_once("async fn delete_room_membership(")
            .expect("delete_room_membership must exist")
            .1
            .split_once("async fn delete_room_membership_on_lanes(")
            .expect("the lane path follows").0;
        let few_at = entry
            .find("refnos.len() > chunk_size")
            .expect("只有一块不走写道");
        let lanes_at = entry
            .find("model_write_lanes::lanes().await")
            .expect("再问有没有写道");
        let retire_at = entry
            .find("model_write_lanes::retire(&lanes, &error)")
            .expect("写道上出错就收掉");
        let fallback_at = entry
            .find("delete_room_membership_in_transactions(refnos, chunk_size).await")
            .expect("退回共享连接按块删");
        assert!(few_at < lanes_at && lanes_at < retire_at && retire_at < fallback_at, "{entry}");
    }

    #[test]
    fn cascade_delete_keeps_the_edge_delete_and_refcount_gc_in_one_transaction() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        crate::data_interface::statement_check::validate_scoped_delete_transaction(&sql)
            .expect("级联删除必须能进入暂存 journal");

        assert!(sql.starts_with("BEGIN TRANSACTION;"), "{sql}");
        assert!(sql.ends_with("COMMIT TRANSACTION;"), "{sql}");
        assert!(
            sql.contains("delete pe:7997_1->tubi_relate;"),
            "BRAN cleanup must remove its straight-run edges: {sql}"
        );
        // The GC condition reads the edge this block just deleted, so a commit
        let delete_at = sql
            .find("delete from inst_relate:7997_1")
            .expect("edge delete");
        let gc_at = sql
            .find("array::len($old_inst<-inst_relate)")
            .expect("gc guard");
        assert!(delete_at < gc_at, "{sql}");
        assert!(
            sql.find("let $old_inst").expect("binding") < delete_at,
            "{sql}"
        );
    }

    #[test]
    fn cascade_delete_reclaims_inst_info_even_without_geo_relate_edges() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        let explicit_gc_at = sql
            .find("delete $old_inst;")
            .expect("inst_info must be deleted explicitly, not via geo_relate rows");
        let guard_at = sql
            .find("array::len($old_inst<-inst_relate)")
            .expect("gc guard");
        let geo_rows_at = sql
            .find("from $old_inst->geo_relate")
            .expect("geo triple cleanup");
        assert!(guard_at < explicit_gc_at, "{sql}");
        assert!(geo_rows_at < explicit_gc_at, "{sql}");
        assert!(
            !sql.contains("[out, id, in]"),
            "inst_info must not ride the geo_relate triple delete: {sql}"
        );
    }

    /// 共享的 `inst_geo` 不许跟着 `inst_info` 一起删。
    /// 守卫只数 `inst_info` 自己的引用（`<-inst_relate`），数不到谁还指着那块几何。
    /// `TUBI_GEO_HASH` / `BOXI_GEO_HASH` 是全局常量，全项目所有管段共用一个单位圆柱。
    #[test]
    fn cascade_delete_never_reclaims_shared_content_addressed_geometry() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        assert!(
            sql.contains("from $old_inst->geo_relate"),
            "边本身仍要清: {sql}"
        );
        assert!(
            !sql.contains("[out, id]"),
            "geo_relate 的 out 端是共享的 inst_geo，不得随边一起删: {sql}"
        );
        assert!(
            sql.contains("delete $old_inst;"),
            "inst_info 仍按引用计数回收，它的引用集就是 <-inst_relate: {sql}"
        );
    }

    /// `room_relate` 入边，作为面板还有出边和 `room_panel_relate`。少清一个方向，
    /// 房间归属就会留下指向已删元素的悬空边，而 `fn::room_relate_of` 照样会把它取出来。
    #[test]
    fn deleting_an_element_clears_room_membership_in_both_directions() {
        let sql =
            render_room_membership_delete(&["pe:7997_1".to_string(), "pe:7997_2".to_string()]);

        for table in ["room_relate", "room_panel_relate"] {
            for key in ["pe:7997_1", "pe:7997_2"] {
                assert!(sql.contains(&format!("{key}<->{table}")), "{table} 的两个方向都要取到: {sql}");
            }
        }
        assert!(!sql.contains(" OR out IN ["), "{sql}");
        crate::data_interface::statement_check::validate_statement(&sql)
            .unwrap_or_else(|error| panic!("房间归属清理必须能进 journal：{error}\n{sql}"));
    }

    /// 级联删除只发给有东西可删的构件（2026-12-01 方案 A2）：还留着 `inst_relate` 行的，或者名下还有管身
    #[tokio::test]
    async fn cascade_targets_are_exactly_the_elements_the_cascade_would_change() {
        let setup = "CREATE pe:24383_81000 SET deleted = false;
            CREATE pe:24383_81001 SET deleted = false;
            CREATE pe:24383_81002 SET deleted = false;
            CREATE pe:24383_81003 SET deleted = false;
            CREATE pe:24383_81004 SET deleted = true;
            CREATE pe:24383_81099 SET deleted = false;
            CREATE inst_info:zz_shared SET n = 1;
            CREATE inst_info:zz_own4 SET n = 1;
            CREATE inst_info:zz_other SET n = 1;
            INSERT RELATION INTO inst_relate [
                { id: inst_relate:24383_81001, in: pe:24383_81001, out: inst_info:zz_shared },
                { id: inst_relate:24383_81002, in: pe:24383_81002, out: inst_info:zz_shared },
                { id: inst_relate:24383_81004, in: pe:24383_81004, out: inst_info:zz_own4 },
                { id: inst_relate:24383_81099, in: pe:24383_81099, out: inst_info:zz_other }
            ] RETURN NONE;
            INSERT RELATION INTO geo_relate [
                { id: geo_relate:zz_shared_0, in: inst_info:zz_shared, out: inst_geo:zz_g1 },
                { id: geo_relate:zz_own4_0, in: inst_info:zz_own4, out: inst_geo:zz_g1 },
                { id: geo_relate:zz_other_0, in: inst_info:zz_other, out: inst_geo:zz_g1 }
            ] RETURN NONE;
            INSERT RELATION INTO tubi_relate [
                { id: tubi_relate:zz_81000_0, in: pe:24383_81000, out: inst_info:zz_tube_a },
                { id: tubi_relate:zz_81006_0, in: pe:24383_81006, out: inst_info:zz_tube_b },
                { id: tubi_relate:zz_81099_0, in: pe:24383_81099, out: inst_info:zz_tube_c }
            ] RETURN NONE;";
        let elements = [
            "24383/81000",
            "24383/81001",
            "24383/81002",
            "24383/81003",
            "24383/81004",
            "24383/81005",
            "24383/81006",
        ]
        .map(RefnoEnum::from);
        let dump = "SELECT * FROM inst_relate ORDER BY id; SELECT * FROM tubi_relate ORDER BY id; \
                    SELECT * FROM inst_info ORDER BY id; SELECT * FROM geo_relate ORDER BY id;";

        let mut left = Vec::new();
        for filtered in [false, true] {
            let db = mem_db().await;
            db.query(setup).await.unwrap().check().unwrap();
            let targets = if filtered {
                let targets = cascade_delete_targets(ReadVia::Connection(&db), &elements)
                    .await
                    .unwrap();
                assert_eq!(
                    targets,
                    [
                        "24383/81000",
                        "24383/81001",
                        "24383/81002",
                        "24383/81004",
                        "24383/81006"
                    ]
                    .map(RefnoEnum::from).to_vec(),
                    "有行或有管身出边的才是目标，顺序与传入一致"
                );
                targets
            } else {
                elements.to_vec()
            };
            for refno in targets {
                db.query(render_cascade_delete(
                    &refno.to_inst_relate_key(),
                    &refno.to_pe_key(),
                ))
                .await
                .unwrap()
                .check()
                .unwrap();
            }
            let mut response = db.query(dump).await.unwrap().check().unwrap();
            left.push(
                (0..4)
                    .map(|index| {
                        response
                            .take::<surrealdb::Value>(index)
                            .unwrap()
                            .to_string()
                    })
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(left[0], left[1], "筛过与逐个都发，库里剩下的必须一样");
        let [relates, tubes, infos, geos] = left[1].as_slice() else {
            panic!("四张表各一份");
        };
        assert!(
            relates.contains("24383_81099") && !relates.contains("24383_8100"),
            "名单里的行都删了，名单外的那一行还在: {relates}"
        );
        assert!(
            tubes.contains("zz_81099_0")
                && !tubes.contains("zz_81000_0")
                && !tubes.contains("zz_81006_0"),
            "名单里的管身出边都删了（含 pe 行不在的那一个）: {tubes}"
        );
        assert!(
            infos.contains("zz_other")
                && !infos.contains("zz_shared")
                && !infos.contains("zz_own4"),
            "两个构件共用的 inst_info 在第二个也删掉之后回收: {infos}"
        );
        assert!(
            geos.contains("zz_other_0")
                && !geos.contains("zz_shared_0")
                && !geos.contains("zz_own4_0"),
            "{geos}"
        );
    }

    #[tokio::test]
    async fn bulk_reads_come_back_in_order_and_fall_back_to_the_shared_connection_mid_way() {
        use crate::fast_model::model_write_lanes::WriteLanes;

        // 两只互不相通的库：同名函数在「写道」那只回 lane、在「共享」那只回 shared；`only_shared` 只有共享那只认得。
        let shared = mem_db().await;
        shared
            .query(
                "DEFINE FUNCTION fn::origin() { RETURN 'shared'; };
                 DEFINE FUNCTION fn::only_shared() { RETURN 'shared-only'; };",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let lane_db = mem_db().await;
        lane_db
            .query("DEFINE FUNCTION fn::origin() { RETURN 'lane'; };")
            .await
            .unwrap()
            .check()
            .unwrap();
        let lanes = WriteLanes::from_connections(vec![lane_db.clone(), lane_db]);
        assert_eq!(lanes.read_batch_len(), 8, "两条写道、一批四轮");

        async fn origins(
            db: &Surreal<Any>,
            lanes: Option<&WriteLanes>,
            statements: &[String],
        ) -> (Vec<String>, Option<anyhow::Error>) {
            let mut seen = Vec::new();
            let mut absorb = |index: usize,
                              response: Result<surrealdb::Response, surrealdb::Error>|
             -> anyhow::Result<()> {
                assert_eq!(index, seen.len(), "按发出的顺序、每句一次");
                let origin: Option<String> = response?.check()?.take(0)?;
                seen.push(origin.unwrap_or_default());
                Ok(())
            };
            let lane_error = read_in_order_on(db, lanes, statements, &mut absorb)
                .await
                .unwrap();
            (seen, lane_error)
        }

        let plain = vec!["RETURN fn::origin();".to_owned(); 20];
        let (seen, lane_error) = origins(&shared, None, &plain).await;
        assert_eq!(seen, vec!["shared"; 20]);
        assert!(lane_error.is_none());
        let (seen, lane_error) = origins(&shared, Some(&lanes), &plain).await;
        assert_eq!(seen, vec!["lane"; 20]);
        assert!(lane_error.is_none());

        let mut mixed = plain.clone();
        mixed[10] = "RETURN fn::only_shared();".to_owned();
        let (seen, lane_error) = origins(&shared, Some(&lanes), &mixed).await;
        let mut expected = vec!["lane"; 8];
        expected.extend(["shared"; 12]);
        expected[10] = "shared-only";
        assert_eq!(seen, expected);
        let lane_error = lane_error.expect("写道上的错带回给调用方");
        assert!(
            format!("{lane_error:#}").contains("only_shared"),
            "{lane_error:#}"
        );
        let broken = vec!["RETURN 1;".to_owned(), "THROW 'no such row';".to_owned()];
        let mut failures = 0;
        let mut tolerant = |_: usize,
                            response: Result<surrealdb::Response, surrealdb::Error>|
         -> anyhow::Result<()> {
            if response.and_then(surrealdb::Response::check).is_err() {
                failures += 1;
            }
            Ok(())
        };
        read_in_order_on(&shared, None, &broken, &mut tolerant)
            .await
            .unwrap();
        assert_eq!(failures, 1);
    }

    #[test]
    fn bulk_reads_borrow_the_lanes_only_for_durable_reads_with_enough_statements() {
        let source = include_str!("helper.rs")
            .replace("\r\n", "\n")
            .split_once("\n#[cfg(test)]")
            .expect("测试在生产代码之后").0.to_owned();
        let entry = source
            .split_once("pub(crate) async fn read_in_order(")
            .expect("read_in_order")
            .1
            .split_once("\n}\n")
            .expect("read_in_order ends").0;
        let asked = entry
            .find("ReadVia::Durable if statements.len() >= LANE_READS_AT =>")
            .expect("持久层、语句够多才问有没有写道");
        let lanes_at = entry
            .find("model_write_lanes::lanes().await")
            .expect("问写道");
        let retire_at = entry
            .find("model_write_lanes::retire(lanes, &error)")
            .expect("写道上出过错就收掉");
        assert!(asked < lanes_at && lanes_at < retire_at, "{entry}");
        assert_eq!(LANE_READS_AT, 32);
        assert_eq!(
            source.matches(".buffered(").count(),
            1,
            "同时在飞几句只在 read_in_order_on 一处定"
        );
        for step in [
            "async fn cascade_delete_targets(",
        ] {
            let body = source
                .split_once(step)
                .unwrap_or_else(|| panic!("{step}"))
                .1
                .split_once("\n}\n")
                .expect("函数结束").0;
            assert!(body.contains("read_in_order(via, statements, "), "{step}");
        }
    }

    #[test]
    fn expanded_cleanup_filters_the_cascade_but_not_the_room_membership() {
        let source = include_str!("helper.rs");
        let body = source
            .split_once("pub(crate) async fn delete_inst_relate_elements(")
            .expect("delete_inst_relate_elements exists")
            .1
            .split_once("async fn cascade_delete_targets(")
            .expect("the target probe follows").0;
        let probe_at = body
            .find("cascade_delete_targets(ReadVia::Durable, &elements)")
            .expect("问的与删的是同一个库（持久层；构件多时分到写道上问）");
        let cascade_at = body
            .find("delete_inst_relate_cascade(&targets, chunk_size)")
            .expect("级联删除只发给目标");
        let room_at = body
            .find("delete_room_membership(&elements, chunk_size)")
            .expect("房间归属按整份名单清");
        assert!(probe_at < cascade_at && cascade_at < room_at, "{body}");

        let probe =
            render_cascade_target_probe(&[RefnoEnum::from("7997/1"), RefnoEnum::from("7997/2")]);
        for key in ["7997/1", "7997/2"] {
            let refno = RefnoEnum::from(key);
            assert!(
                probe.contains(&refno.to_inst_relate_key()) && probe.contains(&refno.to_pe_key()),
                "问法与删法同一套寻址: {probe}"
            );
        }
        assert!(
            probe.contains("WHERE record::exists(id);")
                && probe.contains("SELECT VALUE in FROM tubi_relate WHERE in IN ["),
            "{probe}"
        );
    }

    #[tokio::test]
    async fn cascade_target_probe_plans_through_tubi_relate_in_index() {
        let db = mem_db().await;
        db.query(
            "DEFINE TABLE tubi_relate SCHEMALESS;\n\
             DEFINE INDEX idx_tubi_relate_in ON TABLE tubi_relate COLUMNS in;\n\
             INSERT RELATION INTO tubi_relate [\
               { id: tubi_relate:[pe:24383_81000, 0], in: pe:24383_81000, out: inst_info:zz_tube_a }\
             ] RETURN NONE;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let sql =
            render_cascade_target_probe(&[RefnoEnum::from("24383/81000"), RefnoEnum::from("24383/81001")]);
        let tubi_stmt = sql
            .lines()
            .nth(1)
            .expect("second statement queries tubi_relate")
            .trim_end_matches(';');
        let mut response = db
            .query(format!("{tubi_stmt} EXPLAIN FULL;"))
            .await
            .unwrap()
            .check()
            .unwrap();
        let plan = response.take::<surrealdb::Value>(0).unwrap().to_string();
        assert!(
            !plan.contains("Iterate Table") && plan.contains("idx_tubi_relate_in"),
            "tubi_relate cascade probe must use idx_tubi_relate_in without table scan: {plan}"
        );
        let hits = cascade_delete_targets(
            ReadVia::Connection(&db),
            &[RefnoEnum::from("24383/81000"), RefnoEnum::from("24383/81001")],
        )
        .await
        .unwrap();
        assert_eq!(hits, vec![RefnoEnum::from("24383/81000")]);
    }

    #[tokio::test]
    async fn delete_rejects_zero_chunk_size() {
        let error = delete_inst_relate_cascade(&[RefnoEnum::from("1/1")], 0)
            .await
            .expect_err("zero chunk size must not panic");
        assert!(error.to_string().contains("chunk_size"));
    }

    /// 两台 `mem://` 库的最终 `inst_relate` / `inst_info` / `geo_relate` / `inst_geo` /
    /// `pe` / `pe_owner` 行集合逐表相等——后代再单排一条只是重复劳动（生产计划层
    #[tokio::test]
    async fn delete_cleanup_rows_are_equivalent_with_or_without_the_descendant_item() {
        let zone = RefnoEnum::from(aios_core::RefU64((7997u64 << 32) | 1));
        let equi = RefnoEnum::from(aios_core::RefU64((7997u64 << 32) | 2));
        let nozz = RefnoEnum::from(aios_core::RefU64((7997u64 << 32) | 3));
        let sibling = RefnoEnum::from(aios_core::RefU64((7997u64 << 32) | 4));
        let nephew = RefnoEnum::from(aios_core::RefU64((7997u64 << 32) | 5));

        // 建一台「初始全量落过库」的 mem 库：pe_owner 属主图 +
        // 每个元素 inst_relate → inst_info → geo_relate → inst_geo 一份模型行。
        async fn seed_model_db(pairs: &[(RefnoEnum, Option<RefnoEnum>)]) -> Surreal<Any> {
            let db = surrealdb::engine::any::connect("mem://")
                .await
                .expect("mem db");
            db.use_ns("c2_3").use_db("model").await.expect("ns/db");
            for (el, owner) in pairs.iter().copied() {
                let info_key = el.to_pe_key().replacen("pe:", "inst_info:", 1);
                let geo_key = format!("inst_geo:mesh_{}", el.refno());
                let mut sql = format!(
                    "CREATE {}; CREATE {info_key};\n\
                     RELATE {}->{}->{info_key};\n\
                     CREATE {geo_key}; RELATE {info_key}->geo_relate->{geo_key};",
                    el.to_pe_key(),
                    el.to_pe_key(),
                    el.to_inst_relate_key()
                );
                if let Some(owner) = owner {
                    sql.push_str(&format!(
                        "\nRELATE {}->pe_owner->{};",
                        el.to_pe_key(),
                        owner.to_pe_key()
                    ));
                }
                db.query(&sql)
                    .await
                    .expect("seed")
                    .check()
                    .expect("seed sql");
            }
            db
        }

        /// 节点表按行 id 对拍；边表（`geo_relate`/`pe_owner`）的 id 是 RELATE 现场
        async fn dump(db: &Surreal<Any>, table: &str) -> Vec<String> {
            let value = if ["geo_relate", "pe_owner"].contains(&table) {
                format!("SELECT VALUE string::concat(<string>in, '->', <string>out) FROM {table};")
            } else {
                format!("SELECT VALUE <string>id FROM {table};")
            };
            let mut response = db
                .query(&value)
                .await
                .expect("dump")
                .check()
                .expect("dump sql");
            let mut ids: Vec<String> = response.take(0).expect("dump rows");
            ids.sort();
            ids
        }
        let pairs = [
            (zone, None),
            (equi, Some(zone)),
            (nozz, Some(equi)),
            (sibling, Some(zone)),
            (nephew, Some(sibling)),
        ];
        let db_single = seed_model_db(&pairs).await;
        let db_double = seed_model_db(&pairs).await;

        let single = crate::data_interface::pe_hierarchy::subtree_refnos_from(&db_single, &[equi])
            .await
            .expect("collect single");
        let double = crate::data_interface::pe_hierarchy::subtree_refnos_from(&db_double, &[equi, nozz])
            .await
            .expect("collect double");
        assert_eq!(single, HashSet::from([equi, nozz]), "父项一条要覆盖整棵被删子树");
        assert_eq!(single, double, "多排一条后代项不得改变被删集合");

        // 与 `delete_inst_relate_cascade` 同一路径逐 refno 渲级联删除（它内部就是
        for (db, refnos) in [(&db_single, &single), (&db_double, &double)] {
            let mut ordered: Vec<RefnoEnum> = refnos.iter().copied().collect();
            ordered.sort();
            for refno in ordered {
                db.query(render_cascade_delete(
                    &refno.to_inst_relate_key(),
                    &refno.to_pe_key(),
                ))
                .await
                .expect("cascade delete")
                .check()
                .expect("cascade delete sql");
            }
        }
        for table in [
            "inst_relate",
            "inst_info",
            "geo_relate",
            "inst_geo",
            "pe",
            "pe_owner",
        ] {
            assert_eq!(
                dump(&db_single, table).await,
                dump(&db_double, table).await,
                "{table} 两条 DeleteCleanup 与一条的最终行集合必须相同"
            );
        }
        for (el, alive) in [
            (sibling, true),
            (nephew, true),
            (equi, false),
            (nozz, false),
        ] {
            let remaining = dump(&db_single, "inst_info")
                .await
                .into_iter()
                .any(|id| id.contains(&el.refno().to_string()));
            assert_eq!(remaining, alive, "{} 的 inst_info 行残留状态不对", el.to_pdms_str());
        }
    }
}
