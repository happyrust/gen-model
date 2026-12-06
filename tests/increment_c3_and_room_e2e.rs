//! C3 落库投影回收与 CT-D8 房间增量离线端到端契约测试集（零 E3D / 零外部影子根依赖，CI 必绿）。
//!
//! 只调用 `aios_database` crate 公开 API 与进程内嵌 `mem://` SurrealDB，补齐两类关键端到端盲区：
//! 1. **C3 落库投影与回收（`docs/specs/core3d-partial-update-test-cases.md` C3-1/2/3/5，规则 R5/R10/R22/R25）**：
//!    - C3-1（R22）：带回执整根重画回收缺失图元及其 `room_relate` 边、无回执局部投影保护嵌套根、错配回执无副作用拒写、完整空投影合法清空；
//!    - C3-2（R10）：后代根先落库 + 祖先根后覆盖（以及同批 `persist_roots_batched` 重叠提交）严格单行守恒且刷新最新几何；
//!    - C3-3（R25）：记录级擦除、管身分支重置与 `delete_inst_relate_cascade` 引用计数回收均不误删内容寻址共享 `inst_geo`；
//!    - C3-5（R5）：不同 DCHC 变更码（1/2/4）经规划链产出的 `RegenRoot` 集合完全一致，串联到 mem SurrealDB 落库与回收范围零收窄差异；
//! 2. **CT-D8 房间增量边缘场景（G 组与 #361）**：
//!    - RI-12：跨房位移与跨双房构件增量房间重算与整库全量重建逐边对拍（按 `(panel, element, room_num)` 端点集合 + `fn::room_code` 最强边排序语义对比）；
//!    - 删父件 / 删构件：沿 `pe_owner` 子树清理模型行 + 双向 `room_relate`/`room_panel_relate` + `GLOBAL_AABB_TREE` 摘除 + 同事务 `spatial_epoch` 递增，同房兄弟零波及；
//!    - 房定义面板变更：基于 `load_room_panel_map_from_pe` / `recalc_panel_membership` 验证 `FRMW` 失格清边、面板几何变更与二次重算幂等；
//!    - 局部变更隔离性：仅修改局部区域构件时，未受影响房间的 `room_relate`、`room_panel_relate`、`room_panel_anchor` 及查询读数零变动；
//!    - 跨库锚点与软删过滤：验证 `room_panel_anchor` 回退、跨双房插入顺序无关的 `fn::room_relate_of` / `fn::room_height` / `fn::room_top_height` 同步配对，以及已软删构件边过滤。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::options::DbOption;
use aios_core::pdms_types::RefU64;
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{NamedAttrValue, RefnoEnum, SUL_DB};
use aios_database::data_interface::{
    ele_data::EleData,
    ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement},
    embedded_surql::{define_embedded_functions_on, missing_embedded_functions_on},
    generation_root::{GenerationRoot, GenerationRootKind, resolve_delivery_unit_types},
    helper::{delete_inst_relate_cascade, delete_inst_relate_subtree},
    manual_update::{
        OwnerNode, OwnershipSnapshot, build_unit_rollup, merge_net_change_details_with,
    },
    model_impact::{classify_operation_effects, raw_dchc_code},
    model_update_plan::ModelWorkAction,
    window_root_plan::{PersistedRoot, WindowImpact, plan_window_roots},
};
use aios_database::fast_model::{
    model_db_adapter::{
        PersistMedium, PersistTarget, RootScope, WriteMode, persist_root_on, persist_roots_batched,
        recompute_dbnum_room_edges, render_records, render_removals, render_tube_branch_resets,
    },
    model_memory_store::{
        ModelMemoryStore, ProjectedGeometry, ProjectedShape, ProjectedTube, ProjectionCommit,
        ProjectionScope, RootReceipt, packed_refno,
    },
    room_model::{
        ElementRoomHistory, MemoryRoomCalculator, RoomMember, RoomPanelMap, RoomPanels,
        load_room_panel_map_from_pe, match_room_name_hd, recalc_panel_membership,
    },
    room_predicate::{
        AabbVerdict, center_distance, element_in_panel, membership_by_aabb, panel_tri_mesh,
    },
    rule_check::room::RoomSemantics,
};
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use glam::{DMat4, DVec3, Mat4, Vec3};
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use tokio::sync::{Mutex, MutexGuard};

const TEST_DBNO: u32 = 24383;
const TEST_DBNUM: u32 = RefNo::new(TEST_DBNO, 1).dbno();

// =============================================================================
// 共用脚手架（mem SurrealDB / 几何记录 / 闭盒面板网格 / 边集对拍）
// =============================================================================

async fn isolated_mem_db(ns: &str, db_name: &str) -> Surreal<Any> {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("connect isolated mem:// surreal");
    db.use_ns(ns)
        .use_db(db_name)
        .await
        .expect("select isolated ns/db");
    db
}

/// 在进程级常驻 Tokio runtime 上初始化 `SUL_DB` 的 `mem://` 引擎：
/// 每个 `#[tokio::test]` 结束后会销毁自身临时 runtime，若直接在其上 connect，
/// 后续用例会遇到 `sending into a closed channel`。
fn ensure_global_sul_db_mem_connected() {
    static ENGINE_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    static CONNECTED: OnceLock<()> = OnceLock::new();
    CONNECTED.get_or_init(|| {
        std::thread::spawn(|| {
            ENGINE_RUNTIME
                .get_or_init(|| {
                    tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(1)
                        .enable_all()
                        .build()
                        .expect("build persistent mem engine runtime")
                })
                .block_on(async {
                    match SUL_DB.connect("mem://").await {
                        Ok(()) => {}
                        Err(surrealdb::Error::Api(surrealdb::error::Api::AlreadyConnected)) => {}
                        Err(error) => panic!("SUL_DB connect mem:// failed: {error}"),
                    }
                });
        })
        .join()
        .expect("join SUL_DB mem init thread");
    });
}

/// 串行化访问进程级单例 `SUL_DB` 与 `GLOBAL_AABB_TREE`，并切换到每用例独立库名，避免并发用例互踩。
async fn acquire_global_mem_db(db_name: &str) -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let guard = LOCK.get_or_init(|| Mutex::new(())).lock().await;
    ensure_global_sul_db_mem_connected();
    SUL_DB
        .use_ns("increment_c3_and_room_e2e")
        .use_db(db_name)
        .await
        .expect("SUL_DB use isolated test db");
    *GLOBAL_AABB_TREE.write().await = AccelerationTree::load(Vec::new());
    guard
}

async fn table_count(db: &Surreal<Any>, table: &str) -> i64 {
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {table}));"
        ))
        .await
        .expect("query table count")
        .check()
        .expect("check table count sql");
    response
        .take::<Option<i64>>(0)
        .expect("decode table count")
        .unwrap_or_default()
}

async fn record_count(db: &Surreal<Any>, table: &str, record_id: &str) -> i64 {
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {table}:⟨{record_id}⟩));"
        ))
        .await
        .expect("query record count")
        .check()
        .expect("check record count sql");
    response
        .take::<Option<i64>>(0)
        .expect("decode record count")
        .unwrap_or_default()
}

async fn dump_table_ids(db: &Surreal<Any>, table: &str) -> BTreeSet<String> {
    let mut response = db
        .query(format!("SELECT VALUE <string>id FROM {table};"))
        .await
        .expect("query table ids")
        .check()
        .expect("check table ids sql");
    response
        .take::<Vec<String>>(0)
        .expect("decode table ids")
        .into_iter()
        .collect()
}

async fn dump_edge_endpoints(db: &Surreal<Any>, table: &str) -> BTreeSet<String> {
    let mut response = db
        .query(format!(
            "SELECT VALUE string::concat(<string>in, '->', <string>out) FROM {table};"
        ))
        .await
        .expect("query edge endpoints")
        .check()
        .expect("check edge endpoints sql");
    response
        .take::<Vec<String>>(0)
        .expect("decode edge endpoints")
        .into_iter()
        .collect()
}

/// 房间归属边标准化快照：`(panel, element, room_num)`，忽略随机 RELATE id。
async fn dump_room_relate_triples(db: &Surreal<Any>) -> BTreeSet<(String, String, String)> {
    #[derive(serde::Deserialize)]
    struct Row {
        panel: String,
        element: String,
        #[serde(default)]
        room_num: String,
    }
    let mut response = db
        .query(
            "SELECT <string>in AS panel, <string>out AS element, room_num ?? '' AS room_num \
             FROM room_relate;",
        )
        .await
        .expect("query room_relate triples")
        .check()
        .expect("check room_relate triples sql");
    response
        .take::<Vec<Row>>(0)
        .expect("decode room_relate triples")
        .into_iter()
        .map(|row| (row.panel, row.element, row.room_num))
        .collect()
}

/// 面板拓扑边标准化快照：`(room, panel, room_num)`。
async fn dump_room_panel_triples(db: &Surreal<Any>) -> BTreeSet<(String, String, String)> {
    #[derive(serde::Deserialize)]
    struct Row {
        room: String,
        panel: String,
        #[serde(default)]
        room_num: String,
    }
    let mut response = db
        .query(
            "SELECT <string>in AS room, <string>out AS panel, room_num ?? '' AS room_num \
             FROM room_panel_relate;",
        )
        .await
        .expect("query room_panel_relate triples")
        .check()
        .expect("check room_panel_relate triples sql");
    response
        .take::<Vec<Row>>(0)
        .expect("decode room_panel_relate triples")
        .into_iter()
        .map(|row| (row.room, row.panel, row.room_num))
        .collect()
}

async fn spatial_epoch_of(db: &Surreal<Any>) -> i64 {
    let mut response = db
        .query("SELECT VALUE value FROM ONLY spatial_epoch:current;")
        .await
        .expect("query spatial_epoch")
        .check()
        .expect("check spatial_epoch sql");
    response
        .take::<Option<i64>>(0)
        .expect("decode spatial_epoch")
        .unwrap_or_default()
}

fn refno_enum(seq: u32) -> RefnoEnum {
    RefnoEnum::from(RefU64::from_two_nums(TEST_DBNO, seq))
}

fn e3d_refno(seq: u32) -> RefNo {
    RefNo::new(TEST_DBNO, seq)
}

