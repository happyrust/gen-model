use super::*;
use crate::spatial::centerline::{BranCenterline, CenterlineSegment};
use crate::spatial::query::{CenterSource, RawSpatialQuery};
use aios_core::RefU64;
use glam::Vec3;

fn params(radius: f32) -> SpatialQueryParams {
    SpatialQueryParams::parse(&RawSpatialQuery {
        x: Some("0".into()),
        y: Some("0".into()),
        z: Some("0".into()),
        radius: Some(radius.to_string()),
        ..Default::default()
    })
    .unwrap()
}

fn center() -> Center {
    Center {
        point: Point::origin(),
        source: CenterSource::Position,
        target_box: None,
        leaf_boxes: vec![],
        subtree: HashSet::new(),
        centerline: None,
    }
}

fn cube(lo: [f32; 3], hi: [f32; 3]) -> TriMesh {
    let (v, i) = Aabb::new(lo.into(), hi.into()).to_trimesh();
    TriMesh::new(v, i)
}

#[test]
fn r320_real_mesh_on_empty_spatial_tree() {
    use crate::model::memory_store::ModelMemoryStore;
    use crate::room::model::{RoomPanelMap, RoomPanels};
    use crate::room::resident::{ResidentForm, ResidentManifest, ResidentRoomModel};
    use crate::spatial::query::{ElementAttributes, scan_tree};
    use crate::spatial::rooms::{RoomRef, room_scope_from_members};
    use crate::spatial::state::SpatialTreeState;
    use crate::spatial::tree_view::{TreeOptions, draft_tree};
    use aios_core::accel_tree::acceleration_tree::AccelerationTree;
    use aios_core::{GeomInstQuery, ModelHashInst, RefnoEnum};
    use bevy_transform::components::Transform;
    use glam::Quat;
    use std::path::Path;

    // 夹具原始面板与世界变换来自 AMS 7997，房间编号用于本测试的独立拓扑。
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let hash = "room_panel_24381_34950_R320";
    let world = Transform {
        translation: Vec3::new(20263.43, 11699.11, 80.0),
        rotation: Quat::from_xyzw(0.0, 0.0, 0.96588945, -0.25895476),
        ..Default::default()
    };
    let shape = crate::room::resident::build_tri_mesh(&dir, hash, world.to_matrix()).unwrap();
    let bounds = *shape.local_aabb();
    let panel = RefnoEnum::from(RefU64::from_two_nums(24381, 34950));
    let id = RefU64::from_two_nums(7997, 320);
    let room = RefnoEnum::from(id);
    let record = GeomInstQuery {
        refno: panel,
        old_refno: None,
        owner: room,
        world_aabb: bounds,
        world_trans: world,
        insts: vec![ModelHashInst {
            geo_hash: hash.into(),
            ..Default::default()
        }],
        has_neg: false,
        generic: "PANE".into(),
        pts: None,
        date: None,
    };
    let map = RoomPanelMap {
        rooms: vec![RoomPanels {
            room,
            room_num: "R320".into(),
            panels: vec![panel],
        }],
        all_panels: [panel].into(),
    };
    let model = ResidentRoomModel::assemble(
        ResidentManifest {
            form: ResidentForm::Latest,
            key: "fixture".into(),
        },
        vec![],
        map,
        vec![record],
        Default::default(),
    );
    model.panel_tri_meshes(panel, &dir).unwrap();
    let mut scope = room_scope_from_members(
        vec![RoomRef {
            refno: id.to_string(),
            room_num: "R320".into(),
        }],
        [],
        0,
    );
    scope.definition_version = Some(model.input_version());
    struct Attrs;
    impl ElementAttributes for Attrs {
        fn dbnum_of(&self, _: RefU64) -> Option<u32> {
            Some(7997)
        }
        fn name_of(&self, _: RefU64) -> Option<String> {
            Some("/1RX-RM03-R320".into())
        }
    }
    let query =
        |point: Point<f32>, radius: f32, enabled: bool, model: Option<&ResidentRoomModel>| {
            let mut params = params(radius);
            params.target = crate::spatial::query::Target::Position(point);
            let scan = scan_tree(
                &AccelerationTree::load(vec![]),
                SpatialTreeState::ReadyEmpty,
                &params,
                None,
                &ModelMemoryStore::default(),
            )
            .unwrap();
            let opts = TreeOptions {
                include_intersecting_rooms: enabled,
                tubes: true,
                ..Default::default()
            };
            draft_tree(scan, &params, &Attrs, &scope, &opts)
                .with_room_model(model)
                .finish(&Attrs, &scope, &[], None)
        };
    let floor = Point::new(490.0, 4030.0, 3520.0);
    let outside = Point::new(5400.0, 4700.0, 300.0);
    assert!(!point_inside_panel(&shape, &outside));
    assert!(!point_inside_panel(&shape, &floor));
    for point in [floor, outside] {
        let miss = query(point, 1.0, true, Some(&model));
        assert_eq!(miss.room_intersections, Some(Coverage::Complete));
        assert!(miss.rooms.is_empty());
    }
    // 独立遍历 792 个三角形得到最近距离 10455.6097 mm，按界面最小步长跨过边界。
    let base = query(outside, 10456.0, false, Some(&model));
    let hit = query(outside, 10456.0, true, Some(&model));
    assert!(query(outside, 10455.0, true, Some(&model)).rooms.is_empty());
    assert!(base.rooms.is_empty());
    assert_eq!(base.match_revision, hit.match_revision);
    assert_eq!(hit.rooms.len(), 1);
    assert!(hit.rooms[0].intersects_range && hit.rooms[0].specs.is_empty());
    assert_eq!(
        (hit.leaf_count, hit.total_count, hit.total_tube_count),
        (0, 0, Some(0))
    );
    let unavailable = query(outside, 10456.0, true, None);
    assert_eq!(unavailable.room_intersections, Some(Coverage::Unavailable));
    assert!(
        unavailable
            .warnings
            .unwrap()
            .iter()
            .any(|w| w.contains("相交"))
    );
}

