//! 支架视图的宿主读取器（plant3d-web#103 M4 / M5）：`mbd::support_query` + `mbd::support_geometry`。
//! 不开库的两条钉二维布尔：板轮廓减 NXTR（`cut_vertices`）与弧形护板的截面（AMS 里两种都没有样本）。开库的几条在 AMS
//! 上核视图的形状（构件按类型、型钢截面点与 PPLI、板、目录原语与 P 点、吊挂件的 APOS / LPOS、按名找到的管道附件、

#[path = "common/mbd_db.rs"]
mod mbd_db;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use aios_database::mbd::object::{
    MbdTypeRules, RULE_SUPPORT_EMPTY_PACKAGE, RULE_SUPPORT_PIPE_ATTA_BY_HREF, classify_with,
    layout_classified, support_empty_package_issue,
};
use aios_database::mbd::support_geometry::{cut_ring, pad_section};
use aios_database::mbd::support_query::{
    CutlSource, SupportQueryError, checks_href_naming, cutl_note, empty_package_note,
    href_fallback_note, href_naming_note, locate_base, named_exactly, named_with_prefix,
    no_spre_note, query_support, resolve_cutl,
};
use aios_database::options::{MbdTypeRuleConfig, MbdTypeRulesConfig, default_mbd_type_rules};
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use glam::{DVec2, DVec3};
use plant_mbd::support::view::{SupportMember, SupportQueryResult};
use plant_mbd::{ AnnotationType, IssueCategory, IssueSeverity, MbdPrimitive, MbdV2Issue, MbdV2PipeData, };

fn d2(x: f64, y: f64) -> DVec2 { DVec2::new(x, y) }

#[test]
fn a_notch_cut_out_of_a_plate_leaves_its_corner_vertices() {
    // 200 × 100 的板，右上角减掉 50 × 40 的缺口（缺口伸出板外，PML 的 NXTR 常这样画）。
    let plate = (
        vec![d2(0.0, 0.0), d2(200.0, 0.0), d2(200.0, 100.0), d2(0.0, 100.0),],
        vec![0.0; 4],
    );
    let notch = (
        vec![d2(150.0, 60.0), d2(250.0, 60.0), d2(250.0, 150.0), d2(150.0, 150.0),],
        vec![0.0; 4],
    );
    let cut = cut_ring(&plate, &[notch]).expect("cut");
    assert_eq!(cut.len(), 6, "{cut:?}");
    for corner in [
        d2(0.0, 0.0),
        d2(200.0, 0.0),
        d2(200.0, 60.0),
        d2(150.0, 60.0),
        d2(150.0, 100.0),
        d2(0.0, 100.0),
    ] {
        assert!(
            cut.iter().any(|point| point.distance(corner) < 1e-6),
            "{corner:?} missing from {cut:?}"
        );
    }
    let cover = (
        vec![d2(-10.0, -10.0), d2(210.0, -10.0), d2(210.0, 110.0), d2(-10.0, 110.0),],
        vec![0.0; 4],
    );
    let plate = (
        vec![d2(0.0, 0.0), d2(200.0, 0.0), d2(200.0, 100.0), d2(0.0, 100.0),],
        vec![0.0; 4],
    );
    assert!(cut_ring(&plate, &[cover]).is_err());
}

#[test]
fn a_pad_is_a_half_ring_after_the_box_and_the_pipe_are_cut_away() {
    // 四角 FRAD = 100 的 200 × 200 方环就是半径 100 的整圆；NBOX 切掉下半、NCYL（管，半径 60）挖掉中心 →
    // 上半圆环：大弧 R100 扫 180°、小弧 R60，厚 40，大弧中点在正上方。
    let disc = (
        vec![d2(-100.0, -100.0), d2(100.0, -100.0), d2(100.0, 100.0), d2(-100.0, 100.0),],
        vec![100.0; 4],
    );
    let lower_half = [d2(150.0, 0.0), d2(-150.0, 0.0), d2(-150.0, -150.0), d2(150.0, -150.0),];
    let section = pad_section(&disc, &[lower_half], &[60.0]).expect("pad section");
    eprintln!("pad section {section:?}");
    assert!((section.big_radius - 100.0).abs() < 1e-6, "{section:?}");
    assert!((section.small_radius - 60.0).abs() < 1e-6, "{section:?}");
    assert!((section.sweep.abs().to_degrees() - 180.0).abs() < 1e-6, "{section:?}");
    assert!(section.mid.distance(d2(0.0, 100.0)) < 1e-6, "{section:?}");
    assert!(pad_section(&disc, &[lower_half], &[]).is_err());
}

#[test]
fn locate_base_follows_the_support_type() {
    // 一块 200 × 100 的板（中面 z = 5）+ 两个点附件（名字倒序给）。
    let view: SupportQueryResult = serde_json::from_value(serde_json::json!({
        "subject_refno": "1_1", "subject_noun": "STRU",
        "bbox": { "min": [0.0, 0.0, 0.0], "max": [400.0, 400.0, 400.0] },
        "members": [{
            "refno": "1_10", "noun": "PANE", "has_spref": false,
            "ori": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "plate": {
                "vertices": [[0.0, 0.0, 0.0], [200.0, 0.0, 0.0], [200.0, 100.0, 0.0], [0.0, 100.0, 0.0]],
                "normal": [0.0, 0.0, 1.0], "thickness": 10.0
            }
        }],
        "pipe_attas": [
            { "refno": "1_21", "name": "/S-1/SREF", "pos": [5.0, 6.0, 7.0], "has_geometry": false },
            { "refno": "1_20", "name": "/S-1/DATUM", "pos": [1.0, 2.0, 3.0], "has_geometry": false },
            { "refno": "1_22", "name": "/S-1/A-LEG", "pos": [9.0, 9.0, 9.0], "has_geometry": true }
        ]
    }))
    .unwrap();
    assert_eq!(locate_base(AnnotationType::Em9InstSupp, &view), Some(DVec3::new(100.0, 50.0, 5.0)));
    assert_eq!(locate_base(AnnotationType::Em4Supp, &view), Some(DVec3::new(1.0, 2.0, 3.0)));
    assert_eq!(locate_base(AnnotationType::Em9PipeSupp, &view), None);
    let mut empty = view.clone();
    empty.members.clear();
    empty.pipe_attas.clear();
    assert_eq!(locate_base(AnnotationType::Em9InstSupp, &empty), Some(DVec3::splat(200.0)));
    assert_eq!(locate_base(AnnotationType::Em4Supp, &empty), None);
}