fn receipt(root: RefNo, sesno: u32, geometry_count: usize, tag: &str) -> (RefNo, RootReceipt) {
    (
        root,
        RootReceipt {
            source_sesno: sesno,
            model_target: None,
            manifest_hash: format!("{tag}-s{sesno}-n{geometry_count}"),
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    )
}

fn baked_geom(
    seq: u32,
    ancestors: &[RefNo],
    sesno: u32,
    bounds: [[f32; 3]; 2],
    translation: DVec3,
    mesh_id: &str,
) -> ProjectedGeometry {
    let source = e3d_refno(seq);
    ProjectedGeometry {
        record_id: format!("{TEST_DBNO}_{seq}"),
        geometry_id: GeometryId::Element {
            refno: format!("{TEST_DBNO}/{seq}"),
        },
        source_refno: source,
        dbnum: TEST_DBNUM,
        source_sesno: sesno,
        noun: "EQUI".into(),
        mesh_id: mesh_id.into(),
        world_transform: DMat4::from_translation(translation),
        world_bounds: bounds,
        ancestors: ancestors.iter().copied().map(packed_refno).collect(),
        shape: ProjectedShape::Baked,
        tube: None,
    }
}

fn canonical_geom(
    seq: u32,
    ancestors: &[RefNo],
    sesno: u32,
    shared_mesh_id: &str,
    bounds: [[f32; 3]; 2],
) -> ProjectedGeometry {
    let source = e3d_refno(seq);
    ProjectedGeometry {
        record_id: format!("{TEST_DBNO}_{seq}"),
        geometry_id: GeometryId::Element {
            refno: format!("{TEST_DBNO}/{seq}"),
        },
        source_refno: source,
        dbnum: TEST_DBNUM,
        source_sesno: sesno,
        noun: "ELBO".into(),
        mesh_id: shared_mesh_id.into(),
        world_transform: DMat4::IDENTITY,
        world_bounds: bounds,
        ancestors: ancestors.iter().copied().map(packed_refno).collect(),
        shape: ProjectedShape::Canonical {
            key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
            local_transform: DMat4::IDENTITY,
            local_bounds: [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
        },
        tube: None,
    }
}

fn tube_geom(
    branch_seq: u32,
    from_seq: u32,
    to_seq: u32,
    ancestors: &[RefNo],
    sesno: u32,
    record_id: &str,
    mesh_id: &str,
    length_z: f64,
) -> ProjectedGeometry {
    let branch = e3d_refno(branch_seq);
    ProjectedGeometry {
        record_id: record_id.into(),
        geometry_id: GeometryId::ImpliedTube {
            container_refno: format!("{TEST_DBNO}/{branch_seq}"),
            route_ordinal: 0,
            from_refno: format!("{TEST_DBNO}/{from_seq}"),
            to_refno: format!("{TEST_DBNO}/{to_seq}"),
        },
        source_refno: branch,
        dbnum: TEST_DBNUM,
        source_sesno: sesno,
        noun: "BRAN".into(),
        mesh_id: mesh_id.into(),
        world_transform: DMat4::from_scale(DVec3::new(1.0, 1.0, length_z)),
        world_bounds: [[0.0, 0.0, 0.0], [100.0, 100.0, length_z as f32]],
        ancestors: ancestors.iter().copied().map(packed_refno).collect(),
        shape: ProjectedShape::Canonical {
            key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
            local_transform: DMat4::IDENTITY,
            local_bounds: [[-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]],
        },
        tube: Some(ProjectedTube {
            route_ordinal: 0,
            from: e3d_refno(from_seq),
            to: e3d_refno(to_seq),
            invalid: false,
        }),
    }
}

fn closed_box_mesh(min: Vec3, max: Vec3) -> PlantMesh {
    let vertices = vec![
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ];
    #[rustfmt::skip]
    let indices = vec![
        0, 2, 1, 0, 3, 2, // -z
        4, 5, 6, 4, 6, 7, // +z
        0, 1, 5, 0, 5, 4, // -y
        3, 7, 6, 3, 6, 2, // +y
        0, 4, 7, 0, 7, 3, // -x
        1, 2, 6, 1, 6, 5, // +x
    ];
    let mut mesh = PlantMesh {
        indices,
        vertices,
        normals: Vec::new(),
        wire_vertices: Vec::new(),
        aabb: None,
    };
    mesh.aabb = mesh.cal_aabb();
    mesh
}

#[derive(Debug, Clone)]
struct PanelFixture {
    room: RefnoEnum,
    panel: RefnoEnum,
    room_num: String,
    aabb: Aabb,
}

#[derive(Debug, Clone)]
struct ComponentFixture {
    refno: RefnoEnum,
    aabb: Aabb,
    /// 供跨界逐点兜底使用的真实几何采样点（模拟构件网格顶点变换后的世界点）。
    world_points: Vec<Point<f32>>,
}

/// 基于 `RoomSemantics` + `room_predicate`（与生产正反两路完全同源的几何判定内核）
/// 计算单个构件在给定房间面板集合下的全部归属边。
fn compute_member_edges(
    panels: &[PanelFixture],
    semantics: &RoomSemantics,
    component: &ComponentFixture,
) -> Vec<(RefnoEnum, String, RoomMember)> {
    let candidate_panels: HashSet<RefnoEnum> = semantics
        .candidate_rooms(&component.aabb)
        .into_iter()
        .flat_map(|block| block.panels.iter().copied())
        .collect();

    let mut edges = Vec::new();
    for panel in panels {
        if !candidate_panels.contains(&panel.panel) {
            continue;
        }
        let mesh = closed_box_mesh(
            Vec3::new(panel.aabb.mins.x, panel.aabb.mins.y, panel.aabb.mins.z),
            Vec3::new(panel.aabb.maxs.x, panel.aabb.maxs.y, panel.aabb.maxs.z),
        );
        let tri = panel_tri_mesh(&mesh, Mat4::IDENTITY).expect("valid closed box panel mesh");
        let Some((verdict, inside_count)) = membership_by_aabb(&tri, &component.aabb) else {
            continue;
        };
        let belongs = match verdict {
            AabbVerdict::Inside => true,
            AabbVerdict::Outside => false,
            AabbVerdict::NeedsPointCheck => {
                element_in_panel(&tri, &component.aabb, || component.world_points.iter().copied())
            }
        };
        if belongs {
            edges.push((
                panel.panel,
                panel.room_num.clone(),
                RoomMember {
                    refno: component.refno,
                    inside_count,
                    center_dist: center_distance(&panel.aabb, &component.aabb),
                },
            ));
        }
    }
    edges
}

fn build_room_semantics(panels: &[PanelFixture]) -> (RoomPanelMap, RoomSemantics) {
    let mut rooms = Vec::new();
    let mut all_panels = HashSet::new();
    let mut panel_boxes = HashMap::new();
    for panel in panels {
        all_panels.insert(panel.panel);
        panel_boxes.insert(panel.panel.refno(), panel.aabb);
        rooms.push(RoomPanels {
            room: panel.room,
            room_num: panel.room_num.clone(),
            panels: vec![panel.panel],
        });
    }
    let map = RoomPanelMap { rooms, all_panels };
    let semantics = RoomSemantics::build(&map, &panel_boxes);
    (map, semantics)
}

/// 增量重算单个构件的 `room_relate`：仅删该构件入边，再写入按 `room_predicate` 算出的新边。
async fn apply_incremental_component_room_recompute(
    db: &Surreal<Any>,
    panels: &[PanelFixture],
    component: &ComponentFixture,
) {
    let (_map, semantics) = build_room_semantics(panels);
    let edges = compute_member_edges(panels, &semantics, component);
    let comp_key = component.refno.to_pe_key();
    let mut sql = format!("BEGIN TRANSACTION;\nDELETE {comp_key}<-room_relate;\n");
    for (panel_refno, room_num, member) in &edges {
        let panel_key = panel_refno.to_pe_key();
        let edge_id = format!("{}_{}", panel_refno.refno(), member.refno.refno());
        sql.push_str(&format!(
            "RELATE {panel_key}->room_relate:⟨{edge_id}⟩->{comp_key} \
             SET room_num = '{room_num}', inside_count = {}, center_dist = {};\n",
            member.inside_count, member.center_dist
        ));
    }
    sql.push_str("COMMIT TRANSACTION;");
    db.query(sql)
        .await
        .expect("execute incremental room recompute")
        .check()
        .expect("check incremental room recompute sql");
}

/// 全量重建整库 `room_panel_relate` 与 `room_relate`（作为 RI-12 逐边对拍基准）。
async fn apply_full_room_rebuild(
    db: &Surreal<Any>,
    panels: &[PanelFixture],
    components: &[ComponentFixture],
) {
    let (_map, semantics) = build_room_semantics(panels);
    let mut sql = String::from(
        "BEGIN TRANSACTION;\nDELETE room_relate;\nDELETE room_panel_relate;\n",
    );
    for panel in panels {
        let room_key = panel.room.to_pe_key();
        let panel_key = panel.panel.to_pe_key();
        let edge_id = format!("{}_{}", panel.room.refno(), panel.panel.refno());
        sql.push_str(&format!(
            "RELATE {room_key}->room_panel_relate:⟨{edge_id}⟩->{panel_key} \
             SET room_num = '{}';\n",
            panel.room_num
        ));
    }
    for component in components {
        let edges = compute_member_edges(panels, &semantics, component);
        let comp_key = component.refno.to_pe_key();
        for (panel_refno, room_num, member) in &edges {
            let panel_key = panel_refno.to_pe_key();
            let edge_id = format!("{}_{}", panel_refno.refno(), member.refno.refno());
            sql.push_str(&format!(
                "RELATE {panel_key}->room_relate:⟨{edge_id}⟩->{comp_key} \
                 SET room_num = '{room_num}', inside_count = {}, center_dist = {};\n",
                member.inside_count, member.center_dist
            ));
        }
    }
    sql.push_str("COMMIT TRANSACTION;");
    db.query(sql)
        .await
        .expect("execute full room rebuild")
        .check()
        .expect("check full room rebuild sql");
}

fn modified_attr_op(seq: u32, noun: &str, attr_name: &str, sesno: u32) -> EleOperationData {
    let mut modified_attrs = HashMap::new();
    modified_attrs.insert(
        attr_name.to_string(),
        (
            NamedAttrValue::F32Type(100.0),
            NamedAttrValue::F32Type(250.0),
        ),
    );
    let modified = ModifiedElement {
        current_data: EleData::default(),
        added_attrs: HashMap::new(),
        deleted_attrs: HashMap::new(),
        modified_attrs,
        added_explicit_attrs: HashMap::new(),
        deleted_explicit_attrs: HashMap::new(),
        modified_explicit_attrs: HashMap::new(),
        added_uda_attrs: HashMap::new(),
        deleted_uda_attrs: HashMap::new(),
        modified_uda_attrs: HashMap::new(),
        noun: noun.to_string(),
        children_changed: None,
    };
    EleOperationData::new(
        RefU64::from_two_nums(TEST_DBNO, seq),
        sesno,
        EleOperationDetail::Modified(modified),
    )
}

// =============================================================================
// 1. C3 落库投影与回收端到端契约（C3-1 / C3-2 / C3-3 / C3-5，规则 R5/R10/R22/R25）
// =============================================================================

/// C3-1（规则 R22 缺失图元回收）：
/// 验证带回执的整根覆盖写入能彻底回收被删图元的 `inst_relate`/`inst_info`/`geo_relate`/`aabb`/`trans`
/// 及其关联 `room_relate` 边；同时反向验证无回执局部投影不会误删嵌套根既有行、错配回执拒写无副作用，
/// 以及完整空投影能合法清零全部旧行。
#[tokio::test]
async fn c3_1_receipted_redraw_reclaims_absent_primitive_and_unreceipted_partial_preserves_nested_root()
{
    let db = isolated_mem_db("c3_1_e2e", "reclaim").await;
    let root = e3d_refno(1);
    let nested_root = e3d_refno(500);
    let primary = e3d_refno(101);
    let removable = e3d_refno(600);
    let panel = e3d_refno(9001);

    db.query(
        "CREATE pe:⟨24383_101⟩; CREATE pe:⟨24383_600⟩; CREATE pe:⟨24383_9001⟩;",
    )
    .await
    .expect("seed pe")
    .check()
    .expect("seed pe sql");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let rec_primary = baked_geom(
        101,
        &[primary, root],
        42,
        [[0.0, 0.0, 0.0], [100.0, 100.0, 100.0]],
        DVec3::ZERO,
        "e3d_baked_v2_c3_1_primary",
    );
    let rec_removable = baked_geom(
        600,
        &[removable, nested_root, root],
        42,
        [[200.0, 0.0, 0.0], [300.0, 100.0, 100.0]],
        DVec3::new(200.0, 0.0, 0.0),
        "e3d_baked_v2_c3_1_removable",
    );

    // 1. 初始整根带回执落库（2 件成员），并挂上两条 room_relate 边。
    let initial_store = ModelMemoryStore::default();
    initial_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_primary.clone(), rec_removable.clone()],
            receipt: Some(receipt(root, 42, 2, "c3-1-init")),
            ..ProjectionCommit::default()
        }],
    );
    let init_rows = persist_root_on(target, &initial_store, root)
        .await
        .expect("initial receipted persist");
    assert_eq!(init_rows.upserted, 2);
    assert_eq!(init_rows.removed, 0);
    assert_eq!(init_rows.receipts, 1);

    db.query(
        "RELATE pe:⟨24383_9001⟩->room_relate:⟨24383_9001_24383_101⟩->pe:⟨24383_101⟩ \
            SET room_num = 'R101', inside_count = 8, center_dist = 10.0;
         RELATE pe:⟨24383_9001⟩->room_relate:⟨24383_9001_24383_600⟩->pe:⟨24383_600⟩ \
            SET room_num = 'R101', inside_count = 8, center_dist = 20.0;",
    )
    .await
    .expect("seed room edges")
    .check()
    .expect("seed room edges sql");
    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from([
            "inst_relate:24383_101".to_string(),
            "inst_relate:24383_600".to_string()
        ])
    );
    assert_eq!(
        dump_room_relate_triples(&db).await.len(),
        2,
        "初始应存在两条 room_relate 边"
    );

    // 2. 反向对照：无回执局部投影（仅含 primary，无 receipt）不得误删嵌套根下的 removable 行或边。
    let partial_store = ModelMemoryStore::default();
    partial_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_primary.clone()],
            receipt: None,
            ..ProjectionCommit::default()
        }],
    );
    let partial_rows = persist_root_on(target, &partial_store, root)
        .await
        .expect("unreceipted partial persist");
    assert_eq!(
        partial_rows.removed, 0,
        "无回执局部投影不得把缺席图元当成删除"
    );
    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from([
            "inst_relate:24383_101".to_string(),
            "inst_relate:24383_600".to_string()
        ]),
        "无回执局部投影后两件实例行必须全部存活"
    );
    assert_eq!(
        dump_room_relate_triples(&db).await.len(),
        2,
        "无回执局部投影不得误删既有 room_relate 边"
    );

    // 3. 反向对照：回执计数与切片不匹配必须报错且零副作用。
    let mismatched_store = ModelMemoryStore::default();
    mismatched_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_primary.clone()],
            receipt: Some(receipt(root, 43, 2, "c3-1-mismatch")),
            ..ProjectionCommit::default()
        }],
    );
    assert!(
        persist_root_on(target, &mismatched_store, root)
            .await
            .is_err(),
        "回执 geometry_count 与切片实际条数不符必须拒绝落库"
    );
    assert_eq!(
        table_count(&db, "inst_relate").await,
        2,
        "错配回执失败后不得改动库内既有行"
    );

    // 4. 正向回收（R22）：窗口规划产出少掉 removable 的完整新切片（带回执 geometry_count=1）。
    let redrawn_store = ModelMemoryStore::default();
    redrawn_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_geom(
                101,
                &[primary, root],
                43,
                [[10.0, 0.0, 0.0], [110.0, 100.0, 100.0]],
                DVec3::new(10.0, 0.0, 0.0),
                "e3d_baked_v2_c3_1_primary_v2",
            )],
            receipt: Some(receipt(root, 43, 1, "c3-1-redraw")),
            ..ProjectionCommit::default()
        }],
    );
    let redraw_rows = persist_root_on(target, &redrawn_store, root)
        .await
        .expect("receipted redraw persist");
    assert_eq!(redraw_rows.upserted, 1);
    assert_eq!(
        redraw_rows.removed, 1,
        "缺席图元 24383_600 必须计入被回收来源"
    );
    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from(["inst_relate:24383_101".to_string()]),
        "带回执重画后被删成员 inst_relate 必须彻底消失"
    );
    assert_eq!(record_count(&db, "aabb", "24383_600").await, 0);
    assert_eq!(record_count(&db, "trans", "24383_600").await, 0);
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::from([(
            format!("pe:{}", panel.to_string().replace('/', "_")),
            "pe:24383_101".to_string(),
            "R101".to_string()
        )]),
        "被删图元的 room_relate 边必须随落库回收，存活成员边保留"
    );

    // 5. 完整空投影：根下已无任何几何（带回执 geometry_count=0），合法清空所有剩余行与边。
    let empty_store = ModelMemoryStore::default();
    empty_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![],
            receipt: Some(receipt(root, 44, 0, "c3-1-empty")),
            ..ProjectionCommit::default()
        }],
    );
    let empty_rows = persist_root_on(target, &empty_store, root)
        .await
        .expect("complete empty projection persist");
    assert_eq!(empty_rows.removed, 1);
    assert_eq!(table_count(&db, "inst_relate").await, 0);
    assert_eq!(table_count(&db, "aabb").await, 0);
    assert_eq!(table_count(&db, "trans").await, 0);
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::new(),
        "完整空投影后该根残余 room_relate 必须归零"
    );
}

/// C3-2（规则 R10 祖先与后代重叠重画单行守恒）：
/// 后代根先单独投影落库，祖先根再覆盖重画同一成员；随后在同一批 `persist_roots_batched`
/// 中同时持久化两个重叠根。验证该成员在 `inst_relate`/`inst_info`/`geo_relate`/`aabb`/`trans`
/// 始终严格守恒为 1 行，且最终几何盒反映最新一次覆盖而非被旧行钉死。
#[tokio::test]
async fn c3_2_descendant_then_ancestor_overlap_redraw_conserves_single_row_and_updates_geometry() {
    let db = isolated_mem_db("c3_2_e2e", "overlap").await;
    let ancestor = e3d_refno(1);
    let descendant = e3d_refno(500);
    let shared_member = e3d_refno(600);
    let ancestor_only = e3d_refno(101);

    db.query("CREATE pe:⟨24383_101⟩; CREATE pe:⟨24383_600⟩;")
        .await
        .expect("seed pe")
        .check()
        .expect("seed pe sql");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let member_ancestors = [shared_member, descendant, ancestor];

    // 阶段 1：后代根先单独投影落库（位置 P1: x ∈ [0, 100]）。
    let store_desc = ModelMemoryStore::default();
    let rec_p1 = canonical_geom(
        600,
        &member_ancestors,
        41,
        "shared_cyl_c3_2",
        [[0.0, 0.0, 0.0], [100.0, 100.0, 100.0]],
    );
    store_desc.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_p1],
            receipt: Some(receipt(descendant, 41, 1, "c3-2-desc")),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store_desc, descendant)
        .await
        .expect("persist descendant root");
    assert_eq!(record_count(&db, "inst_relate", "24383_600").await, 1);
    assert_eq!(record_count(&db, "inst_info", "24383_600").await, 1);
    assert_eq!(table_count(&db, "geo_relate").await, 1);

    // 阶段 2：祖先根覆盖重画整棵子树（成员移到位置 P2: x ∈ [500, 600]）。
    let store_anc = ModelMemoryStore::default();
    let rec_anc_own = canonical_geom(
        101,
        &[ancestor_only, ancestor],
        42,
        "shared_cyl_c3_2",
        [[10.0, 10.0, 10.0], [50.0, 50.0, 50.0]],
    );
    let rec_p2 = canonical_geom(
        600,
        &member_ancestors,
        42,
        "shared_cyl_c3_2",
        [[500.0, 0.0, 0.0], [600.0, 100.0, 100.0]],
    );
    store_anc.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_anc_own.clone(), rec_p2],
            receipt: Some(receipt(ancestor, 42, 2, "c3-2-anc")),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store_anc, ancestor)
        .await
        .expect("persist ancestor root");

    assert_eq!(
        record_count(&db, "inst_relate", "24383_600").await,
        1,
        "祖先根重画后后代成员 inst_relate 必须恰好保留 1 行"
    );
    assert_eq!(record_count(&db, "inst_info", "24383_600").await, 1);
    assert_eq!(record_count(&db, "aabb", "24383_600").await, 1);
    assert_eq!(record_count(&db, "trans", "24383_600").await, 1);
    assert_eq!(
        table_count(&db, "inst_relate").await,
        2,
        "全库应恰好只有 ancestor_only 与 shared_member 两行"
    );
    assert_eq!(
        table_count(&db, "geo_relate").await,
        2,
        "geo_relate 边数不得因重叠重画翻倍"
    );

    let min_x_p2: Option<f64> = db
        .query("SELECT VALUE d.mins[0] FROM ONLY aabb:⟨24383_600⟩;")
        .await
        .expect("read aabb p2")
        .check()
        .expect("read aabb p2 sql")
        .take(0)
        .expect("decode min_x p2");
    assert_eq!(
        min_x_p2,
        Some(500.0),
        "祖先覆盖重画必须刷新成员几何盒为 P2（500.0），不得停留在 P1"
    );

    // 阶段 3：同批 persist_roots_batched 同时落 [descendant, ancestor]（成员移至 P3: x ∈ [900, 1000]）。
    let store_batch = ModelMemoryStore::default();
    let rec_p3 = canonical_geom(
        600,
        &member_ancestors,
        43,
        "shared_cyl_c3_2",
        [[900.0, 0.0, 0.0], [1000.0, 100.0, 100.0]],
    );
    let rec_anc_v3 = canonical_geom(
        101,
        &[ancestor_only, ancestor],
        43,
        "shared_cyl_c3_2",
        [[10.0, 10.0, 10.0], [50.0, 50.0, 50.0]],
    );
    store_batch.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![rec_p3.clone()],
                receipt: Some(receipt(descendant, 43, 1, "c3-2-batch-desc")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![rec_anc_v3, rec_p3],
                receipt: Some(receipt(ancestor, 43, 2, "c3-2-batch-anc")),
                ..ProjectionCommit::default()
            },
        ],
    );
    let batched = persist_roots_batched(
        target,
        &store_batch,
        TEST_DBNUM,
        &[descendant, ancestor],
        None,
    )
    .await
    .expect("batched overlap persist");
    assert!(
        batched.failed.is_empty(),
        "重叠根合块落库不得失败: {:?}",
        batched.failed
    );
    assert_eq!(record_count(&db, "inst_relate", "24383_600").await, 1);
    assert_eq!(table_count(&db, "inst_relate").await, 2);
    assert_eq!(table_count(&db, "geo_relate").await, 2);
    let min_x_p3: Option<f64> = db
        .query("SELECT VALUE d.mins[0] FROM ONLY aabb:⟨24383_600⟩;")
        .await
        .expect("read aabb p3")
        .check()
        .expect("read aabb p3 sql")
        .take(0)
        .expect("decode min_x p3");
    assert_eq!(min_x_p3, Some(900.0), "同批重叠落库后成员几何盒应更新为 P3");
}

