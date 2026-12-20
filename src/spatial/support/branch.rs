//! 管夹识别与托盘跨度。ATTA 的成员顺序未必等于它沿线路的次序，先投影到段内再排序。
mod stations;
use super::*;
use super::{
    geometry::{contact, projection, surface},
    parts::{Support, support_root},
};
use crate::mbd::{
    branch_query_with_diameters,
    host::{ancestor_of_type, noun_of, optional_element, soft, world_origin},
    support_query::{named_exactly, named_with_prefix},
};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Serialize)]
pub struct ClampedComponent {
    #[serde(flatten)]
    pub review: Option<Assessment>,
    pub component_refno: Option<String>,
    pub bran_refno: String,
    pub segment_refno: String,
    pub implicit: bool,
    pub match_method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fit: Option<ClampFit>,
    pub clamp_point: DVec3,
    pub axis_point: DVec3,
    pub distance_mm: f64,
}
#[derive(Debug, Serialize)]
pub struct Neighbor {
    #[serde(flatten)]
    pub review: Option<Assessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap_mm: Option<f64>,
    pub support_refno: String,
    pub point: DVec3,
    pub distance_mm: f64,
    pub match_method: &'static str,
}
#[derive(Debug, Serialize)]
pub struct Span {
    #[serde(flatten)]
    pub review: Option<Assessment>,
    pub bran_refno: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap_mm: Option<f64>,
    pub support_point: DVec3,
    pub match_method: &'static str,
    pub left: Option<Neighbor>,
    pub right: Option<Neighbor>,
}

