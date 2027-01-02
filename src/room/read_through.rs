//! Point room queries over the current projection, without stored room edges.
use crate::model_domain::direct_tree::DirectTreeService;
use crate::model::coverage::target_current;
use crate::{room::model::MemoryRoomCalculator, room::resident, model::memory_store::{ModelMemoryStore, ProjectionScope, packed_refno}};
use aios_core::RefnoEnum;
use anyhow::{Context, ensure};
use e3d_io::refno::RefNo;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

#[derive(Debug)]
pub struct RoomNotReady(pub &'static str);
impl std::fmt::Display for RoomNotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for RoomNotReady {}

fn require_stable(model: bool, source: bool, rooms: bool) -> anyhow::Result<()> {
    ensure!(
        model && source && rooms,
        RoomNotReady("room inputs changed; retry")
    );
    Ok(())
}

/// 点查等空间串行锁的上限。到点答 [`RoomNotReady`]：`/element/rooms` 答成「还没算完」、界面给重试，
/// `e3d.room.lookup` 答 `UPDATING`。要远小于客户端的等待（plant-ui 这一问 15 秒），否则长作业持锁时
/// 界面只会停在「查询中」、最后变成「查询失败」。
const LOOKUP_SERIAL_WAIT: Duration = Duration::from_secs(3);

/// 没有生成根的元素的答复：字段与算得出的那一份同形，只是全部为空 / 未计算——前端按
fn no_generation_root_reply(member: RefnoEnum) -> Value {
    json!({"refno": member.to_string(), "memberships": [],
        "room_membership": true, "calculation_status": "not_computed", "source": "memory",
        "model_epoch": Value::Null, "source_sesno": Value::Null,
        "room_definition_version": Value::Null, "published_version": Value::Null,
        "stale": Value::Null, "publication_status": "unsupported"})
}

fn pending_reply(member: RefnoEnum) -> Value {
    let mut reply = no_generation_root_reply(member);
    reply["room_pending"] = true.into();
    reply["settled"] = false.into();
    reply["settled_reason"] = "room_reference_pending".into();
    reply["stale"] = true.into();
    reply["publication_status"] = "updating".into();
    reply
}

pub(crate) async fn lookup(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
) -> anyhow::Result<Value> {
    lookup_scoped(member, tree, false).await
}

/// 同 [`lookup`]，但口径是构件自身 ∪ 全部后代，每条归属带 `holder`（边挂在谁身上）。后代分属几个
/// `GET /api/v1/element/rooms` 用它，与落盘形态的边查询（`inst_relate.anc CONTAINS`）同一口径。只问自身时
pub async fn lookup_with_members(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
) -> anyhow::Result<Value> {
    lookup_scoped(member, tree, true).await
}

/// 一条投影记录算不算这个构件的：自身的记录算；`with_descendants` 时祖先链（「自身 → 顶层」）
fn record_in_scope(
    source: RefNo,
    ancestors: &[i64],
    member: RefNo,
    with_descendants: bool,
) -> bool {
    source == member || (with_descendants && ancestors.contains(&packed_refno(member)))
}

async fn lookup_scoped(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
    with_descendants: bool,
) -> anyhow::Result<Value> {
    ensure!(
        crate::options::room_membership(),
        RoomNotReady("room calculation is disabled")
    );
    let visibility = tree.dbnum_of(member.refno())
        .map(super::pending::visibility)
        .unwrap_or_else(super::pending::global_visibility);
    if !visibility.current() {
        return Ok(pending_reply(member));
    }
    let resolve_tree = tree.clone();
    let roots = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<RefnoEnum>> {
        let unit_types = crate::model_domain::generation_root::configured_delivery_unit_types();
        let roots = if with_descendants {
            resolve_tree.generation_roots_in_subtree(member.refno(), &unit_types)?
        } else {
            resolve_tree
                .generation_root_of(member.refno(), &unit_types)?
                .into_iter()
                .collect()
        };
        Ok(roots.into_iter().map(|found| found.root).collect())
    })
    .await
    .context("room root task failed")??;
    if roots.is_empty() {
        // 容器（WORL / SITE / ZONE …）与不在任何交付单元之下的元素没有生成根，也就没有房间归属可算：
        // 与摄入形态（`query_service::room` 对 `generation_root = None`）同一口径回 `not_computed`。
        // 不抛 `RoomNotReady`：`/element/rooms` 把它答成「还没算完」（`settled = false`），
        return Ok(no_generation_root_reply(member));
    }
    let native_member = crate::model_domain::generation_root::refno_to_e3d(member);
    let store = ModelMemoryStore::global();
    let scope = ProjectionScope::Current;
    let mut pinned = Vec::with_capacity(roots.len());
    for root in roots {
        let root = crate::model_domain::generation_root::refno_to_e3d(root);
        let epoch = store.commit_epoch(root.dbno());
        let receipt = store
            .receipt(scope, root)
            .ok_or(RoomNotReady("model is not ready"))?;
        let target = receipt
            .model_target
            .clone()
            .ok_or(RoomNotReady("model has no source identity"))?;
        ensure!(
            target.design.dbnum == root.dbno() && target.design.session == receipt.source_sesno,
            RoomNotReady("model source identity is inconsistent")
        );
        let before = target.clone();
        let source_tree = tree.clone();
        ensure!(
            tokio::task::spawn_blocking(move || {
                let selected = source_tree.source_metadata(root.dbno())?;
                // 来源会话按「没落后」判（ADR-089 D6）：E3D 每次登录都给 DESI 前移一个只有 DBMDAT 的会话，按等值判
                // 登录之后每个根的房间点查都是「model source has changed」；身份变了 / 回拨由 `target_current` 拦。
                Ok::<_, anyhow::Error>(
                    selected.source.sesno >= before.design.session
                        && selected.source.file.canonicalize()?
                            == Path::new(&before.design.file).canonicalize()?
                        && target_current(&before)?,
                )
            })
            .await??,
            RoomNotReady("model source has changed; regenerate model")
        );
        pinned.push((root, epoch, receipt, target));
    }
    let serial = crate::spatial::state::lock_spatial_serial_within(LOOKUP_SERIAL_WAIT)
        .await
        .ok_or(RoomNotReady("room jobs hold the spatial lock; retry"))?;
    let rooms = resident::current_for_calculation()
        .map_err(|_| RoomNotReady("room definitions are not ready"))?;
    let definition = rooms.input_version();
    let mut batches = Vec::with_capacity(pinned.len());
    for (root, _, receipt, _) in &pinned {
        let records = store
            .records_of_root(scope, *root)
            .into_iter()
            .filter(|record| {
                record_in_scope(
                    record.source_refno,
                    &record.ancestors,
                    native_member,
                    with_descendants,
                )
            })
            .collect::<Vec<_>>();
        let session = i32::try_from(receipt.source_sesno).context("room session overflow")?;
        batches.push((root.dbno(), session, records));
    }
    let model = rooms.clone();
    let mesh_dir = crate::options::meshes_dir();
    let version = definition.clone();
    // 一次点查只建一台计算器：建它要按常驻模型填整套面板索引，按根各建一台，持锁时间就随分支数涨。
    let edges = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<_>> {
        let calculator = MemoryRoomCalculator::new(model, mesh_dir)?;
        let mut edges = Vec::new();
        for (dbno, session, records) in &batches {
            edges.extend(calculator.calculate(*dbno, *session, &version, records)?);
        }
        Ok(edges)
    })
    .await
    .context("room calculation task failed")??;
    // 下面的核对不必持锁：算的过程中输入变了就判重试；放锁之后才落下的改动，答的仍是改动前
    drop(serial);
    let after = resident::current_for_calculation()
        .map_err(|_| RoomNotReady("room definitions became unavailable"))?;
    let rooms_stable = after.input_version() == definition;
    for (root, epoch, receipt, target) in &pinned {
        let source_tree = tree.clone();
        let target = target.clone();
        let source_current = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>(source_tree.is_current() && target_current(&target)?)
        })
        .await??;
        require_stable(
            store.commit_epoch(root.dbno()) == *epoch
                && store.receipt(scope, *root).as_ref() == Some(receipt),
            source_current,
            rooms_stable,
        )?;
    }
    if !visibility.current() {
        return Ok(pending_reply(member));
    }
    let memberships = serialize_memberships(super::model::merge_root_edges(edges), &rooms.map);
    // 世代与会话是一个生成根的回执值；几根合算时没有单一的值，给 null。
    let (model_epoch, source_sesno) = match pinned.as_slice() {
        [(_, epoch, receipt, _)] => (json!(epoch), json!(receipt.source_sesno)),
        _ => (Value::Null, Value::Null),
    };
    Ok(
        json!({"refno": member.to_string(), "memberships": memberships,
        "room_membership": true, "calculation_status": "computed", "source": "memory",
        "model_epoch": model_epoch, "source_sesno": source_sesno,
        "room_definition_version": definition, "published_version": null,
        "stale": null, "publication_status": "unsupported"}),
    )
}

