//! 跨库房间与面板拓扑锚点同步（`room_panel_anchor` + `room_panel_relate`）。
//!
//! 解决场景：房间定义所在的库（如 7997）尚未执行属性解析入库（`pe` 无 FRMW/SBFR/PANE 行、
//! `inst_relate` 无面板行），而常驻房间参照模型（`ResidentRoomModel`）已从 E3D 源文件建成；
//! 此时构件库（如 8000）生成模型并写入 `room_relate` 后，SurrealQL 的 `fn::room_code`、
//! `fn::room_height`、`fn::room_top_height` 可无缝回退读取 `room_panel_anchor` 上的房间码与面板标高。
//!
//! **关键不变量**：
//! - 绝不向 `pe` 或 `inst_relate` 写入任何伪造行，保证未初始化库的 `baseline_counts_on` 仍为 `(0, 0)`，
//!   且 `room_recompute` 的 `has_durable` 判据不受污染。
//! - 一旦房间库完成正常解析与模型入库（含 `/BPENCODEID` UDA 覆盖），SurrealQL 函数优先读取活表
//!   `pe` 与 `inst_relate`。

use std::collections::{BTreeMap, HashMap};

use aios_core::RefnoEnum;
use anyhow::Context;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::dbnum_state::escape_surql_str;
use crate::fast_model::room_resident::ResidentRoomModel;
use crate::fast_model::room_topology::RoomHierarchy;

const STATEMENTS_PER_TX: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AnchorSyncStats {
    pub rooms: usize,
    pub panels: usize,
    pub generation: String,
}

/// 按项目层级口径从房间节点名与房间号计算标准 `room_code`（与 `fn_query_room_code*.surql` 同源）。
///
/// - `Hd`：`"/1RX-RM01-R144-VOLU"` 取首段 `"1RX"`；4 位房间号原样、5 位（如 `"R0144"`）去掉第二位，
///   拼为 `"1RX-R144"`；其它长度或空前缀回 `None`。
/// - `Hh`：直接取非空 `room_num`（与 `fn_query_room_code_hh.surql` 的 `fn::room_num_of` 一致）。
pub(crate) fn compute_room_code(
    hierarchy: RoomHierarchy,
    room_name: &str,
    room_num: &str,
) -> Option<String> {
    match hierarchy {
        RoomHierarchy::Hd => {
            let stripped = room_name.strip_prefix('/').unwrap_or(room_name);
            let prefix = stripped.split('-').next().unwrap_or("").trim();
            if prefix.is_empty() {
                return None;
            }
            let chars: Vec<char> = room_num.chars().collect();
            let normalized = match chars.len() {
                4 => room_num.to_string(),
                5 => {
                    let mut code = String::with_capacity(4);
                    code.push(chars[0]);
                    code.extend(&chars[2..]);
                    code
                }
                _ => return None,
            };
            Some(format!("{prefix}-{normalized}"))
        }
        RoomHierarchy::Hh | RoomHierarchy::Custom { .. } => {
            if room_num.is_empty() {
                None
            } else {
                Some(room_num.to_string())
            }
        }
    }
}

fn record_id_of(refno: RefnoEnum) -> String {
    let pe_key = refno.to_pe_key();
    pe_key
        .strip_prefix("pe:")
        .unwrap_or(&pe_key)
        .trim_start_matches('⟨')
        .trim_end_matches('⟩')
        .to_string()
}

fn format_opt_str(value: Option<&str>) -> String {
    match value {
        Some(text) => format!("'{}'", escape_surql_str(text)),
        None => "NONE".to_string(),
    }
}

fn format_opt_f32(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{v:?}"),
        _ => "NONE".to_string(),
    }
}

fn build_anchor_statement_blocks(
    model: &ResidentRoomModel,
    hierarchy: RoomHierarchy,
    room_names: &HashMap<RefnoEnum, &str>,
    panel_owners: &BTreeMap<RefnoEnum, (RefnoEnum, &str)>,
    escaped_gen: &str,
) -> Vec<String> {
    let mut statements = Vec::with_capacity(model.map.rooms.len() + panel_owners.len());
    for room in &model.map.rooms {
        let room_key = room.room.to_pe_key();
        let mut room_lines = vec![format!("DELETE {room_key}->room_panel_relate;")];
        let mut relation_rows = Vec::new();
        for panel in &room.panels {
            if panel_owners.get(panel).map(|(owner, _)| *owner) != Some(room.room) {
                continue;
            }
            let panel_key = panel.to_pe_key();
            room_lines.push(format!("DELETE {panel_key}<-room_panel_relate;"));
            relation_rows.push(format!(
                "{{ id: room_panel_relate:{}_{panel}, in: {room_key}, out: {panel_key}, room_num: '{}' }}",
                room.room,
                escape_surql_str(&room.room_num),
            ));
        }
        if !relation_rows.is_empty() {
            room_lines.push(format!(
                "INSERT RELATION INTO room_panel_relate [{}];",
                relation_rows.join(",")
            ));
        }
        statements.push(room_lines.join("\n"));
    }

    for (&panel, &(room_refno, room_num)) in panel_owners {
        let room_name = room_names.get(&room_refno).copied().unwrap_or("");
        let room_code = compute_room_code(hierarchy.clone(), room_name, room_num);
        let (min_z, max_z) = match model.panels.get(&panel) {
            Some(resident) => (
                Some(resident.world_aabb.mins.z),
                Some(resident.world_aabb.maxs.z),
            ),
            None => (None, None),
        };
        let panel_id = record_id_of(panel);
        statements.push(format!(
            "UPSERT room_panel_anchor:⟨{}⟩ SET \
             panel_refno = '{}', \
             room_refno = '{}', \
             room_name = '{}', \
             room_num = '{}', \
             room_code = {}, \
             min_z = {}, \
             max_z = {}, \
             generation = '{}';",
            escape_surql_str(&panel_id),
            escape_surql_str(&panel.to_string()),
            escape_surql_str(&room_refno.to_string()),
            escape_surql_str(room_name),
            escape_surql_str(room_num),
            format_opt_str(room_code.as_deref()),
            format_opt_f32(min_z),
            format_opt_f32(max_z),
            escaped_gen,
        ));
    }
    statements
}

