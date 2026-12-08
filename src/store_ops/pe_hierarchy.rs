use std::collections::{BTreeSet, HashMap, HashSet};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::sql::Thing;

pub(crate) use super::read_via::{ReadVia, SUBTREE_QUERY_BATCH, read_in_order};
use crate::e3d_direct::primitives::pe_thing_to_refno;
use super::tree_idx;

const INDEX_SUBTREE_ROOTS: usize = 64;
const DELETED_MEMBERS_QUERY_NODES: usize = 32;


fn no_data_batch_running() -> bool {
    !crate::store_ops::task_registry::TaskRegistry::global().has_running_data_batch()
}

pub(crate) async fn subtree_refnos(refnos: &[RefnoEnum]) -> anyhow::Result<HashSet<RefnoEnum>> {
    subtree_refnos_via(
        ReadVia::Connection(&*SUL_DB),
        refnos,
        no_data_batch_running(),
    )
    .await
}

pub(crate) async fn subtree_refnos_from(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    subtree_refnos_via(ReadVia::Connection(db), refnos, true).await
}

pub(crate) async fn subtree_refnos_durable(
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    subtree_refnos_via(ReadVia::Durable, refnos, no_data_batch_running()).await
}

/// 仅沿 `pe_owner` 边按层走，专门用于 `/api/v1/dbnums/{dbnum}/tree-index` 对拍。
pub async fn subtree_refnos_by_edges_from(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    subtree_refnos_via(ReadVia::Connection(db), refnos, false).await
}

/// 尝试从 `tree_idx` 一次取回子树及生成根解析图；批写进行中或索引不可用时返回 `Ok(None)`。
pub(crate) async fn subtree_with_generation_context_on(
    db: &Surreal<Any>,
    root: RefU64,
) -> anyhow::Result<Option<tree_idx::SubtreeGenerationContext>> {
    let refno = RefnoEnum::from(root);
    if !no_data_batch_running()
        || !tree_idx::index_reads_enabled()
        || !refno.is_valid()
        || !refno.is_latest()
    {
        return Ok(None);
    }
    tree_idx::subtree_with_generation_context_on(db, root).await
}

pub(crate) async fn resolve_nodes_for_generation_roots_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<Option<HashMap<RefU64, (Option<RefU64>, String)>>> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return Ok(None);
    }
    tree_idx::resolve_nodes_for_generation_roots_on(db, refnos).await
}

pub(crate) async fn deep_children_by_noun_filter_inst_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: &[&str],
    skip_exist: bool,
) -> anyhow::Result<BTreeSet<RefnoEnum>> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return aios_core::query_multi_deep_versioned_children_filter_inst(
            refnos, nouns, skip_exist,
        )
        .await;
    }
    tree_idx::deep_children_by_noun_filter_inst_on(db, refnos, nouns, skip_exist).await
}

pub(crate) async fn multi_filter_deep_children_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: &[&str],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return aios_core::query_multi_filter_deep_children(refnos, nouns).await;
    }
    tree_idx::multi_filter_deep_children_on(db, refnos, nouns).await
}

pub(crate) async fn equip_targets_batch_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    max_depth: usize,
    max_roots: usize,
) -> anyhow::Result<(Vec<(RefU64, String)>, Vec<RefnoEnum>)> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return Ok((Vec::new(), roots.to_vec()));
    }
    tree_idx::equip_targets_batch_on(db, roots, max_depth, max_roots).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn subtree_depth_nouns_batch_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    min_depth: usize,
    max_depth: usize,
    nouns: Option<&[&str]>,
    max_roots: usize,
    respect_staging: bool,
    require_live_depth1_parent: bool,
) -> anyhow::Result<(HashMap<RefnoEnum, Vec<RefU64>>, Vec<RefnoEnum>)> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return Ok((HashMap::new(), roots.to_vec()));
    }
    tree_idx::subtree_depth_nouns_batch_on(
        db,
        roots,
        min_depth,
        max_depth,
        nouns,
        max_roots,
        respect_staging,
        require_live_depth1_parent,
    )
    .await
}

