//! 只读。预览与复算使用同一空间版本，源侧始终限定到当前管段。
use super::{ProjectReq, SpatialApiError, query_branch, resolve_identity};
use crate::{ApiError, AppState};
use aios_core::RefU64;
use aios_database::spatial::{aabb_tree, branch_structure as spatial, query::ElementAttributes};
use aios_surface_clearance::{self as mesh, LeafMesh, LeafRow, WorldBounds as Bounds};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
    sync::Arc,
};

type Id = RefU64;
type V = [f32; 3];
type Session = HashMap<u32, i64>;
type Attrs = Arc<dyn ElementAttributes>;
const BATCH: usize = 8;
const LIMIT: usize = 4096;

#[derive(Debug, Deserialize, PartialEq, Eq, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Preview,
    Exact,
}
#[derive(Deserialize)]
pub(crate) struct Request {
    #[serde(flatten)]
    identity: ProjectReq,
    source_refno: String,
    phase: Phase,
    radius_mm: f32,
    #[serde(default = "default_angle")]
    angle_deg: f64,
    #[serde(default)]
    snapshot: Option<String>,
    #[serde(default)]
    offset: usize,
}
fn default_angle() -> f64 {
    5.
}
#[derive(Serialize, Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Wall,
    Column,
    Beam,
    Above,
    Below,
    Unclassified,
}
#[derive(Serialize, Clone, Debug)]
struct Reading {
    kind: Kind,
    target: String,
    noun: String,
    spec: i64,
    pending: bool,
    distance_mm: f32,
    from: V,
    to: V,
    intersects: bool,
    witness: &'static str,
}
#[derive(Serialize, Clone)]
struct Segment {
    key: String,
    order: u32,
    noun: String,
    start: V,
    end: V,
    readings: Vec<Reading>,
    warnings: Vec<String>,
    excluded: usize,
}
#[derive(Serialize)]
pub(crate) struct Response {
    unit: &'static str,
    phase: Phase,
    branch: String,
    snapshot: String,
    total: usize,
    offset: usize,
    next: Option<usize>,
    segments: Vec<Segment>,
    truncated: bool,
    warnings: Vec<String>,
}
#[derive(Clone)]
struct Target {
    id: Id,
    noun: String,
    spec: i64,
    kind: Kind,
    bounds: Bounds,
}
impl Target {
    fn pending(&self) -> bool {
        self.spec == 0 || self.kind == Kind::Unclassified
    }
    fn reading(
        &self,
        kind: Kind,
        from: V,
        to: V,
        distance_mm: f32,
        intersects: bool,
        witness: &'static str,
    ) -> Reading {
        Reading {
            kind,
            target: self.id.to_string(),
            noun: self.noun.clone(),
            spec: self.spec,
            pending: self.pending(),
            distance_mm,
            from,
            to,
            intersects,
            witness,
        }
    }
}
fn id(s: &str) -> Option<Id> {
    Id::from_str(s).ok().filter(Id::is_valid)
}
fn axis_kind(dir: Option<[f64; 3]>, angle: f64) -> Kind {
    let Some([_, _, z]) = dir else {
        return Kind::Unclassified;
    };
    let inclination = z.abs().clamp(0., 1.).acos().to_degrees();
    if inclination <= angle && inclination < 45. {
        Kind::Column
    } else if 90. - inclination <= angle && inclination > 45. {
        Kind::Beam
    } else {
        Kind::Unclassified
    }
}
fn classify(
    attrs: &dyn ElementAttributes,
    id: Id,
    noun: &str,
    angle: f64,
    axis: impl FnOnce() -> Option<[f64; 3]>,
) -> Kind {
    match noun {
        "COLU" | "COLUMN" => Kind::Column,
        "BEAM" => Kind::Beam,
        "FLOOR" | "SLAB" => Kind::Above,
        "WALL" | "GWALL" | "STWALL" | "CWALL" => Kind::Wall,
        "SCTN" | "GENSEC" => axis_kind(axis(), angle),
        "PANE" => {
            let mut current = id;
            for _ in 0..32 {
                let Some(parent) = attrs.owner_of(current) else {
                    break;
                };
                match attrs.noun_of(parent).as_deref() {
                    Some("WALL" | "GWALL" | "STWALL" | "CWALL") => return Kind::Wall,
                    Some("SLAB" | "FLOOR") => return Kind::Above,
                    Some("SITE" | "ZONE") | None => break,
                    _ => current = parent,
                }
            }
            Kind::Unclassified
        }
        _ => Kind::Unclassified,
    }
}
fn bounds(leaves: &[LeafMesh]) -> Option<Bounds> {
    let mut b = *leaves.first()?.aabb();
    for l in &leaves[1..] {
        for i in 0..3 {
            b.mins[i] = b.mins[i].min(l.aabb().mins[i]);
            b.maxs[i] = b.maxs[i].max(l.aabb().maxs[i]);
        }
    }
    Some(b)
}
fn points(a: &Bounds, b: &Bounds) -> (V, V) {
    let mut p = [0.; 3];
    let mut q = p;
    for i in 0..3 {
        let x = (a.mins[i].max(b.mins[i]) + a.maxs[i].min(b.maxs[i])) * 0.5;
        p[i] = x.clamp(a.mins[i], a.maxs[i]);
        q[i] = x.clamp(b.mins[i], b.maxs[i]);
    }
    (p, q)
}
fn estimated(a: &Bounds, t: &Target) -> Option<Reading> {
    let b = &t.bounds;
    let (p, q) = points(a, b);
    let mut k = t.kind;
    if k == Kind::Above {
        if p[0] != q[0] || p[1] != q[1] {
            return None;
        }
        if b.mins.z + b.maxs.z < a.mins.z + a.maxs.z {
            k = Kind::Below;
        }
    }
    Some(t.reading(k, p, q, mesh::aabb_min_distance(a, b), false, "bounds"))
}
#[derive(Default)]
struct Ranked {
    best: BTreeMap<(bool, Kind), Reading>,
    risks: BTreeMap<(Kind, String), Reading>,
}
impl Ranked {
    fn offer(&mut self, r: Reading, radius: f32) {
        if !r.distance_mm.is_finite() || r.distance_mm > radius {
            return;
        }
        if r.pending && r.intersects {
            self.risks.insert((r.kind, r.target.clone()), r.clone());
        }
        let key = (r.pending, r.kind);
        if self
            .best
            .get(&key)
            .is_none_or(|b| (r.distance_mm, &r.target) < (b.distance_mm, &b.target))
        {
            self.best.insert(key, r);
        }
    }
    fn threshold(&self, t: &Target, radius: f32) -> f32 {
        let bound = |k| {
            self.best
                .get(&(t.pending(), k))
                .map_or(radius, |r| r.distance_mm)
        };
        if t.kind == Kind::Above {
            bound(Kind::Above).max(bound(Kind::Below))
        } else {
            bound(t.kind)
        }
    }
    fn finish(mut self) -> Vec<Reading> {
        let mut result = Vec::new();
        for r in self.best.into_values() {
            self.risks.remove(&(r.kind, r.target.clone()));
            result.push(r);
        }
        result.extend(self.risks.into_values());
        result
    }
}
fn exact(
    source: &[LeafMesh],
    targets: &[LeafMesh],
    t: &Target,
    radius: f32,
    rank: &mut Ranked,
    issues: &mut Vec<String>,
) {
    let out = mesh::surface_clearance(
        source,
        targets,
        mesh::SurfaceClearanceOptions {
            max_distance: radius,
            perpendicular: false,
        },
    );
    for msg in out.warnings {
        if !msg.contains("beyond_max_distance") {
            issues.push(format!("{} {msg}", t.id));
        }
    }
    let Some(hit) = out.hit else { return };
    if t.kind != Kind::Above || hit.intersects {
        let kind = if t.kind == Kind::Above
            && targets[hit.target_leaf].aabb().center().z
                < source[hit.source_leaf].aabb().center().z
        {
            Kind::Below
        } else {
            t.kind
        };
        rank.offer(
            t.reading(
                kind,
                hit.source_point.into(),
                hit.target_point.into(),
                hit.distance,
                hit.intersects,
                hit.witness,
            ),
            radius,
        );
        return;
    }
    let gaps = mesh::branch_slab::measure(source, targets);
    for (kind, gap) in [(Kind::Above, gaps.above), (Kind::Below, gaps.below)] {
        if let Some(g) = gap {
            rank.offer(
                t.reading(
                    kind,
                    g.from,
                    g.to,
                    g.distance,
                    g.distance == 0.,
                    "vertical-projection",
                ),
                radius,
            )
        }
    }
}
fn current(row: &LeafRow, attrs: &dyn ElementAttributes, sessions: &Session) -> bool {
    id(&row.refno)
        .and_then(|r| attrs.dbnum_of(r))
        .and_then(|n| sessions.get(&n))
        .is_some_and(|s| Some(*s) == row.model_sesno)
}
fn load(
    rows: &[LeafRow],
    attrs: &dyn ElementAttributes,
    sessions: &Session,
) -> Result<Vec<LeafMesh>, String> {
    if rows.is_empty() {
        return Err("无已建模网格".into());
    }
    if rows.iter().any(|r| !current(r, attrs, sessions)) {
        return Err("模型会话缺失或已变化".into());
    }
    let mut warnings = vec![];
    let result =
        mesh::build_leaf_meshes(rows, &aios_database::options::meshes_dir(), &mut warnings);
    if result.len() != rows.len() || !warnings.is_empty() {
        return Err("网格缺失或变换无效".into());
    }
    Ok(result)
}
type Tube = (Id, Id, u32);