fn synced_generation_slot() -> &'static std::sync::Mutex<Option<String>> {
    static SYNCED_GENERATION: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
        std::sync::OnceLock::new();
    SYNCED_GENERATION.get_or_init(|| std::sync::Mutex::new(None))
}

/// 作废进程内最近一次已同步到 `SUL_DB` 的常驻房间代号缓存（整库清边 / 清库 / 回退时调用）。
pub(crate) fn invalidate_synced_generation() {
    if let Ok(mut guard) = synced_generation_slot().lock() {
        *guard = None;
    }
}

fn is_generation_synced(generation: &str) -> bool {
    synced_generation_slot()
        .lock()
        .is_ok_and(|guard| guard.as_deref() == Some(generation))
}

fn mark_generation_synced(generation: String) {
    if let Ok(mut guard) = synced_generation_slot().lock() {
        *guard = Some(generation);
    }
}

#[derive(Debug, serde::Deserialize)]
struct ExistingPanelRelateRow {
    id: surrealdb::sql::Thing,
    #[serde(rename = "in")]
    in_thing: Option<surrealdb::sql::Thing>,
    #[serde(rename = "out")]
    out_thing: Option<surrealdb::sql::Thing>,
    #[serde(default)]
    room_num: Option<String>,
}

/// 将 `model` 的在册房间→面板拓扑与面板标高幂等同步到指定库（测试可传独立 `mem://`）。
pub(crate) async fn sync_room_anchors_with_hierarchy_on(
    db: &Surreal<Any>,
    model: &ResidentRoomModel,
    hierarchy: RoomHierarchy,
) -> anyhow::Result<AnchorSyncStats> {
    let generation = model.input_version();
    let escaped_gen = escape_surql_str(&generation);

    let room_names: HashMap<RefnoEnum, &str> = model
        .groups
        .iter()
        .map(|group| (group.room, group.name.as_str()))
        .collect();

    // 与 `ResidentRoomModel::assemble` 同一归属优先级：同一面板首次出现的在册房间为准。
    let mut panel_owners: BTreeMap<RefnoEnum, (RefnoEnum, &str)> = BTreeMap::new();
    for room in &model.map.rooms {
        for panel in &room.panels {
            panel_owners
                .entry(*panel)
                .or_insert((room.room, room.room_num.as_str()));
        }
    }

    let statements =
        build_anchor_statement_blocks(model, hierarchy, &room_names, &panel_owners, &escaped_gen);

    for chunk in statements.chunks(STATEMENTS_PER_TX) {
        let mut tx = String::from("BEGIN TRANSACTION;\n");
        for stmt in chunk {
            tx.push_str(stmt);
            tx.push('\n');
        }
        tx.push_str("COMMIT TRANSACTION;");
        crate::surreal_retry::retry_surreal_write_operation(
            "room_panel_anchor 事务提交失败",
            || async {
                db.query(&tx).await?.check()?;
                Ok::<_, surrealdb::Error>(())
            },
        )
        .await?;
    }

    let cleanup_sql = if panel_owners.is_empty() {
        "DELETE room_panel_anchor; DELETE room_panel_relate;".to_string()
    } else {
        format!("DELETE room_panel_anchor WHERE generation != '{escaped_gen}';")
    };
    crate::surreal_retry::retry_surreal_write_operation(
        "清理过期 room_panel_anchor 执行失败",
        || async {
            db.query(&cleanup_sql).await?.check()?;
            Ok::<_, surrealdb::Error>(())
        },
    )
    .await?;

    if !panel_owners.is_empty() {
        // 清理已从在册房间中删除或改名退册的旧 `room_panel_relate` 边：上面循环只对仍在
        // `model.map.rooms` 里的房间/面板执行过删插，整间房退册后必须由这里补清，确保与从零初始化一致。
        let expected_edges: HashMap<String, (String, String, &str)> = panel_owners
            .iter()
            .map(|(&panel, &(room_refno, room_num))| {
                (
                    format!("{room_refno}_{panel}"),
                    (record_id_of(room_refno), record_id_of(panel), room_num),
                )
            })
            .collect();
        let existing_rows: Vec<ExistingPanelRelateRow> = db
            .query("SELECT id, in, out, room_num FROM room_panel_relate;")
            .await
            .context("查询现有 room_panel_relate 失败")?
            .check()
            .context("查询现有 room_panel_relate 语句失败")?
            .take(0)
            .context("解码现有 room_panel_relate 失败")?;
        let stale_deletes: Vec<String> = existing_rows
            .into_iter()
            .filter_map(|row| {
                let id_raw = row.id.id.to_raw();
                let keep = row.id.tb == "room_panel_relate"
                    && expected_edges
                        .get(&id_raw)
                        .is_some_and(|(in_id, out_id, room_num)| {
                            row.in_thing
                                .as_ref()
                                .is_some_and(|t| t.tb == "pe" && t.id.to_raw() == *in_id)
                                && row
                                    .out_thing
                                    .as_ref()
                                    .is_some_and(|t| t.tb == "pe" && t.id.to_raw() == *out_id)
                                && row.room_num.as_deref() == Some(*room_num)
                        });
                (!keep).then(|| format!("DELETE {};", row.id))
            })
            .collect();
        for chunk in stale_relate_chunks(&stale_deletes) {
            let mut tx = String::from("BEGIN TRANSACTION;\n");
            for stmt in chunk {
                tx.push_str(stmt);
                tx.push('\n');
            }
            tx.push_str("COMMIT TRANSACTION;");
            crate::surreal_retry::retry_surreal_write_operation(
                "清理过期 room_panel_relate 事务提交失败",
                || async {
                    db.query(&tx).await?.check()?;
                    Ok::<_, surrealdb::Error>(())
                },
            )
            .await?;
        }
    }

    Ok(AnchorSyncStats {
        rooms: model.map.rooms.len(),
        panels: panel_owners.len(),
        generation,
    })
}