pub(crate) async fn visible_inst_refnos_on(
    db: &Surreal<Any>,
    root: RefnoEnum,
) -> anyhow::Result<Option<Vec<RefnoEnum>>> {
    if !no_data_batch_running() || !tree_idx::index_reads_enabled() {
        return Ok(None);
    }
    tree_idx::visible_inst_refnos_on(db, root).await
}

async fn subtree_refnos_via(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    ask_index: bool,
) -> anyhow::Result<HashSet<RefnoEnum>> {
    let mut all: HashSet<RefnoEnum> = refnos.iter().copied().collect();
    let by_edges = if ask_index {
        subtrees_by_index_into(via.connection(), refnos, &mut all).await
    } else {
        refnos.to_vec()
    };
    crate::bench_probe::note(|| {
        format!(
            "collect_pe_subtree roots={} by_index={} by_edges={} ask_index={ask_index}",
            refnos.len(),
            refnos.len() - by_edges.len(),
            by_edges.len()
        )
    });
    walk_pe_owner_edges_via(via, by_edges, &mut all).await?;
    Ok(all)
}

async fn subtrees_by_index_into(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    all: &mut HashSet<RefnoEnum>,
) -> Vec<RefnoEnum> {
    if !tree_idx::index_reads_enabled() || refnos.len() > INDEX_SUBTREE_ROOTS {
        return refnos.to_vec();
    }
    match tree_idx::subtrees_on(db, refnos, INDEX_SUBTREE_ROOTS).await {
        Ok((hits, by_edges)) => {
            all.extend(hits.into_iter().map(RefnoEnum::from));
            by_edges
        }
        Err(error) => {
            log::warn!("[tree_idx] 批量按索引取子树出错，改沿 pe_owner 走: {error:#}");
            refnos.to_vec()
        }
    }
}

async fn walk_pe_owner_edges_via(
    via: ReadVia<'_>,
    mut frontier: Vec<RefnoEnum>,
    all: &mut HashSet<RefnoEnum>,
) -> anyhow::Result<()> {
    while !frontier.is_empty() {
        let mut next = Vec::new();
        let statements = frontier
            .chunks(SUBTREE_QUERY_BATCH)
            .map(|chunk| {
                let pe_keys = chunk
                    .iter()
                    .map(|r| r.to_pe_key())
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "array::distinct(array::flatten(SELECT VALUE <-pe_owner.in FROM [{pe_keys}]));"
                )
            })
            .collect::<Vec<_>>();
        read_in_order(via, statements, |_, response| {
            let mut response = response?.check()?;
            for value in response.take::<Vec<Thing>>(0)? {
                let refno = pe_thing_to_refno(value)?;
                if all.insert(refno) {
                    next.push(refno);
                }
            }
            Ok(())
        })
        .await?;
        frontier = next;
    }

    Ok(())
}

pub(crate) async fn ancestor_refnos_from(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    let mut all: HashSet<RefnoEnum> = refnos.iter().copied().collect();
    let mut frontier = Vec::new();
    if tree_idx::index_reads_enabled() && !refnos.is_empty() {
        for chunk in refnos.chunks(SUBTREE_QUERY_BATCH) {
            match tree_idx::batch_ancestors_on(db, chunk, SUBTREE_QUERY_BATCH).await {
                Ok((hits, rest)) => {
                    all.extend(hits);
                    frontier.extend(rest);
                }
                Err(error) => {
                    log::warn!(
                        "[tree_idx] ancestor_refnos_from 批量查询出错，改沿 pe_owner 走: {error:#}"
                    );
                    frontier.extend_from_slice(chunk);
                }
            }
        }
    } else {
        frontier.extend_from_slice(refnos);
    }

    while !frontier.is_empty() {
        let mut next = Vec::new();
        for chunk in frontier.chunks(SUBTREE_QUERY_BATCH) {
            let pe_keys = chunk
                .iter()
                .map(|r| r.to_pe_key())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "array::distinct(array::flatten(SELECT VALUE ->pe_owner.out FROM [{pe_keys}]));"
            );
            let mut response = db.query(&sql).await?.check()?;
            for value in response.take::<Vec<Thing>>(0)? {
                let refno = pe_thing_to_refno(value)?;
                if all.insert(refno) {
                    next.push(refno);
                }
            }
        }
        frontier = next;
    }

    Ok(all)
}

