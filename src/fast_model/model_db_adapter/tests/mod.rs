use super::*;


pub(super) use e3d_model::primitive_instance::PrimitiveMeshKey;

pub(super) use glam::DMat4;


pub(super) use crate::fast_model::model_memory_store::{CommitScope, ProjectedTube, ProjectionCommit};


const BRANCH: RefNo = RefNo::new(24383, 73948);

/// 夹具根 `24383/*` 按 word0 解出的库号（`RefNo::dbno`）；记录上写的 `dbnum: 7997` 是
/// 另一回事，跨根合块的对账两个都问。
const BATCH_DBNUM: u32 = RefNo::new(24383, 1).dbno();

/// 派生几何的记录 id 就是身份摘要，形状如此（真值是 64 位，夹具截短）。
const TUBE_A: &str = "a1b2c3d4";

const TUBE_B: &str = "e5f60718";


fn baked_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_73948".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/73948".into(),
        },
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


/// 嵌套生成根：显著节点名下的显著节点也是根，`enumerate_generation_roots_in_subtree`
/// 会把它单独出成一根。
const NESTED_ROOT: RefNo = RefNo::new(24383, 500);


/// 挂在嵌套根 [`NESTED_ROOT`] 名下的一件几何。祖先链是全库的，所以它同时挂在
/// 祖先根 24383_1 下面——两个根的对账都会看见这一行。
fn nested_root_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_600".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/600".into(),
        },
        source_refno: RefNo::new(24383, 600),
        ancestors: vec![
            packed_refno(RefNo::new(24383, 600)),
            packed_refno(NESTED_ROOT),
            packed_refno(RefNo::new(24383, 1)),
        ],
        ..baked_record()
    }
}


/// 另一个来源上的共享图元，用来跟 [`baked_record`] 同场出现而不撞 id。
fn other_canonical_record() -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: "24383_500".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/500".into(),
        },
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
        tube: Some(ProjectedTube {
            route_ordinal,
            from: RefNo::new(24383, 10),
            to: RefNo::new(24383, 20),
            invalid: false,
        }),
        ..baked_record()
    }
}


