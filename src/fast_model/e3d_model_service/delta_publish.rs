use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{RefU64, RefnoEnum};
use anyhow::{Context, bail};
use e3d_io::db_element::{DbFilePin, DbFileResolver, DbSet, template_file_for};
use e3d_io::engine::{ReadOnlyEngine, ScanTier};
use e3d_io::refno::RefNo;
use e3d_io::session::DbView;
use e3d_model::catalogue::CatalogueMeshCache;
use e3d_model::elmodl::{GeneratedElement, GeometryId};
use e3d_model::increment::{
    IncrementReport, PlanLimits, UpdatePlan, collect_window, execute_plan, increment_update,
    plan_update, plan_update_with,
};
use e3d_model::ledger::{ChangeLedger, Disposition};
use e3d_model::pipeline::{
    GenerationHooks, GenerationStopped, NoHooks, Report, Stop, generate_subtree_with_cache,
    generate_subtree_with_hooks,
};
use e3d_model::primitive_instance::canonical_primitive_mesh;
use e3d_model::transform::dmat4_to_affine4x3;
use glam::DMat4;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::model_domain::cata_closure::{CataDbLocator, InMemoryCataLocator};
use crate::e3d_direct::direct_store::{DbPin, DirectSchema};
use crate::store_ops::geom_error::GeometryFailurePolicy;
use crate::e3d_direct::mdb_membership;
use crate::fast_model::model_source;
use crate::model_domain::rigid_motion::{
    RepublishGate, TransformAnchor, bounds_of_points, republish_gate,
};
use crate::fast_model::rigid_republish::republish_records;
use crate::fast_model::e3d_mesh_store::{
    E3dPersistReport, LineKind, MeshWrite, baked_lines_id, baked_mesh_id, canonical_mesh_id,
    ensure_lines_file, ensure_mesh_file, geometry_record_id, read_mesh_file,
};
use crate::fast_model::historical_input::HistoricalInputLru;
use crate::fast_model::model_memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};

use super::{E3dModelService, GeneratedSnapshot, RootPublication, SourceIndex, UnitDelta, UnitPublishReport, UnitPublishUnit, republish_specs, tube_segment_completeness};

pub struct BakedElement {
    pub geometry_id: GeometryId,
    pub refno: RefNo,
    pub noun: String,
    pub is_invalid_tubi: bool,
    pub world: DMat4,
    pub primitive_instance: Option<e3d_model::primitive_instance::PrimitiveInstance>,
    /// Content-addressed id; the file is already published under it.
    pub mesh_id: String,
    pub mesh_write: MeshWrite,
    /// 盘上 `{mesh_id}.mesh` 的三角形数；粗精度副本（[`bake_lod1_root`]）拿它判值不值得写。
    pub mesh_triangles: usize,
    pub world_bounds: [[f32; 3]; 2],
    /// Only a canonical primitive persists a local box.
    pub local_bounds: Option<[[f32; 3]; 2]>,
    /// 这件几何对着本任务冻住的候选面板算出的房间归属边（ADR-073 D1，B/T2）：bake 时用手上的网格取判定点，
    /// 与 flush 时从盘上回读算的逐字相同；未与同构件其它实例合并（发布前按根经 `room_model::merge_root_edges`
    pub room_edges: Vec<crate::fast_model::room_model::ElementRoomEdge>,
}

/// 一条已落内容寻址 `.lines` 文件的线框元数据（不含祖先链；发布段按 `owners` 补全为 [`ProjectedLine`]）。
#[derive(Debug, Clone)]
pub struct BakedLineEntry {
    pub record_id: String,
    pub source_refno: RefNo,
    pub noun: String,
    pub name: Option<String>,
    pub kind: LineKind,
    pub line_id: String,
    pub segment_offset: u32,
    pub segment_count: u32,
    pub world_bounds: [[f32; 3]; 2],
}

/// A generated root after baking.  It carries no `owners`: publication reads
pub struct BakedSnapshot {
    pub elements: Vec<BakedElement>,
    pub report: Report,
    /// 随 [`GeneratedSnapshot::visited`] 原样带过来；烤制不改子树。
    pub visited: Vec<RefNo>,
    /// 这一根随回执走的房间归属边（B/T3，`RootReceipt::room`）：bake 时给了计算器才有；发布段把它挂到
    /// `project_geometry_delta` 折出来的回执上。
    pub room: Option<crate::fast_model::model_memory_store::CarriedRoomEdges>,
    /// 随 [`GeneratedSnapshot::point_sets`] 原样带过来；烤制不动 P 点。
    pub point_sets: Vec<e3d_model::MemberPointSet>,
    /// 这一根经 `.lines` 落盘后的全部 3D 线框元数据（与实体完全隔离）。
    pub lines: Vec<BakedLineEntry>,
    /// 这一根的显示用粗网格账（`AIOS_MESH_LOD1` 关着时全零）。只进报表，不进身份、投影与回执。
    pub lod1: crate::fast_model::mesh_lod1::Lod1Bake,
}

