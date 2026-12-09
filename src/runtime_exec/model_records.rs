//! 模型记录查询的统一领域执行层：作用域展开、持久外读取、分页与分组聚合。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use aios_core::RefnoEnum;
use aios_core::pdms_types::RefU64;
use anyhow::Context;
use e3d_io::refno::RefNo;
use serde_json::{Value, json};

use crate::fast_model::e3d_model_service::E3dModelService;
use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
use crate::fast_model::model_read_pool::{self, ReadReport, ReadTally, ReadVia};
use crate::fast_model::model_record_reader::{
    self, ModelRecord, RecordWindow, ShadowedRoots,
};
use crate::fast_model::model_types::parse_refno;
use crate::fast_model::room_edge_recompute::required_room_generation;
use crate::model_domain::direct_tree::DirectTreeService;
use crate::model_domain::group_membership::{GroupScope, UnresolvedSlot};
use crate::model_domain::model_read_route::{ModelReadRoute, publication_policy, route_for};

/// 坏槽明细的线上形状：每项 `{ via, target, reason }`。
pub fn unresolved_slots_json(slots: &[UnresolvedSlot]) -> Vec<Value> {
    slots
        .iter()
        .map(|slot| {
            json!({
                "via": RefnoEnum::from(slot.via),
                "target": slot.target.map(RefnoEnum::from),
                "reason": slot.reason.as_str(),
            })
        })
        .collect()
}

/// 一页平铺记录：整批 `total`、这一页 `items`、下一页游标与逐根条数。
pub struct RecordsPage<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub next_cursor: Option<usize>,
    pub per_root_total: Vec<(String, usize)>,
}

/// 逐根记录按请求里根的顺序平铺；`cursor` 为跨根连续下标，`limit` 为总条数。
pub fn page_records_across_roots<T>(
    per_root: Vec<(String, Vec<T>)>,
    cursor: usize,
    limit: usize,
) -> RecordsPage<T> {
    let per_root_total = per_root
        .iter()
        .map(|(root, records)| (root.clone(), records.len()))
        .collect::<Vec<_>>();
    let total = per_root_total.iter().map(|(_, count)| count).sum::<usize>();
    let items = per_root
        .into_iter()
        .flat_map(|(_, records)| records)
        .skip(cursor)
        .take(limit)
        .collect::<Vec<T>>();
    let next = cursor.saturating_add(items.len());
    RecordsPage {
        items,
        total,
        next_cursor: (next < total).then_some(next),
        per_root_total,
    }
}

/// `/model/records` 把一个请求节点展开成的一次读（[`expand_requested_roots`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordRead {
    /// 整根：投影里有回执就读投影，否则冷读库。
    Root(RefNo),
    /// 投影里 `root` 这一根名下、`node` 以下的记录。
    UnderNode { root: RefNo, node: RefNo },
    /// 库上 `node` 名下、不在 `shadowed` 这些根名下的行（GitHub #407）。
    DurableOutside {
        node: RefNo,
        shadowed: Vec<RefNo>,
    },
}

impl RecordRead {
    pub fn projection_root(&self) -> Option<RefNo> {
        match self {
            Self::Root(root) | Self::UnderNode { root, .. } => Some(*root),
            Self::DurableOutside { .. } => None,
        }
    }
}

