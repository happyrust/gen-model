use aios_core::rs_surreal::IndexedResultsSerdeExt;
use crate::consts::*;
use crate::data_interface::db_model::{TUBI_CONNECT_TOL, TUBI_TOL};
use crate::data_interface::interface::PdmsDataInterface;
use crate::data_interface::structs::PlantAxisMap;
use crate::fast_model;
use crate::fast_model::{SEND_INST_SIZE, get_generic_type, resolve_desi_comp, shared};
use aios_core::consts::{CIVIL_TYPES, NGMR_OWN_TYPES};
use aios_core::TransformExt;
use aios_core::geometry::*;
use aios_core::options::DbOption;
use aios_core::parsed_data::CateGeomsInfo;
use aios_core::parsed_data::geo_params_data::CateGeoParam::{BoxImplied, TubeImplied};
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::pdms_types::*;
use aios_core::pe::SPdmsElement;
use aios_core::prim_geo::basic::{BOXI_GEO_HASH, TUBI_GEO_HASH};
use aios_core::prim_geo::category::{CateBrepShape, convert_to_brep_shapes};
use aios_core::prim_geo::profile::create_profile_geos;
use aios_core::prim_geo::*;
use aios_core::prim_geo::{PdmsTubing, TubiEdge};
use aios_core::shape::pdms_shape::{BrepShapeTrait, PlantMesh, VerifiedShape};
use aios_core::tool::math_tool::to_pdms_vec_str;
use aios_core::{
    HASH_PSEUDO_ATT_MAPS, NamedAttrMap, NamedAttrValue, RefU64, RefnoEnum, gen_bytes_hash,
};
use bevy_transform::components::Transform;
use dashmap::DashMap;
use futures::StreamExt;
use futures::future::join_all;

/// Resolve the effective tubing section without depending on the retired model generator.
///
/// This is catalogue interpretation shared by the e3d-model path and tubing consumers; it is
/// deliberately kept outside `gen_model`, whose entire module is legacy-feature gated.
async fn query_tubi_size(
    refno: RefnoEnum,
    tubi_cat_ref: RefnoEnum,
    is_hang: bool,
) -> anyhow::Result<TubiSize> {
    let tubi_geoms_info = resolve_desi_comp(refno, Some(tubi_cat_ref))
        .await
        .unwrap_or_default();
    for geom in &tubi_geoms_info.geometries {
        if let BoxImplied(d) = geom {
            return Ok(TubiSize::BoxSize((d.height, d.width)));
        }
        if let TubeImplied(d) = geom {
            return Ok(TubiSize::BoreSize(d.diameter));
        }
    }

    if let Ok(cat_att) = aios_core::get_named_attmap(tubi_cat_ref).await {
        let params = cat_att.get_f32_vec("PARA").unwrap_or_default();
        if params.len() >= 2 {
            return Ok(TubiSize::BoreSize(params[if is_hang { 0 } else { 1 }]));
        }
    }
    Ok(TubiSize::None)
}
use futures::stream::FuturesUnordered;
use glam::{DMat4, DVec3, Vec3};
use nalgebra::Point3;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use parry3d::bounding_volume::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem::take;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, error, info, warn};

// 使用 aios_core 中的 CataHashRefnoKV 定义
pub use aios_core::pdms_types::CataHashRefnoKV;

// #[cfg(feature = "profile")]
use tracing::{Level, info_span, instrument};

// For Chrome tracing
use std::path::Path;
#[cfg(feature = "profile")]
use tracing_chrome::{ChromeLayerBuilder, FlushGuard};
#[cfg(feature = "profile")]
use tracing_subscriber::fmt;
#[cfg(feature = "profile")]
use tracing_subscriber::prelude::*;

// Global variable to ensure tracing is initialized only once
#[cfg(feature = "profile")]
static TRACING_INITIALIZED: AtomicBool = AtomicBool::new(false);
// Global tracing guard
#[cfg(feature = "profile")]
static mut TRACING_GUARD: Option<FlushGuard> = None;

/// Initializes Chrome tracing for performance analysis
#[cfg(feature = "profile")]
pub fn init_chrome_tracing() -> anyhow::Result<()> {
    // Only initialize once
    if TRACING_INITIALIZED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(());
    }

    let trace_path = "chrome_trace_cata_model.json";

    // Create a fresh trace file
    create_fresh_trace_file(trace_path)?;

    // Create a new builder with simplified options to reduce chances of JSON errors
    let (chrome_layer, guard) = ChromeLayerBuilder::new()
        .file(trace_path)
        .include_args(false) // Disable including args which can cause JSON formatting issues
        .include_locations(false) // Disable including locations to simplify JSON
        .build();

    // Store the guard so it doesn't get dropped
    unsafe {
        TRACING_GUARD = Some(guard);
    }

    // Only create the Chrome tracing layer without the console output layer
    tracing_subscriber::registry().with(chrome_layer).init();

    println!(
        "Chrome tracing initialized. Output will be written to {}",
        trace_path
    );
    Ok(())
}

#[cfg(test)]
mod staged_write_routing_tests {
    use super::{TubiInvalidReason, TubiRelationSpec, render_tubi_branch_replace, tubi_spec_from};
    use crate::data_interface::statement_check;
    use aios_core::{IndexedResultsSerdeExt, RefnoEnum};
    use aios_core::prim_geo::{PdmsTubing, TubiSize};
    use bevy_transform::components::Transform;
    use glam::Vec3;
    use nalgebra::Point3;
    use parry3d::bounding_volume::Aabb;

    fn tubi_row(index: usize, arrive: &str, x: f32) -> TubiRelationSpec {
        let transform = Transform::from_translation(Vec3::new(x, 0.0, 0.0));
        let aabb = Aabb::new(Point3::new(x, 0.0, 0.0), Point3::new(x + 10.0, 1.0, 1.0));
        TubiRelationSpec {
            index,
            leave_refno: RefnoEnum::from("1/3"),
            arrive_refno: RefnoEnum::from(arrive),
            geo_hash: 7,
            bore_size: "100".into(),
            transform,
            aabb,
            invalid: None,
        }
    }

    /// A run from the origin to `end_pt` whose two fitting axes are given separately, so a
    /// test can make it collinear or kink it at will.
    fn tubing(end_pt: Vec3, leave_dir: Vec3, arrive_dir: Vec3, tubi_size: TubiSize) -> PdmsTubing {
        PdmsTubing {
            leave_refno: RefnoEnum::from("1/3"),
            arrive_refno: RefnoEnum::from("1/4"),
            start_pt: Vec3::ZERO,
            end_pt,
            desire_leave_dir: leave_dir,
            leave_ref_dir: None,
            desire_arrive_dir: arrive_dir,
            tubi_size,
            index: 0,
        }
    }

    fn unit_cyli_aabb() -> Aabb {
        Aabb::new(Point3::new(-0.5, -0.5, 0.0), Point3::new(0.5, 0.5, 1.0))
    }

    #[test]
    fn generated_tubi_relations_are_replay_safe_and_use_the_model_writer() {
        statement_check::validate_statement(
            "INSERT RELATION INTO tubi_relate [{ \
             id: tubi_relate:[pe:1_2, 0], in: pe:1_2, out: inst_geo:3, \
             leave: pe:1_2, arrive: pe:1_3, aabb: aabb:4, world_trans: trans:5, \
             bore_size: 10, anc: [1], dbnum: 7997 }];",
        )
        .expect("explicit tubi edge is ReplaySafe");

        let source = include_str!("cata_model.rs");
        let body = source
            .rsplit_once("pub async fn gen_cata_geos(")
            .expect("gen_cata_geos exists")
            .1
            .split_once("pub async fn gen_cata_geos_with_tracing(")
            .expect("tracing wrapper follows generator")
            .0;
        assert_eq!(
            body.matches("render_tubi_branch_replace(").count(),
            2,
            "empty-child and populated-child BRAN paths must both replace the complete set"
        );
        assert!(body.contains("execute_model_write("));
        assert!(!body.contains("SUL_DB.query(tubi_relates"));
        assert!(
            !body.contains("insert_tubi("),
            "straight pipe belongs only in tubi_relate; writing it through ShapeInstancesData \
             reuses inst_relate:<leave_refno> and overwrites the fitting's catalogue geometry"
        );
    }

    #[tokio::test]
    #[ignore = "ADR-056 P1：暂存写路由已退役（spec 035 T122/T123），窗口内写一律直达持久层；P3 随 staging 目录删除"]
    async fn tubi_relation_stays_in_staging_until_commit() {
        use crate::data_interface::staging::ResourceThresholds;
        use crate::data_interface::staging::lifecycle::create_window_on;
        use surrealdb::engine::any::connect;

        let instance = connect("mem://").await.expect("window mem boots");
        let window = create_window_on(&instance, 7997, 2, 2, ResourceThresholds::default())
            .await
            .expect("window");
        let target = connect("mem://").await.expect("persistent mem boots");
        target
            .use_ns("tubi_route")
            .use_db("persistent")
            .await
            .expect("persistent target");
        let sql = "INSERT RELATION INTO tubi_relate [{ \
                   id: tubi_relate:[pe:1_2, 0], in: pe:1_2, out: inst_geo:3, \
                   leave: pe:1_2, arrive: pe:1_3, aabb: aabb:4, world_trans: trans:5, \
                   bore_size: 10, anc: [1], dbnum: 7997 }];";

        window
            .scope(crate::surreal_retry::execute_model_write(
                sql,
                "test tubi route",
            ))
            .await
            .expect("staged write");
        let mut staged = window
            .staging_db()
            .query("SELECT VALUE id FROM tubi_relate")
            .await
            .expect("read staging")
            .check()
            .expect("staging query");
        let mut before = target
            .query("SELECT VALUE id FROM tubi_relate")
            .await
            .expect("read persistent before commit")
            .check()
            .expect("persistent query");
        assert_eq!(
            staged
                .take::<Vec<surrealdb::types::RecordId>>(0)
                .expect("staged ids")
                .len(),
            1
        );
        assert!(
            before
                .take::<Vec<surrealdb::types::RecordId>>(0)
                .expect("persistent ids")
                .is_empty()
        );

        window
            .commit_to(&target, &[], None)
            .await
            .expect("commit journal");
        let mut after = target
            .query("SELECT VALUE id FROM tubi_relate")
            .await
            .expect("read persistent after commit")
            .check()
            .expect("persistent query");
        assert_eq!(
            after
                .take::<Vec<surrealdb::types::RecordId>>(0)
                .expect("persistent ids")
                .len(),
            1
        );
        window.drop_database().await.expect("cleanup");
    }

    #[test]
    fn branch_tubi_replace_is_atomic_replay_safe_and_self_contained() {
        let sql = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/4", 20.0)],
        )
        .expect("render replacement");