/// 一块删除语句逐句过：带谓词的 EXPLAIN 必须落在对应索引上、计划里不许出现
/// `Iterate Table`；其余一律是 `LET` 或 `DELETE $数组` 直接点名，一个 `WHERE` 都不许有。
/// 返回带谓词的那几条，调用方钉数量——语句多一条少一条都要露出来，免得下次往块里加一句
/// 谓词删、没人来 EXPLAIN 它。
///
/// 谓词里引用的 `$参数` 照生产的样子先 `LET` 再用（值从 `bindings` 里取），测的是
/// 「参数数组 + IN」「参数记录 + =」这些真实形状，不是内联字面量。计划里带记录 id
/// （`geo_relate` 那句的 `value` 是一串 `inst_info:…`）过不了 `serde_json::Value`，
/// 所以按 `surrealdb::Value` 取、用它的 Display 当文本比对。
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
        let plan: surrealdb::Value = response.take(prelude.len()).unwrap();
        plan.to_string()
    }

    let mut predicated = Vec::new();
    for statement in sql
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_end_matches(';'))
    {
        let select = if let Some((_, select)) = statement.split_once(" = SELECT ") {
            Some(format!("SELECT {select}"))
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
                    !plan.contains("Iterate Table") && plan.contains(&index),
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


/// 库里全部管身行的 `world_trans.d.scale.z`——单位圆柱的长度就写在这一格。
async fn tube_scale_z(db: &Surreal<Any>) -> Vec<f32> {
    let mut response = db
        .query("SELECT VALUE world_trans.d.scale FROM tubi_relate;")
        .await
        .expect("scale")
        .check()
        .expect("scale statement");
    response
        .take::<Vec<[f32; 3]>>(0)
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
    let mut response = db
        .query("INFO FOR DB;")
        .await
        .expect("info")
        .check()
        .expect("info statement");
    let info: Option<serde_json::Value> = response.take(0).expect("decode info");
    info.as_ref()
        .and_then(|value| value.get("tables"))
        .and_then(|tables| tables.get(table))
        .is_some()
}


async fn seed_legacy_namespace(db: &Surreal<Any>) {
    db.query(
        "CREATE type::thing('inst_info','direct_24383_73948');\
         CREATE type::thing('aabb','direct_world_24383_73948');",
    )
    .await
    .expect("seed legacy")
    .check()
    .expect("seed legacy statements");
}


// ---- ADR-073 D1：逐根房间归属随模型行同事务落边 ------------------------------------

const ROOM_ROOT_A: RefNo = RefNo::new(24383, 10);

const ROOM_ROOT_B: RefNo = RefNo::new(24383, 20);

const PANEL_R1: RefNo = RefNo::new(24383, 500);

const PANEL_R2: RefNo = RefNo::new(24383, 600);


/// 一根一件的夹具记录：根就是构件自己，盒子沿 x 从 `min` 到 `max`、y / z 落在 400–600。
/// 行上的 `dbnum` 与根的 `dbno()` 同值（生产口径）——删干净的根对账时只剩根自己的 dbnum 可问。
fn room_record(root: RefNo, min: f32, max: f32) -> ProjectedGeometry {
    ProjectedGeometry {
        record_id: format!("{}_{}", root.word0, root.word1),
        geometry_id: GeometryId::Element {
            refno: format!("{}/{}", root.word0, root.word1),
        },
        source_refno: root,
        dbnum: BATCH_DBNUM,
        world_bounds: [[min, 400.0, 400.0], [max, 600.0, 600.0]],
        ancestors: vec![packed_refno(root), packed_refno(RefNo::new(24383, 1))],
        ..baked_record()
    }
}


/// 两块面板盒：R1 占 x 0–1000，R2 占 x 500–1500（重叠段 500–1000 里的构件同属两间）。
/// 面板几何来自内存投影，与生产同一条 `from_projection` 路；盒子只用 AABB 判定就够，
/// 落在盒里的构件不读任何网格文件。
fn room_calculator(
    dir: &std::path::Path,
) -> crate::fast_model::room_model::MemoryRoomCalculator {
    room_calculator_with(dir, 0., None)
}


/// 在册却没几何的第三块面板（房间 R3）：ADR-073 D9 保护集的夹具。
const BARE_PANEL_R3: RefNo = RefNo::new(24383, 700);


/// [`room_calculator`] 的可调版：R1 的盒子沿 x 平移 `r1_shift`（面板搬家的夹具），
/// `bare_panel` 是在册却没几何的面板（D9 保护集的夹具）。
fn room_calculator_with(
    dir: &std::path::Path,
    r1_shift: f32,
    bare_panel: Option<RefNo>,
) -> crate::fast_model::room_model::MemoryRoomCalculator {
    use crate::fast_model::room_model::{RoomPanelMap, RoomPanels, box_mesh_for_test};
    use crate::fast_model::room_resident::{
        MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel,
    };
    let r1_mesh = format!("panel_r1_{}", r1_shift as i64);
    box_mesh_for_test(
        glam::Vec3::new(r1_shift, 0., 0.),
        glam::Vec3::new(r1_shift + 1000., 1000., 1000.),
    )
    .ser_to_file(&dir.join(format!("{r1_mesh}.mesh")))
    .unwrap();
    box_mesh_for_test(
        glam::Vec3::new(500., 0., 0.),
        glam::Vec3::new(1500., 1000., 1000.),
    )
    .ser_to_file(&dir.join("panel_r2.mesh"))
    .unwrap();
    let panel = |refno: RefNo, mesh: &str, min: [f32; 3], max: [f32; 3]| ProjectedGeometry {
        record_id: format!("{}_{}", refno.word0, refno.word1),
        geometry_id: GeometryId::Element {
            refno: format!("{}/{}", refno.word0, refno.word1),
        },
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
        RoomPanels {
            room: "24383_501".into(),
            room_num: "R1".into(),
            panels: vec![r1],
        },
        RoomPanels {
            room: "24383_601".into(),
            room_num: "R2".into(),
            panels: vec![r2],
        },
    ];
    let mut all_panels = std::collections::HashSet::from([r1, r2]);
    if let Some(bare) = bare_panel {
        let r3: RefnoEnum = refno_from_e3d(bare);
        rooms.push(RoomPanels {
            room: "24383_701".into(),
            room_num: "R3".into(),
            panels: vec![r3],
        });
        all_panels.insert(r3);
    }
    let map = RoomPanelMap { rooms, all_panels };
    let model = std::sync::Arc::new(ResidentRoomModel::from_projection(
        ResidentManifest {
            form: ResidentForm::Latest,
            key: format!("rooms-fixture-{}", r1_shift as i64),
        },
        vec![],
        map,
        &[
            panel(
                PANEL_R1,
                &r1_mesh,
                [r1_shift, 0., 0.],
                [r1_shift + 1000., 1000., 1000.],
            ),
            panel(PANEL_R2, "panel_r2", [500., 0., 0.], [1500., 1000., 1000.]),
        ],
        std::sync::Arc::<MeshCache>::default(),
    ));
    crate::fast_model::room_model::MemoryRoomCalculator::new(model, dir.to_path_buf())
        .expect("room calculator")
}


/// 库里全部房间边，`面板->构件` 形态、按字典序。
async fn room_edges(db: &Surreal<Any>) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Edge {
        i: String,
        o: String,
    }
    let mut response = db
        .query("SELECT <string>in AS i, <string>out AS o FROM room_relate;")
        .await
        .expect("room edges")
        .check()
        .expect("room edge statement");
    let mut edges = response
        .take::<Vec<Edge>>(0)
        .expect("room edge rows")
        .into_iter()
        .map(|edge| format!("{}->{}", edge.i, edge.o))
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
    ProjectionCommit {
        upserts: records,
        receipt: Some(test_receipt(root, count)),
        ..ProjectionCommit::default()
    }
}


/// 逐根凭证行退役（ADR-079）之后，「这根这一轮成了没成」看进程内的发布 ACK：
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
        .await
        .expect("spatial epoch")
        .check()
        .expect("spatial epoch statement");
    response
        .take::<Option<i64>>(0)
        .expect("spatial epoch row")
        .unwrap_or_default()
}