/// Triangulate, hash and publish one element's mesh.
/// `rooms` 给了就顺手算这件几何的房间归属（ADR-073 D1，B/T2）：判定点取自手上这份**就要写盘的网格**
/// 与盘上回读差几个 ulp）经 `room_model::world_points_of` 变换，与 flush 时从 `.mesh` 回读的那条路是**同一个
/// 文案与 flush 时 `room_stage` 的同形）。
pub(crate) fn bake_element(
    element: GeneratedElement,
    mesh_dir: &Path,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<BakedElement> {
    let bounds_probe = crate::bench_probe::span("bake.world_bounds");
    let world_bounds = {
        let world_mesh = element.parts.as_deref().map_or_else(
            || crate::fast_model::manifold_csg::manifold_to_plant_mesh(&element.solid),
            crate::fast_model::manifold_csg::manifolds_to_plant_mesh,
        );
        let aabb = world_mesh.aabb.context("world PlantMesh missing AABB")?;
        [point3(&aabb.mins), point3(&aabb.maxs)]
    };
    drop(bounds_probe);
    let mesh_probe = crate::bench_probe::span("bake.element_mesh");
    let (mesh, mesh_id) = element_mesh(&element)?;
    drop(mesh_probe);
    // Only a canonical primitive persists a local box.
    let local_bounds = match element.primitive_instance.as_ref() {
        Some(_) => {
            let aabb = mesh.aabb.context("canonical PlantMesh missing AABB")?;
            Some([point3(&aabb.mins), point3(&aabb.maxs)])
        }
        None => None,
    };
    let file_probe = crate::bench_probe::span("bake.ensure_mesh_file");
    let mesh_write = ensure_mesh_file(&mesh_dir.join(format!("{mesh_id}.mesh")), &mesh)?;
    drop(file_probe);
    let _rooms_probe = crate::bench_probe::span("bake.room_edges");
    let room_edges = match rooms {
        Some(rooms) => {
            let input = baked_room_input(
                &element.geometry_id,
                element.primitive_instance.as_ref(),
                element.world,
                world_bounds,
                &mesh_id,
            )?;
            // 算不出 = 这一根 Err（D2）：生成 worker 把它记成这一根的死信、不发布；文案带「room membership」，
            // 与 flush 时 `room_stage` 的同族，账本 / 回执的消费方不用分辨是哪一处算的。
            rooms
                .edges_for_record(&input, || {
                    crate::fast_model::room_model::world_points_of(&mesh, input.mesh_to_world)
                })
                .with_context(|| {
                    format!("room membership of {} could not be computed", input.label)
                })?
        }
        None => Vec::new(),
    };
    Ok(BakedElement {
        geometry_id: element.geometry_id,
        refno: element.refno,
        noun: element.noun,
        is_invalid_tubi: element.is_invalid_tubi,
        world: element.world,
        primitive_instance: element.primitive_instance,
        mesh_triangles: mesh.indices.len() / 3,
        mesh_id,
        mesh_write,
        world_bounds,
        local_bounds,
        room_edges,
    })
}

/// bake 时这件几何在房间判定眼里的形状——与它随后变成的投影记录**字段相同**（`project_geometry_delta`
/// 的那一段）：构件 = `geometry_source_refno`（隐式管身挂容器）、标签 = 投影记录 id、世界变换 =
/// `persisted_world_transform`（隐式管身把标准图元摆放折进去）、「网格 → 世界」= `room_model::projected_mesh_to_world`
/// （标准图元再乘本地摆放；隐式管身**不再乘**——它的本地摆放已经在存下的世界变换里，与库上管身行读回的
/// 单位阵实例变换同义）。两边只许有这一份配方，源码钉 `bake_time_room_input_matches_the_projected_record`。
pub(crate) fn baked_room_input(
    geometry_id: &GeometryId,
    primitive: Option<&e3d_model::primitive_instance::PrimitiveInstance>,
    world: DMat4,
    world_bounds: [[f32; 3]; 2],
    mesh_id: &str,
) -> anyhow::Result<crate::fast_model::room_model::BakedRoomInput> {
    let source_refno = geometry_source_refno(geometry_id)?;
    let world_transform = persisted_world_transform(geometry_id, primitive, world);
    Ok(crate::fast_model::room_model::BakedRoomInput {
        element: crate::model_domain::generation_root::refno_from_e3d(source_refno),
        label: geometry_record_id(geometry_id, source_refno),
        world_bounds,
        mesh_id: mesh_id.to_string(),
        mesh_to_world: crate::fast_model::room_model::projected_mesh_to_world(
            world_transform,
            primitive.map(|instance| instance.local_transform),
            matches!(geometry_id, GeometryId::ImpliedTube { .. }),
        ),
    })
}

/// 失败元素的有界摘要：按 noun 聚合，再带前几条的 refno / noun / detail。
/// 失败账本条目撑到几百 KB；而只写「N 个失败」又定位不了任何东西——run-ad 的 4,089 个
pub(crate) fn summarize_geometry_incidents(failed: &[e3d_model::pipeline::Incident]) -> String {
    const SAMPLES: usize = 5;
    const NOUNS: usize = 8;
    const DETAIL_CHARS: usize = 160;
    let mut by_noun = BTreeMap::<&str, usize>::new();
    for incident in failed {
        *by_noun.entry(incident.noun.as_str()).or_default() += 1;
    }
    let mut nouns: Vec<(&str, usize)> = by_noun.into_iter().collect();
    nouns.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let more = nouns.len().saturating_sub(NOUNS);
    let mut nouns = nouns
        .iter()
        .take(NOUNS)
        .map(|(noun, count)| format!("{noun}×{count}"))
        .collect::<Vec<_>>()
        .join(", ");
    if more > 0 {
        nouns.push_str(&format!(", +{more} nouns"));
    }
    let samples = failed
        .iter()
        .take(SAMPLES)
        .map(|incident| {
            let mut detail: String = incident.detail.chars().take(DETAIL_CHARS).collect();
            if incident.detail.chars().count() > DETAIL_CHARS {
                detail.push('…');
            }
            format!("{} {}: {detail}", incident.refno, incident.noun)
        })
        .collect::<Vec<_>>()
        .join(" | ");
    format!(
        "by noun [{nouns}]; first {}: {samples}",
        failed.len().min(SAMPLES)
    )
}

pub(crate) fn bake_elements(
    elements: Vec<GeneratedElement>,
    mesh_dir: &Path,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<Vec<BakedElement>> {
    elements
        .into_iter()
        .map(|element| bake_element(element, mesh_dir, rooms))
        .collect()
}

/// What a root whose elements did not all evaluate is worth publishing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IncompleteRoot {
    /// Throw the whole candidate away.  Publishing a partial manifest deletes
    Discard,
    /// Publish whatever evaluated.  Only for a root with nothing published to
    Publish,
}

/// A partial manifest deletes the GeometryIds it omits, so publishing one is
/// The cold case is not a corner: on a read-through store every first display is
/// FLAN whose `Spref` points at a catalogue element the project never had, and
/// the other 16 members of the branch never reach the viewport).
pub(crate) fn incomplete_root_policy(published: bool, has_geometry_rows: bool) -> IncompleteRoot {
    if published || has_geometry_rows {
        IncompleteRoot::Discard
    } else {
        IncompleteRoot::Publish
    }
}

/// Bake a generated root for publication.
/// state the producer half of the memory pipeline deliberately cannot see
/// (`memory_generation_reads_only_the_e3d_source_projection`).  Baking here and
/// 提取实体上的目录中心线（`DegenerateCatalogueShape::Line`）与独立 `MarkLines`，
pub(crate) fn bake_lines(
    elements: &[GeneratedElement],
    marks: &[e3d_model::pipeline::MarkLines],
    mesh_dir: &Path,
) -> anyhow::Result<Vec<BakedLineEntry>> {
    struct PendingEntry {
        record_id: String,
        source_refno: RefNo,
        noun: String,
        name: Option<String>,
        segment_offset: u32,
        segment_count: u32,
        world_bounds: [[f32; 3]; 2],
    }

    let mut by_kind: BTreeMap<LineKind, (Vec<f32>, Vec<PendingEntry>)> = BTreeMap::new();

    let push_segments = |by_kind: &mut BTreeMap<LineKind, (Vec<f32>, Vec<PendingEntry>)>,
                         kind: LineKind,
                         record_id: String,
                         source_refno: RefNo,
                         noun: String,
                         name: Option<String>,
                         segs: &[[glam::DVec3; 2]]| {
        const FLOATS_PER_SEGMENT: usize = 6;
        let (buf, entries) = by_kind.entry(kind).or_default();
        let start_seg = (buf.len() / FLOATS_PER_SEGMENT) as u32;
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let mut count = 0u32;
        for [a, b] in segs {
            let pts = [
                a.x as f32, a.y as f32, a.z as f32, b.x as f32, b.y as f32, b.z as f32,
            ];
            if !pts.iter().all(|v| v.is_finite()) {
                continue;
            }
            buf.extend_from_slice(&pts);
            for p in [[pts[0], pts[1], pts[2]], [pts[3], pts[4], pts[5]]] {
                for axis in 0..3 {
                    min[axis] = min[axis].min(p[axis]);
                    max[axis] = max[axis].max(p[axis]);
                }
            }
            count = count.saturating_add(1);
        }
        if count > 0 {
            entries.push(PendingEntry {
                record_id,
                source_refno,
                noun,
                name,
                segment_offset: start_seg,
                segment_count: count,
                world_bounds: [min, max],
            });
        }
    };

    for mark in marks {
        if mark.lines.is_empty() {
            continue;
        }
        let segs: Vec<[glam::DVec3; 2]> = mark.lines.iter().map(|line| line.ends()).collect();
        let kind = LineKind::from_noun(&mark.noun);
        let record_id = format!("mark_{}_{}", mark.refno.word0, mark.refno.word1);
        push_segments(
            &mut by_kind,
            kind,
            record_id,
            mark.refno,
            mark.noun.clone(),
            mark.name.clone(),
            &segs,
        );
    }

    for element in elements {
        if element.degenerate_parts.is_empty() {
            continue;
        }
        let mut segs = Vec::new();
        for part in &element.degenerate_parts {
            let e3d_model::elmodl::DegenerateCatalogueShape::Line { length_mm } = part.shape
            else {
                continue;
            };
            if !(length_mm.is_finite() && length_mm > 0.0) {
                continue;
            }
            let world = element.world * part.local_transform;
            let centre = world.w_axis.truncate();
            let Some(dir) = world.z_axis.truncate().try_normalize() else {
                continue;
            };
            let half = dir * (length_mm * 0.5);
            segs.push([centre - half, centre + half]);
        }
        if segs.is_empty() {
            continue;
        }
        let source_refno = geometry_source_refno(&element.geometry_id)?;
        let geom_id = geometry_record_id(&element.geometry_id, source_refno);
        let record_id = format!("cl_{geom_id}");
        push_segments(
            &mut by_kind,
            LineKind::Centreline,
            record_id,
            source_refno,
            element.noun.clone(),
            element.name.clone(),
            &segs,
        );
    }

    let mut out = Vec::new();
    for (kind, (points, entries)) in by_kind {
        if points.is_empty() || entries.is_empty() {
            continue;
        }
        let line_id = baked_lines_id(kind, &points);
        let path = mesh_dir.join(format!("{line_id}.lines"));
        ensure_lines_file(&path, kind, &points)?;
        for entry in entries {
            out.push(BakedLineEntry {
                record_id: entry.record_id,
                source_refno: entry.source_refno,
                noun: entry.noun,
                name: entry.name,
                kind,
                line_id: line_id.clone(),
                segment_offset: entry.segment_offset,
                segment_count: entry.segment_count,
                world_bounds: entry.world_bounds,
            });
        }
    }
    Ok(out)
}

pub(crate) fn project_baked_lines(
    root: RefNo,
    dbnum: u32,
    source_sesno: u32,
    baked: Vec<BakedLineEntry>,
    owners: &BTreeMap<(u32, u32), RefNo>,
) -> anyhow::Result<Vec<ProjectedLine>> {
    let mut projected = Vec::with_capacity(baked.len());
    for entry in baked {
        let ancestors = ancestor_chain(entry.source_refno, owners)?;
        projected.push(ProjectedLine {
            record_id: entry.record_id,
            root,
            source_refno: entry.source_refno,
            dbnum,
            source_sesno,
            noun: entry.noun,
            name: entry.name,
            kind: entry.kind,
            line_id: entry.line_id,
            segment_offset: entry.segment_offset,
            segment_count: entry.segment_count,
            world_bounds: entry.world_bounds,
            ancestors,
        });
    }
    Ok(projected)
}

pub(crate) fn bake_snapshot(
    snapshot: GeneratedSnapshot,
    mesh_dir: &Path,
    rooms: Option<&crate::fast_model::room_model::MemoryRoomCalculator>,
) -> anyhow::Result<BakedSnapshot> {
    let lines_probe = crate::bench_probe::span("bake.lines");
    let lines = bake_lines(&snapshot.elements, &snapshot.marks, mesh_dir)?;
    drop(lines_probe);
    let elements = bake_elements(snapshot.elements, mesh_dir, rooms)?;
    // 随根走的那一份边（B/T3）：这一根全部几何的构件（有边没边都在册，flush 时与投影记录比对）+ 各元素的边收拢。
    let room = match rooms {
        Some(rooms) => {
            let members = elements
                .iter()
                .map(|element| {
                    geometry_source_refno(&element.geometry_id)
                        .map(crate::model_domain::generation_root::refno_from_e3d)
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            Some(crate::fast_model::room_model::carry_root_edges(
                rooms.resident_generation(),
                members,
                elements
                    .iter()
                    .flat_map(|element| element.room_edges.iter().cloned()),
            ))
        }
        None => None,
    };
    Ok(BakedSnapshot {
        elements,
        report: snapshot.report,
        visited: snapshot.visited,
        room,
        point_sets: snapshot.point_sets,
        lines,
        lod1: Default::default(),
    })
}

impl E3dPersistReport {
    pub(crate) fn merge_counts(&mut self, other: Self) {
        self.upserted += other.upserted;
        self.removed += other.removed;
        self.skipped += other.skipped;
        self.failed += other.failed;
        self.shared_instances += other.shared_instances;
        self.baked_instances += other.baked_instances;
        self.mesh_reused += other.mesh_reused;
        self.mesh_written += other.mesh_written;
        self.mesh_repaired += other.mesh_repaired;
        self.lod1_written += other.lod1_written;
        self.lod1_reused += other.lod1_reused;
        self.lod1_skipped += other.lod1_skipped;
        self.lod1_unmatched += other.lod1_unmatched;
        self.lod1_failed += other.lod1_failed;
        self.mesh_ids.extend(other.mesh_ids);
        self.failed_roots.extend(other.failed_roots);
        self.partial_roots.extend(other.partial_roots);
        self.unique_meshes = self.mesh_ids.len();
        self.source_sesno = self.source_sesno.or(other.source_sesno);
        self.visited_by_root.extend(other.visited_by_root);
        self.tubes_not_drawn = match (self.tubes_not_drawn.take(), other.tubes_not_drawn) {
            (Some(mine), Some(theirs)) => Some(format!("{mine} | {theirs}")),
            (mine, theirs) => mine.or(theirs),
        };
    }
}

pub async fn apply_geometry_delta(
    dbnum: u32,
    source_sesno: u32,
    upserts: Vec<GeneratedElement>,
    removals: Vec<GeometryId>,
    owners: &BTreeMap<(u32, u32), RefNo>,
    mesh_dir: &Path,
) -> anyhow::Result<E3dPersistReport> {
    apply_geometry_delta_on(
        ProjectionScope::Current,
        dbnum,
        source_sesno,
        upserts,
        removals,
        owners,
        mesh_dir,
    )
    .await
}

/// 「上一版有、这一版没有」= 删掉了——**只有当 `generated` 确实是这根的全集时这句才成立**
/// （ADR-080 D2，[`CommitScope::WholeRoot`]）。
pub(crate) fn whole_root_removals(
    prior: &[GeometryId],
    generated: &[BakedElement],
) -> anyhow::Result<Vec<GeometryId>> {
    let generated_ids = generated
        .iter()
        .map(|element| Ok(serde_json::to_string(&element.geometry_id)?))
        .collect::<anyhow::Result<BTreeSet<String>>>()?;
    Ok(prior
        .iter()
        .cloned()
        .filter_map(|geometry_id| {
            let key = serde_json::to_string(&geometry_id).ok()?;
            (!generated_ids.contains(&key)).then_some(geometry_id)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// [`E3dModelService::republish_roots_by_unit_delta`] 的本体；锁与会话闸留在外面。
/// （生产的 `publish` 走 write-behind 的全局控制器）。这里**不读任何记录**：删什么、改什么由
/// **整窗一批发布**（D4：一次 `publish(commits)` 是一个原子边界，可以跨多根）：走成的根先攒着，循环
pub(crate) fn republish_roots_by_unit_delta_on(
    store: &ModelMemoryStore,
    mesh_dir: &Path,
    target_sesno: u32,
    units: &[UnitPublishUnit],
    mut produce: impl FnMut(&UnitPublishUnit, RefNo, &RootReceipt) -> anyhow::Result<UnitDelta>,
    mut publish: impl FnMut(Vec<ProjectionCommit>) -> anyhow::Result<()>,
) -> anyhow::Result<UnitPublishReport> {
    let mut report = UnitPublishReport::default();
    let mut commits = Vec::new();
    let mut landing = Vec::new();
    crate::fast_model::durable_root_hydrate::install_armed(
        store,
        mesh_dir,
        &republish_specs(
            units
                .iter()
                .map(|unit| (unit.root_refno.as_str(), unit.source_start_sesno)),
            target_sesno,
        ),
    );
    for unit in units {
        let root_refno = &unit.root_refno;
        let root = match parse_refno(root_refno) {
            Ok(root) => root,
            Err(error) => {
                report
                    .fallbacks
                    .push((root_refno.clone(), format!("unparsable root: {error:#}")));
                continue;
            }
        };
        if crate::e3d_direct::primitives::generation_failure_injected(root_refno) {
            report.fallbacks.push((
                root_refno.clone(),
                "injected generation failure; falling back to regen".into(),
            ));
            continue;
        }
        // 前置：投影完整（记录数与回执相符、mesh 文件都在）且有旧回执可对。残缺的根没有「S 上的
        // 全集」可叠——`IncompleteRoot::Discard` 在 `Partial` 下不成立（D2），由整根回退顶上（D8）。
        if !store.root_projection_complete(ProjectionScope::Current, root, mesh_dir) {
            report.fallbacks.push((
                root_refno.clone(),
                crate::fast_model::durable_root_hydrate::incomplete_reason(root),
            ));
            continue;
        }
        let Some(old_receipt) = store.receipt(ProjectionScope::Current, root) else {
            report
                .fallbacks
                .push((root_refno.clone(), "no cached receipt".into()));
            continue;
        };
        // 幂等闸（D4，实施约束 5；ADR-089 D7）：在要产出、读记录、动几何之前。只有「投影还停在规划基线 S 或 S 之前」才许叠局部清单。
        match republish_gate(
            old_receipt.source_sesno,
            unit.source_start_sesno,
            target_sesno,
        ) {
            RepublishGate::Proceed => {}
            RepublishGate::SkipAlreadyAtTarget => {
                report.replayed.push(root_refno.clone());
                continue;
            }
            RepublishGate::FallbackBaselineMismatch => {
                report.fallbacks.push((
                    root_refno.clone(),
                    format!(
                        "projection receipt at sesno {} is newer than the baseline {} the partial \
                         manifest was planned against (target {}); falling back to regen",
                        old_receipt.source_sesno, unit.source_start_sesno, target_sesno
                    ),
                ));
                continue;
            }
        }
        let delta = match produce(unit, root, &old_receipt) {
            Ok(delta) => delta,
            Err(error) => {
                report
                    .fallbacks
                    .push((root_refno.clone(), format!("{error:#}")));
                continue;
            }
        };
        // 管段完整性门（D6 / 实施约束 4）：产出与提交之间。触到的 BRAN 少带一段就整根回退，不发。
        if let Err(reason) = tube_segment_completeness(&delta) {
            report.fallbacks.push((
                root_refno.clone(),
                format!("tube segment completeness: {reason}; falling back to regen"),
            ));
            continue;
        }
        if old_receipt.published_line_count > 0
            && store
                .lines_of_exact_root_opt(ProjectionScope::Current, root)
                .is_none()
            && (!delta.line_upserts.is_empty() || !delta.line_removals.is_empty())
        {
            report.fallbacks.push((
                root_refno.clone(),
                format!(
                    "root {root} carries {} unhydrated durable 3D line(s) and partial delta touches lines; \
                     falling back to regen",
                    old_receipt.published_line_count
                ),
            ));
            continue;
        }
        // D10：空清单（不插、不删、不重写管段）只许来自带 `no_model_only` 提示的根——生产方对那种根切出
        let receipt_only = delta.is_empty();
        if receipt_only && !unit.no_model_only {
            report.fallbacks.push((
                root_refno.clone(),
                format!(
                    "partial manifest for root {root} is empty but the root was not planned as \
                     no_model_only; an empty delta is not proof of \"unchanged\" (D10); falling back \
                     to regen"
                ),
            ));
            continue;
        }
        // D2：一根被删空（最后一件也删了）不走 `Partial`，退回根级路径。执行体不读记录，判据只用
        if partial_delta_may_empty_the_root(&delta, old_receipt.geometry_count) {
            report.fallbacks.push((
                root_refno.clone(),
                format!(
                    "partial manifest carries no upsert and may leave root {root} empty ({} removal(s), \
                     {} branch reset(s) against {} record(s) on the receipt); an emptied root is the \
                     root-level path's to publish (D2); falling back to regen",
                    delta.removals.len(),
                    delta.tube_branch_resets.len(),
                    old_receipt.geometry_count
                ),
            ));
            continue;
        }
        // 局部提交：`scope` 说明缺席不证明任何事（D2）；回执两格是占位，存储在写锁里按 delta 落完之后的
        commits.push(ProjectionCommit {
            tube_branch_resets: delta.tube_branch_resets,
            removals: delta.removals,
            upserts: delta.upserts,
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: target_sesno,
                    model_target: delta.model_target,
                    manifest_hash: String::new(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "unit".into(),
                    room: None,
                },
            )),
            scope: CommitScope::Partial,
            // 局部清单不带 P 点：只重建了变了的几件，整根的点集在存储里照旧（`None` = 不动）。
            point_sets: None,
            panel_signature: None,
            lines: None,
            line_removals: delta.line_removals,
            line_upserts: delta.line_upserts,
        });
        landing.push((root_refno.clone(), receipt_only));
    }
    if !commits.is_empty() {
        // 一次发布调用 = 一个原子边界（D4）：改挂两端的根一起落地。发布口不收件整轮上抛，与刚体路一致
        publish(commits)?;
        for (root_refno, receipt_only) in landing {
            if receipt_only {
                report.receipt_only.push(root_refno.clone());
            }
            report.completed.push(root_refno);
        }
    }
    Ok(report)
}

/// ADR-080 D2 第二条的判据：一份 `Partial` 清单**可能**把这根删空吗？执行体不读记录，能用的只有回执上
pub(crate) fn partial_delta_may_empty_the_root(delta: &UnitDelta, records_on_receipt: usize) -> bool {
    delta.upserts.is_empty()
        && (!delta.tube_branch_resets.is_empty()
            || (!delta.removals.is_empty() && delta.removals.len() >= records_on_receipt))
}

/// 目标没变、投影也还完整时这一根的全部改动：只重盖一次章。
pub(crate) fn cached_root_commit(
    publication: &RootPublication,
    source_sesno: u32,
) -> anyhow::Result<ProjectionCommit> {
    let published = publication
        .published
        .as_ref()
        .context("cached projection has no receipt")?;
    Ok(ProjectionCommit {
        receipt: Some((
            publication.root,
            RootReceipt {
                source_sesno,
                model_target: publication.model_target.clone(),
                manifest_hash: published.manifest_hash.clone(),
                geometry_count: published.geometry_count,
                published_line_count: published.published_line_count,
                published_via: "regen".into(),
                room: None,
            },
        )),
        ..ProjectionCommit::default()
    })
}

/// 这一根能不能走「不必重算」那条路：源会话与不可变目标都必须与上一轮逐位相同。
pub(crate) fn cached_root_target_matches(publication: &RootPublication, source_sesno: u32) -> bool {
    let Some(published) = publication.published.as_ref() else {
        return false;
    };
    if published.source_sesno != source_sesno {
        return false;
    }
    let Some(current) = publication.model_target.as_ref() else {
        return false;
    };
    published.model_target.as_ref() == Some(current)
}

/// 把一次增量投进指定投影域。历史快照与当前投影共用这一条。
pub(crate) async fn apply_geometry_delta_on(
    scope: ProjectionScope<'_>,
    dbnum: u32,
    source_sesno: u32,
    upserts: Vec<GeneratedElement>,
    removals: Vec<GeometryId>,
    owners: &BTreeMap<(u32, u32), RefNo>,
    mesh_dir: &Path,
) -> anyhow::Result<E3dPersistReport> {
    let mut report = match scope {
        ProjectionScope::Current => {
            let (commit, report) = project_geometry_delta(
                dbnum,
                source_sesno,
                bake_elements(upserts, mesh_dir, None)?,
                removals,
                None,
                owners,
            )?;
            crate::fast_model::model_write_behind::publish(vec![commit])?;
            report
        }
        ProjectionScope::Historical(_) => {
            // 历史快照每次整根重生成（调用方先 `drop_snapshot`），没有要删的旧记录。
            anyhow::ensure!(
                removals.is_empty(),
                "a historical snapshot is generated whole and carries no removals"
            );
            let projected =
                project_historical_records(dbnum, source_sesno, upserts, owners, mesh_dir, None)?;
            ModelMemoryStore::global().commit(scope, vec![projected.commit]);
            projected.report
        }
    };
    report.unique_meshes = report.mesh_ids.len();
    Ok(report)
}

/// [`project_historical_records`] 在 bake 两个元素之间看到取消标志已置位。
/// 调用方用 `error.downcast_ref::<HistoricalProjectionCancelled>()` 区分「被取消」与「算失败」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoricalProjectionCancelled;

impl std::fmt::Display for HistoricalProjectionCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("historical projection cancelled")
    }
}

impl std::error::Error for HistoricalProjectionCancelled {}

/// 一次历史投影的产物：记录在 `commit.upserts`，`report` 是 bake 与投影的计数。
#[derive(Debug, Clone)]
pub(crate) struct HistoricalProjection {
    /// 与 `project_geometry_delta(…, removals = [], publication = None, …)` 产出的提交逐位相同。
    /// Legacy 路整笔提交进 `ProjectionScope::Historical`；实时路只取 `upserts` 序列化。
    pub(crate) commit: ProjectionCommit,
    pub(crate) report: E3dPersistReport,
}

impl HistoricalProjection {
    /// 投影记录，按产出顺序（同一 `record_id` 可能出现多次，存储里后写覆盖先写）。
    pub(crate) fn records(&self) -> &[ProjectedGeometry] {
        &self.commit.upserts
    }

    pub(crate) fn into_records(self) -> Vec<ProjectedGeometry> {
        self.commit.upserts
    }
}

/// 历史快照的「bake + project」：Legacy 快照路（随后 `commit` 进 `ProjectionScope::Historical`）与
/// 实时历史路（直接序列化记录）共用这一个函数，两路的记录出自同一段代码（Requirement 6.15）。
/// - bake：逐个元素三角化、算内容寻址 `mesh_id`、把网格写进共享网格目录；历史不算房间归属（`rooms = None`）。
/// - project：`project_geometry_delta(…, removals = [], publication = None, owners)`，不产回执。
pub(crate) fn project_historical_records(
    dbnum: u32,
    source_sesno: u32,
    elements: Vec<GeneratedElement>,
    owners: &BTreeMap<(u32, u32), RefNo>,
    mesh_dir: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<HistoricalProjection> {
    let mut baked = Vec::with_capacity(elements.len());
    for element in elements {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(HistoricalProjectionCancelled.into());
        }
        baked.push(bake_element(element, mesh_dir, None)?);
    }
    let (commit, report) =
        project_geometry_delta(dbnum, source_sesno, baked, Vec::new(), None, owners)?;
    Ok(HistoricalProjection { commit, report })
}

/// 把一次增量折成投影存储要的一笔改动。
pub(crate) fn project_geometry_delta(
    dbnum: u32,
    source_sesno: u32,
    upserts: Vec<BakedElement>,
    removals: Vec<GeometryId>,
    publication: Option<&RootPublication>,
    owners: &BTreeMap<(u32, u32), RefNo>,
) -> anyhow::Result<(ProjectionCommit, E3dPersistReport)> {
    let mut report = E3dPersistReport::default();
    let mut commit = ProjectionCommit::default();
    // 一条 BRAN 的隐式管身是整段重写的：碰到的分支先清空旧管身，再插这一轮的。
    commit.tube_branch_resets = removals
        .iter()
        .chain(upserts.iter().map(|element| &element.geometry_id))
        .filter_map(|geometry_id| match geometry_id {
            GeometryId::ImpliedTube {
                container_refno, ..
            } => Some(container_refno.as_str()),
            GeometryId::Element { .. } => None,
        })
        .map(|value| parse_refno(value).map(|refno| (refno.word0, refno.word1)))
        .collect::<anyhow::Result<BTreeSet<_>>>()?
        .into_iter()
        .map(|(word0, word1)| RefNo::new(word0, word1))
        .collect();

    for geometry_id in &removals {
        let source = geometry_source_refno(geometry_id)?;
        commit
            .removals
            .push(geometry_record_id(geometry_id, source));
        report.removed += 1;
    }

    for element in upserts {
        let source_refno = geometry_source_refno(&element.geometry_id)?;
        let record_id = geometry_record_id(&element.geometry_id, source_refno);
        let ancestors = ancestor_chain(source_refno, owners)?;
        // 隐式管身只向 Plant UI 暴露一个变换，所以标准管身要把元素摆放与标准网格的
        let world_transform = persisted_world_transform(
            &element.geometry_id,
            element.primitive_instance.as_ref(),
            element.world,
        );
        note_mesh_write(&mut report, element.mesh_write);
        report.mesh_ids.insert(element.mesh_id.clone());

        let shape = match element.primitive_instance.as_ref() {
            Some(instance) => {
                report.shared_instances += 1;
                ProjectedShape::Canonical {
                    key: instance.key,
                    local_transform: instance.local_transform,
                    local_bounds: element
                        .local_bounds
                        .context("canonical primitive baked without local bounds")?,
                }
            }
            None => {
                report.baked_instances += 1;
                ProjectedShape::Baked
            }
        };
        let tube = match &element.geometry_id {
            GeometryId::ImpliedTube {
                route_ordinal,
                from_refno,
                to_refno,
                ..
            } => Some(ProjectedTube {
                route_ordinal: *route_ordinal,
                from: parse_refno(from_refno)?,
                to: parse_refno(to_refno)?,
                invalid: element.is_invalid_tubi,
            }),
            GeometryId::Element { .. } => None,
        };

        commit.upserts.push(ProjectedGeometry {
            record_id,
            geometry_id: element.geometry_id,
            source_refno,
            dbnum,
            source_sesno,
            noun: element.noun,
            mesh_id: element.mesh_id,
            world_transform,
            world_bounds: element.world_bounds,
            ancestors,
            shape,
            tube,
        });
        report.upserted += 1;
    }

    if let Some(publication) = publication {
        // 这一根「看得见的清单」：目标变了但清单逐位没变时，几何一条都不必重写。
        let (manifest_hash, geometry_count) = manifest_hash(&commit.upserts)?;
        if publication.projection_complete
            && publication
                .published
                .as_ref()
                .is_some_and(|published| published.manifest_hash == manifest_hash)
        {
            // 不可变目标变了，但这一根看得见的清单没变：只留回执，几何一条都不动。
            commit.tube_branch_resets.clear();
            commit.removals.clear();
            commit.upserts.clear();
            report.upserted = 0;
            report.removed = 0;
        }
        commit.receipt = Some((
            publication.root,
            RootReceipt {
                source_sesno,
                model_target: publication.model_target.clone(),
                manifest_hash,
                geometry_count,
                published_line_count: 0,
                published_via: "regen".into(),
                room: None,
            },
        ));
    }
    report.unique_meshes = report.mesh_ids.len();
    Ok((commit, report))
}

/// 一条投影记录在根回执清单里的那一格：`geometry_key → entry`。
/// 这是 `RootReceipt.manifest_hash` 的**配方**：重生成（[`project_geometry_delta`]）与刚体前移
pub(crate) fn manifest_entry(record: &ProjectedGeometry) -> anyhow::Result<(String, Value)> {
    let geometry_key = serde_json::to_string(&record.geometry_id)?;
    let mut entry = json!({
        "geometry_id": serde_json::to_value(&record.geometry_id)?,
        "mesh": record.mesh_id,
        "world": transform_value(record.world_transform),
        "noun": record.noun,
        "solid": true,
    });
    match (&record.tube, &record.shape) {
        (Some(tube), _) => {
            entry["route_ordinal"] = json!(tube.route_ordinal);
            entry["invalid"] = json!(tube.invalid);
        }
        (
            None,
            ProjectedShape::Canonical {
                key,
                local_transform,
                ..
            },
        ) => {
            entry["local"] = transform_value(*local_transform);
            entry["primitive_key"] = serde_json::to_value(key)?;
        }
        (None, ProjectedShape::Baked) => entry["booled"] = json!(true),
    }
    Ok((geometry_key, entry))
}

/// 一根记录的清单摘要与条目数。同一 `geometry_id` 只算一条（后者覆盖前者），与它取代的
/// 内联实现逐位相同。
pub(crate) fn manifest_hash(records: &[ProjectedGeometry]) -> anyhow::Result<(String, usize)> {
    manifest_hash_of(records)
}

/// [`manifest_hash`] 的借用形——同一份配方、同一个函数体，只是不要求记录连成一片。
pub(crate) fn manifest_hash_of<'a>(
    records: impl IntoIterator<Item = &'a ProjectedGeometry>,
) -> anyhow::Result<(String, usize)> {
    let mut entries = BTreeMap::<String, Value>::new();
    for record in records {
        let (key, entry) = manifest_entry(record)?;
        entries.insert(key, entry);
    }
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&entries)?));
    Ok((digest, entries.len()))
}