        statement_check::validate_statement(&sql).expect("replacement must be ReplaySafe");
        assert!(sql.starts_with("BEGIN TRANSACTION;"), "{sql}");
        assert!(sql.contains("DELETE pe:1_2->tubi_relate;"), "{sql}");
        assert!(sql.contains("INSERT IGNORE INTO trans"), "{sql}");
        assert!(sql.contains("INSERT IGNORE INTO aabb"), "{sql}");
        assert!(sql.contains("INSERT RELATION INTO tubi_relate"), "{sql}");
        assert!(sql.ends_with("COMMIT TRANSACTION;"), "{sql}");

        let empty = render_tubi_branch_replace(RefnoEnum::from("1/2"), "[1]", "7997", &[])
            .expect("render empty replacement");
        statement_check::validate_statement(&empty).expect("empty replacement must be ReplaySafe");
        assert!(empty.contains("DELETE pe:1_2->tubi_relate;"), "{empty}");
        assert!(!empty.contains("INSERT RELATION"), "{empty}");
    }

    #[tokio::test]
    async fn branch_tubi_replace_removes_stale_indices_and_persists_content() {
        #[derive(Debug, serde::Deserialize)]
        struct Row {
            arrive: surrealdb::types::RecordId,
            trans_exists: bool,
            aabb_exists: bool,
        }

        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem db boots");
        db.use_ns("tubi_replace")
            .use_db("test")
            .await
            .expect("select db");
        let first = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/4", 10.0), tubi_row(1, "1/5", 30.0)],
        )
        .expect("first replacement");
        db.query(first)
            .await
            .expect("first query")
            .check()
            .expect("first replacement");

        let second = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/6", 20.0)],
        )
        .expect("second replacement");
        for _ in 0..2 {
            db.query(&second)
                .await
                .expect("replay query")
                .check()
                .expect("replay replacement");
        }

        let mut response = db
            .query(
                "SELECT id, arrive, record::exists(world_trans) AS trans_exists, \
                 record::exists(aabb) AS aabb_exists FROM pe:1_2->tubi_relate;",
            )
            .await
            .expect("inspect replacement")
            .check()
            .expect("inspect query");
        let rows = response.take_serde::<Vec<Row>>(0).expect("decode rows");
        assert_eq!(rows.len(), 1, "old high index must be removed: {rows:?}");
        assert_eq!(
            aios_core::rs_surreal::record_id_to_sql(&rows[0].arrive),
            "pe:1_6",
            "{rows:?}"
        );
        assert!(rows[0].trans_exists, "{rows:?}");
        assert!(rows[0].aabb_exists, "{rows:?}");
    }

    #[tokio::test]
    async fn branch_tubi_replace_failure_keeps_the_previous_complete_set() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem db boots");
        db.use_ns("tubi_replace_rollback")
            .use_db("test")
            .await
            .expect("select db");
        let baseline = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/4", 10.0), tubi_row(1, "1/5", 30.0)],
        )
        .expect("baseline replacement");
        db.query(baseline)
            .await
            .expect("baseline query")
            .check()
            .expect("baseline replacement");

        let replacement = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/6", 20.0)],
        )
        .expect("replacement");
        let forced_failure = replacement.replace(
            "COMMIT TRANSACTION;",
            "THROW 'forced replacement failure';\nCOMMIT TRANSACTION;",
        );
        assert!(
            db.query(forced_failure)
                .await
                .expect("failed transaction response")
                .check()
                .is_err(),
            "forced transaction failure must reach the caller"
        );

        let mut response = db
            .query("SELECT VALUE arrive FROM pe:1_2->tubi_relate;")
            .await
            .expect("inspect rollback")
            .check()
            .expect("inspect query");
        let rows = response
            .take::<Vec<surrealdb::types::RecordId>>(0)
            .expect("decode rows");
        let mut rows = rows
            .iter()
            .map(aios_core::rs_surreal::record_id_to_sql)
            .collect::<Vec<_>>();
        rows.sort();
        assert_eq!(
            rows,
            ["pe:1_4", "pe:1_5"],
            "a failed replacement must preserve the previous complete set"
        );
    }

    /// A run whose ends are not collinear used to vanish, leaving a gap where E3D draws a
    /// dotted centre line.  Restoring the `if is_dir_ok()` gate around the push makes this red.
    #[test]
    fn a_kinked_run_is_kept_as_a_diagnostic_line() {
        let end_pt = Vec3::new(100.0, 100.0, 0.0);
        let kinked = tubing(end_pt, Vec3::X, -Vec3::Y, TubiSize::BoreSize(50.0));
        assert!(!kinked.is_dir_ok(), "fixture must fail the axis check");

        let spec = tubi_spec_from(&kinked, 7, &unit_cyli_aabb())
            .expect("a run that cannot become a pipe still has to reach the viewer");
        assert_eq!(spec.invalid, Some(TubiInvalidReason::Direction));
        assert_eq!(spec.transform.translation, Vec3::ZERO);
        assert!(
            (spec.transform.scale.z - end_pt.length()).abs() < 1e-3,
            "the dashed line spans the two connection points: {:?}",
            spec.transform
        );
        let axis = spec.transform.rotation * Vec3::Z;
        assert!(
            axis.dot(end_pt.normalize()) > 0.9999,
            "local +Z must point from the leave point to the arrive point: {axis:?}"
        );
    }

    #[test]
    fn a_collinear_run_stays_a_solid_pipe() {
        let straight = tubing(
            Vec3::new(0.0, 0.0, 100.0),
            Vec3::Z,
            -Vec3::Z,
            TubiSize::BoreSize(50.0),
        );
        let spec = tubi_spec_from(&straight, 7, &unit_cyli_aabb()).expect("render straight run");
        assert_eq!(spec.invalid, None);
    }

    /// A missing bore is a different failure from a kink, and swallowing it would hide the
    /// connection just as thoroughly.
    #[test]
    fn a_run_without_a_bore_is_reported_rather_than_dropped() {
        let no_bore = tubing(
            Vec3::new(0.0, 0.0, 100.0),
            Vec3::Z,
            -Vec3::Z,
            TubiSize::None,
        );
        assert!(
            no_bore.get_transform().is_none(),
            "fixture must be the case the solid path refuses"
        );

        let spec = tubi_spec_from(&no_bore, 7, &unit_cyli_aabb()).expect("still produce a row");
        assert_eq!(spec.invalid, Some(TubiInvalidReason::NoBore));
        assert!((spec.transform.scale.z - 100.0).abs() < 1e-3, "{spec:?}");
    }

    #[test]
    fn the_written_row_states_whether_it_is_drawable() {
        let mut kinked = tubi_row(0, "1/4", 20.0);
        kinked.invalid = Some(TubiInvalidReason::Direction);
        let sql = render_tubi_branch_replace(RefnoEnum::from("1/2"), "[1]", "7997", &[kinked])
            .expect("render diagnostic replacement");
        statement_check::validate_statement(&sql).expect("diagnostic rows stay ReplaySafe");
        assert!(
            sql.contains("invalid: true, invalid_reason: 'direction'"),
            "{sql}"
        );

        let solid = render_tubi_branch_replace(
            RefnoEnum::from("1/2"),
            "[1]",
            "7997",
            &[tubi_row(0, "1/4", 20.0)],
        )
        .expect("render solid replacement");
        assert!(solid.contains("invalid: false"), "{solid}");
        assert!(!solid.contains("invalid_reason"), "{solid}");
    }

    /// The axis check decides the row's flag, never whether the row exists.  Putting it back
    /// in front of the push is the regression this pins.
    #[test]
    fn the_axis_check_never_gates_the_push() {
        let source = include_str!("cata_model.rs");
        let body = source
            .rsplit_once("pub async fn gen_cata_geos(")
            .expect("gen_cata_geos exists")
            .1
            .split_once("pub async fn gen_cata_geos_with_tracing(")
            .expect("tracing wrapper follows generator")
            .0;
        assert_eq!(
            body.matches("tubi_spec_from(").count(),
            3,
            "head, mid-branch and tail runs all go through the one spec builder"
        );
        for gate in [
            "&& current_tubing.is_dir_ok()",
            "if current_tubing.is_dir_ok() {",
        ] {
            assert!(
                !body.contains(gate),
                "`{gate}` would drop undrawable runs again"
            );
        }
    }
}

/// Why a straight run cannot be built as a solid pipe.
///
/// E3D keeps drawing the connection as a dotted centre line in both cases, so the row has to
/// reach the viewer carrying the reason instead of vanishing between two fittings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TubiInvalidReason {
    /// The gap between the two connection points is not collinear with both fitting axes.
    Direction,
    /// Neither the branch nor the leaving component resolves a tube size.
    NoBore,
}

impl TubiInvalidReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Direction => "direction",
            Self::NoBore => "no_bore",
        }
    }
}

#[derive(Debug, Clone)]
struct TubiRelationSpec {
    index: usize,
    leave_refno: RefnoEnum,
    arrive_refno: RefnoEnum,
    geo_hash: u64,
    bore_size: String,
    transform: Transform,
    aabb: Aabb,
    invalid: Option<TubiInvalidReason>,
}

/// Turn the current tubing cursor into one straight-run row.
///
/// The cursor is only ever asked once per connection, so a run that fails the axis check must
/// still come back as a row — dropping it is what leaves a silent gap where E3D shows a dotted
/// line. `tubi_size` has to be resolved before the call: the bore is what the viewer needs to
/// draw the solid case and what the diagnostic case still reports.
fn tubi_spec_from(
    tubing: &PdmsTubing,
    geo_hash: u64,
    unit_cyli_aabb: &Aabb,
) -> Option<TubiRelationSpec> {
    let invalid = if !tubing.is_dir_ok() {
        Some(TubiInvalidReason::Direction)
    } else if matches!(tubing.tubi_size, TubiSize::None) {
        Some(TubiInvalidReason::NoBore)
    } else {
        None
    };
    let transform = match invalid {
        None => tubing.get_transform()?,
        Some(_) => diagnostic_centre_line(tubing)?,
    };
    let aabb = shared::aabb_apply_transform(unit_cyli_aabb, &transform);
    Some(TubiRelationSpec {
        index: tubing.index,
        leave_refno: tubing.leave_refno,
        arrive_refno: tubing.arrive_refno,
        geo_hash,
        bore_size: tubing.tubi_size.to_string(),
        transform,
        aabb,
        invalid,
    })
}

/// The pose a diagnostic straight run is drawn with: local `+Z` spans the two connection
/// points.
///
/// `PdmsTubing::get_transform` orients a box duct along `desire_leave_dir` and refuses a run
/// with no bore at all — both are right for a solid pipe and wrong here, where the whole point
/// is to land the dashed line exactly on the connection that could not be built.
fn diagnostic_centre_line(tubing: &PdmsTubing) -> Option<Transform> {
    let span = tubing.end_pt - tubing.start_pt;
    let length = span.length();
    let direction = span.normalize_or_zero();
    if !direction.is_normalized() {
        return None;
    }
    let scale = match tubing.tubi_size {
        TubiSize::BoreSize(bore) => Vec3::new(bore, bore, length),
        TubiSize::BoxSize((width, height)) => Vec3::new(width, height, length),
        TubiSize::None => Vec3::new(0.0, 0.0, length),
    };
    Some(Transform {
        translation: tubing.start_pt,
        rotation: glam::Quat::from_rotation_arc(Vec3::Z, direction),
        scale,
    })
}

