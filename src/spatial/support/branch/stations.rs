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
    // ATTA 之间的隐式直段可能覆盖前一个显式 FTUB 的一部分。
    // 同向、同轴且夹在同一段托盘内时，按托盘上的投影排序，避免重复穿越同一段。
    projected.retain(|&(_, order, _)| !overlaid_tube(segments, order, point));
    projected.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    station.review = Some(Assessment::new("atta"));
    if !verified {
        station.flag("unverified_attachment")
    }
    if let Some(&(d, n, t)) = projected.first() {
        station.order = n;
        station.t = t;
        if d > SITE_EPS_MM {
            station.flag("off_axis_attachment")
        }
        let tied: Vec<_> = projected.iter().filter(|e| (e.0 - d).abs() <= SITE_EPS_MM).collect();
        if tied.len() > 1 {
            let shared_end = tied.len() == 2
                && segments.windows(2).any(|pair| {
                    let (a, b) = (&pair[0], &pair[1]);
                    tied.iter().any(|h| h.1 == a.order)
                        && tied.iter().any(|h| h.1 == b.order)
                        && a.end.distance(b.start) <= SITE_EPS_MM
                        && a.end.distance(point) <= SITE_EPS_MM
                        && b.start.distance(point) <= SITE_EPS_MM
                });
            if !shared_end {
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

const SITE_EPS_MM: f64 = 0.1;

fn overlaid_tube(segments: &[Segment], order: u32, point: DVec3) -> bool {
    let Some(i) = segments.iter().position(|s| s.order == order) else {
        return false;
    };
    let tube = &segments[i];
    if tube.noun != "TUBI" || !tube.id.contains('~') {
        return false;
    }
    let Some(tray) = segments[..i].iter().rev().find(|s| !s.id.contains('~')) else {
        return false;
    };
    if tray.noun != "FTUB" || (tray.end - tray.start).dot(tube.end - tube.start) <= 0. {
        return false;
    }
    [tube.start, tube.end, point]
        .iter()
        .all(|&p| tray.foot(p).is_some_and(|(_, q)| q.distance(p) <= SITE_EPS_MM))
}

fn compare(a: &Station, b: &Station) -> std::cmp::Ordering {
    a.order
        .cmp(&b.order)
        .then_with(|| a.t.total_cmp(&b.t))
        .then_with(|| a.pending().cmp(&b.pending()))
        .then_with(|| (a.support.word0, a.support.word1).cmp(&(b.support.word0, b.support.word1)))
        .then_with(|| preference(a, b))
}

fn preference(a: &Station, b: &Station) -> std::cmp::Ordering {
    (a.pending(), a.method != "atta")
        .cmp(&(b.pending(), b.method != "atta"))
        .then_with(|| a.gap.unwrap_or_default().total_cmp(&b.gap.unwrap_or_default()))
        .then_with(|| a.order.cmp(&b.order))
        .then_with(|| a.t.total_cmp(&b.t))
        .then_with(|| a.point.x.total_cmp(&b.point.x))
        .then_with(|| a.point.y.total_cmp(&b.point.y))
        .then_with(|| a.point.z.total_cmp(&b.point.z))
}

// 同一点可以在折返线路上出现多次。不同段只有首尾相接的公共端点才是同一站位。
fn same_site(segments: &[Segment], a: &Station, b: &Station) -> bool {
    if a.support != b.support || a.point.distance(b.point) > SITE_EPS_MM {
        return false;
    }
    if a.order == b.order {
        return true;
    }
    let (first, second) = if a.order < b.order { (a, b) } else { (b, a) };
    segments.windows(2).any(|pair| {
        let (prev, next) = (&pair[0], &pair[1]);
        prev.order == first.order
            && next.order == second.order
            && prev.end.distance(next.start) <= SITE_EPS_MM
            && first.point.distance(prev.end) <= SITE_EPS_MM
            && second.point.distance(next.start) <= SITE_EPS_MM
    })
}

fn unique(segments: &[Segment], mut all: Vec<Station>) -> Vec<Station> {
    // 先选可信证据，再比较来源。较弱的证据不能把确认支点降级。
    all.sort_by(preference);
    let mut sites: Vec<Station> = Vec::new();
    for s in all {
        if let Some(winner) = sites.iter_mut().find(|v| same_site(segments, v, &s)) {
            if winner.pending()
                && let (Some(a), Some(b)) = (&mut winner.review, &s.review)
            {
                a.include(b);
            }
        } else {
            sites.push(s);
        }
    }
    sites.sort_by(compare);
    sites
}
fn side<'a>(source: &Station, near: impl Iterator<Item = &'a Station>, incomplete: bool) -> Option<Neighbor> {
    let mut valid = near.filter(|v| v.support != source.support && v.point.distance(source.point) > SITE_EPS_MM);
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
pub(super) fn calculate(
    segments: &[Segment],
    all: Vec<Station>,
    source: RefNo,
    branch: RefNo,
    incomplete: bool,
) -> Vec<Span> {
    let sites = unique(segments, all);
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
        let s = calculate(&[], sites, id(3), id(5), false).pop().unwrap();
        assert!(review::pending(&s.review));
        assert!(review::pending(&s.left.as_ref().unwrap().review));
        assert_eq!(s.left.unwrap().support_refno, "24383_2");
        assert!(!review::pending(&s.right.unwrap().review));
    }
    #[test]
    fn merge_evidence_at_same_site_preserves_other_sites() {
        let sites = unique(
            &[],
            vec![
                at(1, 0.1, "section-contact", 0.1),
                at(1, 0.1, "atta", 0.),
                at(1, 0.9, "section-contact", 0.),
            ],
        );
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

    fn route(order: u32, start: DVec3, end: DVec3) -> Segment {
        Segment {
            id: format!("24383_{order}"),
            noun: "FTUB".into(),
            order,
            start,
            end,
            od: None,
            route_rank: order as usize,
        }
    }
    fn collect(sites: &mut Vec<Station>, n: u32, t: f64, gap: f64) {
        sites.push(at(n, t, "section-contact", gap));
    }
    #[test]
    fn same_station_contact_wins_over_unverified_attachment_in_either_order() {
        let path = [route(1, DVec3::ZERO, DVec3::X * 100.)];
        for reverse in [false, true] {
            let mut sites = vec![at(1, 0., "atta", 0.), at(3, 1., "atta", 0.)];
            let attachment = attachment(&path, DVec3::X * 50., id(2), Some(1), false).unwrap();
            if !reverse {
                sites.push(attachment.clone());
            }
            collect(&mut sites, 2, 0.5, 0.);
            if reverse {
                sites.push(attachment);
            }
            let spans = calculate(&[], sites, id(2), id(7), false);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].match_method, "section-contact");
            assert!(!review::pending(&spans[0].review));
            assert_eq!(spans[0].right.as_ref().unwrap().distance_mm, 50.);
        }
    }
    #[test]
    fn another_site_of_same_support_may_be_a_closer_pending_neighbor() {
        let mut sites = vec![at(1, 0., "atta", 0.), at(2, 0.5, "atta", 0.), at(3, 1., "atta", 0.)];
        collect(&mut sites, 1, 0.25, 8.);
        let owner = calculate(&[], sites.clone(), id(1), id(7), false);
        assert_eq!(owner.len(), 2);
        assert!(!review::pending(&owner[0].review));
        assert!(review::pending(&owner[1].review));
        let span = calculate(&[], sites, id(2), id(7), false).pop().unwrap();
        let left = span.left.unwrap();
        assert_eq!(left.gap_mm, Some(8.));
        assert_eq!(left.distance_mm, 25.);
        assert!(review::pending(&left.review));
        assert!(!review::pending(&span.right.unwrap().review));
    }
    #[test]
    fn cross_route_tie_does_not_join_distinct_passes_of_a_folded_branch() {
        let path = [
            route(1, -DVec3::X, DVec3::X),
            route(2, DVec3::X, -DVec3::Y),
            route(3, -DVec3::Y, DVec3::Y),
        ];
        let a = attachment(&path, DVec3::ZERO, id(1), Some(1), true).unwrap();
        let b = attachment(&path, DVec3::ZERO, id(1), Some(3), true).unwrap();
        assert_ne!(a.order, b.order);
        assert_eq!(calculate(&path, vec![a, b], id(1), id(7), false).len(), 2);
    }

    #[test]
    fn adjacent_endpoint_and_multiple_pending_reasons() {
        let path = [
            route(1, DVec3::ZERO, DVec3::X * 100.),
            route(3, DVec3::X * 100., DVec3::X * 200.),
        ];
        let a = at(1, 1., "atta", 0.);
        let mut b = at(1, 1., "section-contact", 0.);
        b.order = 3;
        b.t = 0.;
        let merged = unique(&path, vec![b.clone(), a.clone()]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].method, "atta");
        let mut separated = b;
        separated.point.x += 0.101;
        assert_eq!(unique(&path, vec![a.clone(), separated]).len(), 2);
        let mut uncertain = a.clone();
        uncertain.flag("unverified_attachment");
        let near = at(1, 1., "section-contact", 0.2);
        let ok = unique(&path, vec![near.clone(), a]);
        assert_eq!(ok.len(), 1);
        assert!(!ok[0].pending());
        let merged = unique(&path, vec![near, uncertain]);
        let reasons = &merged[0].review.as_ref().unwrap().reason_codes;
        assert!(reasons.contains("unverified_attachment") && reasons.contains("positive_gap"));
    }

    #[test]
    fn an_implicit_tube_on_a_tray_is_not_a_second_pass() {
        let tray = route(1, DVec3::ZERO, DVec3::X * 100.);
        let mut tube = route(4, DVec3::new(30., 0.01, 0.), DVec3::new(70., 0.01, 0.));
        tube.id = "24383_2~24383_3".into();
        tube.noun = "TUBI".into();
        let p = tube.start;
        let mut path = [tray, tube];
        let hit = attachment(&path, p, id(1), Some(4), true).unwrap();
        assert_eq!(hit.order, 1);
        assert!(!hit.pending());
        assert!((hit.t - 0.3).abs() < 1e-8);
        let mut contact = at(1, 0.3, "section-contact", 0.);
        assert_eq!(unique(&path, vec![hit.clone(), contact.clone()]).len(), 1);
        contact.order = 4;
        assert_eq!(unique(&path, vec![hit, contact]).len(), 2);
        path[1].end.y = 2.;
        assert!(!overlaid_tube(&path, 4, p));
        assert!(attachment(&path, p, id(1), None, true).unwrap().pending());
    }
}