/// 一件几何落盘用的网格与内容键——[`bake_element`] 发布的就是这一份；粗网格回填
pub(crate) fn element_mesh(element: &GeneratedElement) -> anyhow::Result<(PlantMesh, String)> {
    match element.primitive_instance.as_ref() {
        Some(instance) => {
            let canonical = canonical_primitive_mesh(instance.key)?;
            let mesh = crate::fast_model::manifold_csg::manifold_to_plant_mesh(&*canonical);
            let mesh_id = canonical_mesh_id(instance.key, &mesh);
            Ok((mesh, mesh_id))
        }
        None => {
            let mesh = local_generated_mesh(element);
            let mesh_id = baked_mesh_id(&mesh);
            Ok((mesh, mesh_id))
        }
    }
}

pub(crate) fn local_generated_mesh(element: &GeneratedElement) -> PlantMesh {
    let inverse_world = element.world.inverse();
    let mut mesh = element.parts.as_deref().map_or_else(
        || {
            let local = element.solid.transform(&dmat4_to_affine4x3(inverse_world));
            crate::fast_model::manifold_csg::manifold_to_plant_mesh(&local)
        },
        |parts| {
            crate::fast_model::manifold_csg::manifolds_to_transformed_plant_mesh(
                parts,
                inverse_world,
            )
        },
    );
    // Catalogue parts are evaluated in world coordinates and localized here.
    for vertex in &mut mesh.vertices {
        if vertex.x.abs() < 1e-10 {
            vertex.x = 0.0;
        }
        if vertex.y.abs() < 1e-10 {
            vertex.y = 0.0;
        }
        if vertex.z.abs() < 1e-10 {
            vertex.z = 0.0;
        }
    }
    crate::fast_model::mesh_coplanar_clean::clean_coplanar_mesh_if_enabled(mesh)
}