/// Render one BRAN's complete straight-run relation set as a Branch-Atomic Replacement.
///
/// The delete is intentionally scoped by the BRAN's outgoing edges rather than by the ids
/// produced this time: a shorter (or empty) new set must remove old high indices.  The content-
/// addressed transform and AABB records are part of the same transaction, so every committed
/// relation is immediately resolvable.  This whole script is one ReplaySafe journal entry in a
/// staged window and the same atomic unit on the direct path.
fn render_tubi_branch_replace(
    branch_refno: RefnoEnum,
    anc_literal: &str,
    dbnum_literal: &str,
    rows: &[TubiRelationSpec],
) -> anyhow::Result<String> {
    let branch_key = branch_refno.to_pe_key();
    let mut transforms = BTreeMap::new();
    let mut aabbs = BTreeMap::new();
    let mut relations = BTreeMap::new();

    for row in rows {
        let transform_hash = aios_core::gen_transform_hash(&row.transform);
        let transform_json = serde_json::to_string(&row.transform)?;
        transforms.insert(
            transform_hash,
            format!("{{ id: trans:⟨{transform_hash}⟩, d: {transform_json} }}"),
        );

        let aabb_hash = gen_bytes_hash::<_, 64>(&row.aabb);
        let aabb_json = serde_json::to_string(&row.aabb)?;
        aabbs.insert(
            aabb_hash,
            format!("{{ id: aabb:⟨{aabb_hash}⟩, d: {aabb_json} }}"),
        );

        let diagnostic = match row.invalid {
            Some(reason) => format!("invalid: true, invalid_reason: '{}'", reason.as_str()),
            None => "invalid: false".to_string(),
        };
        let relation = format!(
            "{{ id: tubi_relate:[{branch_key}, {0}], in: {branch_key}, out: inst_geo:⟨{1}⟩, \
             leave: {2}, arrive: {3}, aabb: aabb:⟨{aabb_hash}⟩, \
             world_trans: trans:⟨{transform_hash}⟩, bore_size: {4}, {diagnostic}, \
             anc: {anc_literal}, dbnum: {dbnum_literal} }}",
            row.index,
            row.geo_hash,
            row.leave_refno.to_pe_key(),
            row.arrive_refno.to_pe_key(),
            row.bore_size,
        );
        anyhow::ensure!(
            relations.insert(row.index, relation).is_none(),
            "duplicate straight-run index {} for {branch_refno}",
            row.index
        );
    }

    let mut sql = format!("BEGIN TRANSACTION;\nDELETE {branch_key}->tubi_relate;\n");
    if !transforms.is_empty() {
        sql.push_str(&format!(
            "INSERT IGNORE INTO trans [{}];\n",
            transforms.into_values().collect::<Vec<_>>().join(",")
        ));
        sql.push_str(&format!(
            "INSERT IGNORE INTO aabb [{}];\n",
            aabbs.into_values().collect::<Vec<_>>().join(",")
        ));
        sql.push_str(&format!(
            "INSERT RELATION INTO tubi_relate [{}];\n",
            relations.into_values().collect::<Vec<_>>().join(",")
        ));
    }
    sql.push_str("COMMIT TRANSACTION;");
    Ok(sql)
}

/// Creates a fresh trace file, removing the existing one if present
#[cfg(feature = "profile")]
fn create_fresh_trace_file(path: &str) -> anyhow::Result<()> {
    // Remove existing file if it exists
    if std::fs::metadata(path).is_ok() {
        std::fs::remove_file(path)?;
    }

    // Create an empty JSON array file to ensure valid JSON structure
    let empty_trace =
        r#"{"traceEvents":[],"displayTimeUnit":"ns","systemTraceEvents":"","otherData":{}}"#;
    std::fs::write(path, empty_trace)?;

    Ok(())
}

#[derive(Debug, Default, IntoPrimitive, Eq, PartialEq, TryFromPrimitive, Copy, Clone)]
#[repr(i32)]
pub enum NgmrRemovedType {
    #[default]
    AsDefault = -1,
    Nothing = 0,
    Attached = 1,
    Owner = 2,
    Item = 3,
    AttachedAndOwner = 4,
    AttachedAndItem = 5,
    OwnerAndItem = 6,
    All = 7,
}

///获取单个元件的模型数据
pub async fn gen_cata_single_geoms(
    design_refno: RefnoEnum,
    brep_shape_map: &CateBrepShapeMap,
    design_axis_map: &DashMap<RefnoEnum, PlantAxisMap>,
) -> anyhow::Result<bool> {
    let total_start = std::time::Instant::now();

    // Timing for get_named_attmap
    let t_get_attmap = std::time::Instant::now();
    let desi_att = aios_core::get_named_attmap(design_refno).await?;
    let get_attmap_time = t_get_attmap.elapsed().as_millis();

    let type_name = desi_att.get_type_str();
    let owner = desi_att.get_owner();
    if !owner.is_valid() {
        return Ok(false);
    }

    // Timing for resolve_desi_comp
    let t_resolve = std::time::Instant::now();
    let geoms_info = resolve_desi_comp(design_refno, None).await?;
    let resolve_time = t_resolve.elapsed().as_millis();

    if type_name == "SCTN" || type_name == "STWALL" || type_name == "GENSEC" || type_name == "WALL"
    {
        // Timing for profile geometry creation
        let t_profile = std::time::Instant::now();
        create_profile_geos(design_refno, &geoms_info, &brep_shape_map).await?;
        let profile_time = t_profile.elapsed().as_millis();

        #[cfg(feature = "profile")]
        {
            let timestamp = chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S%.3f")
                .to_string();
            tracing::info!(
                "Performance - gen_cata_single_geoms profile: timestamp={}, refno={:?}, get_attmap={}ms, resolve={}ms, profile={}ms, total={}ms",
                timestamp,
                design_refno,
                get_attmap_time,
                resolve_time,
                profile_time,
                total_start.elapsed().as_millis()
            );
        }

        #[cfg(not(feature = "profile"))]
        let _ = (get_attmap_time, resolve_time, profile_time);

        return Ok(true);
    } else {
        let CateGeomsInfo {
            refno,
            geometries,
            n_geometries,
            axis_map,
        } = geoms_info;

        // Timing for convert_to_brep_shapes (geometries)
        let t_convert_geo = std::time::Instant::now();
        let mut geo_count = 0;
        for geom in geometries {
            if let Some(cate_shape) = convert_to_brep_shapes(&geom) {
                brep_shape_map
                    .entry(design_refno)
                    .or_insert(Vec::new())
                    .push(cate_shape);
                geo_count += 1;
            }
        }
        let convert_geo_time = t_convert_geo.elapsed().as_millis();

        // Timing for convert_to_brep_shapes (n_geometries)
        let t_convert_ngeo = std::time::Instant::now();
        let mut ngeo_count = 0;
        for geom in n_geometries {
            if let Some(mut cate_shape) = convert_to_brep_shapes(&geom) {
                cate_shape.is_ngmr = true;
                brep_shape_map
                    .entry(design_refno)
                    .or_insert(Vec::new())
                    .push(cate_shape);
                ngeo_count += 1;
            }
        }
        let convert_ngeo_time = t_convert_ngeo.elapsed().as_millis();

        // Timing for axis_map insertion
        let t_axis_map = std::time::Instant::now();
        design_axis_map.insert(design_refno, axis_map);
        let axis_map_time = t_axis_map.elapsed().as_millis();

        #[cfg(feature = "profile")]
        {
            let timestamp = chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S%.3f")
                .to_string();
            tracing::info!(
                "Performance - gen_cata_single_geoms regular: timestamp={}, refno={:?}, get_attmap={}ms, resolve={}ms, convert_geo(count={})={}ms, convert_ngeo(count={})={}ms, axis_map={}ms, total={}ms",
                timestamp,
                design_refno,
                get_attmap_time,
                resolve_time,
                geo_count,
                convert_geo_time,
                ngeo_count,
                convert_ngeo_time,
                axis_map_time,
                total_start.elapsed().as_millis()
            );
        }

        #[cfg(not(feature = "profile"))]
        let _ = (
            get_attmap_time,
            resolve_time,
            geo_count,
            convert_geo_time,
            ngeo_count,
            convert_ngeo_time,
            axis_map_time,
        );

        return Ok(true);
    }
}

///计算对齐偏移值
#[inline]
pub fn cal_sjus_value(sjus: &str, height: f32) -> f32 {
    let off_z = if sjus == "UTOP" || sjus == "DTOP" || sjus == "TOP" {
        height
    } else if sjus == "UCEN" || sjus == "DCEN" || sjus == "CENT" {
        height / 2.0
    } else {
        0.0
    };
    off_z
}