#[derive(Debug)]
struct Segment {
    id: String,
    order: u32,
    start: DVec3,
    end: DVec3,
    noun: String,
    od: Option<f64>,
    route_rank: usize,
}
impl Segment {
    fn foot(&self, p: DVec3) -> Option<(f64, DVec3)> {
        let (t, _) = projection(p, self.start, self.end)?;
        let t = t.clamp(0., 1.);
        Some((t, self.start.lerp(self.end, t)))
    }
    fn member(&self) -> Option<RefNo> {
        if self.id.contains('~') {
            return None;
        }
        crate::model::service::parse_refno(&self.id).ok()
    }
    fn hit(&self, p: DVec3, bran: RefNo, tol: f64, axis: Option<DVec3>) -> Option<ClampedComponent> {
        let (t, q) = projection(p, self.start, self.end)?;
        if !(0.0..=1.0).contains(&t) || p.distance(q) > tol {
            return None;
        }
        if axis.is_some_and(|a| a.dot((self.end - self.start).normalize()).abs() < 0.98) {
            return None;
        }
        let implicit = self.id.contains('~');
        let component = self
            .id
            .split('~')
            .next()
            .filter(|s| *s != "Head" && *s != "Tail")
            .map(str::to_owned);
        Some(ClampedComponent {
            review: None,
            fit: None,
            component_refno: component,
            bran_refno: wire_refno(bran),
            segment_refno: self.id.clone(),
            implicit,
            match_method: if implicit {
                "implicit.start_member"
            } else {
                "explicit.member"
            },
            clamp_point: p,
            axis_point: q,
            distance_mm: p.distance(q),
        })
    }
}
fn route(ctx: &mut Context<'_>, bran: RefNo) -> Vec<Segment> {
    let mut route_rank = 0usize;
    match branch_query_with_diameters(ctx.set, bran) {
        Ok(view) => view
            .result
            .members
            .into_iter()
            .filter_map(|m| {
                let noun = m.noun?;
                if !m.refno.contains('~') {
                    route_rank += 1;
                }
                if !matches!(
                    noun.as_str(),
                    "TUBI"
                        | "FTUB"
                        | "TUBE"
                        | "ELBO"
                        | "BEND"
                        | "TEE"
                        | "REDU"
                        | "VALV"
                        | "FLAN"
                        | "PCOM"
                        | "STRA"
                ) {
                    return None;
                }
                let start = DVec3::from_array(m.start);
                let end = DVec3::from_array(m.end);
                (start.is_finite() && end.is_finite() && start.distance(end) > 1e-5).then_some(Segment {
                    route_rank,
                    od: view
                        .diameters
                        .get(&m.refno)
                        .and_then(|d| d.catalogue_od_mm)
                        .filter(|d| d.is_finite() && *d > 0.),
                    id: m.refno,
                    order: m.order,
                    start,
                    end,
                    noun,
                })
            })
            .collect(),
        Err(_) => {
            ctx.missing(format!("无法解析 BRAN {bran} 的成员序"));
            Vec::new()
        }
    }
}
#[derive(Debug, Serialize)]
pub struct ClampFit {
    pub outside_diameter_mm: f64,
    pub opening_mm: f64,
    pub axial_overlap: bool,
    pub diameter_match: bool,
    pub segment_start: DVec3,
    pub segment_end: DVec3,
}
/// 在 P0 截面上用相对的射线找夹具内壁。只接受由目录给出的管径，不能把公称通径当实测外径。
fn clamp_fit(mesh: &aios_surface_clearance::LeafMesh, seg: &Segment, hit: &ClampedComponent) -> Option<ClampFit> {
    let od = seg.od?;
    if !matches!(seg.noun.as_str(), "TUBI" | "TUBE" | "FTUB") {
        return None;
    }
    let dir = (seg.end - seg.start).try_normalize()?;
    let (x, y) = dir.any_orthonormal_pair();
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for v in mesh.mesh.vertices() {
        let d = (DVec3::new(v.x as f64, v.y as f64, v.z as f64) - hit.axis_point).dot(dir);
        lo = lo.min(d);
        hi = hi.max(d);
    }
    let mut radii = Vec::new();
    for i in 0..16 {
        let (s, c) = (i as f64 * std::f64::consts::PI / 16.).sin_cos();
        let ray = x * c + y * s;
        if let (Some(a), Some(b)) = (
            geometry::ray_distance(&mesh.mesh, hit.axis_point, ray, od * 2.),
            geometry::ray_distance(&mesh.mesh, hit.axis_point, -ray, od * 2.),
        ) {
            radii.push(a);
            radii.push(b);
        }
    }
    if radii.len() < 24 {
        return None;
    }
    radii.sort_by(f64::total_cmp);
    let opening = 2. * radii[radii.len() / 2];
    let axial =
        lo < 0. && hi > 0. && hit.axis_point.distance(seg.start) >= -lo && hit.axis_point.distance(seg.end) >= hi;
    // 夹持截面用 1 mm 的直径精度，搜索容差不能改变配合判定。
    Some(ClampFit {
        outside_diameter_mm: od,
        opening_mm: opening,
        axial_overlap: axial,
        diameter_match: radii.iter().all(|r| (2. * r - od).abs() <= 1.),
        segment_start: seg.start,
        segment_end: seg.end,
    })
}
fn branch_of(el: &DbElement) -> Result<Option<RefNo>, Error> {
    Ok(soft(ancestor_of_type(el, "BRAN"))?.flatten().map(|e| e.refno()))
}
fn nearby_branches(ctx: &mut Context<'_>, regions: &[Aabb]) -> Result<Vec<RefNo>, Error> {
    let mut roots = HashSet::new();
    for (el, _) in ctx.candidates(regions, |n| !crate::spatial::query::is_negative_noun(n))? {
        if let Some(id) = branch_of(&el)? {
            roots.insert(id);
        }
    }
    let mut ids: Vec<_> = roots.into_iter().collect();
    ids.sort_by_key(|r| (r.word0, r.word1));
    Ok(ids)
}
/// 查询管夹 P0 所在的显式管件或隐式直段。后者仍保留两端组成的完整标识。
pub fn get_bran_in_pcla(set: &Arc<DbSet>, params: &Params) -> ResultSet<ClampedComponent> {
    let mut ctx = Context::new(set, params)?;
    let el = ctx.source.clone();
    if noun_of(&el)? != "PCLA" {
        return Err(Error::Invalid("管夹查询需要 PCLA 参考号".into()));
    }
    let world = host::world_matrix_soft(&el)?
        .filter(|m| m.is_finite())
        .ok_or_else(|| Error::Invalid("PCLA 缺少可用的世界标架".into()))?;
    let catalogue = host::soft(e3d_model::catalogue_point_set(&el))?;
    let find = |num| catalogue.as_ref()?.points.iter().find(|p| p.number == num);
    let p = world.transform_point3(find(0).map(|point| point.pos).unwrap_or(DVec3::ZERO));
    if !p.is_finite() {
        return Err(Error::Invalid("PCLA 缺少有效 P0".into()));
    }
    // 目录的到达口在夹点上时，取该口方向。否则使用支吊架管夹的局部 Y 轴。
    let arrive = crate::mbd::support_geometry::attribute_word(&el, "ARRI")?.unwrap_or(1);
    let axis = find(arrive)
        .filter(|a| a.number != 0 && world.transform_point3(a.pos).distance(p) <= 0.1)
        .and_then(|a| world.transform_vector3(a.dir).try_normalize());
    if axis.is_none() {
        ctx.warn("无法从夹点处的目录口确定夹向，采用局部 Y 轴".into());
    }
    let inferred = axis.is_none();
    let axis = axis.or_else(|| world.y_axis.truncate().try_normalize());
    let clamp = if params.review {
        match surface(&mut ctx, &el) {
            Ok(mesh) => Some(mesh),
            Err(e) => {
                ctx.missing(e);
                None
            }
        }
    } else {
        None
    };
    let linked = if let Some(hang) = ancestor_of_type(&el, "HANG")?
        && let Some(atta) = optional_element(&hang, "HREF")?
    {
        branch_of(&atta)?
    } else {
        None
    };
    let mut roots = nearby_branches(&mut ctx, &[bounds(p, p, params.tolerance)])?;
    if let Some(id) = linked
        && !roots.contains(&id)
    {
        roots.push(id)
    }
    let mut results = Vec::new();
    for id in roots {
        for seg in route(&mut ctx, id) {
            if matches!(seg.noun.as_str(), "BEND" | "ELBO") {
                continue;
            }
            if let Some(mut hit) = seg.hit(p, id, params.tolerance, axis) {
                if params.review {
                    let mut check = Assessment::new(hit.match_method);
                    if hit.distance_mm > 1.0 {
                        check.flag("off_center_clamp");
                    }
                    if inferred {
                        check.flag("inferred_axis")
                    }
                    if ctx.missing_index {
                        check.flag("index_incomplete")
                    }
                    if ctx.incomplete.contains(&el.refno()) {
                        check.flag("geometry_incomplete")
                    }
                    if linked.is_some_and(|l| l != id) {
                        check.flag("link_mismatch")
                    }
                    let fit = clamp.as_ref().and_then(|m| clamp_fit(m, &seg, &hit));
                    if let Some(f) = &fit {
                        if !f.axial_overlap {
                            check.flag("insufficient_overlap")
                        }
                        if !f.diameter_match {
                            check.flag("diameter_mismatch")
                        }
                    } else {
                        check.flag("unverified_fit")
                    }
                    hit.fit = fit;
                    hit.review = Some(check);
                }
                results.push(hit)
            }
        }
    }
    let link = linked.map(wire_refno);
    results.sort_by(|a, b| {
        let rank = |v: &ClampedComponent| (link.as_ref().is_some_and(|id| id != &v.bran_refno), v.implicit);
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.distance_mm.total_cmp(&b.distance_mm))
            .then_with(|| a.segment_refno.cmp(&b.segment_refno))
    });
    if results.len() > 1 && params.review {
        let unambiguous = results.iter().filter(|r| !review::pending(&r.review)).count() == 1;
        for hit in &mut results {
            if let Some(a) = &mut hit.review
                && (!unambiguous || a.pending())
            {
                a.flag("ambiguous_segment")
            }
        }
    }
    if results.len() > 1 {
        ctx.warn("多个管段通过夹点，按引用、显式构件及轴线距离排序".into())
    }
    ctx.finish(results)
}