/// 按路径 + 长度 + mtime + 会话记一个文件的身份。**只给模板** `attlib.dat`（静态文件，换版就是换文件）用；
/// dabacon 库文件的身份改走冻结锚 `frozen_source::model_file_identity`（ADR-089 D2）——E3D 每次会话都改写每个打开
pub(crate) fn model_file_identity_digest(path: &Path, session: u32) -> anyhow::Result<String> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("read model target identity {}", path.display()))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut digest = Sha256::new();
    digest.update(canonical.to_string_lossy().as_bytes());
    digest.update(metadata.len().to_le_bytes());
    digest.update(modified.to_le_bytes());
    digest.update(session.to_le_bytes());
    Ok(hex::encode(digest.finalize()))
}

pub(crate) fn persisted_world_transform(
    geometry_id: &GeometryId,
    primitive: Option<&e3d_model::primitive_instance::PrimitiveInstance>,
    world: DMat4,
) -> DMat4 {
    if matches!(geometry_id, GeometryId::ImpliedTube { .. }) {
        primitive
            .map(|instance| world * instance.local_transform)
            .unwrap_or(world)
    } else {
        world
    }
}

/// Full generation must never regress the projection. With the source pinned to
/// the file's latest session this only trips when the file itself was rolled
pub(crate) async fn ensure_not_older_than_persisted(dbnum: u32, source_sesno: u32) -> anyhow::Result<()> {
    let projected = ModelMemoryStore::global().published_sesno(ProjectionScope::Current, dbnum);
    anyhow::ensure!(
        session_not_stale(projected, source_sesno),
        "stale e3d-model session {source_sesno} cannot overwrite projected session {}",
        projected.unwrap_or_default()
    );
    Ok(())
}

