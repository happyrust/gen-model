//! MBD_AMS_ROOT 指向包含 AvevaMarineSample、AvevaCatalogue、ZDJ 的样本根目录。
#[path = "common/mbd_db.rs"]
mod mbd_db;
use aios_database::spatial::support::*;
use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
use glam::DVec3;
use std::sync::Arc;

fn sample(sesno: u32) -> Arc<DbSet> {
    let set = mbd_db::open_with_uda(&[]).expect("AMS 样本与模板");
    for (db, session) in [(7999, 88), (1112, sesno)] {
        set.add_db(DbFilePin {
            file: mbd_db::sample_dirs()[0].join(format!("ams{db}_0001")),
            template: template_file_for(&mbd_db::template_dir(), "DESI").unwrap(),
            db_type: Some("DESI".into()),
            sesno: Some(session),
        })
        .unwrap();
    }
    set
}
fn input(id: u32, op: Operation, typ: Option<&str>) -> Params {
    RawSupportQuery {
        refno: Some(format!("24383/{id}")),
        suppo_type: typ.map(String::from),
        ..Default::default()
    }
    .parse(op)
    .unwrap()
}
fn close(a: DVec3, target: [f64; 3]) {
    assert!(a.distance(DVec3::from_array(target)) < 0.1, "{a} != {target:?}");
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_s1() {
    let set = sample(721);
    let s1 = get_supp_position(&set, &input(90540, Operation::Position, Some("S1"))).unwrap();
    assert_eq!(s1.results[0].anchor_kind, "beam.free_end");
    assert_eq!(s1.results[0].anchor_refno, "24383_90542");
    close(s1.results[0].anchor_point, [-3357.665, -17104.774, -2992.]);
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_s2() {
    let set = sample(721);
    let s2 = get_supp_position(&set, &input(86739, Operation::Position, Some("S2"))).unwrap();
    assert_eq!(s2.results[0].anchor_refno, "24383_86743");
    let distances = s2.results[0].distances.as_ref().unwrap();
    assert!(distances.x.is_none());
    let y = distances.y.as_ref().unwrap();
    assert_eq!(y.refno, "17496_55020");
    assert_eq!(y.direction, DVec3::Y);
    assert!((y.distance_mm - 512.756).abs() < 0.1);
    let floor = distances.z.as_ref().unwrap();
    assert_eq!(floor.noun, "FLOOR");
    assert_eq!(floor.direction, DVec3::NEG_Z);
    assert!((floor.distance_mm - 858.).abs() < 0.1);
    assert!(s2.partial && !s2.warnings.is_empty());
    close(s2.results[0].anchor_point, [-2997., -17644., -2462.]);
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_panel() {
    let set = sample(721);
    let panel = get_supp_panel(&set, &input(89904, Operation::Panel, None)).unwrap();
    assert_eq!(panel.results.len(), 1);
    assert!(panel.results[0].contact_distance_mm <= 0.1);
    assert_eq!(panel.results[0].section_refno, "24383_89908");
    close(panel.results[0].panel_center, [-5545., 8860., -3470.]);
    assert_eq!(panel.results[0].name.as_deref(), Some("1RS02TT0265P"));
    assert_eq!(panel.results[0].panel_refno, "17496_120666");
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_offset() {
    let set = sample(721);
    let offset = get_position_with_panel(&set, &input(88342, Operation::Offset, None)).unwrap();
    let wire = serde_json::to_value(&offset).unwrap();
    assert_eq!(wire["unit"], "mm");
    assert_eq!(wire["source_refno"], "24383_88342");
    assert_eq!(wire["source_version"]["sesno"], 88);
    assert_eq!(wire["results"][0]["panel_refno"], "17496_120366");
    assert_eq!(wire["results"][0]["vector"][2], 122.0);
    assert_eq!(wire["partial"], false);
    let off = &offset.results[0];
    assert_eq!(off.anchor_refno, "24383_88351");
    assert_eq!(off.panel.panel_refno, "17496_120366");
    close(off.anchor_point, [-17144.061, -14437.271, -3322.]);
    close(off.panel.panel_center, [-16643., -14612., -3200.]);
    assert_eq!(off.anchor_kind, "PNOD.NPOS");
    assert!(off.panel.intersects);
    close(off.vector, [501.061, -174.729, 122.]);
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_clamp() {
    let set = sample(721);
    let clamp = get_bran_in_pcla(&set, &input(69029, Operation::Clamp, None)).unwrap();
    assert_eq!(clamp.results.len(), 1);
    let hit = &clamp.results[0];
    assert!(hit.implicit && hit.distance_mm < 0.1);
    assert_eq!(hit.bran_refno, "24383_68351");
    assert_eq!(hit.component_refno.as_deref(), Some("24383_68357"));
    assert_eq!(hit.segment_refno, "24383_68357~24383_68359");
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_spans() {
    let set = sample(721);
    let spans = get_supp_span(&set, &input(86525, Operation::Span, None)).unwrap();
    assert_eq!(spans.results.len(), 1);
    let span = spans.results.iter().find(|x| x.bran_refno == "24383_101003").unwrap();
    for (side, id, dist) in [(&span.left, "24383_86510", 1100.), (&span.right, "24383_86540", 1600.)] {
        let n = side.as_ref().unwrap();
        assert_eq!(n.support_refno, id);
        assert!((n.distance_mm - dist).abs() < 0.1);
    }
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn ams_722_never_reuses_721_panels() {
    let prior = sample(721);
    assert!(
        !get_supp_panel(&prior, &input(89904, Operation::Panel, None))
            .unwrap()
            .results
            .is_empty()
    );
    let next = sample(722);
    assert!(
        get_supp_panel(&next, &input(89904, Operation::Panel, None))
            .unwrap()
            .results
            .is_empty()
    );
    assert!(
        get_position_with_panel(&next, &input(88342, Operation::Offset, None))
            .unwrap()
            .results
            .is_empty()
    );
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn ams_missing_and_wrong_source() {
    let set = sample(721);
    assert!(matches!(
        get_bran_in_pcla(&set, &input(68351, Operation::Clamp, None)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        get_supp_panel(&set, &input(68351, Operation::Panel, None)),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        get_supp_position(&set, &input(2000000000, Operation::Position, Some("S2"))),
        Err(Error::NotFound(_))
    ));
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn ams_multiple_boxes_and_radius() {
    let set = sample(721);
    let mut params = input(92242, Operation::Position, Some("S2"));
    params.radius = 1.;
    let positions = get_supp_position(&set, &params).unwrap();
    assert_eq!(
        positions
            .results
            .iter()
            .map(|p| p.anchor_refno.as_str())
            .collect::<Vec<_>>(),
        ["24383_92246", "24383_92253"]
    );
    params = input(86739, Operation::Position, Some("S2"));
    params.radius = 100.;
    let short = get_supp_position(&set, &params).unwrap();
    let axes = short.results[0].distances.as_ref().unwrap();
    assert!(axes.x.is_none() && axes.y.is_none() && axes.z.is_none());
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn ams_highest_arm() {
    let set = sample(721);
    let s = get_supp_position(&set, &input(87564, Operation::Position, Some("S1"))).unwrap();
    assert_eq!(s.results.len(), 1);
    assert!((s.results[0].anchor_point.z + 2860.).abs() < 1.);
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn ams_end_supports_and_multiple_trays() {
    let set = sample(721);
    for (id, left, right) in [(86510, None, Some("24383_86525")), (86540, Some("24383_86525"), None)] {
        let rows = get_supp_span(&set, &input(id, Operation::Span, None)).unwrap().results;
        let row = rows.iter().find(|s| s.bran_refno == "24383_101003").unwrap();
        assert_eq!(row.left.as_ref().map(|v| v.support_refno.as_str()), left);
        assert_eq!(row.right.as_ref().map(|v| v.support_refno.as_str()), right);
    }
    let rows = get_supp_span(&set, &input(89904, Operation::Span, None))
        .unwrap()
        .results;
    assert!(
        rows.iter()
            .any(|r| r.bran_refno == "24383_99847" && r.match_method == "atta")
    );
    assert!(
        rows.iter()
            .any(|r| r.bran_refno == "24383_99870" && r.match_method == "section-contact")
    );
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn ams_without_profile_still_locates_but_cannot_claim_panel_contact() {
    let set = sample(721);
    let s = get_supp_position(&set, &input(80213, Operation::Position, Some("S2"))).unwrap();
    close(s.results[0].anchor_point, [-11383.342, 19098.169, 2260.]);
    assert!(matches!(
        get_supp_panel(&set, &input(80213, Operation::Panel, None)),
        Err(Error::Invalid(_))
    ));
}

fn review_input(id: u32, op: Operation, tolerance: Option<f64>, typ: Option<&str>) -> Params {
    RawSupportQuery {
        refno: Some(format!("24383/{id}")),
        result_mode: Some("review".into()),
        tolerance: tolerance.map(|n| n.to_string()),
        suppo_type: typ.map(Into::into),
        ..Default::default()
    }
    .parse(op)
    .unwrap()
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn review_separates_gaps_and_preserves_the_legacy_payload() {
    let set = sample(721);
    let q = review_input(89904, Operation::Panel, Some(1000.), None);
    let response = get_supp_panel(&set, &q).unwrap();
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].panel_refno, "17496_120666");
    assert!(response.results[0].contact_point.is_some());
    let candidates = response.candidates.unwrap();
    assert_eq!(candidates.len(), 3);
    assert!(
        candidates
            .iter()
            .all(|p| p.contact_distance_mm > 667.
                && p.review.as_ref().unwrap().reason_codes.contains("positive_gap"))
    );
    let old = get_supp_panel(
        &set,
        &RawSupportQuery {
            refno: Some("24383_89904".into()),
            tolerance: Some("1000".into()),
            ..Default::default()
        }
        .parse(Operation::Panel)
        .unwrap(),
    )
    .unwrap();
    let json = serde_json::to_value(old).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 4);
    for property in ["result_mode", "candidates", "source", "applied"] {
        assert!(json.get(property).is_none())
    }
    assert!(json["results"][0].get("confidence").is_none());
    let offsets =
        get_position_with_panel(&set, &review_input(89904, Operation::Offset, Some(1000.), None)).unwrap();
    assert_eq!(offsets.results.len(), 1);
    assert_eq!(offsets.candidates.unwrap().len(), 10);
    let offset = get_position_with_panel(&set, &review_input(88342, Operation::Offset, None, None)).unwrap();
    close(offset.results[0].vector, [501.061, -174.729, 122.]);
    assert_eq!(offset.results[0].anchor_refno, "24383_88351");
    assert_eq!(
        offset.results[0].review.as_ref().unwrap().confidence,
        Confidence::Confirmed
    );
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn review_keeps_supported_directions_and_unverified_clamp() {
    let set = sample(721);
    let s1 = get_supp_position(&set, &review_input(90540, Operation::Position, None, Some("S1"))).unwrap();
    assert!(s1.results.is_empty());
    assert_eq!(s1.candidates.unwrap()[0].anchor_kind, "beam.free_end");
    let result = get_supp_position(&set, &review_input(86739, Operation::Position, None, Some("S2"))).unwrap();
    assert!(result.partial);
    let rows = result.candidates.unwrap();
    let d = rows[0].distances.as_ref().unwrap();
    assert_eq!(
        d.y.as_ref().unwrap().review.as_ref().unwrap().confidence,
        Confidence::Confirmed
    );
    assert_eq!(
        d.z.as_ref().unwrap().review.as_ref().unwrap().confidence,
        Confidence::Review
    );
    assert!(d.x.is_none());
    let clamp = get_bran_in_pcla(&set, &review_input(69029, Operation::Clamp, None, None)).unwrap();
    let candidates = clamp.candidates.unwrap();
    assert_eq!(candidates[0].component_refno.as_deref(), Some("24383_68357"));
    assert_eq!(candidates[0].segment_refno, "24383_68357~24383_68359");
    let fit = candidates[0].fit.as_ref().unwrap();
    assert!(!fit.diameter_match && fit.axial_overlap);
    assert_eq!(fit.outside_diameter_mm, 89.);
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721"]
fn review_attachment_is_independent_of_search_tolerance() {
    let set = sample(721);
    let r = get_supp_span(&set, &review_input(86525, Operation::Span, None, None)).unwrap();
    assert_eq!(r.results.len(), 1);
    assert!((r.results[0].left.as_ref().unwrap().distance_mm - 1100.).abs() < 0.1);
    assert!((r.results[0].right.as_ref().unwrap().distance_mm - 1600.).abs() < 0.1);
    let r = get_supp_span(&set, &review_input(92720, Operation::Span, Some(20.), None)).unwrap();
    assert!(r.results.iter().all(|row| row.bran_refno != "24383_92436"));
    assert!(
        r.candidates
            .unwrap()
            .iter()
            .any(|row| row.bran_refno == "24383_92436" && row.gap_mm.unwrap() > 17.)
    );
}

#[test]
#[ignore = "需要 AMS 7999@88 与 1112@721、722"]
fn review_preserves_independent_branches_and_invalidates_deleted_panels() {
    let set = sample(721);
    let data = get_supp_span(&set, &review_input(89904, Operation::Span, None, None)).unwrap();
    let mut ids = data
        .results
        .iter()
        .chain(data.candidates.as_ref().unwrap())
        .map(|item| item.bran_refno.as_str())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, ["24383_99847", "24383_99870"]);
    let old = get_supp_panel(&set, &review_input(89904, Operation::Panel, None, None)).unwrap();
    let new = get_supp_panel(&sample(722), &review_input(89904, Operation::Panel, None, None)).unwrap();
    assert_eq!(old.results.len(), 1);
    assert!(new.results.is_empty() && new.candidates.as_ref().unwrap().is_empty());
    assert_eq!(
        new.source_version
            .databases
            .iter()
            .find(|d| d.dbnum == 1112)
            .unwrap()
            .sesno,
        722
    );
}