fn load_segment_meshes<'a>(
    by_key: &'a HashMap<String, LeafRow>,
    by_member: &'a HashMap<Id, Vec<LeafRow>>,
    slots: &HashMap<Tube, String>,
    member: Option<Id>,
    tube: Option<Tube>,
) -> &'a [LeafRow] {
    if let Some(t) = tube {
        return slots
            .get(&t)
            .filter(|key| !key.is_empty())
            .and_then(|key| by_key.get(key))
            .map(std::slice::from_ref)
            .unwrap_or_default();
    }
    member
        .and_then(|m| by_member.get(&m))
        .map(Vec::as_slice)
        .unwrap_or_default()
}
#[derive(Deserialize)]
struct Slot {
    key: String,
    src: Option<String>,
    dst: Option<String>,
    ordinal: Option<u32>,
    invalid: bool,
}
async fn tube_keys(branch: Id) -> Result<HashMap<Tube, String>, ApiError> {
    tube_keys_in(&aios_core::SUL_DB, branch).await
}
async fn tube_keys_in(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    branch: Id,
) -> Result<HashMap<Tube, String>, ApiError> {
    let sql = format!(
        "SELECT type::string(id) AS key, record::id(leave) AS src, record::id(arrive) AS dst, route_ordinal AS ordinal, invalid ?? false AS invalid, id AS record_order FROM tubi_relate WHERE in = pe:⟨{branch}⟩ ORDER BY record_order;"
    );
    let mut r = db
        .query(sql)
        .await
        .map_err(|e| ApiError::from_domain(e.into()))?;
    let slots: Vec<Slot> = r.take(0).map_err(|e| ApiError::from_domain(e.into()))?;
    Ok(index_slots(slots))
}
fn index_slots(slots: Vec<Slot>) -> HashMap<Tube, String> {
    let mut result = HashMap::new();
    let mut counts = HashMap::new();
    for s in slots {
        let (Some(a), Some(b)) = (s.src.as_deref().and_then(id), s.dst.as_deref().and_then(id))
        else {
            continue;
        };
        let n = counts.entry((a, b)).or_insert(0);
        let key = (a, b, s.ordinal.unwrap_or(*n));
        *n += 1;
        if !s.invalid && result.insert(key, s.key).is_some() {
            result.insert(key, String::new());
        }
    }
    result
}
async fn stamp(
    attrs: &dyn ElementAttributes,
    branch: Id,
    radius: f32,
    angle: f64,
) -> Result<String, ApiError> {
    let (epoch, date) = aabb_tree::read_db_spatial_epoch_stamp()
        .await
        .map_err(ApiError::from_domain)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        branch.0,
        attrs.lineage_epoch(),
        epoch,
        date,
        radius.to_bits(),
        angle.to_bits(),
    )
        .hash(&mut h);
    Ok(format!("{:016x}", h.finish()))
}
fn stale() -> SpatialApiError {
    ApiError::conflict("模型版本变化，请重新计算沿线净距").into()
}
fn task_error(e: tokio::task::JoinError) -> ApiError {
    ApiError::from_domain(anyhow::anyhow!("沿线净距计算中断 {e}"))
}
pub(crate) async fn spatial_branch_structure(
    State(state): State<AppState>,
    Json(input): Json<Request>,
) -> Result<Json<Response>, SpatialApiError> {
    resolve_identity(&state, &input.identity)?;
    let source =
        id(&input.source_refno).ok_or_else(|| ApiError::bad_request("请选择管道或管件"))?;
    if !input.radius_mm.is_finite()
        || input.radius_mm <= 0.
        || input.radius_mm > 100000.
        || !(0.0..=45.).contains(&input.angle_deg)
        || (input.phase == Phase::Preview && input.offset != 0)
    {
        return Err(
            ApiError::bad_request("半径应在 0 至 100000 mm 之间，轴线容差为 0 至 45 度").into(),
        );
    }
    // 限制同时驻留的求解批次，断开请求后自动释放许可。
    static JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let _permit = JOBS.acquire().await.expect("static semaphore");
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: Attrs = service.clone();
    let branch = if attrs.noun_of(source).as_deref() == Some("BRAN") {
        source
    } else {
        attrs
            .branch_root_of(source)
            .ok_or_else(|| ApiError::precondition("选中构件不属于管道分支"))?
    };
    let snapshot = stamp(attrs.as_ref(), branch, input.radius_mm, input.angle_deg).await?;
    if input.phase == Phase::Exact && input.snapshot.as_deref() != Some(snapshot.as_str()) {
        return Err(stale());
    }
    let sessions: Session = service
        .metadata()
        .map_err(ApiError::from_domain)?
        .databases()
        .iter()
        .map(|db| (db.dbnum, i64::from(db.sesno)))
        .collect();
    let (route, _) = query_branch(branch).await?;
    if sessions.get(&route.source_version.dbnum).copied()
        != Some(i64::from(route.source_version.sesno))
    {
        return Err(stale());
    }
    let mut excluded = HashSet::from([branch]);
    let mut counts = HashMap::new();
    let mut segments = Vec::new();
    let mut warnings = Vec::new();
    let slots = tube_keys(branch).await?;
    for m in &route.result.members {
        let member = if m.refno.contains('~') {
            None
        } else {
            id(&m.refno)
        };
        if let Some(r) = member {
            excluded.insert(r);
        }
        let tube = if let Some((a, b)) = m.refno.split_once('~') {
            let end = |s: &str| {
                if matches!(s, "Head" | "Tail") {
                    Some(branch)
                } else {
                    id(s)
                }
            };
            let (Some(from), Some(to)) = (end(a), end(b)) else {
                warnings.push(format!("{} 直段端点未知", m.refno));
                continue;
            };
            let n = counts.entry((from, to)).or_insert(0u32);
            let key = (from, to, *n);
            *n += 1;
            Some(key)
        } else {
            None
        };
        let (start, end) = (m.start.map(|x| x as f32), m.end.map(|x| x as f32));
        if !start.iter().chain(end.iter()).all(|x| x.is_finite()) || start == end {
            warnings.push(format!("{} 零长度或无有效坐标，已跳过", m.refno));
            continue;
        }
        let key = if let Some((from, to, n)) = tube {
            format!("{branch}:{from}~{to}:{n}")
        } else {
            m.refno.clone()
        };
        segments.push((
            Segment {
                key,
                order: m.order,
                noun: m.noun.clone().unwrap_or_default(),
                start,
                end,
                readings: vec![],
                warnings: vec![],
                excluded: 0,
            },
            member,
            tube,
        ));
    }
    let total = segments.len();
    if total == 0 || input.offset >= total {
        return Err(ApiError::precondition("没有可计算的管段").into());
    }
    let from = input.offset;
    let end = if input.phase == Phase::Preview {
        total
    } else {
        (from + BATCH).min(total)
    };
    let rows = mesh::fetch_leaf_rows(&aios_core::SUL_DB, branch)
        .await
        .map_err(ApiError::from_domain)?;
    let local = attrs.clone();
    let vers = sessions.clone();
    let mut batch = tokio::task::spawn_blocking(move || {
        let mut out = vec![];
        let mut by_member = HashMap::<Id, Vec<LeafRow>>::new();
        let mut by_key = HashMap::new();
        for row in rows {
            if row.noun == "TUBI" {
                by_key.insert(row.key.clone(), row);
            } else if let Some(member) = id(&row.refno) {
                by_member.entry(member).or_default().push(row);
            }
        }
        for (mut segment, member, tube) in segments.into_iter().take(end).skip(from) {
            let records = load_segment_meshes(&by_key, &by_member, &slots, member, tube);
            let leaves = match load(records, local.as_ref(), &vers) {
                Ok(l) => l,
                Err(e) => {
                    segment.warnings.push(e);
                    vec![]
                }
            };
            let bbox = bounds(&leaves)
                .unwrap_or_else(|| Bounds::new(segment.start.into(), segment.start.into()));
            out.push((segment, leaves, bbox))
        }
        out
    })
    .await
    .map_err(task_error)?;
    let probes: Vec<_> = batch.iter().map(|s| s.2).collect();
    let (hits, truncated) = spatial::scan(&probes, input.radius_mm, &excluded).await?;
    let mut skipped = truncated;
    let resolver = crate::mbd::service().await?;
    let local = attrs.clone();
    let angle = input.angle_deg;
    let grouped = tokio::task::spawn_blocking(move || {
        let mut metadata = HashMap::new();
        let mut sets = HashMap::new();
        let mut groups = Vec::new();
        for list in hits {
            let mut group: HashMap<Id, Target> = HashMap::new();
            let mut excluded = HashSet::new();
            for e in list {
                let (spec, kind) = *metadata.entry(e.id).or_insert_with(|| {
                    let spec = local.spec_value_of(e.id);
                    if !matches!(spec, 0 | 5 | 6) {
                        return (spec, Kind::Unclassified);
                    }
                    let k = classify(local.as_ref(), e.id, &e.noun, angle, || {
                        let r = aios_database::model::service::parse_refno(
                            &e.id.to_string().replace('_', "/"),
                        )
                        .ok()?;
                        let set = sets
                            .entry(r.dbno())
                            .or_insert_with(|| resolver.build_set(r.dbno(), None).ok())
                            .as_ref()?;
                        crate::plines::section_direction(&set.element(r))
                    });
                    (spec, k)
                });
                if !matches!(spec, 0 | 5 | 6) {
                    excluded.insert(e.id);
                    continue;
                }
                let t = group.entry(e.id).or_insert_with(|| Target {
                    id: e.id,
                    noun: e.noun,
                    spec,
                    kind,
                    bounds: e.bounds,
                });
                for i in 0..3 {
                    t.bounds.mins[i] = t.bounds.mins[i].min(e.bounds.mins[i]);
                    t.bounds.maxs[i] = t.bounds.maxs[i].max(e.bounds.maxs[i]);
                }
            }
            groups.push((group.into_values().collect::<Vec<_>>(), excluded.len()));
        }
        groups
    })
    .await
    .map_err(task_error)?;
    let sessions = Arc::new(sessions);
    let mut cache: HashMap<Id, Result<Arc<Vec<LeafMesh>>, String>> = HashMap::new();
    for ((seg, src, a), (mut targets, excluded_count)) in batch.iter_mut().zip(grouped) {
        seg.excluded = excluded_count;
        if src.is_empty() {
            continue;
        }
        let mut rank = Ranked::default();
        let lower = |t: &Target| mesh::aabb_min_distance(a, &t.bounds);
        targets.sort_by(|x, y| {
            lower(x)
                .total_cmp(&lower(y))
                .then_with(|| x.id.0.cmp(&y.id.0))
        });
        let source = Arc::new(std::mem::take(src));
        for t in targets {
            if lower(&t) > rank.threshold(&t, input.radius_mm) + mesh::ERROR_BOUND_MM {
                continue;
            }
            if input.phase == Phase::Preview {
                if let Some(r) = estimated(a, &t) {
                    rank.offer(r, input.radius_mm)
                }
                continue;
            }
            if !cache.contains_key(&t.id) {
                if cache.len() >= LIMIT {
                    skipped = true;
                    seg.warnings.push("候选超限，请缩小范围".into());
                    break;
                }
                let rows = match mesh::fetch_leaf_rows(&aios_core::SUL_DB, t.id).await {
                    Ok(rows) => rows,
                    Err(_) => {
                        cache.insert(t.id, Err("读取目标网格记录失败".into()));
                        seg.warnings.push(format!("{} 读取目标网格记录失败", t.id));
                        continue;
                    }
                };
                let attrs = attrs.clone();
                let sessions = sessions.clone();
                let loaded = tokio::task::spawn_blocking(move || {
                    load(&rows, attrs.as_ref(), &sessions).map(Arc::new)
                })
                .await
                .map_err(task_error)?;
                cache.insert(t.id, loaded);
            }
            match &cache[&t.id] {
                Err(e) => seg.warnings.push(format!("{} {e}", t.id)),
                Ok(leaves) => {
                    let l = leaves.clone();
                    let s = source.clone();
                    let radius = input.radius_mm;
                    let (r, w) = tokio::task::spawn_blocking(move || {
                        let mut w = vec![];
                        exact(&s, &l, &t, radius, &mut rank, &mut w);
                        (rank, w)
                    })
                    .await
                    .map_err(task_error)?;
                    rank = r;
                    seg.warnings.extend(w);
                }
            }
        }
        seg.readings = rank.finish();
    }
    if !aios_database::spatial::state::current_state().is_ready()
        || stamp(attrs.as_ref(), branch, input.radius_mm, input.angle_deg).await? != snapshot
    {
        return Err(stale());
    }
    let segments = batch.into_iter().map(|x| x.0).collect();
    Ok(Json(Response {
        unit: "mm",
        phase: input.phase,
        branch: branch.to_string(),
        snapshot,
        total,
        offset: from,
        next: if input.phase == Phase::Preview {
            Some(0)
        } else {
            (end < total).then_some(end)
        },
        segments,
        truncated: skipped,
        warnings,
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn t(n: u32, spec: i64) -> Target {
        Target {
            id: Id::from_two_nums(10, n),
            noun: "WALL".into(),
            kind: Kind::Wall,
            spec,
            bounds: Bounds::new([0.; 3].into(), [1.; 3].into()),
        }
    }
    #[test]
    fn classification_respects_vertical_horizontal_and_skew() {
        assert_eq!(axis_kind(Some([0., 0., 1.]), 5.), Kind::Column);
        assert_eq!(axis_kind(Some([1., 0., 0.]), 5.), Kind::Beam);
        assert_eq!(axis_kind(Some([0.6, 0., 0.8]), 5.), Kind::Unclassified);
        assert_eq!(axis_kind(None, 5.), Kind::Unclassified);
    }
    #[test]
    fn fourth_target_can_win_and_unclassified_intersections_do_not_replace_it() {
        let mut rank = Ranked::default();
        for (i, s, d) in [
            (1, 5, 300.),
            (2, 5, 230.),
            (3, 6, 125.),
            (4, 5, 21.),
            (5, 0, 0.),
            (6, 0, 0.),
        ] {
            rank.offer(
                t(i, s).reading(Kind::Wall, [0.; 3], [d, 0., 0.], d, d == 0., "test"),
                5000.,
            );
        }
        assert_eq!(rank.threshold(&t(1, 5), 5000.), 21.);
        let hits = rank.finish();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].target, t(4, 5).id.to_string());
    }

    #[tokio::test]
    async fn stored_tube_identity_matches_exact_leaf_without_using_owner_geometry() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("along_tube_key").await.unwrap();
        let branch = id("24384/22726").unwrap();
        db.query(
            r#"
            CREATE tubi_relate:[pe:⟨24384_22726⟩,0] SET in=pe:⟨24384_22726⟩,
              out=inst_geo:my_tube, leave=pe:⟨24384_22733⟩, arrive=pe:⟨24384_22734⟩,
              route_ordinal=0, model_sesno=21;
            CREATE tubi_relate:[pe:⟨24384_22726⟩,1] SET in=pe:⟨24384_22726⟩,
              out=inst_geo:my_other_tube, leave=pe:⟨24384_22733⟩, arrive=pe:⟨24384_22734⟩,
              route_ordinal=1, model_sesno=21;
            CREATE tubi_relate:[pe:⟨24384_22726⟩,2] SET in=pe:⟨24384_22726⟩,
              out=inst_geo:bad_tube, invalid=true, leave=pe:⟨24384_22726⟩,
              arrive=pe:⟨24384_22727⟩, model_sesno=21;
        "#,
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let keys = tube_keys_in(&db, branch).await.unwrap();
        let rows = mesh::fetch_leaf_rows(&db, branch)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.key.clone(), r))
            .collect::<HashMap<_, _>>();
        assert_eq!(keys.len(), 2);
        let members = HashMap::new();
        for (n, hash) in [(0, "my_tube"), (1, "my_other_tube")] {
            let key = (id("24384/22733").unwrap(), id("24384/22734").unwrap(), n);
            let selected = load_segment_meshes(&rows, &members, &keys, None, Some(key));
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].insts[0].0, hash);
        }
        assert!(!keys.contains_key(&(branch, id("24384/22727").unwrap(), 0)));
    }

    #[test]
    fn slot_identity_covers_duplicate_endpoints_and_missing_historical_ordinal() {
        let a = Id::from_two_nums(24384, 22733);
        let b = Id::from_two_nums(24384, 22734);
        let slot = |n: Option<u32>, key: &str, invalid: bool| Slot {
            key: key.to_owned(),
            src: Some(a.to_string()),
            dst: Some(b.to_string()),
            ordinal: n,
            invalid,
        };
        let slots = index_slots(vec![
            slot(None, "x", false),
            slot(None, "y", false),
            slot(Some(3), "z", true),
        ]);
        assert_eq!(slots[&(a, b, 0)], "x");
        assert_eq!(slots[&(a, b, 1)], "y");
        assert!(!slots.contains_key(&(a, b, 3)));
        let duplicate = index_slots(vec![slot(Some(0), "x", false), slot(Some(0), "y", false)]);
        assert!(duplicate[&(a, b, 0)].is_empty());
    }
    #[test]
    fn projected_bounds_do_not_report_a_slab_side() {
        let mut t = t(8, 5);
        t.kind = Kind::Above;
        let src = Bounds::new([2., 2., 100.].into(), [3., 3., 110.].into());
        assert!(estimated(&src, &t).is_none());
    }
    #[test]
    fn segment_rank_matches_full_search_across_one_hundred_twenty_eight_segments() {
        for i in 0..128 {
            let mut rank = Ranked::default();
            let mut exhaustive = f32::INFINITY;
            let mut count = 0;
            for j in 0..128 {
                let target = t(j + 1, 5);
                let bound = (j * 2) as f32;
                let d = bound + ((i * 79 + j * 53 + 137) % 119) as f32;
                exhaustive = exhaustive.min(d);
                if bound > rank.threshold(&target, 5000.) {
                    continue;
                }
                count += 1;
                rank.offer(
                    target.reading(Kind::Wall, [0.; 3], [d, 0., 0.], d, false, "closest-points"),
                    5000.,
                );
            }
            assert!(count < 128);
            assert_eq!(rank.finish()[0].distance_mm, exhaustive);
        }
    }
}

