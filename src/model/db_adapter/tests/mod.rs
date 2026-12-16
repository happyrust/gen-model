use aios_surreal_compat::{TakeSerde, record_id_raw};
use super::*;

pub(super) use crate::room::edge_recompute::{
    RootScope, align_room_acks_along_chain, frozen_room_calculator, frozen_room_calculator_with,
    recompute_dbnum_room_edges,
    render_panel_delta_statements, render_recalc_panel_topology_statements,
};

pub(super) use e3d_model::primitive_instance::PrimitiveMeshKey;

pub(super) use glam::DMat4;

pub(super) use crate::model::memory_store::{CommitScope, ProjectedTube, ProjectionCommit};

const BRANCH: RefNo = RefNo::new(24383, 73948);

/// 夹具根 `24383/*` 按 word0 解出的库号（`RefNo::dbno`）；记录上写的 `dbnum: 7997` 是
const BATCH_DBNUM: u32 = RefNo::new(24383, 1).dbno();

const TUBE_A: &str = "a1b2c3d4";

const TUBE_B: &str = "e5f60718";

fn baked_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_73948".into(),
        geometry_id: GeometryId::Element { refno: "24383/73948".into(), },
        source_refno: BRANCH,
        dbnum: 7997,
        source_sesno: 42,
        noun: "EQUI".into(),
        mesh_id: "e3d_baked_v2_deadbeef".into(),
        world_transform: DMat4::IDENTITY,
        world_bounds: [[0.0, 0.0, 0.0], [1.0, 2.0, 3.0]],
        ancestors: vec![packed_refno(BRANCH), packed_refno(RefNo::new(24383, 1))],
        shape: ProjectedShape::Baked,
        tube: None,
    }
}

fn test_receipt(root: RefNo, geometry_count: usize) -> (RefNo, RootReceipt) {
    (
        root,
        RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: format!("test-{geometry_count}"),
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    )
}

fn canonical_record() -> ProjectedGeometry {
    ProjectedGeometry {
        mesh_id: "123456789".into(),
        shape: ProjectedShape::Canonical {
            key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
            local_transform: DMat4::IDENTITY,
            local_bounds: [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
        },
        ..baked_record()
    }
}

const NESTED_ROOT: RefNo = RefNo::new(24383, 500);

fn nested_root_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_600".into(),
        geometry_id: GeometryId::Element { refno: "24383/600".into(), },
        source_refno: RefNo::new(24383, 600),
        ancestors: vec![packed_refno(RefNo::new(24383, 600)), packed_refno(NESTED_ROOT), packed_refno(RefNo::new(24383, 1)),],
        ..baked_record()
    }
}

fn other_canonical_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_500".into(),
        geometry_id: GeometryId::Element { refno: "24383/500".into(), },
        source_refno: RefNo::new(24383, 500),
        ..canonical_record()
    }
}

fn tube_record(route_ordinal: u32, record_id: &str) -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: record_id.into(),
        geometry_id: GeometryId::ImpliedTube {
            container_refno: "24383/73948".into(),
            route_ordinal,
            from_refno: "24383/10".into(),
            to_refno: "24383/20".into(),
        },
        tube: Some(ProjectedTube { route_ordinal, from: RefNo::new(24383, 10), to: RefNo::new(24383, 20), invalid: false, }),
        ..baked_record()
    }
}