#[test]
fn closed_panels_cover_containment_tangency_and_empty_corners() {
    let room = cube([-20.0; 3], [20.0; 3]);
    let hit = |p: [f32; 3], shape, mesh: &TriMesh| {
        let mut q = params(5.0);
        q.shape = shape;
        Probe::for_query(
            &Center {
                point: p.into(),
                ..center()
            },
            &q,
        )[0]
        .intersects(mesh)
    };
    for shape in [Shape::Sphere, Shape::Cube] {
        assert_eq!(hit([0.0; 3], shape, &room), Some(true));
        assert_eq!(hit([25.0, 0.0, 0.0], shape, &room), Some(true));
        assert_eq!(hit([25.01, 0.0, 0.0], shape, &room), Some(false));
        assert_eq!(hit([0.0; 3], shape, &cube([-1.0; 3], [1.0; 3])), Some(true));
    }
    assert_eq!(hit([24.0, 24.0, 0.0], Shape::Sphere, &room), Some(false));
    assert_eq!(hit([24.0, 24.0, 0.0], Shape::Cube, &room), Some(true));
    let sloping = TriMesh::new(
        vec![
            Point::origin(),
            Point::new(100.0, 0.0, 0.0),
            Point::new(0.0, 100.0, 0.0),
            Point::new(0.0, 0.0, 100.0),
        ],
        vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
    );
    for shape in [Shape::Sphere, Shape::Cube] {
        assert_eq!(hit([85.0; 3], shape, &sloping), Some(false));
        assert_eq!(hit([15.0; 3], shape, &sloping), Some(true));
        assert_eq!(hit([34.0; 3], shape, &sloping), Some(true));
    }
}

#[test]
fn whole_source_box_does_not_collapse_to_its_center_or_fill_round_corners() {
    let center = Center {
        target_box: Some(Aabb::new([-100.0; 3].into(), [100.0; 3].into())),
        ..center()
    };
    let mut q = params(5.0);
    let meet =
        |q: &SpatialQueryParams, mesh: TriMesh| Probe::for_query(&center, q)[0].intersects(&mesh);
    assert_eq!(meet(&q, cube([105.0, 0.0, 0.0], [120.0; 3])), Some(true));
    assert_eq!(meet(&q, cube([104.0; 3], [120.0; 3])), Some(false));
    assert_eq!(meet(&q, cube([-120.0; 3], [120.0; 3])), Some(true));
    q.shape = Shape::Cube;
    assert_eq!(meet(&q, cube([104.0; 3], [120.0; 3])), Some(true));
}