/// 自己连同祖先的 noun 列表（优先层级索引，不可用或失败时回退 `aios_core::get_ancestor_types`）。
pub(crate) async fn ancestor_types_or_fallback(refno: RefnoEnum) -> anyhow::Result<Vec<String>> {
    if let Some(types) = ancestor_types(refno).await {
        return Ok(types);
    }
    aios_core::get_ancestor_types(refno).await
}

/// 自己连同祖先的 noun 列表（自己在前，不含 WORL），索引不可用或 staging 读作用域内返回 `None`。
pub(crate) async fn ancestor_types(refno: RefnoEnum) -> Option<Vec<String>> {
    if aios_core::rs_surreal::staging::active_staging_reads().is_some() {
        return None;
    }
    ancestor_types_on(&SUL_DB, refno).await
}

pub(crate) async fn ancestor_types_on(db: &Surreal<Any>, refno: RefnoEnum) -> Option<Vec<String>> {
    if !(refno.is_valid() && refno.is_latest()) {
        return None;
    }
    match tree_idx::indexed_ancestors_on(db, refno.refno()).await {
        Ok(chain) => chain.map(|chain| chain.into_iter().map(|(_, noun)| noun).collect()),
        Err(error) => {
            log::warn!("[tree_idx] 按索引取 {refno} 的祖先类型出错，改问 aios_core: {error:#}");
            None
        }
    }
}

/// 按类型过滤祖先链（先走层级索引，不可用或失败时回退 `aios_core::query_filter_ancestors`）。
pub(crate) async fn filter_ancestors_by_type(
    refno: RefnoEnum,
    types: &[&str],
) -> anyhow::Result<Vec<RefnoEnum>> {
    if aios_core::rs_surreal::staging::active_staging_reads().is_none() {
        if let Some(found) = filter_ancestors_by_type_on(&SUL_DB, refno, types).await? {
            return Ok(found);
        }
    }
    aios_core::query_filter_ancestors(refno, types).await
}

pub(crate) async fn filter_ancestors_by_type_on(
    db: &Surreal<Any>,
    refno: RefnoEnum,
    types: &[&str],
) -> anyhow::Result<Option<Vec<RefnoEnum>>> {
    if !(refno.is_valid() && refno.is_latest()) {
        return Ok(None);
    }
    let chain = match tree_idx::indexed_ancestor_refnos_on(db, refno.refno()).await {
        Ok(Some(chain)) => chain,
        Ok(None) => return Ok(None),
        Err(error) => {
            log::warn!("[tree_idx] 按索引取 {refno} 的祖先出错，改问 aios_core: {error:#}");
            return Ok(None);
        }
    };
    let keys = chain
        .iter()
        .map(RefU64::to_pe_key)
        .collect::<Vec<_>>()
        .join(",");
    let types = types
        .iter()
        .map(|noun| format!("'{noun}'"))
        .collect::<Vec<_>>()
        .join(",");
    let mut response = db
        .query(format!(
            "select value refno from [{keys}] where refno.TYPE in [{types}] or refno.TYPEX in [{types}]"
        ))
        .await?
        .check()?;
    Ok(Some(response.take(0)?))
}

/// 从 `tree_idx` 尝试读取不超过 `max_depth` 跳的祖先 RefU64 链，出错时打警告并返回 `None` 回退沿 `owner` 走。
pub(crate) async fn indexed_ancestor_refnos_capped_on(
    db: &Surreal<Any>,
    start: RefU64,
    max_depth: usize,
) -> Option<Vec<RefU64>> {
    match tree_idx::indexed_ancestor_refnos_on(db, start).await {
        Ok(indexed) => indexed.filter(|indexed| indexed.len() < max_depth),
        Err(error) => {
            log::warn!("[tree_idx] 按索引取 {start} 的祖先出错，改沿 owner 走: {error:#}");
            None
        }
    }
}

pub(crate) async fn deleted_geometry_members_under_on(
    db: &Surreal<Any>,
    nodes: &[RefnoEnum],
) -> anyhow::Result<Vec<RefnoEnum>> {
    deleted_geometry_members_under_via(ReadVia::Connection(db), nodes).await
}