// 仅显式提供已有实例记录和本机网格目录时读取，不初始化项目、不生成模型。
#[cfg(test)]
mod real_branch {
    use super::*;
    use serde_json::Value;

    fn decode(rows: &Value, dir: &std::path::Path) -> Vec<LeafMesh> {
        let records = rows
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, r)| LeafRow {
                key: format!("sample-{i}-{}", r["refno"].as_str().unwrap()),
                refno: r["refno"].as_str().unwrap().into(),
                noun: r["generic"].as_str().unwrap().into(),
                insts: r["insts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|inst| {
                        (
                            inst["geo_hash"].as_str().unwrap().to_owned(),
                            inst.get("transform").cloned(),
                        )
                    })
                    .collect(),
                world_trans: Some(r["world_trans"].clone()),
                model_sesno: None,
                placement_fingerprint: 0,
            })
            .collect::<Vec<_>>();
        let mut w = vec![];
        let leaves = mesh::build_leaf_meshes(&records, dir, &mut w);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(leaves.len(), records.len());
        leaves
    }
    #[test]
    #[ignore = "需要 AMS 样例的 BRANCH_STRUCTURE_FIXTURE 与 PLANT_MESH_DIR"]
    fn ams_segment_distances_and_profession_risks() {
        let data: Value = serde_json::from_slice(
            &std::fs::read(std::env::var_os("BRANCH_STRUCTURE_FIXTURE").unwrap()).unwrap(),
        )
        .unwrap();
        let dir = std::path::PathBuf::from(std::env::var_os("PLANT_MESH_DIR").unwrap());
        let src = decode(&data["24384/22726"], &dir);
        assert_eq!(src.len(), 9);
        assert_eq!(src.iter().filter(|s| s.noun == "TUBI").count(), 1);
        let walls = decode(&data["17496/105912"], &dir);
        let unknown = decode(&data["24381/1776"], &dir);
        let slab = decode(&data["17496/72729"], &dir);
        let target = |r: &str, k: Kind, spec: i64, m: &[LeafMesh]| Target {
            id: id(r).unwrap(),
            kind: k,
            spec,
            noun: if k == Kind::Wall {
                "WALL".into()
            } else {
                "FLOOR".into()
            },
            bounds: bounds(m).unwrap(),
        };
        let mut wall_min = f32::INFINITY;
        let mut floor_min = f32::INFINITY;
        let mut pending = false;
        let begin = std::time::Instant::now();
        for leaf in &src {
            let source = std::slice::from_ref(leaf);
            let mut rank = Ranked::default();
            let mut issues = vec![];
            for (name, kind, spec, meshes) in [
                ("17496/105912", Kind::Wall, 5, &walls),
                ("24381/1776", Kind::Wall, 0, &unknown),
                ("17496/72729", Kind::Above, 5, &slab),
            ] {
                exact(
                    source,
                    meshes,
                    &target(name, kind, spec, meshes),
                    5000.,
                    &mut rank,
                    &mut issues,
                );
            }
            assert!(issues.is_empty(), "{issues:?}");
            let hits = rank.finish();
            for h in hits {
                println!(
                    "{} {} {:?} {} {:.4} {}",
                    leaf.refno, leaf.noun, h.kind, h.target, h.distance_mm, h.witness
                );
                if h.pending {
                    assert_eq!(h.target, "24381_1776");
                    pending |= h.intersects;
                } else if h.kind == Kind::Wall {
                    assert_eq!(h.target, "17496_105912");
                    wall_min = wall_min.min(h.distance_mm);
                } else {
                    assert!(
                        (h.from[0] - h.to[0]).abs() < 0.001 && (h.from[1] - h.to[1]).abs() < 0.001
                    );
                    floor_min = floor_min.min(h.distance_mm);
                }
            }
        }
        println!(
            "9 段局部网格测量耗时 {:?}，墙 {wall_min}，楼板 {floor_min}，待核实相交 {pending}",
            begin.elapsed()
        );
        assert!(pending);
        assert!((wall_min - 128.44).abs() <= 0.5);
        assert!((floor_min - 450.).abs() <= 0.5);
    }
}