#[test]
fn cutl_prefers_the_attribute_and_falls_back_to_the_end_distance() {
    assert_eq!(resolve_cutl(Some(0.0), Some(1500.0)), (Some(0.0), CutlSource::Attribute));
    assert_eq!(resolve_cutl(Some(1480.0), Some(1500.0)), (Some(1480.0), CutlSource::Attribute));
    assert_eq!(resolve_cutl(None, Some(1500.0)), (Some(1500.0), CutlSource::Distance));
    assert_eq!(resolve_cutl(Some(f64::NAN), Some(1500.0)), (Some(1500.0), CutlSource::Distance));
    assert_eq!(resolve_cutl(None, None), (None, CutlSource::Missing));
    assert_eq!(cutl_note(0, 0), None);
    let note = cutl_note(4, 0).expect("note");
    assert!(note.contains("4 根 SCTN 读不到 CUTL") && note.contains("4 根按两端距离"), "{note}");
    assert!(!note.contains("空着"), "{note}");
    let note = cutl_note(1, 2).expect("note");
    assert!(note.contains("3 根 SCTN") && note.contains("1 根按两端距离") && note.contains("2 根两端也读不到"), "{note}");
}

#[test]
fn sections_without_spre_are_named_in_one_note() {
    assert_eq!(no_spre_note(&[]), None);
    let note = no_spre_note(&["1_10".to_string(), "1_11".to_string()]).expect("note");
    assert!(note.starts_with("2 根型钢") && note.contains("没有 SPRE（Nulref）：1_10、1_11。"), "{note}");
    let many: Vec<String> = (0..8).map(|k| format!("1_{k}")).collect();
    let note = no_spre_note(&many).expect("note");
    assert!(note.starts_with("8 根型钢") && note.contains("1_4、1_5 等。") && !note.contains("1_6"), "{note}");
}

#[test]
fn href_targets_named_off_the_support_are_called_out() {
    let names = ["/1WCC-R330.016A".to_string(), "/R330.016B".to_string(), "=24383/5".to_string(),];
    let note = href_naming_note("/1WCC-R330.016", &names).expect("note");
    assert!(
        note.contains("2 个 ATTA（/R330.016B、=24383/5）")
            && note.contains("不以支架名 /1WCC-R330.016 开头")
            && !note.contains("/1WCC-R330.016A"),
        "{note}"
    );
    assert_eq!(href_naming_note("/1WCC-R330.016", &names[..1]), None);
    assert_eq!(href_naming_note("/1WCC-R330.016", &[]), None);
}

#[test]
fn href_naming_is_checked_only_for_em4_supports_without_named_attas() {
    assert!(checks_href_naming(AnnotationType::Em4Supp, 0));
    assert!(!checks_href_naming(AnnotationType::Em4Supp, 2));
    assert!(!checks_href_naming(AnnotationType::Em9PipeSupp, 0));
    assert!(!checks_href_naming(AnnotationType::Em9InstSupp, 0));
}

#[test]
fn attas_taken_by_hanger_href_are_named_in_the_note() {
    let view = |supp_name: Option<&str>, attas: &[(&str, Option<&str>)]| -> SupportQueryResult {
        let attas: Vec<serde_json::Value> = attas
            .iter()
            .map(|(refno, name)| serde_json::json!({ "refno": refno, "name": name }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "subject_refno": "1_1", "subject_noun": "STRU", "supp_name": supp_name,
            "pipe_attas": attas,
        }))
        .unwrap()
    };
    let by_href = view(Some("/S1"), &[("1_2", Some("/R1A")), ("1_3", None)]);
    let note = href_fallback_note(AnnotationType::Em4Supp, &by_href).expect("note");
    assert!(note.contains("没有名字以支架名 /S1 开头的管道附件") && note.contains("认了 2 个 ATTA：/R1A、=1/3。"), "{note}");
    assert_eq!(href_fallback_note(AnnotationType::Em9PipeSupp, &by_href), None);
    let named = view(Some("/S1"), &[("1_2", Some("/S1/ATTA-1"))]);
    assert_eq!(href_fallback_note(AnnotationType::Em4Supp, &named), None);
    let none = view(Some("/S1"), &[]);
    assert_eq!(href_fallback_note(AnnotationType::Em4Supp, &none), None);
    let unnamed = view(None, &[("1_2", Some("/R1A"))]);
    let note = href_fallback_note(AnnotationType::Em4Supp, &unnamed).expect("note");
    assert!(note.starts_with("支架没有名字") && note.contains("认了 1 个 ATTA：/R1A。"), "{note}");
}