fn stale_relate_chunks(statements: &[String]) -> impl Iterator<Item = &[String]> {
    statements.chunks(STATEMENTS_PER_TX)
}

/// 按当前构建配置的 [`RoomHierarchy`] 同步房间与面板锚点。
pub(crate) async fn sync_room_anchors_on(
    db: &Surreal<Any>,
    model: &ResidentRoomModel,
) -> anyhow::Result<AnchorSyncStats> {
    let Some(hierarchy) = RoomHierarchy::configured() else {
        return Ok(AnchorSyncStats {
            rooms: 0,
            panels: 0,
            generation: model.input_version(),
        });
    };
    sync_room_anchors_with_hierarchy_on(db, model, hierarchy).await
}

/// 进程主库（`SUL_DB`）上同步并交回结果：写了多少间房、多少块面板，或为什么没写上。
///
/// 「重新初始化房间模型」用它：那条路刚把 `room_panel_anchor` 整表清过，没回填上就是一处失败，要进回执
/// （Spec 036 FR-044）。不看「这一代已同步过」的记号——要不要跳过由调用方定。
pub(crate) async fn sync_room_anchors_reporting(
    model: &ResidentRoomModel,
) -> anyhow::Result<AnchorSyncStats> {
    let stats = sync_room_anchors_on(&aios_core::SUL_DB, model).await?;
    mark_generation_synced(stats.generation.clone());
    Ok(stats)
}