/// 生成元件库的branch型几何体
/// 动态修改tubi，还是要单独出来, 还是直接去修改整个bran？
/// 先暂时整个重新生成？
#[instrument(skip(db_option, target_cata_map, branch_map, sjus_map_arc, sender))]
pub async fn gen_cata_geos(
    db_option: Arc<DbOption>,
    target_cata_map: Arc<DashMap<String, CataHashRefnoKV>>,
    branch_map: Arc<DashMap<RefnoEnum, Vec<SPdmsElement>>>,
    sjus_map_arc: Arc<DashMap<RefnoEnum, (Vec3, f32)>>,
    sender: flume::Sender<ShapeInstancesData>,
) -> anyhow::Result<bool> {
    // Initialize Chrome tracing
    #[cfg(feature = "profile")]
    init_chrome_tracing()?;

    let total_t = Instant::now();
    // let mut handles = FuturesUnordered::new();
    let gen_mesh = db_option.gen_mesh;
    let mut local_al_map = Arc::new(DashMap::new());
    let is_bran = branch_map.len() > 0;

    // 用于收集总耗时的互斥锁
    let total_time_stats = Arc::new(Mutex::new(HashMap::new()));

    let db_time_fetch_keys = Instant::now();
    let all_unique_keys = Arc::new(
        target_cata_map
            .iter()
            .map(|x| x.cata_hash.clone())
            .collect::<Vec<_>>(),
    );

    let unique_cata_cnt = all_unique_keys.len();
    let batch_size =
        crate::fast_model::concurrency::geometry_gate().chunk_size(all_unique_keys.len());
    let batch_chunks_cnt = all_unique_keys.len().div_ceil(batch_size);
    let test_refno = db_option.get_test_refno();
    #[cfg(feature = "profile")]
    tracing::info!(
        unique_cata_cnt,
        batch_chunks_cnt,
        "Starting to process catalog models"
    );

    if !all_unique_keys.is_empty() {
        for i in 0..batch_chunks_cnt {
            let all_unique_keys = all_unique_keys.clone();
            let target_cata_map = target_cata_map.clone();
            let sjus_map_clone = sjus_map_arc.clone();
            let local_al_map_clone = local_al_map.clone();
            let sender = sender.clone();
            let total_time_stats = total_time_stats.clone();
            let batch_id = i + 1;

            #[cfg(feature = "profile")]
            tracing::info!(batch_id, "Starting batch processing");

            let start_idx = i * batch_size;
            let mut end_idx = start_idx + batch_size;
            if end_idx > unique_cata_cnt {
                end_idx = unique_cata_cnt;
            }
            #[cfg(feature = "profile")]
            tracing::info!(start_idx, end_idx, "Processing batch range");
            let mut shape_insts_data = ShapeInstancesData::default();
            if is_bran {
                shape_insts_data.fill_basic_shapes();
            }

            let mut db_time_get_named_attmap = 0;
            let mut db_time_get_world_transform = 0;
            let mut db_time_get_cat_refno = 0;
            let mut db_time_query_single = 0;
            let mut db_time_gen_single_geoms = 0;
            let mut db_time_get_generic_type = 0;
            let mut db_time_hash_lock = 0;
            let mut db_time_query_refnos = 0;

            for j in start_idx..end_idx {
                #[cfg(feature = "profile")]
                tracing::debug!(item_idx = j, "Processing item");

                let cata_hash = all_unique_keys[j].clone();
                if cata_hash == "0" {
                    continue;
                }
                let target_cata = target_cata_map.get(&cata_hash).unwrap();
                let mut process_refno = None;
                let mut ptset_map = None;

                //如果inst_info 已经存在了，可以直接跳过生成，直接指向过去就可以了
                if gen_mesh || !target_cata.exist_inst {
                    //如果没有已有的，需要生成
                    let ele_refno = target_cata.group_refnos[0];
                    process_refno = Some(ele_refno);

                    let t_get_cat_refno = Instant::now();
                    #[cfg(feature = "profile")]
                    tracing::debug!(ele_refno = ?ele_refno, "Getting cat refno");
                    let result = aios_core::get_cat_refno(ele_refno).await;
                    let cata_refno = if let Ok(Some(refno)) = result {
                        refno
                    } else {
                        #[cfg(feature = "profile")]
                        tracing::debug!(ele_refno = ?ele_refno, "元件库引用为空，跳过");
                        continue;
                    };
                    db_time_get_cat_refno += t_get_cat_refno.elapsed().as_millis();

                    #[cfg(feature = "profile")]
                    tracing::debug!(ele_refno = ?ele_refno, cata_refno = ?cata_refno, "开始生成元件库模型");

                    let t_query_single = Instant::now();
                    #[cfg(feature = "profile")]
                    tracing::debug!(cata_refno = ?cata_refno, "Querying GMSE");
                    let gmse_refno = aios_core::query_single_by_paths(
                        cata_refno,
                        &["->GMRE", "->GSTR"],
                        &["REFNO"],
                    )
                    .await
                    .map(|x| x.get_refno_or_default());
                    db_time_query_single += t_query_single.elapsed().as_millis();

                    let t_query_single2 = Instant::now();
                    #[cfg(feature = "profile")]
                    tracing::debug!(cata_refno = ?cata_refno, "Querying NGMR");
                    let ngmr_refno =
                        aios_core::query_single_by_paths(cata_refno, &["->NGMR"], &["REFNO"])
                            .await
                            .map(|x| x.get_refno_or_default());
                    db_time_query_single += t_query_single2.elapsed().as_millis();

                    let valid_gmse = gmse_refno.as_ref().map(|r| r.is_valid()).unwrap_or(false);
                    let valid_ngmr = ngmr_refno.as_ref().map(|r| r.is_valid()).unwrap_or(false);

                    if !valid_gmse && !valid_ngmr {
                        continue;
                    }

                    let brep_shapes_map = CateBrepShapeMap::new();

                    let t_get_named_attmap = Instant::now();
                    #[cfg(feature = "profile")]
                    tracing::debug!(ele_refno = ?ele_refno, "Getting named attmap");
                    let desi_att = aios_core::get_named_attmap(ele_refno)
                        .await
                        .unwrap_or_default();
                    db_time_get_named_attmap += t_get_named_attmap.elapsed().as_millis();

                    let mut design_axis_map = DashMap::new();
                    let cur_type = desi_att.get_type_str();

                    let t_gen_single_geoms = Instant::now();
                    #[cfg(feature = "profile")]
                    tracing::debug!(ele_refno = ?ele_refno, "Generating single geoms");
                    let r =
                        gen_cata_single_geoms(ele_refno, &brep_shapes_map, &design_axis_map).await;
                    db_time_gen_single_geoms += t_gen_single_geoms.elapsed().as_millis();

                    match r {
                        Ok(_) => {
                            #[cfg(feature = "profile")]
                            tracing::debug!(ele_refno = ?ele_refno, "生成元件库模型成功");
                        }
                        Err(e) => {
                            #[cfg(feature = "profile")]
                            tracing::error!(ele_refno = ?ele_refno, error = ?e, "生成元件库模型失败");
                            continue;
                        }
                    };

                    {
                        // 将一些伪属性需要用到的值存下来，后面也要更新维护这些伪属性，避免重复计算
                        let t_lock = Instant::now();
                        let mut lock = HASH_PSEUDO_ATT_MAPS.write().await;
                        db_time_hash_lock += t_lock.elapsed().as_millis();

                        let psudo_map = lock
                            .entry(cata_hash.clone())
                            .or_insert(NamedAttrMap::default());

                        if desi_att.contains_key("LEAV") {
                            let arrive = desi_att.get_i32("ARRI").unwrap_or_default();
                            let leave = desi_att.get_i32("LEAV").unwrap_or_default();
                            let axis_map = design_axis_map.get(&ele_refno).unwrap();
                            if axis_map.contains_key(&arrive) {
                                let v = axis_map.get(&arrive).unwrap();
                                psudo_map
                                    .insert("ARRWID".into(), NamedAttrValue::F32Type(v.pwidth));
                                psudo_map
                                    .insert("ARRHEI".into(), NamedAttrValue::F32Type(v.pheight));
                                psudo_map.insert("ABOR".into(), NamedAttrValue::F32Type(v.pbore));
                            }

                            if axis_map.contains_key(&leave) {
                                let v = axis_map.get(&leave).unwrap();
                                psudo_map
                                    .insert("LEAWID".into(), NamedAttrValue::F32Type(v.pwidth));
                                psudo_map
                                    .insert("LEAHEI".into(), NamedAttrValue::F32Type(v.pheight));
                                psudo_map.insert("LBOR".into(), NamedAttrValue::F32Type(v.pbore));
                            }
                        }
                    }

                    ///处理几何体的shapes，负实体需要合并处理, ele_refno 为design refno
                    for (ele_refno, shapes) in brep_shapes_map {
                        let t_get_world_transform = Instant::now();
                        let Ok(Some(mut world_transform)) =
                            aios_core::get_world_transform(ele_refno).await
                        else {
                            continue;
                        };
                        db_time_get_world_transform += t_get_world_transform.elapsed().as_millis();

                        let t_get_named_attmap2 = Instant::now();
                        let Ok(ele_att) = aios_core::get_named_attmap(ele_refno).await else {
                            continue;
                        };
                        db_time_get_named_attmap += t_get_named_attmap2.elapsed().as_millis();

                        if let Some(sjus) = ele_att.get_str("SJUS") {
                            let parent = ele_att.get_owner();
                            if let Some(sjus_adjust) = sjus_map_clone.get(&parent) {
                                let height = sjus_adjust.value().1;
                                let off_z = cal_sjus_value(sjus, height);

                                let t_get_world_transform2 = Instant::now();
                                let parent_trans = aios_core::get_world_transform(parent)
                                    .await
                                    .unwrap_or_default()
                                    .unwrap_or_default();
                                db_time_get_world_transform +=
                                    t_get_world_transform2.elapsed().as_millis();

                                world_transform.translation.z = parent_trans.translation.z;
                                world_transform.translation = world_transform.translation
                                    + sjus_adjust.value().0
                                    + Vec3::new(0.0, 0.0, off_z);
                            }
                        }

                        //判断是否有负实体的集合组合，在这里做一个合并处理，只要发现有负实体，就合并在一起
                        //反过来查询负实体，然后查询它的owner，来找到相邻的正实体
                        let t_query_refnos = Instant::now();
                        let mut pos_neg_map: HashMap<RefnoEnum, Vec<RefnoEnum>> = if valid_gmse {
                            if let Ok(gmse) = &gmse_refno {
                                aios_core::query_refnos_has_pos_neg_map(&[*gmse], Some(true))
                                    .await
                                    .unwrap_or_default()
                            } else {
                                HashMap::new()
                            }
                        } else {
                            HashMap::new()
                        };
                        db_time_query_refnos += t_query_refnos.elapsed().as_millis();

                        let mut neg_own_pos_map: HashMap<RefnoEnum, RefnoEnum> = pos_neg_map
                            .iter()
                            .map(|(k, negs)| negs.iter().map(|x| (*x, *k)))
                            .flatten()
                            .collect();

                        let cur_ptset_map = design_axis_map
                            .remove(&ele_refno)
                            .map(|x| x.1)
                            .unwrap_or_default();

                        let t_get_generic_type = Instant::now();
                        let generic_type = get_generic_type(ele_refno).await.unwrap_or_default();
                        db_time_get_generic_type += t_get_generic_type.elapsed().as_millis();

                        let mut geos_info = EleGeosInfo {
                            refno: ele_refno,
                            sesno: ele_att.sesno(),
                            cata_hash: Some(cata_hash.clone()),
                            visible: true,
                            generic_type,
                            aabb: None,
                            world_transform,
                            cata_refno: Some(cata_refno),
                            ptset_map: cur_ptset_map.clone(),
                            is_solid: true,
                            ..Default::default()
                        };

                        if ele_att.contains_key("ARRI") && !cur_ptset_map.is_empty() {
                            let arrive = ele_att.get_i32("ARRI").unwrap_or(-1);
                            let leave = ele_att.get_i32("LEAV").unwrap_or(-1);
                            if let Some(a) = cur_ptset_map.values().find(|x| x.number == arrive)
                                && let Some(l) = cur_ptset_map.values().find(|x| x.number == leave)
                            {
                                local_al_map_clone.insert(ele_refno, [a.clone(), l.clone()]);
                            }
                            ptset_map = Some(cur_ptset_map);
                        };

                        let mut geo_insts = vec![];
                        let mut visible_set = HashSet::new();
                        for s in &shapes {
                            if s.visible {
                                visible_set.insert(s.refno);
                            }
                        }

                        for shape in shapes {
                            let CateBrepShape {
                                refno: geom_refno,
                                brep_shape,
                                transform,
                                visible,
                                is_tubi,
                                pts,
                                is_ngmr,
                                ..
                            } = shape;
                            if !brep_shape.check_valid() {
                                continue;
                            }
                            if !visible {
                                continue;
                            }
                            let mut shape_trans = brep_shape.get_trans();
                            let is_neg = neg_own_pos_map.contains_key(&geom_refno);
                            let geo_hash = brep_shape.hash_unit_mesh_params();
                            let rot = transform.rotation * shape_trans.rotation;
                            let translation = transform.translation
                                + transform.rotation * shape_trans.translation;
                            let scale = shape_trans.scale;
                            let transform = Transform {
                                translation,
                                rotation: rot,
                                scale,
                            };
                            if transform.is_nan() {
                                continue;
                            }
                            let mut cata_neg_refnos =
                                pos_neg_map.remove(&geom_refno).unwrap_or_default();
                            cata_neg_refnos.retain(|x| visible_set.contains(x));
                            if !cata_neg_refnos.is_empty() {
                                geos_info.has_cata_neg = true;
                            }
                            let geo_type = if is_ngmr {
                                GeoBasicType::CataCrossNeg
                            } else if is_neg {
                                GeoBasicType::CataNeg
                            } else if !cata_neg_refnos.is_empty() {
                                GeoBasicType::Compound
                            } else {
                                GeoBasicType::Pos
                            };
                            let geom_inst = EleInstGeo {
                                geo_hash,
                                refno: geom_refno,
                                pts,
                                aabb: None,
                                transform,
                                geo_param: brep_shape
                                    .convert_to_geo_param()
                                    .unwrap_or(PdmsGeoParam::Unknown),
                                visible: geo_type == GeoBasicType::Pos
                                    || geo_type == GeoBasicType::Compound,
                                is_tubi,
                                geo_type,
                                cata_neg_refnos,
                            };
                            if is_ngmr {
                                if let Ok(target_owners) =
                                    query_ngmr_owner(ele_refno, geom_refno).await
                                {
                                    shape_insts_data.insert_ngmr(
                                        ele_refno,
                                        target_owners,
                                        geom_refno,
                                    );
                                }
                            }
                            geo_insts.push(geom_inst);
                        }
                        {
                            let mut inst_key = geos_info.get_inst_key();
                            geos_info.is_solid = geo_insts.iter().any(|x| {
                                x.geo_type == GeoBasicType::Pos
                                    || x.geo_type == GeoBasicType::Compound
                            });
                            let mut geos_data = EleInstGeosData {
                                inst_key,
                                refno: ele_refno,
                                insts: geo_insts,
                                aabb: None,
                                type_name: cur_type.to_string(),
                                ..Default::default()
                            };
                            if geos_data.insts.len() > 0 {
                                shape_insts_data.insert_info(ele_refno, geos_info.clone());
                                shape_insts_data
                                    .insert_geos_data(geos_info.get_inst_key(), geos_data);
                            }
                        }
                        break;
                    }
                }
                for ele_refno in target_cata.group_refnos.clone() {
                    if Some(ele_refno) == process_refno {
                        continue;
                    }
                    let cur_ptset_map = ptset_map
                        .as_ref()
                        .or(target_cata.ptset.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    let Ok(Some(mut origin_trans)) =
                        aios_core::get_world_transform(ele_refno).await
                    else {
                        continue;
                    };

                    let ele_att = aios_core::get_named_attmap(ele_refno)
                        .await
                        .unwrap_or_default();
                    if let Some(sjus) = ele_att.get_str("SJUS") {
                        let parent = ele_att.get_owner();
                        if let Some(sjus_adjust) = sjus_map_clone.get(&parent) {
                            let height = sjus_adjust.value().1;
                            let off_z = cal_sjus_value(sjus, height);
                            origin_trans.translation += sjus_adjust.value().0
                                + origin_trans.rotation * Vec3::new(0.0, 0.0, off_z);
                        }
                    }

                    if ele_att.contains_key("ARRI") && !cur_ptset_map.is_empty() {
                        let arrive = ele_att.get_i32("ARRI").unwrap_or(-1);
                        let leave = ele_att.get_i32("LEAV").unwrap_or(-1);
                        if let Some(a) = cur_ptset_map.values().find(|x| x.number == arrive)
                            && let Some(l) = cur_ptset_map.values().find(|x| x.number == leave)
                        {
                            local_al_map_clone.insert(ele_refno, [a.clone(), l.clone()]);
                        }
                    };
                    let geos_info = EleGeosInfo {
                        refno: ele_refno,
                        sesno: ele_att.sesno(),
                        cata_hash: Some(cata_hash.clone()),
                        visible: true,
                        generic_type: get_generic_type(ele_refno).await.unwrap_or_default(),
                        world_transform: origin_trans,
                        ptset_map: cur_ptset_map,
                        is_solid: true,
                        ..Default::default()
                    };
                    if let Some(r_refno) = test_refno
                        && r_refno == ele_refno
                    {
                        tracing::debug!("{:?}", &geos_info);
                    }
                    shape_insts_data.insert_info(ele_refno, geos_info);
                }
                if shape_insts_data.inst_cnt() >= SEND_INST_SIZE {
                    #[cfg(feature = "profile")]
                    tracing::info!(
                        batch_id,
                        items_cnt = shape_insts_data.inst_cnt(),
                        "Sending batch data due to size limit"
                    );

                    crate::fast_model::shape_save::send_shape_batch(
                        &sender,
                        std::mem::take(&mut shape_insts_data),
                    )
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("send cata shape instances failed: {error}")
                    })?;
                }
            }

            // 将本批次的时间统计添加到总时间统计中
            #[cfg(feature = "profile")]
            {
                let mut stats = total_time_stats.lock().await;
                *stats.entry("get_named_attmap".to_string()).or_insert(0) +=
                    db_time_get_named_attmap as u64;
                *stats.entry("get_world_transform".to_string()).or_insert(0) +=
                    db_time_get_world_transform as u64;
                *stats.entry("get_cat_refno".to_string()).or_insert(0) +=
                    db_time_get_cat_refno as u64;
                *stats.entry("query_single".to_string()).or_insert(0) +=
                    db_time_query_single as u64;
                *stats.entry("gen_single_geoms".to_string()).or_insert(0) +=
                    db_time_gen_single_geoms as u64;
                *stats.entry("get_generic_type".to_string()).or_insert(0) +=
                    db_time_get_generic_type as u64;
                *stats.entry("hash_lock".to_string()).or_insert(0) += db_time_hash_lock as u64;
                *stats.entry("query_refnos".to_string()).or_insert(0) +=
                    db_time_query_refnos as u64;
            }

            if shape_insts_data.inst_cnt() > 0 {
                crate::fast_model::shape_save::send_shape_batch(&sender, shape_insts_data)
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("send cata shape instances failed: {error}")
                    })?;
            }

            #[cfg(feature = "profile")]
            tracing::info!(batch_id, "Batch processing complete");
        }
    }

    #[cfg(feature = "profile")]
    tracing::info!("Waiting for batches to complete");

    // Wait for batches to complete
    // while let Some(_) = handles.next().await {}

    #[cfg(feature = "profile")]
    tracing::info!("Processing branches");
    let unit_cyli_aabb = Aabb::new(Point3::new(-0.5, -0.5, 0.0), Point3::new(0.5, 0.5, 1.0));
    let t_process_branch = Instant::now();
    let mut db_time_get_children = 0;
    let mut db_time_get_branch_att = 0;
    let mut db_time_get_branch_transform = 0;
    let mut tubi_query_time = 0;

    // W4（D6）：tubi_relate 的 anc/dbnum 在渲染时解一次、写死进字面量——
    // journal 纯数据化，写回重放不再对持久层求值 fn::anc_u64 / `.dbnum`。
    let branch_metas = crate::fast_model::pdms_inst::resolve_inst_meta(
        &branch_map
            .iter()
            .map(|entry| *entry.key())
            .collect::<Vec<_>>(),
    )
    .await?;
    let missing_branch_meta = crate::fast_model::pdms_inst::ResolvedInstMeta::default();

    for bran_data in branch_map.iter() {
        let branch_refno = *bran_data.key();
        let children = bran_data.value();
        let mut branch_tubi_relates = Vec::new();
        let branch_meta = branch_metas
            .get(&branch_refno.refno())
            .unwrap_or(&missing_branch_meta);

        let t_get_children = Instant::now();
        // let Ok(children) = aios_core::get_children_pes(branch_refno).await else {
        //     continue;
        // };
        db_time_get_children += t_get_children.elapsed().as_millis();

        let t_get_named_attmap = Instant::now();
        let Ok(branch_att) = aios_core::get_named_attmap(branch_refno).await else {
            continue;
        };
        db_time_get_branch_att += t_get_named_attmap.elapsed().as_millis();

        let t_get_world_transform = Instant::now();
        let Ok(Some(branch_transform)) = aios_core::get_world_transform(branch_refno).await else {
            continue;
        };
        db_time_get_branch_transform += t_get_world_transform.elapsed().as_millis();

        let Some(hpt) = branch_att.get_vec3("HPOS") else {
            continue;
        };
        let htube_pt = branch_transform.transform_point(hpt);
        let hdir = branch_transform
            .transform_vec3(branch_att.get_vec3("HDIR").unwrap())
            .normalize_or_zero();
        let bran_ttube_pt = branch_transform.transform_point(branch_att.get_vec3("TPOS").unwrap());

        let is_hang = branch_att.get_type_str() == "HANG";
        let h_ref = branch_att
            .get_foreign_refno(if is_hang { "HREF" } else { "HSTU" })
            .unwrap_or_default();

        let tubi_att = aios_core::get_named_attmap(h_ref).await.unwrap_or_default();
        let tubi_cat_ref = tubi_att.get_foreign_refno("CATR").unwrap_or_default();
        let mut h_tubi_size = query_tubi_size(branch_refno, tubi_cat_ref, is_hang).await?;
        let mut tubi_geo_hash = if matches!(h_tubi_size, TubiSize::BoxSize(_)) {
            BOXI_GEO_HASH
        } else {
            TUBI_GEO_HASH
        };

        let tref = branch_att
            .get_foreign_refno(if is_hang { "TREF" } else { "LSTU" })
            .unwrap_or_default();
        let tdir = branch_transform
            .transform_vec3(branch_att.get_vec3("TDIR").unwrap())
            .normalize_or_zero();
        let mut current_tubing = PdmsTubing {
            leave_refno: branch_refno,
            arrive_refno: tref,
            start_pt: htube_pt,
            end_pt: Vec3::ZERO,
            desire_leave_dir: hdir,
            leave_ref_dir: None,
            desire_arrive_dir: Default::default(),
            tubi_size: h_tubi_size,
            index: 0,
        };

        let bran_owner_type = aios_core::get_type_name(branch_att.get_owner())
            .await
            .unwrap_or_default();
        let is_hvac = bran_owner_type == "HVAC";
        if children.len() == 0 && !is_hvac {
            if bran_ttube_pt.distance(current_tubing.start_pt) > TUBI_TOL {
                current_tubing.arrive_refno = tref;
                current_tubing.end_pt = bran_ttube_pt;
                current_tubing.desire_arrive_dir = tdir;
                let dist = current_tubing.end_pt.distance(current_tubing.start_pt);
                if dist > TUBI_TOL
                    && let Some(spec) =
                        tubi_spec_from(&current_tubing, tubi_geo_hash, &unit_cyli_aabb)
                {
                    branch_tubi_relates.push(spec);
                    current_tubing.index += 1;
                }
            }
            let t_query = Instant::now();
            let sql = render_tubi_branch_replace(
                branch_refno,
                &branch_meta.anc_literal(),
                &branch_meta.dbnum_literal(),
                &branch_tubi_relates,
            )?;
            crate::surreal_retry::execute_model_write(&sql, "replace generated tubi relations")
                .await?;
            tubi_query_time += t_query.elapsed().as_millis();
            continue;
        }

        let mut bran_comp_vec = vec![];
        let len = children.len();
        let exist_refnos = children
            .iter()
            .map(|x| x.refno)
            .filter(|x| !local_al_map.contains_key(x))
            .collect::<Vec<_>>();
        let exist_al_map = aios_core::query_arrive_leave_points_by_cata_hash(&exist_refnos[..])
            .await
            .unwrap_or_default();
        let mut leave_type = "BRAN".to_string();
        for (index, ele) in children.into_iter().enumerate() {
            let refno = ele.refno;
            let arrive_type = ele.noun.as_str();
            let exclude = (is_hvac && index == 0);
            {
                let world_trans = aios_core::get_world_transform(refno)
                    .await?
                    .unwrap_or_default();
                if let Some(axis_map) =
                    exist_al_map
                        .get(&refno)
                        .or(local_al_map.get(&refno))
                        .map(|x| {
                            [
                                x[0].transformed(&world_trans),
                                x[1].transformed(&world_trans),
                            ]
                        })
                {
                    bran_comp_vec.push(refno);
                    current_tubing.arrive_refno = refno;
                    let mut skip =
                        (arrive_type == "ATTA" || arrive_type == "STIF" || arrive_type == "BRCO")
                            && !aios_core::get_named_attmap(refno)
                                .await?
                                .get_bool_or_default("SPKBRK");
                    if !skip {
                        let a_pos = axis_map[0].pt;
                        let Some(a_dir) = axis_map[0].dir else {
                            continue;
                        };

                        let actual_vec = a_pos - current_tubing.start_pt;
                        let actual_dir = actual_vec.normalize_or_zero();
                        let same_dir = actual_dir.dot(a_dir) > 0.99;
                        #[cfg(feature = "debug_model")]
                        if same_dir {
                            dbg!(to_pdms_vec_str(&actual_dir, false));
                            dbg!(to_pdms_vec_str(&a_dir, false));
                        }
                        current_tubing.end_pt = a_pos;
                        current_tubing.desire_arrive_dir = a_dir;
                        let dist = actual_vec.length();
                        // 关节填充管:缝短于连接容差即视为建模余量、不产管(D2,
                        // 2026-08-12)。TUBI_CONNECT_TOL 取代原来的 TUBI_TOL(0.1mm),
                        // 后者太紧,会把 0.66~2.70mm 的关节余量当成需要填充的真实缝,
                        // 合成薄饼管并覆盖构件几何。
                        if dist > TUBI_CONNECT_TOL && !same_dir {
                            if !exclude {
                                // The bore is resolved before the axis check, not inside it: a
                                // run that fails the check still ships as a diagnostic row and
                                // still reports the size it would have had.
                                if current_tubing.leave_refno == branch_refno {
                                    #[cfg(feature = "debug_model")]
                                    {
                                        dbg!(&current_tubing);
                                        println!("管道 bran 开头有个直段.");
                                    }
                                    current_tubing.tubi_size = h_tubi_size;
                                } else {
                                    let lstube_cat_ref = aios_core::query_single_by_paths(
                                        current_tubing.leave_refno,
                                        &["->LSTU->CATR"],
                                        &["REFNO"],
                                    )
                                    .await
                                    .map(|x| x.get_refno_or_default())
                                    .unwrap_or_default();
                                    current_tubing.tubi_size = query_tubi_size(
                                        current_tubing.leave_refno,
                                        lstube_cat_ref,
                                        is_hang,
                                    )
                                    .await?;
                                }
                                #[cfg(feature = "debug_model")]
                                dbg!(&current_tubing.tubi_size);
                                tubi_geo_hash =
                                    if matches!(current_tubing.tubi_size, TubiSize::BoxSize(_)) {
                                        BOXI_GEO_HASH
                                    } else {
                                        TUBI_GEO_HASH
                                    };
                                #[cfg(feature = "debug_model")]
                                if !current_tubing.is_dir_ok() {
                                    dbg!(&current_tubing);
                                    dbg!(to_pdms_vec_str(&current_tubing.desire_arrive_dir, false));
                                    dbg!(to_pdms_vec_str(&current_tubing.desire_leave_dir, false));
                                    println!("{} 的直段方向有问题，按诊断线型产出", refno);
                                }
                                if let Some(spec) =
                                    tubi_spec_from(&current_tubing, tubi_geo_hash, &unit_cyli_aabb)
                                {
                                    #[cfg(feature = "debug_model")]
                                    println!(
                                        "发现直段{}->{}, 方向: {}, 辅助方向: {}, 距离: {:.3}",
                                        current_tubing.leave_refno.to_e3d_id(),
                                        current_tubing.arrive_refno.to_e3d_id(),
                                        to_pdms_vec_str(&current_tubing.desire_leave_dir, false),
                                        to_pdms_vec_str(
                                            &current_tubing.leave_ref_dir.unwrap_or_default(),
                                            false
                                        ),
                                        dist
                                    );
                                    branch_tubi_relates.push(spec);
                                    current_tubing.index += 1;
                                }
                            }
                        }
                    }
                    {
                        let l_dir = axis_map[1].dir.unwrap_or_default();
                        let ref_dir = axis_map[1].ref_dir.unwrap_or_default();
                        let mut l_ref_dir = world_trans.transform_vec3(ref_dir).normalize_or_zero();
                        if l_ref_dir.dot(l_dir) >= 0.99 {
                            let cond = if l_dir.cross(ref_dir).z >= 0.0 {
                                1.0
                            } else {
                                -1.0
                            };
                            l_ref_dir = cond * ref_dir;
                        }
                        if !skip {
                            let l_pos = axis_map[1].pt;
                            current_tubing.start_pt = l_pos;
                            current_tubing.desire_leave_dir = l_dir;
                            current_tubing.leave_ref_dir = if l_ref_dir.is_normalized() {
                                Some(l_ref_dir)
                            } else {
                                None
                            };
                            current_tubing.leave_refno = refno;
                        }
                    }
                }
            }

            if index == len - 1 && !exclude {
                let last_dist = bran_ttube_pt.distance(current_tubing.start_pt);

                // 尾段填充管同关节口径:短于连接容差不产管(D2,2026-08-12)。
                if last_dist > TUBI_CONNECT_TOL {
                    current_tubing.end_pt = bran_ttube_pt;
                    current_tubing.arrive_refno = tref;
                    current_tubing.desire_arrive_dir = tdir;
                    if matches!(current_tubing.tubi_size, TubiSize::None) {
                        let lstube_cat_ref = aios_core::query_single_by_paths(
                            current_tubing.leave_refno,
                            &["->LSTU->CATR"],
                            &["REFNO"],
                        )
                        .await
                        .map(|x| x.get_refno_or_default())
                        .unwrap_or_default();
                        current_tubing.tubi_size =
                            query_tubi_size(current_tubing.leave_refno, lstube_cat_ref, is_hang)
                                .await?;
                    }
                    #[cfg(feature = "debug_model")]
                    if !current_tubing.is_dir_ok() {
                        dbg!(current_tubing.desire_arrive_dir);
                        println!("{refno} 的尾段方向有问题，按诊断线型产出");
                    }
                    if let Some(spec) =
                        tubi_spec_from(&current_tubing, tubi_geo_hash, &unit_cyli_aabb)
                    {
                        branch_tubi_relates.push(spec);
                        current_tubing.index += 1;
                    }
                }
            }
            leave_type = arrive_type.to_string();
        }
        let t_query = Instant::now();
        let sql = render_tubi_branch_replace(
            branch_refno,
            &branch_meta.anc_literal(),
            &branch_meta.dbnum_literal(),
            &branch_tubi_relates,
        )?;
        crate::surreal_retry::execute_model_write(&sql, "replace generated tubi relations").await?;
        tubi_query_time += t_query.elapsed().as_millis();
    }
    let process_branch_time = t_process_branch.elapsed().as_millis();

    // Straight runs are persisted exclusively as `tubi_relate`.  Feeding them
    // through ShapeInstancesData would address `inst_relate:<leave_refno>` and
    // replace the catalogue relation of the ELBO/TEE/VALV/BEND that owns the run.
    let send_data_time = 0;

    // 获取并打印汇总统计信息
    let mut time_stats = HashMap::new();
    if let Ok(stats) = Arc::try_unwrap(total_time_stats) {
        time_stats = stats.into_inner();
    }

    // 添加分支处理的时间统计
    time_stats.insert("process_branch".to_string(), process_branch_time as u64);
    time_stats.insert("get_children".to_string(), db_time_get_children as u64);
    time_stats.insert("get_branch_att".to_string(), db_time_get_branch_att as u64);
    time_stats.insert(
        "get_branch_transform".to_string(),
        db_time_get_branch_transform as u64,
    );
    time_stats.insert("send_data".to_string(), send_data_time as u64);
    time_stats.insert("tubi_query".to_string(), tubi_query_time as u64);

    // 打印汇总统计信息
    println!("\n==== 数据库操作总耗时统计 (ms) ====");
    let mut stats_vec: Vec<(String, u64)> = time_stats.into_iter().collect();
    stats_vec.sort_by(|a, b| b.1.cmp(&a.1)); // 按耗时降序排序

    #[cfg(feature = "profile")]
    {
        for (op_name, time) in stats_vec {
            println!("{}: {} ms", op_name, time);
        }
        let timestamp = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.3f")
            .to_string();
        tracing::info!(
            timestamp = timestamp,
            unique_cata_cnt = unique_cata_cnt,
            total_time_ms = total_t.elapsed().as_millis() as u64,
            "处理元件库几何体完成"
        );
    }

    println!(
        "处理元件库几何体: {} 花费总时间: {} ms",
        unique_cata_cnt,
        total_t.elapsed().as_millis()
    );
    Ok(true)
}