/// 支架整包没有图元时宿主补的清点：子树里各类型的个数（首次出现的顺序），型钢（SCTN 与 GENSEC）几根、其中有截面点
#[test]
fn the_inventory_note_counts_what_the_support_holds() {
    let view: SupportQueryResult = serde_json::from_value(serde_json::json!({
        "subject_refno": "1_1", "subject_noun": "STRU",
        "members": [
            { "refno": "1_2", "noun": "FRMW" },
            { "refno": "1_3", "noun": "SCTN", "owner_noun": "FRMW", "has_spref": false,
              "section": { "posstart": [0.0, 0.0, 0.0], "posend": [0.0, 0.0, 500.0] } },
            { "refno": "1_4", "noun": "GENSEC", "owner_noun": "FRMW", "has_spref": true,
              "section": { "posstart": [0.0, 0.0, 0.0], "posend": [0.0, 0.0, 500.0],
                           "section_points": [[1.0, 1.0, 0.0], [-1.0, 1.0, 0.0], [-1.0, -1.0, 0.0]] } },
            { "refno": "1_8", "noun": "SCTN", "owner_noun": "FRMW", "has_spref": true,
              "section": { "posstart": [0.0, 0.0, 0.0], "posend": [500.0, 0.0, 0.0],
                           "section_points": [[0.0, 1.0, 1.0], [0.0, -1.0, 1.0], [0.0, -1.0, -1.0]] } },
            { "refno": "1_5", "noun": "HANG" },
            { "refno": "1_6", "noun": "PCLA", "owner_noun": "HANG", "has_spref": false },
            { "refno": "1_7", "noun": "HELE", "owner_noun": "HANG", "has_spref": true }
        ],
        "pipe_attas": [{ "refno": "1_20", "pos": [0.0, 0.0, 0.0], "has_geometry": false }]
    }))
    .unwrap();
    let note = empty_package_note(&view);
    assert!(
        note.contains("支架的子树里有 FRMW×1、SCTN×2、GENSEC×1、HANG×1、PCLA×1、HELE×1")
            && note.contains("型钢（SCTN / GENSEC）3 根（有截面点的 2 根）")
            && note.contains("板（PANE）0 块")
            && note.contains("HANG 下的吊挂件 2 个（有 SPRE 的 1 个）")
            && note.contains("管道附件 1 个"),
        "{note}"
    );
    let bare: SupportQueryResult = serde_json::from_value(serde_json::json!({
        "subject_refno": "1_1", "subject_noun": "REST"
    }))
    .unwrap();
    assert!(empty_package_note(&bare).contains("支架的子树是空的"), "{}", empty_package_note(&bare));
}

#[test]
fn an_empty_support_package_gets_the_inventory_as_an_info_issue() {
    let data = MbdV2PipeData::empty("1_1", "1_1");
    let issue = support_empty_package_issue(&data, "清点".to_string()).expect("empty package is explained");
    assert_eq!(issue.rule_id.as_deref(), Some(RULE_SUPPORT_EMPTY_PACKAGE));
    assert_eq!(issue.severity, IssueSeverity::Info);
    assert_eq!(issue.category, IssueCategory::Data);
    assert_eq!(issue.message, "清点");
    assert_eq!(issue.refno.as_deref(), Some("1_1"));
}

#[test]
fn the_inventory_is_not_repeated_after_the_solver_reported_no_parts() {
    let mut data = MbdV2PipeData::empty("1_1", "1_1");
    data.issues.push(MbdV2Issue {
        id: "1_1:support.no_parts:0".to_string(),
        severity: IssueSeverity::Info,
        category: IssueCategory::Data,
        message: "the support has no element that becomes a part".to_string(),
        refno: Some("1_1".to_string()),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some("support.no_parts".to_string()),
    });
    assert!(support_empty_package_issue(&data, "清点".to_string()).is_none());
}

#[test]
fn the_inventory_is_not_repeated_after_the_solver_said_why_the_package_is_empty() {
    let solver_note = |rule: &str| MbdV2Issue {
        id: format!("1_1:{rule}"),
        severity: IssueSeverity::Info,
        category: IssueCategory::Other,
        message: "the support produced no primitive".to_string(),
        refno: Some("1_1".to_string()),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some(rule.to_string()),
    };
    let mut explained = MbdV2PipeData::empty("1_1", "1_1");
    explained.issues.push(solver_note("support.nothing_to_annotate"));
    assert!(support_empty_package_issue(&explained, "清点".to_string()).is_none());
    let mut unrelated = MbdV2PipeData::empty("1_1", "1_1");
    unrelated.issues.push(solver_note("support.pipe_od_missing"));
    assert!(support_empty_package_issue(&unrelated, "清点".to_string()).is_some());
}

#[test]
fn a_package_with_primitives_gets_no_inventory() {
    let mut drawn = MbdV2PipeData::empty("1_1", "1_1");
    drawn.primitives.push(MbdPrimitive::aid_line("1_1:aid".to_string(), None, None, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]));
    assert!(support_empty_package_issue(&drawn, "清点".to_string()).is_none());
}

// ---- AMS 样本 ------------------------------------------------------------------------------------

const SAMPLE_DBS: [&str; 4] = ["ams7999_0001", "ams7997_0001", "ams8000_0001", "ams1112_0001",];

fn sample_set() -> Option<Arc<DbSet>> {
    static SET: OnceLock<Option<Arc<DbSet>>> = OnceLock::new();
    SET.get_or_init(|| mbd_db::open(&SAMPLE_DBS)).clone()
}

fn r(word0: u32, word1: u32) -> RefNo { RefNo::new(word0, word1) }