/// An explicit window target that is older than what is already projected has
/// been superseded (ADR-054 constraint 5): the caller settles it as covered.
pub(crate) async fn persisted_session_newer_than(
    dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<Option<u32>> {
    Ok(ModelMemoryStore::global()
        .published_sesno(ProjectionScope::Current, dbnum)
        .filter(|projected| *projected > target_sesno))
}

pub(crate) fn session_not_stale(persisted: Option<u32>, source_sesno: u32) -> bool {
    persisted.is_none_or(|sesno| source_sesno >= sesno)
}

pub(crate) fn increment_failure_count(report: &IncrementReport) -> usize {
    report.regen_failed.len()
        + report.derived_failed.len()
        + report.unresolved.len()
        + report.derived_stale_unreadable.len()
}

pub(crate) fn note_mesh_write(report: &mut E3dPersistReport, outcome: MeshWrite) {
    match outcome {
        MeshWrite::Written => report.mesh_written += 1,
        MeshWrite::Reused => report.mesh_reused += 1,
        MeshWrite::Repaired => report.mesh_repaired += 1,
    }
}

pub(crate) fn scan_index(path: &Path, sesno: Option<u32>) -> anyhow::Result<SourceIndex> {
    let mut engine = match sesno {
        Some(value) => ReadOnlyEngine::open_at(path, value),
        None => ReadOnlyEngine::open(path),
    }?;
    let mut indexed = BTreeSet::new();
    let mut owners = BTreeMap::new();
    let mut locations = BTreeMap::new();
    let mut noun_hashes = HashMap::new();
    for element in engine.scan_elements(ScanTier::Header)? {
        let element = element?;
        indexed.insert((element.refno.word0, element.refno.word1));
        owners.insert((element.refno.word0, element.refno.word1), element.owner);
        locations.insert(
            (element.refno.word0, element.refno.word1),
            (element.page_no, element.offset_words),
        );
        noun_hashes.insert(
            (element.refno.word0, element.refno.word1),
            element.noun_hash,
        );
    }
    let roots = owners
        .iter()
        .filter_map(|(&(word0, word1), &owner)| {
            let refno = RefNo::new(word0, word1);
            (owner == refno || !owner.is_valid() || !indexed.contains(&(owner.word0, owner.word1)))
                .then_some(refno)
        })
        .collect();
    Ok(SourceIndex {
        dbnum: engine.descriptor().db_mark,
        db_type: engine.descriptor().db_type_name().unwrap_or_default(),
        roots,
        owners: Arc::new(owners),
        locations: Arc::new(locations),
        noun_hashes: Arc::new(noun_hashes),
    })
}

/// `scan_index` 的进程内缓存：键 = (canonical 路径, 文件戳, sesno)。
/// 2026-11-25 实测，`live_ams7997_source_index_resident_memory`）：ams7997（17 万元素）15 MiB，
pub(crate) fn scan_index_cached(path: &Path, sesno: Option<u32>) -> anyhow::Result<SourceIndex> {
    use std::sync::Mutex;

    #[derive(Clone, PartialEq)]
    struct ScanStamp {
        file_index: u64,
        volume_serial: u32,
        len: u64,
        modified: Option<std::time::SystemTime>,
    }

    #[derive(Clone, PartialEq, Eq)]
    struct PinnedIndexAnchor {
        session_page: (u16, u32),
        index_root: (u16, u32),
        session_page_sha256: [u8; 32],
        index_root_sha256: [u8; 32],
    }

    struct CachedScan {
        path: PathBuf,
        stamp: ScanStamp,
        sesno: Option<u32>,
        anchor: Option<PinnedIndexAnchor>,
        index: SourceIndex,
    }

    fn pinned_index_anchor(path: &Path, sesno: u32) -> anyhow::Result<PinnedIndexAnchor> {
        let mut view = DbView::open_at(path, e3d_io::session::SessionSelector::Exact(sesno))
            .with_context(|| format!("读取 {} 会话 {sesno} 索引锚点失败", path.display()))?;
        let session_page = view.session().page;
        let index_root = view.session().index_root;
        let session_sha: [u8; 32] = {
            let bytes = view
                .pages_mut()
                .get(session_page)
                .with_context(|| format!("读取 {} 会话 {sesno} 会话页失败", path.display()))?;
            Sha256::digest(bytes).into()
        };
        let index_sha: [u8; 32] = {
            let bytes = view
                .pages_mut()
                .get(index_root)
                .with_context(|| format!("读取 {} 会话 {sesno} 索引根页失败", path.display()))?;
            Sha256::digest(bytes).into()
        };
        Ok(PinnedIndexAnchor {
            session_page: (session_page.ext, session_page.page),
            index_root: (index_root.ext, index_root.page),
            session_page_sha256: session_sha,
            index_root_sha256: index_sha,
        })
    }

    static CACHE: OnceLock<Mutex<VecDeque<CachedScan>>> = OnceLock::new();

    #[cfg(unix)]
    let stamp = {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("盖戳索引扫描 {}", path.display()))?;
        use std::os::unix::fs::MetadataExt;
        ScanStamp {
            file_index: metadata.ino(),
            volume_serial: metadata.dev() as u32,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    };
    #[cfg(windows)]
    let stamp = {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("盖戳索引扫描 {}", path.display()))?;
        use std::os::windows::fs::MetadataExt;
        ScanStamp {
            file_index: metadata.file_index().unwrap_or_default(),
            volume_serial: metadata.volume_serial_number().unwrap_or_default(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    };
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    let append_candidate: Option<(PinnedIndexAnchor, SourceIndex)> = {
        let guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = guard
            .iter()
            .find(|entry| entry.path == canonical && entry.stamp == stamp && entry.sesno == sesno)
        {
            return Ok(hit.index.clone());
        }
        // E3D 追加新会话只增长文件长度；固定历史会话 `Some(s)` 若文件同 ID 且变长、且其会话页与索引根页未变，直接复用。
        sesno.and(
            guard
                .iter()
                .find(|entry| {
                    entry.path == canonical
                        && entry.sesno == sesno
                        && entry.stamp.file_index == stamp.file_index
                        && entry.stamp.volume_serial == stamp.volume_serial
                        && stamp.len > entry.stamp.len
                        && entry.anchor.is_some()
                })
                .and_then(|entry| {
                    entry
                        .anchor
                        .as_ref()
                        .map(|anchor| (anchor.clone(), entry.index.clone()))
                }),
        )
    };
    if let (Some(pinned_sesno), Some((expected_anchor, cached_index))) = (sesno, append_candidate)
        && pinned_index_anchor(path, pinned_sesno).ok().as_ref() == Some(&expected_anchor)
    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.iter_mut().find(|entry| {
            entry.path == canonical
                && entry.sesno == sesno
                && entry.anchor.as_ref() == Some(&expected_anchor)
        }) {
            entry.stamp = stamp;
        }
        return Ok(cached_index);
    }
    let scanned = scan_index(path, sesno)?;
    let anchor = sesno.and_then(|s| pinned_index_anchor(path, s).ok());
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|entry| !(entry.path == canonical && entry.sesno == sesno));
    guard.push_back(CachedScan {
        path: canonical,
        stamp,
        sesno,
        anchor,
        index: scanned.clone(),
    });
    while guard.len() > 6 {
        guard.pop_front();
    }
    Ok(scanned)
}