fn serialize_memberships(
    mut edges: Vec<super::model::ElementRoomEdge>,
    map: &super::model::RoomPanelMap,
) -> Vec<Value> {
    let owner = |edge: &super::model::ElementRoomEdge| {
        super::model::resolve_panel_room(map, edge.panel, &edge.room_num)
    };
    edges.sort_by(|a,b| {
        super::model::room_edge_strength_order(a,b)
            .then_with(|| owner(a).cmp(&owner(b)))
            .then_with(|| a.panel.cmp(&b.panel))
            .then_with(|| a.member.refno.cmp(&b.member.refno))
    });
    edges.iter().map(|edge| json!({
        "room_refno": owner(edge).map(|r|r.to_string()),
        "panel_refno": edge.panel.to_string(), "room_num": edge.room_num,
        "inside_count": edge.member.inside_count, "center_dist": edge.member.center_dist,
        "relation": edge.member.relation, "overlap_fraction": edge.member.overlap_fraction,
        "holder": edge.member.refno.to_string(),
    })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_through_keeps_volume_and_relation_before_json_merge() {
        use super::super::model::{RoomPanelMap,RoomPanels,RoomMember,ElementRoomEdge};
        use super::super::predicate::MemberRelation;
        let mut map = RoomPanelMap::default();
        let mut rows = Vec::new();
        for (panel,room,num,count,ratio) in [("7000_9","7000_5","R101",8,0.2),("7000_1","7000_6","R102",3,0.7)] {
            let panel=RefnoEnum::from(panel);
            map.rooms.push(RoomPanels{room: room.into(),room_num:num.into(),panels:vec![panel]});
            rows.push(ElementRoomEdge{panel,room_num:num.into(),member: RoomMember{
                refno:"8000_1".into(),center_dist:10.,inside_count:count,overlap_fraction:Some(ratio),
                relation:Some(MemberRelation::Intersecting),
            }});
        }
        for _ in 0..2 {
            let values=serialize_memberships(rows.clone(), &map);
            assert_eq!(values[0]["room_num"],"R102");
            assert_eq!(values[0]["overlap_fraction"],0.7);
            assert_eq!(values[0]["relation"],"intersecting");
            assert_eq!(values[0]["holder"],"8000_1");
            rows.reverse();
        }
    }

    #[test]
    fn snapshot_rank_replay() {
        use super::super::model::{RoomPanelMap,RoomPanels,RoomMember,ElementRoomEdge};
        use super::super::predicate::MemberRelation;
        let Ok(path) = std::env::var("AIOS_ROOM_RANK_FIXTURE") else { return; };
        let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(!cases.is_empty());
        let mut serialized = Vec::new();
        for case in &cases {
            let mut map = RoomPanelMap::default();
            let mut rows = Vec::new();
            for (i,e) in case["edges"].as_array().unwrap().iter().enumerate() {
                let panel = RefnoEnum::from(format!("7100_{}",i+1).as_str());
                let room = RefnoEnum::from(format!("7000_{}",i+1).as_str());
                let num = e["room_num"].as_str().unwrap();
                map.rooms.push(RoomPanels{room,room_num:num.into(),panels:vec![panel]});
                rows.push(ElementRoomEdge{panel,room_num:num.into(),member: RoomMember{
                    refno:RefnoEnum::from(case["element"].as_str().unwrap()),
                    center_dist:e["center_dist"].as_f64().unwrap() as f32,
                    inside_count:e["inside_count"].as_u64().unwrap() as u8,
                    overlap_fraction:e["overlap_fraction"].as_f64(),
                    relation:e["relation"].as_str().and_then(MemberRelation::from_wire),
                }});
            }
            rows.reverse();
            let values=serialize_memberships(rows, &map);
            assert_eq!(values[0]["room_num"],case["db_primary"],"{}",case["element"]);
            serialized.push(json!({"element":case["element"],"edges":values,"db_primary":case["db_primary"]}));
        }
        if let Ok(path) = std::env::var("AIOS_ROOM_RANK_OUTPUT") {
            std::fs::write(path, serde_json::to_vec(&serialized).unwrap()).unwrap();
        }
        println!("room rank replay {} cases", cases.len());
    }

    #[test]
    fn descendants_join_only_when_asked() {
        let pipe = RefNo::new(24383, 69999);
        let bran = RefNo::new(24383, 70000);
        let valve = RefNo::new(24383, 70001);
        let valve_part = RefNo::new(24383, 70003);
        let other_bran = RefNo::new(24383, 70010);
        let other = RefNo::new(24383, 70011);
        let chain = |refnos: &[RefNo]| -> Vec<i64> {
            refnos.iter().map(|refno| packed_refno(*refno)).collect()
        };
        let records: [(RefNo, Vec<i64>); 4] = [
            (bran, chain(&[bran, pipe])),
            (valve, chain(&[valve, bran, pipe])),
            (valve_part, chain(&[valve_part, valve, bran, pipe])),
            (other, chain(&[other, other_bran, pipe])),
        ];
        let picked = |member: RefNo, with_descendants: bool| -> Vec<RefNo> {
            records
                .iter()
                .filter(|(source, ancestors)| {
                    record_in_scope(*source, ancestors, member, with_descendants)
                })
                .map(|(source, _)| *source)
                .collect()
        };
        assert_eq!(picked(bran, true), vec![bran, valve, valve_part]);
        assert_eq!(picked(pipe, true), vec![bran, valve, valve_part, other]);
        assert_eq!(picked(bran, false), vec![bran]);
        assert_eq!(picked(pipe, false), Vec::<RefNo>::new());
    }

    #[test]
    fn an_element_without_a_generation_root_is_not_computed_rather_than_updating() {
        let reply = no_generation_root_reply(RefnoEnum::from("24381/147826"));
        assert_eq!(reply["refno"], "24381_147826");
        assert_eq!(reply["calculation_status"], "not_computed");
        assert_eq!(reply["memberships"], serde_json::json!([]));
        assert_eq!(reply["room_membership"], true);
        assert!(reply["model_epoch"].is_null() && reply["source_sesno"].is_null());
        let body = include_str!("read_through.rs")
            .split_once("pub(crate) async fn lookup(")
            .expect("lookup exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("lookup end").0;
        assert!(
            !body.contains("element has no owning generation root"),
            "{body}"
        );
        assert!(body.contains("no_generation_root_reply(member)"), "{body}");
    }

    #[test]
    fn a_point_lookup_bounds_its_lock_wait_and_builds_one_calculator() {
        let body = include_str!("read_through.rs")
            .split_once("async fn lookup_scoped(")
            .expect("lookup_scoped exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("lookup_scoped end").0;
        assert!(
            body.contains("lock_spatial_serial_within(LOOKUP_SERIAL_WAIT)"),
            "{body}"
        );
        assert!(!body.contains("lock_spatial_serial()"), "{body}");
        assert_eq!(
            body.matches("MemoryRoomCalculator::new(").count(),
            1,
            "{body}"
        );
    }

    #[test]
    fn changes_to_any_room_input_reject_the_result() {
        for model in [false, true] {
            for source in [false, true] {
                for rooms in [false, true] {
                    assert_eq!(
                        require_stable(model, source, rooms).is_ok(),
                        model && source && rooms
                    );
                }
            }
        }
    }
}