fn read(set: &Arc<DbSet>, input: RefNo) -> (AnnotationType, SupportQueryResult, MbdV2PipeData) {
    let classified = classify_with(set, input, &MbdTypeRules::defaults()).expect("classifies");
    let started = std::time::Instant::now();
    let view = query_support(set, &classified).expect("support view");
    let read_ms = started.elapsed().as_millis();
    let input_wire = format!("{}_{}", input.word0, input.word1 as i32);
    let data = layout_classified(set, &classified, &input_wire).expect("layout");
    eprintln!(
        "{input_wire} -> {} {} {:?}: members {} {:?}, pipe attas {:?}, concretes {}, civil candidates {}, bbox {:?}, read {read_ms} ms, issues {:?}",
        classified.annotation_type.wire_name(),
        view.subject_refno,
        view.supp_name,
        view.members.len(),
        nouns(&view),
        view.pipe_attas
            .iter()
            .map(|atta| (atta.refno.as_str(), atta.name.as_deref(), atta.has_geometry))
            .collect::<Vec<_>>(),
        view.concretes.len(),
        view.civil_candidates.len(),
        view.bbox,
        view.issues
    );
    eprintln!("  primitives {:?} issues {:?}", primitive_kinds(&data), rule_ids(&data));
    (classified.annotation_type, view, data)
}

fn nouns(view: &SupportQueryResult) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for member in &view.members {
        *out.entry(member.noun.clone()).or_insert(0) += 1;
    }
    out
}

fn primitive_kinds(data: &MbdV2PipeData) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for primitive in &data.primitives {
        let json = serde_json::to_value(primitive).unwrap();
        *out.entry(format!("{}:{}", json["kind"].as_str().unwrap_or("?"), json["function"].as_str().unwrap_or("")))
        .or_insert(0) += 1;
    }
    out
}

fn rule_ids(data: &MbdV2PipeData) -> Vec<String> {
    data.issues
        .iter()
        .map(|issue| issue.rule_id.clone().unwrap_or_default())
        .collect()
}

fn count(view: &SupportQueryResult, noun: &str) -> usize { view.members.iter().filter(|m| m.noun == noun).count() }

fn members<'a>(view: &'a SupportQueryResult, noun: &str) -> Vec<&'a SupportMember> {
    view.members.iter().filter(|m| m.noun == noun).collect()
}

fn member<'a>(view: &'a SupportQueryResult, refno: &str) -> &'a SupportMember {
    view.members
        .iter()
        .find(|m| m.refno == refno)
        .unwrap_or_else(|| panic!("{refno} in the view"))
}

fn unit(v: [f64; 3]) -> bool { (DVec3::from_array(v).length() - 1.0).abs() < 1e-9 }

fn assert_laid_out(data: &MbdV2PipeData) {
    let kinds = primitive_kinds(data);
    assert!(
        kinds
            .keys()
            .any(|kind| kind.starts_with("linear_dim") || kind.starts_with("label")),
        "{kinds:?}"
    );
    let rules = rule_ids(data);
    assert!(
        !rules.iter().any(|rule| rule == "support.no_parts"),
        "{rules:?}"
    );
    assert!(
        !rules.iter().any(|rule| rule == "layout.not_implemented"),
        "{rules:?}"
    );
    assert!(
        !rules.iter().any(|rule| rule == RULE_SUPPORT_EMPTY_PACKAGE),
        "{rules:?}"
    );
    let coverage = data.meta.coverage.as_ref().expect("coverage declared");
    assert!(!coverage.is_empty());
    for primitive in &data.primitives {
        let kind = serde_json::to_value(primitive).unwrap()["kind"].as_str().unwrap().to_owned();
        assert!(coverage.contains(&kind), "{kind} outside {coverage:?}");
    }
}

fn assert_section(member: &SupportMember, with_catalogue: bool) {
    let section = member.section.as_ref().expect("section");
    let (start, end) = (DVec3::from_array(section.posstart), DVec3::from_array(section.posend));
    let axis = (end - start).normalize();
    let [x, y, z] = member.ori.expect("ori").map(DVec3::from_array);
    assert!((z - axis).length() < 1e-6, "{}: ori z {z:?} vs axis {axis:?}", member.refno);
    assert!(x.dot(y).abs() < 1e-9 && (x.cross(y) - z).length() < 1e-9);
    assert!(section.drnstart.is_some_and(unit) && section.drnend.is_some_and(unit));
    if member.noun == "SCTN" {
        assert_eq!(member.pos, Some(section.posstart));
        assert!(
            member
                .cutl
                .is_some_and(|cutl| (cutl - start.distance(end)).abs() < 0.01)
        );
    }
    if !with_catalogue {
        assert!(section.section_points.is_empty());
        assert!(member.primitives.is_empty());
        return;
    }
    assert!(section.section_points.len() >= 3, "{}: {section:?}", member.refno);
    for point in &section.section_points {
        let along = (DVec3::from_array(*point) - start).dot(axis);
        assert!(along.abs() < 1e-6, "section point off the POSS plane: {point:?}");
    }
    assert!(section.na_start.is_some() && section.na_end.is_some());
    assert!(!member.primitives.is_empty());
}

fn assert_inside(bbox: plant_mbd::support::view::SupportBox, point: [f64; 3], tolerance: f64) {
    let p = DVec3::from_array(point);
    assert!(
        p.cmpge(DVec3::from_array(bbox.min) - DVec3::splat(tolerance))
            .all()
            && p.cmple(DVec3::from_array(bbox.max) + DVec3::splat(tolerance)).all(),
        "{point:?} outside {bbox:?}"
    );
}