/// C3-3（规则 R25 块行与图元行独立擦除）：
/// 1) 经 `render_removals` 按记录 id 擦除实例/块行时，不删除共享的 `inst_geo` 与独立的 `tubi_relate`，
///    即便最后一个引用者被删除也不顺带擦除共享图元行；管身仅由 `render_tube_branch_resets` 独立清理；
/// 2) 经 `delete_inst_relate_cascade` 对共享 `inst_info` 的双引用者逐一删除，验证 `inst_info`/`geo_relate`
///    仅在最后引用消失时按引用计数回收，而内容寻址共享 `inst_geo` 始终保留。
#[tokio::test]
async fn c3_3_block_and_primitive_rows_erase_independently_preserving_shared_inst_geo_and_tubi() {
    // 子段 A：投影适配器层（render_records + render_removals + render_tube_branch_resets）
    let db = isolated_mem_db("c3_3_e2e", "independent_erase").await;
    let root = e3d_refno(1);
    let branch = e3d_refno(73948);
    let shared_mesh = "shared_prim_mesh_99001";
    let gone = canonical_geom(
        73948,
        &[branch, root],
        42,
        shared_mesh,
        [[0.0, 0.0, 0.0], [10.0, 10.0, 10.0]],
    );
    let neighbor = canonical_geom(
        500,
        &[e3d_refno(500), root],
        42,
        shared_mesh,
        [[20.0, 0.0, 0.0], [30.0, 10.0, 10.0]],
    );
    let tube = tube_geom(
        73948,
        10,
        20,
        &[branch, root],
        42,
        "tube_c3_3_seg0",
        shared_mesh,
        150.0,
    );

    let init_sql = render_records(
        &[gone.clone(), neighbor.clone(), tube.clone()],
        WriteMode::Initial,
    )
    .expect("render initial records");
    db.query(init_sql)
        .await
        .expect("seed c3-3 records")
        .check()
        .expect("seed c3-3 records sql");

    assert_eq!(table_count(&db, "inst_relate").await, 2);
    assert_eq!(table_count(&db, "inst_geo").await, 1);
    assert_eq!(table_count(&db, "geo_relate").await, 2);
    assert_eq!(table_count(&db, "tubi_relate").await, 1);

    // 擦除 gone：只删 gone 自己的块/实例行，邻居与共享 inst_geo 与 tubi_relate 全部保留。
    db.query(render_removals(&[gone.record_id.clone()]))
        .await
        .expect("remove gone")
        .check()
        .expect("remove gone sql");
    assert_eq!(record_count(&db, "inst_relate", &gone.record_id).await, 0);
    assert_eq!(record_count(&db, "inst_info", &gone.record_id).await, 0);
    assert_eq!(record_count(&db, "aabb", &gone.record_id).await, 0);
    assert_eq!(record_count(&db, "trans", &gone.record_id).await, 0);
    assert_eq!(
        record_count(&db, "inst_relate", &neighbor.record_id).await,
        1,
        "共享同一 inst_geo 的邻居实例行不得被误删"
    );
    assert_eq!(table_count(&db, "geo_relate").await, 1);
    assert_eq!(
        table_count(&db, "inst_geo").await,
        1,
        "擦除首个引用者不得删除共享 inst_geo"
    );
    assert_eq!(
        table_count(&db, "tubi_relate").await,
        1,
        "按记录 id 擦除不得误碰管身 tubi_relate"
    );

    // 擦除最后一个引用者 neighbor：inst_relate/inst_info/geo_relate 归零，但共享 inst_geo 与 tubi_relate 照旧保留。
    db.query(render_removals(&[neighbor.record_id.clone()]))
        .await
        .expect("remove neighbor")
        .check()
        .expect("remove neighbor sql");
    assert_eq!(table_count(&db, "inst_relate").await, 0);
    assert_eq!(table_count(&db, "inst_info").await, 0);
    assert_eq!(table_count(&db, "geo_relate").await, 0);
    assert_eq!(
        table_count(&db, "inst_geo").await,
        1,
        "即使最后一个引用者被删，也不得顺带擦除内容寻址共享 inst_geo"
    );
    assert_eq!(table_count(&db, "tubi_relate").await, 1);

    // 管身走第三条独立分支重置路径：清掉 tubi_relate 后共享 inst_geo 依然存在。
    db.query(render_tube_branch_resets(&[branch]))
        .await
        .expect("reset tube branch")
        .check()
        .expect("reset tube branch sql");
    assert_eq!(table_count(&db, "tubi_relate").await, 0);
    assert_eq!(
        table_count(&db, "inst_geo").await,
        1,
        "管身分支重置后共享 inst_geo 仍须保留"
    );

    // 子段 B：helper::delete_inst_relate_cascade 引用计数回收不变量（真实运行在 mem SUL_DB）
    let _guard = acquire_global_mem_db("c3_3_cascade_refcount").await;
    let first = refno_enum(3301);
    let second = refno_enum(3302);
    SUL_DB
        .query(
            "CREATE pe:⟨24383_3301⟩; CREATE pe:⟨24383_3302⟩;
             CREATE inst_info:c3_3_shared_info;
             CREATE inst_geo:c3_3_shared_geo;
             RELATE pe:⟨24383_3301⟩->inst_relate:⟨24383_3301⟩->inst_info:c3_3_shared_info;
             RELATE pe:⟨24383_3302⟩->inst_relate:⟨24383_3302⟩->inst_info:c3_3_shared_info;
             RELATE inst_info:c3_3_shared_info->geo_relate:c3_3_shared_gr->inst_geo:c3_3_shared_geo;",
        )
        .await
        .expect("seed cascade graph")
        .check()
        .expect("seed cascade graph sql");

    delete_inst_relate_cascade(&[first], 1)
        .await
        .expect("cascade delete first ref");
    let after_first: Vec<bool> = SUL_DB
        .query(
            "RETURN [
                inst_relate:⟨24383_3301⟩.id != NONE,
                inst_relate:⟨24383_3302⟩.id != NONE,
                inst_info:c3_3_shared_info.id != NONE,
                geo_relate:c3_3_shared_gr.id != NONE,
                inst_geo:c3_3_shared_geo.id != NONE
            ];",
        )
        .await
        .expect("query after first cascade")
        .check()
        .expect("check after first cascade")
        .take(0)
        .expect("decode after first cascade");
    assert_eq!(
        after_first,
        vec![false, true, true, true, true],
        "首个引用者删除时，共享 inst_info / geo_relate / inst_geo 必须全部保留"
    );

    delete_inst_relate_cascade(&[second], 1)
        .await
        .expect("cascade delete last ref");
    let after_last: Vec<bool> = SUL_DB
        .query(
            "RETURN [
                inst_relate:⟨24383_3302⟩.id != NONE,
                inst_info:c3_3_shared_info.id != NONE,
                geo_relate:c3_3_shared_gr.id != NONE,
                inst_geo:c3_3_shared_geo.id != NONE
            ];",
        )
        .await
        .expect("query after last cascade")
        .check()
        .expect("check after last cascade")
        .take(0)
        .expect("decode after last cascade");
    assert_eq!(
        after_last,
        vec![false, false, false, true],
        "最后引用者删除后 inst_info 与 geo_relate 回收，而共享 inst_geo 绝不顺带删除"
    );
}

/// C3-5（规则 R5 DCHC 变更码不收窄重建范围）：
/// 对同一路由容器下的 `ELBO` 分别施加 DCHC=1（`HPOS`）、DCHC=2（`TPOS`）、DCHC=4（`BORE`）三类属性变更，
/// 先断言三者 DCHC 码确实各异，再串联公开规划链（`merge_net_change_details_with` → `build_unit_rollup`
/// → `plan_window_roots` → `into_model_update_plan`）至 mem SurrealDB 覆盖落库与缺席成员清理，
/// 验证 `RegenRoot` 集合、工作项与最终落库/回收行集合完全一致、零收窄差异。
#[tokio::test]
async fn c3_5_different_dchc_codes_plan_identical_regen_roots_and_persist_identical_scope() {
    const ZONE: u32 = 1;
    const BRAN: u32 = 2;
    const ELBO: u32 = 3;
    const STALE_VALV: u32 = 4;
    const SIBLING_BRAN: u32 = 5;

    let mut snap = OwnershipSnapshot::default();
    snap.base.insert(
        refno_enum(ZONE),
        OwnerNode {
            owner: None,
            noun: "ZONE".into(),
            name: "/Z-PIPE".into(),
        },
    );
    snap.base.insert(
        refno_enum(BRAN),
        OwnerNode {
            owner: Some(refno_enum(ZONE)),
            noun: "BRAN".into(),
            name: "/B-100".into(),
        },
    );
    snap.base.insert(
        refno_enum(ELBO),
        OwnerNode {
            owner: Some(refno_enum(BRAN)),
            noun: "ELBO".into(),
            name: "/ELBO-1".into(),
        },
    );
    snap.base.insert(
        refno_enum(SIBLING_BRAN),
        OwnerNode {
            owner: Some(refno_enum(ZONE)),
            noun: "BRAN".into(),
            name: "/B-200".into(),
        },
    );

    let roots_t = vec![
        GenerationRoot {
            root: refno_enum(BRAN),
            noun: "BRAN".into(),
            name: "/B-100".into(),
            kind: GenerationRootKind::DeliveryUnit,
        },
        GenerationRoot {
            root: refno_enum(SIBLING_BRAN),
            noun: "BRAN".into(),
            name: "/B-200".into(),
            kind: GenerationRootKind::DeliveryUnit,
        },
    ];
    let roots_s = vec![
        PersistedRoot {
            refno: refno_enum(BRAN),
            noun: "BRAN".into(),
        },
        PersistedRoot {
            refno: refno_enum(SIBLING_BRAN),
            noun: "BRAN".into(),
        },
    ];
    let delivery_units = resolve_delivery_unit_types(&[]);

    // 第一步：验证三个属性的 DCHC 码确实落在不同档位（1 / 2 / 4）。
    let cases = [("HPOS", 1i32), ("TPOS", 2i32), ("BORE", 4i32)];
    let mut distinct_codes = BTreeSet::new();
    for (attr, expected_code) in cases {
        assert_eq!(
            raw_dchc_code(attr),
            Some(expected_code),
            "字典属性 {attr} 的原始 DCHC 码应为 {expected_code}"
        );
        let op = modified_attr_op(ELBO, "ELBO", attr, 50);
        let summary = classify_operation_effects(&op);
        assert_eq!(
            summary.max_dchc,
            Some(expected_code),
            "{attr} 经 classify_operation_effects 分类后的 max_dchc 应为 {expected_code}"
        );
        distinct_codes.insert(expected_code);
    }
    assert_eq!(distinct_codes.len(), 3, "必须覆盖三种互异的 DCHC 码");

    // 第二、三步：分别跑规划链并串联到三台独立 mem SurrealDB 落库，逐表对拍最终行集合。
    let mut planned_regen_sets: Vec<BTreeSet<RefnoEnum>> = Vec::new();
    let mut persisted_snapshots: Vec<BTreeMap<&'static str, BTreeSet<String>>> = Vec::new();

    for (attr, code) in cases {
        let mut range_eles: BTreeMap<u32, Vec<EleOperationData>> = BTreeMap::new();
        range_eles.insert(50, vec![modified_attr_op(ELBO, "ELBO", attr, 50)]);

        let details = merge_net_change_details_with(&range_eles, true);
        let (units, no_gen, _warnings) = build_unit_rollup(&snap, &details, &delivery_units);
        assert_eq!(no_gen, 0, "DCHC={code} ({attr}) 必须能解析到所属生成根");
        let touched: BTreeSet<RefnoEnum> = units
            .iter()
            .map(|u| RefnoEnum::from(u.root_refno.as_str()))
            .collect();

        let impact = WindowImpact {
            touched: touched.clone(),
            closure_complete: true,
            cascade_degraded: None,
            unresolved: 0,
            candidates: touched.len(),
            cache_stamp: 0,
            index_keys: 10,
        };
        let window_plan = plan_window_roots(&roots_t, &roots_s, &impact);
        let model_plan = window_plan.into_model_update_plan(
            TEST_DBNUM,
            "DESI",
            50,
            roots_s.len(),
            Vec::new(),
        );
        let regen_roots: BTreeSet<RefnoEnum> =
            model_plan.regen_root_refnos().into_iter().collect();
        assert_eq!(
            model_plan
                .work_items
                .iter()
                .filter(|item| item.action == ModelWorkAction::RegenRoot)
                .count(),
            1,
            "DCHC={code} ({attr}) 应恰好产出 1 条 RegenRoot 工作项: {:?}",
            model_plan.work_items
        );
        planned_regen_sets.push(regen_roots.clone());

        // 串联到独立 mem SurrealDB：初始有 BRAN(含 ELBO + STALE_VALV) 与 SIBLING_BRAN；
        // 按规划出的 RegenRoot 执行整根重画（仅保留 ELBO，回收 STALE_VALV），SIBLING_BRAN 保持不动。
        let db = isolated_mem_db("c3_5_e2e", &format!("dchc_{code}")).await;
        db.query("CREATE pe:⟨24383_3⟩; CREATE pe:⟨24383_4⟩; CREATE pe:⟨24383_5⟩;")
            .await
            .expect("seed pe")
            .check()
            .expect("seed pe sql");
        let target = PersistTarget::new(&db, PersistMedium::Mem);

        let base_store = ModelMemoryStore::default();
        let bran_root = e3d_refno(BRAN);
        let sib_root = e3d_refno(SIBLING_BRAN);
        base_store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts: vec![
                        canonical_geom(
                            ELBO,
                            &[e3d_refno(ELBO), bran_root],
                            49,
                            "mesh_elbo_c3_5",
                            [[0.0, 0.0, 0.0], [100.0, 100.0, 100.0]],
                        ),
                        canonical_geom(
                            STALE_VALV,
                            &[e3d_refno(STALE_VALV), bran_root],
                            49,
                            "mesh_valv_c3_5",
                            [[150.0, 0.0, 0.0], [200.0, 100.0, 100.0]],
                        ),
                    ],
                    receipt: Some(receipt(bran_root, 49, 2, "c3-5-base-bran")),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    upserts: vec![canonical_geom(
                        SIBLING_BRAN,
                        &[sib_root],
                        49,
                        "mesh_sib_c3_5",
                        [[900.0, 0.0, 0.0], [950.0, 100.0, 100.0]],
                    )],
                    receipt: Some(receipt(sib_root, 49, 1, "c3-5-base-sib")),
                    ..ProjectionCommit::default()
                },
            ],
        );
        persist_roots_batched(target, &base_store, TEST_DBNUM, &[bran_root, sib_root], None)
            .await
            .expect("seed base model");

        let redraw_store = ModelMemoryStore::default();
        for regen_ref in &regen_roots {
            assert_eq!(*regen_ref, refno_enum(BRAN));
            redraw_store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![canonical_geom(
                        ELBO,
                        &[e3d_refno(ELBO), bran_root],
                        50,
                        "mesh_elbo_c3_5",
                        [[0.0, 0.0, 0.0], [120.0, 100.0, 100.0]],
                    )],
                    receipt: Some(receipt(bran_root, 50, 1, "c3-5-redraw")),
                    ..ProjectionCommit::default()
                }],
            );
            let rows = persist_root_on(target, &redraw_store, bran_root)
                .await
                .expect("persist planned regen root");
            assert_eq!(rows.upserted, 1);
            assert_eq!(rows.removed, 1, "DCHC={code} 应同样回收 STALE_VALV");
        }

        let mut snapshot = BTreeMap::new();
        for table in ["inst_relate", "inst_info", "aabb", "trans"] {
            snapshot.insert(table, dump_table_ids(&db, table).await);
        }
        snapshot.insert("geo_relate", dump_edge_endpoints(&db, "geo_relate").await);
        persisted_snapshots.push(snapshot);
    }

    assert_eq!(
        planned_regen_sets,
        vec![
            BTreeSet::from([refno_enum(BRAN)]),
            BTreeSet::from([refno_enum(BRAN)]),
            BTreeSet::from([refno_enum(BRAN)]),
        ],
        "DCHC 1/2/4 规划出的 RegenRoot 集合必须完全一致，不得因变更码收窄: {planned_regen_sets:?}"
    );
    assert_eq!(
        persisted_snapshots[0], persisted_snapshots[1],
        "DCHC=1 与 DCHC=2 串联落库后的全部表终态必须逐行一致"
    );
    assert_eq!(
        persisted_snapshots[1], persisted_snapshots[2],
        "DCHC=2 与 DCHC=4 串联落库后的全部表终态必须逐行一致"
    );
    assert_eq!(
        persisted_snapshots[0]["inst_relate"],
        BTreeSet::from([
            "inst_relate:24383_3".to_string(),
            "inst_relate:24383_5".to_string()
        ]),
        "BRAN 下的 STALE_VALV 被回收，ELBO 与未受波及的 SIBLING_BRAN 保留"
    );
}