#[derive(Debug, Clone)]
struct Station {
    support: RefNo,
    order: u32,
    t: f64,
    point: DVec3,
    method: &'static str,
    gap: Option<f64>,
    review: Option<Assessment>,
}
fn station(segments: &[Segment], point: DVec3, support: RefNo, method: &'static str) -> Option<Station> {
    let (seg, t, _) = segments
        .iter()
        .filter_map(|s| {
            let (t, q) = s.foot(point)?;
            Some((s, t, q.distance(point)))
        })
        .min_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.order.cmp(&b.0.order)))?;
    Some(Station {
        support,
        order: seg.order,
        t,
        point,
        method,
        gap: None,
        review: None,
    })
}
fn spans(mut all: Vec<Station>, source: RefNo, branch: RefNo) -> Vec<Span> {
    all.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.t.total_cmp(&b.t))
            .then_with(|| wire_refno(a.support).cmp(&wire_refno(b.support)))
    });
    let mut sites: Vec<Station> = Vec::new();
    for s in all {
        if !sites
            .iter()
            .any(|v| v.support == s.support && v.point.distance(s.point) < 0.1)
        {
            sites.push(s)
        }
    }
    sites
        .iter()
        .enumerate()
        .filter(|(_, s)| s.support == source)
        .map(|(i, s)| {
            let neighbor = |v: &Station| Neighbor {
                review: None,
                gap_mm: None,
                support_refno: wire_refno(v.support),
                point: v.point,
                distance_mm: v.point.distance(s.point),
                match_method: v.method,
            };
            let adjacent = |v: &&Station| v.support != source && v.point.distance(s.point) > 0.1;
            Span {
                review: None,
                gap_mm: None,
                bran_refno: wire_refno(branch),
                support_point: s.point,
                match_method: s.method,
                left: sites[..i].iter().rev().find(adjacent).map(neighbor),
                right: sites[i + 1..].iter().find(adjacent).map(neighbor),
            }
        })
        .collect()
}
fn named_support(ctx: &mut Context<'_>, atta: &DbElement) -> Result<Option<RefNo>, Error> {
    let Some(name) = atta.stored_name()? else {
        return Ok(None);
    };
    let base = name
        .strip_suffix("/DATUM")
        .or_else(|| name.strip_suffix("/SREF"))
        .unwrap_or(&name);
    let mut notes = Vec::new();
    let candidates = named_exactly(ctx.set, base, &mut notes)?;
    for n in notes {
        ctx.missing(n)
    }
    for id in candidates {
        if id != atta.refno()
            && let Some(root) = support_root(&ctx.set.element(id))?
        {
            return Ok(Some(root.refno()));
        }
    }
    Ok(None)
}