/// 面板工件的「子树内容签名」上下文：一库一份，owners 求逆出 children 后 DFS 收子树，
/// 再对子树每个 refno 的 (page_no, offset_words) 定序摘要。位置=E3D 版本戳，见
/// （room_resident::plan_panel_preload_entries）用同一份实现，键才能对得上。
pub(crate) struct PanelSignatureIndex {
    pub(crate) locations: Arc<BTreeMap<(u32, u32), (u32, u32)>>,
    pub(crate) children: HashMap<(u32, u32), Vec<(u32, u32)>>,
}

/// 子树比这个还大就不是面板量级了——不为它出签名（防一根巨型 SITE 触发全库 DFS）。
pub(crate) const PANEL_SIGNATURE_MAX_SUBTREE: usize = 8192;

/// 签名方案的版本：算法或覆盖口径一动，所有旧工件键自然对不上、按 miss 退化。
pub(crate) const PANEL_SIGNATURE_SCHEME: &str = "panelsig-v1";

impl PanelSignatureIndex {
    pub(crate) fn from_index(index: &SourceIndex) -> Self {
        // children 只喂 DFS 挂起集——产物是 BTreeSet 与定序摘要，与入栈顺序无关，
        let mut children: HashMap<(u32, u32), Vec<(u32, u32)>> =
            HashMap::with_capacity(index.owners.len());
        for (&key, &owner) in index.owners.iter() {
            let parent = (owner.word0, owner.word1);
            if parent != key && owner.is_valid() {
                children.entry(parent).or_default().push(key);
            }
        }
        Self {
            locations: Arc::clone(&index.locations),
            children,
        }
    }