/// 每个请求节点展成要做的几次读，连同回读过持久层的请求节点名字。
pub fn expand_requested_roots(
    route: &ModelReadRoute,
    roots: &[String],
    parsed_roots: &[RefNo],
    has_receipt: impl Fn(RefNo) -> bool,
    receipt_roots_under: impl Fn(RefNo) -> Vec<RefNo>,
    receipt_root_above: impl Fn(RefNo) -> Option<RefNo>,
) -> (Vec<(String, Vec<RecordRead>)>, Vec<String>) {
    let durable_fallback = route.allows_durable_fallback();
    let mut durable_fallback_roots: Vec<String> = Vec::new();
    let mut expanded_roots = Vec::with_capacity(roots.len());
    for (name, root) in roots.iter().zip(parsed_roots) {
        let pieces = if route.is_database() || has_receipt(*root) {
            vec![RecordRead::Root(*root)]
        } else if let Some(generation_root) = receipt_root_above(*root) {
            vec![RecordRead::UnderNode {
                root: generation_root,
                node: *root,
            }]
        } else {
            let under = receipt_roots_under(*root);
            let mut pieces = Vec::with_capacity(under.len() + 1);
            if durable_fallback {
                durable_fallback_roots.push(name.clone());
                pieces.push(if under.is_empty() {
                    RecordRead::Root(*root)
                } else {
                    RecordRead::DurableOutside {
                        node: *root,
                        shadowed: under.clone(),
                    }
                });
            }
            pieces.extend(under.into_iter().map(RecordRead::Root));
            pieces
        };
        expanded_roots.push((name.clone(), pieces));
    }
    (expanded_roots, durable_fallback_roots)
}

/// `/model/records` 回执的 `source` 标签。
pub fn records_source_label(
    route: &ModelReadRoute,
    memory_overlay_used: bool,
    durable_fallback_roots: &[String],
) -> &'static str {
    if route.is_database() && memory_overlay_used {
        "rocksdb+memory-overlay"
    } else if !durable_fallback_roots.is_empty() {
        "model-memory+rocksdb-fallback"
    } else {
        route.source.records_source_label()
    }
}

pub async fn load_model_record_window(
    piece: &RecordRead,
    skip: usize,
    limit: usize,
) -> anyhow::Result<(RecordWindow, ReadReport)> {
    let refno_of = |node: &RefNo| RefnoEnum::from(RefU64::from_two_nums(node.word0, node.word1));
    match piece {
        RecordRead::UnderNode { root, node } => {
            let store = ModelMemoryStore::global();
            let records = model_record_reader::overlay_records_under_node(store, *root, *node)?;
            Ok((
                model_record_reader::slice_model_records(records, skip, limit),
                ReadReport {
                    via: ReadVia::Memory,
                    waited: Duration::ZERO,
                },
            ))
        }
        RecordRead::Root(root) => {
            let refno = refno_of(root);
            model_read_pool::model_records_window(refno, skip, limit).await
        }
        RecordRead::DurableOutside { node, shadowed } => {
            let refno = refno_of(node);
            let shadowed = ShadowedRoots::new(shadowed.iter().copied());
            model_read_pool::model_records_outside_window(refno, &shadowed, skip, limit).await
        }
    }
}

/// 一批同库根的取数结果。
pub struct CollectedRecords {
    pub per_root: Vec<(String, Vec<ModelRecord>)>,
    pub ready_page: Option<RecordsPage<ModelRecord>>,
    pub durable_fallback_roots: Vec<String>,
    pub incomplete_roots: Vec<String>,
    pub source: &'static str,
    pub db_reads: ReadTally,
}