#[test]
fn bran_probe_follows_bends_and_detects_crossing_without_inside_endpoints() {
    let seg = |start, end| CenterlineSegment {
        start,
        end,
        order: 1,
        refno: "a".into(),
        outside_diameter_mm: None,
    };
    let line = BranCenterline {
        branch_refno: RefU64::from_two_nums(7997, 1),
        segments: vec![
            seg(Vec3::ZERO, Vec3::X * 100.0),
            seg(Vec3::X * 100.0, Vec3::new(100.0, 100.0, 0.0)),
        ],
        member_refnos: HashSet::new(),
        outside_diameter_mm: None,
        warnings: vec![],
    };
    let center = Center {
        target_box: line.bbox(),
        centerline: Some(line),
        ..center()
    };
    for shape in [Shape::Sphere, Shape::Cube] {
        let mut q = params(5.0);
        q.shape = shape;
        let probes = Probe::for_query(&center, &q);
        let hit = |room: TriMesh| probes.iter().any(|p| p.intersects(&room) == Some(true));
        assert!(hit(cube([93.0, 40.0, -1.0], [95.0, 50.0, 1.0])));
        assert!(hit(cube([42.0, -1.0, -1.0], [43.0, 1.0, 1.0])));
        assert!(!hit(cube([40.0, 40.0, -1.0], [50.0, 50.0, 1.0])));
    }
    assert_eq!(
        intersecting_rooms(None, &center, &params(5.0)).coverage,
        Coverage::Unavailable
    );
}

#[test]
fn centerline_index_agrees_with_exhaustive_scan_including_touches() {
    let q = params(5.0);
    let probes = (0..512)
        .map(|i| {
            let x = i as f32 * 20.0;
            let start = Point::new(x, 0.0, 0.0);
            let end = Point::new(x + 20.0, 0.0, 0.0);
            Probe::new(
                Source::Line(Segment::new(start, end)),
                Aabb::new(start, end),
                &q,
            )
        })
        .collect();
    let mut range = QueryRange::new(probes);
    for i in -1..514 {
        let x = i as f32 * 20.0;
        for y in [5.0, 5.001] {
            let bounds = Aabb::new(Point::new(x - 5.0, y, 0.0), Point::new(x + 15.0, 8.0, 2.0));
            let expected = range
                .probes
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.bounds.intersects(&bounds).then_some(i))
                .collect::<Vec<_>>();
            let mut actual = range.candidates_for(&bounds).to_vec();
            actual.sort_unstable();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn source_box_with_zero_extents_still_uses_surface_distance() {
    let room = cube([-20.0; 3], [20.0; 3]);
    for (x, expected) in [(25.0, true), (25.01, false), (0.0, true)] {
        for size in [[0.0, 0.0], [0.0, 12.0], [11.0, 12.0]] {
            let bounds = Aabb::new(Point::new(x, 0.0, 0.0), Point::new(x, size[0], size[1]));
            let source = Probe::new(Source::Box(bounds), bounds, &params(5.0));
            assert_eq!(
                source.intersects(&room),
                Some(expected),
                "x={x}, dimensions={size:?}"
            );
        }
    }
}

#[test]
fn large_coordinates_and_diagonal_contacts_match_integer_distances() {
    for offset in [0.0, 15_000.0, -55_000.0, 900_000.0] {
        let room = cube([offset - 200.0; 3], [offset; 3]);
        let pt = |x, y, z| Point::new(offset + x, offset + y, offset + z);
        let start = pt(3.0, 4.0, -1000.0);
        let end = pt(3.0, 4.0, 1000.0);
        let bounds = Aabb::new(pt(3.0, 4.0, -60.0), pt(200.0, 200.0, -40.0));
        for r in [4.0, 5.0, 6.0] {
            let q = params(r);
            for (name, probe) in [
                (
                    "point",
                    Probe::new(
                        Source::Point(bounds.mins),
                        Aabb::new(bounds.mins, bounds.mins),
                        &q,
                    ),
                ),
                (
                    "segment",
                    Probe::new(
                        Source::Line(Segment::new(start, end)),
                        Aabb::new(start, end),
                        &q,
                    ),
                ),
                ("box", Probe::new(Source::Box(bounds), bounds, &q)),
            ] {
                assert_eq!(
                    probe.intersects(&room),
                    Some(r >= 5.0),
                    "{name} at {offset}, radius={r}"
                );
            }
        }
    }
}