/// `TableScan`；其余一律是 `LET` 或 `DELETE $数组` 直接点名，一个 `WHERE` 都不许有。
/// （`geo_relate` 那句的 `value` 是一串 `inst_info:…`）过不了 `serde_json::Value`，
async fn assert_delete_block_never_iterates_a_table(
    db: &Surreal<Any>,
    sql: &str,
    bindings: &[(&str, &str)],
) -> Vec<String> {
    // 按「读哪张表、按哪一列圈」定该落的索引：`anc CONTAINS…` 走 `idx_<表>_anc`，
    // `in = …` / `in IN …` 走 `idx_<表>_in`——两组都在 `INST_RELATE_INDEX_SQL` 里。
    fn expected_index(select: &str) -> String {
        let table = select
            .split(" FROM ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_else(|| panic!("delete block reads no table: {select}"));
        assert!(
            matches!(table, "inst_relate" | "tubi_relate" | "geo_relate"),
            "delete block reads an unexpected table {table}: {select}"
        );
        let (_, predicate) = select
            .split_once(" WHERE ")
            .unwrap_or_else(|| panic!("a predicated read without WHERE: {select}"));
        if predicate.starts_with("in = ") || predicate.starts_with("in IN ") {
            format!("idx_{table}_in")
        } else if predicate.starts_with("anc CONTAINS") {
            format!("idx_{table}_anc")
        } else {
            panic!("a predicated read that no index answers: {select}")
        }
    }

    async fn explain(db: &Surreal<Any>, select: &str, bindings: &[(&str, &str)]) -> String {
        let prelude = bindings
            .iter()
            .filter(|(name, _)| select.contains(name))
            .map(|(name, value)| format!("LET {name} = {value};\n"))
            .collect::<Vec<_>>();
        let sql = format!("{}{select} EXPLAIN FULL;", prelude.concat());
        let mut response = db.query(sql).await.unwrap().check().unwrap();
        let plan: surrealdb::types::Value = response.take(prelude.len()).unwrap();
        surrealdb::types::ToSql::to_sql(&plan)
    }

    // `geo_relate_ids_in` 的分块读：每块是闭包参数 `$c`，按一小块样例数组去 EXPLAIN 块里那一句。
    let bindings = [bindings, &[("$c", "[inst_info:a, inst_info:b]")]].concat();
    let bindings = bindings.as_slice();
    let mut predicated = Vec::new();
    for statement in sql
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_end_matches(';'))
    {
        let select = if let Some((_, select)) = statement.split_once(" = SELECT ") {
            Some(format!("SELECT {select}"))
        } else if let Some((_, chunk)) = statement.split_once("|$c| ") {
            Some(chunk.trim_end_matches(')').to_owned())
        } else {
            statement
                .strip_prefix("DELETE (")
                .and_then(|rest| rest.strip_suffix(')'))
                .map(str::to_owned)
        };
        match select {
            Some(select) => {
                let plan = explain(db, &select, bindings).await;
                let index = expected_index(&select);
                assert!(
                    !plan.contains("TableScan") && plan.contains(&index),
                    "{statement} must be planned through {index}, plan: {plan}"
                );
                predicated.push(statement.to_owned());
            }
            None => {
                assert!(
                    statement.starts_with("LET $") || statement.starts_with("DELETE $"),
                    "every other statement is a LET or a direct-target DELETE: {statement}"
                );
                assert!(
                    !statement.contains(" WHERE ") && !statement.contains("SELECT"),
                    "direct-target statements must not carry a predicate: {statement}"
                );
            }
        }
    }
    predicated
}

fn receipt() -> RootReceipt {
    RootReceipt {
        source_sesno: 26,
        model_target: None,
        manifest_hash: "abc123".into(),
        geometry_count: 2,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    }
}

async fn tube_scale_z(db: &Surreal<Any>) -> Vec<f32> {
    let mut response = db
        .query("SELECT VALUE world_trans_d.scale FROM tubi_relate;").await.expect("scale").check().expect("scale statement");
    response
        .take_serde::<Vec<[f32; 3]>>(0)
        .expect("scale rows")
        .into_iter()
        .map(|scale| scale[2])
        .collect()
}

fn tube_of_length(length_mm: f64) -> ProjectedGeometry {
    let mut record = tube_record(0, TUBE_A);
    record.world_transform = DMat4::from_scale(glam::DVec3::new(1.0, 1.0, length_mm));
    record
}

/// 库里有没有这张表（`INFO FOR DB` 的 tables 段）。ADR-079 之后 `gen_root` 不该被任何一笔落库建出来。
async fn table_exists(db: &Surreal<Any>, table: &str) -> bool {
    let mut response = db.query("INFO FOR DB;").await.expect("info").check().expect("info statement");
    let info: Option<serde_json::Value> = response.take_serde(0).expect("decode info");
    info.as_ref()
        .and_then(|value| value.get("tables"))
        .and_then(|tables| tables.get(table))
        .is_some()
}

async fn seed_legacy_namespace(db: &Surreal<Any>) {
    db.query(
        "CREATE type::record('inst_info','direct_24383_73948');\
         CREATE type::record('aabb','direct_world_24383_73948');",
    )
    .await.expect("seed legacy").check().expect("seed legacy statements");
}