/// C3-1/C3-2/C3-3 综合：合块持久化重画单个根（含隐式管身变换更新与子构件删除）时，
/// 旧管身 `trans`/`aabb` 同步覆写、被删子构件及其 `room_relate` 彻底回收，兄弟根模型行与房间边零变动。
#[tokio::test]
async fn c3_1_batched_persist_reclaims_stale_tube_and_element_without_touching_sibling_root() {
    let db = isolated_mem_db("c3_batched_e2e", "tube_and_sibling").await;
    let root_a = e3d_refno(10);
    let root_b = e3d_refno(20);
    let keep_a = e3d_refno(11);
    let drop_a = e3d_refno(12);
    let keep_b = e3d_refno(21);

    db.query(
        "CREATE pe:⟨24383_10⟩; CREATE pe:⟨24383_11⟩; CREATE pe:⟨24383_12⟩; \
         CREATE pe:⟨24383_21⟩; CREATE pe:⟨24383_9001⟩;",
    )
    .await
    .expect("seed pe")
    .check()
    .expect("seed pe sql");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let init_store = ModelMemoryStore::default();
    init_store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![
                    canonical_geom(
                        11,
                        &[keep_a, root_a],
                        60,
                        "mesh_shared_batched",
                        [[0.0, 0.0, 0.0], [50.0, 50.0, 50.0]],
                    ),
                    canonical_geom(
                        12,
                        &[drop_a, root_a],
                        60,
                        "mesh_shared_batched",
                        [[60.0, 0.0, 0.0], [90.0, 50.0, 50.0]],
                    ),
                    tube_geom(
                        10,
                        11,
                        12,
                        &[root_a],
                        60,
                        "tube_root_a_seg0",
                        "mesh_shared_batched",
                        144.875,
                    ),
                ],
                receipt: Some(receipt(root_a, 60, 3, "batched-a-init")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![canonical_geom(
                    21,
                    &[keep_b, root_b],
                    60,
                    "mesh_shared_batched",
                    [[500.0, 0.0, 0.0], [550.0, 50.0, 50.0]],
                )],
                receipt: Some(receipt(root_b, 60, 1, "batched-b-init")),
                ..ProjectionCommit::default()
            },
        ],
    );
    let init_res = persist_roots_batched(target, &init_store, TEST_DBNUM, &[root_a, root_b], None)
        .await
        .expect("initial batched persist");
    assert!(init_res.failed.is_empty());

    db.query(
        "RELATE pe:⟨24383_9001⟩->room_relate:⟨24383_9001_24383_11⟩->pe:⟨24383_11⟩ \
            SET room_num = 'R101', inside_count = 8, center_dist = 10.0;
         RELATE pe:⟨24383_9001⟩->room_relate:⟨24383_9001_24383_12⟩->pe:⟨24383_12⟩ \
            SET room_num = 'R101', inside_count = 8, center_dist = 15.0;
         RELATE pe:⟨24383_9001⟩->room_relate:⟨24383_9001_24383_21⟩->pe:⟨24383_21⟩ \
            SET room_num = 'R202', inside_count = 8, center_dist = 5.0;",
    )
    .await
    .expect("seed room_relate")
    .check()
    .expect("seed room_relate sql");

    // 仅重画 root_a：删除 drop_a，同时同一身份的管身长度从 144.875 变为 50.0。
    let redraw_store = ModelMemoryStore::default();
    redraw_store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            tube_branch_resets: vec![root_a],
            upserts: vec![
                canonical_geom(
                    11,
                    &[keep_a, root_a],
                    61,
                    "mesh_shared_batched",
                    [[0.0, 0.0, 0.0], [50.0, 50.0, 50.0]],
                ),
                tube_geom(
                    10,
                    11,
                    12,
                    &[root_a],
                    61,
                    "tube_root_a_seg0",
                    "mesh_shared_batched",
                    50.0,
                ),
            ],
            receipt: Some(receipt(root_a, 61, 2, "batched-a-redraw")),
            ..ProjectionCommit::default()
        }],
    );
    let redraw_res = persist_roots_batched(target, &redraw_store, TEST_DBNUM, &[root_a], None)
        .await
        .expect("redraw root_a batched");
    assert!(redraw_res.failed.is_empty());
    assert_eq!(redraw_res.rows.expect("rows").removed, 1);

    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from([
            "inst_relate:24383_11".to_string(),
            "inst_relate:24383_21".to_string()
        ]),
        "drop_a 回收，keep_a 与兄弟根 keep_b 完好"
    );
    assert_eq!(
        table_count(&db, "tubi_relate").await,
        1,
        "管身重写后仍只留 1 条"
    );
    let tube_scale_z: Vec<f64> = db
        .query("SELECT VALUE world_trans.d.scale[2] FROM tubi_relate;")
        .await
        .expect("query tube scale")
        .check()
        .expect("check tube scale sql")
        .take(0)
        .expect("decode tube scale");
    assert_eq!(
        tube_scale_z,
        vec![50.0],
        "同身份管身重画后必须刷新为新长度 50.0，不得被旧 trans 钉在 144.875"
    );
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::from([
            (
                "pe:24383_9001".to_string(),
                "pe:24383_11".to_string(),
                "R101".to_string()
            ),
            (
                "pe:24383_9001".to_string(),
                "pe:24383_21".to_string(),
                "R202".to_string()
            ),
        ]),
        "被删子构件 drop_a 的房间边必须清零，兄弟根 keep_b 房间边零变动"
    );
    assert_eq!(table_count(&db, "inst_geo").await, 1, "共享 inst_geo 保持不变");
}

// =============================================================================
// 2. CT-D8 房间增量端到端边缘场景（G 组与 #361）
// =============================================================================