    /// root 的子树集合 + 签名。子树超上限或元素缺位置（索引不该缺，缺了按损坏处理）
    /// 返回 `None`——调用方退回「没有签名」的 miss 路径，语义与今天全失效一致。
    pub(crate) fn subtree_with_signature(
        &self,
        root: RefNo,
    ) -> Option<(BTreeSet<(u32, u32)>, String)> {
        let mut subtree = BTreeSet::new();
        let mut stack = vec![(root.word0, root.word1)];
        while let Some(key) = stack.pop() {
            if !subtree.insert(key) {
                continue;
            }
            if subtree.len() > PANEL_SIGNATURE_MAX_SUBTREE {
                return None;
            }
            if let Some(kids) = self.children.get(&key) {
                stack.extend(kids.iter().copied());
            }
        }
        let mut digest = Sha256::new();
        for &key in &subtree {
            let (page, offset) = *self.locations.get(&key)?;
            digest.update(key.0.to_le_bytes());
            digest.update(key.1.to_le_bytes());
            digest.update(page.to_le_bytes());
            digest.update(offset.to_le_bytes());
        }
        Some((subtree, hex::encode(digest.finalize())))
    }
}

/// 工件键里签名那一段的组装：`{版本}:{依赖摘要}:{子树摘要}`。依赖摘要由 preload 侧按
/// 依赖文件变了（含同会话恢复的极端情况，令牌里带文件身份锚）整条键就换。
pub(crate) fn panel_signature_input(deps_digest: &str, subtree_signature: &str) -> String {
    format!("{PANEL_SIGNATURE_SCHEME}:{deps_digest}:{subtree_signature}")
}