type Branches = BTreeMap<(u32, u32), HashMap<RefNo, RefNo>>;
fn get_supp_bran(ctx: &mut Context<'_>, s: &Support) -> Result<Branches, Error> {
    let mut out = Branches::new();
    let mut refs = Vec::new();
    if let Some(name) = s.root.stored_name()?.filter(|n| !n.is_empty()) {
        let mut notes = Vec::new();
        for id in named_with_prefix(ctx.set, &name, &mut notes)? {
            let el = ctx.set.element(id);
            if noun_of(&el)? == "ATTA"
                && el
                    .stored_name()?
                    .is_some_and(|n| n == name || n.starts_with(&format!("{name}/")))
            {
                refs.push(el)
            }
        }
        for note in notes {
            ctx.missing(note)
        }
    }
    for el in &s.members {
        if noun_of(el)? == "HANG"
            && let Some(atta) = optional_element(el, "HREF")?
        {
            refs.push(atta)
        }
    }
    for atta in refs {
        if let Some(id) = branch_of(&atta)? {
            out.entry((id.word0, id.word1))
                .or_default()
                .insert(atta.refno(), s.root.refno());
        }
    }
    let regions: Vec<_> = s.sections.iter().map(|sec| sec.region(ctx.params.tolerance)).collect();
    for id in nearby_branches(ctx, &regions)? {
        out.entry((id.word0, id.word1)).or_default();
    }
    Ok(out)
}
fn geometry_stations(
    ctx: &mut Context<'_>,
    segments: &[Segment],
    stations: &mut Vec<Station>,
) -> Result<bool, Error> {
    let tolerance = ctx.params.tolerance;
    // 用桥架的实际宽高收候选，只由中心线组成的盒会漏掉在桥架边缘承托的型钢。
    let mut trays = Vec::new();
    let mut regions = Vec::new();
    for seg in segments.iter().filter(|s| s.noun == "FTUB") {
        let Some(id) = seg.member() else { continue };
        let region = host::spamap_index(ctx.set, ctx.set.element(id).db_no())
            .ok()
            .flatten()
            .and_then(|index| index.get(id))
            .map(|b| bounds(b.min, b.max, tolerance))
            .unwrap_or_else(|| bounds(seg.start, seg.end, tolerance));
        regions.push(region);
        trays.push((seg, id, region));
    }
    let known: HashSet<_> = stations.iter().map(|s| s.support).collect();
    let mut extra = HashMap::new();
    let mut incomplete = false;
    for (el, _) in ctx.candidates(&regions, |n| matches!(n, "SCTN" | "GENSEC"))? {
        let Some(root) = support_root(&el)? else { continue };
        if !ctx.params.review && known.contains(&root.refno()) {
            continue;
        }
        let steel = match surface(ctx, &el) {
            Ok(mesh) => mesh,
            Err(e) => {
                incomplete = true;
                ctx.missing(e);
                continue;
            }
        };
        let steel_id = el.refno();
        let steel_box = steel.aabb();
        let v = |p: parry3d::math::Point<f32>| DVec3::new(p.x as f64, p.y as f64, p.z as f64);
        let bbox = Aabb::new(v(steel_box.mins), v(steel_box.maxs));
        let axis = host::world_point(&el, "POSS")?.zip(host::world_point(&el, "POSE")?);
        for (seg, id, region) in &trays {
            if !region.intersects(&bbox) {
                continue;
            }
            let el = ctx.set.element(*id);
            let entry = surface(ctx, &el);
            let tray = match entry {
                Ok(mesh) => mesh,
                Err(e) => {
                    incomplete = true;
                    ctx.missing(e);
                    continue;
                }
            };
            let Some((gap, intersects)) = contact(&steel, &tray, tolerance)? else {
                continue;
            };
            let (a, b) = axis.unwrap_or((bbox.center(), bbox.center()));
            let (t, u) = crate::spatial::pipe_clearance::segment_closest_params(seg.start, seg.end, a, b);
            let q = seg.start.lerp(seg.end, t);
            let distance = q.distance(a.lerp(b, u));
            let k = root.refno();
            if ctx.params.review {
                if gap > review::ZERO_GAP_MM && known.contains(&k) {
                    continue;
                }
                let mut check = review::contact_assessment("section-contact", gap, intersects);
                if axis.is_none() {
                    check.flag("approximate_station")
                }
                if ctx.incomplete.contains(id) || ctx.incomplete.contains(&steel_id) {
                    check.flag("geometry_incomplete")
                }
                // 相同站位的附件是首选。额外接触须保留真实位置，不能按支架号折成一个。
                if !stations.iter().any(|s| {
                    s.support == k && s.method == "atta" && s.order == seg.order && s.point.distance(q) <= 0.1
                }) {
                    stations.push(Station {
                        support: k,
                        order: seg.order,
                        t,
                        point: q,
                        method: "section-contact",
                        gap: Some(gap),
                        review: Some(check),
                    });
                }
                continue;
            }
            let entry = extra.entry(k).or_insert_with(|| (f64::INFINITY, None));
            if distance < entry.0 {
                *entry = (
                    distance,
                    Some(Station {
                        support: k,
                        order: seg.order,
                        t,
                        point: q,
                        method: "section-contact",
                        review: None,
                        gap: None,
                    }),
                );
            }
        }
    }
    stations.extend(extra.into_values().filter_map(|(_, s)| s));
    Ok(incomplete)
}
/// 在每个支撑点所属的 BRAN 内按路径找邻架，距离取世界系弦长。
pub fn get_supp_span(set: &Arc<DbSet>, params: &Params) -> ResultSet<Span> {
    let mut ctx = Context::new(set, params)?;
    let support = ctx.support()?;
    let mut results = Vec::new();
    let branches = get_supp_bran(&mut ctx, &support)?;
    if support.sections.is_empty() && branches.is_empty() {
        return Err(Error::Invalid("支架既无可用型钢，也无 BRAN 附件".into()));
    }
    for ((a, b), linked) in branches {
        let id = RefNo::new(a, b);
        let segments = route(&mut ctx, id);
        if segments.is_empty() {
            continue;
        }
        let mut points = Vec::new();
        for (member_order, el) in set.element(id).members()?.enumerate() {
            if noun_of(&el)? != "ATTA" {
                continue;
            }
            let owner = match linked.get(&el.refno()) {
                Some(r) => Some(*r),
                None => named_support(&mut ctx, &el)?,
            };
            if let Some(r) = owner
                && let Some(p) = world_origin(&el)?
                && let Some(hit) = if params.review {
                    let named = el
                        .stored_name()?
                        .is_some_and(|s| s.ends_with("/DATUM") || s.ends_with("/SREF"));
                    let linked_hanger = if let Some(target) = optional_element(&el, "CREF")? {
                        soft(optional_element(&target, "HREF"))?
                            .flatten()
                            .is_some_and(|v| v.refno() == el.refno())
                    } else {
                        false
                    };
                    stations::attachment(
                        &segments,
                        p,
                        r,
                        segments
                            .iter()
                            .rev()
                            .find(|s| s.route_rank <= member_order)
                            .map(|s| s.order),
                        named || linked_hanger,
                    )
                } else {
                    station(&segments, p, r, "atta")
                }
            {
                points.push(hit)
            }
        }
        let missing = geometry_stations(&mut ctx, &segments, &mut points)?;
        if params.review {
            let incomplete = ctx.missing_index || missing;
            results.extend(stations::calculate(points, support.root.refno(), id, incomplete));
        } else {
            results.extend(spans(points, support.root.refno(), id));
        }
    }
    ctx.finish(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(n: u32) -> RefNo {
        RefNo::new(24383, n)
    }
    fn line(n: u32, a: DVec3, b: DVec3) -> Segment {
        Segment {
            id: wire_refno(id(n)),
            start: a,
            end: b,
            order: n,
            noun: "FTUB".into(),
            od: None,
            route_rank: n as usize,
        }
    }
    #[test]
    fn clamp_rejects_crossing_parallel_and_outside_segments() {
        let mut s = line(1, DVec3::ZERO, DVec3::X * 100.);
        let hit = |s: &Segment, p| s.hit(p, id(2), 1., Some(DVec3::X));
        let center = DVec3::X * 50.;
        assert_eq!(hit(&s, center).unwrap().component_refno.as_deref(), Some("24383_1"));
        assert!(hit(&s, center + DVec3::Y * 2.).is_none());
        assert!(hit(&s, -DVec3::X).is_none());
        assert!(hit(&line(1, center - DVec3::Y, center + DVec3::Y), center).is_none());
        s.id = "24383_1~24383_4".into();
        assert!(hit(&s, center).unwrap().implicit);
        s.id = "Head~24383_4".into();
        assert!(hit(&s, center).unwrap().component_refno.is_none());
    }
    #[test]
    fn span_orders_by_route_and_measures_the_chord() {
        let route = [
            line(1, DVec3::ZERO, DVec3::X * 10.),
            line(2, DVec3::X * 10., DVec3::new(10., 10., 0.)),
            line(3, DVec3::new(10., 10., 0.), DVec3::new(0., 10., 0.)),
        ];
        let at = |i, p| station(&route, p, id(i), "atta").unwrap();
        let all = vec![
            at(3, DVec3::new(10., 4., 0.)),
            at(2, DVec3::X * 7.),
            at(2, DVec3::X * 7.),
            at(1, DVec3::X),
            at(4, DVec3::new(7., 10., 0.)),
        ];
        let r = spans(all.clone(), id(2), id(98));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].left.as_ref().unwrap().distance_mm, 6.);
        assert_eq!(r[0].right.as_ref().unwrap().distance_mm, 5.);
        assert_eq!(r[0].right.as_ref().unwrap().support_refno, "24383_3");
        assert!(spans(all.clone(), id(1), id(98))[0].left.is_none());
        assert!(spans(all.clone(), id(4), id(98))[0].right.is_none());
        assert!(spans(all, id(999), id(98)).is_empty());
    }

    #[test]
    fn verified_cylindrical_clamp_requires_matching_diameter_and_axial_coverage() {
        use aios_surface_clearance::LeafMesh;
        use parry3d::{
            math::Point,
            shape::{TriMesh, TriMeshFlags},
        };
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for i in 0..64u32 {
            let angle = f64::from(i) * std::f64::consts::TAU / 64.;
            for x in [-8., 8.] {
                positions.push(Point::new(x, (10. * angle.cos()) as f32, (10. * angle.sin()) as f32));
            }
            let a = i * 2;
            let b = ((i + 1) % 64) * 2;
            triangles.extend([[a, b, a + 1], [b, b + 1, a + 1]]);
        }
        let mesh = LeafMesh {
            refno: "1_3".into(),
            noun: "PCLA".into(),
            key: String::new(),
            model_sesno: None,
            mesh: Arc::new(TriMesh::with_flags(positions, triangles, TriMeshFlags::empty())),
        };
        let mut seg = line(3, -DVec3::X * 100., DVec3::X * 100.);
        seg.od = Some(20.);
        let hit = seg.hit(DVec3::ZERO, id(5), 1., Some(DVec3::X)).unwrap();
        let good = clamp_fit(&mesh, &seg, &hit).unwrap();
        assert!(good.axial_overlap && good.diameter_match);
        seg.od = Some(16.);
        assert!(!clamp_fit(&mesh, &seg, &hit).unwrap().diameter_match);
        seg.end = DVec3::X * 3.;
        assert!(!clamp_fit(&mesh, &seg, &hit).unwrap().axial_overlap);
        seg.od = None;
        assert!(clamp_fit(&mesh, &seg, &hit).is_none());
    }
}