/// CT-D8 / RI-12（跨房位移与跨双房逐边对拍）：
/// 构件从房间 A 移至房间 B，再移至跨 A/B 双房边界（触发 `NeedsPointCheck` 逐点兜底）。
/// 每次变更后，拿「增量单构件重算库」与「整库全量重建库」按 `(panel, element, room_num)` 端点集合
/// 逐边对拍，并验证 `fn::room_code` 经 `inside_count desc, center_dist asc` 确定性选出最强归属房。
#[tokio::test]
async fn ct_d8_ri12_cross_room_move_and_straddle_edges_match_full_rebuild_endpoint_for_endpoint() {
    let db_incr = isolated_mem_db("ct_d8_ri12", "incremental").await;
    let db_full = isolated_mem_db("ct_d8_ri12", "full_rebuild").await;
    for db in [&db_incr, &db_full] {
        define_embedded_functions_on(db)
            .await
            .expect("define embedded room functions");
        db.query(
            "CREATE pe:⟨24383_8101⟩ SET noun = 'FRMW', name = '/1RX-RM01-R101';
             CREATE pe:⟨24383_8102⟩ SET noun = 'FRMW', name = '/1RX-RM01-R102';
             CREATE pe:⟨24383_8103⟩ SET noun = 'FRMW', name = '/1RX-RM01-R103';
             CREATE pe:⟨24383_8201⟩ SET noun = 'PANE', owner = pe:⟨24383_8101⟩;
             CREATE pe:⟨24383_8202⟩ SET noun = 'PANE', owner = pe:⟨24383_8102⟩;
             CREATE pe:⟨24383_8203⟩ SET noun = 'PANE', owner = pe:⟨24383_8103⟩;
             CREATE pe:⟨24383_8301⟩ SET noun = 'VALV', deleted = false;
             CREATE pe:⟨24383_8302⟩ SET noun = 'VALV', deleted = false;
             CREATE pe:⟨24383_8303⟩ SET noun = 'VALV', deleted = false;",
        )
        .await
        .expect("seed room topology pe")
        .check()
        .expect("seed room topology pe sql");
    }

    let panels = vec![
        PanelFixture {
            room: refno_enum(8101),
            panel: refno_enum(8201),
            room_num: "R101".into(),
            aabb: Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(1000.0, 1000.0, 1000.0)),
        },
        PanelFixture {
            room: refno_enum(8102),
            panel: refno_enum(8202),
            room_num: "R102".into(),
            aabb: Aabb::new(
                Point::new(1000.0, 0.0, 0.0),
                Point::new(2000.0, 1000.0, 1000.0),
            ),
        },
        PanelFixture {
            room: refno_enum(8103),
            panel: refno_enum(8203),
            room_num: "R103".into(),
            aabb: Aabb::new(
                Point::new(5000.0, 0.0, 0.0),
                Point::new(6000.0, 1000.0, 1000.0),
            ),
        },
    ];

    // 基线：E1(8301) 在房 A，E2(8302) 在房 A，E3(8303) 在房 C。
    let e1_in_a = ComponentFixture {
        refno: refno_enum(8301),
        aabb: Aabb::new(
            Point::new(200.0, 200.0, 200.0),
            Point::new(400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(300.0, 300.0, 300.0)],
    };
    let e2_in_a = ComponentFixture {
        refno: refno_enum(8302),
        aabb: Aabb::new(
            Point::new(600.0, 200.0, 200.0),
            Point::new(800.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(700.0, 300.0, 300.0)],
    };
    let e3_in_c = ComponentFixture {
        refno: refno_enum(8303),
        aabb: Aabb::new(
            Point::new(5200.0, 200.0, 200.0),
            Point::new(5400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(5300.0, 300.0, 300.0)],
    };
    apply_full_room_rebuild(&db_incr, &panels, &[e1_in_a, e2_in_a.clone(), e3_in_c.clone()]).await;

    // 阶段 1：E1 从房 A 完整位移至房 B（x ∈ [1200, 1400]）。
    let e1_in_b = ComponentFixture {
        refno: refno_enum(8301),
        aabb: Aabb::new(
            Point::new(1200.0, 200.0, 200.0),
            Point::new(1400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(1300.0, 300.0, 300.0)],
    };
    apply_incremental_component_room_recompute(&db_incr, &panels, &e1_in_b).await;
    apply_full_room_rebuild(
        &db_full,
        &panels,
        &[e1_in_b.clone(), e2_in_a.clone(), e3_in_c.clone()],
    )
    .await;

    let incr_move = dump_room_relate_triples(&db_incr).await;
    let full_move = dump_room_relate_triples(&db_full).await;
    assert_eq!(
        incr_move, full_move,
        "跨房位移后增量边集与全量重建边集必须逐边一致\nactual={incr_move:?}\nexpected={full_move:?}"
    );
    assert!(
        !incr_move.contains(&(
            "pe:24383_8201".to_string(),
            "pe:24383_8301".to_string(),
            "R101".to_string()
        )),
        "旧房 R101 边必须彻底消失: {incr_move:?}"
    );
    assert!(
        incr_move.contains(&(
            "pe:24383_8202".to_string(),
            "pe:24383_8301".to_string(),
            "R102".to_string()
        )),
        "新房 R102 边必须准确建立: {incr_move:?}"
    );

    let code_after_move: Vec<String> = db_incr
        .query("RETURN fn::room_code(pe:⟨24383_8301⟩) ?? [];")
        .await
        .expect("query room_code after move")
        .check()
        .expect("check room_code sql")
        .take(0)
        .expect("decode room_code");
    assert_eq!(code_after_move, vec!["1RX-R102".to_string()]);

    // 阶段 2：E1 跨越 A/B 双房边界（x ∈ [950, 1450]，几何重心更靠近 B 房中心 1500，两点分别落 A、B）。
    let e1_straddle = ComponentFixture {
        refno: refno_enum(8301),
        aabb: Aabb::new(
            Point::new(950.0, 400.0, 400.0),
            Point::new(1450.0, 600.0, 600.0),
        ),
        world_points: vec![
            Point::new(970.0, 500.0, 500.0),
            Point::new(1250.0, 500.0, 500.0),
        ],
    };
    apply_incremental_component_room_recompute(&db_incr, &panels, &e1_straddle).await;
    apply_full_room_rebuild(&db_full, &panels, &[e1_straddle, e2_in_a, e3_in_c]).await;

    let incr_straddle = dump_room_relate_triples(&db_incr).await;
    let full_straddle = dump_room_relate_triples(&db_full).await;
    assert_eq!(
        incr_straddle, full_straddle,
        "跨双房构件增量与全量重建边集必须逐边一致\nactual={incr_straddle:?}\nexpected={full_straddle:?}"
    );
    assert!(
        incr_straddle.contains(&(
            "pe:24383_8201".to_string(),
            "pe:24383_8301".to_string(),
            "R101".to_string()
        )) && incr_straddle.contains(&(
            "pe:24383_8202".to_string(),
            "pe:24383_8301".to_string(),
            "R102".to_string()
        )),
        "跨双房构件必须同时挂两条房间边: {incr_straddle:?}"
    );
    let code_incr: Vec<String> = db_incr
        .query("RETURN fn::room_code(pe:⟨24383_8301⟩) ?? [];")
        .await
        .expect("query straddle room_code incr")
        .check()
        .expect("check straddle room_code incr")
        .take(0)
        .expect("decode straddle room_code incr");
    let code_full: Vec<String> = db_full
        .query("RETURN fn::room_code(pe:⟨24383_8301⟩) ?? [];")
        .await
        .expect("query straddle room_code full")
        .check()
        .expect("check straddle room_code full")
        .take(0)
        .expect("decode straddle room_code full");
    assert_eq!(
        code_incr,
        vec!["1RX-R102".to_string()],
        "跨双房时更靠近房 B 中心的 R102 应由 center_dist 胜出"
    );
    assert_eq!(code_incr, code_full, "增量与全量库的 fn::room_code 必须一致");
}

/// CT-D8（删父件/删构件房间边清理无残留，兄弟零波及）：
/// 通过公开入口 `delete_inst_relate_subtree` 清理已软删父容器 `EQUI` 及其子件 `NOZZ`/`BOX`，
/// 验证模型行、`room_relate` 边、内存 `GLOBAL_AABB_TREE` 同步清空且同事务递增 `spatial_epoch`，
/// 而同房兄弟容器及其构件的 `inst_relate`、`room_relate`、`room_panel_relate` 与空间树条目零波及。
#[tokio::test]
async fn ct_d8_delete_parent_container_and_component_clears_room_edges_and_preserves_siblings() {
    let _guard = acquire_global_mem_db("ct_d8_delete_subtree").await;
    define_embedded_functions_on(&SUL_DB)
        .await
        .expect("define embedded functions on SUL_DB");

    let room = refno_enum(7100);
    let panel = refno_enum(7101);
    let del_equi = refno_enum(7110);
    let del_nozz = refno_enum(7111);
    let del_box = refno_enum(7112);
    let sib_equi = refno_enum(7120);
    let sib_box = refno_enum(7121);

    SUL_DB
        .query(
            "CREATE pe:⟨24383_7100⟩ SET noun = 'FRMW', name = '/1RX-RM01-R101', deleted = false;
             CREATE pe:⟨24383_7101⟩ SET noun = 'PANE', owner = pe:⟨24383_7100⟩, deleted = false;
             CREATE pe:⟨24383_7110⟩ SET noun = 'EQUI', deleted = true;
             CREATE pe:⟨24383_7111⟩ SET noun = 'NOZZ', deleted = true;
             CREATE pe:⟨24383_7112⟩ SET noun = 'BOX', deleted = true;
             CREATE pe:⟨24383_7120⟩ SET noun = 'EQUI', deleted = false;
             CREATE pe:⟨24383_7121⟩ SET noun = 'BOX', deleted = false;
             RELATE pe:⟨24383_7111⟩->pe_owner->pe:⟨24383_7110⟩;
             RELATE pe:⟨24383_7112⟩->pe_owner->pe:⟨24383_7110⟩;
             RELATE pe:⟨24383_7121⟩->pe_owner->pe:⟨24383_7120⟩;
             CREATE inst_info:d8_7110; CREATE inst_info:d8_7111; CREATE inst_info:d8_7112;
             CREATE inst_info:d8_7121;
             CREATE inst_geo:d8_shared_geo;
             RELATE pe:⟨24383_7110⟩->inst_relate:⟨24383_7110⟩->inst_info:d8_7110;
             RELATE pe:⟨24383_7111⟩->inst_relate:⟨24383_7111⟩->inst_info:d8_7111;
             RELATE pe:⟨24383_7112⟩->inst_relate:⟨24383_7112⟩->inst_info:d8_7112;
             RELATE pe:⟨24383_7121⟩->inst_relate:⟨24383_7121⟩->inst_info:d8_7121;
             RELATE inst_info:d8_7110->geo_relate:d8_7110->inst_geo:d8_shared_geo;
             RELATE inst_info:d8_7111->geo_relate:d8_7111->inst_geo:d8_shared_geo;
             RELATE inst_info:d8_7112->geo_relate:d8_7112->inst_geo:d8_shared_geo;
             RELATE inst_info:d8_7121->geo_relate:d8_7121->inst_geo:d8_shared_geo;
             RELATE pe:⟨24383_7100⟩->room_panel_relate:⟨24383_7100_24383_7101⟩->pe:⟨24383_7101⟩
                SET room_num = 'R101';
             RELATE pe:⟨24383_7101⟩->room_relate:⟨24383_7101_24383_7110⟩->pe:⟨24383_7110⟩
                SET room_num = 'R101', inside_count = 8, center_dist = 10.0;
             RELATE pe:⟨24383_7101⟩->room_relate:⟨24383_7101_24383_7111⟩->pe:⟨24383_7111⟩
                SET room_num = 'R101', inside_count = 8, center_dist = 12.0;
             RELATE pe:⟨24383_7101⟩->room_relate:⟨24383_7101_24383_7112⟩->pe:⟨24383_7112⟩
                SET room_num = 'R101', inside_count = 8, center_dist = 14.0;
             RELATE pe:⟨24383_7101⟩->room_relate:⟨24383_7101_24383_7121⟩->pe:⟨24383_7121⟩
                SET room_num = 'R101', inside_count = 8, center_dist = 20.0;",
        )
        .await
        .expect("seed delete subtree fixture")
        .check()
        .expect("seed delete subtree fixture sql");

    // 灌入空间树条目，验证删子树时同事务 bump spatial_epoch 并摘除被删三件、保留兄弟件。
    let make_bbox = |refno: RefnoEnum, noun: &str, x: f32| {
        RStarBoundingBox::new(
            Aabb::new(
                Point::new(x, 100.0, 100.0),
                Point::new(x + 50.0, 150.0, 150.0),
            ),
            refno,
            noun.to_string(),
        )
    };
    GLOBAL_AABB_TREE.write().await.sync_refnos(vec![
        make_bbox(del_equi, "EQUI", 100.0),
        make_bbox(del_nozz, "NOZZ", 200.0),
        make_bbox(del_box, "BOX", 300.0),
        make_bbox(sib_box, "BOX", 500.0),
    ]);
    let epoch_before = spatial_epoch_of(&SUL_DB).await;

    let history_before = ElementRoomHistory::load(&[del_equi, del_nozz, del_box, sib_box])
        .await
        .expect("load room history before delete");
    assert_eq!(
        history_before.room_nums_of(del_nozz),
        BTreeSet::from(["R101".to_string()])
    );
    assert_eq!(
        history_before.room_nums_of(sib_box),
        BTreeSet::from(["R101".to_string()])
    );

    // 执行公开子树清理入口（覆盖父容器及其沿 pe_owner 的全部后代）。
    delete_inst_relate_subtree(&[del_equi], 16)
        .await
        .expect("delete_inst_relate_subtree");

    assert_eq!(
        dump_table_ids(&SUL_DB, "inst_relate").await,
        BTreeSet::from(["inst_relate:24383_7121".to_string()]),
        "被删父件及子件 inst_relate 必须全清，仅留同房兄弟 sib_box"
    );
    assert_eq!(
        table_count(&SUL_DB, "inst_geo").await,
        1,
        "共享 inst_geo 不得随子树清理被删除"
    );

    let history_after = ElementRoomHistory::load(&[del_equi, del_nozz, del_box, sib_box])
        .await
        .expect("load room history after delete");
    for gone in [del_equi, del_nozz, del_box] {
        assert!(
            history_after.room_nums_of(gone).is_empty(),
            "被删构件 {gone} 的 room_relate 必须彻底清零"
        );
    }
    assert_eq!(
        history_after.room_nums_of(sib_box),
        BTreeSet::from(["R101".to_string()]),
        "同房兄弟构件 sib_box 的房间归属边必须完好无损"
    );
    assert_eq!(
        dump_room_panel_triples(&SUL_DB).await,
        BTreeSet::from([(
            room.to_pe_key(),
            panel.to_pe_key(),
            "R101".to_string()
        )]),
        "房间面板拓扑边 room_panel_relate 不得被构件删子树误删"
    );
    let sib_code: Vec<String> = SUL_DB
        .query(format!(
            "RETURN fn::room_code({}) ?? [];",
            sib_equi.to_pe_key()
        ))
        .await
        .expect("query sibling room_code")
        .check()
        .expect("check sibling room_code sql")
        .take(0)
        .expect("decode sibling room_code");
    assert_eq!(
        sib_code,
        vec!["1RX-R101".to_string()],
        "兄弟父容器投票房间码必须保持 1RX-R101"
    );

    let tree_refnos: BTreeSet<RefU64> = GLOBAL_AABB_TREE
        .read()
        .await
        .iter()
        .map(|entry| entry.refno)
        .collect();
    assert_eq!(
        tree_refnos,
        BTreeSet::from([sib_box.refno()]),
        "空间树必须摘除被删父子三件且保留兄弟件: {tree_refnos:?}"
    );
    assert!(
        spatial_epoch_of(&SUL_DB).await > epoch_before,
        "树上存在被删条目时，删边必须同事务递增 spatial_epoch"
    );
}

/// CT-D8（房定义面板变更 `FRMW`/`PANE` 增量重算与幂等性）：
/// 1) 经真实公开入口 `load_room_panel_map_from_pe` 从 `pe + pe_owner` 加载合规房间面板拓扑；
/// 2) 当房间 `FRMW` 改名为不合规名称（面板退册）后，调用真实公开入口 `recalc_panel_membership`
///    验证该面板的 `room_relate` 出边与 `room_panel_relate` 入边被原子清空，其他合规房间零波及，
///    且二次重复重算完全幂等；
/// 3) 当合规房间面板几何扩容后重算并与全量重建逐边对拍，再对无关属性二次重跑验证幂等性。
#[tokio::test]
async fn ct_d8_room_panel_topology_change_unregistration_and_idempotent_recompute() {
    let _guard = acquire_global_mem_db("ct_d8_panel_change").await;

    let frmw_keep = refno_enum(7201);
    let pane_keep = refno_enum(7211);
    let frmw_drop = refno_enum(7202);
    let pane_drop = refno_enum(7212);
    let mem_keep = refno_enum(7221);
    let mem_drop = refno_enum(7222);

    SUL_DB
        .query(
            "CREATE pe:⟨24383_7201⟩ SET noun = 'FRMW', name = '/1RX-RM01-R201';
             CREATE pe:⟨24383_7211⟩ SET noun = 'PANE', name = '/PANE-201';
             CREATE pe:⟨24383_7202⟩ SET noun = 'FRMW', name = '/1RX-RM01-R202';
             CREATE pe:⟨24383_7212⟩ SET noun = 'PANE', name = '/PANE-202';
             CREATE pe:⟨24383_7221⟩ SET noun = 'VALV', name = '/V-KEEP';
             CREATE pe:⟨24383_7222⟩ SET noun = 'VALV', name = '/V-DROP';
             RELATE pe:⟨24383_7211⟩->pe_owner->pe:⟨24383_7201⟩;
             RELATE pe:⟨24383_7212⟩->pe_owner->pe:⟨24383_7202⟩;
             RELATE pe:⟨24383_7201⟩->room_panel_relate:⟨24383_7201_24383_7211⟩->pe:⟨24383_7211⟩
                SET room_num = 'R201';
             RELATE pe:⟨24383_7202⟩->room_panel_relate:⟨24383_7202_24383_7212⟩->pe:⟨24383_7212⟩
                SET room_num = 'R202';
             RELATE pe:⟨24383_7211⟩->room_relate:⟨24383_7211_24383_7221⟩->pe:⟨24383_7221⟩
                SET room_num = 'R201', inside_count = 8, center_dist = 10.0;
             RELATE pe:⟨24383_7212⟩->room_relate:⟨24383_7212_24383_7222⟩->pe:⟨24383_7222⟩
                SET room_num = 'R202', inside_count = 8, center_dist = 10.0;",
        )
        .await
        .expect("seed room panel topology")
        .check()
        .expect("seed room panel topology sql");

    let mut db_option = DbOption::default();
    db_option.room_key_word = Some(vec!["-RM".to_string()]);

    let map_before = load_room_panel_map_from_pe(&db_option)
        .await
        .expect("load_room_panel_map_from_pe initial");
    assert!(match_room_name_hd("R201") && match_room_name_hd("R202"));
    assert!(map_before.rooms.iter().any(|r| r.room == frmw_drop));
    assert_eq!(map_before.room_num_of(pane_keep), Some("R201"));
    assert_eq!(map_before.room_num_of(pane_drop), Some("R202"));
    assert_eq!(
        map_before.all_panels,
        HashSet::from([pane_keep, pane_drop])
    );

    // 房间 FRMW_DROP 改名为不合规名称（不再匹配房间命名规则）→ 面板 pane_drop 退册。
    SUL_DB
        .query("UPDATE pe:⟨24383_7202⟩ SET name = '/1RX-RM01-INVALID_NAME';")
        .await
        .expect("rename frmw out of compliance")
        .check()
        .expect("rename frmw sql");

    let map_after = load_room_panel_map_from_pe(&db_option)
        .await
        .expect("load_room_panel_map_from_pe after rename");
    assert!(
        !map_after.rooms.iter().any(|r| r.room == frmw_drop),
        "改名失格后的房间 {frmw_drop} 不得再出现在注册房间列表中"
    );
    assert_eq!(map_after.room_num_of(pane_keep), Some("R201"));
    assert_eq!(
        map_after.room_num_of(pane_drop),
        None,
        "命名失格后 pane_drop 不得继续在册"
    );

    // 调真实公开入口 recalc_panel_membership 清空退册面板的成员边与面板拓扑边。
    let cleared = recalc_panel_membership(&db_option, &map_after, pane_drop)
        .await
        .expect("recalc unregistered panel membership");
    assert!(cleared.is_empty(), "退册面板重算结果必须为空集");

    let expected_room_edges = BTreeSet::from([(
        pane_keep.to_pe_key(),
        mem_keep.to_pe_key(),
        "R201".to_string(),
    )]);
    let expected_panel_edges = BTreeSet::from([(
        frmw_keep.to_pe_key(),
        pane_keep.to_pe_key(),
        "R201".to_string(),
    )]);
    assert_eq!(
        dump_room_relate_triples(&SUL_DB).await,
        expected_room_edges,
        "退册面板的 room_relate 出边必须清零，R201 边完好"
    );
    assert_eq!(
        dump_room_panel_triples(&SUL_DB).await,
        expected_panel_edges,
        "退册面板的 room_panel_relate 入边必须清零，R201 拓扑完好"
    );

    // 验证 mem_drop 的现存归属历史已清零、mem_keep 保持 R201。
    let hist = ElementRoomHistory::load(&[mem_keep, mem_drop])
        .await
        .expect("load history after unregistration");
    assert_eq!(hist.room_nums_of(mem_keep), BTreeSet::from(["R201".to_string()]));
    assert!(hist.room_nums_of(mem_drop).is_empty());

    // 二次重复重算完全幂等。
    let cleared_again = recalc_panel_membership(&db_option, &map_after, pane_drop)
        .await
        .expect("second idempotent recalc");
    assert!(cleared_again.is_empty());
    assert_eq!(dump_room_relate_triples(&SUL_DB).await, expected_room_edges);
    assert_eq!(dump_room_panel_triples(&SUL_DB).await, expected_panel_edges);

    // 面板几何扩容场景：两台独立 mem 库验证「扩容后增量重算 == 全量重建」且二次重跑完全幂等。
    let db_panel_incr = isolated_mem_db("ct_d8_panel_geom", "incr").await;
    let db_panel_full = isolated_mem_db("ct_d8_panel_geom", "full").await;
    let expanded_panels = vec![PanelFixture {
        room: frmw_keep,
        panel: pane_keep,
        room_num: "R201".into(),
        aabb: Aabb::new(
            Point::new(0.0, 0.0, 0.0),
            Point::new(2000.0, 1000.0, 1000.0),
        ),
    }];
    let comp_inside = ComponentFixture {
        refno: mem_keep,
        aabb: Aabb::new(
            Point::new(200.0, 200.0, 200.0),
            Point::new(400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(300.0, 300.0, 300.0)],
    };
    let comp_newly_covered = ComponentFixture {
        refno: mem_drop,
        aabb: Aabb::new(
            Point::new(1400.0, 200.0, 200.0),
            Point::new(1600.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(1500.0, 300.0, 300.0)],
    };
    let all_comps = vec![comp_inside.clone(), comp_newly_covered.clone()];
    // 先按旧尺寸（x ∈ [0, 1000]）全量建一次
    let old_panels = vec![PanelFixture {
        room: frmw_keep,
        panel: pane_keep,
        room_num: "R201".into(),
        aabb: Aabb::new(
            Point::new(0.0, 0.0, 0.0),
            Point::new(1000.0, 1000.0, 1000.0),
        ),
    }];
    apply_full_room_rebuild(&db_panel_incr, &old_panels, &all_comps).await;
    assert_eq!(
        dump_room_relate_triples(&db_panel_incr).await.len(),
        1,
        "旧面板尺寸下只有 mem_keep 命中"
    );

    // 面板扩容至 [0, 2000]：增量重算受影响构件 vs 整库全量重建对拍，再重跑一次验证幂等。
    apply_incremental_component_room_recompute(&db_panel_incr, &expanded_panels, &comp_newly_covered)
        .await;
    apply_full_room_rebuild(&db_panel_full, &expanded_panels, &all_comps).await;
    let first_pass = dump_room_relate_triples(&db_panel_incr).await;
    assert_eq!(
        first_pass,
        dump_room_relate_triples(&db_panel_full).await,
        "面板几何扩容后增量边集必须与全量重建逐边一致"
    );
    assert_eq!(first_pass.len(), 2);

    // 对无关属性再次重跑同一增量重算：边集与边数完全幂等。
    apply_incremental_component_room_recompute(&db_panel_incr, &expanded_panels, &comp_inside)
        .await;
    apply_incremental_component_room_recompute(&db_panel_incr, &expanded_panels, &comp_newly_covered)
        .await;
    assert_eq!(
        dump_room_relate_triples(&db_panel_incr).await,
        first_pass,
        "二次重复重算结果必须完全幂等"
    );
    assert_eq!(
        table_count(&db_panel_incr, "room_relate").await,
        2,
        "幂等重算不得产生重复边"
    );
}

/// CT-D8（未受影响房间/构件隔离性）：
/// 仅在区域 1 执行构件跨房位移与对应根的 `persist_root_on` 落库，验证空间隔离的区域 2
/// （未受影响房间 R901 及其成员）的 `room_relate` 原始行、`room_panel_relate`、`room_panel_anchor`
/// 以及 `fn::room_code` / `fn::room_height` / `fn::room_top_height` 读数全部零变动。
#[tokio::test]
async fn ct_d8_local_component_change_isolates_unrelated_rooms_and_anchors() {
    let db = isolated_mem_db("ct_d8_isolation", "unrelated_rooms").await;
    define_embedded_functions_on(&db)
        .await
        .expect("define embedded functions");

    // 区域 1：房间 R301 / R302 与可位移构件 M1(9301) 属于根 9300；
    // 区域 2：未受影响房间 R901 与构件 U1(9901)、U2(9902) 属于根 9900。
    db.query(
        "CREATE pe:⟨24383_9101⟩ SET noun = 'FRMW', name = '/1RX-RM01-R301';
         CREATE pe:⟨24383_9102⟩ SET noun = 'FRMW', name = '/1RX-RM01-R302';
         CREATE pe:⟨24383_9199⟩ SET noun = 'FRMW', name = '/2RX-RM09-R901';
         CREATE pe:⟨24383_9201⟩ SET noun = 'PANE', owner = pe:⟨24383_9101⟩;
         CREATE pe:⟨24383_9202⟩ SET noun = 'PANE', owner = pe:⟨24383_9102⟩;
         CREATE pe:⟨24383_9299⟩ SET noun = 'PANE', owner = pe:⟨24383_9199⟩;
         CREATE pe:⟨24383_9301⟩ SET noun = 'VALV', deleted = false;
         CREATE pe:⟨24383_9901⟩ SET noun = 'VALV', deleted = false;
         CREATE pe:⟨24383_9902⟩ SET noun = 'VALV', deleted = false;
         CREATE room_panel_anchor:⟨24383_9201⟩ SET room_code = '1RX-R301', min_z = 0.0, max_z = 3000.0, generation = 'gen-1';
         CREATE room_panel_anchor:⟨24383_9202⟩ SET room_code = '1RX-R302', min_z = 0.0, max_z = 3000.0, generation = 'gen-1';
         CREATE room_panel_anchor:⟨24383_9299⟩ SET room_code = '2RX-R901', min_z = 5000.0, max_z = 8500.0, generation = 'gen-1';",
    )
    .await
    .expect("seed isolation fixtures")
    .check()
    .expect("seed isolation fixtures sql");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let root_area1 = e3d_refno(9300);
    let root_area2 = e3d_refno(9900);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![baked_geom(
                    9301,
                    &[e3d_refno(9301), root_area1],
                    70,
                    [[200.0, 200.0, 200.0], [400.0, 400.0, 400.0]],
                    DVec3::ZERO,
                    "mesh_area1_m1_v1",
                )],
                receipt: Some(receipt(root_area1, 70, 1, "iso-a1-v1")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![
                    baked_geom(
                        9901,
                        &[e3d_refno(9901), root_area2],
                        70,
                        [[10200.0, 200.0, 5200.0], [10400.0, 400.0, 5400.0]],
                        DVec3::ZERO,
                        "mesh_area2_u1",
                    ),
                    baked_geom(
                        9902,
                        &[e3d_refno(9902), root_area2],
                        70,
                        [[10500.0, 200.0, 5200.0], [10700.0, 400.0, 5400.0]],
                        DVec3::ZERO,
                        "mesh_area2_u2",
                    ),
                ],
                receipt: Some(receipt(root_area2, 70, 2, "iso-a2")),
                ..ProjectionCommit::default()
            },
        ],
    );
    persist_roots_batched(target, &store, TEST_DBNUM, &[root_area1, root_area2], None)
        .await
        .expect("seed models for both areas");

    let panels = vec![
        PanelFixture {
            room: refno_enum(9101),
            panel: refno_enum(9201),
            room_num: "R301".into(),
            aabb: Aabb::new(
                Point::new(0.0, 0.0, 0.0),
                Point::new(1000.0, 1000.0, 3000.0),
            ),
        },
        PanelFixture {
            room: refno_enum(9102),
            panel: refno_enum(9202),
            room_num: "R302".into(),
            aabb: Aabb::new(
                Point::new(1000.0, 0.0, 0.0),
                Point::new(2000.0, 1000.0, 3000.0),
            ),
        },
        PanelFixture {
            room: refno_enum(9199),
            panel: refno_enum(9299),
            room_num: "R901".into(),
            aabb: Aabb::new(
                Point::new(10000.0, 0.0, 5000.0),
                Point::new(11000.0, 1000.0, 8500.0),
            ),
        },
    ];
    let m1_before = ComponentFixture {
        refno: refno_enum(9301),
        aabb: Aabb::new(
            Point::new(200.0, 200.0, 200.0),
            Point::new(400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(300.0, 300.0, 300.0)],
    };
    let u1 = ComponentFixture {
        refno: refno_enum(9901),
        aabb: Aabb::new(
            Point::new(10200.0, 200.0, 5200.0),
            Point::new(10400.0, 400.0, 5400.0),
        ),
        world_points: vec![Point::new(10300.0, 300.0, 5300.0)],
    };
    let u2 = ComponentFixture {
        refno: refno_enum(9902),
        aabb: Aabb::new(
            Point::new(10500.0, 200.0, 5200.0),
            Point::new(10700.0, 400.0, 5400.0),
        ),
        world_points: vec![Point::new(10600.0, 300.0, 5300.0)],
    };
    apply_full_room_rebuild(&db, &panels, &[m1_before, u1.clone(), u2.clone()]).await;

    // 变更前快照未受影响房间 R901 的全部持久行（含 id / 锚点 / 查询读数）。
    let r901_query = "
        SELECT <string>id AS id, <string>in AS panel, <string>out AS element, room_num, inside_count, center_dist
            FROM room_relate WHERE in = pe:⟨24383_9299⟩ ORDER BY id;
        SELECT <string>id AS id, <string>in AS room, <string>out AS panel, room_num
            FROM room_panel_relate WHERE out = pe:⟨24383_9299⟩ ORDER BY id;
        SELECT <string>id AS id, room_code, min_z, max_z, generation
            FROM room_panel_anchor:⟨24383_9299⟩;
        RETURN [fn::room_code(pe:⟨24383_9901⟩), fn::room_height(pe:⟨24383_9901⟩), fn::room_top_height(pe:⟨24383_9901⟩)];
    ";
    let snapshot_area2 = |resp: &mut surrealdb::Response| -> Vec<surrealdb::Value> {
        (0..4usize)
            .map(|idx| resp.take::<surrealdb::Value>(idx).expect("take snapshot"))
            .collect()
    };
    let mut before_resp = db
        .query(r901_query)
        .await
        .expect("snapshot area2 before")
        .check()
        .expect("snapshot area2 before sql");
    let area2_before = snapshot_area2(&mut before_resp);

    // 仅改动区域 1：M1 移至 R302，覆盖落库 root_area1，并增量重算 M1 房间边。
    let store_v2 = ModelMemoryStore::default();
    store_v2.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_geom(
                9301,
                &[e3d_refno(9301), root_area1],
                71,
                [[1200.0, 200.0, 200.0], [1400.0, 400.0, 400.0]],
                DVec3::new(1000.0, 0.0, 0.0),
                "mesh_area1_m1_v2",
            )],
            receipt: Some(receipt(root_area1, 71, 1, "iso-a1-v2")),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store_v2, root_area1)
        .await
        .expect("persist moved root_area1");
    let m1_after = ComponentFixture {
        refno: refno_enum(9301),
        aabb: Aabb::new(
            Point::new(1200.0, 200.0, 200.0),
            Point::new(1400.0, 400.0, 400.0),
        ),
        world_points: vec![Point::new(1300.0, 300.0, 300.0)],
    };
    apply_incremental_component_room_recompute(&db, &panels, &m1_after).await;

    // 校验区域 1 变更准确生效。
    let m1_code: Vec<String> = db
        .query("RETURN fn::room_code(pe:⟨24383_9301⟩) ?? [];")
        .await
        .expect("query m1 code")
        .check()
        .expect("check m1 code")
        .take(0)
        .expect("decode m1 code");
    assert_eq!(m1_code, vec!["1RX-R302".to_string()]);

    // 校验区域 2（未受影响房间 R901）零变动。
    let mut after_resp = db
        .query(r901_query)
        .await
        .expect("snapshot area2 after")
        .check()
        .expect("snapshot area2 after sql");
    let area2_after = snapshot_area2(&mut after_resp);
    assert_eq!(
        area2_after, area2_before,
        "局部变更区域 1 时，未受影响房间 R901 的 room_relate / room_panel_relate / room_panel_anchor 及读数必须零变动"
    );
    assert_eq!(
        record_count(&db, "inst_relate", "24383_9901").await,
        1
    );
    assert_eq!(
        record_count(&db, "inst_relate", "24383_9902").await,
        1
    );
}

/// CT-D8 / #361（跨库 `room_panel_anchor` 回退、多房最强边顺序无关性与软删过滤）：
/// 验证内置房间 SurQL 函数在缺少房间库面板 `pe` 行时无缝回退读取 `room_panel_anchor`；
/// 跨双房构件在两种相反插入顺序下，`fn::room_relate_of` / `fn::room_code` / `fn::room_height` /
/// `fn::room_top_height` 给出完全一致的最强边与配对标高；且构件软删后立即从查询视图过滤。
#[tokio::test]
async fn ct_d8_panel_anchor_fallback_and_deleted_member_filter_keep_room_queries_consistent() {
    let mut results_by_order = Vec::new();
    for reverse in [false, true] {
        let db = isolated_mem_db("ct_d8_anchor", if reverse { "rev" } else { "fwd" }).await;
        define_embedded_functions_on(&db)
            .await
            .expect("define embedded functions");
        assert!(
            missing_embedded_functions_on(&db)
                .await
                .expect("check embedded functions")
                .is_empty(),
            "内置房间函数必须全部就位"
        );

        // 刻意不创建面板 pe 行，模拟跨库仅同步了 room_panel_anchor 的场景。
        db.query(
            "CREATE pe:⟨24383_9501⟩ SET noun = 'VALV', deleted = false;
             CREATE room_panel_anchor:⟨24383_9401⟩ SET room_code = '1RX-R401', min_z = 0.0, max_z = 3200.0, generation = 'g-anchor';
             CREATE room_panel_anchor:⟨24383_9402⟩ SET room_code = '1RX-R402', min_z = 3200.0, max_z = 6400.0, generation = 'g-anchor';",
        )
        .await
        .expect("seed anchor fallback")
        .check()
        .expect("seed anchor fallback sql");

        let mut relates = vec![
            "RELATE pe:⟨24383_9401⟩->room_relate:⟨24383_9401_24383_9501⟩->pe:⟨24383_9501⟩ \
                SET room_num = 'R401', inside_count = 4, center_dist = 250.0;",
            "RELATE pe:⟨24383_9402⟩->room_relate:⟨24383_9402_24383_9501⟩->pe:⟨24383_9501⟩ \
                SET room_num = 'R402', inside_count = 6, center_dist = 180.0;",
        ];
        if reverse {
            relates.reverse();
        }
        db.query(relates.join("\n"))
            .await
            .expect("relate two rooms")
            .check()
            .expect("relate two rooms sql");

        let mut resp = db
            .query(
                "RETURN fn::room_num_of(pe:⟨24383_9501⟩);
                 RETURN fn::room_code(pe:⟨24383_9501⟩) ?? [];
                 RETURN fn::room_height(pe:⟨24383_9501⟩);
                 RETURN fn::room_top_height(pe:⟨24383_9501⟩);",
            )
            .await
            .expect("query anchor fallback")
            .check()
            .expect("check anchor fallback sql");
        let room_num: Option<String> = resp.take(0).expect("room_num");
        let room_code: Vec<String> = resp.take(1).expect("room_code");
        let bottom: Vec<f64> = resp.take(2).expect("room_height");
        let top: Vec<f64> = resp.take(3).expect("room_top_height");
        assert_eq!(room_num.as_deref(), Some("R402"), "inside_count=6 的 R402 必须胜出");
        assert_eq!(
            room_code,
            vec!["1RX-R402".to_string()],
            "无面板 pe 时必须无缝回退 room_panel_anchor.room_code"
        );
        assert_eq!(bottom, vec![3200.0], "底标高必须与胜出面板锚点一致");
        assert_eq!(top, vec![6400.0], "顶标高必须与胜出面板锚点同步配对");
        results_by_order.push((room_num, room_code, bottom, top));

        // 构件标记软删后，即便残留 room_relate 边也必须被查询函数过滤掉。
        db.query("UPDATE pe:⟨24383_9501⟩ SET deleted = true;")
            .await
            .expect("soft delete member")
            .check()
            .expect("soft delete member sql");
        let mut del_resp = db
            .query(
                "RETURN fn::room_num_of(pe:⟨24383_9501⟩);
                 RETURN fn::room_code(pe:⟨24383_9501⟩) ?? [];",
            )
            .await
            .expect("query after soft delete")
            .check()
            .expect("check after soft delete sql");
        let deleted_num: Option<String> = del_resp.take(0).expect("deleted room_num");
        let deleted_code: Vec<String> = del_resp.take(1).expect("deleted room_code");
        assert_eq!(deleted_num, None, "软删构件不得再被 fn::room_num_of 返回");
        assert!(
            deleted_code.is_empty(),
            "软删构件不得再被 fn::room_code 返回: {deleted_code:?}"
        );
    }

    assert_eq!(
        results_by_order[0], results_by_order[1],
        "多房归属查询结果必须与边插入顺序完全无关"
    );
}

// =============================================================================
// 3. 生产管线直驱房间增量端到端对拍
//    （MemoryRoomCalculator::from_memory_panels + persist_roots_batched + recompute_dbnum_room_edges）
// =============================================================================

fn build_memory_room_calculator(
    panels: &[PanelFixture],
    missing_panels: &[PanelFixture],
    component_meshes: HashMap<String, PlantMesh>,
) -> MemoryRoomCalculator {
    let mut rooms = Vec::with_capacity(panels.len() + missing_panels.len());
    let mut all_panels = HashSet::new();
    let mut panel_meshes = Vec::with_capacity(panels.len());

    for panel in panels {
        all_panels.insert(panel.panel);
        rooms.push(RoomPanels {
            room: panel.room,
            room_num: panel.room_num.clone(),
            panels: vec![panel.panel],
        });
        panel_meshes.push((
            panel.panel,
            closed_box_mesh(
                Vec3::new(panel.aabb.mins.x, panel.aabb.mins.y, panel.aabb.mins.z),
                Vec3::new(panel.aabb.maxs.x, panel.aabb.maxs.y, panel.aabb.maxs.z),
            ),
            Mat4::IDENTITY,
        ));
    }
    for bare in missing_panels {
        all_panels.insert(bare.panel);
        rooms.push(RoomPanels {
            room: bare.room,
            room_num: bare.room_num.clone(),
            panels: vec![bare.panel],
        });
    }

    MemoryRoomCalculator::from_memory_panels(RoomPanelMap { rooms, all_panels }, panel_meshes)
        .expect("construct in-memory MemoryRoomCalculator")
        .with_component_meshes(component_meshes)
}

async fn seed_three_room_pe_topology(db: &Surreal<Any>, element_seqs: &[u32]) {
    define_embedded_functions_on(db)
        .await
        .expect("define embedded room functions");
    let mut sql = String::from(
        "CREATE pe:⟨24383_8101⟩ SET noun = 'FRMW', name = '/1RX-RM01-R101';
         CREATE pe:⟨24383_8102⟩ SET noun = 'FRMW', name = '/1RX-RM01-R102';
         CREATE pe:⟨24383_8103⟩ SET noun = 'FRMW', name = '/1RX-RM01-R103';
         CREATE pe:⟨24383_8201⟩ SET noun = 'PANE', owner = pe:⟨24383_8101⟩;
         CREATE pe:⟨24383_8202⟩ SET noun = 'PANE', owner = pe:⟨24383_8102⟩;
         CREATE pe:⟨24383_8203⟩ SET noun = 'PANE', owner = pe:⟨24383_8103⟩;",
    );
    for seq in element_seqs {
        sql.push_str(&format!(
            "\nCREATE pe:⟨{TEST_DBNO}_{seq}⟩ SET noun = 'VALV', deleted = false;"
        ));
    }
    db.query(sql)
        .await
        .expect("seed three room pe topology")
        .check()
        .expect("check three room pe topology sql");
}

fn three_room_panels() -> Vec<PanelFixture> {
    vec![
        PanelFixture {
            room: refno_enum(8101),
            panel: refno_enum(8201),
            room_num: "R101".into(),
            aabb: Aabb::new(
                Point::new(0.0, 0.0, 0.0),
                Point::new(1000.0, 1000.0, 1000.0),
            ),
        },
        PanelFixture {
            room: refno_enum(8102),
            panel: refno_enum(8202),
            room_num: "R102".into(),
            aabb: Aabb::new(
                Point::new(1000.0, 0.0, 0.0),
                Point::new(2000.0, 1000.0, 1000.0),
            ),
        },
        PanelFixture {
            room: refno_enum(8103),
            panel: refno_enum(8203),
            room_num: "R103".into(),
            aabb: Aabb::new(
                Point::new(5000.0, 0.0, 0.0),
                Point::new(6000.0, 1000.0, 1000.0),
            ),
        },
    ]
}

/// 生产管线端到端 1：`persist_roots_batched(..., Some(&calc))` 跨房位移与跨双房边界
/// （触发 `NeedsPointCheck` 内存网格逐点判定），与独立全量库执行
/// `recompute_dbnum_room_edges(..., RootScope::All)` 逐边相等。
#[tokio::test]
async fn prod_pipeline_persist_roots_batched_cross_room_move_and_straddle_matches_full_recompute() {
    let db_incr = isolated_mem_db("prod_room_move", "incremental").await;
    let db_full = isolated_mem_db("prod_room_move", "full_recompute").await;
    seed_three_room_pe_topology(&db_incr, &[8311, 8321]).await;
    seed_three_room_pe_topology(&db_full, &[8311, 8321]).await;

    let root_move = e3d_refno(8310);
    let elem_move = e3d_refno(8311);
    let root_stay = e3d_refno(8320);
    let elem_stay = e3d_refno(8321);

    // 单位盒网格挂进纯内存计算器：跨房边界触发 NeedsPointCheck 时零磁盘取世界顶点。
    let mut component_meshes = HashMap::new();
    component_meshes.insert(
        "unit_box_mesh".to_string(),
        closed_box_mesh(Vec3::ZERO, Vec3::ONE),
    );
    let calc = build_memory_room_calculator(&three_room_panels(), &[], component_meshes);

    let box_record = |seq: u32, root: RefNo, sesno: u32, min: [f32; 3], max: [f32; 3]| {
        let size = DVec3::new(
            (max[0] - min[0]) as f64,
            (max[1] - min[1]) as f64,
            (max[2] - min[2]) as f64,
        );
        let origin = DVec3::new(min[0] as f64, min[1] as f64, min[2] as f64);
        let mut rec = baked_geom(
            seq,
            &[e3d_refno(seq), root],
            sesno,
            [min, max],
            origin,
            "unit_box_mesh",
        );
        rec.world_transform =
            DMat4::from_scale_rotation_translation(size, glam::DQuat::IDENTITY, origin);
        rec
    };

    let target_incr = PersistTarget::new(&db_incr, PersistMedium::Mem);
    let target_full = PersistTarget::new(&db_full, PersistMedium::Mem);

    // 基线：elem_move 落库到 R101，elem_stay 落库到 R103。
    let stay_rec = box_record(
        8321,
        root_stay,
        80,
        [5200.0, 200.0, 200.0],
        [5400.0, 400.0, 400.0],
    );
    let store_incr = ModelMemoryStore::default();
    store_incr.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![box_record(
                    8311,
                    root_move,
                    80,
                    [200.0, 200.0, 200.0],
                    [400.0, 400.0, 400.0],
                )],
                receipt: Some(receipt(root_move, 80, 1, "prod-move-init")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![stay_rec.clone()],
                receipt: Some(receipt(root_stay, 80, 1, "prod-stay-init")),
                ..ProjectionCommit::default()
            },
        ],
    );
    let init_res = persist_roots_batched(
        target_incr,
        &store_incr,
        TEST_DBNUM,
        &[root_move, root_stay],
        Some(&calc),
    )
    .await
    .expect("initial batched persist with MemoryRoomCalculator");
    assert!(init_res.failed.is_empty(), "{:?}", init_res.failed);
    assert_eq!(init_res.room_edges, 2);
    let ack_init = store_incr
        .publication_ack(ProjectionScope::Current, root_move)
        .expect("root_move ACK");
    assert!(ack_init.room_membership);
    assert_eq!(
        ack_init.room_generation.as_deref(),
        Some(calc.definition_version())
    );
    assert_eq!(
        dump_room_relate_triples(&db_incr).await,
        BTreeSet::from([
            (
                "pe:24383_8201".to_string(),
                "pe:24383_8311".to_string(),
                "R101".to_string(),
            ),
            (
                "pe:24383_8203".to_string(),
                "pe:24383_8321".to_string(),
                "R103".to_string(),
            ),
        ])
    );

    // 阶段 1：仅重画 root_move，将 elem_move 从 R101 位移至 R102，走生产 persist_roots_batched(..., Some(&calc))。
    let moved_rec = box_record(
        8311,
        root_move,
        81,
        [1200.0, 200.0, 200.0],
        [1400.0, 400.0, 400.0],
    );
    store_incr.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![moved_rec.clone()],
            receipt: Some(receipt(root_move, 81, 1, "prod-move-r102")),
            ..ProjectionCommit::default()
        }],
    );
    let move_res = persist_roots_batched(
        target_incr,
        &store_incr,
        TEST_DBNUM,
        &[root_move],
        Some(&calc),
    )
    .await
    .expect("batched persist move to R102");
    assert!(move_res.failed.is_empty(), "{:?}", move_res.failed);
    assert_eq!(move_res.room_edges, 1);

    // 独立全量库：先仅落模型（rooms = None），再调生产 recompute_dbnum_room_edges(..., RootScope::All)。
    let store_full = ModelMemoryStore::default();
    store_full.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![moved_rec],
                receipt: Some(receipt(root_move, 81, 1, "prod-full-r102")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![stay_rec.clone()],
                receipt: Some(receipt(root_stay, 80, 1, "prod-full-stay")),
                ..ProjectionCommit::default()
            },
        ],
    );
    persist_roots_batched(
        target_full,
        &store_full,
        TEST_DBNUM,
        &[root_move, root_stay],
        None,
    )
    .await
    .expect("seed full db models without rooms");
    let full_report = recompute_dbnum_room_edges(
        target_full,
        &store_full,
        TEST_DBNUM,
        &calc,
        None,
        RootScope::All,
    )
    .await
    .expect("full recompute_dbnum_room_edges RootScope::All");
    assert!(full_report.failed.is_empty(), "{full_report:?}");
    assert_eq!(full_report.recomputed, 2);

    let incr_move_edges = dump_room_relate_triples(&db_incr).await;
    let full_move_edges = dump_room_relate_triples(&db_full).await;
    assert_eq!(
        incr_move_edges, full_move_edges,
        "生产增量跨房位移边集必须与独立全量库 recompute_dbnum_room_edges(All) 逐边相等"
    );
    assert_eq!(
        incr_move_edges,
        BTreeSet::from([
            (
                "pe:24383_8202".to_string(),
                "pe:24383_8311".to_string(),
                "R102".to_string(),
            ),
            (
                "pe:24383_8203".to_string(),
                "pe:24383_8321".to_string(),
                "R103".to_string(),
            ),
        ])
    );

    // 阶段 2：将 elem_move 移至跨 R101/R102 边界（x ∈ [950, 1450]，更靠近 R102 中心 1500），
    // 真正触发生产管线 NeedsPointCheck 内存网格逐点判定，并再次与独立全量库逐边对拍。
    let straddle_rec = box_record(
        8311,
        root_move,
        82,
        [950.0, 400.0, 400.0],
        [1450.0, 600.0, 600.0],
    );
    store_incr.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![straddle_rec.clone()],
            receipt: Some(receipt(root_move, 82, 1, "prod-move-straddle")),
            ..ProjectionCommit::default()
        }],
    );
    let straddle_res = persist_roots_batched(
        target_incr,
        &store_incr,
        TEST_DBNUM,
        &[root_move],
        Some(&calc),
    )
    .await
    .expect("batched persist straddling element");
    assert!(straddle_res.failed.is_empty(), "{:?}", straddle_res.failed);
    assert_eq!(straddle_res.room_edges, 2, "跨双房构件必须算出两条边");

    store_full.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![straddle_rec],
            receipt: Some(receipt(root_move, 82, 1, "prod-full-straddle")),
            ..ProjectionCommit::default()
        }],
    );
    let full_straddle = recompute_dbnum_room_edges(
        target_full,
        &store_full,
        TEST_DBNUM,
        &calc,
        None,
        RootScope::All,
    )
    .await
    .expect("full recompute after straddle");
    assert!(full_straddle.failed.is_empty());

    assert_eq!(
        dump_room_relate_triples(&db_incr).await,
        dump_room_relate_triples(&db_full).await,
        "跨双房 NeedsPointCheck 增量落库边集必须与全量重算逐边相等"
    );

    async fn room_code_of(db: &Surreal<Any>, target_elem: RefNo) -> Vec<String> {
        let pe_key = format!("pe:⟨{}_{}⟩", target_elem.word0, target_elem.word1);
        db.query(format!("RETURN fn::room_code({pe_key}) ?? [];"))
            .await
            .expect("query room_code")
            .check()
            .expect("check room_code sql")
            .take::<Vec<String>>(0)
            .expect("decode room_code")
    }
    assert_eq!(
        room_code_of(&db_incr, elem_move).await,
        vec!["1RX-R102".to_string()],
        "跨双房时更靠近 R102 中心的 R102 应确定性胜出"
    );
    assert_eq!(
        room_code_of(&db_incr, elem_move).await,
        room_code_of(&db_full, elem_move).await
    );
    assert_eq!(
        room_code_of(&db_incr, elem_stay).await,
        vec!["1RX-R103".to_string()]
    );
}

