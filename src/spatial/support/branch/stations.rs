use super::*;

impl Station {
    fn pending(&self) -> bool {
        review::pending(&self.review)
    }
    fn flag(&mut self, reason: &'static str) {
        if let Some(assessment) = &mut self.review {
            assessment.flag(reason)
        }
    }
}
/// 折返 / 自交处投影等距时，不以成员编号代替拓扑依据。
pub(super) fn attachment(
    segments: &[Segment],
    point: DVec3,
    root: RefNo,
    order: Option<u32>,
    verified: bool,
) -> Option<Station> {
    let mut station = station(segments, point, root, "atta")?;
    let mut projected = segments
        .iter()
        .filter(|s| matches!(s.noun.as_str(), "TUBI" | "FTUB" | "TUBE"))
        .filter_map(|seg| {
            let (t, q) = seg.foot(point)?;
            Some((q.distance(point), seg.order, t))
        })
        .collect::<Vec<_>>();
    projected.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    station.review = Some(Assessment::new("atta"));
    if !verified {
        station.flag("unverified_attachment")
    }
    if let Some(&(d, n, t)) = projected.first() {
        station.order = n;
        station.t = t;
        if d > 0.1 {
            station.flag("off_axis_attachment")
        }
        let tied: Vec<_> = projected.iter().filter(|e| (e.0 - d).abs() <= 0.1).collect();
        if tied.len() > 1 {
            let nearly_same_line = tied.iter().all(|hit| {
                let Some(a) = segments.iter().find(|seg| seg.order == hit.1) else {
                    return false;
                };
                let Some(b) = segments.iter().find(|seg| seg.order == n) else {
                    return false;
                };
                (a.end - a.start).normalize().dot((b.end - b.start).normalize()) > 0.99999
            });
            let shared_end = tied.len() == 2
                && tied[0].2 >= 1. - 1e-6
                && tied[1].2 <= 1e-6
                && !segments.iter().any(|s| s.order > tied[0].1 && s.order < tied[1].1);
            if !shared_end && !nearly_same_line {
                if let Some(prev) = order.and_then(|o| tied.iter().find(|x| x.1 == o)) {
                    station.order = prev.1;
                    station.t = prev.2;
                } else {
                    station.flag("ambiguous_projection")
                }
            }
        }
    } else {
        station.flag("ambiguous_projection")
    }
    Some(station)
}
fn compare(a: &Station, b: &Station) -> std::cmp::Ordering {
    a.order
        .cmp(&b.order)
        .then_with(|| a.t.total_cmp(&b.t))
        .then_with(|| a.pending().cmp(&b.pending()))
        .then_with(|| (a.support.word0, a.support.word1).cmp(&(b.support.word0, b.support.word1)))
}
fn preferred(station: &Station) -> (bool, bool) {
    (station.pending(), station.method != "atta")
}
fn unique(mut all: Vec<Station>) -> Vec<Station> {
    all.sort_by(compare);
    let mut stations: Vec<Station> = vec![];
    for s in all {
        if let Some(existing) = stations.iter_mut().rev().find(|v| {
            v.support == s.support
                && v.point.distance(s.point) <= 0.1
                && (v.order == s.order || v.method == "atta" || s.method == "atta")
        }) {
            if preferred(&s) < preferred(existing) {
                *existing = s
            }
        } else {
            stations.push(s)
        }
    }
    stations.sort_by(compare);
    stations
}
fn side<'a>(source: &Station, near: impl Iterator<Item = &'a Station>, incomplete: bool) -> Option<Neighbor> {
    let mut valid = near.filter(|v| v.support != source.support && v.point.distance(source.point) > 0.1);
    let n = valid.next()?;
    let mut check = n.review.clone()?;
    if let Some(r) = &source.review {
        check.include(r)
    }
    if n.pending() {
        check.flag("possible_neighbor")
    }
    if incomplete {
        check.flag("incomplete_neighbors")
    }
    if valid
        .next()
        .is_some_and(|next| next.order == n.order && (next.t - n.t).abs() < 1e-7)
    {
        check.flag("ambiguous_neighbor")
    }
    Some(Neighbor {
        review: Some(check),
        gap_mm: n.gap,
        support_refno: wire_refno(n.support),
        point: n.point,
        distance_mm: n.point.distance(source.point),
        match_method: n.method,
    })
}
pub(super) fn calculate(all: Vec<Station>, source: RefNo, branch: RefNo, incomplete: bool) -> Vec<Span> {
    let sites = unique(all);
    sites
        .iter()
        .enumerate()
        .filter(|(_, s)| s.support == source)
        .map(|(i, s)| {
            let left = side(s, sites[..i].iter().rev(), incomplete);
            let right = side(s, sites[i + 1..].iter(), incomplete);
            let mut a = s.review.clone().unwrap_or_else(|| Assessment::new(s.method));
            if incomplete {
                a.flag("incomplete_neighbors")
            }
            for n in [&left, &right].into_iter().flatten() {
                if let Some(c) = &n.review {
                    a.include(c)
                }
            }
            Span {
                review: Some(a),
                gap_mm: s.gap,
                bran_refno: wire_refno(branch),
                support_point: s.point,
                match_method: s.method,
                left,
                right,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(n: u32) -> RefNo {
        RefNo::new(24383, n)
    }
    fn at(n: u32, t: f64, method: &'static str, gap: f64) -> Station {
        Station {
            support: id(n),
            order: 1,
            t,
            point: DVec3::X * t * 100.,
            method,
            gap: Some(gap),
            review: Some(review::contact_assessment(method, gap, false)),
        }
    }
    #[test]
    fn pending_neighbor_blocks_only_its_side() {
        let sites = vec![
            at(1, 0., "atta", 0.),
            at(2, 0.25, "section-contact", 10.),
            at(3, 0.5, "atta", 0.),
            at(4, 0.9, "atta", 0.),
        ];
        let s = calculate(sites, id(3), id(5), false).pop().unwrap();
        assert!(review::pending(&s.review));
        assert!(review::pending(&s.left.as_ref().unwrap().review));
        assert_eq!(s.left.unwrap().support_refno, "24383_2");
        assert!(!review::pending(&s.right.unwrap().review));
    }
    #[test]
    fn merge_evidence_at_same_site_preserves_other_sites() {
        let sites = unique(vec![
            at(1, 0.1, "section-contact", 0.1),
            at(1, 0.1, "atta", 0.),
            at(1, 0.9, "section-contact", 0.),
        ]);
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].method, "atta");
    }
    #[test]
    fn crossing_without_route_evidence_is_pending() {
        let seg = |order, start, end| Segment {
            id: format!("1_{order}"),
            noun: "FTUB".into(),
            order,
            start,
            end,
            od: None,
            route_rank: order as usize,
        };
        let route = vec![seg(1, -DVec3::X, DVec3::X), seg(9, -DVec3::Y, DVec3::Y)];
        let a = attachment(&route, DVec3::ZERO, id(1), None, true).unwrap();
        assert!(a.pending());
    }
}