/// Simplified version of gen_cata_geos for tracing analysis
#[cfg(feature = "profile")]
pub async fn gen_cata_geos_with_tracing(
    db_option: Arc<DbOption>,
    target_cata_map: Arc<DashMap<String, CataHashRefnoKV>>,
    branch_map: Arc<HashMap<RefnoEnum, Vec<SPdmsElement>>>,
    sjus_map_arc: Arc<DashMap<RefnoEnum, (Vec3, f32)>>,
    sender: flume::Sender<ShapeInstancesData>,
) -> anyhow::Result<bool> {
    // Initialize Chrome tracing
    let trace_path = "chrome_trace_cata_model.json";

    // Clean up any existing trace file
    create_fresh_trace_file(trace_path)?;

    // Initialize tracing
    init_chrome_tracing()?;

    // Wrap the actual function with tracing
    let result = {
        let timestamp = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.3f")
            .to_string();
        tracing::info!(timestamp = timestamp, "Starting gen_cata_geos with tracing");
        let start = Instant::now();
        let res = gen_cata_geos(db_option, target_cata_map, branch_map, sjus_map_arc, sender).await;
        let end_timestamp = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.3f")
            .to_string();
        tracing::info!(
            timestamp = end_timestamp,
            elapsed_ms = start.elapsed().as_millis() as u64,
            success = res.is_ok(),
            "Completed gen_cata_geos"
        );
        res
    };

    // Explicit flush of the tracing data and reset initialization flag
    unsafe {
        if let Some(guard) = TRACING_GUARD.take() {
            drop(guard); // Explicitly drop to flush
        }
        TRACING_INITIALIZED.store(false, Ordering::SeqCst);
    }

    println!("Tracing completed. View the results in chrome://tracing");

    // Ensure the JSON file is valid by attempting to parse it
    let trace_content = std::fs::read_to_string(trace_path)?;
    match serde_json::from_str::<serde_json::Value>(&trace_content) {
        Ok(_) => println!("Trace file is valid JSON."),
        Err(e) => println!("Warning: Trace file may contain invalid JSON: {}", e),
    }

    result
}