/// 生产管线端到端 2：`recompute_dbnum_room_edges` 定向重算（`RootScope::Targeted`）
/// 与全量重算（`RootScope::All`）逐边对拍及非目标根隔离性验证。
#[tokio::test]
async fn prod_pipeline_recompute_dbnum_room_edges_targeted_vs_all_parity_and_isolation() {
    let db_targeted = isolated_mem_db("prod_room_scope", "targeted").await;
    let db_all = isolated_mem_db("prod_room_scope", "all").await;
    seed_three_room_pe_topology(&db_targeted, &[8411, 8421, 8431]).await;
    seed_three_room_pe_topology(&db_all, &[8411, 8421, 8431]).await;

    let root_a = e3d_refno(8410);
    let root_b = e3d_refno(8420);
    let root_c = e3d_refno(8430);

    let panels_v1 = three_room_panels();
    let calc_v1 = build_memory_room_calculator(&panels_v1, &[], HashMap::new());

    let build_store = || {
        let store = ModelMemoryStore::default();
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8411,
                        &[e3d_refno(8411), root_a],
                        90,
                        [[200.0, 200.0, 200.0], [400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8411",
                    )],
                    receipt: Some(receipt(root_a, 90, 1, "scope-a")),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8421,
                        &[e3d_refno(8421), root_b],
                        90,
                        [[1200.0, 200.0, 200.0], [1400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8421",
                    )],
                    receipt: Some(receipt(root_b, 90, 1, "scope-b")),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8431,
                        &[e3d_refno(8431), root_c],
                        90,
                        [[5200.0, 200.0, 200.0], [5400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8431",
                    )],
                    receipt: Some(receipt(root_c, 90, 1, "scope-c")),
                    ..ProjectionCommit::default()
                },
            ],
        );
        store
    };

    let store_targeted = build_store();
    let store_all = build_store();
    let target_targeted = PersistTarget::new(&db_targeted, PersistMedium::Mem);
    let target_all = PersistTarget::new(&db_all, PersistMedium::Mem);

    // 两库以同一代 calc_v1 初始化落库三根。
    for (target, store) in [
        (target_targeted, &store_targeted),
        (target_all, &store_all),
    ] {
        let seeded = persist_roots_batched(
            target,
            store,
            TEST_DBNUM,
            &[root_a, root_b, root_c],
            Some(&calc_v1),
        )
        .await
        .expect("seed v1 rooms");
        assert!(seeded.failed.is_empty());
        assert_eq!(seeded.room_edges, 3);
    }

    // 阶段 1：面板 v2 仅把 R101 搬走到 x ∈ [3000, 4000]（影响 root_a），R102/R103 不变。
    let mut panels_v2 = panels_v1.clone();
    panels_v2[0].aabb = Aabb::new(
        Point::new(3000.0, 0.0, 0.0),
        Point::new(4000.0, 1000.0, 1000.0),
    );
    let calc_v2 = build_memory_room_calculator(&panels_v2, &[], HashMap::new());
    assert_ne!(
        calc_v1.definition_version(),
        calc_v2.definition_version(),
        "面板几何变更后 definition_version 必须换代"
    );

    let targeted_report = recompute_dbnum_room_edges(
        target_targeted,
        &store_targeted,
        TEST_DBNUM,
        &calc_v2,
        None,
        RootScope::Targeted {
            roots: &[root_a],
            panel_statements: "",
        },
    )
    .await
    .expect("targeted recompute on root_a");
    assert!(targeted_report.failed.is_empty(), "{targeted_report:?}");
    assert_eq!(targeted_report.projected_roots, 1);
    assert_eq!(targeted_report.recomputed, 1);
    assert_eq!(targeted_report.room_edges, 0);
    assert_eq!(targeted_report.acks_refreshed, 1);

    let all_report = recompute_dbnum_room_edges(
        target_all,
        &store_all,
        TEST_DBNUM,
        &calc_v2,
        None,
        RootScope::All,
    )
    .await
    .expect("full recompute v2");
    assert!(all_report.failed.is_empty(), "{all_report:?}");
    assert_eq!(all_report.recomputed, 3);

    // 验证 Targeted 与 All 最终边集逐边完全一致，且未在 Targeted 中的根 ACK 代号保持 v1。
    assert_eq!(
        dump_room_relate_triples(&db_targeted).await,
        dump_room_relate_triples(&db_all).await,
        "定向重算受影响根后的边集必须与全量重算逐边相等"
    );
    assert_eq!(
        store_targeted
            .publication_ack(ProjectionScope::Current, root_a)
            .expect("root_a ack")
            .room_generation
            .as_deref(),
        Some(calc_v2.definition_version()),
        "Targeted 命中的 root_a ACK 必须刷新到 v2"
    );
    for untouched in [root_b, root_c] {
        assert_eq!(
            store_targeted
                .publication_ack(ProjectionScope::Current, untouched)
                .expect("untouched ack")
                .room_generation
                .as_deref(),
            Some(calc_v1.definition_version()),
            "不在 Targeted 集合中的根 {untouched} 不得被越界刷新"
        );
    }

    // 阶段 2（严格隔离反向验证）：v3 把 R101 移回覆盖 root_a，同时把 R102 搬走使 root_b 失房；
    // 先仅定向重算 root_a，验证 root_b 原 R102 边绝不被越界删除；再补算 root_b 后与 All 逐边一致。
    let mut panels_v3 = panels_v1.clone();
    panels_v3[1].aabb = Aabb::new(
        Point::new(8000.0, 0.0, 0.0),
        Point::new(9000.0, 1000.0, 1000.0),
    );
    let calc_v3 = build_memory_room_calculator(&panels_v3, &[], HashMap::new());

    let only_a = recompute_dbnum_room_edges(
        target_targeted,
        &store_targeted,
        TEST_DBNUM,
        &calc_v3,
        None,
        RootScope::Targeted {
            roots: &[root_a],
            panel_statements: "",
        },
    )
    .await
    .expect("targeted v3 on root_a only");
    assert_eq!((only_a.recomputed, only_a.room_edges), (1, 1));
    assert_eq!(
        dump_room_relate_triples(&db_targeted).await,
        BTreeSet::from([
            (
                "pe:24383_8201".to_string(),
                "pe:24383_8411".to_string(),
                "R101".to_string(),
            ),
            (
                "pe:24383_8202".to_string(),
                "pe:24383_8421".to_string(),
                "R102".to_string(),
            ),
            (
                "pe:24383_8203".to_string(),
                "pe:24383_8431".to_string(),
                "R103".to_string(),
            ),
        ]),
        "仅定向 root_a 时，root_a 边恢复 R101，未纳入 Targeted 的 root_b/root_c 原边必须原样保留"
    );

    // 补算 root_b 并与全量库对拍。
    recompute_dbnum_room_edges(
        target_targeted,
        &store_targeted,
        TEST_DBNUM,
        &calc_v3,
        None,
        RootScope::Targeted {
            roots: &[root_b],
            panel_statements: "",
        },
    )
    .await
    .expect("targeted v3 on root_b");
    recompute_dbnum_room_edges(
        target_all,
        &store_all,
        TEST_DBNUM,
        &calc_v3,
        None,
        RootScope::All,
    )
    .await
    .expect("full recompute v3");
    assert_eq!(
        dump_room_relate_triples(&db_targeted).await,
        dump_room_relate_triples(&db_all).await,
        "定向补齐全部受影响根后必须与 RootScope::All 逐边完全一致"
    );
}