const ROOM_ROOT_A: RefNo = RefNo::new(24383, 10);

const ROOM_ROOT_B: RefNo = RefNo::new(24383, 20);

const PANEL_R1: RefNo = RefNo::new(24383, 500);

const PANEL_R2: RefNo = RefNo::new(24383, 600);

/// 行上的 `dbnum` 与根的 `dbno()` 同值（生产口径）——删干净的根对账时只剩根自己的 dbnum 可问。
fn room_record(root: RefNo, min: f32, max: f32) -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: format!("{}_{}", root.word0, root.word1),
        geometry_id: GeometryId::Element { refno: format!("{}/{}", root.word0, root.word1), },
        source_refno: root,
        dbnum: BATCH_DBNUM,
        world_bounds: [[min, 400.0, 400.0], [max, 600.0, 600.0]],
        ancestors: vec![packed_refno(root), packed_refno(RefNo::new(24383, 1))],
        ..baked_record()
    }
}

/// 两块面板盒：R1 占 x 0–1000，R2 占 x 500–1500（重叠段 500–1000 里的构件同属两间）。
/// 面板几何来自内存投影，与生产同一条 `from_projection` 路；盒子只用 AABB 判定就够，
fn room_calculator(dir: &std::path::Path) -> crate::room::model::MemoryRoomCalculator {
    room_calculator_with(dir, 0., None)
}

const BARE_PANEL_R3: RefNo = RefNo::new(24383, 700);

/// [`room_calculator`] 的可调版：R1 的盒子沿 x 平移 `r1_shift`（面板搬家的夹具），
fn room_calculator_with(
    dir: &std::path::Path,
    r1_shift: f32,
    bare_panel: Option<RefNo>,
) -> crate::room::model::MemoryRoomCalculator {
    use crate::room::model::{RoomPanelMap, RoomPanels, box_mesh_for_test};
    use crate::room::resident::{ MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel, };
    let r1_mesh = format!("panel_r1_{}", r1_shift as i64);
    box_mesh_for_test(glam::Vec3::new(r1_shift, 0., 0.), glam::Vec3::new(r1_shift + 1000., 1000., 1000.))
    .ser_to_file(&dir.join(format!("{r1_mesh}.mesh"))).unwrap();
    box_mesh_for_test(glam::Vec3::new(500., 0., 0.), glam::Vec3::new(1500., 1000., 1000.))
    .ser_to_file(&dir.join("panel_r2.mesh")).unwrap();
    let panel = |refno: RefNo, mesh: &str, min: [f32; 3], max: [f32; 3]| ProjectedGeometry {
        record_id: format!("{}_{}", refno.word0, refno.word1),
        geometry_id: GeometryId::Element { refno: format!("{}/{}", refno.word0, refno.word1), },
        source_refno: refno,
        noun: "PANE".into(),
        mesh_id: mesh.into(),
        world_bounds: [min, max],
        ancestors: vec![packed_refno(refno)],
        ..baked_record()
    };
    let r1: RefnoEnum = refno_from_e3d(PANEL_R1);
    let r2: RefnoEnum = refno_from_e3d(PANEL_R2);
    let mut rooms = vec![
        RoomPanels { room: "24383_501".into(), room_num: "R1".into(), panels: vec![r1], },
        RoomPanels { room: "24383_601".into(), room_num: "R2".into(), panels: vec![r2], },
    ];
    let mut all_panels = std::collections::HashSet::from([r1, r2]);
    if let Some(bare) = bare_panel {
        let r3: RefnoEnum = refno_from_e3d(bare);
        rooms.push(RoomPanels { room: "24383_701".into(), room_num: "R3".into(), panels: vec![r3], });
        all_panels.insert(r3);
    }
    let map = RoomPanelMap { rooms, all_panels };
    let model = std::sync::Arc::new(ResidentRoomModel::from_projection(
        ResidentManifest { form: ResidentForm::Latest, key: format!("rooms-fixture-{}", r1_shift as i64), },
        vec![],
        map,
        &[
            panel(PANEL_R1, &r1_mesh, [r1_shift, 0., 0.], [r1_shift + 1000., 1000., 1000.]),
            panel(PANEL_R2, "panel_r2", [500., 0., 0.], [1500., 1000., 1000.]),
        ],
        std::sync::Arc::<MeshCache>::default(),
    ));
    crate::room::model::MemoryRoomCalculator::new(model, dir.to_path_buf())
        .expect("room calculator")
}