/// 依赖摘要：`dep_tokens` 里去掉 `own_dbnum` 那个文件自己的令牌，其余令牌 + DICT 身份
/// 定序摘要。两侧（preload 的计划与回执）喂同一份字符串，键才配得平。
pub(crate) fn panel_deps_digest(
    dep_tokens: &[String],
    dict_identities: &std::collections::HashMap<u32, String>,
    own_dbnum: u32,
) -> String {
    let mut deps: Vec<&String> = dep_tokens
        .iter()
        .filter(|token| {
            aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)
                .map(|source| source.dbnum() as u32 != own_dbnum)
                .unwrap_or(true)
        })
        .collect();
    deps.sort();
    let mut digest = Sha256::new();
    for token in deps {
        digest.update(token.as_bytes());
        digest.update(b"\n");
    }
    let mut dict: Vec<_> = dict_identities.iter().collect();
    dict.sort();
    for (dbnum, identity) in dict {
        digest.update(dbnum.to_le_bytes());
        digest.update(identity.as_bytes());
        digest.update(b"\n");
    }
    hex::encode(digest.finalize())
}

pub fn parse_refno(value: &str) -> anyhow::Result<RefNo> {
    let normalized = value.trim().trim_start_matches('=').replace('_', "/");
    let (word0, word1) = normalized
        .split_once('/')
        .with_context(|| format!("invalid refno {value}"))?;
    Ok(RefNo::new(word0.parse()?, word1.parse()?))
}

pub(crate) fn geometry_source_refno(id: &GeometryId) -> anyhow::Result<RefNo> {
    match id {
        GeometryId::Element { refno } => parse_refno(refno),
        GeometryId::ImpliedTube {
            container_refno, ..
        } => parse_refno(container_refno),
    }
}

pub(crate) fn ancestor_chain(refno: RefNo, owners: &BTreeMap<(u32, u32), RefNo>) -> anyhow::Result<Vec<i64>> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut current = refno;
    loop {
        if !seen.insert((current.word0, current.word1)) {
            bail!("OWNER cycle at {current}");
        }
        chain.push((((current.word0 as u64) << 32) | current.word1 as u64) as i64);
        let Some(&owner) = owners.get(&(current.word0, current.word1)) else {
            break;
        };
        if owner == current
            || !owner.is_valid()
            || !owners.contains_key(&(owner.word0, owner.word1))
        {
            break;
        }
        current = owner;
    }
    Ok(chain)
}

/// 一个 f32 进 JSON 数值，**不放大精度**。
/// `0.10000000149011612`——20 个字符里 12 个是 f32 根本没有的位数。这些位不是精度，是
/// （2026-09-14 AMS 7997 真写 RocksDB 实测 `commit(ms) ≈ 37.5 + 0.231 × sql_KB`，R²=0.84）。
pub(crate) fn f32_value(value: f32) -> Value {
    json!(value.to_string().parse::<f64>().unwrap_or(value as f64))
}

/// [`f32_value`] 的定长数组版：坐标、包围盒角点、四元数都走它。
pub(crate) fn f32_values<const N: usize>(values: [f32; N]) -> Value {
    Value::Array(values.into_iter().map(f32_value).collect())
}

/// 一个 f64 变换落库的那份 f32 `Transform`：f64 里分解、各分量折成 f32。[`transform_value`] 把它写进库，
/// 整库重算 / 从零初始化读回来的就是它；房间判定的「网格 → 世界」（`room_model::projected_mesh_to_world`）也从
pub(crate) fn persisted_transform(matrix: DMat4) -> bevy_transform::components::Transform {
    let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
    bevy_transform::components::Transform {
        translation: translation.as_vec3(),
        rotation: rotation.as_quat(),
        scale: scale.as_vec3(),
    }
}

pub(crate) fn transform_value(matrix: DMat4) -> Value {
    let transform = persisted_transform(matrix);
    json!({
        "translation": f32_values(transform.translation.to_array()),
        "rotation": f32_values(transform.rotation.to_array()),
        "scale": f32_values(transform.scale.to_array())
    })
}

pub(crate) fn point3(point: &parry3d::math::Point<f32>) -> [f32; 3] {
    [point.x, point.y, point.z]
}