/// 生产管线端到端 3：经 `persist_roots_batched(..., Some(&calc))` 带回执提交缩减切片与
/// 完整空投影，验证模型行回收与对应 `room_relate` 边同步清零，同库兄弟根模型行与房间边零变动。
#[tokio::test]
async fn prod_pipeline_persist_roots_batched_shrink_and_empty_projection_reclaims_room_edges_with_sibling_isolation()
{
    let db = isolated_mem_db("prod_room_reclaim", "shrink_and_empty").await;
    let db_oracle = isolated_mem_db("prod_room_reclaim", "oracle").await;
    seed_three_room_pe_topology(&db, &[8511, 8512, 8521]).await;
    seed_three_room_pe_topology(&db_oracle, &[8511, 8512, 8521]).await;

    let root_a = e3d_refno(8510);
    let keep_a = e3d_refno(8511);
    let drop_a = e3d_refno(8512);
    let root_b = e3d_refno(8520);
    let sib_b = e3d_refno(8521);

    let calc = build_memory_room_calculator(&three_room_panels(), &[], HashMap::new());
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    let rec_keep_a = baked_geom(
        8511,
        &[keep_a, root_a],
        100,
        [[150.0, 200.0, 200.0], [350.0, 400.0, 400.0]],
        DVec3::ZERO,
        "mesh_8511",
    );
    let rec_drop_a = baked_geom(
        8512,
        &[drop_a, root_a],
        100,
        [[550.0, 200.0, 200.0], [750.0, 400.0, 400.0]],
        DVec3::ZERO,
        "mesh_8512",
    );
    let rec_sib_b = baked_geom(
        8521,
        &[sib_b, root_b],
        100,
        [[1250.0, 200.0, 200.0], [1450.0, 400.0, 400.0]],
        DVec3::ZERO,
        "mesh_8521",
    );

    // 1. 初始落库两根（3 件构件，均由生产计算器写边）。
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![rec_keep_a.clone(), rec_drop_a],
                receipt: Some(receipt(root_a, 100, 2, "reclaim-a-init")),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![rec_sib_b.clone()],
                receipt: Some(receipt(root_b, 100, 1, "reclaim-b-init")),
                ..ProjectionCommit::default()
            },
        ],
    );
    let init_res = persist_roots_batched(
        target,
        &store,
        TEST_DBNUM,
        &[root_a, root_b],
        Some(&calc),
    )
    .await
    .expect("seed shrink/empty fixture");
    assert!(init_res.failed.is_empty());
    assert_eq!(init_res.room_edges, 3);
    assert_eq!(table_count(&db, "inst_relate").await, 3);
    assert_eq!(dump_room_relate_triples(&db).await.len(), 3);

    // 2. 缩减切片：root_a 仅保留 keep_a（带回执 geometry_count=1，并从内存存储移除 drop_a），
    //    drop_a 模型行与房间边同步回收。
    let drop_record_id = format!("{TEST_DBNO}_8512");
    let keep_record_id = rec_keep_a.record_id.clone();
    let mut rec_keep_a_v2 = rec_keep_a;
    rec_keep_a_v2.source_sesno = 101;
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![drop_record_id],
            upserts: vec![rec_keep_a_v2],
            receipt: Some(receipt(root_a, 101, 1, "reclaim-a-shrink")),
            ..ProjectionCommit::default()
        }],
    );
    let shrink_res =
        persist_roots_batched(target, &store, TEST_DBNUM, &[root_a], Some(&calc))
            .await
            .expect("persist shrunk root_a");
    assert!(shrink_res.failed.is_empty(), "{:?}", shrink_res.failed);
    assert_eq!(shrink_res.rows.expect("shrink rows").removed, 1);
    assert_eq!(shrink_res.room_edges, 1);
    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from([
            "inst_relate:24383_8511".to_string(),
            "inst_relate:24383_8521".to_string(),
        ]),
        "被删构件 8512 的 inst_relate 必须彻底回收，keep_a 与兄弟根 sib_b 完好"
    );
    assert_eq!(record_count(&db, "aabb", "24383_8512").await, 0);
    assert_eq!(record_count(&db, "trans", "24383_8512").await, 0);
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::from([
            (
                "pe:24383_8201".to_string(),
                "pe:24383_8511".to_string(),
                "R101".to_string(),
            ),
            (
                "pe:24383_8202".to_string(),
                "pe:24383_8521".to_string(),
                "R102".to_string(),
            ),
        ]),
        "drop_a 的 room_relate 边必须同步清零，keep_a 与兄弟根 sib_b 边完好"
    );

    // 3. 完整空投影：root_a 提交空切片（带回执 geometry_count=0，移除剩余 keep_a），模型行与房间边一并清零。
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![keep_record_id],
            upserts: vec![],
            receipt: Some(receipt(root_a, 102, 0, "reclaim-a-empty")),
            ..ProjectionCommit::default()
        }],
    );
    let empty_res =
        persist_roots_batched(target, &store, TEST_DBNUM, &[root_a], Some(&calc))
            .await
            .expect("persist empty root_a");
    assert!(empty_res.failed.is_empty(), "{:?}", empty_res.failed);
    assert_eq!(empty_res.rows.expect("empty rows").removed, 1);
    assert_eq!(empty_res.room_edges, 0);
    assert_eq!(
        dump_table_ids(&db, "inst_relate").await,
        BTreeSet::from(["inst_relate:24383_8521".to_string()]),
        "空投影后 root_a 模型行全清，兄弟根 root_b 零变动"
    );
    assert_eq!(record_count(&db, "aabb", "24383_8511").await, 0);
    assert_eq!(record_count(&db, "trans", "24383_8511").await, 0);
    assert_eq!(record_count(&db, "aabb", "24383_8521").await, 1);
    assert_eq!(record_count(&db, "trans", "24383_8521").await, 1);

    // 对照独立全量库（仅含存活的 root_b 并跑 recompute_dbnum_room_edges(All)）。
    let store_oracle = ModelMemoryStore::default();
    store_oracle.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![rec_sib_b],
            receipt: Some(receipt(root_b, 100, 1, "reclaim-oracle-b")),
            ..ProjectionCommit::default()
        }],
    );
    let target_oracle = PersistTarget::new(&db_oracle, PersistMedium::Mem);
    persist_roots_batched(target_oracle, &store_oracle, TEST_DBNUM, &[root_b], None)
        .await
        .expect("seed oracle root_b");
    recompute_dbnum_room_edges(
        target_oracle,
        &store_oracle,
        TEST_DBNUM,
        &calc,
        None,
        RootScope::All,
    )
    .await
    .expect("oracle full recompute");

    assert_eq!(
        dump_room_relate_triples(&db).await,
        dump_room_relate_triples(&db_oracle).await,
        "空投影回收后剩余房间边必须与仅含存活兄弟根的全量重算结果逐边相等"
    );
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::from([(
            "pe:24383_8202".to_string(),
            "pe:24383_8521".to_string(),
            "R102".to_string(),
        )])
    );
}