#[test]
fn ams_frame_support_with_its_hanger() {
    let Some(set) = sample_set() else {
        return;
    };
    // STRU /1WCC-R412.006：FRMW 下 [10 槽钢 ×4（带 LNKS / LNKI）、PANE ×2（一块带 NCYL ×2 与 PFIT ×2）；REST → HANG →
    let (annotation_type, view, data) = read(&set, r(24383, 69033));
    assert_eq!(annotation_type, AnnotationType::Em4Supp);
    assert_eq!(view.subject_refno, "24383_69033");
    assert_eq!(view.supp_name.as_deref(), Some("/1WCC-R412.006"));
    assert_eq!(view.stru_name.as_deref(), Some("/1WCC-R412.006"));
    assert_eq!(view.rest_name.as_deref(), Some("/1WCC-R412.006/REST"));
    assert!(
        view.zone_name
            .as_deref()
            .is_some_and(|zone| zone.contains("SUPP"))
    );
    for (noun, expected) in [
        ("SCTN", 4),
        ("PANE", 2),
        ("LNKI", 4),
        ("NCYL", 2),
        ("PFIT", 2),
        ("HANG", 1),
        ("PCLA", 1),
        ("HELE", 2),
        ("HROD", 1),
    ] {
        assert_eq!(count(&view, noun), expected, "{noun}: {:?}", nouns(&view));
    }
    let first_hang = view.members.iter().position(|m| m.noun == "HANG").unwrap();
    assert!(view.members[..first_hang].iter().all(|m| m.in_stru));
    assert!(view.members[first_hang..].iter().all(|m| !m.in_stru));
    for sctn in members(&view, "SCTN") {
        assert!(sctn.has_spref);
        assert_eq!(sctn.spref_name.as_deref(), Some("/CHINA-SPEC/[10"));
        assert_section(sctn, true);
        let section = sctn.section.as_ref().unwrap();
        // [ 槽钢的翼缘 PPLI（PSTR 原序）：定位线在 FOC / LBOC / LTOC 里挑。
        let mut keys: Vec<&str> = section
            .flange_lines
            .iter()
            .map(|l| l.key.as_str())
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["FOC", "LBOC", "LTOC"], "{}", sctn.refno);
        assert!(sctn.bbox.is_some(), "SCTN has a SPAMAP box");
    }
    let plate = member(&view, "24383_69053").plate.as_ref().expect("plate");
    assert_eq!(plate.vertices.len(), 4);
    assert_eq!(plate.thickness, 16.0);
    assert_eq!(plate.ncyls.len(), 2);
    assert!(plate.ncyls.iter().all(|hole| hole.diameter == 17.0));
    assert_eq!(plate.pfit_count, Some(2));
    assert_eq!(plate.paves.len(), 4);
    assert!(unit(plate.normal) && plate.ori_z.is_some_and(unit));
    let pane = member(&view, "24383_69053");
    let pos = DVec3::from_array(pane.pos.unwrap());
    let normal = DVec3::from_array(plate.normal);
    assert!(
        plate
            .vertices
            .iter()
            .all(|v| (DVec3::from_array(*v) - pos).dot(normal).abs() < 1e-6)
    );
    let thin = member(&view, "24383_69044").plate.as_ref().expect("plate");
    assert_eq!(thin.thickness, 4.0);
    assert_eq!(thin.pfit_count, Some(0));
    let pcla = member(&view, "24383_69029");
    assert_eq!(pcla.owner_noun.as_deref(), Some("HANG"));
    assert!(pcla.has_spref);
    assert_eq!(pcla.cate_name.as_deref(), Some("/NPHS-CB"));
    let p0 = pcla.ppoints.iter().find(|p| p.number == 0).expect("P0");
    assert_eq!(Some(p0.pos), pcla.pos);
    assert!(pcla.apos.is_some() && pcla.lpos.is_some() && pcla.ldir.is_some_and(unit));
    assert!(
        pcla.primitives
            .iter()
            .any(|p| p.kind == "SBOX" && p.center.is_some() && p.size.is_some())
    );
    assert!(
        pcla.primitives
            .iter()
            .any(|p| p.kind == "SCYL" && p.axis.is_some_and(unit) && p.diameter.is_some())
    );
    assert!(
        pcla.primitives
            .iter()
            .any(|p| p.kind == "SEXT" && p.vertices.len() >= 3)
    );
    assert!(!pcla.para.is_empty());
    for refno in ["24383_69030", "24383_69031", "24383_69032"] {
        let hanger = member(&view, refno);
        let (apos, lpos) = (hanger.apos.expect("APOS"), hanger.lpos.expect("LPOS"));
        assert!(DVec3::from_array(apos).distance(DVec3::from_array(lpos)) > 1.0, "{refno}");
    }
    let rod = member(&view, "24383_69032");
    assert_eq!(rod.desp.first(), Some(&400.0));
    let rod_len = DVec3::from_array(rod.apos.unwrap()).distance(DVec3::from_array(rod.lpos.unwrap()));
    assert!((rod_len - 400.0).abs() < 0.01, "{rod_len}");
    let bbox = view.bbox.expect("support bbox");
    for sctn in members(&view, "SCTN") {
        for point in &sctn.section.as_ref().unwrap().section_points {
            assert_inside(bbox, *point, 1.0);
        }
    }
    assert_inside(bbox, pcla.apos.unwrap(), 1.0);
    assert!(view.concretes.is_empty());
    assert!(
        !view.issues.iter().any(|issue| issue.contains("CUTL")),
        "{:?}",
        view.issues
    );
    // 全库按名（PML `name of $!name`）是精确查：前缀不算。
    let mut issues = Vec::new();
    assert_eq!(named_exactly(&set, "/1WCC-R412.006", &mut issues).expect("NAME tables"), [r(24383, 69033)]);
    assert_eq!(named_exactly(&set, "/1WCC-R412.006/REST", &mut issues).expect("NAME tables"), [r(24383, 69027)]);
    assert!(named_exactly(&set, "/1WCC-R412.00", &mut issues).expect("NAME tables").is_empty());
    assert!(issues.is_empty(), "{issues:?}");
    // AMS 字典没有 `:ZD_*` / `:SUPP-ADLONGTH`。
    assert!(view.function_code.is_none());
    assert!(
        view.members
            .iter()
            .all(|m| m.adjust_len.is_none() && m.xcqg.is_none())
    );
    assert_laid_out(&data);
    let kinds = primitive_kinds(&data);
    assert!(
        kinds.get("linear_dim:一级尺寸").is_some_and(|n| *n > 0),
        "{kinds:?}"
    );
    for input in [r(24383, 69027), r(24383, 69028), r(24383, 69029)] {
        let (_, same, _) = read(&set, input);
        assert_eq!(same.subject_refno, view.subject_refno);
        assert_eq!(same.members, view.members);
    }
}

