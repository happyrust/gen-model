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

mod cache;
use cache::{Prepared, Stats, Work};
use std::time::Instant;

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
    #[serde(default)]
    debug: bool,
    #[serde(default)]
    measure_kinds: Option<Vec<Kind>>,
    #[serde(default)]
    disciplines: Option<Vec<Discipline>>,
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
#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Wall,
    Column,
    Beam,
    Above,
    Below,
    Unclassified,
}
#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Discipline {
    Civil,
    Structure,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
struct Scope {
    measure_kinds: Vec<Kind>,
    disciplines: Vec<Discipline>,
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            measure_kinds: vec![
                Kind::Wall,
                Kind::Column,
                Kind::Beam,
                Kind::Above,
                Kind::Below,
                Kind::Unclassified,
            ],
            disciplines: vec![
                Discipline::Civil,
                Discipline::Structure,
                Discipline::Pending,
            ],
        }
    }
}

impl Scope {
    fn new(kinds: Option<Vec<Kind>>, disciplines: Option<Vec<Discipline>>) -> Self {
        let mut scope = Self::default();
        if let Some(kinds) = kinds {
            scope.measure_kinds.retain(|kind| kinds.contains(kind));
        }
        if let Some(disciplines) = disciplines {
            scope
                .disciplines
                .retain(|discipline| disciplines.contains(discipline));
        }
        scope
    }

    fn accepts(&self, t: &Target) -> bool {
        let group = if t.pending() {
            Discipline::Pending
        } else if t.spec == 5 {
            Discipline::Civil
        } else {
            Discipline::Structure
        };
        self.disciplines.contains(&group)
    }

    // 楼板方向由真实投影确定，一块候选板可能在不同位置命中两侧。
    fn needs_mesh(&self, kind: Kind) -> bool {
        self.measure_kinds.contains(&kind)
            || (kind == Kind::Above && self.measure_kinds.contains(&Kind::Below))
    }