/// 生产管线端到端 4（ADR-073 D9 缺几何面板保护集）：
/// 纯内存 `MemoryRoomCalculator` 将在册却无几何的面板收进 `missing_panel_refnos()` 保护集；
/// 经 `persist_roots_batched(..., Some(&calc))` 重画移出其他房间的构件时，普通面板旧边正常清理，
/// 而指向受保护面板的存量 `room_relate` 边原样保留、绝不被误抹。
#[tokio::test]
async fn prod_pipeline_missing_panel_protection_preserves_existing_edges_on_batched_persist() {
    let db = isolated_mem_db("prod_room_d9", "missing_panel_guard").await;
    seed_three_room_pe_topology(&db, &[8611]).await;

    let root_a = e3d_refno(8610);
    let elem_a = e3d_refno(8611);
    let all_panels = three_room_panels();
    // R101 有几何，R103 在册但缺几何（进入保护集）。
    let calc_partial =
        build_memory_room_calculator(&all_panels[0..1], &all_panels[2..3], HashMap::new());
    assert_eq!(
        calc_partial.missing_panel_refnos(),
        &[refno_enum(8203)],
        "缺几何的在册面板 24383_8203 必须进入保护集"
    );

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_geom(
                8611,
                &[elem_a, root_a],
                110,
                [[200.0, 200.0, 200.0], [400.0, 400.0, 400.0]],
                DVec3::ZERO,
                "mesh_8611_v1",
            )],
            receipt: Some(receipt(root_a, 110, 1, "d9-init")),
            ..ProjectionCommit::default()
        }],
    );
    persist_roots_batched(
        target,
        &store,
        TEST_DBNUM,
        &[root_a],
        Some(&calc_partial),
    )
    .await
    .expect("seed elem_a in R101");

    // 预置一条指向缺几何保护集面板 24383_8203（R103）的存量边。
    db.query(
        "RELATE pe:⟨24383_8203⟩->room_relate:⟨24383_8203_24383_8611⟩->pe:⟨24383_8611⟩ \
         SET room_num = 'R103', inside_count = 8, center_dist = 15.0;",
    )
    .await
    .expect("seed protected panel edge")
    .check()
    .expect("check protected panel edge sql");
    assert_eq!(dump_room_relate_triples(&db).await.len(), 2);

    // 将 elem_a 移出 R101（移至房外 x ∈ [9200, 9400]）并走生产 persist_roots_batched(..., Some(&calc_partial))。
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_geom(
                8611,
                &[elem_a, root_a],
                111,
                [[9200.0, 200.0, 200.0], [9400.0, 400.0, 400.0]],
                DVec3::new(9000.0, 0.0, 0.0),
                "mesh_8611_v2",
            )],
            receipt: Some(receipt(root_a, 111, 1, "d9-outside")),
            ..ProjectionCommit::default()
        }],
    );
    let moved = persist_roots_batched(
        target,
        &store,
        TEST_DBNUM,
        &[root_a],
        Some(&calc_partial),
    )
    .await
    .expect("persist elem_a moved outside R101");
    assert!(moved.failed.is_empty(), "{:?}", moved.failed);
    assert_eq!(moved.room_edges, 0);

    // R101 的旧边必须清零，而保护集面板 R103 的存量边必须原样保留。
    assert_eq!(
        dump_room_relate_triples(&db).await,
        BTreeSet::from([(
            "pe:24383_8203".to_string(),
            "pe:24383_8611".to_string(),
            "R103".to_string(),
        )]),
        "移出 R101 后普通面板旧边应清零，而缺几何保护集面板 R103 的存量边必须保留"
    );
}

/// 生产管线端到端 4：面板位移 + 整间房退册走 `RootScope::Targeted`（带面板级清理/拓扑语句），
/// 验证 `room_relate` 与 `room_panel_relate` 最终状态与清洁库 `RootScope::All` 全量重建逐边一致。
#[tokio::test]
async fn prod_pipeline_anchor_sync_and_targeted_room_recompute_match_full_rebuild_after_panel_move_and_room_removal()
{
    let db_incr = isolated_mem_db("prod_room_move_remove", "incr").await;
    let db_full = isolated_mem_db("prod_room_move_remove", "full").await;
    seed_three_room_pe_topology(&db_incr, &[8711, 8721, 8731]).await;
    seed_three_room_pe_topology(&db_full, &[8711, 8721, 8731]).await;

    let root_a = e3d_refno(8710);
    let root_b = e3d_refno(8720);
    let root_c = e3d_refno(8730);

    let panels_v1 = three_room_panels();
    let calc_v1 = build_memory_room_calculator(&panels_v1, &[], HashMap::new());
    let build_store = || {
        let store = ModelMemoryStore::default();
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8711,
                        &[e3d_refno(8711), root_a],
                        120,
                        [[200.0, 200.0, 200.0], [400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8711",
                    )],
                    receipt: Some(receipt(root_a, 120, 1, "rm-a")),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8721,
                        &[e3d_refno(8721), root_b],
                        120,
                        [[1200.0, 200.0, 200.0], [1400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8721",
                    )],
                    receipt: Some(receipt(root_b, 120, 1, "rm-b")),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    upserts: vec![baked_geom(
                        8731,
                        &[e3d_refno(8731), root_c],
                        120,
                        [[3200.0, 200.0, 200.0], [3400.0, 400.0, 400.0]],
                        DVec3::ZERO,
                        "mesh_8731",
                    )],
                    receipt: Some(receipt(root_c, 120, 1, "rm-c")),
                    ..ProjectionCommit::default()
                },
            ],
        );
        store
    };

    let store_incr = build_store();
    let store_full = build_store();
    let target_incr = PersistTarget::new(&db_incr, PersistMedium::Mem);
    let target_full = PersistTarget::new(&db_full, PersistMedium::Mem);

    persist_roots_batched(
        target_incr,
        &store_incr,
        TEST_DBNUM,
        &[root_a, root_b, root_c],
        Some(&calc_v1),
    )
    .await
    .expect("seed v1");
    // 预置 v1 面板拓扑边：v2 仅保留 R101/R103，退册 R102。
    db_incr
        .query(
            "RELATE pe:⟨24383_8101⟩->room_panel_relate:⟨24383_8101_24383_8201⟩->pe:⟨24383_8201⟩ SET room_num = 'R101';
             RELATE pe:⟨24383_8102⟩->room_panel_relate:⟨24383_8102_24383_8202⟩->pe:⟨24383_8202⟩ SET room_num = 'R102';
             RELATE pe:⟨24383_8103⟩->room_panel_relate:⟨24383_8103_24383_8203⟩->pe:⟨24383_8203⟩ SET room_num = 'R103';",
        )
        .await
        .expect("seed panel relate v1")
        .check()
        .expect("seed panel relate v1 sql");

    // v2：R101 从 [0, 1000] 移到 [3000, 4000]（覆盖 root_c、离开 root_a），R102 退册（离开 root_b）。
    let mut panels_v2 = vec![panels_v1[0].clone(), panels_v1[2].clone()];
    panels_v2[0].aabb = Aabb::new(
        Point::new(3000.0, 0.0, 0.0),
        Point::new(4000.0, 1000.0, 1000.0),
    );
    let calc_v2 = build_memory_room_calculator(&panels_v2, &[], HashMap::new());

    let panel_cleanup_sql = "\
        DELETE pe:⟨24383_8202⟩<-room_relate;\n\
        DELETE pe:⟨24383_8202⟩->room_relate;\n\
        DELETE pe:⟨24383_8202⟩<-room_panel_relate;\n\
        DELETE pe:⟨24383_8202⟩->room_panel_relate;\n";
    let targeted = recompute_dbnum_room_edges(
        target_incr,
        &store_incr,
        TEST_DBNUM,
        &calc_v2,
        None,
        RootScope::Targeted {
            roots: &[root_a, root_b, root_c],
            panel_statements: panel_cleanup_sql,
        },
    )
    .await
    .expect("targeted recompute v2");
    assert!(targeted.failed.is_empty(), "{targeted:?}");

    persist_roots_batched(
        target_full,
        &store_full,
        TEST_DBNUM,
        &[root_a, root_b, root_c],
        Some(&calc_v2),
    )
    .await
    .expect("seed full v2");
    db_full
        .query(
            "RELATE pe:⟨24383_8101⟩->room_panel_relate:⟨24383_8101_24383_8201⟩->pe:⟨24383_8201⟩ SET room_num = 'R101';
             RELATE pe:⟨24383_8103⟩->room_panel_relate:⟨24383_8103_24383_8203⟩->pe:⟨24383_8203⟩ SET room_num = 'R103';",
        )
        .await
        .expect("seed full panel relate v2")
        .check()
        .expect("seed full panel relate v2 sql");
    let full = recompute_dbnum_room_edges(
        target_full,
        &store_full,
        TEST_DBNUM,
        &calc_v2,
        None,
        RootScope::All,
    )
    .await
    .expect("full recompute v2");
    assert!(full.failed.is_empty(), "{full:?}");

    assert_eq!(
        dump_room_relate_triples(&db_incr).await,
        dump_room_relate_triples(&db_full).await
    );
    assert_eq!(
        dump_room_panel_triples(&db_incr).await,
        dump_room_panel_triples(&db_full).await
    );
    assert_eq!(
        dump_room_relate_triples(&db_incr).await,
        BTreeSet::from([(
            "pe:24383_8201".to_string(),
            "pe:24383_8731".to_string(),
            "R101".to_string(),
        )])
    );
}