async fn room_edges(db: &Surreal<Any>) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Edge {
        i: SurThing,
        o: SurThing,
    }
    let mut response = db
        .query("SELECT in AS i, out AS o FROM room_relate;")
        .await.expect("room edges").check().expect("room edge statement");
    let mut edges = response
        .take_serde::<Vec<Edge>>(0)
        .expect("room edge rows")
        .into_iter()
        .map(|edge| format!("{}->{}", record_id_raw(&edge.i), record_id_raw(&edge.o)))
        .collect::<Vec<_>>();
    edges.sort();
    edges
}

fn room_store(commits: Vec<ProjectionCommit>) -> ModelMemoryStore {
    let store = ModelMemoryStore::default();
    store.commit(ProjectionScope::Current, commits);
    store
}

fn root_commit(root: RefNo, records: Vec<ProjectedGeometry>) -> ProjectionCommit {
    let count = records.len();
    ProjectionCommit { upserts: records, receipt: Some(test_receipt(root, count)),..ProjectionCommit::default() }
}

/// 有 ACK 是 `ready`，没有是 `stale`——与退役前 `gen_root.publication_status` 同一口径。
async fn publication_status_of(store: &ModelMemoryStore, root: RefNo) -> &'static str {
    if store
        .publication_ack(ProjectionScope::Current, root)
        .is_some()
    {
        "ready"
    } else {
        "stale"
    }
}

async fn spatial_epoch(db: &Surreal<Any>) -> i64 {
    let mut response = db
        .query("RETURN spatial_epoch:current.value ?: 0;")
        .await.expect("spatial epoch").check().expect("spatial epoch statement");
    response
        .take_serde::<Option<i64>>(0)
        .expect("spatial epoch row")
        .unwrap_or_default()
}

async fn seed_pe(db: &Surreal<Any>) {
    db.query(
        "CREATE pe:⟨24383_73948⟩; CREATE pe:⟨24383_500⟩; CREATE pe:⟨24383_600⟩; \
         CREATE pe:⟨24383_9999⟩; CREATE pe:⟨24383_10⟩; CREATE pe:⟨24383_20⟩;",
    )
    .await.expect("seed").check().expect("seed statements");
}

async fn surreal_mem() -> Surreal<Any> {
    let db = surrealdb::engine::any::connect("mem://")
        .await.expect("mem surreal");
    db.use_ns("legacy_layout").use_db("legacy_layout").await.expect("namespace");
    crate::store_ops::embedded_surql::define_test_tables(&db).await;
    db
}

async fn count(db: &Surreal<Any>, table: &str) -> i64 {
    let mut response = db
        .query(format!("RETURN array::len((SELECT VALUE id FROM {table}));"))
        .await.expect("count").check().expect("count statement");
    response
        .take_serde::<Option<i64>>(0)
        .expect("count row")
        .unwrap_or_default()
}

async fn count_record(db: &Surreal<Any>, table: &str, id: &str) -> i64 {
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {table} \
             WHERE id=type::record('{table}','{id}')));"
        ))
        .await.expect("count record").check().expect("count record statement");
    response
        .take_serde::<Option<i64>>(0)
        .expect("count record row")
        .unwrap_or_default()
}

fn ptset_of(
    root: RefNo,
    member: RefNo,
    noun: &str,
    points: &[(u32, [f64; 3], [f64; 3], Option<f64>)],
) -> crate::model::ptset_rows::ProjectedPointSet {
    use crate::model::ptset_rows::{ProjectedPoint, ProjectedPointSet};
    ProjectedPointSet {
        root,
        refno: member,
        noun: noun.into(),
        points: points
            .iter()
            .map(|(number, pt, dir, bore)| ProjectedPoint {
                number: *number,
                noun: "PTAX".into(),
                pt: *pt,
                dir: *dir,
                bore: *bore,
            })
            .collect(),
        unresolved: Vec::new(),
        reason: points.is_empty().then(|| "no catalogue chain".to_string()),
    }
}

mod part1;
mod part2;