    fn snapshot(&self, version: &str) -> String {
        if self == &Self::default() {
            return version.to_owned();
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (version, self).hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

#[derive(Serialize, Clone, Debug)]
struct Reference {
    target: String,
    kind: Kind,
    spec: i64,
    pending: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
struct Basis {
    site: Option<String>,
    zone: Option<String>,
    source: &'static str,
    axis_from_vertical_deg: Option<f64>,
}
#[derive(Serialize)]
struct Coverage {
    complete: bool,
    measured_segments: usize,
    unavailable_segments: usize,
    clipped: bool,
}
#[derive(Serialize)]
struct Timing {
    prepare: f64,
    solve: f64,
    total: f64,
}
#[derive(Serialize, Clone, Debug)]
struct Reading {
    kind: Kind,
    target: String,
    noun: String,
    spec: i64,
    pending: bool,
    classification_basis: Basis,
    pending_reason: Option<String>,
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    references: Vec<Reference>,
    readings: Vec<Reading>,
    warnings: Vec<String>,
    excluded: usize,
}
#[derive(Serialize)]
pub(crate) struct Response {
    scope: Scope,
    model_snapshot: String,
    coverage: Coverage,
    skipped_members: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_stats: Option<Stats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing_ms: Option<Timing>,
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
    basis: Basis,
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
    fn reason(&self) -> Option<String> {
        let mut reasons = vec![];
        if self.spec == 0 {
            reasons.push(if self.basis.site.is_some() {
                "SITE 未匹配项目专业规则"
            } else {
                "无法追溯所属 SITE"
            })
        }
        if self.kind == Kind::Unclassified {
            reasons.push(match self.noun.as_str() {
                "PANE" => "未确认所属墙体或楼板",
                "SCTN" | "GENSEC" if self.basis.axis_from_vertical_deg.is_some() => {
                    "轴线倾斜超出容差"
                }
                "SCTN" | "GENSEC" => "缺少可靠直轴线或为曲线型材",
                _ => "类别未知",
            })
        }
        (!reasons.is_empty()).then(|| reasons.join("，"))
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
            classification_basis: self.basis.clone(),
            pending_reason: self.reason(),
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
/// 先筛专业再排名。仅作空间参照的类型保留预览最近候选的身份，不读目标网格、不产生距离。
fn configure_targets(
    segment: &mut Segment,
    targets: &mut Vec<Target>,
    bounds: &Bounds,
    scope: &Scope,
    radius: f32,
) {
    let mut refs = Ranked::default();
    targets.retain(|target| {
        if !scope.accepts(target) {
            segment.excluded += 1;
            return false;
        }
        if (!scope.measure_kinds.contains(&target.kind)
            || (target.kind == Kind::Above && !scope.measure_kinds.contains(&Kind::Below)))
            && let Some(r) = estimated(bounds, target)
            && !scope.measure_kinds.contains(&r.kind)
        {
            refs.offer(r, radius);
        }
        scope.needs_mesh(target.kind)
    });
    segment.references = refs
        .finish()
        .into_iter()
        .map(|r| Reference {
            kind: r.kind,
            target: r.target,
            pending: r.pending,
            spec: r.spec,
        })
        .collect();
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
#[cfg(test)]
fn exact(
    source: &[LeafMesh],
    targets: &[LeafMesh],
    t: &Target,
    radius: f32,
    rank: &mut Ranked,
    issues: &mut Vec<String>,
) {
    solve(source, targets, t, radius, rank, issues, None)
}
fn solve(
    source: &[LeafMesh],
    targets: &[LeafMesh],
    t: &Target,
    radius: f32,
    rank: &mut Ranked,
    issues: &mut Vec<String>,
    projection: Option<&std::sync::OnceLock<mesh::branch_slab::Projection>>,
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
    let gaps = match projection {
        Some(index) => index
            .get_or_init(|| mesh::branch_slab::Projection::new(targets))
            .measure(source),
        None => mesh::branch_slab::measure(source, targets),
    };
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
    identity: &crate::ServiceIdentity,
    attrs: &dyn ElementAttributes,
    branch: Id,
    radius: f32,
    angle: f64,
) -> Result<String, ApiError> {
    let (epoch, date) = aabb_tree::read_db_spatial_epoch_stamp()
        .await
        .map_err(ApiError::from_domain)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let lineage = attrs.lineage_epoch();
    if lineage == 0 {
        return Err(ApiError::service_unavailable(
            "spatial.session_unavailable",
            "项目版本暂不可用，请稍后重试",
        ));
    }
    (
        &identity.project,
        &identity.mdb,
        &identity.namespace,
        branch.0,
        lineage,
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
    let begin = Instant::now();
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
    let scope = Scope::new(input.measure_kinds, input.disciplines);
    let model_snapshot = stamp(
        &state.identity,
        attrs.as_ref(),
        branch,
        input.radius_mm,
        input.angle_deg,
    )
    .await?;
    let snapshot = scope.snapshot(&model_snapshot);
    if input.phase == Phase::Exact && input.snapshot.as_deref() != Some(snapshot.as_str()) {
        return Err(stale());
    }
    let mut stats = Stats::default();
    let plan = if let Some(existing) = cache::lookup(&snapshot) {
        stats.prepared_hit = true;
        existing
    } else {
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
        let mut warnings: Vec<String> = Vec::new();
        let mut skipped_members = Vec::new();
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
                skipped_members.push(format!("{} 零长度或无有效坐标，已跳过", m.refno));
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
                    references: vec![],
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
        let rows = mesh::fetch_leaf_rows(&aios_core::SUL_DB, branch)
            .await
            .map_err(ApiError::from_domain)?;
        let local = attrs.clone();
        let vers = sessions.clone();
        let batch = tokio::task::spawn_blocking(move || {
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
            for (mut segment, member, tube) in segments {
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
        let resolver = crate::mbd::service().await?;
        let local = attrs.clone();
        let angle = input.angle_deg;
        let grouped = tokio::task::spawn_blocking(move || {
            let mut metadata = HashMap::<Id, (i64, Kind, Basis)>::new();
            let mut sets = HashMap::new();
            let mut groups = Vec::new();
            for list in hits {
                let mut group: HashMap<Id, Target> = HashMap::new();
                let mut excluded = HashSet::new();
                for e in list {
                    let (spec, kind, basis) = metadata
                        .entry(e.id)
                        .or_insert_with(|| {
                            let spec = local.spec_value_of(e.id);
                            if !matches!(spec, 0 | 5 | 6) {
                                return (spec, Kind::Unclassified, Basis::default());
                            }
                            let mut axis = None;
                            let kind = classify(local.as_ref(), e.id, &e.noun, angle, || {
                                let r = aios_database::model::service::parse_refno(
                                    &e.id.to_string().replace('_', "/"),
                                )
                                .ok()?;
                                let set = sets
                                    .entry(r.dbno())
                                    .or_insert_with(|| resolver.build_set(r.dbno(), None).ok())
                                    .as_ref()?;
                                let dir = crate::plines::section_direction(&set.element(r))?;
                                axis = Some(dir[2].abs().clamp(0., 1.).acos().to_degrees());
                                Some(dir)
                            });
                            let basis = Basis {
                                site: local.ancestor_of_noun(e.id, "SITE").map(|(_, name)| name),
                                zone: local.ancestor_of_noun(e.id, "ZONE").map(|(_, name)| name),
                                source: match e.noun.as_str() {
                                    "SCTN" | "GENSEC" => "世界轴线",
                                    "PANE" => "属主类型",
                                    _ => "构件类型",
                                },
                                axis_from_vertical_deg: axis,
                            };
                            (spec, kind, basis)
                        })
                        .clone();
                    if !matches!(spec, 0 | 5 | 6) {
                        excluded.insert(e.id);
                        continue;
                    }
                    let t = group.entry(e.id).or_insert_with(|| Target {
                        basis,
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
        let work = batch
            .into_iter()
            .zip(grouped)
            .map(|((mut segment, source, bounds), (mut targets, n))| {
                segment.excluded = n;
                configure_targets(&mut segment, &mut targets, &bounds, &scope, input.radius_mm);
                let lower = |t: &Target| mesh::aabb_min_distance(&bounds, &t.bounds);
                targets.sort_by(|x, y| {
                    lower(x)
                        .total_cmp(&lower(y))
                        .then_with(|| x.id.0.cmp(&y.id.0))
                });
                Work {
                    segment,
                    source,
                    targets,
                    bounds,
                }
            })
            .collect();
        let fresh = Arc::new(Prepared {
            work,
            skipped: skipped_members,
            warnings,
            truncated,
            sessions,
        });
        cache::save(&snapshot, fresh.clone());
        fresh
    };
    let total = plan.work.len();
    let from = input.offset;
    if from >= total {
        return Err(ApiError::precondition("没有可计算的管段").into());
    }
    let end = if input.phase == Phase::Preview {
        total
    } else {
        (from + BATCH).min(total)
    };
    let prepared = Instant::now();
    let (mut segments, limited) = if input.phase == Phase::Preview {
        let mut list = Vec::with_capacity(total);
        for w in &plan.work {
            let mut seg = w.segment.clone();
            let mut rank = Ranked::default();
            stats.candidate_count += w.targets.len();
            if !w.source.is_empty() {
                for t in &w.targets {
                    if let Some(r) = estimated(&w.bounds, t) {
                        rank.offer(r, input.radius_mm)
                    }
                }
            }
            seg.readings = rank.finish();
            list.push(seg)
        }
        (list, false)
    } else {
        cache::batch(
            plan.clone(),
            attrs.clone(),
            &snapshot,
            from,
            end,
            input.radius_mm,
            &mut stats,
        )
        .await?
    };
    for segment in &mut segments {
        segment
            .readings
            .retain(|r| scope.measure_kinds.contains(&r.kind));
    }
    let skipped = plan.truncated || limited;
    let missing = segments.iter().filter(|s| !s.warnings.is_empty()).count();
    let mut warnings = plan.warnings.clone();
    warnings.extend_from_slice(&plan.skipped);
    if !aios_database::spatial::state::current_state().is_ready()
        || stamp(
            &state.identity,
            attrs.as_ref(),
            branch,
            input.radius_mm,
            input.angle_deg,
        )
        .await?
            != model_snapshot
    {
        return Err(stale());
    }

    stats.retained_bytes = cache::retained_bytes();
    let mut timing = Timing {
        prepare: prepared.duration_since(begin).as_secs_f64() * 1000.,
        solve: prepared.elapsed().as_secs_f64() * 1000.,
        total: 0.,
    };
    timing.total = begin.elapsed().as_secs_f64() * 1000.;
    Ok(Json(Response {
        scope,
        model_snapshot,
        skipped_members: plan.skipped.clone(),
        coverage: Coverage {
            complete: input.phase == Phase::Exact
                && !skipped
                && missing == 0
                && plan.warnings.is_empty(),
            measured_segments: if input.phase == Phase::Exact {
                segments.len() - missing
            } else {
                0
            },
            unavailable_segments: missing,
            clipped: skipped,
        },
        cache_stats: input.debug.then_some(stats),
        timing_ms: input.debug.then_some(timing),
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
            basis: Basis::default(),
            id: Id::from_two_nums(10, n),
            noun: "WALL".into(),
            kind: Kind::Wall,
            spec,
            bounds: Bounds::new([0.; 3].into(), [1.; 3].into()),
        }
    }
    #[test]
    fn filter_before_ranking_and_keep_context_out_of_exact_work() {
        let mut seg = Segment {
            key: "1_2".into(),
            noun: "BEND".into(),
            order: 0,
            start: [0.; 3],
            end: [1.; 3],
            warnings: vec![],
            readings: vec![],
            excluded: 0,
            references: vec![],
        };
        let mut beam = t(3, 5);
        beam.kind = Kind::Beam;
        let mut targets = vec![t(1, 6), t(2, 5), beam, t(4, 0)];
        let scope = Scope::new(Some(vec![Kind::Wall]), Some(vec![Discipline::Civil]));
        configure_targets(&mut seg, &mut targets, &t(5, 5).bounds, &scope, 5000.);
        assert_eq!(targets.iter().map(|t| t.spec).collect::<Vec<_>>(), [5]);
        assert_eq!(targets[0].id, t(2, 5).id);
        assert_eq!(seg.references.len(), 1);
        assert_eq!(seg.references[0].kind, Kind::Beam);
        assert_eq!(seg.excluded, 2);
        assert!(
            serde_json::to_value(&seg.references[0])
                .unwrap()
                .get("distance_mm")
                .is_none()
        );
    }

    #[test]
    fn query_scope_is_normalized_and_part_of_the_snapshot() {
        let defaults = Scope::new(None, None);
        assert_eq!(defaults.snapshot("v"), "v");
        let lower = Scope::new(Some(vec![Kind::Below]), None);
        assert!(lower.needs_mesh(Kind::Above));
        assert!(!lower.needs_mesh(Kind::Beam));
        assert_ne!(lower.snapshot("v"), "v");
        let other = Scope::new(Some(vec![Kind::Below, Kind::Below]), None);
        assert_eq!(lower.snapshot("v"), other.snapshot("v"));
        let pending = Scope::new(None, Some(vec![Discipline::Pending]));
        assert!(pending.accepts(&t(1, 0)));
        assert!(!pending.accepts(&t(2, 5)));
        assert_ne!(pending.snapshot("v"), defaults.snapshot("v"));
        assert!(!Scope::new(Some(vec![]), None).needs_mesh(Kind::Wall));
        assert!(!Scope::new(None, Some(vec![])).accepts(&t(2, 5)));
    }

    #[test]
    fn formal_column_and_beam_are_disjoint_from_unresolved_candidates() {
        for (i, axis, expected) in [
            (1, [0., 0., 1.], Kind::Column),
            (2, [1., 0., 0.], Kind::Beam),
        ] {
            let mut rank = Ranked::default();
            for (spec, gap) in [(5, 16.), (6, 8.), (0, 0.)] {
                let mut target = t(i * 100 + spec as u32, spec);
                target.kind = axis_kind(Some(axis), 5.);
                target.noun = "SCTN".into();
                target.basis.site = Some("mixed".into());
                rank.offer(
                    target.reading(expected, [0.; 3], [gap, 0., 0.], gap, gap == 0., "test"),
                    5000.,
                );
            }
            let result = rank.finish();
            assert_eq!(result.len(), 2);
            assert_eq!(result[0].kind, expected);
            assert_eq!(result[0].spec, 6);
            assert!(result[0].pending_reason.is_none());
            assert_eq!(result[0].distance_mm, 8.);
            assert!(result[1].pending && result[1].intersects);
            assert!(result[1].pending_reason.as_ref().unwrap().contains("SITE"));
        }
    }

    #[test]
    fn synthetic_routes_preserve_all_segments_and_order() {
        use rayon::prelude::*;
        for count in [100usize, 200, 500] {
            let output: Vec<_> = (0..count)
                .into_par_iter()
                .map(|i| {
                    let mut rank = Ranked::default();
                    let depth = if i % 4 == 0 { 100. } else { 50. };
                    for (j, kind) in [
                        Kind::Wall,
                        Kind::Column,
                        Kind::Beam,
                        Kind::Above,
                        Kind::Below,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let mut target = t(10 + j as u32, if j == 1 || j == 2 { 6 } else { 5 });
                        target.kind = kind;
                        let d = if j == 0 && i % 19 == 0 {
                            0.
                        } else {
                            (i % 11) as f32 + depth
                        };
                        rank.offer(
                            target.reading(kind, [0.; 3], [0., 0., d], d, d == 0., "test"),
                            5000.,
                        );
                    }
                    (i, rank.finish())
                })
                .collect();
            assert_eq!(output.len(), count);
            for (n, (i, v)) in output.iter().enumerate() {
                assert_eq!(*i, n);
                assert_eq!(v.len(), 5);
                assert_eq!(v[0].intersects, n % 19 == 0);
            }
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
    /// 从真实世界三角面构造重复负载，不把重复样本冒充单根 AMS 分支。
    #[test]
    #[ignore = "需要 BRANCH_STRUCTURE_FIXTURE 和 PLANT_MESH_DIR"]
    fn repeated_mesh_workloads() {
        use rayon::prelude::*;
        let data: Value = serde_json::from_slice(
            &std::fs::read(std::env::var_os("BRANCH_STRUCTURE_FIXTURE").unwrap()).unwrap(),
        )
        .unwrap();
        let dir = std::path::PathBuf::from(std::env::var_os("PLANT_MESH_DIR").unwrap());
        let src = decode(&data["24384/22726"], &dir);
        let walls = decode(&data["17496/105912"], &dir);
        let slab = decode(&data["17496/72729"], &dir);
        let pillar = decode(&data["24381/2306"], &dir);
        let target = |r: &str, k: Kind, spec: i64, m: &[LeafMesh]| Target {
            basis: Basis::default(),
            id: id(r).unwrap(),
            kind: k,
            spec,
            noun: match k {
                Kind::Wall => "WALL",
                Kind::Column => "SCTN",
                _ => "FLOOR",
            }
            .into(),
            bounds: bounds(m).unwrap(),
        };
        let fixtures = [
            (target("17496/105912", Kind::Wall, 5, &walls), &walls),
            (target("17496/72729", Kind::Above, 5, &slab), &slab),
            (target("24381/2306", Kind::Column, 6, &pillar), &pillar),
        ];
        let projection = std::sync::OnceLock::new();
        let eval = |i: usize, cached: bool| {
            let mut rank = Ranked::default();
            let mut issues = vec![];
            for (t, targets) in &fixtures {
                solve(
                    std::slice::from_ref(&src[i % src.len()]),
                    targets,
                    t,
                    5000.,
                    &mut rank,
                    &mut issues,
                    cached.then_some(&projection),
                );
            }
            assert!(issues.is_empty());
            rank.finish()
                .into_iter()
                .map(|r| (r.kind, r.target, r.distance_mm, r.intersects, r.from, r.to))
                .collect::<Vec<_>>()
        };
        let expected = (0..src.len()).map(|i| eval(i, false)).collect::<Vec<_>>();
        for n in [100usize, 200, 500] {
            let start = std::time::Instant::now();
            let got = (0..n)
                .into_par_iter()
                .map(|i| eval(i, true))
                .collect::<Vec<_>>();
            for (i, row) in got.iter().enumerate() {
                assert_eq!(row, &expected[i % src.len()]);
            }
            println!(
                "replay_segments={n} pairs={} elapsed_ms={}",
                n * fixtures.len(),
                start.elapsed().as_millis()
            );
        }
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
            basis: Basis::default(),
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