/// 进程主库（`SUL_DB`）尽力同步入口：未连接库（纯单元测试 / read-through 镜像未连）时静默跳过，
/// 其它错误告警不阻断常驻房间模型就绪；若本进程已成功同步过同一代 `input_version()` 且未作废则直接跳过。
pub(crate) async fn sync_room_anchors_best_effort(model: &ResidentRoomModel) {
    let generation = model.input_version();
    if is_generation_synced(&generation) {
        return;
    }
    if let Err(error) = sync_room_anchors_reporting(model).await {
        let rendered = format!("{error:#}");
        if rendered.contains("Connection uninitialised") {
            return;
        }
        eprintln!("[房间锚点] room_panel_anchor 同步未落库（常驻模型照常就绪）: {rendered}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::room_model::room_panel_map_from_groups;
    use crate::fast_model::room_resident::{MeshCache, ResidentForm, ResidentManifest};
    use crate::fast_model::room_topology::RoomGroup;
    use aios_core::{GeomInstQuery, ModelHashInst};
    use bevy_transform::components::Transform;
    use parry3d::bounding_volume::Aabb;
    use parry3d::math::Point;
    use std::sync::Arc;

    fn sample_inst(refno: RefnoEnum, min_z: f32, max_z: f32) -> GeomInstQuery {
        GeomInstQuery {
            refno,
            old_refno: None,
            owner: RefnoEnum::default(),
            world_aabb: Aabb::new(
                Point::new(0.0, 0.0, min_z),
                Point::new(1000.0, 1000.0, max_z),
            ),
            world_trans: Transform::IDENTITY,
            insts: vec![ModelHashInst {
                geo_hash: "box".into(),
                transform: Transform::IDENTITY,
                ..Default::default()
            }],
            has_neg: false,
            generic: "PANE".into(),
            pts: None,
            date: None,
        }
    }

    #[test]
    fn compute_room_code_matches_hd_and_hh_rules() {
        assert_eq!(
            compute_room_code(RoomHierarchy::Hd, "/1RX-RM01-R144-VOLU", "R144").as_deref(),
            Some("1RX-R144")
        );
        assert_eq!(
            compute_room_code(RoomHierarchy::Hd, "/1RX-RM01-R0144-VOLU", "R0144").as_deref(),
            Some("1RX-R144")
        );
        assert_eq!(
            compute_room_code(RoomHierarchy::Hd, "2AB-FL02-R301", "R301").as_deref(),
            Some("2AB-R301")
        );
        assert_eq!(
            compute_room_code(RoomHierarchy::Hd, "/1RX-RM01-VOLU", "VOLU12"),
            None
        );
        assert_eq!(compute_room_code(RoomHierarchy::Hd, "/", "R144"), None);
        assert_eq!(
            compute_room_code(RoomHierarchy::Hh, "/ANY-SBFR", "R301").as_deref(),
            Some("R301")
        );
        assert_eq!(compute_room_code(RoomHierarchy::Hh, "/ANY-SBFR", ""), None);
    }

    #[test]
    fn each_room_delete_and_insert_is_kept_in_one_atomic_statement_block() {
        let room = RefnoEnum::from("24381_100");
        let panel_a = RefnoEnum::from("24381_101");
        let panel_b = RefnoEnum::from("24381_102");
        let groups = vec![RoomGroup {
            room,
            name: "/1RX-RM01-R144-VOLU".into(),
            panels: vec![panel_a, panel_b],
        }];
        let map = room_panel_map_from_groups(
            vec![(room, "R144".to_string(), vec![panel_a, panel_b])],
            |_| true,
        );
        let model = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-atomic".into(),
            },
            groups,
            map,
            vec![sample_inst(panel_a, 0.0, 2500.0)],
            Arc::new(MeshCache::default()),
        );
        let room_names: HashMap<RefnoEnum, &str> = model
            .groups
            .iter()
            .map(|g| (g.room, g.name.as_str()))
            .collect();
        let mut panel_owners: BTreeMap<RefnoEnum, (RefnoEnum, &str)> = BTreeMap::new();
        for r in &model.map.rooms {
            for p in &r.panels {
                panel_owners
                    .entry(*p)
                    .or_insert((r.room, r.room_num.as_str()));
            }
        }
        let blocks = build_anchor_statement_blocks(
            &model,
            RoomHierarchy::Hd,
            &room_names,
            &panel_owners,
            "gen-1",
        );
        // 1 combined room block + 2 UPSERT blocks
        assert_eq!(blocks.len(), 3);
        assert!(blocks[0].contains(&format!("DELETE {}->room_panel_relate;", room.to_pe_key())));
        assert!(blocks[0].contains(&format!(
            "DELETE {}<-room_panel_relate;",
            panel_a.to_pe_key()
        )));
        assert!(blocks[0].contains(&format!(
            "DELETE {}<-room_panel_relate;",
            panel_b.to_pe_key()
        )));
        assert!(blocks[0].contains("INSERT RELATION INTO room_panel_relate ["));
    }

    #[tokio::test]
    async fn sync_room_anchors_populates_anchors_and_prunes_stale_without_touching_pe_or_inst_relate()
     {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("test")
            .use_db("room_anchor_sync")
            .await
            .expect("select db");

        let room = RefnoEnum::from("24381_100");
        let panel_a = RefnoEnum::from("24381_101");
        let panel_b = RefnoEnum::from("24381_102");
        let groups_v1 = vec![RoomGroup {
            room,
            name: "/1RX-RM01-R144-VOLU".into(),
            panels: vec![panel_a, panel_b],
        }];
        let map_v1 = room_panel_map_from_groups(
            vec![(room, "R144".to_string(), vec![panel_a, panel_b])],
            |_| true,
        );
        let model_v1 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k1".into(),
            },
            groups_v1,
            map_v1,
            vec![sample_inst(panel_a, -20.0, 2705.0)],
            Arc::new(MeshCache::default()),
        );

        let stats = sync_room_anchors_with_hierarchy_on(&db, &model_v1, RoomHierarchy::Hd)
            .await
            .expect("sync v1");
        assert_eq!(stats.rooms, 1);
        assert_eq!(stats.panels, 2);

        // Critical invariant: `pe` and `inst_relate` remain completely untouched!
        assert_eq!(
            crate::data_interface::dbnum_initialize::baseline_counts_on(&db, 7997)
                .await
                .unwrap(),
            (0, 0)
        );
        #[derive(serde::Deserialize)]
        struct CountRow {
            count: u64,
        }
        let mut counts = db
            .query(
                "SELECT count() AS count FROM pe GROUP ALL; \
                 SELECT count() AS count FROM inst_relate GROUP ALL; \
                 SELECT count() AS count FROM room_panel_relate GROUP ALL; \
                 SELECT room_code, min_z, max_z FROM ONLY room_panel_anchor:⟨24381_101⟩; \
                 SELECT room_code, min_z, max_z FROM ONLY room_panel_anchor:⟨24381_102⟩;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let pe_n: Vec<CountRow> = counts.take(0).unwrap();
        let inst_n: Vec<CountRow> = counts.take(1).unwrap();
        let rel_n: Vec<CountRow> = counts.take(2).unwrap();
        let anchor_a: Option<serde_json::Value> = counts.take(3).unwrap();
        let anchor_b: Option<serde_json::Value> = counts.take(4).unwrap();
        assert_eq!(pe_n.first().map_or(0, |r| r.count), 0);
        assert_eq!(inst_n.first().map_or(0, |r| r.count), 0);
        assert_eq!(rel_n.first().map_or(0, |r| r.count), 2);
        let anchor_a = anchor_a.expect("panel_a anchor exists");
        assert_eq!(anchor_a["room_code"], "1RX-R144");
        assert_eq!(anchor_a["min_z"], -20.0);
        assert_eq!(anchor_a["max_z"], 2705.0);
        let anchor_b = anchor_b.expect("missing-geom panel_b still gets room_code anchor");
        assert_eq!(anchor_b["room_code"], "1RX-R144");
        assert!(anchor_b["min_z"].is_null());

        // Generation v2 drops `panel_b`: stale `room_panel_anchor:⟨24381_102⟩` must be deleted!
        let groups_v2 = vec![RoomGroup {
            room,
            name: "/1RX-RM01-R205-VOLU".into(),
            panels: vec![panel_a],
        }];
        let map_v2 =
            room_panel_map_from_groups(vec![(room, "R205".to_string(), vec![panel_a])], |_| true);
        let model_v2 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k2".into(),
            },
            groups_v2,
            map_v2,
            vec![sample_inst(panel_a, 100.0, 3200.0)],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("sync v2");

        let mut after = db
            .query(
                "SELECT count() AS count FROM room_panel_relate GROUP ALL; \
                 SELECT room_code, min_z, max_z FROM ONLY room_panel_anchor:⟨24381_101⟩; \
                 SELECT * FROM ONLY room_panel_anchor:⟨24381_102⟩;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let rel_n2: Vec<CountRow> = after.take(0).unwrap();
        let anchor_a2: Option<serde_json::Value> = after.take(1).unwrap();
        let anchor_b2: Option<serde_json::Value> = after.take(2).unwrap();
        assert_eq!(rel_n2.first().map_or(0, |r| r.count), 1);
        let anchor_a2 = anchor_a2.expect("updated anchor_a");
        assert_eq!(anchor_a2["room_code"], "1RX-R205");
        assert_eq!(anchor_a2["min_z"], 100.0);
        assert_eq!(anchor_a2["max_z"], 3200.0);
        assert!(anchor_b2.is_none(), "stale anchor_b must be pruned");
    }

    #[tokio::test]
    async fn sync_room_anchors_prunes_stale_room_panel_relate_when_room_is_removed_or_renamed() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("test")
            .use_db("room_anchor_prune_relate")
            .await
            .expect("select db");

        let room_a = RefnoEnum::from("24381_200");
        let panel_a = RefnoEnum::from("24381_201");
        let room_b = RefnoEnum::from("24381_210");
        let panel_b = RefnoEnum::from("24381_211");
        let model_v1 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-rel-1".into(),
            },
            vec![
                RoomGroup {
                    room: room_a,
                    name: "/1RX-RM01-R144-VOLU".into(),
                    panels: vec![panel_a],
                },
                RoomGroup {
                    room: room_b,
                    name: "/1RX-RM02-R205-VOLU".into(),
                    panels: vec![panel_b],
                },
            ],
            room_panel_map_from_groups(
                vec![
                    (room_a, "R144".to_string(), vec![panel_a]),
                    (room_b, "R205".to_string(), vec![panel_b]),
                ],
                |_| true,
            ),
            vec![
                sample_inst(panel_a, 0.0, 2500.0),
                sample_inst(panel_b, 0.0, 2500.0),
            ],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_v1, RoomHierarchy::Hd)
            .await
            .expect("sync v1");

        // 模拟 room_a 被删除或改名不再匹配 room_key_word：只剩 room_b。
        let model_v2 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-rel-2".into(),
            },
            vec![RoomGroup {
                room: room_b,
                name: "/1RX-RM02-R205-VOLU".into(),
                panels: vec![panel_b],
            }],
            room_panel_map_from_groups(vec![(room_b, "R205".to_string(), vec![panel_b])], |_| true),
            vec![sample_inst(panel_b, 0.0, 2500.0)],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("sync v2");

        #[derive(serde::Deserialize)]
        struct RelRow {
            id: surrealdb::sql::Thing,
            room_num: String,
        }
        let rows: Vec<RelRow> = db
            .query("SELECT id, room_num FROM room_panel_relate;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "retiring room_a must prune its room_panel_relate edge"
        );
        assert_eq!(rows[0].id.id.to_raw(), "24381_210_24381_211");
        assert_eq!(rows[0].room_num, "R205");

        // 所有房间清空时：room_panel_relate 与 room_panel_anchor 同步归零。
        let model_empty = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-rel-empty".into(),
            },
            vec![],
            room_panel_map_from_groups(vec![], |_| true),
            vec![],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_empty, RoomHierarchy::Hd)
            .await
            .expect("sync empty");
        let remaining: Vec<RelRow> = db
            .query("SELECT id, room_num FROM room_panel_relate;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(
            remaining.is_empty(),
            "empty room model must leave zero room_panel_relate"
        );
    }

    #[test]
    fn synced_generation_cache_tracks_and_invalidates_generation() {
        invalidate_synced_generation();
        assert!(!is_generation_synced("gen-alpha"));
        mark_generation_synced("gen-alpha".to_string());
        assert!(is_generation_synced("gen-alpha"));
        assert!(!is_generation_synced("gen-beta"));
        invalidate_synced_generation();
        assert!(!is_generation_synced("gen-alpha"));
    }

    #[test]
    fn refresh_before_task_self_heals_unsynced_room_anchors_on_unchanged_path() {
        let source = include_str!("room_resident.rs").replace("\r\n", "\n");
        let body = source
            .split_once("pub(crate) async fn refresh_before_task(")
            .expect("refresh_before_task")
            .1
            .split_once("\n}\n")
            .expect("refresh_before_task end")
            .0;
        let unchanged_ret = body
            .find("return RoomReferenceRefresh::Unchanged {")
            .expect("Unchanged branch");
        let anchor_calls_before_unchanged = body[..unchanged_ret]
            .matches("sync_room_anchors_best_effort(")
            .count();
        assert!(
            anchor_calls_before_unchanged >= 1,
            "Unchanged 快路径返回前必须调 sync_room_anchors_best_effort 以便前一次瞬态写失败在下一任务自愈: {body}"
        );
        let rebuilt_anchor = body[unchanged_ret..]
            .find("sync_room_anchors_best_effort(")
            .expect("Rebuilt branch also syncs room anchors");
        assert!(rebuilt_anchor > 0);
    }

    #[tokio::test]
    async fn sync_room_anchors_with_hierarchy_on_retries_cleanly_and_converges_on_panel_move_and_room_rename()
     {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("test")
            .use_db("room_anchor_retry_converge")
            .await
            .expect("select db");

        let room_a = RefnoEnum::from("24381_300");
        let panel_a = RefnoEnum::from("24381_301");
        let room_b = RefnoEnum::from("24381_310");
        let panel_b = RefnoEnum::from("24381_311");

        let model_v1 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-conv-1".into(),
            },
            vec![
                RoomGroup {
                    room: room_a,
                    name: "/1RX-RM01-R144-VOLU".into(),
                    panels: vec![panel_a],
                },
                RoomGroup {
                    room: room_b,
                    name: "/1RX-RM02-R205-VOLU".into(),
                    panels: vec![panel_b],
                },
            ],
            room_panel_map_from_groups(
                vec![
                    (room_a, "R144".to_string(), vec![panel_a]),
                    (room_b, "R205".to_string(), vec![panel_b]),
                ],
                |_| true,
            ),
            vec![
                sample_inst(panel_a, 0.0, 2500.0),
                sample_inst(panel_b, 0.0, 2500.0),
            ],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_v1, RoomHierarchy::Hd)
            .await
            .expect("sync v1");

        // 面板标高变化 + room_a 改名为 R144A + room_b 退册。
        let model_v2 = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k-conv-2".into(),
            },
            vec![RoomGroup {
                room: room_a,
                name: "/1RX-RM01-R144A-VOLU".into(),
                panels: vec![panel_a],
            }],
            room_panel_map_from_groups(
                vec![(room_a, "R144A".to_string(), vec![panel_a])],
                |_| true,
            ),
            vec![sample_inst(panel_a, 100.0, 3200.0)],
            Arc::new(MeshCache::default()),
        );
        sync_room_anchors_with_hierarchy_on(&db, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("sync v2");

        // 全新库对照：最终 anchor 与 relate 行必须与从零初始化完全一致，且 pe / inst_relate 零写入。
        let fresh_db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("fresh mem");
        fresh_db
            .use_ns("test")
            .use_db("room_anchor_retry_fresh")
            .await
            .expect("select fresh db");
        sync_room_anchors_with_hierarchy_on(&fresh_db, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("fresh sync v2");

        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct AnchorState {
            id: String,
            room_num: Option<String>,
            min_z: Option<f32>,
            max_z: Option<f32>,
        }
        #[derive(Debug, PartialEq, Eq, serde::Deserialize)]
        struct RelateState {
            id: String,
            i: String,
            o: String,
            room_num: Option<String>,
        }
        async fn dump_state(db: &Surreal<Any>) -> (Vec<AnchorState>, Vec<RelateState>) {
            let mut resp = db
                .query(
                    "SELECT <string>id AS id, room_num, min_z, max_z FROM room_panel_anchor ORDER BY id; \
                     SELECT <string>id AS id, <string>in AS i, <string>out AS o, room_num FROM room_panel_relate ORDER BY id;",
                )
                .await
                .unwrap()
                .check()
                .unwrap();
            let anchors: Vec<AnchorState> = resp.take(0).unwrap();
            let relates: Vec<RelateState> = resp.take(1).unwrap();
            (anchors, relates)
        }

        assert_eq!(dump_state(&db).await, dump_state(&fresh_db).await);
        assert_eq!(
            crate::data_interface::dbnum_initialize::baseline_counts_on(&db, 24381)
                .await
                .unwrap(),
            (0, 0)
        );
    }

    #[tokio::test]
    async fn anchor_sync_and_targeted_room_recompute_match_full_rebuild_after_panel_move_and_room_removal()
     {
        use crate::data_interface::generation_root::{refno_from_e3d, refno_to_e3d};
        use crate::fast_model::model_db_adapter::{
            PersistMedium, PersistTarget, RootScope, persist_roots_batched,
            recompute_dbnum_room_edges, render_panel_delta_statements,
            render_recalc_panel_topology_statements,
        };
        use crate::fast_model::model_memory_store::{
            ModelMemoryStore, ProjectedGeometry, ProjectedShape, ProjectionCommit, ProjectionScope,
            RootReceipt, packed_refno,
        };
        use crate::fast_model::room_model::{MemoryRoomCalculator, box_mesh_for_test};
        use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove};
        use e3d_io::refno::RefNo;
        use e3d_model::elmodl::GeometryId;
        use glam::DMat4;
        use std::collections::BTreeSet;

        async fn init_mem(ns: &str, name: &str) -> Surreal<Any> {
            let db = surrealdb::engine::any::connect("mem://")
                .await
                .expect("mem connect");
            db.use_ns(ns).use_db(name).await.expect("use ns/db");
            crate::data_interface::embedded_surql::define_embedded_functions_on(&db)
                .await
                .expect("define embedded functions");
            db.query(
                "CREATE pe:⟨24381_401⟩ SET noun = 'FRMW', name = '/1RX-RM01-R101-VOLU';
                 CREATE pe:⟨24381_402⟩ SET noun = 'FRMW', name = '/1RX-RM01-R102-VOLU';
                 CREATE pe:⟨24381_411⟩ SET noun = 'PANE', owner = pe:⟨24381_401⟩;
                 CREATE pe:⟨24381_412⟩ SET noun = 'PANE', owner = pe:⟨24381_402⟩;
                 CREATE pe:⟨24381_501⟩ SET noun = 'EQUI', deleted = false;
                 CREATE pe:⟨24381_502⟩ SET noun = 'EQUI', deleted = false;
                 CREATE pe:⟨24381_503⟩ SET noun = 'EQUI', deleted = false;",
            )
            .await
            .expect("seed pe")
            .check()
            .expect("seed pe sql");
            db
        }

        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let mesh_id = "unit_comp_box";
        box_mesh_for_test(glam::Vec3::new(-50.0, -50.0, -50.0), glam::Vec3::new(50.0, 50.0, 50.0))
            .ser_to_file(&dir_path.join(format!("{mesh_id}.mesh")))
            .unwrap();

        let room_1 = RefnoEnum::from("24381_401");
        let panel_1 = RefnoEnum::from("24381_411");
        let room_2 = RefnoEnum::from("24381_402");
        let panel_2 = RefnoEnum::from("24381_412");

        let root_a = RefNo::new(24381, 501);
        let root_b = RefNo::new(24381, 502);
        let root_c = RefNo::new(24381, 503);
        let dbnum = root_a.dbno();

        let build_calc = |include_r2: bool, r1_x_shift: f32, r1_z_max: f32| {
            let suffix = if include_r2 { "with_r2" } else { "no_r2" };
            let r1_mesh = format!("pane_r1_{}_{}", r1_x_shift as i64, r1_z_max as i64);
            box_mesh_for_test(
                glam::Vec3::new(r1_x_shift, 0.0, 0.0),
                glam::Vec3::new(r1_x_shift + 1000.0, 1000.0, r1_z_max),
            )
            .ser_to_file(&dir_path.join(format!("{r1_mesh}.mesh")))
            .unwrap();

            let mut groups = vec![RoomGroup {
                room: room_1,
                name: "/1RX-RM01-R101-VOLU".into(),
                panels: vec![panel_1],
            }];
            let mut raw_rooms = vec![(room_1, "R101".to_string(), vec![panel_1])];
            let mut panels = vec![(
                refno_to_e3d(panel_1),
                r1_mesh.as_str(),
                [r1_x_shift, 0.0, 0.0],
                [r1_x_shift + 1000.0, 1000.0, r1_z_max],
            )];
            if include_r2 {
                let r2_mesh = "pane_r2";
                box_mesh_for_test(
                    glam::Vec3::new(2000.0, 0.0, 0.0),
                    glam::Vec3::new(3000.0, 1000.0, 1000.0),
                )
                .ser_to_file(&dir_path.join(format!("{r2_mesh}.mesh")))
                .unwrap();
                groups.push(RoomGroup {
                    room: room_2,
                    name: "/1RX-RM01-R102-VOLU".into(),
                    panels: vec![panel_2],
                });
                raw_rooms.push((room_2, "R102".to_string(), vec![panel_2]));
                panels.push((
                    refno_to_e3d(panel_2),
                    r2_mesh,
                    [2000.0, 0.0, 0.0],
                    [3000.0, 1000.0, 1000.0],
                ));
            }
            let proj_panels: Vec<ProjectedGeometry> = panels
                .iter()
                .map(|(refno, mesh, min, max)| ProjectedGeometry {
                    record_id: format!("{}_{}", refno.word0, refno.word1),
                    geometry_id: GeometryId::Element {
                        refno: format!("{}/{}", refno.word0, refno.word1),
                    },
                    source_refno: *refno,
                    dbnum,
                    source_sesno: 1,
                    noun: "PANE".into(),
                    mesh_id: (*mesh).to_string(),
                    world_transform: DMat4::IDENTITY,
                    world_bounds: [*min, *max],
                    ancestors: vec![packed_refno(*refno)],
                    shape: ProjectedShape::Baked,
                    tube: None,
                })
                .collect();
            let model = Arc::new(ResidentRoomModel::from_projection(
                ResidentManifest {
                    form: ResidentForm::Published,
                    key: format!("k-{suffix}-{r1_x_shift}-{r1_z_max}"),
                },
                groups,
                room_panel_map_from_groups(raw_rooms, |_| true),
                &proj_panels,
                Arc::new(MeshCache::default()),
            ));
            let calc = MemoryRoomCalculator::new(model.clone(), dir_path.to_path_buf())
                .expect("calculator");
            (model, calc)
        };

        let make_store = || {
            let store = ModelMemoryStore::default();
            let comp = |root: RefNo, min: [f32; 3], max: [f32; 3]| ProjectedGeometry {
                record_id: format!("{}_{}", root.word0, root.word1),
                geometry_id: GeometryId::Element {
                    refno: format!("{}/{}", root.word0, root.word1),
                },
                source_refno: root,
                dbnum,
                source_sesno: 10,
                noun: "EQUI".into(),
                mesh_id: mesh_id.to_string(),
                world_transform: DMat4::IDENTITY,
                world_bounds: [min, max],
                ancestors: vec![packed_refno(root)],
                shape: ProjectedShape::Baked,
                tube: None,
            };
            let rc = |root: RefNo| {
                (
                    root,
                    RootReceipt {
                        source_sesno: 10,
                        model_target: None,
                        manifest_hash: format!("sig-{}", root.word1),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )
            };
            store.commit(
                ProjectionScope::Current,
                vec![
                    ProjectionCommit {
                        upserts: vec![comp(root_a, [200.0, 200.0, 200.0], [400.0, 400.0, 400.0])],
                        receipt: Some(rc(root_a)),
                        ..ProjectionCommit::default()
                    },
                    ProjectionCommit {
                        upserts: vec![comp(
                            root_b,
                            [2200.0, 200.0, 200.0],
                            [2400.0, 400.0, 400.0],
                        )],
                        receipt: Some(rc(root_b)),
                        ..ProjectionCommit::default()
                    },
                    ProjectionCommit {
                        upserts: vec![comp(
                            root_c,
                            [4200.0, 200.0, 200.0],
                            [4400.0, 400.0, 400.0],
                        )],
                        receipt: Some(rc(root_c)),
                        ..ProjectionCommit::default()
                    },
                ],
            );
            store
        };

        let db_incr = init_mem("anchor_targeted_parity", "incr").await;
        let db_full = init_mem("anchor_targeted_parity", "full").await;
        let store_incr = make_store();
        let store_full = make_store();

        let (model_v1, calc_v1) = build_calc(true, 0.0, 1000.0);
        sync_room_anchors_with_hierarchy_on(&db_incr, &model_v1, RoomHierarchy::Hd)
            .await
            .expect("sync v1");
        persist_roots_batched(
            PersistTarget::new(&db_incr, PersistMedium::Mem),
            &store_incr,
            dbnum,
            &[root_a, root_b, root_c],
            Some(&calc_v1),
        )
        .await
        .expect("seed v1");

        // v2: R101 面板移至 [4000, 5000] 且高度改为 1500（覆盖 root_c、离开 root_a）；R102 整间房退册（离开 root_b）。
        let (model_v2, calc_v2) = build_calc(false, 4000.0, 1500.0);
        sync_room_anchors_with_hierarchy_on(&db_incr, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("sync v2 incr");
        let delta = PanelDelta {
            removed: vec![panel_2],
            recalc: vec![PanelMove {
                panel: panel_1,
                old: Some(PanelBounds([[0.0, 0.0, 0.0], [1000.0, 1000.0, 1000.0]])),
                new: Some(PanelBounds([[4000.0, 0.0, 0.0], [5000.0, 1000.0, 1500.0]])),
            }],
            geometry_changed: 1,
            ..PanelDelta::default()
        };
        let mut panel_statements = render_panel_delta_statements(&delta);
        panel_statements.push_str(&render_recalc_panel_topology_statements(
            &calc_v2,
            delta.recalc.iter().map(|entry| entry.panel),
        ));
        let targeted = recompute_dbnum_room_edges(
            PersistTarget::new(&db_incr, PersistMedium::Mem),
            &store_incr,
            dbnum,
            &calc_v2,
            None,
            RootScope::Targeted {
                roots: &[root_a, root_b, root_c],
                panel_statements: &panel_statements,
            },
        )
        .await
        .expect("targeted recompute v2");
        assert!(targeted.failed.is_empty(), "{targeted:?}");

        // 全量对照库：在 clean DB 上直接跑 v2 锚点同步 + RootScope::All 重算。
        sync_room_anchors_with_hierarchy_on(&db_full, &model_v2, RoomHierarchy::Hd)
            .await
            .expect("sync v2 full");
        persist_roots_batched(
            PersistTarget::new(&db_full, PersistMedium::Mem),
            &store_full,
            dbnum,
            &[root_a, root_b, root_c],
            Some(&calc_v2),
        )
        .await
        .expect("seed v2 full");
        let all = recompute_dbnum_room_edges(
            PersistTarget::new(&db_full, PersistMedium::Mem),
            &store_full,
            dbnum,
            &calc_v2,
            None,
            RootScope::All,
        )
        .await
        .expect("all recompute v2");
        assert!(all.failed.is_empty(), "{all:?}");

        async fn dump_parity(
            db: &Surreal<Any>,
        ) -> (
            BTreeSet<(String, String, Option<String>)>,
            BTreeSet<(String, String, Option<String>)>,
            Vec<(String, Option<String>, Option<f32>, Option<f32>)>,
        ) {
            #[derive(serde::Deserialize)]
            struct Rel {
                i: String,
                o: String,
                room_num: Option<String>,
            }
            #[derive(serde::Deserialize)]
            struct Anchor {
                id: surrealdb::sql::Thing,
                room_num: Option<String>,
                min_z: Option<f32>,
                max_z: Option<f32>,
            }
            let mut resp = db
                .query(
                    "SELECT <string>in AS i, <string>out AS o, room_num FROM room_relate; \
                     SELECT <string>in AS i, <string>out AS o, room_num FROM room_panel_relate; \
                     SELECT id, room_num, min_z, max_z FROM room_panel_anchor ORDER BY id;",
                )
                .await
                .unwrap()
                .check()
                .unwrap();
            let room_rels: Vec<Rel> = resp.take(0).unwrap();
            let panel_rels: Vec<Rel> = resp.take(1).unwrap();
            let anchors: Vec<Anchor> = resp.take(2).unwrap();
            (
                room_rels.into_iter().map(|r| (r.i, r.o, r.room_num)).collect(),
                panel_rels.into_iter().map(|r| (r.i, r.o, r.room_num)).collect(),
                anchors
                    .into_iter()
                    .map(|a| (a.id.id.to_raw(), a.room_num, a.min_z, a.max_z))
                    .collect(),
            )
        }

        let incr_state = dump_parity(&db_incr).await;
        let full_state = dump_parity(&db_full).await;
        assert_eq!(incr_state, full_state);
        assert_eq!(
            incr_state.0,
            BTreeSet::from([(
                "pe:24381_411".to_string(),
                "pe:24381_503".to_string(),
                Some("R101".to_string()),
            )])
        );
    }
}