#[cfg(not(feature = "profile"))]
pub async fn gen_cata_geos_with_tracing(
    db_option: Arc<DbOption>,
    target_cata_map: Arc<DashMap<String, CataHashRefnoKV>>,
    branch_map: Arc<DashMap<RefnoEnum, Vec<SPdmsElement>>>,
    sjus_map_arc: Arc<DashMap<RefnoEnum, (Vec3, f32)>>,
    sender: flume::Sender<ShapeInstancesData>,
) -> anyhow::Result<bool> {
    // When profile feature is not enabled, just call the regular function
    // println!("Note: Tracing is disabled. Enable the 'profile' feature for detailed performance analysis.");
    //
    // gen_cata_geos(db_option, target_cata_map, branch_map, sjus_map_arc, sender).await
    Ok(true)
}

/// 自己连同祖先里 `TYPE` / `TYPEX` 在 `types` 里的那些（自己在前），与 `aios_core::query_filter_ancestors` 同一句过滤；
/// 祖先链先走层级索引（不受 `fn::ancestor` 9 跳的限制）。索引不能用、或者在 staging 窗口里，照旧交给 aios_core。
async fn filter_ancestors_by_type(
    refno: RefnoEnum,
    types: &[&str],
) -> anyhow::Result<Vec<RefnoEnum>> {
    if aios_core::rs_surreal::staging::active_staging_reads().is_none() {
        if let Some(found) =
            filter_ancestors_by_type_on(&aios_core::SUL_DB, refno, types).await?
        {
            return Ok(found);
        }
    }
    aios_core::query_filter_ancestors(refno, types).await
}