/// 按 `route` 取一批同属 `route.dbnum` 的根的模型记录（含投影覆盖、`DurableOutside` 与未发布完对账）。
pub async fn collect_model_records(
    route: &ModelReadRoute,
    roots: &[String],
    parsed_roots: &[RefNo],
    page: Option<(usize, usize)>,
) -> anyhow::Result<CollectedRecords> {
    let dbnum = route.dbnum;
    let store = ModelMemoryStore::global();
    let scope = ProjectionScope::Current;
    let (expanded_roots, durable_fallback_roots) = expand_requested_roots(
        route,
        roots,
        parsed_roots,
        |root| store.receipt(scope, root).is_some(),
        |root| store.receipt_roots_under(scope, root),
        |root| store.receipt_root_above(scope, root),
    );
    let mut memory_overlay_used = false;
    let mut db_reads = ReadTally::default();
    let mut per_root: Vec<(String, Vec<ModelRecord>)> = Vec::with_capacity(roots.len());
    let mut page_skip = 0usize;
    let mut page_room = 0usize;
    let mut page_rows = Vec::new();
    let mut page_accounted = 0usize;
    let mut page_more = false;
    if let Some((skip, limit)) = page {
        page_skip = skip;
        page_room = limit;
    }
    let paging = page.is_some();
    for (name, pieces) in &expanded_roots {
        if paging && page_room == 0 {
            page_more = true;
            break;
        }
        let mut records = Vec::new();
        for piece in pieces {
            if paging && page_room == 0 {
                page_more = true;
                break;
            }
            if let Some(root) = piece.projection_root() {
                memory_overlay_used |= store.receipt(scope, root).is_some();
            }
            if paging {
                let (window, read) = load_model_record_window(piece, page_skip, page_room).await?;
                db_reads.add(read);
                page_accounted += window.skip_consumed + window.rows.len();
                page_skip = page_skip.saturating_sub(window.skip_consumed);
                page_room = page_room.saturating_sub(window.rows.len());
                let more = window.more;
                page_rows.extend(window.rows);
                if more {
                    page_more = true;
                    break;
                }
                continue;
            }
            match piece {
                RecordRead::UnderNode { root, node } => {
                    records.extend(model_record_reader::overlay_records_under_node(
                        store, *root, *node,
                    )?);
                }
                RecordRead::Root(root) => {
                    let refno = RefnoEnum::from(RefU64::from_two_nums(root.word0, root.word1));
                    let (rows, read) = model_read_pool::model_records_of_root(refno).await?;
                    db_reads.add(read);
                    records.extend(rows);
                }
                RecordRead::DurableOutside { node, shadowed } => {
                    let refno = RefnoEnum::from(RefU64::from_two_nums(node.word0, node.word1));
                    let shadowed = ShadowedRoots::new(shadowed.iter().copied());
                    let (rows, read) =
                        model_read_pool::model_records_outside(refno, &shadowed).await?;
                    db_reads.add(read);
                    records.extend(rows);
                }
            }
        }
        per_root.push((name.clone(), records));
        if page_more {
            break;
        }
    }
    let returned = page_rows.len();
    let ready_page = page.map(|(cursor, _limit)| RecordsPage {
        items: page_rows,
        total: if page_more {
            page_accounted + 1
        } else {
            page_accounted
        },
        next_cursor: page_more.then_some(cursor + returned),
        per_root_total: Vec::new(),
    });
    let source = records_source_label(route, memory_overlay_used, &durable_fallback_roots);
    let incomplete_roots =
        if route.is_database() || !publication_policy(true).uses_process_store() {
            Vec::new()
        } else {
            let room_required = crate::options::room_membership();
            let room_generation = required_room_generation().ok().flatten();
            expanded_roots
                .iter()
                .flat_map(|(_, pieces)| pieces.iter().filter_map(RecordRead::projection_root))
                .filter_map(|root| {
                    let receipt = store.receipt(scope, root)?;
                    let complete = (!room_required || room_generation.is_some())
                        && store.publication_ack(scope, root).is_some_and(|ack| {
                            ack.dbnum == dbnum
                                && ack.source_sesno >= receipt.source_sesno
                                && ack.geometry_count == receipt.geometry_count
                                && ack.room_membership == room_required
                                && ack.room_generation.as_deref() == room_generation.as_deref()
                        });
                    (!complete).then(|| format!("{}/{}", root.word0, root.word1))
                })
                .collect::<Vec<_>>()
        };
    Ok(CollectedRecords {
        per_root,
        ready_page,
        durable_fallback_roots,
        incomplete_roots,
        source,
        db_reads,
    })
}

pub struct GroupRecordsFetch {
    pub by_member: HashMap<String, Vec<ModelRecord>>,
    pub routes: Vec<Value>,
    pub routed: Vec<ModelReadRoute>,
    pub sources: Vec<&'static str>,
    pub durable_fallback_roots: Vec<String>,
    pub incomplete_roots: Vec<String>,
}

pub fn group_records_route(dbnum: u32, source: &str, route: &ModelReadRoute) -> Value {
    json!({
        "dbnum": dbnum,
        "source": source,
        "model_source": route.source.as_str(),
        "model_source_reason": route.reason.map(|reason| reason.as_str()),
        "durable": route.is_database(),
    })
}