#[test]
fn ams_hanger_rest_pairs_with_its_stru() {
    let Some(set) = sample_set() else {
        return;
    };
    let (_, view, data) = read(&set, r(24383, 69071));
    assert_eq!(view.subject_refno, "24383_69063");
    assert_eq!(view.rest_name.as_deref(), Some("/1WCC-R512.008/REST"));
    assert_eq!(count(&view, "HANG"), 2);
    assert_eq!(count(&view, "HELE"), 2);
    assert_eq!(count(&view, "HROD"), 1);
    assert_eq!(count(&view, "PCLA"), 1);
    assert_eq!(count(&view, "SCTN"), 2);
    for sctn in members(&view, "SCTN") {
        assert_section(sctn, true);
    }
    assert_laid_out(&data);
}

#[test]
fn ams_ladder_support_finds_its_pipe_attas_by_name() {
    let Some(set) = sample_set() else {
        return;
    };
    // STRU /1RX02-LSUP-E0991：FRMW 下 SCTN、PNOD → PJOI；BRAN 24383/99996 上的 ATTA 99998（DATUM）与 99999
    let mut issues = Vec::new();
    let named = named_with_prefix(&set, "/1RX02-LSUP-E0991", &mut issues).expect("NAME tables");
    assert!(named.contains(&r(24383, 99998)) && named.contains(&r(24383, 99999)), "{named:?}");
    assert!(issues.is_empty(), "{issues:?}");
    let (_, view, data) = read(&set, r(24383, 90901));
    assert_eq!(view.supp_name.as_deref(), Some("/1RX02-LSUP-E0991"));
    let attas: Vec<&str> = view.pipe_attas.iter().map(|a| a.refno.as_str()).collect();
    assert_eq!(attas, ["24383_99998", "24383_99999"]);
    for atta in &view.pipe_attas {
        assert!(
            atta.name
                .as_deref()
                .is_some_and(|n| n.starts_with("/1RX02-LSUP-E0991"))
        );
        assert!(atta.branch.is_some());
        assert!(atta.pos.iter().all(|v| v.is_finite()));
        assert!(atta.ldir.is_some_and(unit) && atta.adir.is_some_and(unit));
        assert!(!atta.has_geometry, "DATUM / SREF are point attachments");
        assert!(atta.p3_pos.is_some());
    }
    let pjoi = members(&view, "PJOI");
    assert_eq!(pjoi.len(), 1);
    assert!(pjoi[0].has_spref);
    assert!(
        [4, 5]
            .iter()
            .all(|n| pjoi[0].ppoints.iter().any(|p| p.number == *n))
    );
    let sctn = members(&view, "SCTN");
    assert_eq!(sctn.len(), 1);
    assert_section(sctn[0], true);
    assert!(!view.civil_candidates.is_empty());
    assert_laid_out(&data);
    let kinds = primitive_kinds(&data);
    assert!(kinds.contains_key("label:管道信息"), "{kinds:?}");
}

#[test]
fn ams_centreline_support_without_spre() {
    let Some(set) = sample_set() else {
        return;
    };
    // STRU /1RX03-MSUP-E0001：SCTN ×3 没有 SPRE（E3D 只画中心线），SNOD / SCOJ / SUBJ，PJOI ×2；对应 ATTA 24384/2794、2795。
    let (_, view, data) = read(&set, r(24384, 48));
    assert_eq!(count(&view, "SCTN"), 3);
    for sctn in members(&view, "SCTN") {
        assert!(!sctn.has_spref);
        assert_section(sctn, false);
    }
    let attas: Vec<&str> = view.pipe_attas.iter().map(|a| a.refno.as_str()).collect();
    assert_eq!(attas, ["24384_2794", "24384_2795"]);
    let notes: Vec<&String> = view
        .issues
        .iter()
        .filter(|issue| issue.contains("没有 SPRE（Nulref）"))
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", view.issues);
    assert!(notes[0].starts_with("3 根型钢") && notes[0].contains("24384_50、24384_51、24384_52"), "{}", notes[0]);
    assert_laid_out(&data);
}