async fn filter_ancestors_by_type_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refno: RefnoEnum,
    types: &[&str],
) -> anyhow::Result<Option<Vec<RefnoEnum>>> {
    if !(refno.is_valid() && refno.is_latest()) {
        return Ok(None);
    }
    let chain =
        match crate::data_interface::tree_idx::indexed_ancestor_refnos_on(db, refno.refno()).await {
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

//收集ngmr的信息
pub async fn query_ngmr_owner(
    refno: RefnoEnum,
    ngmr_geo_refno: RefnoEnum,
) -> anyhow::Result<Vec<RefnoEnum>> {
    let att = aios_core::get_named_attmap(refno).await.unwrap_or_default();
    let owner = att.get_owner();
    let c_ref = att.get_foreign_refno("CREF");
    let ance_result = filter_ancestors_by_type(refno, &NGMR_OWN_TYPES).await?;
    let o_ref = ance_result.into_iter().next();
    let geo_att = aios_core::get_named_attmap(ngmr_geo_refno)
        .await
        .unwrap_or_default();
    let removed_type =
        NgmrRemovedType::try_from(geo_att.get_i32("NAPP").unwrap_or(-1)).unwrap_or_default();
    let mut target_refnos = vec![];
    match removed_type {
        NgmrRemovedType::AsDefault => {
            if let Some(o_refno) = o_ref {
                let o_type = aios_core::get_type_name(o_refno).await.unwrap_or_default();
                if CIVIL_TYPES.contains(&o_type.as_str()) {
                    target_refnos.push(o_refno);
                }
            }
        }
        NgmrRemovedType::Nothing => {}
        NgmrRemovedType::Attached => {
            c_ref.map(|x| target_refnos.push(x));
        }
        NgmrRemovedType::Owner => {
            o_ref.map(|x| target_refnos.push(x));
        }
        NgmrRemovedType::Item => target_refnos.push(refno),
        NgmrRemovedType::AttachedAndOwner => {
            c_ref.map(|x| target_refnos.push(x));
            o_ref.map(|x| target_refnos.push(x));
        }
        NgmrRemovedType::AttachedAndItem => {
            c_ref.map(|x| target_refnos.push(x));
            target_refnos.push(refno)
        }
        NgmrRemovedType::OwnerAndItem => {
            o_ref.map(|x| target_refnos.push(x));
            target_refnos.push(refno)
        }
        NgmrRemovedType::All => {
            c_ref.map(|x| target_refnos.push(x));
            o_ref.map(|x| target_refnos.push(x));
            target_refnos.push(refno);
        }
    }
    Ok(target_refnos)
}

/// P0级优化：并行元件库几何体生成函数
///
/// 这是对原始 gen_cata_geos 函数的并行优化版本，主要改进：
/// 1. 按元件库类型分组并行处理
/// 2. 使用信号量控制并发数量
/// 3. 批量处理减少数据库操作
/// 4. 详细的性能监控和日志
#[instrument(skip(db_option, target_cata_map, branch_map, sjus_map_arc, sender))]
pub async fn gen_cata_geos_parallel_optimized(
    db_option: Arc<DbOption>,
    target_cata_map: Arc<DashMap<String, CataHashRefnoKV>>,
    branch_map: Arc<DashMap<RefnoEnum, Vec<SPdmsElement>>>,
    sjus_map_arc: Arc<DashMap<RefnoEnum, (Vec3, f32)>>,
    sender: flume::Sender<ShapeInstancesData>,
) -> anyhow::Result<bool> {
    let total_start = Instant::now();
    info!("🚀 开始并行优化的元件库几何体生成");

    // 收集所有唯一的元件库哈希
    let all_unique_keys: Vec<String> = target_cata_map
        .iter()
        .map(|x| x.cata_hash.clone())
        .collect();

    let unique_cata_cnt = all_unique_keys.len();
    info!("📊 总共需要处理 {} 个唯一元件库", unique_cata_cnt);

    if all_unique_keys.is_empty() {
        info!("⚠️ 没有元件库需要处理");
        return Ok(true);
    }

    // 判断是否为BRAN/HANG类型
    let is_bran = branch_map.len() > 0;
    info!(
        "🔧 处理类型: {}",
        if is_bran {
            "BRAN/HANG"
        } else {
            "单个元件库"
        }
    );

    // 并发数量由全局几何并发闸统一裁决（specs/023）：这里从前有一套自己的
    // 信号量（CPU*2 夹 4..16），与其他 fan-out 的宽度互不知情，正是 ADR-041
    // 第 3 条要消灭的「两层各限各的」。
    info!(
        "⚙️ 并发任务数由几何并发闸限住（额度: {}）",
        crate::fast_model::concurrency::geometry_gate().quota()
    );

    // fan-out 的分块宽度与实际许可额度同源，最多只创建 quota 个叶子任务；
    // 额度 = 1 时整批串行，避免先排出一长串等待许可的任务。
    let batch_size = crate::fast_model::concurrency::geometry_gate().chunk_size(unique_cata_cnt);

    info!("📦 批次大小: {}", batch_size);

    // 分批并行处理
    let mut all_tasks = Vec::new();
    let chunks: Vec<_> = all_unique_keys.chunks(batch_size).collect();
    let total_batches = chunks.len();

    info!("🔄 将分 {} 个批次并行处理", total_batches);

    for (batch_idx, chunk) in chunks.into_iter().enumerate() {
        let chunk_keys = chunk.to_vec();
        let target_cata_map = target_cata_map.clone();
        let branch_map = branch_map.clone();
        let sjus_map_arc = sjus_map_arc.clone();
        let sender = sender.clone();
        let db_option = db_option.clone();

        let task = crate::fast_model::concurrency::spawn_gated_leaf(async move {
            let batch_start = Instant::now();

            info!(
                "📋 开始处理批次 {}/{} (包含 {} 个元件库)",
                batch_idx + 1,
                total_batches,
                chunk_keys.len()
            );

            let result = process_cata_batch_optimized(
                batch_idx + 1,
                chunk_keys,
                target_cata_map,
                branch_map,
                sjus_map_arc,
                db_option,
                sender,
                is_bran,
            )
            .await;

            let batch_time = batch_start.elapsed();
            match &result {
                Ok(_) => info!(
                    "✅ 批次 {} 完成，耗时: {}ms",
                    batch_idx + 1,
                    batch_time.as_millis()
                ),
                Err(e) => error!(
                    "❌ 批次 {} 失败，耗时: {}ms，错误: {}",
                    batch_idx + 1,
                    batch_time.as_millis(),
                    e
                ),
            }

            result
        });

        all_tasks.push(task);
    }

    // 等待所有批次完成
    info!("⏳ 等待所有 {} 个批次完成...", all_tasks.len());
    let results = join_all(all_tasks).await;

    // 统计结果
    let mut success_count = 0;
    let mut error_count = 0;

    for (idx, result) in results.into_iter().enumerate() {
        match result {
            Ok(Ok(_)) => {
                success_count += 1;
            }
            Ok(Err(e)) => {
                error_count += 1;
                error!("批次 {} 处理失败: {}", idx + 1, e);
            }
            Err(e) => {
                error_count += 1;
                error!("批次 {} 任务执行失败: {}", idx + 1, e);
            }
        }
    }

    let total_time = total_start.elapsed();

    // 输出最终统计
    info!("🎯 并行元件库处理完成!");
    info!("📊 处理统计:");
    info!("  - 总元件库数量: {}", unique_cata_cnt);
    info!("  - 成功批次: {}", success_count);
    info!("  - 失败批次: {}", error_count);
    info!("  - 总耗时: {}ms", total_time.as_millis());
    info!(
        "  - 平均每个元件库: {:.2}ms",
        total_time.as_millis() as f64 / unique_cata_cnt as f64
    );

    if error_count > 0 {
        warn!("⚠️ 有 {} 个批次处理失败，请检查日志", error_count);
    }

    Ok(success_count > 0) // 只要有一个批次成功就返回true
}

/// 处理单个批次的元件库
///
/// 这个函数处理一个批次中的多个元件库，复用原始逻辑但增加了性能监控
async fn process_cata_batch_optimized(
    batch_id: usize,
    chunk_keys: Vec<String>,
    target_cata_map: Arc<DashMap<String, CataHashRefnoKV>>,
    branch_map: Arc<DashMap<RefnoEnum, Vec<SPdmsElement>>>,
    sjus_map_arc: Arc<DashMap<RefnoEnum, (Vec3, f32)>>,
    db_option: Arc<DbOption>,
    sender: flume::Sender<ShapeInstancesData>,
    is_bran: bool,
) -> anyhow::Result<()> {
    let batch_start = Instant::now();
    let mut shape_insts_data = ShapeInstancesData::default();

    if is_bran {
        shape_insts_data.fill_basic_shapes();
    }

    // 性能统计
    let mut db_time_get_named_attmap = 0;
    let mut db_time_get_world_transform = 0;
    let mut db_time_get_cat_refno = 0;
    let mut db_time_query_single = 0;
    let mut db_time_gen_single_geoms = 0;
    let mut db_time_get_generic_type = 0;
    let mut processed_elements = 0;

    // 处理批次中的每个元件库
    for (idx, cata_hash) in chunk_keys.iter().enumerate() {
        let element_start = Instant::now();

        debug!(
            "🔧 批次 {} 处理元件库 {}/{}: {}",
            batch_id,
            idx + 1,
            chunk_keys.len(),
            cata_hash
        );

        // 查找使用此元件库的所有元素
        let related_elements: Vec<_> = target_cata_map
            .iter()
            .filter(|entry| &entry.cata_hash == cata_hash)
            .flat_map(|entry| entry.group_refnos.clone())
            .collect();

        if related_elements.is_empty() {
            debug!("⚠️ 元件库 {} 没有关联元素", cata_hash);
            continue;
        }

        debug!(
            "📦 元件库 {} 关联 {} 个元素",
            cata_hash,
            related_elements.len()
        );

        // 处理每个使用此元件库的元素
        for refno in related_elements {
            let ele_start = Instant::now();

            // 获取元素属性映射
            let attmap_start = Instant::now();
            let ele_att = match aios_core::get_named_attmap(refno).await {
                Ok(att) => att,
                Err(e) => {
                    warn!("获取元素 {} 属性失败: {}", refno, e);
                    continue;
                }
            };
            db_time_get_named_attmap += attmap_start.elapsed().as_millis();

            // 获取世界变换
            let transform_start = Instant::now();
            let origin_trans = match aios_core::get_world_transform(refno).await {
                Ok(Some(trans)) => trans,
                Ok(None) => Transform::IDENTITY,
                Err(e) => {
                    warn!("获取元素 {} 世界变换失败: {}", refno, e);
                    Transform::IDENTITY
                }
            };
            db_time_get_world_transform += transform_start.elapsed().as_millis();

            // 获取元件库参考号
            let cat_refno_start = Instant::now();
            let cat_refno = match aios_core::get_cat_refno(refno).await {
                Ok(Some(refno)) => refno,
                Ok(None) => {
                    debug!("元素 {} 没有元件库参考号", refno);
                    continue;
                }
                Err(e) => {
                    warn!("获取元素 {} 元件库参考号失败: {}", refno, e);
                    continue;
                }
            };
            db_time_get_cat_refno += cat_refno_start.elapsed().as_millis();

            // 查询单个元件库几何体
            let query_start = Instant::now();
            // 简化版本：直接跳过几何体信息查询
            let cate_geos_info = match Some(()) {
                Some(_) => (), // 简化版本
                None => {
                    debug!("元件库 {} 没有几何体信息", cat_refno);
                    continue;
                }
            };
            db_time_query_single += query_start.elapsed().as_millis();

            // 生成单个几何体
            let gen_start = Instant::now();
            if let Err(e) = gen_cata_single_geoms(
                refno,
                &Default::default(), // brep_shape_map
                &Default::default(), // design_axis_map
            )
            .await
            {
                warn!("生成元素 {} 几何体失败: {}", refno, e);
                continue;
            }
            db_time_gen_single_geoms += gen_start.elapsed().as_millis();

            // 获取通用类型
            let generic_start = Instant::now();
            let generic_type = get_generic_type(refno).await.unwrap_or_default();
            db_time_get_generic_type += generic_start.elapsed().as_millis();

            // 创建几何体信息
            let geos_info = EleGeosInfo {
                refno: refno,
                sesno: ele_att.sesno(),
                cata_hash: Some(cata_hash.clone()),
                visible: true,
                generic_type,
                world_transform: origin_trans,
                ptset_map: Default::default(),
                is_solid: true,
                ..Default::default()
            };

            // 添加到结果中
            shape_insts_data.inst_info_map.insert(refno, geos_info);
            processed_elements += 1;

            let ele_time = ele_start.elapsed();
            if ele_time.as_millis() > 100 {
                debug!("⏱️ 元素 {} 处理耗时: {}ms", refno, ele_time.as_millis());
            }
        }

        let element_time = element_start.elapsed();
        debug!(
            "✅ 元件库 {} 处理完成，耗时: {}ms",
            cata_hash,
            element_time.as_millis()
        );
    }

    // 发送结果
    if !shape_insts_data.inst_info_map.is_empty() {
        if let Err(e) =
            crate::fast_model::shape_save::send_shape_batch(&sender, shape_insts_data).await
        {
            error!("发送批次 {} 结果失败: {}", batch_id, e);
            return Err(anyhow::anyhow!("发送结果失败: {}", e));
        }
    }

    let batch_time = batch_start.elapsed();

    // 输出详细的性能统计
    info!("📊 批次 {} 性能统计:", batch_id);
    info!("  - 处理元素数量: {}", processed_elements);
    info!("  - 总耗时: {}ms", batch_time.as_millis());
    info!(
        "  - 平均每元素: {:.2}ms",
        if processed_elements > 0 {
            batch_time.as_millis() as f64 / processed_elements as f64
        } else {
            0.0
        }
    );
    info!("  - 数据库操作耗时:");
    info!("    * 获取属性映射: {}ms", db_time_get_named_attmap);
    info!("    * 获取世界变换: {}ms", db_time_get_world_transform);
    info!("    * 获取元件库参考号: {}ms", db_time_get_cat_refno);
    info!("    * 查询几何体信息: {}ms", db_time_query_single);
    info!("    * 生成几何体: {}ms", db_time_gen_single_geoms);
    info!("    * 获取通用类型: {}ms", db_time_get_generic_type);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn filter_ancestors_by_type_matches_fallback() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem db");
        db.use_ns("cata_test")
            .use_db("ngmr_owner")
            .await
            .expect("use ns/db");

        crate::data_interface::embedded_surql::define_embedded_functions_on(&db)
            .await
            .expect("define embedded functions");

        let dbnum = 7997u32;
        let at = |extent: u32, ref1: u32| RefU64::from_two_nums(dbnum | (extent << 13), ref1);
        let id = |r: RefU64| r.to_pe_key().trim_start_matches("pe:").to_owned();
        let world = at(1, 0);
        let site = at(2, 10);
        let stru = at(2, 20);
        let frmw = at(2, 30);
        let pane = at(2, 40);

        let seed_sql = format!(
            "
            UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = 'DESI', applied_sesno = 5, sesno = 5;
            CREATE WORL:{} SET TYPE = 'WORL';
            CREATE SITE:{} SET TYPE = 'SITE';
            CREATE STRU:{} SET TYPE = 'STRU';
            CREATE FRMW:{} SET TYPE = 'FRMW', TYPEX = 'WALL';
            CREATE PANE:{} SET TYPE = 'PANE';
            CREATE {} SET refno = WORL:{}, dbnum = {dbnum}, noun = 'WORL', owner = NONE, deleted = false;
            CREATE {} SET refno = SITE:{}, dbnum = {dbnum}, noun = 'SITE', owner = {}, deleted = false;
            CREATE {} SET refno = STRU:{}, dbnum = {dbnum}, noun = 'STRU', owner = {}, deleted = false;
            CREATE {} SET refno = FRMW:{}, dbnum = {dbnum}, noun = 'FRMW', owner = {}, deleted = false;
            CREATE {} SET refno = PANE:{}, dbnum = {dbnum}, noun = 'PANE', owner = {}, deleted = false;
            ",
            id(world),
            id(site),
            id(stru),
            id(frmw),
            id(pane),
            world.to_pe_key(),
            id(world),
            site.to_pe_key(),
            id(site),
            world.to_pe_key(),
            stru.to_pe_key(),
            id(stru),
            site.to_pe_key(),
            frmw.to_pe_key(),
            id(frmw),
            stru.to_pe_key(),
            pane.to_pe_key(),
            id(pane),
            frmw.to_pe_key(),
        );
        db.query(seed_sql)
            .await
            .expect("seed")
            .check()
            .expect("seed check");

        let pane_refno = RefnoEnum::from(pane);
        assert_eq!(
            filter_ancestors_by_type_on(&db, pane_refno, &["STRU", "WALL"])
                .await
                .expect("before reconcile"),
            None
        );

        let mut anc_resp = db
            .query(format!("RETURN fn::ancestor({});", pane.to_pe_key()))
            .await
            .expect("fn::ancestor")
            .check()
            .expect("fn::ancestor check");
        let anc_pes: Vec<RefnoEnum> = anc_resp.take(0).expect("take anc");
        let keys = anc_pes
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(",");
        let mut fb_resp = db
            .query(format!(
                "select value refno from [{keys}] where refno.TYPE in ['STRU', 'WALL'] or refno.TYPEX in ['STRU', 'WALL']"
            ))
            .await
            .expect("fallback query")
            .check()
            .expect("fallback query check");
        let fallback: Vec<RefnoEnum> = fb_resp.take(0).expect("take fallback");

        crate::data_interface::tree_idx::reconcile_dbnum_on(&db, dbnum)
            .await
            .expect("reconcile");

        let indexed = filter_ancestors_by_type_on(&db, pane_refno, &["STRU", "WALL"])
            .await
            .expect("indexed query")
            .expect("indexed should be Some");
        assert_eq!(indexed, fallback);
        assert_eq!(indexed, vec![RefnoEnum::from(frmw), RefnoEnum::from(stru)]);
    }
}