pub fn group_records_body(
    requested: &str,
    scope: &GroupScope,
    fetched: GroupRecordsFetch,
    snapshot_epoch: u64,
    session_vector: Vec<Value>,
    cursor: usize,
    limit: usize,
) -> Value {
    let GroupRecordsFetch {
        mut by_member,
        routes,
        routed,
        sources,
        durable_fallback_roots,
        incomplete_roots,
    } = fetched;
    let scope_refnos = scope
        .members
        .iter()
        .map(|member| RefnoEnum::from(*member).to_pdms_str())
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    let per_root = scope_refnos
        .iter()
        .filter_map(|name| {
            let mut records = by_member.remove(name)?;
            records.retain(|record| {
                seen.insert((
                    record.inst.refno,
                    record
                        .tube
                        .as_ref()
                        .map(|tube| (tube.from.clone(), tube.to.clone(), tube.ordinal)),
                ))
            });
            Some((name.clone(), records))
        })
        .collect::<Vec<_>>();
    let page = page_records_across_roots(per_root, cursor, limit);
    let source = match sources.split_first() {
        None => "none",
        Some((first, rest)) if rest.iter().all(|source| source == first) => *first,
        Some(_) => "mixed",
    };
    let single = match routed.as_slice() {
        [route] => Some(*route),
        _ => None,
    };
    let mut body = json!({
        "source": source,
        "dbnum": single.as_ref().map(|route| route.dbnum),
        "model_source": single.as_ref().map(|route| route.source.as_str()),
        "model_source_reason": single
            .as_ref()
            .and_then(|route| route.reason.map(|reason| reason.as_str())),
        "durable": !routed.is_empty() && routed.iter().all(|route| route.is_database()),
        "complete": incomplete_roots.is_empty(),
        "incomplete_roots": incomplete_roots,
        "durable_fallback_roots": durable_fallback_roots,
        "snapshot_epoch": snapshot_epoch,
        "session_vector": session_vector,
        "items": page.items,
        "total": page.total,
        "truncated": page.next_cursor.is_some(),
        "next_cursor": page.next_cursor,
        "generation_root": requested,
        "expanded_from_group": true,
        "scope_refnos": scope_refnos,
        "unresolved_count": scope.unresolved.len(),
    });
    if !scope.unresolved.is_empty() {
        body["unresolved"] = Value::Array(unresolved_slots_json(&scope.unresolved));
    }
    body["routes"] = json!(routes);
    body
}

/// 分组（GPWL / GPSET）模型的统一记录查询（HTTP 与 Python 共用）。
pub async fn fetch_group_records(
    tree: Arc<DirectTreeService>,
    requested: &str,
    group: RefU64,
    snapshot_epoch: u64,
    session_vector: Vec<Value>,
    cursor: usize,
    limit: usize,
) -> anyhow::Result<Value> {
    let (scope, batches) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let scope = tree
            .group_scope(group)?
            .context("请求的分组展开前已不再是分组")?;
        let mut batches: Vec<(u32, Vec<String>)> = Vec::new();
        for &member in &scope.members {
            let name = RefnoEnum::from(member).to_pdms_str();
            let Some(dbnum) = tree.dbnum_of(member) else {
                log::warn!("分组成员 {name} 所属的库不在当前 MDB 的库目录里，不取它的记录");
                continue;
            };
            match batches.iter_mut().find(|(batch, _)| *batch == dbnum) {
                Some((_, names)) => names.push(name),
                None => batches.push((dbnum, vec![name])),
            }
        }
        Ok((scope, batches))
    })
    .await
    .map_err(|error| anyhow::anyhow!("group scope task failed: {error}"))??;

    let mut by_member = HashMap::new();
    let mut routes = Vec::with_capacity(batches.len());
    let mut routed = Vec::with_capacity(batches.len());
    let mut sources = Vec::with_capacity(batches.len());
    let mut durable_fallback_roots = Vec::new();
    let mut incomplete_roots = Vec::new();
    for (dbnum, names) in batches {
        let route = route_for(dbnum).await?;
        let parsed = names
            .iter()
            .map(|name| parse_refno(name))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let batch = collect_model_records(&route, &names, &parsed, None).await?;
        by_member.extend(batch.per_root);
        durable_fallback_roots.extend(batch.durable_fallback_roots);
        incomplete_roots.extend(batch.incomplete_roots);
        routes.push(group_records_route(dbnum, batch.source, &route));
        sources.push(batch.source);
        routed.push(route);
    }

    Ok(group_records_body(
        requested,
        &scope,
        GroupRecordsFetch {
            by_member,
            routes,
            routed,
            sources,
            durable_fallback_roots,
            incomplete_roots,
        },
        snapshot_epoch,
        session_vector,
        cursor,
        limit,
    ))
}