#[test]
fn ams_skeleton_support_says_what_it_holds() {
    let Some(set) = sample_set() else {
        return;
    };
    let (annotation_type, view, data) = read(&set, r(24383, 69355));
    assert_eq!(annotation_type, AnnotationType::Em4Supp);
    assert_eq!(view.supp_name.as_deref(), Some("/1WCC-R522.010"));
    assert_eq!(nouns(&view), BTreeMap::from([("FRMW".to_string(), 1), ("HANG".to_string(), 1)]));
    assert!(view.pipe_attas.is_empty());
    assert!(data.primitives.is_empty(), "{:?}", primitive_kinds(&data));
    let why_empty: Vec<&MbdV2Issue> = data
        .issues
        .iter()
        .filter(|issue| {
            matches!(
                issue.rule_id.as_deref(),
                Some(
                    RULE_SUPPORT_EMPTY_PACKAGE | "support.nothing_to_annotate" | "support.no_parts"
                )
            )
        })
        .collect();
    assert_eq!(why_empty.len(), 1, "{:?}", rule_ids(&data));
    assert_eq!(why_empty[0].severity, IssueSeverity::Info);
    let solver_explained = data
        .issues
        .iter()
        .any(|issue| issue.rule_id.as_deref() == Some("support.nothing_to_annotate"));
    let inventory = empty_package_note(&view);
    assert!(
        inventory.contains("支架的子树里有 FRMW×1、HANG×1")
            && inventory.contains("型钢（SCTN / GENSEC）0 根")
            && inventory.contains("管道附件 0 个"),
        "{inventory}"
    );
    if solver_explained {
        eprintln!("solver explains the empty package; the host inventory stays out");
        assert_eq!(why_empty[0].rule_id.as_deref(), Some("support.nothing_to_annotate"));
    } else {
        eprintln!("solver says nothing; the host inventory is the one explanation");
        assert_eq!(why_empty[0].rule_id.as_deref(), Some(RULE_SUPPORT_EMPTY_PACKAGE));
        assert_eq!(why_empty[0].message, inventory);
    }
}

#[test]
fn ams_em4_support_without_named_attas_takes_the_hanger_href_ones() {
    let Some(set) = sample_set() else {
        return;
    };
    let (_, view, data) = read(&set, r(24383, 70776));
    assert_eq!(view.supp_name.as_deref(), Some("/1WCC-R330.016"));
    assert_eq!(atta_names(&view), ["/R330.016A"]);
    assert_no_href_warning(&view, &data);
    let note = by_href_note(&data);
    assert!(note.contains("没有名字以支架名 /1WCC-R330.016 开头的管道附件") && note.contains("认了 1 个 ATTA：/R330.016A。"), "{note}");
    let heights = pipe_info_heights(&data);
    assert!(!heights.is_empty(), "{:?}", primitive_kinds(&data));
    if data.meta.cheight_mm.is_some_and(|height| height > 0.0) {
        assert!(heights.iter().all(|height| *height > 0.0), "{heights:?}");
    } else {
        eprintln!("solver left the text height undetermined; pipe info heights {heights:?}");
    }

    let (_, four, four_data) = read(&set, r(24383, 69936));
    assert_eq!(four.supp_name.as_deref(), Some("/1WCC-R320.009"));
    assert_eq!(atta_names(&four), ["/R320.009A", "/R320.009B", "/R320.009D", "/R320.009C"]);
    assert_no_href_warning(&four, &four_data);
    let note = by_href_note(&four_data);
    assert!(note.contains("认了 4 个 ATTA：/R320.009A、/R320.009B、/R320.009D、/R320.009C。"), "{note}");
    assert!(!pipe_info_heights(&four_data).is_empty());
}

#[test]
fn ams_em4_support_with_named_attas_ignores_the_hanger_href() {
    let Some(set) = sample_set() else {
        return;
    };
    let (_, found, data) = read(&set, r(24383, 69823));
    assert_eq!(found.supp_name.as_deref(), Some("/1WCC-R320.012"));
    let names = atta_names(&found);
    assert!(
        !names.is_empty() && names.iter().all(|name| name.starts_with("/1WCC-R320.012")),
        "{names:?}"
    );
    assert_no_href_warning(&found, &data);
    assert!(
        !rule_ids(&data)
            .iter()
            .any(|rule| rule == RULE_SUPPORT_PIPE_ATTA_BY_HREF),
        "{:?}",
        rule_ids(&data)
    );
}

fn atta_names(view: &SupportQueryResult) -> Vec<&str> {
    view.pipe_attas
        .iter()
        .map(|atta| atta.name.as_deref().unwrap_or("?"))
        .collect()
}

fn assert_no_href_warning(view: &SupportQueryResult, data: &MbdV2PipeData) {
    assert!(
        !view
            .issues
            .iter()
            .any(|issue| issue.contains("HANG 的 HREF 指着")),
        "{:?}",
        view.issues
    );
    assert!(
        !data
            .issues
            .iter()
            .any(|issue| issue.message.contains("HANG 的 HREF 指着")),
        "{:?}",
        rule_ids(data)
    );
}

fn by_href_note(data: &MbdV2PipeData) -> &str {
    let notes: Vec<&MbdV2Issue> = data
        .issues
        .iter()
        .filter(|issue| issue.rule_id.as_deref() == Some(RULE_SUPPORT_PIPE_ATTA_BY_HREF))
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", rule_ids(data));
    assert_eq!(notes[0].severity, IssueSeverity::Info);
    &notes[0].message
}

fn pipe_info_heights(data: &MbdV2PipeData) -> Vec<f64> {
    let fallback = data.meta.cheight_mm.map(f64::from);
    data.primitives
        .iter()
        .filter_map(|primitive| {
            let json = serde_json::to_value(primitive).unwrap();
            (json["kind"] == "label" && json["function"] == "管道信息")
                .then(|| json["text_height_mm"].as_f64().or(fallback).unwrap_or(0.0))
        })
        .collect()
}

