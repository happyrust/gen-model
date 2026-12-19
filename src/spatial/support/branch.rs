//! 管夹识别与托盘跨度。ATTA 的成员顺序未必等于它沿线路的次序，先投影到段内再排序。
use super::*;
use super::{
    geometry::{contact, projection, surface},
    parts::{Support, support_root},
};
use crate::mbd::{
    branch_query,
    host::{ancestor_of_type, noun_of, optional_element, soft, world_origin},
    support_query::{named_exactly, named_with_prefix},
};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Serialize)]
pub struct ClampedComponent {
    pub component_refno: Option<String>,
    pub bran_refno: String,
    pub segment_refno: String,
    pub implicit: bool,
    pub match_method: &'static str,
    pub clamp_point: DVec3,
    pub axis_point: DVec3,
    pub distance_mm: f64,
}
#[derive(Debug, Serialize)]
pub struct Neighbor {
    pub support_refno: String,
    pub point: DVec3,
    pub distance_mm: f64,
    pub match_method: &'static str,
}
#[derive(Debug, Serialize)]
pub struct Span {
    pub bran_refno: String,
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
    match branch_query(ctx.set, bran) {
        Ok(view) => view
            .members
            .into_iter()
            .filter_map(|m| {
                let noun = m.noun?;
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
    let axis = axis.or_else(|| world.y_axis.truncate().try_normalize());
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
            if let Some(hit) = seg.hit(p, id, params.tolerance, axis) {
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
                support_refno: wire_refno(v.support),
                point: v.point,
                distance_mm: v.point.distance(s.point),
                match_method: v.method,
            };
            let adjacent = |v: &&Station| v.support != source && v.point.distance(s.point) > 0.1;
            Span {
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
) -> Result<(), Error> {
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
    let mut cache = HashMap::new();
    let known: HashSet<_> = stations.iter().map(|s| s.support).collect();
    let mut extra = HashMap::new();
    for (el, _) in ctx.candidates(&regions, |n| matches!(n, "SCTN" | "GENSEC"))? {
        let Some(root) = support_root(&el)? else { continue };
        if known.contains(&root.refno()) {
            continue;
        }
        let steel = match surface(ctx, &el) {
            Ok(mesh) => mesh,
            Err(e) => {
                ctx.missing(e);
                continue;
            }
        };
        let steel_box = steel.aabb();
        let v = |p: parry3d::math::Point<f32>| DVec3::new(p.x as f64, p.y as f64, p.z as f64);
        let bbox = Aabb::new(v(steel_box.mins), v(steel_box.maxs));
        let axis = host::world_point(&el, "POSS")?.zip(host::world_point(&el, "POSE")?);
        for (seg, id, region) in &trays {
            if !region.intersects(&bbox) {
                continue;
            }
            let el = ctx.set.element(*id);
            let entry = cache.entry(*id).or_insert_with(|| surface(ctx, &el));
            let tray = match entry {
                Ok(mesh) => mesh,
                Err(e) => {
                    ctx.missing(e.clone());
                    continue;
                }
            };
            if contact(&steel, tray, tolerance)?.is_none() {
                continue;
            }
            let (a, b) = axis.unwrap_or((bbox.center(), bbox.center()));
            let (t, u) = crate::spatial::pipe_clearance::segment_closest_params(seg.start, seg.end, a, b);
            let q = seg.start.lerp(seg.end, t);
            let distance = q.distance(a.lerp(b, u));
            let k = root.refno();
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
                    }),
                );
            }
        }
    }
    stations.extend(extra.into_values().filter_map(|(_, s)| s));
    Ok(())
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
        for el in set.element(id).members()? {
            if noun_of(&el)? != "ATTA" {
                continue;
            }
            let owner = match linked.get(&el.refno()) {
                Some(r) => Some(*r),
                None => named_support(&mut ctx, &el)?,
            };
            if let Some(r) = owner
                && let Some(p) = world_origin(&el)?
                && let Some(hit) = station(&segments, p, r, "atta")
            {
                points.push(hit)
            }
        }
        geometry_stations(&mut ctx, &segments, &mut points)?;
        results.extend(spans(points, support.root.refno(), id));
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
}