/// 校验同库批量查询并返回所属 dbnum（HTTP 与 Python 共用）。
pub async fn resolve_shared_dbnum(roots: &[String]) -> anyhow::Result<u32> {
    let mut dbnum: Option<u32> = None;
    for root in roots {
        let root_dbnum = E3dModelService::dbnum_for_roots(std::slice::from_ref(root)).await?;
        match dbnum {
            None => dbnum = Some(root_dbnum),
            Some(first) if first != root_dbnum => {
                anyhow::bail!(
                    "generation_roots must belong to one dbnum: {} is in dbnum {first} but {root} is in dbnum {root_dbnum}",
                    roots[0]
                );
            }
            Some(_) => {}
        }
    }
    dbnum.context("roots cannot be empty")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_domain::group_membership::UnresolvedReason;
    use crate::model_domain::model_read_route::{MemoryReason, ModelReadSource};

    fn rn(ref1: u32) -> RefNo {
        RefNo::new(24383, ref1)
    }

    #[test]
    fn expand_requested_roots_uses_durable_outside_and_shadowed_roots() {
        let lagging = ModelReadRoute {
            dbnum: 7997,
            source: ModelReadSource::Memory,
            reason: Some(MemoryReason::ModelLagging),
        };
        let names = vec!["24383/900".to_string(), "24383/1013".to_string()];
        let parsed = vec![rn(900), rn(1013)];
        let (expanded, fallback) = expand_requested_roots(
            &lagging,
            &names,
            &parsed,
            |_| false,
            |root| if root == rn(900) { vec![rn(997), rn(998)] } else { Vec::new() },
            |root| (root == rn(1013)).then_some(rn(997)),
        );
        assert_eq!(fallback, vec!["24383/900"]);
        assert_eq!(
            expanded[0].1,
            vec![
                RecordRead::DurableOutside {
                    node: rn(900),
                    shadowed: vec![rn(997), rn(998)],
                },
                RecordRead::Root(rn(997)),
                RecordRead::Root(rn(998)),
            ]
        );
        assert_eq!(
            expanded[1].1,
            vec![RecordRead::UnderNode {
                root: rn(997),
                node: rn(1013),
            }]
        );
        assert_eq!(
            records_source_label(&lagging, false, &fallback),
            "model-memory+rocksdb-fallback"
        );
    }

    #[test]
    fn page_and_unresolved_slots_helpers_match_wire_contract() {
        let page = page_records_across_roots(
            vec![
                ("24381/1".to_string(), vec![1, 2]),
                ("24381/2".to_string(), vec![3, 4, 5]),
            ],
            1,
            2,
        );
        assert_eq!(page.items, vec![2, 3]);
        assert_eq!(page.total, 5);
        assert_eq!(page.next_cursor, Some(3));
        assert_eq!(
            page.per_root_total,
            vec![("24381/1".to_string(), 2), ("24381/2".to_string(), 3)]
        );

        let slots = vec![UnresolvedSlot {
            via: RefU64::from_two_nums(2, 11),
            target: None,
            reason: UnresolvedReason::GroupEmpty,
        }];
        let json_slots = unresolved_slots_json(&slots);
        assert_eq!(json_slots[0]["reason"], "group_empty");
    }
}