pub(crate) async fn deleted_geometry_members_under_via(
    via: ReadVia<'_>,
    nodes: &[RefnoEnum],
) -> anyhow::Result<Vec<RefnoEnum>> {
    let mut queried = HashSet::new();
    let distinct = nodes
        .iter()
        .copied()
        .filter(|node| queried.insert(*node))
        .collect::<Vec<_>>();
    let statements = distinct
        .chunks(DELETED_MEMBERS_QUERY_NODES)
        .map(deleted_geometry_members_sql)
        .collect::<Vec<_>>();
    let mut members = HashSet::new();
    read_in_order(via, statements, |_, response| {
        let mut response = response?.check()?;
        for thing in response.take::<Vec<Thing>>(1)? {
            members.insert(pe_thing_to_refno(thing)?);
        }
        Ok(())
    })
    .await?;
    Ok(members.into_iter().collect())
}

fn deleted_geometry_members_sql(nodes: &[RefnoEnum]) -> String {
    let packed = nodes
        .iter()
        .map(|node| node.refno().0.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "LET $members = array::union(\
         (SELECT VALUE in FROM inst_relate WHERE anc CONTAINSANY [{packed}]), \
         (SELECT VALUE in FROM tubi_relate WHERE anc CONTAINSANY [{packed}]));\n\
         SELECT VALUE id FROM $members WHERE deleted = true;"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_ops::relate_delete::render_room_membership_delete;
    use crate::store_ops::tree_idx::{self, Reconciled};
    use crate::store_ops::write_state;
use aios_increment::write_state::WriteIntent;
    use surrealdb::engine::any::connect;

    async fn mem_db() -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("pe_hierarchy").use_db("test").await.expect("use ns/db");
        db
    }

    #[tokio::test]
    async fn subtrees_come_from_the_index_when_it_is_usable_and_from_the_edges_otherwise() {
        const DB: u32 = 7997;
        let at = |ref1: u32| RefU64::from_two_nums(DB | (1 << 13), ref1);
        let (world, site, zone) = (at(0), at(10), at(20));
        let (equi, pipe, gone) = (at(30), at(40), at(50));
        let kept = at(60);
        let row = |refno: RefU64, owner: Option<RefU64>, noun: &str, deleted: bool| {
            format!(
                "CREATE {} SET dbnum = {DB}, noun = '{noun}', owner = {}, deleted = {deleted};",
                refno.to_pe_key(),
                owner.map_or_else(|| "NONE".to_owned(), |owner| owner.to_pe_key()),
            )
        };
        let edge = |owner: RefU64, slot: usize, child: RefU64| {
            format!(
                "INSERT RELATION INTO pe_owner [{{ id: pe_owner:[{owner}, {slot}], in: {child}, out: {owner} }}];",
                owner = owner.to_pe_key(),
                child = child.to_pe_key(),
            )
        };
        let db = mem_db().await;
        let run = |sql: String| {
            let db = db.clone();
            async move {
                db.query(sql).await.unwrap().check().unwrap();
            }
        };
        run([
            row(world, None, "WORL", false),
            row(site, Some(world), "SITE", false),
            row(zone, Some(site), "ZONE", false),
            row(equi, Some(zone), "EQUI", false),
            row(pipe, Some(site), "PIPE", false),
            row(gone, Some(site), "ZONE", true),
            row(kept, Some(gone), "EQUI", false),
            edge(world, 0, site),
            edge(site, 0, zone),
            edge(site, 1, pipe),
            format!(
                "UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', \
                 applied_sesno = 5, sesno = 5;"
            ),
        ]
        .join("\n"))
        .await;
        let set = |refnos: &[RefU64]| {
            refnos
                .iter()
                .copied()
                .map(RefnoEnum::from)
                .collect::<HashSet<_>>()
        };
        let under_site = [RefnoEnum::from(site)];
        let by_edges = set(&[site, zone, pipe]);
        let by_index = set(&[site, zone, equi, pipe, kept]);
        assert_eq!(subtree_refnos_from(&db, &under_site).await.unwrap(), by_edges);
        assert!(matches!(
            tree_idx::reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Done(_)
        ));
        assert_eq!(subtree_refnos_from(&db, &under_site).await.unwrap(), by_index);
        assert_eq!(
            subtree_refnos_by_edges_from(&db, &under_site)
                .await
                .unwrap(),
            by_edges
        );
        assert_eq!(
            subtree_refnos_from(&db, &[RefnoEnum::from(zone), RefnoEnum::from(gone)])
                .await
                .unwrap(),
            set(&[zone, equi, gone])
        );
        let many = vec![RefnoEnum::from(site); INDEX_SUBTREE_ROOTS + 1];
        assert_eq!(subtree_refnos_from(&db, &many).await.unwrap(), by_edges);
        run(aios_increment::write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly)).await;
        assert_eq!(subtree_refnos_from(&db, &under_site).await.unwrap(), by_edges);
        run(aios_increment::write_state::render_mark_finished(DB)).await;
        assert_eq!(subtree_refnos_from(&db, &under_site).await.unwrap(), by_index);
    }

    #[tokio::test]
    async fn index_and_edge_fallback_produce_identical_ancestors_and_subtrees() {
        const DB: u32 = 7998;
        let at = |ref1: u32| RefU64::from_two_nums(DB | (1 << 13), ref1);
        let (world, site, zone, pipe, bran, elbo) = (at(0), at(10), at(20), at(30), at(40), at(50));
        let row = |refno: RefU64, owner: Option<RefU64>, noun: &str| {
            format!(
                "CREATE {} SET dbnum = {DB}, noun = '{noun}', owner = {}, deleted = false;",
                refno.to_pe_key(),
                owner.map_or_else(|| "NONE".to_owned(), |owner| owner.to_pe_key()),
            )
        };
        let edge = |owner: RefU64, slot: usize, child: RefU64| {
            format!(
                "INSERT RELATION INTO pe_owner [{{ id: pe_owner:[{owner}, {slot}], in: {child}, out: {owner} }}];",
                owner = owner.to_pe_key(),
                child = child.to_pe_key(),
            )
        };
        let db = mem_db().await;
        db.query(
            [
                row(world, None, "WORL"),
                row(site, Some(world), "SITE"),
                row(zone, Some(site), "ZONE"),
                row(pipe, Some(zone), "PIPE"),
                row(bran, Some(pipe), "BRAN"),
                row(elbo, Some(bran), "ELBO"),
                edge(world, 0, site),
                edge(site, 0, zone),
                edge(zone, 0, pipe),
                edge(pipe, 0, bran),
                edge(bran, 0, elbo),
                format!(
                    "UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', applied_sesno = 5, sesno = 5;"
                ),
            ]
            .join("\n"),
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let elbo_ref = [RefnoEnum::from(elbo)];
        let site_ref = [RefnoEnum::from(site)];
        let anc_fallback = ancestor_refnos_from(&db, &elbo_ref).await.unwrap();
        let sub_fallback = subtree_refnos_from(&db, &site_ref).await.unwrap();
        assert!(ancestor_types_on(&db, RefnoEnum::from(elbo)).await.is_none());

        assert!(matches!(
            tree_idx::reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Done(_)
        ));
        let anc_indexed = ancestor_refnos_from(&db, &elbo_ref).await.unwrap();
        let sub_indexed = subtree_refnos_from(&db, &site_ref).await.unwrap();
        let types_indexed = ancestor_types_on(&db, RefnoEnum::from(elbo)).await.expect("indexed types");

        assert_eq!(anc_indexed, anc_fallback);
        assert_eq!(sub_indexed, sub_fallback);
        assert_eq!(types_indexed, vec!["ELBO", "BRAN", "PIPE", "ZONE", "SITE"]);
    }

    #[tokio::test]
    async fn deleted_members_are_found_through_anc_after_owner_edges_are_gone() {
        let db = mem_db().await;
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .unwrap()
            .check()
            .unwrap();
        let pipe = "24383/71000";
        let bran = "24383/71001";
        let ftub = "24383/71002";
        let bend = "24383/71003";
        let moved = "24383/71004";
        let elsewhere = "24383/71005";
        let other_bran = "24383/71006";
        let anc = |chain: &[&str]| {
            chain
                .iter()
                .map(|raw| RefnoEnum::from(*raw).refno().0.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let setup = format!(
            "CREATE pe:24383_71001 SET deleted = true;
            CREATE pe:24383_71002 SET deleted = true;
            CREATE pe:24383_71003 SET deleted = true;
            CREATE pe:24383_71004 SET deleted = false;
            CREATE pe:24383_71005 SET deleted = true;
            INSERT RELATION INTO inst_relate [
                {{ id: inst_relate:24383_71002, in: pe:24383_71002, out: inst_info:zz_71002, anc: [{}] }},
                {{ id: inst_relate:24383_71003, in: pe:24383_71003, out: inst_info:zz_71003, anc: [{}] }},
                {{ id: inst_relate:24383_71004, in: pe:24383_71004, out: inst_info:zz_71004, anc: [{}] }},
                {{ id: inst_relate:24383_71005, in: pe:24383_71005, out: inst_info:zz_71005, anc: [{}] }}
            ] RETURN NONE;
            INSERT RELATION INTO tubi_relate [
                {{ id: tubi_relate:zz_71001_0, in: pe:24383_71001, out: inst_info:zz_tube_71001, anc: [{}] }}
            ] RETURN NONE;
            INSERT RELATION INTO room_relate [
                {{ id: room_relate:24383_10_24383_71002, in: pe:24383_10, out: pe:24383_71002, room_num: 'R1' }},
                {{ id: room_relate:24383_10_24383_71003, in: pe:24383_10, out: pe:24383_71003, room_num: 'R1' }},
                {{ id: room_relate:24383_10_24383_71004, in: pe:24383_10, out: pe:24383_71004, room_num: 'R1' }},
                {{ id: room_relate:24383_10_24383_71005, in: pe:24383_10, out: pe:24383_71005, room_num: 'R1' }}
            ] RETURN NONE;",
            anc(&[ftub, bran, pipe]),
            anc(&[bend, bran, pipe]),
            anc(&[moved, bran, pipe]),
            anc(&[elsewhere, other_bran, pipe]),
            anc(&[bran, pipe]),
        );
        db.query(setup).await.unwrap().check().unwrap();
        let node = RefnoEnum::from(bran);
        let sorted = |mut refnos: Vec<RefnoEnum>| {
            refnos.sort_by_key(RefnoEnum::to_string);
            refnos
        };

        let walked = subtree_refnos_from(&db, &[node]).await.unwrap();
        assert_eq!(walked, HashSet::from([node]));

        let found = deleted_geometry_members_under_on(&db, &[node])
            .await
            .unwrap();
        assert_eq!(
            sorted(found.clone()),
            sorted(vec![node, RefnoEnum::from(ftub), RefnoEnum::from(bend)])
        );
        let keys = walked
            .into_iter()
            .chain(found)
            .map(|refno| refno.to_pe_key())
            .collect::<Vec<_>>();
        db.query(render_room_membership_delete(&keys))
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut response = db
            .query("SELECT VALUE out FROM room_relate;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let left = response
            .take::<Vec<Thing>>(0)
            .unwrap()
            .into_iter()
            .map(|thing| pe_thing_to_refno(thing).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            sorted(left),
            sorted(vec![RefnoEnum::from(moved), RefnoEnum::from(elsewhere)])
        );

        let sql = deleted_geometry_members_sql(&[node]);
        for table in ["inst_relate", "tubi_relate"] {
            let select = format!(
                "SELECT VALUE in FROM {table} WHERE anc CONTAINSANY [{}]",
                node.refno().0
            );
            assert!(sql.contains(&format!("({select})")), "{sql}");
            let mut response = db
                .query(format!("{select} EXPLAIN FULL;"))
                .await
                .unwrap()
                .check()
                .unwrap();
            let plan = response.take::<surrealdb::Value>(0).unwrap().to_string();
            assert!(
                plan.contains(&format!("idx_{table}_anc")) && !plan.contains("Iterate Table"),
                "{plan}"
            );
        }
    }

    #[tokio::test]
    async fn deleted_members_under_the_generation_root_cover_sibling_subtrees() {
        let db = mem_db().await;
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .unwrap()
            .check()
            .unwrap();
        let stru = "24383/72000";
        let frmw_a = "24383/72001";
        let pane_a = "24383/72002";
        let frmw_b = "24383/72003";
        let pane_b = "24383/72004";
        let live = "24383/72005";
        let anc = |chain: &[&str]| {
            chain
                .iter()
                .map(|raw| RefnoEnum::from(*raw).refno().0.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let setup = format!(
            "CREATE pe:24383_72000 SET deleted = false;
            CREATE pe:24383_72001 SET deleted = true;
            CREATE pe:24383_72002 SET deleted = true;
            CREATE pe:24383_72003 SET deleted = true;
            CREATE pe:24383_72004 SET deleted = true;
            CREATE pe:24383_72005 SET deleted = false;
            INSERT RELATION INTO inst_relate [
                {{ id: inst_relate:24383_72002, in: pe:24383_72002, out: inst_info:zz_72002, anc: [{}] }},
                {{ id: inst_relate:24383_72004, in: pe:24383_72004, out: inst_info:zz_72004, anc: [{}] }},
                {{ id: inst_relate:24383_72005, in: pe:24383_72005, out: inst_info:zz_72005, anc: [{}] }}
            ] RETURN NONE;
            INSERT RELATION INTO room_relate [
                {{ id: room_relate:24383_10_24383_72002, in: pe:24383_10, out: pe:24383_72002, room_num: 'R1' }},
                {{ id: room_relate:24383_10_24383_72004, in: pe:24383_10, out: pe:24383_72004, room_num: 'R1' }},
                {{ id: room_relate:24383_10_24383_72005, in: pe:24383_10, out: pe:24383_72005, room_num: 'R1' }}
            ] RETURN NONE;",
            anc(&[pane_a, frmw_a, stru]),
            anc(&[pane_b, frmw_b, stru]),
            anc(&[live, stru]),
        );
        db.query(setup).await.unwrap().check().unwrap();
        let sorted = |mut refnos: Vec<RefnoEnum>| {
            refnos.sort_by_key(RefnoEnum::to_string);
            refnos
        };
        let first = RefnoEnum::from(frmw_a);
        let root = RefnoEnum::from(stru);

        let own = deleted_geometry_members_under_on(&db, &[first])
            .await
            .unwrap();
        assert_eq!(own, vec![RefnoEnum::from(pane_a)]);

        let found = deleted_geometry_members_under_on(&db, &[root, first, root])
            .await
            .unwrap();
        assert_eq!(
            sorted(found.clone()),
            sorted(vec![RefnoEnum::from(pane_a), RefnoEnum::from(pane_b)])
        );

        let mut many = (0..DELETED_MEMBERS_QUERY_NODES as u32 * 2 + 5)
            .map(|n| RefnoEnum::from(format!("24383/{}", 90_000 + n).as_str()))
            .collect::<Vec<_>>();
        many.push(root);
        many.insert(1, first);
        let spread = deleted_geometry_members_under_on(&db, &many).await.unwrap();
        assert_eq!(sorted(spread), sorted(found.clone()));
        let keys = std::iter::once(first)
            .chain(found)
            .map(|refno| refno.to_pe_key())
            .collect::<Vec<_>>();
        db.query(render_room_membership_delete(&keys))
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut response = db
            .query("SELECT VALUE out FROM room_relate;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let left = response
            .take::<Vec<Thing>>(0)
            .unwrap()
            .into_iter()
            .map(|thing| pe_thing_to_refno(thing).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(left, vec![RefnoEnum::from(live)]);
    }

    #[test]
    fn hierarchy_queries_preserve_read_in_order_contract() {
        let source = include_str!("pe_hierarchy.rs")
            .replace("\r\n", "\n")
            .split_once("\n#[cfg(test)]")
            .expect("测试在生产代码之后")
            .0
            .to_owned();
        for step in [
            "async fn walk_pe_owner_edges_via(",
            "pub(crate) async fn deleted_geometry_members_under_via(",
        ] {
            let body = source
                .split_once(step)
                .unwrap_or_else(|| panic!("{step}"))
                .1
                .split_once("\n}\n")
                .expect("函数结束")
                .0;
            assert!(body.contains("read_in_order(via, statements, "), "{step}");
        }
    }
}