async fn seed_pe(db: &Surreal<Any>) {
    db.query(
        "CREATE pe:⟨24383_73948⟩; CREATE pe:⟨24383_500⟩; CREATE pe:⟨24383_600⟩; \
         CREATE pe:⟨24383_9999⟩; CREATE pe:⟨24383_10⟩; CREATE pe:⟨24383_20⟩;",
    )
    .await
    .expect("seed")
    .check()
    .expect("seed statements");
}


async fn surreal_mem() -> Surreal<Any> {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem surreal");
    db.use_ns("legacy_layout")
        .use_db("legacy_layout")
        .await
        .expect("namespace");
    db
}


async fn count(db: &Surreal<Any>, table: &str) -> i64 {
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {table}));"
        ))
        .await
        .expect("count")
        .check()
        .expect("count statement");
    response
        .take::<Option<i64>>(0)
        .expect("count row")
        .unwrap_or_default()
}


async fn count_record(db: &Surreal<Any>, table: &str, id: &str) -> i64 {
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {table} \
             WHERE id=type::thing('{table}','{id}')));"
        ))
        .await
        .expect("count record")
        .check()
        .expect("count record statement");
    response
        .take::<Option<i64>>(0)
        .expect("count record row")
        .unwrap_or_default()
}


fn ptset_of(
    root: RefNo,
    member: RefNo,
    noun: &str,
    points: &[(u32, [f64; 3], [f64; 3], Option<f64>)],
) -> crate::fast_model::ptset_rows::ProjectedPointSet {
    use crate::fast_model::ptset_rows::{ProjectedPoint, ProjectedPointSet};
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