#[test]
fn ams_hvac_support_reads_fitting_end_plates() {
    let Some(set) = sample_set() else {
        return;
    };
    // 风管支撑 /-SR-CSV-S5001：SCTN ×2（SPRE 在 5052 里悬空）各带 FITT 端板；SUBS → EXTR → LOOP。
    let (_, view, data) = read(&set, r(24384, 24946));
    let fitts = members(&view, "FITT");
    assert_eq!(fitts.len(), 2);
    for fitt in fitts {
        assert_eq!(fitt.owner_noun.as_deref(), Some("SCTN"));
        assert!(fitt.has_spref);
        assert!(
            fitt.primitives
                .iter()
                .any(|p| p.kind == "SBOX" && p.center.is_some())
        );
        assert!(fitt.owner_refno.is_some());
    }
    for sctn in members(&view, "SCTN") {
        assert!(!sctn.has_spref, "SPRE dangles in 5052");
        assert!(sctn.section.is_some());
    }
    // 悬空的 SPRE 逐根留话（截面目录链断在哪），不算「没有 SPRE（Nulref）」。
    assert!(
        !view.issues.iter().any(|issue| issue.contains("Nulref")),
        "{:?}",
        view.issues
    );
    assert_eq!(
        view.issues
            .iter()
            .filter(|issue| issue.contains("SPRE 悬空"))
            .count(),
        2,
        "{:?}",
        view.issues
    );
    assert!(view.bbox.is_some());
    assert_eq!(view.pipe_attas.len(), 1);
    assert_laid_out(&data);
}

#[test]
fn ams_instrument_pipe_support() {
    let Some(set) = sample_set() else {
        return;
    };
    let (annotation_type, view, data) = read(&set, r(24381, 177936));
    assert_eq!(annotation_type, AnnotationType::Em9PipeSupp);
    assert_eq!(view.rest_name.as_deref(), Some("/1TFA004MP-SUPP-01/REST"));
    for sctn in members(&view, "SCTN") {
        assert_section(sctn, true);
    }
    let pcla = members(&view, "PCLA");
    assert_eq!(pcla.len(), 1);
    assert_eq!(pcla[0].owner_noun.as_deref(), Some("HANG"));
    assert!(
        pcla[0].ppoints.iter().any(|p| p.number == 0),
        "P0 for the clamp point"
    );
    assert!(view.pipe_attas.is_empty(), "H1 has no HREF");
    assert!(view.civil_candidates.is_empty(), "instrument pipe supports do not locate");
    assert!(
        !view.issues.iter().any(|issue| issue.contains("CUTL")),
        "仪表管支架不读 cutl：{:?}",
        view.issues
    );
    assert_laid_out(&data);
    let (_, same, _) = read(&set, r(24381, 177946));
    assert_eq!(same.subject_refno, "24381_177936");
}

/// AMS 没有仪表支架（INST + RACK）样本：规则表只留一条「支架 → em9_inst_supp」，把 /1WCC-R412.006 当仪表支架读。
#[test]
fn ams_frame_support_read_as_an_instrument_rack_notes_the_cutl_fallback() {
    let Some(set) = sample_set() else {
        return;
    };
    let config = MbdTypeRulesConfig {
        rules: vec![MbdTypeRuleConfig {
            subject: "support".to_string(),
            site_keywords: Vec::new(),
            zone_keywords: Vec::new(),
            annotation_type: "em9_inst_supp".to_string(),
        }],
        ..default_mbd_type_rules()
    };
    let (rules, warnings) = MbdTypeRules::from_config(&config);
    assert!(warnings.is_empty(), "{warnings:?}");
    let classified = classify_with(&set, r(24383, 69033), &rules).expect("classifies");
    assert_eq!(classified.annotation_type, AnnotationType::Em9InstSupp);
    let view = query_support(&set, &classified).expect("support view");
    let sctns = members(&view, "SCTN");
    assert_eq!(sctns.len(), 4);
    for sctn in &sctns {
        assert!(sctn.in_stru);
        let section = sctn.section.as_ref().expect("section");
        let distance = DVec3::from_array(section.posstart).distance(DVec3::from_array(section.posend));
        assert!(
            sctn.cutl
                .is_some_and(|cutl| (cutl - distance).abs() < 0.01 && cutl > 0.0),
            "{}: cutl {:?} vs |POSE − POSS| {distance}",
            sctn.refno,
            sctn.cutl
        );
        let (word0, word1) = sctn.refno.split_once('_').expect("w0_w1");
        let element = set.element(RefNo::new(word0.parse().unwrap(), word1.parse().unwrap()));
        assert!(
            !element.has_attribute("CUTL").unwrap(),
            "{}: the SCTN template now carries CUTL, read it instead of the distance",
            sctn.refno
        );
    }
    let expected = cutl_note(4, 0).expect("note");
    assert_eq!(
        view.issues
            .iter()
            .filter(|issue| **issue == expected)
            .count(),
        1,
        "{:?}",
        view.issues
    );
    let data = layout_classified(&set, &classified, "24383_69033").expect("layout");
    eprintln!("as em9_inst_supp: primitives {:?} issues {:?}", primitive_kinds(&data), rule_ids(&data));
    assert!(!data.primitives.is_empty());
}

#[test]
fn missing_subjects_are_not_found() {
    let Some(set) = sample_set() else {
        return;
    };
    let mut classified = classify_with(&set, r(24383, 69033), &MbdTypeRules::defaults()).unwrap();
    classified.subject_refno = r(24383, 999_999_999);
    assert!(matches!(
        query_support(&set, &classified),
        Err(SupportQueryError::NotFound { .. })
    ));
}
